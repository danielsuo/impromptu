//! Idempotent local host setup (`imp setup {init, service, tailscale}`).
//!
//! Keeps core config/state bootstrap separate from strictly opt-in local-hosting
//! add-ons (user-scoped `systemd`/`launchd` service and Tailscale Serve HTTPS).

use crate::cli::OutputFormat;
use clap::Subcommand;
use impromptu_core::config::write_file_atomic;
use impromptu_store::{is_memory_target, is_remote_store_target};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

pub const DEFAULT_LOCAL_PORT: u16 = 7700;
pub const SYSTEMD_UNIT_NAME: &str = "impromptu.service";
pub const LAUNCHD_LABEL: &str = "dev.impromptu.server";
const LAUNCHD_PLIST_NAME: &str = "dev.impromptu.server.plist";
const LOOPBACK_BIND: &str = "127.0.0.1";
const PLACEHOLDER_TS_URL: &str = "https://<host>.<tailnet>.ts.net";
const LOOPBACK_TRUSTED_PROXIES: [&str; 2] = ["127.0.0.1/32", "::1/128"];
const AUTH_TOKEN_BYTES: usize = 32;

static INIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum SetupCommand {
    /// Initialize user config and SQLite state directories without overwriting existing files.
    Init {
        /// Default local loopback UI port recorded in a newly created config.toml.
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// Print planned actions without writing files or creating directories.
        #[arg(long)]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Install or update an always-on user service (systemd --user on Linux, launchd on macOS).
    Service {
        /// Local loopback TCP port for `imp ui` (defaults to [ui].port in config.toml or 7700).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// Path to the `imp` executable to supervise (defaults to the running binary).
        #[arg(long = "imp-bin", value_name = "PATH")]
        imp_bin: Option<PathBuf>,
        /// Print the generated service definition and commands without modifying the host.
        #[arg(long)]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Expose loopback `imp ui` over private Tailscale HTTPS (`tailscale serve`).
    Tailscale {
        /// Local loopback TCP port forwarded by `tailscale serve` (defaults to [ui].port or 7700).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// Print the planned `tailscale serve` configuration without modifying Tailscale state.
        #[arg(long)]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

/// Target operating system for user-service and Tailscale guidance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServicePlatform {
    Linux,
    MacOs,
}

impl ServicePlatform {
    pub fn detect() -> Result<Self, String> {
        if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else if cfg!(target_os = "macos") {
            Ok(Self::MacOs)
        } else {
            Err(format!(
                "unsupported operating system '{}' (supported: linux, macos)",
                std::env::consts::OS
            ))
        }
    }

    pub fn service_manager(self) -> &'static str {
        match self {
            Self::Linux => "systemd",
            Self::MacOs => "launchd",
        }
    }
}

/// Isolated host environment for deterministic, race-free execution and testing.
#[derive(Debug, Clone)]
pub struct SetupEnv {
    pub platform: ServicePlatform,
    pub home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_state_home: Option<PathBuf>,
    pub path: Option<OsString>,
    pub cwd: PathBuf,
    pub euid: u32,
    /// True when `IMP_UI_TOKEN` or `IMP_UI_AUTH_TOKEN` is set to a non-empty value
    /// (tracks presence only so secret values are never retained in setup state).
    pub has_env_ui_token: bool,
}

impl SetupEnv {
    pub fn from_process() -> Result<Self, String> {
        let non_empty_path = |key: &str| {
            std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
        };
        let has_env_ui_token =
            std::env::var("IMP_UI_AUTH_TOKEN").ok().is_some_and(|v| !v.trim().is_empty());
        let cwd = std::env::current_dir()
            .map_err(|e| format!("failed to determine current directory: {e}"))?;
        let platform = ServicePlatform::detect()?;
        let euid = detect_euid(platform)?;
        Ok(Self {
            platform,
            home: non_empty_path("HOME"),
            xdg_config_home: non_empty_path("XDG_CONFIG_HOME"),
            xdg_state_home: non_empty_path("XDG_STATE_HOME"),
            path: std::env::var_os("PATH"),
            cwd,
            euid,
            has_env_ui_token,
        })
    }

    fn require_home(&self, context: &str) -> Result<&Path, String> {
        self.home
            .as_deref()
            .ok_or_else(|| format!("HOME is unset; cannot determine {context}"))
    }

    /// Matches `impromptu_core::config::default_config_path()`: `XDG_CONFIG_HOME` when set,
    /// otherwise `~/Library/Application Support` on macOS and `~/.config` on Linux.
    fn config_base_dir(&self) -> Result<PathBuf, String> {
        if let Some(ref xdg) = self.xdg_config_home {
            return Ok(self.absolutize(xdg));
        }
        let home = self.require_home("config directory")?;
        let rel = match self.platform {
            ServicePlatform::MacOs => "Library/Application Support",
            ServicePlatform::Linux => ".config",
        };
        Ok(self.absolutize(&home.join(rel)))
    }

    fn state_base_dir(&self) -> Result<PathBuf, String> {
        if let Some(ref xdg) = self.xdg_state_home {
            return Ok(self.absolutize(xdg));
        }
        Ok(self.absolutize(&self.require_home("state directory")?.join(".local/state")))
    }

    fn absolutize(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    fn expand_tilde(&self, raw: &str) -> PathBuf {
        if raw == "~" {
            if let Some(ref home) = self.home {
                return home.clone();
            }
        } else if let Some(rest) = raw.strip_prefix("~/") {
            if let Some(ref home) = self.home {
                return home.join(rest);
            }
        }
        PathBuf::from(raw)
    }

    fn find_executable(&self, name: &str) -> Option<PathBuf> {
        let path_var = self.path.as_deref()?;
        std::env::split_paths(path_var)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(name))
            .find(|cand| is_executable_file(cand))
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        if let Some(ref home) = self.home {
            cmd.env("HOME", home);
        }
        if let Some(ref xdg) = self.xdg_config_home {
            cmd.env("XDG_CONFIG_HOME", xdg);
        }
        if let Some(ref xdg) = self.xdg_state_home {
            cmd.env("XDG_STATE_HOME", xdg);
        }
        if let Some(ref path) = self.path {
            cmd.env("PATH", path);
        } else {
            cmd.env_remove("PATH");
        }
        cmd
    }
}

#[derive(Debug, Clone, Default)]
pub struct InitOpts {
    pub config: Option<PathBuf>,
    pub store: Option<PathBuf>,
    pub port: Option<u16>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitReport {
    pub dry_run: bool,
    pub config_dir: PathBuf,
    pub config_path: PathBuf,
    pub config_created: bool,
    pub state_dir: PathBuf,
    pub store_path: PathBuf,
    pub store_existed: bool,
    pub port: u16,
}

#[derive(Debug, Clone, Default)]
pub struct ServiceOpts {
    pub config: Option<PathBuf>,
    pub store: Option<PathBuf>,
    pub port: Option<u16>,
    pub imp_bin: Option<PathBuf>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceReport {
    pub dry_run: bool,
    pub platform: ServicePlatform,
    pub manager: &'static str,
    pub service_name: String,
    pub unit_path: PathBuf,
    pub unit_changed: bool,
    pub unit_content: String,
    pub imp_bin: PathBuf,
    pub config_path: PathBuf,
    pub config_created: bool,
    pub store_path: PathBuf,
    pub listen_url: String,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TailscaleOpts {
    pub config: Option<PathBuf>,
    pub store: Option<PathBuf>,
    pub port: Option<u16>,
    pub dry_run: bool,
}

/// Summary of `imp setup tailscale`. Never contains raw secret values; `updated_keys` lists
/// dotted TOML key names only (e.g. `"ui.auth_token"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailscaleReport {
    pub dry_run: bool,
    pub target_url: String,
    pub https_url: String,
    pub command: String,
    pub config_path: PathBuf,
    pub config_updated: bool,
    pub updated_keys: Vec<String>,
    pub auth_token_generated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Default)]
struct ExistingConfigHints {
    store_path: Option<String>,
    ui_port: Option<u16>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleStatus {
    #[serde(default)]
    backend_state: String,
    #[serde(rename = "Self", default)]
    self_node: Option<TailscaleSelfNode>,
    #[serde(default)]
    current_tailnet: Option<TailscaleTailnet>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleSelfNode {
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(default)]
    host_name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleTailnet {
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: String,
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns_enabled: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailscaleBackendState<'a> {
    Running,
    NeedsLogin,
    NoState,
    NeedsMachineAuth,
    Stopped,
    Other(&'a str),
}

impl<'a> TailscaleBackendState<'a> {
    fn parse(raw: &'a str) -> Self {
        match raw.trim() {
            "Running" => Self::Running,
            "NeedsLogin" => Self::NeedsLogin,
            "NoState" => Self::NoState,
            "NeedsMachineAuth" => Self::NeedsMachineAuth,
            "Stopped" => Self::Stopped,
            other => Self::Other(other),
        }
    }
}

fn detect_euid(platform: ServicePlatform) -> Result<u32, String> {
    if platform != ServicePlatform::MacOs {
        return Ok(0);
    }
    let id_bin = if Path::new("/usr/bin/id").is_file() { "/usr/bin/id" } else { "id" };
    let out = Command::new(id_bin)
        .arg("-u")
        .output()
        .map_err(|e| format!("failed to run `{id_bin} -u` to resolve launchd domain: {e}"))?;
    if !out.status.success() {
        return Err(format!("`{id_bin} -u` failed with status {}", out.status));
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u32>()
        .map_err(|e| format!("failed to parse effective UID from `{id_bin} -u`: {e}"))
}

fn validate_port(port: u16) -> Result<u16, String> {
    if port == 0 {
        return Err("port must be between 1 and 65535".into());
    }
    Ok(port)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn path_exists_or_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn read_existing_hints(cfg_path: &Path) -> Result<Option<ExistingConfigHints>, String> {
    let raw = match fs::read_to_string(cfg_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to read config {}: {e}", cfg_path.display())),
    };
    let doc: toml::Value = toml::from_str(&raw)
        .map_err(|e| format!("failed to parse config {}: {e}", cfg_path.display()))?;
    let store_path = match doc.get("store").and_then(|s| s.get("path")) {
        None => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| {
                    format!("invalid [store].path in {}: expected string", cfg_path.display())
                })?
                .to_string(),
        ),
    };
    let ui_port = match doc.get("ui").and_then(|u| u.get("port")) {
        None => None,
        Some(v) => {
            let p = v
                .as_integer()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| {
                    format!(
                        "invalid [ui].port in {}: expected integer in 1..=65535",
                        cfg_path.display()
                    )
                })?;
            Some(p)
        }
    };
    Ok(Some(ExistingConfigHints { store_path, ui_port }))
}

fn resolve_config_file(env: &SetupEnv, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(env.absolutize(p));
    }
    Ok(env.config_base_dir()?.join("impromptu/config.toml"))
}

fn resolve_store_file(
    env: &SetupEnv,
    explicit: Option<&Path>,
    hints: Option<&ExistingConfigHints>,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        let raw = p.to_string_lossy();
        if is_memory_target(&raw) || is_remote_store_target(&raw) {
            return Err(format!(
                "local setup requires a filesystem SQLite store path, got '{raw}'"
            ));
        }
        return Ok(env.absolutize(p));
    }
    if let Some(cfg_store) = hints
        .and_then(|h| h.store_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_memory_target(cfg_store) && !is_remote_store_target(cfg_store) {
            return Ok(env.absolutize(&env.expand_tilde(cfg_store)));
        }
    }
    Ok(env.state_base_dir()?.join("impromptu/store.db"))
}

fn resolve_effective_port(explicit: Option<u16>, hints: Option<&ExistingConfigHints>) -> Result<u16, String> {
    let port = explicit
        .or_else(|| hints.and_then(|h| h.ui_port))
        .unwrap_or(DEFAULT_LOCAL_PORT);
    validate_port(port)
}

fn path_to_utf8<'a>(path: &'a Path, label: &str) -> Result<&'a str, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("{label} path is not valid UTF-8: {}", path.display()))?;
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("{label} path must not contain control characters"));
    }
    Ok(s)
}

