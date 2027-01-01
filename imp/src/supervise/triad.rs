//! Triad child process lifecycle (`state`, `ui`, `agent`), readiness banner parsing,
//! and graceful reverse-order shutdown shared by [`super::SuperviseRunner`] and
//! [`super::updater`].

use super::{
    ensure_private_dir_strict, lock_or_recover, read_validated_secret_file,
    resolve_supervised_store_backend, LeadAgentSnapshot, LeadAgentState, ManagedProcSnapshot,
    SuperviseLayout, SupervisedStoreBackend, SupervisorStatusState, AGENT_READY_TIMEOUT,
    CHILD_GRACE_STOP_TIMEOUT, ENV_SUPERVISOR_AGENT_TOKEN, ENV_SUPERVISOR_DEVICE_AUTH_DIR,
    ENV_SUPERVISOR_LEAD_RUNTIME, ENV_SUPERVISOR_LOOPBACK_PROXY, ENV_SUPERVISOR_OWNER_TOKEN,
    ENV_SUPERVISOR_TS_BRIDGE_TOKEN, ENV_SUPERVISOR_TS_STORE_SOCK, ENV_SUPERVISOR_WAKE_ROUTER,
    ENV_UPGRADE_SUPERVISOR_SOCK, MAX_RESTARTS_IN_WINDOW, RESTART_WINDOW, STATE_READYZ_TIMEOUT,
    UI_READYZ_TIMEOUT,
};
use crate::runtime::config_provider::default_config_path;
use crate::runtime::{scrub_std_child_env, write_file_atomic_mode, ChildProcessGroup};
use crate::widgets::ENV_SUPERVISOR_MANAGED_UI;
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::plugin::PluginSpec;
use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::ChildStdio;
use impromptu_services::plugin_setup::{
    evaluate_plugin_setup, load_merged_config_root, pick_report_default_model, AuthProbeOutcome,
    HostSetupProbe, PluginSetupState, SetupProbe,
};
use impromptu_services::secrets::{SecretStore, SECRET_META_FILENAME, VAULT_FILENAME};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Notify;

const CONTRACT_MODEL_PROVIDER: &str = "model_provider";
const CONTRACT_AGENT_RUNTIME: &str = "agent_runtime";
const AGENT_RUNTIME_AUTH_PROBE_RPC: &str = "agent_runtime/auth_status";
const LEAD_UNREADY_REPROBE_INTERVAL: Duration = Duration::from_secs(15);
const LEAD_RESTART_BACKOFF: Duration = Duration::from_millis(250);
const FILE_STAMP_REHASH_WINDOW: Duration = Duration::from_secs(2);
const MAX_CONFIG_HASH_BYTES: u64 = 256 * 1024;
const MAX_LOG_TAIL_BYTES: u64 = 4 * 1024;
const MAX_LEAD_REASON_CHARS: usize = 400;
const MAX_LEAD_REASON_PREFIX_CHARS: usize = 160;
const MAX_PLAIN_REASON_HEAD_CHARS: usize = 120;
const LOG_REASON_MARKER: &str = "; log=";

/// CLI grammar supported by a child `imp` binary launched by the supervisor or canary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BinaryCliCompat {
    /// `true` when the binary accepts top-level `imp {state,ui,agent}` (current grammar);
    /// `false` for `v0.0.2569–v0.0.2602` LKG binaries that require `imp serve {state,ui,agent}`.
    pub top_level_services: bool,
    /// `false` only for pre-rename LKG binaries (e.g. `v0.0.2569–v0.0.2574`) whose help
    /// advertises `--store` without `--state`.
    pub state_flag: bool,
}

impl BinaryCliCompat {
    const CURRENT: Self = Self { top_level_services: true, state_flag: true };

    pub(super) fn push_service_subcommand(self, cmd: &mut Command, service: &str) {
        if !self.top_level_services {
            cmd.arg("serve");
        }
        cmd.arg(service);
    }
}

fn probe_help_output(imp_bin: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(imp_bin);
    scrub_std_child_env(&mut cmd, &[]);
    cmd.args(args)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut group = ChildProcessGroup::spawn(cmd, true).ok()?;
    let (_, stdout_opt, _) = group.take_std_pipes();
    let reader = stdout_opt.map(|out| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = String::new();
            let _ = BufReader::new(out).take(64 * 1024).read_to_string(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let ok = loop {
        match group.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = group.kill_group();
                let _ = group.wait();
                break false;
            }
        }
    };
    let help = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    ok.then_some(help)
}

fn is_same_file_as_current_exe(imp_bin: &Path) -> bool {
    #[cfg(unix)]
    if let (Ok(cur), Ok(target_meta)) = (std::env::current_exe(), fs::metadata(imp_bin)) {
        if let Ok(cur_meta) = fs::metadata(cur) {
            use std::os::unix::fs::MetadataExt;
            return cur_meta.dev() == target_meta.dev() && cur_meta.ino() == target_meta.ino();
        }
    }
    #[cfg(not(unix))]
    let _ = imp_bin;
    false
}

/// Probes `imp_bin` (when it is a different file from `current_exe()`) so a live supervisor
/// invokes top-level `imp {state,ui,agent}` on current binaries while still rolling back cleanly
/// to `v0.0.2575–v0.0.2602` (`serve {state,ui,agent}` + `--state`) and `v0.0.2569–v0.0.2574`
/// (`serve {state,ui,agent}` + `--store`) LKG slots.
pub(super) fn probe_binary_cli_compat(imp_bin: &Path) -> BinaryCliCompat {
    if is_same_file_as_current_exe(imp_bin) {
        return BinaryCliCompat::CURRENT;
    }
    let has_state_flag = |help: &str| !help.contains("--store") || help.contains("--state");
    if let Some(help) = probe_help_output(imp_bin, &["state", "--help"]) {
        if has_state_flag(&help) {
            return BinaryCliCompat::CURRENT;
        }
        // Pre-rename `v0.0.2569–v0.0.2574` binaries exposed `--endpoint` on `serve ui` only.
        if let Some(serve_help) = probe_help_output(imp_bin, &["serve", "state", "--help"]) {
            return BinaryCliCompat {
                top_level_services: false,
                state_flag: has_state_flag(&serve_help),
            };
        }
        return BinaryCliCompat { top_level_services: true, state_flag: false };
    }
    if let Some(serve_help) = probe_help_output(imp_bin, &["serve", "state", "--help"]) {
        return BinaryCliCompat {
            top_level_services: false,
            state_flag: has_state_flag(&serve_help),
        };
    }
    BinaryCliCompat::CURRENT
}

/// Returns `false` only when `imp_bin` is a pre-rename 1-release LKG binary (e.g. `v0.0.2569`)
/// whose `state --help` still advertises `--store` without `--state`.
pub(super) fn binary_supports_state_flag(imp_bin: &Path) -> bool {
    probe_binary_cli_compat(imp_bin).state_flag
}

/// Returns `true` when `imp_bin` supports `imp up --localhost-only` and
/// device-auth-gated non-loopback supervised `imp ui` binds (with peer-IP-scoped
/// loopback `auto_bearer`). Older LKG slots stay on loopback during rollback.
pub(super) fn binary_supports_lan_ui_bind(imp_bin: &Path) -> bool {
    if is_same_file_as_current_exe(imp_bin) {
        return true;
    }
    probe_help_output(imp_bin, &["up", "--help"]).is_some_and(|h| h.contains("--localhost-only"))
}

pub(super) fn loopback_bind_for(bind: &str) -> &'static str {
    let bare = bind.trim().trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<std::net::Ipv6Addr>().is_ok() {
        "::1"
    } else {
        crate::default_config::DEFAULT_UI_BIND
    }
}

fn format_ui_listen_addr(bind: &str, port: u16) -> String {
    let b = bind.trim();
    if b.contains(':') && !b.starts_with('[') {
        format!("[{b}]:{port}")
    } else {
        format!("{b}:{port}")
    }
}

/// Maps an unspecified listener URL (`http://0.0.0.0:<port>` / `http://[::]:<port>`)
/// to its dialable loopback URL for `/readyz`, local browser clicks, and `triad_ready`.
fn normalize_local_ui_url(raw: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(raw) else {
        return raw.to_string();
    };
    let replacement = parsed
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|h| h.parse::<std::net::IpAddr>().ok())
        .and_then(|ip| match ip {
            std::net::IpAddr::V4(v4) if v4.is_unspecified() => Some("127.0.0.1"),
            std::net::IpAddr::V6(v6) if v6.is_unspecified() => Some("[::1]"),
            _ => None,
        });
    if let Some(host) = replacement {
        if parsed.set_host(Some(host)).is_ok() {
            return parsed.as_str().trim_end_matches('/').to_string();
        }
    }
    raw.to_string()
}

pub(super) struct ManagedChild {
    pub name: &'static str,
    pub role: &'static str,
    pub group: ChildProcessGroup,
    pub restarts: u64,
    pub ready: bool,
    pub url: Option<String>,
    pub bind_host: Option<String>,
    pub stdout_task: Option<std::thread::JoinHandle<()>>,
    pub stderr_task: Option<std::thread::JoinHandle<()>>,
}

impl ManagedChild {
    pub fn snapshot(&mut self) -> ManagedProcSnapshot {
        let running = self.group.try_wait().ok().flatten().is_none();
        ManagedProcSnapshot {
            name: self.name.to_string(),
            role: self.role.to_string(),
            pid: running.then_some(self.group.id()),
            running,
            ready: self.ready && running,
            restarts: self.restarts,
            url: self.url.clone(),
        }
    }

    pub fn stop_reverse_graceful(&mut self) {
        if self.group.try_wait().ok().flatten().is_none() {
            let _ = self.group.signal_term();
            let deadline = Instant::now() + CHILD_GRACE_STOP_TIMEOUT;
            loop {
                if self.group.try_wait().ok().flatten().is_some() {
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = self.group.kill_group();
                    let _ = self.group.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        self.group.disarm();
        if let Some(h) = self.stdout_task.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_task.take() {
            let _ = h.join();
        }
    }
}

pub(super) fn open_log_file_0600(path: &Path) -> Result<fs::File, String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir_strict(parent)?;
    }
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|e| format!("failed to open log '{}': {e}", path.display()))
}

fn spawn_log_drain_thread<R: std::io::Read + Send + 'static>(
    reader: R,
    log_path: PathBuf,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut br = BufReader::new(reader);
        let mut log_file = open_log_file_0600(&log_path).ok();
        let mut line = String::new();
        loop {
            line.clear();
            match br.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Some(ref mut f) = log_file {
                        let _ = f.write_all(line.as_bytes());
                    }
                }
            }
        }
    })
}

struct BannerSpawnSpec<'a> {
    name: &'static str,
    role: &'static str,
    cmd: Command,
    log_path: &'a Path,
    expected_event: &'a str,
    timeout: Duration,
    restarts: u64,
    setup_notify: Option<Arc<Notify>>,
}

