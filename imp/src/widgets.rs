//! [`UiBackend`] dispatch helpers, headless `[ui].enabled` probing, and detached `imp ui` spawning.

use crate::EngineOpts;
use impromptu_core::Context;
use impromptu_core::config::{config_path, is_child_agent_process, resolve_config_path, try_load_config_section};
use impromptu_core::child::ChildProcessGroup;
use impromptu_turn::ContextTurnExt;
use impromptu_store::{
    canonical_store_path_str, ensure_store_daemon_for_target, is_memory_target,
    is_remote_store_target, resolve_shared_store_socket_path, resolve_store_db_path,
    resolve_ui_discovery_path,
};
use impromptu_swarm::DEFAULT_STALE_AFTER_SECS;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::TryLockError;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const UI_PEER_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const EXISTING_UI_PEER_PROBE_BUDGET: Duration = Duration::from_secs(6);
const EXISTING_UI_PEER_RETRY_DELAY: Duration = Duration::from_millis(100);
// Unoptimized debug `imp ui` takes ~4.8s to initialize built-in plugins before binding.
const UI_PEER_READY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct UiCliArgs {
    #[arg(long, hide = true)]
    pub watch_exe: Option<PathBuf>,
    #[arg(long, hide = true)]
    pub reexec_args_json: Option<String>,
    #[command(subcommand)]
    pub command: Option<crate::cli::UiCommand>,
    #[arg(long, default_value = "127.0.0.1", help = "Bind address")]
    pub bind: String,
    #[arg(long, default_value_t = 7700, help = "TCP port")]
    pub port: u16,
    #[arg(long, help = "Allow binding to a non-loopback address")]
    pub allow_remote: bool,
    #[arg(
        long = "no-auth",
        conflicts_with = "auth_token",
        help = "Allow --allow-remote or non-loopback bind without an auth token (trusted networks only)"
    )]
    pub no_auth: bool,
    #[arg(
        long,
        help = "Auth token required with --allow-remote or non-loopback bind (or IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN / [ui].auth_token)"
    )]
    pub auth_token: Option<String>,
    #[arg(long, default_value_t = DEFAULT_STALE_AFTER_SECS, help = "Stale timeout (secs)")]
    pub stale_secs: u64,
    #[arg(
        long,
        conflicts_with = "no_hot_reload",
        help = "Force-enable hot reload for binary updates and frontend .ts/.tsx/assets (default: on)"
    )]
    pub hot_reload: bool,
    #[arg(
        long = "no-hot-reload",
        conflicts_with = "hot_reload",
        help = "Disable hot reload for binary updates and frontend .ts/.tsx/assets"
    )]
    pub no_hot_reload: bool,
}

impl Default for UiCliArgs {
    fn default() -> Self {
        Self {
            watch_exe: None,
            reexec_args_json: None,
            command: None,
            bind: "127.0.0.1".into(),
            port: 7700,
            allow_remote: false,
            no_auth: false,
            auth_token: None,
            stale_secs: DEFAULT_STALE_AFTER_SECS,
            hot_reload: false,
            no_hot_reload: false,
        }
    }
}

/// Options forwarded from agent CLI flags into [`UiBackend::wire`].
#[derive(Debug, Clone, Default)]
pub struct UiWireOpts<'a> {
    pub ui: bool,
    pub ui_port: Option<u16>,
    pub store: Option<&'a Path>,
    pub store_socket: Option<&'a Path>,
    pub builtin_plugin_roots: &'a [PathBuf],
}

/// Opaque handle to a running background UI server wired into `Agent`.
#[async_trait::async_trait]
pub trait UiHandle: Send + Sync {
    async fn shutdown(self: Box<Self>);
}

/// Authorization scope granted to a paired mobile or browser device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairScope {
    Owner,
    ReadOnly,
}

impl PairScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::ReadOnly => "read_only",
        }
    }
}

/// Parameters for minting an offline single-use device pairing offer via [`UiBackend`].
#[derive(Debug, Clone)]
pub struct PairCreateRequest {
    pub config_path: Option<PathBuf>,
    pub store_paths: Vec<PathBuf>,
    pub principal: String,
    pub scope: PairScope,
    pub ttl_secs: u64,
    pub label: Option<String>,
    pub base_url_override: Option<String>,
}

