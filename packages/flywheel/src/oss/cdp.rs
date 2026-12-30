//! Headless Chromium CDP probe for `impromptu-flywheel oss`.
//!
//! Reuses [`crate::ui_latency_health::cdp`] for Chromium discovery, PGID-isolated persistent
//! profile launch, and Node.js (>= 22) resolution. Drives CDP over a PGID-isolated Node.js
//! built-in `WebSocket` subprocess (zero extra crate dependencies, zero raw TCP sockets, zero
//! compile-time UI-asset inclusion macros) and evaluates every pass/fail assertion in Rust.

use crate::child::{run_command_pgid, CommandRunOutcome};
use crate::scrub_flywheel_child_env;
use crate::ui_fast::resolve_node_bin;
use crate::ui_latency_health::cdp::{
    discover_chromium_bin, is_executable, probe_node_major_version, resolve_cdp_node_bin,
    validate_loopback_devtools_ws_url,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Resolved Chromium and Node.js (>= 22) executables for headless CDP checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserToolchain {
    pub(crate) chrome_bin: PathBuf,
    pub(crate) node_bin: PathBuf,
}

/// Operating mode for a single headless CDP probe invocation against a persistent browser profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserProbeMode {
    /// Fresh bring-up: load `/`, visit Brief, Tasks, Swarm (`agents`), and Settings -> Providers,
    /// toggle one provider, capture screenshots, and reload to verify persistence.
    Fresh,
    /// Post-restart, post-upgrade, or post-rollback: reload the existing tab with persistent
    /// cookies and Service Worker, verify `/`, and verify the toggled provider state survived.
    VerifyReload,
}

/// Input payload serialized over stdin to the Node.js CDP probe subprocess.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct BrowserProbeRequest {
    pub(crate) ws_url: String,
    pub(crate) base_url: String,
    pub(crate) mode: BrowserProbeMode,
    pub(crate) phase_label: String,
    pub(crate) screenshot_dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) toggled_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) expected_enabled: Option<bool>,
    pub(crate) timeout_ms: u64,
}

/// Single HTTP `>= 400` response captured via CDP `Network.responseReceived`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpErrorEntry {
    pub status: u16,
    pub url: String,
    pub resource_type: String,
}

/// Outcome of visiting or reloading one Web UI surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceCheck {
    pub id: String,
    pub path: String,
    pub ok: bool,
    pub text_len: usize,
    pub reconnecting: bool,
    pub auth_gate: bool,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Provider card state observed in Settings -> Providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCardState {
    pub id: String,
    pub enabled: bool,
}

/// Metadata for a PNG screenshot written by the CDP probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotArtifact {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
}

/// Raw structured output emitted by the Node.js CDP probe and evaluated in Rust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProbeReport {
    pub mode: BrowserProbeMode,
    pub phase_label: String,
    #[serde(default)]
    pub passed: bool,
    pub reused_existing_tab: bool,
    pub cookie_count: usize,
    pub http_error_count: usize,
    pub http_401_count: usize,
    pub http_errors: Vec<HttpErrorEntry>,
    pub console_error_count: usize,
    pub console_errors: Vec<String>,
    pub page_error_count: usize,
    pub page_errors: Vec<String>,
    pub sw_error_count: usize,
    pub sw_errors: Vec<String>,
    pub reconnecting_hits: Vec<String>,
    pub auth_gate_hits: Vec<String>,
    pub surfaces: Vec<SurfaceCheck>,
    pub providers_seen: Vec<ProviderCardState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggled_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_persisted_after_reload: Option<bool>,
    pub screenshots: Vec<ScreenshotArtifact>,
    pub probe_errors: Vec<String>,
    pub notes: Vec<String>,
    #[serde(default)]
    pub failures: Vec<String>,
}