fn is_plugin_setup_event_line(line: &str) -> bool {
    if !line.contains("plugin_setup") && !line.contains("plugin.setup_updated") {
        return false;
    }
    let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
        return false;
    };
    val["event"].as_str() == Some("store_event")
        && (val["kind"].as_str() == Some("plugin.setup_updated")
            || val["target"].as_str().is_some_and(|t| t.starts_with("plugin_setup:")))
}

fn spawn_and_await_json_banner(
    name: &'static str,
    role: &'static str,
    cmd: Command,
    log_path: &Path,
    expected_event: &str,
    timeout: Duration,
    restarts: u64,
) -> Result<(ManagedChild, Value), String> {
    spawn_and_await_json_banner_inner(BannerSpawnSpec {
        name,
        role,
        cmd,
        log_path,
        expected_event,
        timeout,
        restarts,
        setup_notify: None,
    })
}

fn spawn_and_await_json_banner_inner(
    spec: BannerSpawnSpec<'_>,
) -> Result<(ManagedChild, Value), String> {
    let BannerSpawnSpec {
        name,
        role,
        cmd,
        log_path,
        expected_event,
        timeout,
        restarts,
        setup_notify,
    } = spec;
    let mut group = ChildProcessGroup::spawn_with_stdio(
        cmd,
        true,
        Some(ChildStdio::Null),
        Some(ChildStdio::Piped),
        Some(ChildStdio::Piped),
    )
    .map_err(|e| format!("failed to spawn imp {name}: {e}"))?;
    let (_, stdout_opt, stderr_opt) = group.take_std_pipes();
    let stdout = stdout_opt.ok_or_else(|| format!("imp {name} missing stdout pipe"))?;
    let stderr_task = stderr_opt.map(|err| spawn_log_drain_thread(err, log_path.to_path_buf()));

    let (tx, rx) = std::sync::mpsc::channel::<Result<Value, String>>();
    let log_copy = log_path.to_path_buf();
    let expected = expected_event.to_string();
    let stdout_task = std::thread::spawn(move || {
        let mut br = BufReader::new(stdout);
        let mut log_file = open_log_file_0600(&log_copy).ok();
        let mut found = false;
        let mut line = String::new();
        loop {
            line.clear();
            match br.read_line(&mut line) {
                Ok(0) => {
                    if !found {
                        let _ = tx.send(Err("stdout closed before readiness banner".into()));
                    }
                    break;
                }
                Err(e) => {
                    if !found {
                        let _ = tx.send(Err(format!("stdout read error: {e}")));
                    }
                    break;
                }
                Ok(_) => {
                    if let Some(ref mut f) = log_file {
                        let _ = f.write_all(line.as_bytes());
                    }
                    if !found {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                                if val["event"].as_str() == Some(expected.as_str()) {
                                    found = true;
                                    let _ = tx.send(Ok(val));
                                }
                            }
                        }
                    } else if let Some(ref notify) = setup_notify {
                        if is_plugin_setup_event_line(&line) {
                            notify.notify_one();
                        }
                    }
                }
            }
        }
    });

    let banner = match rx.recv_timeout(timeout) {
        Ok(Ok(val)) => val,
        other => {
            let _ = group.kill_group();
            let _ = group.wait();
            group.disarm();
            let _ = stdout_task.join();
            if let Some(h) = stderr_task {
                let _ = h.join();
            }
            let log_tail = read_log_tail_bounded(log_path, MAX_LOG_TAIL_BYTES);
            return Err(match other {
                Ok(Err(e)) => format!("imp {name} failed during startup ({e}); log={log_tail}"),
                Err(e) => format!(
                    "timed out waiting for imp {name} '{expected_event}' banner ({e}); log={log_tail}"
                ),
                Ok(Ok(_)) => unreachable!(),
            });
        }
    };

    let url = banner["url"].as_str().map(str::to_string);
    let child = ManagedChild {
        name,
        role,
        group,
        restarts,
        ready: false,
        url,
        bind_host: None,
        stdout_task: Some(stdout_task),
        stderr_task,
    };
    Ok((child, banner))
}

/// PostgreSQL DSN environment variables (which may embed passwords) stripped
/// from supervised `ui`, `agent`, and `lead` children because they reach the
/// store strictly over `imp state`'s loopback HTTP endpoint (or local SQLite).
const POSTGRES_DSN_ENV_VARS: &[&str] = &[
    impromptu_postgres_store::ENV_POSTGRES_URL,
    crate::store_server::ENV_IMP_DATABASE_URL,
    impromptu_postgres_store::ENV_POSTGRES_DIRECT_URL,
    impromptu_postgres_store::ENV_POSTGRES_TARGET,
    impromptu_postgres_store::ENV_DATABASE_URL,
];

fn strip_postgres_dsn_env(cmd: &mut Command) {
    for key in POSTGRES_DSN_ENV_VARS {
        cmd.env_remove(key);
    }
}

fn socket_paths_collide(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let norm = |p: &Path| -> Option<PathBuf> {
        let name = p.file_name()?;
        let parent = p.parent().filter(|d| !d.as_os_str().is_empty())?;
        Some(fs::canonicalize(parent).ok()?.join(name))
    };
    matches!((norm(a), norm(b)), (Some(na), Some(nb)) if na == nb)
}

fn apply_tailscale_bridge_env(
    cmd: &mut Command,
    layout: &SuperviseLayout,
    auth_mode: &crate::store_server::SupervisedAuthMode,
    ts_bridge_token: Option<&str>,
) -> Result<(), String> {
    let Some(ref ts) = auth_mode.tailscale_serve else {
        cmd.env_remove(ENV_SUPERVISOR_TS_STORE_SOCK)
            .env_remove(ENV_SUPERVISOR_TS_BRIDGE_TOKEN);
        return Ok(());
    };
    let tok = ts_bridge_token.filter(|t| !t.is_empty()).ok_or_else(|| {
        "supervised Tailscale identity_auth requires an ephemeral bridge token".to_string()
    })?;
    let bridge_sock = layout.tailscale_store_sock();
    if socket_paths_collide(&ts.serve_socket, &bridge_sock) {
        return Err(format!(
            "store.http.auth.tailscale.serve_socket '{}' must not collide with internal bridge socket '{}'",
            ts.serve_socket.display(),
            bridge_sock.display()
        ));
    }
    cmd.env(ENV_SUPERVISOR_TS_STORE_SOCK, &bridge_sock)
        .env(ENV_SUPERVISOR_TS_BRIDGE_TOKEN, tok);
    Ok(())
}

fn build_state_command(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    compat: BinaryCliCompat,
    ts_bridge_token: Option<&str>,
) -> Result<(Command, SupervisedStoreBackend), String> {
    let backend = resolve_supervised_store_backend(layout)?;
    let auth_mode = crate::store_server::resolve_supervised_auth_mode(
        layout.config_path.as_deref(),
        &layout.config_dir,
    )?;
    let mut cmd = Command::new(imp_bin);
    if let Some(ref cfg) = layout.config_path {
        cmd.arg("--config").arg(cfg);
    }
    let state_flag = if compat.state_flag { "--state" } else { "--store" };
    compat.push_service_subcommand(&mut cmd, "state");
    if backend == SupervisedStoreBackend::Sqlite {
        cmd.arg(state_flag).arg(&layout.store_path);
    }
    cmd.args([
        "--http",
        "127.0.0.1:0",
        "--backend",
        backend.as_str(),
        "--auth-config",
        &layout.store_auth_config_path.to_string_lossy(),
        "--output-format",
        "jsonl",
    ])
    .env(ENV_SUPERVISOR_WAKE_ROUTER, "1")
    .env_remove(ENV_SUPERVISOR_LEAD_RUNTIME)
    .env_remove(ENV_SUPERVISOR_OWNER_TOKEN)
    .env_remove(ENV_SUPERVISOR_LOOPBACK_PROXY);
    if let Some(ref dir) = auth_mode.device_auth_dir {
        cmd.env(ENV_SUPERVISOR_DEVICE_AUTH_DIR, dir);
    } else {
        cmd.env_remove(ENV_SUPERVISOR_DEVICE_AUTH_DIR);
    }
    apply_tailscale_bridge_env(&mut cmd, layout, &auth_mode, ts_bridge_token)?;
    Ok((cmd, backend))
}

pub(super) fn spawn_state_process(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    ts_bridge_token: Option<&str>,
    restarts: u64,
) -> Result<(ManagedChild, String), String> {
    let compat = probe_binary_cli_compat(imp_bin);
    let (cmd, backend) = build_state_command(imp_bin, layout, compat, ts_bridge_token)?;

    let log_path = layout.logs_dir.join("state.log");
    let (mut child, banner) = spawn_and_await_json_banner(
        "state",
        "store",
        cmd,
        &log_path,
        "listening",
        STATE_READYZ_TIMEOUT,
        restarts,
    )
    .map_err(|e| impromptu_store::redact_uri_passwords_in_text(&e))?;
    if backend == SupervisedStoreBackend::Postgres {
        let reported = banner["backend"].as_str().unwrap_or("");
        if !reported.eq_ignore_ascii_case(SupervisedStoreBackend::Postgres.as_str()) {
            child.stop_reverse_graceful();
            return Err(format!(
                "imp state booted backend '{reported}' instead of configured 'postgres'"
            ));
        }
    }
    let url = banner["url"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("imp state listening banner missing url: {banner}"))?;
    Ok((child, url))
}

