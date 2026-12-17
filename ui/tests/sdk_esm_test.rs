//! Wave 2A tests for the pure ES2022 5-module `@imp/*` SDK, pure `ui/components/*`,
//! `ui/widgets/{feedback,models}/` decoupling, and Chrome CDP E2E behavior.

#[allow(dead_code)]
mod common;

use common::Ui;
use serde_json::json;

#[tokio::test]
async fn sdk_esm_routes_and_purity_contracts() {
    let (u, _db, store) = Ui::start_seeded("sdk_routes.db", |_, _| {}, |c| c).await;

    // 1. Shell index.html includes <script type="importmap"> before <script type="module" src="/components.js">.
    let idx = agent_test_common::http::raw_http(u.addr, "GET", "/", &[], None).await;
    assert_eq!(idx.status, 200);
    let html = idx.body();
    let importmap_pos = html.find("<script type=\"importmap\">").expect("missing importmap in /");
    let components_pos = html
        .find("<script type=\"module\" src=\"/components.js\">")
        .expect("missing module /components.js");
    assert!(importmap_pos < components_pos, "importmap must precede module scripts");
    for spec in [
        "\"@imp/components\":\"/sdk/components.js\"",
        "\"@imp/motion\":\"/sdk/motion.js\"",
        "\"@imp/store\":\"/sdk/store.js\"",
        "\"@imp/doors\":\"/sdk/doors.js\"",
        "\"@imp/tokens.css\":\"/sdk/tokens.css\"",
    ] {
        assert!(html.contains(spec), "importmap missing {spec}");
    }

    // 2. All 5 @imp/* SDK endpoints return 200 with pure ES2022 / CSS content.
    let tok = agent_test_common::http::raw_http(u.addr, "GET", "/sdk/tokens.css", &[], None).await;
    assert_eq!(tok.status, 200);
    assert!(tok.body().contains("--imp-density"));

    let sdk_comp =
        agent_test_common::http::raw_http(u.addr, "GET", "/sdk/components.js", &[], None).await;
    assert_eq!(sdk_comp.status, 200);
    let comp_body = sdk_comp.body();
    for sym in [
        "createList",
        "createTable",
        "createBoard",
        "createSparkline",
        "createTimeseriesChart",
        "createFilterBar",
        "createProposalBar",
        "createConfirmGate",
        "openConfirmGate",
        "registerPureComponents",
    ] {
        assert!(comp_body.contains(sym), "/sdk/components.js missing {sym}");
    }
    for forbidden in ["window.__IMP_", "IMP_COMPONENTS", "feedback_fab", "quota_panel"] {
        assert!(
            !comp_body.contains(forbidden),
            "/sdk/components.js must stay pure (found {forbidden})"
        );
    }

    let sdk_motion =
        agent_test_common::http::raw_http(u.addr, "GET", "/sdk/motion.js", &[], None).await;
    assert_eq!(sdk_motion.status, 200);
    for sym in [
        "animateIconAction",
        "attachSlidingIndicator",
        "attachSwipePager",
        "animateFlip",
        "animateEnter",
    ] {
        assert!(sdk_motion.body().contains(sym), "/sdk/motion.js missing {sym}");
    }

    let sdk_store =
        agent_test_common::http::raw_http(u.addr, "GET", "/sdk/store.js", &[], None).await;
    assert_eq!(sdk_store.status, 200);
    for sym in [
        "read",
        "commit",
        "widgetAction",
        "subscribe",
        "createStoreClient",
        "select",
        "getSelection",
        "onSelect",
        "normalizeSelection",
        "callTool",
        "canSandboxCallTool",
        "isDeniedToolName",
    ] {
        assert!(sdk_store.body().contains(sym), "/sdk/store.js missing {sym}");
    }
    assert!(
        !sdk_store.body().contains("window.__IMP_"),
        "/sdk/store.js must not leak window.__IMP_ globals"
    );
    let sel_bus = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/core/selection_bus/index.js",
        &[],
        None,
    )
    .await;
    assert_eq!(sel_bus.status, 200);
    assert!(sel_bus.body().contains("registerSandboxSelectionFrame"));

    let sel_verify_req = impromptu_ui::surface_verify::WidgetVerifyRequest {
        title: "Widget Selection + callTool SDK Test".into(),
        module_ts: r#"
import { select, onSelect, getSelection, widgetAction, callTool } from '@imp/store';
export function mount(root: HTMLElement) {
  const unsub = onSelect((sel) => {
    root.dataset.sel = `${sel.kind}:${sel.id}`;
  }, { kind: 'node' });
  select({ kind: 'node', id: 'task-1', label: 'Task 1' });
  const cur = getSelection('node');
  void widgetAction('ping', { id: cur?.id });
  void callTool('pet.pet.feed', { id: cur?.id }, { door: 'two-way' });
  return { destroy: () => unsub() };
}
"#
        .into(),
        reads: vec![],
        capabilities: vec!["ui.select".into(), "tools.call".into()],
        tainted: false,
    };
    let sel_verify_res = impromptu_ui::surface_verify::verify_widget_spec(
        &sel_verify_req,
        &impromptu_ui::surface_verify::WidgetVerifyOptions::default(),
    );
    assert!(
        sel_verify_res.is_ok(),
        "Selection + callTool SDK WidgetVerify failed: {sel_verify_res:?}"
    );
    assert!(impromptu_ui::surface_verify::is_denied_surface_capability("tools.call:shell"));
    assert!(impromptu_ui::surface_verify::is_denied_surface_capability("tools.call:SHELL.exec"));
    assert!(impromptu_ui::surface_verify::is_denied_surface_capability("tools.call:sh"));
    assert!(impromptu_ui::surface_verify::is_denied_surface_capability("tools.call:bash.run"));
    assert!(impromptu_ui::surface_verify::is_denied_surface_capability("tools.call:FS.WRITE:/etc/passwd"));
    assert!(impromptu_ui::surface_verify::is_denied_surface_capability("tools.call:fs.write"));
    assert!(
        impromptu_ui::surface_verify::clamp_capabilities(
            &["tools.call".into(), "store.read".into(), "ui.select".into()],
            true,
        ) == vec!["store.read".to_string(), "ui.select".to_string()],
        "tainted surface must strip tools.call capability"
    );

    // Verify backend ToolAccessPolicy gate on handle_post_plugin_widget_action returns 403 when ToolGrant::Deny exists.
    impromptu_services::tool_access::grant_tool_access(
        &store,
        &impromptu_store::human_caller(),
        impromptu_services::tool_access::GrantToolAccessReq {
            id: None,
            principal: impromptu_store::human_caller().principal,
            scope: "tool:fake.widget.ping".into(),
            target: None,
            effect: Some(impromptu_services::tool_access::ToolGrantEffect::Deny),
            reason: Some("blocked by policy test".into()),
            ttl_ms: None,
        },
    )
    .unwrap();
    let denied_action_resp = agent_test_common::http::raw_http(
        u.addr,
        "POST",
        "/api/plugins/widgets/fake/widget/action",
        &[("content-type", "application/json")],
        Some(r#"{"action":"ping","payload":{}}"#),
    )
    .await;
    assert_eq!(
        denied_action_resp.status, 403,
        "expected ToolAccessPolicy 403 refusal, got {}: {}",
        denied_action_resp.status,
        denied_action_resp.body()
    );

    let widget_action_req = impromptu_ui::surface_verify::WidgetVerifyRequest {
        title: "Widget Action SDK Test".into(),
        module_ts: r#"
import { widgetAction } from '@imp/store';
export async function mount(root: HTMLElement): Promise<void> {
  const res = await widgetAction<{ ran: boolean }>('bump', { from: 'tier3' });
  root.textContent = res.ok ? String(res.data?.ran ?? false) : 'cancelled';
}
"#
        .into(),
        reads: vec![],
        capabilities: vec!["rpc.call:board:board-panel".into()],
        tainted: false,
    };
    let verified = impromptu_ui::surface_verify::verify_widget_spec(
        &widget_action_req,
        &impromptu_ui::surface_verify::WidgetVerifyOptions::default(),
    )
    .expect("Tier-3 ESM widget importing widgetAction from @imp/store must pass surface_verify");
    assert!(verified.compiled_js.contains("widgetAction"));

    let sdk_doors =
        agent_test_common::http::raw_http(u.addr, "GET", "/sdk/doors.js", &[], None).await;
    assert_eq!(sdk_doors.status, 200);
    for sym in [
        "TwoWay",
        "OneWay",
        "confirmOneWay",
        "propose",
        "can",
        "clampTaintedManifest",
    ] {
        assert!(sdk_doors.body().contains(sym), "/sdk/doors.js missing {sym}");
    }

    // 3. Core, features, and backward-compat shims all serve 200.
    for path in [
        "/core/store_client.js",
        "/core/doors.js",
        "/widgets/feedback/feedback_fab.js",
        "/widgets/usage/quota_panel.js",
        "/widgets/impromptu/index.js",
        "/widgets/impromptu/types.js",
        "/widgets/impromptu/styles.js",
        "/widgets/impromptu/nodes_views.js",
        "/widgets/impromptu/catalog_views.js",
        "/widgets/agents/index.js",
        "/widgets/agents/types.js",
        "/widgets/agents/styles.js",
        "/widgets/agents/actions.js",
        "/widgets/agents/groups.js",
        "/widgets/settings/index.js",
        "/widgets/settings/types.js",
        "/widgets/settings/styles.js",
        "/widgets/settings/toml.js",
        "/widgets/settings/tree.js",
        "/widgets/settings/plugins_tab.js",
        "/widgets/settings/graph_tab.js",
        "/widgets/settings/inspector_types.js",
        "/widgets/settings/inspector_scratch.js",
        "/widgets/settings/inspector_tab.js",
        "/components/feedback_fab.js",
        "/components/timeseries_chart.js",
        "/components/registry.js",
        "/components/confirm_gate.js",
        "/components/proposal_bar.js",
    ] {
        let r = agent_test_common::http::raw_http(u.addr, "GET", path, &[], None).await;
        assert_eq!(r.status, 200, "expected 200 for {path}");
        assert!(!r.body().contains("window.__IMP_"), "{path} leaked window.__IMP_");
        if path.starts_with("/widgets/impromptu/")
            || path.starts_with("/widgets/agents/")
            || path.starts_with("/widgets/settings/")
        {
            assert!(!r.body().contains("window.IMP"), "{path} leaked window.IMP");
        }
    }

    for (entry, expected_imports) in [
        (
            "/widgets/impromptu/index.js",
            vec!["./nodes_views.js", "./catalog_views.js", "./styles.js"],
        ),
        (
            "/widgets/impromptu/nodes_views.js",
            vec!["@imp/components", "@imp/doors"],
        ),
        (
            "/widgets/agents/index.js",
            vec!["@imp/components", "@imp/motion", "./actions.js", "./groups.js"],
        ),
        (
            "/widgets/agents/actions.js",
            vec!["@imp/doors"],
        ),
        (
            "/widgets/settings/index.js",
            vec!["@imp/components", "@imp/doors", "@imp/motion"],
        ),
    ] {
        let r = agent_test_common::http::raw_http(u.addr, "GET", entry, &[], None).await;
        assert_eq!(r.status, 200);
        for imp in expected_imports {
            assert!(r.body().contains(imp), "{entry} missing import {imp}");
        }
    }

    // Retired Layer-2 quota_panel shim returns 404.
    let retired_qp =
        agent_test_common::http::raw_http(u.addr, "GET", "/components/quota_panel.js", &[], None)
            .await;
    assert_eq!(retired_qp.status, 404, "retired /components/quota_panel.js must return 404");

    // Unknown SDK module returns 404.
    let miss = agent_test_common::http::raw_http(u.addr, "GET", "/sdk/missing.js", &[], None).await;
    assert_eq!(miss.status, 404);

    // 4. Legacy /components.js still preserves backward compatibility for Wave 1 callers.
    let bundle = agent_test_common::http::raw_http(u.addr, "GET", "/components.js", &[], None).await;
    assert_eq!(bundle.status, 200);
    for sym in [
        "ImpFeedbackFab",
        "renderQuotaUtilizationPanel",
        "createTable",
        "createBoard",
        "createSparkline",
        "createTimeseriesChart",
        "createFilterBar",
        "createProposalBar",
        "openConfirmGate",
    ] {
        assert!(bundle.body().contains(sym), "/components.js missing {sym}");
    }

    u.end().await;
}