/// Resolves Chromium and Node.js (>= 22), failing closed when either executable is missing.
pub(crate) fn resolve_browser_toolchain(
    explicit_chrome: Option<&Path>,
) -> Result<BrowserToolchain, String> {
    let chrome_bin = match explicit_chrome {
        Some(path) => {
            if !is_executable(path) {
                return Err(format!(
                    "configured --chrome binary is missing or not executable: {}",
                    path.display()
                ));
            }
            path.to_path_buf()
        }
        None => discover_chromium_bin().ok_or_else(|| {
            "no Chromium/Chrome binary found (pass --chrome <PATH> or --skip-browser)".to_string()
        })?,
    };

    let node_bin = match std::env::var_os("NODE_BIN").filter(|v| !v.is_empty()) {
        Some(raw) => {
            let resolved = resolve_node_bin(Some(Path::new(&raw)))?;
            match probe_node_major_version(&resolved) {
                Some(major) if major >= 22 => resolved,
                Some(major) => {
                    return Err(format!(
                        "configured NODE_BIN '{}' is Node.js v{major} (requires Node.js >= 22)",
                        resolved.display()
                    ));
                }
                None => {
                    return Err(format!(
                        "could not determine Node.js version for NODE_BIN '{}' (requires Node.js >= 22)",
                        resolved.display()
                    ));
                }
            }
        }
        None => resolve_cdp_node_bin().map_err(|e| {
            format!("{e} (set NODE_BIN to a Node.js >= 22 binary or pass --skip-browser)")
        })?,
    };

    Ok(BrowserToolchain { chrome_bin, node_bin })
}

/// Evaluates all fail-closed browser assertions for a [`BrowserProbeReport`].
pub fn evaluate_browser_probe(
    report: &BrowserProbeReport,
    expected_provider: Option<(&str, bool)>,
) -> Vec<String> {
    let mut failures = Vec::new();
    let phase = &report.phase_label;

    let http_total = report.http_error_count.max(report.http_errors.len());
    let http_401 = report
        .http_401_count
        .max(report.http_errors.iter().filter(|e| e.status == 401).count());
    if http_401 > 0 {
        failures.push(format!("[{phase}] observed {http_401} HTTP 401 response(s)"));
    }
    if http_total > 0 {
        let sample = report
            .http_errors
            .iter()
            .take(5)
            .map(|e| format!("{} {} ({})", e.status, e.url, e.resource_type))
            .collect::<Vec<_>>()
            .join(", ");
        failures.push(format!("[{phase}] observed {http_total} HTTP >= 400 response(s): {sample}"));
    }

    let sw_total = report.sw_error_count.max(report.sw_errors.len());
    if sw_total > 0 {
        let sample = report.sw_errors.iter().take(3).cloned().collect::<Vec<_>>().join(" | ");
        failures.push(format!("[{phase}] observed {sw_total} service worker error(s): {sample}"));
    }

    let page_total = report.page_error_count.max(report.page_errors.len());
    if page_total > 0 {
        let sample = report.page_errors.iter().take(3).cloned().collect::<Vec<_>>().join(" | ");
        failures.push(format!("[{phase}] observed {page_total} uncaught page error(s): {sample}"));
    }

    let console_total = report.console_error_count.max(report.console_errors.len());
    if console_total > 0 {
        let sample = report.console_errors.iter().take(3).cloned().collect::<Vec<_>>().join(" | ");
        failures.push(format!("[{phase}] observed {console_total} console error(s): {sample}"));
    }

    if !report.reconnecting_hits.is_empty() {
        failures.push(format!(
            "[{phase}] Reconnecting banner visible on: {}",
            report.reconnecting_hits.join(", ")
        ));
    }
    if !report.auth_gate_hits.is_empty() {
        failures.push(format!(
            "[{phase}] unexpected Sign-in / Pair auth gate visible on: {}",
            report.auth_gate_hits.join(", ")
        ));
    }

    if report.surfaces.is_empty() {
        failures.push(format!("[{phase}] zero Web UI surfaces were checked"));
    }
    for surface in &report.surfaces {
        if !surface.ok {
            let reason = surface.error.as_deref().unwrap_or("surface check failed");
            failures.push(format!("[{phase}] surface '{}' ({}): {reason}", surface.id, surface.path));
        }
    }

    if report.screenshots.is_empty() || report.screenshots.iter().any(|s| s.bytes == 0) {
        failures.push(format!("[{phase}] missing or empty CDP screenshot artifact"));
    }

    match report.mode {
        BrowserProbeMode::Fresh => {
            if report.providers_seen.is_empty() {
                failures.push(format!(
                    "[{phase}] Settings -> Providers rendered zero provider cards"
                ));
            }
            if report.toggled_provider.is_none() {
                failures.push(format!("[{phase}] did not toggle any provider in Settings"));
            }
            if report.provider_persisted_after_reload != Some(true) {
                failures.push(format!(
                    "[{phase}] provider toggle did not persist across reload (provider={:?}, expected={:?}, observed={:?})",
                    report.toggled_provider, report.expected_enabled, report.observed_enabled
                ));
            }
        }
        BrowserProbeMode::VerifyReload => {
            if let Some((provider, expected)) = expected_provider {
                if report.observed_enabled != Some(expected)
                    || report.provider_persisted_after_reload != Some(true)
                {
                    failures.push(format!(
                        "[{phase}] provider '{provider}' state did not survive (expected={expected}, observed={:?})",
                        report.observed_enabled
                    ));
                }
            }
        }
    }

    for err in &report.probe_errors {
        failures.push(format!("[{phase}] {err}"));
    }

    failures
}

