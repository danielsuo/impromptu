//! Triad child process lifecycle (`state`, `ui`, `agent`), readiness banner parsing,
//! and graceful reverse-order shutdown shared by [`super::SuperviseRunner`] and
//! [`super::updater`].

use super::{
    ensure_private_dir_strict, ManagedProcSnapshot, SuperviseLayout, AGENT_READY_TIMEOUT,
    CHILD_GRACE_STOP_TIMEOUT, ENV_SUPERVISOR_AGENT_TOKEN, ENV_SUPERVISOR_DEVICE_AUTH_DIR,
    ENV_SUPERVISOR_LOOPBACK_PROXY, ENV_SUPERVISOR_OWNER_TOKEN, ENV_UPGRADE_SUPERVISOR_SOCK,
    MAX_RESTARTS_IN_WINDOW, RESTART_WINDOW, STATE_READYZ_TIMEOUT, UI_READYZ_TIMEOUT,
};
use crate::runtime::{write_file_atomic_mode, ChildProcessGroup};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::tool::ChildStdio;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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

fn spawn_and_await_json_banner(
    name: &'static str,
    role: &'static str,
    cmd: Command,
    log_path: &Path,
    expected_event: &str,
    timeout: Duration,
    restarts: u64,
) -> Result<(ManagedChild, Value), String> {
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
    cmd.args([
        "--store",
        &layout.store_path.to_string_lossy(),
        "store",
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
    cmd.args([
        "--output-format",
        "jsonl",
        "ui",
        "--listen",
        &listen,
        "--store",
        &store_kv,
        "--default-store",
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
) -> Result<ManagedChild, String> {
    write_agent_stores_config(&layout.agent_stores_config_path, store_url)?;
    let mut cmd = Command::new(imp_bin);
    if let Some(ref cfg) = layout.config_path {
        cmd.arg("--config").arg(cfg);
    }
    cmd.args([
        "--output-format",
        "jsonl",
        "agent",
        "--stores-config",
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
    let (mut child, _banner) = spawn_and_await_json_banner(
        "agent",
        "lead",
        cmd,
        &log_path,
        "ready",
        AGENT_READY_TIMEOUT,
        restarts,
    )?;
    child.ready = true;
    Ok(child)
}

pub(super) struct TriadChildren {
    pub state: Option<ManagedChild>,
    pub ui: Option<ManagedChild>,
    pub agent: Option<ManagedChild>,
}

impl TriadChildren {
    pub fn new() -> Self {
        Self { state: None, ui: None, agent: None }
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