pub(super) fn spawn_ui_process(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    store_url: &str,
    owner_token: Option<&str>,
    ts_bridge_token: Option<&str>,
    restarts: u64,
) -> Result<(ManagedChild, String), String> {
    let auth_mode = crate::store_server::resolve_supervised_auth_mode(
        layout.config_path.as_deref(),
        &layout.config_dir,
    )?;
    let requested_loopback = is_loopback_host(&layout.ui_bind);
    if !requested_loopback && auth_mode.device_auth_dir.is_none() {
        return Err(format!(
            "refusing `imp up` bind on non-loopback '{}' without [ui].device_auth = true (enable device_auth, pass --localhost-only, or bind 127.0.0.1)",
            layout.ui_bind
        ));
    }
    let effective_bind = if !requested_loopback && !binary_supports_lan_ui_bind(imp_bin) {
        loopback_bind_for(&layout.ui_bind).to_string()
    } else {
        layout.ui_bind.clone()
    };
    let effective_loopback = is_loopback_host(&effective_bind);
    let listen = format_ui_listen_addr(&effective_bind, layout.ui_port);
    let store_kv = format!("primary={store_url}");
    let mut cmd = Command::new(imp_bin);
    if let Some(ref cfg) = layout.config_path {
        cmd.arg("--config").arg(cfg);
    }
    let compat = probe_binary_cli_compat(imp_bin);
    let default_state_flag = if compat.state_flag { "--default-state" } else { "--default-store" };
    cmd.args(["--output-format", "jsonl"]);
    compat.push_service_subcommand(&mut cmd, "ui");
    cmd.args([
        "--listen",
        &listen,
        "--endpoint",
        &store_kv,
        default_state_flag,
        "primary",
        "--same-origin-proxy",
    ]);
    if !effective_loopback {
        cmd.arg("--allow-remote");
    }
    cmd.env(ENV_SUPERVISOR_LOOPBACK_PROXY, "1")
        .env(ENV_UPGRADE_SUPERVISOR_SOCK, &layout.supervise_sock)
        .env_remove(ENV_SUPERVISOR_DEVICE_AUTH_DIR)
        .env_remove(ENV_SUPERVISOR_WAKE_ROUTER)
        .env_remove(ENV_SUPERVISOR_LEAD_RUNTIME);
    strip_postgres_dsn_env(&mut cmd);
    if let Some(tok) = owner_token.filter(|_| {
        auth_mode.allow_auto_bearer && (effective_loopback || auth_mode.device_auth_dir.is_some())
    }) {
        cmd.env(ENV_SUPERVISOR_OWNER_TOKEN, tok);
    } else {
        cmd.env_remove(ENV_SUPERVISOR_OWNER_TOKEN);
    }
    apply_tailscale_bridge_env(&mut cmd, layout, &auth_mode, ts_bridge_token)?;

    let log_path = layout.logs_dir.join("ui.log");
    let (mut child, banner) = spawn_and_await_json_banner(
        "ui",
        "ui",
        cmd,
        &log_path,
        "listening",
        UI_READYZ_TIMEOUT,
        restarts,
    )?;
    let raw_url = banner["url"]
        .as_str()
        .ok_or_else(|| format!("imp ui listening banner missing url: {banner}"))?;
    let url = normalize_local_ui_url(raw_url);
    child.url = Some(url.clone());
    child.bind_host = Some(
        banner["addr"]
            .as_str()
            .and_then(|a| a.parse::<std::net::SocketAddr>().ok())
            .map_or(effective_bind, |sa| sa.ip().to_string()),
    );
    Ok((child, url))
}

fn write_agent_stores_config(path: &Path, store_url: &str) -> Result<(), String> {
    let payload = json!({
        "primary": {
            "url": store_url,
            "token_env": ENV_SUPERVISOR_AGENT_TOKEN,
        }
    });
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
    write_file_atomic_mode(path, &bytes, true)
}

pub(super) fn spawn_agent_process(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    store_url: &str,
    agent_token: &str,
    restarts: u64,
    setup_notify: Option<Arc<Notify>>,
) -> Result<ManagedChild, String> {
    write_agent_stores_config(&layout.agent_stores_config_path, store_url)?;
    let mut cmd = Command::new(imp_bin);
    if let Some(ref cfg) = layout.config_path {
        cmd.arg("--config").arg(cfg);
    }
    let compat = probe_binary_cli_compat(imp_bin);
    let states_cfg_flag = if compat.state_flag { "--states-config" } else { "--stores-config" };
    cmd.args(["--output-format", "jsonl"]);
    compat.push_service_subcommand(&mut cmd, "agent");
    cmd.args([
        states_cfg_flag,
        &layout.agent_stores_config_path.to_string_lossy(),
        "--name",
        "lead",
        "--role",
        "lead",
        "--keep-alive",
    ])
    .env(ENV_SUPERVISOR_AGENT_TOKEN, agent_token)
    .env(ENV_UPGRADE_SUPERVISOR_SOCK, &layout.supervise_sock)
    .env_remove(ENV_SUPERVISOR_OWNER_TOKEN)
    .env_remove(ENV_SUPERVISOR_LOOPBACK_PROXY)
    .env_remove(ENV_SUPERVISOR_DEVICE_AUTH_DIR)
    .env_remove(ENV_SUPERVISOR_WAKE_ROUTER)
    .env_remove(ENV_SUPERVISOR_LEAD_RUNTIME)
    .env_remove(ENV_SUPERVISOR_TS_STORE_SOCK)
    .env_remove(ENV_SUPERVISOR_TS_BRIDGE_TOKEN);
    strip_postgres_dsn_env(&mut cmd);

    let log_path = layout.logs_dir.join("agent.log");
    let (mut child, _banner) = spawn_and_await_json_banner_inner(BannerSpawnSpec {
        name: "agent",
        role: "lead",
        cmd,
        log_path: &log_path,
        expected_event: "ready",
        timeout: AGENT_READY_TIMEOUT,
        restarts,
        setup_notify,
    })?;
    child.ready = true;
    Ok(child)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeadTargetKind {
    ModelProvider,
    AgentRuntime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LeadLaunchTarget {
    pub kind: LeadTargetKind,
    pub provider: String,
    pub model: Option<String>,
    pub pass_model_flag: bool,
    pub config_path: Option<PathBuf>,
    pub config_digest: u64,
    pub secret_digest: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LeadReadiness {
    Ready(LeadLaunchTarget),
    Waiting { reason: String, has_enabled_unready: bool },
    ConfigError(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    ino: u64,
    content_hash: Option<u64>,
}

fn read_file_stamp(path: &Path, prev: Option<&FileStamp>) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    let modified = meta.modified().ok();
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    let content_hash = if len > MAX_CONFIG_HASH_BYTES {
        None
    } else {
        let recently_modified = modified.is_none_or(|m| {
            SystemTime::now()
                .duration_since(m)
                .is_ok_and(|age| age < FILE_STAMP_REHASH_WINDOW)
        });
        let cached = prev.filter(|p| {
            !recently_modified
                && p.len == len
                && p.modified == modified
                && p.ino == ino
                && p.content_hash.is_some()
        });
        if let Some(hit) = cached {
            hit.content_hash
        } else {
            fs::read(path).ok().map(|bytes| {
                let mut h = DefaultHasher::new();
                bytes.hash(&mut h);
                h.finish()
            })
        }
    };
    Some(FileStamp { len, modified, ino, content_hash })
}

fn lead_config_candidates(layout: &SuperviseLayout) -> (PathBuf, Option<PathBuf>) {
    if let Some(ref explicit) = layout.config_path {
        return (explicit.clone(), None);
    }
    let primary = layout.config_dir.join("config.toml");
    let user_cfg = default_config_path();
    let secondary = (user_cfg != primary).then_some(user_cfg);
    (primary, secondary)
}

fn compute_lead_watch_fingerprint(
    layout: &SuperviseLayout,
    prev: Option<&[(PathBuf, Option<FileStamp>)]>,
) -> Vec<(PathBuf, Option<FileStamp>)> {
    let prev_for = |path: &Path| -> Option<&FileStamp> {
        prev.and_then(|items| {
            items
                .iter()
                .find(|(p, _)| p.as_path() == path)
                .and_then(|(_, st)| st.as_ref())
        })
    };
    let (primary_cfg, secondary_cfg) = lead_config_candidates(layout);
    let mut paths = Vec::with_capacity(6);
    paths.push(primary_cfg);
    if let Some(sec) = secondary_cfg {
        paths.push(sec);
    }
    let default_vault = SecretStore::default_host().vault_path();
    paths.push(default_vault.with_file_name(SECRET_META_FILENAME));
    paths.push(default_vault.clone());
    let layout_vault = layout.state_dir.join(VAULT_FILENAME);
    if layout_vault != default_vault {
        paths.push(layout.state_dir.join(SECRET_META_FILENAME));
        paths.push(layout_vault);
    }
    paths
        .into_iter()
        .map(|p| {
            let stamp = read_file_stamp(&p, prev_for(&p));
            (p, stamp)
        })
        .collect()
}

fn non_empty_str_at(root: &Map<String, Value>, path: &[&str]) -> Option<String> {
    let (&first, rest) = path.split_first()?;
    let mut cur = root.get(first)?;
    for key in rest {
        cur = cur.get(*key)?;
    }
    cur.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn configured_explicit_model(root: &Map<String, Value>) -> Option<String> {
    for path in [
        &["agents", "lead", "model"][..],
        &["models", "default"][..],
        &["agent", "model"][..],
        &["model"][..],
    ] {
        if let Some(m) = non_empty_str_at(root, path) {
            return Some(m);
        }
    }
    None
}

fn configured_provider_model(root: &Map<String, Value>, provider: &str) -> Option<String> {
    for path in [
        &["plugins", provider, "default_model"][..],
        &["plugins", provider, "model"][..],
        &[provider, "default_model"][..],
        &[provider, "model"][..],
        &["models", provider, "default_model"][..],
        &["models", provider, "model"][..],
    ] {
        if let Some(m) = non_empty_str_at(root, path) {
            return Some(m);
        }
    }
    None
}

fn model_scheme(model: &str) -> &str {
    match model.find([':', '/']) {
        Some(idx) if idx > 0 => &model[..idx],
        _ => model,
    }
}

pub(super) fn read_log_tail_bounded(path: &Path, max_bytes: u64) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let truncated = len > max_bytes;
    if truncated && file.seek(SeekFrom::Start(len - max_bytes)).is_err() {
        return String::new();
    }
    let mut buf = Vec::with_capacity(usize::try_from(len.min(max_bytes)).unwrap_or(0));
    if file.take(max_bytes).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let mut start = 0usize;
    if truncated {
        while start < buf.len() && start < 4 && (buf[start] & 0xC0) == 0x80 {
            start += 1;
        }
    }
    String::from_utf8_lossy(&buf[start..]).into_owned()
}

fn take_tail_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(max_chars)).collect()
}

fn sanitize_lead_reason(raw: &str) -> String {
    let redacted = redact_secrets(raw);
    let collapsed: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_LEAD_REASON_CHARS {
        return collapsed;
    }
    const ELLIPSIS: &str = "...";
    if let Some((prefix, log_part)) = collapsed.split_once(LOG_REASON_MARKER) {
        let head_cap = MAX_LEAD_REASON_PREFIX_CHARS.saturating_sub(LOG_REASON_MARKER.len());
        let mut head: String = prefix.chars().take(head_cap).collect();
        head.push_str(LOG_REASON_MARKER);
        head.push_str(ELLIPSIS);
        let tail_budget = MAX_LEAD_REASON_CHARS.saturating_sub(head.chars().count());
        head.push_str(&take_tail_chars(log_part, tail_budget));
        return head;
    }
    let mut head: String = collapsed.chars().take(MAX_PLAIN_REASON_HEAD_CHARS).collect();
    head.push_str(ELLIPSIS);
    let tail_budget = MAX_LEAD_REASON_CHARS.saturating_sub(head.chars().count());
    head.push_str(&take_tail_chars(&collapsed, tail_budget));
    head
}

fn hash_json_value(val: &Value, h: &mut DefaultHasher) {
    match val {
        Value::Null => 0u8.hash(h),
        Value::Bool(b) => {
            1u8.hash(h);
            b.hash(h);
        }
        Value::Number(n) => {
            2u8.hash(h);
            n.to_string().hash(h);
        }
        Value::String(s) => {
            3u8.hash(h);
            s.hash(h);
        }
        Value::Array(items) => {
            4u8.hash(h);
            items.len().hash(h);
            for item in items {
                hash_json_value(item, h);
            }
        }
        Value::Object(map) => {
            5u8.hash(h);
            let sorted: BTreeMap<&str, &Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            sorted.len().hash(h);
            for (k, v) in sorted {
                k.hash(h);
                hash_json_value(v, h);
            }
        }
    }
}

fn value_at<'a>(root: &'a Map<String, Value>, path: &[&str]) -> Option<&'a Value> {
    let (&first, rest) = path.split_first()?;
    let mut cur = root.get(first)?;
    for key in rest {
        cur = cur.get(*key)?;
    }
    Some(cur)
}