/// Runs the Node.js CDP probe against a running [`crate::ui_latency_health::cdp::ManagedChrome`].
pub(crate) async fn run_browser_probe(
    node_bin: &Path,
    req: &BrowserProbeRequest,
    cancel: &CancellationToken,
) -> Result<BrowserProbeReport, String> {
    validate_loopback_devtools_ws_url(&req.ws_url)?;
    fs::create_dir_all(&req.screenshot_dir).map_err(|e| {
        format!("create screenshot dir '{}': {e}", req.screenshot_dir.display())
    })?;

    let payload = serde_json::to_vec(req)
        .map_err(|e| format!("serialize CDP probe request: {e}"))?;
    let mut cmd = Command::new(node_bin);
    scrub_flywheel_child_env(&mut cmd);
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
        cmd.env_remove(key);
    }
    cmd.env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .args(["--no-warnings", "-e", NODE_OSS_CDP_SCRIPT]);

    let timeout = Duration::from_millis(req.timeout_ms.max(5_000)) + Duration::from_secs(5);
    let outcome = run_command_pgid(cmd, Some(&payload), timeout, Some(cancel))
        .await
        .map_err(|e| format!("spawn Node CDP probe '{}': {e}", node_bin.display()))?;

    let (code, stdout, stderr) = match outcome {
        CommandRunOutcome::Exited { code, stdout, stderr } => (code, stdout, stderr),
        CommandRunOutcome::TimedOut => {
            return Err(format!(
                "CDP probe '{}' timed out after {:.1}s",
                req.phase_label,
                timeout.as_secs_f64()
            ));
        }
        CommandRunOutcome::Cancelled => {
            return Err(format!("CDP probe '{}' cancelled", req.phase_label));
        }
    };

    let out_text = String::from_utf8_lossy(&stdout);
    let err_text = String::from_utf8_lossy(&stderr);
    let last_line = out_text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    if code != 0 && last_line.is_empty() {
        return Err(format!(
            "CDP probe '{}' exited with code {code}: {}",
            req.phase_label,
            err_text.trim()
        ));
    }

    let mut report: BrowserProbeReport = serde_json::from_str(last_line).map_err(|e| {
        format!(
            "invalid CDP probe JSON for '{}' (exit {code}): {e}; stderr={}",
            req.phase_label,
            err_text.trim()
        )
    })?;
    if code != 0 && report.probe_errors.is_empty() {
        report.probe_errors.push(format!(
            "CDP probe exited with code {code}: {}",
            err_text.trim()
        ));
    }
    let expected_provider = match (req.toggled_provider.as_deref(), req.expected_enabled) {
        (Some(p), Some(en)) => Some((p, en)),
        _ => None,
    };
    report.failures = evaluate_browser_probe(&report, expected_provider);
    report.passed = report.failures.is_empty();
    Ok(report)
}

const NODE_OSS_CDP_SCRIPT: &str = r#"
'use strict';
const fs = require('node:fs');
const path = require('node:path');

const MAX_SAMPLES = 50;
const CALL_TIMEOUT_MS = 15000;
const LOAD_TIMEOUT_MS = 12000;
const SETTLE_TIMEOUT_MS = 12000;
const QUIET_MS = 800;
const PROVIDER_WAIT_MS = 18000;
const REPLAY_DRAIN_MS = 250;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const pushBounded = (arr, item) => { if (arr.length < MAX_SAMPLES) arr.push(item); };
const clip = (s, n = 400) => {
  const t = String(s ?? '').replace(/\s+/g, ' ').trim();
  return t.length > n ? t.slice(0, n) + '...' : t;
};

