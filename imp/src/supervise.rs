//! Single-command triad supervisor (`imp up`), zero-config bootstrap,
//! same-UID `supervise.sock` IPC, and atomic LKG slot/WAL management (`U1`).

use crate::cli::OutputFormat;
use crate::default_config::resolve_zero_config_runtime_defaults;
use crate::store_seed::{compose_policy_docs, SeedApplyOpts, DEFAULT_SEED_PROFILE};
use clap::{ArgGroup, Args, ValueEnum};
use crate::runtime::{
    scrub_child_env, wait_shutdown_signal, write_file_atomic_mode, ChildProcessGroup,
};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::lock_or_recover;
use impromptu_services::auto_update::wait_for_readyz;
use impromptu_store::{generate_store_secret, StoreServerAuth};
use impromptu_store_http::{digest_bearer_token, ensure_auth_dir_and_instance_id, generate_instance_id};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub(crate) const ENV_SUPERVISE_DETACHED: &str = "IMP_SUPERVISE_DETACHED";
const ENV_SUPERVISOR_AGENT_TOKEN: &str = "IMP_SUPERVISOR_AGENT_TOKEN";
/// Env-only loopback owner bearer passed from `imp up` to its child `imp ui`
/// when zero-config single-user loopback auto-auth is permitted (never in `argv`).
pub const ENV_SUPERVISOR_OWNER_TOKEN: &str = "IMP_SUPERVISOR_OWNER_TOKEN";
/// Marks a child `imp ui` spawned by `imp up` so static UI applies
/// `ColocatedProxyPolicy` to its supervised `/stores/primary/*` proxy.
pub const ENV_SUPERVISOR_LOOPBACK_PROXY: &str = "IMP_SUPERVISOR_LOOPBACK_PROXY";
/// Persistent `DeviceAuthStore` directory passed from `imp up` to its child
/// `imp store --http` when `[ui].device_auth = true` (no CLI flag for LKG rollback safety).
pub const ENV_SUPERVISOR_DEVICE_AUTH_DIR: &str = "IMP_SUPERVISOR_DEVICE_AUTH_DIR";
/// Marks a supervised `imp state --http` child so it installs `WakeRouter` and
/// `AttentionCap` on its authoritative SQLite `StoreHooks` (no CLI flag for LKG rollback safety).
pub(crate) const ENV_SUPERVISOR_WAKE_ROUTER: &str = "IMP_SUPERVISOR_WAKE_ROUTER";
/// Selects the `agent_runtime = 1` provider plugin for a supervised standing `lead` child
/// spawned by `imp up` (no CLI flag for LKG rollback safety).
pub(crate) const ENV_SUPERVISOR_LEAD_RUNTIME: &str = "IMP_SUPERVISOR_LEAD_RUNTIME";
/// Internal `0600` Unix socket path bridging `imp ui`'s `SO_PEERCRED`-verified
/// Tailscale Serve listener to `imp state` in Mode A (no CLI flag for LKG rollback safety).
pub(crate) const ENV_SUPERVISOR_TS_STORE_SOCK: &str = "IMP_SUPERVISOR_TS_STORE_SOCK";
/// Per-boot in-memory 256-bit token authenticating `imp ui` -> `imp state` over
/// `ENV_SUPERVISOR_TS_STORE_SOCK` (never on disk, never in `argv`, stripped from `agent`/`lead`).
pub(crate) const ENV_SUPERVISOR_TS_BRIDGE_TOKEN: &str = "IMP_SUPERVISOR_TS_BRIDGE_TOKEN";
pub const ENV_UPGRADE_SUPERVISOR_SOCK: &str = "IMP_UPGRADE_SUPERVISOR_SOCK";

const MAX_IPC_LINE_BYTES: usize = 16 * 1024;
const STATE_READYZ_TIMEOUT: Duration = Duration::from_secs(30);
const UI_READYZ_TIMEOUT: Duration = Duration::from_secs(15);
const AGENT_READY_TIMEOUT: Duration = Duration::from_secs(20);
const DETACH_READY_TIMEOUT: Duration = Duration::from_secs(45);
const CHILD_GRACE_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const MAX_RESTARTS_IN_WINDOW: usize = 5;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Optional positional shorthand target for `imp up` (e.g. `imp up tailscale`).
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpTarget {
    /// Shorthand for `--tailscale`.
    Tailscale,
}

/// CLI arguments for `imp up` (`EngineCommand::Up`).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
#[command(group(ArgGroup::new("tailscale_mode").args(["tailscale", "target"]).multiple(true)))]
pub struct UpArgs {
    /// Optional positional shorthand (`tailscale` maps to `--tailscale`).
    #[arg(value_enum, hide = true, conflicts_with = "no_tailscale")]
    pub target: Option<UpTarget>,
    /// Run under OS service supervision (non-interactive foreground supervisor).
    #[arg(long)]
    pub supervised: bool,
    /// Detach into the background once the triad reaches `/readyz == 200`.
    #[arg(short = 'd', long, conflicts_with = "supervised")]
    pub detach: bool,
    /// TCP port for the web UI (defaults to [ui].port or 7700; 0 picks an ephemeral port).
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,
    /// Restrict the web UI listener to loopback (`127.0.0.1`) instead of allowing LAN/Tailscale access.
    #[arg(long = "localhost-only", conflicts_with = "service")]
    pub localhost_only: bool,
    /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    /// Install/update and start the OS user background service (`systemd`/`launchd`).
    #[arg(long, conflicts_with_all = ["supervised", "detach"])]
    pub service: bool,
    /// Expose the web UI over private Tailscale HTTPS (`tailscale serve`).
    #[arg(long, conflicts_with = "no_tailscale")]
    pub tailscale: bool,
    /// Skip automatic Tailscale HTTPS discovery.
    #[arg(long = "no-tailscale", conflicts_with = "tailscale")]
    pub no_tailscale: bool,
    /// Tailscale Serve HTTPS port used with `--tailscale` (defaults to 443).
    #[arg(long = "https-port", value_name = "PORT", value_parser = clap::value_parser!(u16).range(1..))]
    pub https_port: Option<u16>,
    /// Mint and display a device pairing QR/short code once ready.
    #[arg(long)]
    pub pair: bool,
    /// Run the guided first-run setup wizard.
    #[arg(long, conflicts_with_all = ["supervised", "no_setup"])]
    pub setup: bool,
    /// Skip automatic first-run setup on a new install.
    #[arg(long = "no-setup", conflicts_with = "setup")]
    pub no_setup: bool,
    /// Skip interactive prompts (and do not wait for pairing redemption).
    #[arg(long = "non-interactive")]
    pub non_interactive: bool,
    /// Print planned actions without starting processes or modifying the host.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Initialize config/state (or apply `--tailscale`) without starting the triad (installer/CI).
    #[arg(long = "init-only", hide = true, conflicts_with_all = ["supervised", "detach", "service", "setup"])]
    pub init_only: bool,
    /// Phone-reachable server base URL forwarded to `--setup`.
    #[arg(long, hide = true, value_name = "URL", requires = "setup")]
    pub url: Option<String>,
    /// Replace an existing conflicting Tailscale Serve mapping when used with `--tailscale`.
    #[arg(long, hide = true, requires = "tailscale_mode")]
    pub force: bool,
}

/// Resolved filesystem layout for `imp up`, zero-config bootstrap, slots, and WAL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuperviseLayout {
    pub config_dir: PathBuf,
    pub config_path: Option<PathBuf>,
    pub state_dir: PathBuf,
    pub store_path: PathBuf,
    pub slots_dir: PathBuf,
    pub run_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub supervise_sock: PathBuf,
    pub update_journal_path: PathBuf,
    pub head_sync_lock_path: PathBuf,
    pub local_auth_secret_path: PathBuf,
    pub agent_auth_secret_path: PathBuf,
    pub store_auth_config_path: PathBuf,
    pub agent_stores_config_path: PathBuf,
    pub ui_bind: String,
    pub ui_port: u16,
}

impl SuperviseLayout {
    pub fn resolve(
        explicit_config: Option<&Path>,
        explicit_store: Option<&Path>,
        explicit_data_dir: Option<&Path>,
        explicit_port: Option<u16>,
    ) -> Result<Self, String> {
        let defs = resolve_zero_config_runtime_defaults(
            explicit_config,
            explicit_store,
            explicit_data_dir,
            explicit_port,
        )?;
        Ok(Self::from_dirs(
            defs.config_dir,
            defs.config_path,
            defs.state_dir,
            defs.store_path,
            defs.ui_bind,
            defs.ui_port,
        ))
    }

    pub fn from_dirs(
        config_dir: PathBuf,
        config_path: Option<PathBuf>,
        state_dir: PathBuf,
        store_path: PathBuf,
        ui_bind: String,
        ui_port: u16,
    ) -> Self {
        let slots_dir = state_dir.join("slots");
        let run_dir = state_dir.join("run");
        let backups_dir = state_dir.join("backups");
        let logs_dir = state_dir.join("logs");
        let supervise_sock = run_dir.join("supervise.sock");
        let update_journal_path = run_dir.join("update_journal.json");
        let head_sync_lock_path = run_dir.join("head_sync.lock");
        let local_auth_secret_path = run_dir.join("local_auth_secret");
        let agent_auth_secret_path = run_dir.join("agent_auth_secret");
        let store_auth_config_path = run_dir.join("store_auth.toml");
        let agent_stores_config_path = run_dir.join("agent_stores.json");
        Self {
            config_dir,
            config_path,
            state_dir,
            store_path,
            slots_dir,
            run_dir,
            backups_dir,
            logs_dir,
            supervise_sock,
            update_journal_path,
            head_sync_lock_path,
            local_auth_secret_path,
            agent_auth_secret_path,
            store_auth_config_path,
            agent_stores_config_path,
            ui_bind,
            ui_port,
        }
    }

    pub fn current_slot_link(&self) -> PathBuf {
        self.slots_dir.join("current")
    }

    pub fn lkg_slot_link(&self) -> PathBuf {
        self.slots_dir.join("lkg")
    }

    pub(crate) fn tailscale_store_sock(&self) -> PathBuf {
        self.run_dir.join("tailscale-store.sock")
    }