fn compute_provider_config_digest(
    root: Option<&Map<String, Value>>,
    provider: &str,
    kind: LeadTargetKind,
) -> u64 {
    let Some(root) = root else {
        return 0;
    };
    let mut h = DefaultHasher::new();
    let sections: [&[&str]; 5] = [
        &["plugins", provider],
        &[provider],
        &["models", provider],
        &["agents", "lead"],
        &["deploy", "lead"],
    ];
    for path in sections {
        path.hash(&mut h);
        match value_at(root, path) {
            Some(v) => {
                true.hash(&mut h);
                hash_json_value(v, &mut h);
            }
            None => false.hash(&mut h),
        }
    }
    if kind == LeadTargetKind::AgentRuntime {
        let path = ["plugins", "agents"];
        path.hash(&mut h);
        match value_at(root, &path) {
            Some(v) => {
                true.hash(&mut h);
                hash_json_value(v, &mut h);
            }
            None => false.hash(&mut h),
        }
    }
    h.finish()
}

fn compute_provider_secret_digest(
    spec: Option<&PluginSpec>,
    secret_store: &SecretStore,
) -> u64 {
    let Some(spec) = spec else {
        return 0;
    };
    let Some(ref setup) = spec.setup else {
        return 0;
    };
    if setup.secrets.is_empty() {
        return 0;
    }
    secret_store.plugin_secret_digest(&spec.name, setup)
}

fn check_provider_ready(
    spec: &PluginSpec,
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
) -> Result<Option<String>, String> {
    let report = evaluate_plugin_setup(spec, true, secret_store, probe);
    let default_model = pick_report_default_model(&report);
    if report.state.is_ready() {
        return Ok(default_model);
    }
    let uses_runtime_auth_rpc = spec
        .setup
        .as_ref()
        .and_then(|s| s.auth.as_ref())
        .and_then(|a| a.probe_rpc.as_deref())
        == Some(AGENT_RUNTIME_AUTH_PROBE_RPC);
    if report.state == PluginSetupState::NeedsAuth
        && !probe.has_rpc_auth_probe()
        && uses_runtime_auth_rpc
    {
        match crate::builtins::probe_builtin_agent_runtime_auth(spec, secret_store) {
            Some(AuthProbeOutcome::Authenticated { .. }) => return Ok(default_model),
            Some(AuthProbeOutcome::Error(err)) => {
                return Err(format!("{} (error): {err}", spec.name));
            }
            Some(AuthProbeOutcome::Unauthenticated { detail: Some(detail) }) => {
                return Err(format!("{} ({}): {detail}", spec.name, report.state.as_str()));
            }
            Some(AuthProbeOutcome::Unauthenticated { detail: None }) | None => {}
        }
    }
    Err(format!("{} ({}): {}", spec.name, report.state.as_str(), report.summary))
}

fn evaluate_lead_readiness_with(
    cfg_p: Option<&Path>,
    user_cfg_p: Option<&Path>,
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
) -> LeadReadiness {
    let merged_root = match load_merged_config_root(cfg_p, user_cfg_p) {
        Ok(root) => root,
        Err(e) => return LeadReadiness::ConfigError(format!("invalid config: {e}")),
    };
    let by_name = crate::builtins::discover_provider_specs(cfg_p, user_cfg_p);
    let launch_cfg = cfg_p.or(user_cfg_p).map(Path::to_path_buf);
    let root_ref = merged_root.as_ref();
    let make_target = |kind: LeadTargetKind,
                       provider: &str,
                       spec: Option<&PluginSpec>,
                       model: Option<String>,
                       pass_model_flag: bool| LeadLaunchTarget {
        kind,
        provider: provider.to_string(),
        model,
        pass_model_flag,
        config_path: launch_cfg.clone(),
        config_digest: compute_provider_config_digest(root_ref, provider, kind),
        secret_digest: compute_provider_secret_digest(spec, secret_store),
    };

    if let Some(model) = root_ref.and_then(configured_explicit_model) {
        let scheme = model_scheme(&model);
        if let Some((spec, enabled)) = by_name.get(scheme) {
            let kind = if spec.contracts.contains_key(CONTRACT_MODEL_PROVIDER) {
                Some(LeadTargetKind::ModelProvider)
            } else if spec.contracts.contains_key(CONTRACT_AGENT_RUNTIME) {
                Some(LeadTargetKind::AgentRuntime)
            } else {
                None
            };
            if let Some(kind) = kind {
                if !*enabled {
                    return LeadReadiness::Waiting {
                        reason: format!(
                            "model '{model}' requires provider '{scheme}' (enable it in Settings -> Model Providers)"
                        ),
                        has_enabled_unready: false,
                    };
                }
                if let Err(reason) = check_provider_ready(spec, secret_store, probe) {
                    return LeadReadiness::Waiting { reason, has_enabled_unready: true };
                }
                if kind == LeadTargetKind::AgentRuntime && !cfg!(feature = "pkg-agents") {
                    return LeadReadiness::Waiting {
                        reason: format!(
                            "agent runtime '{scheme}' is ready, but this build omits pkg-agents"
                        ),
                        has_enabled_unready: false,
                    };
                }
                return LeadReadiness::Ready(make_target(
                    kind,
                    scheme,
                    Some(spec),
                    Some(model.clone()),
                    true,
                ));
            }
        }
        return LeadReadiness::Ready(make_target(
            LeadTargetKind::ModelProvider,
            scheme,
            None,
            Some(model.clone()),
            true,
        ));
    }

    let mut unready_model_provider: Option<String> = None;
    for (spec, enabled) in by_name.values() {
        if !*enabled || !spec.contracts.contains_key(CONTRACT_MODEL_PROVIDER) {
            continue;
        }
        match check_provider_ready(spec, secret_store, probe) {
            Ok(default_model) => {
                let (model, pass_model_flag) =
                    match root_ref.and_then(|root| configured_provider_model(root, &spec.name)) {
                        Some(cfg_model) => (Some(cfg_model), false),
                        // Pass the canonical built-in/stored default when `[models]` and
                        // `[plugins.<p>].default_model` are unset so OopModelRouter routes to
                        // this provider instead of the fallback echo plugin and `agent:lead`
                        // records a selected model.
                        None => {
                            let pass = default_model.is_some();
                            (default_model, pass)
                        }
                    };
                return LeadReadiness::Ready(make_target(
                    LeadTargetKind::ModelProvider,
                    &spec.name,
                    Some(spec),
                    model,
                    pass_model_flag,
                ));
            }
            Err(reason) => {
                if unready_model_provider.is_none() {
                    unready_model_provider = Some(reason);
                }
            }
        }
    }

    let mut unready_peer_runtime: Option<String> = None;
    let mut unsupported_peer_runtime: Option<String> = None;
    for (spec, enabled) in by_name.values() {
        if !*enabled
            || spec.contracts.contains_key(CONTRACT_MODEL_PROVIDER)
            || !spec.contracts.contains_key(CONTRACT_AGENT_RUNTIME)
        {
            continue;
        }
        match check_provider_ready(spec, secret_store, probe) {
            Ok(default_model) => {
                if cfg!(feature = "pkg-agents") {
                    let model = root_ref
                        .and_then(|root| configured_provider_model(root, &spec.name))
                        .or(default_model);
                    let pass_model_flag = model.is_some();
                    return LeadReadiness::Ready(make_target(
                        LeadTargetKind::AgentRuntime,
                        &spec.name,
                        Some(spec),
                        model,
                        pass_model_flag,
                    ));
                }
                if unsupported_peer_runtime.is_none() {
                    unsupported_peer_runtime = Some(spec.name.clone());
                }
            }
            Err(reason) => {
                if unready_peer_runtime.is_none() {
                    unready_peer_runtime = Some(reason);
                }
            }
        }
    }
    if let Some(reason) = unready_model_provider {
        return LeadReadiness::Waiting { reason, has_enabled_unready: true };
    }
    if let Some(peer) = unsupported_peer_runtime {
        return LeadReadiness::Waiting {
            reason: format!("agent runtime '{peer}' is ready, but this build omits pkg-agents"),
            has_enabled_unready: false,
        };
    }
    if let Some(reason) = unready_peer_runtime {
        return LeadReadiness::Waiting { reason, has_enabled_unready: true };
    }

    LeadReadiness::Waiting {
        reason: "no model provider enabled (enable one in Settings -> Model Providers or run `imp pkg setup <provider>`)"
            .to_string(),
        has_enabled_unready: false,
    }
}

pub(super) fn evaluate_lead_provider_readiness(layout: &SuperviseLayout) -> LeadReadiness {
    let (primary, secondary) = lead_config_candidates(layout);
    let cfg_p = primary.is_file().then_some(primary.as_path());
    let user_cfg_p = secondary.as_deref().filter(|p| p.is_file());
    let secret_store = SecretStore::default_host();
    let probe = HostSetupProbe::default();
    evaluate_lead_readiness_with(cfg_p, user_cfg_p, &secret_store, &probe)
}