function readStdin() {
  return new Promise((resolve, reject) => {
    let data = '';
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', (c) => { data += c; });
    process.stdin.on('end', () => resolve(data));
    process.stdin.on('error', reject);
  });
}

function makeEmptyReport(req) {
  return {
    mode: req.mode,
    phase_label: req.phase_label,
    passed: false,
    reused_existing_tab: false,
    cookie_count: 0,
    http_error_count: 0,
    http_401_count: 0,
    http_errors: [],
    console_error_count: 0,
    console_errors: [],
    page_error_count: 0,
    page_errors: [],
    sw_error_count: 0,
    sw_errors: [],
    reconnecting_hits: [],
    auth_gate_hits: [],
    surfaces: [],
    providers_seen: [],
    toggled_provider: req.toggled_provider ?? null,
    initial_enabled: null,
    expected_enabled: typeof req.expected_enabled === 'boolean' ? req.expected_enabled : null,
    observed_enabled: null,
    provider_persisted_after_reload: null,
    screenshots: [],
    probe_errors: [],
    notes: [],
    failures: [],
  };
}

function formatRemoteArg(arg) {
  if (!arg || typeof arg !== 'object') return String(arg);
  if (arg.exceptionDetails) return formatException(arg.exceptionDetails);
  if (typeof arg.description === 'string' && arg.description) return arg.description;
  if ('value' in arg) {
    if (typeof arg.value === 'string') return arg.value;
    try { return JSON.stringify(arg.value); } catch { return String(arg.value); }
  }
  return arg.type || 'object';
}

function formatException(details) {
  if (!details) return 'unknown exception';
  const exc = details.exception;
  const msg = (exc && (exc.description || exc.value)) || details.text || 'uncaught exception';
  const loc = details.url ? ` @ ${details.url}:${(details.lineNumber ?? 0) + 1}` : '';
  return clip(`${msg}${loc}`);
}