fn render_starter_config(store_path: &Path, port: u16) -> Result<String, String> {
    let store_str = path_to_utf8(store_path, "store")?;
    let store_toml = toml::Value::String(store_str.to_string()).to_string();
    Ok(format!(
        "# Impromptu local configuration.\n\
         # Edit directly or re-run `imp setup` safely (existing files are never overwritten).\n\
         \n\
         [store]\n\
         path = {store_toml}\n\
         \n\
         [ui]\n\
         bind = \"{LOOPBACK_BIND}\"\n\
         port = {port}\n\
         # For private Tailscale HTTPS + mobile/PWA pairing, run `imp setup tailscale`\n\
         # (populates auth_token, device_auth, public_url, and trusted_proxies).\n"
    ))
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    let existed = dir.exists();
    fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = existed;
    Ok(())
}

/// Atomically creates `path` with mode `0600` only if absent, never overwriting existing files.
fn write_new_file_no_clobber(path: &Path, content: &[u8]) -> Result<bool, String> {
    if path_exists_or_symlink(path) {
        return Ok(false);
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("config path has no parent directory: {}", path.display()))?;
    ensure_private_dir(parent)?;

    let name = path.file_name().and_then(OsStr::to_str).unwrap_or("config.toml");
    let seq = INIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.init.{}.{seq}", std::process::id()));

    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open
        .open(&tmp)
        .map_err(|e| format!("failed to stage {}: {e}", path.display()))?;
    if let Err(e) = file.write_all(content).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", path.display()));
    }
    drop(file);

    // `hard_link` publishes the fully written file atomically while failing with `AlreadyExists`
    // if another file appeared concurrently, so an existing config is never clobbered.
    let link_res = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match link_res {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => {
            let mut direct = fs::OpenOptions::new();
            direct.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                direct.mode(0o600);
            }
            match direct.open(path) {
                Ok(mut f) => {
                    f.write_all(content).and_then(|()| f.sync_all()).map_err(|e| {
                        let _ = fs::remove_file(path);
                        format!("failed to write {}: {e}", path.display())
                    })?;
                    Ok(true)
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(format!("failed to create {}: {e}", path.display())),
            }
        }
    }
}