fn build_lead_command(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    target: &LeadLaunchTarget,
    store_url: Option<&str>,
    state_flag: &str,
) -> Result<Command, String> {
    let backend = resolve_supervised_store_backend(layout)?;
    let mut cmd = Command::new(imp_bin);
    cmd.arg("run");
    if let Some(ref cfg) = target.config_path {
        if cfg.is_file() {
            cmd.arg("--config").arg(cfg);
        }
    }
    let http_token = match backend {
        SupervisedStoreBackend::Sqlite => {
            cmd.arg(state_flag).arg(&layout.store_path);
            None
        }
        SupervisedStoreBackend::Postgres => {
            let url = store_url.filter(|u| !u.trim().is_empty()).ok_or_else(|| {
                "supervised postgres lead requires a running imp state HTTP URL".to_string()
            })?;
            let (agent_token, _) = read_validated_secret_file(&layout.agent_auth_secret_path)?;
            cmd.arg(state_flag).arg(url);
            Some(agent_token)
        }
    };
    cmd.args(["--principal", "lead", "--role", "lead"]);
    if target.pass_model_flag {
        if let Some(ref model) = target.model {
            cmd.arg("--model").arg(model);
        }
    }
    cmd.args(["--output-format", "jsonl", "--keep-alive"])
        .env(ENV_SUPERVISOR_MANAGED_UI, "1")
        .env(ENV_UPGRADE_SUPERVISOR_SOCK, &layout.supervise_sock)
        .env_remove(ENV_SUPERVISOR_OWNER_TOKEN)
        .env_remove(ENV_SUPERVISOR_AGENT_TOKEN)
        .env_remove(ENV_SUPERVISOR_LOOPBACK_PROXY)
        .env_remove(ENV_SUPERVISOR_DEVICE_AUTH_DIR)
        .env_remove(ENV_SUPERVISOR_WAKE_ROUTER)
        .env_remove(ENV_SUPERVISOR_TS_STORE_SOCK)
        .env_remove(ENV_SUPERVISOR_TS_BRIDGE_TOKEN)
        .env_remove(impromptu_store::STORE_AUTH_TOKEN_ENV);
    strip_postgres_dsn_env(&mut cmd);
    if let Some(tok) = http_token {
        cmd.env(impromptu_store::STORE_ENV_TOKEN, tok.as_str());
    } else {
        cmd.env_remove(impromptu_store::STORE_ENV_TOKEN);
    }
    match target.kind {
        LeadTargetKind::AgentRuntime => {
            cmd.env(ENV_SUPERVISOR_LEAD_RUNTIME, &target.provider);
        }
        LeadTargetKind::ModelProvider => {
            cmd.env_remove(ENV_SUPERVISOR_LEAD_RUNTIME);
        }
    }
    Ok(cmd)
}

fn spawn_lead_process(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    target: &LeadLaunchTarget,
    store_url: Option<&str>,
    restarts: u64,
) -> Result<ManagedChild, String> {
    let state_flag = if binary_supports_state_flag(imp_bin) { "--state" } else { "--store" };
    let cmd = build_lead_command(imp_bin, layout, target, store_url, state_flag)?;

    let log_path = layout.logs_dir.join("lead.log");
    let (mut child, _banner) = spawn_and_await_json_banner(
        "lead",
        "lead",
        cmd,
        &log_path,
        "app.start",
        AGENT_READY_TIMEOUT,
        restarts,
    )?;
    child.ready = true;
    Ok(child)
}

/// Ensures `agent:lead` is marked `offline` if the stopped `lead` process exited before running
/// its `app.shutdown` hook (e.g. `SIGTERM` right after `app.start`, crash, or `SIGKILL`), without
/// ever clobbering a successor process holding a different `meta.pid`.
pub(super) async fn mark_lead_offline_if_pid(store_path: &Path, expected_pid: u32) {
    if !store_path.is_file() {
        return;
    }
    let Ok(store) = super::open_sqlite_store_at(store_path, false).await else {
        return;
    };
    let _ = tokio::task::spawn_blocking(move || {
        let Some(node) = store.node_get("agent:lead").ok().flatten() else {
            return;
        };
        if node.deleted || node.has_tag("offline") {
            return;
        }
        let recorded_pid = node.body.pointer("/meta/pid").and_then(Value::as_u64);
        if recorded_pid.is_some_and(|p| p != 0 && p != u64::from(expected_pid)) {
            return;
        }
        impromptu_swarm::mark_actor_offline(&store, "lead");
    })
    .await;
}

const META_SUPERVISOR_STATE: &str = "supervisor_state";
const META_SUPERVISOR_REASON: &str = "supervisor_reason";

fn is_recorded_pid_alive(pid: u64) -> bool {
    #[cfg(unix)]
    {
        i32::try_from(pid).is_ok_and(impromptu_core::child::is_pid_alive)
    }
    #[cfg(not(unix))]
    {
        pid > 0
    }
}

