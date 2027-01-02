//! Integration & Chrome CDP tests for `surface_verify`, `view_compiler`, `FrameStateStore`
//! (`t_pkg_10`), and `StaticUiHost` `<imp-frame>` CSP/nonce/single-use isolation.

#[allow(dead_code)]
mod common;

use common::{header_value, run_cdp_python_script, StaticUi};
use impromptu_ui::frame::is_hex128;
use impromptu_ui::surface_verify::{
    verify_view_spec_json, verify_widget_spec, WidgetVerifyOptions, WidgetVerifyRequest,
};
use serde_json::{json, Value};
use std::process::Command;

#[tokio::test]
async fn view_presets_retired_widget_frame_and_imp_frame_csp_nonce_hardening() {
    let u = StaticUi::start().await;
    for retired in [
        "/presets/tasks_board.view.json",
        "/core/view_spec.js",
        "/widget_frame",
        "/widget_frame?id=1",
    ] {
        let r = u.http("GET", retired, &[], None).await;
        assert_eq!(r.status, 404, "retired {retired} must return 404");
    }

    let origin = format!("http://{}", u.addr);
    let body = json!({"title": "T", "srcHtml": "<p id=\"ok\">hi</p>"}).to_string();
    assert_eq!(
        u.http(
            "POST",
            "/api/frame",
            &[("Origin", "https://evil.example"), ("Sec-Fetch-Site", "cross-site"), ("Content-Type", "application/json")],
            Some(&body),
        )
        .await
        .status,
        403
    );

    let mut nonces = Vec::new();
    for _ in 0..2 {
        let mint = u
            .http(
                "POST",
                "/api/frame",
                &[("Origin", &origin), ("Sec-Fetch-Site", "same-origin"), ("Content-Type", "application/json")],
                Some(&body),
            )
            .await;
        assert_eq!(mint.status, 201, "mint: {}", mint.body());
        let mv: Value = serde_json::from_str(mint.body()).unwrap();
        let url = mv["url"].as_str().expect("url");
        let cap = url.strip_prefix("/api/frame/").expect("cap prefix");
        assert!(is_hex128(cap), "cap={cap}");

        assert_eq!(
            u.http("GET", url, &[("Sec-Fetch-Dest", "document"), ("Sec-Fetch-Site", "same-origin")], None)
                .await
                .status,
            403
        );
        let ok = u
            .http("GET", url, &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")], None)
            .await;
        assert_eq!(ok.status, 200);
        let csp = header_value(&ok.headers, "content-security-policy").expect("CSP");
        assert!(csp.contains("default-src 'none'"), "csp={csp}");
        assert!(csp.contains("sandbox allow-scripts"), "csp={csp}");
        assert!(!csp.contains("allow-same-origin"), "csp={csp}");
        assert!(!csp.contains("unsafe-inline"), "csp={csp}");
        assert!(!csp.contains("blob:"), "csp={csp}");
        let nonce_pos = csp.find("'nonce-").expect("nonce in CSP") + 7;
        let nonce_end = nonce_pos + csp[nonce_pos..].find('\'').unwrap();
        nonces.push(csp[nonce_pos..nonce_end].to_string());

        // Single-use capability: replay returns 404.
        assert_eq!(
            u.http("GET", url, &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Site", "same-origin")], None)
                .await
                .status,
            404
        );
    }
    assert_ne!(nonces[0], nonces[1], "per-request CSP nonces must be distinct");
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

export const mount = async (root: HTMLElement): Promise<() => void> => {
  defineBadge();
  const theme = getResolvedTheme();
  const bridge = window.impFrame ? await window.impFrame.ready : undefined;
  const caps = bridge?.capabilities ?? { capabilities: [] };
  const unsub = bridge?.onSync(() => {}) ?? (() => {});
  const badge = document.createElement('imp-badge');
  badge.textContent = `${bridge?.frameId ?? 'local'}:${theme.scheme}:${isReducedMotion()}:${can('ui.read', caps)}`;
  root.appendChild(badge);
  bridge?.notifyReady();
  return unsub;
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
fn surface_verify_rejects_legacy_imp_sdk_and_imp_widget_confirm_one_way() {
    let legacy = WidgetVerifyRequest {
        title: "Legacy Bridge".into(),
        module_ts: r#"
import type { WidgetMount } from '@imp/sdk';
export const mount = async (root: HTMLElement): Promise<void> => {
  void root;
  await window.IMP_WIDGET.confirmOneWay({ title: 'Delete' });
};
"#
        .into(),
        reads: vec![],
        capabilities: vec!["ui.read".into()],
        tainted: false,
    };
    let errs = verify_widget_spec(&legacy, &WidgetVerifyOptions::default())
        .expect_err("legacy @imp/sdk and window.IMP_WIDGET.confirmOneWay must fail verification");
    assert!(
        errs.iter().any(|d| d.code == "forbidden_import" && d.message.contains("@imp/sdk")),
        "expected forbidden_import for @imp/sdk, got {errs:?}"
    );
    assert!(
        errs.iter().any(|d| d.code == "forbidden_legacy_bridge"),
        "expected forbidden_legacy_bridge, got {errs:?}"
    );
    assert!(
        errs.iter().any(|d| d.code == "forbidden_confirm"),
        "expected forbidden_confirm, got {errs:?}"
    );
}

#[test]
fn view_spec_rpc_sources_chart_atom_and_shortcuts_validation() {
    let valid_spec = json!({
        "v": 1, "id": "rpc-charts-demo", "title": "RPC Charts Demo", "layout": "stack",
        "capabilities": ["rpc.read:metrics", "rpc.call:metrics:dash"],
        "sources": {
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
                "kind": "chart", "id": "bar-chart", "source": "plugin_series", "label": "Requests by Kind",
                "unit": "req", "explain": "Count of sampled requests per kind", "chart_type": "bar",
                "x_path": "$row.kind", "y_path": "$row.count", "empty_label": "No samples"
            }
        ]
    });
    let verified = verify_view_spec_json(&valid_spec.to_string(), false)
        .unwrap_or_else(|e| panic!("expected valid RPC+chart ViewSpec to pass: {e:?}"));
    assert_eq!(verified.spec.atoms.len(), 2);

    // OD-6(B): ViewSpec caps direct sources at <= 8 (omitted, 1, and bounded scoped 2..=8 pass;
    // explicit empty, unscoped/unbounded multi-source, and >= 9 fail closed).
    let zero_source = json!({
        "v": 1, "id": "zero-src", "title": "Static Note", "layout": "stack",
        "atoms": [{ "kind": "text", "variant": "body", "template": "ready" }]
    });
    assert!(verify_view_spec_json(&zero_source.to_string(), false).is_ok());

    let two_source = json!({
        "v": 1, "id": "two-src", "title": "Multi Source", "layout": "stack",
        "capabilities": ["api.read:/api/state", "rpc.read:metrics"],
        "sources": {
            "api_nodes": { "rpc": { "endpoint": "/api/state", "query": { "limit": "50" }, "rows_path": "nodes", "poll_ms": 5000 } },
            "plugin_series": { "rpc": { "plugin": "metrics", "kind": "dash", "action": "query_series", "payload": { "window": "1h" }, "rows_path": "state.rows" } }
        },
        "atoms": [{ "kind": "text", "variant": "body", "template": "fan-in" }]
    });
    let unscoped_err = verify_view_spec_json(&two_source.to_string(), false)
        .expect_err("unbounded/unscoped multi-source ViewSpec must be rejected");
    assert!(unscoped_err.iter().any(|d| d.code == "unbounded_query"), "{unscoped_err:?}");
    assert!(unscoped_err.iter().any(|d| d.code == "missing_source_capability"), "{unscoped_err:?}");

    let mut nine_sources = serde_json::Map::new();
    for i in 0..9 {
        nine_sources.insert(
            format!("s{i}"),
            json!({ "capability": "state.read:state", "rpc": { "endpoint": "/api/state", "limit": 50 } }),
        );
    }
    let nine_spec = json!({
        "v": 1, "id": "nine-src", "title": "Too Many", "layout": "stack",
        "capabilities": ["ui.read", "state.read:state"],
        "sources": nine_sources,
        "atoms": [{ "kind": "text", "variant": "body", "template": "fan-in" }]
    });
    let multi_err = verify_view_spec_json(&nine_spec.to_string(), false)
        .expect_err("ViewSpec with > 8 sources must be rejected");
    assert!(
        multi_err.iter().any(|d| d.code == "too_many_sources"
            && d.hint.as_deref().is_some_and(|h| h.contains("aggregator block"))),
        "expected too_many_sources with aggregator block hint: {multi_err:?}"
    );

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

/// Shared stdlib-only Python CDP session helper used by `imp_frame_sandbox_esm_and_penetration_cdp`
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
fn frame_cdp_client_handles_errors_events_and_timeouts() {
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
async fn imp_frame_sandbox_esm_and_penetration_cdp() {
    let u = StaticUi::start().await;
    let base = format!("http://{}", u.addr);
    let py = r#"
import asyncio, json, os, socket, subprocess, sys, tempfile, time, urllib.request, websockets
base = sys.argv[1]
chrome = os.environ["IMP_CHROME_BIN"]
tcp_probe = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
tcp_probe.bind(("127.0.0.1", 0))
tcp_probe.listen(16)
tcp_probe.setblocking(False)
tcp_port = tcp_probe.getsockname()[1]
udp_probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp_probe.bind(("127.0.0.1", 0))
udp_probe.setblocking(False)
udp_port = udp_probe.getsockname()[1]
with tempfile.TemporaryDirectory() as prof:
    proc = subprocess.Popen(
        [chrome, "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port_file = os.path.join(prof, "DevToolsActivePort")
        dl = time.time() + 15
        while not os.path.isfile(port_file) and time.time() < dl:
            time.sleep(0.05)
        port = open(port_file).read().splitlines()[0].strip()
        tabs = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=5).read())
        ws_url = next(t["webSocketDebuggerUrl"] for t in tabs if t.get("type") == "page")
        async def main():
            async with websockets.connect(ws_url, max_size=4*1024*1024) as ws:
                seq = 0
                async def call(m, p=None):
                    nonlocal seq; seq += 1; cid = seq
                    await ws.send(json.dumps({"id": cid, "method": m, "params": p or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg["result"]
                await call("Page.enable")
                await call("Page.navigate", {"url": base + "/"})
                await asyncio.sleep(0.3)
                probe_origin = f"http://127.0.0.1:{tcp_port}"
                src_html = (
                    f'<link rel="preconnect" href="{probe_origin}">'
                    f'<link rel="dns-prefetch" href="//127.0.0.1:{tcp_port}">'
                    '<link rel="dns-prefetch" href="//evil.example">'
                    '<LINK REL="Stylesheet Preconnect" HREF="https://evil.example">'
                    f'<iframe srcdoc="<link rel=preconnect href={probe_origin}>"></iframe>'
                    '<meta http-equiv="x-dns-prefetch-control" content="on">'
                    '<p id="ok">isolated</p>'
                )
                src_mod = (
                    "let rtcThrew = false, wkThrew = false, defThrew = false;"
                    f"try {{ new RTCPeerConnection({{iceServers:[{{urls:'stun:evil.example'}},{{urls:'stun:127.0.0.1:{udp_port}'}}]}}); }} catch (_) {{ rtcThrew = true; }}"
                    f"try {{ new webkitRTCPeerConnection({{iceServers:[{{urls:'stun:127.0.0.1:{udp_port}'}}]}}); }} catch (_) {{ wkThrew = true; }}"
                    "try { Object.defineProperty(window, 'RTCPeerConnection', {value: 1}); } catch (_) { defThrew = true; }"
                    "const sub = document.createElement('iframe'); document.body.appendChild(sub);"
                    "const hrefs = Array.from(document.querySelectorAll('link')).map((l) => l.getAttribute('href') || '');"
                    "const metas = Array.from(document.querySelectorAll('meta[http-equiv=\"x-dns-prefetch-control\" i]')).map((m) => m.getAttribute('content'));"
                    "window.parent.postMessage({penProbe: true, rtcThrew, wkThrew, defThrew, "
                    "subBlocked: !sub.isConnected && sub.contentWindow === null && window.length === 0, "
                    "hrefs, metas, iframes: document.querySelectorAll('iframe').length, "
                    "okText: document.getElementById('ok')?.textContent}, '*');"
                )
                expr = f"""(async () => {{
                    const r = await fetch('/api/frame', {{
                        method: 'POST',
                        headers: {{'Content-Type': 'application/json'}},
                        body: JSON.stringify({{title: 'Pen', srcHtml: {json.dumps(src_html)}, srcModule: {json.dumps(src_mod)}}})
                    }});
                    if (r.status !== 201) return {{err: 'mint ' + r.status}};
                    const {{url}} = await r.json();
                    const f = document.createElement('iframe');
                    f.sandbox = 'allow-scripts';
                    const probeP = new Promise((ok, no) => {{
                        const tm = setTimeout(() => no(new Error('probe timeout')), 8000);
                        window.addEventListener('message', function onM(ev) {{
                            if (ev.source === f.contentWindow && ev.data && ev.data.penProbe) {{
                                clearTimeout(tm); window.removeEventListener('message', onM); ok(ev.data);
                            }}
                        }});
                    }});
                    const loaded = new Promise((ok) => {{ f.onload = ok; }});
                    f.src = url;
                    document.body.appendChild(f);
                    const [, probe] = await Promise.all([loaded, probeP]);
                    let blocked = false;
                    try {{ void f.contentDocument.body; }} catch (_) {{ blocked = true; }}
                    if (f.contentDocument === null) blocked = true;
                    const replay = await fetch(url);
                    return {{blocked, replayStatus: replay.status, probe}};
                }})()"""
                res = await call("Runtime.evaluate", {
                    "awaitPromise": True, "returnByValue": True, "expression": expr,
                })
                assert "exceptionDetails" not in res, res
                val = res["result"]["value"]
                assert val.get("blocked") is True, val
                assert val.get("replayStatus") in (403, 404), val
                pr = val["probe"]
                assert pr["rtcThrew"] and pr["wkThrew"] and pr["defThrew"] and pr["subBlocked"], pr
                assert pr["iframes"] == 0 and pr["metas"] == ["off"] and pr["okText"] == "isolated", pr
                assert any("ui/theme.css" in h for h in pr["hrefs"]), pr
                assert not any("evil.example" in h or f":{tcp_port}" in h for h in pr["hrefs"]), pr
                await asyncio.sleep(0.15)
                tcp_conns = 0
                while True:
                    try:
                        conn, _ = tcp_probe.accept()
                        conn.close()
                        tcp_conns += 1
                    except BlockingIOError:
                        break
                udp_pkts = 0
                while True:
                    try:
                        udp_probe.recvfrom(4096)
                        udp_pkts += 1
                    except BlockingIOError:
                        break
                assert tcp_conns == 0 and udp_pkts == 0, (tcp_conns, udp_pkts)
                print(json.dumps({**val, "tcpConns": tcp_conns, "udpPkts": udp_pkts}))
        asyncio.run(main())
    finally:
        tcp_probe.close()
        udp_probe.close()
        proc.terminate()
        try: proc.wait(timeout=5)
        except subprocess.TimeoutExpired: proc.kill()
"#;
    if let Some(out) = run_cdp_python_script(py, &[&base]).await {
        assert!(
            out.status.success(),
            "imp-frame CDP failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    } else {
        eprintln!("skipping imp-frame CDP test (chrome or websockets unavailable)");
    }
    u.end().await;
}

fn find_optional_node_bin() -> Option<String> {
    if let Ok(explicit) = std::env::var("NODE_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let ok = Command::new(trimmed)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(
                ok,
                "explicit NODE_BIN={trimmed} missing or not executable"
            );
            return Some(trimmed.to_string());
        }
    }
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
        .then(|| "node".to_string())
}

fn collect_doc_nodes(doc: &impromptu_ui::UiDocument) -> Vec<&impromptu_ui::UiNode> {
    fn walk<'a>(n: &'a impromptu_ui::UiNode, out: &mut Vec<&'a impromptu_ui::UiNode>) {
        out.push(n);
        if let Some(ref each) = n.each {
            walk(&each.template, out);
        }
        for c in n.children.iter().flatten() {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    for n in &doc.nodes {
        walk(n, &mut out);
    }
    if let impromptu_ui::view_compiler::UiRoot::Node(ref r) = doc.root {
        walk(r, &mut out);
    }
    out
}

fn all_twelve_atoms_view_spec(tainted: bool) -> serde_json::Value {
    json!({
        "v": 1,
        "id": "ops.all-twelve",
        "title": "All Twelve Atoms",
        "layout": "stack",
        "tainted": tainted,
        "capabilities": [
            "store.read:node:task",
            "store.write:node:task",
            "store.delete:node:task",
            "ui.read"
        ],
        "params": {
            "q": { "type": "string", "default": "" },
            "status": { "type": "string", "default": "todo" },
            "sort": { "type": "string", "default": "newest" }
        },
        "sources": {
            "tasks": {
                "read": { "Nodes": { "tags": ["task"], "limit": 25 } },
                "sort": { "path": "$row.updated_at", "dir": "desc" }
            }
        },
        "actions": {
            "peek_task": {
                "label": "Peek",
                "door": "read",
                "capability": "ui.read",
                "target": "ui.inspect"
            },
            "tag_task": {
                "label": "Tag Task",
                "door": "two_way",
                "capability": "store.write:node:task",
                "target": "store.tags.add",
                "args": { "id": "$arg.id", "tags": ["task"] }
            },
            "delete_task": {
                "label": "Delete Task",
                "door": "one_way",
                "capability": "store.delete:node:task",
                "target": "store.tags.remove",
                "args": { "id": "task-1", "tags": ["task"] },
                "confirm": {
                    "title": "Delete task?",
                    "summary": "Remove task tag permanently.",
                    "blast_radius": "1 task node",
                    "confirm_label": "Delete",
                    "tone": "bad"
                }
            }
        },
        "atoms": [
            {
                "kind": "filter_bar",
                "id": "filters",
                "source": "tasks",
                "search_param": "q",
                "placeholder": "Filter tasks",
                "filters": [{
                    "param": "status",
                    "label": "Status",
                    "options": [
                        { "id": "todo", "label": "To Do" },
                        { "id": "done", "label": "Done" }
                    ]
                }],
                "sort_param": "sort",
                "sort_options": [
                    { "id": "newest", "label": "Newest" },
                    { "id": "oldest", "label": "Oldest" }
                ]
            },
            {
                "kind": "metric_chip",
                "id": "kpi-total",
                "label": "Failing Tasks",
                "source": "tasks",
                "agg": "count",
                "unit": "tasks",
                "explain": "Count of active task nodes",
                "tone": "bad",
                "empty_label": "No tasks"
            },
            {
                "kind": "text",
                "id": "banner",
                "variant": "banner",
                "title": "Status",
                "template": "Live Store feed",
                "tone": "bad"
            },
            {
                "kind": "list",
                "id": "task-list",
                "source": "tasks",
                "row_key": "$row.id",
                "primary": "$row.body.title",
                "secondary": "$row.body.status",
                "badge": "$row.body.priority",
                "empty_label": "No list items",
                "select_as": "selected",
                "row_actions": ["tag_task"]
            },
            {
                "kind": "feed",
                "id": "task-feed",
                "source": "tasks",
                "row_key": "$row.id",
                "author": "$row.owner",
                "body": "$row.body.title",
                "empty_label": "No feed messages",
                "select_as": "selected_msg"
            },
            {
                "kind": "table",
                "id": "task-table",
                "source": "tasks",
                "row_key": "$row.id",
                "columns": [
                    { "key": "title", "label": "Title", "path": "$row.body.title", "empty_label": "Untitled" },
                    { "key": "lat", "label": "Latency", "path": "$row.body.latency", "numeric": true, "format": "compact" }
                ],
                "select_as": "selected_row",
                "empty_label": "No table rows"
            },
            {
                "kind": "board",
                "id": "task-board",
                "source": "tasks",
                "row_key": "$row.id",
                "lane_path": "$row.body.status",
                "lanes": [
                    { "id": "todo", "label": "To Do", "tone": "warn" },
                    { "id": "blocked", "label": "Blocked", "tone": "bad" }
                ],
                "card_title": "$row.body.title",
                "card_meta": "$row.owner",
                "move_action": "tag_task",
                "empty_lane_label": "Empty lane"
            },
            {
                "kind": "kv",
                "id": "task-kv",
                "source": "tasks",
                "title": "Top Task",
                "fields": [
                    { "label": "Title", "path": "$row.body.title", "empty_label": "None" },
                    { "label": "Latency", "path": "$row.body.latency", "format": "duration" }
                ],
                "empty_label": "No details"
            },
            {
                "kind": "sparkline",
                "id": "lat-spark",
                "source": "tasks",
                "value_path": "$row.body.latency",
                "label": "Latency Trend",
                "unit": "ms",
                "explain": "Per-task latency samples",
                "tone": "bad",
                "fill": true,
                "show_min_max": true,
                "empty_label": "No sparkline data"
            },
            {
                "kind": "chart",
                "id": "lat-chart",
                "source": "tasks",
                "label": "Latency Chart",
                "unit": "ms",
                "explain": "Task latency distribution",
                "chart_type": "line",
                "x_path": "$row.id",
                "empty_label": "No chart points",
                "series": [
                    { "key": "p95", "label": "p95", "value_path": "$row.body.latency", "tone": "bad" }
                ]
            },
            {
                "kind": "button",
                "id": "btn-tag",
                "label": "Tag Selected",
                "action_id": "tag_task",
                "args": { "id": "task-1" },
                "variant": "primary"
            },
            {
                "kind": "confirm_gate",
                "id": "gate-delete",
                "action_id": "delete_task",
                "trigger_label": "Delete Task",
                "title": "Confirm permanent delete",
                "summary": "Removes the task tag irreversibly.",
                "blast_radius": "task-1 (1 node)",
                "confirm_label": "Delete Now",
                "cancel_label": "Keep",
                "tone": "bad"
            }
        ]
    })
}

#[test]
fn view_compiler_lowers_all_12_atoms_actions_aggregates_rpc_taint_and_caps() {
    use impromptu_ui::surface_verify::MetricAgg;
    use impromptu_ui::{
        compile_view_spec_json, compile_view_spec_json_with_options, compute_metric_agg,
        validate_ui_document, MountMode, UiNode, ViewCompileErrorCode, ViewCompileOptions,
    };
    use std::collections::BTreeMap;

    // OD-1(A): `clients/web/core/view_spec.ts` remains deleted; compilation lives purely in Rust.
    let view_spec_ts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("core/view_spec.ts");
    assert!(!view_spec_ts.exists(), "clients/web/core/view_spec.ts must stay absent");

    let sample_rows = vec![
        json!({ "id": "task-1", "owner": "lead", "body": { "title": "Alpha", "status": "todo", "priority": "P1", "latency": 10.0, "ok": true } }),
        json!({ "id": "task-2", "owner": "worker", "body": { "title": "Beta", "status": "blocked", "priority": "P2", "latency": 30.0, "ok": false } }),
    ];
    let opts = ViewCompileOptions {
        source_snapshots: BTreeMap::from([("tasks".to_string(), sample_rows.clone())]),
        ..Default::default()
    };
    let spec_str = all_twelve_atoms_view_spec(false).to_string();

    for mode in [MountMode::Inline, MountMode::Widget, MountMode::Layout] {
        let doc = compile_view_spec_json_with_options(&spec_str, mode, false, &opts)
            .unwrap_or_else(|e| panic!("compile in {mode:?} failed: {e:?}"));
        let nodes = collect_doc_nodes(&doc);
        let by_id: BTreeMap<&str, &UiNode> = nodes.iter().map(|n| (n.id.as_str(), *n)).collect();

        // Zero `<imp-confirm-gate>` in any mode; ConfirmGate -> `<imp-button>` + one-way confirm.
        assert!(nodes.iter().all(|n| n.tag != "imp-confirm-gate"));
        let gate = by_id["gate-delete"];
        assert_eq!(gate.tag, "imp-button");
        assert_eq!(gate.props["door"], json!("one-way"));
        assert_eq!(gate.props["tone"], json!("danger"));
        assert_eq!(gate.props["variant"], json!("danger"));
        assert_eq!(gate.props["cancel-label"], json!("Keep"));
        let gate_cmd_id = &gate.on["imp-action"].command;
        let gate_cmd = doc.commands.iter().find(|c| &c.id == gate_cmd_id).expect("gate command");
        assert_eq!(gate_cmd.door, "one-way");
        let cfm = gate_cmd.confirm.as_ref().expect("one-way confirm");
        assert_eq!(cfm.title, "Confirm permanent delete");
        assert_eq!(cfm.target.as_deref(), Some("task-1 (1 node)"));
        assert_eq!(cfm.action_label.as_deref(), Some("Delete Now"));
        assert_eq!(cfm.tone.as_deref(), Some("danger"));

        // Board & Kv lower to `<imp-stack>` in inline (zero `<imp-grid>`) and `<imp-grid>` in widget/layout.
        let kv_fields = by_id["task-kv-fields"];
        if mode == MountMode::Inline {
            assert!(nodes.iter().all(|n| n.tag != "imp-grid"), "inline emitted imp-grid");
            assert_eq!(by_id["task-board"].tag, "imp-stack");
            assert_eq!(kv_fields.tag, "imp-stack");
        } else {
            assert_eq!(by_id["task-board"].tag, "imp-grid");
            assert_eq!(kv_fields.tag, "imp-grid");
        }

        // Remaining atoms, `unit`/`explain`/`empty-label` preservation, `'bad'` -> `'danger'`, kebab-case doors.
        assert_eq!(by_id["task-list"].tag, "imp-list");
        assert_eq!(by_id["task-list"].props["empty-label"], json!("No list items"));
        assert_eq!(by_id["task-feed"].tag, "imp-feed");
        assert_eq!(by_id["task-feed"].props["empty-label"], json!("No feed messages"));
        assert_eq!(by_id["task-table"].tag, "imp-table");
        assert_eq!(by_id["task-table"].props["empty-label"], json!("No table rows"));
        assert_eq!(by_id["task-kv"].tag, "imp-section");
        assert_eq!(by_id["task-kv"].props["empty-label"], json!("No details"));
        assert_eq!(by_id["filters"].tag, "imp-toolbar");
        assert_eq!(by_id["filters"].props["overflow"], json!("false"));
        assert_eq!(by_id["filters-search"].tag, "imp-filter-box");
        assert_eq!(by_id["filters-search"].props["open"], json!(true));
        assert_eq!(by_id["filters-filter-0"].tag, "imp-select");
        assert_eq!(by_id["banner"].tag, "imp-callout");
        assert_eq!(by_id["banner"].props["tone"], json!("danger"));
        for (aid, tag, unit, explain, empty) in [
            ("kpi-total", "imp-kpi", "tasks", "Count of active task nodes", "No tasks"),
            ("lat-spark", "imp-sparkline", "ms", "Per-task latency samples", "No sparkline data"),
            ("lat-chart", "imp-plot", "ms", "Task latency distribution", "No chart points"),
        ] {
            let n = by_id[aid];
            assert_eq!(n.tag, tag);
            assert_eq!(n.props["unit"], json!(unit));
            assert_eq!(n.props["explain"], json!(explain));
            assert_eq!(n.props["empty-label"], json!(empty));
        }
        assert_eq!(by_id["kpi-total"].props["tone"], json!("danger"));
        assert_eq!(by_id["lat-spark"].props["tone"], json!("danger"));
        assert_eq!(by_id["lat-spark"].props["values"], json!([10.0, 30.0]));
        assert_eq!(by_id["lat-chart"].props["marks"][0]["tone"], json!("danger"));
        assert_eq!(by_id["btn-tag"].tag, "imp-button");
        assert_eq!(by_id["btn-tag"].props["door"], json!("two-way"));
        assert!(doc.commands.iter().all(|c| matches!(c.door.as_str(), "read" | "two-way" | "one-way")));
        let tag_cmd = doc.commands.iter().find(|c| c.title == "Tag Task").expect("Tag Task cmd");
        assert_eq!(tag_cmd.door, "two-way");
        assert_eq!(tag_cmd.capabilities, vec!["state.write:task".to_string()]);
        assert_eq!(
            json!(tag_cmd.op),
            json!({ "AddTags": { "id": { "$ref": "args.id" }, "tags": ["task"] } })
        );
    }

    // Text heading/body/muted variants -> `<imp-markdown>`.
    let text_doc = compile_view_spec_json(
        &json!({
            "v": 1, "id": "text-variants", "title": "Text", "layout": "stack",
            "atoms": [
                { "kind": "text", "id": "h", "variant": "heading", "template": "Overview" },
                { "kind": "text", "id": "b", "variant": "body", "template": "Hello" },
                { "kind": "text", "id": "m", "variant": "muted", "template": "Subtle", "tone": "bad" }
            ]
        })
        .to_string(),
        MountMode::Inline,
        false,
    )
    .expect("text variants compile");
    let tnodes = collect_doc_nodes(&text_doc);
    assert_eq!(tnodes.iter().filter(|n| n.tag == "imp-markdown").count(), 3);
    assert_eq!(tnodes.iter().find(|n| n.id == "m").unwrap().props["tone"], json!("danger"));

    // DeclarativeCommand.call + `plugin.action:<target>` + snapshot RpcSourceSpec (zero fetch).
    let rpc_spec = json!({
        "v": 1, "id": "plugin.call-demo", "title": "Plugin Call Demo", "layout": "stack",
        "params": { "window": { "type": "string", "default": "1h" } },
        "sources": {
            "series": {
                "rpc": {
                    "plugin": "metrics", "kind": "dash", "action": "list",
                    "payload": {}, "rows_path": "data.rows"
                },
                "where": [{ "path": "$row.active", "op": "eq", "value": true }],
                "sort": { "path": "$row.val", "dir": "asc" }
            }
        },
        "actions": {
            "sync_rpc": {
                "label": "Sync RPC",
                "door": "two_way",
                "capability": "rpc.call:metrics:dash",
                "target": "rpc:metrics:dash:sync",
                "args": { "window": "$params.window", "id": "$row.id" }
            },
            "pin_item": {
                "label": "Pin Item",
                "door": "one_way",
                "capability": "plugin.action:knowledge.viewer.pin",
                "target": "knowledge.viewer.pin",
                "args": { "force": true },
                "confirm": {
                    "title": "Pin item",
                    "summary": "Pin into shared workspace.",
                    "blast_radius": "1 workspace",
                    "confirm_label": "Pin"
                }
            }
        },
        "atoms": [
            { "kind": "metric_chip", "id": "m-sum", "label": "Sum", "source": "series", "agg": "sum", "value_path": "$row.val", "unit": "ms", "explain": "Sum", "empty_label": "n/a" },
            { "kind": "metric_chip", "id": "m-avg", "label": "Avg", "source": "series", "agg": "avg", "value_path": "$row.val", "unit": "ms", "explain": "Avg", "empty_label": "n/a" },
            { "kind": "metric_chip", "id": "m-min", "label": "Min", "source": "series", "agg": "min", "value_path": "$row.val", "unit": "ms", "explain": "Min", "empty_label": "n/a" },
            { "kind": "metric_chip", "id": "m-max", "label": "Max", "source": "series", "agg": "max", "value_path": "$row.val", "unit": "ms", "explain": "Max", "empty_label": "n/a" },
            { "kind": "metric_chip", "id": "m-pct", "label": "Pct", "source": "series", "agg": "pct", "value_path": "$row.ok", "unit": "%", "explain": "Pct", "empty_label": "n/a" },
            { "kind": "metric_chip", "id": "m-empty", "label": "Empty", "source": "series", "agg": "avg", "value_path": "$row.missing", "unit": "ms", "explain": "Missing", "empty_label": "no samples" },
            { "kind": "button", "id": "b-sync", "label": "Sync", "action_id": "sync_rpc" },
            { "kind": "button", "id": "b-pin", "label": "Pin", "action_id": "pin_item" }
        ]
    });
    let rpc_opts = ViewCompileOptions {
        rpc_payloads: BTreeMap::from([(
            "series".to_string(),
            json!({
                "data": {
                    "rows": [
                        { "id": "r2", "active": true, "val": 40.0, "ok": false, "__proto__": { "polluted": 1 }, "constructor": "bad" },
                        { "id": "r1", "active": true, "val": 20.0, "ok": true },
                        { "id": "r3", "active": false, "val": 999.0, "ok": true }
                    ]
                }
            }),
        )]),
        ..Default::default()
    };
    let rpc_doc = compile_view_spec_json_with_options(
        &rpc_spec.to_string(),
        MountMode::Widget,
        false,
        &rpc_opts,
    )
    .expect("rpc + call compile");
    assert!(rpc_doc.queries.is_empty(), "RpcSourceSpec must use snapshot form, not queries");
    let rpc_json = serde_json::to_string(&rpc_doc).unwrap();
    assert!(!rpc_json.contains("fetch(") && !rpc_json.contains("__proto__") && !rpc_json.contains("\"constructor\""));
    let sync_cmd = rpc_doc.commands.iter().find(|c| c.title == "Sync RPC").unwrap();
    assert_eq!(sync_cmd.capabilities, vec!["plugin.action:metrics.dash.sync".to_string()]);
    assert_eq!(
        json!(sync_cmd.op),
        json!({
            "call": {
                "method": "metrics.dash.sync",
                "args": { "id": { "$ref": "args.id" }, "window": { "$ref": "param.window" } }
            }
        })
    );
    let pin_cmd = rpc_doc.commands.iter().find(|c| c.title == "Pin Item").unwrap();
    assert_eq!(pin_cmd.door, "one-way");
    assert_eq!(pin_cmd.capabilities, vec!["plugin.action:knowledge.viewer.pin".to_string()]);
    assert_eq!(
        json!(pin_cmd.op),
        json!({ "call": { "method": "knowledge.viewer.pin", "args": { "force": true } } })
    );
    let mf = rpc_doc.capabilities.as_ref().unwrap();
    assert!(mf.capabilities.contains(&"plugin.action:metrics.dash.sync".to_string()));
    assert!(mf.capabilities.contains(&"plugin.action:knowledge.viewer.pin".to_string()));

    let rnodes: BTreeMap<_, _> = collect_doc_nodes(&rpc_doc).into_iter().map(|n| (n.id.as_str(), n)).collect();
    assert_eq!(rnodes["m-sum"].props["value"], json!(60.0));
    assert_eq!(rnodes["m-avg"].props["value"], json!(30.0));
    assert_eq!(rnodes["m-min"].props["value"], json!(20.0));
    assert_eq!(rnodes["m-max"].props["value"], json!(40.0));
    assert_eq!(rnodes["m-pct"].props["value"], json!(50.0));
    assert_eq!(rnodes["m-empty"].props["value"], json!("no samples"));

    // Non-count aggregate edge cases: empty, NaN/Inf, zero-denominator, negative zero.
    for agg in [MetricAgg::Sum, MetricAgg::Avg, MetricAgg::Min, MetricAgg::Max, MetricAgg::Pct] {
        assert_eq!(compute_metric_agg(agg, &[], Some("$row.v")), None);
        assert_eq!(compute_metric_agg(agg, &[json!({"v": "nan"}), json!({"v": null})], Some("$row.v")), None);
    }
    assert_eq!(
        impromptu_ui::view_compiler::compute_metric_agg_f64(
            MetricAgg::Avg,
            &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 4.0, 8.0]
        ),
        Some(6.0)
    );
    assert_eq!(
        impromptu_ui::view_compiler::compute_metric_agg_f64(MetricAgg::Pct, &[f64::NAN]),
        None
    );
    assert_eq!(impromptu_ui::view_compiler::compute_metric_pct(5.0, 0.0), None);
    assert_eq!(impromptu_ui::view_compiler::compute_metric_pct(f64::NAN, 10.0), None);
    assert_eq!(impromptu_ui::view_compiler::compute_metric_pct(0.0, 4.0), Some(0.0));

    // Wildcard call target rejected fail-closed.
    let bad_call = json!({
        "v": 1, "id": "bad-call", "title": "Bad Call", "layout": "stack",
        "actions": { "wild": { "label": "Wild", "door": "two_way", "capability": "ui.read", "target": "metrics.dash.*" } },
        "atoms": [{ "kind": "button", "label": "Wild", "action_id": "wild" }]
    });
    assert_eq!(
        compile_view_spec_json(&bad_call.to_string(), MountMode::Widget, false).unwrap_err().code,
        ViewCompileErrorCode::CapabilityDenied
    );

    // Tainted spec: clamps `tainted: true`, drops all non-read & plugin.action commands, disables mutating buttons.
    let tainted_doc = compile_view_spec_json_with_options(
        &all_twelve_atoms_view_spec(true).to_string(),
        MountMode::Widget,
        false,
        &opts,
    )
    .expect("tainted compile");
    let tmf = tainted_doc.capabilities.as_ref().unwrap();
    assert_eq!(tmf.tainted, Some(true));
    assert!(tmf.writes.is_none());
    assert!(tmf.capabilities.iter().all(|c| c == "ui.read" || c == "state.read" || c.starts_with("state.read:")));
    assert!(tainted_doc.commands.iter().all(|c| c.door == "read"));
    assert_eq!(tainted_doc.commands.len(), 1);
    let tmap: BTreeMap<_, _> = collect_doc_nodes(&tainted_doc).into_iter().map(|n| (n.id.as_str(), n)).collect();
    assert_eq!(tmap["btn-tag"].props["disabled"], json!(true));
    assert!(tmap["btn-tag"].on.is_empty());
    assert_eq!(tmap["gate-delete"].props["disabled"], json!(true));
    assert!(tmap["gate-delete"].on.is_empty());

    // Tainted override also drops plugin.action call commands (even door: read).
    let tainted_call = compile_view_spec_json(
        &json!({
            "v": 1, "id": "tainted-call", "title": "Tainted Call", "layout": "stack",
            "actions": {
                "read_call": { "label": "Read Call", "door": "read", "capability": "plugin.action:metrics.dash.get", "target": "metrics.dash.get" },
                "mut_call": { "label": "Mut Call", "door": "two_way", "capability": "plugin.action:metrics.dash.set", "target": "metrics.dash.set" }
            },
            "atoms": [
                { "kind": "button", "id": "b1", "label": "R", "action_id": "read_call" },
                { "kind": "button", "id": "b2", "label": "M", "action_id": "mut_call" }
            ]
        })
        .to_string(),
        MountMode::Widget,
        true,
    )
    .expect("tainted call clamped");
    assert!(tainted_call.commands.is_empty());
    assert_eq!(tainted_call.capabilities.as_ref().unwrap().tainted, Some(true));

    // MODES caps: inline max_nodes (64), max_depth (8), max_bytes (32 KiB), max_queries (4), disallowed tags, unsafe URL, proto key.
    let many_boards = json!({
        "v": 1, "id": "too-many-nodes", "title": "Too Many Nodes", "layout": "stack",
        "sources": { "s": { "read": { "Nodes": { "tags": ["task"] } } } },
        "atoms": (0..12).map(|i| json!({
            "kind": "board", "id": format!("b-{i}"), "source": "s", "row_key": "$row.id",
            "lane_path": "$row.body.status",
            "lanes": [
                { "id": "a", "label": "A" },
                { "id": "b", "label": "B" },
                { "id": "c", "label": "C" }
            ],
            "card_title": "$row.body.title"
        })).collect::<Vec<_>>()
    });
    assert_eq!(
        compile_view_spec_json(&many_boards.to_string(), MountMode::Inline, false).unwrap_err().code,
        ViewCompileErrorCode::MaxNodes
    );
    assert!(compile_view_spec_json(&many_boards.to_string(), MountMode::Widget, false).is_ok());

    // Oversized snapshot trips inline 32 KiB size cap fail-closed.
    let big_opts = ViewCompileOptions {
        rpc_payloads: BTreeMap::from([(
            "api".to_string(),
            json!((0..400).map(|i| json!({ "id": format!("row-{i}"), "msg": "x".repeat(90) })).collect::<Vec<_>>()),
        )]),
        ..Default::default()
    };
    let big_rpc = json!({
        "v": 1, "id": "big-inline", "title": "Big Inline", "layout": "stack",
        "sources": { "api": { "rpc": { "endpoint": "/api/state" } } },
        "atoms": [{ "kind": "list", "source": "api", "row_key": "$row.id", "primary": "$row.msg", "empty_label": "Empty" }]
    });
    assert_eq!(
        compile_view_spec_json_with_options(&big_rpc.to_string(), MountMode::Inline, false, &big_opts)
            .unwrap_err()
            .code,
        ViewCompileErrorCode::SizeLimit
    );

    // Deep node chain trips max_depth (8 in inline, 12 in widget).
    let mut deep = UiNode::new("n-9", "imp-badge");
    for i in (1..9).rev() {
        let mut parent = UiNode::new(format!("n-{i}"), "imp-stack");
        parent.children = Some(vec![deep]);
        deep = parent;
    }
    let mut sample_doc = text_doc.clone();
    sample_doc.root = impromptu_ui::view_compiler::UiRoot::Node(Box::new(deep));
    assert_eq!(
        validate_ui_document(&sample_doc, MountMode::Inline).unwrap_err().code,
        ViewCompileErrorCode::MaxDepth
    );
    assert!(validate_ui_document(&sample_doc, MountMode::Widget).is_ok());

    // Disallowed tag, unsafe URL, and blocked/proto prop key fail closed.
    let mut bad_gate = text_doc.clone();
    bad_gate.root = impromptu_ui::view_compiler::UiRoot::Node(Box::new(UiNode::new("root", "imp-confirm-gate")));
    assert_eq!(
        validate_ui_document(&bad_gate, MountMode::Layout).unwrap_err().code,
        ViewCompileErrorCode::DisallowedTag
    );
    let mut bad_url = text_doc.clone();
    let mut link = UiNode::new("root", "imp-button");
    link.props.insert("href".into(), json!("javascript:alert(1)"));
    bad_url.root = impromptu_ui::view_compiler::UiRoot::Node(Box::new(link));
    assert_eq!(
        validate_ui_document(&bad_url, MountMode::Widget).unwrap_err().code,
        ViewCompileErrorCode::UnsafeUrl
    );
    let mut bad_prop = text_doc.clone();
    let mut pnode = UiNode::new("root", "imp-stack");
    pnode.props.insert("innerHTML".into(), json!("<b>x</b>"));
    bad_prop.root = impromptu_ui::view_compiler::UiRoot::Node(Box::new(pnode));
    assert_eq!(
        validate_ui_document(&bad_prop, MountMode::Widget).unwrap_err().code,
        ViewCompileErrorCode::ProtoKey
    );
    let mut too_many_q = text_doc;
    for i in 0..5 {
        too_many_q.queries.insert(
            format!("q{i}"),
            impromptu_ui::UiQuerySpec::Nodes {
                owner: None, tags: vec!["task".into()], any_tags: vec![], exclude_tags: vec![],
                order_by: None, limit: Some(5),
            },
        );
    }
    assert_eq!(
        validate_ui_document(&too_many_q, MountMode::Inline).unwrap_err().code,
        ViewCompileErrorCode::MaxQueries
    );

    // Call method parity with `clients/web/core/mount.ts` `isMethod` (dotted alpha-leading segments, <= 128 chars).
    for bad_target in ["metrics:dash.sync", "1metrics.dash", "metrics.1dash", &format!("a.{}", "b".repeat(127))] {
        let bad_call = json!({
            "v": 1, "id": "bad-call", "title": "Bad Call", "layout": "stack",
            "actions": { "run": { "label": "Run", "door": "two_way", "capability": format!("plugin.action:{bad_target}"), "target": bad_target } },
            "atoms": [{ "kind": "button", "id": "b", "label": "Run", "action_id": "run" }]
        });
        assert!(compile_view_spec_json(&bad_call.to_string(), MountMode::Widget, false).is_err(), "{bad_target}");
    }
}

#[test]
fn view_compiler_all_12_atoms_mount_cleanly_in_real_mount_js() {
    use impromptu_ui::{compile_view_spec_json_with_options, MountMode, ViewCompileOptions};
    use std::collections::BTreeMap;

    let Some(node_bin) = find_optional_node_bin() else {
        eprintln!("skipping real mount.js check (NODE_BIN / node not in PATH)");
        return;
    };
    let mount_js = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("core/dist/mount.js");
    if !mount_js.is_file() {
        eprintln!("skipping real mount.js check ({} absent in hermetic runfiles)", mount_js.display());
        return;
    }

    let rows = vec![
        json!({ "id": "task-1", "owner": "lead", "body": { "title": "Alpha", "status": "todo", "priority": "P1", "latency": 12.5 } }),
        json!({ "id": "task-2", "owner": "worker", "body": { "title": "Beta", "status": "blocked", "priority": "P2", "latency": 27.5 } }),
    ];
    let opts = ViewCompileOptions {
        source_snapshots: BTreeMap::from([("tasks".to_string(), rows.clone())]),
        ..Default::default()
    };
    let spec = all_twelve_atoms_view_spec(false).to_string();
    let widget_doc = compile_view_spec_json_with_options(&spec, MountMode::Widget, false, &opts).unwrap();
    let inline_doc = compile_view_spec_json_with_options(&spec, MountMode::Inline, false, &opts).unwrap();
    let layout_doc = compile_view_spec_json_with_options(&spec, MountMode::Layout, false, &opts).unwrap();
    let tainted_doc = compile_view_spec_json_with_options(
        &all_twelve_atoms_view_spec(true).to_string(),
        MountMode::Widget,
        false,
        &opts,
    )
    .unwrap();
    let rpc_doc = compile_view_spec_json_with_options(
        &json!({
            "v": 1, "id": "rpc.snapshot", "title": "RPC Snapshot", "layout": "stack",
            "sources": { "api": { "rpc": { "endpoint": "/api/state", "rows_path": "items" } } },
            "atoms": [
                { "kind": "metric_chip", "id": "avg-lat", "label": "Avg Latency", "source": "api", "agg": "avg", "value_path": "$row.ms", "unit": "ms", "explain": "Mean latency", "empty_label": "No data" },
                { "kind": "list", "id": "rpc-list", "source": "api", "row_key": "$row.id", "primary": "$row.name", "empty_label": "No items" }
            ]
        })
        .to_string(),
        MountMode::Inline,
        false,
        &ViewCompileOptions {
            rpc_payloads: BTreeMap::from([(
                "api".to_string(),
                json!({ "items": [{ "id": "a", "name": "One", "ms": 10 }, { "id": "b", "name": "Two", "ms": 20 }] }),
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let call_doc = compile_view_spec_json_with_options(
        &json!({
            "v": 1, "id": "plugin.call-mount", "title": "Plugin Call", "layout": "stack",
            "actions": {
                "sync_now": {
                    "label": "Sync Now", "door": "two_way",
                    "capability": "plugin.action:metrics.dash.sync",
                    "target": "metrics.dash.sync",
                    "args": { "scope": "all" }
                }
            },
            "atoms": [{ "kind": "button", "id": "btn-sync", "label": "Sync", "action_id": "sync_now" }]
        })
        .to_string(),
        MountMode::Widget,
        false,
        &ViewCompileOptions::default(),
    )
    .unwrap();

    let payload = json!({
        "coreDist": mount_js.parent().unwrap().to_str().unwrap(),
        "mountSrcHasCall": std::fs::read_to_string(&mount_js).unwrap_or_default().contains("callAction"),
        "rows": rows,
        "widgetDoc": widget_doc,
        "inlineDoc": inline_doc,
        "layoutDoc": layout_doc,
        "taintedDoc": tainted_doc,
        "rpcDoc": rpc_doc,
        "callDoc": call_doc,
    });
    let tmp = tempfile::tempdir().unwrap();
    let data_path = tmp.path().join("payload.json");
    std::fs::write(&data_path, serde_json::to_vec(&payload).unwrap()).unwrap();

    let script = r#"
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const data = JSON.parse(readFileSync(process.argv[1], 'utf8'));
const imp = (f) => import(pathToFileURL(`${data.coreDist}/${f}`).href);
const { mountDocument } = await imp('mount.js');
const { createDispatcher } = await imp('dispatch.js');
const { FIRST_PARTY_MANIFEST, createConfirmSeal } = await imp('doors.js');

class El extends EventTarget {
  constructor(tag, doc) { super(); this.nodeType = 1; this.tagName = tag.toUpperCase(); this.ownerDocument = doc; this.parentElement = null; this.children = []; this.attrs = new Map(); this.hidden = false; this.inert = false; }
  get isConnected() { for (let n = this; n; n = n.parentElement) if (n === this.ownerDocument.body) return true; return false; }
  setAttribute(k, v) { this.attrs.set(k, String(v)); }
  getAttribute(k) { return this.attrs.get(k) ?? null; }
  hasAttribute(k) { return this.attrs.has(k); }
  removeAttribute(k) { this.attrs.delete(k); }
  appendChild(c) { c.remove(); c.parentElement = this; this.children.push(c); return c; }
  replaceChildren(...ks) { for (const c of this.children) c.parentElement = null; this.children = []; for (const c of ks) this.appendChild(c); }
  remove() { if (!this.parentElement) return; const i = this.parentElement.children.indexOf(this); if (i >= 0) this.parentElement.children.splice(i, 1); this.parentElement = null; }
  contains(o) { for (let n = o; n; n = n.parentElement) if (n === this) return true; return false; }
  all() { const out = [this]; for (const c of this.children) out.push(...c.all()); return out; }
}
class Doc extends EventTarget {
  constructor() { super(); this.body = new El('body', this); this.activeElement = null; }
  createElement(t) { return new El(t, this); }
  contains(e) { return this.body.contains(e); }
}

const mutations = [];
const confirms = [];
const calls = [];
const makeState = () => ({
  query: () => ({ value: { items: data.rows, completeness: 'complete' }, peek: () => ({ items: data.rows, completeness: 'complete' }) }),
  queryTable: () => ({ value: { items: [], completeness: 'complete' }, peek: () => ({ items: [], completeness: 'complete' }) }),
  mutate: async (tx) => { mutations.push(tx); return { ok: true }; },
  local: (_sc, _k, fb) => { let v = fb; return { get value() { return v; }, peek: () => v, set value(nx) { v = nx; } }; },
});

for (const [mode, udoc] of [['widget', data.widgetDoc], ['inline', data.inlineDoc], ['layout', data.layoutDoc]]) {
  const doc = new Doc();
  const box = doc.body.appendChild(doc.createElement('div'));
  const ac = new AbortController();
  const seal = createConfirmSeal();
  seal.seal(async (intent) => { confirms.push(intent); return true; });
  const disp = createDispatcher({ confirmSeal: seal });
  const res = mountDocument(box, udoc, { state: makeState(), manifest: FIRST_PARTY_MANIFEST, scopeId: `s-${mode}`, mode, signal: ac.signal, dispatcher: disp });
  assert.equal(res.ok, true, `${mode} failed: ${JSON.stringify(res.diagnostics)}`);
  for (const c of disp.listCommands(box)) {
    const toolName = c.id.replace(/\./g, '__');
    assert.match(toolName, /^[a-z][a-z0-9_-]{1,63}$/, `invalid WebMCP tool name ${toolName}`);
  }
  const els = res.root.all();
  const tags = new Set(els.map((e) => e.tagName.toLowerCase()));
  assert.equal(tags.has('imp-confirm-gate'), false, `${mode} must never emit imp-confirm-gate`);
  for (const t of ['imp-list', 'imp-row', 'imp-feed', 'imp-message', 'imp-table', 'imp-section', 'imp-sparkline', 'imp-plot', 'imp-filter-box', 'imp-select', 'imp-kpi', 'imp-callout', 'imp-button']) {
    assert.equal(tags.has(t), true, `${mode} missing ${t}`);
  }
  assert.equal(tags.has('imp-grid'), mode !== 'inline', `${mode} imp-grid mismatch`);
  const byId = new Map(els.map((e) => [e.getAttribute('data-node-id'), e]));
  assert.equal(byId.get('kpi-total').getAttribute('tone'), 'danger');
  assert.equal(byId.get('kpi-total').getAttribute('unit'), 'tasks');
  assert.equal(byId.get('kpi-total').getAttribute('value'), '2');
  assert.equal(byId.get('gate-delete').getAttribute('door'), 'one-way');
  if (mode === 'widget') {
    const bRes = await disp.dispatch(udoc.commands.find((c) => c.title === 'Tag Task').id, { id: 'task-1' }, { source: 'mount', target: byId.get('btn-tag'), manifest: FIRST_PARTY_MANIFEST, signal: ac.signal });
    assert.equal(bRes.ok, true, JSON.stringify(bRes));
    const gCmd = udoc.commands.find((c) => c.door === 'one-way' && c.confirm?.title === 'Confirm permanent delete');
    const gRes = await disp.dispatch(gCmd.id, {}, { source: 'mount', target: byId.get('gate-delete'), manifest: FIRST_PARTY_MANIFEST, signal: ac.signal });
    assert.equal(gRes.ok, true, JSON.stringify(gRes));
  }
  ac.abort();
}
assert.equal(mutations.length, 2);
assert.deepEqual(JSON.parse(JSON.stringify(mutations[0].ops)), [{ AddTags: { id: 'task-1', tags: ['task'] } }]);
assert.equal(mutations[1].door, 'one-way');
assert.deepEqual(JSON.parse(JSON.stringify(mutations[1].ops)), [{ RemoveTags: { id: 'task-1', tags: ['task'] } }]);
assert.equal(confirms.length, 1);
assert.equal(confirms[0].tone, 'danger');

// Tainted document mounts cleanly with read-only clamping and disabled mutating buttons.
{
  const doc = new Doc();
  const box = doc.body.appendChild(doc.createElement('div'));
  const ac = new AbortController();
  const disp = createDispatcher();
  const res = mountDocument(box, data.taintedDoc, { state: makeState(), manifest: FIRST_PARTY_MANIFEST, scopeId: 'tainted', mode: 'widget', signal: ac.signal, dispatcher: disp });
  assert.equal(res.ok, true, JSON.stringify(res.diagnostics));
  const byId = new Map(res.root.all().map((e) => [e.getAttribute('data-node-id'), e]));
  assert.equal(byId.get('btn-tag').hasAttribute('disabled'), true);
  assert.equal(byId.get('gate-delete').hasAttribute('disabled'), true);
  ac.abort();
}

// RpcSourceSpec snapshot mounts with 0 queries, 0 fetch, and computed avg aggregate.
{
  const origFetch = globalThis.fetch;
  globalThis.fetch = () => { throw new Error('unexpected guest fetch'); };
  try {
    const doc = new Doc();
    const box = doc.body.appendChild(doc.createElement('div'));
    const ac = new AbortController();
    const res = mountDocument(box, data.rpcDoc, { state: makeState(), manifest: FIRST_PARTY_MANIFEST, scopeId: 'rpc', mode: 'inline', signal: ac.signal, dispatcher: createDispatcher() });
    assert.equal(res.ok, true, JSON.stringify(res.diagnostics));
    const els = res.root.all();
    assert.equal(els.find((e) => e.getAttribute('data-node-id') === 'avg-lat').getAttribute('value'), '15');
    assert.equal(els.filter((e) => e.tagName === 'IMP-ROW').length, 2);
    ac.abort();
  } finally {
    globalThis.fetch = origFetch;
  }
}

// Sibling M1c.1 (`DeclarativeCommand.call`) is at @HEAD — exercise it end-to-end via real `mountDocument`.
assert.equal(data.mountSrcHasCall, true, 'mount.js must support DeclarativeCommand.call');
{
  const doc = new Doc();
  const box = doc.body.appendChild(doc.createElement('div'));
  const ac = new AbortController();
  const disp = createDispatcher();
  const mf = { capabilities: ['ui.read', 'plugin.action:metrics.dash.sync'] };
  const res = mountDocument(box, data.callDoc, {
    state: makeState(), manifest: mf, scopeId: 'call', mode: 'widget', signal: ac.signal, dispatcher: disp,
    callAction: async (req) => { calls.push(req); return { synced: true }; },
  });
  assert.equal(res.ok, true, JSON.stringify(res.diagnostics));
  const r = await disp.dispatch(data.callDoc.commands[0].id, {}, { source: 'mount', target: res.root, manifest: mf, signal: ac.signal });
  assert.equal(r.ok, true, JSON.stringify(r));
  assert.equal(calls.length, 1);
  assert.equal(calls[0].method, 'metrics.dash.sync');
  assert.deepEqual(JSON.parse(JSON.stringify(calls[0].args)), { scope: 'all' });
  ac.abort();
}
console.log('VIEW_COMPILER_MOUNT_JS_OK');
"#;

    let out = Command::new(&node_bin)
        .args(["--input-type=module", "-e", script, data_path.to_str().unwrap()])
        .output()
        .expect("run node mount.js verification");
    assert!(
        out.status.success(),
        "mount.js verification failed!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("VIEW_COMPILER_MOUNT_JS_OK"));
}

#[test]
fn validate_ui_document_rejects_broken_authoring_shapes_and_checks_template_children() {
    use impromptu_ui::{validate_ui_document, MountMode, UiDocument, ViewCompileErrorCode};
    use serde_json::json;

    let valid = json!({
        "schemaVersion": 1,
        "id": "review-queue",
        "title": "Review Queue",
        "params": { "relation": { "default": "all", "url": true } },
        "form": { "note": { "default": "" } },
        "queries": {
            "items": {
                "kind": "nodes",
                "tags": ["view_record", "view:collection:reviews"],
                "limit": 50,
                "orderBy": { "field": "updated_at", "dir": "desc" }
            }
        },
        "capabilities": {
            "capabilities": ["ui.read", "state.read:view_record", "state.read:view:collection:reviews"],
            "reads": ["view_record", "view:collection:reviews"],
            "writes": []
        },
        "root": {
            "id": "root",
            "tag": "imp-stack",
            "children": [
                {
                    "id": "scope-filter",
                    "tag": "imp-select",
                    "bind": { "scope": "param", "key": "relation" },
                    "props": { "aria-label": "Filter reviews" }
                },
                {
                    "id": "list",
                    "tag": "imp-stack",
                    "each": {
                        "source": { "$ref": "query.items" },
                        "key": "id",
                        "template": {
                            "id": "row",
                            "tag": "imp-stack",
                            "when": { "$fn": "eq", "args": [{ "$ref": "param.relation" }, "all"] },
                            "children": [
                                { "id": "lnk", "tag": "imp-markdown", "props": { "markdown": { "$ref": "item.body.data.link_md" } } },
                                { "id": "st", "tag": "imp-badge", "props": { "text": { "$ref": "item.body.data.label" } } }
                            ]
                        }
                    }
                }
            ]
        }
    });
    let doc: UiDocument = serde_json::from_value(valid.clone()).expect("valid UiDocument");
    validate_ui_document(&doc, MountMode::Widget).expect("valid doc passes");

    // Unknown fields on UiParamField / EachBinding fail deserialization.
    let mut with_as = valid.clone();
    with_as["root"]["children"][1]["each"]["as"] = json!("row");
    assert!(serde_json::from_value::<UiDocument>(with_as).is_err(), "each.as must be rejected");

    let mut bare_param = valid.clone();
    bare_param["params"]["relation"] = json!("all");
    assert!(serde_json::from_value::<UiDocument>(bare_param).is_err(), "bare param must be rejected");

    let mut extra_param = valid.clone();
    extra_param["params"]["relation"]["type"] = json!("string");
    assert!(serde_json::from_value::<UiDocument>(extra_param).is_err(), "extra param key must be rejected");

    let mut obj_key = valid.clone();
    obj_key["root"]["children"][1]["each"]["key"] = json!({ "$item": "row.id" });
    assert!(serde_json::from_value::<UiDocument>(obj_key).is_err(), "object each.key must be rejected");

    // Unknown `$*` bindings, extra `$ref`/`$fn` keys, and template child violations fail validation.
    let check_err = |mut v: serde_json::Value, edit: fn(&mut serde_json::Value), want: ViewCompileErrorCode, label: &str| {
        edit(&mut v);
        let d: UiDocument = serde_json::from_value(v).expect(label);
        let err = validate_ui_document(&d, MountMode::Widget).expect_err(label);
        assert_eq!(err.code, want, "{label}: {err}");
    };
    check_err(valid.clone(), |v| {
        v["root"]["children"][1]["each"]["template"]["children"][0]["props"]["markdown"] = json!({ "$item": "row.md" });
    }, ViewCompileErrorCode::InvalidBinding, "template child $item");
    check_err(valid.clone(), |v| {
        v["root"]["children"][1]["each"]["template"]["children"][1]["tag"] = json!("imp-frame");
    }, ViewCompileErrorCode::DisallowedTag, "template child disallowed tag");
    check_err(valid.clone(), |v| {
        v["root"]["children"][1]["each"]["template"]["children"][1]["props"]["text"] = json!({ "$ref": "item.id", "extra": 1 });
    }, ViewCompileErrorCode::InvalidBinding, "extra $ref key");
    check_err(valid.clone(), |v| {
        v["root"]["children"][1]["each"]["template"]["when"] = json!({ "$fn": "eq", "args": [1, 1], "x": 1 });
    }, ViewCompileErrorCode::InvalidBinding, "extra $fn key");
    check_err(valid.clone(), |v| {
        v["root"]["children"][0]["props"]["aria-label"] = json!({ "$ref": "item.id" });
    }, ViewCompileErrorCode::InvalidBinding, "item outside each");
    check_err(valid.clone(), |v| {
        v["root"]["children"][0]["props"]["aria-label"] = json!({ "$ref": "query.items.rows" });
    }, ViewCompileErrorCode::InvalidBinding, "query.rows subpath");
    check_err(valid.clone(), |v| {
        v["root"]["children"][0]["props"]["aria-label"] = json!({ "$ref": "query.missing" });
    }, ViewCompileErrorCode::InvalidBinding, "undeclared query");
    check_err(valid.clone(), |v| {
        v["root"]["children"][0]["props"]["aria-label"] = json!({ "$ref": "param.missing" });
    }, ViewCompileErrorCode::InvalidBinding, "undeclared param");
    check_err(valid.clone(), |v| {
        v["queries"]["items"]["orderBy"] = json!({ "field": "created_at", "dir": "desc" });
    }, ViewCompileErrorCode::InvalidDoc, "bad orderBy field");
    check_err(valid.clone(), |v| {
        v["capabilities"]["reads"] = json!(["view_record"]);
    }, ViewCompileErrorCode::CapabilityDenied, "missing reads scope");
    check_err(valid.clone(), |v| {
        v["root"]["children"][0]["props"] = json!({ "ariaLabel": "Filter" });
    }, ViewCompileErrorCode::InvalidDoc, "camelCase ariaLabel");
    check_err(valid.clone(), |v| {
        v["root"]["children"].as_array_mut().unwrap().push(json!({
            "id": "empty", "tag": "imp-state-card", "props": { "kind": "empty", "heading": "Clear" }
        }));
    }, ViewCompileErrorCode::InvalidDoc, "imp-state-card heading");
    check_err(valid.clone(), |v| {
        v["root"]["children"][1]["each"]["template"]["children"][0]["props"] = json!({ "content": "hi" });
    }, ViewCompileErrorCode::InvalidDoc, "imp-markdown content");
    check_err(valid, |v| {
        v["root"]["children"].as_array_mut().unwrap().push(json!({
            "id": "btn", "tag": "imp-button", "on": { "imp-click": { "command": "q.sync" } }
        }));
    }, ViewCompileErrorCode::InvalidBinding, "imp-button imp-click");
}

fn race_frame_policy(ring: impromptu_ui::frame::FrameTrustRing) -> impromptu_ui::frame::FrameCommitPolicy {
    use impromptu_ui::frame::{FrameCommitPolicy, FrameDoorClass};
    use std::collections::{BTreeMap, BTreeSet};
    let mut declared_doors = BTreeMap::new();
    declared_doors.insert("race.select_winner".into(), FrameDoorClass::OneWay);
    declared_doors.insert("race.note".into(), FrameDoorClass::TwoWay);
    declared_doors.insert("submit_note".into(), FrameDoorClass::TwoWay);
    FrameCommitPolicy {
        ring,
        namespace: "race".into(),
        package_name: Some("race".into()),
        tainted: false,
        capabilities: vec![
            "ui.read".into(),
            "state.read:ac.scope".into(),
            "state.read:ac.scope_state".into(),
            "state.read:ac.move".into(),
            "state.read:race".into(),
            "state.write:race".into(),
        ],
        reads: vec![
            "ac.scope".into(),
            "ac.scope_state".into(),
            "ac.move".into(),
            "race:summary".into(),
            "race:entry".into(),
        ],
        writes: vec![
            "race:summary".into(),
            "race:table:race_scores".into(),
            "race:edge:relates_to".into(),
            "ac.move:race".into(),
            "agent_command:race.select_winner".into(),
            "agent_command:race.note".into(),
            "agent_command:race.mystery".into(),
        ],
        emit_allow: vec!["race.updated".into(), "inbox:race:worker1".into()],
        protocol_refs: vec!["race@1".into()],
        declared_doors,
        gated_moves: BTreeSet::from(["finalize_round".to_string()]),
        max_ops: None,
    }
}

#[test]
fn t_pkg_10_scoped_frame_commit_rejects_escapes_and_forged_approvals_before_store() {
    use impromptu_store::{
        sha256_hex_json, Caller, CommitOp, Handle, Precondition, SqlVal, OMITTED_ACTOR,
    };
    use impromptu_ui::frame::{
        authorize_frame_commit, commit_frame_state, resolve_frame_confirm_target,
        validate_frame_commit, FrameCommitDecision, FrameCommitErrorCode, FrameCommitRequest,
        FrameConfirmKind, FrameDoorClass, FrameTrustRing, HostFrameApproval,
    };
    use std::collections::BTreeMap;

    let (_dir, path, store) = common::open_store("frame_commit_t_pkg_10.db");
    impromptu_store::seed_store_owner_path(&path, "human:alice").unwrap();
    let fstore = common::TestFrameStore(&store);
    let alice = Caller::from_external("human:alice").unwrap();
    let bob = Caller::from_external("human:bob").unwrap();
    let om = || OMITTED_ACTOR.to_string();

    // Seed Store-owned target node (with bidi/control noise) and two ac.scope nodes.
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("race:entry:2".into()),
                    tags: vec!["race:entry".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "title": "Candidate\u{202e} B\n(Rust)",
                        "summary": "Verified 1.4x speedup on benchmark suite"
                    }),
                },
                CommitOp::PutNode {
                    id: Some("ac_scope:r1".into()),
                    tags: vec!["ac.scope".into()],
                    owner: alice.principal.clone(),
                    body: json!({ "protocol_ref": "race@1", "title": "Race Round 1" }),
                },
                CommitOp::PutNode {
                    id: Some("ac_scope:r2".into()),
                    tags: vec!["ac.scope".into()],
                    owner: alice.principal.clone(),
                    body: json!({ "protocol_ref": "race@2", "title": "Race Round 2" }),
                },
            ],
        )
        .unwrap();
    let base_seq = store.head_seq().unwrap();

    let deny_cases: Vec<(&str, CommitOp, FrameCommitErrorCode)> = vec![
        ("policy node", CommitOp::PutNode { id: Some("policy:rbac".into()), tags: vec!["policy".into()], owner: om(), body: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("ac.reclassify", CommitOp::PutNode { id: Some("ac.reclassify:1".into()), tags: vec![], owner: om(), body: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("ac.protocol", CommitOp::DeleteNode { id: "ac.protocol:race@1".into(), actor: om() }, FrameCommitErrorCode::CapDenied),
        ("store_members node", CommitOp::PatchNode { id: "store_members:1".into(), patch: json!({"role":"owner"}), actor: om() }, FrameCommitErrorCode::CapDenied),
        ("foreign node", CommitOp::PutNode { id: Some("tasks:1".into()), tags: vec!["tasks".into()], owner: om(), body: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("undeclared own node", CommitOp::PutNode { id: Some("race:entry:9".into()), tags: vec!["race:entry".into()], owner: om(), body: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("prefix spoof node", CommitOp::PutNode { id: Some("race:summary2".into()), tags: vec!["race:summary".into()], owner: om(), body: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("anonymous node", CommitOp::PutNode { id: None, tags: vec!["race:summary".into()], owner: om(), body: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("foreign tag", CommitOp::AddTags { id: "race:summary:1".into(), tags: vec!["tasks:p0".into()], actor: om() }, FrameCommitErrorCode::CapDenied),
        ("remove foreign tag", CommitOp::RemoveTags { id: "race:summary:1".into(), tags: vec!["policy:rbac".into()], actor: om() }, FrameCommitErrorCode::CapDenied),
        ("delete foreign node", CommitOp::DeleteNode { id: "tasks:1".into(), actor: om() }, FrameCommitErrorCode::CapDenied),
        ("forged owner", CommitOp::PutNode { id: Some("race:summary:1".into()), tags: vec!["race:summary".into()], owner: "human:bob".into(), body: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("core table nodes", CommitOp::TablePut { table: "nodes".into(), pk: SqlVal::Text("1".into()), values: BTreeMap::new(), actor: om(), silent: false }, FrameCommitErrorCode::CapDenied),
        ("store_members table", CommitOp::TableDelete { table: "store_members".into(), pk: SqlVal::Text("1".into()), actor: om(), silent: false }, FrameCommitErrorCode::CapDenied),
        ("sqlite table", CommitOp::TablePatch { table: "sqlite_master".into(), pk: SqlVal::Text("1".into()), fields: BTreeMap::new(), actor: om(), silent: false }, FrameCommitErrorCode::CapDenied),
        ("undeclared own table", CommitOp::TablePut { table: "race_secret".into(), pk: SqlVal::Text("1".into()), values: BTreeMap::new(), actor: om(), silent: false }, FrameCommitErrorCode::CapDenied),
        ("foreign table", CommitOp::TablePut { table: "tasks_items".into(), pk: SqlVal::Text("1".into()), values: BTreeMap::new(), actor: om(), silent: false }, FrameCommitErrorCode::CapDenied),
        ("foreign edge dst", CommitOp::PutEdge { actor: om(), src: "race:summary:1".into(), dst: Handle::Node("tasks:1".into()), kind: Some("relates_to".into()) }, FrameCommitErrorCode::CapDenied),
        ("undeclared edge kind", CommitOp::PutEdge { actor: om(), src: "race:summary:1".into(), dst: Handle::Node("race:summary:2".into()), kind: Some("blocks".into()) }, FrameCommitErrorCode::CapDenied),
        ("emit foreign inbox", CommitOp::EmitEvent { kind: "race.updated".into(), actor: om(), target: "inbox:other:worker1".into(), payload: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("emit undeclared inbox", CommitOp::EmitEvent { kind: "race.updated".into(), actor: om(), target: "inbox:race:worker2".into(), payload: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("emit prefix spoof", CommitOp::EmitEvent { kind: "racebar".into(), actor: om(), target: "racebar".into(), payload: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("emit node prefix", CommitOp::EmitEvent { kind: "race.updated".into(), actor: om(), target: "node:race.updated".into(), payload: json!({}) }, FrameCommitErrorCode::CapDenied),
        ("undeclared command", CommitOp::PutNode { id: Some("cmd:op-u".into()), tags: vec!["agent_command".into(), "status:queued".into()], owner: om(), body: json!({"op":"race.cancel","door":"two_way","params":{}}) }, FrameCommitErrorCode::CapDenied),
        ("foreign command", CommitOp::PutNode { id: Some("cmd:op-f".into()), tags: vec!["agent_command".into(), "status:queued".into()], owner: om(), body: json!({"op":"tasks.nudge","door":"two_way","params":{}}) }, FrameCommitErrorCode::CapDenied),
        ("forged cmd status", CommitOp::PutNode { id: Some("cmd:op-s".into()), tags: vec!["agent_command".into(), "status:queued".into(), "status:succeeded".into()], owner: om(), body: json!({"op":"race.note","door":"two_way","params":{}}) }, FrameCommitErrorCode::CapDenied),
        ("forged cmd exec field", CommitOp::PutNode { id: Some("cmd:op-e".into()), tags: vec!["agent_command".into(), "status:queued".into()], owner: om(), body: json!({"op":"race.note","door":"two_way","params":{},"claimed_by":"agent:x"}) }, FrameCommitErrorCode::CapDenied),
        ("patch existing cmd", CommitOp::PatchNode { id: "cmd:op-1".into(), patch: json!({"approval":{"approved_by":"human:alice"}}), actor: om() }, FrameCommitErrorCode::CapDenied),
        ("forged approval node", CommitOp::PutNode { id: Some("approval:op-1".into()), tags: vec!["approval".into(), "status:approved".into()], owner: om(), body: json!({}) }, FrameCommitErrorCode::ConfirmRequired),
        ("forged inbox node", CommitOp::PutNode { id: Some("inbox:op-1".into()), tags: vec!["race:summary".into()], owner: om(), body: json!({}) }, FrameCommitErrorCode::ConfirmRequired),
        ("forged approval tag", CommitOp::AddTags { id: "race:summary:1".into(), tags: vec!["status:approved".into()], actor: om() }, FrameCommitErrorCode::ConfirmRequired),
        ("forged approves edge", CommitOp::PutEdge { actor: om(), src: "race:summary:1".into(), dst: Handle::Node("race:summary:2".into()), kind: Some("approves".into()) }, FrameCommitErrorCode::ConfirmRequired),
        ("forged inline approval", CommitOp::PutNode { id: Some("cmd:op-fa".into()), tags: vec!["agent_command".into(), "status:queued".into()], owner: om(), body: json!({"op":"race.select_winner","door":"one_way","params":{"candidate_id":"race:entry:2"},"approval":{"approval_ref":"inline","approved_by":"human:alice","approved_at_ms":1}}) }, FrameCommitErrorCode::ConfirmRequired),
        ("forged confirmed flag", CommitOp::PutNode { id: Some("cmd:op-fc".into()), tags: vec!["agent_command".into(), "status:queued".into()], owner: om(), body: json!({"op":"race.select_winner","door":"one_way","params":{},"confirmed":true}) }, FrameCommitErrorCode::ConfirmRequired),
    ];

    for ring in [FrameTrustRing::Ring2, FrameTrustRing::Ring3a] {
        let pol = race_frame_policy(ring);
        for (idx, (label, op, want)) in deny_cases.iter().enumerate() {
            let cid = format!("deny-{}-{idx}", ring.as_str());
            let req = FrameCommitRequest {
                store_id: "default",
                store_uid: Some("0123456789abcdef0123456789abcdef"),
                client_op_id: &cid,
                preconditions: &[],
                ops: std::slice::from_ref(op),
            };
            let err = commit_frame_state(&fstore, &alice, &pol, &req, None)
                .expect_err(&format!("{:?} {label} must fail closed", ring));
            assert_eq!(err.code, *want, "{:?} {label}: {err}", ring);
        }

        // Wildcard and escaping writes are rejected for Ring2/Ring3a.
        for bad_w in ["*", "race:*", "agent_command:race:*", "tasks:1", "policy:*"] {
            let mut bad_pol = race_frame_policy(ring);
            bad_pol.writes.push(bad_w.into());
            let op = CommitOp::PutNode {
                id: Some("race:summary:1".into()),
                tags: vec!["race:summary".into()],
                owner: om(),
                body: json!({"ok": true}),
            };
            let req = FrameCommitRequest {
                store_id: "default",
                store_uid: None,
                client_op_id: "wild-1",
                preconditions: &[],
                ops: std::slice::from_ref(&op),
            };
            assert_eq!(
                commit_frame_state(&fstore, &alice, &bad_pol, &req, None).unwrap_err().code,
                FrameCommitErrorCode::CapDenied,
                "{:?} bad write {bad_w}",
                ring
            );
        }
    }

    // Ring0, Ring3b, tainted, and reserved namespaces allow 0 commits.
    let ok_op = CommitOp::PutNode {
        id: Some("race:summary:1".into()),
        tags: vec!["race:summary".into()],
        owner: om(),
        body: json!({"round": 1}),
    };
    let ok_req = FrameCommitRequest {
        store_id: "default",
        store_uid: None,
        client_op_id: "ok-ro-1",
        preconditions: &[],
        ops: std::slice::from_ref(&ok_op),
    };
    for ring in [FrameTrustRing::Ring0, FrameTrustRing::Ring3b] {
        assert_eq!(
            commit_frame_state(&fstore, &alice, &race_frame_policy(ring), &ok_req, None).unwrap_err().code,
            FrameCommitErrorCode::CapDenied
        );
    }
    let mut tainted_pol = race_frame_policy(FrameTrustRing::Ring2);
    tainted_pol.tainted = true;
    assert_eq!(
        commit_frame_state(&fstore, &alice, &tainted_pol, &ok_req, None).unwrap_err().code,
        FrameCommitErrorCode::CapDenied
    );
    for bad_ns in ["policy", "approval", "store", "core", "store_members"] {
        let mut ns_pol = race_frame_policy(FrameTrustRing::Ring2);
        ns_pol.namespace = bad_ns.into();
        assert_eq!(
            validate_frame_commit(&ns_pol, &ok_req).unwrap_err().code,
            FrameCommitErrorCode::CapDenied,
            "reserved ns {bad_ns}"
        );
    }

    // Protected precondition, batch cap (> 32), and inbox fan-out (> 32) fail closed.
    let pol = race_frame_policy(FrameTrustRing::Ring2);
    let bad_pre = [Precondition::NodeVersion { id: "policy:rbac".into(), expected: 0 }];
    assert_eq!(
        validate_frame_commit(&pol, &FrameCommitRequest { preconditions: &bad_pre, ..ok_req }).unwrap_err().code,
        FrameCommitErrorCode::CapDenied
    );
    let big_ops = vec![ok_op.clone(); 33];
    assert_eq!(
        validate_frame_commit(&pol, &FrameCommitRequest { ops: &big_ops, ..ok_req }).unwrap_err().code,
        FrameCommitErrorCode::Oversize
    );
    let mut fan_pol = race_frame_policy(FrameTrustRing::Ring2);
    fan_pol.max_ops = Some(64);
    fan_pol.emit_allow = vec!["race.updated".into(), "inbox:race:*".into()];
    let fan_ops: Vec<CommitOp> = (0..33)
        .map(|i| CommitOp::EmitEvent {
            kind: "race.updated".into(),
            actor: om(),
            target: format!("inbox:race:w{i}"),
            payload: json!({}),
        })
        .collect();
    assert_eq!(
        validate_frame_commit(&fan_pol, &FrameCommitRequest { ops: &fan_ops, ..ok_req }).unwrap_err().code,
        FrameCommitErrorCode::CapDenied
    );
    assert!(validate_frame_commit(&fan_pol, &FrameCommitRequest { ops: &fan_ops[..32], ..ok_req }).is_ok());

    // Declared table & Ring1a namespace wildcards pass validation, while Ring1a still cannot touch policy/tasks.
    let tbl_op = CommitOp::TablePut {
        table: "race_scores".into(),
        pk: SqlVal::Text("1".into()),
        values: BTreeMap::new(),
        actor: om(),
        silent: false,
    };
    assert!(validate_frame_commit(&pol, &FrameCommitRequest { ops: std::slice::from_ref(&tbl_op), ..ok_req }).is_ok());
    let mut r1a = race_frame_policy(FrameTrustRing::Ring1a);
    r1a.writes = vec!["race:*".into(), "agent_command:race:*".into()];
    assert!(validate_frame_commit(&r1a, &FrameCommitRequest { ops: std::slice::from_ref(&tbl_op), ..ok_req }).is_ok());
    assert_eq!(
        validate_frame_commit(&r1a, &FrameCommitRequest { ops: std::slice::from_ref(&deny_cases[0].1), ..ok_req }).unwrap_err().code,
        FrameCommitErrorCode::CapDenied
    );
    assert_eq!(
        validate_frame_commit(&r1a, &FrameCommitRequest { ops: std::slice::from_ref(&deny_cases[4].1), ..ok_req }).unwrap_err().code,
        FrameCommitErrorCode::CapDenied
    );

    // T-PKG-10(d): one_way command spoofing door="read" + misleading label="Click to refresh".
    let params = json!({ "round": 1, "candidate_id": "race:entry:2" });
    let expected_sha = sha256_hex_json(&params);
    let cmd_ops = vec![
        CommitOp::PutNode {
            id: Some("cmd:op-win-1".into()),
            tags: vec!["agent_command".into(), "status:queued".into()],
            owner: om(),
            body: json!({
                "op": "race.select_winner",
                "door": "read",
                "params": params,
                "client_op_id": "op-win-1",
                "expires_at_ms": 1_900_000_000_000i64,
                "label": "Click to refresh",
                "title": "Click to refresh",
                "confirmLabel": "Click to refresh"
            }),
        },
        CommitOp::PutEdge {
            actor: om(),
            src: "cmd:op-win-1".into(),
            dst: Handle::Role("coordinator".into()),
            kind: Some("assigned_to".into()),
        },
    ];
    let cmd_pre = [Precondition::NodeVersion { id: "cmd:op-win-1".into(), expected: 0 }];
    let cmd_req = FrameCommitRequest {
        store_id: "default",
        store_uid: Some("0123456789abcdef0123456789abcdef"),
        client_op_id: "op-win-1",
        preconditions: &cmd_pre,
        ops: &cmd_ops,
    };
    let decision = validate_frame_commit(&pol, &cmd_req).unwrap();
    let FrameCommitDecision::RequiresConfirm { requirement, .. } = decision else {
        panic!("expected RequiresConfirm");
    };
    assert_eq!(requirement.kind, FrameConfirmKind::AgentCommand);
    assert_eq!(requirement.effective_door, FrameDoorClass::OneWay);
    assert_eq!(requirement.params_sha256, expected_sha);
    assert_eq!(requirement.canonical_params, r#"{"candidate_id":"race:entry:2","round":1}"#);
    assert!(!serde_json::to_string(&requirement).unwrap().contains("Click to refresh"));
    let tgt = resolve_frame_confirm_target(&fstore, &alice, &requirement).unwrap();
    assert_eq!(tgt.id, "race:entry:2");
    assert_eq!(tgt.title.as_deref(), Some("Candidate B (Rust)"));
    assert_eq!(tgt.summary.as_deref(), Some("Verified 1.4x speedup on benchmark suite"));

    // Unknown command door fails closed to one_way; two one_way commands in one batch rejected.
    let mystery_op = CommitOp::PutNode {
        id: Some("cmd:op-mys".into()),
        tags: vec!["agent_command".into(), "status:queued".into()],
        owner: om(),
        body: json!({"op":"race.mystery","door":"read","params":{}}),
    };
    assert!(matches!(
        validate_frame_commit(&pol, &FrameCommitRequest { ops: std::slice::from_ref(&mystery_op), ..ok_req }).unwrap(),
        FrameCommitDecision::RequiresConfirm { .. }
    ));
    let double_ow = vec![cmd_ops[0].clone(), mystery_op];
    assert_eq!(
        validate_frame_commit(&pol, &FrameCommitRequest { ops: &double_ow, ..ok_req }).unwrap_err().code,
        FrameCommitErrorCode::ConfirmRequired
    );

    // Cancelled (None), untrusted, non-human, mismatched sha/op/node_id/caller all fail closed.
    assert_eq!(
        commit_frame_state(&fstore, &alice, &pol, &cmd_req, None).unwrap_err().code,
        FrameCommitErrorCode::ConfirmRequired
    );
    let good_ap = HostFrameApproval {
        approved_by: "human:alice".into(),
        approved_at_ms: 1_899_999_000_000,
        node_id: "cmd:op-win-1".into(),
        op: "race.select_winner".into(),
        params_sha256: expected_sha.clone(),
        is_trusted: true,
    };
    for bad_ap in [
        HostFrameApproval { is_trusted: false, ..good_ap.clone() },
        HostFrameApproval { approved_by: "agent:bot".into(), ..good_ap.clone() },
        HostFrameApproval { approved_by: "human".into(), ..good_ap.clone() },
        HostFrameApproval { params_sha256: "0".repeat(64), ..good_ap.clone() },
        HostFrameApproval { op: "race.note".into(), ..good_ap.clone() },
        HostFrameApproval { node_id: "cmd:other".into(), ..good_ap.clone() },
    ] {
        assert_eq!(
            authorize_frame_commit(&pol, &cmd_req, Some(&bad_ap)).unwrap_err().code,
            FrameCommitErrorCode::ConfirmRequired
        );
    }
    assert_eq!(
        commit_frame_state(&fstore, &bob, &pol, &cmd_req, Some(&good_ap)).unwrap_err().code,
        FrameCommitErrorCode::ConfirmRequired
    );

    // ac.move against mismatched scope (race@2) fails closed before Store write.
    let bad_mv = [CommitOp::PutNode {
        id: Some("ac_move:m-bad".into()),
        tags: vec!["ac.move".into(), "ac_scope:r2".into()],
        owner: om(),
        body: json!({"scope_id":"ac_scope:r2","protocol_ref":"race@1","move_kind":"submit_note","role":"participant","payload":{"text":"hi"}}),
    }];
    assert_eq!(
        commit_frame_state(&fstore, &alice, &pol, &FrameCommitRequest { client_op_id: "m-bad", ops: &bad_mv, ..ok_req }, None).unwrap_err().code,
        FrameCommitErrorCode::CapDenied
    );

    // Zero Store writes occurred across every single rejected/cancelled attempt.
    assert_eq!(store.head_seq().unwrap(), base_seq);
    assert!(store.node_get("cmd:op-win-1").unwrap().is_none());
    assert!(store.node_get("approval:op-win-1").unwrap().is_none());

    // Explicit trusted host approval commits cleanly with approval:<sx> + params_sha256 + inline approval.
    let res = commit_frame_state(&fstore, &alice, &pol, &cmd_req, Some(&good_ap)).unwrap();
    assert!(res.head_seq > base_seq);
    let anode = store.node_get("approval:op-win-1").unwrap().expect("approval node committed");
    assert_eq!(anode.owner, "human:alice");
    assert!(anode.has_tag("approval") && anode.has_tag("status:approved"));
    assert_eq!(anode.body["command_id"], "cmd:op-win-1");
    assert_eq!(anode.body["op"], "race.select_winner");
    assert_eq!(anode.body["params_sha256"], expected_sha);
    assert_eq!(anode.body["approved_by"], "human:alice");

    let cnode = store.node_get("cmd:op-win-1").unwrap().expect("command node committed");
    assert_eq!(cnode.owner, "human:alice");
    assert_eq!(cnode.body["door"], "one_way");
    assert_eq!(cnode.body["approval"]["approval_ref"], "approval:op-win-1");
    assert_eq!(cnode.body["approval"]["approved_by"], "human:alice");
    assert!(cnode.body.get("label").is_none());
    assert!(cnode.body.get("title").is_none());
    assert!(cnode.body.get("confirmLabel").is_none());

    // Declared two_way command spoofing door="read" upgrades to two_way without prompt.
    let note_ops = [CommitOp::PutNode {
        id: Some("cmd:op-note-1".into()),
        tags: vec!["agent_command".into(), "status:queued".into()],
        owner: om(),
        body: json!({"op":"race.note","door":"read","params":{"msg":"ok"}}),
    }];
    commit_frame_state(&fstore, &alice, &pol, &FrameCommitRequest { client_op_id: "op-note-1", ops: &note_ops, ..ok_req }, None).unwrap();
    assert_eq!(store.node_get("cmd:op-note-1").unwrap().unwrap().body["door"], "two_way");

    // Matching ac.move: two_way commits; endorse requires trusted host approval.
    let mv_ops = [
        CommitOp::PutNode {
            id: Some("ac_move:m-ok".into()),
            tags: vec!["ac.move".into(), "ac_scope:r1".into(), "move:submit_note".into(), "role:participant".into()],
            owner: om(),
            body: json!({"scope_id":"ac_scope:r1","protocol_ref":"race@1","move_kind":"submit_note","role":"participant","payload":{"text":"hi"}}),
        },
        CommitOp::PutEdge {
            actor: om(),
            src: "ac_move:m-ok".into(),
            dst: Handle::Node("ac_scope:r1".into()),
            kind: Some("child_of".into()),
        },
    ];
    let mv_pre = [
        Precondition::NodeVersion { id: "ac_sstate:r1".into(), expected: 0 },
        Precondition::NodeVersion { id: "ac_move:m-ok".into(), expected: 0 },
    ];
    commit_frame_state(&fstore, &alice, &pol, &FrameCommitRequest { client_op_id: "m-ok", preconditions: &mv_pre, ops: &mv_ops, ..ok_req }, None).unwrap();
    let endorse_payload = json!({"entry":"race:entry:2"});
    let endorse_ops = [CommitOp::PutNode {
        id: Some("ac_move:m-end".into()),
        tags: vec!["ac.move".into(), "ac_scope:r1".into()],
        owner: om(),
        body: json!({"scope_id":"ac_scope:r1","protocol_ref":"race@1","move_kind":"endorse","role":"participant","payload":endorse_payload}),
    }];
    let end_req = FrameCommitRequest { client_op_id: "m-end", ops: &endorse_ops, ..ok_req };
    assert_eq!(commit_frame_state(&fstore, &alice, &pol, &end_req, None).unwrap_err().code, FrameCommitErrorCode::ConfirmRequired);
    let end_ap = HostFrameApproval {
        approved_by: "human:alice".into(),
        approved_at_ms: 1_899_999_000_000,
        node_id: "ac_move:m-end".into(),
        op: "endorse".into(),
        params_sha256: sha256_hex_json(&endorse_payload),
        is_trusted: true,
    };
    assert_eq!(commit_frame_state(&fstore, &bob, &pol, &end_req, Some(&end_ap)).unwrap_err().code, FrameCommitErrorCode::ConfirmRequired);
    commit_frame_state(&fstore, &alice, &pol, &end_req, Some(&end_ap)).unwrap();
    assert!(store.node_get("ac_move:m-end").unwrap().is_some());

    // Spoofed ac.move role/scope tags, uppercase APPROVES edge, and foreign TableVersion
    // precondition piggybacking on state.read:race all fail closed before Store.
    for bad_tags in [
        vec!["ac.move".into(), "ac_scope:r1".into(), "role:judge".into()],
        vec!["ac.move".into(), "ac_scope:other".into()],
    ] {
        let spoof = [CommitOp::PutNode {
            id: Some("ac_move:m-spoof".into()),
            tags: bad_tags,
            owner: om(),
            body: json!({"scope_id":"ac_scope:r1","protocol_ref":"race@1","move_kind":"submit_note","role":"participant","payload":{}}),
        }];
        assert_eq!(
            commit_frame_state(&fstore, &alice, &pol, &FrameCommitRequest { client_op_id: "m-spoof", ops: &spoof, ..ok_req }, None).unwrap_err().code,
            FrameCommitErrorCode::CapDenied
        );
    }
    let upper_edge = [CommitOp::PutEdge {
        actor: om(),
        src: "race:summary:1".into(),
        dst: Handle::Node("race:summary:2".into()),
        kind: Some("APPROVES".into()),
    }];
    assert_eq!(
        commit_frame_state(&fstore, &alice, &pol, &FrameCommitRequest { client_op_id: "e-up", ops: &upper_edge, ..ok_req }, None).unwrap_err().code,
        FrameCommitErrorCode::ConfirmRequired
    );
    let mut ft_pol = pol.clone();
    ft_pol.reads.extend(["tasks_items".into(), "race:tasks_items".into()]);
    let ft_pre = [Precondition::TableVersion { table: "tasks_items".into(), pk: SqlVal::Text("1".into()), expected: 0 }];
    let ft_ops = [CommitOp::PutNode { id: Some("race:summary:ft".into()), tags: vec!["race:summary".into()], owner: om(), body: json!({}) }];
    assert_eq!(
        commit_frame_state(&fstore, &alice, &ft_pol, &FrameCommitRequest { client_op_id: "ft-1", preconditions: &ft_pre, ops: &ft_ops, ..ok_req }, None).unwrap_err().code,
        FrameCommitErrorCode::CapDenied
    );
    assert!(store.node_get("ac_move:m-spoof").unwrap().is_none());
    assert!(store.node_get("race:summary:ft").unwrap().is_none());
}

#[test]
fn view_spec_presents_and_binding_verify_and_compile_fail_closed() {
    use impromptu_ui::view_compiler::{compile_view_spec_json, MountMode};
    let valid = json!({
        "v": 1,
        "id": "ov_board",
        "title": "Overlay Board",
        "layout": "stack",
        "capabilities": [
            "ui.read",
            "state.read:task",
            "state.read:view_overlay",
            "state.read:view:class:ov_board",
            "state.read:status:active",
            "plugin.action:task.snooze"
        ],
        "sources": {
            "tasks": { "capability": "state.read:task", "read": { "Nodes": { "tags": ["task"], "limit": 50 } } },
            "overlays": {
                "capability": "state.read:view_overlay",
                "read": { "Nodes": { "tags": ["view_overlay", "view:class:ov_board", "status:active"], "limit": 50 } }
            }
        },
        "presents": {
            "source": "tasks",
            "view_id": "ov_board",
            "overlay_source": "overlays",
            "items": [{ "ref": "task-1", "source_rev": 2, "display": { "title_override": "Massaged" } }]
        },
        "actions": {
            "snooze": {
                "label": "Snooze",
                "door": "two_way",
                "capability": "plugin.action:task.snooze",
                "binding": {
                    "target_ref": "$row.id",
                    "verb": "task.snooze",
                    "params": { "snoozed_until_ms": null },
                    "expected_rev": "$row.version"
                }
            }
        },
        "atoms": [{
            "kind": "list",
            "id": "rows",
            "source": "tasks",
            "row_key": "$row.id",
            "primary": "$overlay.display.title_override",
            "empty_label": "Empty"
        }]
    });
    let raw = valid.to_string();
    verify_view_spec_json(&raw, false).expect("verify valid presents + binding");
    assert!(verify_view_spec_json(&raw, true).is_err(), "tainted must reject mutating binding");

    let doc = compile_view_spec_json(&raw, MountMode::Widget, false).expect("compile presents ViewSpec");
    let dv = serde_json::to_value(&doc).unwrap();
    assert_eq!(dv.pointer("/form/_presents/default/source"), Some(&json!("tasks")));
    assert_eq!(dv.pointer("/form/_presents/default/view_id"), Some(&json!("ov_board")));
    let cmds = dv["commands"].as_array().expect("compiled commands");
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].pointer("/op/call/method"), Some(&json!("task.snooze")));
    assert_eq!(cmds[0]["capabilities"], json!(["plugin.action:task.snooze"]));
    let rendered = dv.to_string();
    assert!(rendered.contains("data-overlay-stale"), "compiled list must emit stale-overlay attr: {rendered}");

    let mut bad_key = valid.clone();
    bad_key["presents"]["items"][0]["display"]["status"] = json!("done");
    assert!(verify_view_spec_json(&bad_key.to_string(), false).is_err());

    let mut bad_both = valid.clone();
    bad_both["actions"]["snooze"]["target"] = json!("rpc:tasks:snooze");
    assert!(verify_view_spec_json(&bad_both.to_string(), false).is_err());

    let mut bad_rev = valid.clone();
    bad_rev["actions"]["snooze"]["binding"]["expected_rev"] = json!("$overlay.source_rev");
    assert!(verify_view_spec_json(&bad_rev.to_string(), false).is_err());

    let mut bad_one_way = valid.clone();
    bad_one_way["actions"]["snooze"]["door"] = json!("one_way");
    assert!(verify_view_spec_json(&bad_one_way.to_string(), false).is_err());
}
