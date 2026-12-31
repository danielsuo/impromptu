//! Idempotent local host setup (`imp setup {init, service, tailscale}`).
//!
//! Keeps core config/state bootstrap separate from strictly opt-in local-hosting
//! add-ons (user-scoped `systemd`/`launchd` service and Tailscale Serve HTTPS).

pub use crate::cli::setup_tailscale::{
    setup_tailscale, setup_tailscale_async, setup_tailscale_off, setup_tailscale_off_async,
    setup_tailscale_status, LinuxInstallPrivilege, TailscaleInstallPlan, TailscaleOffReport,
    TailscaleOpts, TailscaleReport, TailscaleStatusReport, DEFAULT_CERT_READY_RETRY_DELAY,
    DEFAULT_CERT_READY_TIMEOUT, DEFAULT_HTTPS_PORT, DEFAULT_TAILSCALE_INSTALL_URL,
    DEFAULT_TAILSCALE_START_RETRY_DELAY, DEFAULT_TAILSCALE_START_TIMEOUT,
};

use crate::cli::setup_tailscale::run_tailscale_subcommand;
use crate::cli::setup_wizard::{run_guided_setup, GuidedSetupOpts};
use crate::cli::OutputFormat;
use crate::widgets::UiBackend;
use clap::{Args, Subcommand};
use crate::runtime::write_file_atomic;
use impromptu_store::{is_memory_target, is_remote_store_target, redact_store_uri};
use serde::Serialize;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const DEFAULT_LOCAL_PORT: u16 = 7700;
pub const SYSTEMD_UNIT_NAME: &str = "impromptu.service";
pub const LAUNCHD_LABEL: &str = "dev.impromptu.server";
const LAUNCHD_PLIST_NAME: &str = "dev.impromptu.server.plist";

/// Managed OS user-service role (full supervised triad or a standalone `imp <role>` unit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceRole {
    Triad,
    State,
    Ui,
    Agent,
}

impl ServiceRole {
    pub const ALL: [Self; 4] = [Self::Triad, Self::State, Self::Ui, Self::Agent];
    pub const STANDALONE: [Self; 3] = [Self::State, Self::Ui, Self::Agent];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Triad => "triad",
            Self::State => "state",
            Self::Ui => "ui",
            Self::Agent => "agent",
        }
    }

    pub fn systemd_unit_name(self) -> &'static str {
        match self {
            Self::Triad => SYSTEMD_UNIT_NAME,
            Self::State => "impromptu-state.service",
            Self::Ui => "impromptu-ui.service",
            Self::Agent => "impromptu-agent.service",
        }
    }

    pub fn launchd_label(self) -> &'static str {
        match self {
            Self::Triad => LAUNCHD_LABEL,
            Self::State => "dev.impromptu.state",
            Self::Ui => "dev.impromptu.ui",
            Self::Agent => "dev.impromptu.agent",
        }
    }

    fn launchd_plist_name(self) -> &'static str {
        match self {
            Self::Triad => LAUNCHD_PLIST_NAME,
            Self::State => "dev.impromptu.state.plist",
            Self::Ui => "dev.impromptu.ui.plist",
            Self::Agent => "dev.impromptu.agent.plist",
        }
    }

    fn log_stem(self) -> &'static str {
        match self {
            Self::Triad => "impromptu",
            Self::State => "impromptu-state",
            Self::Ui => "impromptu-ui",
            Self::Agent => "impromptu-agent",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Triad => "Impromptu supervised triad (state, ui, and lead agent)",
            Self::State => "Impromptu standalone state server",
            Self::Ui => "Impromptu standalone UI server",
            Self::Agent => "Impromptu standalone agent peer",
        }
    }

    fn managed_by_cmd(self) -> &'static str {
        match self {
            Self::Triad => "imp up --service",
            Self::State => "imp state --service",
            Self::Ui => "imp ui --service",
            Self::Agent => "imp agent --service",
        }
    }
}
pub(crate) const LOOPBACK_BIND: &str = "127.0.0.1";

static INIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupArgs {
    #[command(subcommand)]
    pub command: Option<SetupCommand>,
    /// Local UI TCP port (defaults to `[ui].port` in config.toml or 7700).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    pub port: Option<u16>,
    /// Phone-reachable server base URL (e.g. `https://host.tail.ts.net` or `http://192.168.1.20:7700`).
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Skip interactive prompts (never silently binds LAN or emits a loopback phone QR).
    #[arg(long = "non-interactive")]
    pub non_interactive: bool,
    /// Return immediately after printing the pairing QR/code instead of waiting for redemption on a TTY.
    #[arg(long = "no-wait")]
    pub no_wait: bool,
    /// Force rendering the QR code even when stdout is not a TTY, offline, or loopback-only.
    #[arg(long)]
    pub qr: bool,
    /// Print planned actions without writing files, modifying Tailscale, or minting a pairing offer.
    #[arg(long)]
    pub dry_run: bool,
}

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
    },
    /// Install, inspect (`--status`), update, or remove (`--uninstall`) the user service (`systemd`/`launchd`).
    Service {
        /// Local loopback TCP port for `imp ui` (defaults to [ui].port in config.toml or 7700).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// Path to the `imp` executable to supervise (defaults to the running binary).
        #[arg(long = "imp-bin", value_name = "PATH")]
        imp_bin: Option<PathBuf>,
        /// Read-only status check (unit/plist presence, active state, configured port/bin, Linux Linger).
        #[arg(long, conflicts_with = "uninstall")]
        status: bool,
        /// Stop, disable, and remove only Impromptu's user unit/plist (preserves config.toml, store.db, devices.db).
        #[arg(long, conflicts_with = "status")]
        uninstall: bool,
        /// Print planned service actions without modifying the host.
        #[arg(long)]
        dry_run: bool,
    },
    /// Expose loopback `imp ui` over private Tailscale HTTPS (`tailscale serve`), audit (`--status`), or disable (`--off`).
    Tailscale {
        /// Local loopback TCP port forwarded by `tailscale serve` (defaults to [ui].port or 7700).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// Tailscale Serve HTTPS port (1..=65535; default 443).
        #[arg(long = "https-port", default_value_t = DEFAULT_HTTPS_PORT, value_parser = clap::value_parser!(u16).range(1..))]
        https_port: u16,
        /// After HTTPS certificate readiness is confirmed, immediately mint and render a pairing QR/code.
        #[arg(long, conflicts_with_all = ["status", "off"])]
        pair: bool,
        /// Replace an existing conflicting Tailscale Serve mapping on `--https-port` / `[ui].base_path`.
        #[arg(long, conflicts_with = "status")]
        force: bool,
        /// Read-only Tailscale preflight, Serve/Funnel audit, and `[ui]` auth/public_url drift check.
        #[arg(long, conflicts_with_all = ["off", "pair", "force"])]
        status: bool,
        /// Remove only Impromptu's Tailscale Serve mapping while preserving login and local state.
        #[arg(long, conflicts_with_all = ["status", "pair"])]
        off: bool,
        /// Print planned actions without modifying Tailscale state or files.
        #[arg(long)]
        dry_run: bool,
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
    pub fn from_os(os: &str) -> Result<Self, String> {
        match os {
            "linux" => Ok(Self::Linux),
            "macos" => Ok(Self::MacOs),
            other => Err(format!(
                "unsupported operating system '{other}' (supported: linux, macos)"
            )),
        }
    }

    pub fn detect() -> Result<Self, String> {
        Self::from_os(std::env::consts::OS)
    }

    pub fn as_os_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::MacOs => "macos",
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
    /// Optional login username for Linux `loginctl show-user <user> -p Linger` checks.
    pub user: Option<String>,
    /// True when `IMP_UI_TOKEN` or `IMP_UI_AUTH_TOKEN` is set to a non-empty value
    /// (tracks presence only so secret values are never retained in setup state).
    pub has_env_ui_token: bool,
    /// Path checked on macOS to detect `Tailscale.app` when `tailscale` is absent from `PATH`.
    pub macos_tailscale_app: PathBuf,
    /// Standard OS directories checked when `tailscale` (or macOS `brew`/`tailscaled`) is absent
    /// from `PATH` and `Tailscale.app`.
    pub tailscale_fallback_bin_dirs: Vec<PathBuf>,
    /// Optional override URL for the Linux official Tailscale installer script (validated as
    /// `https://` or loopback `http://` before use).
    pub tailscale_install_url_override: Option<String>,
    /// Known `tailscaled` Unix socket paths probed when the default socket is unreachable.
    pub tailscale_known_sockets: Vec<PathBuf>,
    /// Optional Linux `/proc` root scanned for running `tailscaled --socket` flags.
    pub tailscale_proc_dir: Option<PathBuf>,
    /// Bounded timeout waiting for an auto-started Tailscale daemon to respond (defaults to 15 s).
    pub tailscale_start_timeout: Duration,
    /// Retry delay between Tailscale daemon readiness polls (defaults to 250 ms).
    pub tailscale_start_retry_delay: Duration,
    /// True when stdin is an interactive TTY (gates interactive `sudo` and browser launch).
    pub stdin_is_tty: bool,
    /// Optional override URL for the HTTPS `/.well-known/impromptu` cert-readiness probe (tests).
    pub https_probe_url_override: Option<String>,
    /// Bounded timeout for the HTTPS cert-readiness probe (defaults to 30 s).
    pub https_probe_timeout: Duration,
    /// Retry delay between HTTPS cert-readiness probe attempts (defaults to 500 ms).
    pub https_probe_retry_delay: Duration,
}