/// Newly minted single-use pairing offer returned once to the initiating local operator.
#[derive(Clone, Serialize)]
pub struct PairCreateOutput {
    pub pairing_id: String,
    pub code: String,
    pub qr_code: String,
    pub qr_uri: Option<String>,
    pub web_pair_url: Option<String>,
    pub base_url: String,
    pub local_base_url: String,
    pub instance_id: String,
    pub principal: String,
    pub scopes: Vec<PairScope>,
    pub label: Option<String>,
    pub expires_in: u64,
    pub expires_at_ms: i64,
    pub auth_dir: PathBuf,
    pub device_auth_enabled: bool,
    pub public_url: Option<String>,
}

impl fmt::Debug for PairCreateOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairCreateOutput")
            .field("pairing_id", &self.pairing_id)
            .field("base_url", &self.base_url)
            .field("instance_id", &self.instance_id)
            .field("principal", &self.principal)
            .field("scopes", &self.scopes)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

/// Scrubbed metadata for a paired device listed via `imp pair list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceSummary {
    pub device_id: String,
    pub label: String,
    pub platform: Option<String>,
    pub app_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale_login: Option<String>,
    pub principal: String,
    pub scopes: Vec<PairScope>,
    pub created_at_ms: i64,
    pub last_seen_ms: i64,
    pub refresh_expires_at_ms: i64,
    pub revoked_at_ms: Option<i64>,
    pub revoke_reason: Option<String>,
    pub current: bool,
}

/// Outcome of `imp pair revoke (<DEVICE_ID> | --all)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairRevokeOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub all: bool,
    pub already_revoked: bool,
    pub revoked_count: usize,
}

/// Inversion trait allowing `impromptu` to wire a web UI without knowing HTTP server details.
#[async_trait::async_trait]
pub trait UiBackend: Send + Sync {
    fn as_any(&self) -> &dyn std::any::Any;

    /// Returns domain `core::rpc` contract methods owned by this UI backend (e.g. `widget/action`).
    fn rpc_contract_methods(&self) -> Vec<impromptu_core::rpc::MethodSpec> {
        Vec::new()
    }

    /// Returns true if an explicit UI auth token is configured in the process environment.
    fn has_env_auth_token(&self) -> bool {
        false
    }

    /// Mints a single-use pairing offer against `<auth_dir>/devices.db` (`0600`).
    fn pair_create(&self, _req: PairCreateRequest) -> Result<PairCreateOutput, String> {
        Err("UI backend does not support device pairing; attach a UiBackend via Agent::with_ui(...)".into())
    }

    /// Lists scrubbed paired-device metadata from `<auth_dir>/devices.db` (`0600`).
    fn pair_list(
        &self,
        _config_path: Option<&Path>,
        _store_paths: &[PathBuf],
    ) -> Result<Vec<PairedDeviceSummary>, String> {
        Err("UI backend does not support listing paired devices; attach a UiBackend via Agent::with_ui(...)".into())
    }

    /// Revokes a single device or all active devices in `<auth_dir>/devices.db` (`0600`).
    fn pair_revoke(
        &self,
        _config_path: Option<&Path>,
        _store_paths: &[PathBuf],
        _device_id: Option<&str>,
        _all: bool,
    ) -> Result<PairRevokeOutput, String> {
        Err("UI backend does not support revoking paired devices; attach a UiBackend via Agent::with_ui(...)".into())
    }

    /// Encodes `payload` as an ISO/IEC 18004 QR code rendered in compact Unicode half-blocks.
    fn render_qr_terminal(&self, _payload: &str) -> Result<String, String> {
        Err("UI backend does not support terminal QR rendering".into())
    }

    async fn run_subcommand(
        &self,
        store: Option<&Path>,
        cfg: Option<&Path>,
        has_br: bool,
        args: UiCliArgs,
    ) -> Result<(), String>;