    pub fn lkg_prev_slot_link(&self) -> PathBuf {
        self.slots_dir.join("lkg.prev")
    }
}

/// Summary of zero-config filesystem/credential/Store bootstrap (never contains raw secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapReport {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub store_path: PathBuf,
    pub slots_dir: PathBuf,
    pub run_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub local_auth_secret_created: bool,
    pub agent_auth_secret_created: bool,
    pub store_seeded_created: usize,
    pub store_seeded_updated: usize,
    pub store_seeded_unchanged: usize,
}

#[derive(Clone)]
pub struct BootstrappedSecrets {
    pub owner_token: Zeroizing<String>,
    pub agent_token: Zeroizing<String>,
    pub(crate) ts_bridge_token: Zeroizing<String>,
    pub report: BootstrapReport,
}

impl fmt::Debug for BootstrappedSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BootstrappedSecrets")
            .field("owner_token", &"<redacted>")
            .field("agent_token", &"<redacted>")
            .field("ts_bridge_token", &"<redacted>")
            .field("report", &self.report)
            .finish()
    }
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Resolves the current effective UID in 100% safe Rust without `nix::` or `unsafe`.
pub fn current_process_uid() -> Result<u32, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = fs::metadata("/proc/self") {
            return Ok(meta.uid());
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            if let Ok((a, _b)) = std::os::unix::net::UnixStream::pair() {
                let _ = a.set_nonblocking(true);
                if let Ok(ta) = UnixStream::from_std(a) {
                    if let Ok(cred) = ta.peer_cred() {
                        return Ok(cred.uid());
                    }
                }
            }
        }
        let id_bin = if Path::new("/usr/bin/id").is_file() { "/usr/bin/id" } else { "id" };
        let out = Command::new(id_bin)
            .arg("-u")
            .output()
            .map_err(|e| format!("failed to run `{id_bin} -u`: {e}"))?;
        if !out.status.success() {
            return Err(format!("`{id_bin} -u` failed with status {}", out.status));
        }
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u32>()
            .map_err(|e| format!("failed to parse uid from `{id_bin} -u`: {e}"))
    }
    #[cfg(not(unix))]
    {
        Ok(0)
    }
}

/// Ensures `dir` exists as a real non-symlink directory owned by the current UID with `0700` mode.
pub fn ensure_private_dir_strict(dir: &Path) -> Result<(), String> {
    ensure_private_dir_inner(dir, false)
}

/// Like [`ensure_private_dir_strict`], but when `preserve_traverse` is `true`
/// keeps an existing `0711` or `0751` mode (no `g+w`, `o+r`, `o+w`, or special
/// bits) so a co-located local PostgreSQL service user can still traverse
/// `state_dir` into its data subdirectory (e.g. `/var/lib/impromptu/postgresql`).
fn ensure_private_dir_inner(dir: &Path, preserve_traverse: bool) -> Result<(), String> {
    let existed = match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink directory '{}'", dir.display()));
            }
            if !meta.is_dir() {
                return Err(format!("expected directory at '{}'", dir.display()));
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)
                .map_err(|ce| format!("failed to create directory '{}': {ce}", dir.display()))?;
            false
        }
        Err(e) => {
            return Err(format!("failed to stat directory '{}': {e}", dir.display()));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = fs::symlink_metadata(dir)
            .map_err(|e| format!("failed to stat directory '{}': {e}", dir.display()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!("expected non-symlink directory at '{}'", dir.display()));
        }
        let expected_uid = current_process_uid()?;
        if meta.uid() != expected_uid {
            return Err(format!(
                "directory '{}' owned by uid {} != expected uid {expected_uid}",
                dir.display(),
                meta.uid()
            ));
        }
        let mode = meta.permissions().mode() & 0o7777;
        if !(preserve_traverse && existed && matches!(mode, 0o711 | 0o751)) {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("failed to chmod 0700 '{}': {e}", dir.display()))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (existed, preserve_traverse);
    Ok(())
}

fn validate_private_regular_file(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat {label} '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("{label} path '{}' must be a regular non-symlink file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let expected_uid = current_process_uid()?;
        if meta.uid() != expected_uid {
            return Err(format!(
                "{label} file '{}' owned by uid {} != expected uid {expected_uid}",
                path.display(),
                meta.uid()
            ));
        }
        if (meta.permissions().mode() & 0o077) != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("failed to chmod 0600 '{}': {e}", path.display()))?;
        }
    }
    Ok(())
}

/// Reads an existing `0600` secret file or creates a fresh 32-byte hex secret without clobbering.
fn read_validated_secret_file(path: &Path) -> Result<(Zeroizing<String>, bool), String> {
    validate_private_regular_file(path, "secret")?;
    let raw = Zeroizing::new(
        fs::read_to_string(path)
            .map_err(|e| format!("failed to read secret '{}': {e}", path.display()))?,
    );
    let trimmed = raw.trim();
    if trimmed.len() < 32 || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("invalid secret file '{}'", path.display()));
    }
    Ok((Zeroizing::new(trimmed.to_string()), false))
}

fn read_or_create_secret_file(path: &Path) -> Result<(Zeroizing<String>, bool), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => read_validated_secret_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or_else(|| format!("secret path '{}' has no parent", path.display()))?;
            ensure_private_dir_strict(parent)?;
            let raw_bytes = generate_store_secret()?;
            let secret = Zeroizing::new(hex::encode(raw_bytes));
            let mut open = fs::OpenOptions::new();
            open.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.mode(0o600);
            }
            match open.open(path) {
                Ok(mut f) => {
                    f.write_all(secret.as_bytes())
                        .and_then(|()| f.write_all(b"\n"))
                        .and_then(|()| f.sync_all())
                        .map_err(|we| {
                            let _ = fs::remove_file(path);
                            format!("failed to write secret '{}': {we}", path.display())
                        })?;
                    Ok((secret, true))
                }
                Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => {
                    read_validated_secret_file(path)
                }
                Err(ce) => Err(format!("failed to create secret '{}': {ce}", path.display())),
            }
        }
        Err(e) => Err(format!("failed to stat secret '{}': {e}", path.display())),
    }
}

const STORE_AUTH_HEADER: &str =
    "# Auto-generated by `imp up` zero-config bootstrap (hashed bearer tokens only).\n";

fn is_managed_token_entry(tbl: &toml::Table, principal: &str, scope: &str) -> bool {
    tbl.get("principal").and_then(toml::Value::as_str) == Some(principal)
        && tbl.get("scope").and_then(toml::Value::as_str) == Some(scope)
        && !tbl.contains_key("device_id")
        && !tbl.contains_key("token_env")
        && !tbl.contains_key("token_file")
        && !tbl.contains_key("expires_at_ms")
}

fn upsert_managed_token(
    tokens: &mut Vec<toml::Value>,
    principal: &str,
    scope: &str,
    digest: &str,
) -> bool {
    let mut matched_exact = false;
    let mut first_managed_idx = None;
    for (idx, item) in tokens.iter().enumerate() {
        if let Some(tbl) = item.as_table() {
            if is_managed_token_entry(tbl, principal, scope) {
                if tbl.get("digest_sha256").and_then(toml::Value::as_str) == Some(digest) {
                    matched_exact = true;
                    break;
                }
                first_managed_idx.get_or_insert(idx);
            }
        }
    }
    if matched_exact {
        return false;
    }
    if let Some(idx) = first_managed_idx {
        if let Some(tbl) = tokens[idx].as_table_mut() {
            tbl.insert("digest_sha256".to_string(), toml::Value::String(digest.to_string()));
            return true;
        }
    }
    let mut entry = toml::Table::new();
    entry.insert("principal".to_string(), toml::Value::String(principal.to_string()));
    entry.insert("scope".to_string(), toml::Value::String(scope.to_string()));
    entry.insert("digest_sha256".to_string(), toml::Value::String(digest.to_string()));
    tokens.push(toml::Value::Table(entry));
    true
}

fn render_canonical_store_auth_config(
    instance_id: &str,
    owner_digest: &str,
    agent_digest: &str,
) -> String {
    format!(
        "{STORE_AUTH_HEADER}\
         \n\
         instance_id = {}\n\
         \n\
         [[tokens]]\n\
         principal = \"human:owner\"\n\
         scope = \"owner\"\n\
         digest_sha256 = \"{owner_digest}\"\n\
         \n\
         [[tokens]]\n\
         principal = \"agent:lead\"\n\
         scope = \"peer\"\n\
         digest_sha256 = \"{agent_digest}\"\n",
        toml::Value::String(instance_id.to_string())
    )
}

