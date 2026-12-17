//! Unit + Chrome CDP tests for default-on Construction Mode (`ui/components/construction.ts`),
//! keyed `data-build-key` reconciliation, 4-stage `shell -> skeleton -> controls -> live`
//! choreography in `view_spec.ts` & `stage.ts`, Settings/Command Palette toggles,
//! `[ui].construction_mode` config, and `prefersReducedMotion()` support.

use impromptu_host::{ContextToolExt, ContextTurnExt};
#[allow(dead_code)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_store::{Caller, NodePutReq};

fn seed_construction(store: &impromptu_store::Store, _db: &std::path::Path) {
    upsert_agent(
        store,
        "lead",
        "lead",
        Some("coordinating"),
        Some(json!({ "model": "alpha-pro" })),
        None,
    );
    let _ = store.node_put(
        &Caller::new("lead"),
        NodePutReq {
            id: Some("task-101".into()),
            tags: vec!["task".into()],
            body: json!({ "title": "Wire Construction Reconciler", "status": "in_progress" }),
            expected_version: None,
        },
    );
    let _ = store.node_put(
        &Caller::new("lead"),
        NodePutReq {
            id: Some("task-102".into()),
            tags: vec!["task".into()],
            body: json!({ "title": "Add Reduced Motion Gate", "status": "todo" }),
            expected_version: None,
        },
    );
}

#[tokio::test]
async fn construction_mode_defaults_sdk_exports_and_config_override() {
    let (u, _db, _store) = Ui::start_seeded("cm_defaults.db", seed_construction, |c| c).await;

    // 1. Default `/api/state` exposes `construction_mode: true`.
    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["construction_mode"], json!(true), "state={st}");

    // 2. `/api/config` exposes `ui.construction_mode` with default `true`.
    let cfg_res = u.req("GET", "/api/config", None, 200).await;
    assert_eq!(cfg_res["config"]["ui"]["construction_mode"], json!(true));
    let ui_sec = cfg_res["schema"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["section"] == "ui")
        .expect("ui schema section");
    let cm_field = ui_sec["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "construction_mode")
        .expect("ui.construction_mode schema field");
    assert_eq!(cm_field["default"], json!(true));

    // 3. `/components.js` and `/sdk/motion.js` export Construction Mode APIs cleanly.
    let comp_res = raw_http(u.addr, "GET", "/components.js", &[], None).await;
    assert_eq!(comp_res.status, 200);
    let comp_js = comp_res.body();
    for sym in [
        "IMP_CONSTRUCTION",
        "reconcileConstructionTree",
        "animateConstructionStage",
        "animateConstructionFlip",
        "isConstructionModeEnabled",
        "setConstructionModeEnabled",
    ] {
        assert!(comp_js.contains(sym), "/components.js missing {sym}");
    }

    let motion_res = raw_http(u.addr, "GET", "/sdk/motion.js", &[], None).await;
    assert_eq!(motion_res.status, 200);
    let motion_js = motion_res.body();
    for sym in [
        "reconcileConstructionTree",
        "animateConstructionStage",
        "animateConstructionFlip",
        "isConstructionModeEnabled",
        "setConstructionModeEnabled",
    ] {
        assert!(motion_js.contains(sym), "/sdk/motion.js missing {sym}");
    }
    assert!(
        !motion_js.contains("window.__IMP_"),
        "/sdk/motion.js must stay pure Layer 2"
    );

    u.end().await;

    // 4. `[ui].construction_mode = false` hot-applies via `POST /api/config` -> `GET /api/state`
    //    without server restart or manual `c.construction_mode` override.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[ui]\nconstruction_mode = true\n").unwrap();
    let (u_cfg, _db2, _store2) = Ui::start_seeded("cm_hot.db", seed_construction, |c| {
        c.with_config_path(&cfg_path)
    })
    .await;
    let st_before = u_cfg.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_before["construction_mode"], json!(true), "state={st_before}");

    let post_off = u_cfg
        .req(
            "POST",
            "/api/config",
            Some(r#"{"config":{"ui":{"construction_mode":false}}}"#),
            200,
        )
        .await;
    assert_eq!(post_off["ok"], json!(true), "post_off={post_off}");

    let st_off = u_cfg.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_off["construction_mode"], json!(false), "state={st_off}");
    let cfg_off = u_cfg.req("GET", "/api/config", None, 200).await;
    assert_eq!(cfg_off["config"]["ui"]["construction_mode"], json!(false));

    let post_on = u_cfg
        .req(
            "POST",
            "/api/config",
            Some(r#"{"config":{"ui":{"construction_mode":true}}}"#),
            200,
        )
        .await;
    assert_eq!(post_on["ok"], json!(true), "post_on={post_on}");
    let st_on = u_cfg.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_on["construction_mode"], json!(true), "state={st_on}");
    u_cfg.end().await;
}