pub fn setup_init(env: &SetupEnv, opts: &InitOpts) -> Result<InitReport, String> {
    let config_path = resolve_config_file(env, opts.config.as_deref())?;
    let hints = read_existing_hints(&config_path)?;
    let port = resolve_effective_port(opts.port, hints.as_ref())?;
    let store_path = resolve_store_file(env, opts.store.as_deref(), hints.as_ref())?;
    let config_dir = config_path
        .parent()
        .ok_or_else(|| format!("invalid config path: {}", config_path.display()))?
        .to_path_buf();
    let state_dir = store_path
        .parent()
        .ok_or_else(|| format!("invalid store path: {}", store_path.display()))?
        .to_path_buf();
    let config_exists = path_exists_or_symlink(&config_path);
    let store_existed = path_exists_or_symlink(&store_path);
    let starter = render_starter_config(&store_path, port)?;

    if opts.dry_run {
        return Ok(InitReport {
            dry_run: true,
            config_dir,
            config_path,
            config_created: !config_exists,
            state_dir,
            store_path,
            store_existed,
            port,
        });
    }

    ensure_private_dir(&config_dir)?;
    ensure_private_dir(&state_dir)?;
    let config_created = if config_exists {
        false
    } else {
        write_new_file_no_clobber(&config_path, starter.as_bytes())?
    };

    Ok(InitReport {
        dry_run: false,
        config_dir,
        config_path,
        config_created,
        state_dir,
        store_path,
        store_existed,
        port,
    })
}

fn escape_systemd_specifiers(raw: &str) -> String {
    raw.replace('%', "%%")
}

fn format_systemd_arg(raw: &str) -> String {
    let is_plain = !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':'));
    if is_plain {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len() + 4);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("$$"),
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn format_systemd_env(key: &str, val: &str) -> String {
    let mut escaped = String::with_capacity(val.len());
    for ch in val.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '%' => escaped.push_str("%%"),
            other => escaped.push(other),
        }
    }
    format!("Environment=\"{key}={escaped}\"")
}

fn service_path_env(platform: ServicePlatform, imp_bin: &Path) -> String {
    let base = match platform {
        ServicePlatform::Linux => "/usr/local/bin:/usr/bin:/bin",
        ServicePlatform::MacOs => "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
    };
    match imp_bin.parent().and_then(Path::to_str) {
        Some(dir) if !dir.is_empty() && !dir.contains(':') => format!("{dir}:{base}"),
        _ => base.to_string(),
    }
}

