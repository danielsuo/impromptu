//! Managed Chromium binary discovery, PGID-isolated launch via
//! crate-local `ChildProcessGroup` (`process-wrap`), secret-scrubbed
//! environment, `DevToolsActivePort` / stderr WebSocket discovery, and clean
//! SIGTERM -> SIGKILL process-group teardown with ephemeral profile removal.

use crate::config::{create_dir_0700, set_mode_0700};
use crate::framing::truncate_utf8;
use crate::local_io::{scrub_std_child_env, ChildProcessGroup};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::ChildStdio;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_STDERR_TAIL_LINES: usize = 40;
const MAX_STDERR_LINE_BYTES: usize = 1024;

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
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Option<JoinHandle<()>>,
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

        let cmd = build_chromium_command(&bin, &profile_dir, &opts);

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
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_task = tokio::spawn(drain_stderr(stderr_opt, ws_tx, Arc::clone(&stderr_tail)));

        let mut managed = Self {
            pid,
            ws_url: String::new(),
            profile_dir,
            download_dir,
            stderr_tail,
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
                            "Chromium exited prematurely during launch (bin: '{}', status: {status})",
                            bin.display()
                        ));
                    }
                    Ok(None) => {}
                    Err(e) => break Err(format!("poll Chromium child: {e}")),
                }
            }
            if Instant::now() >= deadline {
                break Err(format!(
                    "timed out after {} s waiting for Chromium DevTools endpoint (bin: '{}')",
                    LAUNCH_TIMEOUT.as_secs(),
                    bin.display()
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
        if let Some(child) = self.child.take() {
            crate::desktop::isolation::shutdown_child_group(child).await;
        }

        if let Some(mut task) = self.stderr_task.take() {
            if tokio::time::timeout(Duration::from_millis(300), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
        let tail: Vec<String> = lock_or_recover(&self.stderr_tail).iter().cloned().collect();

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
    const NAMES: &[&str] = &[
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
    ];
    const FIXED: &[&str] = &[
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ];
    crate::desktop::isolation::find_executable(explicit, NAMES, FIXED)
}

fn build_chromium_command(bin: &Path, profile_dir: &Path, opts: &LaunchOptions) -> Command {
    let mut cmd = Command::new(bin);
    if opts.headless {
        cmd.arg("--headless=new");
        cmd.arg("--disable-dbus");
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
    scrub_std_child_env(&mut cmd);
    // Isolate Chromium from host proxy overrides so it never bypasses policy.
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
        // Isolate headless Chromium from ambient displays, AT-SPI, and host
        // D-Bus sockets: Chromium blocks silently before creating
        // DevToolsActivePort on a stalled session or system bus even with
        // --disable-dbus, whereas `disabled:` fails fast.
        cmd.env_remove("DISPLAY");
        cmd.env_remove("WAYLAND_DISPLAY");
        cmd.env_remove("AT_SPI_BUS_ADDRESS");
        cmd.env("DBUS_SESSION_BUS_ADDRESS", "disabled:");
        cmd.env("DBUS_SYSTEM_BUS_ADDRESS", "disabled:");
        cmd.env("XDG_RUNTIME_DIR", profile_dir);
    }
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
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    let Some(stderr) = stderr else {
        return;
    };
    drain_stderr_reader(stderr, ws_tx, tail).await;
}

async fn drain_stderr_reader<R: AsyncRead + Unpin>(
    stderr: R,
    ws_tx: oneshot::Sender<String>,
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    let mut reader = BufReader::new(stderr);
    let mut sender = Some(ws_tx);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let raw = String::from_utf8_lossy(&buf);
        let line = raw.trim_end_matches(['\r', '\n']);
        let clean = truncate_utf8(&redact_secrets(line), MAX_STDERR_LINE_BYTES);
        {
            let mut guard = lock_or_recover(&tail);
            if guard.len() >= MAX_STDERR_TAIL_LINES {
                guard.pop_front();
            }
            guard.push_back(clean);
        }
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use tokio::io::AsyncWriteExt;

    fn sample_opts(headless: bool) -> LaunchOptions {
        LaunchOptions {
            browser_bin: None,
            headless,
            no_sandbox: true,
            viewport_width: 800,
            viewport_height: 600,
            device_scale_factor: 1.0,
            persistent_profile_dir: None,
        }
    }

    fn cmd_env_map(cmd: &Command) -> BTreeMap<OsString, Option<OsString>> {
        cmd.get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsString::from)))
            .collect()
    }

    #[test]
    fn build_chromium_command_isolates_headless_dbus_and_preserves_headed_session() {
        let profile = Path::new("/tmp/imp-profile-test");
        let headless = build_chromium_command(Path::new("/usr/bin/chromium"), profile, &sample_opts(true));
        let h_args: Vec<_> = headless.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        for flag in [
            "--headless=new",
            "--disable-dbus",
            "--no-proxy-server",
            "--disable-extensions",
            "--disable-sync",
            "--password-store=basic",
        ] {
            assert!(h_args.iter().any(|a| a == flag), "missing headless flag {flag}: {h_args:?}");
        }
        let h_env = cmd_env_map(&headless);
        for removed in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "AT_SPI_BUS_ADDRESS",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            assert_eq!(h_env.get(&OsString::from(removed)), Some(&None), "{removed} must be unset");
        }
        assert_eq!(
            h_env.get(&OsString::from("DBUS_SESSION_BUS_ADDRESS")),
            Some(&Some(OsString::from("disabled:")))
        );
        assert_eq!(
            h_env.get(&OsString::from("DBUS_SYSTEM_BUS_ADDRESS")),
            Some(&Some(OsString::from("disabled:")))
        );
        assert_eq!(
            h_env.get(&OsString::from("XDG_RUNTIME_DIR")),
            Some(&Some(profile.as_os_str().to_os_string()))
        );

        let headed = build_chromium_command(Path::new("/usr/bin/chromium"), profile, &sample_opts(false));
        let args: Vec<_> = headed.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(!args.iter().any(|a| a == "--headless=new"));
        assert!(!args.iter().any(|a| a == "--disable-dbus"));
        let env = cmd_env_map(&headed);
        for preserved in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "AT_SPI_BUS_ADDRESS",
            "DBUS_SESSION_BUS_ADDRESS",
            "DBUS_SYSTEM_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
        ] {
            assert!(!env.contains_key(&OsString::from(preserved)), "{preserved} must stay inherited");
        }
        assert_eq!(env.get(&OsString::from("HTTP_PROXY")), Some(&None));
    }

    #[tokio::test]
    async fn drain_stderr_reader_survives_invalid_utf8_redacts_caps_and_retains_tail_on_abort() {
        let (mut tx, rx) = tokio::io::duplex(64 * 1024);
        let (ws_tx, ws_rx) = oneshot::channel();
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let task = tokio::spawn(drain_stderr_reader(rx, ws_tx, Arc::clone(&tail)));

        for i in 0..MAX_STDERR_TAIL_LINES {
            tx.write_all(format!("filler-{i}\n").as_bytes()).await.unwrap();
        }
        tx.write_all(b"bad-utf8:\xff\xfe\r\n").await.unwrap();
        tx.write_all(b"auth_token=super-secret-value-12345\n").await.unwrap();
        tx.write_all(format!("{}\n", "x".repeat(MAX_STDERR_LINE_BYTES + 200)).as_bytes())
            .await
            .unwrap();
        tx.write_all(b"DevTools listening on ws://0.0.0.0:9222/devtools/browser/ignored\n")
            .await
            .unwrap();
        tx.write_all(b"DevTools listening on ws://127.0.0.1:43210/devtools/browser/ok\n")
            .await
            .unwrap();
        tx.flush().await.unwrap();

        let ws = tokio::time::timeout(Duration::from_secs(2), ws_rx)
            .await
            .expect("ws discovery timeout")
            .expect("ws channel closed");
        assert_eq!(ws, "ws://127.0.0.1:43210/devtools/browser/ok");

        // Keep `tx` open (simulating a detached helper holding stderr) and abort.
        task.abort();
        let _ = task.await;
        drop(tx);

        let lines: Vec<String> = lock_or_recover(&tail).iter().cloned().collect();
        assert_eq!(lines.len(), MAX_STDERR_TAIL_LINES);
        assert_eq!(lines.first().map(String::as_str), Some("filler-5"));
        assert!(lines.iter().any(|l| l == "bad-utf8:\u{fffd}\u{fffd}"), "{lines:?}");
        assert!(lines.iter().all(|l| !l.contains("super-secret-value-12345")), "{lines:?}");
        assert!(lines.iter().any(|l| l.len() == MAX_STDERR_LINE_BYTES && l.starts_with("xxx")));
        assert_eq!(
            lines.last().map(String::as_str),
            Some("DevTools listening on ws://127.0.0.1:43210/devtools/browser/ok")
        );
    }
}