/// Ensures `store_auth.toml` exists with a persistent `instance_id` and the
/// current `human:owner` / `agent:lead` SHA-256 digests without rewriting an
/// already-converged file or clobbering extra `[hmac]` / `[[tokens]]` entries.
fn write_store_auth_config(
    path: &Path,
    owner_token: &str,
    agent_token: &str,
    preferred_instance_id: Option<&str>,
) -> Result<(), String> {
    let owner_digest = hex::encode(digest_bearer_token(owner_token)?);
    let agent_digest = hex::encode(digest_bearer_token(agent_token)?);
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let instance_id = match preferred_instance_id {
                Some(id) => crate::store_server::validate_instance_id(Some(id))?,
                None => generate_instance_id()?,
            };
            let body =
                render_canonical_store_auth_config(&instance_id, &owner_digest, &agent_digest);
            write_file_atomic_mode(path, body.as_bytes(), true)
        }
        Err(e) => Err(format!("failed to stat store auth config '{}': {e}", path.display())),
        Ok(_) => {
            validate_private_regular_file(path, "store auth config")?;
            let raw = fs::read_to_string(path)
                .map_err(|e| format!("failed to read store auth config '{}': {e}", path.display()))?;
            let mut doc: toml::Table = toml::from_str(&raw).map_err(|e| {
                format!("invalid store auth config '{}': {}", path.display(), e.message())
            })?;
            let mut changed = false;
            match doc.get("instance_id") {
                Some(toml::Value::String(existing)) if !existing.trim().is_empty() => {
                    let valid = crate::store_server::validate_instance_id(Some(existing))?;
                    if let Some(pref) = preferred_instance_id.map(str::trim).filter(|s| !s.is_empty()) {
                        let pref_valid = crate::store_server::validate_instance_id(Some(pref))?;
                        if valid != pref_valid {
                            doc.insert("instance_id".to_string(), toml::Value::String(pref_valid));
                            changed = true;
                        }
                    }
                }
                Some(toml::Value::String(_)) | None => {
                    let id = match preferred_instance_id {
                        Some(pref) => crate::store_server::validate_instance_id(Some(pref))?,
                        None => generate_instance_id()?,
                    };
                    doc.insert("instance_id".to_string(), toml::Value::String(id));
                    changed = true;
                }
                Some(_) => {
                    return Err(format!(
                        "invalid store auth config '{}': instance_id must be a string",
                        path.display()
                    ));
                }
            }
            let mut tokens = match doc.remove("tokens") {
                None => Vec::new(),
                Some(toml::Value::Array(arr)) => {
                    if !arr.iter().all(toml::Value::is_table) {
                        return Err(format!(
                            "invalid store auth config '{}': tokens must be an array of tables",
                            path.display()
                        ));
                    }
                    arr
                }
                Some(_) => {
                    return Err(format!(
                        "invalid store auth config '{}': tokens must be an array of tables",
                        path.display()
                    ));
                }
            };
            changed |= upsert_managed_token(&mut tokens, "human:owner", "owner", &owner_digest);
            changed |= upsert_managed_token(&mut tokens, "agent:lead", "peer", &agent_digest);
            if !changed {
                return Ok(());
            }
            doc.insert("tokens".to_string(), toml::Value::Array(tokens));
            let rendered = toml::to_string_pretty(&doc).map_err(|e| {
                format!("failed to serialize store auth config '{}': {e}", path.display())
            })?;
            let body = format!("{STORE_AUTH_HEADER}\n{rendered}");
            write_file_atomic_mode(path, body.as_bytes(), true)
        }
    }
}

/// Store backend selected for an `imp up`-supervised triad from `[store].backend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SupervisedStoreBackend {
    Sqlite,
    Postgres,
}

impl SupervisedStoreBackend {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
        }
    }
}

/// Resolves the configured `[store].backend` for `layout`, failing closed on
/// unsupported backends rather than silently falling back to SQLite.
pub(crate) fn resolve_supervised_store_backend(
    layout: &SuperviseLayout,
) -> Result<SupervisedStoreBackend, String> {
    let Some(cfg_path) = layout.config_path.as_deref() else {
        return Ok(SupervisedStoreBackend::Sqlite);
    };
    let sec = impromptu_store::CoreStoreSection::load_from_path(Some(cfg_path))?;
    let kind = sec.resolve_backend()?;
    if matches!(kind, impromptu_store::StoreBackendKind::Sqlite) {
        Ok(SupervisedStoreBackend::Sqlite)
    } else if crate::store_server::is_postgres_backend_kind(&kind) {
        Ok(SupervisedStoreBackend::Postgres)
    } else {
        Err(format!(
            "unsupported [store].backend '{}' for supervised `imp up` (expected 'sqlite' or 'postgres')",
            kind.as_str()
        ))
    }
}

async fn seed_supervised_postgres_store(
    config_path: Option<&Path>,
    server_auth: StoreServerAuth,
    docs: std::collections::BTreeMap<String, Value>,
    apply_opts: SeedApplyOpts,
) -> Result<crate::store_seed::StoreSeedReport, String> {
    let cli_opts = crate::store_server::StoreServerCliOpts {
        backend: Some(SupervisedStoreBackend::Postgres.as_str()),
        http: Some("127.0.0.1:0"),
        config_path,
        ..Default::default()
    };
    let resolved = crate::store_server::StoreBackendRegistry::with_defaults()
        .resolve(&cli_opts)
        .map_err(|e| {
            format!(
                "failed to resolve configured postgres store for supervised bootstrap: {}",
                impromptu_store::redact_uri_passwords_in_text(&e)
            )
        })?;
    let store = crate::store_server::open_store_for_opts(
        &resolved,
        &cli_opts,
        config_path,
        &server_auth,
        false,
    )
    .await
    .map_err(|e| {
        format!(
            "failed to open configured postgres store for supervised bootstrap: {}",
            impromptu_store::redact_uri_passwords_in_text(&e)
        )
    })?;
    let caller = if store.hooks().is_some() {
        impromptu_store::store_caller()
    } else {
        impromptu_store::human_caller()
    };
    tokio::task::spawn_blocking(move || {
        crate::store_seed::seed_policy_docs_into_store(&store, &caller, &docs, &apply_opts)
    })
    .await
    .map_err(|e| format!("postgres seed task failed: {e}"))?
    .map_err(|e| {
        format!(
            "failed to seed configured postgres store: {}",
            impromptu_store::redact_uri_passwords_in_text(&e)
        )
    })
}

/// Idempotently creates `0700` zero-config directories (`config`, `state`, `slots`,
/// `run`, `backups`, `logs`) and `0600` local auth secrets without creating or
/// overwriting `config.toml` or `store.db`.
pub fn bootstrap_layout_dirs_and_secrets(
    layout: &SuperviseLayout,
) -> Result<BootstrappedSecrets, String> {
    let backend = resolve_supervised_store_backend(layout)?;
    ensure_private_dir_strict(&layout.config_dir)?;
    ensure_private_dir_inner(&layout.state_dir, backend == SupervisedStoreBackend::Postgres)?;
    ensure_private_dir_strict(&layout.slots_dir)?;
    ensure_private_dir_strict(&layout.run_dir)?;
    ensure_private_dir_strict(&layout.backups_dir)?;
    ensure_private_dir_strict(&layout.logs_dir)?;

    if backend == SupervisedStoreBackend::Sqlite {
        if let Some(store_parent) =
            layout.store_path.parent().filter(|p| !p.as_os_str().is_empty())
        {
            ensure_private_dir_strict(store_parent)?;
        }
    }

    let (owner_token, local_created) = read_or_create_secret_file(&layout.local_auth_secret_path)?;
    let (agent_token, agent_created) = read_or_create_secret_file(&layout.agent_auth_secret_path)?;
    let ts_bridge_token = crate::store_server::mint_ephemeral_bearer_token()?;
    let auth_mode = crate::store_server::resolve_supervised_auth_mode(
        layout.config_path.as_deref(),
        &layout.config_dir,
    )?;
    let sqlite_store_paths = [layout.store_path.as_path()];
    let store_paths: &[&Path] = match backend {
        SupervisedStoreBackend::Sqlite => &sqlite_store_paths,
        SupervisedStoreBackend::Postgres => &[],
    };
    let preferred_iid = match auth_mode.device_auth_dir.as_deref() {
        Some(dir) => {
            let (_, iid) = ensure_auth_dir_and_instance_id(dir, store_paths)?;
            Some(iid)
        }
        None => None,
    };
    write_store_auth_config(
        &layout.store_auth_config_path,
        &owner_token,
        &agent_token,
        preferred_iid.as_deref(),
    )?;

    Ok(BootstrappedSecrets {
        owner_token,
        agent_token,
        ts_bridge_token,
        report: BootstrapReport {
            config_dir: layout.config_dir.clone(),
            state_dir: layout.state_dir.clone(),
            store_path: layout.store_path.clone(),
            slots_dir: layout.slots_dir.clone(),
            run_dir: layout.run_dir.clone(),
            backups_dir: layout.backups_dir.clone(),
            local_auth_secret_created: local_created,
            agent_auth_secret_created: agent_created,
            store_seeded_created: 0,
            store_seeded_updated: 0,
            store_seeded_unchanged: 0,
        },
    })
}

/// Full zero-config bootstrap: `0700` dirs, `0600` local auth secrets, and
/// idempotent OSS Store seeding against the configured `[store].backend`
/// (SQLite by default, or PostgreSQL when configured — never falling back to
/// SQLite if PostgreSQL is unreachable).
pub async fn bootstrap_zero_config(layout: &SuperviseLayout) -> Result<BootstrappedSecrets, String> {
    let backend = resolve_supervised_store_backend(layout)?;
    let mut boot = bootstrap_layout_dirs_and_secrets(layout)?;
    let docs = compose_policy_docs(DEFAULT_SEED_PROFILE, &[])?;
    let server_auth =
        StoreServerAuth::from_env().with_config_path(layout.config_path.clone());
    // ADR 0001: bootstrap the solo `Owner` strictly on a brand-new local
    // SQLite Store when local loopback auth applies (never on an existing /
    // migrated empty-roster shared Store, `--allow-remote`, or external auth).
    let is_fresh_sqlite =
        matches!(backend, SupervisedStoreBackend::Sqlite) && !layout.store_path.exists();
    let bootstrap_owner = if is_fresh_sqlite {
        let auth_mode = crate::store_server::resolve_supervised_auth_mode(
            layout.config_path.as_deref(),
            &layout.config_dir,
        )?;
        if auth_mode.allow_auto_bearer && !auth_mode.allow_remote {
            Some(crate::store_server::configured_solo_owner_or_default(
                layout.config_path.as_deref(),
            )?)
        } else {
            None
        }
    } else {
        None
    };
    let apply_opts = SeedApplyOpts {
        profile: DEFAULT_SEED_PROFILE.to_string(),
        dry_run: false,
        owner: bootstrap_owner,
    };
    let seed_report = match backend {
        SupervisedStoreBackend::Sqlite => {
            crate::builtins::seed_sqlite_store(
                layout.store_path.to_string_lossy().into_owned(),
                server_auth,
                docs,
                apply_opts,
            )
            .await?
        }
        SupervisedStoreBackend::Postgres => {
            seed_supervised_postgres_store(
                layout.config_path.as_deref(),
                server_auth,
                docs,
                apply_opts,
            )
            .await?
        }
    };
    boot.report.store_seeded_created = seed_report.created;
    boot.report.store_seeded_updated = seed_report.updated;
    boot.report.store_seeded_unchanged = seed_report.unchanged;
    Ok(boot)
}