pub fn render_systemd_unit(
    imp_bin: &Path,
    config_path: &Path,
    store_path: &Path,
    state_dir: &Path,
    home: &Path,
    port: u16,
) -> Result<String, String> {
    let bin_s = path_to_utf8(imp_bin, "imp binary")?;
    let cfg_s = path_to_utf8(config_path, "config")?;
    let store_s = path_to_utf8(store_path, "store")?;
    let state_s = path_to_utf8(state_dir, "state directory")?;
    let home_s = path_to_utf8(home, "HOME")?;
    if state_s.ends_with(char::is_whitespace) {
        return Err(format!("state directory must not end with whitespace: {state_s}"));
    }
    let path_s = service_path_env(ServicePlatform::Linux, imp_bin);
    let exec_start = [
        format_systemd_arg(bin_s),
        "ui".to_string(),
        "--config".to_string(),
        format_systemd_arg(cfg_s),
        "--store".to_string(),
        format_systemd_arg(store_s),
        "--bind".to_string(),
        LOOPBACK_BIND.to_string(),
        "--port".to_string(),
        port.to_string(),
    ]
    .join(" ");
    let work_dir = escape_systemd_specifiers(state_s);
    let env_home = format_systemd_env("HOME", home_s);
    let env_path = format_systemd_env("PATH", &path_s);

    Ok(format!(
        "# Managed by `imp setup service` (re-run safely to update).\n\
         [Unit]\n\
         Description=Impromptu local server (embedded UI and SQLite Store)\n\
         After=network.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec_start}\n\
         WorkingDirectory={work_dir}\n\
         {env_home}\n\
         {env_path}\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         KillMode=control-group\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    ))
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

pub fn render_launchd_plist(
    imp_bin: &Path,
    config_path: &Path,
    store_path: &Path,
    state_dir: &Path,
    home: &Path,
    port: u16,
) -> Result<String, String> {
    let bin_s = escape_xml(path_to_utf8(imp_bin, "imp binary")?);
    let cfg_s = escape_xml(path_to_utf8(config_path, "config")?);
    let store_s = escape_xml(path_to_utf8(store_path, "store")?);
    let state_s = escape_xml(path_to_utf8(state_dir, "state directory")?);
    let home_s = escape_xml(path_to_utf8(home, "HOME")?);
    let log_dir = state_dir.join("logs");
    let out_log = escape_xml(path_to_utf8(&log_dir.join("impromptu.out.log"), "stdout log")?);
    let err_log = escape_xml(path_to_utf8(&log_dir.join("impromptu.err.log"), "stderr log")?);
    let path_s = escape_xml(&service_path_env(ServicePlatform::MacOs, imp_bin));

    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin_s}</string>
    <string>ui</string>
    <string>--config</string>
    <string>{cfg_s}</string>
    <string>--store</string>
    <string>{store_s}</string>
    <string>--bind</string>
    <string>{LOOPBACK_BIND}</string>
    <string>--port</string>
    <string>{port}</string>
  </array>
  <key>WorkingDirectory</key>
  <string>{state_s}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>HOME</key>
    <string>{home_s}</string>
    <key>PATH</key>
    <string>{path_s}</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ProcessType</key>
  <string>Background</string>
  <key>StandardOutPath</key>
  <string>{out_log}</string>
  <key>StandardErrorPath</key>
  <string>{err_log}</string>
</dict>
</plist>
"#
    ))
}

fn resolve_imp_binary(env: &SetupEnv, explicit: Option<&Path>, dry_run: bool) -> Result<PathBuf, String> {
    let bin = match explicit {
        Some(p) => env.absolutize(p),
        None => std::env::current_exe()
            .map_err(|e| format!("failed to locate running imp executable: {e}"))?,
    };
    if !dry_run && !is_executable_file(&bin) {
        return Err(format!(
            "imp binary does not exist or is not executable: {}",
            bin.display()
        ));
    }
    Ok(bin)
}

fn summarize_output(stdout: &[u8], stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr);
    let out = String::from_utf8_lossy(stdout);
    let combined = if !err.trim().is_empty() { err.trim() } else { out.trim() };
    combined
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join(" | ")
}

fn run_checked(env: &SetupEnv, bin: &Path, args: &[&str], hint: &str) -> Result<(), String> {
    let out = env
        .command(bin)
        .args(args)
        .output()
        .map_err(|e| format!("failed to execute '{} {}': {e}. {hint}", bin.display(), args.join(" ")))?;
    if out.status.success() {
        return Ok(());
    }
    let detail = summarize_output(&out.stdout, &out.stderr);
    let suffix = if detail.is_empty() {
        format!("exit status {}", out.status)
    } else {
        detail
    };
    Err(format!(
        "'{} {}' failed ({suffix}). {hint}",
        bin.file_name().and_then(OsStr::to_str).unwrap_or("command"),
        args.join(" ")
    ))
}

