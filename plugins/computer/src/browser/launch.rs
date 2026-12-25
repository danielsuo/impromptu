//! Managed Chromium binary discovery, PGID-isolated launch via
//! `impromptu_core::child::ChildProcessGroup` (`process-wrap`), secret-scrubbed
//! environment, `DevToolsActivePort` / stderr WebSocket discovery, and clean
//! SIGTERM -> SIGKILL process-group teardown with ephemeral profile removal.

use crate::config::{create_dir_0700, set_mode_0700};
use impromptu_core::child::{scrub_std_child_env, ChildProcessGroup, ChildStdio};
use impromptu_core::redact::redact_secrets;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);
const TERM_GRACE: Duration = Duration::from_millis(1_500);
const KILL_WAIT: Duration = Duration::from_millis(2_000);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_STDERR_TAIL_LINES: usize = 20;

/// Options for spawning a managed Chromium child process.
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub browser_bin: Option<String>,
    pub headless: bool,
    pub no_sandbox: bool,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub device_scale_factor: f64,
    /// `None` creates an isolated ephemeral `0700` `TempDir` deleted on close.
    pub persistent_profile_dir: Option<PathBuf>,
}

/// Owned managed Chromium process group and optional ephemeral profile dir.
///
/// Field drop order matters: `child` is dropped (killing its PGID) before
/// `temp_profile` removes the temporary directory.
pub struct ManagedChromium {
    pid: u32,
    ws_url: String,
    profile_dir: PathBuf,
    download_dir: PathBuf,
    stderr_task: Option<JoinHandle<Vec<String>>>,
    child: Option<ChildProcessGroup>,
    temp_profile: Option<TempDir>,
}

impl ManagedChromium {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    pub fn download_dir(&self) -> &Path {
        &self.download_dir
    }

    pub fn is_ephemeral(&self) -> bool {
        self.temp_profile.is_some()
    }

    /// Spawns Chromium in its own process group (`process-wrap`) with scrubbed
    /// environment and waits for its loopback CDP `ws://127.0.0.1:<port>/...` URL.
    pub async fn launch(opts: LaunchOptions, cancel: &CancellationToken) -> Result<Self, String> {
        let bin = find_chromium_bin(opts.browser_bin.as_deref()).ok_or_else(|| {
            "no Chromium/Chrome binary found (install chromium/google-chrome or set \
             plugins.computer.browser_bin)"
                .to_string()
        })?;

        let (temp_profile, profile_dir) = match opts.persistent_profile_dir.as_ref() {
            Some(dir) => {
                set_mode_0700(dir)?;
                (None, dir.clone())
            }
            None => {
                let td = tempfile::Builder::new()
                    .prefix("imp-computer-profile-")
                    .tempdir()
                    .map_err(|e| format!("create ephemeral browser profile dir: {e}"))?;
                set_mode_0700(td.path())?;
                let p = td.path().to_path_buf();
                (Some(td), p)
            }
        };

        let download_dir = profile_dir.join("downloads");
        create_dir_0700(&download_dir)?;
        let active_port_file = profile_dir.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&active_port_file);

