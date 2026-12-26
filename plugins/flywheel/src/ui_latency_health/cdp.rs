//! Read-only HTTP + headless Chromium CDP probe for [`super::evaluate_ui_latency_health`].
//!
//! Uses `reqwest` for HTTP, `impromptu_core::child::ChildProcessGroup` (`kill_on_drop = true`) for
//! PGID-isolated Chromium lifecycle + `tempfile::TempDir` profile cleanup, and `tokio-tungstenite`
//! for CDP JSON-RPC (zero raw TCP sockets, zero external Node/Python runtime dependencies).

use super::{UiLatencyAuditOptions, UiLatencyProbeResult, UiLoadSample, UiViewTransitionSample};
use crate::health::budgets::round_3;
use futures_util::{SinkExt, StreamExt};
use impromptu_core::child::{scrub_std_child_env, ChildProcessGroup, ChildStdio};
use impromptu_core::lock_or_recover;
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
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::protocol::{Message as WsMessage, WebSocketConfig};
use tokio_util::sync::CancellationToken;

const MAX_CDP_WS_BYTES: usize = 16 * 1024 * 1024;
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
/// Only `GET`, `HEAD`, `OPTIONS`, and `POST /api/read` are permitted through; every other method
/// or `POST` endpoint is fulfilled locally with `200 {}` so the probe never mutates the Store.
pub fn is_readonly_api_request(method: &str, url: &str) -> bool {
    let m = method.trim();
    if m.eq_ignore_ascii_case("GET")
        || m.eq_ignore_ascii_case("HEAD")
        || m.eq_ignore_ascii_case("OPTIONS")
    {
        return true;
    }
    if m.eq_ignore_ascii_case("POST") {
        if let Ok(parsed) = reqwest::Url::parse(url) {
            return parsed.path() == "/api/read";
        }
    }
    false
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
        Ok(Err(e)) => result.probe_error = Some(e),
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

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

fn discover_chromium_bin() -> Option<PathBuf> {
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
struct ManagedChrome {
    ws_url: String,
    child: Option<ChildProcessGroup>,
    temp_profile: Option<TempDir>,
}

impl ManagedChrome {
    async fn launch(bin: &Path, timeout: Duration) -> Result<Self, String> {
        let temp_profile = tempfile::Builder::new()
            .prefix("imp-ui-latency-")
            .tempdir()
            .map_err(|e| format!("create temp Chromium profile: {e}"))?;
        let _ = fs::set_permissions(temp_profile.path(), fs::Permissions::from_mode(0o700));
        let active_port = temp_profile.path().join("DevToolsActivePort");

        let mut cmd = Command::new(bin);
        scrub_std_child_env(&mut cmd, &[]);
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
        cmd.arg(format!("--user-data-dir={}", temp_profile.path().display()));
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
            temp_profile: Some(temp_profile),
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

    async fn shutdown(&mut self) {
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

type PendingMap = BTreeMap<u64, oneshot::Sender<Result<Value, String>>>;

struct CdpInner {
    next_id: AtomicU64,
    tx: mpsc::Sender<WsMessage>,
    pending: Mutex<PendingMap>,
    stop: CancellationToken,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for CdpInner {
    fn drop(&mut self) {
        self.stop.cancel();
        for t in lock_or_recover(&self.tasks).drain(..) {
            t.abort();
        }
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
    async fn connect(ws_url: &str, blocked: Arc<AtomicUsize>) -> Result<Self, String> {
        let cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_CDP_WS_BYTES))
            .max_frame_size(Some(MAX_CDP_WS_BYTES));
        let (ws, _) = tokio::time::timeout(
            CDP_CALL_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(ws_url, Some(cfg), true),
        )
        .await
        .map_err(|_| "CDP WebSocket connect timed out".to_string())?
        .map_err(|e| format!("CDP WebSocket connect failed: {e}"))?;

        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::channel::<WsMessage>(OUTBOUND_CAP);
        let (fetch_tx, mut fetch_rx) = mpsc::channel::<(Option<String>, Value)>(EVENT_CAP);
        let stop = CancellationToken::new();
        let inner = Arc::new(CdpInner {
            next_id: AtomicU64::new(1),
            tx,
            pending: Mutex::new(BTreeMap::new()),
            stop: stop.clone(),
            tasks: Mutex::new(Vec::new()),
        });

        let write_stop = stop.clone();
        let writer = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = write_stop.cancelled() => break,
                    msg = rx.recv() => {
                        let Some(msg) = msg else { break };
                        if sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let read_inner = Arc::clone(&inner);
        let reader = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = read_inner.stop.cancelled() => break,
                    frame = stream.next() => {
                        let Some(Ok(msg)) = frame else { break };
                        let WsMessage::Text(txt) = msg else { continue };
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
                        }
                    }
                }
            }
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
                        let msg = WsMessage::Text(frame.to_string().into());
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

        lock_or_recover(&inner.tasks).extend([writer, reader, guard]);
        Ok(Self { inner })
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
        let mut frame = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            frame["sessionId"] = Value::String(sid.to_string());
        }
        if self
            .inner
            .tx
            .send(WsMessage::Text(frame.to_string().into()))
            .await
            .is_err()
        {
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

    fn close_tasks(&self) {
        self.inner.stop.cancel();
        for t in lock_or_recover(&self.inner.tasks).drain(..) {
            t.abort();
        }
    }
}

async fn run_cdp_session(
    ws_url: &str,
    base_url: &str,
    opts: &UiLatencyAuditOptions,
    blocked: Arc<AtomicUsize>,
    out: &mut UiLatencyProbeResult,
) -> Result<(), String> {
    let cdp = CdpClient::connect(ws_url, blocked).await?;
    let res = run_cdp_steps(&cdp, base_url, opts, out).await;
    let _ = cdp
        .call("Browser.close", json!({}), None, Duration::from_millis(500))
        .await;
    cdp.close_tasks();
    res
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
        cdp.call(
            "Page.reload",
            json!({ "ignoreCache": false }),
            Some(sid),
            CDP_CALL_TIMEOUT,
        )
        .await?;
    } else {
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
    let blocking_urls = last
        .get("blockingUrls")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .take(8)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let opt_u64 = |k: &str| last.get(k).and_then(Value::as_u64);
    Ok(UiLoadSample {
        ttfb_ms: opt_f64("ttfbMs"),
        fcp_ms,
        ttfe_ms,
        interactive_ms: opt_f64("interactiveMs").or_else(|| opt_f64("chromePaintMs")),
        first_msg_ms: opt_f64("firstMsgMs"),
        js_wire_bytes: opt_u64("jsWireBytes"),
        api_wire_bytes: opt_u64("apiWireBytes"),
        render_blocking_resources: opt_usize("renderBlocking"),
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
  const shortUrl = (u) => { try { return new URL(u).pathname; } catch { return String(u).slice(0, 80); } };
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
    const blockingUrls = [];
    for (const r of performance.getEntriesByType('resource')) {
      const p = shortUrl(r.name);
      const wire = Math.round(r.encodedBodySize || r.transferSize || 0);
      if (r.initiatorType === 'script' || p.endsWith('.js') || p.endsWith('.mjs')) {
        jsWireBytes += wire;
      }
      if (r.renderBlockingStatus === 'blocking') {
        renderBlocking++;
        if (blockingUrls.length < 8) blockingUrls.push('rb:' + p);
      }
      if (r.initiatorType === 'fetch' || r.initiatorType === 'xmlhttprequest') {
        if (p.startsWith('/api/') && p !== '/api/events') {
          apiWireBytes += wire;
        }
        if (ttfe !== null && p.startsWith('/api/') && r.responseEnd > 0 && r.responseEnd <= ttfe) {
          prePaintApiAwaits++;
          if (blockingUrls.length < 8) blockingUrls.push('api:' + p);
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
      apiWireBytes,
      renderBlocking,
      prePaintApiAwaits,
      prePaintLongTasks,
      prePaintLongTaskMs,
      blockingUrls,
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