/// Writes `content` to `path` only when absent or changed; returns `(existed, changed)`.
fn sync_file_if_changed(path: &Path, content: &str) -> Result<(bool, bool), String> {
    match fs::read_to_string(path) {
        Ok(existing) if existing == content => Ok((true, false)),
        Ok(_) => {
            write_file_atomic(path, content.as_bytes())?;
            Ok((true, true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            write_file_atomic(path, content.as_bytes())?;
            Ok((false, true))
        }
        Err(e) => Err(format!("failed to read {}: {e}", path.display())),
    }
}

pub fn setup_service(env: &SetupEnv, opts: &ServiceOpts) -> Result<ServiceReport, String> {
    let home = env.require_home("user service directory")?.to_path_buf();
    let imp_bin = resolve_imp_binary(env, opts.imp_bin.as_deref(), opts.dry_run)?;
    let init = setup_init(
        env,
        &InitOpts {
            config: opts.config.clone(),
            store: opts.store.clone(),
            port: opts.port,
            dry_run: opts.dry_run,
        },
    )?;

    let (service_name, unit_path, unit_content) = match env.platform {
        ServicePlatform::Linux => {
            let path = env.config_base_dir()?.join("systemd/user").join(SYSTEMD_UNIT_NAME);
            let content = render_systemd_unit(
                &imp_bin,
                &init.config_path,
                &init.store_path,
                &init.state_dir,
                &home,
                init.port,
            )?;
            (SYSTEMD_UNIT_NAME.to_string(), path, content)
        }
        ServicePlatform::MacOs => {
            let path = env.absolutize(&home.join("Library/LaunchAgents").join(LAUNCHD_PLIST_NAME));
            let content = render_launchd_plist(
                &imp_bin,
                &init.config_path,
                &init.store_path,
                &init.state_dir,
                &home,
                init.port,
            )?;
            (LAUNCHD_LABEL.to_string(), path, content)
        }
    };

    let listen_url = format!("http://{LOOPBACK_BIND}:{}", init.port);
    if opts.dry_run {
        let would_change = fs::read_to_string(&unit_path).map(|c| c != unit_content).unwrap_or(true);
        let commands = match env.platform {
            ServicePlatform::Linux => vec![
                "systemctl --user daemon-reload".to_string(),
                format!("systemctl --user enable --now {SYSTEMD_UNIT_NAME}"),
            ],
            ServicePlatform::MacOs => vec![format!(
                "launchctl bootstrap gui/{} {}",
                env.euid,
                unit_path.display()
            )],
        };
        return Ok(ServiceReport {
            dry_run: true,
            platform: env.platform,
            manager: env.platform.service_manager(),
            service_name,
            unit_path,
            unit_changed: would_change,
            unit_content,
            imp_bin,
            config_path: init.config_path,
            config_created: init.config_created,
            store_path: init.store_path,
            listen_url,
            commands,
        });
    }

    let (existed, unit_changed) = sync_file_if_changed(&unit_path, &unit_content)?;
    let mut commands = Vec::new();

    match env.platform {
        ServicePlatform::Linux => {
            let manual = format!(
                "Unit file written to {}. Start manually with: systemctl --user daemon-reload && systemctl --user enable --now {SYSTEMD_UNIT_NAME}",
                unit_path.display()
            );
            let systemctl = env.find_executable("systemctl").ok_or_else(|| {
                format!("systemctl was not found in PATH. {manual}")
            })?;
            run_checked(env, &systemctl, &["--user", "daemon-reload"], &manual)?;
            commands.push("systemctl --user daemon-reload".to_string());
            run_checked(env, &systemctl, &["--user", "enable", "--now", SYSTEMD_UNIT_NAME], &manual)?;
            commands.push(format!("systemctl --user enable --now {SYSTEMD_UNIT_NAME}"));
            if existed && unit_changed {
                run_checked(env, &systemctl, &["--user", "restart", SYSTEMD_UNIT_NAME], &manual)?;
                commands.push(format!("systemctl --user restart {SYSTEMD_UNIT_NAME}"));
            }
        }
        ServicePlatform::MacOs => {
            ensure_private_dir(&init.state_dir.join("logs"))?;
            let domain = format!("gui/{}", env.euid);
            let service_target = format!("{domain}/{LAUNCHD_LABEL}");
            let plist_s = path_to_utf8(&unit_path, "LaunchAgent plist")?;
            let manual = format!(
                "LaunchAgent written to {plist_s}. Load manually with: launchctl bootstrap {domain} {plist_s}"
            );
            let launchctl = env.find_executable("launchctl").ok_or_else(|| {
                format!("launchctl was not found in PATH. {manual}")
            })?;
            let already_loaded = env
                .command(&launchctl)
                .args(["print", &service_target])
                .output()
                .is_ok_and(|o| o.status.success());
            if already_loaded && unit_changed {
                let _ = env.command(&launchctl).args(["bootout", &domain, plist_s]).output();
                commands.push(format!("launchctl bootout {domain} {plist_s}"));
                run_checked(env, &launchctl, &["bootstrap", &domain, plist_s], &manual)?;
                commands.push(format!("launchctl bootstrap {domain} {plist_s}"));
            } else if !already_loaded {
                run_checked(env, &launchctl, &["bootstrap", &domain, plist_s], &manual)?;
                commands.push(format!("launchctl bootstrap {domain} {plist_s}"));
            }
        }
    }

    Ok(ServiceReport {
        dry_run: false,
        platform: env.platform,
        manager: env.platform.service_manager(),
        service_name,
        unit_path,
        unit_changed,
        unit_content,
        imp_bin,
        config_path: init.config_path,
        config_created: init.config_created,
        store_path: init.store_path,
        listen_url,
        commands,
    })
}

fn is_valid_dns_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn extract_tailscale_dns_name(status: &TailscaleStatus) -> Option<String> {
    let self_node = status.self_node.as_ref()?;
    let primary = self_node.dns_name.trim().trim_end_matches('.').to_ascii_lowercase();
    if is_valid_dns_hostname(&primary) {
        return Some(primary);
    }
    let host = self_node.host_name.trim().trim_matches('.');
    let suffix = status
        .current_tailnet
        .as_ref()
        .map(|t| t.magic_dns_suffix.trim().trim_matches('.'))
        .unwrap_or("");
    if !host.is_empty() && !suffix.is_empty() {
        let joined = format!("{host}.{suffix}").to_ascii_lowercase();
        if is_valid_dns_hostname(&joined) {
            return Some(joined);
        }
    }
    None
}

fn tailscale_missing_error(platform: ServicePlatform, port: u16) -> String {
    match platform {
        ServicePlatform::MacOs => format!(
            "tailscale CLI was not found in PATH. Install Tailscale from https://tailscale.com/download/mac \
             (or run 'brew install --cask tailscale' and enable the CLI in Tailscale settings), \
             authenticate with 'tailscale up', then re-run 'imp setup tailscale --port {port}'."
        ),
        ServicePlatform::Linux => format!(
            "tailscale CLI was not found in PATH. Install Tailscale from https://tailscale.com/download/linux \
             using your distribution's package repository, start and authenticate with \
             'sudo systemctl enable --now tailscaled && sudo tailscale up', \
             then re-run 'imp setup tailscale --port {port}'."
        ),
    }
}

fn tailscale_up_cmd(platform: ServicePlatform) -> &'static str {
    match platform {
        ServicePlatform::MacOs => "tailscale up",
        ServicePlatform::Linux => "sudo tailscale up",
    }
}

fn query_tailscale_status(
    env: &SetupEnv,
    tailscale_bin: &Path,
    port: u16,
) -> Result<(String, Option<String>), String> {
    let up_cmd = tailscale_up_cmd(env.platform);
    let out = env
        .command(tailscale_bin)
        .args(["status", "--json"])
        .output()
        .map_err(|e| format!("failed to run 'tailscale status --json': {e}"))?;
    if !out.status.success() {
        let detail = summarize_output(&out.stdout, &out.stderr);
        let daemon_hint = match env.platform {
            ServicePlatform::MacOs => {
                "Open Tailscale.app (or start tailscaled) and authenticate with 'tailscale up'"
            }
            ServicePlatform::Linux => {
                "Start tailscaled with 'sudo systemctl enable --now tailscaled' and authenticate with 'sudo tailscale up'"
            }
        };
        let suffix = if detail.is_empty() {
            format!("exit status {}", out.status)
        } else {
            detail
        };
        return Err(format!(
            "Tailscale is unavailable or not logged in ({suffix}). {daemon_hint}, \
             then re-run 'imp setup tailscale --port {port}'."
        ));
    }

    let status: TailscaleStatus = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "failed to parse 'tailscale status --json' output ({e}). \
             Check 'tailscale status', run '{up_cmd}' if needed, and retry."
        )
    })?;

    match TailscaleBackendState::parse(&status.backend_state) {
        TailscaleBackendState::Running => {}
        TailscaleBackendState::NeedsLogin | TailscaleBackendState::NoState => {
            return Err(format!(
                "Tailscale is installed but not logged in (state: {}). \
                 Run '{up_cmd}' to authenticate, then re-run 'imp setup tailscale --port {port}'.",
                status.backend_state.trim()
            ));
        }
        TailscaleBackendState::Stopped => {
            return Err(format!(
                "Tailscale is currently stopped. Run '{up_cmd}' to connect, \
                 then re-run 'imp setup tailscale --port {port}'."
            ));
        }
        TailscaleBackendState::NeedsMachineAuth => {
            return Err(format!(
                "Tailscale device requires admin approval (state: NeedsMachineAuth). \
                 Approve this machine at https://login.tailscale.com/admin/machines, \
                 then re-run 'imp setup tailscale --port {port}'."
            ));
        }
        TailscaleBackendState::Other(state) => {
            let label = if state.is_empty() { "unknown" } else { state };
            return Err(format!(
                "Tailscale is not ready (state: {label}). Run '{up_cmd}' and check 'tailscale status', \
                 then re-run 'imp setup tailscale --port {port}'."
            ));
        }
    }

    let dns_name = extract_tailscale_dns_name(&status).ok_or_else(|| {
        format!(
            "Tailscale is connected, but no MagicDNS hostname (Self.DNSName) was reported. \
             Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns, \
             then re-run 'imp setup tailscale --port {port}'."
        )
    })?;

    let warning = (status
        .current_tailnet
        .as_ref()
        .and_then(|t| t.magic_dns_enabled)
        == Some(false))
    .then(|| {
        "MagicDNS appears disabled on this tailnet; enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns if HTTPS provisioning fails.".to_string()
    });

    Ok((format!("https://{dns_name}"), warning))
}

