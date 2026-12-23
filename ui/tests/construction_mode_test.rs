//! Unit + Chrome CDP tests for default-on Construction Mode (`ui/components/construction.ts`),
//! keyed `data-build-key` reconciliation, 4-stage `shell -> skeleton -> controls -> live`
//! choreography in `view_spec.ts` & `stage.ts`, Settings/Command Palette toggles,
//! `[ui].construction_mode` config, and `prefersReducedMotion()` support.

use impromptu_turn::{ContextToolExt, ContextTurnExt};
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
    let construct_spec = ctx
        .turn_state()
        .tool_specs
        .iter()
        .find(|t| t["name"] == impromptu_ui::UI_CONSTRUCT_TOOL_NAME)
        .cloned()
        .expect("child agent must receive ui_construct tool even when [ui].enabled = false");
    assert_eq!(
        construct_spec["parameters"]["properties"]["controls"]["items"]["properties"]["door"]["enum"],
        json!(["read", "two_way", "one_way"]),
        "ui_construct controls door schema must expose canonical snake_case DoorClass"
    );
    let doors = ctx.tool_doors();
    assert_eq!(
        doors.get(impromptu_ui::UI_CONSTRUCT_TOOL_NAME),
        Some(&impromptu_turn::DoorClass::TwoWay)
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

    // POST /api/ui/construct accepts canonical snake_case `read | two_way | one_way` controls
    // and rejects kebab-case / invalid door strings fail-closed (OD-6(A)).
    let controls_ok = u
        .req(
            "POST",
            "/api/ui/construct",
            Some(
                &serde_json::json!({
                    "session_id": "sess-save-http",
                    "stage": "controls",
                    "title": "Saved Mentions",
                    "controls": [
                        { "id": "inspect", "label": "Inspect", "door": "read" },
                        { "id": "refresh", "label": "Refresh", "door": "two_way" },
                        { "id": "purge", "label": "Purge", "door": "one_way" }
                    ]
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(controls_ok["snapshot"]["controls"].as_array().unwrap().len(), 3);
    for bad_door in ["two-way", "one-way", "nope"] {
        let _ = u
            .req(
                "POST",
                "/api/ui/construct",
                Some(
                    &serde_json::json!({
                        "session_id": "sess-save-http",
                        "stage": "controls",
                        "controls": [{ "id": "bad", "label": "Bad", "door": bad_door }]
                    })
                    .to_string(),
                ),
                400,
            )
            .await;
    }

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

fn find_optional_node_bin() -> Option<String> {
    if let Ok(explicit) = std::env::var("NODE_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let ok = std::process::Command::new(trimmed)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "explicit NODE_BIN={trimmed} missing or not executable");
            return Some(trimmed.to_string());
        }
    }
    std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
        .then(|| "node".to_string())
}

#[tokio::test]
async fn ui_construct_progressive_stages_emit_valid_ui_document_and_apply_patch_streams() {
    use impromptu_ui::{validate_ui_document, MountMode, UiDocument, UiPatch, UI_CONSTRUCT_EVENT_KIND};

    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(&cfg_path, "[ui]\nconstruction_mode = true\n").unwrap();

    let (u, _db, store) = Ui::start_seeded(
        "cm_patches.db",
        |s, db| {
            seed_construction(s, db);
            let _ = s.node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some("task-103".into()),
                    tags: vec!["task".into()],
                    body: json!({ "title": "Verify Patch Stream", "status": "in_progress", "points": 8 }),
                    expected_version: None,
                },
            );
            let _ = s.node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some("task-104".into()),
                    tags: vec!["task".into()],
                    body: json!({ "title": "Measure KPI Sum", "status": "todo", "points": 4 }),
                    expected_version: None,
                },
            );
        },
        |c| c.with_config_path(&cfg_path),
    )
    .await;

    let live_view_spec = json!({
        "v": 1,
        "id": "progressive-tasks",
        "title": "Progressive Tasks",
        "layout": "stack",
        "sources": { "tasks": { "read": { "Nodes": { "tags": ["task"], "limit": 20 } } } },
        "actions": {
            "mark_task": {
                "label": "Mark Task",
                "door": "two_way",
                "capability": "store.write:node:task",
                "target": "store.tags.add",
                "args": { "id": "$arg.id", "tags": ["task"] }
            },
            "remove_task": {
                "label": "Remove Task",
                "door": "one_way",
                "capability": "store.delete:node:task",
                "target": "store.tags.remove",
                "args": { "id": "task-103", "tags": ["task"] },
                "confirm": {
                    "title": "Remove task?",
                    "summary": "Removes the task tag.",
                    "blast_radius": "1 task",
                    "confirm_label": "Remove",
                    "tone": "bad"
                }
            }
        },
        "atoms": [
            {
                "kind": "metric_chip",
                "id": "pts-sum",
                "label": "Total Points",
                "source": "tasks",
                "agg": "sum",
                "value_path": "$row.body.points",
                "unit": "pts",
                "explain": "Sum of story points from Store snapshot",
                "tone": "ok",
                "empty_label": "0 pts"
            },
            {
                "kind": "board",
                "id": "live-board",
                "source": "tasks",
                "row_key": "$row.id",
                "lane_path": "$row.body.status",
                "lanes": [
                    { "id": "todo", "label": "To Do" },
                    { "id": "in_progress", "label": "In Progress" }
                ],
                "card_title": "$row.body.title",
                "move_action": "mark_task",
                "empty_lane_label": "No tasks"
            },
            {
                "kind": "confirm_gate",
                "id": "live-gate",
                "action_id": "remove_task",
                "trigger_label": "Remove",
                "title": "Remove task?",
                "summary": "Removes the task tag.",
                "blast_radius": "1 task",
                "confirm_label": "Remove",
                "tone": "bad"
            }
        ]
    });

    let stages = [
        ("shell", json!({
            "session_id": "sess-prog",
            "stage": "shell",
            "title": "Progressive Tasks",
            "status_text": "Opening shell",
            "source_message_id": "msg-42"
        })),
        ("skeleton", json!({
            "session_id": "sess-prog",
            "stage": "skeleton",
            "regions": [
                { "id": "kpi", "kind": "kpi", "label": "Points" },
                { "id": "board", "kind": "board", "label": "Tasks" }
            ]
        })),
        ("controls", json!({
            "session_id": "sess-prog",
            "stage": "controls",
            "controls": [
                { "id": "mark", "label": "Mark", "door": "two_way" },
                { "id": "remove", "label": "Remove", "door": "one_way" }
            ]
        })),
        ("live", json!({
            "session_id": "sess-prog",
            "stage": "live",
            "view_spec": live_view_spec
        })),
    ];

    let mut stage_batches: Vec<Value> = Vec::new();
    let mut live_doc_val = Value::Null;
    for (expected_stage, req) in &stages {
        let resp = u
            .req("POST", "/api/ui/construct", Some(&req.to_string()), 200)
            .await;
        assert_eq!(resp["ok"], json!(true));
        assert_eq!(resp["session_id"], json!("sess-prog"));
        assert_eq!(resp["stage"], json!(*expected_stage));
        let doc: UiDocument = serde_json::from_value(resp["ui_document"].clone())
            .unwrap_or_else(|e| panic!("{expected_stage} ui_document decode: {e}"));
        validate_ui_document(&doc, MountMode::Widget)
            .unwrap_or_else(|e| panic!("{expected_stage} ui_document invalid: {e}"));
        let patches: Vec<UiPatch> = serde_json::from_value(resp["ui_patches"].clone())
            .unwrap_or_else(|e| panic!("{expected_stage} ui_patches decode: {e}"));
        assert!(
            matches!(patches.last(), Some(UiPatch::DocCommit)),
            "{expected_stage} must end in doc.commit, got {:?}",
            patches.last()
        );
        // Stored node + snapshot carry matching ui_document, ui_patches, and preserved legacy fields.
        let stored = store.node_get("sess-prog").unwrap().expect("stored node");
        assert_eq!(stored.body["stage"], json!(*expected_stage));
        assert_eq!(stored.body["source_message_id"], json!("msg-42"));
        assert_eq!(stored.body["ui_document"], resp["ui_document"]);
        assert_eq!(stored.body["ui_patches"], resp["ui_patches"]);
        assert_eq!(resp["snapshot"]["ui_document"], resp["ui_document"]);
        assert_eq!(resp["snapshot"]["ui_patches"], resp["ui_patches"]);
        if *expected_stage == "live" {
            assert_eq!(stored.body["view_spec"]["id"], json!("progressive-tasks"));
            assert_eq!(resp["saved_widget_kind"], json!("progressive-tasks"));
            assert!(resp["saved_path"].as_str().unwrap().ends_with("progressive-tasks.view.json"));
            live_doc_val = resp["ui_document"].clone();
        }
        stage_batches.push(resp["ui_patches"].clone());
    }

    // `GET /api/state` exposes `ui_constructions` with `ui_document` + `ui_patches` + `view_spec` + `saved_path`.
    let state = u.req("GET", "/api/state", None, 200).await;
    let entry = state["ui_constructions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "sess-prog")
        .expect("sess-prog in /api/state ui_constructions");
    assert_eq!(entry["body"]["stage"], json!("live"));
    assert_eq!(entry["body"]["ui_document"], live_doc_val);
    assert!(entry["body"]["saved_path"].as_str().is_some());

    // Transition to `error` emits valid error `ui_document` and `ui_patches` ending in `doc.error`.
    let err_resp = u
        .req(
            "POST",
            "/api/ui/construct",
            Some(
                &json!({
                    "session_id": "sess-prog",
                    "stage": "error",
                    "status_text": "Source schema\u{202E} mismatch\nretry"
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(err_resp["stage"], json!("error"));
    let err_doc: UiDocument = serde_json::from_value(err_resp["ui_document"].clone()).unwrap();
    validate_ui_document(&err_doc, MountMode::Widget).unwrap();
    let err_patches: Vec<UiPatch> = serde_json::from_value(err_resp["ui_patches"].clone()).unwrap();
    assert!(!err_patches.iter().any(|p| matches!(p, UiPatch::DocCommit)));
    match err_patches.last() {
        Some(UiPatch::DocError { code, message, .. }) => {
            assert_eq!(code, "E_CONSTRUCT_ERROR");
            assert_eq!(message, "Source schema mismatch retry");
        }
        other => panic!("expected trailing doc.error, got {other:?}"),
    }

    // Direct standalone `live` (skipping shell/skeleton/controls) works and emits self-contained patches.
    let direct_resp = u
        .req(
            "POST",
            "/api/ui/construct",
            Some(
                &json!({
                    "session_id": "sess-direct-live",
                    "stage": "live",
                    "title": "Direct Live",
                    "view_spec": live_view_spec
                })
                .to_string(),
            ),
            200,
        )
        .await;
    let direct_doc: UiDocument = serde_json::from_value(direct_resp["ui_document"].clone()).unwrap();
    validate_ui_document(&direct_doc, MountMode::Widget).unwrap();
    let direct_patches: Vec<UiPatch> = serde_json::from_value(direct_resp["ui_patches"].clone()).unwrap();
    assert!(matches!(direct_patches.first(), Some(UiPatch::DocInit { .. })));
    assert!(matches!(direct_patches.last(), Some(UiPatch::DocCommit)));

    // Every emitted `ui.construct` Store event (forwarded 1:1 as SSE `ui_construct`) carries `ui_document` + `ui_patches`.
    let construct_events: Vec<_> = store
        .events_since(0, Some(50))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == UI_CONSTRUCT_EVENT_KIND)
        .collect();
    assert_eq!(construct_events.len(), 6);
    for ev in &construct_events {
        assert!(ev.payload["ui_document"].is_object(), "missing ui_document on {ev:?}");
        assert!(
            ev.payload["ui_patches"].as_array().is_some_and(|a| !a.is_empty()),
            "missing ui_patches on {ev:?}"
        );
    }

    u.end().await;

    // Cross-language verification against real `ui/core/dist/mount.js` (`mountDocument` + `applyPatch`).
    let Some(node_bin) = find_optional_node_bin() else {
        eprintln!("skipping real mount.js applyPatch check (NODE_BIN / node not in PATH)");
        return;
    };
    let mount_js = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("core/dist/mount.js");
    if !mount_js.is_file() {
        eprintln!("skipping real mount.js applyPatch check ({} absent)", mount_js.display());
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let payload_path = tmp.path().join("stages.json");
    std::fs::write(
        &payload_path,
        serde_json::to_vec(&json!({
            "coreDist": mount_js.parent().unwrap().to_str().unwrap(),
            "stageBatches": stage_batches,
            "errorBatch": err_resp["ui_patches"],
            "directDoc": direct_resp["ui_document"],
            "directBatch": direct_resp["ui_patches"],
        }))
        .unwrap(),
    )
    .unwrap();

    let script = r#"
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const data = JSON.parse(readFileSync(process.argv[1], 'utf8'));
const imp = (f) => import(pathToFileURL(`${data.coreDist}/${f}`).href);
const { mountDocument } = await imp('mount.js');
const { createDispatcher } = await imp('dispatch.js');
const { FIRST_PARTY_MANIFEST } = await imp('doors.js');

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
  all() { const out = [this]; for (const c of this.children) out.push(...c.all()); return out; }
}
class Doc extends EventTarget {
  constructor() { super(); this.body = new El('body', this); }
  createElement(t) { return new El(t, this); }
}

const rows = [
  { id: 'task-103', body: { title: 'Verify Patch Stream', status: 'in_progress', points: 8 } },
  { id: 'task-104', body: { title: 'Measure KPI Sum', status: 'todo', points: 4 } },
];
const state = {
  query: () => ({ value: { items: rows, completeness: 'complete' }, peek: () => ({ items: rows, completeness: 'complete' }) }),
  mutate: async () => ({ ok: true }),
  local: (_s, _k, fb) => { let v = fb; return { get value() { return v; }, peek: () => v, set value(nx) { v = nx; } }; },
};

const makeHost = (scopeId) => {
  const doc = new Doc();
  const box = doc.body.appendChild(doc.createElement('div'));
  const ac = new AbortController();
  const m = mountDocument(
    box,
    { schemaVersion: 1, id: 'boot', root: { id: 'root', tag: 'imp-stack' } },
    { state, manifest: FIRST_PARTY_MANIFEST, scopeId, mode: 'widget', signal: ac.signal, dispatcher: createDispatcher() },
  );
  assert.equal(m.ok, true);
  return { m, ac };
};

// 1. Sequential shell -> skeleton -> controls -> live with 0 diagnostics & stale stage-* nodes pruned.
{
  const { m, ac } = makeHost('prog');
  for (let i = 0; i < data.stageBatches.length; i++) {
    const diags = m.applyPatch(data.stageBatches[i]);
    assert.deepEqual(diags, [], `stage[${i}] diagnostics: ${JSON.stringify(diags)}`);
  }
  const snap = m.snapshot();
  assert.equal(snap.id, 'sess-prog');
  const ids = snap.nodes.map((n) => n.id);
  assert.equal(ids.some((id) => id.startsWith('stage-')), false, `stale stage nodes leaked: ${ids}`);
  assert.equal(ids.includes('pts-sum') && ids.includes('live-board') && ids.includes('live-gate'), true);
  const els = m.root.all();
  assert.equal(els.some((e) => e.hasAttribute('data-skeleton')), false, 'doc.commit must clear skeleton');
  assert.equal(els.find((e) => e.getAttribute('data-node-id') === 'pts-sum').getAttribute('value'), '12');
  assert.equal(els.some((e) => e.tagName === 'IMP-CONFIRM-GATE'), false);

  // 2. Subsequent error stage prunes live nodes and surfaces the single doc.error diagnostic.
  const errDiags = m.applyPatch(data.errorBatch);
  assert.equal(errDiags.length, 1, JSON.stringify(errDiags));
  assert.equal(errDiags[0].message, 'Source schema mismatch retry');
  const errIds = m.snapshot().nodes.map((n) => n.id).sort();
  assert.deepEqual(errIds, ['root', 'stage-error']);
  ac.abort();
}

// 3. Direct standalone live works via both mountDocument() and applyPatch() with 0 diagnostics.
{
  const doc = new Doc();
  const box = doc.body.appendChild(doc.createElement('div'));
  const ac = new AbortController();
  const direct = mountDocument(box, data.directDoc, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'direct-doc', mode: 'widget', signal: ac.signal, dispatcher: createDispatcher() });
  assert.equal(direct.ok, true, JSON.stringify(direct.diagnostics));
  ac.abort();

  const h2 = makeHost('direct-patch');
  assert.deepEqual(h2.m.applyPatch(data.directBatch), []);
  assert.equal(h2.m.snapshot().id, 'sess-direct-live');
  h2.ac.abort();
}
console.log('UI_CONSTRUCT_PATCHES_OK');
"#;

    let out = std::process::Command::new(&node_bin)
        .args(["--input-type=module", "-e", script, payload_path.to_str().unwrap()])
        .output()
        .expect("run node applyPatch verification");
    assert!(
        out.status.success(),
        "applyPatch verification failed!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("UI_CONSTRUCT_PATCHES_OK"));
}