fn resolve_macos_tailscale_app(raw: Option<&std::ffi::OsStr>) -> PathBuf {
    raw.filter(|v| !v.is_empty() && v.to_str().is_none_or(|s| !s.trim().is_empty()))
        .map_or_else(|| PathBuf::from("/Applications/Tailscale.app"), PathBuf::from)
}

fn default_tailscale_fallback_bin_dirs(platform: ServicePlatform) -> Vec<PathBuf> {
    match platform {
        ServicePlatform::MacOs => vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
        ],
        ServicePlatform::Linux => vec![
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
        ],
    }
}

fn push_unique_executable(out: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !is_executable_file(&candidate) {
        return;
    }
    if out.is_empty() {
        out.push(candidate);
        return;
    }
    let cand_canon = fs::canonicalize(&candidate).ok();
    let duplicate = out.iter().any(|existing| {
        existing == &candidate
            || (cand_canon.is_some() && fs::canonicalize(existing).ok() == cand_canon)
    });
    if !duplicate {
        out.push(candidate);
    }
}

fn env_duration_ms(key: &str, min_ms: u64, max_ms: u64, default: Duration) -> Duration {
    std::env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ms| ms >= min_ms)
        .map(|ms| Duration::from_millis(ms.min(max_ms)))
        .unwrap_or(default)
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
        let euid = detect_euid();
        let user = std::env::var("USER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let https_probe_timeout =
            env_duration_ms("IMP_TAILSCALE_CERT_TIMEOUT_MS", 10, 300_000, DEFAULT_CERT_READY_TIMEOUT);
        let https_probe_retry_delay = env_duration_ms(
            "IMP_TAILSCALE_CERT_RETRY_MS",
            5,
            30_000,
            DEFAULT_CERT_READY_RETRY_DELAY,
        );
        let tailscale_start_timeout = env_duration_ms(
            "IMP_TAILSCALE_START_TIMEOUT_MS",
            10,
            300_000,
            DEFAULT_TAILSCALE_START_TIMEOUT,
        );
        let tailscale_start_retry_delay = env_duration_ms(
            "IMP_TAILSCALE_START_RETRY_MS",
            5,
            30_000,
            DEFAULT_TAILSCALE_START_RETRY_DELAY,
        );
        let tailscale_known_sockets = match std::env::var_os("IMP_TAILSCALE_SOCKETS") {
            Some(raw) => std::env::split_paths(&raw)
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            None => impromptu_store_http::default_tailscale_socket_paths(
                non_empty_path("XDG_RUNTIME_DIR").as_deref(),
            ),
        };
        let tailscale_proc_dir = match std::env::var_os("IMP_TAILSCALE_PROC_DIR") {
            Some(raw) => (!raw.is_empty()).then(|| PathBuf::from(raw)),
            None => (platform == ServicePlatform::Linux).then(|| PathBuf::from("/proc")),
        };
        let tailscale_fallback_bin_dirs = match std::env::var_os("IMP_TAILSCALE_BIN_DIRS") {
            Some(raw) => std::env::split_paths(&raw)
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            None => default_tailscale_fallback_bin_dirs(platform),
        };
        let tailscale_install_url_override = std::env::var("IMP_TAILSCALE_INSTALL_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let https_probe_url_override = std::env::var("IMP_TAILSCALE_HTTPS_PROBE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| crate::cli::setup_tailscale::is_valid_https_probe_url(s));
        Ok(Self {
            platform,
            home: non_empty_path("HOME"),
            xdg_config_home: non_empty_path("XDG_CONFIG_HOME"),
            xdg_state_home: non_empty_path("XDG_STATE_HOME"),
            path: std::env::var_os("PATH"),
            cwd,
            euid,
            user,
            has_env_ui_token,
            macos_tailscale_app: resolve_macos_tailscale_app(
                std::env::var_os("IMP_TAILSCALE_APP").as_deref(),
            ),
            tailscale_fallback_bin_dirs,
            tailscale_install_url_override,
            tailscale_known_sockets,
            tailscale_proc_dir,
            tailscale_start_timeout,
            tailscale_start_retry_delay,
            stdin_is_tty: std::io::stdin().is_terminal(),
            https_probe_url_override,
            https_probe_timeout,
            https_probe_retry_delay,
        })
    }

    fn require_home(&self, context: &str) -> Result<&Path, String> {
        self.home
            .as_deref()
            .ok_or_else(|| format!("HOME is unset; cannot determine {context}"))
    }

    /// Matches `crate::runtime::default_config_path()`: `XDG_CONFIG_HOME` when set,
    /// otherwise `~/Library/Application Support` on macOS and `~/.config` on Linux.
    pub(crate) fn config_base_dir(&self) -> Result<PathBuf, String> {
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

    pub(crate) fn state_base_dir(&self) -> Result<PathBuf, String> {
        if let Some(ref xdg) = self.xdg_state_home {
            return Ok(self.absolutize(xdg));
        }
        Ok(self.absolutize(&self.require_home("state directory")?.join(".local/state")))
    }

    pub(crate) fn absolutize(&self, path: &Path) -> PathBuf {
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

    pub(crate) fn find_executable(&self, name: &str) -> Option<PathBuf> {
        let path_var = self.path.as_deref()?;
        std::env::split_paths(path_var)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(name))
            .find(|cand| is_executable_file(cand))
    }

    pub(crate) fn find_executable_with_fallback(&self, name: &str) -> Option<PathBuf> {
        self.find_executable(name).or_else(|| {
            self.tailscale_fallback_bin_dirs
                .iter()
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join(name))
                .find(|cand| is_executable_file(cand))
        })
    }

    /// Ordered Tailscale CLI candidates: `tailscale` on `PATH` first, then on macOS the
    /// bundled `Tailscale.app/Contents/MacOS/Tailscale` binary when executable and distinct.
    /// Checks `tailscale_fallback_bin_dirs` only when neither is present so the already-installed
    /// fast path keeps identical behavior and latency.
    pub(crate) fn tailscale_candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::with_capacity(2);
        if let Some(path_bin) = self.find_executable("tailscale") {
            out.push(path_bin);
        }
        if self.platform == ServicePlatform::MacOs {
            let app_cli = self.macos_tailscale_app.join("Contents/MacOS/Tailscale");
            push_unique_executable(&mut out, app_cli);
        }
        if out.is_empty() {
            for dir in &self.tailscale_fallback_bin_dirs {
                if !dir.as_os_str().is_empty() {
                    push_unique_executable(&mut out, dir.join("tailscale"));
                }
            }
        }
        out
    }

    pub(crate) fn command(&self, program: &Path) -> Command {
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

/// Read-only status summary returned by `imp setup service --status [--json]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceStatusReport {
    pub platform: ServicePlatform,
    pub manager: &'static str,
    pub service_name: String,
    pub unit_path: PathBuf,
    pub installed: bool,
    pub active: bool,
    pub active_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured_bin: Option<PathBuf>,
    pub config_path: PathBuf,
    pub store_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linger_enabled: Option<bool>,
    pub hints: Vec<String>,
}