#[tokio::test]
async fn construction_mode_cdp_reconciler_stages_toggles_and_reduced_motion() {
    let (u, _db, _store) = Ui::start_seeded("cm_cdp.db", seed_construction, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    let base_url = format!("http://{}", u.addr);
    let shot_dir = std::env::var("IMP_CAPTURE_SHOTS_DIR").unwrap_or_default();

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
shot_dir = sys.argv[2] if len(sys.argv) > 2 else ""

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
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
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
                await call("DOM.enable")

                async def eval_js(expr):
                    r = await call("Runtime.evaluate", {
                        "expression": expr,
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    assert "exceptionDetails" not in r, f"JS error: {r}"
                    return r.get("result", {}).get("value")

                # Wait for shell + construction API to boot.
                for _ in range(60):
                    ok = await eval_js("Boolean(window.IMP_COMPONENTS?.construction && document.querySelector('#stage .pane[data-build-key]'))")
                    if ok:
                        break
                    await asyncio.sleep(0.1)

                # 1. Default ON check + keyed reconciler identity preservation.
                res = await eval_js("""(async () => {
                  const cm = window.IMP_COMPONENTS.construction;
                  const defaultEnabled = cm.isEnabled();
                  const defaultAttr = document.documentElement.dataset.constructionMode ?? null;

                  const host = document.createElement('div');
                  host.id = 'cm-test-host';
                  document.body.appendChild(host);

                  const r1 = cm.reconcile(host, [
                    { key: 'a', stage: 'shell', create: () => { const d = document.createElement('div'); d.textContent = 'A'; return d; } },
                    { key: 'b', stage: 'controls', door: 'two-way', create: () => { const d = document.createElement('div'); d.textContent = 'B'; return d; } },
                  ]);
                  const nodeA1 = r1.elements[0];
                  const nodeB1 = r1.elements[1];
                  const firstAnimCount = nodeA1.getAnimations ? nodeA1.getAnimations().length : 0;
                  await new Promise(r => setTimeout(r, 300));
                  const stageSettledA = nodeA1.dataset.buildStage === 'live';

                  const r2 = cm.reconcile(host, [
                    { key: 'a', stage: 'shell', create: () => { const d = document.createElement('div'); d.textContent = 'A2'; return d; } },
                    { key: 'c', stage: 'controls', door: 'one-way', create: () => { const d = document.createElement('div'); d.textContent = 'C'; return d; } },
                  ]);
                  const retainedSameIdentity = r2.retained.length === 1 && r2.retained[0] === nodeA1;
                  const retainedNotReanimated = !nodeA1.getAnimations || nodeA1.getAnimations().length === 0;
                  const removedStaleB = r2.removed.length === 1 && r2.removed[0] === nodeB1 && !nodeB1.isConnected;
                  const insertedC = r2.inserted.length === 1 && r2.inserted[0].dataset.buildKey === 'c';

                  // Check ViewSpec 4-stage lifecycle (`shell` -> `skeleton` -> `controls` -> `live`)
                  // in an isolated scratch container, then clean up before real split-pane mount.
                  const vsMod = await import('/core/view_spec.js');
                  const tasksSpec = await fetch('/presets/tasks_board.view.json').then(r => r.json());
                  const vsHost = document.createElement('div');
                  vsHost.style.cssText = 'position:fixed;left:0;top:0;width:820px;visibility:hidden;';
                  document.body.appendChild(vsHost);

                  const vsHandle = vsMod.mountViewSpec(vsHost, { spec: tasksSpec });
                  const initialSkeletonCount = vsHost.querySelectorAll('imp-skeleton').length;
                  const initialBuildKeyCount = vsHost.querySelectorAll('[data-build-key]').length;
                  await vsHandle.refresh();
                  await new Promise(r => setTimeout(r, 340));
                  const postHydrateSkeletonCount = vsHost.querySelectorAll('imp-skeleton').length;
                  const boardCardKey = vsHost.querySelector('.imp-viewspec-board-card')?.dataset.buildKey || '';
                  const gateBtnHost = vsHost.querySelector('[data-atom-id="archive_gate"]');
                  const gateDoor = gateBtnHost?.dataset.buildDoor || '';
                  const allLive = Array.from(vsHost.querySelectorAll('[data-build-stage]')).every(el => el.dataset.buildStage === 'live');
                  const laneBadgeTexts = Array.from(vsHost.querySelectorAll('.imp-board-lane-hdr imp-badge')).map(b => (b.textContent || '').trim());
                  const noObjectObject = !Array.from(document.querySelectorAll('.imp-badge')).some(b => (b.textContent || '').includes('[object Object]'));

                  // Trigger selection update -> control button host must NOT re-enter skeleton or lose identity.
                  const prevBtn = gateBtnHost?.querySelector('button');
                  vsHost.querySelector('.imp-viewspec-board-card')?.click();
                  await new Promise(r => setTimeout(r, 40));
                  const ctrlStillLive = gateBtnHost?.dataset.buildStage === 'live';
                  vsHandle.destroy?.();
                  vsHost.remove();

                  // Mount Active Tasks Board inside a REAL workspace split pane (zero fixed overlay).
                  const existingPane = document.querySelector('#stage .pane[data-pane-id]');
                  const existingPaneKey = existingPane?.dataset.buildKey || '';
                  const prePaneCount = document.querySelectorAll('#stage .pane[data-pane-id]').length;
                  await window.TMUX_RUN_CMD({
                    cmd: 'split-window',
                    target: null,
                    dir: 'horizontal',
                    ratio: 0.58,
                    pane_kind: 'view',
                    pane_title: 'Active Tasks Board',
                    pane_spec: { preset: 'tasks_board.view.json' },
                  });
                  await new Promise(r => setTimeout(r, 420));
                  const postPaneCount = document.querySelectorAll('#stage .pane[data-pane-id]').length;
                  const existingPanePreserved = Boolean(existingPane && existingPane.isConnected);
                  const allPanesKeyed = Array.from(document.querySelectorAll('#stage .pane[data-pane-id]')).every(el => (el.dataset.buildKey || '').startsWith('pane:'));
                  const splitPaneBoardBadges = Array.from(document.querySelectorAll('#stage .imp-board-lane-hdr imp-badge')).map(b => (b.textContent || '').trim());
                  const splitPaneNoObjectObject = !Array.from(document.querySelectorAll('#stage .imp-badge')).some(b => (b.textContent || '').includes('[object Object]'));

                  // Toggle off via API & verify reduced motion collapse.
                  cm.setEnabled(false);
                  const afterOff = cm.isEnabled();
                  const offAttr = document.documentElement.dataset.constructionMode;
                  const animWhenOff = cm.shouldAnimate();
                  cm.setEnabled(true);
                  document.documentElement.dataset.motionReduced = '1';
                  const animWhenReduced = cm.shouldAnimate();
                  delete document.documentElement.dataset.motionReduced;
                  const animRestored = cm.shouldAnimate();

                  return {
                    defaultEnabled,
                    defaultAttr,
                    firstAnimCount,
                    retainedSameIdentity,
                    retainedNotReanimated,
                    removedStaleB,
                    insertedC,
                    stageSettledA,
                    initialSkeletonCount,
                    initialBuildKeyCount,
                    postHydrateSkeletonCount,
                    boardCardKey,
                    gateDoor,
                    allLive,
                    laneBadgeTexts,
                    noObjectObject,
                    ctrlStillLive,
                    prevBtnPresent: Boolean(prevBtn),
                    existingPaneKey,
                    prePaneCount,
                    postPaneCount,
                    existingPanePreserved,
                    allPanesKeyed,
                    splitPaneBoardBadges,
                    splitPaneNoObjectObject,
                    afterOff,
                    offAttr,
                    animWhenOff,
                    animWhenReduced,
                    animRestored,
                  };
                })()""")

                assert res["defaultEnabled"] is True, res
                assert res["defaultAttr"] == "1", res
                assert res["retainedSameIdentity"] is True, res
                assert res["retainedNotReanimated"] is True, res
                assert res["removedStaleB"] is True, res
                assert res["insertedC"] is True, res
                assert res["stageSettledA"] is True, res
                assert res["initialSkeletonCount"] >= 2, res
                assert res["initialBuildKeyCount"] >= 5, res
                assert res["postHydrateSkeletonCount"] == 0, res
                assert res["boardCardKey"].startswith("card:"), res
                assert res["gateDoor"] == "one-way", res
                assert res["allLive"] is True, res
                assert res["noObjectObject"] is True, res
                assert all(t.isdigit() for t in res["laneBadgeTexts"]) and len(res["laneBadgeTexts"]) == 4, res
                assert res["ctrlStillLive"] is True, res
                assert res["existingPaneKey"].startswith("pane:"), res
                assert res["postPaneCount"] == res["prePaneCount"] + 1, res
                assert res["existingPanePreserved"] is True, res
                assert res["allPanesKeyed"] is True, res
                assert res["splitPaneNoObjectObject"] is True, res
                assert all(t.isdigit() for t in res["splitPaneBoardBadges"]) and len(res["splitPaneBoardBadges"]) == 4, res
                assert res["afterOff"] is False and res["offAttr"] == "0", res
                assert res["animWhenOff"] is False, res
                assert res["animWhenReduced"] is False, res
                assert res["animRestored"] is True, res

                # 2. Capture Light & Dark screenshots if requested.
                if shot_dir:
                    os.makedirs(shot_dir, exist_ok=True)
                    await eval_js("document.documentElement.setAttribute('data-theme', 'light')")
                    await asyncio.sleep(0.15)
                    light_shot = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, "construction-light.png"), "wb") as f:
                        f.write(base64.b64decode(light_shot["data"]))

                    await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
                    await asyncio.sleep(0.15)
                    dark_shot = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, "construction-dark.png"), "wb") as f:
                        f.write(base64.b64decode(dark_shot["data"]))

                # 3. Verify Command Palette `/construction` & Settings `[ui].construction_mode` toggle.
                await eval_js("window.IMP_SHORTCUTS.openOmni('/construction')")
                for _ in range(30):
                    found_cmd = await eval_js("Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-item'))")
                    if found_cmd:
                        break
                    await asyncio.sleep(0.1)
                else:
                    raise AssertionError("Omni palette did not populate /construction command")

                after_palette_off = await eval_js("""(async () => {
                  const items = Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-item'));
                  const match = items.find(el => (el.textContent || '').includes('/construction'));
                  if (!match) return null;
                  match.click();
                  await new Promise(r => setTimeout(r, 80));
                  return window.IMP_COMPONENTS.construction.isEnabled();
                })()""")
                assert after_palette_off is False, f"after_palette_off={after_palette_off}"

                await eval_js("document.getElementById('settingsBtn').click()")
                for _ in range(40):
                    has_toggle = await eval_js("Boolean(document.querySelector('[data-settings-quick-toggle=\"ui.construction_mode\"]'))")
                    if has_toggle:
                        break
                    await asyncio.sleep(0.1)
                else:
                    raise AssertionError("Settings ui.construction_mode quick toggle did not mount")

                toggle_res = await eval_js("""(async () => {
                  const cm = window.IMP_COMPONENTS.construction;
                  const chk = document.querySelector('[data-settings-quick-toggle="ui.construction_mode"]');
                  const settingsSyncedOff = chk ? chk.checked === false : null;
                  if (chk) chk.click();
                  await new Promise(r => setTimeout(r, 80));
                  return {
                    settingsSyncedOff,
                    settingsReenabled: cm.isEnabled(),
                    chkCheckedNow: chk ? chk.checked : null,
                  };
                })()""")
                assert toggle_res == {
                    "settingsSyncedOff": True,
                    "settingsReenabled": True,
                    "chkCheckedNow": True,
                }, f"toggle_res={toggle_res}"

                # 4. Reload with persisted localStorage opt-out ('0') and confirm
                #    <html data-construction-mode="0"> is applied immediately on module boot
                #    even when server default is true.
                await eval_js("localStorage.setItem('imp_construction_mode', '0'); window.__cmPreReload = 1;")
                await call("Page.reload", {"ignoreCache": True})
                for _ in range(60):
                    ok_reload = await eval_js("Boolean(!window.__cmPreReload && window.IMP_COMPONENTS?.construction && document.querySelector('#stage .pane[data-build-key]'))")
                    if ok_reload:
                        break
                    await asyncio.sleep(0.1)
                else:
                    raise AssertionError("Page did not re-mount construction API after reload")
                reload_res = await eval_js("""(() => {
                  const cm = window.IMP_COMPONENTS.construction;
                  const offAttr = document.documentElement.dataset.constructionMode ?? null;
                  const offEnabled = cm.isEnabled();
                  localStorage.removeItem('imp_construction_mode');
                  cm.syncFromConfig(true);
                  return {
                    offAttr,
                    offEnabled,
                    restoredAttr: document.documentElement.dataset.constructionMode ?? null,
                    restoredEnabled: cm.isEnabled(),
                  };
                })()""")
                assert reload_res == {
                    "offAttr": "0",
                    "offEnabled": False,
                    "restoredAttr": "1",
                    "restoredEnabled": True,
                }, f"reload_res={reload_res}"
                assert not errs, f"Uncaught runtime exceptions: {errs}"
                print("CONSTRUCTION_MODE_CDP_PASS", json.dumps({"res": res, "toggle_res": toggle_res}))

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
"#;

    let Some(out) = run_cdp_python_script(py, &[&base_url, &shot_dir]).await else {
        eprintln!("skipping Construction Mode CDP test (chrome or python3 websockets unavailable)");
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Construction Mode CDP test failed!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("CONSTRUCTION_MODE_CDP_PASS"), "stdout={stdout}");

    u.end().await;
}