mod preview;
pub use preview::*;
mod repl;
pub(crate) use repl::UpReplMode;
pub use repl::{
    build_dispatch_argv, format_unknown_command, parse_repl_line, render_repl_help, ReplCommand,
    ReplDispatchEnv, ReplSubcommand, UpReplIo, UP_REPL_COMMAND_BAR, UP_REPL_PROMPT,
};
mod slots;
pub use slots::*;
mod staging;
pub use staging::*;
pub(crate) use staging::{
    append_upgrade_log_line, apply_fast_cargo_tuning, bound_upgrade_log_tail, has_command_updater,
    scrub_upgrade_log_entry, spawn_detached_supervisor_apply, updater_reload_target,
    DetachedApplySource, DetachedSupervisorApplySpec,
};
mod triad;
use triad::*;
mod updater;
pub use updater::*;

// ---------------------------------------------------------------------------
// Same-UID `run/supervise.sock` Unix-Socket IPC
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum SuperviseRequest {
    Status,
    Ps,
    Shutdown,
    ReloadReady,
    /// Gracefully stop and restart all triad children (`state`, `ui`, `agent`) from the current
    /// `slots/current/bin/imp` (used after `imp upgrade --rollback` and in-place slot refreshes).
    Reload,
    ApplyUpdate {
        #[serde(default)]
        slot_id: Option<String>,
        #[serde(default)]
        staging_dir: Option<PathBuf>,
        #[serde(default)]
        bin_path: Option<PathBuf>,
        #[serde(default)]
        ui_dir: Option<PathBuf>,
        #[serde(default)]
        repo_dir: Option<PathBuf>,
        #[serde(default)]
        target_rev: Option<String>,
        #[serde(default)]
        expected_version: Option<String>,
        #[serde(default)]
        soak_secs: Option<u64>,
        #[serde(default)]
        force: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedProcSnapshot {
    pub name: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub running: bool,
    pub ready: bool,
    pub restarts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Lifecycle state of the optional supervised `lead` agent runtime (`imp run --principal lead`).
///
/// Kept separate from the 3-process triad (`state`, `ui`, `agent`) so a fresh zero-provider
/// install or a degraded `lead` runtime never breaks the 3-process triad readiness contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeadAgentState {
    Ready,
    WaitingForProvider,
    Degraded,
    #[default]
    Stopped,
}

impl LeadAgentState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::WaitingForProvider => "waiting_for_provider",
            Self::Degraded => "degraded",
            Self::Stopped => "stopped",
        }
    }
}

/// Snapshot of the supervised `lead` agent runtime exposed in `supervise.sock`,
/// `triad_ready`, and `imp status [--json]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadAgentSnapshot {
    pub state: LeadAgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub restarts: u64,
}

