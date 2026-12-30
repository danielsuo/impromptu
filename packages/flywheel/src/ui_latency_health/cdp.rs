//! Read-only HTTP + headless Chromium CDP probe for [`super::evaluate_ui_latency_health`].
//!
//! Uses `reqwest` for HTTP, `crate::child::ChildProcessGroup` (`kill_on_drop = true`) for
//! PGID-isolated Chromium lifecycle + `tempfile::TempDir` profile cleanup, and a bounded NDJSON
//! CDP JSON-RPC transport backed for live Chromium sessions by a PGID-isolated Node.js (>= 22)
//! built-in `WebSocket` stdio bridge (zero `tokio-tungstenite`, zero raw TCP sockets).

use super::{
    classify_render_blocking_resources, UiLatencyAuditOptions, UiLatencyProbeResult, UiLoadSample,
    UiViewTransitionSample,
};
use crate::child::ChildProcessGroup;
use crate::health::budgets::round_3;
use crate::scrub_flywheel_child_env;
use impromptu_core::lock_or_recover;
use impromptu_core::tool::ChildStdio;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const MAX_CDP_WS_BYTES: usize = 16 * 1024 * 1024;
const MAX_SW_RESPONSE_ENTRIES: usize = 512;
const MAX_SW_RESPONSE_SESSIONS: usize = 16;
const MAX_SW_JS_ENTRIES: usize = 256;
const OUTBOUND_CAP: usize = 512;
const EVENT_CAP: usize = 1_024;
const LAUNCH_TIMEOUT_MAX: Duration = Duration::from_secs(15);
const LAUNCH_POLL: Duration = Duration::from_millis(25);
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
const CDP_CALL_TIMEOUT: Duration = Duration::from_secs(10);
const LOAD_WAIT_MAX: Duration = Duration::from_secs(12);
const TRANSITION_SETTLE_MS: u64 = 2_500;
const EMPTY_JSON_B64: &str = "e30=";

/// Returns `true` iff an intercepted `/api/*` request is strictly read-only.
///
/// Only `GET`, `HEAD`, `OPTIONS`, and verified read-only `POST` endpoints (`/api/read`,
/// `/api/v1/{read,table_revs,query}`, and single-segment `/stores/<id>/api/v1/{read,table_revs,query}`)
/// over `http(s)` are permitted through; every other method or `POST` endpoint is fulfilled locally
/// with `200 {}` so the probe never mutates the Store.
pub fn is_readonly_api_request(method: &str, url: &str) -> bool {
    let m = method.trim();
    if m.eq_ignore_ascii_case("GET")
        || m.eq_ignore_ascii_case("HEAD")
        || m.eq_ignore_ascii_case("OPTIONS")
    {
        return true;
    }
    if !m.eq_ignore_ascii_case("POST") {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") || raw_path_has_traversal(url) {
        return false;
    }
    let path = parsed.path();
    if path == "/api/read" {
        return true;
    }
    let api_path = match path.strip_prefix("/stores/") {
        Some(rest) => match rest.split_once('/') {
            Some((id, tail))
                if !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
            {
                tail
            }
            _ => return false,
        },
        None => path.strip_prefix('/').unwrap_or(path),
    };
    matches!(api_path, "api/v1/read" | "api/v1/table_revs" | "api/v1/query")
}

fn raw_path_has_traversal(url: &str) -> bool {
    let Some((_, after_scheme)) = url.split_once("://") else {
        return true;
    };
    let raw_path = after_scheme
        .find('/')
        .map_or("", |i| &after_scheme[i..])
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    raw_path.contains(['%', '\\']) || raw_path.split('/').any(|s| matches!(s, "." | ".."))
}

/// Runs the bounded, strictly read-only HTTP + headless Chromium CDP latency probe.
///
/// Returns `Err` only for explicit configuration errors (such as a missing/non-executable
/// `--chrome` path). Missing auto-discovered Chromium and transient target/CDP failures are
/// returned inside [`UiLatencyProbeResult`] so the evaluator reports `insufficient_data` or
/// `warning` without crashing or filing false-positive regression tasks.
pub async fn run_ui_latency_probe(
    base_url: &str,
    opts: &UiLatencyAuditOptions,
) -> Result<UiLatencyProbeResult, String> {
    let chrome_bin = if opts.http_only {
        None
    } else if let Some(ref explicit) = opts.chrome_bin {
        let p = PathBuf::from(explicit.trim());
        if !is_executable(&p) {
            return Err(format!(
                "configured --chrome binary is missing or not executable: {}",
                p.display()
            ));
        }
        Some(p)
    } else {
        discover_chromium_bin()
    };

    let mut result = UiLatencyProbeResult {
        url: base_url.to_string(),
        ..UiLatencyProbeResult::default()
    };

    let total_budget = Duration::from_secs(opts.timeout_secs.max(1));
    let started = Instant::now();
    let http_budget = HTTP_TIMEOUT.min(total_budget);
    probe_http(base_url, http_budget, &mut result).await;
    if !result.http_ok {
        return Ok(result);
    }

    let Some(chrome_path) = chrome_bin else {
        result.cdp_available = false;
        result.cdp_skip_reason = Some(if opts.http_only {
            "http-only mode".to_string()
        } else {
            "no Chromium/Chrome binary found on PATH".to_string()
        });
        return Ok(result);
    };

    let remaining = total_budget.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        result.probe_error = Some(format!(
            "probe timed out after {}s before launching Chromium",
            opts.timeout_secs
        ));
        return Ok(result);
    }

    // Launch inside a guarded struct so `shutdown()` ALWAYS runs on timeout or error, and even
    // future cancellation kills the entire PGID via `ChildProcessGroup`'s `kill_on_drop = true`.
    let launch_budget = LAUNCH_TIMEOUT_MAX.min(remaining);
    let mut chrome = match ManagedChrome::launch(&chrome_path, launch_budget).await {
        Ok(c) => c,
        Err(e) => {
            result.probe_error = Some(e);
            return Ok(result);
        }
    };
    result.cdp_available = true;

    let run_budget = total_budget.saturating_sub(started.elapsed());
    let ws_url = chrome.ws_url.clone();
    let blocked = Arc::new(AtomicUsize::new(0));
    let outcome = tokio::time::timeout(
        run_budget,
        run_cdp_session(&ws_url, base_url, opts, Arc::clone(&blocked), &mut result),
    )
    .await;
    result.blocked_mutations = blocked.load(Ordering::Relaxed);
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(CdpSessionError::TransportUnavailable(reason))) => {
            result.cdp_available = false;
            result.cdp_skip_reason = Some(reason);
        }
        Ok(Err(CdpSessionError::Failed(e))) => result.probe_error = Some(e),
        Err(_) => {
            result.probe_error = Some(format!(
                "CDP latency probe timed out after {}s",
                opts.timeout_secs
            ));
        }
    }

    chrome.shutdown().await;
    Ok(result)
}