#[tokio::test]
async fn ui_construct_tool_and_skill_registered_on_child_agent_context() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = dir.path().join("child_agent.db");
    let _ = impromptu_store::open_store_path(&db).unwrap();

    let mut ctx = impromptu_core::Context::with_model(std::sync::Arc::new(
        agent_test_common::MockModel::static_reply("ok"),
    ));
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx.set_trusted("is_child_agent", serde_json::json!(true));
    ctx.set_trusted("agent_id", serde_json::json!("lead"));

    let (started, srv) = impromptu_ui::Ui::wire(
        None,
        false,
        None,
        Some(&db),
        Some(&db),
        false,
        &mut ctx,
    )
    .await
    .unwrap();
    assert!(!started && srv.is_none(), "child agent must not start HTTP server");
    assert!(
        ctx.turn_state()
            .tool_specs
            .iter()
            .any(|t| t["name"] == impromptu_ui::UI_CONSTRUCT_TOOL_NAME),
        "child agent must receive ui_construct tool even when [ui].enabled = false"
    );
    let doors = ctx.tool_doors();
    assert_eq!(
        doors.get(impromptu_ui::UI_CONSTRUCT_TOOL_NAME),
        Some(&impromptu_host::DoorClass::TwoWay)
    );
    let __st = ctx.turn_state(); let bundled = __st.plugin_state
        .get(impromptu_skills::BundledSkills::KEY)
        .and_then(|v| v.get("skills"))
        .and_then(|v| v.as_array());
    assert!(
        bundled.is_some_and(|arr| arr.iter().any(|s| s["name"] == "ui-construct")),
        "child agent must receive bundled ui-construct skill: {:?}",
        ctx.plugin_state_get(impromptu_skills::BundledSkills::KEY).as_ref()
    );
}