#[tokio::test]
async fn hot_reload_esm_routes_serve_new_disk_modules_and_block_traversal() {
    use agent_test_common::http::raw_http;

    fn header_val(headers: &str, key: &str) -> Option<String> {
        let needle = format!("{}:", key.to_ascii_lowercase());
        headers.lines().find_map(|line| {
            let low = line.to_ascii_lowercase();
            low.starts_with(&needle).then(|| line[needle.len()..].trim().to_string())
        })
    }

    fn write_file(path: &std::path::Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let fe = tmp.path().join("fe");
    write_file(&fe.join("widgets/palette/dist/new_mod.js"), "export const pal = 'ok';\n");
    write_file(&fe.join("core/dist/new_core.js"), "export const core = 'ok';\n");
    write_file(&fe.join("core/workspace/dist/new_sub.js"), "export const sub = 'ok';\n");
    write_file(&fe.join("sdk/dist/new_sdk.js"), "export const sdk = 'ok';\n");
    write_file(&fe.join("components/dist/new_comp.js"), "export const comp = 'ok';\n");
    write_file(&fe.join("widgets/palette/dist/secret.ts"), "export const ts: string = 'no';\n");
    write_file(&fe.join("widgets/palette/dist/secret.rs"), "fn no() {}\n");
    write_file(&fe.join("widgets/palette/dist/secret.toml"), "no = true\n");
    write_file(&fe.join("widgets/palette/dist/.env"), "TOKEN=no\n");
    write_file(&fe.join("widgets/palette/dist/.hidden.js"), "export const no = 1;\n");
    write_file(&fe.join("widgets/palette/root_only.js"), "export const no = 2;\n");
    write_file(&fe.join("secret.js"), "export const no = 3;\n");
    write_file(&outside.path().join("outside.js"), "export const escaped = true;\n");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            outside.path().join("outside.js"),
            fe.join("widgets/palette/dist/sym_escape.js"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            fe.join("widgets/palette/dist/.env"),
            fe.join("widgets/palette/dist/sym_env.js"),
        )
        .unwrap();
    }

    let fe_cfg = fe.clone();
    let (u_fe, _db, _store) = Ui::start_seeded("esm_hr_fe.db", |_, _| {}, move |mut c| {
        c.hot_reload = true;
        c.frontend_dir = Some(fe_cfg);
        c
    })
    .await;

    // 1. Newly added sibling dist/*.js modules return 200 + application/javascript.
    for (route, expected) in [
        ("/widgets/palette/new_mod.js", "export const pal = 'ok';\n"),
        ("/core/new_core.js", "export const core = 'ok';\n"),
        ("/core/workspace/new_sub.js", "export const sub = 'ok';\n"),
        ("/sdk/new_sdk.js", "export const sdk = 'ok';\n"),
        ("/components/new_comp.js", "export const comp = 'ok';\n"),
    ] {
        let resp = raw_http(u_fe.addr, "GET", route, &[], None).await;
        assert_eq!(resp.status, 200, "GET {route} body={}", resp.body());
        let ct = header_val(&resp.headers, "content-type").unwrap_or_default();
        assert!(
            ct.starts_with("application/javascript"),
            "GET {route} expected application/javascript content-type, got {ct:?}"
        );
        assert_eq!(resp.body(), expected, "GET {route}");
    }

    // Adding a file after an initial 404 is served immediately (404s are not cached).
    let before = raw_http(u_fe.addr, "GET", "/widgets/palette/late_mod.js", &[], None).await;
    assert_eq!(before.status, 404);
    write_file(&fe.join("widgets/palette/dist/late_mod.js"), "export const late = 1;\n");
    let after = raw_http(u_fe.addr, "GET", "/widgets/palette/late_mod.js", &[], None).await;
    assert_eq!(after.status, 200);
    assert_eq!(after.body(), "export const late = 1;\n");

    // 2. Traversal, encoded traversal, backslash, null byte, non-.js, dotfiles, and symlinks -> 404.
    let blocked = [
        "/widgets/palette/../root_only.js",
        "/widgets/palette/../../../secret.js",
        "/widgets/palette/..%2froot_only.js",
        "/widgets/palette/..%2f..%2f..%2fsecret.js",
        "/widgets/palette/%2e%2e%2froot_only.js",
        "/widgets/..%2fpalette/new_mod.js",
        "/widgets/../new_mod.js",
        "/widgets/palette/..%5croot_only.js",
        "/widgets/palette/secret.ts%00.js",
        "/widgets/palette/%2fnew_mod.js",
        "/widgets/palette/secret.ts",
        "/widgets/palette/secret.rs",
        "/widgets/palette/secret.toml",
        "/widgets/palette/.env",
        "/widgets/palette/.hidden.js",
        "/widgets/palette/root_only.js",
        "/core/..%2fsecret.js",
        "/sdk/..%2fsecret.js",
        "/components/..%2fsecret.js",
        #[cfg(unix)]
        "/widgets/palette/sym_escape.js",
        #[cfg(unix)]
        "/widgets/palette/sym_env.js",
    ];
    for route in blocked {
        let resp = raw_http(u_fe.addr, "GET", route, &[], None).await;
        assert_eq!(resp.status, 404, "expected 404 for {route}, got {}", resp.status);
        assert!(!resp.body().contains("escaped"), "leaked symlink target on {route}");
        assert!(!resp.body().contains("TOKEN=no"), "leaked .env on {route}");
    }
    u_fe.end().await;

    // 3. Auto-discovered <repo>/ui/assets layout serves sibling ui/widgets/*/dist/*.js and feedback.
    let repo = tmp.path().join("repo");
    let ui_assets = repo.join("ui/assets");
    std::fs::create_dir_all(&ui_assets).unwrap();
    write_file(&repo.join("ui/widgets/palette/dist/new_sib.js"), "export const sib = 'ok';\n");
    write_file(
        &repo.join("plugins/feedback/assets/dist/new_fb.js"),
        "export const fb = 'ok';\n",
    );
    let (u_repo, _db, _store) = Ui::start_seeded("esm_hr_repo.db", |_, _| {}, move |mut c| {
        c.hot_reload = true;
        c.frontend_dir = Some(ui_assets);
        c
    })
    .await;
    let sib = raw_http(u_repo.addr, "GET", "/widgets/palette/new_sib.js", &[], None).await;
    assert_eq!(sib.status, 200);
    assert!(header_val(&sib.headers, "content-type")
        .is_some_and(|ct| ct.starts_with("application/javascript")));
    assert_eq!(sib.body(), "export const sib = 'ok';\n");
    let fb = raw_http(u_repo.addr, "GET", "/widgets/feedback/new_fb.js", &[], None).await;
    assert_eq!(fb.status, 200);
    assert_eq!(fb.body(), "export const fb = 'ok';\n");
    u_repo.end().await;

    // 4. Embedded mode (frontend_dir = None) preserves exact compile-time lookup.
    let (u_emb, _db, _store) = Ui::start_seeded("esm_emb.db", |_, _| {}, |mut c| {
        c.hot_reload = false;
        c.frontend_dir = None;
        c
    })
    .await;
    assert_eq!(
        raw_http(u_emb.addr, "GET", "/widgets/palette/index.js", &[], None).await.status,
        200
    );
    assert_eq!(
        raw_http(u_emb.addr, "GET", "/widgets/palette/new_mod.js", &[], None).await.status,
        404
    );
    u_emb.end().await;
}

#[tokio::test]
async fn sdk_esm_importmap_store_doors_and_components_cdp() {
    let (u, _db, _store) = Ui::start_seeded("sdk_cdp.db", |_, _| {}, |c| c).await;
    let st = u.req("GET", "/api/state", None, 200).await;
    assert!(st.is_object());

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)