fn generate_auth_token_hex() -> Result<String, String> {
    let mut buf = [0u8; AUTH_TOKEN_BYTES];
    let mut rng = fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom to generate [ui].auth_token: {e}"))?;
    rng.read_exact(&mut buf)
        .map_err(|e| format!("failed to read OS CSPRNG bytes for [ui].auth_token: {e}"))?;
    if buf.iter().all(|&b| b == 0) {
        return Err("OS CSPRNG returned all-zero bytes for [ui].auth_token".into());
    }
    Ok(hex::encode(buf))
}

/// Atomically writes `path` via a sibling `0600` temp file + rename so secrets in `config.toml`
/// are never readable by group/other, even when hardening an existing file with looser mode.
fn write_private_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to overwrite symlinked config file: {}",
                path.display()
            ));
        }
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("config path has no parent directory: {}", path.display()))?;
    ensure_private_dir(parent)?;

    let name = path.file_name().and_then(OsStr::to_str).unwrap_or("config.toml");
    let seq = INIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.setup.{}.{seq}", std::process::id()));

    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open
        .open(&tmp)
        .map_err(|e| format!("failed to stage {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = file.set_permissions(fs::Permissions::from_mode(0o600)) {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(format!("failed to set 0600 mode on {}: {e}", path.display()));
        }
    }
    if let Err(e) = file.write_all(content).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", path.display()));
    }
    drop(file);

    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to publish {}: {e}", path.display()));
    }
    Ok(())
}

struct TailscaleConfigOutcome {
    config_updated: bool,
    updated_keys: Vec<String>,
    auth_token_generated: bool,
    note: Option<String>,
}

