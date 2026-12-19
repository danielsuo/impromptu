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

#[tokio::test]
async fn widget_frame_sandbox_esm_and_penetration_cdp() {
    let (u, _db, _store) = Ui::start_seeded("widget_frame_cdp.db", |_, _| {}, |c| c).await;
    let base_url = format!("http://{}", u.addr);

    let py = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, urllib.request
import websockets

chrome = os.environ["CHROME_BIN"]
base_url = sys.argv[1]

tmp_root = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or None
if tmp_root:
    os.makedirs(tmp_root, exist_ok=True)
prof = tempfile.mkdtemp(prefix="imp_wf_cdp_", dir=tmp_root)
p = subprocess.Popen(
    [
        chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--disable-dev-shm-usage", "--no-first-run", "--no-default-browser-check",
        "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,800",
        base_url + "/",
    ],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
try:
    ws_url = None
    for _ in range(120):
        line = p.stderr.readline()
        if "DevTools listening on " in line:
            ws_url = line.split("DevTools listening on ", 1)[1].strip()
            break
    assert ws_url, "chrome devtools port never appeared"
    port = ws_url.split(":", 2)[2].split("/", 1)[0]
    pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
    page_ws = next(t["webSocketDebuggerUrl"] for t in pages if t.get("type") == "page")

    async def run():
        async with websockets.connect(page_ws, max_size=8_000_000) as ws:
            mid = 0
            cdp_logs = []
            async def send(method, params=None):
                nonlocal mid
                mid += 1
                await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get("id") == mid:
                        return msg
                    if msg.get("method") in ("Log.entryAdded", "Runtime.exceptionThrown"):
                        cdp_logs.append(msg)

            await send("Runtime.enable")
            await send("Log.enable")
            await asyncio.sleep(0.5)

            r = await send("Runtime.evaluate", {
                "expression": """(async () => {
                  const iframe = document.createElement('iframe');
                  iframe.setAttribute('sandbox', 'allow-scripts');
                  iframe.src = '/widget_frame';
                  const readyPromise = new Promise((resolve, reject) => {
                    const t = setTimeout(() => reject(new Error('widget.ready timeout')), 5000);
                    const onMsg = (ev) => {
                      if (ev.source === iframe.contentWindow && ev.data && ev.data.type === 'widget.ready') {
                        clearTimeout(t);
                        window.removeEventListener('message', onMsg);
                        resolve(ev.data);
                      }
                    };
                    window.addEventListener('message', onMsg);
                  });
                  document.body.appendChild(iframe);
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
                    const t = setTimeout(() => reject(new Error('penetration timeout: ' + JSON.stringify(events))), 5000);
                    const onMsg = (ev) => {
                      if (ev.source !== iframe.contentWindow || !ev.data || typeof ev.data !== 'object') return;
                      events.push(ev.data);
                      if (ev.data.type === 'widget.emit' && ev.data.kind === 'widget.penetration_report') {
                        clearTimeout(t);
                        window.removeEventListener('message', onMsg);
                        resolve(ev.data.payload);
                      }
                    };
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
                  iframe.remove();
                  return { ready, report };
                })()""",
                "awaitPromise": True,
                "returnByValue": True,
            })
            res = r.get("result", {})
            assert "exceptionDetails" not in res, f"JS exception: {res}\nCDP logs: {cdp_logs}"
            val = res["result"]["value"]
            assert val["ready"]["importmap"] is True, val
            rep = val["report"]
            for k in [
                "originIsNull", "themeLoaded", "motionLoaded", "doorsLoaded",
                "createObjectUrlBlocked", "definePropertyBlocked",
                "evalBlocked", "inlineScriptBlocked", "fetchBlocked", "parentDocBlocked",
            ]:
                assert rep[k] is True, f"failed penetration check {k}: {rep}"
            assert rep["nonceLeakedInDom"] is False, rep
            assert rep["rootScheme"] == "dark", rep
            assert rep["computedColorScheme"] == "dark", rep
            print("WIDGET_FRAME_SANDBOX_PASS")

    asyncio.run(run())
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except Exception:
        p.kill()
    shutil.rmtree(prof, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(py, &[&base_url]).await {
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


