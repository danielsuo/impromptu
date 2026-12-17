use impromptu_host::{ContextTurnExt, InputTurnExt};
use crate::common::*;
use agent_test_common::{reply_text, MockModel};
use impromptu_core::{Context, Event, Output};
use impromptu_skills::{
    ensure_skill_tables, store::Skill, BundledSkills, SkillTurnUsage, SkillsState,
};
use impromptu_store::{Caller, CommitOp};
use impromptu_ui::{start_server, ServerConfig, Ui as ImpromptuUi, UiModelCatalog};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn bundled_ui_skills_register_and_seed_store_idempotently() {
    let mut ctx = Context::default();
    ImpromptuUi::register_bundled_skills(&mut ctx);
    let bundled: BundledSkills = serde_json::from_value(
        ctx.turn_state().plugin_state
            .get(BundledSkills::KEY)
            .cloned()
            .expect("BundledSkills registered by Ui::register_bundled_skills"),
    )
    .expect("valid BundledSkills JSON");

    let expected_skills = [
        ("create-layout", "Creating Impromptu Layouts", None),
        ("ui-widgets", "UI Widgets", None),
        ("ui-interactions", "UI Interactions", None),
        ("web-ui-design", "frontend-design", Some("Apache-2.0 AND MIT")),
        ("ui-craft", "UI Craft", Some("Apache-2.0 AND MIT")),
        ("ui-animations", "UI Motion & Animation Engineering", Some("Apache-2.0 AND MIT")),
    ];
    for (name, marker, license) in expected_skills {
        let sk = bundled
            .skills
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("{name} skill bundled"));
        assert!(!sk.description.trim().is_empty(), "{name} missing description");
        assert!(
            sk.path.as_os_str().is_empty() || (sk.path.is_absolute() && sk.path.exists()),
            "{name} has invalid runtime path '{}'",
            sk.path.display()
        );
        if let Some(lic) = license {
            assert_eq!(sk.license.as_deref(), Some(lic), "{name} license mismatch");
        }
        let body = sk.body.as_deref().unwrap_or("");
        assert!(body.contains(marker), "{name} missing expected content marker '{marker}'");
        assert!(body.len() < 12_000, "{name} should stay concise (<12 KB)");
    }

    // Pre-seed a stale bundled UI skill + a same-named custom user skill + another custom skill.
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("bundled_skill.db");
    let store = impromptu_store::open_store_path(&db_path).unwrap();
    ensure_skill_tables(&store).unwrap();
    let caller = Caller::new("test");
    store
        .table_put(
            &caller,
            &Skill {
                name: "legacy-bundled-view".into(),
                description: "stale bundled skill".into(),
                source: "bundled:ui/skills/legacy-bundled-view/SKILL.md".into(),
                path: "ui/skills/legacy-bundled-view/SKILL.md".into(),
                content: None,
                model_invocable: true,
                user_invocable: false,
            },
            None,
            true,
        )
        .unwrap();
    store
        .table_put(
            &caller,
            &Skill {
                name: "ui-craft".into(),
                description: "custom user override".into(),
                source: "/tmp/custom/ui-craft/SKILL.md".into(),
                path: "/tmp/custom/ui-craft/SKILL.md".into(),
                content: Some("user override body".into()),
                model_invocable: true,
                user_invocable: false,
            },
            None,
            true,
        )
        .unwrap();
    store
        .table_put(
            &caller,
            &Skill {
                name: "custom-user-skill".into(),
                description: "keep me".into(),
                source: "/tmp/custom/SKILL.md".into(),
                path: "/tmp/custom/SKILL.md".into(),
                content: Some("user body".into()),
                model_invocable: true,
                user_invocable: false,
            },
            None,
            true,
        )
        .unwrap();

    let mut cfg = ServerConfig::new(&db_path);
    cfg.port = 0;
    cfg.poll_ms = 15;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, db_path, store, srv);
    upsert_agent(&u.store, "lead", "lead", None, None, None);

    // Re-seeding an identical Store state via /api/store is idempotent (preserves row versions).
    let versions_before: Vec<(&str, u64)> = expected_skills
        .iter()
        .map(|(name, _, _)| {
            (
                *name,
                u.store
                    .table_get_versioned::<Skill>(*name)
                    .unwrap()
                    .unwrap_or_else(|| panic!("{name} seeded in Store"))
                    .version,
            )
        })
        .collect();
    u.req(
        "POST",
        "/api/store",
        Some(&serde_json::json!({ "path": u.db.display().to_string() }).to_string()),
        200,
    )
    .await;
    let st = u.req("GET", "/api/state", None, 200).await;
    let skills = st["skills"].as_array().unwrap();
    for (name, _, _) in expected_skills {
        assert!(skills.iter().any(|s| s["name"] == name), "{name} missing from /api/state");
    }
    assert!(!skills.iter().any(|s| s["name"] == "legacy-bundled-view"));
    assert!(skills.iter().any(|s| s["name"] == "custom-user-skill"));
    let preserved_override = u.store.table_get::<Skill>("ui-craft").unwrap().unwrap();
    assert_eq!(preserved_override.source, "/tmp/custom/ui-craft/SKILL.md");
    assert_eq!(preserved_override.description, "custom user override");
    assert_eq!(preserved_override.content.as_deref(), Some("user override body"));
    for (name, v_before) in versions_before {
        let v_after = u
            .store
            .table_get_versioned::<Skill>(name)
            .unwrap()
            .unwrap_or_else(|| panic!("{name} still in Store"))
            .version;
        assert_eq!(v_before, v_after, "{name} seeding must be idempotent");
    }

    for (name, marker, _) in [
        ("create-layout", "window.TMUX_WIDGETS", ()),
        ("web-ui-design", "web-interface-guidelines", ()),
        ("ui-animations", "emilkowalski/skills", ()),
    ] {
        let path = format!("/api/skill_content?agent=lead&name={name}");
        let content = u.req("GET", &path, None, 200).await;
        assert_eq!(content["ok"], true);
        assert_eq!(content["source"], format!("bundled:ui/skills/{name}/SKILL.md"));
        assert!(content["content"].as_str().unwrap().contains(marker));
    }
    let override_content =
        u.req("GET", "/api/skill_content?agent=lead&name=ui-craft", None, 200).await;
    assert_eq!(override_content["ok"], true);
    assert_eq!(override_content["source"], "/tmp/custom/ui-craft/SKILL.md");
    assert_eq!(override_content["content"], "user override body");
    u.end().await;
}

