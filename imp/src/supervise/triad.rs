//! Triad child process lifecycle (`state`, `ui`, `agent`), readiness banner parsing,
//! and graceful reverse-order shutdown shared by [`super::SuperviseRunner`] and
//! [`super::updater`].

use super::{
    ensure_private_dir_strict, lock_or_recover, LeadAgentSnapshot, LeadAgentState,
    ManagedProcSnapshot, SuperviseLayout, SupervisorStatusState, AGENT_READY_TIMEOUT,
    CHILD_GRACE_STOP_TIMEOUT, ENV_SUPERVISOR_AGENT_TOKEN, ENV_SUPERVISOR_DEVICE_AUTH_DIR,
    ENV_SUPERVISOR_LOOPBACK_PROXY, ENV_SUPERVISOR_OWNER_TOKEN, ENV_UPGRADE_SUPERVISOR_SOCK,
    MAX_RESTARTS_IN_WINDOW, RESTART_WINDOW, STATE_READYZ_TIMEOUT, UI_READYZ_TIMEOUT,
};
use crate::runtime::config_provider::default_config_path;
use crate::runtime::plugin_fs::discover_config_root_and_builtin_plugins_tolerant;
use crate::runtime::{scrub_std_child_env, write_file_atomic_mode, ChildProcessGroup};
use crate::widgets::ENV_SUPERVISOR_MANAGED_UI;
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::plugin::PluginSpec;
use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::ChildStdio;
use impromptu_services::plugin_setup::{
    append_builtin_setup_entries, evaluate_plugin_setup, load_merged_config_root, HostSetupProbe,
    SetupProbe,
};
use impromptu_services::secrets::{SecretStore, VAULT_FILENAME};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Notify;

const CONTRACT_MODEL_PROVIDER: &str = "model_provider";
const CONTRACT_AGENT_RUNTIME: &str = "agent_runtime";
const LEAD_UNREADY_REPROBE_INTERVAL: Duration = Duration::from_secs(15);
const LEAD_RESTART_BACKOFF: Duration = Duration::from_millis(250);
const MAX_CONFIG_HASH_BYTES: u64 = 256 * 1024;
const MAX_LEAD_REASON_CHARS: usize = 400;

/// Returns `false` only when `imp_bin` is a pre-rename 1-release LKG binary (e.g. `v0.0.2569`)
/// whose `serve state --help` still advertises `--store` without `--state`, so a live supervisor
/// rolling back to `slots/lkg/bin/imp` can still pass the older flag names.
pub(super) fn binary_supports_state_flag(imp_bin: &Path) -> bool {
    #[cfg(unix)]
    if let (Ok(cur), Ok(target_meta)) = (std::env::current_exe(), fs::metadata(imp_bin)) {
        if let Ok(cur_meta) = fs::metadata(cur) {
            use std::os::unix::fs::MetadataExt;
            if cur_meta.dev() == target_meta.dev() && cur_meta.ino() == target_meta.ino() {
                return true;
            }
        }
    }
    let mut cmd = Command::new(imp_bin);
    scrub_std_child_env(&mut cmd, &[]);
    cmd.args(["serve", "state", "--help"])
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok(mut group) = ChildProcessGroup::spawn(cmd, true) else {
        return true;
    };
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
    !(ok && help.contains("--store") && !help.contains("--state"))
}

pub(super) struct ManagedChild {
    pub name: &'static str,
    pub role: &'static str,
    pub group: ChildProcessGroup,
    pub restarts: u64,
    pub ready: bool,
    pub url: Option<String>,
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
            let log_tail = fs::read_to_string(log_path).unwrap_or_default();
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
        stdout_task: Some(stdout_task),
        stderr_task,
    };
    Ok((child, banner))
}