impl LeadAgentSnapshot {
    /// Concise single-line plain-text summary for `imp status` and `imp up` output.
    pub fn format_summary(&self) -> String {
        match self.state {
            LeadAgentState::Ready => {
                let mut out = format!(
                    "ready pid={}",
                    self.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into())
                );
                if let Some(ref p) = self.provider {
                    out.push_str(&format!(" provider={p}"));
                }
                if let Some(ref m) = self.model {
                    out.push_str(&format!(" model={m}"));
                }
                if self.restarts > 0 {
                    out.push_str(&format!(" restarts={}", self.restarts));
                }
                out
            }
            LeadAgentState::WaitingForProvider => match self.reason {
                Some(ref r) if !r.is_empty() => format!("waiting_for_provider ({r})"),
                _ => "waiting_for_provider".to_string(),
            },
            LeadAgentState::Degraded => match self.reason {
                Some(ref r) if !r.is_empty() => {
                    format!("degraded restarts={} ({r})", self.restarts)
                }
                _ => format!("degraded restarts={}", self.restarts),
            },
            LeadAgentState::Stopped => "stopped".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuperviseResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_bind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shutting_down: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<Vec<ManagedProcSnapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<LeadAgentSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_outcome: Option<SelfUpdateOutcome>,
}

impl SuperviseResponse {
    pub fn err(msg: impl Into<String>) -> Self {
        Self { error: Some(msg.into()), ..Self::default() }
    }
}

/// Fail-closed peer UID verification for `supervise.sock`.
pub fn verify_peer_uid(peer_uid: u32, expected_uid: u32) -> Result<(), String> {
    if peer_uid != expected_uid {
        return Err(format!(
            "unauthorized supervise.sock peer uid {peer_uid} != expected uid {expected_uid}"
        ));
    }
    Ok(())
}

const ACTIVE_COMMIT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BinaryIdentity {
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
pub(crate) fn binary_identity(path: &Path) -> Option<BinaryIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    Some(BinaryIdentity { dev: meta.dev(), ino: meta.ino() })
}

#[cfg(not(unix))]
pub(crate) fn binary_identity(_path: &Path) -> Option<BinaryIdentity> {
    None
}

async fn probe_binary_commit_stamp(imp_bin: &Path) -> Option<String> {
    let mut cmd = tokio::process::Command::new(imp_bin);
    scrub_child_env(&mut cmd, &[]);
    cmd.args(["version", "--commit", "--json"])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(ACTIVE_COMMIT_PROBE_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() || out.stdout.len() > MAX_IPC_LINE_BYTES {
        return None;
    }
    let val: Value = serde_json::from_slice(&out.stdout).ok()?;
    let raw = val.get("commit").and_then(Value::as_str);
    let dirty = val.get("dirty").and_then(Value::as_bool).unwrap_or(false);
    crate::cli::version::CommitInfo::from_raw(raw, dirty, None).map(|c| c.stamp())
}

fn read_slot_commit_stamp(slots_dir: &Path, active_slot: Option<&str>) -> Option<String> {
    let id = validate_slot_id(active_slot?).ok()?;
    let manifest = read_slot_manifest(&slots_dir.join(id)).ok().flatten()?;
    crate::cli::version::CommitInfo::from_raw(manifest.git_sha.as_deref(), false, None)
        .map(|c| c.stamp())
}

/// Resolves the commit stamp (`<sha>` or `<sha>-dirty`) of the active triad binary.
///
/// Reuses `self_commit` without spawning when `imp_bin` is the exact same inode
/// as the supervisor's startup executable; otherwise probes
/// `imp_bin version --commit --json`, falls back to `active_slot`'s manifest
/// `git_sha`, and returns `None` rather than a stale pre-upgrade supervisor SHA.
pub(crate) async fn resolve_active_commit_stamp(
    imp_bin: &Path,
    active_slot: Option<&str>,
    slots_dir: &Path,
    startup_bin_id: Option<BinaryIdentity>,
    self_commit: Option<&str>,
) -> Option<String> {
    if startup_bin_id.is_some() && binary_identity(imp_bin) == startup_bin_id {
        return self_commit
            .map(str::to_string)
            .or_else(|| read_slot_commit_stamp(slots_dir, active_slot));
    }
    if let Some(probed) = probe_binary_commit_stamp(imp_bin).await {
        return Some(probed);
    }
    read_slot_commit_stamp(slots_dir, active_slot)
}

#[derive(Debug, Clone)]
pub struct SupervisorStatusState {
    pub phase: String,
    pub started_at: Instant,
    pub ui_url: Option<String>,
    pub ui_bind: Option<String>,
    pub store_url: Option<String>,
    pub active_slot: Option<String>,
    pub active_commit: Option<String>,
    pub(crate) startup_bin_id: Option<BinaryIdentity>,
    pub shutting_down: bool,
    pub procs: Vec<ManagedProcSnapshot>,
    pub lead: LeadAgentSnapshot,
}

impl SupervisorStatusState {
    pub fn new(active_slot: Option<String>) -> Self {
        Self {
            phase: "starting".to_string(),
            started_at: Instant::now(),
            ui_url: None,
            ui_bind: None,
            store_url: None,
            active_slot,
            active_commit: crate::cli::version::build_commit_stamp(),
            startup_bin_id: std::env::current_exe().ok().and_then(|p| binary_identity(&p)),
            shutting_down: false,
            procs: Vec::new(),
            lead: LeadAgentSnapshot::default(),
        }
    }

    pub fn is_ready(&self) -> bool {
        !self.shutting_down
            && self.phase == "running"
            && self.procs.len() == 3
            && self.procs.iter().all(|p| p.running && p.ready)
    }
}

/// Removes `sock_path` when it is a stale Unix socket with no active listener.
/// Refuses to unlink non-socket paths (including symlinks), sockets that still
/// accept connections, or sockets whose probe fails for a non-stale reason.
pub(crate) async fn remove_stale_supervise_socket(sock_path: &Path) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(sock_path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed to stat socket '{}': {e}", sock_path.display())),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() {
            return Err(format!(
                "refusing to unlink non-socket path '{}'",
                sock_path.display()
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = meta;
    match UnixStream::connect(sock_path).await {
        Ok(_) => {
            return Err(format!(
                "another supervisor is already listening on {}",
                sock_path.display()
            ));
        }
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) => {}
        Err(e) => {
            return Err(format!(
                "failed probing existing supervisor socket '{}': {e}",
                sock_path.display()
            ));
        }
    }
    match fs::remove_file(sock_path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("failed removing stale socket '{}': {e}", sock_path.display())),
    }
}

/// Binds `supervise.sock` inside a `0700` `run_dir` with `0600` socket permissions.
pub async fn bind_supervise_socket(sock_path: &Path) -> Result<(UnixListener, u32), String> {
    let run_dir = sock_path
        .parent()
        .ok_or_else(|| format!("supervise.sock '{}' has no parent", sock_path.display()))?;
    ensure_private_dir_strict(run_dir)?;
    let _ = remove_stale_supervise_socket(sock_path).await?;

    let listener = UnixListener::bind(sock_path)
        .map_err(|e| format!("failed to bind '{}': {e}", sock_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to chmod 0600 '{}': {e}", sock_path.display()))?;
    }
    let expected_uid = current_process_uid()?;
    Ok((listener, expected_uid))
}

enum SupervisorControlMsg {
    ApplyUpdate {
        prepared: Box<PreparedSelfUpdate>,
        opts: Box<SelfUpdateOpts>,
        reply: tokio::sync::oneshot::Sender<SuperviseResponse>,
    },
    Reload {
        reply: tokio::sync::oneshot::Sender<SuperviseResponse>,
    },
}

type UpdateDispatchTx = tokio::sync::mpsc::UnboundedSender<SupervisorControlMsg>;

async fn handle_supervise_conn(
    mut stream: UnixStream,
    expected_uid: u32,
    state: Arc<Mutex<SupervisorStatusState>>,
    shutdown_notify: Arc<Notify>,
    update_ctx: Option<(SuperviseLayout, Zeroizing<String>, UpdateDispatchTx)>,
) {
    #[cfg(unix)]
    {
        let Ok(cred) = stream.peer_cred() else {
            return;
        };
        if verify_peer_uid(cred.uid(), expected_uid).is_err() {
            return;
        }
    }
    #[cfg(not(unix))]
    let _ = expected_uid;

    let (rd, mut wr) = stream.split();
    let mut limited = TokioBufReader::new(rd.take(MAX_IPC_LINE_BYTES as u64 + 1));
    let mut line = String::new();
    let io_timeout = Duration::from_secs(5);
    let resp = match tokio::time::timeout(io_timeout, limited.read_line(&mut line)).await {
        Err(_) => SuperviseResponse::err("supervisor request read timed out"),
        Ok(Ok(0)) => return,
        Ok(Ok(n)) if n > MAX_IPC_LINE_BYTES => {
            SuperviseResponse::err("supervisor request exceeded 16 KiB limit")
        }
        Ok(Ok(_)) => match serde_json::from_str::<SuperviseRequest>(line.trim()) {
            Ok(SuperviseRequest::Status) => {
                let st = lock_or_recover(&state);
                SuperviseResponse {
                    ok: true,
                    op: Some("status".into()),
                    phase: Some(st.phase.clone()),
                    supervisor_pid: Some(std::process::id()),
                    uptime_ms: Some(st.started_at.elapsed().as_millis() as u64),
                    ui_url: st.ui_url.clone(),
                    ui_bind: st.ui_bind.clone(),
                    store_url: st.store_url.clone(),
                    active_slot: st.active_slot.clone(),
                    commit: st.active_commit.clone(),
                    ready: Some(st.is_ready()),
                    shutting_down: Some(st.shutting_down),
                    processes: Some(st.procs.clone()),
                    lead: Some(st.lead.clone()),
                    ..Default::default()
                }
            }
            Ok(SuperviseRequest::Ps) => {
                let st = lock_or_recover(&state);
                SuperviseResponse {
                    ok: true,
                    op: Some("ps".into()),
                    supervisor_pid: Some(std::process::id()),
                    processes: Some(st.procs.clone()),
                    lead: Some(st.lead.clone()),
                    ..Default::default()
                }
            }
            Ok(SuperviseRequest::ReloadReady) => {
                let st = lock_or_recover(&state);
                SuperviseResponse {
                    ok: true,
                    op: Some("reload_ready".into()),
                    phase: Some(st.phase.clone()),
                    supervisor_pid: Some(std::process::id()),
                    ui_url: st.ui_url.clone(),
                    store_url: st.store_url.clone(),
                    active_slot: st.active_slot.clone(),
                    ready: Some(st.is_ready()),
                    shutting_down: Some(st.shutting_down),
                    ..Default::default()
                }
            }
            Ok(SuperviseRequest::Shutdown) => {
                {
                    let mut st = lock_or_recover(&state);
                    st.shutting_down = true;
                    st.phase = "stopping".to_string();
                }
                shutdown_notify.notify_waiters();
                SuperviseResponse {
                    ok: true,
                    op: Some("shutdown".into()),
                    phase: Some("stopping".into()),
                    supervisor_pid: Some(std::process::id()),
                    ready: Some(false),
                    shutting_down: Some(true),
                    ..Default::default()
                }
            }
            Ok(SuperviseRequest::Reload) => {
                if let Some((_, _, tx)) = update_ctx {
                    let (rtx, rrx) = tokio::sync::oneshot::channel();
                    if tx.send(SupervisorControlMsg::Reload { reply: rtx }).is_err() {
                        SuperviseResponse::err("supervisor loop is shutting down")
                    } else {
                        match tokio::time::timeout(Duration::from_secs(120), rrx).await {
                            Ok(Ok(r)) => r,
                            Ok(Err(_)) => SuperviseResponse::err("supervisor dropped reload reply"),
                            Err(_) => SuperviseResponse::err("supervisor reload timed out"),
                        }
                    }
                } else {
                    SuperviseResponse::err("live updates are disabled on this supervisor socket")
                }
            }
            Ok(SuperviseRequest::ApplyUpdate {
                slot_id,
                staging_dir,
                bin_path,
                ui_dir,
                repo_dir,
                target_rev,
                expected_version,
                soak_secs,
                force,
            }) => {
                if let Some((layout, owner_tok, tx)) = update_ctx {
                    let resolved = load_layout_upgrade_config(&layout).and_then(|cfg| {
                        let source = resolve_candidate_source_for_config(
                            &cfg,
                            CandidateSourceInput {
                                staging_dir,
                                bin_path,
                                ui_dir,
                                repo_dir,
                                target_rev,
                                skip_frontend: false,
                            },
                        )?;
                        Ok((cfg, source))
                    });
                    match resolved {
                        Err(e) => SuperviseResponse::err(e),
                        Ok((cfg, source)) => {
                            let mut opts = SelfUpdateOpts::new(source);
                            opts.slot_id = slot_id;
                            opts.expected_version = expected_version;
                            opts.force_quarantined = force;
                            opts.allow_source_build =
                                Some(cfg.allow_source_build && !cfg.is_release_artifact_mode());
                            opts.retain_slots = Some(cfg.retain_slots);
                            opts.pre_migrate_backup = Some(cfg.pre_migrate_backup);
                            opts.store_url = lock_or_recover(&state).store_url.clone();
                            opts.auth_token = Some(owner_tok);
                            if let Some(s) = soak_secs {
                                opts.soak_duration = Duration::from_secs(s);
                            }
                            match prepare_self_update(&layout, &opts, None).await {
                                Err(e) => SuperviseResponse::err(e),
                                Ok(prepared) => {
                                    let (rtx, rrx) = tokio::sync::oneshot::channel();
                                    let msg = SupervisorControlMsg::ApplyUpdate {
                                        prepared: Box::new(prepared),
                                        opts: Box::new(opts),
                                        reply: rtx,
                                    };
                                    if let Err(tokio::sync::mpsc::error::SendError(
                                        SupervisorControlMsg::ApplyUpdate {
                                            prepared: dropped_prepared,
                                            opts: dropped_opts,
                                            ..
                                        },
                                    )) = tx.send(msg)
                                    {
                                        cleanup_staging_slot_dir(&dropped_prepared.staged.staging_dir);
                                        let _ = dropped_prepared
                                            .lease_guard
                                            .release(
                                                &layout,
                                                dropped_opts.store_url.as_deref(),
                                                dropped_opts.auth_token.as_ref(),
                                            )
                                            .await;
                                        SuperviseResponse::err("supervisor loop is shutting down")
                                    } else {
                                        match tokio::time::timeout(Duration::from_secs(960), rrx).await {
                                            Ok(Ok(r)) => r,
                                            Ok(Err(_)) => SuperviseResponse::err("supervisor dropped update reply"),
                                            Err(_) => SuperviseResponse::err("supervisor update timed out"),
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    SuperviseResponse::err("live updates are disabled on this supervisor socket")
                }
            }
            Err(e) => SuperviseResponse::err(format!("invalid supervisor request: {e}")),
        },
        Ok(Err(e)) => SuperviseResponse::err(format!("failed reading supervisor request: {e}")),
    };

    if let Ok(mut bytes) = serde_json::to_vec(&resp) {
        bytes.push(b'\n');
        let _ = tokio::time::timeout(io_timeout, async {
            let _ = wr.write_all(&bytes).await;
            let _ = wr.flush().await;
        })
        .await;
    }
}

pub async fn serve_supervise_socket(
    listener: UnixListener,
    expected_uid: u32,
    state: Arc<Mutex<SupervisorStatusState>>,
    shutdown_notify: Arc<Notify>,
    stop: CancellationToken,
) {
    serve_supervise_socket_with_updates(listener, expected_uid, state, shutdown_notify, stop, None)
        .await;
}

async fn serve_supervise_socket_with_updates(
    listener: UnixListener,
    expected_uid: u32,
    state: Arc<Mutex<SupervisorStatusState>>,
    shutdown_notify: Arc<Notify>,
    stop: CancellationToken,
    update_ctx: Option<(SuperviseLayout, Zeroizing<String>, UpdateDispatchTx)>,
) {
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let st = Arc::clone(&state);
                        let notify = Arc::clone(&shutdown_notify);
                        let uctx = update_ctx.clone();
                        tokio::spawn(handle_supervise_conn(stream, expected_uid, st, notify, uctx));
                    }
                    Err(_) => break,
                }
            }
        }
    }
}

/// Sends a single request over `supervise.sock` and returns the parsed [`SuperviseResponse`].
pub async fn send_supervise_request(
    sock_path: &Path,
    req: &SuperviseRequest,
) -> Result<SuperviseResponse, String> {
    let mut stream = UnixStream::connect(sock_path)
        .await
        .map_err(|e| format!("failed to connect to '{}': {e}", sock_path.display()))?;
    let mut payload = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    payload.push(b'\n');
    stream
        .write_all(&payload)
        .await
        .map_err(|e| format!("failed writing supervise request: {e}"))?;
    stream.flush().await.map_err(|e| format!("failed flushing supervise request: {e}"))?;

    let mut reader = TokioBufReader::new(stream.take(MAX_IPC_LINE_BYTES as u64 + 1));
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .await
        .map_err(|e| format!("failed reading supervise response: {e}"))?;
    if n == 0 {
        return Err("supervisor closed socket without responding".into());
    }
    serde_json::from_str::<SuperviseResponse>(line.trim())
        .map_err(|e| format!("invalid supervisor response JSON: {e}"))
}

// ---------------------------------------------------------------------------
// `SuperviseRunner` (`imp up`) Triad Process Orchestration
// ---------------------------------------------------------------------------

/// Controls the remote-device pairing section printed in `imp up`'s text ready banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpReadyPairMode {
    /// Mint and print a non-blocking single-use QR + link + short code when 0 active
    /// devices are paired; otherwise print the reachable URL + `Run imp pair to add another device`.
    AutoWhenUnpaired,
    /// Print the reachable URL + `Run imp pair to add another device` without minting a code.
    CompactOnly,
    /// Print only the local `This computer` line (e.g. when `--pair` output immediately follows).
    LocalOnly,
}

/// Optional context for rendering `imp up`'s human-facing ready access banner.
#[derive(Clone, Copy)]
pub(crate) struct UpReadyBannerCtx<'a> {
    pub ui: Option<&'a dyn crate::UiBackend>,
    pub cfg: Option<&'a Path>,
    pub store: Option<&'a Path>,
    pub principal: Option<&'a str>,
    pub mode: UpReadyPairMode,
    pub allow_tailscale_probe: bool,
    pub interactive_repl: bool,
}

/// Optional banner and interactive REPL configuration for foreground `imp up`.
pub(crate) struct UpForegroundOpts<'a> {
    pub banner: Option<UpReadyBannerCtx<'a>>,
    pub repl: UpReplMode,
}

/// Formats a loopback or wildcard UI URL as `http://localhost:<port>` for human
/// display while leaving explicit non-loopback URLs unchanged. Returns
/// `(display_url, is_loopback)`.
pub(crate) fn format_local_browser_url(ui_url: &str) -> (String, bool) {
    let trimmed = ui_url.trim().trim_end_matches('/');
    let Ok(mut parsed) = reqwest::Url::parse(trimmed) else {
        return (trimmed.to_string(), false);
    };
    let is_local = parsed.host_str().is_some_and(|h| {
        if is_loopback_host(h) {
            return true;
        }
        h.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_unspecified())
    });
    if is_local && parsed.set_host(Some("localhost")).is_ok() {
        return (parsed.as_str().trim_end_matches('/').to_string(), true);
    }
    (trimmed.to_string(), is_local)
}