    async fn wire(
        &self,
        opts: UiWireOpts<'_>,
        resolved_store: Option<&Path>,
        idle: bool,
        ctx: &mut Context,
    ) -> Result<(bool, Option<Box<dyn UiHandle>>), String>;
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct UiEnabledOnly {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct UiPeerDescriptor {
    pid: u32,
    url: String,
    port: u16,
    store_path: String,
}

fn normalize_probe_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("http://0.0.0.0") {
        return format!("http://127.0.0.1{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("http://[::]") {
        return format!("http://[::1]{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("https://0.0.0.0") {
        return format!("https://127.0.0.1{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("https://[::]") {
        return format!("https://[::1]{rest}");
    }
    trimmed.to_string()
}

fn pid_is_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        let stat_p = format!("/proc/{pid}/stat");
        match std::fs::read_to_string(stat_p) {
            Ok(raw) => raw
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .is_none_or(|st| st != "Z"),
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        pid > 0
    }
}

#[derive(Clone, Copy, Debug)]
struct PeerProbePolicy {
    budget: Duration,
    probe_timeout: Duration,
    retry_delay: Duration,
}

fn ui_peer_descriptor_matches(
    desc: &UiPeerDescriptor,
    canonical_store: &str,
    requested_port: Option<u16>,
) -> bool {
    let desc_canonical = canonical_store_path_str(Path::new(&desc.store_path));
    if desc_canonical != canonical_store {
        return false;
    }
    requested_port.filter(|&p| p != 0).is_none_or(|p| desc.port == p)
}

async fn ui_peer_matches_and_healthy(
    desc: &UiPeerDescriptor,
    canonical_store: &str,
    requested_port: Option<u16>,
) -> bool {
    if !pid_is_alive(desc.pid) || !ui_peer_descriptor_matches(desc, canonical_store, requested_port)
    {
        return false;
    }
    let health_url = format!("{}/healthz", normalize_probe_url(&desc.url));
    crate::event_router::probe_http_ok(&health_url, UI_PEER_PROBE_TIMEOUT).await
}

/// Retries `/healthz` within `policy.budget` while a matching peer PID stays alive so a
/// transient stall under load does not unlink a live `.ui.json` and spawn a duplicate `imp ui`.
async fn wait_existing_ui_peer_healthy_with<A, P, Fut>(
    desc: &UiPeerDescriptor,
    canonical_store: &str,
    requested_port: Option<u16>,
    policy: PeerProbePolicy,
    mut is_alive: A,
    mut probe: P,
) -> bool
where
    A: FnMut(u32) -> bool,
    P: FnMut(String, Duration) -> Fut,
    Fut: Future<Output = bool>,
{
    if !ui_peer_descriptor_matches(desc, canonical_store, requested_port) {
        return false;
    }
    let health_url = format!("{}/healthz", normalize_probe_url(&desc.url));
    let deadline = tokio::time::Instant::now() + policy.budget;
    while is_alive(desc.pid) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        if probe(health_url.clone(), remaining.min(policy.probe_timeout)).await {
            return true;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() || !is_alive(desc.pid) {
            break;
        }
        tokio::time::sleep(remaining.min(policy.retry_delay)).await;
    }
    false
}

async fn wait_existing_ui_peer_healthy(
    desc: &UiPeerDescriptor,
    canonical_store: &str,
    requested_port: Option<u16>,
) -> bool {
    let policy = PeerProbePolicy {
        budget: EXISTING_UI_PEER_PROBE_BUDGET,
        probe_timeout: UI_PEER_PROBE_TIMEOUT,
        retry_delay: EXISTING_UI_PEER_RETRY_DELAY,
    };
    wait_existing_ui_peer_healthy_with(
        desc,
        canonical_store,
        requested_port,
        policy,
        pid_is_alive,
        |url, timeout| async move { crate::event_router::probe_http_ok(&url, timeout).await },
    )
    .await
}

/// Read only `[ui].enabled` dynamically without pulling UI configuration structs into `core`.
pub(crate) fn is_ui_enabled(cfg: Option<&Path>) -> Result<bool, String> {
    let Some(p) = resolve_config_path(cfg) else {
        return Ok(false);
    };
    if !p.exists() {
        return Ok(false);
    }
    Ok(try_load_config_section::<UiEnabledOnly>(&p, "ui")?.enabled)
}

fn push_common_ui_args(cmd: &mut Command, store: Option<&Path>, cfg: Option<&Path>) {
    if let Some(s) = store {
        cmd.arg("--store").arg(s);
    }
    if let Some(c) = cfg {
        cmd.arg("--config").arg(c);
    }
}

pub(crate) async fn run_subcommand(
    store: Option<&Path>,
    cfg: Option<&Path>,
    has_br: bool,
    args: UiCliArgs,
    ui: Option<&dyn UiBackend>,
) -> Result<(), String> {
    if let Some(ref cmd) = args.command {
        return crate::cli::ui::run_ui_command(cmd, cfg, crate::cli::OutputFormat::Text);
    }
    if let Some(backend) = ui {
        return backend.run_subcommand(store, cfg, has_br, args).await;
    }
    Err("UI backend is not attached; attach a UiBackend via Agent::with_ui(...)".to_string())
}

pub(crate) struct WireUiTarget<'a> {
    pub resolved_store: Option<&'a Path>,
    pub store_socket: Option<&'a Path>,
    pub builtin_plugin_roots: &'a [PathBuf],
}

fn resolve_ui_store_and_socket(
    store_arg: Option<&Path>,
    store_socket: Option<&Path>,
    cfg_p: Option<&Path>,
) -> Result<(PathBuf, String, Option<PathBuf>), String> {
    let resolved_store = store_arg
        .map(|p| {
            let raw = p.to_string_lossy();
            if is_memory_target(&raw) || is_remote_store_target(&raw) {
                p.to_path_buf()
            } else {
                resolve_store_db_path(Some(raw.as_ref()))
            }
        })
        .unwrap_or_else(|| resolve_store_db_path(None));
    let store_raw = resolved_store.to_string_lossy().into_owned();
    if is_memory_target(&store_raw) {
        return Err(
            "detached --ui requires a SQLite or remote --store target (cannot share an in-memory store across processes)"
                .into(),
        );
    }
    let canonical_store = canonical_store_path_str(&resolved_store);
    let sqlite_store = !is_remote_store_target(&store_raw);
    let socket = store_socket.map(Path::to_path_buf).or_else(|| {
        sqlite_store.then(|| resolve_shared_store_socket_path(&resolved_store)).and_then(|sock| {
            ensure_store_daemon_for_target(None, cfg_p, &sock, Some(&resolved_store), &[])
                .ok()
                .map(|e| e.socket_path)
        })
    });
    Ok((resolved_store, canonical_store, socket))
}

async fn acquire_ui_discovery_lock(disc_path: &Path) -> Result<std::fs::File, String> {
    let lock_path = PathBuf::from(format!("{}.lock", disc_path.to_string_lossy()));
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create UI discovery parent {}: {e}", parent.display()))?;
    }
    let lock_file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(&lock_path)
        }
        #[cfg(not(unix))]
        {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
        }
    }
    .map_err(|e| format!("open UI lock {}: {e}", lock_path.display()))?;
    let lock_deadline = Instant::now() + UI_PEER_READY_TIMEOUT + EXISTING_UI_PEER_PROBE_BUDGET;
    loop {
        match lock_file.try_lock() {
            Ok(()) => return Ok(lock_file),
            Err(TryLockError::WouldBlock) if Instant::now() < lock_deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(TryLockError::WouldBlock) => {
                return Err(format!("timed out waiting for UI lock {}", lock_path.display()));
            }
            Err(TryLockError::Error(e)) => {
                return Err(format!("lock UI {}: {e}", lock_path.display()));
            }
        }
    }
}

