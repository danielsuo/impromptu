//! Comprehensive Full-UI Headless Chrome CDP Sweep across every UI surface:
//! Projects, Impromptu / Project Work / Board / Thread, Slack, Agents,
//! Models / Usage & Quota, Settings + Plugin Graph, Command Palette, Feedback,
//! and Construction Mode across Dark & Light themes and desktop + mobile viewports.

#[allow(dead_code)]
mod common;

use common::{open_store, require_cdp_enabled, require_chrome_or_skip, run_cdp_python_script, upsert_agent, with_tape_plugin};
use impromptu_models::{
    ensure_model_tables, model_from_json, upsert_models_for_provider, upsert_quota_bucket,
    QuotaBucket,
};
use impromptu_store::{Handle, NodePutReq, Store};
use impromptu_tape::TraceDb;
use impromptu_telemetry::{append_usage_batch, UsageRecord};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;

fn seed_full_ui_store(store: &Store, db_path: &std::path::Path) {
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();

    upsert_agent(
        store,
        "lead",
        "lead",
        Some("proj-1"),
        Some(json!({"model": "fast/m1"})),
        Some(json!({"model": "fast/m1"})),
    );
    upsert_agent(
        store,
        "worker1",
        "worker",
        Some("task-1"),
        Some(json!({"model": "fast/m2"})),
        Some(json!({"model": "fast/m2"})),
    );

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("proj-1".into()),
                tags: vec!["project".into()],
                body: json!({"title": "Impromptu Full Sweep Project", "status": "active"}),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-1".into()),
                tags: vec!["task".into()],
                body: json!({"title": "Verify headless Chrome CDP sweep", "status": "in_progress"}),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-2".into()),
                tags: vec!["task".into()],
                body: json!({"title": "Audit UI surfaces", "status": "open"}),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("post-root".into()),
                tags: vec!["post".into()],
                body: json!({"channel": "general", "author": "human", "text": "Full UI sweep channel post"}),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("post-reply".into()),
                tags: vec!["post".into()],
                body: json!({"channel": "general", "parent_id": "post-root", "author": "worker1", "text": "Reply inside thread"}),
                ..Default::default()
            },
        )
        .unwrap();
    store.edge_put(&caller, "proj-1", &Handle::Node("task-1".into())).unwrap();
    store.edge_put(&caller, "task-1", &Handle::Agent("worker1".into())).unwrap();
    store.edge_put(&caller, "post-reply", &Handle::Node("post-root".into())).unwrap();

    ensure_model_tables(store).unwrap();
    let models = vec![
        model_from_json(&json!({
            "id": "fast/m1",
            "provider": "primary",
            "surface": "primary:east",
            "status": "available",
            "available": true
        }))
        .unwrap(),
        model_from_json(&json!({
            "id": "fast/m2",
            "provider": "primary",
            "surface": "primary:east",
            "status": "available",
            "available": true
        }))
        .unwrap(),
    ];
    upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();
    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_id: "pool-main".into(),
            bucket_key: "primary:east:pool-main".into(),
            provider: "primary".into(),
            surface: "primary:east".into(),
            display_name: "Primary Pool".into(),
            window: Some("24h".into()),
            remaining_fraction: Some(0.85),
            capacity: Some(1000.0),
            capacity_unit: Some("req".into()),
            updated_ms: now_ms,
            ..Default::default()
        },
    )
    .unwrap();
    append_usage_batch(
        store,
        &caller,
        &[UsageRecord {
            id: "sweep-u1".into(),
            ts_ms: now_ms - 60_000,
            agent_id: "worker1".into(),
            provider: "primary".into(),
            endpoint: "primary:east".into(),
            model: "fast/m1".into(),
            requests: 4,
            tokens_in: 1200,
            tokens_out: 450,
            ..Default::default()
        }],
    )
    .unwrap();

    let tdb = TraceDb::open(impromptu_tape::traces_db_path_for_store(db_path)).unwrap();
    tdb.append("worker1", 1, 0, "turn.start", json!({"text": "running sweep"})).unwrap();
}