/// Teardown summary returned by `imp setup service --uninstall [--dry-run] [--json]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceUninstallReport {
    pub dry_run: bool,
    pub platform: ServicePlatform,
    pub manager: &'static str,
    pub service_name: String,
    pub unit_path: PathBuf,
    pub unit_existed: bool,
    pub removed: bool,
    pub already_uninstalled: bool,
    pub commands: Vec<String>,
    pub preserved_paths: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Summary returned when stopping a managed OS user service without uninstalling its unit/plist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceStopReport {
    pub role: ServiceRole,
    pub dry_run: bool,
    pub platform: ServicePlatform,
    pub manager: &'static str,
    pub service_name: String,
    pub unit_path: PathBuf,
    pub installed: bool,
    pub was_active: bool,
    pub stopped: bool,
    pub already_stopped: bool,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ExistingConfigHints {
    pub store_path: Option<String>,
    pub ui_bind: Option<String>,
    pub ui_port: Option<u16>,
    pub ui_base_path: String,
    pub ui_public_url: Option<String>,
    pub ui_device_auth: Option<bool>,
    pub ui_allow_unauthenticated: bool,
    pub ui_has_auth_token: bool,
    pub ui_allow_funnel: bool,
    pub ui_trusted_proxies: Vec<String>,
    pub ui_auth_dir: Option<String>,
}

fn detect_euid() -> u32 {
    impromptu_store_http::current_euid()
}

fn validate_port(port: u16) -> Result<u16, String> {
    if port == 0 {
        return Err("port must be between 1 and 65535".into());
    }
    Ok(port)
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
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

pub(crate) fn read_existing_hints(cfg_path: &Path) -> Result<Option<ExistingConfigHints>, String> {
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
    let ui_tbl = match doc.get("ui") {
        None => None,
        Some(v) => Some(v.as_table().ok_or_else(|| {
            format!("invalid [ui] in {}: expected table", cfg_path.display())
        })?),
    };
    let ui_bind = match ui_tbl.and_then(|u| u.get("bind")) {
        None => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| {
                    format!("invalid [ui].bind in {}: expected string", cfg_path.display())
                })?
                .to_string(),
        ),
    };
    let ui_port = match ui_tbl.and_then(|u| u.get("port")) {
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
    let ui_base_path = match ui_tbl.and_then(|u| u.get("base_path")) {
        None => String::new(),
        Some(v) => v
            .as_str()
            .ok_or_else(|| {
                format!("invalid [ui].base_path in {}: expected string", cfg_path.display())
            })?
            .to_string(),
    };
    let ui_public_url = match ui_tbl.and_then(|u| u.get("public_url")) {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                format!("invalid [ui].public_url in {}: expected string", cfg_path.display())
            })?;
            let trimmed = s.trim().trim_end_matches('/');
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    };
    let ui_device_auth = match ui_tbl.and_then(|u| u.get("device_auth")) {
        None => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| {
            format!("invalid [ui].device_auth in {}: expected boolean", cfg_path.display())
        })?),
    };
    let ui_allow_unauthenticated = match ui_tbl.and_then(|u| u.get("allow_unauthenticated")) {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            format!(
                "invalid [ui].allow_unauthenticated in {}: expected boolean",
                cfg_path.display()
            )
        })?,
    };
    let ui_has_auth_token = match ui_tbl.and_then(|u| u.get("auth_token")) {
        None => false,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                format!("invalid [ui].auth_token in {}: expected string", cfg_path.display())
            })?;
            !s.trim().is_empty()
        }
    };
    let ui_allow_funnel = match ui_tbl.and_then(|u| u.get("allow_funnel")) {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            format!("invalid [ui].allow_funnel in {}: expected boolean", cfg_path.display())
        })?,
    };
    let ui_trusted_proxies = match ui_tbl.and_then(|u| u.get("trusted_proxies")) {
        None => Vec::new(),
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| {
                format!(
                    "invalid [ui].trusted_proxies in {}: expected array of strings",
                    cfg_path.display()
                )
            })?;
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let s = item.as_str().ok_or_else(|| {
                    format!(
                        "invalid [ui].trusted_proxies[{idx}] in {}: expected string",
                        cfg_path.display()
                    )
                })?;
                out.push(s.trim().to_string());
            }
            out
        }
    };
    let ui_auth_dir = match ui_tbl.and_then(|u| u.get("auth_dir")) {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                format!("invalid [ui].auth_dir in {}: expected string", cfg_path.display())
            })?;
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    };
    Ok(Some(ExistingConfigHints {
        store_path,
        ui_bind,
        ui_port,
        ui_base_path,
        ui_public_url,
        ui_device_auth,
        ui_allow_unauthenticated,
        ui_has_auth_token,
        ui_allow_funnel,
        ui_trusted_proxies,
        ui_auth_dir,
    }))
}

pub(crate) fn resolve_config_file(env: &SetupEnv, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(env.absolutize(p));
    }
    Ok(env.config_base_dir()?.join("impromptu/config.toml"))
}

pub(crate) fn resolve_store_file(
    env: &SetupEnv,
    explicit: Option<&Path>,
    hints: Option<&ExistingConfigHints>,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        let raw = p.to_string_lossy();
        if is_memory_target(&raw) || is_remote_store_target(&raw) {
            return Err(format!(
                "local setup requires a filesystem SQLite store path, got '{}'",
                redact_store_uri(&raw)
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

pub(crate) fn resolve_effective_port(
    explicit: Option<u16>,
    hints: Option<&ExistingConfigHints>,
) -> Result<u16, String> {
    let port = explicit
        .or_else(|| hints.and_then(|h| h.ui_port))
        .unwrap_or(DEFAULT_LOCAL_PORT);
    validate_port(port)
}

pub(crate) fn path_to_utf8<'a>(path: &'a Path, label: &str) -> Result<&'a str, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("{label} path is not valid UTF-8: {}", path.display()))?;
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("{label} path must not contain control characters"));
    }
    Ok(s)
}

const STARTER_CONFIG_HEADER: &str = "# Impromptu local configuration.\n";
const STARTER_BIND_COMMENT_MARKER: &str =
    "# Omit `bind` so `imp up` allows device-auth-gated LAN & Tailscale access";
const STARTER_BIND_COMMENT: &str = "\
# Omit `bind` so `imp up` allows device-auth-gated LAN & Tailscale access (0.0.0.0)\n\
# and stays on 127.0.0.1 when device_auth = false. Set bind = \"127.0.0.1\" (or pass\n\
# `imp up --localhost-only`) to restrict to this machine.\n";
const LEGACY_STARTER_TAILSCALE_COMMENT: &str =
    "# For private Tailscale HTTPS + mobile/PWA pairing, run ";

pub(crate) fn render_starter_config(store_path: &Path, port: u16) -> Result<String, String> {
    let store_str = path_to_utf8(store_path, "store")?;
    let store_toml = toml::Value::String(store_str.to_string()).to_string();
    Ok(format!(
        "{STARTER_CONFIG_HEADER}\
         # Edit directly or re-run `imp up --setup` safely (existing files are never overwritten).\n\
         \n\
         [store]\n\
         path = {store_toml}\n\
         \n\
         [ui]\n\
         {STARTER_BIND_COMMENT}\
         port = {port}\n\
         device_auth = true\n\
         {LEGACY_STARTER_TAILSCALE_COMMENT}`imp up --tailscale`\n\
         # (populates auth_token, device_auth, public_url, and trusted_proxies).\n"
    ))
}

/// One-time, idempotent migration removing `bind = "127.0.0.1"` ONLY from an
/// untouched legacy starter `[ui]` stanza generated by an older `setup_init`
/// or `install.sh` (with `device_auth` enabled and no extra `[ui]` keys).
///
/// Custom configs, configs with `device_auth = false` or extra `[ui]` keys, and
/// already-migrated configs (even if the user later re-adds `bind = "127.0.0.1"`)
/// are left untouched.
pub(crate) fn migrate_legacy_starter_loopback_bind(config_path: &Path) -> Result<bool, String> {
    if !config_path.is_file() {
        return Ok(false);
    }
    let raw = fs::read_to_string(config_path)
        .map_err(|e| format!("failed reading config {}: {e}", config_path.display()))?;
    if !raw.starts_with(STARTER_CONFIG_HEADER) || raw.contains(STARTER_BIND_COMMENT_MARKER) {
        return Ok(false);
    }
    let doc = toml::from_str::<toml::Value>(&raw)
        .map_err(|e| format!("invalid TOML in {}: {}", config_path.display(), e.message()))?;
    let Some(ui) = doc.get("ui").and_then(toml::Value::as_table) else {
        return Ok(false);
    };
    if ui.get("bind").and_then(toml::Value::as_str) != Some(LOOPBACK_BIND) {
        return Ok(false);
    }
    let Some(port) = ui
        .get("port")
        .and_then(toml::Value::as_integer)
        .and_then(|n| u16::try_from(n).ok())
    else {
        return Ok(false);
    };
    let has_explicit_device_auth = match ui.get("device_auth") {
        Some(toml::Value::Boolean(true)) => true,
        None => false,
        _ => return Ok(false),
    };
    if !ui
        .keys()
        .all(|k| matches!(k.as_str(), "bind" | "port" | "device_auth"))
    {
        return Ok(false);
    }
    let dev_line = if has_explicit_device_auth { "device_auth = true\n" } else { "" };
    let needle = format!(
        "[ui]\nbind = \"{LOOPBACK_BIND}\"\nport = {port}\n{dev_line}{LEGACY_STARTER_TAILSCALE_COMMENT}"
    );
    if !raw.contains(&needle) {
        return Ok(false);
    }
    let replacement = format!(
        "[ui]\n{STARTER_BIND_COMMENT}port = {port}\n{dev_line}{LEGACY_STARTER_TAILSCALE_COMMENT}"
    );
    let updated = raw.replacen(&needle, &replacement, 1);
    crate::runtime::write_file_atomic_mode(config_path, updated.as_bytes(), true)?;
    Ok(true)
}

pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), String> {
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
        ServicePlatform::Linux => "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        ServicePlatform::MacOs => "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
    };
    match imp_bin.parent().and_then(Path::to_str) {
        Some(dir) if !dir.is_empty() && !dir.contains(':') => format!("{dir}:{base}"),
        _ => base.to_string(),
    }
}

pub fn render_systemd_unit_for_role(
    role: ServiceRole,
    imp_bin: &Path,
    program_args: &[String],
    state_dir: &Path,
    home: &Path,
) -> Result<String, String> {
    let bin_s = path_to_utf8(imp_bin, "imp binary")?;
    let state_s = path_to_utf8(state_dir, "state directory")?;
    let home_s = path_to_utf8(home, "HOME")?;
    if state_s.ends_with(char::is_whitespace) {
        return Err(format!("state directory must not end with whitespace: {state_s}"));
    }
    let path_s = service_path_env(ServicePlatform::Linux, imp_bin);
    let mut tokens = Vec::with_capacity(1 + program_args.len());
    tokens.push(format_systemd_arg(bin_s));
    for arg in program_args {
        if arg.chars().any(char::is_control) {
            return Err("service argument must not contain control characters".into());
        }
        tokens.push(format_systemd_arg(arg));
    }
    let exec_start = tokens.join(" ");
    let work_dir = escape_systemd_specifiers(state_s);
    let env_home = format_systemd_env("HOME", home_s);
    let env_path = format_systemd_env("PATH", &path_s);
    let managed_by = role.managed_by_cmd();
    let desc = role.description();

    Ok(format!(
        "# Managed by `{managed_by}` (re-run safely to update).\n\
         [Unit]\n\
         Description={desc}\n\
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

fn triad_program_args(
    config_path: &Path,
    store_path: &Path,
    state_dir: &Path,
    port: u16,
) -> Result<Vec<String>, String> {
    let cfg_s = path_to_utf8(config_path, "config")?;
    let store_s = path_to_utf8(store_path, "store")?;
    let state_s = path_to_utf8(state_dir, "state directory")?;
    Ok(vec![
        "up".to_string(),
        "--supervised".to_string(),
        "--config".to_string(),
        cfg_s.to_string(),
        "--state".to_string(),
        store_s.to_string(),
        "--data-dir".to_string(),
        state_s.to_string(),
        "--port".to_string(),
        port.to_string(),
    ])
}

pub fn render_systemd_unit(
    imp_bin: &Path,
    config_path: &Path,
    store_path: &Path,
    state_dir: &Path,
    home: &Path,
    port: u16,
) -> Result<String, String> {
    let args = triad_program_args(config_path, store_path, state_dir, port)?;
    render_systemd_unit_for_role(ServiceRole::Triad, imp_bin, &args, state_dir, home)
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

pub fn render_launchd_plist_for_role(
    role: ServiceRole,
    imp_bin: &Path,
    program_args: &[String],
    state_dir: &Path,
    home: &Path,
) -> Result<String, String> {
    let bin_s = escape_xml(path_to_utf8(imp_bin, "imp binary")?);
    let state_s = escape_xml(path_to_utf8(state_dir, "state directory")?);
    let home_s = escape_xml(path_to_utf8(home, "HOME")?);
    let log_dir = state_dir.join("logs");
    let stem = role.log_stem();
    let out_log = escape_xml(path_to_utf8(&log_dir.join(format!("{stem}.out.log")), "stdout log")?);
    let err_log = escape_xml(path_to_utf8(&log_dir.join(format!("{stem}.err.log")), "stderr log")?);
    let path_s = escape_xml(&service_path_env(ServicePlatform::MacOs, imp_bin));
    let label = role.launchd_label();
    let mut arg_lines = Vec::with_capacity(1 + program_args.len());
    arg_lines.push(format!("    <string>{bin_s}</string>"));
    for arg in program_args {
        if arg.chars().any(char::is_control) {
            return Err("service argument must not contain control characters".into());
        }
        arg_lines.push(format!("    <string>{}</string>", escape_xml(arg)));
    }
    let args_xml = arg_lines.join("\n");

    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args_xml}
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

pub fn render_launchd_plist(
    imp_bin: &Path,
    config_path: &Path,
    store_path: &Path,
    state_dir: &Path,
    home: &Path,
    port: u16,
) -> Result<String, String> {
    let args = triad_program_args(config_path, store_path, state_dir, port)?;
    render_launchd_plist_for_role(ServiceRole::Triad, imp_bin, &args, state_dir, home)
}

/// If `exe` points at a concrete `.../slots/<slot-id>/bin/<name>` binary (not `current`),
/// returns the sibling `.../slots/current/bin/<name>` symlink path so service units survive
/// later `retain_slots` pruning.
fn slot_current_sibling(exe: &Path) -> Option<PathBuf> {
    let file_name = exe.file_name()?;
    let bin_dir = exe.parent()?;
    if bin_dir.file_name()? != OsStr::new("bin") {
        return None;
    }
    let slot_dir = bin_dir.parent()?;
    if slot_dir.file_name()? == OsStr::new("current") {
        return None;
    }
    let slots_dir = slot_dir.parent()?;
    if slots_dir.file_name()? != OsStr::new("slots") {
        return None;
    }
    Some(slots_dir.join("current").join("bin").join(file_name))
}

fn resolve_imp_binary(env: &SetupEnv, explicit: Option<&Path>, dry_run: bool) -> Result<PathBuf, String> {
    let bin = match explicit {
        Some(p) => env.absolutize(p),
        None => {
            let exe = std::env::current_exe()
                .map_err(|e| format!("failed to locate running imp executable: {e}"))?;
            if let Some(current_link) = slot_current_sibling(&exe) {
                let argv0_stable = std::env::args_os()
                    .next()
                    .map(PathBuf::from)
                    .filter(|p| p.components().count() > 1)
                    .map(|p| env.absolutize(&p))
                    .filter(|p| {
                        slot_current_sibling(p).is_none()
                            && is_executable_file(p)
                            && fs::canonicalize(p).ok().as_deref() == Some(exe.as_path())
                    });
                if let Some(stable) = argv0_stable {
                    stable
                } else if is_executable_file(&current_link) {
                    current_link
                } else {
                    exe
                }
            } else {
                exe
            }
        }
    };
    if !dry_run && !is_executable_file(&bin) {
        return Err(format!(
            "imp binary does not exist or is not executable: {}",
            bin.display()
        ));
    }
    Ok(bin)
}

pub(crate) fn summarize_output(stdout: &[u8], stderr: &[u8]) -> String {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceActivation {
    /// Start if stopped; restart only when an existing unit/plist changed on disk.
    RestartOnUnitChange,
    /// Start cleanly after a prior stop without double-restarting, while still forcing
    /// a restart/re-bootstrap if the service manager reports the unit still active/loaded.
    #[cfg(all(feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    RestartIfStillActive,
}

fn is_systemd_unit_active(env: &SetupEnv, systemctl: &Path, service_name: &str) -> bool {
    env.command(systemctl)
        .args(["--user", "is-active", service_name])
        .output()
        .is_ok_and(|o| {
            o.status.success()
                || matches!(
                    String::from_utf8_lossy(&o.stdout).trim(),
                    "active" | "activating" | "reloading"
                )
        })
}

#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) fn has_service_manager(env: &SetupEnv) -> bool {
    let bin = match env.platform {
        ServicePlatform::Linux => "systemctl",
        ServicePlatform::MacOs => "launchctl",
    };
    env.find_executable(bin).is_some()
}

pub fn setup_service(env: &SetupEnv, opts: &ServiceOpts) -> Result<ServiceReport, String> {
    setup_service_with_args(
        env,
        ServiceRole::Triad,
        opts,
        None,
        None,
        ServiceActivation::RestartOnUnitChange,
    )
}

/// Installs/updates the triad user service for `imp up --service`, starting it cleanly
/// after a prior stop or restarting/re-bootstrapping it if still reported active/loaded.
#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) fn setup_service_restart(
    env: &SetupEnv,
    opts: &ServiceOpts,
) -> Result<ServiceReport, String> {
    setup_service_with_args(
        env,
        ServiceRole::Triad,
        opts,
        None,
        None,
        ServiceActivation::RestartIfStillActive,
    )
}

/// Installs/updates and starts a dedicated OS user background service for a standalone
/// `imp {state,ui,agent} --service` role.
pub fn setup_service_for_role(
    env: &SetupEnv,
    role: ServiceRole,
    opts: &ServiceOpts,
    program_args: &[String],
    listen_label: String,
) -> Result<ServiceReport, String> {
    setup_service_with_args(
        env,
        role,
        opts,
        Some(program_args),
        Some(listen_label),
        ServiceActivation::RestartOnUnitChange,
    )
}

fn setup_service_with_args(
    env: &SetupEnv,
    role: ServiceRole,
    opts: &ServiceOpts,
    custom_args: Option<&[String]>,
    custom_listen: Option<String>,
    activation: ServiceActivation,
) -> Result<ServiceReport, String> {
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

    let owned_args;
    let program_args = match custom_args {
        Some(args) => args,
        None => {
            owned_args =
                triad_program_args(&init.config_path, &init.store_path, &init.state_dir, init.port)?;
            &owned_args
        }
    };

    let (service_name, unit_path) = resolve_service_unit_path_for_role(env, role)?;
    let unit_content = match env.platform {
        ServicePlatform::Linux => {
            render_systemd_unit_for_role(role, &imp_bin, program_args, &init.state_dir, &home)?
        }
        ServicePlatform::MacOs => {
            render_launchd_plist_for_role(role, &imp_bin, program_args, &init.state_dir, &home)?
        }
    };

    let listen_url = custom_listen.unwrap_or_else(|| format!("http://{LOOPBACK_BIND}:{}", init.port));
    if opts.dry_run {
        let would_change = fs::read_to_string(&unit_path).map(|c| c != unit_content).unwrap_or(true);
        let commands = match env.platform {
            ServicePlatform::Linux => vec![
                "systemctl --user daemon-reload".to_string(),
                format!("systemctl --user enable --now {service_name}"),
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
                "Unit file written to {}. Start manually with: systemctl --user daemon-reload && systemctl --user enable --now {service_name}",
                unit_path.display()
            );
            let systemctl = env.find_executable("systemctl").ok_or_else(|| {
                format!("systemctl was not found in PATH. {manual}")
            })?;
            run_checked(env, &systemctl, &["--user", "daemon-reload"], &manual)?;
            commands.push("systemctl --user daemon-reload".to_string());
            let need_restart = match activation {
                ServiceActivation::RestartOnUnitChange => existed && unit_changed,
                #[cfg(all(
                    feature = "pkg-postgres-store",
                    feature = "pkg-services",
                    feature = "pkg-swarm",
                ))]
                ServiceActivation::RestartIfStillActive => {
                    existed && is_systemd_unit_active(env, &systemctl, &service_name)
                }
            };
            run_checked(env, &systemctl, &["--user", "enable", "--now", &service_name], &manual)?;
            commands.push(format!("systemctl --user enable --now {service_name}"));
            if need_restart {
                run_checked(env, &systemctl, &["--user", "restart", &service_name], &manual)?;
                commands.push(format!("systemctl --user restart {service_name}"));
            }
        }
        ServicePlatform::MacOs => {
            ensure_private_dir(&init.state_dir.join("logs"))?;
            let domain = format!("gui/{}", env.euid);
            let service_target = format!("{domain}/{service_name}");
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
            let force_reload = activation != ServiceActivation::RestartOnUnitChange;
            if already_loaded && (unit_changed || force_reload) {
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

fn unescape_xml(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub fn resolve_service_unit_path_for_role(
    env: &SetupEnv,
    role: ServiceRole,
) -> Result<(String, PathBuf), String> {
    let home = env.require_home("user service directory")?;
    match env.platform {
        ServicePlatform::Linux => Ok((
            role.systemd_unit_name().to_string(),
            env.config_base_dir()?.join("systemd/user").join(role.systemd_unit_name()),
        )),
        ServicePlatform::MacOs => Ok((
            role.launchd_label().to_string(),
            env.absolutize(&home.join("Library/LaunchAgents").join(role.launchd_plist_name())),
        )),
    }
}

/// Returns `true` when the installed unit/plist's `WorkingDirectory` matches `state_dir`
/// (used by `imp down --data-dir <PATH>` so stopping an isolated sandbox never stops an
/// unrelated installed user service).
pub(crate) fn unit_matches_state_dir(
    platform: ServicePlatform,
    unit_path: &Path,
    state_dir: &Path,
) -> bool {
    let Ok(raw) = fs::read_to_string(unit_path) else {
        return false;
    };
    let parsed = match platform {
        ServicePlatform::Linux => raw
            .lines()
            .find_map(|l| l.strip_prefix("WorkingDirectory="))
            .map(|v| PathBuf::from(v.replace("%%", "%"))),
        ServicePlatform::MacOs => {
            let mut lines = raw.lines().map(str::trim);
            let mut found = None;
            while let Some(line) = lines.next() {
                if line == "<key>WorkingDirectory</key>" {
                    found = lines.next().and_then(|s| {
                        s.strip_prefix("<string>")
                            .and_then(|r| r.strip_suffix("</string>"))
                            .map(|v| PathBuf::from(unescape_xml(v)))
                    });
                    break;
                }
            }
            found
        }
    };
    let Some(unit_dir) = parsed else {
        return false;
    };
    if unit_dir == state_dir {
        return true;
    }
    match (fs::canonicalize(&unit_dir), fs::canonicalize(state_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(crate) fn resolve_devices_db_path(
    env: &SetupEnv,
    cfg: Option<&Path>,
) -> Result<PathBuf, String> {
    let config_path = resolve_config_file(env, cfg)?;
    let hints_cfg = read_existing_hints(&config_path)?;
    Ok(devices_db_path_from_hints(env, &config_path, hints_cfg.as_ref()))
}

fn devices_db_path_from_hints(
    env: &SetupEnv,
    config_path: &Path,
    hints_cfg: Option<&ExistingConfigHints>,
) -> PathBuf {
    if let Some(raw_auth_dir) = hints_cfg.and_then(|h| h.ui_auth_dir.as_deref()) {
        env.absolutize(&env.expand_tilde(raw_auth_dir)).join("devices.db")
    } else {
        config_path
            .parent()
            .map(|p| p.join("auth/devices.db"))
            .unwrap_or_else(|| PathBuf::from("devices.db"))
    }
}

fn parse_systemd_exec_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '"' => in_quotes = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                other => cur.push(other),
            }
        } else {
            match ch {
                '"' => in_quotes = true,
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                other => cur.push(other),
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) fn unit_configured_port(platform: ServicePlatform, unit_path: &Path) -> Option<u16> {
    let raw = fs::read_to_string(unit_path).ok()?;
    parse_unit_bin_and_port(platform, &raw).1
}

fn parse_unit_bin_and_port(platform: ServicePlatform, raw: &str) -> (Option<PathBuf>, Option<u16>) {
    match platform {
        ServicePlatform::Linux => {
            let Some(exec_line) = raw.lines().find_map(|l| l.trim().strip_prefix("ExecStart=")) else {
                return (None, None);
            };
            let toks = parse_systemd_exec_tokens(exec_line);
            let bin = toks.first().map(|s| PathBuf::from(s.replace("%%", "%").replace("$$", "$")));
            let port = toks
                .windows(2)
                .find_map(|w| (w[0] == "--port").then(|| w[1].parse::<u16>().ok()).flatten());
            (bin, port)
        }
        ServicePlatform::MacOs => {
            let mut in_args = false;
            let mut vals = Vec::new();
            for line in raw.lines() {
                let t = line.trim();
                if t == "<key>ProgramArguments</key>" {
                    in_args = true;
                    continue;
                }
                if in_args {
                    if t == "</array>" {
                        break;
                    }
                    if let Some(inner) = t.strip_prefix("<string>").and_then(|s| s.strip_suffix("</string>")) {
                        vals.push(unescape_xml(inner));
                    }
                }
            }
            let bin = vals.first().map(PathBuf::from);
            let port = vals
                .windows(2)
                .find_map(|w| (w[0] == "--port").then(|| w[1].parse::<u16>().ok()).flatten());
            (bin, port)
        }
    }
}

fn query_linux_linger(env: &SetupEnv) -> Option<bool> {
    if env.platform != ServicePlatform::Linux {
        return None;
    }
    let loginctl = env.find_executable("loginctl")?;
    let mut args = vec!["show-user"];
    let user_owned;
    if let Some(ref u) = env.user {
        user_owned = u.clone();
        args.push(&user_owned);
    }
    args.push("-p");
    args.push("Linger");
    let out = env.command(&loginctl).args(&args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let t = line.trim();
        let val = t.strip_prefix("Linger=").unwrap_or(t);
        if val.eq_ignore_ascii_case("yes") {
            return Some(true);
        }
        if val.eq_ignore_ascii_case("no") {
            return Some(false);
        }
    }
    None
}

pub fn setup_service_status(
    env: &SetupEnv,
    opts: &ServiceOpts,
) -> Result<ServiceStatusReport, String> {
    setup_service_status_for_role(env, ServiceRole::Triad, opts)
}

pub fn setup_service_status_for_role(
    env: &SetupEnv,
    role: ServiceRole,
    opts: &ServiceOpts,
) -> Result<ServiceStatusReport, String> {
    let config_path = resolve_config_file(env, opts.config.as_deref())?;
    let hints_cfg = read_existing_hints(&config_path)?;
    let store_path = resolve_store_file(env, opts.store.as_deref(), hints_cfg.as_ref())?;
    let (service_name, unit_path) = resolve_service_unit_path_for_role(env, role)?;
    let installed = unit_path.is_file();
    let (configured_bin, configured_port) = if installed {
        let raw = fs::read_to_string(&unit_path)
            .map_err(|e| format!("failed to read {}: {e}", unit_path.display()))?;
        parse_unit_bin_and_port(env.platform, &raw)
    } else {
        (None, None)
    };

    let mut active = false;
    let mut active_state = if installed { "inactive".to_string() } else { "not_installed".to_string() };
    let mut enabled = None;
    let mut hints = Vec::new();
    let linger_enabled = query_linux_linger(env);

    match env.platform {
        ServicePlatform::Linux => {
            if let Some(systemctl) = env.find_executable("systemctl") {
                if let Ok(out) = env
                    .command(&systemctl)
                    .args(["--user", "is-active", &service_name])
                    .output()
                {
                    let st = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if out.status.success() || st == "active" {
                        active = true;
                        active_state = if st.is_empty() { "active".into() } else { st };
                    } else if !st.is_empty() {
                        active_state = st;
                    }
                }
                if let Ok(out) = env
                    .command(&systemctl)
                    .args(["--user", "is-enabled", &service_name])
                    .output()
                {
                    let st = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if out.status.success() || st == "enabled" {
                        enabled = Some(true);
                    } else if !st.is_empty() {
                        enabled = Some(false);
                    }
                }
            } else if installed {
                active_state = "unknown".into();
                hints.push("systemctl was not found in PATH; unable to query live service state.".into());
            }
            if linger_enabled == Some(false) {
                hints.push(
                    "Linux user lingering is disabled (Linger=no); run 'loginctl enable-linger \"$USER\"' so impromptu.service keeps running after SSH logout."
                        .into(),
                );
            }
        }
        ServicePlatform::MacOs => {
            let service_target = format!("gui/{}/{service_name}", env.euid);
            if let Some(launchctl) = env.find_executable("launchctl") {
                if let Ok(out) = env.command(&launchctl).args(["print", &service_target]).output() {
                    if out.status.success() {
                        active = true;
                        active_state = "loaded".into();
                        enabled = Some(true);
                    } else if installed {
                        active_state = "unloaded".into();
                        enabled = Some(false);
                    }
                }
            } else if installed {
                active_state = "unknown".into();
                hints.push("launchctl was not found in PATH; unable to query live LaunchAgent state.".into());
            }
        }
    }

    if !installed {
        hints.push("Service is not installed; install it with 'imp up --service'.".into());
    } else if !active {
        hints.push("Service unit is installed but not active; run 'imp up --service' to start it.".into());
    }

    Ok(ServiceStatusReport {
        platform: env.platform,
        manager: env.platform.service_manager(),
        service_name,
        unit_path,
        installed,
        active,
        active_state,
        enabled,
        configured_port,
        configured_bin,
        config_path,
        store_path,
        linger_enabled,
        hints,
    })
}

/// Stops an installed, active OS user service for `role` without removing its unit/plist.
/// Returns `already_stopped: true` without invoking `systemctl`/`launchctl` when the unit file
/// is not installed in `env`, so isolated `HOME` environments never touch host units.
pub fn setup_service_stop_for_role(
    env: &SetupEnv,
    role: ServiceRole,
    dry_run: bool,
) -> Result<ServiceStopReport, String> {
    let (service_name, unit_path) = resolve_service_unit_path_for_role(env, role)?;
    let installed = path_exists_or_symlink(&unit_path);
    if !installed {
        return Ok(ServiceStopReport {
            role,
            dry_run,
            platform: env.platform,
            manager: env.platform.service_manager(),
            service_name,
            unit_path,
            installed: false,
            was_active: false,
            stopped: false,
            already_stopped: true,
            commands: Vec::new(),
        });
    }

    match env.platform {
        ServicePlatform::Linux => {
            let Some(systemctl) = env.find_executable("systemctl") else {
                return Ok(ServiceStopReport {
                    role,
                    dry_run,
                    platform: env.platform,
                    manager: env.platform.service_manager(),
                    service_name,
                    unit_path,
                    installed: true,
                    was_active: false,
                    stopped: false,
                    already_stopped: true,
                    commands: Vec::new(),
                });
            };
            let was_active = is_systemd_unit_active(env, &systemctl, &service_name);
            if !was_active {
                return Ok(ServiceStopReport {
                    role,
                    dry_run,
                    platform: env.platform,
                    manager: env.platform.service_manager(),
                    service_name,
                    unit_path,
                    installed: true,
                    was_active: false,
                    stopped: false,
                    already_stopped: true,
                    commands: Vec::new(),
                });
            }
            let cmd_desc = format!("systemctl --user stop {service_name}");
            if !dry_run {
                let hint = format!("Stop manually with: {cmd_desc}");
                run_checked(env, &systemctl, &["--user", "stop", &service_name], &hint)?;
            }
            Ok(ServiceStopReport {
                role,
                dry_run,
                platform: env.platform,
                manager: env.platform.service_manager(),
                service_name,
                unit_path,
                installed: true,
                was_active: true,
                stopped: !dry_run,
                already_stopped: false,
                commands: vec![cmd_desc],
            })
        }
        ServicePlatform::MacOs => {
            let Some(launchctl) = env.find_executable("launchctl") else {
                return Ok(ServiceStopReport {
                    role,
                    dry_run,
                    platform: env.platform,
                    manager: env.platform.service_manager(),
                    service_name,
                    unit_path,
                    installed: true,
                    was_active: false,
                    stopped: false,
                    already_stopped: true,
                    commands: Vec::new(),
                });
            };
            let domain = format!("gui/{}", env.euid);
            let service_target = format!("{domain}/{service_name}");
            let was_active = env
                .command(&launchctl)
                .args(["print", &service_target])
                .output()
                .is_ok_and(|o| o.status.success());
            if !was_active {
                return Ok(ServiceStopReport {
                    role,
                    dry_run,
                    platform: env.platform,
                    manager: env.platform.service_manager(),
                    service_name,
                    unit_path,
                    installed: true,
                    was_active: false,
                    stopped: false,
                    already_stopped: true,
                    commands: Vec::new(),
                });
            }
            let plist_s = path_to_utf8(&unit_path, "LaunchAgent plist")?;
            let cmd_desc = format!("launchctl bootout {domain} {plist_s}");
            if !dry_run {
                let hint = format!("Stop manually with: {cmd_desc}");
                run_checked(env, &launchctl, &["bootout", &domain, plist_s], &hint)?;
            }
            Ok(ServiceStopReport {
                role,
                dry_run,
                platform: env.platform,
                manager: env.platform.service_manager(),
                service_name,
                unit_path,
                installed: true,
                was_active: true,
                stopped: !dry_run,
                already_stopped: false,
                commands: vec![cmd_desc],
            })
        }
    }
}

pub fn setup_service_uninstall(
    env: &SetupEnv,
    opts: &ServiceOpts,
) -> Result<ServiceUninstallReport, String> {
    setup_service_uninstall_for_role(env, ServiceRole::Triad, opts)
}

pub fn setup_service_uninstall_for_role(
    env: &SetupEnv,
    role: ServiceRole,
    opts: &ServiceOpts,
) -> Result<ServiceUninstallReport, String> {
    let config_path = resolve_config_file(env, opts.config.as_deref())?;
    let hints_cfg = read_existing_hints(&config_path)?;
    let store_path = resolve_store_file(env, opts.store.as_deref(), hints_cfg.as_ref())?;
    let devices_db_path = devices_db_path_from_hints(env, &config_path, hints_cfg.as_ref());
    let preserved_paths = vec![config_path, store_path, devices_db_path];
    let (service_name, unit_path) = resolve_service_unit_path_for_role(env, role)?;
    let unit_existed = path_exists_or_symlink(&unit_path);

    if opts.dry_run {
        let mut commands = Vec::new();
        if unit_existed {
            match env.platform {
                ServicePlatform::Linux => {
                    commands.push(format!("systemctl --user disable --now {service_name}"));
                    commands.push(format!("rm -f {}", unit_path.display()));
                    commands.push("systemctl --user daemon-reload".to_string());
                }
                ServicePlatform::MacOs => {
                    commands.push(format!(
                        "launchctl bootout gui/{} {}",
                        env.euid,
                        unit_path.display()
                    ));
                    commands.push(format!("rm -f {}", unit_path.display()));
                }
            }
        }
        return Ok(ServiceUninstallReport {
            dry_run: true,
            platform: env.platform,
            manager: env.platform.service_manager(),
            service_name,
            unit_path,
            unit_existed,
            removed: false,
            already_uninstalled: !unit_existed,
            commands,
            preserved_paths,
            warnings: Vec::new(),
        });
    }

    let mut commands = Vec::new();
    let mut warnings = Vec::new();
    let mut removed = false;
    match env.platform {
        ServicePlatform::Linux => {
            if let Some(systemctl) = env.find_executable("systemctl") {
                if unit_existed {
                    let cmd_desc = format!("systemctl --user disable --now {service_name}");
                    match env
                        .command(&systemctl)
                        .args(["--user", "disable", "--now", &service_name])
                        .output()
                    {
                        Ok(out) if !out.status.success() => {
                            let detail = summarize_output(&out.stdout, &out.stderr);
                            warnings.push(format!(
                                "'{cmd_desc}' returned {} ({detail}); continuing with unit removal",
                                out.status
                            ));
                        }
                        Err(e) => {
                            warnings.push(format!(
                                "failed to run '{cmd_desc}': {e}; continuing with unit removal"
                            ));
                        }
                        Ok(_) => {}
                    }
                    commands.push(cmd_desc);
                }
            }
            if unit_existed {
                fs::remove_file(&unit_path)
                    .map_err(|e| format!("failed to remove {}: {e}", unit_path.display()))?;
                removed = true;
                commands.push(format!("rm -f {}", unit_path.display()));
                if let Some(systemctl) = env.find_executable("systemctl") {
                    let cmd_desc = "systemctl --user daemon-reload".to_string();
                    match env.command(&systemctl).args(["--user", "daemon-reload"]).output() {
                        Ok(out) if !out.status.success() => {
                            let detail = summarize_output(&out.stdout, &out.stderr);
                            warnings.push(format!(
                                "'{cmd_desc}' returned {} ({detail})",
                                out.status
                            ));
                        }
                        Err(e) => {
                            warnings.push(format!("failed to run '{cmd_desc}': {e}"));
                        }
                        Ok(_) => {}
                    }
                    commands.push(cmd_desc);
                }
            }
        }
        ServicePlatform::MacOs => {
            let domain = format!("gui/{}", env.euid);
            let service_target = format!("{domain}/{service_name}");
            let mut booted_out = false;
            if let Some(launchctl) = env.find_executable("launchctl") {
                let loaded = env
                    .command(&launchctl)
                    .args(["print", &service_target])
                    .output()
                    .is_ok_and(|o| o.status.success());
                if unit_existed {
                    let plist_s = path_to_utf8(&unit_path, "LaunchAgent plist")?;
                    let cmd_desc = format!("launchctl bootout {domain} {plist_s}");
                    match env.command(&launchctl).args(["bootout", &domain, plist_s]).output() {
                        Ok(out) if !out.status.success() && loaded => {
                            let detail = summarize_output(&out.stdout, &out.stderr);
                            warnings.push(format!(
                                "'{cmd_desc}' returned {} ({detail}); continuing with plist removal",
                                out.status
                            ));
                        }
                        Err(e) => {
                            warnings.push(format!(
                                "failed to run '{cmd_desc}': {e}; continuing with plist removal"
                            ));
                        }
                        Ok(_) => {}
                    }
                    commands.push(cmd_desc);
                    booted_out = loaded;
                } else if loaded {
                    let cmd_desc = format!("launchctl bootout {service_target}");
                    match env.command(&launchctl).args(["bootout", &service_target]).output() {
                        Ok(out) if !out.status.success() => {
                            let detail = summarize_output(&out.stdout, &out.stderr);
                            warnings.push(format!(
                                "'{cmd_desc}' returned {} ({detail})",
                                out.status
                            ));
                        }
                        Err(e) => {
                            warnings.push(format!("failed to run '{cmd_desc}': {e}"));
                        }
                        Ok(_) => {}
                    }
                    commands.push(cmd_desc);
                    booted_out = true;
                }
            }
            if unit_existed {
                fs::remove_file(&unit_path)
                    .map_err(|e| format!("failed to remove {}: {e}", unit_path.display()))?;
                removed = true;
                commands.push(format!("rm -f {}", unit_path.display()));
            }
            let _ = booted_out;
        }
    }

    Ok(ServiceUninstallReport {
        dry_run: false,
        platform: env.platform,
        manager: env.platform.service_manager(),
        service_name,
        unit_path,
        unit_existed,
        removed,
        already_uninstalled: !unit_existed && commands.is_empty(),
        commands,
        preserved_paths,
        warnings,
    })
}

pub(crate) fn print_json<T: Serialize>(value: &T) -> Result<(), String> {
    super::style::print_json(value)
}

pub async fn run_setup_args(
    args: &SetupArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    ui: Option<&dyn UiBackend>,
) -> Result<(), String> {
    if let Some(ref cmd) = args.command {
        return run_setup_command(cmd, cfg, store, principal, fmt, ui).await;
    }
    let mut env = SetupEnv::from_process()?;
    env.has_env_ui_token |= ui.is_some_and(UiBackend::has_env_auth_token);
    let as_json = fmt == OutputFormat::Json;
    run_guided_setup(
        &env,
        GuidedSetupOpts {
            args,
            cfg,
            store,
            principal,
            as_json,
        },
        ui,
    )
    .await?;
    Ok(())
}

pub async fn run_setup_command(
    cmd: &SetupCommand,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    ui: Option<&dyn UiBackend>,
) -> Result<(), String> {
    let mut env = SetupEnv::from_process()?;
    env.has_env_ui_token |= ui.is_some_and(UiBackend::has_env_auth_token);
    match cmd {
        SetupCommand::Init { port, dry_run } => {
            let report = setup_init(
                &env,
                &InitOpts {
                    config: cfg.map(Path::to_path_buf),
                    store: store.map(Path::to_path_buf),
                    port: *port,
                    dry_run: *dry_run,
                },
            )?;
            if fmt == OutputFormat::Json {
                return print_json(&report);
            }
            let cfg_action = if report.config_created {
                if report.dry_run { "would create" } else { "created" }
            } else {
                "preserved existing"
            };
            let t = super::style::Theme::stdout();
            if t.is_human() {
                let g = t.glyphs();
                let badge = if report.dry_run {
                    t.warn("[dry-run]")
                } else {
                    t.ok(&format!("{} ready", g.ok))
                };
                let path_max = t.columns.saturating_sub(36).max(20);
                let cfg_tag = if report.config_created && !report.dry_run {
                    t.ok(cfg_action)
                } else if report.dry_run && report.config_created {
                    t.warn(cfg_action)
                } else {
                    t.dim(cfg_action)
                };
                let store_tag = if report.store_existed {
                    t.dim("preserved existing")
                } else {
                    t.dim("sqlite")
                };
                let rows = [
                    (
                        "Config",
                        format!(
                            "{}  {cfg_tag}",
                            t.accent(&t.fit_path(&report.config_path.display().to_string(), path_max))
                        ),
                    ),
                    (
                        "State dir",
                        t.accent(&t.fit_path(&report.state_dir.display().to_string(), path_max)),
                    ),
                    (
                        "Store",
                        format!(
                            "{}  {store_tag}",
                            t.accent(&t.fit_path(&report.store_path.display().to_string(), path_max))
                        ),
                    ),
                ];
                println!("{}", t.card("imp up --init-only", Some(&badge), &rows));
            } else {
                let prefix = if report.dry_run { "[imp-setup] [dry-run]" } else { "[imp-setup]" };
                println!("{prefix} Config ({cfg_action}): {}", report.config_path.display());
                println!("{prefix} State directory: {}", report.state_dir.display());
                if report.store_existed {
                    println!(
                        "{prefix} SQLite store (preserved existing): {}",
                        report.store_path.display()
                    );
                } else {
                    println!("{prefix} SQLite store path: {}", report.store_path.display());
                }
            }
            Ok(())
        }
        SetupCommand::Service {
            port,
            imp_bin,
            status,
            uninstall,
            dry_run,
        } => {
            let as_json = fmt == OutputFormat::Json;
            let svc_opts = ServiceOpts {
                config: cfg.map(Path::to_path_buf),
                store: store.map(Path::to_path_buf),
                port: *port,
                imp_bin: imp_bin.clone(),
                dry_run: *dry_run,
            };
            if *status {
                let rep = setup_service_status(&env, &svc_opts)?;
                if as_json {
                    return print_json(&rep);
                }
                let t = super::style::Theme::stdout();
                if t.is_human() {
                    let badge = format_service_status_badge(t, rep.installed, &rep.active_state);
                    let path_max = t.columns.saturating_sub(20).max(20);
                    let mut rows = vec![
                        ("Service", format!("{} {}", t.bold(&rep.service_name), t.dim(&format!("({})", rep.manager)))),
                        ("Unit", t.accent(&t.fit_path(&rep.unit_path.display().to_string(), path_max))),
                    ];
                    if let Some(p) = rep.configured_port {
                        rows.push(("Port", t.code(&p.to_string())));
                    }
                    if let Some(ref b) = rep.configured_bin {
                        rows.push(("Binary", t.dim(&t.fit_path(&b.display().to_string(), path_max))));
                    }
                    if let Some(linger) = rep.linger_enabled {
                        rows.push(("Linger", if linger { t.ok("yes") } else { t.warn("no") }));
                    }
                    println!("{}", t.card("imp up --service", Some(&badge), &rows));
                    for h in &rep.hints {
                        println!("{}", t.hint_line(h));
                    }
                } else {
                    println!(
                        "[imp-setup] Service {} ({}): installed={} state={}",
                        rep.service_name, rep.manager, rep.installed, rep.active_state
                    );
                    println!("[imp-setup] Unit path: {}", rep.unit_path.display());
                    if let Some(p) = rep.configured_port {
                        println!("[imp-setup] Configured port: {p}");
                    }
                    if let Some(ref b) = rep.configured_bin {
                        println!("[imp-setup] Configured binary: {}", b.display());
                    }
                    if let Some(linger) = rep.linger_enabled {
                        println!(
                            "[imp-setup] Linux user linger: {}",
                            if linger { "yes" } else { "no" }
                        );
                    }
                    for h in &rep.hints {
                        println!("[imp-setup] Hint: {h}");
                    }
                }
                return Ok(());
            }
            if *uninstall {
                let rep = setup_service_uninstall(&env, &svc_opts)?;
                if as_json {
                    return print_json(&rep);
                }
                if rep.dry_run {
                    if rep.already_uninstalled {
                        println!(
                            "[imp-setup] [dry-run] Service {} is already uninstalled ({}).",
                            rep.service_name,
                            rep.unit_path.display()
                        );
                    } else {
                        for c in &rep.commands {
                            println!("[imp-setup] [dry-run] Would run: {c}");
                        }
                    }
                } else if rep.already_uninstalled {
                    println!(
                        "[imp-setup] Service {} is already uninstalled; user data preserved.",
                        rep.service_name
                    );
                } else {
                    println!(
                        "[imp-setup] Uninstalled service {} ({}). Preserved config.toml, store.db, and devices.db.",
                        rep.service_name,
                        rep.unit_path.display()
                    );
                }
                let te = super::style::Theme::stderr();
                for w in &rep.warnings {
                    eprintln!("{}", te.scoped_warning("imp-setup", w));
                }
                return Ok(());
            }

            let report = setup_service(&env, &svc_opts)?;
            print_service_report(&report, as_json, false)
        }
        SetupCommand::Tailscale {
            port,
            https_port,
            pair,
            force,
            status,
            off,
            dry_run,
        } => {
            let as_json = fmt == OutputFormat::Json;
            let opts = TailscaleOpts {
                config: cfg.map(Path::to_path_buf),
                store: store.map(Path::to_path_buf),
                port: *port,
                https_port: *https_port,
                pair: *pair,
                force: *force,
                status: *status,
                off: *off,
                dry_run: *dry_run,
            };
            run_tailscale_subcommand(&env, &opts, cfg, store, principal, as_json, ui).await
        }
    }
}

pub(crate) fn print_service_report(
    report: &ServiceReport,
    as_json: bool,
    restarted: bool,
) -> Result<(), String> {
    if as_json {
        return print_json(report);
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
        let state = if report.unit_changed {
            "installed/updated"
        } else if restarted {
            "restarted"
        } else {
            "already up-to-date"
        };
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

fn format_service_status_badge(
    t: super::style::Theme,
    installed: bool,
    active_state: &str,
) -> String {
    if !installed {
        return t.dim("not installed");
    }
    let g = t.glyphs();
    match active_state {
        "active" | "loaded" => t.ok(&format!("{} {active_state}", g.ok)),
        "failed" => t.err(&format!("{} {active_state}", g.err)),
        "activating" | "deactivating" | "reloading" | "unknown" => {
            t.warn(&format!("{} {active_state}", g.warn))
        }
        "inactive" | "unloaded" => t.dim(&format!("{} {active_state}", g.dot)),
        other => t.warn(&format!("{} {other}", g.warn)),
    }
}

#[cfg(test)]
mod style_tests {
    use super::format_service_status_badge;
    use crate::cli::style::{OutputMode, Theme};

    #[test]
    fn service_status_badge_maps_active_failed_transitional_and_stopped_states() {
        let t = Theme::new(OutputMode::Human, true, 80, true);
        assert_eq!(format_service_status_badge(t, false, "not_installed"), t.dim("not installed"));
        for st in ["active", "loaded"] {
            assert_eq!(format_service_status_badge(t, true, st), t.ok(&format!("✓ {st}")));
        }
        let failed = format_service_status_badge(t, true, "failed");
        assert_eq!(failed, t.err("✗ failed"));
        assert!(!failed.contains('✓'));
        for st in ["activating", "deactivating", "reloading", "unknown", "maintenance"] {
            assert_eq!(format_service_status_badge(t, true, st), t.warn(&format!("! {st}")));
        }
        for st in ["inactive", "unloaded"] {
            let b = format_service_status_badge(t, true, st);
            assert_eq!(b, t.dim(&format!("· {st}")));
            assert!(!b.contains('✓'));
        }
    }

    #[test]
    fn resolve_macos_tailscale_app_honors_non_empty_override() {
        use super::resolve_macos_tailscale_app;
        use std::ffi::OsStr;
        use std::path::PathBuf;
        let default_app = PathBuf::from("/Applications/Tailscale.app");
        assert_eq!(resolve_macos_tailscale_app(None), default_app);
        assert_eq!(resolve_macos_tailscale_app(Some(OsStr::new(""))), default_app);
        assert_eq!(resolve_macos_tailscale_app(Some(OsStr::new("   "))), default_app);
        assert_eq!(
            resolve_macos_tailscale_app(Some(OsStr::new("/tmp/no-tailscale.app"))),
            PathBuf::from("/tmp/no-tailscale.app")
        );
    }

    #[test]
    fn migrate_legacy_starter_loopback_bind_is_scoped_and_idempotent() {
        use super::{migrate_legacy_starter_loopback_bind, STARTER_BIND_COMMENT_MARKER};
        let tmp = tempfile::TempDir::new().expect("tempdir");

        // 1. Untouched legacy starter config (with or without explicit device_auth = true,
        //    even with user-appended [models]) migrates once and keeps other sections intact.
        for (name, dev_line) in [("legacy_a.toml", ""), ("legacy_b.toml", "device_auth = true\n")] {
            let p = tmp.path().join(name);
            let raw = format!(
                "# Impromptu local configuration.\n\
                 [store]\npath = \"/tmp/store.db\"\n\n\
                 [ui]\nbind = \"127.0.0.1\"\nport = 7788\n{dev_line}\
                 # For private Tailscale HTTPS + mobile/PWA pairing, run `imp up --tailscale`.\n\n\
                 [models]\ndefault = \"echo\"\n"
            );
            std::fs::write(&p, &raw).unwrap();
            assert!(migrate_legacy_starter_loopback_bind(&p).unwrap(), "{name}");
            let after = std::fs::read_to_string(&p).unwrap();
            assert!(after.contains(STARTER_BIND_COMMENT_MARKER));
            let parsed: toml::Value = toml::from_str(&after).unwrap();
            assert!(parsed["ui"].get("bind").is_none());
            assert_eq!(parsed["ui"]["port"].as_integer(), Some(7788));
            assert_eq!(parsed["models"]["default"].as_str(), Some("echo"));
            // Idempotent on second run.
            assert!(!migrate_legacy_starter_loopback_bind(&p).unwrap(), "{name}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), after);
            // If the user explicitly re-adds bind = "127.0.0.1", never strip it again.
            let readded = after.replace("[ui]\n", "[ui]\nbind = \"127.0.0.1\"\n");
            std::fs::write(&p, &readded).unwrap();
            assert!(!migrate_legacy_starter_loopback_bind(&p).unwrap(), "{name}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), readded);
        }

        // 2. Custom configs, device_auth = false, and extra [ui] keys stay untouched.
        let untouched = [
            ("custom.toml", "[ui]\nbind = \"127.0.0.1\"\nport = 7700\n"),
            (
                "no_dev_auth.toml",
                "# Impromptu local configuration.\n[ui]\nbind = \"127.0.0.1\"\nport = 7700\ndevice_auth = false\n# For private Tailscale HTTPS + mobile/PWA pairing, run `imp up --tailscale`.\n",
            ),
            (
                "extra_key.toml",
                "# Impromptu local configuration.\n[ui]\nbind = \"127.0.0.1\"\nport = 7700\nallow_unauthenticated = true\n# For private Tailscale HTTPS + mobile/PWA pairing, run `imp up --tailscale`.\n",
            ),
        ];
        for (name, raw) in untouched {
            let p = tmp.path().join(name);
            std::fs::write(&p, raw).unwrap();
            assert!(!migrate_legacy_starter_loopback_bind(&p).unwrap(), "{name}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), raw);
        }
    }
}
