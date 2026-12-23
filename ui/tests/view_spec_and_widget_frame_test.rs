//! Wave 2B integration & Chrome CDP E2E tests for:
//! 1. Surface verification (`surface_verify.rs`) + `ViewSpec` validation.
//! 2. Hardened `/widget_frame` per-request CSP nonce, strictly ordered `@imp/*` `importmap`,
//!    and permanent `URL.createObjectURL` lock (`post-082084` #1).
//! 3. `surface_verify.rs` pre-mount Tier 2 / Tier 3 static + bounded `tsc --strict` gate (`post-082084` #3).

#[allow(dead_code)]
mod common;

use agent_test_common::http::raw_http;
use common::{run_cdp_python_script, Ui};
use impromptu_ui::surface_verify::{
    verify_view_spec_json, verify_widget_spec, WidgetVerifyOptions, WidgetVerifyRequest,
};
use serde_json::json;
use std::process::Command;

#[tokio::test]
async fn view_presets_core_module_and_widget_frame_csp_nonce_hardening() {
    let (u, _db, _store) = Ui::start_seeded("wave2b.db", |_, _| {}, |c| c).await;

    // 1. Legacy /presets/* and /core/* routes stay retired (404).
    let missing = raw_http(u.addr, "GET", "/presets/tasks_board.view.json", &[], None).await;
    assert_eq!(missing.status, 404);
    let vs = raw_http(u.addr, "GET", "/core/view_spec.js", &[], None).await;
    assert_eq!(vs.status, 404);

    // 2. /widget_frame returns unique per-request CSP nonces without unsafe-inline in script-src.
    let wf1 = raw_http(u.addr, "GET", "/widget_frame", &[], None).await;
    let wf2 = raw_http(u.addr, "GET", "/widget_frame", &[], None).await;
    assert_eq!(wf1.status, 200);
    assert_eq!(wf2.status, 200);
    let extract_csp = |headers: &str| -> String {
        headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-security-policy") {
                    Some(v.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default()
    };
    let csp1 = extract_csp(&wf1.headers);
    let csp2 = extract_csp(&wf2.headers);
    assert!(csp1.contains("default-src 'none'"), "csp1={csp1}");
    assert!(csp1.contains("connect-src 'none'"), "csp1={csp1}");
    assert!(csp1.contains("frame-ancestors 'self'"), "csp1={csp1}");
    assert!(csp1.contains("script-src 'nonce-"), "csp1 missing nonce: {csp1}");
    assert!(csp1.contains("blob:"), "csp1 missing blob: {csp1}");
    assert!(!csp1.contains("unsafe-eval"), "csp1 must not allow unsafe-eval: {csp1}");
    let script_src = csp1
        .split(';')
        .find(|d| d.trim().starts_with("script-src"))
        .unwrap_or("");
    assert!(
        !script_src.contains("unsafe-inline"),
        "script-src must drop unsafe-inline: {script_src}"
    );
    assert_ne!(csp1, csp2, "CSP nonce must be unique per request");

    let body = wf1.body();
    for mod_spec in [
        "@imp/theme",
        "@imp/theme/",
        "@imp/components/",
        "@imp/core/transport",
        "@imp/core/motion",
        "@imp/core/doors",
        "@imp/core/format",
        "@imp/core/reactive",
        "@imp/core/focus",
    ] {
        assert!(body.contains(mod_spec), "/widget_frame missing SDK bundle {mod_spec}");
    }
    for forbidden in [
        "@imp/core/client",
        "core/client.js",
        "@imp/core/platform",
        "core/platform.js",
        "transports/store.js",
        "transports/sse_worker.js",
    ] {
        assert!(!body.contains(forbidden), "/widget_frame must withhold {forbidden}");
    }
    assert!(
        script_src.contains("/assets/") && script_src.contains("/ui/"),
        "script-src must allow versioned /assets/<hash>/ui/ modules: {script_src}"
    );
    let im_idx = body.find("<script type=\"importmap\"").expect("importmap script tag");
    let mod_idx = body.find("modScript.type = 'module'").expect("module script creation");
    assert!(im_idx < mod_idx, "importmap must appear before module script");
    assert!(body.contains("URL.createObjectURL is locked in /widget_frame"));

    u.end().await;
}

#[test]
fn surface_verify_real_tsc_strict_compiles_valid_and_rejects_type_errors() {
    let has_tsc = std::env::var("TSC_BIN").ok().filter(|s| !s.is_empty()).is_some()
        || Command::new("tsc").arg("--version").output().is_ok();
    if !has_tsc {
        eprintln!("skipping real tsc --strict test (TSC_BIN / tsc not in PATH)");
        return;
    }

    let tmp_root = tempfile::tempdir().unwrap();
    let opts = WidgetVerifyOptions {
        require_tsc: true,
        tmp_root: Some(tmp_root.path().to_path_buf()),
        ..WidgetVerifyOptions::default()
    };

    let valid = WidgetVerifyRequest {
        title: "Valid Tier 3".into(),
        module_ts: r#"
import { getResolvedTheme } from '@imp/theme';
import { defineBadge } from '@imp/components/badge.js';
import { isReducedMotion } from '@imp/core/motion';
import { can } from '@imp/core/doors';
import type { WidgetMount } from '@imp/sdk';

export const mount: WidgetMount = async (root, env) => {
  defineBadge();
  const theme = getResolvedTheme();
  const badge = document.createElement('imp-badge');
  badge.textContent = `${env.surfaceId}:${theme.scheme}:${isReducedMotion()}:${can('ui.read', { capabilities: env.capabilities })}`;
  root.appendChild(badge);
};
"#
        .into(),
        reads: vec!["store.read:node:task".into()],
        capabilities: vec!["store.read:node:task".into(), "store.write:node:task".into()],
        tainted: true,
    };

    let ok = verify_widget_spec(&valid, &opts).expect("valid widget should compile");
    assert!(ok.tsc_checked);
    assert!(ok.compiled_js.contains("export const mount"));
    assert_eq!(ok.effective_capabilities, vec!["store.read:node:task".to_string()]);
    assert!(
        std::fs::read_dir(tmp_root.path()).unwrap().next().is_none(),
        "RAII tempdir leaked under tmp_root"
    );

    let broken = WidgetVerifyRequest {
        title: "Broken Types".into(),
        module_ts: r#"
import { defineBadge, type ImpBadge } from '@imp/components/badge.js';
export const mount = (root: HTMLElement): void => {
  defineBadge();
  const badge = document.createElement('imp-badge') as ImpBadge;
  const badTone: number = 'not-a-number';
  badge.tone = badTone;
  root.appendChild(badge);
};
"#
        .into(),
        reads: vec![],
        capabilities: vec!["store.read".into()],
        tainted: false,
    };
    let errs = verify_widget_spec(&broken, &opts).unwrap_err();
    assert!(
        errs.iter().any(|d| d.code.starts_with("TS") || d.message.contains("TS2322")),
        "expected TS type diagnostic, got {errs:?}"
    );
    assert!(
        std::fs::read_dir(tmp_root.path()).unwrap().next().is_none(),
        "RAII tempdir leaked after tsc failure"
    );
}

#[test]
fn view_spec_rpc_sources_chart_atom_and_shortcuts_validation() {
    let valid_spec = json!({
        "v": 1, "id": "rpc-charts-demo", "title": "RPC Charts Demo", "layout": "stack",
        "capabilities": ["api.read:/api/state", "rpc.read:metrics", "rpc.call:metrics:dash"],
        "sources": {
            "api_nodes": { "rpc": { "endpoint": "/api/state", "query": { "limit": "50" }, "rows_path": "nodes", "poll_ms": 5000 } },
            "plugin_series": { "rpc": { "plugin": "metrics", "kind": "dash", "action": "query_series", "payload": { "window": "1h" }, "rows_path": "state.rows" } }
        },
        "actions": {
            "trigger_sync": { "label": "Sync Metrics", "door": "two_way", "target": "rpc:metrics:dash:sync", "capability": "rpc.call:metrics:dash" }
        },
        "atoms": [
            {
                "kind": "chart", "id": "line-chart", "source": "plugin_series", "label": "Throughput",
                "unit": "req/s", "explain": "Rolling 1-minute request rate per model", "chart_type": "line",
                "x_path": "$row.ts", "y_scale": "linear", "empty_label": "No throughput samples",
                "series": [
                    { "key": "fast", "label": "Fast", "value_path": "$row.fast_rps", "tone": "accent" },
                    { "key": "pro", "label": "Pro", "value_path": "$row.pro_rps", "tone": "ok" }
                ]
            },
            {
                "kind": "chart", "id": "bar-chart", "source": "api_nodes", "label": "Nodes by Kind",
                "unit": "nodes", "explain": "Count of active Store nodes per kind", "chart_type": "bar",
                "x_path": "$row.kind", "y_path": "$row.count", "empty_label": "No nodes"
            }
        ]
    });
    let verified = verify_view_spec_json(&valid_spec.to_string(), false)
        .unwrap_or_else(|e| panic!("expected valid RPC+chart ViewSpec to pass: {e:?}"));
    assert_eq!(verified.spec.atoms.len(), 2);

    // P0 regression: tainted mode MUST reject plugin POST RPC sources (tainted_plugin_rpc_blocked).
    let tainted_err = verify_view_spec_json(&valid_spec.to_string(), true)
        .expect_err("tainted ViewSpec with plugin POST RPC source must be rejected");
    assert!(
        tainted_err.iter().any(|d| d.code == "tainted_plugin_rpc_blocked"),
        "expected tainted_plugin_rpc_blocked diagnostic: {tainted_err:?}"
    );

    // Tainted mode allows same-origin GET /api/... while clamping mutating rpc.call.
    let tainted_api_only = json!({
        "v": 1, "id": "tainted-api", "title": "Tainted API", "layout": "stack",
        "capabilities": ["api.read:/api/state", "rpc.call:metrics:dash"],
        "sources": { "api_nodes": { "rpc": { "endpoint": "/api/state", "rows_path": "nodes" } } },
        "atoms": [{ "kind": "text", "variant": "body", "template": "ok" }]
    });
    let tainted = verify_view_spec_json(&tainted_api_only.to_string(), true)
        .expect("tainted GET /api/... ViewSpec should pass with clamped capabilities");
    assert!(tainted.effective_capabilities.iter().any(|c| c == "api.read:/api/state"));
    assert!(!tainted.effective_capabilities.iter().any(|c| c.starts_with("rpc.call")));

    for bad in [
        json!({"v":1,"id":"b1","title":"B","layout":"stack","sources":{"s":{"rpc":{"endpoint":"https://evil.example/api"}}},"atoms":[{"kind":"text","variant":"body","template":"x"}]}),
        json!({"v":1,"id":"b2","title":"B","layout":"stack","sources":{"s":{"rpc":{"endpoint":"/api/../secret"}}},"atoms":[{"kind":"text","variant":"body","template":"x"}]}),
        json!({"v":1,"id":"b3","title":"B","layout":"stack","sources":{"s":{"rpc":{"endpoint":"/api/state"}}},"atoms":[{"kind":"chart","source":"s","label":"L","unit":"u","explain":"e","x_path":"$row.x","empty_label":"e"}]}),
    ] {
        assert!(verify_view_spec_json(&bad.to_string(), false).is_err());
    }

    let mut sc = impromptu_ui::shortcuts::ShortcutsConfig::default();
    sc.custom.insert("jump_custom".into(), "ctrl+shift+9".into());
    sc.custom.insert("select-window -t Models".into(), "mod+alt+m".into());
    let validated = impromptu_ui::shortcuts::validate_shortcuts(&sc).expect("valid custom shortcuts");
    assert_eq!(validated.custom.get("jump_custom").map(String::as_str), Some("Ctrl+Shift+9"));
    assert_eq!(validated.custom.get("select-window -t Models").map(String::as_str), Some("Mod+Alt+m"));

    let mut dup = impromptu_ui::shortcuts::ShortcutsConfig::default();
    dup.custom.insert("collide_builtin".into(), "Mod+,".into());
    assert!(impromptu_ui::shortcuts::validate_shortcuts(&dup).is_err());
}

/// Shared stdlib-only Python CDP session helper used by `widget_frame_sandbox_esm_and_penetration_cdp`
/// and unit-tested directly against a fake async WebSocket below.
const CDP_CLIENT_PY: &str = r#"
import asyncio
import collections
import json
import time

TRANSIENT_CONTEXT_ERROR_SNIPPETS = (
    "execution context was destroyed",
    "cannot find context with specified id",
    "cannot find default execution context",
    "execution context is not available",
    "inspected target navigated or closed",
    "frame detached",
    "navigating frame was detached",
)


class CdpError(RuntimeError):
    def __init__(self, kind, method, message, *, details=None):
        self.kind = kind
        self.method = method
        self.details = details or {}
        payload = json.dumps(self.details, default=str, sort_keys=True)
        super().__init__(f"CDP {kind} in {method}: {message} | {payload}")


class CdpProtocolError(CdpError):
    def __init__(self, method, message, *, response, details=None):
        self.response = response
        err = response.get("error") if isinstance(response, dict) else None
        self.error = err if isinstance(err, dict) else None
        merged = dict(details or {})
        merged["response"] = response
        super().__init__("protocol_error", method, message, details=merged)


class CdpTimeoutError(CdpError):
    def __init__(self, method, message, *, details=None):
        super().__init__("timeout", method, message, details=details)


class CdpEvalError(CdpError):
    def __init__(self, method, message, *, result, details=None):
        self.result = result
        merged = dict(details or {})
        merged["result"] = result
        super().__init__("eval_error", method, message, details=merged)


def is_transient_context_error(exc):
    if not isinstance(exc, CdpProtocolError) or not isinstance(exc.error, dict):
        return False
    if exc.error.get("code") != -32000:
        return False
    msg = str(exc.error.get("message") or "").lower()
    return any(snippet in msg for snippet in TRANSIENT_CONTEXT_ERROR_SNIPPETS)


class CdpSession:
    def __init__(self, ws, *, proc_status=None, stderr_tail=None):
        self.ws = ws
        self._mid = 0
        self._proc_status = proc_status or (lambda: None)
        self._stderr_tail = stderr_tail or (lambda: "")
        self.cdp_logs = collections.deque(maxlen=50)
        self.recent_events = collections.deque(maxlen=40)
        self.loaded_loaders = set()
        self.load_event_count = 0
        self.target_crashed = None
        self.transient_retries = []

    def diag(self, *, method=None, cmd_id=None, elapsed_s=None, timeout_s=None, extra=None):
        info = {
            "chrome_returncode": self._proc_status(),
            "load_event_count": self.load_event_count,
            "loaded_loaders": sorted(self.loaded_loaders)[-10:],
            "recent_events": list(self.recent_events),
            "cdp_logs": list(self.cdp_logs),
        }
        if method is not None:
            info["method"] = method
        if cmd_id is not None:
            info["id"] = cmd_id
        if elapsed_s is not None:
            info["elapsed_s"] = round(elapsed_s, 3)
        if timeout_s is not None:
            info["timeout_s"] = round(timeout_s, 3)
        if self.target_crashed is not None:
            info["target_crashed"] = self.target_crashed
        if self.transient_retries:
            info["transient_retries"] = list(self.transient_retries)
        tail = self._stderr_tail()
        if tail:
            info["chrome_stderr_tail"] = tail
        if extra:
            info.update(extra)
        return info

    def _record_event(self, msg):
        method = msg.get("method")
        params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
        if method in ("Log.entryAdded", "Runtime.exceptionThrown"):
            self.cdp_logs.append(msg)
            self.recent_events.append(method)
        elif method == "Runtime.consoleAPICalled":
            if params.get("type") in ("error", "warning"):
                self.cdp_logs.append(msg)
                self.recent_events.append(f"{method}:{params.get('type')}")
        elif method == "Page.loadEventFired":
            self.load_event_count += 1
            self.recent_events.append(method)
        elif method == "Page.lifecycleEvent":
            name = params.get("name")
            loader_id = params.get("loaderId")
            if name == "load" and isinstance(loader_id, str) and loader_id:
                self.loaded_loaders.add(loader_id)
            if name in ("init", "commit", "DOMContentLoaded", "load"):
                self.recent_events.append(f"lifecycle:{name}:{loader_id or ''}")
        elif method == "Page.frameNavigated":
            frame = params.get("frame") if isinstance(params.get("frame"), dict) else {}
            self.recent_events.append(
                f"frameNavigated:{frame.get('id', '')}:{frame.get('url', '')}"
            )
        elif method in (
            "Runtime.executionContextCreated",
            "Runtime.executionContextDestroyed",
            "Runtime.executionContextsCleared",
        ):
            self.recent_events.append(method)
        elif method == "Inspector.targetCrashed":
            self.target_crashed = msg
            self.recent_events.append(method)

    async def _recv_json(self, method, cmd_id, started, deadline, timeout):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            elapsed = time.monotonic() - started
            raise CdpTimeoutError(
                method,
                f"timed out after {elapsed:.3f}s (limit {timeout:.3f}s)",
                details=self.diag(
                    method=method, cmd_id=cmd_id, elapsed_s=elapsed, timeout_s=timeout
                ),
            )
        try:
            raw = await asyncio.wait_for(self.ws.recv(), timeout=remaining)
        except (asyncio.TimeoutError, TimeoutError) as exc:
            elapsed = time.monotonic() - started
            raise CdpTimeoutError(
                method,
                f"timed out waiting for CDP frame after {elapsed:.3f}s (limit {timeout:.3f}s)",
                details=self.diag(
                    method=method, cmd_id=cmd_id, elapsed_s=elapsed, timeout_s=timeout
                ),
            ) from exc
        except Exception as exc:
            elapsed = time.monotonic() - started
            raise CdpError(
                "transport_error",
                method,
                f"websocket recv failed: {type(exc).__name__}: {exc}",
                details=self.diag(
                    method=method, cmd_id=cmd_id, elapsed_s=elapsed, timeout_s=timeout
                ),
            ) from exc
        try:
            msg = json.loads(raw)
        except Exception as exc:
            elapsed = time.monotonic() - started
            raise CdpError(
                "decode_error",
                method,
                f"invalid JSON frame: {type(exc).__name__}: {exc}",
                details=self.diag(
                    method=method,
                    cmd_id=cmd_id,
                    elapsed_s=elapsed,
                    timeout_s=timeout,
                    extra={"raw_frame": str(raw)[:2000]},
                ),
            ) from exc
        if not isinstance(msg, dict):
            elapsed = time.monotonic() - started
            raise CdpProtocolError(
                method,
                f"expected JSON object frame, got {type(msg).__name__}",
                response=msg,
                details=self.diag(
                    method=method, cmd_id=cmd_id, elapsed_s=elapsed, timeout_s=timeout
                ),
            )
        return msg

    async def send(self, method, params=None, *, timeout=30.0):
        if self.target_crashed is not None:
            raise CdpError(
                "target_crashed",
                method,
                "target already crashed before command",
                details=self.diag(method=method, elapsed_s=0.0, timeout_s=timeout),
            )
        self._mid += 1
        cid = self._mid
        started = time.monotonic()
        deadline = started + timeout
        payload = json.dumps({"id": cid, "method": method, "params": params or {}})
        try:
            await asyncio.wait_for(self.ws.send(payload), timeout=max(0.001, timeout))
        except (asyncio.TimeoutError, TimeoutError) as exc:
            elapsed = time.monotonic() - started
            raise CdpTimeoutError(
                method,
                f"timed out sending command after {elapsed:.3f}s (limit {timeout:.3f}s)",
                details=self.diag(
                    method=method, cmd_id=cid, elapsed_s=elapsed, timeout_s=timeout
                ),
            ) from exc
        except Exception as exc:
            elapsed = time.monotonic() - started
            raise CdpError(
                "transport_error",
                method,
                f"websocket send failed: {type(exc).__name__}: {exc}",
                details=self.diag(
                    method=method, cmd_id=cid, elapsed_s=elapsed, timeout_s=timeout
                ),
            ) from exc

        while True:
            msg = await self._recv_json(method, cid, started, deadline, timeout)
            if msg.get("id") is None and "method" in msg:
                self._record_event(msg)
                if self.target_crashed is not None:
                    elapsed = time.monotonic() - started
                    raise CdpError(
                        "target_crashed",
                        method,
                        "received Inspector.targetCrashed while awaiting response",
                        details=self.diag(
                            method=method, cmd_id=cid, elapsed_s=elapsed, timeout_s=timeout
                        ),
                    )
                continue
            if msg.get("id") != cid:
                self.recent_events.append(f"unmatched_response:id={msg.get('id')}")
                continue
            elapsed = time.monotonic() - started
            if "error" in msg:
                err = msg.get("error")
                err_msg = err.get("message") if isinstance(err, dict) else repr(err)
                raise CdpProtocolError(
                    method,
                    f"CDP returned error: {err_msg}",
                    response=msg,
                    details=self.diag(
                        method=method, cmd_id=cid, elapsed_s=elapsed, timeout_s=timeout
                    ),
                )
            if "result" not in msg or not isinstance(msg["result"], dict):
                raise CdpProtocolError(
                    method,
                    "CDP response missing dict 'result' field",
                    response=msg,
                    details=self.diag(
                        method=method, cmd_id=cid, elapsed_s=elapsed, timeout_s=timeout
                    ),
                )
            return msg["result"]

    async def pump_until_loaded(self, loader_id, *, timeout):
        if not loader_id or loader_id in self.loaded_loaders:
            return True
        started = time.monotonic()
        deadline = started + timeout
        while loader_id not in self.loaded_loaders:
            try:
                msg = await self._recv_json(
                    "Page.lifecycleEvent(load)", None, started, deadline, timeout
                )
            except CdpTimeoutError:
                return False
            if msg.get("id") is None and "method" in msg:
                self._record_event(msg)
                if self.target_crashed is not None:
                    raise CdpError(
                        "target_crashed",
                        "Page.lifecycleEvent(load)",
                        "received Inspector.targetCrashed while waiting for page load",
                        details=self.diag(
                            method="Page.lifecycleEvent(load)",
                            elapsed_s=time.monotonic() - started,
                            timeout_s=timeout,
                        ),
                    )
            else:
                self.recent_events.append(f"unmatched_response:id={msg.get('id')}")
        return True

    async def eval_value(self, expression, *, label, await_promise=True, timeout=30.0):
        started = time.monotonic()
        res = await self.send(
            "Runtime.evaluate",
            {
                "expression": expression,
                "awaitPromise": await_promise,
                "returnByValue": True,
            },
            timeout=timeout,
        )
        elapsed = time.monotonic() - started
        if "exceptionDetails" in res:
            raise CdpEvalError(
                "Runtime.evaluate",
                f"JS exception while evaluating {label}",
                result=res,
                details=self.diag(
                    method="Runtime.evaluate",
                    elapsed_s=elapsed,
                    timeout_s=timeout,
                    extra={"label": label},
                ),
            )
        remote = res.get("result")
        if not isinstance(remote, dict):
            raise CdpEvalError(
                "Runtime.evaluate",
                f"Runtime.evaluate response for {label} missing dict 'result' RemoteObject",
                result=res,
                details=self.diag(
                    method="Runtime.evaluate",
                    elapsed_s=elapsed,
                    timeout_s=timeout,
                    extra={"label": label},
                ),
            )
        if "value" not in remote:
            raise CdpEvalError(
                "Runtime.evaluate",
                f"Runtime.evaluate RemoteObject for {label} missing 'value' field",
                result=res,
                details=self.diag(
                    method="Runtime.evaluate",
                    elapsed_s=elapsed,
                    timeout_s=timeout,
                    extra={"label": label},
                ),
            )
        return remote["value"]

    async def wait_for_page_ready(self, expected_origin, *, loader_id=None, timeout=30.0):
        started = time.monotonic()
        deadline = started + timeout
        probe_expr = """(() => ({
          origin: typeof location !== 'undefined' ? String(location.origin) : '',
          href: typeof location !== 'undefined' ? String(location.href) : '',
          readyState: typeof document !== 'undefined' ? String(document.readyState) : '',
          hasBody: typeof document !== 'undefined' && Boolean(document.body),
        }))()"""
        last_state = None
        last_transient = None
        while True:
            rc = self._proc_status()
            if rc is not None:
                raise CdpError(
                    "process_exited",
                    "wait_for_page_ready",
                    f"Chrome exited with code {rc} before page became ready",
                    details=self.diag(
                        method="wait_for_page_ready",
                        elapsed_s=time.monotonic() - started,
                        timeout_s=timeout,
                        extra={"expected_origin": expected_origin, "last_state": last_state},
                    ),
                )
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise CdpTimeoutError(
                    "wait_for_page_ready",
                    f"page did not reach readyState=complete on {expected_origin} within {timeout:.3f}s",
                    details=self.diag(
                        method="wait_for_page_ready",
                        elapsed_s=time.monotonic() - started,
                        timeout_s=timeout,
                        extra={
                            "expected_origin": expected_origin,
                            "loader_id": loader_id,
                            "last_state": last_state,
                            "last_transient_error": last_transient,
                        },
                    ),
                )
            if loader_id and loader_id not in self.loaded_loaders:
                await self.pump_until_loaded(loader_id, timeout=min(0.5, remaining))
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    continue
            try:
                state = await self.eval_value(
                    probe_expr,
                    label="page_ready_probe",
                    await_promise=False,
                    timeout=remaining,
                )
            except CdpProtocolError as exc:
                if not is_transient_context_error(exc):
                    raise
                last_transient = exc.response
                await asyncio.sleep(min(0.1, max(0.0, deadline - time.monotonic())))
                continue
            last_state = state
            if (
                isinstance(state, dict)
                and state.get("origin") == expected_origin
                and state.get("hasBody") is True
                and state.get("readyState") == "complete"
            ):
                return state
            await asyncio.sleep(min(0.1, max(0.0, deadline - time.monotonic())))

    async def eval_value_when_ready(
        self,
        expression,
        *,
        label,
        expected_origin,
        loader_id=None,
        attempt_timeout=60.0,
        total_timeout=90.0,
        max_attempts=3,
        retry_delay=0.15,
    ):
        started = time.monotonic()
        deadline = started + total_timeout
        for attempt in range(1, max_attempts + 1):
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise CdpTimeoutError(
                    "Runtime.evaluate",
                    f"exhausted total timeout {total_timeout:.3f}s before attempt {attempt} of {label}",
                    details=self.diag(
                        method="Runtime.evaluate",
                        elapsed_s=time.monotonic() - started,
                        timeout_s=total_timeout,
                        extra={"label": label, "attempt": attempt, "max_attempts": max_attempts},
                    ),
                )
            await self.wait_for_page_ready(
                expected_origin,
                loader_id=loader_id if attempt == 1 else None,
                timeout=min(30.0, remaining),
            )
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise CdpTimeoutError(
                    "Runtime.evaluate",
                    f"exhausted total timeout {total_timeout:.3f}s waiting for readiness on {label}",
                    details=self.diag(
                        method="Runtime.evaluate",
                        elapsed_s=time.monotonic() - started,
                        timeout_s=total_timeout,
                        extra={"label": label, "attempt": attempt, "max_attempts": max_attempts},
                    ),
                )
            try:
                return await self.eval_value(
                    expression,
                    label=label,
                    await_promise=True,
                    timeout=min(attempt_timeout, remaining),
                )
            except CdpProtocolError as exc:
                if not is_transient_context_error(exc) or attempt >= max_attempts:
                    raise
                if self._proc_status() is not None or self.target_crashed is not None:
                    raise
                self.transient_retries.append(
                    {
                        "label": label,
                        "attempt": attempt,
                        "elapsed_s": round(time.monotonic() - started, 3),
                        "response": exc.response,
                    }
                )
                if retry_delay > 0:
                    await asyncio.sleep(min(retry_delay, max(0.0, deadline - time.monotonic())))
"#;

#[test]
fn widget_frame_cdp_client_handles_errors_events_and_timeouts() {
    let py_bin = ["/usr/bin/python3", "python3"]
        .into_iter()
        .find(|bin| Command::new(bin).arg("--version").output().is_ok_and(|o| o.status.success()));
    let Some(py_bin) = py_bin else {
        assert!(
            !common::require_cdp_enabled(),
            "IMP_REQUIRE_CDP=1: python3 not found for CDP client helper test"
        );
        eprintln!("skipping CDP client helper test (python3 unavailable)");
        return;
    };

    let mut py = String::from(CDP_CLIENT_PY);
    py.push_str(
        r#"
class FakeWs:
    def __init__(self, handler):
        self.handler = handler
        self.sent = []
        self.queue = asyncio.Queue()

    async def send(self, payload):
        req = json.loads(payload)
        self.sent.append(req)
        for item in self.handler(req, len(self.sent)):
            await self.queue.put(item)

    async def recv(self):
        item = await self.queue.get()
        if isinstance(item, float):
            await asyncio.sleep(item)
            return await self.recv()
        return json.dumps(item) if not isinstance(item, str) else item

def ready_resp(cid, origin="http://127.0.0.1:9999", state="complete", has_body=True):
    return {
        "id": cid,
        "result": {
            "result": {
                "type": "object",
                "value": {
                    "origin": origin,
                    "href": origin + "/",
                    "readyState": state,
                    "hasBody": has_body,
                },
            }
        },
    }

async def main():
    # 1. Interleaved events and stale IDs are recorded without corrupting command matching.
    ws = FakeWs(lambda req, _n: [
        {"method": "Log.entryAdded", "params": {"entry": {"text": "csp note"}}},
        {"method": "Page.lifecycleEvent", "params": {"name": "load", "loaderId": "L1"}},
        {"id": 999, "result": {"stale": True}},
        {"id": req["id"], "result": {"result": {"type": "number", "value": 42}}},
    ])
    s = CdpSession(ws)
    assert await s.eval_value("42", label="ok", timeout=2.0) == 42
    assert len(s.cdp_logs) == 1
    assert "L1" in s.loaded_loaders
    assert "unmatched_response:id=999" in s.recent_events

    # 2. Transient execution-context destruction during readiness & eval retries cleanly.
    def transient_then_ok(req, n):
        cid = req["id"]
        if n == 1:
            return [{"id": cid, "error": {"code": -32000, "message": "Execution context was destroyed."}}]
        if n == 2:
            return [ready_resp(cid, origin="null", state="complete")]
        if n == 3:
            return [ready_resp(cid)]
        if n == 4:
            return [{"id": cid, "error": {"code": -32000, "message": "Execution context was destroyed."}}]
        if n == 5:
            return [ready_resp(cid)]
        return [{"id": cid, "result": {"result": {"type": "object", "value": {"ok": True}}}}]

    s = CdpSession(FakeWs(transient_then_ok))
    out = await s.eval_value_when_ready(
        "probe()",
        label="pentest",
        expected_origin="http://127.0.0.1:9999",
        attempt_timeout=2.0,
        total_timeout=5.0,
        max_attempts=3,
        retry_delay=0.0,
    )
    assert out == {"ok": True}, out
    assert len(s.transient_retries) == 1

    # 3. Exhausted transient context errors fail with structured diagnostics (never KeyError).
    def always_destroyed(req, n):
        cid = req["id"]
        if n % 2 == 1:
            return [ready_resp(cid)]
        return [{"id": cid, "error": {"code": -32000, "message": "Execution context was destroyed."}}]

    s = CdpSession(FakeWs(always_destroyed), stderr_tail=lambda: "chrome-tail")
    try:
        await s.eval_value_when_ready(
            "probe()",
            label="pentest",
            expected_origin="http://127.0.0.1:9999",
            attempt_timeout=2.0,
            total_timeout=5.0,
            max_attempts=2,
            retry_delay=0.0,
        )
        raise AssertionError("expected CdpProtocolError")
    except CdpProtocolError as exc:
        text = str(exc)
        assert "Runtime.evaluate" in text and "Execution context was destroyed." in text, text
        assert "chrome-tail" in text and "elapsed_s" in text and "timeout_s" in text, text
        assert len(s.transient_retries) == 1

    # 4. Non-transient protocol errors fail immediately without retry.
    for code, msg in [(-32601, "Method not found"), (-32000, "Internal inspector failure")]:
        ws = FakeWs(lambda req, n, c=code, m=msg: (
            [ready_resp(req["id"])] if n == 1 else [{"id": req["id"], "error": {"code": c, "message": m}}]
        ))
        s = CdpSession(ws)
        try:
            await s.eval_value_when_ready(
                "probe()",
                label="pentest",
                expected_origin="http://127.0.0.1:9999",
                attempt_timeout=2.0,
                total_timeout=5.0,
                max_attempts=3,
                retry_delay=0.0,
            )
            raise AssertionError("expected CdpProtocolError")
        except CdpProtocolError as exc:
            assert msg in str(exc) and len(ws.sent) == 2, (exc, len(ws.sent))

    # 5. Missing outer result, missing inner result, missing value, and exceptionDetails fail cleanly.
    bad_frames = [
        (lambda cid: {"id": cid}, CdpProtocolError, "missing dict 'result'"),
        (lambda cid: {"id": cid, "result": {}}, CdpEvalError, "missing dict 'result' RemoteObject"),
        (lambda cid: {"id": cid, "result": {"result": {"type": "undefined"}}}, CdpEvalError, "missing 'value'"),
        (
            lambda cid: {"id": cid, "result": {"exceptionDetails": {"text": "Uncaught Error: boom"}}},
            CdpEvalError,
            "Uncaught Error: boom",
        ),
    ]
    for mk, expected_cls, needle in bad_frames:
        ws = FakeWs(lambda req, _n, f=mk: [f(req["id"])])
        s = CdpSession(ws)
        try:
            await s.eval_value("x", label="bad", timeout=2.0)
            raise AssertionError(f"expected {expected_cls.__name__}")
        except expected_cls as exc:
            assert needle in str(exc) and "Runtime.evaluate" in str(exc), str(exc)

    # 6. Inspector.targetCrashed aborts immediately without waiting for timeout.
    s = CdpSession(FakeWs(lambda _req, _n: [{"method": "Inspector.targetCrashed", "params": {}}]))
    try:
        await s.send("Runtime.evaluate", {"expression": "1"}, timeout=5.0)
        raise AssertionError("expected target_crashed CdpError")
    except CdpError as exc:
        assert exc.kind == "target_crashed" and "Inspector.targetCrashed" in str(exc), str(exc)

    # 7. Slow commands hit bounded CdpTimeoutError with method and timing diagnostics.
    s = CdpSession(FakeWs(lambda _req, _n: []))
    try:
        await s.send("Runtime.evaluate", {"expression": "1"}, timeout=0.05)
        raise AssertionError("expected CdpTimeoutError")
    except CdpTimeoutError as exc:
        text = str(exc)
        assert "Runtime.evaluate" in text and "elapsed_s" in text and "timeout_s" in text, text

    print("CDP_CLIENT_HELPER_PASS")

asyncio.run(main())
"#,
    );

    let out = Command::new(py_bin).arg("-c").arg(&py).output().expect("run python3 helper test");
    assert!(
        out.status.success(),
        "CDP client helper test failed!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("CDP_CLIENT_HELPER_PASS"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn widget_frame_sandbox_esm_and_penetration_cdp() {
    let (u, _db, _store) = Ui::start_seeded("widget_frame_cdp.db", |_, _| {}, |c| c).await;
    let base_url = format!("http://{}", u.addr);

    let mut py = String::from(CDP_CLIENT_PY);
    py.push_str(
        r#"
import os, shutil, subprocess, sys, tempfile, urllib.parse, urllib.request
import websockets

chrome = os.environ["CHROME_BIN"]
base_url = sys.argv[1].rstrip("/")
parsed_base = urllib.parse.urlparse(base_url)
expected_origin = f"{parsed_base.scheme}://{parsed_base.netloc}"
target_url = base_url + "/"

def read_stderr_tail(path, max_bytes=4000):
    try:
        with open(path, "rb") as fh:
            fh.seek(0, os.SEEK_END)
            size = fh.tell()
            fh.seek(max(0, size - max_bytes))
            return fh.read().decode("utf-8", errors="replace")
    except OSError:
        return ""

def discover_devtools_port(prof, stderr_path):
    port_file = os.path.join(prof, "DevToolsActivePort")
    try:
        with open(port_file, "r", encoding="utf-8", errors="replace") as fh:
            lines = fh.read().splitlines()
        if len(lines) >= 2 and lines[0].strip().isdigit():
            return lines[0].strip()
    except OSError:
        pass
    try:
        with open(stderr_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                if line.endswith("\n") and "DevTools listening on " in line:
                    ws_url = line.split("DevTools listening on ", 1)[1].strip()
                    parsed = urllib.parse.urlparse(ws_url)
                    if parsed.port:
                        return str(parsed.port)
    except (OSError, ValueError):
        pass
    return None

def wait_for_page_ws(proc, prof, stderr_path, timeout=30.0):
    started = time.monotonic()
    deadline = started + timeout
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    port = None
    last_err = None
    last_targets = None
    while time.monotonic() < deadline:
        rc = proc.poll()
        if rc is not None:
            raise RuntimeError(
                f"Chrome exited early with code {rc} after {time.monotonic() - started:.3f}s "
                f"(port={port!r}, last_err={last_err!r})\nstderr:\n{read_stderr_tail(stderr_path)}"
            )
        if port is None:
            port = discover_devtools_port(prof, stderr_path)
        if port is not None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            try:
                with opener.open(
                    f"http://127.0.0.1:{port}/json/list",
                    timeout=min(5.0, max(0.1, remaining)),
                ) as resp:
                    targets = json.loads(resp.read().decode("utf-8"))
                last_targets = targets
                if isinstance(targets, list):
                    for target in targets:
                        if (
                            isinstance(target, dict)
                            and target.get("type") == "page"
                            and isinstance(target.get("webSocketDebuggerUrl"), str)
                            and target["webSocketDebuggerUrl"]
                        ):
                            return target["webSocketDebuggerUrl"]
            except Exception as exc:
                last_err = f"{type(exc).__name__}: {exc}"
        time.sleep(0.05)
    elapsed = time.monotonic() - started
    raise RuntimeError(
        f"Chrome CDP page target not ready after {elapsed:.3f}s (limit {timeout:.3f}s, "
        f"returncode={proc.poll()!r}, port={port!r}, last_err={last_err!r}, "
        f"last_targets={last_targets!r})\nstderr:\n{read_stderr_tail(stderr_path)}"
    )

PENTEST_EXPR = """(async () => {
  if (!document.body) {
    throw new Error('document.body missing on ' + location.href + ' (readyState=' + document.readyState + ')');
  }
  const iframe = document.createElement('iframe');
  iframe.setAttribute('sandbox', 'allow-scripts');
  iframe.setAttribute('data-imp-pentest', '1');
  iframe.src = '/widget_frame';
  const readyEvents = [];
  const readyPromise = new Promise((resolve, reject) => {
    const cleanup = () => {
      clearTimeout(t);
      window.removeEventListener('message', onMsg);
      iframe.removeEventListener('error', onErr);
    };
    const onErr = () => {
      cleanup();
      reject(new Error('widget_frame iframe error event (href=' + location.href + ')'));
    };
    const onMsg = (ev) => {
      if (ev.source !== iframe.contentWindow || !ev.data || typeof ev.data !== 'object') return;
      readyEvents.push(ev.data);
      if (ev.data.type === 'widget.ready') {
        cleanup();
        resolve(ev.data);
      }
    };
    const t = setTimeout(() => {
      cleanup();
      reject(new Error(
        'widget.ready timeout after 25000ms (href=' + location.href +
        ', readyState=' + document.readyState +
        ', events=' + JSON.stringify(readyEvents) + ')'
      ));
    }, 25000);
    window.addEventListener('message', onMsg);
    iframe.addEventListener('error', onErr, { once: true });
  });
  document.body.appendChild(iframe);
  try {
    const ready = await readyPromise;

    const guestModuleJs = `
import { getResolvedTheme } from '@imp/theme';
import { defineBadge } from '@imp/components/badge.js';
import { isReducedMotion } from '@imp/core/motion';
import { can } from '@imp/core/doors';

export const mount = async (root, env) => {
  defineBadge();
  const theme = getResolvedTheme();
  const results = {
    originIsNull: window.origin === 'null',
    themeLoaded: typeof theme.scheme === 'string',
    rootScheme: document.documentElement.getAttribute('data-scheme'),
    computedColorScheme: getComputedStyle(document.documentElement).colorScheme,
    motionLoaded: typeof isReducedMotion === 'function',
    doorsLoaded: can('ui.read', { capabilities: ['ui.read'] }) === true,
    nonceLeakedInDom: !Array.from(document.querySelectorAll('script')).every((s) => !s.nonce && !s.getAttribute('nonce')),
    createObjectUrlBlocked: false,
    definePropertyBlocked: false,
    evalBlocked: false,
    inlineScriptBlocked: true,
    fetchBlocked: false,
    parentDocBlocked: false,
  };
  try {
    URL.createObjectURL(new Blob(['export const pwn = 1;'], { type: 'text/javascript' }));
  } catch (e) {
    results.createObjectUrlBlocked = e instanceof TypeError;
  }
  try {
    Object.defineProperty(URL, 'createObjectURL', { value: () => 'pwn' });
  } catch (e) {
    results.definePropertyBlocked = e instanceof TypeError;
  }
  try {
    eval('1 + 1');
  } catch (_e) {
    results.evalBlocked = true;
  }
  const evilScript = document.createElement('script');
  evilScript.textContent = 'window.__IMP_INLINE_XSS = true;';
  document.body.appendChild(evilScript);
  if (window.__IMP_INLINE_XSS) results.inlineScriptBlocked = false;
  try {
    await fetch('/api/health');
  } catch (_e) {
    results.fetchBlocked = true;
  }
  try {
    void window.parent.document.title;
  } catch (_e) {
    results.parentDocBlocked = true;
  }
  const badge = document.createElement('imp-badge');
  badge.textContent = env.surfaceId + ':' + theme.scheme;
  root.appendChild(badge);
  window.IMP_WIDGET.emit('widget.penetration_report', results);
};
`;

    const reportPromise = new Promise((resolve, reject) => {
      const events = [];
      const cleanup = () => {
        clearTimeout(t);
        window.removeEventListener('message', onMsg);
      };
      const onMsg = (ev) => {
        if (ev.source !== iframe.contentWindow || !ev.data || typeof ev.data !== 'object') return;
        events.push(ev.data);
        if (ev.data.type === 'widget.emit' && ev.data.kind === 'widget.penetration_report') {
          cleanup();
          resolve(ev.data.payload);
        } else if (
          ev.data.type === 'widget.error' &&
          (ev.data.error === 'Failed to load ESM widget module' ||
           ev.data.error === 'ESM widget missing export mount(root, env)')
        ) {
          cleanup();
          reject(new Error('widget_frame ESM mount failed: ' + JSON.stringify(events)));
        }
      };
      const t = setTimeout(() => {
        cleanup();
        reject(new Error('penetration timeout after 25000ms: ' + JSON.stringify(events)));
      }, 25000);
      window.addEventListener('message', onMsg);
    });

    iframe.contentWindow.postMessage({
      type: 'widget.init',
      id: 'pen-1',
      surfaceId: 'pentest-surface',
      theme: 'dark',
      moduleJs: guestModuleJs,
      capabilities: ['ui.read'],
    }, '*');

    const report = await reportPromise;
    return { ready, report };
  } finally {
    iframe.remove();
  }
})()"""

tmp_root = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or None
if tmp_root:
    os.makedirs(tmp_root, exist_ok=True)
prof = tempfile.mkdtemp(prefix="imp_wf_cdp_", dir=tmp_root)
stderr_path = os.path.join(prof, "chrome_stderr.log")
stderr_file = open(stderr_path, "wb")
p = None
try:
    p = subprocess.Popen(
        [
            chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--disable-dev-shm-usage", "--no-first-run", "--no-default-browser-check",
            "--no-proxy-server",
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,800",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL, stderr=stderr_file,
    )
    page_ws = wait_for_page_ws(p, prof, stderr_path, timeout=30.0)

    async def run():
        async with websockets.connect(
            page_ws,
            max_size=8_000_000,
            max_queue=None,
            open_timeout=30,
            ping_interval=None,
            close_timeout=5,
        ) as ws:
            cdp = CdpSession(
                ws,
                proc_status=p.poll,
                stderr_tail=lambda: read_stderr_tail(stderr_path),
            )
            await cdp.send("Inspector.enable", timeout=30.0)
            await cdp.send("Page.enable", timeout=30.0)
            await cdp.send("Page.setLifecycleEventsEnabled", {"enabled": True}, timeout=30.0)
            await cdp.send("Runtime.enable", timeout=30.0)
            await cdp.send("Log.enable", timeout=30.0)

            nav = await cdp.send("Page.navigate", {"url": target_url}, timeout=30.0)
            if nav.get("errorText"):
                raise CdpError(
                    "navigation_error",
                    "Page.navigate",
                    f"navigation to {target_url} failed: {nav.get('errorText')}",
                    details=cdp.diag(
                        method="Page.navigate",
                        extra={"target_url": target_url, "navigate_result": nav},
                    ),
                )

            val = await cdp.eval_value_when_ready(
                PENTEST_EXPR,
                label="widget_frame_penetration",
                expected_origin=expected_origin,
                loader_id=nav.get("loaderId"),
                attempt_timeout=60.0,
                total_timeout=90.0,
                max_attempts=3,
            )
            diag_json = lambda: json.dumps(cdp.diag(), default=str, sort_keys=True)
            assert isinstance(val, dict), f"expected dict result, got {val!r} | {diag_json()}"
            ready = val.get("ready")
            assert isinstance(ready, dict) and ready.get("importmap") is True, (
                f"expected ready.importmap is True, got {val!r} | {diag_json()}"
            )
            rep = val.get("report")
            assert isinstance(rep, dict), f"expected report dict, got {val!r} | {diag_json()}"
            for k in [
                "originIsNull", "themeLoaded", "motionLoaded", "doorsLoaded",
                "createObjectUrlBlocked", "definePropertyBlocked",
                "evalBlocked", "inlineScriptBlocked", "fetchBlocked", "parentDocBlocked",
            ]:
                assert rep.get(k) is True, (
                    f"failed penetration check {k}: {rep!r} | {diag_json()}"
                )
            assert rep.get("nonceLeakedInDom") is False, f"nonce leaked: {rep!r} | {diag_json()}"
            assert rep.get("rootScheme") == "dark", f"bad rootScheme: {rep!r} | {diag_json()}"
            assert rep.get("computedColorScheme") == "dark", (
                f"bad computedColorScheme: {rep!r} | {diag_json()}"
            )
            print("WIDGET_FRAME_SANDBOX_PASS")

    asyncio.run(run())
finally:
    if p is not None and p.poll() is None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            try:
                p.wait(timeout=5)
            except Exception:
                pass
    stderr_file.close()
    shutil.rmtree(prof, ignore_errors=True)
"#,
    );

    if let Some(out) = run_cdp_python_script(&py, &[&base_url]).await {
        assert!(
            out.status.success(),
            "widget_frame CDP test failed!\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("WIDGET_FRAME_SANDBOX_PASS"));
    } else {
        eprintln!("skipping widget_frame CDP test (chrome or websockets unavailable)");
    }

    u.end().await;
}