/// Ensures `config.toml` exists (`0600`) and populates any missing `[ui]` Tailscale HTTPS +
/// authentication keys without altering existing user keys, formatting, or comments.
fn ensure_tailscale_ui_config(
    env: &SetupEnv,
    config_path: &Path,
    explicit_store: Option<&Path>,
    hints: Option<&ExistingConfigHints>,
    port: u16,
    concrete_https_url: Option<&str>,
    dry_run: bool,
) -> Result<TailscaleConfigOutcome, String> {
    let mut created = false;
    let mut new_state_dir: Option<PathBuf> = None;
    let raw = match fs::read_to_string(config_path) {
        Ok(existing) => existing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            created = true;
            let store_path = match resolve_store_file(env, explicit_store, hints) {
                Ok(p) => p,
                Err(_) if explicit_store.is_none() => config_path
                    .parent()
                    .ok_or_else(|| format!("invalid config path: {}", config_path.display()))?
                    .join("store.db"),
                Err(e) => return Err(e),
            };
            new_state_dir = store_path.parent().map(Path::to_path_buf);
            render_starter_config(&store_path, port)?
        }
        Err(e) => return Err(format!("failed to read config {}: {e}", config_path.display())),
    };

    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("failed to parse config {}: {e}", config_path.display()))?;
    if !doc.contains_key("ui") {
        doc.insert("ui", toml_edit::table());
    }
    let ui = doc
        .get_mut("ui")
        .and_then(toml_edit::Item::as_table_like_mut)
        .ok_or_else(|| format!("invalid [ui] in {}: expected table", config_path.display()))?;

    let mut updated_keys = Vec::new();
    let mut auth_token_generated = false;
    let mut note = None;

    if !ui.contains_key("trusted_proxies") {
        let mut proxies = toml_edit::Array::new();
        for cidr in LOOPBACK_TRUSTED_PROXIES {
            proxies.push(cidr);
        }
        ui.insert("trusted_proxies", toml_edit::value(proxies));
        updated_keys.push("ui.trusted_proxies".to_string());
    }

    if !ui.contains_key("public_url") {
        if let Some(url) = concrete_https_url {
            ui.insert("public_url", toml_edit::value(url));
            updated_keys.push("ui.public_url".to_string());
        }
    }

    let allow_unauthenticated = match ui.get("allow_unauthenticated") {
        None => false,
        Some(item) => item.as_bool().ok_or_else(|| {
            format!(
                "invalid [ui].allow_unauthenticated in {}: expected boolean",
                config_path.display()
            )
        })?,
    };

    if allow_unauthenticated {
        note = Some(
            "[ui].allow_unauthenticated is true; skipped device_auth and auth_token (any peer on your tailnet can access this server without signing in)."
                .to_string(),
        );
    } else {
        if !ui.contains_key("device_auth") {
            ui.insert("device_auth", toml_edit::value(true));
            updated_keys.push("ui.device_auth".to_string());
        }
        match ui.get("auth_token") {
            Some(item) => {
                if item.as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err(format!(
                        "invalid [ui].auth_token in {}: expected non-empty string",
                        config_path.display()
                    ));
                }
            }
            None if env.has_env_ui_token => {
                note = Some(
                    "IMP_UI_TOKEN/IMP_UI_AUTH_TOKEN is set in the environment; left [ui].auth_token unset on disk (ensure any background service also receives that variable or set [ui].auth_token in config.toml)."
                        .to_string(),
                );
            }
            None => {
                if !dry_run {
                    let token = generate_auth_token_hex()?;
                    ui.insert("auth_token", toml_edit::value(token));
                }
                auth_token_generated = true;
                updated_keys.push("ui.auth_token".to_string());
            }
        }
    }

    let config_updated = created || !updated_keys.is_empty();
    if !dry_run {
        if config_updated {
            if let Some(ref state_dir) = new_state_dir {
                ensure_private_dir(state_dir)?;
            }
            write_private_file_atomic(config_path, doc.to_string().as_bytes())?;
        } else if let Ok(meta) = fs::symlink_metadata(config_path) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to chmod symlinked config file: {}",
                    config_path.display()
                ));
            }
            #[cfg(unix)]
            if meta.is_file() {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(config_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
                    format!("failed to set 0600 mode on {}: {e}", config_path.display())
                })?;
            }
        }
    }

    Ok(TailscaleConfigOutcome {
        config_updated,
        updated_keys,
        auth_token_generated,
        note,
    })
}

fn merge_warnings(primary: Option<String>, secondary: Option<String>) -> Option<String> {
    match (primary, secondary) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub fn setup_tailscale(env: &SetupEnv, opts: &TailscaleOpts) -> Result<TailscaleReport, String> {
    let config_path = resolve_config_file(env, opts.config.as_deref())?;
    let hints = read_existing_hints(&config_path)?;
    let port = resolve_effective_port(opts.port, hints.as_ref())?;
    let target_url = format!("http://{LOOPBACK_BIND}:{port}");
    let command = format!("tailscale serve --bg --https=443 {target_url}");

    if opts.dry_run {
        let (https_url, concrete_url, ts_warn) = match env.find_executable("tailscale") {
            Some(bin) => match query_tailscale_status(env, &bin, port) {
                Ok((url, warn)) => (url.clone(), Some(url), warn),
                Err(_) => (PLACEHOLDER_TS_URL.to_string(), None, None),
            },
            None => (PLACEHOLDER_TS_URL.to_string(), None, None),
        };
        let cfg_out = ensure_tailscale_ui_config(
            env,
            &config_path,
            opts.store.as_deref(),
            hints.as_ref(),
            port,
            concrete_url.as_deref(),
            true,
        )?;
        return Ok(TailscaleReport {
            dry_run: true,
            target_url,
            https_url,
            command,
            config_path,
            config_updated: cfg_out.config_updated,
            updated_keys: cfg_out.updated_keys,
            auth_token_generated: cfg_out.auth_token_generated,
            warning: merge_warnings(ts_warn, cfg_out.note),
        });
    }

    let tailscale_bin = env
        .find_executable("tailscale")
        .ok_or_else(|| tailscale_missing_error(env.platform, port))?;
    let (https_url, ts_warn) = query_tailscale_status(env, &tailscale_bin, port)?;

    // Harden `[ui]` auth + trusted-proxy settings (0600) BEFORE opening `tailscale serve`
    // so the tailnet endpoint is never exposed unauthenticated and browser CSRF/cookies work.
    let cfg_out = ensure_tailscale_ui_config(
        env,
        &config_path,
        opts.store.as_deref(),
        hints.as_ref(),
        port,
        Some(&https_url),
        false,
    )?;

    let out = env
        .command(&tailscale_bin)
        .args(["serve", "--bg", "--https=443", &target_url])
        .output()
        .map_err(|e| format!("failed to run '{command}': {e}"))?;
    if !out.status.success() {
        let detail = summarize_output(&out.stdout, &out.stderr);
        let lower = detail.to_ascii_lowercase();
        let extra = if env.platform == ServicePlatform::Linux
            && (lower.contains("access denied")
                || lower.contains("permission denied")
                || lower.contains("operator"))
        {
            " Grant your user Tailscale operator access with 'sudo tailscale set --operator=\"$USER\"' (or run the command with sudo) and retry."
        } else if lower.contains("https") || lower.contains("serve is not enabled") || lower.contains("login.tailscale.com") {
            " Enable MagicDNS and HTTPS Certificates in https://login.tailscale.com/admin/dns (or visit the Tailscale approval URL above) and retry."
        } else {
            ""
        };
        let suffix = if detail.is_empty() {
            format!("exit status {}", out.status)
        } else {
            detail
        };
        return Err(format!("'{command}' failed ({suffix}).{extra}"));
    }

    Ok(TailscaleReport {
        dry_run: false,
        target_url,
        https_url,
        command,
        config_path,
        config_updated: cfg_out.config_updated,
        updated_keys: cfg_out.updated_keys,
        auth_token_generated: cfg_out.auth_token_generated,
        warning: merge_warnings(ts_warn, cfg_out.note),
    })
}

fn print_json<T: Serialize>(value: &T) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|e| e.to_string())?
    );
    Ok(())
}