        let mut cmd = build_chromium_command(&bin, &profile_dir, &opts);
        scrub_std_child_env(&mut cmd, &[]);
        // Isolate headless Chromium from host proxy overrides and ambient
        // desktop displays so it never steals focus or bypasses policy.
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env_remove(key);
        }
        if opts.headless {
            cmd.env_remove("DISPLAY");
            cmd.env_remove("WAYLAND_DISPLAY");
        }

        let mut child = ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
            Some(ChildStdio::Piped),
        )
        .map_err(|e| format!("spawn Chromium '{}': {e}", bin.display()))?;
        let pid = child.id();

        let (_, _, stderr_opt) = child
            .take_tokio_pipes()
            .map_err(|e| format!("attach Chromium stderr pipe: {e}"))?;
        let (ws_tx, mut ws_rx) = oneshot::channel::<String>();
        let stderr_task = tokio::spawn(drain_stderr(stderr_opt, ws_tx));

        let mut managed = Self {
            pid,
            ws_url: String::new(),
            profile_dir,
            download_dir,
            stderr_task: Some(stderr_task),
            child: Some(child),
            temp_profile,
        };

        let deadline = Instant::now() + LAUNCH_TIMEOUT;
        let discovered = loop {
            if cancel.is_cancelled() {
                break Err("Chromium launch cancelled".to_string());
            }
            if let Ok(url) = ws_rx.try_recv() {
                break Ok(url);
            }
            if let Some(url) = read_devtools_active_port(&active_port_file) {
                break Ok(url);
            }
            if let Some(ch) = managed.child.as_mut() {
                match ch.try_wait() {
                    Ok(Some(status)) => {
                        break Err(format!(
                            "Chromium exited prematurely during launch (status: {status})"
                        ));
                    }
                    Ok(None) => {}
                    Err(e) => break Err(format!("poll Chromium child: {e}")),
                }
            }
            if Instant::now() >= deadline {
                break Err(format!(
                    "timed out after {} s waiting for Chromium DevTools endpoint",
                    LAUNCH_TIMEOUT.as_secs()
                ));
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break Err("Chromium launch cancelled".to_string()),
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        };

        match discovered {
            Ok(ws_url) => {
                managed.ws_url = ws_url;
                Ok(managed)
            }
            Err(reason) => {
                let tail = managed.shutdown_with_tail().await;
                if tail.is_empty() {
                    Err(reason)
                } else {
                    Err(format!("{reason}; stderr: {}", tail.join(" | ")))
                }
            }
        }
    }

    /// Waits up to `timeout` for Chromium to exit cleanly after CDP
    /// `Browser.close` (giving persistent profiles time to flush LevelDB and
    /// cookies) before `shutdown` sends PGID `SIGTERM`/`SIGKILL`.
    pub async fn wait_for_exit(&mut self, timeout: Duration) -> bool {
        let Some(child) = self.child.as_mut() else {
            return true;
        };
        let deadline = Instant::now() + timeout;
        let mut leader_exited_at: Option<Instant> = None;
        while Instant::now() < deadline {
            if !child.is_group_alive() {
                return true;
            }
            if child.try_wait().ok().flatten().is_some() {
                let first = *leader_exited_at.get_or_insert_with(Instant::now);
                if first.elapsed() >= Duration::from_millis(500) {
                    break;
                }
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        false
    }

    /// Gracefully terminates (`SIGTERM`), escalates to `SIGKILL` for the entire
    /// PGID if any descendant survives, reaps the leader, and removes any
    /// ephemeral temp profile directory.
    pub async fn shutdown(&mut self) {
        let _ = self.shutdown_with_tail().await;
    }

    async fn shutdown_with_tail(&mut self) -> Vec<String> {
        if let Some(mut child) = self.child.take() {
            let already_exited = child.try_wait().ok().flatten().is_some();
            if !already_exited {
                child.signal_term();
                let deadline = Instant::now() + TERM_GRACE;
                while Instant::now() < deadline {
                    if !child.is_group_alive() {
                        break;
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
            }
            if child.is_group_alive() {
                child.kill_group();
                let deadline = Instant::now() + KILL_WAIT;
                while Instant::now() < deadline {
                    if !child.is_group_alive() {
                        break;
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
            } else {
                child.disarm();
            }
            let _ = child.try_wait();
        }

        let tail = if let Some(task) = self.stderr_task.take() {
            tokio::time::timeout(Duration::from_millis(300), task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        if let Some(td) = self.temp_profile.take() {
            let path = td.path().to_path_buf();
            if td.close().is_err() {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
        tail
    }
}

/// Discovers a Chromium/Chrome executable from an explicit override, `PATH`,
/// or standard Linux/macOS install locations.
pub fn find_chromium_bin(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.components().count() > 1 || p.is_absolute() {
            return p.is_file().then_some(p);
        }
        return find_on_path(&[raw]);
    }
    const NAMES: &[&str] = &[
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
    ];
    if let Some(found) = find_on_path(NAMES) {
        return Some(found);
    }
    const FIXED: &[&str] = &[
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ];
    FIXED
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn build_chromium_command(bin: &Path, profile_dir: &Path, opts: &LaunchOptions) -> Command {
    let mut cmd = Command::new(bin);
    if opts.headless {
        cmd.arg("--headless=new");
    }
    if opts.no_sandbox {
        cmd.arg("--no-sandbox");
        cmd.arg("--disable-setuid-sandbox");
    }
    cmd.args([
        "--remote-debugging-address=127.0.0.1",
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-proxy-server",
        "--disable-background-networking",
        "--disable-background-timer-throttling",
        "--disable-backgrounding-occluded-windows",
        "--disable-breakpad",
        "--disable-client-side-phishing-detection",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-dev-shm-usage",
        "--disable-extensions",
        "--disable-features=Translate,MediaRouter,OptimizationHints,AutofillServerCommunication,DialMediaRouteProvider,AsyncDns",
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--disable-gpu",
        "--disable-hang-monitor",
        "--disable-ipc-flooding-protection",
        "--disable-prompt-on-repost",
        "--disable-renderer-backgrounding",
        "--disable-sync",
        "--enable-automation",
        "--force-color-profile=srgb",
        "--metrics-recording-only",
        "--mute-audio",
        "--password-store=basic",
        "--use-mock-keychain",
        "--hide-scrollbars",
    ]);
    cmd.arg(format!("--user-data-dir={}", profile_dir.display()));
    cmd.arg(format!(
        "--window-size={},{}",
        opts.viewport_width, opts.viewport_height
    ));
    cmd.arg(format!(
        "--force-device-scale-factor={}",
        opts.device_scale_factor
    ));
    cmd.arg("about:blank");
    cmd
}

fn read_devtools_active_port(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut lines = raw.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    if port == 0 {
        return None;
    }
    let ws_path = lines.next()?.trim();
    if !ws_path.starts_with("/devtools/") {
        return None;
    }
    Some(format!("ws://127.0.0.1:{port}{ws_path}"))
}

async fn drain_stderr(
    stderr: Option<tokio::process::ChildStderr>,
    ws_tx: oneshot::Sender<String>,
) -> Vec<String> {
    let Some(stderr) = stderr else {
        return Vec::new();
    };
    let mut reader = BufReader::new(stderr).lines();
    let mut sender = Some(ws_tx);
    let mut tail = Vec::new();
    while let Ok(Some(line)) = reader.next_line().await {
        if let Some(idx) = line.find("DevTools listening on ws://") {
            let ws = line[idx + "DevTools listening on ".len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if ws.starts_with("ws://127.0.0.1:") {
                if let Some(tx) = sender.take() {
                    let _ = tx.send(ws.to_string());
                }
            }
        }
        let clean = redact_secrets(&line);
        if tail.len() >= MAX_STDERR_TAIL_LINES {
            tail.remove(0);
        }
        tail.push(clean);
    }
    tail
}
