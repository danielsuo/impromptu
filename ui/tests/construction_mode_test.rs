//! Unit + Chrome CDP tests for default-on Construction Mode (`ui/components/construction.ts`),
//! keyed `data-build-key` reconciliation, 4-stage `shell -> skeleton -> controls -> live`
//! choreography in `view_spec.ts` & `stage.ts`, Settings/Command Palette toggles,
//! `[ui].construction_mode` config, and `prefersReducedMotion()` support.

use impromptu_host::{ContextToolExt, ContextTurnExt};
#[allow(dead_code)]
mod common;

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