async fn probe_http(base_url: &str, timeout: Duration, out: &mut UiLatencyProbeResult) {
    let client = match reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            out.probe_error = Some(format!("build HTTP client: {e}"));
            return;
        }
    };

    let readyz_url = format!("{base_url}/readyz");
    if let Ok(resp) = client.get(&readyz_url).send().await {
        if let Ok(val) = resp.json::<Value>().await {
            out.ui_version = val
                .get("ui_version")
                .and_then(Value::as_str)
                .map(str::to_string);
            out.boot_id = val
                .get("boot_id")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
    }

    let root_url = format!("{base_url}/");
    let t0 = Instant::now();
    match client.get(&root_url).send().await {
        Ok(resp) => {
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let code = resp.status().as_u16();
            out.http_ttfb_ms = Some(round_3(elapsed_ms));
            out.http_status = Some(code);
            if resp.status().is_success() {
                out.http_ok = true;
                let etag = resp
                    .headers()
                    .get(reqwest::header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                drop(resp);
                if let Some(etag) = etag {
                    let t1 = Instant::now();
                    if let Ok(reval) = client
                        .get(&root_url)
                        .header(reqwest::header::IF_NONE_MATCH, etag)
                        .send()
                        .await
                    {
                        let rcode = reval.status().as_u16();
                        out.http_304_status = Some(rcode);
                        out.http_304_ttfb_ms = Some(round_3(t1.elapsed().as_secs_f64() * 1000.0));
                        out.http_304_hit = Some(rcode == 304);
                    }
                } else {
                    out.http_304_hit = Some(false);
                }
            } else {
                out.probe_error = Some(format!("GET {root_url} returned HTTP {code}"));
            }
        }
        Err(e) => {
            out.probe_error = Some(format!("GET {root_url} failed: {e}"));
        }
    }
}

pub(crate) fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

pub(crate) fn discover_chromium_bin() -> Option<PathBuf> {
    const NAMES: &[&str] = &[
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
    ];
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in NAMES {
                let cand = dir.join(name);
                if is_executable(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    for fixed in [
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ] {
        let p = PathBuf::from(fixed);
        if is_executable(&p) {
            return Some(p);
        }
    }
    None
}

/// Owned PGID-isolated headless Chromium instance.
///
/// Field drop order is intentional: `child` is dropped (killing its PGID) before `temp_profile`
/// deletes the ephemeral user-data directory.
pub(crate) struct ManagedChrome {
    ws_url: String,
    child: Option<ChildProcessGroup>,
    temp_profile: Option<TempDir>,
}

impl ManagedChrome {
    pub(crate) fn ws_url(&self) -> &str {
        &self.ws_url
    }

    pub(crate) fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(ChildProcessGroup::id)
    }

    async fn launch(bin: &Path, timeout: Duration) -> Result<Self, String> {
        let temp_profile = tempfile::Builder::new()
            .prefix("imp-ui-latency-")
            .tempdir()
            .map_err(|e| format!("create temp Chromium profile: {e}"))?;
        let _ = fs::set_permissions(temp_profile.path(), fs::Permissions::from_mode(0o700));
        let profile_dir = temp_profile.path().to_path_buf();
        Self::launch_inner(bin, &profile_dir, Some(temp_profile), None, timeout).await
    }

    /// Launches headless Chromium against a caller-owned persistent `--user-data-dir` (optionally
    /// isolating `HOME` and `XDG_*` under `isolated_home`). The caller owns `profile_dir` cleanup.
    pub(crate) async fn launch_with_profile(
        bin: &Path,
        profile_dir: &Path,
        isolated_home: Option<&Path>,
        timeout: Duration,
    ) -> Result<Self, String> {
        fs::create_dir_all(profile_dir)
            .map_err(|e| format!("create Chromium profile '{}': {e}", profile_dir.display()))?;
        let _ = fs::set_permissions(profile_dir, fs::Permissions::from_mode(0o700));
        Self::launch_inner(bin, profile_dir, None, isolated_home, timeout).await
    }

    async fn launch_inner(
        bin: &Path,
        profile_dir: &Path,
        temp_profile: Option<TempDir>,
        isolated_home: Option<&Path>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let active_port = profile_dir.join("DevToolsActivePort");
        // Remove any stale port file when reusing a persistent profile directory.
        let _ = fs::remove_file(&active_port);

        let mut cmd = Command::new(bin);
        scrub_flywheel_child_env(&mut cmd);
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "DISPLAY",
            "WAYLAND_DISPLAY",
        ] {
            cmd.env_remove(key);
        }
        if let Some(home) = isolated_home {
            fs::create_dir_all(home)
                .map_err(|e| format!("create Chromium home '{}': {e}", home.display()))?;
            let _ = fs::set_permissions(home, fs::Permissions::from_mode(0o700));
            cmd.env("HOME", home)
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env_remove("DBUS_SESSION_BUS_ADDRESS");
        }
        cmd.args([
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-extensions",
            "--disable-sync",
            "--mute-audio",
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
            "--window-size=1440,900",
        ]);
        cmd.arg(format!("--user-data-dir={}", profile_dir.display()));
        cmd.arg("about:blank");

        let child = ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
        )
        .map_err(|e| format!("spawn Chromium '{}': {e}", bin.display()))?;

        let mut managed = Self {
            ws_url: String::new(),
            child: Some(child),
            temp_profile,
        };

        let deadline = Instant::now() + timeout;
        let found = loop {
            if let Some(url) = read_devtools_active_port(&active_port) {
                break Ok(url);
            }
            if let Some(ch) = managed.child.as_mut() {
                match ch.try_wait() {
                    Ok(Some(status)) => {
                        break Err(format!("Chromium exited during launch (status: {status})"));
                    }
                    Ok(None) => {}
                    Err(e) => break Err(format!("poll Chromium child: {e}")),
                }
            }
            if Instant::now() >= deadline {
                break Err(format!(
                    "timed out after {:.1}s waiting for Chromium DevToolsActivePort",
                    timeout.as_secs_f64()
                ));
            }
            tokio::time::sleep(LAUNCH_POLL).await;
        };

        match found {
            Ok(ws_url) => {
                managed.ws_url = ws_url;
                Ok(managed)
            }
            Err(e) => {
                managed.shutdown().await;
                Err(e)
            }
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.signal_term();
            let deadline = Instant::now() + SHUTDOWN_GRACE;
            let mut reaped = false;
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    reaped = true;
                }
                if reaped && !child.is_group_alive() {
                    break;
                }
                tokio::time::sleep(LAUNCH_POLL).await;
            }
            if !reaped || child.is_group_alive() {
                child.kill_group();
                let kill_deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < kill_deadline {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        reaped = true;
                    }
                    if reaped && !child.is_group_alive() {
                        break;
                    }
                    tokio::time::sleep(LAUNCH_POLL).await;
                }
                if !reaped {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        tokio::task::spawn_blocking(move || {
                            let _ = child.wait();
                        }),
                    )
                    .await;
                }
            }
        }
        if let Some(td) = self.temp_profile.take() {
            let path = td.path().to_path_buf();
            if td.close().is_err() {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
}

fn read_devtools_active_port(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let mut lines = raw.lines();
    let port = lines.next()?.trim().parse::<u16>().ok()?;
    if port == 0 {
        return None;
    }
    let ws_path = lines.next()?.trim();
    if !ws_path.starts_with("/devtools/") {
        return None;
    }
    Some(format!("ws://127.0.0.1:{port}{ws_path}"))
}

const NODE_CDP_WS_BRIDGE_JS: &str = r#"
const [url, maxRaw] = process.argv.slice(1);
const max = Number(maxRaw) || 16777216;
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');
process.stdout.on('error', () => process.exit(0));
if (typeof globalThis.WebSocket !== 'function') {
  out({ __imp_ws: 'skip', reason: 'Node.js built-in WebSocket unavailable (requires Node >= 22)' });
  process.exit(0);
}
let ws;
try {
  ws = new WebSocket(url);
} catch (e) {
  out({ __imp_ws: 'error', reason: String((e && e.message) || e) });
  process.exit(0);
}
let opened = false, buf = '', drop = false, closing = false;
const finish = () => {
  if (closing) return;
  closing = true;
  process.stdout.end(() => process.exit(0));
};
ws.addEventListener('open', () => {
  opened = true;
  out({ __imp_ws: 'open' });
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', (chunk) => {
    let i = 0;
    while (i < chunk.length) {
      const nl = chunk.indexOf('\n', i);
      if (nl === -1) {
        const rem = chunk.slice(i);
        if (!drop) {
          if (Buffer.byteLength(buf) + Buffer.byteLength(rem) > max) { buf = ''; drop = true; }
          else { buf += rem; }
        }
        break;
      }
      const part = chunk.slice(i, nl);
      i = nl + 1;
      if (drop) { drop = false; continue; }
      if (Buffer.byteLength(buf) + Buffer.byteLength(part) <= max) {
        const line = (buf + part).trim();
        if (line && ws.readyState === 1) ws.send(line);
      }
      buf = '';
    }
  });
  process.stdin.on('end', () => { try { ws.close(); } catch {} finish(); });
  process.stdin.resume();
});
ws.addEventListener('message', (ev) => {
  if (typeof ev.data !== 'string') return;
  if (Buffer.byteLength(ev.data) > max) return;
  process.stdout.write(ev.data.replace(/[\r\n]+/g, ' ') + '\n');
});
ws.addEventListener('error', (ev) => {
  if (!opened) {
    const msg = (ev && (ev.message || (ev.error && ev.error.message))) || 'WebSocket error';
    out({ __imp_ws: 'error', reason: String(msg) });
    finish();
  }
});
ws.addEventListener('close', () => {
  if (!opened && !closing) out({ __imp_ws: 'error', reason: 'WebSocket closed before open' });
  finish();
});
"#;

#[derive(Debug)]
enum CdpSessionError {
    TransportUnavailable(String),
    Failed(String),
}

pub(crate) fn validate_loopback_devtools_ws_url(ws_url: &str) -> Result<(), String> {
    let Some(rest) = ws_url.strip_prefix("ws://127.0.0.1:") else {
        return Err("CDP WebSocket URL must target ws://127.0.0.1:<port>/devtools/...".to_string());
    };
    let Some((port_str, path)) = rest.split_once('/') else {
        return Err("CDP WebSocket URL missing /devtools/ path".to_string());
    };
    let port = port_str
        .parse::<u16>()
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| "CDP WebSocket URL has invalid port".to_string())?;
    let _ = port;
    if !path.starts_with("devtools/")
        || path.split('/').any(|seg| seg == "..")
        || ws_url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("CDP WebSocket URL must use a clean /devtools/ path".to_string());
    }
    Ok(())
}

/// Resolves a Node.js binary with built-in `WebSocket` (Node >= 22), scanning PATH and standard
/// candidate locations so an older `node` (< 22) earlier in PATH does not mask a newer Node >= 22.
pub(crate) fn resolve_cdp_node_bin() -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if p.is_file() && !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            push_unique(dir.join("node"));
        }
    }
    if let Ok(resolved) = crate::ui_fast::resolve_node_bin(None) {
        push_unique(resolved);
    }
    if candidates.is_empty() {
        return Err("no Node.js (>=22) WebSocket runtime found on PATH".to_string());
    }
    let mut fallback: Option<PathBuf> = None;
    for cand in candidates {
        if matches!(probe_node_major_version(&cand), Some(major) if major >= 22) {
            return Ok(cand);
        }
        if fallback.is_none() {
            fallback = Some(cand);
        }
    }
    fallback.ok_or_else(|| "no Node.js (>=22) WebSocket runtime found on PATH".to_string())
}

pub(crate) fn probe_node_major_version(node: &Path) -> Option<u32> {
    let mut cmd = Command::new(node);
    scrub_flywheel_child_env(&mut cmd);
    cmd.arg("--version");
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let trimmed = raw.trim().strip_prefix('v')?;
    trimmed.split('.').next()?.parse::<u32>().ok()
}

/// Reads the next `\n`-delimited frame from `reader`, discarding any line exceeding `max_bytes`
/// in O(1) memory without desynchronizing subsequent frames.
async fn read_bounded_ndjson_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if oversized || buf.is_empty() {
                return Ok(None);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(String::from_utf8(buf).ok());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !oversized {
                if buf.len().saturating_add(pos) <= max_bytes {
                    buf.extend_from_slice(&available[..pos]);
                    reader.consume(pos + 1);
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                    if let Ok(line) = String::from_utf8(buf) {
                        return Ok(Some(line));
                    }
                    buf = Vec::new();
                    continue;
                }
                buf.clear();
            }
            reader.consume(pos + 1);
            oversized = false;
        } else {
            let n = available.len();
            if !oversized {
                if buf.len().saturating_add(n) <= max_bytes {
                    buf.extend_from_slice(available);
                } else {
                    buf.clear();
                    oversized = true;
                }
            }
            reader.consume(n);
        }
    }
}

type PendingMap = BTreeMap<u64, oneshot::Sender<Result<Value, String>>>;
type SwResponseMap = BTreeMap<String, BTreeMap<String, u64>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SwJsEntry {
    url: String,
    enc: u64,
}

fn is_supported_compression_coding(coding: &str) -> bool {
    coding.eq_ignore_ascii_case("gzip")
        || coding.eq_ignore_ascii_case("x-gzip")
        || coding.eq_ignore_ascii_case("br")
        || coding.eq_ignore_ascii_case("deflate")
        || coding.eq_ignore_ascii_case("zstd")
}