pub struct SuperviseRunner {
    pub layout: SuperviseLayout,
    pub supervised: bool,
    pub detach: bool,
    pub localhost_only: bool,
    pub output_format: OutputFormat,
}

/// Validates that a non-loopback `imp up` UI bind is strictly gated by
/// `[ui].device_auth = true` so unauthenticated remote access is never exposed.
pub(crate) fn validate_supervised_ui_bind(layout: &SuperviseLayout) -> Result<bool, String> {
    if is_loopback_host(&layout.ui_bind) {
        return Ok(false);
    }
    let auth_mode = crate::store_server::resolve_supervised_auth_mode(
        layout.config_path.as_deref(),
        &layout.config_dir,
    )?;
    if auth_mode.device_auth_dir.is_none() {
        return Err(format!(
            "refusing `imp up` bind on non-loopback '{}' without [ui].device_auth = true (enable device_auth, pass --localhost-only, or bind 127.0.0.1)",
            layout.ui_bind
        ));
    }
    Ok(true)
}

impl SuperviseRunner {
    pub fn from_args(
        args: &UpArgs,
        explicit_config: Option<&Path>,
        explicit_store: Option<&Path>,
        output_format: OutputFormat,
    ) -> Result<Self, String> {
        let mut layout = SuperviseLayout::resolve(
            explicit_config,
            explicit_store,
            args.data_dir.as_deref(),
            args.port,
        )?;
        if args.localhost_only {
            layout.ui_bind = triad::loopback_bind_for(&layout.ui_bind).to_string();
        }
        let _ = validate_supervised_ui_bind(&layout)?;
        Ok(Self {
            layout,
            supervised: args.supervised,
            detach: args.detach,
            localhost_only: args.localhost_only,
            output_format,
        })
    }