with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome",
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=1280,900",
            base_url,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(
            urllib.request.urlopen(
                ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list"
            ).read()
        )
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []

                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")

                for _ in range(50):
                    ready = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('script[type=\"importmap\"]') && window.IMP_COMPONENTS)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)

                expr = """
                (async () => {
                  const C = await import('@imp/components');
                  const M = await import('@imp/motion');
                  const S = await import('@imp/store');
                  const D = await import('@imp/doors');

                  // 1. Store 1P commit (TwoWay default) + read + singleton SSE multiplexing
                  // 1b. SharedWorker SSE mux deduplicates concurrent Store.subscribe streams;
                  //     when SharedWorker is unavailable, EventSource fallback shares 1 stream.
                  const OrigSharedWorker = window.SharedWorker;
                  const OrigEventSource = window.EventSource;
                  let swCreated = 0;
                  let esCreated = 0;
                  let esClosed = 0;
                  let sseAfterSharedWorker = null;
                  let sseAfterTwoSubs = null;
                  let sseAfterOneUnsub = null;
                  let sseAfterAllUnsub = null;
                  const subHits = [];
                  const sub2Hits = [];
                  let fetched = null;
                  try {
                    if (typeof OrigSharedWorker === 'function') {
                      window.SharedWorker = function(url, opts) {
                        swCreated += 1;
                        return new OrigSharedWorker(url, opts);
                      };
                    }
                    window.EventSource = function(url, opts) {
                      esCreated += 1;
                      const es = new OrigEventSource(url, opts);
                      const origClose = es.close.bind(es);
                      es.close = () => {
                        esClosed += 1;
                        return origClose();
                      };
                      return es;
                    };
                    const muxUn1 = S.subscribe({ tags: ['sdk_test_item'] }, (data) => {
                      const nodes = Array.isArray(data?.Nodes) ? data.Nodes : [];
                      subHits.push(nodes.length);
                    });
                    const muxUn2 = S.subscribe({ tags: ['sdk_test_item'] }, (data) => {
                      const nodes = Array.isArray(data?.Nodes) ? data.Nodes : [];
                      sub2Hits.push(nodes.length);
                    });
                    await S.commit({
                      PutNode: {
                        id: 'sdk-node-1',
                        tags: ['sdk_test_item'],
                        owner: 'human:owner',
                        body: { title: 'Alpha', score: 42 },
                      },
                    });
                    fetched = await S.read({ nodeId: 'sdk-node-1' });
                    for (let i = 0; i < 40 && (subHits.length < 2 || sub2Hits.length < 2); i += 1) {
                      await new Promise((r) => setTimeout(r, 15));
                    }
                    sseAfterSharedWorker = { swCreated, esCreated, esClosed };
                    muxUn1();
                    muxUn2();

                    // Verify 1-EventSource singleton fallback when SharedWorker is absent.
                    window.SharedWorker = undefined;
                    const unsub1 = S.subscribe({ kind: 'sdk_test_item' }, () => {});
                    const unsub2 = S.subscribe({ kind: 'sdk_test_item' }, () => {});
                    for (let i = 0; i < 40 && esCreated < 1; i += 1) {
                      await new Promise((r) => setTimeout(r, 15));
                    }
                    sseAfterTwoSubs = { esCreated, esClosed };
                    unsub1();
                    sseAfterOneUnsub = { esCreated, esClosed };
                    unsub2();
                    sseAfterAllUnsub = { esCreated, esClosed };
                  } finally {
                    window.EventSource = OrigEventSource;
                    window.SharedWorker = OrigSharedWorker;
                  }

                  // 2. Real auto-detected window.IMP_WIDGET {ok, data, error} bridge envelope
                  let denyNext = false;
                  let confirmOk = true;
                  const widgetCalls = [];
                  window.IMP_WIDGET = {
                    async store(action, params) {
                      widgetCalls.push([action, params]);
                      if (denyNext) return { ok: false, error: 'capability denied' };
                      if (action === 'read') return { ok: true, data: { HeadSeq: 77 } };
                      return { ok: true, data: { head_seq: 88 } };
                    },
                    async action(name, payload) {
                      widgetCalls.push([name, payload]);
                      return confirmOk
                        ? { ok: true, data: { confirmed: true } }
                        : { ok: false, error: 'denied by parent' };
                    },
                    onUpdate() { return () => {}; },
                    getState() { return { k: 1 }; },
                    setState() {},
                    onTheme(cb) { cb('dark'); return () => {}; },
                  };
                  const sbMode = S.defaultStoreClient.mode;
                  const sbReadData = await S.read('HeadSeq');
                  const sbCommitOk = await S.commit({
                    EmitEvent: { kind: 'ping', target: 'sdk-node-1' },
                  });
                  denyNext = true;
                  let sbReadErr = null;
                  try { await S.read('HeadSeq'); } catch (e) { sbReadErr = e.message; }
                  let sbCommitErr = null;
                  try {
                    await S.commit({ EmitEvent: { kind: 'ping', target: 'sdk-node-1' } });
                  } catch (e) { sbCommitErr = e.message; }
                  const sbConfirmApproved = await D.confirmOneWay({
                    title: 'Sandbox confirm',
                    summary: 'Allow?',
                  });
                  confirmOk = false;
                  const sbConfirmDenied = await D.confirmOneWay({
                    title: 'Sandbox confirm',
                    summary: 'Deny?',
                  });
                  delete window.IMP_WIDGET;

                  // 3. Doors: TwoWay + undo, OneWay ConfirmGate cancel + confirm, taint clamp
                  let twoWayVal = 0;
                  const tw = D.TwoWay({
                    id: 'bump',
                    label: 'Bump',
                    run: (n) => { twoWayVal += n; return twoWayVal; },
                    undo: (_res, n) => { twoWayVal -= n; },
                  });
                  const twRes = await D.propose(tw, 5);
                  const afterTwoWay = twoWayVal;
                  await twRes.undo();
                  const afterUndo = twoWayVal;

                  const clamped = D.clampTaintedManifest({
                    capabilities: ['store.read', 'store.write', 'shell'],
                    tainted: true,
                  });
                  const taintChecks = {
                    readAllowed: D.can('store.read', clamped),
                    writeBlocked: !D.can('store.write', clamped),
                    shellBlocked: !D.can('shell', clamped),
                  };

                  let oneWayRan = 0;
                  const ow = D.OneWay({
                    id: 'purge',
                    label: 'Purge item',
                    capabilities: ['store.write'],
                    confirm: {
                      title: 'Confirm purge',
                      summary: 'Delete test item?',
                      target: 'sdk-node-1',
                      tone: 'bad',
                      actionLabel: 'Purge',
                    },
                    run: () => { oneWayRan += 1; return 'purged'; },
                  });

                  // Cancel path
                  const pCancel = D.propose(ow, undefined);
                  await new Promise((r) => setTimeout(r, 40));
                  const cancelBtn = document.querySelector('[data-confirm-gate="1"] [data-confirm-gate-cancel="1"]');
                  cancelBtn.click();
                  const cancelRes = await pCancel;
                  await new Promise((r) => setTimeout(r, 260));

                  // Confirm path
                  const pConfirm = D.propose(ow, undefined);
                  await new Promise((r) => setTimeout(r, 40));
                  const confirmBtn = document.querySelector('[data-confirm-gate="1"] [data-confirm-gate-confirm="1"]');
                  confirmBtn.click();
                  const confirmRes = await pConfirm;
                  await new Promise((r) => setTimeout(r, 260));

                  // 4. Mount all 7 new pure components into DOM
                  const host = document.createElement('div');
                  host.id = 'sdk-test-host';
                  document.body.appendChild(host);

                  const list = C.createList({
                    items: [{ id: 'a', name: 'Row A' }, { id: 'b', name: 'Row B' }],
                    getKey: (x) => x.id,
                    renderItem: (x) => {
                      const s = document.createElement('span');
                      s.textContent = x.name;
                      return s;
                    },
                  });
                  const table = C.createTable({
                    columns: [
                      { key: 'name', label: 'Name', sortable: true },
                      { key: 'count', label: 'Count', numeric: true, sortable: true },
                    ],
                    rows: [
                      { name: 'Beta', count: 2 },
                      { name: 'Alpha', count: null },
                    ],
                  });
                  const board = C.createBoard({
                    lanes: [
                      { id: 'todo', label: 'Todo' },
                      { id: 'done', label: 'Done', tone: 'working' },
                    ],
                    items: [{ id: 't1', lane: 'todo', title: 'Task 1' }],
                    getLane: (x) => x.lane,
                    renderItem: (x) => document.createTextNode(x.title),
                  });
                  const spark = C.createSparkline({
                    values: [10, 22, null, 18, 30],
                    label: 'Throughput',
                    unit: 'req/s',
                    fill: true,
                    showMinMax: true,
                  });
                  let filterEvents = 0;
                  const fbar = C.createFilterBar({
                    placeholder: 'Search items',
                    chips: [{ id: 'open', label: 'Open' }],
                    resultCount: 2,
                    onChange: () => { filterEvents += 1; },
                  });
                  const proposalHits = [];
                  const pbar = C.createProposalBar({
                    provenance: 'Omni proposal',
                    capabilities: ['store.read', 'store.write'],
                    onKeep: () => proposalHits.push('keep'),
                    onPin: () => proposalHits.push('pin'),
                    onRefine: () => proposalHits.push('refine'),
                    onUndo: () => proposalHits.push('undo'),
                    onSaveAsSkill: () => proposalHits.push('save-skill'),
                  });
                  host.append(list, table, board, spark, fbar, pbar);

                  // Sort table by Name & test FilterBar dynamic Reset + ProposalBar buttons
                  table.querySelector('.imp-table-sort-btn').click();
                  const resetBtnBefore = fbar.querySelector('[data-filter-reset="1"]').hidden;
                  const fInput = fbar.querySelector('.imp-filter-input');
                  fInput.value = 'abc';
                  fInput.dispatchEvent(new Event('input', { bubbles: true }));
                  const resetBtnAfterInput = fbar.querySelector('[data-filter-reset="1"]').hidden;
                  fbar.querySelector('[data-filter-reset="1"]').click();
                  const resetBtnAfterReset = fbar.querySelector('[data-filter-reset="1"]').hidden;
                  fbar.querySelector('[data-filter-chip="open"]').click();
                  const resetBtnAfterChip = fbar.querySelector('[data-filter-reset="1"]').hidden;
                  for (const act of ['keep', 'pin', 'refine', 'undo', 'save-skill']) {
                    pbar.querySelector(`[data-proposal-action="${act}"]`).click();
                  }

                  return {
                    motionOk: typeof M.animateIconAction === 'function'
                      && typeof M.attachSlidingIndicator === 'function'
                      && typeof M.attachSwipePager === 'function'
                      && typeof M.animateFlip === 'function'
                      && typeof M.animateEnter === 'function',
                    fetchedId: fetched?.Node?.id || null,
                    subHitCount: subHits.length,
                    sub2HitCount: sub2Hits.length,
                    sseAfterSharedWorker,
                    sseAfterTwoSubs,
                    sseAfterOneUnsub,
                    sseAfterAllUnsub,
                    sbMode,
                    sbReadData,
                    sbSeq: sbCommitOk.seq,
                    sbReadErr,
                    sbCommitErr,
                    sbConfirmApproved,
                    sbConfirmDenied,
                    afterTwoWay,
                    afterUndo,
                    taintChecks,
                    cancelRes,
                    confirmRes,
                    oneWayRan,
                    listCount: list.querySelectorAll('[role="listitem"]').length,
                    firstSortedCell: table.querySelector('tbody tr td')?.textContent,
                    nullCell: table.querySelector('tbody tr td .imp-null')?.textContent,
                    boardLanes: board.querySelectorAll('.imp-board-lane').length,
                    sparkPoints: spark.querySelector('polyline')?.getAttribute('points') || '',
                    filterEvents,
                    resetStates: {
                      before: resetBtnBefore,
                      afterInput: resetBtnAfterInput,
                      afterReset: resetBtnAfterReset,
                      afterChip: resetBtnAfterChip,
                    },
                    proposalHits,
                  };
                })()
                """
                res = await call("Runtime.evaluate", {
                    "expression": expr,
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                assert not errs, f"Runtime exceptions: {errs}"
                assert "exceptionDetails" not in res, f"Evaluate exception: {res}"
                return res["result"]["value"]

        out = asyncio.run(run())
        assert out["motionOk"] is True, out
        assert out["fetchedId"] == "sdk-node-1", out
        assert out["subHitCount"] >= 1 and out["sub2HitCount"] >= 1, out
        assert out["sseAfterSharedWorker"] == {"swCreated": 1, "esCreated": 0, "esClosed": 0}, out
        assert out["sseAfterTwoSubs"] == {"esCreated": 1, "esClosed": 0}, out
        assert out["sseAfterOneUnsub"] == {"esCreated": 1, "esClosed": 0}, out
        assert out["sseAfterAllUnsub"] == {"esCreated": 1, "esClosed": 1}, out
        assert out["sbMode"] == "widget-sandbox", out
        assert out["sbReadData"] == {"HeadSeq": 77}, out
        assert out["sbSeq"] == 88, out
        assert out["sbReadErr"] == "capability denied", out
        assert out["sbCommitErr"] == "capability denied", out
        assert out["sbConfirmApproved"] is True and out["sbConfirmDenied"] is False, out
        assert out["afterTwoWay"] == 5 and out["afterUndo"] == 0, out
        assert out["taintChecks"] == {"readAllowed": True, "writeBlocked": True, "shellBlocked": True}, out
        assert out["cancelRes"] == {"ok": False, "door": "one-way", "cancelled": True}, out
        assert out["confirmRes"] == {"ok": True, "door": "one-way", "value": "purged"}, out
        assert out["oneWayRan"] == 1, out
        assert out["listCount"] == 2, out
        assert out["firstSortedCell"] == "Alpha", out
        assert out["nullCell"] == "—", out
        assert out["boardLanes"] == 2, out
        assert len(out["sparkPoints"]) > 0, out
        assert out["filterEvents"] == 3, out
        assert out["resetStates"] == {
            "before": True,
            "afterInput": False,
            "afterReset": True,
            "afterChip": False,
        }, out
        assert out["proposalHits"] == ["keep", "pin", "refine", "undo", "save-skill"], out
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"#;

    let base_url = format!("http://{}", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&base_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "sdk_esm CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Confirm Store node persisted from @imp/store commit
    let read_back = u
        .req("POST", "/api/read", Some(&json!({"Node": {"id": "sdk-node-1"}}).to_string()), 200)
        .await;
    assert_eq!(read_back["Node"]["id"], json!("sdk-node-1"));

    u.end().await;
}

#[tokio::test]
async fn p3a_settings_agents_impromptu_light_dark_mobile_cdp() {
    let (u, _db, _store) = Ui::start_seeded(
        "p3a_cdp.db",
        |s, _p| {
            common::upsert_agent(
                s,
                "worker1",
                "worker",
                None,
                Some(json!({"model": "mock-model"})),
                Some(json!({"status": "idle"})),
            );
        },
        |c| c,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(
            &json!({
                "id": "impromptu-health",
                "kind": "health",
                "body": {
                    "title": "Code Health",
                    "strict_arch": true,
                    "tests_passed": true,
                    "total_prod_loc": 12000,
                    "total_test_loc": 8000,
                    "crate_count": 4,
                    "ts_files": 101,
                    "crates": [{"crate": "impromptu_ui", "prod_loc": 5000, "test_loc": 4000, "files": 20}]
                }
            })
            .to_string(),
        ),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(
            &json!({
                "id": "impromptu-roadmap",
                "kind": "roadmap",
                "body": {
                    "title": "Roadmap",
                    "items": [{"id": "rm-p3a", "title": "P3A Slices", "detail": "Settings, Agents, Impromptu", "phase": "Wave 3A"}]
                }
            })
            .to_string(),
        ),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(
            &json!({
                "id": "task-p3a-1",
                "kind": "task",
                "body": {"title": "Verify P3A slices", "status": "in_progress"}
            })
            .to_string(),
        ),
        201,
    )
    .await;

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets
base_url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", base_url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg["result"]
                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.getElementById('settingsBtn') && typeof window.IMP_JUMP_TO_NODE === 'function')", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Shell controls did not mount")

                async def check_view_themes(selector, label, mobile_selector=None):
                    results = []
                    for w, h in [(1440, 900), (443, 511), (390, 844)]:
                        sel = mobile_selector if (w < 600 and mobile_selector) else selector
                        await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": w < 600})
                        for theme in ("light", "dark"):
                            await call("Runtime.evaluate", {"expression": f"document.documentElement.dataset.theme = '{theme}'", "returnByValue": True})
                            await asyncio.sleep(0.08)
                            res = await call("Runtime.evaluate", {
                                "expression": f"""(() => {{
                                    const el = document.querySelector({json.dumps(sel)});
                                    const rect = el ? el.getBoundingClientRect() : null;
                                    return {{
                                        label: {json.dumps(label)},
                                        w: window.innerWidth,
                                        theme: document.documentElement.dataset.theme,
                                        overflowX: document.documentElement.scrollWidth > window.innerWidth + 1,
                                        mounted: Boolean(rect && rect.width > 0 && rect.height > 0),
                                    }};
                                }})()""",
                                "returnByValue": True,
                            })
                            results.append(res["result"]["value"])
                    assert all(x["mounted"] and not x["overflowX"] for x in results), results

                # 1. Impromptu views (Health, Roadmap, Nodes, Node Detail)
                await call("Runtime.evaluate", {"expression": "window.IMP_BAR?.activateWindow?.('preset:impromptu') || window.IMP?.api?.('/api/windows/activate', {body: {id: 'preset:impromptu'}})", "awaitPromise": True, "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"health\"]') && document.querySelector('[data-widget=\"roadmap\"]') && document.querySelector('[data-nodes-scope-bar]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Impromptu views did not mount")
                await check_view_themes('[data-widget="health"]', 'impromptu-health', '#stage .pane:not(.is-collapsed) .pane-body')

                # 2. Agents Observatory slice
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Runtime.evaluate", {"expression": "window.IMP_BAR?.activateWindow?.('preset:agents') || window.IMP?.api?.('/api/windows/activate', {body: {id: 'preset:agents'}})", "awaitPromise": True, "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"agent-manager\"] [data-agent-id=\"worker1\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Agent manager slice did not mount worker1")
                await check_view_themes('[data-widget="agent-manager"]', 'agents')

                # 3. Settings slice via #settingsBtn
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"settings\"] [data-config-section]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Settings slice did not mount config sections")
                await check_view_themes('[data-widget="settings"]', 'settings')

                assert not errs, f"Runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"#;

    let base_url = format!("http://{}", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&base_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "p3a CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn p3b_slack_feature_serves_esm_and_mounts_cdp() {
    let (u, _db, _store) = Ui::start_seeded(
        "p3b_slack_cdp.db",
        |s, _p| {
            common::upsert_agent(
                s,
                "worker1",
                "worker",
                None,
                Some(json!({"model": "mock-model"})),
                Some(json!({"status": "idle"})),
            );
        },
        |c| c,
    )
    .await;

    // 1. All 6 ES2022 Channels widget modules serve cleanly under /widgets/channels/*
    for file in [
        "index.js",
        "types.js",
        "channel_markdown.js",
        "channels_index.js",
        "channel_live.js",
        "channel_views.js",
    ] {
        let path = format!("/widgets/channels/{file}");
        let res = agent_test_common::http::raw_http(u.addr, "GET", &path, &[], None).await;
        assert_eq!(res.status, 200, "GET {path} failed");
        let js = res.body();
        assert!(
            !js.contains("window.__IMP_") && !js.contains("window.IMP"),
            "{path} leaked window.IMP* host globals"
        );
        if file == "channel_views.js" {
            assert!(
                js.contains("propose(") && !js.contains(".run("),
                "channel_views.js must route channel mutations through @imp/doors propose()"
            );
        }
    }

    // /widgets.js serves thin Channels loader shim instead of legacy 2,400-line IIFE
    let wres = agent_test_common::http::raw_http(u.addr, "GET", "/widgets.js", &[], None).await;
    assert_eq!(wres.status, 200);
    let wjs = wres.body();
    assert!(
        wjs.contains("/widgets/channels/index.js"),
        "/widgets.js missing /widgets/channels/index.js loader bridge"
    );
    assert!(
        !wjs.contains("function createFeedPostCard"),
        "/widgets.js still embeds legacy un-migrated channel_views implementation"
    );

    // 2. Seed a Slack post + reply so Channels, Channel Feed, and Thread hydrate via /widgets/channels/*
    let post = u
        .req(
            "POST",
            "/api/node",
            Some(
                &json!({
                    "kind": "post",
                    "body": {"text": "Hello from P3B Slack ESM @worker1 #general", "author": "human", "channel": "general"}
                })
                .to_string(),
            ),
            201,
        )
        .await;
    let root_id = post["node"]["id"].as_str().expect("post node id").to_string();
    let _ = u
        .req(
            "POST",
            "/api/tags/apply",
            Some(&json!({"node_id": &root_id, "add": ["general"]}).to_string()),
            200,
        )
        .await;

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets
base_url = sys.argv[1]
root_id = sys.argv[2]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", base_url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                await call("Runtime.enable")
                await call("Page.enable")

                # Wait for Channels + Channel Feed + window.IMP_SLACK_* hydration
                for _ in range(50):
                    r = await call("Runtime.evaluate", {
                        "expression": f"""(() => Boolean(
                            document.querySelector('[data-widget="channels"] [data-channel-tag="general"]') &&
                            document.querySelector('[data-widget="channel-feed"] [data-post-id="{root_id}"]') &&
                            window.IMP_SLACK_MD && window.IMP_SLACK_INDEX && window.IMP_SLACK_LIVE
                        ))()""",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    dbg = await call("Runtime.evaluate", {
                        "expression": """JSON.stringify({
                            panes: Array.from(document.querySelectorAll('[data-pane-kind]')).map(p => [p.getAttribute('data-pane-kind'), p.querySelector('.pane-body')?.innerHTML?.slice(0, 200)]),
                            md: Boolean(window.IMP_SLACK_MD),
                            idx: Boolean(window.IMP_SLACK_INDEX),
                            live: Boolean(window.IMP_SLACK_LIVE),
                            wKeys: Object.keys(window.TMUX_WIDGETS || {}),
                        })""",
                        "returnByValue": True,
                    })
                    raise AssertionError(f"Slack P3B feature did not hydrate channels/feed: dbg={dbg['result'].get('value')} errs={errs}")

                # Open thread by clicking the seeded post
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-post-id=\"{root_id}\"] .imp-row-trigger, [data-post-id=\"{root_id}\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": f"Boolean(document.querySelector('[data-widget=\"thread\"][data-thread-root-id=\"{root_id}\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Thread pane did not open seeded root")

                for (w, h, mob) in [(1440, 900, False), (443, 511, True)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mob})
                    for th in ("light", "dark"):
                        await call("Runtime.evaluate", {
                            "expression": f"window.IMP.setTheme({json.dumps(th)})",
                            "returnByValue": True,
                        })
                        await asyncio.sleep(0.1)
                        ov = await call("Runtime.evaluate", {
                            "expression": "document.documentElement.scrollWidth <= window.innerWidth",
                            "returnByValue": True,
                        })
                        assert ov["result"].get("value") is True, f"horizontal overflow at {w}x{h} {th}"

                assert not errs, f"Runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"#;

    let base_url = format!("http://{}", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&base_url, &root_id]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "p3b Slack CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn p3c_bar_palette_feedback_routes_and_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();
    let (u, _, _) =
        Ui::start_seeded("p3c_esm_cdp.db", |_, _| {}, move |c| c.with_config_path(&cfg_p)).await;

    // 1. All /widgets/{bar,palette,feedback}/* routes return 200 and zero window.IMP leaks
    for (feat, files) in [
        (
            "bar",
            &[
                "index.js",
                "types.js",
                "styles.js",
                "shared.js",
                "update_dialog.js",
                "window_bar.js",
                "header_actions.js",
                "floating.js",
                "decorators.js",
            ][..],
        ),
        (
            "palette",
            &[
                "index.js",
                "types.js",
                "styles.js",
                "registry.js",
                "builtin_commands.js",
                "llm_fallback.js",
                "palette.js",
                "shortcuts.js",
            ][..],
        ),
        (
            "feedback",
            &["index.js", "types.js", "styles.js", "feedback_host.js", "feedback_fab.js"][..],
        ),
    ] {
        for file in files {
            let path = format!("/widgets/{feat}/{file}");
            let res = agent_test_common::http::raw_http(u.addr, "GET", &path, &[], None).await;
            assert_eq!(res.status, 200, "{path} status={}", res.status);
            let js = res.body();
            assert!(!js.contains("window.IMP"), "{path} leaked window.IMP");
            assert!(!js.contains("window.__IMP_"), "{path} leaked window.__IMP_");
            assert!(!js.contains("!important"), "{path} leaked !important");
            if feat == "bar" && (*file == "update_dialog.js" || *file == "window_bar.js") {
                assert!(
                    js.contains("propose("),
                    "{path} must route TwoWay doors through @imp/doors propose()"
                );
            }
        }
    }

    // 2. /widgets.js serves thin loader shims instead of legacy monolithic implementations
    let wres = agent_test_common::http::raw_http(u.addr, "GET", "/widgets.js", &[], None).await;
    assert_eq!(wres.status, 200);
    let wjs = wres.body();
    for needle in [
        "/widgets/bar/index.js",
        "/widgets/palette/index.js",
        "/widgets/feedback/index.js",
        "/widgets/models/obs_widget.js",
    ] {
        assert!(wjs.contains(needle), "/widgets.js missing loader bridge {needle}");
    }
    for legacy in [
        "function openUpdateDialog(",
        "builtin:slash-commands",
        "function resolvePaneFeedbackContext(",
        "function expandModelFromExplorer(",
    ] {
        assert!(
            !wjs.contains(legacy),
            "/widgets.js still embeds legacy implementation marker: {legacy}"
        );
    }

    // 3. Chrome CDP checks: bar + palette + feedback hydration, interactions, Light/Dark, 443x511
    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets
base_url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", base_url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                await call("Runtime.enable")
                await call("Page.enable")

                # Wait for bar, palette, and feedback ESM slices to hydrate
                for _ in range(50):
                    r = await call("Runtime.evaluate", {
                        "expression": """Boolean(
                            document.querySelector('.w-window-bar .w-win-tab') &&
                            document.querySelector('.w-header-actions [data-widget="omni-btn"]') &&
                            window.IMP_BAR && window.IMP_NAV && window.IMP_COMMANDS &&
                            window.IMP_SHORTCUTS && window.IMP_FEEDBACK &&
                            document.getElementById('imp-bar-widgets-css') &&
                            document.getElementById('imp-command-palette-css') &&
                            document.getElementById('imp-feedback-widget-css')
                        )""",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError(f"P3C slices did not hydrate cleanly; errs={errs}")

                # Open & close Command Palette via IMP_SHORTCUTS
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_SHORTCUTS.openOmni('/')",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-item'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.1)
                else:
                    raise AssertionError("Omni palette did not open/populate items")
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_SHORTCUTS.closeOmni()",
                    "awaitPromise": True,
                    "returnByValue": True,
                })

                # Open & close Feedback modal
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_FEEDBACK.open()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-fb-modal=\"1\"].is-open'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.1)
                else:
                    raise AssertionError("Feedback modal did not open")
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_FEEDBACK.close()",
                    "returnByValue": True,
                })

                # Responsive + Light/Dark checks + mobile tap targets:
                # 44x44px above 460px, and compact 36x44px at <= 460px so the 1-row topbar fits
                # Chat/Quota quick-jump buttons without horizontal overflow.
                for (w, h, mob, min_w) in [(1440, 900, False, 0), (600, 800, True, 44), (443, 511, True, 36)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mob})
                    for th in ("light", "dark"):
                        await call("Runtime.evaluate", {
                            "expression": f"window.IMP.setTheme({json.dumps(th)})",
                            "returnByValue": True,
                        })
                        await asyncio.sleep(0.1)
                        res = await call("Runtime.evaluate", {
                            "expression": """(() => {
                                const overflow = document.documentElement.scrollWidth > window.innerWidth;
                                const omniBtn = document.querySelector('header .w-omni-btn');
                                const r = omniBtn ? omniBtn.getBoundingClientRect() : null;
                                return { overflow, omniH: r ? r.height : 0, omniW: r ? r.width : 0 };
                            })()""",
                            "returnByValue": True,
                        })
                        val = res["result"]["value"]
                        assert val["overflow"] is False, f"horizontal overflow at {w}x{h} {th}: {val}"
                        if mob:
                            assert val["omniH"] >= 44 and val["omniW"] >= min_w, f"mobile tap target <{min_w}x44px at {w}x{h}: {val}"

                assert not errs, f"Runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"#;
    let base_url = format!("http://{}", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&base_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "p3c Bar/Palette/Feedback CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn p3d_projects_plugin_graph_routes_and_cdp() {
    let (u, _, _) = Ui::start_seeded("p3d_esm_cdp.db", |_, _| {}, |c| c).await;

    // 1. All /widgets/{projects,plugin_graph}/* routes return 200 and zero window.IMP / __IMP_ / !important leaks.
    for (feat, files) in [
        ("projects", &["index.js", "types.js", "styles.js", "data.js", "navigation.js"][..]),
        ("plugin_graph", &["index.js", "types.js", "styles.js", "layout.js", "inspector.js"][..]),
    ] {
        for f in files {
            let path = format!("/widgets/{feat}/{f}");
            let r = agent_test_common::http::raw_http(u.addr, "GET", &path, &[], None).await;
            assert_eq!(r.status, 200, "expected 200 for {path}");
            assert!(!r.body().contains("window.IMP"), "{path} leaked window.IMP");
            assert!(!r.body().contains("window.__IMP_"), "{path} leaked window.__IMP_");
            assert!(!r.body().contains("!important"), "{path} leaked !important");
        }
    }

    for (entry, expected_imports) in [
        ("/widgets/projects/index.js", vec!["@imp/components", "@imp/doors"]),
        ("/widgets/projects/navigation.js", vec!["@imp/doors"]),
        ("/widgets/plugin_graph/index.js", vec!["@imp/components", "./layout.js", "./inspector.js"]),
        ("/widgets/plugin_graph/inspector.js", vec!["@imp/doors"]),
    ] {
        let r = agent_test_common::http::raw_http(u.addr, "GET", entry, &[], None).await;
        assert_eq!(r.status, 200);
        for imp in expected_imports {
            assert!(r.body().contains(imp), "{entry} missing import {imp}");
        }
    }

    // 2. Chrome CDP E2E: Projects pane, create project via @imp/doors TwoWay, Settings -> Dependency Graph,
    // Light/Dark + 1440x900 & 443x511 mobile checks.
    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets
base_url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", base_url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg["result"]
                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.getElementById('settingsBtn') && document.querySelectorAll('.w-win-tab').length >= 2)",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Shell controls did not mount")

                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => (e.textContent || '').trim() === 'Projects')?.click()",
                    "returnByValue": True,
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"projects\"]') && document.querySelector('[data-widget=\"project-detail\"][data-project-id=\"project-impromptu\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    dbg = await call("Runtime.evaluate", {
                        "expression": "({ tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent), active: document.querySelector('.w-win-tab.active')?.textContent, panes: Array.from(document.querySelectorAll('.pane')).map(p => p.dataset.paneKind) })",
                        "returnByValue": True,
                    })
                    raise AssertionError(f"Projects feature slice did not mount: dbg={dbg['result'].get('value')} errs={errs}")

                # Create a new project via @imp/doors TwoWay
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        document.querySelector('[data-action="toggle-new-project"]').click();
                        const t = document.querySelector('[data-proj-title="1"]');
                        t.value = 'P3D Demo';
                        document.querySelector('[data-projects-create="1"] [data-action="create-project"]').click();
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-project-id=\"project-p3d-demo\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Created project did not appear")

                for (w, h, mob) in [(1440, 900, False), (443, 511, True)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mob})
                    for th in ("light", "dark"):
                        await call("Runtime.evaluate", {
                            "expression": f"window.IMP.setTheme({json.dumps(th)})",
                            "returnByValue": True,
                        })
                        await asyncio.sleep(0.08)
                        ov = await call("Runtime.evaluate", {
                            "expression": "document.documentElement.scrollWidth <= window.innerWidth + 1",
                            "returnByValue": True,
                        })
                        assert ov["result"].get("value") is True, f"horizontal overflow at {w}x{h} {th}"

                # Open Settings -> Dependency Graph (plugin_graph feature slice)
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-settings-mode=\"graph\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Settings did not mount graph tab")
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"graph\"]').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-plugin-graph-panel=\"1\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("Plugin graph slice did not render")

                assert not errs, f"Runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"#;
    let base_url = format!("http://{}", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&base_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "p3d Projects & Plugin Graph CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn filter_bar_boolean_ast_facets_and_autocomplete_cdp() {
    let (u, _, _) = Ui::start_seeded("filter_bar_cdp.db", |_, _| {}, |c| c).await;

    // 1. Purity check on /components/filter_bar.js & /sdk/components.js
    let fb_res = agent_test_common::http::raw_http(u.addr, "GET", "/components/filter_bar.js", &[], None).await;
    assert_eq!(fb_res.status, 200);
    let fb_js = fb_res.body();
    for forbidden in ["window.IMP", "window.__IMP_", "window.", "!important"] {
        assert!(!fb_js.contains(forbidden), "/components/filter_bar.js leaked {forbidden}");
    }
    for required in [
        "parseFilterQuery",
        "evaluateFilterAst",
        "evaluateFilterQuery",
        "matchFilterValue",
        "getFilterAutocomplete",
        "applyFilterCompletion",
    ] {
        assert!(fb_js.contains(required), "/components/filter_bar.js missing {required}");
    }
    let sdk_res = agent_test_common::http::raw_http(u.addr, "GET", "/sdk/components.js", &[], None).await;
    assert_eq!(sdk_res.status, 200);
    for required in ["parseFilterQuery", "matchFilterValue", "evaluateFilterAst"] {
        assert!(sdk_res.body().contains(required), "/sdk/components.js missing {required}");
    }

    // 2. Chrome CDP verification on / for AST, evaluator, ARIA autocomplete, group-by, Light/Dark & 443x511
    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets
base_url = sys.argv[1]
frame_url = base_url
tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", frame_url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r_ready = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.getElementById('imp-components-css') && document.body)",
                        "returnByValue": True,
                    })
                    if r_ready["result"].get("value"):
                        break
                    await asyncio.sleep(0.1)
                else:
                    raise AssertionError("Page did not hydrate #imp-components-css")

                # Unit-verify parseFilterQuery, evaluateFilterQuery, getFilterAutocomplete, applyFilterCompletion
                logic_res = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const C = await import('@imp/components');
                        const items = [
                            { id: '1', text: 'Alpha core widget http://localhost:7700', status: 'open', owner: 'alice smith', score: 90, tags: ['ui', 'fast'], model: 'gemini-2.5-pro' },
                            { id: '2', text: 'Beta legacy status:open by:team', status: 'closed', owner: 'bob', score: 40, tags: ['legacy'], model: 'claude-sonnet-4' },
                            { id: '3', text: 'Gamma "exact phrase" item', status: 'open', owner: 'carol', score: 75, tags: ['ui'], model: 'gemini-2.5-flash' },
                        ];
                        const facets = [
                            { key: 'status', label: 'Status', values: ['open', 'closed'] },
                            { key: 'owner', label: 'Owner', values: ['alice smith', 'bob', 'carol'] },
                            { key: 'score', label: 'Score' },
                            { key: 'model', label: 'Model', values: ['gemini-2.5-pro', 'gemini-2.5-flash'] },
                            { key: 'tag', aliases: ['tags'], values: ['ui', 'fast', 'legacy'] },
                        ];
                        const adapter = {
                            text: (it) => `${it.text} ${it.status} ${it.owner} ${it.model}`,
                            facets: (it) => ({ status: it.status, owner: it.owner, score: it.score, tag: it.tags, model: it.model }),
                        };
                        const ids = (q) => items.filter((it) => C.evaluateFilterQuery(q, it, adapter, facets)).map((it) => it.id);
                        const p1 = C.parseFilterQuery('(status:open OR owner:bob) -legacy by:owner sort:score', facets);
                        const pPrec = C.parseFilterQuery('owner:bob OR status:open AND owner:carol', facets);
                        const pPartial = C.parseFilterQuery('(status:open AND', facets);
                        const pUnclosedQuote = C.parseFilterQuery('"exact phrase', facets);
                        const pOnlyRparen = C.parseFilterQuery(')', facets);
                        const pMultiRparen = C.parseFilterQuery('status:open) owner:alice) tag:ui', facets);
                        const pQuotedColon = C.parseFilterQuery('"http://localhost:7700" "status:open" "by:team" "http:"', facets);
                        const pFacetQuotedVal = C.parseFilterQuery('owner:"alice smith"', facets);
                        const ac1 = C.getFilterAutocomplete('-st', 3, { facets, groupOptions: [{id:'none',label:'None'},{id:'owner',label:'Owner'}], onChange: () => {} });
                        const comp1 = C.applyFilterCompletion('-st', 3, ac1[0]);
                        const ac2 = C.getFilterAutocomplete(comp1.value, comp1.cursor, { facets, onChange: () => {} });
                        return {
                            andOrNotParens: ids('(status:open OR owner:bob) -legacy'),
                            notKeyword: ids('status:open NOT owner:carol'),
                            notOrPrecedence: ids('NOT owner:bob OR owner:carol'),
                            orAndPrecedence: ids('owner:bob OR status:open AND owner:carol'),
                            orAndKind: pPrec.ast?.kind,
                            hyphenatedModel: ids('gemini-2.5-pro'),
                            hyphenatedFacet: ids('model:gemini-2.5'),
                            partialHasAst: Boolean(pPartial.ast) && pPartial.errors.length > 0,
                            unclosedQuoteMatches: ids('"exact phrase'),
                            unclosedQuoteErrors: pUnclosedQuote.errors.length,
                            onlyRparenAstNull: pOnlyRparen.ast === null && pOnlyRparen.errors.length === 1,
                            multiRparenMatches: items.filter((it) => C.evaluateFilterAst(pMultiRparen.ast, it, adapter)).map((it) => it.id),
                            multiRparenErrors: pMultiRparen.errors.length,
                            quotedColonAllTerms: pQuotedColon.ast?.kind === 'and' && pQuotedColon.ast.children.every((c) => c.kind === 'term') && !pQuotedColon.directiveGroup,
                            quotedUrlMatches: ids('"http://localhost:7700"'),
                            quotedLiteralFacetMatches: ids('"status:open" "by:team"'),
                            facetQuotedValIsFacet: pFacetQuotedVal.ast?.kind === 'facet' && pFacetQuotedVal.ast.key === 'owner' && pFacetQuotedVal.ast.value === 'alice smith',
                            facetQuotedValMatches: ids('owner:"alice smith"'),
                            numericGte: ids('score>=75'),
                            neqFacet: ids('status!=closed tag:ui'),
                            quotedPhrase: ids('"exact phrase"'),
                            regexFacet: ids('owner=~^(ali|car)'),
                            badRegexSafe: C.matchFilterValue('alice', '=~', 'foo[') === false && C.matchFilterValue('alice', '!~', 'foo[') === false,
                            directiveGroup: p1.directiveGroup,
                            directiveSort: p1.directiveSort,
                            astKind: p1.ast?.kind,
                            comp1Val: comp1.value,
                            ac2Ids: ac2.map((x) => x.id),
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                lv = logic_res["result"]["value"]
                assert lv["andOrNotParens"] == ["1", "3"], lv
                assert lv["notKeyword"] == ["1"], lv
                assert lv["notOrPrecedence"] == ["1", "3"], lv
                assert lv["orAndPrecedence"] == ["2", "3"], lv
                assert lv["orAndKind"] == "or", lv
                assert lv["hyphenatedModel"] == ["1"], lv
                assert lv["hyphenatedFacet"] == ["1", "3"], lv
                assert lv["partialHasAst"] is True, lv
                assert lv["unclosedQuoteMatches"] == ["3"] and lv["unclosedQuoteErrors"] > 0, lv
                assert lv["onlyRparenAstNull"] is True, lv
                assert lv["multiRparenMatches"] == ["1"] and lv["multiRparenErrors"] == 2, lv
                assert lv["quotedColonAllTerms"] is True, lv
                assert lv["quotedUrlMatches"] == ["1"], lv
                assert lv["quotedLiteralFacetMatches"] == ["2"], lv
                assert lv["facetQuotedValIsFacet"] is True and lv["facetQuotedValMatches"] == ["1"], lv
                assert lv["numericGte"] == ["1", "3"], lv
                assert lv["neqFacet"] == ["1", "3"], lv
                assert lv["quotedPhrase"] == ["3"], lv
                assert lv["regexFacet"] == ["1", "3"], lv
                assert lv["badRegexSafe"] is True, lv
                assert lv["directiveGroup"] == "owner", lv
                assert lv["directiveSort"] == "score", lv
                assert lv["astKind"] == "and", lv
                assert lv["comp1Val"] == "-status:", lv
                assert "fval:status:open" in lv["ac2Ids"] and "fval:status:closed" in lv["ac2Ids"], lv

                # Mount interactive FilterBar in /widget_frame and test DOM + keyboard + mobile + themes
                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const C = await import('@imp/components');
                        window.__fbEvents = [];
                        const bar = C.createFilterBar({
                            placeholder: 'Filter items (AND, OR, NOT, key:value)…',
                            chips: [{ id: 'active', label: 'Active' }],
                            groupOptions: [
                                { id: 'none', label: 'None' },
                                { id: 'status', label: 'Status' },
                                { id: 'owner', label: 'Owner' },
                            ],
                            sortOptions: [
                                { id: 'name', label: 'Name' },
                                { id: 'score', label: 'Score' },
                            ],
                            facets: [
                                { key: 'status', label: 'Status', values: ['open', 'closed'] },
                                { key: 'owner', label: 'Owner', values: ['alice', 'bob'] },
                            ],
                            resultCount: 3,
                            onChange: (st) => window.__fbEvents.push(st),
                        });
                        bar.id = 'test-filter-bar';
                        const host = document.createElement('div');
                        host.id = 'fb-test-host';
                        host.style.padding = '12px';
                        host.appendChild(bar);
                        document.body.prepend(host);
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })

                # Focus input, type 'sta', press Tab to insert 'status:' (keepOpen shows values), press Enter to pick 'status:open '
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const inp = document.querySelector('#test-filter-bar .imp-filter-input');
                        inp.focus();
                        inp.value = 'sta';
                        inp.setSelectionRange(3, 3);
                        inp.dispatchEvent(new Event('input', { bubbles: true }));
                    })()""",
                })
                r_ac = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const inp = document.querySelector('#test-filter-bar .imp-filter-input');
                        const ac = document.querySelector('#test-filter-bar .imp-filter-ac');
                        return {
                            role: inp.getAttribute('role'),
                            expanded: inp.getAttribute('aria-expanded'),
                            hidden: ac.hidden,
                            firstId: ac.querySelector('.imp-filter-ac-item')?.dataset.filterSuggestion || '',
                        };
                    })()""",
                    "returnByValue": True,
                })
                assert r_ac["result"]["value"] == {
                    "role": "combobox",
                    "expanded": "true",
                    "hidden": False,
                    "firstId": "fkey:status",
                }, r_ac

                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Tab", "code": "Tab"})
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter"})
                r_done = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const bar = document.getElementById('test-filter-bar');
                        const inp = bar.querySelector('.imp-filter-input');
                        inp.value = inp.value + 'AND -owner:bob by:owner';
                        inp.dispatchEvent(new Event('input', { bubbles: true }));
                        const grpSel = bar.querySelector('select[data-filter-group="1"]');
                        return {
                            query: bar.state.query,
                            astKind: bar.state.ast?.kind,
                            groupId: bar.state.groupId,
                            selectVal: grpSel.value,
                            resetVisible: !bar.querySelector('[data-filter-reset="1"]').hidden,
                        };
                    })()""",
                    "returnByValue": True,
                })
                assert r_done["result"]["value"] == {
                    "query": "status:open AND -owner:bob by:owner",
                    "astKind": "and",
                    "groupId": "owner",
                    "selectVal": "owner",
                    "resetVisible": True,
                }, r_done

                # Focus & caret preservation across live config/setResultCount updates + Escape stopPropagation
                r_focus = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const host = document.getElementById('fb-test-host');
                        const bar = document.getElementById('test-filter-bar');
                        const inp = bar.querySelector('.imp-filter-input');
                        let parentEscHits = 0;
                        host.addEventListener('keydown', (e) => { if (e.key === 'Escape') parentEscHits += 1; });
                        inp.focus();
                        inp.setSelectionRange(3, 3);
                        bar.config = { ...bar.config, resultCount: 2 };
                        bar.setResultCount(1);
                        const sameInput = bar.querySelector('.imp-filter-input') === inp;
                        const activeSame = document.activeElement === inp;
                        const caret = inp.selectionStart;
                        const countText = bar.querySelector('.imp-filter-count')?.textContent;
                        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
                        const openBeforeEsc = !bar.querySelector('.imp-filter-ac').hidden;
                        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
                        const closedAfterEsc = bar.querySelector('.imp-filter-ac').hidden;
                        return { sameInput, activeSame, caret, countText, openBeforeEsc, closedAfterEsc, parentEscHits };
                    })()""",
                    "returnByValue": True,
                })
                assert r_focus["result"]["value"] == {
                    "sameInput": True,
                    "activeSame": True,
                    "caret": 3,
                    "countText": "1",
                    "openBeforeEsc": True,
                    "closedAfterEsc": True,
                    "parentEscHits": 0,
                }, r_focus

                # Reset clears query and restores default group + sort
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('#test-filter-bar [data-filter-reset=\"1\"]').click()",
                })
                r_reset = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const bar = document.getElementById('test-filter-bar');
                        const grpSel = bar.querySelector('select[data-filter-group="1"]');
                        const sortSel = bar.querySelector('.imp-filter-sort');
                        grpSel.value = 'status';
                        grpSel.dispatchEvent(new Event('change', { bubbles: true }));
                        const resetVisibleOnGroupOnly = !bar.querySelector('[data-filter-reset="1"]').hidden;
                        bar.querySelector('[data-filter-reset="1"]').click();
                        return {
                            query: bar.state.query,
                            ast: bar.state.ast,
                            groupId: bar.state.groupId,
                            sortId: bar.state.sortId,
                            resetVisibleOnGroupOnly,
                            grpValAfterReset: bar.querySelector('select[data-filter-group="1"]').value,
                        };
                    })()""",
                    "returnByValue": True,
                })
                assert r_reset["result"]["value"] == {
                    "query": "",
                    "ast": None,
                    "groupId": "none",
                    "sortId": "name",
                    "resetVisibleOnGroupOnly": True,
                    "grpValAfterReset": "none",
                }, r_reset

                # Verify initial config.query directives sync groupId & sortId without explicit overrides
                init_dir = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const C = await import('@imp/components');
                        const b2 = C.createFilterBar({
                            query: 'status:open by:owner sort:score',
                            groupOptions: [{ id: 'none', label: 'None' }, { id: 'owner', label: 'Owner' }],
                            sortOptions: [{ id: 'name', label: 'Name' }, { id: 'score', label: 'Score' }],
                            facets: [{ key: 'status', values: ['open'] }],
                            onChange: () => {},
                        });
                        return {
                            groupId: b2.state.groupId,
                            sortId: b2.state.sortId,
                            grpSel: b2.querySelector('select[data-filter-group="1"]').value,
                            sortSel: b2.querySelector('.imp-filter-sort').value,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                assert init_dir["result"]["value"] == {
                    "groupId": "owner",
                    "sortId": "score",
                    "grpSel": "owner",
                    "sortSel": "score",
                }, init_dir

                # Responsive + Light/Dark + >=44px mobile tap target checks
                for (w, h, mob) in [(1440, 900, False), (443, 511, True)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mob})
                    for th in ("light", "dark"):
                        await call("Runtime.evaluate", {
                            "expression": f"window.IMP ? window.IMP.setTheme({json.dumps(th)}) : (document.documentElement.dataset.theme = {json.dumps(th)})",
                        })
                        await asyncio.sleep(0.05)
                        m = await call("Runtime.evaluate", {
                            "expression": """(() => {
                                const overflow = document.documentElement.scrollWidth > window.innerWidth;
                                const box = document.querySelector('#test-filter-bar .imp-filter-search').getBoundingClientRect();
                                const inp = document.querySelector('#test-filter-bar .imp-filter-input');
                                const fs = parseFloat(getComputedStyle(inp).fontSize || '0');
                                return { overflow, boxH: box.height, fontSize: fs };
                            })()""",
                            "returnByValue": True,
                        })
                        mv = m["result"]["value"]
                        assert mv["overflow"] is False, f"overflow at {w}x{h} {th}: {mv}"
                        if mob:
                            assert mv["boxH"] >= 44 and mv["fontSize"] >= 16, f"mobile ergonomics fail: {mv}"

                assert not errs, f"Runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"#;
    let base_url = format!("http://{}", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&base_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "filter_bar CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn timeseries_chart_cdp_all_primitives_light_dark() {
    let (u, _db, _store) = Ui::start_seeded("ts_chart_cdp.db", |_, _| {}, |c| c).await;
    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)

with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome",
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=1440,900",
            base_url,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(
            urllib.request.urlopen(
                ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list"
            ).read()
        )
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []

                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP && window.IMP_COMPONENTS && window.IMP_COMPONENTS.createTimeseriesChart)",
                        "returnByValue": True,
                    })
                    if r.get("result", {}).get("value") is True:
                        break
                    await asyncio.sleep(0.1)

                res = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const C = await import('@imp/components');
                        const host = document.createElement('div');
                        host.id = 'test-ts-host';
                        host.style.cssText = 'position:fixed;inset:12px;overflow:auto;z-index:9999;background:var(--bg);padding:12px;';
                        document.body.appendChild(host);

                        const t0 = 1765180000000;
                        const step = 300000;
                        const ptsMine = [0.2, 1.5, 2.8, 3.4, null, 0.4].map((v, i) => ({ tsMs: t0 + i * step, value: v }));
                        const ptsFlex = [1.0, 1.2, 1.5, 1.8, 1.6, 1.1].map((v, i) => ({ tsMs: t0 + i * step, value: v }));

                        const c1 = C.createTimeseriesChart({
                            syncGroup: 'cdp-sync',
                            yUnit: 'QPS',
                            yScale: 'linear',
                            xDomain: { minTs: t0, maxTs: t0 + 5 * step },
                            series: [
                                { key: 'mine', label: 'Mine', strokeStyle: 'solid', color: 'var(--accent)', points: ptsMine },
                                { key: 'flex', label: '25% x total', strokeStyle: 'dotted', color: 'var(--muted)', points: ptsFlex },
                                { key: 'total', label: 'Total', strokeStyle: 'dashed', color: 'var(--ok)', points: ptsFlex.map((pt) => ({ tsMs: pt.tsMs, value: pt.value * 4 })) },
                            ],
                            bands: [
                                { key: 'ov-past', startTsMs: t0 - 3 * step, endTsMs: t0 - 2 * step, tone: 'bad' },
                                { key: 'ov1', startTsMs: t0 + 2 * step, endTsMs: t0 + 2 * step + 1000, tone: 'bad', minWidthPx: 3 },
                            ],
                            thresholds: [
                                { key: 'floor', value: 1.0, label: 'Min floor 1.0 QPS' },
                                { key: 'near', value: 1.05, label: 'Near floor' },
                            ],
                            markers: [
                                { key: 'reset', tsMs: t0 + 3 * step, label: 'Reset PT' },
                                { key: 'reset-future', tsMs: t0 + 10 * step, label: 'Future Reset PT' },
                            ],
                            breachFills: [
                                { key: 'b2', seriesKey: 'mine', ceilingSeriesKey: 'flex', ceilingValue: 1.0, activeIndices: [0, 1, 2], tone: 'warn' },
                                { key: 'b3', seriesKey: 'mine', ceilingSeriesKey: 'flex', ceilingValue: 1.0, activeIndices: [3], tone: 'bad', strokeColor: 'var(--bad)', showBreachDots: true },
                            ],
                        });
                        const c2 = C.createTimeseriesChart({
                            syncGroup: 'cdp-sync',
                            yUnit: 'tok/s',
                            xDomain: { minTs: t0, maxTs: t0 + 5 * step },
                            series: [{ key: 'mine', label: 'Mine', points: ptsMine.slice(-1) }],
                        });
                        let sparseFocus = null;
                        const c3 = C.createTimeseriesChart({
                            yUnit: 'QPS',
                            xDomain: { minTs: t0, maxTs: t0 + 24 * step },
                            series: [{
                                key: 'sparse',
                                label: 'Sparse',
                                points: [
                                    { tsMs: t0 + 20 * step, value: 2.5 },
                                    { tsMs: t0 + 23 * step, value: 3.5 },
                                ],
                            }],
                            onPointFocus: (ctx) => { sparseFocus = ctx; },
                        });
                        host.append(c1, c2, c3);
                        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

                        const lines = Array.from(c1.querySelectorAll('path[data-role="line"]'));
                        const bandRects = Array.from(c1.querySelectorAll('[data-role="band-rect"]'));
                        const bandW = parseFloat(bandRects[0]?.getAttribute('width') || '0');
                        const markerCount = c1.querySelectorAll('[data-layer="markers"] line').length;
                        const tLbls = Array.from(c1.querySelectorAll('[data-layer="thresholds"] text')).map((el) => el.getAttribute('y'));
                        const polys = Array.from(c1.querySelectorAll('path[data-role="breach-poly"]')).map((el) => el.getAttribute('d') || '');
                        const bDots = c1.querySelectorAll('g[data-role="breach-dots"] circle').length;
                        const mineSegments = (lines[0]?.getAttribute('d')?.match(/M /g) || []).length;
                        const layerOrder = Array.from(c1.querySelectorAll('svg > g[data-layer]')).map((el) => el.getAttribute('data-layer'));
                        const yunit = c1.querySelector('[data-role="yunit"]');

                        // Keyboard navigation broadcasts syncGroup crosshair & PT tooltip
                        c1.focus();
                        c1.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
                        const peerTipVisible = !c2.querySelector('.imp-ts-tooltip')?.hidden;
                        const tipText = c1.querySelector('.imp-ts-tooltip')?.textContent || '';
                        c1.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                        const peerTipClosed = Boolean(c2.querySelector('.imp-ts-tooltip')?.hidden);

                        // F2: Keyboard ArrowRight on sparse points+xDomain snaps to first real sample timestamp
                        c3.focus();
                        c3.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));

                        // F4: Switch single Y-axis to log scale with non-power-of-10 bounds + out-of-range thresholds
                        c1.config = {
                            ...c1.config,
                            yScale: 'log',
                            yMin: 0.5,
                            yMax: 50,
                            thresholds: [
                                { key: 'zero', value: 0, label: 'Zero' },
                                { key: 'floor', value: 1.0, label: 'Min floor' },
                                { key: 'high', value: 100, label: 'Above max' },
                            ],
                        };
                        await new Promise((r) => requestAnimationFrame(r));
                        const logTicks = Array.from(c1.querySelectorAll('[data-ytick="1"]')).map((el) => el.textContent);
                        const logThreshCount = c1.querySelectorAll('[data-layer="thresholds"] line').length;

                        return {
                            registered: Boolean(customElements.get('imp-timeseries-chart')),
                            dashes: lines.map((el) => el.getAttribute('stroke-dasharray')),
                            bandCount: bandRects.length,
                            bandW,
                            markerCount,
                            thresholdDeoverlapped: tLbls.length === 2 && tLbls[0] !== tLbls[1],
                            polyCount: polys.filter((d) => d.startsWith('M ')).length,
                            bDots,
                            mineSegments,
                            breachFgAboveSeries: layerOrder.indexOf('breach-fg') > layerOrder.indexOf('series'),
                            yunitAnchor: yunit?.getAttribute('text-anchor'),
                            yunitX: yunit?.getAttribute('x'),
                            sparseFocusTs: sparseFocus?.tsMs ?? null,
                            sparseFocusVal: sparseFocus?.entries?.[0]?.value ?? null,
                            expectedSparseTs: t0 + 20 * step,
                            peerTipVisible,
                            hasPtInTip: tipText.includes('PT'),
                            peerTipClosed,
                            logTicks,
                            logThreshCount,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                val = res["result"]["value"]
                assert val["registered"] is True, val
                assert val["dashes"] == [None, "2 3.5", "6 4"], val
                assert val["bandCount"] == 1 and val["markerCount"] == 1, f"F1 out-of-domain bands/markers must be filtered: {val}"
                assert val["bandW"] >= 3.0, val
                assert val["thresholdDeoverlapped"] is True, val
                assert val["polyCount"] == 2 and val["bDots"] == 1, val
                assert val["mineSegments"] == 1, f"null gap must keep only first 4-pt segment as <path>, last singleton as dot: {val}"
                assert val["breachFgAboveSeries"] is True, f"F3 breach-fg must sit above series: {val}"
                assert val["yunitAnchor"] == "start" and val["yunitX"] == "48", f"F5 yunit must anchor left: {val}"
                assert val["sparseFocusTs"] == val["expectedSparseTs"] and val["sparseFocusVal"] == 2.5, f"F2 sparse keyboard snap failed: {val}"
                assert val["peerTipVisible"] and val["hasPtInTip"] and val["peerTipClosed"], val
                assert val["logTicks"] == ["1", "10"] and val["logThreshCount"] == 1, f"F4 log tick/threshold bounds failed: {val}"

                # Light/Dark OKLCH tokens + responsive overflow checks at 1440x900 & 443x511
                for (w, h, mob) in [(1440, 900, False), (443, 511, True)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mob})
                    for th in ("light", "dark"):
                        await call("Runtime.evaluate", {
                            "expression": f"window.IMP ? window.IMP.setTheme({json.dumps(th)}) : (document.documentElement.dataset.theme = {json.dumps(th)})",
                        })
                        await asyncio.sleep(0.08)
                        chk = await call("Runtime.evaluate", {
                            "expression": """(() => {
                                const cs = getComputedStyle(document.documentElement);
                                const tokens = ['--chart-threshold', '--chart-overload-band', '--chart-breach-warn', '--chart-breach-bad']
                                    .map((k) => [k, cs.getPropertyValue(k).trim()]);
                                const overflow = document.documentElement.scrollWidth > window.innerWidth;
                                return { tokens, overflow };
                            })()""",
                            "returnByValue": True,
                        })
                        cv = chk["result"]["value"]
                        assert cv["overflow"] is False, f"overflow at {w}x{h} {th}: {cv}"
                        for k, v in cv["tokens"]:
                            assert v and ("oklch" in v or "rgb" in v or "color" in v), f"missing/invalid token {k}={v!r} in {th}"

                assert not errs, f"Runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"#;
    let base_url = format!("http://{}", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&base_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "timeseries_chart CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
