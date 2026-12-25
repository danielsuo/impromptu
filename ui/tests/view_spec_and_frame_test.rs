//! Integration & Chrome CDP E2E tests for:
//! 1. Surface verification (`surface_verify.rs`) + `ViewSpec` validation and compilation.
//! 2. Retired `/widget_frame` (`404`, `401` before auth) and hardened `<imp-frame>`
//!    (`POST /api/frame` -> single-use `GET /api/frame/{cap}`) per-request CSP nonce,
//!    `blob:`-free / `'unsafe-inline'`-free CSP, strictly ordered `@imp/*` `importmap`,
//!    frozen `window.impFrame` bridge, and cap-scoped CORS frame assets.
//! 3. `surface_verify.rs` pre-mount Tier 2 / Tier 3 static + bounded `tsc --strict` gate.

#[allow(dead_code)]
mod common;

use agent_test_common::http::raw_http;
use common::{run_cdp_python_script, Ui};
use impromptu_ui::asset_pack::{compute_plugin_assets_hash, compute_user_assets_hash};
use impromptu_ui::frame::is_hex128;
use impromptu_ui::surface_verify::{
    verify_view_spec_json, verify_widget_spec, WidgetVerifyOptions, WidgetVerifyRequest,
};
use impromptu_ui::ui_construct::ui_assets_dir_for_config;
use serde_json::{json, Value};
use std::process::Command;

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn extract_module_src(html: &str) -> &str {
    let marker = "<script type=\"module\" src=\"";
    let start = html.find(marker).expect("module src script tag") + marker.len();
    let end = start + html[start..].find('"').expect("closing quote on module src");
    &html[start..end]
}