#[tokio::test]
async fn storeless_wire_with_ui_disabled_does_not_create_default_store_db() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = dir.path().join("agent.toml");
    std::fs::write(&cfg, "[ui]\nenabled = false\n").unwrap();

    let mut ctx = impromptu_core::Context::with_model(std::sync::Arc::new(
        agent_test_common::MockModel::static_reply("ok"),
    ));
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx.set_trusted("config_path", serde_json::json!(cfg.display().to_string()));

    let (started, srv) =
        impromptu_ui::Ui::wire(None, false, None, None, None, false, &mut ctx).await.unwrap();
    assert!(!started && srv.is_none());
    assert!(
        !ctx.turn_state()
            .tool_specs
            .iter()
            .any(|t| t["name"] == impromptu_ui::UI_CONSTRUCT_TOOL_NAME),
        "storeless run with [ui].enabled = false must not eagerly open default store for ui_construct"
    );
    assert!(
        ctx.plugin_state_get(impromptu_skills::BundledSkills::KEY).is_none(),
        "storeless run with [ui].enabled = false must not inject bundled UI skills"
    );
}

#[tokio::test]
async fn ui_construct_state_survives_500_node_cap_and_discovers_saved_widget() {
    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let cfg_p = cfg_path.clone();

    let (u, _db, store) = Ui::start_seeded(
        "ui_construct_persist_500.db",
        |s, _| {
            let caller = impromptu_store::Caller::new("agent:builder");
            let _ = impromptu_ui::apply_ui_construct(
                s,
                &caller,
                impromptu_ui::UiConstructArgs {
                    session_id: Some("sess-old-cap".into()),
                    stage: impromptu_ui::UiConstructStage::Skeleton,
                    title: Some("Older Build".into()),
                    status_text: Some("Still building...".into()),
                    regions: None,
                    controls: None,
                    view_spec: None,
                    source_message_id: None,
                    target: None,
                },
            )
            .unwrap();
            // Insert >500 newer nodes so the general 500-node cap in `/api/state` evicts `sess-old-cap`.
            for i in 0..515 {
                let _ = s
                    .node_put(
                        &caller,
                        impromptu_store::NodePutReq {
                            id: Some(format!("filler-{i:04}")),
                            tags: vec!["note".into()],
                            body: serde_json::json!({ "text": format!("filler {i}") }),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }
        },
        move |c| c.with_config_path(&cfg_p),
    )
    .await;
    let _ = store;

    let st_json = u.req("GET", "/api/state", None, 200).await;
    let uics = st_json["ui_constructions"]
        .as_array()
        .expect("ui_constructions array in /api/state");
    assert!(
        uics.iter().any(|n| n["id"] == "sess-old-cap" && n["body"]["stage"] == "skeleton"),
        "expected sess-old-cap to survive >500-node cap in ui_constructions, got {uics:?}"
    );

    // POST /api/ui/construct stage=live saves `<config_dir>/ui/widgets/mentions-saved.view.json`
    // and auto-discovers it in `/api/state` `plugin_widgets` + serves `/widgets/plugins/local/...`.
    let live_payload = serde_json::json!({
        "session_id": "sess-save-http",
        "stage": "live",
        "title": "Saved Mentions",
        "status_text": "Live & saved",
        "view_spec": {
            "v": 1,
            "id": "mentions-saved",
            "title": "Saved Mentions",
            "layout": "stack",
            "sources": { "msgs": { "read": { "Nodes": { "tags": ["message"], "limit": 10 } } } },
            "capabilities": ["store.read:nodes"],
            "atoms": [{
                "kind": "list",
                "id": "feed",
                "source": "msgs",
                "row_key": "$row.id",
                "primary": "$row.body.text",
                "empty_label": "No mentions"
            }]
        }
    });
    let post_json = u
        .req("POST", "/api/ui/construct", Some(&live_payload.to_string()), 200)
        .await;
    assert_eq!(post_json["saved_widget_kind"], "mentions-saved");
    let saved_file = tmp_cfg.path().join("ui").join("widgets").join("mentions-saved.view.json");
    assert!(saved_file.is_file(), "expected saved file {}", saved_file.display());

    let st2_json = u.req("GET", "/api/state", None, 200).await;
    let pws = st2_json["plugin_widgets"].as_array().expect("plugin_widgets array");
    assert!(
        pws.iter().any(|w| w["plugin"] == "local" && w["kind"] == "mentions-saved" && w["mode"] == "spec"),
        "expected auto-discovered local:mentions-saved in plugin_widgets, got {pws:?}"
    );

    let spec_json = u
        .req("GET", "/widgets/plugins/local/mentions-saved.spec.json", None, 200)
        .await;
    assert_eq!(spec_json["id"], "mentions-saved");

    u.end().await;
}

#[tokio::test]
async fn ui_construct_sse_four_stage_live_assembly_cdp() {
    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let cfg_p = cfg_path.clone();

    let (u, _db, store) = Ui::start_seeded(
        "ui_construct_cdp.db",
        |s, _| {
            let _ = s.node_put(
                &impromptu_store::Caller::new("alice"),
                impromptu_store::NodePutReq {
                    id: Some("mention-1".into()),
                    tags: vec!["message".into()],
                    body: serde_json::json!({
                        "text": "@alice Review live UI construction animation demo!",
                        "author": "alice"
                    }),
                    expected_version: None,
                },
            );
            let _ = s.node_put(
                &impromptu_store::Caller::new("bob"),
                impromptu_store::NodePutReq {
                    id: Some("mention-2".into()),
                    tags: vec!["message".into()],
                    body: serde_json::json!({
                        "text": "@alice Live ViewSpec bound directly to Store SSE",
                        "author": "bob"
                    }),
                    expected_version: None,
                },
            );
        },
        move |c| c.with_config_path(&cfg_p),
    )
    .await;
    let _ = store;
    let base_url = format!("http://{}", u.addr);

    let py = r#"
import asyncio, json, os, shutil, socket, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]

def post_construct(payload):
    data = json.dumps(payload).encode()
    req = urllib.request.Request(
        base_url + "/api/ui/construct",
        data=data,
        headers={"Content-Type": "application/json", "Origin": base_url},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=10) as r:
        assert r.status == 200, r.status
        return json.loads(r.read())

def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]

async def run():
    chrome = shutil.which("google-chrome") or shutil.which("chromium") or shutil.which("chromium-browser")
    if not chrome:
        sys.exit(77)
    cdp_port = free_port()
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
    os.makedirs(tmp_root, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="imp_uic_", dir=tmp_root)
    p = subprocess.Popen(
        [
            chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
            f"--remote-debugging-port={cdp_port}", f"--user-data-dir={tmp}/prof", "about:blank",
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(80):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{cdp_port}/json/list", timeout=1) as r:
                    tabs = json.loads(r.read())
                    if tabs:
                        ws_url = tabs[0]["webSocketDebuggerUrl"]
                        break
            except Exception:
                await asyncio.sleep(0.1)
        assert ws_url, "no CDP websocket"
        async with websockets.connect(ws_url, max_size=32 * 1024 * 1024) as ws:
            mid = 0
            async def call(method, params=None):
                nonlocal mid
                mid += 1
                cid = mid
                await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                while True:
                    m = json.loads(await ws.recv())
                    if m.get("id") == cid:
                        return m.get("result", {})
            async def ev(expr):
                r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True})
                return r.get("result", {}).get("value")

            await call("Page.enable")
            await call("Runtime.enable")
            await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
            await call("Page.navigate", {"url": base_url + "/"})
            for _ in range(60):
                ready = await ev("Boolean(window.IMP && window.IMP.state && document.querySelector('.w-win-tab'))")
                if ready:
                    break
                await asyncio.sleep(0.15)
            await asyncio.sleep(0.4)

            # 1. Stage shell: backend pushes SSE -> browser auto-opens live constructing split pane!
            r1 = post_construct({
                "stage": "shell",
                "title": "Team Chat Mentions",
                "status_text": "Opening blueprint frame...",
                "target": "split",
            })
            sid = r1["session_id"]
            for _ in range(40):
                st = await ev(f"document.querySelector('[data-ui-construct-session=\"{sid}\"]')?.getAttribute('data-ui-construct-stage')")
                if st == "shell":
                    break
                await asyncio.sleep(0.1)
            assert st == "shell", (
                f"expected shell stage via SSE, got {st}; diag="
                + json.dumps(await ev("""(() => ({
                    p20: document.querySelector('[data-pane-id="p20"]')?.outerHTML?.slice(0, 600) || null,
                    hasWidget: Boolean(window.TMUX_WIDGETS && window.TMUX_WIDGETS['ui-construct']),
                    constructEls: document.querySelectorAll('[data-ui-construct-stage]').length,
                }))()"""))
            )

            # 2. Stage skeleton: regions render with shimmer placeholders.
            post_construct({
                "session_id": sid,
                "stage": "skeleton",
                "status_text": "Staging KPI & live mentions feed...",
                "regions": [
                    {"id": "kpi", "kind": "kpi", "label": "Mentions"},
                    {"id": "feed", "kind": "list", "label": "Recent"},
                ],
            })
            for _ in range(40):
                sk = await ev(f"""(() => {{
                    const r = document.querySelector('[data-ui-construct-session="{sid}"]');
                    return r ? {{ stage: r.getAttribute('data-ui-construct-stage'), regions: r.querySelectorAll('[data-construct-region]').length }} : null;
                }})()""")
                if sk and sk["stage"] == "skeleton" and sk["regions"] == 2:
                    break
                await asyncio.sleep(0.1)
            assert sk and sk["stage"] == "skeleton" and sk["regions"] == 2, sk

            # 2b. Mid-build browser reload must hydrate the active skeleton animation/state (never revert to idle!).
            await ev("window.__impPreReload = 'skel'")
            await call("Page.reload", {"ignoreCache": True})
            for _ in range(80):
                sk_re = await ev(f"""(() => {{
                    if (window.__impPreReload === 'skel') return null;
                    const r = document.querySelector('[data-ui-construct-session="{sid}"]');
                    return r ? {{
                        stage: r.getAttribute('data-ui-construct-stage'),
                        regions: r.querySelectorAll('[data-construct-region]').length,
                        idle: Boolean(document.querySelector('[data-ui-construct-stage="idle"]')),
                    }} : null;
                }})()""")
                if sk_re and sk_re["stage"] == "skeleton" and sk_re["regions"] == 2 and not sk_re["idle"]:
                    break
                await asyncio.sleep(0.15)
            assert sk_re and sk_re["stage"] == "skeleton" and sk_re["regions"] == 2 and not sk_re["idle"], sk_re
            # Wait for SSE stream to reconnect on the reloaded page before pushing the next live stage.
            for _ in range(40):
                if await ev("Boolean(window.IMP_SSE_MUX && window.IMP_SSE_MUX.connected)"):
                    break
                await asyncio.sleep(0.1)

            # 3. Stage controls: two-way & one-way toolbar chips affix.
            post_construct({
                "session_id": sid,
                "stage": "controls",
                "status_text": "Affixing toolbar controls...",
                "controls": [
                    {"id": "refresh", "label": "Refresh", "door": "two_way"},
                    {"id": "clear", "label": "Clear All", "door": "one_way"},
                ],
            })
            for _ in range(40):
                ct = await ev(f"""(() => {{
                    const r = document.querySelector('[data-ui-construct-session="{sid}"]');
                    return r ? {{
                        stage: r.getAttribute('data-ui-construct-stage'),
                        twoWay: r.querySelectorAll('[data-door-class="two_way"]').length,
                        oneWay: r.querySelectorAll('[data-door-class="one_way"]').length,
                    }} : null;
                }})()""")
                if ct and ct["stage"] == "controls" and ct["twoWay"] == 1 and ct["oneWay"] == 1:
                    break
                await asyncio.sleep(0.1)
            assert ct and ct["stage"] == "controls" and ct["twoWay"] == 1 and ct["oneWay"] == 1, ct

            # 4. Stage live: mounts verified Tier-2 ViewSpec showing live Store messages!
            post_construct({
                "session_id": sid,
                "stage": "live",
                "status_text": "Live — bound to Store SSE",
                "view_spec": {
                    "v": 1,
                    "id": "team-mentions-live",
                    "title": "Team Chat Mentions",
                    "layout": "stack",
                    "sources": {
                        "msgs": {"read": {"Nodes": {"tags": ["message"], "limit": 20}}}
                    },
                    "capabilities": ["store.read:nodes"],
                    "atoms": [
                        {
                            "kind": "metric_chip",
                            "id": "cnt",
                            "label": "Mentions",
                            "source": "msgs",
                            "agg": "count",
                            "unit": "items",
                            "explain": "Messages in Store",
                            "tone": "accent",
                            "empty_label": "0 items",
                        },
                        {
                            "kind": "list",
                            "id": "feed",
                            "source": "msgs",
                            "row_key": "$row.id",
                            "primary": "$row.body.text",
                            "secondary": "$row.body.author",
                            "badge": "$row.kind",
                            "empty_label": "No mentions",
                        },
                    ],
                },
            })
            for _ in range(50):
                lv = await ev(f"""(() => {{
                    const r = document.querySelector('[data-ui-construct-session="{sid}"]');
                    const host = r?.querySelector('[data-construct-live="1"]');
                    return r ? {{
                        stage: r.getAttribute('data-ui-construct-stage'),
                        text: host ? (host.innerText || '') : '',
                    }} : null;
                }})()""")
                if lv and lv["stage"] == "live" and "Review live UI construction animation demo!" in lv["text"]:
                    break
                await asyncio.sleep(0.15)
            assert lv and lv["stage"] == "live" and "Review live UI construction animation demo!" in lv["text"], lv

            # 4b. Post-build browser reload must restore live ViewSpec + saved file badge + Save Window button.
            await ev("window.__impPreReload = 'live'")
            await call("Page.reload", {"ignoreCache": True})
            for _ in range(80):
                lv_re = await ev(f"""(() => {{
                    if (window.__impPreReload === 'live') return null;
                    const r = document.querySelector('[data-ui-construct-session="{sid}"]');
                    const host = r?.querySelector('[data-construct-live="1"]');
                    const pill = r?.querySelector('[data-construct-saved-path]');
                    const btn = r?.querySelector('[data-construct-save-window="1"]');
                    return r ? {{
                        stage: r.getAttribute('data-ui-construct-stage'),
                        text: host ? (host.innerText || '') : '',
                        savedPath: pill ? pill.getAttribute('data-construct-saved-path') : null,
                        hasSaveBtn: Boolean(btn),
                    }} : null;
                }})()""")
                if (
                    lv_re
                    and lv_re["stage"] == "live"
                    and "Review live UI construction animation demo!" in lv_re["text"]
                    and lv_re["savedPath"]
                    and lv_re["hasSaveBtn"]
                ):
                    break
                await asyncio.sleep(0.15)
            assert (
                lv_re
                and lv_re["stage"] == "live"
                and "Review live UI construction animation demo!" in lv_re["text"]
                and lv_re["savedPath"]
                and lv_re["savedPath"].endswith("team-mentions-live.view.json")
                and lv_re["hasSaveBtn"]
            ), lv_re

            # 4c. Click "Save Window" button and verify POST /api/windows persists a reusable window.
            clicked = await ev(f"""(() => {{
                const btn = document.querySelector('[data-ui-construct-session="{sid}"] [data-construct-save-window="1"]');
                if (!btn) return false;
                btn.click();
                return true;
            }})()""")
            assert clicked, "Save Window button not found"
            for _ in range(40):
                sv = await ev(f"""(() => {{
                    const btn = document.querySelector('[data-ui-construct-session="{sid}"] [data-construct-save-window="1"]');
                    return btn ? {{
                        text: btn.textContent || '',
                        winId: btn.getAttribute('data-saved-window-id') || '',
                        title: btn.title || '',
                        disabled: Boolean(btn.disabled),
                    }} : null;
                }})()""")
                if sv and "Saved" in sv["text"]:
                    break
                await asyncio.sleep(0.1)
            assert sv and "Saved" in sv["text"], sv
            with urllib.request.urlopen(base_url + "/api/windows", timeout=10) as wr:
                wins = json.loads(wr.read())
            win_list = wins.get("windows") if isinstance(wins, dict) else wins
            assert any((w.get("title") or w.get("name")) == "Team Chat Mentions" for w in (win_list or [])), wins

            # 5. Stage error recovery on a second session.
            for _ in range(40):
                if await ev("Boolean(window.IMP_SSE_MUX && window.IMP_SSE_MUX.connected)"):
                    break
                await asyncio.sleep(0.1)
            r_err = post_construct({
                "stage": "error",
                "title": "Missing Source",
                "status_text": "Team Chat connector is not configured yet.",
            })
            sid_err = r_err["session_id"]
            for _ in range(40):
                er = await ev(f"""(() => {{
                    const r = document.querySelector('[data-ui-construct-session="{sid_err}"]');
                    return r ? {{ stage: r.getAttribute('data-ui-construct-stage'), err: r.querySelector('[data-construct-error="1"]')?.innerText || '' }} : null;
                }})()""")
                if er and er["stage"] == "error" and "Team Chat connector" in er["err"]:
                    break
                await asyncio.sleep(0.1)
            assert er and er["stage"] == "error" and "Team Chat connector" in er["err"], er
            print("UI_CONSTRUCT_SSE_CDP_PASS")
    finally:
        p.terminate()
        try: p.wait(timeout=3)
        except Exception: p.kill()
        shutil.rmtree(tmp, ignore_errors=True)

asyncio.run(run())
"#;

    let Some(out) = run_cdp_python_script(py, &[&base_url]).await else {
        eprintln!("skipping ui_construct SSE CDP test (chrome or python3 websockets unavailable)");
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "ui_construct SSE CDP test failed!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("UI_CONSTRUCT_SSE_CDP_PASS"));
    u.end().await;
}