/// Extracts the positive compressed `Content-Length` from a CDP `Network.responseReceived`
/// `params.response` payload when the response was served via a Service Worker (`200 OK`) with
/// a recognized compression `Content-Encoding` and an unambiguous, non-chunked `Content-Length`.
///
/// Fails closed (`None`) on any missing, malformed, uncompressed, non-SW, non-200, chunked, or
/// `fallback-code` response so callers fall back to raw `PerformanceResourceTiming.encodedBodySize`.
fn extract_sw_compressed_content_length(response: &Value) -> Option<u64> {
    if response.get("fromServiceWorker").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if response.get("status").and_then(Value::as_u64) != Some(200) {
        return None;
    }
    if response
        .get("serviceWorkerResponseSource")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("fallback-code"))
    {
        return None;
    }
    let headers = response.get("headers").and_then(Value::as_object)?;

    let mut has_compression = false;
    let mut parsed_length: Option<u64> = None;

    for (key, val) in headers {
        if key.eq_ignore_ascii_case("transfer-encoding") {
            let raw = val.as_str()?;
            if raw
                .split([',', '\n'])
                .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
            {
                return None;
            }
        } else if key.eq_ignore_ascii_case("content-encoding") {
            let raw = val.as_str()?;
            for tok in raw.split([',', '\n']) {
                let coding = tok.trim();
                if coding.is_empty() {
                    continue;
                }
                if is_supported_compression_coding(coding) {
                    has_compression = true;
                } else if coding.eq_ignore_ascii_case("identity") {
                    continue;
                } else {
                    return None;
                }
            }
        } else if key.eq_ignore_ascii_case("content-length") {
            let raw = val.as_str()?;
            for part in raw.split([',', '\n']) {
                let trimmed = part.trim();
                if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let n = trimmed.parse::<u64>().ok().filter(|&v| v > 0)?;
                match parsed_length {
                    Some(prev) if prev != n => return None,
                    _ => parsed_length = Some(n),
                }
            }
        }
    }

    if !has_compression {
        return None;
    }
    parsed_length
}

fn record_sw_response_event(map: &mut SwResponseMap, sid: &str, response: &Value) {
    if sid.is_empty() {
        return;
    }
    if response.get("fromServiceWorker").and_then(Value::as_bool) != Some(true) {
        return;
    }
    let Some(url) = response
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    else {
        return;
    };
    match extract_sw_compressed_content_length(response) {
        Some(cl) => {
            if !map.contains_key(sid) && map.len() >= MAX_SW_RESPONSE_SESSIONS {
                return;
            }
            let session_map = map.entry(sid.to_string()).or_default();
            if session_map.contains_key(url) || session_map.len() < MAX_SW_RESPONSE_ENTRIES {
                session_map.insert(url.to_string(), cl);
            }
        }
        None => {
            if let Some(session_map) = map.get_mut(sid) {
                session_map.remove(url);
            }
        }
    }
}

fn parse_sw_js_entries(snapshot: &Value) -> Vec<SwJsEntry> {
    snapshot
        .get("swJsEntries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(MAX_SW_JS_ENTRIES)
                .filter_map(|item| {
                    let url = item
                        .get("url")
                        .and_then(Value::as_str)
                        .filter(|u| !u.is_empty())?;
                    let enc = item.get("enc").and_then(Value::as_u64).filter(|&v| v > 0)?;
                    Some(SwJsEntry {
                        url: url.to_string(),
                        enc,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Reconciles raw `PerformanceResourceTiming` `jsWireBytes` against same-session compressed
/// `Content-Length` headers captured for Service-Worker-intercepted responses.
///
/// Chromium reports decoded bytes in `encodedBodySize` (`encodedBodySize == decodedBodySize`,
/// `transferSize == 0`) for SW-intercepted compressed assets; subtracting `enc - cl` strictly when
/// `0 < cl < enc` recovers the true compressed wire size while failing closed to raw `enc` for any
/// missing, uncompressed, malformed, or cap-overflowed entry.
fn reconcile_sw_js_wire_bytes(
    raw_js_wire_bytes: u64,
    sw_js_entries: &[SwJsEntry],
    sw_compressed_lengths: &BTreeMap<String, u64>,
) -> u64 {
    let mut total = raw_js_wire_bytes;
    for entry in sw_js_entries.iter().take(MAX_SW_JS_ENTRIES) {
        if let Some(&cl) = sw_compressed_lengths.get(&entry.url) {
            if cl > 0 && cl < entry.enc {
                total = total.saturating_sub(entry.enc.saturating_sub(cl));
            }
        }
    }
    total
}

fn reconcile_snapshot_js_wire_bytes(
    snapshot: &Value,
    sw_compressed_lengths: &BTreeMap<String, u64>,
) -> Option<u64> {
    let raw = snapshot.get("jsWireBytes").and_then(Value::as_u64)?;
    let entries = parse_sw_js_entries(snapshot);
    Some(reconcile_sw_js_wire_bytes(raw, &entries, sw_compressed_lengths))
}

struct CdpInner {
    next_id: AtomicU64,
    tx: mpsc::Sender<String>,
    pending: Mutex<PendingMap>,
    sw_responses: Mutex<SwResponseMap>,
    stop: CancellationToken,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    bridge: Mutex<Option<ChildProcessGroup>>,
}

impl Drop for CdpInner {
    fn drop(&mut self) {
        self.stop.cancel();
        for t in lock_or_recover(&self.tasks).drain(..) {
            t.abort();
        }
        drop(lock_or_recover(&self.bridge).take());
    }
}

struct CdpClient {
    inner: Arc<CdpInner>,
}

impl Drop for CdpClient {
    fn drop(&mut self) {
        self.close_tasks();
    }
}

impl CdpClient {
    async fn connect(ws_url: &str, blocked: Arc<AtomicUsize>) -> Result<Self, CdpSessionError> {
        let node_bin = tokio::task::spawn_blocking(resolve_cdp_node_bin)
            .await
            .map_err(|e| CdpSessionError::Failed(format!("resolve Node.js runtime: {e}")))?
            .map_err(CdpSessionError::TransportUnavailable)?;
        Self::connect_with_node(&node_bin, ws_url, blocked).await
    }

    async fn connect_with_node(
        node_bin: &Path,
        ws_url: &str,
        blocked: Arc<AtomicUsize>,
    ) -> Result<Self, CdpSessionError> {
        validate_loopback_devtools_ws_url(ws_url).map_err(CdpSessionError::Failed)?;
        let mut cmd = Command::new(node_bin);
        scrub_flywheel_child_env(&mut cmd);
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
        cmd.env("NO_PROXY", "127.0.0.1,localhost");
        cmd.env("no_proxy", "127.0.0.1,localhost");
        cmd.args(["--no-warnings", "-e", NODE_CDP_WS_BRIDGE_JS, "--", ws_url]);
        cmd.arg(MAX_CDP_WS_BYTES.to_string());

        let mut bridge = ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(ChildStdio::Piped),
            Some(ChildStdio::Piped),
            Some(ChildStdio::Null),
        )
        .map_err(|e| {
            CdpSessionError::Failed(format!(
                "spawn CDP WebSocket bridge '{}': {e}",
                node_bin.display()
            ))
        })?;
        let (Some(stdin), Some(stdout), _) = bridge.take_tokio_pipes().map_err(|e| {
            CdpSessionError::Failed(format!("capture CDP WebSocket bridge stdio: {e}"))
        })?
        else {
            return Err(CdpSessionError::Failed(
                "CDP WebSocket bridge missing stdio pipes".to_string(),
            ));
        };

        let mut reader = BufReader::new(stdout);
        let handshake = tokio::time::timeout(
            CDP_CALL_TIMEOUT,
            read_bounded_ndjson_line(&mut reader, MAX_CDP_WS_BYTES),
        )
        .await;
        let line = match handshake {
            Ok(Ok(Some(l))) => l,
            Ok(Ok(None)) => {
                reap_bridge_async(bridge).await;
                return Err(CdpSessionError::Failed(
                    "CDP WebSocket connect failed: bridge exited before handshake".to_string(),
                ));
            }
            Ok(Err(e)) => {
                reap_bridge_async(bridge).await;
                return Err(CdpSessionError::Failed(format!(
                    "CDP WebSocket connect failed: {e}"
                )));
            }
            Err(_) => {
                reap_bridge_async(bridge).await;
                return Err(CdpSessionError::Failed(
                    "CDP WebSocket connect timed out".to_string(),
                ));
            }
        };
        let hello: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                reap_bridge_async(bridge).await;
                return Err(CdpSessionError::Failed(format!(
                    "CDP WebSocket bridge handshake invalid: {e}"
                )));
            }
        };
        match hello.get("__imp_ws").and_then(Value::as_str) {
            Some("open") => Ok(Self::from_io(
                reader,
                stdin,
                blocked,
                Some(bridge),
                MAX_CDP_WS_BYTES,
            )),
            Some("skip") => {
                reap_bridge_async(bridge).await;
                let reason = hello
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("Node.js built-in WebSocket unavailable (requires Node >= 22)")
                    .to_string();
                Err(CdpSessionError::TransportUnavailable(reason))
            }
            _ => {
                reap_bridge_async(bridge).await;
                let reason = hello
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unexpected bridge handshake");
                Err(CdpSessionError::Failed(format!(
                    "CDP WebSocket connect failed: {reason}"
                )))
            }
        }
    }

    fn from_io<R, W>(
        mut reader: R,
        mut writer: W,
        blocked: Arc<AtomicUsize>,
        bridge: Option<ChildProcessGroup>,
        max_frame_bytes: usize,
    ) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::channel::<String>(OUTBOUND_CAP);
        let (fetch_tx, mut fetch_rx) = mpsc::channel::<(Option<String>, Value)>(EVENT_CAP);
        let stop = CancellationToken::new();
        let inner = Arc::new(CdpInner {
            next_id: AtomicU64::new(1),
            tx,
            pending: Mutex::new(BTreeMap::new()),
            sw_responses: Mutex::new(BTreeMap::new()),
            stop: stop.clone(),
            tasks: Mutex::new(Vec::new()),
            bridge: Mutex::new(bridge),
        });

        let write_stop = stop.clone();
        let writer_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = write_stop.cancelled() => break,
                    msg = rx.recv() => {
                        let Some(msg) = msg else { break };
                        if msg.len() > max_frame_bytes {
                            continue;
                        }
                        if writer.write_all(msg.as_bytes()).await.is_err()
                            || writer.write_all(b"\n").await.is_err()
                            || writer.flush().await.is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });

        let read_inner = Arc::clone(&inner);
        let reader_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = read_inner.stop.cancelled() => break,
                    frame = read_bounded_ndjson_line(&mut reader, max_frame_bytes) => {
                        let Ok(Some(txt)) = frame else { break };
                        let Ok(val) = serde_json::from_str::<Value>(&txt) else { continue };
                        if let Some(id) = val.get("id").and_then(Value::as_u64) {
                            if let Some(waiter) = lock_or_recover(&read_inner.pending).remove(&id) {
                                let res = if let Some(err) = val.get("error") {
                                    Err(format!("CDP error: {err}"))
                                } else {
                                    Ok(val.get("result").cloned().unwrap_or(Value::Null))
                                };
                                let _ = waiter.send(res);
                            }
                        } else if val.get("method").and_then(Value::as_str) == Some("Fetch.requestPaused") {
                            let sid = val.get("sessionId").and_then(Value::as_str).map(str::to_string);
                            let params = val.get("params").cloned().unwrap_or(Value::Null);
                            let _ = fetch_tx.try_send((sid, params));
                        } else if val.get("method").and_then(Value::as_str) == Some("Network.responseReceived") {
                            if let (Some(sid), Some(resp)) = (
                                val.get("sessionId")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty()),
                                val.pointer("/params/response"),
                            ) {
                                record_sw_response_event(
                                    &mut lock_or_recover(&read_inner.sw_responses),
                                    sid,
                                    resp,
                                );
                            }
                        }
                    }
                }
            }
            read_inner.stop.cancel();
            for (_, waiter) in lock_or_recover(&read_inner.pending).split_off(&0) {
                let _ = waiter.send(Err("CDP WebSocket closed".to_string()));
            }
        });

        let guard_inner = Arc::clone(&inner);
        let guard = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = guard_inner.stop.cancelled() => break,
                    ev = fetch_rx.recv() => {
                        let Some((sid, params)) = ev else { break };
                        let Some(rid) = params.get("requestId").and_then(Value::as_str) else {
                            continue;
                        };
                        let req = params.get("request").unwrap_or(&Value::Null);
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        let url = req.get("url").and_then(Value::as_str).unwrap_or("");
                        let (cmd, cmd_params) = if is_readonly_api_request(method, url) {
                            ("Fetch.continueRequest", json!({ "requestId": rid }))
                        } else {
                            blocked.fetch_add(1, Ordering::Relaxed);
                            (
                                "Fetch.fulfillRequest",
                                json!({
                                    "requestId": rid,
                                    "responseCode": 200,
                                    "responseHeaders": [
                                        { "name": "content-type", "value": "application/json" }
                                    ],
                                    "body": EMPTY_JSON_B64,
                                }),
                            )
                        };
                        let id = guard_inner.next_id.fetch_add(1, Ordering::Relaxed);
                        let mut frame = json!({ "id": id, "method": cmd, "params": cmd_params });
                        if let Some(s) = sid {
                            frame["sessionId"] = Value::String(s);
                        }
                        let msg = frame.to_string();
                        tokio::select! {
                            biased;
                            _ = guard_inner.stop.cancelled() => break,
                            res = guard_inner.tx.send(msg) => {
                                if res.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        });

        lock_or_recover(&inner.tasks).extend([writer_task, reader_task, guard]);
        Self { inner }
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock_or_recover(&self.inner.pending).insert(id, tx);
        if self.inner.stop.is_cancelled() {
            lock_or_recover(&self.inner.pending).remove(&id);
            return Err("CDP WebSocket closed".to_string());
        }
        let mut frame = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            frame["sessionId"] = Value::String(sid.to_string());
        }
        let encoded = frame.to_string();
        if encoded.len() > MAX_CDP_WS_BYTES {
            lock_or_recover(&self.inner.pending).remove(&id);
            return Err(format!("CDP request exceeds {MAX_CDP_WS_BYTES}B for {method}"));
        }
        if self.inner.tx.send(encoded).await.is_err() {
            lock_or_recover(&self.inner.pending).remove(&id);
            return Err(format!("CDP send failed for {method}"));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("CDP response channel dropped for {method}")),
            Err(_) => {
                lock_or_recover(&self.inner.pending).remove(&id);
                Err(format!("CDP call {method} timed out"))
            }
        }
    }

    async fn eval(&self, sid: &str, expr: &str, await_promise: bool) -> Result<Value, String> {
        let res = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "returnByValue": true,
                    "awaitPromise": await_promise,
                }),
                Some(sid),
                CDP_CALL_TIMEOUT,
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(format!("CDP eval exception: {exc}"));
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    fn clear_sw_responses(&self, sid: &str) {
        lock_or_recover(&self.inner.sw_responses).remove(sid);
    }

    fn snapshot_sw_responses(&self, sid: &str) -> BTreeMap<String, u64> {
        lock_or_recover(&self.inner.sw_responses)
            .get(sid)
            .cloned()
            .unwrap_or_default()
    }

    async fn enable_page_network(&self, sid: &str) -> Result<(), String> {
        self.call(
            "Network.enable",
            json!({
                "maxTotalBufferSize": 0,
                "maxResourceBufferSize": 0,
                "maxPostDataSize": 0,
            }),
            Some(sid),
            CDP_CALL_TIMEOUT,
        )
        .await
        .map(|_| ())
    }

    async fn shutdown(&self) {
        let bridge = {
            self.inner.stop.cancel();
            for t in lock_or_recover(&self.inner.tasks).drain(..) {
                t.abort();
            }
            lock_or_recover(&self.inner.bridge).take()
        };
        if let Some(bridge) = bridge {
            reap_bridge_async(bridge).await;
        }
    }

    fn close_tasks(&self) {
        self.inner.stop.cancel();
        for t in lock_or_recover(&self.inner.tasks).drain(..) {
            t.abort();
        }
        if let Some(mut bridge) = lock_or_recover(&self.inner.bridge).take() {
            bridge.kill_group();
            let _ = bridge.try_wait();
        }
    }
}