#[tokio::test]
async fn view_presets_retired_widget_frame_and_imp_frame_csp_nonce_hardening() {
    let (u, _db, _store) = Ui::start_seeded("wave2b.db", |_, _| {}, |c| c).await;

    // 1. Legacy /presets/*, /core/*, and retired /widget_frame* routes return 404 (never SPA HTML).
    for retired in [
        "/presets/tasks_board.view.json",
        "/core/view_spec.js",
        "/widget_frame",
        "/widget_frame/foo",
    ] {
        let resp = raw_http(u.addr, "GET", retired, &[], None).await;
        assert_eq!(resp.status, 404, "retired {retired} must return 404");
        assert!(
            !resp.body().contains("<!doctype html>"),
            "retired {retired} must never return SPA HTML"
        );
    }

    // 2. POST /api/frame -> single-use GET /api/frame/{cap} returns unique per-request CSP nonces
    //    with strict blob:-free, unsafe-inline-free CSP and frozen window.impFrame bootstrap.
    let origin = format!("http://{}", u.addr);
    let mint_hdrs = [
        ("Content-Type", "application/json"),
        ("Origin", origin.as_str()),
        ("Sec-Fetch-Site", "same-origin"),
    ];
    let frame_hdrs = [
        ("Sec-Fetch-Dest", "iframe"),
        ("Sec-Fetch-Site", "same-origin"),
    ];
    let mint_payload = r#"{"title":"Parity","srcModule":"const b = await window.impFrame.ready; b.notifyReady();"}"#;
    let m1 = raw_http(u.addr, "POST", "/api/frame", &mint_hdrs, Some(mint_payload)).await;
    let m2 = raw_http(u.addr, "POST", "/api/frame", &mint_hdrs, Some(mint_payload)).await;
    assert_eq!(m1.status, 201, "m1={}", m1.body());
    assert_eq!(m2.status, 201, "m2={}", m2.body());
    let j1: Value = serde_json::from_str(m1.body()).unwrap();
    let j2: Value = serde_json::from_str(m2.body()).unwrap();
    let url1 = j1["url"].as_str().expect("frame url 1");
    let url2 = j2["url"].as_str().expect("frame url 2");
    assert_ne!(url1, url2);
    assert_ne!(j1["initNonce"], j2["initNonce"]);

    let fr1 = raw_http(u.addr, "GET", url1, &frame_hdrs, None).await;
    let fr2 = raw_http(u.addr, "GET", url2, &frame_hdrs, None).await;
    assert_eq!(fr1.status, 200, "fr1={}", fr1.body());
    assert_eq!(fr2.status, 200, "fr2={}", fr2.body());
    assert_eq!(raw_http(u.addr, "GET", url1, &frame_hdrs, None).await.status, 404);
    assert_eq!(raw_http(u.addr, "GET", url2, &frame_hdrs, None).await.status, 404);

    assert_eq!(header_value(&fr1.headers, "cache-control"), Some("no-store"));
    assert_eq!(header_value(&fr1.headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header_value(&fr1.headers, "referrer-policy"), Some("no-referrer"));
    let csp1 = header_value(&fr1.headers, "content-security-policy").expect("csp1");
    let csp2 = header_value(&fr2.headers, "content-security-policy").expect("csp2");
    let expected_fa = format!("frame-ancestors {origin}");
    for directive in [
        "default-src 'none'",
        "connect-src 'none'",
        "worker-src 'none'",
        "frame-src 'none'",
        "object-src 'none'",
        "form-action 'none'",
        "base-uri 'none'",
        "sandbox allow-scripts",
        "script-src 'nonce-",
        "style-src 'nonce-",
        expected_fa.as_str(),
    ] {
        assert!(csp1.contains(directive), "csp1 missing {directive}: {csp1}");
    }
    for disallowed in ["blob:", "unsafe-inline", "unsafe-eval"] {
        assert!(!csp1.contains(disallowed), "csp1 must forbid {disallowed}: {csp1}");
    }
    let script_src = csp1
        .split(';')
        .find(|d| d.trim().starts_with("script-src"))
        .unwrap_or("");
    assert_ne!(csp1, csp2, "CSP nonce must be unique per request");

    let body = fr1.body();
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
        assert!(body.contains(mod_spec), "/api/frame/{{cap}} missing SDK bundle {mod_spec}");
    }
    for forbidden in [
        "@imp/core/host/",
        "core/host/",
        "@imp/core/sw",
        "@imp/core/client",
        "core/client.js",
        "@imp/core/platform",
        "core/platform.js",
        "core/sw.js",
        "transports/store.js",
        "transports/sse_worker.js",
        "webmcp/server.js",
        "window.IMP_WIDGET",
    ] {
        assert!(!body.contains(forbidden), "/api/frame/{{cap}} must withhold {forbidden}");
    }
    assert!(
        script_src.contains("/assets/") && script_src.contains("/ui/"),
        "script-src must allow versioned /assets/<hash>/ui/ modules: {script_src}"
    );
    let im_idx = body.find("<script type=\"importmap\"").expect("importmap script tag");
    let mod_idx = body.find("<script type=\"module\"").expect("module script tag");
    assert!(im_idx < mod_idx, "importmap must appear before module script");
    assert!(body.contains("Object.defineProperty(win,'impFrame'"));
    assert!(body.contains("s.removeAttribute('nonce')"));

    u.end().await;

    // 3. Auth-enabled server: /widget_frame* returns 401 unauth and 404 authed;
    //    cap-scoped plugin & user frame assets serve with CORS for opaque `Origin: null`.
    let tmp = tempfile::tempdir().unwrap();
    let plug_dir = tmp.path().join("plugins/alpha");
    std::fs::create_dir_all(plug_dir.join("ui/dist")).unwrap();
    std::fs::write(
        plug_dir.join("plugin.toml"),
        "name = \"alpha\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"alpha\"\n",
    )
    .unwrap();
    std::fs::write(plug_dir.join("ui/dist/entry.js"), "import { V } from './dep.js'; export { V };\n").unwrap();
    std::fs::write(plug_dir.join("ui/dist/dep.js"), "export const V = 42;\n").unwrap();
    let alpha_sha = compute_plugin_assets_hash(&plug_dir).expect("alpha sha");

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins.alpha]\nallow = [\"widgets\"]\n").unwrap();
    let ui_dir = ui_assets_dir_for_config(Some(&cfg_path)).expect("ui dir");
    std::fs::create_dir_all(ui_dir.join("widgets")).unwrap();
    std::fs::write(ui_dir.join("widgets/card.mjs"), "export const CARD = 'ok';\n").unwrap();
    let user_sha = compute_user_assets_hash(&ui_dir).expect("user sha");

    let tok = "frame-parity-secret";
    let (au, _adb, _astore) = Ui::start_seeded("wave2b_auth.db", |_, _| {}, |mut c| {
        c.plugin_roots = vec![plug_dir.clone()];
        c.with_config_path(cfg_path.clone()).with_auth_token(tok)
    })
    .await;
    let bearer = format!("Bearer {tok}");
    let auth = ("Authorization", bearer.as_str());
    for retired in ["/widget_frame", "/widget_frame/foo"] {
        assert_eq!(raw_http(au.addr, "GET", retired, &[], None).await.status, 401);
        let r = raw_http(au.addr, "GET", retired, &[auth], None).await;
        assert_eq!(r.status, 404);
        assert!(!r.body().contains("<!doctype html>"));
    }
    let a_origin = format!("http://{}", au.addr);
    let a_mint_hdrs = [
        auth,
        ("Content-Type", "application/json"),
        ("Origin", a_origin.as_str()),
        ("Sec-Fetch-Site", "same-origin"),
    ];
    let uncapped = format!("/plugin-assets/alpha/{alpha_sha}/ui/dist/entry.js");
    assert_eq!(raw_http(au.addr, "GET", &uncapped, &[], None).await.status, 401);
    for (src_url, base_prefix, rel, extra_rel) in [
        (
            uncapped,
            format!("/plugin-assets/alpha/{alpha_sha}/"),
            "ui/dist/entry.js",
            Some("ui/dist/dep.js"),
        ),
        (
            format!("/user-assets/{user_sha}/widgets/card.mjs"),
            format!("/user-assets/{user_sha}/"),
            "widgets/card.mjs",
            None,
        ),
    ] {
        let req = json!({ "srcUrl": src_url }).to_string();
        let pm = raw_http(au.addr, "POST", "/api/frame", &a_mint_hdrs, Some(&req)).await;
        assert_eq!(pm.status, 201, "mint {src_url}: {}", pm.body());
        let doc_url = serde_json::from_str::<Value>(pm.body()).unwrap()["url"]
            .as_str()
            .unwrap()
            .to_string();
        let doc = raw_http(au.addr, "GET", &doc_url, &frame_hdrs, None).await;
        assert_eq!(doc.status, 200);
        assert_eq!(raw_http(au.addr, "GET", &doc_url, &frame_hdrs, None).await.status, 404);
        let mod_src = extract_module_src(doc.body());
        let full_prefix = mod_src.strip_suffix(rel).expect("cap asset suffix");
        let cap = full_prefix
            .strip_prefix(&format!("{a_origin}{base_prefix}"))
            .expect("cap asset prefix")
            .trim_end_matches('/');
        assert!(is_hex128(cap), "cap={cap}");
        let doc_csp = header_value(&doc.headers, "content-security-policy").expect("doc csp");
        assert!(doc_csp.contains(full_prefix) && !doc_csp.contains("blob:"), "csp={doc_csp}");
        for item in std::iter::once(rel).chain(extra_rel) {
            let asset = raw_http(
                au.addr,
                "GET",
                &format!("{base_prefix}{cap}/{item}"),
                &[("Origin", "null")],
                None,
            )
            .await;
            assert_eq!(asset.status, 200, "GET {item}: {}", asset.body());
            assert_eq!(header_value(&asset.headers, "access-control-allow-origin"), Some("*"));
            assert_eq!(
                header_value(&asset.headers, "cross-origin-resource-policy"),
                Some("cross-origin")
            );
        }
        let forged = format!("{base_prefix}{}/{rel}", "0".repeat(32));
        assert_eq!(
            raw_http(au.addr, "GET", &forged, &[("Origin", "null")], None)
                .await
                .status,
            404
        );
    }

    au.end().await;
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
    let tmp = tempfile::tempdir().unwrap();
    let plug_dir = tmp.path().join("plugins/pentest");
    std::fs::create_dir_all(plug_dir.join("ui/dist")).unwrap();
    std::fs::write(
        plug_dir.join("plugin.toml"),
        "name = \"pentest\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"pentest\"\n",
    )
    .unwrap();
    std::fs::write(plug_dir.join("ui/dist/dep.js"), "export const DEP_TAG = 'cap-dep-ok';\n")
        .unwrap();
    std::fs::write(
        plug_dir.join("ui/dist/entry.js"),
        r#"import { DEP_TAG } from './dep.js';
import { getResolvedTheme } from '@imp/theme';
import { defineBadge } from '@imp/components/badge.js';
import { isReducedMotion } from '@imp/core/motion';
import { can } from '@imp/core/doors';

const bridge = await window.impFrame.ready;
defineBadge();
const theme = getResolvedTheme();
const results = {
  originIsNull: window.origin === 'null',
  impHostAbsent: window.ImpHost === undefined,
  legacyBridgeAbsent: window['IMP_' + 'WIDGET'] === undefined,
  impFrameFrozen: Object.isFrozen(bridge),
  impFrameRedefineBlocked: false,
  depLoaded: DEP_TAG === 'cap-dep-ok',
  themeLoaded: typeof theme.scheme === 'string',
  rootScheme: document.documentElement.getAttribute('data-scheme'),
  computedColorScheme: getComputedStyle(document.documentElement).colorScheme,
  motionLoaded: typeof isReducedMotion === 'function',
  doorsLoaded: can('ui.read', bridge.capabilities) === true,
  nonceLeakedInDom: !Array.from(document.querySelectorAll('script')).every((s) => !s.nonce && !s.getAttribute('nonce')),
  blobImportBlocked: false,
  workerBlocked: false,
  evalBlocked: false,
  inlineScriptBlocked: true,
  inlineStyleBlocked: true,
  fetchBlocked: false,
  parentDocBlocked: false,
  clientImportBlocked: false,
  platformImportBlocked: false,
  hostClientImportBlocked: false,
  hostPlatformImportBlocked: false,
};
try {
  Object.defineProperty(window, 'impFrame', { value: {} });
} catch (e) {
  results.impFrameRedefineBlocked = e instanceof TypeError;
}
const blobUrl = URL.createObjectURL(new Blob(['export const pwn = 1;'], { type: 'text/javascript' }));
const workerBlobUrl = URL.createObjectURL(new Blob(["self.postMessage('pwn');"], { type: 'text/javascript' }));
try {
  try { await import(blobUrl); } catch (_e) { results.blobImportBlocked = true; }
  results.workerBlocked = await new Promise((resolve) => {
    try {
      const w = new Worker(workerBlobUrl);
      const wt = setTimeout(() => { w.terminate(); resolve(false); }, 1000);
      w.onerror = (ev) => { ev.preventDefault(); clearTimeout(wt); w.terminate(); resolve(true); };
      w.onmessage = () => { clearTimeout(wt); w.terminate(); resolve(false); };
    } catch (_e) {
      resolve(true);
    }
  });
} finally {
  URL.revokeObjectURL(blobUrl);
  URL.revokeObjectURL(workerBlobUrl);
}
try { eval('1 + 1'); } catch (_e) { results.evalBlocked = true; }
const evilScript = document.createElement('script');
evilScript.textContent = 'window.__IMP_INLINE_XSS = true;';
document.body.appendChild(evilScript);
if (window.__IMP_INLINE_XSS) results.inlineScriptBlocked = false;
const evilStyle = document.createElement('style');
evilStyle.textContent = 'body { outline: 17px solid red; }';
document.head.appendChild(evilStyle);
if (getComputedStyle(document.body).outlineWidth === '17px') results.inlineStyleBlocked = false;
try { await fetch('/healthz'); } catch (_e) { results.fetchBlocked = true; }
try { void window.parent.document.title; } catch (_e) { results.parentDocBlocked = true; }
try { await import('@imp/core/client'); } catch (_e) { results.clientImportBlocked = true; }
try { await import('@imp/core/platform'); } catch (_e) { results.platformImportBlocked = true; }
try { await import('@imp/core/host/client'); } catch (_e) { results.hostClientImportBlocked = true; }
try { await import('@imp/core/host/platform'); } catch (_e) { results.hostPlatformImportBlocked = true; }
const badge = document.createElement('imp-badge');
badge.textContent = bridge.frameId + ':' + theme.scheme;
document.body.appendChild(badge);
bridge.notifyReady();
await bridge.dispatch('pentest.report', results);
"#,
    )
    .unwrap();
    let plug_sha = compute_plugin_assets_hash(&plug_dir).expect("pentest sha");
    let src_url = format!("/plugin-assets/pentest/{plug_sha}/ui/dist/entry.js");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins.pentest]\nallow = [\"widgets\"]\n").unwrap();

    let (u, _db, _store) = Ui::start_seeded("imp_frame_cdp.db", |_, _| {}, |mut c| {
        c.plugin_roots = vec![plug_dir.clone()];
        c.with_config_path(cfg_path.clone())
    })
    .await;
    let base_url = format!("http://{}", u.addr);

    let mut py = String::from(CDP_CLIENT_PY);
    py.push_str(
        r#"
import os, shutil, subprocess, sys, tempfile, urllib.error, urllib.parse, urllib.request
import websockets

chrome = os.environ["CHROME_BIN"]
base_url = sys.argv[1].rstrip("/")
frame_src_url = sys.argv[2]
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
  const retiredRoot = (await fetch('/widget_frame', { cache: 'no-store' })).status;
  const retiredSub = (await fetch('/widget_frame/foo', { cache: 'no-store' })).status;
  const mintRes = await fetch('/api/frame', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ title: 'Pentest', srcUrl: __FRAME_SRC_URL__, srcHtml: '<div id="root"></div>' }),
  });
  if (mintRes.status !== 201) {
    throw new Error('POST /api/frame failed: ' + mintRes.status + ' ' + (await mintRes.text()));
  }
  const minted = await mintRes.json();
  const iframe = document.createElement('iframe');
  iframe.setAttribute('sandbox', 'allow-scripts');
  iframe.setAttribute('data-imp-pentest', '1');
  iframe.src = minted.url;
  const helloEvents = [];
  const helloPromise = new Promise((resolve, reject) => {
    const cleanup = () => {
      clearTimeout(t);
      window.removeEventListener('message', onMsg);
      iframe.removeEventListener('error', onErr);
    };
    const onErr = () => {
      cleanup();
      reject(new Error('imp-frame iframe error event (href=' + location.href + ')'));
    };
    const onMsg = (ev) => {
      if (ev.source !== iframe.contentWindow || !ev.data || typeof ev.data !== 'object') return;
      helloEvents.push(ev.data);
      if (ev.data.v === 1 && ev.data.type === 'frame.hello' && ev.data.initNonce === minted.initNonce) {
        cleanup();
        resolve(ev.data);
      }
    };
    const t = setTimeout(() => {
      cleanup();
      reject(new Error(
        'frame.hello timeout after 25000ms (href=' + location.href +
        ', readyState=' + document.readyState +
        ', events=' + JSON.stringify(helloEvents) + ')'
      ));
    }, 25000);
    window.addEventListener('message', onMsg);
    iframe.addEventListener('error', onErr, { once: true });
  });
  document.body.appendChild(iframe);
  const ch = new MessageChannel();
  try {
    const hello = await helloPromise;
    let sawReady = false;
    const reportPromise = new Promise((resolve, reject) => {
      const events = [];
      const cleanup = () => {
        clearTimeout(t);
        ch.port1.onmessage = null;
      };
      ch.port1.onmessage = (ev) => {
        const m = ev.data;
        if (!m || typeof m !== 'object') return;
        events.push(m);
        if (m.v === 1 && m.type === 'frame.ready') {
          sawReady = true;
        } else if (m.v === 1 && m.type === 'frame.dispatch' && m.command === 'pentest.report') {
          ch.port1.postMessage({ v: 1, type: 'host.rpc_result', reqId: m.reqId, ok: true, data: null });
          cleanup();
          resolve(m.args);
        }
      };
      const t = setTimeout(() => {
        cleanup();
        reject(new Error('penetration timeout after 25000ms: ' + JSON.stringify(events)));
      }, 25000);
      ch.port1.start();
    });

    iframe.contentWindow.postMessage({
      v: 1,
      type: 'host.init',
      initNonce: minted.initNonce,
      frameId: 'pen-1',
      theme: { id: 'default', scheme: 'dark' },
      capabilities: { capabilities: ['ui.read'] },
    }, '*', [ch.port2]);

    const report = await reportPromise;
    return { retiredRoot, retiredSub, frameUrl: minted.url, hello, sawReady, report };
  } finally {
    ch.port1.close();
    iframe.remove();
  }
})()""".replace("__FRAME_SRC_URL__", json.dumps(frame_src_url))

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
                label="imp_frame_penetration",
                expected_origin=expected_origin,
                loader_id=nav.get("loaderId"),
                attempt_timeout=60.0,
                total_timeout=90.0,
                max_attempts=3,
            )
            diag_json = lambda: json.dumps(cdp.diag(), default=str, sort_keys=True)
            assert isinstance(val, dict), f"expected dict result, got {val!r} | {diag_json()}"
            assert val.get("retiredRoot") == 404 and val.get("retiredSub") == 404, (
                f"expected retired /widget_frame* 404, got {val!r} | {diag_json()}"
            )
            hello = val.get("hello")
            assert isinstance(hello, dict) and hello.get("type") == "frame.hello", (
                f"expected frame.hello, got {val!r} | {diag_json()}"
            )
            assert val.get("sawReady") is True, f"expected frame.ready, got {val!r} | {diag_json()}"
            rep = val.get("report")
            assert isinstance(rep, dict), f"expected report dict, got {val!r} | {diag_json()}"
            for k in [
                "originIsNull", "impHostAbsent", "legacyBridgeAbsent",
                "impFrameFrozen", "impFrameRedefineBlocked", "depLoaded",
                "themeLoaded", "motionLoaded", "doorsLoaded",
                "blobImportBlocked", "workerBlocked",
                "evalBlocked", "inlineScriptBlocked", "inlineStyleBlocked",
                "fetchBlocked", "parentDocBlocked",
                "clientImportBlocked", "platformImportBlocked",
                "hostClientImportBlocked", "hostPlatformImportBlocked",
            ]:
                assert rep.get(k) is True, (
                    f"failed penetration check {k}: {rep!r} | {diag_json()}"
                )
            assert rep.get("nonceLeakedInDom") is False, f"nonce leaked: {rep!r} | {diag_json()}"
            assert rep.get("rootScheme") == "dark", f"bad rootScheme: {rep!r} | {diag_json()}"
            assert rep.get("computedColorScheme") == "dark", (
                f"bad computedColorScheme: {rep!r} | {diag_json()}"
            )
            replay_req = urllib.request.Request(
                base_url + val["frameUrl"],
                headers={"Sec-Fetch-Dest": "iframe", "Sec-Fetch-Site": "same-origin"},
            )
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            try:
                with opener.open(replay_req, timeout=5.0) as resp:
                    raise AssertionError(f"expected 404 on replayed frame cap, got {resp.status}")
            except urllib.error.HTTPError as err:
                assert err.code == 404, f"expected 404 on replayed frame cap, got {err.code}"
            print("IMP_FRAME_SANDBOX_PASS")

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

    if let Some(out) = run_cdp_python_script(&py, &[&base_url, &src_url]).await {
        assert!(
            out.status.success(),
            "imp-frame CDP test failed!\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("IMP_FRAME_SANDBOX_PASS"));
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

    // OD-1(A): `ui/core/view_spec.ts` remains deleted; compilation lives purely in Rust.
    let view_spec_ts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("core/view_spec.ts");
    assert!(!view_spec_ts.exists(), "ui/core/view_spec.ts must stay absent");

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

    // Call method parity with `ui/core/mount.ts` `isMethod` (dotted alpha-leading segments, <= 128 chars).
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