/// Mirrors `LeadSupervisor`'s `waiting_for_provider` / `degraded` state onto an already-existing
/// `agent:lead` actor node (clearing it on `Ready` / `Stopped`) so chat surfaces an actionable
/// reason instead of waiting silently. Never creates `agent:lead` on a fresh zero-provider store,
/// never refreshes `heartbeat_ms`, and never clobbers a live external `lead` PID.
async fn sync_lead_supervisor_state(
    store_path: &Path,
    state: LeadAgentState,
    reason: Option<&str>,
) -> bool {
    if !store_path.is_file() {
        return true;
    }
    let Ok(store) = super::open_sqlite_store_at(store_path, false).await else {
        return false;
    };
    let desired: Option<(&'static str, Option<String>)> = match state {
        LeadAgentState::WaitingForProvider | LeadAgentState::Degraded => {
            Some((state.as_str(), reason.map(str::to_string)))
        }
        LeadAgentState::Ready | LeadAgentState::Stopped => None,
    };
    tokio::task::spawn_blocking(move || {
        use impromptu_store::{Caller, CommitError, CommitOp, Precondition};
        let Ok(caller) = Caller::agent("lead") else {
            return false;
        };
        if desired.is_some() {
            let Ok(opt) = store.node_get("agent:lead") else {
                return false;
            };
            let Some(node) = opt.filter(|n| !n.deleted) else {
                return true;
            };
            if !node.has_tag("offline") {
                let recorded_pid = node.body.pointer("/meta/pid").and_then(Value::as_u64);
                if recorded_pid.is_some_and(|p| p > 0 && is_recorded_pid_alive(p)) {
                    return true;
                }
                impromptu_swarm::mark_actor_offline(&store, "lead");
            }
        }
        for _ in 0..4 {
            let Ok(opt) = store.node_get("agent:lead") else {
                return false;
            };
            let Some(node) = opt.filter(|n| !n.deleted) else {
                return true;
            };
            let cur_state = node
                .body
                .pointer("/meta/supervisor_state")
                .and_then(Value::as_str);
            let cur_reason = node
                .body
                .pointer("/meta/supervisor_reason")
                .and_then(Value::as_str);
            let want_state = desired.as_ref().map(|(s, _)| *s);
            let want_reason = desired.as_ref().and_then(|(_, r)| r.as_deref());
            if cur_state == want_state && cur_reason == want_reason {
                return true;
            }
            let mut body = match node.body {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            let meta = body
                .entry("meta".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if !meta.is_object() {
                *meta = Value::Object(Map::new());
            }
            if let Some(obj) = meta.as_object_mut() {
                match want_state {
                    Some(s) => {
                        obj.insert(META_SUPERVISOR_STATE.to_string(), json!(s));
                    }
                    None => {
                        obj.remove(META_SUPERVISOR_STATE);
                    }
                }
                match want_reason {
                    Some(r) => {
                        obj.insert(META_SUPERVISOR_REASON.to_string(), json!(r));
                    }
                    None => {
                        obj.remove(META_SUPERVISOR_REASON);
                    }
                }
            }
            match store.commit_as(
                &caller,
                &[Precondition::NodeVersion {
                    id: "agent:lead".to_string(),
                    expected: node.version,
                }],
                &[CommitOp::PutNode {
                    id: Some("agent:lead".to_string()),
                    tags: Vec::new(),
                    owner: node.owner,
                    body: Value::Object(body),
                }],
            ) {
                Ok(_) => return true,
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(_) => return false,
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

async fn stop_lead_and_mark_offline(slot: &mut Option<ManagedChild>, store_path: &Path) {
    if let Some(mut old) = slot.take() {
        let pid = old.group.id();
        old.stop_reverse_graceful();
        mark_lead_offline_if_pid(store_path, pid).await;
    }
}

pub(super) struct LeadSupervisor {
    last_fingerprint: Option<Vec<(PathBuf, Option<FileStamp>)>>,
    last_probe_at: Option<Instant>,
    has_enabled_unready: bool,
    degraded_until_change: bool,
    active_target: Option<LeadLaunchTarget>,
    restart_times: VecDeque<Instant>,
    pending_restart: Option<(u64, Instant)>,
    snapshot: LeadAgentSnapshot,
    last_synced_store_state: Option<(LeadAgentState, Option<String>)>,
    notice_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
}

impl LeadSupervisor {
    pub fn new() -> Self {
        Self {
            last_fingerprint: None,
            last_probe_at: None,
            has_enabled_unready: false,
            degraded_until_change: false,
            active_target: None,
            restart_times: VecDeque::new(),
            pending_restart: None,
            snapshot: LeadAgentSnapshot::default(),
            last_synced_store_state: None,
            notice_tx: None,
        }
    }

    pub fn set_notice_sender(&mut self, tx: Option<tokio::sync::mpsc::UnboundedSender<String>>) {
        self.notice_tx = tx;
    }

    fn publish(&mut self, status_state: &Arc<Mutex<SupervisorStatusState>>, snap: LeadAgentSnapshot) {
        self.snapshot = snap.clone();
        lock_or_recover(status_state).lead = snap;
    }

    async fn publish_and_sync(
        &mut self,
        status_state: &Arc<Mutex<SupervisorStatusState>>,
        store_path: &Path,
        snap: LeadAgentSnapshot,
    ) {
        let key = (snap.state, snap.reason.clone());
        if self.last_synced_store_state.as_ref() != Some(&key)
            && sync_lead_supervisor_state(store_path, key.0, key.1.as_deref()).await
        {
            self.last_synced_store_state = Some(key);
        }
        self.publish(status_state, snap);
    }

    pub fn mark_stopped(&mut self, status_state: &Arc<Mutex<SupervisorStatusState>>) {
        self.active_target = None;
        self.pending_restart = None;
        self.has_enabled_unready = false;
        self.last_synced_store_state = None;
        self.publish(status_state, LeadAgentSnapshot::default());
    }

    pub async fn reset_and_reconcile(
        &mut self,
        imp_bin: &Path,
        layout: &SuperviseLayout,
        triad: &mut TriadChildren,
        status_state: &Arc<Mutex<SupervisorStatusState>>,
    ) {
        self.degraded_until_change = false;
        self.restart_times.clear();
        self.pending_restart = None;
        self.active_target = None;
        self.snapshot.restarts = 0;
        self.reconcile(imp_bin, layout, triad, status_state, true).await;
    }

    pub async fn reconcile(
        &mut self,
        imp_bin: &Path,
        layout: &SuperviseLayout,
        triad: &mut TriadChildren,
        status_state: &Arc<Mutex<SupervisorStatusState>>,
        force: bool,
    ) {
        if lock_or_recover(status_state).shutting_down {
            return;
        }
        if triad.state.is_none() {
            if triad.lead.is_some() {
                stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
                let _ = sync_lead_supervisor_state(
                    &layout.store_path,
                    LeadAgentState::Stopped,
                    None,
                )
                .await;
                self.mark_stopped(status_state);
            }
            return;
        }
        let new_fp = compute_lead_watch_fingerprint(layout, self.last_fingerprint.as_deref());
        let config_changed = self.last_fingerprint.as_ref() != Some(&new_fp);

        if let Some((prev, st)) = check_child_exited(&mut triad.lead) {
            stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
            self.active_target = None;
            let next_restarts = prev + 1;
            if !config_changed && !force && !record_restart_within_window(&mut self.restart_times) {
                self.degraded_until_change = true;
                self.pending_restart = None;
                self.publish_and_sync(
                    status_state,
                    &layout.store_path,
                    LeadAgentSnapshot {
                        state: LeadAgentState::Degraded,
                        pid: None,
                        provider: self.snapshot.provider.clone(),
                        model: self.snapshot.model.clone(),
                        reason: Some(format!(
                            "lead agent exited repeatedly ({st}); waiting for config or provider change"
                        )),
                        restarts: next_restarts,
                    },
                )
                .await;
                return;
            }
            super::repl::emit_supervisor_notice(
                layout,
                self.notice_tx.as_ref(),
                &format!("[imp up] lead agent exited unexpectedly ({st}); scheduling restart"),
            );
            self.pending_restart = Some((next_restarts, Instant::now() + LEAD_RESTART_BACKOFF));
            self.publish_and_sync(
                status_state,
                &layout.store_path,
                LeadAgentSnapshot {
                    state: LeadAgentState::Degraded,
                    pid: None,
                    provider: self.snapshot.provider.clone(),
                    model: self.snapshot.model.clone(),
                    reason: Some(format!("lead agent exited ({st}); restarting")),
                    restarts: next_restarts,
                },
            )
            .await;
        }

        if config_changed || force {
            self.degraded_until_change = false;
            self.restart_times.clear();
        }
        if self.degraded_until_change {
            return;
        }

        let restart_due = self
            .pending_restart
            .is_some_and(|(_, at)| config_changed || force || Instant::now() >= at);
        let unready_reprobe_due = self.has_enabled_unready
            && self
                .last_probe_at
                .is_some_and(|t| t.elapsed() >= LEAD_UNREADY_REPROBE_INTERVAL);
        if !(force || config_changed || unready_reprobe_due || restart_due) {
            return;
        }

        let next_restarts = if restart_due {
            self.pending_restart.take().map_or(self.snapshot.restarts, |(r, _)| r)
        } else {
            self.snapshot.restarts
        };

        let layout_clone = layout.clone();
        let readiness = match tokio::task::spawn_blocking(move || {
            evaluate_lead_provider_readiness(&layout_clone)
        })
        .await
        {
            Ok(r) => r,
            Err(e) => LeadReadiness::ConfigError(format!("provider readiness probe failed: {e}")),
        };
        self.last_fingerprint = Some(new_fp);
        self.last_probe_at = Some(Instant::now());

        if lock_or_recover(status_state).shutting_down || triad.state.is_none() {
            return;
        }

        match readiness {
            LeadReadiness::ConfigError(err) => {
                self.has_enabled_unready = false;
                self.degraded_until_change = true;
                self.active_target = None;
                stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
                self.publish_and_sync(
                    status_state,
                    &layout.store_path,
                    LeadAgentSnapshot {
                        state: LeadAgentState::Degraded,
                        reason: Some(sanitize_lead_reason(&err)),
                        restarts: next_restarts,
                        ..Default::default()
                    },
                )
                .await;
            }
            LeadReadiness::Waiting { reason, has_enabled_unready } => {
                self.has_enabled_unready = has_enabled_unready;
                self.active_target = None;
                stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
                self.publish_and_sync(
                    status_state,
                    &layout.store_path,
                    LeadAgentSnapshot {
                        state: LeadAgentState::WaitingForProvider,
                        reason: Some(sanitize_lead_reason(&reason)),
                        restarts: next_restarts,
                        ..Default::default()
                    },
                )
                .await;
            }
            LeadReadiness::Ready(target) => {
                self.has_enabled_unready = false;
                if !restart_due && self.active_target.as_ref() == Some(&target) {
                    if let Some(ref mut child) = triad.lead {
                        let snap = child.snapshot();
                        if snap.running {
                            self.publish_and_sync(
                                status_state,
                                &layout.store_path,
                                LeadAgentSnapshot {
                                    state: LeadAgentState::Ready,
                                    pid: snap.pid,
                                    provider: Some(target.provider),
                                    model: target.model,
                                    reason: None,
                                    restarts: snap.restarts,
                                },
                            )
                            .await;
                            return;
                        }
                    }
                }
                stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
                let bin_clone = imp_bin.to_path_buf();
                let layout_clone = layout.clone();
                let target_clone = target.clone();
                let store_url_clone = triad.state.as_ref().and_then(|s| s.url.clone());
                let spawned = match tokio::task::spawn_blocking(move || {
                    spawn_lead_process(
                        &bin_clone,
                        &layout_clone,
                        &target_clone,
                        store_url_clone.as_deref(),
                        next_restarts,
                    )
                })
                .await
                {
                    Ok(res) => res,
                    Err(e) => Err(format!("lead spawn task failed: {e}")),
                };
                match spawned {
                    Ok(mut child) => {
                        if lock_or_recover(status_state).shutting_down || triad.state.is_none() {
                            let pid = child.group.id();
                            child.stop_reverse_graceful();
                            mark_lead_offline_if_pid(&layout.store_path, pid).await;
                            return;
                        }
                        let pid = child.group.id();
                        triad.lead = Some(child);
                        self.active_target = Some(target.clone());
                        self.publish_and_sync(
                            status_state,
                            &layout.store_path,
                            LeadAgentSnapshot {
                                state: LeadAgentState::Ready,
                                pid: Some(pid),
                                provider: Some(target.provider),
                                model: target.model,
                                reason: None,
                                restarts: next_restarts,
                            },
                        )
                        .await;
                    }
                    Err(err) => {
                        let reason = sanitize_lead_reason(&err);
                        super::repl::emit_supervisor_notice(
                            layout,
                            self.notice_tx.as_ref(),
                            &format!(
                                "[imp up] lead agent failed to start (triad stays healthy): {reason}"
                            ),
                        );
                        self.active_target = None;
                        self.degraded_until_change = true;
                        self.publish_and_sync(
                            status_state,
                            &layout.store_path,
                            LeadAgentSnapshot {
                                state: LeadAgentState::Degraded,
                                pid: None,
                                provider: Some(target.provider),
                                model: target.model,
                                reason: Some(reason),
                                restarts: next_restarts,
                            },
                        )
                        .await;
                    }
                }
            }
        }
    }
}

pub(super) struct TriadChildren {
    pub state: Option<ManagedChild>,
    pub ui: Option<ManagedChild>,
    pub agent: Option<ManagedChild>,
    pub lead: Option<ManagedChild>,
    pub setup_notify: Arc<Notify>,
}

impl TriadChildren {
    pub fn new() -> Self {
        Self {
            state: None,
            ui: None,
            agent: None,
            lead: None,
            setup_notify: Arc::new(Notify::new()),
        }
    }

    pub fn snapshots(&mut self) -> Vec<ManagedProcSnapshot> {
        let mut out = Vec::with_capacity(3);
        if let Some(ref mut s) = self.state {
            out.push(s.snapshot());
        }
        if let Some(ref mut u) = self.ui {
            out.push(u.snapshot());
        }
        if let Some(ref mut a) = self.agent {
            out.push(a.snapshot());
        }
        out
    }

    pub fn stop_all_reverse(&mut self) {
        if let Some(mut lead) = self.lead.take() {
            lead.stop_reverse_graceful();
        }
        if let Some(mut agent) = self.agent.take() {
            agent.stop_reverse_graceful();
        }
        if let Some(mut ui) = self.ui.take() {
            ui.stop_reverse_graceful();
        }
        if let Some(mut state) = self.state.take() {
            state.stop_reverse_graceful();
        }
    }
}

impl Drop for TriadChildren {
    fn drop(&mut self) {
        self.stop_all_reverse();
    }
}

pub(super) fn record_restart_within_window(times: &mut VecDeque<Instant>) -> bool {
    times.retain(|t| t.elapsed() < RESTART_WINDOW);
    if times.len() >= MAX_RESTARTS_IN_WINDOW {
        return false;
    }
    times.push_back(Instant::now());
    true
}

pub(super) fn check_child_exited(
    slot: &mut Option<ManagedChild>,
) -> Option<(u64, std::process::ExitStatus)> {
    slot.as_mut()
        .and_then(|c| c.group.try_wait().ok().flatten().map(|s| (c.restarts, s)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::{
        binary_supports_state_flag, build_lead_command, build_state_command,
        evaluate_lead_readiness_with, is_plugin_setup_event_line, probe_binary_cli_compat,
        read_file_stamp, read_log_tail_bounded, sanitize_lead_reason, BinaryCliCompat,
        HostSetupProbe, LeadAgentState, LeadLaunchTarget, LeadReadiness, LeadSupervisor,
        LeadTargetKind, SecretStore, SuperviseLayout, SupervisedStoreBackend,
        SupervisorStatusState, TriadChildren, ENV_SUPERVISOR_TS_BRIDGE_TOKEN,
        ENV_SUPERVISOR_TS_STORE_SOCK, MAX_LEAD_REASON_CHARS, MAX_LOG_TAIL_BYTES,
    };
    use impromptu_services::secrets::SetSecretOptions;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    fn write_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn binary_supports_state_flag_detects_pre_rename_lkg_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = write_script(
            tmp.path(),
            "imp-legacy",
            "#!/bin/sh\nprintf '  --store <PATH>  Store database path\\n'\n",
        );
        let current = write_script(
            tmp.path(),
            "imp-current",
            "#!/bin/sh\nprintf '  --state <PATH>  State database path\\n'\n",
        );
        let serve_only = write_script(
            tmp.path(),
            "imp-serve-only",
            "#!/bin/sh\nif [ \"$1\" = \"serve\" ] && [ \"$2\" = \"state\" ]; then\n  printf '  --state <PATH>  State database path\\n'\n  exit 0\nfi\nexit 2\n",
        );
        let failing = write_script(tmp.path(), "imp-fail", "#!/bin/sh\nexit 1\n");
        assert!(!binary_supports_state_flag(&legacy));
        assert_eq!(
            probe_binary_cli_compat(&legacy),
            BinaryCliCompat { top_level_services: false, state_flag: false }
        );
        assert_eq!(
            probe_binary_cli_compat(&serve_only),
            BinaryCliCompat { top_level_services: false, state_flag: true }
        );
        assert!(binary_supports_state_flag(&current));
        assert_eq!(
            probe_binary_cli_compat(&current),
            BinaryCliCompat { top_level_services: true, state_flag: true }
        );
        assert!(binary_supports_state_flag(&failing));
        assert_eq!(
            probe_binary_cli_compat(&failing),
            BinaryCliCompat { top_level_services: true, state_flag: true }
        );
        if let Ok(exe) = std::env::current_exe() {
            assert!(binary_supports_state_flag(&exe));
            assert_eq!(
                probe_binary_cli_compat(&exe),
                BinaryCliCompat { top_level_services: true, state_flag: true }
            );
        }
    }

    #[test]
    fn plugin_setup_event_line_matches_only_setup_store_events() {
        assert!(is_plugin_setup_event_line(
            r#"{"event":"store_event","kind":"plugin.setup_updated","target":"plugin:gemini"}"#
        ));
        assert!(is_plugin_setup_event_line(
            r#"{"event":"store_event","kind":"node.put","target":"plugin_setup:gemini"}"#
        ));
        assert!(!is_plugin_setup_event_line(
            r#"{"event":"store_event","kind":"message","target":"channel:general","payload":{"text":"plugin_setup:gemini"}}"#
        ));
        assert!(!is_plugin_setup_event_line(
            r#"{"event":"ready","target":"plugin_setup:gemini"}"#
        ));
        assert!(!is_plugin_setup_event_line("not json plugin_setup"));
    }

    #[test]
    fn evaluate_lead_readiness_covers_zero_config_explicit_model_and_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let secrets = SecretStore::vault_only(tmp.path().join("state"));
        let probe = HostSetupProbe::default();

        match evaluate_lead_readiness_with(None, None, &secrets, &probe) {
            LeadReadiness::Waiting { reason, has_enabled_unready } => {
                assert!(!has_enabled_unready);
                assert!(reason.contains("no model provider enabled"), "{reason}");
            }
            other => panic!("expected zero-config Waiting, got {other:?}"),
        }

        let cfg = tmp.path().join("config.toml");
        std::fs::write(&cfg, "[models\ndefault = \"broken\"\n").unwrap();
        assert!(matches!(
            evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe),
            LeadReadiness::ConfigError(_)
        ));

        std::fs::write(&cfg, "[models]\ndefault = \"echo:base\"\n").unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => {
                assert_eq!(t.provider, "echo");
                assert_eq!(t.model.as_deref(), Some("echo:base"));
                assert!(t.pass_model_flag);
                assert_eq!(t.config_path.as_deref(), Some(cfg.as_path()));
            }
            other => panic!("expected Ready for echo:base, got {other:?}"),
        }

        std::fs::write(
            &cfg,
            "[models]\ndefault = \"echo:base\"\n[agents.lead]\nmodel = \"echo:lead\"\n",
        )
        .unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => {
                assert_eq!(t.model.as_deref(), Some("echo:lead"));
            }
            other => panic!("expected Ready for echo:lead, got {other:?}"),
        }

        std::fs::write(&cfg, "[models]\ndefault = \"gemini:gemini-2.5-flash\"\n").unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Waiting { reason, has_enabled_unready } => {
                assert!(!has_enabled_unready);
                assert!(reason.contains("gemini"), "{reason}");
            }
            other => panic!("expected Waiting when gemini is disabled, got {other:?}"),
        }
    }

    #[test]
    fn read_log_tail_and_sanitize_lead_reason_keep_prefix_and_trailing_error() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("lead.log");
        let mut content = String::from("STALE_INITIAL_APP_START\n");
        content.push_str(&"é".repeat(3000));
        content.push_str("\nFATAL_TRAILING_ERROR: bad runtime flag\n");
        std::fs::write(&log_path, &content).unwrap();

        let tail = read_log_tail_bounded(&log_path, MAX_LOG_TAIL_BYTES);
        assert!(tail.len() <= MAX_LOG_TAIL_BYTES as usize, "len={}", tail.len());
        assert!(!tail.contains("STALE_INITIAL_APP_START"));
        assert!(!tail.contains('\u{FFFD}'), "must not split UTF-8 char");
        assert!(tail.contains("FATAL_TRAILING_ERROR: bad runtime flag"));

        let raw = format!(
            "imp lead failed during startup (stdout closed before readiness banner); log={tail}"
        );
        let sanitized = sanitize_lead_reason(&raw);
        assert!(sanitized.chars().count() <= MAX_LEAD_REASON_CHARS);
        assert!(sanitized.starts_with("imp lead failed during startup"), "{sanitized}");
        assert!(sanitized.contains("; log=..."), "{sanitized}");
        assert!(sanitized.ends_with("FATAL_TRAILING_ERROR: bad runtime flag"), "{sanitized}");
        assert!(!sanitized.contains("STALE_INITIAL_APP_START"));

        let plain = format!("HEAD_ERR {} TAIL_ERR", "x".repeat(600));
        let plain_san = sanitize_lead_reason(&plain);
        assert!(plain_san.chars().count() <= MAX_LEAD_REASON_CHARS);
        assert!(plain_san.starts_with("HEAD_ERR"));
        assert!(plain_san.ends_with("TAIL_ERR"));
    }

    #[tokio::test]
    async fn reconcile_never_spawns_when_state_is_none_and_mark_stopped_clears_unready() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        let cfg_path = cfg_dir.join("config.toml");
        std::fs::write(&cfg_path, "[models]\ndefault = \"echo:should-not-spawn\"\n").unwrap();
        let marker = tmp.path().join("spawned.marker");
        let fake_imp = write_script(
            tmp.path(),
            "fake-imp",
            &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
        );
        let layout = SuperviseLayout::from_dirs(
            cfg_dir,
            Some(cfg_path),
            state_dir.clone(),
            state_dir.join("store.db"),
            "127.0.0.1".to_string(),
            0,
        );
        let status = Arc::new(Mutex::new(SupervisorStatusState::new(None)));
        let mut triad = TriadChildren::new();
        let mut sup = LeadSupervisor::new();
        sup.has_enabled_unready = true;
        sup.mark_stopped(&status);
        assert!(!sup.has_enabled_unready, "mark_stopped must clear has_enabled_unready");
        assert_eq!(status.lock().unwrap().lead.state, LeadAgentState::Stopped);

        sup.reconcile(&fake_imp, &layout, &mut triad, &status, true).await;
        assert!(triad.lead.is_none());
        assert!(!marker.exists(), "reconcile must not spawn lead while triad.state is None");
        assert_eq!(status.lock().unwrap().lead.state, LeadAgentState::Stopped);
    }

    #[cfg(all(feature = "pkg-agents", feature = "pkg-claude"))]
    #[test]
    fn lead_readiness_selects_agent_runtime_and_tracks_active_secret_and_config_only() {
        let tmp = tempfile::tempdir().unwrap();
        let secrets = SecretStore::vault_only(tmp.path().join("state")).with_env_fallback(false);
        let probe = HostSetupProbe::default();
        let stub = write_script(
            tmp.path(),
            "claude",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.50'; exit 0; fi\nif [ \"$1\" = \"auth\" ]; then echo '{\"loggedIn\":true}'; exit 0; fi\nexit 0\n",
        );
        let cfg = tmp.path().join("config.toml");
        std::fs::write(
            &cfg,
            format!("[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\n", stub.display()),
        )
        .unwrap();

        let t1 = match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => t,
            other => panic!("expected Ready agent_runtime for claude, got {other:?}"),
        };
        assert_eq!(t1.kind, LeadTargetKind::AgentRuntime);
        assert_eq!(t1.provider, "claude");
        assert_eq!(t1.model.as_deref(), Some("claude/sonnet"));
        assert!(t1.pass_model_flag);

        // Sibling provider config toggle and sibling secret must NOT change active target.
        std::fs::write(
            &cfg,
            format!(
                "[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\n\n[plugins.codex]\nenabled = false\n",
                stub.display()
            ),
        )
        .unwrap();
        secrets
            .set_secret("OPENAI_API_KEY", "test-sibling-key-1", SetSecretOptions::for_plugin("codex"))
            .unwrap();
        let t_sibling = match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => t,
            other => panic!("expected Ready after sibling change, got {other:?}"),
        };
        assert_eq!(t_sibling, t1);

        // Rotating the active provider's secret MUST change secret_digest.
        secrets
            .set_secret("ANTHROPIC_API_KEY", "test-active-key-1", SetSecretOptions::for_plugin("claude"))
            .unwrap();
        let t_sec1 = match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => t,
            other => panic!("expected Ready after active secret set, got {other:?}"),
        };
        assert_ne!(t_sec1.secret_digest, t1.secret_digest);
        secrets
            .set_secret("ANTHROPIC_API_KEY", "test-active-key-2", SetSecretOptions::for_plugin("claude"))
            .unwrap();
        let t_sec2 = match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => t,
            other => panic!("expected Ready after active secret rotate, got {other:?}"),
        };
        assert_ne!(t_sec2.secret_digest, t_sec1.secret_digest);

        // Editing a non-model key on the active provider MUST change config_digest.
        std::fs::write(
            &cfg,
            format!(
                "[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\ncredential_mode = \"api_key\"\n",
                stub.display()
            ),
        )
        .unwrap();
        let t_cfg = match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => t,
            other => panic!("expected Ready after non-model config edit, got {other:?}"),
        };
        assert_ne!(t_cfg.config_digest, t_sec2.config_digest);

        // Fresh-install Gemini with zero [models] and no default_model passes its canonical
        // default so OopModelRouter does not fall back to echo; explicit default_model stays raw.
        secrets
            .set_secret("GEMINI_API_KEY", "test-gemini-key-1", SetSecretOptions::for_plugin("gemini"))
            .unwrap();
        std::fs::write(&cfg, "[plugins.gemini]\nenabled = true\n").unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => {
                assert_eq!(t.kind, LeadTargetKind::ModelProvider);
                assert_eq!(t.provider, "gemini");
                assert_eq!(t.model.as_deref(), Some("gemini/gemini-2.5-flash"));
                assert!(t.pass_model_flag);
            }
            other => panic!("expected Ready gemini with default model, got {other:?}"),
        }
        std::fs::write(
            &cfg,
            "[plugins.gemini]\nenabled = true\ndefault_model = \"gemini-2.5-flash\"\n",
        )
        .unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => {
                assert_eq!(t.model.as_deref(), Some("gemini-2.5-flash"));
                assert!(!t.pass_model_flag);
            }
            other => panic!("expected Ready gemini with explicit model, got {other:?}"),
        }

        // Fresh-install Grok (xAI) with zero [models] resolves its canonical default.
        secrets
            .set_secret("XAI_API_KEY", "test-grok-key-1", SetSecretOptions::for_plugin("grok"))
            .unwrap();
        std::fs::write(&cfg, "[plugins.grok]\nenabled = true\n").unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => {
                assert_eq!(t.kind, LeadTargetKind::ModelProvider);
                assert_eq!(t.provider, "grok");
                assert_eq!(t.model.as_deref(), Some("grok/grok-4.7"));
                assert!(t.pass_model_flag);
            }
            other => panic!("expected Ready grok with default model, got {other:?}"),
        }

        // Fresh-install Codex and AGY with zero [models] also resolve canonical defaults.
        let codex_stub = write_script(
            tmp.path(),
            "codex",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'codex-cli 0.120.0'; exit 0; fi\nexit 0\n",
        );
        std::fs::write(
            &cfg,
            format!("[plugins.codex]\nenabled = true\nbinary_path = \"{}\"\n", codex_stub.display()),
        )
        .unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => {
                assert_eq!(t.kind, LeadTargetKind::AgentRuntime);
                assert_eq!(t.provider, "codex");
                assert_eq!(t.model.as_deref(), Some("codex/gpt-5.4"));
                assert!(t.pass_model_flag);
            }
            other => panic!("expected Ready codex with default model, got {other:?}"),
        }
        let agy_stub = write_script(
            tmp.path(),
            "agy",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'agy 1.2.0'; exit 0; fi\nexit 0\n",
        );
        secrets
            .set_secret("GEMINI_API_KEY", "test-agy-key-1", SetSecretOptions::for_plugin("agy"))
            .unwrap();
        std::fs::write(
            &cfg,
            format!("[plugins.agy]\nenabled = true\nbinary_path = \"{}\"\n", agy_stub.display()),
        )
        .unwrap();
        match evaluate_lead_readiness_with(Some(&cfg), None, &secrets, &probe) {
            LeadReadiness::Ready(t) => {
                assert_eq!(t.kind, LeadTargetKind::AgentRuntime);
                assert_eq!(t.provider, "agy");
                assert_eq!(t.model.as_deref(), Some("agy/default"));
                assert!(t.pass_model_flag);
            }
            other => panic!("expected Ready agy with default model, got {other:?}"),
        }
    }

    #[test]
    fn file_stamp_skips_rehash_for_old_unchanged_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("config.toml");
        std::fs::write(&p, "a = 1\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(30);
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
        let mut sentinel = read_file_stamp(&p, None).unwrap();
        let real_hash = sentinel.content_hash.unwrap();
        sentinel.content_hash = Some(real_hash ^ 0xdead_beef);
        let reused = read_file_stamp(&p, Some(&sentinel)).unwrap();
        assert_eq!(reused.content_hash, sentinel.content_hash);
    }

    #[test]
    fn postgres_state_and_lead_commands_omit_sqlite_and_strip_bridge_env() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        let cfg_path = cfg_dir.join("config.toml");
        let serve_sock = state_dir.join("run/tailscale-ui.sock");
        fs::write(
            &cfg_path,
            format!(
                "[store]\nbackend = \"postgres\"\n\
                 [store.http.auth.tailscale]\nidentity_auth = true\nserve_socket = {:?}\nexpected_daemon_uid = 0\n",
                serve_sock.display().to_string(),
            ),
        )
        .unwrap();
        let layout = SuperviseLayout::from_dirs(
            cfg_dir.clone(),
            Some(cfg_path.clone()),
            state_dir.clone(),
            state_dir.join("store.db"),
            "127.0.0.1".into(),
            7700,
        );
        let boot = super::super::bootstrap_layout_dirs_and_secrets(&layout).unwrap();
        assert!(!layout.store_path.exists(), "layout bootstrap must not create store.db");

        // Missing bridge token fails closed when Tailscale identity_auth is configured.
        assert!(
            build_state_command(Path::new("/bin/imp"), &layout, BinaryCliCompat::CURRENT, None)
                .is_err()
        );

        let (state_cmd, backend) = build_state_command(
            Path::new("/bin/imp"),
            &layout,
            BinaryCliCompat::CURRENT,
            Some(boot.ts_bridge_token.as_str()),
        )
        .unwrap();
        assert_eq!(backend, SupervisedStoreBackend::Postgres);
        let state_args: Vec<String> =
            state_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(
            state_args.windows(2).any(|w| w == ["--backend", "postgres"]),
            "expected --backend postgres in {state_args:?}"
        );
        assert!(!state_args.iter().any(|a| a == "--state" || a == "--store"), "{state_args:?}");
        assert!(!state_args.iter().any(|a| a.contains("store.db")), "{state_args:?}");
        let state_envs: BTreeMap<String, Option<String>> = state_cmd
            .get_envs()
            .map(|(k, v)| {
                (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned()))
            })
            .collect();
        assert_eq!(
            state_envs.get(ENV_SUPERVISOR_TS_STORE_SOCK).and_then(Option::as_deref),
            Some(layout.tailscale_store_sock().to_string_lossy().as_ref())
        );
        assert_eq!(
            state_envs.get(ENV_SUPERVISOR_TS_BRIDGE_TOKEN).and_then(Option::as_deref),
            Some(boot.ts_bridge_token.as_str())
        );

        let target = LeadLaunchTarget {
            kind: LeadTargetKind::ModelProvider,
            provider: "gemini".into(),
            model: Some("gemini/test".into()),
            pass_model_flag: true,
            config_path: Some(cfg_path.clone()),
            config_digest: 0,
            secret_digest: 0,
        };
        assert!(
            build_lead_command(Path::new("/bin/imp"), &layout, &target, None, "--state").is_err(),
            "postgres lead without running imp state URL must fail closed"
        );
        let lead_cmd = build_lead_command(
            Path::new("/bin/imp"),
            &layout,
            &target,
            Some("http://127.0.0.1:41234"),
            "--state",
        )
        .unwrap();
        let lead_args: Vec<String> =
            lead_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(
            lead_args.windows(2).any(|w| w == ["--state", "http://127.0.0.1:41234"]),
            "{lead_args:?}"
        );
        assert!(!lead_args.iter().any(|a| a.contains("store.db")), "{lead_args:?}");
        let lead_envs: BTreeMap<String, Option<String>> = lead_cmd
            .get_envs()
            .map(|(k, v)| {
                (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned()))
            })
            .collect();
        assert_eq!(
            lead_envs.get(impromptu_store::STORE_ENV_TOKEN).and_then(Option::as_deref),
            Some(boot.agent_token.as_str())
        );
        assert_eq!(lead_envs.get(ENV_SUPERVISOR_TS_STORE_SOCK), Some(&None));
        assert_eq!(lead_envs.get(ENV_SUPERVISOR_TS_BRIDGE_TOKEN), Some(&None));
        for key in super::POSTGRES_DSN_ENV_VARS {
            assert_eq!(lead_envs.get(*key), Some(&None), "lead must strip {key}");
            assert_ne!(state_envs.get(*key), Some(&None), "state must inherit {key}");
        }

        // serve_socket colliding with internal tailscale-store.sock fails closed.
        let colliding = state_dir.join("run/./tailscale-store.sock");
        fs::write(
            &cfg_path,
            format!(
                "[store]\nbackend = \"sqlite\"\n\
                 [store.http.auth.tailscale]\nidentity_auth = true\nserve_socket = {:?}\n",
                colliding.display().to_string(),
            ),
        )
        .unwrap();
        let err = build_state_command(
            Path::new("/bin/imp"),
            &layout,
            BinaryCliCompat::CURRENT,
            Some(boot.ts_bridge_token.as_str()),
        )
        .unwrap_err();
        assert!(err.contains("collide"), "{err}");

        // Unsupported backend fails closed instead of silently selecting SQLite.
        fs::write(&cfg_path, "[store]\nbackend = \"memory\"\n").unwrap();
        let err = build_state_command(Path::new("/bin/imp"), &layout, BinaryCliCompat::CURRENT, None)
            .unwrap_err();
        assert!(err.contains("unsupported [store].backend"), "{err}");

        // Explicit sqlite retains --state <store.db> and --backend sqlite.
        fs::write(&cfg_path, "[store]\nbackend = \"sqlite\"\n").unwrap();
        let (sq_cmd, sq_backend) =
            build_state_command(Path::new("/bin/imp"), &layout, BinaryCliCompat::CURRENT, None)
                .unwrap();
        assert_eq!(sq_backend, SupervisedStoreBackend::Sqlite);
        let sq_args: Vec<String> =
            sq_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(sq_args.windows(2).any(|w| w == ["--backend", "sqlite"]), "{sq_args:?}");
        assert!(sq_args.iter().any(|a| a.ends_with("store.db")), "{sq_args:?}");
    }

    #[test]
    fn bootstrap_preserves_postgres_state_dir_traverse_mode_and_tightens_others() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("cfg");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.toml");
        let mode_of = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
        let make_layout = |state_dir: &Path| {
            SuperviseLayout::from_dirs(
                cfg_dir.clone(),
                Some(cfg_path.clone()),
                state_dir.to_path_buf(),
                state_dir.join("store.db"),
                "127.0.0.1".into(),
                7700,
            )
        };

        fs::write(&cfg_path, "[store]\nbackend = \"postgres\"\n").unwrap();

        // Newly created Postgres state_dir is still forced to 0700.
        let fresh_state = tmp.path().join("pg-fresh");
        let fresh_layout = make_layout(&fresh_state);
        super::super::bootstrap_layout_dirs_and_secrets(&fresh_layout).unwrap();
        assert_eq!(mode_of(&fresh_state), 0o700);

        // Existing 0751 / 0711 are preserved for local postgres traversal; subdirs stay 0700.
        let state_dir = tmp.path().join("pg-state");
        fs::create_dir_all(&state_dir).unwrap();
        let layout = make_layout(&state_dir);
        for keep in [0o751, 0o711] {
            fs::set_permissions(&state_dir, fs::Permissions::from_mode(keep)).unwrap();
            super::super::bootstrap_layout_dirs_and_secrets(&layout).unwrap();
            assert_eq!(mode_of(&state_dir), keep, "expected {keep:#o} preserved");
            for sub in [
                &layout.config_dir,
                &layout.slots_dir,
                &layout.run_dir,
                &layout.backups_dir,
                &layout.logs_dir,
            ] {
                assert_eq!(mode_of(sub), 0o700, "subdir {} must stay 0700", sub.display());
            }
        }

        // Looser modes (0755, 0777) are tightened to 0700 even for Postgres.
        for loose in [0o755, 0o777] {
            fs::set_permissions(&state_dir, fs::Permissions::from_mode(loose)).unwrap();
            super::super::bootstrap_layout_dirs_and_secrets(&layout).unwrap();
            assert_eq!(mode_of(&state_dir), 0o700, "expected {loose:#o} tightened");
        }

        // SQLite still tightens an existing 0751 state_dir to 0700.
        fs::write(&cfg_path, "[store]\nbackend = \"sqlite\"\n").unwrap();
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o751)).unwrap();
        super::super::bootstrap_layout_dirs_and_secrets(&layout).unwrap();
        assert_eq!(mode_of(&state_dir), 0o700);
    }
}