async function main() {
  const req = JSON.parse(await readStdin());
  const report = makeEmptyReport(req);
  if (typeof globalThis.WebSocket !== 'function') {
    report.probe_errors.push('Node.js built-in WebSocket unavailable (requires Node >= 22)');
    process.stdout.write(JSON.stringify(report) + '\n');
    process.exit(1);
  }

  const deadline = Date.now() + Math.max(5000, Number(req.timeout_ms) || 60000);
  const ws = new WebSocket(req.ws_url);
  let nextId = 1;
  const pending = new Map();
  const swSessions = new Set();
  const loadWaiters = [];
  let pageSessionId = '';
  let recording = false;

  const send = (method, params = {}, sessionId = undefined, timeoutMs = CALL_TIMEOUT_MS) => {
    return new Promise((resolve, reject) => {
      if (ws.readyState !== 1) {
        reject(new Error(`CDP socket not open for ${method}`));
        return;
      }
      const id = nextId++;
      const rem = Math.max(1000, Math.min(timeoutMs, deadline - Date.now()));
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`CDP call timed out: ${method}`));
      }, rem);
      pending.set(id, { resolve, reject, timer });
      const msg = sessionId ? { id, method, params, sessionId } : { id, method, params };
      ws.send(JSON.stringify(msg));
    });
  };

  const isSwText = (text) => /\bsw\.js\b|service[\s-]?worker|FetchEvent/i.test(String(text || ''));
  const recordSwError = (text) => {
    report.sw_error_count += 1;
    pushBounded(report.sw_errors, clip(text));
  };

  ws.addEventListener('message', (ev) => {
    if (typeof ev.data !== 'string') return;
    let msg;
    try { msg = JSON.parse(ev.data); } catch { return; }
    if (typeof msg.id === 'number') {
      const entry = pending.get(msg.id);
      if (!entry) return;
      pending.delete(msg.id);
      clearTimeout(entry.timer);
      if (msg.error) entry.reject(new Error(msg.error.message || JSON.stringify(msg.error)));
      else entry.resolve(msg.result || {});
      return;
    }

    const sid = msg.sessionId || '';
    const method = msg.method || '';
    const params = msg.params || {};

    if (method === 'Target.attachedToTarget') {
      const info = params.targetInfo || {};
      const childSid = params.sessionId;
      if (childSid && (info.type === 'service_worker' || info.type === 'worker')) {
        if (info.type === 'service_worker') swSessions.add(childSid);
        send('Runtime.enable', {}, childSid, 3000).catch(() => {});
        send('Log.enable', {}, childSid, 3000).catch(() => {});
        send('Network.enable', {}, childSid, 3000).catch(() => {});
      }
      return;
    }
    if (method === 'Target.detachedFromTarget' && params.sessionId) {
      swSessions.delete(params.sessionId);
      return;
    }
    if (method === 'Page.loadEventFired' && sid === pageSessionId) {
      while (loadWaiters.length > 0) loadWaiters.shift()();
      return;
    }
    if (!recording) return;

    const fromSw = swSessions.has(sid);
    if (method === 'Network.responseReceived' && (sid === pageSessionId || fromSw)) {
      const resp = params.response || {};
      const status = Number(resp.status || 0);
      const url = String(resp.url || '');
      if (status >= 400 && (url.startsWith('http://') || url.startsWith('https://'))) {
        report.http_error_count += 1;
        if (status === 401) report.http_401_count += 1;
        pushBounded(report.http_errors, {
          status,
          url: clip(url, 240),
          resource_type: String(params.type || 'Other'),
        });
      }
    } else if (method === 'ServiceWorker.workerErrorReported') {
      const em = params.errorMessage || {};
      const text = `${em.errorMessage || 'worker error'} @ ${em.sourceURL || 'sw.js'}:${em.lineNumber ?? 0}`;
      recordSwError(text);
    } else if (method === 'Runtime.exceptionThrown') {
      const text = formatException(params.exceptionDetails);
      if (fromSw || isSwText(text)) recordSwError(text);
      report.page_error_count += 1;
      pushBounded(report.page_errors, text);
    } else if (method === 'Runtime.consoleAPICalled' && params.type === 'error') {
      const text = clip((params.args || []).map(formatRemoteArg).join(' '));
      if (fromSw || isSwText(text)) recordSwError(text);
      report.console_error_count += 1;
      pushBounded(report.console_errors, text);
    } else if (method === 'Log.entryAdded') {
      const entry = params.entry || {};
      if (entry.level === 'error') {
        const text = clip(`${entry.source || 'log'}: ${entry.text || ''}${entry.url ? ' @ ' + entry.url : ''}`);
        if (fromSw || entry.source === 'worker' || isSwText(text)) recordSwError(text);
        report.console_error_count += 1;
        pushBounded(report.console_errors, text);
      }
    }
  });

  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('CDP WebSocket open timed out')), 10000);
    ws.addEventListener('open', () => { clearTimeout(t); resolve(); }, { once: true });
    ws.addEventListener('error', (e) => {
      clearTimeout(t);
      reject(new Error(String((e && e.message) || 'CDP WebSocket error')));
    }, { once: true });
  });

  const evalJs = async (expression, timeoutMs = CALL_TIMEOUT_MS) => {
    const res = await send(
      'Runtime.evaluate',
      { expression, returnByValue: true, awaitPromise: true },
      pageSessionId,
      timeoutMs,
    );
    if (res.exceptionDetails) {
      throw new Error(formatException(res.exceptionDetails));
    }
    return res.result ? res.result.value : undefined;
  };

  const waitForLoad = (timeoutMs = LOAD_TIMEOUT_MS) => new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(finish, timeoutMs);
    loadWaiters.push(finish);
  });

  const navigate = async (url) => {
    const loaded = waitForLoad();
    const res = await send('Page.navigate', { url }, pageSessionId);
    if (res && res.errorText) {
      throw new Error(`navigation to ${url} failed: ${res.errorText}`);
    }
    await loaded;
  };

  const reload = async () => {
    const loaded = waitForLoad();
    await send('Page.reload', { ignoreCache: false }, pageSessionId);
    await loaded;
  };

  const inspectDom = async () => evalJs(`(async () => {
    await new Promise((r) => {
      const t = setTimeout(r, 200);
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => requestAnimationFrame(() => { clearTimeout(t); r(); }));
      } else { clearTimeout(t); r(); }
    });
    const text = (document.body && document.body.innerText ? document.body.innerText : '').trim();
    const updateRec = Boolean(document.querySelector('[data-update-reconnecting="true"]'));
    const reconnecting = updateRec || /Reconnecting/i.test(text);
    const authGate = Boolean(document.querySelector('[data-imp-auth-required="1"]'));
    return {
      readyState: document.readyState,
      href: location.href,
      textLen: text.length,
      reconnecting,
      authGate,
      snippet: text.slice(0, 200),
    };
  })()`);

  const waitSettled = async (id, relPath, t0) => {
    const end = Math.min(deadline, Date.now() + SETTLE_TIMEOUT_MS);
    let snap = null;
    let lastErr = null;
    while (Date.now() < end) {
      try {
        snap = await inspectDom();
        lastErr = null;
        if (snap.readyState === 'complete' && snap.textLen > 0 && !snap.reconnecting) {
          await sleep(QUIET_MS);
          snap = await inspectDom();
          if (snap.readyState === 'complete' && snap.textLen > 0 && !snap.reconnecting) {
            break;
          }
        }
      } catch (e) {
        lastErr = String((e && e.message) || e);
      }
      await sleep(200);
    }
    const elapsed = Date.now() - t0;
    if (!snap) {
      report.surfaces.push({
        id, path: relPath, ok: false, text_len: 0, reconnecting: false, auth_gate: false,
        elapsed_ms: elapsed, error: lastErr || 'DOM inspection returned empty snapshot',
      });
      return null;
    }
    if (snap.reconnecting) pushBounded(report.reconnecting_hits, `${id} (${relPath})`);
    if (snap.authGate) pushBounded(report.auth_gate_hits, `${id} (${relPath})`);
    let err = null;
    if (snap.textLen === 0) err = 'rendered empty body text';
    else if (snap.reconnecting) err = 'Reconnecting banner remained visible after settle';
    else if (snap.authGate) err = 'Sign-in / Pair auth gate rendered';
    report.surfaces.push({
      id,
      path: relPath,
      ok: err === null,
      text_len: snap.textLen,
      reconnecting: Boolean(snap.reconnecting),
      auth_gate: Boolean(snap.authGate),
      elapsed_ms: elapsed,
      error: err,
    });
    return snap;
  };

  const captureScreenshot = async (name) => {
    const fileName = `${name}.png`;
    const outPath = path.join(req.screenshot_dir, fileName);
    const res = await send('Page.captureScreenshot', { format: 'png' }, pageSessionId, 15000);
    const buf = Buffer.from(res.data || '', 'base64');
    fs.writeFileSync(outPath, buf);
    report.screenshots.push({ name: fileName, path: outPath, bytes: buf.length });
  };

  const openAndReadProviders = async (waitMs = PROVIDER_WAIT_MS) => {
    const end = Math.min(deadline, Date.now() + waitMs);
    let lastDiag = null;
    while (Date.now() < end) {
      try {
        const info = await evalJs(`(() => {
          const sec = document.querySelector('section[data-part="provider-onboarding"]');
          if (!sec) {
            return {
              hasSection: false,
              hidden: false,
              expanded: false,
              cards: [],
              stateText: '',
              bodySnippet: (document.body?.innerText || '').trim().slice(0, 240),
            };
          }
          const btn = sec.querySelector('button[data-action="toggle-disclosure"][data-disc-key="cat:providers"]')
            || sec.querySelector('button[data-action="toggle-disclosure"]');
          let expanded = true;
          if (btn && btn.getAttribute('aria-expanded') === 'false') {
            btn.click();
            expanded = false;
          }
          const cards = Array.from(sec.querySelectorAll('article[data-provider]')).map((el) => {
            const sw = el.querySelector('imp-switch[data-action="toggle-provider"]');
            const errEl = el.querySelector('[data-part="provider-error"]');
            return {
              id: el.dataset.provider || '',
              enabled: el.dataset.enabled === 'true',
              checked: sw ? Boolean(sw.checked) : null,
              disabled: sw ? Boolean(sw.disabled) : true,
              error: errEl ? (errEl.innerText || errEl.textContent || '').trim() : '',
            };
          }).filter((c) => c.id.length > 0);
          const st = sec.querySelector('[data-part="providers-state"]');
          const stateText = st && !st.hidden ? (st.innerText || st.textContent || '').trim().slice(0, 200) : '';
          return {
            hasSection: true,
            hidden: Boolean(sec.hidden),
            expanded,
            cards,
            stateText,
            bodySnippet: (sec.innerText || '').trim().slice(0, 240),
          };
        })()`);
        lastDiag = info;
        if (info && info.hasSection && !info.hidden && info.cards.length > 0) {
          return info;
        }
      } catch (e) {
        lastDiag = { evalError: String((e && e.message) || e) };
      }
      await sleep(250);
    }
    return lastDiag;
  };

  try {
    const base = req.base_url.replace(/\/+$/, '');
    const { targetInfos } = await send('Target.getTargets');
    const pages = (targetInfos || []).filter((t) => t.type === 'page');
    let target = null;
    if (req.mode === 'verify_reload') {
      target = pages.find((t) => String(t.url || '').startsWith(base)) || null;
      if (target) report.reused_existing_tab = true;
    }
    if (!target) {
      target = pages.find((t) => t.url === 'about:blank') || null;
    }
    if (!target) {
      const created = await send('Target.createTarget', { url: 'about:blank' });
      target = { targetId: created.targetId, url: 'about:blank' };
    }

    const attached = await send('Target.attachToTarget', { targetId: target.targetId, flatten: true });
    pageSessionId = attached.sessionId;

    await send('Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }).catch(() => {});
    await send('Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, pageSessionId).catch(() => {});
    await send('Page.enable', {}, pageSessionId);
    await send('Network.enable', {}, pageSessionId);
    await send('Runtime.enable', {}, pageSessionId);
    await send('Log.enable', {}, pageSessionId);
    await send('ServiceWorker.enable', {}, pageSessionId).catch(() => {});
    await send('Emulation.setDeviceMetricsOverride', {
      width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
    }, pageSessionId);
    await send('Log.clear', {}, pageSessionId).catch(() => {});
    await send('Runtime.discardConsoleEntries', {}, pageSessionId).catch(() => {});
    // Drain any buffered console/log/SW entries replayed on attach before starting this phase.
    await sleep(REPLAY_DRAIN_MS);
    recording = true;

    if (req.mode === 'fresh') {
      const surfaces = [
        { id: 'home', path: '/', shot: `${req.phase_label}_home` },
        { id: 'brief', path: '/?view=brief', shot: null },
        { id: 'tasks', path: '/?view=tasks', shot: null },
        { id: 'swarm', path: '/?view=agents', shot: null },
      ];
      for (const s of surfaces) {
        const t0 = Date.now();
        try {
          await navigate(`${base}${s.path}`);
          await waitSettled(s.id, s.path, t0);
          if (s.shot) await captureScreenshot(s.shot);
        } catch (e) {
          report.surfaces.push({
            id: s.id, path: s.path, ok: false, text_len: 0, reconnecting: false, auth_gate: false,
            elapsed_ms: Date.now() - t0, error: clip((e && e.message) || e),
          });
        }
      }

      const provPath = '/?view=settings&section=providers';
      const pt0 = Date.now();
      await navigate(`${base}${provPath}`);
      await waitSettled('settings_providers', provPath, pt0);
      const provInfo = await openAndReadProviders();
      if (!provInfo || !Array.isArray(provInfo.cards) || provInfo.cards.length === 0) {
        report.probe_errors.push(
          `Settings -> Providers cards did not appear: ${clip(JSON.stringify(provInfo))}`,
        );
        await captureScreenshot(`${req.phase_label}_providers`).catch(() => {});
      } else {
        report.providers_seen = provInfo.cards.map((c) => ({ id: c.id, enabled: c.enabled }));
        const chosen = provInfo.cards.find((c) => c.id === 'gemini' && !c.enabled && !c.disabled)
          || provInfo.cards.find((c) => !c.enabled && !c.disabled)
          || provInfo.cards.find((c) => !c.disabled)
          || provInfo.cards[0];
        report.toggled_provider = chosen.id;
        report.initial_enabled = chosen.enabled;
        report.expected_enabled = !chosen.enabled;

        const clicked = await evalJs(`(() => {
          const card = document.querySelector('article[data-provider=' + JSON.stringify(${JSON.stringify(chosen.id)}) + ']');
          const sw = card && card.querySelector('imp-switch[data-action="toggle-provider"]');
          if (!sw) return { ok: false, reason: 'missing toggle switch' };
          if (sw.disabled) return { ok: false, reason: 'toggle switch is disabled' };
          sw.click();
          return { ok: true };
        })()`);
        if (!clicked || !clicked.ok) {
          report.probe_errors.push(
            `failed clicking toggle for provider '${chosen.id}': ${clicked ? clicked.reason : 'unknown'}`,
          );
        } else {
          const want = report.expected_enabled;
          const tend = Math.min(deadline, Date.now() + PROVIDER_WAIT_MS);
          let settledCard = null;
          while (Date.now() < tend) {
            settledCard = await evalJs(`(() => {
              const card = document.querySelector('article[data-provider=' + JSON.stringify(${JSON.stringify(chosen.id)}) + ']');
              if (!card) return null;
              const sw = card.querySelector('imp-switch[data-action="toggle-provider"]');
              const errEl = card.querySelector('[data-part="provider-error"]');
              return {
                enabled: card.dataset.enabled === 'true',
                checked: sw ? Boolean(sw.checked) : null,
                disabled: sw ? Boolean(sw.disabled) : true,
                error: errEl ? (errEl.innerText || errEl.textContent || '').trim() : '',
              };
            })()`).catch(() => null);
            if (settledCard && !settledCard.disabled && settledCard.enabled === want && settledCard.checked === want) {
              break;
            }
            if (settledCard && !settledCard.disabled && settledCard.error) {
              break;
            }
            await sleep(250);
          }
          if (!settledCard || settledCard.enabled !== want || settledCard.disabled || settledCard.error) {
            report.probe_errors.push(
              `provider '${chosen.id}' toggle to ${want} did not settle cleanly: ${clip(JSON.stringify(settledCard))}`,
            );
          }
          await sleep(500);
          await captureScreenshot(`${req.phase_label}_providers`);

          // Reload and verify provider toggle persisted (wait past initial cache render).
          const rt0 = Date.now();
          await reload();
          await waitSettled('settings_providers_reload', provPath, rt0);
          await openAndReadProviders();
          await sleep(1000);
          const afterInfo = await openAndReadProviders(6000);
          const match = afterInfo && Array.isArray(afterInfo.cards)
            ? afterInfo.cards.find((c) => c.id === chosen.id)
            : null;
          if (match) {
            report.observed_enabled = Boolean(match.enabled && match.checked !== false);
            report.provider_persisted_after_reload = match.enabled === want && match.checked === want;
          } else {
            report.provider_persisted_after_reload = false;
            report.probe_errors.push(`provider '${chosen.id}' card missing after reload`);
          }
        }
      }
    } else {
      if (report.reused_existing_tab) {
        const rt0 = Date.now();
        await reload();
        await waitSettled('reload_existing', String(target.url || '/').replace(base, '') || '/', rt0);
      }
      const ht0 = Date.now();
      await navigate(`${base}/`);
      await waitSettled('home', '/', ht0);
      await captureScreenshot(`${req.phase_label}_home`);

      if (req.toggled_provider) {
        const provPath = '/?view=settings&section=providers';
        const pt0 = Date.now();
        await navigate(`${base}${provPath}`);
        await waitSettled('settings_providers', provPath, pt0);
        await openAndReadProviders();
        await sleep(1000);
        const afterInfo = await openAndReadProviders(6000);
        if (afterInfo && Array.isArray(afterInfo.cards)) {
          report.providers_seen = afterInfo.cards.map((c) => ({ id: c.id, enabled: c.enabled }));
          const match = afterInfo.cards.find((c) => c.id === req.toggled_provider);
          if (match) {
            const want = req.expected_enabled;
            report.observed_enabled = Boolean(match.enabled && match.checked !== false);
            report.provider_persisted_after_reload =
              typeof want === 'boolean' ? (match.enabled === want && match.checked === want) : null;
          } else {
            report.provider_persisted_after_reload = false;
            report.probe_errors.push(`provider '${req.toggled_provider}' card missing after reload`);
          }
        } else {
          report.provider_persisted_after_reload = false;
          report.probe_errors.push(
            `Settings -> Providers cards did not appear: ${clip(JSON.stringify(afterInfo))}`,
          );
        }
      }
    }

    const cookiesRes = await send('Network.getCookies', { urls: [`${base}/`] }, pageSessionId).catch(() => ({ cookies: [] }));
    report.cookie_count = Array.isArray(cookiesRes.cookies) ? cookiesRes.cookies.length : 0;
  } catch (e) {
    report.probe_errors.push(clip((e && e.message) || e));
  } finally {
    for (const entry of pending.values()) clearTimeout(entry.timer);
    pending.clear();
    try { ws.close(); } catch {}
  }

  process.stdout.write(JSON.stringify(report) + '\n', () => process.exit(0));
}

main().catch((e) => {
  process.stderr.write(String((e && e.stack) || e) + '\n');
  process.exit(1);
});
"#;