async fn spawn_and_wait_ui_peer(
    bin: &Path,
    resolved_store: &Path,
    canonical_store: &str,
    cfg_p: Option<&Path>,
    store_socket: Option<&Path>,
    disc_path: &Path,
    ui_port: Option<u16>,
) -> Result<(), String> {
    let mut cmd = Command::new(bin);
    cmd.arg("ui");
    push_common_ui_args(&mut cmd, Some(resolved_store), cfg_p);
    if let Some(p) = ui_port {
        cmd.args(["--port", &p.to_string()]);
    }
    if let Some(sock) = store_socket {
        cmd.env(impromptu_store::STORE_SOCKET_ENV, sock);
    }
    cmd.env("IMP_DIE_WITH_PARENT", "1");
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut group = ChildProcessGroup::spawn(cmd, true)
        .map_err(|e| format!("failed to spawn shared {}: {e}", bin.display()))?;
    let spawned_pid = group.id();

    let deadline = Instant::now() + UI_PEER_READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(desc) = std::fs::read_to_string(disc_path)
            .ok()
            .and_then(|s| serde_json::from_str::<UiPeerDescriptor>(&s).ok())
        {
            if desc.pid == spawned_pid
                && ui_peer_matches_and_healthy(&desc, canonical_store, ui_port).await
            {
                if let Err(e) = std::thread::Builder::new()
                    .name("ui-daemon-reap".into())
                    .spawn(move || {
                        let _ = group.wait();
                        group.disarm();
                    })
                {
                    let _ = std::fs::remove_file(disc_path);
                    return Err(format!("spawn ui-daemon-reap thread: {e}"));
                }
                return Ok(());
            }
        }
        if let Ok(Some(status)) = group.try_wait() {
            group.disarm();
            return Err(format!("shared {} exited before becoming ready ({status})", bin.display()));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    group.signal_term();
    tokio::time::sleep(Duration::from_millis(100)).await;
    if matches!(group.try_wait(), Ok(None)) {
        group.kill_group();
    }
    let _ = group.wait();
    group.disarm();
    let _ = std::fs::remove_file(disc_path);
    Err(format!("timed out waiting for shared {} readiness", bin.display()))
}

pub(crate) async fn wire_ui(
    preset: Option<&dyn UiBackend>,
    detached: bool,
    opts: &EngineOpts,
    target: WireUiTarget<'_>,
    idle: bool,
    ctx: &mut Context,
) -> Result<(bool, Option<Box<dyn UiHandle>>), String> {
    if is_child_agent_process(&ctx.trusted()) && opts.ui_port.is_none() {
        return Ok((false, None));
    }
    let cfg_p = config_path(&ctx.trusted());
    let cfg_enabled = is_ui_enabled(cfg_p.as_deref())?;
    let effective_ui = opts.ui || cfg_enabled;
    if !detached {
        if let Some(backend) = preset {
            let wire_opts = UiWireOpts {
                ui: effective_ui,
                ui_port: opts.ui_port,
                store: opts.store.as_deref(),
                store_socket: target.store_socket,
                builtin_plugin_roots: target.builtin_plugin_roots,
            };
            return backend.wire(wire_opts, target.resolved_store, idle, ctx).await;
        }
    }
    if !(effective_ui || opts.ui_port.is_some()) {
        return Ok((false, None));
    }
    if !detached {
        return Err("UI backend is not attached; attach a UiBackend via Agent::with_ui(...)".into());
    }
    let bin = std::env::current_exe()
        .map_err(|e| format!("failed to resolve current executable for detached `imp ui`: {e}"))?;
    let (resolved_store, canonical_store, store_socket) = resolve_ui_store_and_socket(
        target.resolved_store.or(opts.store.as_deref()),
        target.store_socket,
        cfg_p.as_deref(),
    )?;
    let disc_path = resolve_ui_discovery_path(&resolved_store);
    let _lock_file = acquire_ui_discovery_lock(&disc_path).await?;
    if let Some(desc) = std::fs::read_to_string(&disc_path)
        .ok()
        .and_then(|s| serde_json::from_str::<UiPeerDescriptor>(&s).ok())
    {
        if wait_existing_ui_peer_healthy(&desc, &canonical_store, opts.ui_port).await {
            return Ok((false, None));
        }
    }
    let _ = std::fs::remove_file(&disc_path);
    spawn_and_wait_ui_peer(
        &bin,
        &resolved_store,
        &canonical_store,
        cfg_p.as_deref(),
        store_socket.as_deref(),
        &disc_path,
        opts.ui_port,
    )
    .await?;
    Ok((false, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    fn sample_desc(store_path: &Path, port: u16, url: &str) -> UiPeerDescriptor {
        UiPeerDescriptor {
            pid: 4242,
            url: url.to_string(),
            port,
            store_path: store_path.to_string_lossy().into_owned(),
        }
    }

    #[tokio::test]
    async fn existing_ui_peer_skips_probe_when_dead_or_mismatched() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store.db");
        let other = dir.path().join("other.db");
        let canonical = canonical_store_path_str(&store);
        let desc = sample_desc(&store, 7700, "http://127.0.0.1:7700");
        let policy = PeerProbePolicy {
            budget: Duration::from_secs(1),
            probe_timeout: Duration::from_millis(200),
            retry_delay: Duration::from_millis(10),
        };
        let probes = Arc::new(AtomicUsize::new(0));
        let count_probe = |ok: bool| {
            let probes = Arc::clone(&probes);
            move |_url: String, _to: Duration| {
                probes.fetch_add(1, Ordering::SeqCst);
                async move { ok }
            }
        };

        assert!(
            !wait_existing_ui_peer_healthy_with(
                &desc,
                &canonical,
                Some(7700),
                policy,
                |_| false,
                count_probe(true),
            )
            .await
        );
        assert!(
            !wait_existing_ui_peer_healthy_with(
                &desc,
                &canonical_store_path_str(&other),
                Some(7700),
                policy,
                |_| true,
                count_probe(true),
            )
            .await
        );
        assert!(
            !wait_existing_ui_peer_healthy_with(
                &desc,
                &canonical,
                Some(7701),
                policy,
                |_| true,
                count_probe(true),
            )
            .await
        );
        assert_eq!(probes.load(Ordering::SeqCst), 0);

        for req_port in [None, Some(0), Some(7700)] {
            assert!(
                wait_existing_ui_peer_healthy_with(
                    &desc,
                    &canonical,
                    req_port,
                    policy,
                    |_| true,
                    count_probe(true),
                )
                .await
            );
        }
        assert_eq!(probes.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn existing_ui_peer_retries_transient_probe_failure_while_alive() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store.db");
        let canonical = canonical_store_path_str(&store);
        let desc = sample_desc(&store, 35551, "http://0.0.0.0:35551/");
        let policy = PeerProbePolicy {
            budget: Duration::from_secs(2),
            probe_timeout: Duration::from_millis(500),
            retry_delay: Duration::from_millis(5),
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_p = Arc::clone(&seen);
        let ok = wait_existing_ui_peer_healthy_with(
            &desc,
            &canonical,
            Some(35551),
            policy,
            |_| true,
            move |url, to| {
                let mut g = seen_p.lock().unwrap();
                g.push((url, to));
                let attempt = g.len();
                async move { attempt >= 3 }
            },
        )
        .await;
        assert!(ok);
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 3);
        for (url, to) in calls.iter() {
            assert_eq!(url, "http://127.0.0.1:35551/healthz");
            assert!(*to <= policy.probe_timeout && !to.is_zero());
        }
    }

    #[tokio::test]
    async fn existing_ui_peer_stops_immediately_when_pid_dies_mid_retry() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store.db");
        let canonical = canonical_store_path_str(&store);
        let desc = sample_desc(&store, 7700, "http://127.0.0.1:7700");
        let policy = PeerProbePolicy {
            budget: Duration::from_secs(5),
            probe_timeout: Duration::from_secs(1),
            retry_delay: Duration::from_secs(2),
        };
        let alive = Arc::new(AtomicBool::new(true));
        let alive_p = Arc::clone(&alive);
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_p = Arc::clone(&probes);
        let started = Instant::now();
        let ok = wait_existing_ui_peer_healthy_with(
            &desc,
            &canonical,
            Some(7700),
            policy,
            |_| alive.load(Ordering::SeqCst),
            move |_url, _to| {
                probes_p.fetch_add(1, Ordering::SeqCst);
                alive_p.store(false, Ordering::SeqCst);
                async { false }
            },
        )
        .await;
        assert!(!ok);
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn existing_ui_peer_returns_false_after_budget_exhausted() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store.db");
        let canonical = canonical_store_path_str(&store);
        let desc = sample_desc(&store, 7700, "http://127.0.0.1:7700");
        let policy = PeerProbePolicy {
            budget: Duration::from_millis(120),
            probe_timeout: Duration::from_millis(50),
            retry_delay: Duration::from_millis(10),
        };
        let timeouts = Arc::new(Mutex::new(Vec::new()));
        let timeouts_p = Arc::clone(&timeouts);
        let ok = wait_existing_ui_peer_healthy_with(
            &desc,
            &canonical,
            Some(7700),
            policy,
            |_| true,
            move |_url, to| {
                timeouts_p.lock().unwrap().push(to);
                async move {
                    tokio::time::sleep(to).await;
                    false
                }
            },
        )
        .await;
        assert!(!ok);
        let recorded = timeouts.lock().unwrap();
        assert!(!recorded.is_empty() && recorded.len() <= 3, "unexpected attempts: {recorded:?}");
        assert!(recorded.iter().all(|to| *to <= policy.probe_timeout && !to.is_zero()));
    }
}