pub fn run_setup_command(
    cmd: &SetupCommand,
    cfg: Option<&Path>,
    store: Option<&Path>,
    fmt: OutputFormat,
    ui_env_auth_token: bool,
) -> Result<(), String> {
    let mut env = SetupEnv::from_process()?;
    env.has_env_ui_token |= ui_env_auth_token;
    match cmd {
        SetupCommand::Init { port, dry_run, json } => {
            let report = setup_init(
                &env,
                &InitOpts {
                    config: cfg.map(Path::to_path_buf),
                    store: store.map(Path::to_path_buf),
                    port: *port,
                    dry_run: *dry_run,
                },
            )?;
            if *json || fmt == OutputFormat::Json {
                return print_json(&report);
            }
            let prefix = if report.dry_run { "[imp-setup] [dry-run]" } else { "[imp-setup]" };
            let cfg_action = if report.config_created {
                if report.dry_run { "would create" } else { "created" }
            } else {
                "preserved existing"
            };
            println!("{prefix} Config ({cfg_action}): {}", report.config_path.display());
            println!("{prefix} State directory: {}", report.state_dir.display());
            if report.store_existed {
                println!("{prefix} SQLite store (preserved existing): {}", report.store_path.display());
            } else {
                println!("{prefix} SQLite store path: {}", report.store_path.display());
            }
            Ok(())
        }
        SetupCommand::Service { port, imp_bin, dry_run, json } => {
            let report = setup_service(
                &env,
                &ServiceOpts {
                    config: cfg.map(Path::to_path_buf),
                    store: store.map(Path::to_path_buf),
                    port: *port,
                    imp_bin: imp_bin.clone(),
                    dry_run: *dry_run,
                },
            )?;
            if *json || fmt == OutputFormat::Json {
                return print_json(&report);
            }
            if report.dry_run {
                println!(
                    "[imp-setup] [dry-run] Service ({}): {}",
                    report.manager,
                    report.unit_path.display()
                );
                println!("[imp-setup] [dry-run] Listening on: {}", report.listen_url);
                for cmd_line in &report.commands {
                    println!("[imp-setup] [dry-run] Would run: {cmd_line}");
                }
                print!("\n{}", report.unit_content);
            } else {
                let state = if report.unit_changed { "installed/updated" } else { "already up-to-date" };
                println!(
                    "[imp-setup] Service {} ({}, {}): {}",
                    report.service_name,
                    report.manager,
                    state,
                    report.unit_path.display()
                );
                println!("[imp-setup] Impromptu UI + SQLite Store listening on {}", report.listen_url);
                if report.platform == ServicePlatform::Linux {
                    println!(
                        "[imp-setup] Tip: on a headless Linux host, run 'loginctl enable-linger \"$USER\"' to keep user services running after logout."
                    );
                }
            }
            Ok(())
        }
        SetupCommand::Tailscale { port, dry_run, json } => {
            let report = setup_tailscale(
                &env,
                &TailscaleOpts {
                    config: cfg.map(Path::to_path_buf),
                    store: store.map(Path::to_path_buf),
                    port: *port,
                    dry_run: *dry_run,
                },
            )?;
            if *json || fmt == OutputFormat::Json {
                return print_json(&report);
            }
            if let Some(ref warn) = report.warning {
                eprintln!("[imp-setup] warning: {warn}");
            }
            if report.dry_run {
                if !report.updated_keys.is_empty() {
                    println!(
                        "[imp-setup] [dry-run] Would configure {} (0600): {}",
                        report.config_path.display(),
                        report.updated_keys.join(", ")
                    );
                } else {
                    println!(
                        "[imp-setup] [dry-run] Config already configured: {}",
                        report.config_path.display()
                    );
                }
                println!("[imp-setup] [dry-run] Would run: {}", report.command);
                println!(
                    "[imp-setup] [dry-run] Tailscale HTTPS URL: {} -> {}",
                    report.https_url, report.target_url
                );
            } else {
                println!(
                    "[imp-setup] Tailscale HTTPS enabled: {} -> {}",
                    report.https_url, report.target_url
                );
                if !report.updated_keys.is_empty() {
                    println!(
                        "[imp-setup] Updated {} (0600): {}",
                        report.config_path.display(),
                        report.updated_keys.join(", ")
                    );
                }
                if report.auth_token_generated {
                    println!(
                        "[imp-setup] Generated [ui].auth_token in {} (0600) — use it to sign in and pair mobile/PWA devices.",
                        report.config_path.display()
                    );
                }
                if report.config_updated {
                    let restart_hint = match env.platform {
                        ServicePlatform::Linux => {
                            format!("systemctl --user restart {SYSTEMD_UNIT_NAME}")
                        }
                        ServicePlatform::MacOs => {
                            format!("launchctl kickstart -k gui/{}/{LAUNCHD_LABEL}", env.euid)
                        }
                    };
                    println!(
                        "[imp-setup] If imp ui is already running, restart it to apply [ui] changes (e.g. '{restart_hint}')."
                    );
                }
                println!("[imp-setup] Disable anytime with: tailscale serve --https=443 off");
            }
            Ok(())
        }
    }
}