    pub(crate) fn spawn_detached_until_ready(&self) -> Result<Value, String> {
        ensure_private_dir_strict(&self.layout.logs_dir)?;
        let _ = ensure_initial_slot_seeded(&self.layout);
        let exe = resolve_active_imp_binary(&self.layout)?;
        let sup_log = open_log_file_0600(&self.layout.logs_dir.join("supervisor.log"))?;

        let mut cmd = Command::new(&exe);
        if let Some(ref cfg) = self.layout.config_path {
            cmd.arg("--config").arg(cfg);
        }
        let backend = resolve_supervised_store_backend(&self.layout)?;
        let state_flag = if triad::binary_supports_state_flag(&exe) { "--state" } else { "--store" };
        cmd.arg("--output-format")
            .arg("jsonl")
            .arg("up")
            .arg("--supervised");
        if backend == SupervisedStoreBackend::Sqlite {
            cmd.arg(state_flag).arg(&self.layout.store_path);
        }
        cmd.arg("--data-dir")
            .arg(&self.layout.state_dir)
            .arg("--port")
            .arg(self.layout.ui_port.to_string())
            .env(ENV_SUPERVISE_DETACHED, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(sup_log));
        if self.localhost_only && triad::binary_supports_lan_ui_bind(&exe) {
            cmd.arg("--localhost-only");
        }

        // `kill_on_drop = false` keeps PR_SET_PDEATHSIG unarmed so the detached
        // supervisor outlives this parent CLI process cleanly.
        let mut group = ChildProcessGroup::spawn(cmd, false)
            .map_err(|e| format!("failed to spawn detached supervisor: {e}"))?;
        let (_, stdout_opt, _) = group.take_std_pipes();
        let stdout = stdout_opt.ok_or_else(|| "detached supervisor missing stdout".to_string())?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut br = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match br.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                            if val["event"].as_str() == Some("triad_ready") {
                                let _ = tx.send(val);
                                break;
                            }
                        }
                    }
                }
            }
        });

        let spinner = crate::cli::style::Spinner::start_if(
            self.output_format == OutputFormat::Text,
            "Starting detached Impromptu supervisor...",
        );
        let ready = match rx.recv_timeout(DETACH_READY_TIMEOUT) {
            Ok(v) => v,
            Err(e) => {
                spinner.finish_clear();
                let _ = group.kill_group();
                let _ = group.wait();
                return Err(format!(
                    "detached supervisor failed to become ready ({e}); check {}",
                    self.layout.logs_dir.join("supervisor.log").display()
                ));
            }
        };
        group.disarm();
        spinner.finish_clear();
        Ok(ready)
    }

    pub(crate) async fn run_detached_parent(
        &self,
        banner: Option<UpReadyBannerCtx<'_>>,
    ) -> Result<Value, String> {
        let ready = self.spawn_detached_until_ready()?;

        match self.output_format {
            OutputFormat::Json | OutputFormat::Jsonl => {
                println!("{ready}");
            }
            OutputFormat::Text => {
                let t = crate::cli::style::Theme::stdout();
                let ui_url = ready["ui_url"].as_str().unwrap_or("");
                let ui_bind = ready["ui_bind"].as_str().unwrap_or(&self.layout.ui_bind);
                let (display_ui_url, _) = format_local_browser_url(ui_url);
                let store_url = ready["store_url"].as_str().unwrap_or("");
                let sock = self.layout.supervise_sock.display().to_string();
                if t.is_human() {
                    let badge = t.ok(&format!("{} detached", t.glyphs().ok));
                    let path_max = t.columns.saturating_sub(16).max(20);
                    let rows = [
                        ("UI", t.code(&display_ui_url)),
                        ("Store", t.accent(store_url)),
                        ("PID", t.bold(&ready["supervisor_pid"].to_string())),
                        ("Socket", t.dim(&t.fit_path(&sock, path_max))),
                    ];
                    println!("{}", t.card("Impromptu supervisor", Some(&badge), &rows));
                } else {
                    println!(
                        "Impromptu detached supervisor started (pid={}, ui={}, store={}, sock={})",
                        ready["supervisor_pid"], display_ui_url, store_url, sock
                    );
                }
                if let Some(ctx) = banner.filter(|_| !self.supervised && !crate::cli::style::is_agent())
                {
                    crate::cli::lifecycle::print_up_ready_access_banner(
                        &self.layout,
                        ui_url,
                        ui_bind,
                        ctx,
                    )
                    .await;
                }
            }
        }
        let _ = std::io::stdout().flush();
        Ok(ready)
    }

    pub async fn run(&self) -> Result<(), String> {
        self.run_with_foreground_opts(UpForegroundOpts {
            banner: None,
            repl: UpReplMode::Disabled,
        })
        .await
    }

    /// Runs the foreground supervisor with an injected interactive `imp>` REPL
    /// reader/writer pair (for embedded callers and integration tests).
    pub async fn run_with_repl_io(&self, repl_io: UpReplIo) -> Result<(), String> {
        self.run_with_foreground_opts(UpForegroundOpts {
            banner: None,
            repl: UpReplMode::Injected(repl_io),
        })
        .await
    }

    pub(crate) async fn run_with_foreground_opts(
        &self,
        opts: UpForegroundOpts<'_>,
    ) -> Result<(), String> {
        if self.detach && std::env::var_os(ENV_SUPERVISE_DETACHED).is_none() {
            let _ = self.run_detached_parent(opts.banner).await?;
            return Ok(());
        }

        let startup_bin_id = std::env::current_exe().ok().and_then(|p| binary_identity(&p));
        let _recovery = recover_update_journal_on_boot(&self.layout)?;
        let boot = bootstrap_zero_config(&self.layout).await?;
        let _ = ensure_initial_slot_seeded(&self.layout);
        let active_slot = read_slot_symlink(&self.layout.current_slot_link()).ok().flatten();
        let imp_bin = resolve_active_imp_binary(&self.layout)?;
        let active_commit = resolve_active_commit_stamp(
            &imp_bin,
            active_slot.as_deref(),
            &self.layout.slots_dir,
            startup_bin_id,
            crate::cli::version::build_commit_stamp().as_deref(),
        )
        .await;

        let (listener, expected_uid) = bind_supervise_socket(&self.layout.supervise_sock).await?;
        let mut init_state = SupervisorStatusState::new(active_slot);
        init_state.startup_bin_id = startup_bin_id;
        init_state.active_commit = active_commit;
        let status_state = Arc::new(Mutex::new(init_state));
        let shutdown_notify = Arc::new(Notify::new());
        let ipc_stop = CancellationToken::new();
        let (update_tx, update_rx) = tokio::sync::mpsc::unbounded_channel();
        let ipc_task = tokio::spawn(serve_supervise_socket_with_updates(
            listener,
            expected_uid,
            Arc::clone(&status_state),
            Arc::clone(&shutdown_notify),
            ipc_stop.clone(),
            Some((self.layout.clone(), boot.owner_token.clone(), update_tx)),
        ));

        let res = self
            .run_supervision_loop(
                imp_bin,
                &boot,
                &status_state,
                &shutdown_notify,
                update_rx,
                opts,
            )
            .await;

        ipc_stop.cancel();
        let _ = ipc_task.await;
        let _ = fs::remove_file(&self.layout.supervise_sock);
        res
    }

    async fn start_triad(
        &self,
        imp_bin: &Path,
        boot: &BootstrappedSecrets,
        triad: &mut TriadChildren,
        status_state: &Arc<Mutex<SupervisorStatusState>>,
    ) -> Result<(String, String), String> {
        let (mut state_proc, store_url) = spawn_state_process(
            imp_bin,
            &self.layout,
            Some(boot.ts_bridge_token.as_str()),
            0,
        )?;
        if let Err(e) =
            wait_for_readyz(&format!("{store_url}/readyz"), STATE_READYZ_TIMEOUT, None, None).await
        {
            triad.state = Some(state_proc);
            triad.stop_all_reverse();
            return Err(e);
        }
        state_proc.ready = true;
        triad.state = Some(state_proc);

        let (mut ui_proc, ui_url) = match spawn_ui_process(
            imp_bin,
            &self.layout,
            &store_url,
            Some(boot.owner_token.as_str()),
            Some(boot.ts_bridge_token.as_str()),
            0,
        ) {
            Ok(v) => v,
            Err(e) => {
                triad.stop_all_reverse();
                return Err(e);
            }
        };
        if let Err(e) =
            wait_for_readyz(&format!("{ui_url}/readyz"), UI_READYZ_TIMEOUT, None, None).await
        {
            triad.ui = Some(ui_proc);
            triad.stop_all_reverse();
            return Err(e);
        }
        let ui_bind = ui_proc
            .bind_host
            .clone()
            .unwrap_or_else(|| self.layout.ui_bind.clone());
        ui_proc.ready = true;
        triad.ui = Some(ui_proc);

        let agent_proc = match spawn_agent_process(
            imp_bin,
            &self.layout,
            &store_url,
            &boot.agent_token,
            0,
            Some(Arc::clone(&triad.setup_notify)),
        ) {
            Ok(a) => a,
            Err(e) => {
                triad.stop_all_reverse();
                return Err(e);
            }
        };
        triad.agent = Some(agent_proc);

        {
            let mut st = lock_or_recover(status_state);
            if !st.shutting_down {
                st.phase = "running".to_string();
            }
            st.store_url = Some(store_url.clone());
            st.ui_url = Some(ui_url.clone());
            st.ui_bind = Some(ui_bind);
            st.procs = triad.snapshots();
        }
        Ok((store_url, ui_url))
    }

    async fn run_supervision_loop(
        &self,
        mut imp_bin: PathBuf,
        boot: &BootstrappedSecrets,
        status_state: &Arc<Mutex<SupervisorStatusState>>,
        shutdown_notify: &Arc<Notify>,
        mut update_rx: tokio::sync::mpsc::UnboundedReceiver<SupervisorControlMsg>,
        opts: UpForegroundOpts<'_>,
    ) -> Result<(), String> {
        let UpForegroundOpts { banner, repl } = opts;
        let repl_enabled = repl.is_enabled()
            && !self.supervised
            && self.output_format == OutputFormat::Text
            && !crate::cli::style::is_agent();
        let mut triad = TriadChildren::new();
        let setup_notify = Arc::clone(&triad.setup_notify);
        let mut lead_sup = LeadSupervisor::new();
        let spinner = crate::cli::style::Spinner::start_if(
            self.output_format == OutputFormat::Text,
            "Booting Impromptu triad (state, ui, lead)...",
        );
        let (mut store_url, ui_url) =
            self.start_triad(&imp_bin, boot, &mut triad, status_state).await?;
        if lock_or_recover(status_state).shutting_down {
            spinner.finish_clear();
            triad.stop_all_reverse();
            let mut st = lock_or_recover(status_state);
            st.phase = "stopped".to_string();
            st.procs.clear();
            st.lead = LeadAgentSnapshot::default();
            return Ok(());
        }
        lead_sup
            .reset_and_reconcile(&imp_bin, &self.layout, &mut triad, status_state)
            .await;
        spinner.finish_clear();

        let (lead_snap, active_ui_bind) = {
            let st = lock_or_recover(status_state);
            (
                st.lead.clone(),
                st.ui_bind.clone().unwrap_or_else(|| self.layout.ui_bind.clone()),
            )
        };
        let ready_json = json!({
            "event": "triad_ready",
            "supervised": self.supervised,
            "supervisor_pid": std::process::id(),
            "ui_url": ui_url,
            "ui_bind": active_ui_bind,
            "store_url": store_url,
            "supervise_sock": self.layout.supervise_sock,
            "store_path": self.layout.store_path,
            "lead": lead_snap,
        });
        match self.output_format {
            OutputFormat::Json | OutputFormat::Jsonl => println!("{ready_json}"),
            OutputFormat::Text => {
                let t = crate::cli::style::Theme::stdout();
                let (display_ui_url, _) = format_local_browser_url(&ui_url);
                let sock = self.layout.supervise_sock.display().to_string();
                if t.is_human() {
                    let g = t.glyphs();
                    let badge = t.ok(&format!("{} ready", g.ok));
                    let path_max = t.columns.saturating_sub(16).max(20);
                    let lead_summary = lead_snap.format_summary();
                    let lead_styled = match lead_snap.state {
                        LeadAgentState::Ready => format!("{} {}", t.ok(g.ok), t.bold(&lead_summary)),
                        LeadAgentState::WaitingForProvider | LeadAgentState::Degraded => {
                            format!("{} {}", t.warn(g.warn), t.warn(&lead_summary))
                        }
                        LeadAgentState::Stopped => format!("{} {}", t.dim(g.dot), t.dim(&lead_summary)),
                    };
                    let rows = [
                        ("UI", t.code(&display_ui_url)),
                        ("Store", t.accent(&store_url)),
                        ("Lead", lead_styled),
                        ("Socket", t.dim(&t.fit_path(&sock, path_max))),
                    ];
                    println!("{}", t.card("Impromptu triad", Some(&badge), &rows));
                } else {
                    println!(
                        "Impromptu triad ready: ui={display_ui_url} store={store_url} agent=lead lead={} (sock={sock})",
                        lead_snap.state.as_str()
                    );
                }
                if let Some(ctx) = banner.filter(|_| !self.supervised && !crate::cli::style::is_agent())
                {
                    crate::cli::lifecycle::print_up_ready_access_banner(
                        &self.layout,
                        &ui_url,
                        &active_ui_bind,
                        ctx,
                    )
                    .await;
                }
                if repl_enabled {
                    if t.is_human() {
                        println!();
                    }
                    println!("{}", repl::render_repl_command_bar(t));
                } else if t.is_human() {
                    println!("{}", t.dim("  Press Ctrl-C to stop all supervised processes."));
                }
            }
        }
        let _ = std::io::stdout().flush();

        let repl_stop = CancellationToken::new();
        let _repl_stop_guard = repl_stop.clone().drop_guard();
        let (notice_tx, repl_task) = if repl_enabled {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mk_session = |bin: PathBuf| repl::UpReplSession {
                imp_bin: bin,
                dispatch_env: ReplDispatchEnv::from_layout(&self.layout),
                fallback_ui_url: ui_url.clone(),
                status_state: Arc::clone(status_state),
                shutdown_notify: Arc::clone(shutdown_notify),
                stop: repl_stop.clone(),
                notice_rx: rx,
            };
            match repl {
                UpReplMode::Disabled => (None, None),
                UpReplMode::Stdio => {
                    let bin = std::env::current_exe().unwrap_or_else(|_| imp_bin.clone());
                    (Some(tx), Some(tokio::spawn(repl::run_up_repl_stdio(mk_session(bin)))))
                }
                UpReplMode::Injected(io) => {
                    let bin = io.imp_bin.clone().unwrap_or_else(|| imp_bin.clone());
                    (Some(tx), Some(tokio::spawn(repl::run_up_repl_injected(io, mk_session(bin)))))
                }
            }
        } else {
            (None, None)
        };
        lead_sup.set_notice_sender(notice_tx.clone());

        let mut poll = tokio::time::interval(Duration::from_millis(150));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut state_restarts = VecDeque::new();
        let mut ui_restarts = VecDeque::new();
        let mut agent_restarts = VecDeque::new();
        let mut loop_res: Result<(), String> = Ok(());

        let sig_fut = wait_shutdown_signal();
        tokio::pin!(sig_fut);

        loop {
            tokio::select! {
                biased;
                _ = &mut sig_fut => {
                    let mut st = lock_or_recover(status_state);
                    st.shutting_down = true;
                    st.phase = "stopping".to_string();
                    break;
                }
                () = shutdown_notify.notified() => break,
                Some(ctrl_msg) = update_rx.recv() => match ctrl_msg {
                    SupervisorControlMsg::ApplyUpdate { prepared, opts, reply: reply_tx } => {
                        let canary_passed = prepared.staged.canary_passed;
                        let prev_lead_pid = triad.lead.as_ref().map(|c| c.group.id());
                        let mut live_store = Some(store_url.clone());
                        let resp = match apply_prepared_update_to_triad(
                            &self.layout,
                            *prepared,
                            TriadUpdateCtx {
                                triad: &mut triad,
                                boot,
                                status_state,
                                live_store_url: &mut live_store,
                            },
                            &opts,
                            None,
                        ).await {
                            Ok(outcome) => {
                                if triad.lead.is_none() {
                                    if let Some(pid) = prev_lead_pid {
                                        mark_lead_offline_if_pid(&self.layout.store_path, pid).await;
                                    }
                                }
                                if let Some(u) = live_store {
                                    store_url = u;
                                }
                                if let Ok(next_bin) = resolve_active_imp_binary(&self.layout) {
                                    imp_bin = next_bin;
                                }
                                let (cur_slot, startup_bin_id) = {
                                    let st = lock_or_recover(status_state);
                                    (st.active_slot.clone(), st.startup_bin_id)
                                };
                                let next_commit = resolve_active_commit_stamp(
                                    &imp_bin,
                                    cur_slot.as_deref(),
                                    &self.layout.slots_dir,
                                    startup_bin_id,
                                    crate::cli::version::build_commit_stamp().as_deref(),
                                )
                                .await;
                                state_restarts.clear();
                                ui_restarts.clear();
                                agent_restarts.clear();
                                lead_sup
                                    .reset_and_reconcile(&imp_bin, &self.layout, &mut triad, status_state)
                                    .await;
                                let mut st = lock_or_recover(status_state);
                                st.active_commit = next_commit;
                                SuperviseResponse {
                                    ok: matches!(outcome, SelfUpdateOutcome::Applied { .. }),
                                    op: Some("apply_update".into()),
                                    phase: Some(st.phase.clone()),
                                    supervisor_pid: Some(std::process::id()),
                                    ui_url: st.ui_url.clone(),
                                    store_url: st.store_url.clone(),
                                    active_slot: st.active_slot.clone(),
                                    commit: st.active_commit.clone(),
                                    ready: Some(st.is_ready()),
                                    lead: Some(st.lead.clone()),
                                    canary_passed: Some(canary_passed),
                                    update_outcome: Some(outcome),
                                    ..Default::default()
                                }
                            }
                            Err(e) => {
                                if let Ok(next_bin) = resolve_active_imp_binary(&self.layout) {
                                    let (cur_slot, startup_bin_id) = {
                                        let st = lock_or_recover(status_state);
                                        (st.active_slot.clone(), st.startup_bin_id)
                                    };
                                    let next_commit = resolve_active_commit_stamp(
                                        &next_bin,
                                        cur_slot.as_deref(),
                                        &self.layout.slots_dir,
                                        startup_bin_id,
                                        crate::cli::version::build_commit_stamp().as_deref(),
                                    )
                                    .await;
                                    lock_or_recover(status_state).active_commit = next_commit;
                                }
                                if triad.lead.is_none() {
                                    if let Some(pid) = prev_lead_pid {
                                        mark_lead_offline_if_pid(&self.layout.store_path, pid).await;
                                    }
                                    lead_sup.mark_stopped(status_state);
                                }
                                SuperviseResponse::err(e)
                            }
                        };
                        let _ = reply_tx.send(resp);
                    }
                    SupervisorControlMsg::Reload { reply: reply_tx } => {
                        let resp = match resolve_active_imp_binary(&self.layout) {
                            Err(e) => SuperviseResponse::err(e),
                            Ok(next_bin) => {
                                let next_slot =
                                    read_slot_symlink(&self.layout.current_slot_link()).ok().flatten();
                                {
                                    let mut st = lock_or_recover(status_state);
                                    st.phase = "restarting".to_string();
                                }
                                let prev_lead_pid = triad.lead.as_ref().map(|c| c.group.id());
                                triad.stop_all_reverse();
                                if let Some(pid) = prev_lead_pid {
                                    mark_lead_offline_if_pid(&self.layout.store_path, pid).await;
                                }
                                match self.start_triad(&next_bin, boot, &mut triad, status_state).await {
                                    Ok((new_store_url, _)) => {
                                        store_url = new_store_url;
                                        imp_bin = next_bin;
                                        state_restarts.clear();
                                        ui_restarts.clear();
                                        agent_restarts.clear();
                                        lead_sup
                                            .reset_and_reconcile(
                                                &imp_bin,
                                                &self.layout,
                                                &mut triad,
                                                status_state,
                                            )
                                            .await;
                                        let startup_bin_id =
                                            lock_or_recover(status_state).startup_bin_id;
                                        let next_commit = resolve_active_commit_stamp(
                                            &imp_bin,
                                            next_slot.as_deref(),
                                            &self.layout.slots_dir,
                                            startup_bin_id,
                                            crate::cli::version::build_commit_stamp().as_deref(),
                                        )
                                        .await;
                                        let mut st = lock_or_recover(status_state);
                                        st.active_slot = next_slot;
                                        st.active_commit = next_commit;
                                        SuperviseResponse {
                                            ok: true,
                                            op: Some("reload".into()),
                                            phase: Some(st.phase.clone()),
                                            supervisor_pid: Some(std::process::id()),
                                            ui_url: st.ui_url.clone(),
                                            store_url: st.store_url.clone(),
                                            active_slot: st.active_slot.clone(),
                                            commit: st.active_commit.clone(),
                                            ready: Some(st.is_ready()),
                                            processes: Some(st.procs.clone()),
                                            lead: Some(st.lead.clone()),
                                            ..Default::default()
                                        }
                                    }
                                    Err(e) => {
                                        lead_sup.mark_stopped(status_state);
                                        let mut st = lock_or_recover(status_state);
                                        st.phase = "degraded".to_string();
                                        st.procs = triad.snapshots();
                                        SuperviseResponse::err(format!(
                                            "failed reloading triad onto '{}': {e}",
                                            next_bin.display()
                                        ))
                                    }
                                }
                            }
                        };
                        let _ = reply_tx.send(resp);
                    }
                },
                () = setup_notify.notified() => {
                    if lock_or_recover(status_state).shutting_down {
                        break;
                    }
                    lead_sup
                        .reconcile(&imp_bin, &self.layout, &mut triad, status_state, true)
                        .await;
                }
                _ = poll.tick() => {
                    if lock_or_recover(status_state).shutting_down {
                        break;
                    }
                    if let Some((prev, st)) = check_child_exited(&mut triad.state) {
                        if !record_restart_within_window(&mut state_restarts) {
                            loop_res =
                                Err(format!("imp state exited repeatedly ({st}); giving up"));
                            break;
                        }
                        repl::emit_supervisor_notice(
                            &self.layout,
                            notice_tx.as_ref(),
                            &format!(
                                "[imp up] imp state exited unexpectedly ({st}); restarting triad"
                            ),
                        );
                        let prev_lead_pid = triad.lead.as_ref().map(|c| c.group.id());
                        triad.stop_all_reverse();
                        if let Some(pid) = prev_lead_pid {
                            mark_lead_offline_if_pid(&self.layout.store_path, pid).await;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        match self.start_triad(&imp_bin, boot, &mut triad, status_state).await {
                            Ok((next_store_url, _)) => store_url = next_store_url,
                            Err(err) => {
                                loop_res = Err(err);
                                break;
                            }
                        }
                        if let Some(ref mut c) = triad.state {
                            c.restarts = prev + 1;
                        }
                        {
                            let mut st = lock_or_recover(status_state);
                            st.procs = triad.snapshots();
                        }
                        lead_sup
                            .reset_and_reconcile(&imp_bin, &self.layout, &mut triad, status_state)
                            .await;
                        continue;
                    }
                    if let Some((prev, st)) = check_child_exited(&mut triad.ui) {
                        if !record_restart_within_window(&mut ui_restarts) {
                            loop_res = Err(format!("imp ui exited repeatedly ({st}); giving up"));
                            break;
                        }
                        repl::emit_supervisor_notice(
                            &self.layout,
                            notice_tx.as_ref(),
                            &format!("[imp up] imp ui exited unexpectedly ({st}); restarting ui"),
                        );
                        if let Some(mut old_ui) = triad.ui.take() {
                            old_ui.stop_reverse_graceful();
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        let (mut new_ui, new_ui_url) = match spawn_ui_process(
                            &imp_bin,
                            &self.layout,
                            &store_url,
                            Some(boot.owner_token.as_str()),
                            Some(boot.ts_bridge_token.as_str()),
                            prev + 1,
                        ) {
                            Ok(v) => v,
                            Err(err) => {
                                loop_res = Err(err);
                                break;
                            }
                        };
                        if let Err(err) = wait_for_readyz(
                            &format!("{new_ui_url}/readyz"),
                            UI_READYZ_TIMEOUT,
                            None,
                            None,
                        )
                        .await
                        {
                            triad.ui = Some(new_ui);
                            loop_res = Err(err);
                            break;
                        }
                        let new_ui_bind = new_ui.bind_host.clone();
                        new_ui.ready = true;
                        triad.ui = Some(new_ui);
                        {
                            let mut st = lock_or_recover(status_state);
                            st.ui_url = Some(new_ui_url);
                            if let Some(b) = new_ui_bind {
                                st.ui_bind = Some(b);
                            }
                        }
                    }
                    if let Some((prev, st)) = check_child_exited(&mut triad.agent) {
                        if !record_restart_within_window(&mut agent_restarts) {
                            loop_res =
                                Err(format!("imp agent exited repeatedly ({st}); giving up"));
                            break;
                        }
                        repl::emit_supervisor_notice(
                            &self.layout,
                            notice_tx.as_ref(),
                            &format!(
                                "[imp up] imp agent exited unexpectedly ({st}); restarting lead agent"
                            ),
                        );
                        if let Some(mut old_agent) = triad.agent.take() {
                            old_agent.stop_reverse_graceful();
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        match spawn_agent_process(
                            &imp_bin,
                            &self.layout,
                            &store_url,
                            &boot.agent_token,
                            prev + 1,
                            Some(Arc::clone(&triad.setup_notify)),
                        ) {
                            Ok(agent) => triad.agent = Some(agent),
                            Err(err) => {
                                loop_res = Err(err);
                                break;
                            }
                        }
                    }
                    lead_sup
                        .reconcile(&imp_bin, &self.layout, &mut triad, status_state, false)
                        .await;
                    let snaps = triad.snapshots();
                    lock_or_recover(status_state).procs = snaps;
                }
            }
        }

        repl_stop.cancel();
        if let Some(task) = repl_task {
            let _ = task.await;
        }
        let stopped_lead_pid = triad.lead.as_ref().map(|c| c.group.id());
        triad.stop_all_reverse();
        if let Some(pid) = stopped_lead_pid {
            mark_lead_offline_if_pid(&self.layout.store_path, pid).await;
        }
        let mut st = lock_or_recover(status_state);
        st.phase = "stopped".to_string();
        st.procs.clear();
        st.lead = LeadAgentSnapshot::default();
        loop_res
    }
}