#[tokio::test]
async fn full_ui_surfaces_dark_light_desktop_and_mobile_cdp_sweep() {
    if !require_chrome_or_skip("full_ui_surfaces_dark_light_desktop_and_mobile_cdp_sweep") {
        return;
    }

    let (dir, db, store) = open_store("full_ui_cdp_sweep.db");
    seed_full_ui_store(&store, &db);
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[ui]\nstale_after_secs = 42\ndeveloper_mode = true\n").unwrap();

    let mut cfg = with_tape_plugin(ServerConfig::new(&db).with_config_path(&cfg_path));
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let base_url = format!("http://{}/", srv.addr());

    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None
with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as prof:
    proc = subprocess.Popen(
        [
            chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={prof}",
            "--window-size=1440,900", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    try:
        ws_url = None
        for _ in range(120):
            line = proc.stderr.readline()
            if "DevTools listening on " in line:
                ws_url = line.split("DevTools listening on ", 1)[1].strip()
                break
            if proc.poll() is not None:
                break
        assert ws_url, "Chrome DevTools WS URL never appeared"
        port = ws_url.split(":", 2)[2].split("/", 1)[0]
        pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in pages if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
                rid = 0
                errs, console_errs, log_errs, http_errs = [], [], [], []

                async def call(method, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        m = msg.get("method")
                        if m == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        elif m == "Runtime.consoleAPICalled":
                            p = msg.get("params") or {}
                            if p.get("type") == "error":
                                console_errs.append(p)
                        elif m == "Log.entryAdded":
                            entry = (msg.get("params") or {}).get("entry") or {}
                            if entry.get("level") == "error":
                                log_errs.append(entry)
                        elif m == "Network.responseReceived":
                            resp = (msg.get("params") or {}).get("response") or {}
                            if int(resp.get("status") or 0) >= 400:
                                http_errs.append({"url": resp.get("url"), "status": resp.get("status")})
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {
                        "expression": expr,
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    assert "exceptionDetails" not in r, f"JS exception: {r}"
                    return (r.get("result") or {}).get("value")

                async def wait_for(expr, desc, steps=60):
                    for _ in range(steps):
                        val = await ev(expr)
                        if val:
                            return val
                        await asyncio.sleep(0.1)
                    raise AssertionError(f"Timed out waiting for: {desc}")

                async def activate_tab(label):
                    ok = await ev(f"""(() => {{
                        const want = {json.dumps(label.lower())};
                        const tabs = Array.from(document.querySelectorAll('header [data-widget-kind="window-bar"] .w-win-tab'));
                        const t = tabs.find(el => (el.textContent || '').trim().toLowerCase() === want)
                            || tabs.find(el => (el.textContent || '').trim().toLowerCase().includes(want));
                        if (!t) return false;
                        t.click();
                        return true;
                    }})()""")
                    assert ok, f"Window tab not found: {label}"

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Log.enable")
                await call("Network.enable")

                await wait_for(
                    "Boolean(window.IMP?.state?.() && window.IMP_BAR && window.IMP_COMPONENTS?.construction && document.querySelector('#stage .pane'))",
                    "UI shell boot",
                )

                # 1. Projects
                await activate_tab("Projects")
                proj_ok = await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"projects\"] .pane-body') && document.querySelector('#stage .pane[data-pane-kind=\"project-detail\"] .pane-body'))",
                    "Projects panes",
                )
                assert proj_ok

                # 2. Impromptu (nodes, node-detail, conversation, health, roadmap) & Project Work
                await activate_tab("Impromptu")
                imp_ok = await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"nodes\"] .pane-body') && document.querySelector('#stage .pane[data-pane-kind=\"health\"]') && document.querySelector('#stage .pane[data-pane-kind=\"roadmap\"]'))",
                    "Impromptu panes",
                )
                assert imp_ok

                await activate_tab("Project Work")
                pw_ok = await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"nodes\"] .pane-body') && document.querySelector('#stage .pane[data-pane-kind=\"node-detail\"] .pane-body') && document.querySelector('#stage .pane[data-pane-kind=\"conversation\"] .pane-body'))",
                    "Project Work panes",
                )
                assert pw_ok

                # 3. Declarative Board (tasks_board.view.json via /core/view_spec.js)
                board_ok = await ev("""(async () => {
                    const mod = await import('/core/view_spec.js');
                    const spec = await fetch('/presets/tasks_board.view.json').then(r => r.json());
                    const host = document.createElement('div');
                    host.id = 'sweep-board-host';
                    document.body.appendChild(host);
                    const handle = mod.mountViewSpec(host, { spec });
                    await handle.refresh();
                    await new Promise(r => setTimeout(r, 80));
                    const hasContent = Boolean(host.querySelector('.imp-viewspec-board-card') || host.innerText.trim().length > 0);
                    handle?.destroy?.();
                    host.remove();
                    return hasContent;
                })()""")
                assert board_ok, "Board ViewSpec preset did not render"

                # 4. Slack (channels, channel-feed, thread)
                await activate_tab("Channels")
                slack_ok = await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"channels\"]') && document.querySelector('#stage .pane[data-pane-kind=\"channel-feed\"]') && document.querySelector('#stage .pane[data-pane-kind=\"thread\"]'))",
                    "Slack panes",
                )
                assert slack_ok

                # 5. Agents (agent-manager + agent-detail + trajectory)
                await activate_tab("Agents")
                agents_ok = await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"agent-manager\"]') && (document.body.innerText || '').includes('worker1'))",
                    "Agents panes",
                )
                assert agents_ok

                # 6. Models & Usage
                await activate_tab("Models")
                models_ok = await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"models\"]') && (document.querySelector('.mobs-root') || document.querySelector('[data-widget=\"models\"]')))",
                    "Models pane",
                )
                assert models_ok

                await activate_tab("Usage")
                usage_ok = await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"usage-quota\"]') && document.querySelector('[data-widget=\"usage-quota\"]'))",
                    "Usage & Quota pane",
                )
                assert usage_ok

                # 7. Settings & Plugin Graph
                await ev("document.getElementById('settingsBtn').click()")
                await wait_for("Boolean(document.querySelector('[data-widget=\"settings\"]'))", "Settings pane")
                await ev("document.querySelector('[data-settings-mode=\"plugins\"]')?.click()")
                await wait_for("Boolean(document.querySelector('[data-plugins-card]'))", "Plugins tab")
                await ev("document.querySelector('[data-settings-mode=\"graph\"]')?.click()")
                pg_ok = await wait_for("Boolean(document.querySelector('[data-plugin-graph]'))", "Plugin Graph")
                assert pg_ok
                # Close Settings cleanly
                await ev("document.getElementById('settingsBtn').click()")
                await wait_for("!document.querySelector('#stage [data-pane-kind=\"settings\"]')", "Close Settings")

                # 8. Command Palette
                await ev("document.querySelector('[data-widget=\"omni-btn\"] button, [data-widget=\"omni-btn\"]')?.click()")
                omni_ok = await wait_for("Boolean(document.querySelector('.w-omni-backdrop, .w-omni'))", "Command Palette open")
                assert omni_ok
                await ev("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))")
                await asyncio.sleep(0.15)

                # 9. Feedback Modal
                await ev("window.IMP_FEEDBACK?.open?.()")
                fb_ok = await wait_for("Boolean(document.querySelector('.w-fb-veil.is-open'))", "Feedback modal open")
                assert fb_ok
                await ev("document.querySelector('.w-fb-veil .w-fb-close, .w-fb-veil button[data-action=\"cancel\"]')?.click() || window.IMP_FEEDBACK?.close?.()")
                await asyncio.sleep(0.15)

                # 10. Construction Mode toggle & pane build attributes
                cm_ok = await ev("""(() => {
                    const cm = window.IMP_COMPONENTS.construction;
                    const paneHasKey = Boolean(document.querySelector('#stage .pane[data-build-key]'));
                    const before = cm.isEnabled();
                    cm.setEnabled(false);
                    const offOk = cm.isEnabled() === false && document.documentElement.dataset.constructionMode === '0';
                    cm.setEnabled(true);
                    const onOk = cm.isEnabled() === true && document.documentElement.dataset.constructionMode !== '0';
                    cm.setEnabled(before);
                    return paneHasKey && offOk && onOk;
                })()""")
                assert cm_ok, "Construction Mode check failed"

                # 11. Light & Dark Theme parity + Mobile (443x511) zero horizontal overflow across key windows
                for theme in ("light", "dark"):
                    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": theme}]})
                    await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                    await asyncio.sleep(0.15)
                    for win_name in ("Projects", "Impromptu", "Channels", "Agents", "Models"):
                        await activate_tab(win_name)
                        await asyncio.sleep(0.12)
                        ov = await ev("({ w: document.documentElement.scrollWidth, iw: window.innerWidth })")
                        assert ov["w"] <= ov["iw"] + 1, f"Mobile overflow on {win_name} ({theme}): {ov}"

                fb_errs = await ev("(() => window.IMP_FEEDBACK?.context?.()?.errors || [])()")
                assert not errs, f"Runtime exceptions: {errs}"
                assert not console_errs, f"Console errors: {console_errs}"
                assert not log_errs, f"Log errors: {log_errs}"
                assert not http_errs, f"HTTP >= 400 errors: {http_errs}"
                assert not fb_errs, f"Feedback error ring non-empty: {fb_errs}"

        asyncio.run(run())
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
"##;

    let out = run_cdp_python_script(py, &[&base_url]).await;
    if require_cdp_enabled() {
        assert!(out.is_some(), "IMP_REQUIRE_CDP=1: full UI CDP sweep did not run");
    }
    if let Some(out) = out {
        assert!(
            out.status.success(),
            "full_ui_cdp_sweep_test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    srv.shutdown().await;
}