async fn reap_bridge_async(mut bridge: ChildProcessGroup) {
    bridge.kill_group();
    let _ = tokio::time::timeout(
        SHUTDOWN_GRACE,
        tokio::task::spawn_blocking(move || {
            let _ = bridge.wait();
        }),
    )
    .await;
}

async fn run_cdp_session(
    ws_url: &str,
    base_url: &str,
    opts: &UiLatencyAuditOptions,
    blocked: Arc<AtomicUsize>,
    out: &mut UiLatencyProbeResult,
) -> Result<(), CdpSessionError> {
    let cdp = CdpClient::connect(ws_url, blocked).await?;
    let res = run_cdp_steps(&cdp, base_url, opts, out).await;
    let _ = cdp
        .call("Browser.close", json!({}), None, Duration::from_millis(500))
        .await;
    cdp.shutdown().await;
    res.map_err(CdpSessionError::Failed)
}

async fn run_cdp_steps(
    cdp: &CdpClient,
    base_url: &str,
    opts: &UiLatencyAuditOptions,
    out: &mut UiLatencyProbeResult,
) -> Result<(), String> {
    cdp.call(
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": "*/api/*", "requestStage": "Request" }] }),
        None,
        CDP_CALL_TIMEOUT,
    )
    .await?;

    let created = cdp
        .call(
            "Target.createTarget",
            json!({ "url": "about:blank" }),
            None,
            CDP_CALL_TIMEOUT,
        )
        .await?;
    let target_id = created
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or_else(|| "CDP Target.createTarget missing targetId".to_string())?;
    let attached = cdp
        .call(
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            None,
            CDP_CALL_TIMEOUT,
        )
        .await?;
    let sid = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| "CDP Target.attachToTarget missing sessionId".to_string())?
        .to_string();

    cdp.call("Page.enable", json!({}), Some(&sid), CDP_CALL_TIMEOUT)
        .await?;
    cdp.call("Runtime.enable", json!({}), Some(&sid), CDP_CALL_TIMEOUT)
        .await?;
    cdp.enable_page_network(&sid).await?;
    cdp.call(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&sid),
        CDP_CALL_TIMEOUT,
    )
    .await?;
    cdp.call(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": INIT_PROBE_JS }),
        Some(&sid),
        CDP_CALL_TIMEOUT,
    )
    .await?;

    let root_url = format!("{base_url}/");
    // 1. Cold load (fresh empty profile/cache/IDB).
    let cold = measure_load(cdp, &sid, &root_url, false).await?;
    out.cold_loads.push(cold);

    // 2. Warm reloads (populated cache/SW/IDB).
    for _ in 0..opts.warm_load_samples {
        let warm = measure_load(cdp, &sid, &root_url, true).await?;
        out.warm_loads.push(warm);
    }

    // 3. Wait briefly (up to 8s) for initial feed messages (or non-empty state card after 3s)
    // before transitions so `thread` and `channels` reflect populated UI when available.
    let feed_started = Instant::now();
    let feed_deadline = feed_started + Duration::from_secs(8);
    while Instant::now() < feed_deadline {
        let allow_empty = feed_started.elapsed() >= Duration::from_secs(3);
        let expr = if allow_empty {
            "(() => { if (document.querySelector('[data-widget=\"swarm.feed\"] imp-message')) return true; const sc = document.querySelector('[data-widget=\"swarm.feed\"] imp-state-card:not([hidden])'); return Boolean(sc && (sc.textContent || '').trim().length > 0 && !/^loading\\b/i.test((sc.textContent || '').trim())); })()"
        } else {
            "Boolean(document.querySelector('[data-widget=\"swarm.feed\"] imp-message'))"
        };
        if let Ok(ready) = cdp.eval(&sid, expr, false).await {
            if ready.as_bool() == Some(true) {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    // Cold prime pass + `transition_samples` warm revisit passes.
    let total_passes = 1 + opts.transition_samples;
    for pass in 0..total_passes {
        let is_warm = pass > 0;
        for view in &opts.views {
            if is_warm
                && out
                    .skipped_views
                    .get(view)
                    .is_some_and(|r| r.starts_with("unmounted"))
            {
                continue;
            }
            let view_json = serde_json::to_string(view).unwrap_or_else(|_| "\"\"".to_string());
            let expr = format!("window.__impLatProbe.transition({view_json}, {TRANSITION_SETTLE_MS})");
            let val = match cdp.eval(&sid, &expr, true).await {
                Ok(v) => v,
                Err(e) => {
                    out.skipped_views
                        .entry(view.clone())
                        .or_insert_with(|| format!("eval error: {e}"));
                    continue;
                }
            };
            if val.get("ok").and_then(Value::as_bool) != Some(true) {
                let reason = val
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unmounted")
                    .to_string();
                if !is_warm {
                    out.skipped_views.insert(view.clone(), reason);
                }
                continue;
            }
            let Some(fp) = val
                .get("firstPaintMs")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
            else {
                continue;
            };
            out.skipped_views.remove(view);
            out.transitions.push(UiViewTransitionSample {
                view: view.clone(),
                warm: is_warm,
                first_paint_ms: round_3(fp),
                interactive_ms: val
                    .get("interactiveMs")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(round_3),
                settled: val.get("settled").and_then(Value::as_bool).unwrap_or(false),
                long_tasks: val
                    .get("longTasks")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(0),
            });
        }
    }

    if let Ok(frozen) = cdp
        .eval(
            &sid,
            "document.querySelectorAll('[data-view-state=\"warm-frozen\"]').length",
            false,
        )
        .await
    {
        out.warm_frozen_views = frozen.as_u64().and_then(|n| usize::try_from(n).ok());
    }

    let _ = cdp
        .call(
            "Target.closeTarget",
            json!({ "targetId": target_id }),
            None,
            Duration::from_secs(1),
        )
        .await;
    Ok(())
}

async fn measure_load(
    cdp: &CdpClient,
    sid: &str,
    root_url: &str,
    reload: bool,
) -> Result<UiLoadSample, String> {
    if reload {
        let _ = cdp
            .eval(
                sid,
                "if (window.__impLatProbe) { window.__impLatProbe.stale = true; }",
                false,
            )
            .await;
        cdp.clear_sw_responses(sid);
        cdp.call(
            "Page.reload",
            json!({ "ignoreCache": false }),
            Some(sid),
            CDP_CALL_TIMEOUT,
        )
        .await?;
    } else {
        cdp.clear_sw_responses(sid);
        cdp.call(
            "Page.navigate",
            json!({ "url": root_url }),
            Some(sid),
            CDP_CALL_TIMEOUT,
        )
        .await?;
    }

    let deadline = Instant::now() + LOAD_WAIT_MAX;
    let mut last = Value::Null;
    let mut interactive_at: Option<Instant> = None;
    let msg_grace = if reload {
        Duration::from_secs(0)
    } else {
        Duration::from_secs(8)
    };
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(120)).await;
        if let Ok(val) = cdp
            .eval(
                sid,
                "(window.__impLatProbe && !window.__impLatProbe.stale && location.href !== 'about:blank') ? window.__impLatProbe.snapshot() : null",
                false,
            )
            .await
        {
            if val.is_object() {
                let interactive_done = val.get("loaded").and_then(Value::as_bool) == Some(true)
                    && val.get("interactiveMs").and_then(Value::as_f64).is_some();
                let has_fcp = val.get("fcpMs").and_then(Value::as_f64).is_some();
                let has_first_msg = val.get("firstMsgMs").and_then(Value::as_f64).is_some();
                let feed_empty = val.get("feedEmpty").and_then(Value::as_bool) == Some(true);
                last = val;
                if interactive_done {
                    let since = *interactive_at.get_or_insert_with(Instant::now);
                    let elapsed = since.elapsed();
                    let fcp_ready = has_fcp || elapsed >= Duration::from_millis(250);
                    let msg_ready = has_first_msg
                        || elapsed >= msg_grace
                        || (feed_empty && elapsed >= Duration::from_secs(3));
                    if fcp_ready && msg_ready {
                        break;
                    }
                }
            }
        }
    }

    let opt_f64 = |k: &str| {
        last.get(k)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(round_3)
    };
    let opt_usize = |k: &str| {
        last.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0)
    };
    let fcp_ms = opt_f64("fcpMs");
    let ttfe_ms = fcp_ms
        .or_else(|| opt_f64("rootChildPaintMs"))
        .or_else(|| opt_f64("chromePaintMs"));
    let render_blocking_resources = opt_usize("renderBlocking");
    let rb_entries: Vec<(String, String)> = last
        .get("renderBlockingEntries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let path = item.get("path").and_then(Value::as_str)?;
                    let initiator = item
                        .get("initiator")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    Some((path.to_string(), initiator.to_string()))
                })
                .take(32)
                .collect()
        })
        .unwrap_or_default();
    let rb_refs: Vec<(&str, &str)> = rb_entries
        .iter()
        .map(|(p, i)| (p.as_str(), i.as_str()))
        .collect();
    let (canonical_css, unexpected_rb) = classify_render_blocking_resources(&rb_refs);
    let mut blocking_urls: Vec<String> = unexpected_rb
        .into_iter()
        .take(8)
        .map(|p| format!("rb:{p}"))
        .collect();
    if let Some(arr) = last.get("prePaintApiUrls").and_then(Value::as_array) {
        for u in arr.iter().filter_map(Value::as_str) {
            if blocking_urls.len() >= 8 {
                break;
            }
            blocking_urls.push(u.to_string());
        }
    }

    let opt_u64 = |k: &str| last.get(k).and_then(Value::as_u64);
    let sw_compressed_lengths = cdp.snapshot_sw_responses(sid);
    let js_wire_bytes = reconcile_snapshot_js_wire_bytes(&last, &sw_compressed_lengths);
    Ok(UiLoadSample {
        ttfb_ms: opt_f64("ttfbMs"),
        fcp_ms,
        ttfe_ms,
        interactive_ms: opt_f64("interactiveMs").or_else(|| opt_f64("chromePaintMs")),
        first_msg_ms: opt_f64("firstMsgMs"),
        js_wire_bytes,
        api_wire_bytes: opt_u64("apiWireBytes"),
        render_blocking_resources,
        critical_css_bundles: Some(canonical_css.min(render_blocking_resources)),
        pre_paint_api_awaits: opt_usize("prePaintApiAwaits"),
        pre_paint_long_tasks: opt_usize("prePaintLongTasks"),
        pre_paint_long_task_ms: opt_f64("prePaintLongTaskMs").unwrap_or(0.0),
        blocking_urls,
    })
}

/// In-page instrumentation injected prior to document execution.
/// Avoids layout-reading APIs inside `MutationObserver` so it never induces forced reflows.
const INIT_PROBE_JS: &str = r#"
(() => {
  try { performance.setResourceTimingBufferSize?.(2000); } catch {}
  const S = { m: {}, lts: [], loaded: false };
  const mark = (k) => { if (!(k in S.m)) S.m[k] = performance.now(); };
  const mark2raf = (k) => {
    requestAnimationFrame(() => requestAnimationFrame(() => mark(k)));
  };
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        if (e.name === 'first-contentful-paint') S.m.fcp = e.startTime;
      }
    }).observe({ type: 'paint', buffered: true });
  } catch {}
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        S.lts.push({ s: e.startTime, d: e.duration });
      }
    }).observe({ type: 'longtask', buffered: true });
  } catch {}
  window.addEventListener('load', () => { S.loaded = true; mark('load'); });

  let queued = false;
  const check = () => {
    const root = document.getElementById('imp-root');
    if (!root) return;
    if (!('rootChildDom' in S.m) && root.firstElementChild) {
      mark('rootChildDom');
      mark2raf('rootChildPaint');
    }
    if (!('chromeDom' in S.m)) {
      const nav = root.querySelector('nav.imp-wb-nav, [data-slot="rail"]');
      const top = root.querySelector('.imp-wb-topbar, [data-slot="topbar"]');
      if (nav && top) { mark('chromeDom'); mark2raf('chromePaint'); }
    }
    if (!('interactiveDom' in S.m) && window.__impWorkbench && root.querySelector('button[data-slot-id]')) {
      mark('interactiveDom');
      mark2raf('interactivePaint');
    }
    if (!('firstMsgDom' in S.m) && root.querySelector('[data-widget="swarm.feed"] imp-message')) {
      mark('firstMsgDom');
      mark2raf('firstMsgPaint');
    }
  };
  new MutationObserver(() => {
    if (!queued) { queued = true; queueMicrotask(() => { queued = false; check(); }); }
  }).observe(document, { childList: true, subtree: true });

  const isVis = (e) => !!(e && !e.hidden && !e.closest('[hidden]') && e.offsetWidth > 0 && e.offsetHeight > 0);
  const paneInfo = () => {
    const shell = document.querySelector('imp-shell');
    const view = shell ? (shell.dataset.view || '') : '';
    const panes = [...document.querySelectorAll('imp-pane[data-page-role="primary"], [data-slot="main"] > .imp-wb-page-pane, imp-pane.imp-wb-page-pane, [data-slot="main"] > imp-pane')];
    const vis = panes.find(isVis);
    if (!vis) return { view, ready: false };
    const txt = (vis.textContent || '').trim();
    const skel = [...vis.querySelectorAll('imp-skeleton, [class*="skeleton"]')].some(isVis);
    const loading = /^loading\b/i.test(txt) && txt.length < 60;
    return { view, ready: !skel && !loading && (vis.querySelectorAll('*').length >= 4 || txt.length >= 8) };
  };
  const shortUrl = (u) => { try { const x = new URL(u); return x.origin === location.origin ? x.pathname : x.origin + x.pathname; } catch { return String(u).slice(0, 80); } };
  const wait2raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(performance.now()))));
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  const snapshot = () => {
    check();
    const nav = performance.getEntriesByType('navigation')[0];
    const ttfbMs = nav ? nav.responseStart : null;
    const fcpEntry = performance.getEntriesByType('paint').find((e) => e.name === 'first-contentful-paint');
    const fcpMs = S.m.fcp ?? (fcpEntry ? fcpEntry.startTime : null);
    const ttfe = fcpMs ?? S.m.rootChildPaint ?? S.m.chromePaint ?? null;
    const interactiveMs = S.m.interactivePaint ?? S.m.chromePaint ?? null;
    let renderBlocking = 0;
    let prePaintApiAwaits = 0;
    let jsWireBytes = 0;
    let apiWireBytes = 0;
    const swJsEntries = [];
    const renderBlockingEntries = [];
    const prePaintApiUrls = [];
    for (const r of performance.getEntriesByType('resource')) {
      const p = shortUrl(r.name);
      const wire = Math.round(r.encodedBodySize || r.transferSize || 0);
      if (r.initiatorType === 'script' || p.endsWith('.js') || p.endsWith('.mjs')) {
        jsWireBytes += wire;
        if (
          swJsEntries.length < 256 &&
          r.workerStart > 0 &&
          r.transferSize === 0 &&
          r.encodedBodySize > 0 &&
          r.encodedBodySize === r.decodedBodySize
        ) {
          swJsEntries.push({ url: r.name, enc: Math.round(r.encodedBodySize) });
        }
      }
      if (r.renderBlockingStatus === 'blocking') {
        renderBlocking++;
        if (renderBlockingEntries.length < 32) {
          renderBlockingEntries.push({ path: p, initiator: String(r.initiatorType || '') });
        }
      }
      if (r.initiatorType === 'fetch' || r.initiatorType === 'xmlhttprequest') {
        const apiPath = p.startsWith('/api/')
          ? p
          : (/^\/stores\/[A-Za-z0-9_-]+\/api\//.test(p) ? p.slice(p.indexOf('/api/')) : null);
        if (apiPath && apiPath !== '/api/events' && apiPath !== '/api/v1/events' && apiPath !== '/api/v1/traces/stream') {
          apiWireBytes += wire;
          if (ttfe !== null && r.responseEnd > 0 && r.responseEnd <= ttfe) {
            prePaintApiAwaits++;
            if (prePaintApiUrls.length < 8) prePaintApiUrls.push('api:' + p);
          }
        }
      }
    }
    const sc = document.querySelector('[data-widget="swarm.feed"] imp-state-card:not([hidden])');
    const scTxt = sc ? (sc.textContent || '').trim() : '';
    const feedEmpty = Boolean(scTxt.length > 0 && !/^loading\b/i.test(scTxt));
    const ltCutoff = interactiveMs ?? ttfe ?? performance.now();
    let prePaintLongTasks = 0;
    let prePaintLongTaskMs = 0;
    for (const lt of S.lts) {
      if (lt.s <= ltCutoff && lt.d > 50) { prePaintLongTasks++; prePaintLongTaskMs += lt.d; }
    }
    return {
      loaded: S.loaded,
      ttfbMs,
      fcpMs,
      rootChildPaintMs: S.m.rootChildPaint ?? null,
      chromePaintMs: S.m.chromePaint ?? null,
      interactiveMs,
      firstMsgMs: S.m.firstMsgPaint ?? null,
      feedEmpty,
      jsWireBytes,
      swJsEntries,
      apiWireBytes,
      renderBlocking,
      renderBlockingEntries,
      prePaintApiAwaits,
      prePaintApiUrls,
      prePaintLongTasks,
      prePaintLongTaskMs,
    };
  };

  const navSlot = (slot) => {
    const b = document.querySelector(`button[data-slot-id="${CSS.escape(slot)}"]`);
    if (isVis(b)) { b.click(); return true; }
    const wb = window.__impWorkbench;
    if (wb && typeof wb.navigateView === 'function') {
      const before = document.querySelector('imp-shell')?.dataset.view || '';
      wb.navigateView(slot);
      const after = document.querySelector('imp-shell')?.dataset.view || '';
      return after === slot || (b !== null && after !== before);
    }
    return false;
  };

  const runTimed = async (act, readyFn, maxMs, cleanup) => {
    const ltStart = S.lts.length;
    const t0 = performance.now();
    if (!act()) return { ok: false, reason: 'unmounted' };
    const tPaint = await wait2raf();
    const firstPaintMs = Math.max(0, tPaint - t0);
    let settled = false;
    let interactiveMs = null;
    const deadline = t0 + maxMs;
    while (performance.now() < deadline) {
      if (readyFn()) { settled = true; interactiveMs = Math.max(0, performance.now() - t0); break; }
      await sleep(25);
    }
    const longTasks = S.lts.slice(ltStart).filter((x) => x.d > 50).length;
    if (cleanup) { try { await cleanup(); } catch {} }
    return { ok: true, firstPaintMs, interactiveMs, settled, longTasks };
  };

  const transition = async (view, maxMs) => {
    const wb = window.__impWorkbench;
    if (!wb && !document.querySelector('imp-shell')) return { ok: false, reason: 'shell not mounted' };

    if (view === 'thread') {
      if (paneInfo().view !== 'chat') { navSlot('chat'); await wait2raf(); await sleep(80); }
      const rbs = [...document.querySelectorAll('[data-widget="swarm.feed"] [data-action="open-replies"], [data-widget="swarm.feed"] [data-reply-count]')].filter(isVis);
      const msg = rbs[0] || [...document.querySelectorAll('[data-widget="swarm.feed"] imp-message')].find(isVis);
      if (!msg) return { ok: false, reason: 'no visible feed message/thread' };
      const target = rbs[0] ? msg : (msg.querySelector('[data-action="open-thread"], [data-action="reply"], [data-part="body"], imp-markdown') || msg);
      return runTimed(
        () => { target.click(); return true; },
        () => {
          const tp = [...document.querySelectorAll('[data-widget="swarm.thread"], imp-pane[data-page-role="detail"]')].find(isVis);
          return !!(tp && tp.querySelectorAll('imp-message').length >= 1);
        },
        maxMs,
        async () => { wb?.closeThread?.(); await wait2raf(); }
      );
    }

    if (view === 'channels') {
      if (paneInfo().view !== 'chat') { navSlot('chat'); await wait2raf(); await sleep(80); }
      if (!isVis(document.querySelector('.swarm-channel-row'))) {
        document.querySelector('[data-focus-key="swarm-channel-trigger"]')?.click();
        await sleep(80);
      }
      const rows = [...document.querySelectorAll('.swarm-channel-row, .swarm-channel-item button, [data-channel]')].filter(isVis);
      const curLabel = (document.querySelector('[data-focus-key="swarm-channel-unread"]')?.textContent || '').trim();
      const alt = rows.find((e) => {
        const ch = (e.dataset.channel || e.textContent || '').trim();
        return ch && ch !== curLabel && e.getAttribute('aria-current') !== 'true' && e.dataset.active !== 'true';
      });
      if (!alt) return { ok: false, reason: 'no alternate channel visible' };
      const orig = curLabel;
      return runTimed(
        () => { (alt.querySelector('button') || alt).click(); return true; },
        () => paneInfo().ready,
        maxMs,
        async () => {
          if (orig && wb && typeof wb.setParams === 'function') {
            wb.setParams({ view: 'chat', channel: orig });
            await wait2raf();
          }
        }
      );
    }

    if (view === 'board') {
      if (document.querySelector('button[data-slot-id="board"]')) {
        return runTimed(() => navSlot('board'), () => { const p = paneInfo(); return p.view === 'board' && p.ready; }, maxMs);
      }
      if (paneInfo().view !== 'tasks') { navSlot('tasks'); await wait2raf(); await sleep(60); }
      const toggle = [...document.querySelectorAll('[data-view-mode="board"], [data-mode="board"], [data-layout="board"]')].find(isVis);
      if (!toggle) return { ok: false, reason: 'unmounted (tasks uses unified tasks.board slot)' };
      return runTimed(() => { toggle.click(); return true; }, () => paneInfo().ready, maxMs);
    }

    if (view === 'chat' && paneInfo().view === 'chat') {
      // Navigate away first so `chat` measures a real transition rather than a no-op click.
      const other = ['settings', 'tasks'].find((s) => isVis(document.querySelector(`button[data-slot-id="${s}"]`)));
      if (other) { navSlot(other); await wait2raf(); }
    }

    const res = await runTimed(
      () => navSlot(view),
      () => { const p = paneInfo(); return p.view === view && p.ready; },
      maxMs
    );
    if (res.ok && paneInfo().view !== view) {
      return { ok: false, reason: 'unmounted' };
    }
    return res;
  };

  window.__impLatProbe = { snapshot, transition };
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cdp_ndjson_blocks_mutations_and_recovers_after_oversized_frame() {
        let max_bytes = 512;
        let (client_w, server_r) = tokio::io::duplex(4096);
        let (mut server_w, client_r) = tokio::io::duplex(4096);
        let blocked = Arc::new(AtomicUsize::new(0));
        let cdp = CdpClient::from_io(
            BufReader::new(client_r),
            client_w,
            Arc::clone(&blocked),
            None,
            max_bytes,
        );

        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_r);
            let mut seen_fetch: Vec<(String, String)> = Vec::new();
            while let Ok(Some(line)) = read_bounded_ndjson_line(&mut reader, 4096).await {
                let msg: Value = serde_json::from_str(&line).expect("json frame");
                let method = msg["method"].as_str().unwrap_or("");
                match method {
                    "Runtime.evaluate" => {
                        let id = msg["id"].as_u64().expect("id");
                        // Emit an oversized line first; reader must drop it in O(1) memory and
                        // still deliver the next valid response without desyncing.
                        let huge = format!("{{\"junk\":\"{}\"}}\n", "x".repeat(max_bytes * 3));
                        server_w.write_all(huge.as_bytes()).await.expect("write huge");
                        let reply = json!({
                            "id": id,
                            "result": { "result": { "value": { "ok": true, "n": 42 } } }
                        });
                        server_w
                            .write_all(format!("{reply}\n").as_bytes())
                            .await
                            .expect("write reply");
                        server_w.flush().await.expect("flush");
                    }
                    "Target.triggerFetchBatch" => {
                        let id = msg["id"].as_u64().expect("id");
                        for (rid, m, u) in [
                            ("r1", "GET", "http://127.0.0.1:7701/api/state"),
                            ("r2", "POST", "http://127.0.0.1:7701/api/read"),
                            ("r3", "POST", "http://127.0.0.1:7701/stores/default/api/v1/read"),
                            ("r4", "POST", "http://127.0.0.1:7701/stores/default/api/v1/table_revs"),
                            ("r5", "POST", "http://127.0.0.1:7701/stores/default/api/v1/query"),
                            ("r6", "POST", "http://127.0.0.1:7701/stores/default/api/v1/commit"),
                            ("r7", "DELETE", "http://127.0.0.1:7701/api/tasks/1"),
                            ("r8", "", "http://127.0.0.1:7701/api/state"),
                        ] {
                            let ev = json!({
                                "method": "Fetch.requestPaused",
                                "sessionId": "s1",
                                "params": {
                                    "requestId": rid,
                                    "request": { "method": m, "url": u }
                                }
                            });
                            server_w
                                .write_all(format!("{ev}\n").as_bytes())
                                .await
                                .expect("write ev");
                        }
                        let reply = json!({ "id": id, "result": {} });
                        server_w
                            .write_all(format!("{reply}\n").as_bytes())
                            .await
                            .expect("write reply");
                        server_w.flush().await.expect("flush");
                    }
                    "Fetch.continueRequest" | "Fetch.fulfillRequest" => {
                        let rid = msg["params"]["requestId"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        seen_fetch.push((rid, method.to_string()));
                        if seen_fetch.len() == 8 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            seen_fetch
        });

        let val = cdp.eval("s1", "1 + 41", false).await.expect("eval");
        assert_eq!(val, json!({ "ok": true, "n": 42 }));

        cdp.call(
            "Target.triggerFetchBatch",
            json!({}),
            Some("s1"),
            Duration::from_secs(2),
        )
        .await
        .expect("fetch batch");

        let seen = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("server join timeout")
            .expect("server join");
        assert_eq!(
            seen,
            vec![
                ("r1".to_string(), "Fetch.continueRequest".to_string()),
                ("r2".to_string(), "Fetch.continueRequest".to_string()),
                ("r3".to_string(), "Fetch.continueRequest".to_string()),
                ("r4".to_string(), "Fetch.continueRequest".to_string()),
                ("r5".to_string(), "Fetch.continueRequest".to_string()),
                ("r6".to_string(), "Fetch.fulfillRequest".to_string()),
                ("r7".to_string(), "Fetch.fulfillRequest".to_string()),
                ("r8".to_string(), "Fetch.fulfillRequest".to_string()),
            ]
        );
        assert_eq!(blocked.load(Ordering::Relaxed), 3);

        // Server closed its write half -> pending calls fail cleanly instead of hanging.
        let closed_err = cdp
            .call("Browser.getVersion", json!({}), None, Duration::from_secs(2))
            .await
            .expect_err("expected closed err");
        assert!(
            closed_err.contains("closed")
                || closed_err.contains("send failed")
                || closed_err.contains("dropped"),
            "unexpected error: {closed_err}"
        );
        cdp.shutdown().await;
    }

    #[tokio::test]
    async fn cdp_connect_validates_loopback_ws_url_and_skips_without_builtin_ws() {
        assert!(validate_loopback_devtools_ws_url("ws://127.0.0.1:9222/devtools/browser/abc").is_ok());
        for bad in [
            "ws://localhost:9222/devtools/browser/abc",
            "ws://192.0.2.1:9222/devtools/browser/abc",
            "wss://127.0.0.1:9222/devtools/browser/abc",
            "http://127.0.0.1:9222/devtools/browser/abc",
            "ws://127.0.0.1:0/devtools/browser/abc",
            "ws://127.0.0.1:9222/api/commit",
            "ws://127.0.0.1:9222/devtools/../api/commit",
            "ws://127.0.0.1:9222/devtools/browser/..",
            "ws://127.0.0.1:9222/devtools/browser/abc\n",
        ] {
            assert!(
                validate_loopback_devtools_ws_url(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }

        let dir = TempDir::new().expect("tempdir");
        let pid_file = dir.path().join("bridge.pid");
        let fake_node = dir.path().join("fake-node.sh");
        fs::write(
            &fake_node,
            format!(
                "#!/bin/sh\necho $$ > \"{}\"\nprintf '{{\"__imp_ws\":\"skip\",\"reason\":\"Node < 22\"}}\\n'\nsleep 30\n",
                pid_file.display()
            ),
        )
        .expect("write fake node");
        fs::set_permissions(&fake_node, fs::Permissions::from_mode(0o755)).expect("chmod");

        let err = match CdpClient::connect_with_node(
            &fake_node,
            "ws://127.0.0.1:9222/devtools/browser/test",
            Arc::new(AtomicUsize::new(0)),
        )
        .await
        {
            Ok(_) => panic!("expected TransportUnavailable"),
            Err(e) => e,
        };
        assert!(
            matches!(err, CdpSessionError::TransportUnavailable(ref r) if r.contains("Node < 22")),
            "unexpected error: {err:?}"
        );
        let pid: i32 = fs::read_to_string(&pid_file)
            .expect("read pid")
            .trim()
            .parse()
            .expect("parse pid");
        let alive = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
        assert!(!alive, "skip handshake must reap bridge process group (pid {pid})");
    }

    #[test]
    fn sw_compressed_content_length_validates_headers_status_and_source() {
        // Case-insensitive headers & supported compression codings (including comma-separated).
        for (enc_hdr, len_hdr, encoding, len_val, src) in [
            ("Content-Encoding", "Content-Length", "gzip", "10285", Some("network")),
            ("content-encoding", "content-length", "X-GZIP", "12097", Some("cache-storage")),
            ("CONTENT-ENCODING", "CONTENT-LENGTH", "br", "8301", Some("http-cache")),
            ("Content-Encoding", "content-length", "deflate", "4096", None),
            ("content-encoding", "Content-Length", "zstd", "2048", Some("network")),
            ("Content-Encoding", "Content-Length", "identity, GZIP", "5120", Some("network")),
            ("Content-Encoding", "Content-Length", " gzip , br ", "6144", Some("network")),
        ] {
            let mut resp = json!({
                "url": "http://127.0.0.1:7700/assets/chunk.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": {
                    enc_hdr: encoding,
                    len_hdr: len_val,
                }
            });
            if let Some(source) = src {
                resp["serviceWorkerResponseSource"] = Value::String(source.to_string());
            }
            let expected: u64 = len_val.parse().expect("valid u64");
            assert_eq!(
                extract_sw_compressed_content_length(&resp),
                Some(expected),
                "expected valid compressed length for encoding={encoding:?} src={src:?}"
            );
        }

        // Fail-closed rejections: non-SW, non-200, fallback-code, missing/identity/unknown
        // encoding, missing/chunked/zero/non-numeric/conflicting content-length.
        let rejected_cases = [
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": false,
                "headers": { "content-encoding": "gzip", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 206,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 304,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 404,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "serviceWorkerResponseSource": "fallback-code",
                "headers": { "content-encoding": "gzip", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "serviceWorkerResponseSource": "fallback-code",
                "headers": {}
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "identity", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "unknown-codec", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip, unknown-codec", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "transfer-encoding": "chunked", "content-length": "1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "content-length": "0" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "content-length": "abc" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "content-length": "+1000" }
            }),
            json!({
                "url": "http://127.0.0.1:7700/a.js",
                "status": 200,
                "fromServiceWorker": true,
                "headers": { "content-encoding": "gzip", "Content-Length": "1000", "content-length": "2000" }
            }),
        ];
        for case in &rejected_cases {
            assert_eq!(
                extract_sw_compressed_content_length(case),
                None,
                "expected None (fail closed) for {case}"
            );
        }
    }

    #[test]
    fn reconcile_sw_js_wire_bytes_matches_live_total_and_clients_claim_parity() {
        let u_prov = "http://127.0.0.1:7700/assets/v1/provenance.js";
        let u_wait = "http://127.0.0.1:7700/assets/v1/waiting.js";
        let u_blk = "http://127.0.0.1:7700/assets/v1/task_blocker.js";
        let sw_lengths = BTreeMap::from([
            (u_prov.to_string(), 10_285),
            (u_wait.to_string(), 12_097),
            (u_blk.to_string(), 8_301),
        ]);

        // Cold load after `clients.claim()`: 9 direct (700,331 B) + 3 SW-decoded (79,597 B) = 779,928 B.
        let after_claim_snapshot = json!({
            "jsWireBytes": 779_928u64,
            "swJsEntries": [
                { "url": u_prov, "enc": 26_505u64 },
                { "url": u_wait, "enc": 30_715u64 },
                { "url": u_blk, "enc": 22_377u64 },
            ]
        });
        let reconciled_after =
            reconcile_snapshot_js_wire_bytes(&after_claim_snapshot, &sw_lengths)
                .expect("reconciled after claim");
        assert_eq!(reconciled_after, 731_014);
        assert_eq!(round_3(reconciled_after as f64 / 1024.0), 713.881);

        // Race variant where `provenance.js` finished directly before `clients.claim()` (10,285 B,
        // NOT in `swJsEntries`), even though `sw_lengths` contains an entry for `u_prov`.
        let before_claim_snapshot = json!({
            "jsWireBytes": 763_708u64,
            "swJsEntries": [
                { "url": u_wait, "enc": 30_715u64 },
                { "url": u_blk, "enc": 22_377u64 },
            ]
        });
        let reconciled_before =
            reconcile_snapshot_js_wire_bytes(&before_claim_snapshot, &sw_lengths)
                .expect("reconciled before claim");
        assert_eq!(reconciled_before, 731_014);
        assert_eq!(reconciled_before, reconciled_after);

        // Fail-closed guards: cl == 0, cl == enc, cl > enc, or missing URL leave raw enc intact.
        let edge_lengths = BTreeMap::from([
            ("http://127.0.0.1:7700/zero.js".to_string(), 0),
            ("http://127.0.0.1:7700/equal.js".to_string(), 5_000),
            ("http://127.0.0.1:7700/larger.js".to_string(), 6_000),
        ]);
        let edge_entries = vec![
            SwJsEntry { url: "http://127.0.0.1:7700/zero.js".to_string(), enc: 5_000 },
            SwJsEntry { url: "http://127.0.0.1:7700/equal.js".to_string(), enc: 5_000 },
            SwJsEntry { url: "http://127.0.0.1:7700/larger.js".to_string(), enc: 5_000 },
            SwJsEntry { url: "http://127.0.0.1:7700/missing.js".to_string(), enc: 5_000 },
        ];
        assert_eq!(
            reconcile_sw_js_wire_bytes(20_000, &edge_entries, &edge_lengths),
            20_000
        );

        // Bounded `swJsEntries` overflow (> 256): entries past 256 remain at raw `enc`, never 0.
        let mut many_entries = Vec::new();
        let mut many_lengths = BTreeMap::new();
        for i in 0..(MAX_SW_JS_ENTRIES + 4) {
            let url = format!("http://127.0.0.1:7700/chunk-{i}.js");
            many_entries.push(SwJsEntry { url: url.clone(), enc: 1_000 });
            many_lengths.insert(url, 400);
        }
        let raw_total = ((MAX_SW_JS_ENTRIES + 4) as u64) * 1_000;
        let expected_after_cap = raw_total - (MAX_SW_JS_ENTRIES as u64) * 600;
        assert_eq!(
            reconcile_sw_js_wire_bytes(raw_total, &many_entries, &many_lengths),
            expected_after_cap
        );
    }

    #[tokio::test]
    async fn cdp_duplex_captures_sw_responses_with_isolation_keys_reset_and_caps() {
        let max_bytes = 2048;
        let (client_w, server_r) = tokio::io::duplex(64 * 1024);
        let (mut server_w, client_r) = tokio::io::duplex(64 * 1024);
        let blocked = Arc::new(AtomicUsize::new(0));
        let cdp = CdpClient::from_io(
            BufReader::new(client_r),
            client_w,
            Arc::clone(&blocked),
            None,
            max_bytes,
        );

        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_r);
            let mut network_enable_params: Option<Value> = None;
            let mut saw_bypass_sw = false;
            while let Ok(Some(line)) = read_bounded_ndjson_line(&mut reader, 8192).await {
                let msg: Value = serde_json::from_str(&line).expect("json frame");
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg["id"].as_u64();
                match method {
                    "Network.enable" => {
                        network_enable_params = Some(msg["params"].clone());
                        let reply = json!({ "id": id.expect("id"), "result": {} });
                        server_w.write_all(format!("{reply}\n").as_bytes()).await.expect("write");
                        server_w.flush().await.expect("flush");
                    }
                    "Network.setBypassServiceWorker" => {
                        saw_bypass_sw = true;
                        let reply = json!({ "id": id.expect("id"), "result": {} });
                        server_w.write_all(format!("{reply}\n").as_bytes()).await.expect("write");
                        server_w.flush().await.expect("flush");
                    }
                    "Test.emitColdBatch" => {
                        let events = vec![
                            // Same-session distinct query strings and cross-origin URLs.
                            json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s1",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7700/a.js?v=1",
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "serviceWorkerResponseSource": "network",
                                    "headers": { "Content-Encoding": "gzip", "Content-Length": "1100" }
                                }}
                            }),
                            json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s1",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7700/a.js?v=2",
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "headers": { "content-encoding": "br", "content-length": "2200" }
                                }}
                            }),
                            json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s1",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7701/a.js?v=1",
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "headers": { "content-encoding": "gzip", "content-length": "3300" }
                                }}
                            }),
                            // Cross-session and missing-session events must never leak into s1.
                            json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s2",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7700/a.js?v=1",
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "headers": { "content-encoding": "gzip", "content-length": "99" }
                                }}
                            }),
                            json!({
                                "method": "Network.responseReceived",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7700/no-session.js",
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "headers": { "content-encoding": "gzip", "content-length": "88" }
                                }}
                            }),
                            // Repeat-URL overwrite: first valid compressed, later invalid SW response
                            // must remove prior entry so it fails closed to raw `enc`.
                            json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s1",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7700/stale.js",
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "headers": { "content-encoding": "gzip", "content-length": "500" }
                                }}
                            }),
                            json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s1",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7700/stale.js",
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "headers": { "content-encoding": "gzip" }
                                }}
                            }),
                            // Non-SW response for same URL must not overwrite or insert.
                            json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s1",
                                "params": { "response": {
                                    "url": "http://127.0.0.1:7700/direct.js",
                                    "status": 200,
                                    "fromServiceWorker": false,
                                    "headers": { "content-encoding": "gzip", "content-length": "400" }
                                }}
                            }),
                            // Mutation fetch event alongside Network events must still be blocked.
                            json!({
                                "method": "Fetch.requestPaused",
                                "sessionId": "s1",
                                "params": {
                                    "requestId": "m1",
                                    "request": { "method": "POST", "url": "http://127.0.0.1:7700/api/commit" }
                                }
                            }),
                        ];
                        for ev in events {
                            server_w.write_all(format!("{ev}\n").as_bytes()).await.expect("write ev");
                        }
                        let reply = json!({ "id": id.expect("id"), "result": {} });
                        server_w.write_all(format!("{reply}\n").as_bytes()).await.expect("write");
                        server_w.flush().await.expect("flush");
                    }
                    "Test.emitCapOverflow" => {
                        for i in 0..(MAX_SW_RESPONSE_ENTRIES + 8) {
                            let ev = json!({
                                "method": "Network.responseReceived",
                                "sessionId": "s1",
                                "params": { "response": {
                                    "url": format!("http://127.0.0.1:7700/cap-{i:04}.js"),
                                    "status": 200,
                                    "fromServiceWorker": true,
                                    "headers": { "content-encoding": "gzip", "content-length": "500" }
                                }}
                            });
                            server_w.write_all(format!("{ev}\n").as_bytes()).await.expect("write ev");
                        }
                        let reply = json!({ "id": id.expect("id"), "result": {} });
                        server_w.write_all(format!("{reply}\n").as_bytes()).await.expect("write");
                        server_w.flush().await.expect("flush");
                    }
                    "Fetch.fulfillRequest" => {}
                    "Test.done" => {
                        let reply = json!({ "id": id.expect("id"), "result": {} });
                        server_w.write_all(format!("{reply}\n").as_bytes()).await.expect("write");
                        server_w.flush().await.expect("flush");
                        break;
                    }
                    _ => {}
                }
            }
            (network_enable_params, saw_bypass_sw)
        });

        cdp.enable_page_network("s1").await.expect("enable network");
        cdp.call("Test.emitColdBatch", json!({}), Some("s1"), Duration::from_secs(2))
            .await
            .expect("cold batch");

        let s1 = cdp.snapshot_sw_responses("s1");
        assert_eq!(s1.get("http://127.0.0.1:7700/a.js?v=1"), Some(&1100));
        assert_eq!(s1.get("http://127.0.0.1:7700/a.js?v=2"), Some(&2200));
        assert_eq!(s1.get("http://127.0.0.1:7701/a.js?v=1"), Some(&3300));
        assert!(!s1.contains_key("http://127.0.0.1:7700/no-session.js"));
        assert!(
            !s1.contains_key("http://127.0.0.1:7700/stale.js"),
            "later invalid SW response must clear prior cached length"
        );
        assert!(!s1.contains_key("http://127.0.0.1:7700/direct.js"));

        let s2 = cdp.snapshot_sw_responses("s2");
        assert_eq!(s2.get("http://127.0.0.1:7700/a.js?v=1"), Some(&99));

        // Per-load reset on reload clears s1 without touching s2.
        cdp.clear_sw_responses("s1");
        assert!(cdp.snapshot_sw_responses("s1").is_empty());
        assert_eq!(
            cdp.snapshot_sw_responses("s2").get("http://127.0.0.1:7700/a.js?v=1"),
            Some(&99)
        );

        // Bounded map cap (<= 512): entries past cap stay at raw `enc` during reconciliation.
        cdp.call("Test.emitCapOverflow", json!({}), Some("s1"), Duration::from_secs(2))
            .await
            .expect("cap overflow");
        let capped = cdp.snapshot_sw_responses("s1");
        assert_eq!(capped.len(), MAX_SW_RESPONSE_ENTRIES);
        let overflow_url = format!(
            "http://127.0.0.1:7700/cap-{:04}.js",
            MAX_SW_RESPONSE_ENTRIES + 5
        );
        assert!(!capped.contains_key(&overflow_url));
        let reconciled_overflow = reconcile_sw_js_wire_bytes(
            2_000,
            &[SwJsEntry { url: overflow_url, enc: 2_000 }],
            &capped,
        );
        assert_eq!(reconciled_overflow, 2_000);

        cdp.call("Test.done", json!({}), Some("s1"), Duration::from_secs(2))
            .await
            .expect("done");
        let (enable_params, saw_bypass_sw) = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("server timeout")
            .expect("server join");
        assert_eq!(
            enable_params,
            Some(json!({
                "maxTotalBufferSize": 0,
                "maxResourceBufferSize": 0,
                "maxPostDataSize": 0,
            }))
        );
        assert!(!saw_bypass_sw);
        assert_eq!(blocked.load(Ordering::Relaxed), 1);
        cdp.shutdown().await;
    }

    #[test]
    fn init_probe_js_api_classification_covers_stores_and_sse() {
        assert!(INIT_PROBE_JS.contains(r"/^\/stores\/[A-Za-z0-9_-]+\/api\//"));
        for excluded in ["/api/events", "/api/v1/events", "/api/v1/traces/stream"] {
            assert!(INIT_PROBE_JS.contains(excluded), "missing SSE exclusion {excluded}");
        }
    }
}