#[tokio::test]
async fn bundled_ui_skill_turn_start_injects_body_instead_of_relative_read_file_hint() {
    let mock = Arc::new(MockModel::scripted(vec![reply_text("ok")]));
    let mut ctx = Context::with_model(mock.clone());
    impromptu_turn::Turn::default().register(&mut ctx);
    agent_test_common::attach_skills_oop_for_test(&mut ctx, None).await;
    ImpromptuUi::register_bundled_skills(&mut ctx);

    let captured_skills = Arc::new(Mutex::new(None::<SkillsState>));
    let cap_hook = Arc::clone(&captured_skills);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    ctx.on("td", ["turn.done"], move |inp, _app| {
        let tx = tx.clone();
        let cap_hook = Arc::clone(&cap_hook);
        if let Some(val) = inp.turn_state().plugin_state.get(SkillsState::KEY) {
            if let Ok(st) = serde_json::from_value::<SkillsState>(val.clone()) {
                *cap_hook.lock().unwrap() = Some(st);
            }
        }
        async move {
            let _ = tx.send(());
            Ok(Output::default())
        }
    });
    let rx_src = Arc::clone(&rx);
    ctx.source(move |sink, _| {
        let rx_src = Arc::clone(&rx_src);
        async move {
            sink.push(Event::new("external", json!({"source": "cli", "text": "use /ui-craft"})));
            rx_src.lock().await.recv().await.unwrap();
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();

    let skills_state = captured_skills.lock().unwrap().clone().expect("SkillsState present");
    let used: &SkillTurnUsage = skills_state
        .turn_usage
        .iter()
        .find(|u| u.name == "ui-craft")
        .expect("ui-craft matched on turn.start");
    assert_eq!(used.mode, "injected");
    assert_eq!(used.path, None);

    let reqs = mock.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let user_msg = reqs[0]
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(user_msg.contains("<skill_hint name=\"ui-craft\""), "missing skill_hint: {user_msg}");
    assert!(
        user_msg.contains("UI Craft: Static Layout, Typography, Color & Surfaces"),
        "expected injected ui-craft body in {user_msg}"
    );
    assert!(
        !user_msg.contains("Use read_file to read instructions on demand"),
        "must not emit relative read_file hint for embedded bundled skill: {user_msg}"
    );
}

#[tokio::test]
async fn workspace_3win_omni_agent_manager_health_roadmap_and_store_windows() {
    let dir = tempfile::tempdir().unwrap();
    let db_primary = dir.path().join("primary.db");
    let db_secondary = dir.path().join("secondary.db");

    let primary = impromptu_store::open_store_path(&db_primary).unwrap();
    let secondary = impromptu_store::open_store_path(&db_secondary).unwrap();
    secondary
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("sec-task-1".into()),
                    tags: vec!["task".into()],
                    owner: "secondary-seed".into(),
                    body: json!({"title": "Secondary Store Task", "status": "open"}),
                },
                CommitOp::PutNode {
                    id: Some("win-ops".into()),
                    tags: vec!["window".into()],
                    owner: "secondary-seed".into(),
                    body: json!({
                        "title": "Multi-Store Ops",
                        "panes": [
                            {"kind": "nodes", "title": "All Nodes"},
                            {"kind": "agent-manager", "title": "Agents"}
                        ]
                    }),
                },
            ],
        )
        .unwrap();
    drop(secondary);

    let mut cfg = ServerConfig::new(&db_primary)
        .with_store("secondary", &db_secondary)
        .with_model_catalog(|_, _| {
            Ok(UiModelCatalog {
                models: vec![
                    json!({"id": "fast/m1", "provider": "cloud_a", "no_limit": true, "status": "live"}),
                    json!({"id": "smart/m2", "provider": "cloud_a", "no_limit": true, "status": "live"}),
                ],
                default_model: Some("fast/m1".into()),
            })
        });
    cfg.port = 0;
    cfg.poll_ms = 15;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, db_primary, primary, srv);

    upsert_agent(&u.store, "lead", "lead", None, Some(json!({"model": "fast/m1"})), None);
    upsert_agent(
        &u.store,
        "worker1",
        "worker",
        Some("work-task-1"),
        Some(json!({"model": "fast/m1"})),
        None,
    );

    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"work-task-1","kind":"task","body":{"title":"Work Task One","status":"open","description":"Initial task spec","steps":["Draft plan","Verify UI"]}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"work-task-prog","kind":"task","body":{"title":"Work Task Progress","status":"in_progress"}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"work-task-review","kind":"task","body":{"title":"Work Task Review","status":"in_review"}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"work-task-blocked","kind":"task","body":{"title":"Work Task Blocked","status":"blocked","description":"Blocked waiting on API","steps":["Confirm schema","Unblock worker"]}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"work-task-done","kind":"task","body":{"title":"Work Task Done","status":"done"}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/tags/apply",
        Some(r#"{"node_id":"work-task-blocked","add":["p1","ui"]}"#),
        200,
    )
    .await;
    u.req(
        "POST",
        "/api/reply",
        Some(r#"{"body":"Unblock discussion on work-task-blocked","node_id":"work-task-blocked","to":["lead"]}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(
            r#"{
            "id":"impromptu-health",
            "kind":"health",
            "body":{
                "title":"Impromptu Code Health",
                "strict_arch":true,
                "tests_passed":true,
                "oss_purity":true,
                "total_prod_loc":32912,
                "total_test_loc":11200,
                "crate_count":20,
                "ts_files":21,
                "dup_body_groups":0,
                "unused_pub_items":0,
                "clippy_allows":0,
                "hand_rolled":0,
                "warnings":["ui/src/lib.rs > 1000 LOC"],
                "crates":[{"crate":"ui","prod_loc":4200,"test_loc":2100,"files":18}]
            }
        }"#,
        ),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{
            "id":"impromptu-roadmap",
            "kind":"roadmap",
            "body":{
                "title":"Impromptu Roadmap",
                "features":[{"id":"feat-core","title":"Pure Core Engine","detail":"Minimal DAG runtime","phase":"Shipped Baseline","status":"done"}],
                "items":[{"id":"roadmap-1","title":"Live hot reload","detail":"Reload widgets without losing state","phase":"Post-v0.0.1","status":"planned"}]
            }
        }"#),
        201,
    )
    .await;

    // HTTP verification of 7-window default state (Projects + Impromptu overview + Project Work +
    // Agents + Models + Slack + Usage).
    let tmux = u.req("GET", "/tmux/api/state", None, 200).await;
    let wins = tmux["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(wins.len(), 7);
    assert_eq!(wins[0]["name"], "Projects");
    assert_eq!(wins[1]["name"], "Impromptu");
    assert_eq!(wins[2]["name"], "Project Work");
    assert_eq!(wins[3]["name"], "Agents");
    assert_eq!(wins[4]["name"], "Models");
    assert_eq!(wins[5]["name"], "Channels");
    assert_eq!(wins[6]["name"], "Usage");
    assert_eq!(tmux["state"]["sessions"][0]["active_window"], "w7");
    assert_eq!(wins[5]["active_pane"], "p16");
    let agents_json = serde_json::to_string(&wins[3]).unwrap();
    assert!(!agents_json.contains("\"models\""));
    assert!(!agents_json.contains("\"trajectory\""));
    u.req("POST", "/api/windows/activate", Some(r#"{"id":"preset:usage"}"#), 200).await;
    u.req("POST", "/api/windows/activate", Some(r#"{"id":"preset:default"}"#), 200).await;

    if require_chrome_or_skip("workspace_3win_test") {
        let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory() as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                page = next(t for t in targets if t.get("type") == "page")
                ws_url = page["webSocketDebuggerUrl"]
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevToolsActivePort not ready"

        async def run():
            async with websockets.connect(ws_url) as ws:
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
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})

                # 1. Default Slack landing window mounts 3 panes + all 6 tabs, then switch to Projects to inspect Impromptu + jump to unified Impromptu layout.
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind), tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent), savedOpts: Array.from(document.querySelectorAll('[data-action=\"window-select\"] option')).map(o => o.value), storeOpts: document.querySelectorAll('[data-action=\"store-select\"] option').length }))()",
                        "returnByValue": True,
                    })
                    sv = r["result"]["value"]
                    if sv["activeWin"] == "Channels" and sv["paneKinds"] == ["channels", "channel-feed", "thread"] and len(sv["tabs"]) == 7 and len(sv["savedOpts"]) >= 8 and sv["storeOpts"] >= 3:
                        break
                    await asyncio.sleep(0.15)
                assert sv["activeWin"] == "Channels" and sv["paneKinds"] == ["channels", "channel-feed", "thread"] and sv["tabs"] == ["Projects", "Impromptu", "Project Work", "Agents", "Models", "Channels", "Usage"], sv
                assert "preset:default" in sv["savedOpts"] and "preset:impromptu" in sv["savedOpts"] and "preset:project-work" in sv["savedOpts"] and "preset:agents" in sv["savedOpts"] and "preset:models" in sv["savedOpts"] and "preset:usage" in sv["savedOpts"] and "preset:channels" in sv["savedOpts"], sv

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('.w-win-tab[data-window-id=\"w2\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent), projRows: Array.from(document.querySelectorAll('[data-widget=\"projects\"] imp-row')).map(r => r.textContent || ''), detailText: document.querySelector('[data-widget=\"project-detail\"]')?.innerText || '', savedOpts: Array.from(document.querySelectorAll('[data-action=\"window-select\"] option')).map(o => o.value), storeOpts: document.querySelectorAll('[data-action=\"store-select\"] option').length }))()",
                        "returnByValue": True,
                    })
                    v = r["result"]["value"]
                    if v["activeWin"] == "Projects" and len(v["tabs"]) == 7 and any("Impromptu" in t for t in v["projRows"]) and "32,912" in v["detailText"] and len(v["savedOpts"]) >= 8 and v["storeOpts"] >= 3:
                        break
                    await asyncio.sleep(0.15)
                assert v["activeWin"] == "Projects" and v["tabs"] == ["Projects", "Impromptu", "Project Work", "Agents", "Models", "Channels", "Usage"], v
                assert "preset:default" in v["savedOpts"] and "preset:impromptu" in v["savedOpts"] and "preset:project-work" in v["savedOpts"] and "preset:agents" in v["savedOpts"] and "preset:models" in v["savedOpts"] and "preset:usage" in v["savedOpts"] and "preset:channels" in v["savedOpts"], v
                assert any("Impromptu" in t for t in v["projRows"]) and "strict arch" in v["detailText"].lower() and "PASS" in v["detailText"], v
                # Project Details shows Quick Action cards (Open Project Layout & Open Work Layout).
                has_work_btn = await call("Runtime.evaluate", {
                    "expression": "Boolean(document.querySelector('[data-action=\"open-project-work\"]') && document.querySelector('[data-project-view=\"Project Work\"]') && document.querySelector('[data-action=\"open-work-layout-card\"]'))",
                    "returnByValue": True,
                })
                assert has_work_btn["result"]["value"] is True, has_work_btn

                # 1b. Click Open Work Layout card -> Project Work window mounts Outstanding Tasks, Task / Detail, Conversations.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"open-work-layout-card\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind), scopeBar: document.querySelector('[data-nodes-scope-bar]')?.getAttribute('data-nodes-scope-bar') || '', visibleRows: Array.from(document.querySelectorAll('[data-pane-kind=\"nodes\"] imp-row')).filter(r => r.style.display !== 'none').map(r => r.querySelector('.imp-row-title')?.textContent?.trim() || ''), statusBtns: document.querySelectorAll('[data-node-status-controls] button').length, tags: Array.from(document.querySelectorAll('[data-node-tags] button')).map(b => b.textContent), steps: document.querySelectorAll('[data-node-steps] div').length, convText: document.querySelector('[data-pane-kind=\"conversation\"]')?.innerText || '' }))()",
                        "returnByValue": True,
                    })
                    pwv = r["result"]["value"]
                    if pwv["activeWin"] == "Project Work" and pwv["scopeBar"] == "outstanding" and pwv["visibleRows"] and pwv["statusBtns"] == 5:
                        break
                    await asyncio.sleep(0.15)
                assert pwv["activeWin"] == "Project Work" and pwv["paneKinds"] == ["nodes", "node-detail", "conversation"], pwv
                assert pwv["scopeBar"] == "outstanding", pwv
                # Outstanding Tasks shows blocked -> in_progress -> in_review -> open (human titles) and excludes done & catalog nodes.
                assert pwv["visibleRows"][:4] == ["Work Task Blocked", "Work Task Progress", "Work Task Review", "Work Task One"], pwv
                assert "Work Task Done" not in pwv["visibleRows"] and "work-task-done" not in pwv["visibleRows"] and "impromptu-health" not in pwv["visibleRows"], pwv
                assert "#p1" in pwv["tags"] and "#ui" in pwv["tags"] and pwv["steps"] >= 2, pwv
                assert "Unblock discussion on work-task-blocked" in pwv["convText"], pwv

                # Return to Projects for remaining cross-layout tests.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('.w-win-tab[data-window-id=\"w2\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab.active')?.textContent || ''", "returnByValue": True})
                    if r["result"]["value"] == "Projects":
                        break
                    await asyncio.sleep(0.15)

                # Create a second project via + Project and verify clicking projects switches Project Details.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"toggle-new-project\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(20):
                    ready_form = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-proj-title]') && !document.querySelector('[data-proj-title]')?.closest('[hidden]'))",
                        "returnByValue": True,
                    })
                    if ready_form["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {
                    "expression": "(() => { const t = document.querySelector('[data-proj-title]'); const s = document.querySelector('[data-proj-summary]'); const b = document.querySelector('[data-action=\"create-project\"]'); if (t) t.value = 'Alpha'; if (s) s.value = 'Secondary project'; b?.click(); })()",
                    "returnByValue": True,
                })
                for _ in range(35):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-widget=\"project-detail\"]')?.getAttribute('data-project-id') || ''",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == "project-alpha":
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] == "project-alpha", f"Created project did not select in Project Details: {r}"
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-widget=\"projects\"] imp-row[data-project-id=\"project-impromptu\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-widget=\"project-detail\"]')?.getAttribute('data-project-id') || ''",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == "project-impromptu":
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] == "project-impromptu", f"Clicking Impromptu project row did not update Project Details: {r}"

                # Click Open Project Layout from Project Details; Impromptu window mounts all 5 project panes together and hides catalog nodes under 'work' scope.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"open-project-work\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind), scopeBar: document.querySelector('[data-nodes-scope-bar]')?.getAttribute('data-nodes-scope-bar') || '', visibleRows: Array.from(document.querySelectorAll('[data-widget=\"nodes\"] imp-row')).filter(r => r.style.display !== 'none').map(r => r.textContent || ''), health: document.querySelector('[data-widget=\"health\"]')?.innerText || '', promo: document.querySelectorAll('[data-action=\"promote-to-task\"]').length }))()",
                        "returnByValue": True,
                    })
                    wv = r["result"]["value"]
                    if wv["activeWin"] == "Impromptu" and wv["scopeBar"] == "work" and any("work-task-1" in t for t in wv["visibleRows"]) and "32,912" in wv["health"] and wv["promo"] >= 1:
                        break
                    await asyncio.sleep(0.15)
                assert wv["activeWin"] == "Impromptu" and wv["scopeBar"] == "work", wv
                assert set(["nodes", "node-detail", "conversation", "health", "roadmap"]).issubset(set(wv["paneKinds"])), wv
                assert not any("impromptu-health" in t or "project-alpha" in t for t in wv["visibleRows"]), wv
                assert "STRICT ARCH PASS" in wv["health"] and wv["promo"] >= 1, wv

                # 2. W['omni'] desktop downward autocomplete jumps to Code Health (>Code Health) within Impromptu.
                await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.openOmni()", "awaitPromise": True, "returnByValue": True})
                down = await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.focus(); ta.value = '>Code Health'; ta.dispatchEvent(new Event('input', {bubbles:true})); const menu = document.querySelector('.w-omni-menu'); const mr = menu?.getBoundingClientRect(); const om = document.querySelector('.w-omni')?.getBoundingClientRect(); return { hidden: menu?.hidden, items: Array.from(document.querySelectorAll('.w-omni-item')).map(e => e.textContent || ''), mrTop: mr?.top, mrBottom: mr?.bottom, omTop: om?.top, omBottom: om?.bottom, omLeft: om?.left, omRight: om?.right }; })()",
                    "returnByValue": True,
                })
                dv = down["result"]["value"]
                assert dv["hidden"] is False and any("Code Health" in t for t in dv["items"]), dv
                assert abs((dv["omLeft"] + dv["omRight"]) / 2.0 - 640.0) < 20.0, f"desktop omni not horizontally centered: {dv}"
                assert 100.0 <= dv["omTop"] <= 360.0 and dv["omBottom"] <= 460.0, f"desktop omni not vertically centered: {dv}"
                assert dv["mrTop"] >= dv["omBottom"] and dv["mrBottom"] <= 800.0, f"menu did not open downward inside viewport: {dv}"
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent, activeKind: document.querySelector('#stage .pane.active')?.dataset?.paneKind || '' }))()",
                        "returnByValue": True,
                    })
                    hv = r["result"]["value"]
                    if hv["activeWin"] == "Impromptu" and hv["activeKind"] == "health":
                        break
                    await asyncio.sleep(0.15)
                assert hv["activeWin"] == "Impromptu" and hv["activeKind"] == "health", hv

                # 3. 1-tap Promote to Task in W['roadmap'].
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"promote-to-task\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelectorAll('[data-action=\"open-promoted-task\"]').length",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] >= 1:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] >= 1, "Promote to Task did not create linked task"

                # 4. Jump via W['omni'] (@worker1) to Agents (W['agent-manager']), set model + create worker.
                await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.openOmni()", "awaitPromise": True, "returnByValue": True})
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.focus(); ta.value = '@worker1'; ta.dispatchEvent(new Event('input', {bubbles:true})); ta.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent, cards: document.querySelectorAll('[data-widget=\"agent-manager\"] [data-agent-id]').length, stageKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind), amText: document.querySelector('[data-widget=\"agent-manager\"]')?.innerText || '', errsLen: window.__dbgErrs || 0 }))()",
                        "returnByValue": True,
                    })
                    av = r["result"]["value"]
                    if av["activeWin"] == "Agents" and av["cards"] >= 2:
                        break
                    await asyncio.sleep(0.15)
                assert av["activeWin"] == "Agents" and av["cards"] >= 2, (av, errs)

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"worker1\"] [data-action=\"open-model-picker\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const item = document.querySelector('#modelPickerPopover .mp-item[data-mp-slug=\"smart/m2\"]'); if (!item) return false; item.click(); return true; })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] is True, f"modelPickerPopover missing smart/m2: {r}"
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "fetch('/api/state').then(x => x.json()).then(d => (d.agents || []).find(a => a.id === 'worker1')?.spec?.model || '')",
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == "smart/m2":
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] == "smart/m2", f"Set Model did not update spec.model: {r}"

                await call("Runtime.evaluate", {
                    "expression": "(() => { const form = document.querySelector('[data-am-create]'); form.querySelector('[data-am-principal]').value = 'worker9'; form.querySelector('[data-action=\"create-worker\"]').click(); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "fetch('/api/state').then(x => x.json()).then(d => (d.events || []).some(e => e.kind === 'agent.spawn' && e.target === 'supervisor:lead' && e.payload?.principal === 'worker9'))",
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] is True, "Create Worker did not emit agent.spawn"

                # 5. Store Windows (Save Win + activate win-ops) and Multi-Store Federated selector.
                await call("Runtime.evaluate", {
                    "expression": "(() => { const s = document.querySelector('[data-action=\"store-select\"]'); s.value = 'all'; s.dispatchEvent(new Event('change', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "window.IMP.storesFilter()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == "all":
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] == "all"

                await call("Runtime.evaluate", {
                    "expression": "(() => { const ws = document.querySelector('[data-action=\"window-select\"]'); const opt = Array.from(ws.options).find(o => o.value === 'win-ops'); ws.value = opt.value; ws.dispatchEvent(new Event('change', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('.w-win-tab.active')?.textContent || ''",
                        "returnByValue": True,
                    })
                    if "Multi-Store Ops" in r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert "Multi-Store Ops" in r["result"]["value"], r

                # 6. /split events via W['omni'] uses dir='horizontal' and splits an events pane.
                before_events = (await call("Runtime.evaluate", {
                    "expression": "document.querySelectorAll('#stage .pane[data-pane-kind=\"events\"]').length",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.openOmni()", "awaitPromise": True, "returnByValue": True})
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.focus(); ta.value = '/split events'; ta.dispatchEvent(new Event('input', {bubbles:true})); ta.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelectorAll('#stage .pane[data-pane-kind=\"events\"]').length",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] > before_events:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] > before_events, f"/split events did not open events pane: {r}"

                # 7. Selecting Impromptu Overview preset from Views / Presets restores 4 windows and lands on 5-pane Impromptu layout.
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ws = document.querySelector('[data-action=\"window-select\"]'); const opt = Array.from(ws.options).find(o => o.value === 'preset:impromptu'); ws.value = opt.value; ws.dispatchEvent(new Event('change', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind) }))()",
                        "returnByValue": True,
                    })
                    pv = r["result"]["value"]
                    if pv["activeWin"] == "Impromptu" and len(pv["paneKinds"]) == 5:
                        break
                    await asyncio.sleep(0.15)
                assert pv["activeWin"] == "Impromptu" and set(["nodes", "node-detail", "conversation", "health", "roadmap"]).issubset(set(pv["paneKinds"])), pv

                # 8. Selecting Project Work preset from Views / Presets lands on 3-pane Project Work layout.
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ws = document.querySelector('[data-action=\"window-select\"]'); const opt = Array.from(ws.options).find(o => o.value === 'preset:project-work'); ws.value = opt.value; ws.dispatchEvent(new Event('change', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind), scopeBar: document.querySelector('[data-nodes-scope-bar]')?.getAttribute('data-nodes-scope-bar') || '' }))()",
                        "returnByValue": True,
                    })
                    pw2 = r["result"]["value"]
                    if pw2["activeWin"] == "Project Work" and pw2["paneKinds"] == ["nodes", "node-detail", "conversation"] and pw2["scopeBar"] == "outstanding":
                        break
                    await asyncio.sleep(0.15)
                assert pw2["activeWin"] == "Project Work" and pw2["paneKinds"] == ["nodes", "node-detail", "conversation"] and pw2["scopeBar"] == "outstanding", pw2

                # 9. Clicking a quick status control on Task / Detail updates task status cleanly.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-node-status-controls=\"work-task-blocked\"] [data-status-set=\"in_progress\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-node-status-controls=\"work-task-blocked\"] [data-status-set=\"in_progress\"]')?.classList.contains('active') || false",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] is True, "Task / Detail status pill did not update work-task-blocked to in_progress"

                assert not errs, f"Uncaught JS errors: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"##;
        let addr_url = format!("http://{}", u.addr);
        if let Some(out) = run_cdp_python_script(py, &[&addr_url]).await {
            assert!(
                out.status.success(),
                "CDP failed:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    u.end().await;
}

#[tokio::test]
async fn agent_manager_offline_503_and_online_store_scoping_cdp_e2e() {
    if !require_chrome_or_skip("agent_manager_offline_503_and_online_store_scoping_cdp_e2e") {
        return;
    }
    let (_tmp_b, db_b, store_b) = open_store("cdp_am_b.db");
    upsert_agent(&store_b, "b_lead", "lead", None, None, None);
    let u = Ui::start_cfg("cdp_am_default_offline.db", |mut c| {
        c.poll_ms = 15;
        c.with_store("store_b", &db_b).with_model_catalog(|_, _| {
            Ok(UiModelCatalog {
                models: vec![
                    serde_json::json!({"slug": "fast/m", "available": true, "status": "live"}),
                ],
                default_model: Some("fast/m".into()),
            })
        })
    })
    .await;

    let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory() as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                port = open(f"{udir}/DevToolsActivePort").read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                ws_url = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevToolsActivePort not ready"

        async def run():
            async with websockets.connect(ws_url) as ws:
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
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})

                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelectorAll('.w-win-tab').length",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] >= 4:
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Agents')?.click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"agent-manager\"] [data-am-create]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)

                # Case A: Offline default store shows explicit offline KPI + empty-state guidance (without duplicate offline-note banner when 0 agents) and surfaces 503 error banner.
                off = (await call("Runtime.evaluate", {
                    "expression": "(() => ({ sum: document.querySelector('[data-am-summary]')?.innerText || '', listTxt: document.querySelector('[data-am-list]')?.innerText || '', noteHidden: document.querySelector('[data-am-offline-note]')?.hidden }))()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "0/0 live" in off["sum"] and "no supervisor" in off["sum"] and "Start root imp" in off["listTxt"] and off["noteHidden"] is True, off

                await call("Runtime.evaluate", {
                    "expression": "(() => { const f = document.querySelector('[data-am-create]'); if (f && f.hidden) document.querySelector('[data-action=\"toggle-create-worker\"]')?.click(); })()",
                    "returnByValue": True,
                })
                for _ in range(20):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const f = document.querySelector('[data-am-create]'); return Boolean(f && !f.hidden); })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"create-worker\"]')?.click()",
                    "returnByValue": True,
                })
                ev_err = {}
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const b = document.querySelector('[data-am-error]'); return { hidden: b ? b.hidden : true, text: b?.textContent || '' }; })()",
                        "returnByValue": True,
                    })
                    ev_err = r["result"]["value"]
                    if not ev_err["hidden"] and "no live root imp supervisor" in ev_err["text"]:
                        break
                    await asyncio.sleep(0.15)
                assert not ev_err["hidden"] and "no live root imp supervisor" in ev_err["text"], ev_err

                # Case B: Target online store_b via [data-am-store], pick role+model, submit -> 202 into store_b ONLY.
                await call("Runtime.evaluate", {
                    "expression": "(() => { const f = document.querySelector('[data-am-create]'); const s = f.querySelector('[data-am-store]'); s.value = 'store_b'; s.dispatchEvent(new Event('change')); f.querySelector('[data-am-role]').value = 'reviewer'; f.querySelector('[data-am-create-model]').value = 'fast/m'; f.querySelector('[data-action=\"create-worker\"]').click(); })()",
                    "returnByValue": True,
                })
                ev_ok = {}
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Promise.all([fetch('/api/state').then(x=>x.json()), fetch('/api/state?stores=store_b').then(x=>x.json())]).then(([d, b]) => ({ errHidden: document.querySelector('[data-am-error]')?.hidden, defEv: (d.events || []).filter(e => e.kind === 'agent.spawn').length, defOtherEv: (d.events || []).filter(e => !(e.kind === 'node.put' && e.target === 'ui_tmux_state_default')).length, bEv: (b.events || []).filter(e => e.kind === 'agent.spawn').map(e => e.payload) }))",
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    ev_ok = r["result"]["value"]
                    if ev_ok["bEv"]:
                        break
                    await asyncio.sleep(0.15)
                assert ev_ok["errHidden"] is True and ev_ok["defEv"] == 0 and ev_ok["defOtherEv"] == 0, ev_ok
                assert ev_ok["bEv"] == [{
                    "principal": "worker1",
                    "role": "reviewer",
                    "model": "fast/m",
                    "keep_alive": True,
                    "tags": ["user_created", "standing"],
                }], ev_ok
                assert not errs, errs
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"##;
    let addr_url = format!("http://{}", u.addr);
    let Some(out) = run_cdp_python_script(py, &[&addr_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