pub(super) fn spawn_state_process(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    restarts: u64,
) -> Result<(ManagedChild, String), String> {
    let auth_mode = crate::store_server::resolve_supervised_auth_mode(
        layout.config_path.as_deref(),
        &layout.config_dir,
    )?;
    let mut cmd = Command::new(imp_bin);
    if let Some(ref cfg) = layout.config_path {
        cmd.arg("--config").arg(cfg);
    }
    let state_flag = if binary_supports_state_flag(imp_bin) { "--state" } else { "--store" };
    cmd.args([
        "serve",
        "state",
        state_flag,
        &layout.store_path.to_string_lossy(),
        "--http",
        "127.0.0.1:0",
        "--backend",
        "sqlite",
        "--auth-config",
        &layout.store_auth_config_path.to_string_lossy(),
        "--output-format",
        "jsonl",
    ])
    .env_remove(ENV_SUPERVISOR_OWNER_TOKEN)
    .env_remove(ENV_SUPERVISOR_LOOPBACK_PROXY);
    if let Some(ref dir) = auth_mode.device_auth_dir {
        cmd.env(ENV_SUPERVISOR_DEVICE_AUTH_DIR, dir);
    } else {
        cmd.env_remove(ENV_SUPERVISOR_DEVICE_AUTH_DIR);
    }

    let log_path = layout.logs_dir.join("state.log");
    let (child, banner) = spawn_and_await_json_banner(
        "state",
        "store",
        cmd,
        &log_path,
        "listening",
        STATE_READYZ_TIMEOUT,
        restarts,
    )?;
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
    restarts: u64,
) -> Result<(ManagedChild, String), String> {
    let auth_mode = crate::store_server::resolve_supervised_auth_mode(
        layout.config_path.as_deref(),
        &layout.config_dir,
    )?;
    let listen = format!("{}:{}", layout.ui_bind, layout.ui_port);
    let store_kv = format!("primary={store_url}");
    let mut cmd = Command::new(imp_bin);
    if let Some(ref cfg) = layout.config_path {
        cmd.arg("--config").arg(cfg);
    }
    let default_state_flag =
        if binary_supports_state_flag(imp_bin) { "--default-state" } else { "--default-store" };
    cmd.args([
        "--output-format",
        "jsonl",
        "serve",
        "ui",
        "--listen",
        &listen,
        "--endpoint",
        &store_kv,
        default_state_flag,
        "primary",
        "--same-origin-proxy",
    ])
    .env(ENV_SUPERVISOR_LOOPBACK_PROXY, "1")
    .env_remove(ENV_SUPERVISOR_DEVICE_AUTH_DIR);
    if let Some(tok) =
        owner_token.filter(|_| auth_mode.allow_auto_bearer && is_loopback_host(&layout.ui_bind))
    {
        cmd.env(ENV_SUPERVISOR_OWNER_TOKEN, tok);
    } else {
        cmd.env_remove(ENV_SUPERVISOR_OWNER_TOKEN);
    }

    let log_path = layout.logs_dir.join("ui.log");
    let (child, banner) = spawn_and_await_json_banner(
        "ui",
        "ui",
        cmd,
        &log_path,
        "listening",
        UI_READYZ_TIMEOUT,
        restarts,
    )?;
    let url = banner["url"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("imp ui listening banner missing url: {banner}"))?;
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
    let states_cfg_flag =
        if binary_supports_state_flag(imp_bin) { "--states-config" } else { "--stores-config" };
    cmd.args([
        "--output-format",
        "jsonl",
        "serve",
        "agent",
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
    .env_remove(ENV_SUPERVISOR_DEVICE_AUTH_DIR);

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LeadLaunchTarget {
    pub provider: String,
    pub model: Option<String>,
    pub pass_model_flag: bool,
    pub config_path: Option<PathBuf>,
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

fn read_file_stamp(path: &Path, hash_contents: bool) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    let content_hash = if hash_contents && meta.len() <= MAX_CONFIG_HASH_BYTES {
        fs::read(path).ok().map(|bytes| {
            let mut h = DefaultHasher::new();
            bytes.hash(&mut h);
            h.finish()
        })
    } else {
        None
    };
    Some(FileStamp { len: meta.len(), modified: meta.modified().ok(), ino, content_hash })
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

fn compute_lead_watch_fingerprint(layout: &SuperviseLayout) -> Vec<(PathBuf, Option<FileStamp>)> {
    let (primary_cfg, secondary_cfg) = lead_config_candidates(layout);
    let mut out = Vec::with_capacity(4);
    out.push((primary_cfg.clone(), read_file_stamp(&primary_cfg, true)));
    if let Some(sec) = secondary_cfg {
        out.push((sec.clone(), read_file_stamp(&sec, true)));
    }
    let default_vault = SecretStore::default_host().vault_path();
    out.push((default_vault.clone(), read_file_stamp(&default_vault, false)));
    let layout_vault = layout.state_dir.join(VAULT_FILENAME);
    if layout_vault != default_vault {
        out.push((layout_vault.clone(), read_file_stamp(&layout_vault, false)));
    }
    out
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

fn sanitize_lead_reason(raw: &str) -> String {
    let redacted = redact_secrets(raw);
    let collapsed: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_LEAD_REASON_CHARS {
        return collapsed;
    }
    let mut clipped: String = collapsed.chars().take(MAX_LEAD_REASON_CHARS).collect();
    clipped.push_str("...");
    clipped
}

fn evaluate_lead_readiness_with(
    cfg_p: Option<&Path>,
    user_cfg_p: Option<&Path>,
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
) -> LeadReadiness {
    crate::register_oss_builtins();
    let merged_root = match load_merged_config_root(cfg_p, user_cfg_p) {
        Ok(root) => root,
        Err(e) => return LeadReadiness::ConfigError(format!("invalid config: {e}")),
    };

    let mut by_name: BTreeMap<String, (PluginSpec, bool)> = BTreeMap::new();
    if cfg_p.is_some() {
        let report = discover_config_root_and_builtin_plugins_tolerant(cfg_p, &[], &[]);
        for (spec, enabled, _) in report.plugins {
            by_name.entry(spec.name.clone()).or_insert((spec, enabled));
        }
    }
    let mut entries: Vec<(PluginSpec, bool)> = by_name.into_values().collect();
    append_builtin_setup_entries(&mut entries, &[], cfg_p, user_cfg_p, &BTreeSet::new());
    let by_name: BTreeMap<String, (PluginSpec, bool)> =
        entries.into_iter().map(|(spec, enabled)| (spec.name.clone(), (spec, enabled))).collect();

    let launch_cfg = cfg_p.or(user_cfg_p).map(Path::to_path_buf);

    if let Some(model) = merged_root.as_ref().and_then(configured_explicit_model) {
        let scheme = model_scheme(&model);
        if let Some((spec, enabled)) = by_name
            .get(scheme)
            .filter(|(s, _)| s.contracts.contains_key(CONTRACT_MODEL_PROVIDER))
        {
            if !*enabled {
                return LeadReadiness::Waiting {
                    reason: format!(
                        "model '{model}' requires provider '{scheme}' (enable it in Settings -> Model Providers)"
                    ),
                    has_enabled_unready: false,
                };
            }
            let report = evaluate_plugin_setup(spec, true, secret_store, probe);
            if !report.state.is_ready() {
                return LeadReadiness::Waiting {
                    reason: format!("{scheme} ({}): {}", report.state.as_str(), report.summary),
                    has_enabled_unready: true,
                };
            }
        }
        return LeadReadiness::Ready(LeadLaunchTarget {
            provider: scheme.to_string(),
            model: Some(model),
            pass_model_flag: true,
            config_path: launch_cfg,
        });
    }

    let mut unready_model_provider: Option<String> = None;
    for (spec, enabled) in by_name.values() {
        if !*enabled || !spec.contracts.contains_key(CONTRACT_MODEL_PROVIDER) {
            continue;
        }
        let report = evaluate_plugin_setup(spec, true, secret_store, probe);
        if report.state.is_ready() {
            let model = merged_root
                .as_ref()
                .and_then(|root| configured_provider_model(root, &spec.name));
            return LeadReadiness::Ready(LeadLaunchTarget {
                provider: spec.name.clone(),
                model,
                pass_model_flag: false,
                config_path: launch_cfg,
            });
        }
        if unready_model_provider.is_none() {
            unready_model_provider = Some(format!(
                "{} ({}): {}",
                spec.name,
                report.state.as_str(),
                report.summary
            ));
        }
    }
    if let Some(reason) = unready_model_provider {
        return LeadReadiness::Waiting { reason, has_enabled_unready: true };
    }

    let mut ready_peer_runtime: Option<String> = None;
    let mut unready_peer_runtime: Option<String> = None;
    for (spec, enabled) in by_name.values() {
        if !*enabled
            || spec.contracts.contains_key(CONTRACT_MODEL_PROVIDER)
            || !spec.contracts.contains_key(CONTRACT_AGENT_RUNTIME)
        {
            continue;
        }
        let report = evaluate_plugin_setup(spec, true, secret_store, probe);
        if report.state.is_ready() {
            if ready_peer_runtime.is_none() {
                ready_peer_runtime = Some(spec.name.clone());
            }
        } else if unready_peer_runtime.is_none() {
            unready_peer_runtime = Some(format!(
                "{} ({}): {}",
                spec.name,
                report.state.as_str(),
                report.summary
            ));
        }
    }
    if let Some(peer) = ready_peer_runtime {
        return LeadReadiness::Waiting {
            reason: format!(
                "peer agent runtime '{peer}' is ready, but native lead requires a model_provider (e.g. gemini) or [models].default"
            ),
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

fn spawn_lead_process(
    imp_bin: &Path,
    layout: &SuperviseLayout,
    target: &LeadLaunchTarget,
    restarts: u64,
) -> Result<ManagedChild, String> {
    let mut cmd = Command::new(imp_bin);
    cmd.arg("run");
    if let Some(ref cfg) = target.config_path {
        if cfg.is_file() {
            cmd.arg("--config").arg(cfg);
        }
    }
    let state_flag = if binary_supports_state_flag(imp_bin) { "--state" } else { "--store" };
    cmd.arg(state_flag)
        .arg(&layout.store_path)
        .args(["--principal", "lead", "--role", "lead"]);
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
        .env_remove(impromptu_store::STORE_AUTH_TOKEN_ENV)
        .env_remove(impromptu_store::STORE_ENV_TOKEN);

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
        }
    }

    fn publish(&mut self, status_state: &Arc<Mutex<SupervisorStatusState>>, snap: LeadAgentSnapshot) {
        self.snapshot = snap.clone();
        lock_or_recover(status_state).lead = snap;
    }

    pub fn mark_stopped(&mut self, status_state: &Arc<Mutex<SupervisorStatusState>>) {
        self.active_target = None;
        self.pending_restart = None;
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
        let new_fp = compute_lead_watch_fingerprint(layout);
        let config_changed = self.last_fingerprint.as_ref() != Some(&new_fp);

        if let Some((prev, st)) = check_child_exited(&mut triad.lead) {
            stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
            self.active_target = None;
            let next_restarts = prev + 1;
            if !config_changed && !force && !record_restart_within_window(&mut self.restart_times) {
                self.degraded_until_change = true;
                self.pending_restart = None;
                self.publish(
                    status_state,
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
                );
                return;
            }
            eprintln!("[imp up] lead agent exited unexpectedly ({st}); scheduling restart");
            self.pending_restart = Some((next_restarts, Instant::now() + LEAD_RESTART_BACKOFF));
            self.publish(
                status_state,
                LeadAgentSnapshot {
                    state: LeadAgentState::Degraded,
                    pid: None,
                    provider: self.snapshot.provider.clone(),
                    model: self.snapshot.model.clone(),
                    reason: Some(format!("lead agent exited ({st}); restarting")),
                    restarts: next_restarts,
                },
            );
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

        if lock_or_recover(status_state).shutting_down {
            return;
        }

        match readiness {
            LeadReadiness::ConfigError(err) => {
                self.has_enabled_unready = false;
                self.degraded_until_change = true;
                self.active_target = None;
                stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
                self.publish(
                    status_state,
                    LeadAgentSnapshot {
                        state: LeadAgentState::Degraded,
                        reason: Some(sanitize_lead_reason(&err)),
                        restarts: next_restarts,
                        ..Default::default()
                    },
                );
            }
            LeadReadiness::Waiting { reason, has_enabled_unready } => {
                self.has_enabled_unready = has_enabled_unready;
                self.active_target = None;
                stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
                self.publish(
                    status_state,
                    LeadAgentSnapshot {
                        state: LeadAgentState::WaitingForProvider,
                        reason: Some(sanitize_lead_reason(&reason)),
                        restarts: next_restarts,
                        ..Default::default()
                    },
                );
            }
            LeadReadiness::Ready(target) => {
                self.has_enabled_unready = false;
                if !restart_due && self.active_target.as_ref() == Some(&target) {
                    if let Some(ref mut child) = triad.lead {
                        let snap = child.snapshot();
                        if snap.running {
                            self.publish(
                                status_state,
                                LeadAgentSnapshot {
                                    state: LeadAgentState::Ready,
                                    pid: snap.pid,
                                    provider: Some(target.provider),
                                    model: target.model,
                                    reason: None,
                                    restarts: snap.restarts,
                                },
                            );
                            return;
                        }
                    }
                }
                stop_lead_and_mark_offline(&mut triad.lead, &layout.store_path).await;
                let bin_clone = imp_bin.to_path_buf();
                let layout_clone = layout.clone();
                let target_clone = target.clone();
                let spawned = match tokio::task::spawn_blocking(move || {
                    spawn_lead_process(&bin_clone, &layout_clone, &target_clone, next_restarts)
                })
                .await
                {
                    Ok(res) => res,
                    Err(e) => Err(format!("lead spawn task failed: {e}")),
                };
                match spawned {
                    Ok(mut child) => {
                        if lock_or_recover(status_state).shutting_down {
                            let pid = child.group.id();
                            child.stop_reverse_graceful();
                            mark_lead_offline_if_pid(&layout.store_path, pid).await;
                            return;
                        }
                        let pid = child.group.id();
                        triad.lead = Some(child);
                        self.active_target = Some(target.clone());
                        self.publish(
                            status_state,
                            LeadAgentSnapshot {
                                state: LeadAgentState::Ready,
                                pid: Some(pid),
                                provider: Some(target.provider),
                                model: target.model,
                                reason: None,
                                restarts: next_restarts,
                            },
                        );
                    }
                    Err(err) => {
                        let reason = sanitize_lead_reason(&err);
                        eprintln!("[imp up] lead agent failed to start (triad stays healthy): {reason}");
                        self.active_target = None;
                        self.degraded_until_change = true;
                        self.publish(
                            status_state,
                            LeadAgentSnapshot {
                                state: LeadAgentState::Degraded,
                                pid: None,
                                provider: Some(target.provider),
                                model: target.model,
                                reason: Some(reason),
                                restarts: next_restarts,
                            },
                        );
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
        binary_supports_state_flag, evaluate_lead_readiness_with, is_plugin_setup_event_line,
        HostSetupProbe, LeadReadiness, SecretStore,
    };
    use std::os::unix::fs::PermissionsExt;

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
        let failing = write_script(tmp.path(), "imp-fail", "#!/bin/sh\nexit 1\n");
        assert!(!binary_supports_state_flag(&legacy));
        assert!(binary_supports_state_flag(&current));
        assert!(binary_supports_state_flag(&failing));
        if let Ok(exe) = std::env::current_exe() {
            assert!(binary_supports_state_flag(&exe));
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
}
