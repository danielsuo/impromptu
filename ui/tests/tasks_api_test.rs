//! Integration tests for M1.4 Unified Tasks HTTP API (`ui/src/api_tasks.rs`),
//! Inbox sync, multi-store isolation, `>500` pagination/truncation, and live
//! Vim-style `Pulse` + `Tasks` cooperation (`specs/tasks.md` §10.1 M1.4).

#[allow(
    dead_code,
    unused_imports,
    clippy::await_holding_lock,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::unnecessary_unwrap
)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_core::{Context, Event, Input};
use impromptu_store::{Caller, CommitOp, NodePutReq};
use impromptu_tasks::{
    DecisionKind, TaskCreateReq, TaskDecideAction, TaskDecideReq, TaskEngine, TaskStatus, Tasks,
    TasksConfig, EVENT_PULSE_SIGNAL, PULSE_COLLECT_TASKS,
};
use serde_json::{json, Value};
use std::sync::Arc;

async fn http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    extra_hdrs: &[(&str, &str)],
    body: Option<&Value>,
    expect_status: u16,
) -> Value {
    let orig = format!("http://127.0.0.1:{}", addr.port());
    let mut hdrs: Vec<(&str, &str)> = vec![("Origin", &orig), ("Content-Type", "application/json")];
    hdrs.extend_from_slice(extra_hdrs);
    let body_str = body.map(|b| serde_json::to_string(b).unwrap());
    let r = raw_http(addr, method, path, &hdrs, body_str.as_deref()).await;
    assert_eq!(
        r.status, expect_status,
        "{method} {path} expected {expect_status}, got {}: {}",
        r.status, r.body()
    );
    serde_json::from_slice(&r.bytes).unwrap_or_else(|e| {
        panic!("{method} {path} invalid JSON ({e}): {}", r.body());
    })
}

#[tokio::test]
async fn tasks_http_crud_link_decide_inbox_sync_and_organize_round_trip() {
    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.tasks]
default_tab = "attention"
override_roles = ["role:lead"]

[plugins.tasks.badge]
preset = "needs_decision"
scope = "leaves"
include_proposals = true
include_owner_blocked = true
cap = 99

[plugins.tasks.organize]
mode = "propose_only"
min_cluster_size = 3
propose_threshold = 0.4
"#,
    )
    .unwrap();

    let (u, _db, store) = Ui::start_seeded(
        "tasks_crud_api.db",
        |s, _| {
            upsert_agent(s, "lead1", "lead", None, None, None);
            let human = Caller::human("alice").unwrap();
            let worker = Caller::agent("worker1").unwrap();
            // Seed origin message node and pending inbox input_request node.
            s.commit_as(
                &human,
                &[],
                &[CommitOp::PutNode {
                    id: Some("msg-origin-1".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "title": "Fix deploy script",
                        "text": "Please wire the new endpoint before shipping.",
                        "author": "human:alice",
                    }),
                }],
            )
            .unwrap();
            s.commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("inbox_input_task_1".into()),
                    tags: vec!["inbox".into()],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "kind": "input_request",
                        "inbox_kind": "input_request",
                        "request_id": "inbox_input_task_1",
                        "agent": "worker1",
                        "prompt": "Pick deployment target",
                        "input_schema": { "type": "string", "enum": ["staging", "prod"] },
                        "status": "pending",
                    }),
                }],
            )
            .unwrap();
        },
        move |mut c| {
            c.config_path = Some(cfg_path.clone());
            c
        },
    )
    .await;

    // 1. POST /api/tasks creates parent, prerequisite, and decision-linked child task.
    let parent = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "t-parent",
            "title": "Release checklist",
            "priority": 1,
            "tags": ["area:ui"],
        })),
        201,
    )
    .await;
    assert_eq!(parent["ok"], true);
    assert_eq!(parent["created"], true);
    assert_eq!(parent["task"]["id"], "t-parent");

    let prereq = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "t-prereq",
            "title": "Build artifacts",
            "status": "todo",
            "tags": ["area:ui"],
        })),
        201,
    )
    .await;
    assert_eq!(prereq["task"]["status"], "todo");

    let child_created = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "t-child",
            "title": "Ship release",
            "priority": 0,
            "parent_id": "t-parent",
            "depends_on": ["t-prereq"],
            "origins": ["msg-origin-1"],
            "tags": ["area:ui"],
        })),
        201,
    )
    .await;
    assert_eq!(child_created["task"]["status"], "todo");

    let child_opened = http_json(
        u.addr,
        "POST",
        "/api/tasks/t-child/decide",
        &[("x-impromptu-principal", "agent:worker1")],
        Some(&json!({
            "action": "open",
            "kind": "choice",
            "question": "Pick deployment target",
            "options": ["staging", "prod"],
            "resume_status": "in_progress",
            "inbox_id": "inbox_input_task_1"
        })),
        200,
    )
    .await;
    assert_eq!(child_opened["task"]["status"], "needs_decision");
    let dec_ship_id = child_opened["task"]["decision"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. GET /api/tasks/summary reflects configurable badge counts accurately.
    let sum = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(sum["ok"], true);
    assert_eq!(sum["preset"], "needs_decision");
    assert_eq!(sum["count"], 1);
    assert_eq!(sum["display"], "1");
    assert_eq!(sum["hidden"], false);
    assert_eq!(sum["needs_decision_count"], 1);
    assert_eq!(sum["open_count"], 2); // leaves: t-prereq + t-child (t-parent is container, not leaf)
    assert_eq!(sum["total"], 3);
    assert_eq!(sum["truncated"], false);
    // Legacy `default_tab = "attention"` normalizes to `"global"` (`specs/tasks.md` §5).
    assert_eq!(sum["default_tab"], "global");

    // Query overrides on /api/tasks/summary work without mutating config.toml.
    let sum_open_roots = http_json(
        u.addr,
        "GET",
        "/api/tasks/summary?preset=open&scope=roots",
        &[],
        None,
        200,
    )
    .await;
    assert_eq!(sum_open_roots["preset"], "open");
    assert_eq!(sum_open_roots["scope"], "roots");
    assert_eq!(sum_open_roots["count"], 2); // roots: t-parent + t-prereq

    // 3. GET /api/tasks and GET /api/tasks/{id} hydrate origins & prerequisites.
    let list_att = http_json(u.addr, "GET", "/api/tasks?view=attention", &[], None, 200).await;
    assert_eq!(list_att["ok"], true);
    let att_tasks = list_att["tasks"].as_array().unwrap();
    assert!(att_tasks.iter().any(|t| t["id"] == "t-child"));
    let child_row = att_tasks.iter().find(|t| t["id"] == "t-child").unwrap();
    assert_eq!(child_row["parent_id"], "t-parent");
    assert_eq!(child_row["origins"][0]["exists"], true);
    assert_eq!(child_row["origins"][0]["title"], "Fix deploy script");
    assert_eq!(child_row["prerequisites"][0]["id"], "t-prereq");
    assert_eq!(child_row["prerequisites"][0]["state"], "unresolved");

    let got_child = http_json(u.addr, "GET", "/api/tasks/t-child", &[], None, 200).await;
    assert_eq!(got_child["parent_id"], "t-parent");
    assert_eq!(got_child["readiness"]["ready"], false);
    assert_eq!(got_child["origins"][0]["id"], "msg-origin-1");

    // 4. Non-human caller cannot resolve decision linked to pending inbox prompt (403 before mutating task).
    let agent_decide = http_json(
        u.addr,
        "POST",
        "/api/tasks/t-child/decide",
        &[("x-impromptu-principal", "agent:worker1")],
        Some(&json!({
            "action": "resolve",
            "decision_id": dec_ship_id,
            "answer": "staging"
        })),
        403,
    )
    .await;
    assert_eq!(agent_decide["ok"], false);
    // Task must remain untouched in needs_decision.
    let still_nd = http_json(u.addr, "GET", "/api/tasks/t-child", &[], None, 200).await;
    assert_eq!(still_nd["task"]["status"], "needs_decision");

    // 5. Human resolve atomically resolves BOTH task decision AND linked Inbox input_request!
    let resolved = http_json(
        u.addr,
        "POST",
        "/api/tasks/t-child/decide",
        &[],
        Some(&json!({
            "action": "resolve",
            "decision_id": dec_ship_id,
            "answer": "staging"
        })),
        200,
    )
    .await;
    assert_eq!(resolved["ok"], true);
    assert_eq!(resolved["inbox_synced"], true);
    assert_eq!(resolved["inbox_item"]["status"], "responded");
    // t-prereq is still `todo`, so resolving the decision drops into `blocked` (`dependency`).
    assert_eq!(resolved["task"]["status"], "blocked");
    assert_eq!(resolved["task"]["blocked_kind"], "dependency");

    let inbox_node = store.node_get("inbox_input_task_1").unwrap().unwrap();
    assert_eq!(inbox_node.body["status"], "responded");
    assert_eq!(inbox_node.body["response"]["value"], "staging");

    // 6. PATCH /api/tasks/{id} CAS check & override_roles force gate.
    let bad_cas = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-prereq",
        &[],
        Some(&json!({
            "expected_version": 999,
            "status": "done"
        })),
        409,
    )
    .await;
    assert_eq!(bad_cas["ok"], false);

    // Worker cannot pass force=true (403); role:lead (configured in override_roles) CAN.
    let worker_force = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-child",
        &[("x-impromptu-principal", "agent:worker1")],
        Some(&json!({
            "status": "done",
            "force": true
        })),
        403,
    )
    .await;
    assert_eq!(worker_force["ok"], false);

    let lead_force = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-child",
        &[("x-impromptu-principal", "agent:lead1")],
        Some(&json!({
            "status": "done",
            "force": true
        })),
        200,
    )
    .await;
    assert_eq!(lead_force["task"]["status"], "done");

    // 7. POST /api/tasks/{id}/link removes depends_on and relates_to cleanly.
    let linked = http_json(
        u.addr,
        "POST",
        "/api/tasks/t-child/link",
        &[],
        Some(&json!({
            "remove_depends_on": ["t-prereq"],
            "add_relates_to": ["t-prereq"]
        })),
        200,
    )
    .await;
    assert_eq!(linked["ok"], true);
    assert!(linked["dag_epoch"].as_u64().unwrap() >= 1);

    // 8. POST /api/tasks/organize clusters 3 standalone leaves into a proposal and dismisses it.
    for (idx, title) in [
        ("c1", "Auth token refresh"),
        ("c2", "Auth token expiry"),
        ("c3", "Auth token storage"),
    ] {
        http_json(
            u.addr,
            "POST",
            "/api/tasks",
            &[],
            Some(&json!({
                "id": idx,
                "title": title,
                "tags": ["area:auth"],
            })),
            201,
        )
        .await;
    }
    let org_dry = http_json(
        u.addr,
        "POST",
        "/api/tasks/organize",
        &[],
        Some(&json!({ "action": "run", "dry_run": true })),
        200,
    )
    .await;
    assert_eq!(org_dry["dry_run"], true);
    assert!(!org_dry["clusters"].as_array().unwrap().is_empty());

    let org_run = http_json(
        u.addr,
        "POST",
        "/api/tasks/organize",
        &[],
        Some(&json!({ "action": "run", "dry_run": false })),
        200,
    )
    .await;
    let pid = org_run["created_proposals"][0].as_str().unwrap().to_string();
    let dismiss = http_json(
        u.addr,
        "POST",
        "/api/tasks/organize",
        &[],
        Some(&json!({ "action": "dismiss", "proposal_id": pid })),
        200,
    )
    .await;
    assert_eq!(dismiss["dismissed_proposal_id"], pid);

    u.end().await;
}

#[tokio::test]
async fn tasks_http_edge_cases_idempotency_multistore_deleted_refs_500_cap_and_disabled() {
    let (_tmp_b, db_b, store_b) = open_store("tasks_secondary.db");
    let (u, _db, store) = Ui::start_seeded(
        "tasks_primary.db",
        |_, _| {},
        move |mut c| {
            c.poll_ms = 15;
            c.with_store("store_b", &db_b)
        },
    )
    .await;

    // 1. client_op_id idempotency replay & mismatch conflict.
    let c1 = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "idem-1",
            "title": "Idempotent Task",
            "client_op_id": "op-tasks-create-1"
        })),
        201,
    )
    .await;
    assert_eq!(c1["task"]["id"], "idem-1");

    let c1_replay = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "idem-1",
            "title": "Idempotent Task",
            "client_op_id": "op-tasks-create-1"
        })),
        200,
    )
    .await;
    assert_eq!(c1_replay["deduped"], true);
    assert_eq!(c1_replay["task"]["id"], "idem-1");

    let c1_mismatch = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "idem-1",
            "title": "Different Title",
            "client_op_id": "op-tasks-create-1"
        })),
        409,
    )
    .await;
    assert_eq!(c1_mismatch["code"], "E_IDEMPOTENCY_MISMATCH");

    // 2. Multi-store isolation + unknown store 404 + conflicting store/store_id 400.
    let sb_create = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "store_id": "store_b",
            "id": "sb-task-1",
            "title": "Secondary store task"
        })),
        201,
    )
    .await;
    assert_eq!(sb_create["store_id"], "store_b");
    assert!(store_b.node_get("sb-task-1").unwrap().is_some());
    assert!(store.node_get("sb-task-1").unwrap().is_none());

    let sb_list = http_json(u.addr, "GET", "/api/tasks?store_id=store_b", &[], None, 200).await;
    assert_eq!(sb_list["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(sb_list["tasks"][0]["id"], "sb-task-1");

    http_json(u.addr, "GET", "/api/tasks?store_id=missing_store", &[], None, 404).await;
    http_json(
        u.addr,
        "GET",
        "/api/tasks?store_id=store_b&store=default",
        &[],
        None,
        400,
    )
    .await;

    // 3. Untrusted provenance is forbidden from mutating tasks.
    http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[("x-impromptu-provenance", "untrusted_data")],
        Some(&json!({ "title": "Should fail" })),
        403,
    )
    .await;

    // 4. Deleted derived_from origin message & deleted depends_on prerequisite degrade gracefully.
    let human = Caller::human("alice").unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-gone".into()),
                tags: vec!["message".into()],
                body: json!({ "text": "Original prompt" }),
                expected_version: None,
            },
        )
        .unwrap();
    http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({ "id": "dep-gone", "title": "Temp prereq" })),
        201,
    )
    .await;
    http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "survivor",
            "title": "Survivor task",
            "origins": ["msg-gone"],
            "depends_on": ["dep-gone"],
        })),
        201,
    )
    .await;
    store.node_delete(&human, "msg-gone", None).unwrap();
    store.node_delete(&human, "dep-gone", None).unwrap();

    let got_surv = http_json(u.addr, "GET", "/api/tasks/survivor", &[], None, 200).await;
    assert_eq!(got_surv["origins"][0]["exists"], false);
    assert!(got_surv["origins"][0]["stub"].as_str().is_some());
    assert_eq!(got_surv["prerequisites"][0]["exists"], false);
    assert_eq!(got_surv["prerequisites"][0]["state"], "missing");

    // 5. >500 tasks pagination & /api/tasks/summary exact counts + scan_limit truncation flag.
    let mut ops = Vec::new();
    for i in 0..520 {
        ops.push(CommitOp::PutNode {
            id: Some(format!("bulk-{i:04}")),
            tags: vec!["task".into(), "status:todo".into()],
            owner: "human:alice".into(),
            body: json!({
                "title": format!("Bulk {i}"),
                "status": "todo",
                "priority": 2,
            }),
        });
    }
    for chunk in ops.chunks(200) {
        store.commit_as(&human, &[], chunk).unwrap();
    }

    let sum_520 = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(sum_520["total"], 522); // 520 bulk + idem-1 + survivor
    assert_eq!(sum_520["open_count"], 522);
    assert_eq!(sum_520["truncated"], false);

    let sum_trunc = http_json(
        u.addr,
        "GET",
        "/api/tasks/summary?scan_limit=100",
        &[],
        None,
        200,
    )
    .await;
    assert_eq!(sum_trunc["truncated"], true);

    // Cursor pagination over >500 tasks returns disjoint pages covering all 522 tasks.
    let p1 = http_json(u.addr, "GET", "/api/tasks?view=all&limit=300", &[], None, 200).await;
    assert_eq!(p1["total"], 522);
    assert_eq!(p1["tasks"].as_array().unwrap().len(), 300);
    let cts = p1["next_cursor_ts"].as_i64().unwrap();
    let cid = p1["next_cursor_id"].as_str().unwrap();
    let p2 = http_json(
        u.addr,
        "GET",
        &format!("/api/tasks?view=all&limit=300&cursor_ts={cts}&cursor_id={cid}"),
        &[],
        None,
        200,
    )
    .await;
    assert_eq!(p2["tasks"].as_array().unwrap().len(), 222);

    u.end().await;

    // 6. Disabled [plugins.tasks].enabled = false returns 200 hidden summary (M2.1 contract) and 404 on /api/tasks*.
    let tmp_dis = tempfile::tempdir().unwrap();
    let cfg_dis = tmp_dis.path().join("config.toml");
    std::fs::write(&cfg_dis, "[plugins.tasks]\nenabled = false\n").unwrap();
    let (u_dis, _db_dis, _) = Ui::start_seeded(
        "tasks_disabled.db",
        |_, _| {},
        move |mut c| {
            c.config_path = Some(cfg_dis.clone());
            c
        },
    )
    .await;
    let dis_sum = http_json(u_dis.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(dis_sum["hidden"], true);
    assert_eq!(dis_sum["count"], 0);
    http_json(u_dis.addr, "GET", "/api/tasks", &[], None, 404).await;
    http_json(
        u_dis.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({ "title": "Nope" })),
        404,
    )
    .await;
    u_dis.end().await;
}

#[tokio::test]
async fn tasks_and_pulse_live_vim_style_cooperation() {
    let (_tmp, _path, store) = open_store("tasks_pulse_live.db");
    let store = Arc::new(store);
    let human = Caller::human("alice").unwrap();
    let eng = TaskEngine::new(Arc::clone(&store));

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("tp-0".into()),
            title: "Urgent gate".into(),
            priority: Some(0),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let d0_id = eng
        .decide(
            &human,
            TaskDecideReq {
                store: None,
                task_id: "tp-0".into(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Approval),
                question: Some("Ship now?".into()),
                options: vec!["yes".into()],
                decision_id: None,
                answer: None,
                resume_status: Some(TaskStatus::InProgress),
                inbox_id: None,
                expected_version: None,
                ..Default::default()
            },
        )
        .unwrap()
        .task
        .decision
        .unwrap()
        .id;

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("tp-1".into()),
            title: "Normal choice".into(),
            priority: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    let d1_id = eng
        .decide(
            &human,
            TaskDecideReq {
                store: None,
                task_id: "tp-1".into(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Choice),
                question: Some("Which icon?".into()),
                options: vec![],
                decision_id: None,
                answer: None,
                resume_status: Some(TaskStatus::Todo),
                inbox_id: None,
                expected_version: None,
                ..Default::default()
            },
        )
        .unwrap()
        .task
        .decision
        .unwrap()
        .id;

    // With `with_pulse(false)`, `Tasks` registers no `pulse.collect.tasks` callback.
    let tasks_disabled =
        Tasks::with_store(Arc::clone(&store), human.clone(), TasksConfig::default())
            .with_pulse(false);
    let mut ctx_disabled = Context::new();
    ctx_disabled.install(&tasks_disabled).unwrap();
    assert!(!ctx_disabled
        .funcs
        .iter()
        .any(|f| f.name == PULSE_COLLECT_TASKS));

    // With `with_pulse(true)`, `Tasks` exposes `pulse.collect.tasks` with zero `impromptu_pulse` crate dep.
    let tasks = Tasks::with_store(Arc::clone(&store), human, TasksConfig::default()).with_pulse(true);
    let mut ctx = Context::new();
    ctx.install(&tasks).unwrap();
    let ctx_arc = Arc::new(ctx.clone());

    // 1. `pulse.collect.tasks` is registered with `DoorClass::Read` and collects urgent + digest items.
    let collect_fn = ctx
        .funcs
        .iter()
        .find(|f| f.name == PULSE_COLLECT_TASKS)
        .expect("pulse.collect.tasks Func should be registered");
    assert_eq!(collect_fn.meta.get("door").and_then(Value::as_str), Some("read"));
    let c_out = collect_fn
        .invoke(
            Input::new(
                PULSE_COLLECT_TASKS,
                Event::new(PULSE_COLLECT_TASKS, json!({ "since_ms": 0 })),
                1,
            )
            .with_ctx(Arc::clone(&ctx_arc)),
            None,
        )
        .await
        .unwrap();
    let items = c_out.value["items"].as_array().unwrap();
    assert!(items.iter().any(|i| {
        i["tier"] == "urgent"
            && i["dedup_key"]
                .as_str()
                .is_some_and(|k| k.starts_with(&format!("decision:tp-0:{d0_id}:")))
    }));
    assert!(items.iter().any(|i| {
        i["tier"] == "digest"
            && i["dedup_key"]
                .as_str()
                .is_some_and(|k| k.starts_with(&format!("decision:tp-1:{d1_id}:")))
    }));

    // 2. Passive `pulse.signal` event builder emits `pulse.signal` with matching dedup_key and tier.
    let sig_ev = impromptu_tasks::decision_pulse_signal_for_node(
        &store.node_get("tp-0").unwrap().unwrap(),
        3_000,
    )
    .unwrap();
    assert_eq!(sig_ev.kind, EVENT_PULSE_SIGNAL);
    assert_eq!(sig_ev.payload["source"], "tasks");
    assert_eq!(sig_ev.payload["tier"], "urgent");
    assert!(sig_ev.payload["dedup_key"]
        .as_str()
        .is_some_and(|k| k.starts_with(&format!("decision:tp-0:{d0_id}:"))));
}

#[tokio::test]
async fn tasks_api_config_policy_keys_and_tag_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    // P1-1: `[plugins.tasks]` contains standard `PLUGIN_POLICY_KEYS` + `[plugins.tasks.badge]`.
    std::fs::write(
        &cfg_path,
        r#"[plugins.tasks]
enabled = true
grant_manifest = true
allow_in_subagent = true
tables_allow = ["*"]
read_tables = ["nodes"]
write_tables = ["nodes"]
source = "builtin"
rev = "1"

[plugins.tasks.badge]
scope = "leaves"
"#,
    )
    .unwrap();
    let (u, _db, _store) = Ui::start_seeded(
        "tasks_policy_tag_page.db",
        |_, _| {},
        move |mut c| {
            c.config_path = Some(cfg_path.clone());
            c
        },
    )
    .await;

    // P1-1: Summary & POST/PATCH/link/organize all succeed instead of 500ing on PLUGIN_POLICY_KEYS.
    let sum_val = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(sum_val["ok"], true);
    assert_eq!(sum_val["scope"], "leaves");

    // P2-1: scan_limit=0 -> 400.
    let _ = http_json(u.addr, "GET", "/api/tasks/summary?scan_limit=0", &[], None, 400).await;

    // P1-2: Create 2 older `area:alpha` tasks and 2 newer `area:beta` tasks, then paginate `?tag=area:alpha`.
    for (id, title, tag) in [
        ("tag-a1", "Alpha 1", "area:alpha"),
        ("tag-a2", "Alpha 2", "area:alpha"),
        ("tag-b1", "Beta 1", "area:beta"),
        ("tag-b2", "Beta 2", "area:beta"),
    ] {
        let _ = http_json(
            u.addr,
            "POST",
            "/api/tasks",
            &[],
            Some(&json!({ "id": id, "title": title, "tags": [tag] })),
            201,
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    let page_l2 = http_json(
        u.addr,
        "GET",
        "/api/tasks?tag=area:alpha&limit=2",
        &[],
        None,
        200,
    )
    .await;
    assert_eq!(page_l2["total"], 2);
    assert_eq!(page_l2["tasks"].as_array().unwrap().len(), 2);
    assert!(page_l2["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["tags"].as_array().unwrap().iter().any(|x| x == "area:alpha")));

    let page1 = http_json(
        u.addr,
        "GET",
        "/api/tasks?tag=area:alpha&limit=1",
        &[],
        None,
        200,
    )
    .await;
    assert_eq!(page1["total"], 2);
    assert_eq!(page1["tasks"].as_array().unwrap().len(), 1);
    let cts = page1["next_cursor_ts"].as_i64().unwrap();
    let cid = page1["next_cursor_id"].as_str().unwrap();
    let page2 = http_json(
        u.addr,
        "GET",
        &format!("/api/tasks?tag=area:alpha&limit=1&cursor_ts={cts}&cursor_id={cid}"),
        &[],
        None,
        200,
    )
    .await;
    assert_eq!(page2["total"], 2);
    assert_eq!(page2["tasks"].as_array().unwrap().len(), 1);
    assert_ne!(page1["tasks"][0]["id"], page2["tasks"][0]["id"]);
}

#[tokio::test]
async fn tasks_api_decide_schema_validation_race_and_proposal_resolve() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"[plugins.tasks]
enabled = true

[plugins.tasks.organize]
mode = "propose_only"
min_cluster_size = 2
propose_threshold = 0.2
"#,
    )
    .unwrap();

    let (u, _db, store) = Ui::start_seeded(
        "tasks_decide_proposal.db",
        |s, _| {
            let worker = Caller::agent("worker-1").unwrap();
            s.commit_as(
                &worker,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("inb-enum-1".into()),
                        tags: vec!["inbox".into()],
                        owner: "agent:worker-1".into(),
                        body: json!({
                            "kind": "input_request",
                            "status": "pending",
                            "title": "Pick deploy target",
                            "input_schema": { "type": "string", "enum": ["prod", "staging"] }
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("inb-race-1".into()),
                        tags: vec!["inbox".into()],
                        owner: "agent:worker-1".into(),
                        body: json!({
                            "kind": "input_request",
                            "status": "responded",
                            "title": "Already answered in inbox",
                            "response": { "value": "yes", "text": "yes" }
                        }),
                    },
                ],
            )
            .unwrap();
        },
        move |mut c| {
            c.config_path = Some(cfg_path.clone());
            c
        },
    )
    .await;

    let _ = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({ "id": "td-schema", "title": "Schema task" })),
        201,
    )
    .await;
    let _ = http_json(
        u.addr,
        "POST",
        "/api/tasks/td-schema/decide",
        &[],
        Some(&json!({
            "action": "open",
            "kind": "choice",
            "question": "Pick target",
            "options": ["prod", "staging"],
            "inbox_id": "inb-enum-1"
        })),
        200,
    )
    .await;

    // P1-3(a): Invalid schema answer returns 400 and leaves task `needs_decision` + inbox `pending`.
    let _ = http_json(
        u.addr,
        "POST",
        "/api/tasks/td-schema/decide",
        &[],
        Some(&json!({
            "action": "resolve",
            "answer": "invalid-choice",
            "client_op_id": "op-bad-schema"
        })),
        400,
    )
    .await;
    let t_after_bad = http_json(u.addr, "GET", "/api/tasks/td-schema", &[], None, 200).await;
    assert_eq!(t_after_bad["task"]["status"], "needs_decision");
    assert_eq!(
        store.node_get("inb-enum-1").unwrap().unwrap().body["status"],
        "pending"
    );

    // Valid answer resolves both task and inbox item cleanly.
    let v_ok = http_json(
        u.addr,
        "POST",
        "/api/tasks/td-schema/decide",
        &[],
        Some(&json!({
            "action": "resolve",
            "answer": "prod",
            "resume_status": "in_progress",
            "client_op_id": "op-good-schema"
        })),
        200,
    )
    .await;
    assert_eq!(v_ok["task"]["status"], "in_progress");
    assert_eq!(v_ok["inbox_synced"], true);
    assert_eq!(v_ok["inbox_item"]["id"], "inb-enum-1");
    assert_eq!(v_ok["inbox_item"]["status"], "responded");

    // P1-3(b): If linked inbox item was already responded via `/api/inbox/{id}/respond`,
    // `POST /api/tasks/{id}/decide` succeeds with `200`, `inbox_synced: false`, and refreshed `inbox_item`.
    let _ = http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({ "id": "td-race", "title": "Race task" })),
        201,
    )
    .await;
    let _ = http_json(
        u.addr,
        "POST",
        "/api/tasks/td-race/decide",
        &[],
        Some(&json!({
            "action": "open",
            "kind": "choice",
            "question": "Proceed?",
            "options": ["yes", "no"],
            "inbox_id": "inb-race-1"
        })),
        200,
    )
    .await;
    let v_r2 = http_json(
        u.addr,
        "POST",
        "/api/tasks/td-race/decide",
        &[],
        Some(&json!({
            "action": "resolve",
            "answer": "yes",
            "resume_status": "todo"
        })),
        200,
    )
    .await;
    assert_eq!(v_r2["task"]["status"], "todo");
    assert_eq!(v_r2["inbox_synced"], false);
    assert_eq!(v_r2["inbox_item"]["status"], "responded");

    // P1-6 + P2-2: `POST /api/tasks/proposals/{id}/resolve` accept, idempotent replay, and repeat 409.
    for (id, title) in [("org-1", "Cluster A"), ("org-2", "Cluster B")] {
        let _ = http_json(
            u.addr,
            "POST",
            "/api/tasks",
            &[],
            Some(&json!({ "id": id, "title": title, "tags": ["area:cluster"] })),
            201,
        )
        .await;
    }
    let v_org = http_json(
        u.addr,
        "POST",
        "/api/tasks/organize",
        &[],
        Some(&json!({ "action": "run" })),
        200,
    )
    .await;
    let pid = v_org["created_proposals"][0].as_str().unwrap().to_string();

    let v_stale = http_json(
        u.addr,
        "POST",
        &format!("/api/tasks/proposals/{pid}/resolve"),
        &[],
        Some(&json!({
            "action": "accept",
            "expected_version": 999,
            "client_op_id": "op-prop-stale"
        })),
        409,
    )
    .await;
    assert!(
        v_stale["error"].as_str().unwrap_or("").contains("CAS version conflict"),
        "expected CAS conflict error, got {v_stale}"
    );
    let v_stale_op = http_json(u.addr, "GET", "/api/ops/op-prop-stale", &[], None, 200).await;
    assert_eq!(v_stale_op["status"], "rejected");
    assert_eq!(v_stale_op["outcome"]["code"], "E_CAS_CONFLICT");

    let v_acc = http_json(
        u.addr,
        "POST",
        &format!("/api/tasks/proposals/{pid}/resolve"),
        &[],
        Some(&json!({
            "action": "accept",
            "title": "Accepted Cluster",
            "expected_version": 1,
            "client_op_id": "op-prop-accept"
        })),
        200,
    )
    .await;
    assert_eq!(v_acc["proposal_id"], pid);
    assert_eq!(v_acc["created_containers"].as_array().unwrap().len(), 1);

    let v_rep = http_json(
        u.addr,
        "POST",
        &format!("/api/tasks/proposals/{pid}/resolve"),
        &[],
        Some(&json!({
            "action": "accept",
            "title": "Accepted Cluster",
            "expected_version": 1,
            "client_op_id": "op-prop-accept"
        })),
        200,
    )
    .await;
    assert_eq!(v_rep["deduped"], true);
    assert_eq!(v_rep["client_op_id"], "op-prop-accept");
    assert_eq!(v_rep["proposal_id"], pid);
    assert_eq!(v_rep["created_containers"], v_acc["created_containers"]);

    let _ = http_json(
        u.addr,
        "POST",
        &format!("/api/tasks/proposals/{pid}/resolve"),
        &[],
        Some(&json!({ "action": "accept" })),
        409,
    )
    .await;
}

#[tokio::test]
async fn patch_task_terminal_resolutions_close_to_done_clear_waits_and_surface_in_done() {
    let (u, _db, store) = Ui::start_seeded(
        "tasks_terminal_resolution_api.db",
        |s, _| {
            impromptu_swarm::configure_swarm_store(s);
            let human = Caller::human("alice").unwrap();
            let wait_tag = impromptu_swarm::WaitTarget::parse("human:alice").unwrap().to_tag();
            s.node_put(
                &human,
                NodePutReq {
                    id: Some("t-new".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    body: json!({ "title": "Replacement", "status": "todo" }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.node_put(
                &human,
                NodePutReq {
                    id: Some("t-sup".into()),
                    tags: vec![
                        "task".into(),
                        "status:blocked".into(),
                        "parked".into(),
                        "circuit-open".into(),
                        wait_tag.clone(),
                        impromptu_swarm::AttentionReason::Decision.to_tag(),
                    ],
                    body: json!({
                        "title": "Old draft",
                        "status": "blocked",
                        "blocked_kind": "owner",
                        "parked_reason": "conflict",
                        "parked_stage": "submit",
                        "circuit_open": true,
                        "pending_cl": "cl/6101",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.node_put(
                &human,
                NodePutReq {
                    id: Some("t-ship".into()),
                    tags: vec!["task".into(), "status:blocked".into(), wait_tag],
                    body: json!({
                        "title": "Already landed",
                        "status": "blocked",
                        "blocked_kind": "owner",
                        "pending_cl": "cl/6102",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.node_put(
                &human,
                NodePutReq {
                    id: Some("t-wrap".into()),
                    tags: vec!["task".into(), "status:archived".into(), "superseded".into()],
                    body: json!({
                        "title": "Archived wrapper",
                        "status": "archived",
                        "resolution": "superseded",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        },
        |cfg| cfg,
    )
    .await;

    let before = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(before["blocked_count"], 1);
    assert_eq!(before["attention_count"], 2);

    // Reject parking in status:blocked with a terminal resolution.
    let _ = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-sup",
        &[],
        Some(&json!({ "status": "blocked", "resolution": "superseded" })),
        400,
    )
    .await;

    // PATCH with resolution=superseded + superseded_by (no status) transitions directly to done.
    let sup = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-sup",
        &[],
        Some(&json!({ "resolution": "superseded", "superseded_by": "t-new" })),
        200,
    )
    .await;
    assert_eq!(sup["task"]["status"], "done");
    assert_eq!(sup["task"]["resolution"], "superseded");
    assert_eq!(sup["task"]["superseded_by"], "t-new");
    assert_eq!(sup["task"]["waiting_on"], json!([]));
    let sup_node = store.node_get("t-sup").unwrap().unwrap();
    assert!(sup_node.has_tag("status:done") && sup_node.has_tag("superseded"));
    assert!(!sup_node.has_tag("parked") && !sup_node.has_tag("circuit-open"));
    assert!(impromptu_swarm::collect_waiting_tags(&sup_node.tags).is_empty());
    assert!(!sup_node.tags.iter().any(|t| impromptu_swarm::is_attention_tag(t)));
    assert_eq!(
        store
            .edge_list_kind(
                Some("t-sup"),
                Some("node:t-new"),
                Some(impromptu_tasks::EDGE_KIND_SUPERSEDED_BY),
            )
            .unwrap()
            .len(),
        1
    );
    assert!(store
        .events_since(0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == impromptu_swarm::EVENT_WAIT_RESOLVED
            && (e.target == "t-sup" || e.payload["node_id"] == json!("t-sup"))));

    // PATCH with resolution=already_shipped transitions directly to done and clears waits.
    let ship = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-ship",
        &[],
        Some(&json!({ "resolution": "already_shipped" })),
        200,
    )
    .await;
    assert_eq!(ship["task"]["status"], "done");
    assert_eq!(ship["task"]["resolution"], "already_shipped");
    assert_eq!(ship["task"]["waiting_on"], json!([]));

    let after = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(after["blocked_count"], 0);
    assert_eq!(after["attention_count"], 0);
    assert_eq!(after["stage_counts"]["done"], 2);
    assert_eq!(after["done_30m_count"], 0);
    assert_eq!(after["done_24h_count"], 0);

    let done = http_json(u.addr, "GET", "/api/tasks?status=done", &[], None, 200).await;
    let done_ids: Vec<&str> = done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(done_ids.contains(&"t-sup") && done_ids.contains(&"t-ship"), "{done_ids:?}");

    let all = http_json(u.addr, "GET", "/api/tasks?view=all&include_archived=true", &[], None, 200).await;
    let all_ids: Vec<&str> = all["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(all_ids.contains(&"t-sup") && !all_ids.contains(&"t-wrap"), "{all_ids:?}");

    let got = http_json(u.addr, "GET", "/api/tasks/t-sup", &[], None, 200).await;
    assert_eq!(got["task"]["superseded_by"], "t-new");
    assert_eq!(got["task"]["resolution"], "superseded");
    u.end().await;
}

#[tokio::test]
async fn tasks_api_needs_you_noise_rule_defer_merge_train_done_and_explore_workstreams() {
    use impromptu_swarm::{set_waiting_on_typed, SetWaitingOnReq};
    use impromptu_tasks::now_unix_ms;

    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.tasks]
default_tab = "global"

[plugins.tasks.badge]
preset = "needs_you"

[plugins.tasks.sla]
in_progress_ms = 1800000
in_review_ms = 1800000
approved_ms = 900000
external_ms = 0
peel_threshold = 2
default_defer_ms = 3600000
"#,
    )
    .unwrap();

    let now = now_unix_ms();
    let (u, _db, store) = Ui::start_seeded(
        "tasks_projection_api.db",
        |s, _| {
            let lead = Caller::agent("lead").unwrap();
            let put_task = |id: &str, tags: Vec<&str>, body: Value| {
                s.commit_as(&lead, &[], &[CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: tags.into_iter().map(String::from).collect(),
                    owner: "agent:lead".to_string(),
                    body,
                }])
                .unwrap();
            };
            // Container + nested subtasks (subtask_of, child_of, depends_on, inverted blocks)
            put_task("ws-root", vec!["task", "task:container", "status:in_progress", "area:ui"], json!({
                "title": "Tasks Navigation", "status": "in_progress", "priority": 1, "updated_at_ms": now
            }));
            put_task("t-dec", vec!["task", "status:in_progress", "area:ui"], json!({
                "title": "Pick layout", "status": "in_progress", "priority": 1,
                "pending_change": "chg-10", "updated_at_ms": now, "stage_entered_ms": now
            }));
            put_task("t-rev-human", vec!["task", "status:in_review", "area:ui"], json!({
                "title": "Sign off UX", "status": "in_review", "priority": 1,
                "pending_change": "chg-11", "diff_stat": { "additions": 42, "deletions": 7, "files": 2 },
                "updated_at_ms": now, "stage_entered_ms": now
            }));
            put_task("t-app-1", vec!["task", "status:approved", "area:store"], json!({
                "title": "Approved batch member", "status": "approved", "priority": 1,
                "pending_change": "chg-12", "updated_at_ms": now, "stage_entered_ms": now
            }));
            put_task("t-app-2", vec!["task", "status:approved", "area:store"], json!({
                "title": "Approved queued", "status": "approved", "priority": 2,
                "updated_at_ms": now, "stage_entered_ms": now
            }));
            // Triage intake task (viewer wait)
            put_task("t-triage", vec!["task", "status:todo", "triage", "origin:external"], json!({
                "title": "External issue", "status": "todo", "priority": 2,
                "file_scopes": ["plugins/mobile/src/lib.rs"], "updated_at_ms": now
            }));
            // Stalled: conflict-peeled + idle-past-SLA autonomous wait
            put_task("t-peeled", vec!["task", "status:in_progress"], json!({
                "title": "Peeled patch", "status": "in_progress", "priority": 2,
                "peel_count": 2, "conflict_files": ["ui/src/api.rs"], "updated_at_ms": now
            }));
            put_task("t-idle", vec!["task", "status:in_review"], json!({
                "title": "Idle agent review", "status": "in_review", "priority": 2,
                "updated_at_ms": now - 2_400_000, "stage_entered_ms": now - 2_400_000
            }));
            // Noise-rule exclusions: fresh agent/role/merge-train, other human, parked, dep-blocked, healthy external
            put_task("t-auto-rev", vec!["task", "status:in_review"], json!({
                "title": "Fresh agent review", "status": "in_review", "priority": 1, "updated_at_ms": now
            }));
            put_task("t-other-human", vec!["task", "status:in_progress"], json!({
                "title": "Waiting on Bob", "status": "in_progress", "priority": 1, "updated_at_ms": now - 3_600_000
            }));
            put_task("t-parked", vec!["task", "status:blocked", "parked", "circuit-open"], json!({
                "title": "Parked", "status": "blocked", "blocked_kind": "parked", "updated_at_ms": now
            }));
            put_task("t-dep-blk", vec!["task", "status:blocked"], json!({
                "title": "Waiting on prereq", "status": "blocked", "blocked_kind": "dependency", "updated_at_ms": now
            }));
            put_task("t-ext-ok", vec!["task", "status:in_progress"], json!({
                "title": "Healthy CI wait", "status": "in_progress", "updated_at_ms": now - 3_600_000
            }));
            // Done windows: 10m ago (30m + 24h), 3h ago (24h only), 3d ago (older)
            put_task("t-done-30m", vec!["task", "status:done"], json!({
                "title": "Done 10m", "status": "done", "completed_at_ms": now - 600_000
            }));
            put_task("t-done-24h", vec!["task", "status:done"], json!({
                "title": "Done 3h", "status": "done", "completed_at_ms": now - 10_800_000
            }));
            put_task("t-done-old", vec!["task", "status:done"], json!({
                "title": "Done 3d", "status": "done", "completed_at_ms": now - 3 * 86_400_000
            }));
            // Thread cluster (2 ungrouped tasks sharing origin_thread_id)
            s.commit_as(&lead, &[], &[CommitOp::PutNode {
                id: Some("msg-th-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Thread cluster summary", "channel": "main", "author": "human:owner" }),
            }]).unwrap();
            put_task("t-th-a", vec!["task", "status:todo"], json!({
                "title": "Thread A", "status": "todo", "origin_thread_id": "msg-th-1", "updated_at_ms": now
            }));
            put_task("t-th-b", vec!["task", "status:todo"], json!({
                "title": "Thread B", "status": "todo", "origin_thread_id": "msg-th-1", "updated_at_ms": now
            }));
            // Pending proposal for defer test
            s.commit_as(&lead, &[], &[CommitOp::PutNode {
                id: Some("prop-defer-1".into()),
                tags: vec!["task_proposal".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Group store", "rule": "area", "fingerprint": "fp-store-1", "area": "store", "member_ids": ["t-app-1", "t-app-2"] }),
            }]).unwrap();

            // Typed edges: subtask_of, child_of, step_of, depends_on, inverted blocks
            use impromptu_store::Handle;
            s.commit_as(&lead, &[], &[
                CommitOp::PutEdge { actor: "agent:lead".into(), src: "t-dec".into(), dst: Handle::Node("ws-root".into()), kind: Some("subtask_of".into()) },
                CommitOp::PutEdge { actor: "agent:lead".into(), src: "t-rev-human".into(), dst: Handle::Node("ws-root".into()), kind: Some("child_of".into()) },
                CommitOp::PutEdge { actor: "agent:lead".into(), src: "t-app-1".into(), dst: Handle::Node("ws-root".into()), kind: Some("step_of".into()) },
                CommitOp::PutEdge { actor: "agent:lead".into(), src: "t-rev-human".into(), dst: Handle::Node("t-dec".into()), kind: Some("depends_on".into()) },
                CommitOp::PutEdge { actor: "agent:lead".into(), src: "t-rev-human".into(), dst: Handle::Node("t-app-1".into()), kind: Some("blocks".into()) },
                CommitOp::PutEdge { actor: "agent:lead".into(), src: "t-dep-blk".into(), dst: Handle::Node("t-dec".into()), kind: Some("depends_on".into()) },
                CommitOp::PutEdge { actor: "agent:lead".into(), src: "t-auto-rev".into(), dst: Handle::Role("reviewer".into()), kind: Some("review_by".into()) },
            ]).unwrap();

            let wait = |id: &str, target: &str, reason: Option<&str>| {
                set_waiting_on_typed(s, &lead, SetWaitingOnReq {
                    node_id: id.into(),
                    set: Some(vec![target.into()]),
                    reason: reason.map(String::from),
                    ..Default::default()
                }).unwrap();
            };
            wait("t-dec", "human:owner", Some("Choose docked vs overlay"));
            wait("t-rev-human", "human:owner", Some("review_requested"));
            wait("t-triage", "human:owner", Some("Triage external report"));
            wait("t-idle", "role:reviewer", None);
            wait("t-auto-rev", "role:reviewer", None);
            wait("t-app-1", "role:merge-train", None);
            wait("t-other-human", "human:bob", None);
            wait("t-ext-ok", "external:ci", None);
        },
        move |mut c| {
            c.config_path = Some(cfg_path.clone());
            c
        },
    )
    .await;

    // 1. Summary without train state -> merge_train is null, done windows 1/2/3, 4 Needs You buckets.
    let sum = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(sum["default_tab"], "global");
    assert_eq!(sum["merge_train"], Value::Null);
    assert_eq!(sum["done_30m_count"], 1);
    assert_eq!(sum["done_24h_count"], 2);
    assert_eq!(sum["stage_counts"]["done"], 3);
    assert_eq!(sum["stage_counts"]["approved"], 2);
    assert_eq!(sum["needs_you_counts"]["decision"], 1);
    assert_eq!(sum["needs_you_counts"]["review"], 1);
    assert_eq!(sum["needs_you_counts"]["triage"], 2); // t-triage + prop-defer-1
    assert_eq!(sum["needs_you_counts"]["stalled"], 2); // t-peeled + t-idle
    assert_eq!(sum["needs_you_counts"]["total"], 6);
    assert_eq!(sum["count"], 6);
    assert_eq!(sum["default_defer_ms"], 3_600_000);

    // 2. Active list checks exact attention_reason, noise rule, blast radius, and zero done rows.
    let list = http_json(u.addr, "GET", "/api/tasks?view=all&include_proposals=true&limit=500", &[], None, 200).await;
    let rows = list["tasks"].as_array().unwrap();
    let by_id = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("missing {id}"));
    assert!(rows.iter().all(|r| r["status"] != "done"), "initial active load omits done rows");
    assert_eq!(by_id("t-dec")["attention_reason"], "decision"); // draft pending_change stays decision
    assert_eq!(by_id("t-dec")["unblocks_count"], 3); // t-rev-human, t-app-1 (via blocks), t-dep-blk
    assert_eq!(by_id("t-rev-human")["attention_reason"], "review");
    assert_eq!(by_id("t-rev-human")["change"]["diff_stat"]["additions"], 42);
    assert_eq!(by_id("t-triage")["attention_reason"], "triage");
    assert!(by_id("t-triage")["areas"].as_array().unwrap().contains(&json!("mobile")));
    assert_eq!(by_id("t-peeled")["attention"]["stall_kind"], "conflict_peeled");
    assert_eq!(by_id("t-idle")["attention"]["stall_kind"], "idle_past_sla");
    for quiet in ["t-auto-rev", "t-app-1", "t-app-2", "t-other-human", "t-parked", "t-dep-blk", "t-ext-ok"] {
        assert_eq!(by_id(quiet)["attention_reason"], Value::Null, "{quiet} must stay out of Needs You");
    }

    // 3. Seed merge train checkpoint -> batch:83 + 1 unbatched.
    let lead = Caller::agent("lead").unwrap();
    let owner = Caller::human("owner").unwrap();
    store.commit_as(&owner, &[], &[CommitOp::PutNode {
        id: Some("state:human:owner:flywheel.merge_train.state".into()),
        tags: vec!["state".into()],
        owner: "human:owner".into(),
        body: json!({
            "active_prep": {
                "batch_id": 83,
                "phase": "assembling/verifying",
                "tier": "rust",
                "candidate_task_ids": ["t-app-1"],
                "started_at_ms": now
            }
        }),
    }]).unwrap();
    let sum_mt = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(sum_mt["merge_train"]["in_train_count"], 2);
    assert_eq!(sum_mt["merge_train"]["unbatched_count"], 1);
    assert_eq!(sum_mt["merge_train"]["batches"][0]["batch_id"], "83");
    assert_eq!(sum_mt["merge_train"]["batches"][0]["count"], 1);

    // 4. Explore workstreams: mutually exclusive, dual-reads subtask_of/child_of/step_of + inverted blocks.
    let exp = http_json(u.addr, "GET", "/api/tasks?view=explore&include_completed=false&limit=500", &[], None, 200).await;
    let ws = exp["workstreams"].as_array().unwrap();
    assert_eq!(exp["completed_workstream_count"], 1); // standalone-completed
    let mut seen = std::collections::BTreeSet::new();
    for w in ws {
        assert_eq!(w["completed"], false);
        for tid in w["task_ids"].as_array().unwrap() {
            assert!(seen.insert(tid.as_str().unwrap().to_string()), "double-counted task {tid}");
        }
    }
    let root_ws = ws.iter().find(|w| w["id"] == "ws-root").unwrap();
    assert_eq!(root_ws["kind"], "container");
    assert_eq!(root_ws["total_count"], 3);
    assert!(ws.iter().any(|w| w["id"] == "thread:msg-th-1" && w["kind"] == "thread"));

    // 5. Defer suppresses Needs You until a strictly newer wait.opened arrives; proposal defer hides it.
    let _ = http_json(u.addr, "PATCH", "/api/tasks/t-dec", &[], Some(&json!({ "deferred_until_ms": now + 3_600_000 })), 200).await;
    let _ = http_json(u.addr, "POST", "/api/tasks/proposals/prop-defer-1/resolve", &[], Some(&json!({ "action": "defer" })), 200).await;
    let after_defer = http_json(u.addr, "GET", "/api/tasks?view=needs_you&include_proposals=true", &[], None, 200).await;
    assert!(!after_defer["tasks"].as_array().unwrap().iter().any(|r| r["id"] == "t-dec"));
    assert_eq!(after_defer["proposals"].as_array().unwrap().len(), 0);

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    set_waiting_on_typed(&store, &lead, SetWaitingOnReq { node_id: "t-dec".into(), clear: true, ..Default::default() }).unwrap();
    set_waiting_on_typed(&store, &lead, SetWaitingOnReq {
        node_id: "t-dec".into(),
        set: Some(vec!["human:owner".into()]),
        reason: Some("Urgent follow-up".into()),
        ..Default::default()
    }).unwrap();
    let after_reopen = http_json(u.addr, "GET", "/api/tasks/t-dec", &[], None, 200).await;
    assert_eq!(after_reopen["task"]["attention_reason"], "decision");

    // 6. PATCH reply clears viewer wait and appears in detail thread; PATCH verdict approves & clears wait.
    let rep = http_json(u.addr, "PATCH", "/api/tasks/t-dec", &[], Some(&json!({ "reply": "Use docked" })), 200).await;
    assert!(rep["reply_id"].as_str().is_some());
    let det = http_json(u.addr, "GET", "/api/tasks/t-dec", &[], None, 200).await;
    assert_eq!(det["task"]["attention_reason"], Value::Null);
    assert_eq!(det["task"]["waiting_on"].as_array().unwrap().len(), 0);
    assert!(det["thread"].as_array().unwrap().iter().any(|m| m["body"] == "Use docked"));
    assert!(det["unblocks"].as_array().unwrap().iter().any(|e| e["id"] == "t-rev-human"));

    let _ = http_json(u.addr, "PATCH", "/api/tasks/t-rev-human", &[], Some(&json!({ "verdict": "approve" })), 200).await;
    let det_rev = http_json(u.addr, "GET", "/api/tasks/t-rev-human", &[], None, 200).await;
    assert_eq!(det_rev["task"]["waiting_on"].as_array().unwrap().len(), 0);
    assert_eq!(det_rev["task"]["attention_reason"], Value::Null);
}

#[tokio::test]
async fn tasks_and_feed_api_project_compact_list_and_full_detail_blockers() {
    let probe_err = "stage_dev exited 1: cache miss\nError: \"ephemeral UI server failed (failed health probes (1.5s): GET /api/models returned HTTP 404; server log tail:\\nlistening)\"";
    let (u, _db, _store) = Ui::start_seeded(
        "tasks_blocker_api.db",
        move |s, _| {
            let human = Caller::human("alice").unwrap();
            let lead = Caller::agent("lead").unwrap();
            s.node_put(
                &human,
                NodePutReq {
                    id: Some("msg-blk-root".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    body: json!({ "text": "Why is this blocked?", "channel": "main", "author": "human:alice" }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.node_put(
                &lead,
                NodePutReq {
                    id: Some("task-blk-fail".into()),
                    tags: vec!["task".into(), "status:blocked".into(), "circuit-open".into()],
                    body: json!({
                        "title": "Bridge catalog",
                        "status": "blocked",
                        "active_form": "Awaiting 1/1 review on change 77",
                        "parked_stage": "promote",
                        "parked_reason": probe_err,
                        "last_promote_error": probe_err,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.edge_put_kind(
                &lead,
                "task-blk-fail",
                &impromptu_store::Handle::Node("msg-blk-root".into()),
                "derived_from",
            )
            .unwrap();
            let wait_tag = impromptu_swarm::WaitTarget::parse("external:upstream-fix")
                .unwrap()
                .to_tag();
            s.node_put(
                &lead,
                NodePutReq {
                    id: Some("task-blk-wait".into()),
                    tags: vec!["task".into(), "status:blocked".into(), wait_tag],
                    body: json!({
                        "title": "Author spec",
                        "status": "blocked",
                        "active_form": "Awaiting 1/1 review on change 78",
                        "blocked_reason": "Needs upstream release",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.node_put(
                &lead,
                NodePutReq {
                    id: Some("task-blk-gated".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    body: json!({ "title": "Follow-up", "status": "todo" }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.edge_put_kind(
                &lead,
                "task-blk-gated",
                &impromptu_store::Handle::Node("task-blk-fail".into()),
                "depends_on",
            )
            .unwrap();
        },
        |c| c,
    )
    .await;

    let list = http_json(u.addr, "GET", "/api/tasks?view=global", &[], None, 200).await;
    let tasks = list["tasks"].as_array().unwrap();
    let find = |id: &str| tasks.iter().find(|t| t["id"] == id).unwrap();

    let fail_row = find("task-blk-fail");
    assert_eq!(fail_row["blocker"]["category"], "failure");
    assert_eq!(fail_row["blocker"]["label"], "Promote failed");
    assert_eq!(fail_row["blocker"]["summary"], "Promote failed: GET /api/models returned HTTP 404");
    assert!(fail_row["blocker"].get("detail").is_none(), "list omits bulky detail");
    assert!(fail_row.get("last_promote_error").is_none(), "list strips raw error log");
    assert!(fail_row.get("parked_reason").is_none(), "list strips auto-copied raw error parked_reason");

    let wait_row = find("task-blk-wait");
    assert_eq!(wait_row["blocker"]["category"], "waiting");
    assert_eq!(wait_row["blocker"]["summary"], "Waiting on upstream-fix: Needs upstream release");

    let gated_row = find("task-blk-gated");
    assert_eq!(gated_row["blocker"]["category"], "dependency");
    assert_eq!(gated_row["blocker"]["summary"], "Blocked by 1 task: Bridge catalog");

    let detail = http_json(u.addr, "GET", "/api/tasks/task-blk-fail", &[], None, 200).await;
    assert_eq!(detail["task"]["last_promote_error"], probe_err);
    let det_text = detail["task"]["blocker"]["detail"].as_str().unwrap();
    assert!(det_text.contains("GET /api/models returned HTTP 404"));
    assert!(det_text.contains("circuit_open=true"));

    let feed = http_json(u.addr, "GET", "/api/feed?channel=main", &[], None, 200).await;
    let dg = &feed["derived_goals"]["msg-blk-root"][0];
    assert_eq!(dg["id"], "task-blk-fail");
    assert_eq!(dg["blocker"]["category"], "failure");
    assert_eq!(dg["blocker"]["summary"], "Promote failed: GET /api/models returned HTTP 404");
}

#[tokio::test]
async fn tasks_api_projects_stall_diagnosis_and_actor_liveness() {
    let now = impromptu_tasks::now_unix_ms();
    let step_cap_err = "worker 'worker-retry-a2' exited without completing review handoff: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]";
    let seed = move |s: &impromptu_store::Store, _: &std::path::Path| {
        let lead = Caller::agent("lead").unwrap();
        let live_worker = Caller::agent("worker-live").unwrap();
        let stale_rev = Caller::agent("reviewer-stale").unwrap();
        s.node_put(
            &lead,
            NodePutReq {
                id: Some("t-stall-retry".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({
                    "title": "Retry capped todo",
                    "status": "todo",
                    "consecutive_failures": 2,
                    "circuit_open": true,
                    "parked_stage": "dispatch",
                    "dispatched_worker": "worker-retry-a2",
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 120_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
        s.node_put(
            &lead,
            NodePutReq {
                id: Some("t-stall-live".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({
                    "title": "Long running task",
                    "status": "in_progress",
                    "dispatched_worker": "worker-live",
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 2_400_000,
                    "active_form_at_ms": now - 2_400_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
        s.node_put(
            &live_worker,
            NodePutReq {
                id: Some("agent:worker-live".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({
                    "heartbeat_ms": now - 5_000,
                    "meta": { "active_turn": true, "active_tool": "edit_file" },
                }),
                expected_version: None,
            },
        )
        .unwrap();
        s.edge_put_kind(
            &live_worker,
            "agent:worker-live",
            &impromptu_store::Handle::Node("t-stall-live".into()),
            impromptu_swarm::EDGE_KIND_WORKING_ON,
        )
        .unwrap();
        s.node_put(
            &lead,
            NodePutReq {
                id: Some("t-stall-rev".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({
                    "title": "Quiet review",
                    "status": "in_review",
                    "dispatched_reviewer": "reviewer-stale",
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 2_400_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
        s.node_put(
            &stale_rev,
            NodePutReq {
                id: Some("agent:reviewer-stale".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({
                    "heartbeat_ms": now - 600_000,
                    "meta": { "active_turn": false },
                }),
                expected_version: None,
            },
        )
        .unwrap();
        s.node_put(
            &lead,
            NodePutReq {
                id: Some("t-healthy-retry".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({
                    "title": "Healthy retry",
                    "status": "in_progress",
                    "consecutive_failures": 1,
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 30_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    };

    let (u, _db, _store) = Ui::start_seeded("tasks_stall_api.db", seed, |c| c).await;
    let list = http_json(u.addr, "GET", "/api/tasks?view=global", &[], None, 200).await;
    let rows = list["tasks"].as_array().unwrap();
    let find = |id: &str| rows.iter().find(|t| t["id"] == id).unwrap();

    let retry = find("t-stall-retry");
    assert!(retry.get("last_dispatch_error").is_none(), "list strips raw error");
    assert_eq!(retry["attention"]["stall_kind"], "retry_capped");
    assert_eq!(
        retry["attention"]["stall"]["cause"],
        "turn step cap reached: step 101 exceeds max_steps_per_turn 100"
    );
    assert_eq!(retry["attention"]["stall"]["actor"], "agent:worker-retry-a2");
    assert_eq!(retry["attention"]["stall"]["actor_state"], "offline");

    let retry_det = http_json(u.addr, "GET", "/api/tasks/t-stall-retry", &[], None, 200).await;
    assert_eq!(retry_det["task"]["last_dispatch_error"], step_cap_err);
    assert_eq!(retry_det["task"]["attention"]["stall"]["actor_state"], "offline");

    let live = find("t-stall-live");
    assert_eq!(live["attention"]["stall_kind"], "idle_past_sla");
    assert_eq!(live["attention"]["stall"]["actor"], "agent:worker-live");
    assert_eq!(live["attention"]["stall"]["actor_state"], "working");
    assert_eq!(live["attention"]["stall"]["actor_tool"], "edit_file");
    assert_eq!(
        live["attention"]["stall"]["cause"],
        "turn step cap reached: step 101 exceeds max_steps_per_turn 100"
    );

    let rev = find("t-stall-rev");
    assert_eq!(rev["attention"]["stall"]["actor"], "agent:reviewer-stale");
    assert_eq!(rev["attention"]["stall"]["actor_state"], "stale");
    assert!(rev["attention"]["stall"].get("cause").is_none());

    let healthy = find("t-healthy-retry");
    assert_eq!(healthy["attention_reason"], Value::Null);
    assert!(healthy.get("blocker").is_none());

    // When swarm is disabled, stall diagnosis stays intact and actor_state is omitted (never falsely offline).
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins.swarm]\nenabled = false\n").unwrap();
    let (u_off, _db_off, _store_off) = Ui::start_seeded(
        "tasks_stall_no_swarm.db",
        seed,
        move |mut c| {
            c.config_path = Some(cfg_path.clone());
            c
        },
    )
    .await;
    let off_list = http_json(u_off.addr, "GET", "/api/tasks?view=global", &[], None, 200).await;
    let off_retry = off_list["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "t-stall-retry")
        .unwrap();
    assert_eq!(
        off_retry["attention"]["stall"]["cause"],
        "turn step cap reached: step 101 exceeds max_steps_per_turn 100"
    );
    assert!(off_retry["attention"]["stall"].get("actor_state").is_none());
}

#[tokio::test]
async fn tasks_api_triage_excludes_terminal_resurfaces_expired_defer_and_filters_context() {
    use impromptu_tasks::now_unix_ms;

    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins.models]\nenabled = false\n").unwrap();

    let now = now_unix_ms();
    let (u, _db, _store) = Ui::start_seeded(
        "tasks_triage_context_api.db",
        |s, _| {
            let owner = Caller::human("owner").unwrap();
            let put = |id: &str, tags: Vec<&str>, body: Value| {
                s.commit_as(
                    &owner,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.to_string()),
                        tags: tags.into_iter().map(String::from).collect(),
                        owner: "human:owner".to_string(),
                        body,
                    }],
                )
                .unwrap();
            };
            put("task-125", vec!["task", "status:blocked"], json!({
                "title": "Add receipt dedup",
                "status": "blocked",
                "priority": 2,
                "updated_at_ms": now,
            }));
            // Legacy auto-resolved binding still tagged `triage:pending` + `phase:landed`.
            put(
                "flywheel_binding:resolved-1",
                vec!["flywheel_binding", "triage:pending", "phase:landed", "source:health:runtime-efficiency"],
                json!({
                    "binding_id": "flywheel_binding:resolved-1",
                    "source_name": "health:runtime-efficiency",
                    "item_kind": { "custom": "health_finding" },
                    "author": "health:runtime-efficiency",
                    "trusted_author": true,
                    "title": "[health:runtime-efficiency/EFF-KV-01] Already resolved",
                    "body": "Suite: `runtime-efficiency` (runtime)\nGate: `EFF-KV-01`",
                    "priority": 1,
                    "revision_fingerprint": "health:res-1",
                    "triage_state": { "state": "pending" },
                    "execution_phase": "landed",
                    "metadata": { "health_resolved": true },
                    "created_at_ms": now - 60_000,
                }),
            );
            // Open legacy health binding without metadata.triage_context (flywheel OOP stopped fallback).
            put(
                "flywheel_binding:open-coord",
                vec!["flywheel_binding", "triage:pending", "phase:awaiting_triage", "source:health:coordination-axioms"],
                json!({
                    "binding_id": "flywheel_binding:open-coord",
                    "source_name": "health:coordination-axioms",
                    "item_kind": { "custom": "health_finding" },
                    "author": "health:coordination-axioms",
                    "trusted_author": true,
                    "title": "[health:coordination-axioms/dag-prose-only-parked-reason] 2 error findings across 1 files: task 'task-125' cites [task-999]",
                    "body": "Suite: `coordination-axioms` (static)\nGate: `dag-prose-only-parked-reason`\nSeverity: `error`\nFindings: `2` (occurrence #1)\n\nAffected findings:\n- `plugins/tasks` — task 'task-125' parked_reason cites [task-999] without typed 'depends_on' DAG edge(s)",
                    "file_scopes": ["plugins/tasks"],
                    "priority": 1,
                    "revision_fingerprint": "health:coord-1",
                    "triage_state": { "state": "pending" },
                    "execution_phase": "awaiting_triage",
                    "metadata": {
                        "health_suite_id": "coordination-axioms",
                        "gate_id": "dag-prose-only-parked-reason",
                        "finding_count": 2,
                        "occurrence": 1,
                        "severity": "error"
                    },
                    "created_at_ms": now - 50_000,
                    "updated_at_ms": now - 10_000,
                }),
            );
            // Open binding with persisted metadata.triage_context referencing disabled `models` + invalid view.
            put(
                "flywheel_binding:open-ctx",
                vec!["flywheel_binding", "triage:pending", "phase:awaiting_triage", "source:health:runtime-efficiency"],
                json!({
                    "binding_id": "flywheel_binding:open-ctx",
                    "source_name": "health:runtime-efficiency",
                    "item_kind": { "custom": "health_finding" },
                    "author": "health:runtime-efficiency",
                    "trusted_author": true,
                    "title": "[health:runtime-efficiency/EFF-PROV-01] Slot imbalance",
                    "body": "Suite: `runtime-efficiency` (runtime)",
                    "priority": 1,
                    "revision_fingerprint": "health:ctx-1",
                    "triage_state": { "state": "pending" },
                    "execution_phase": "awaiting_triage",
                    "metadata": {
                        "triage_context": {
                            "kind_label": "Health check",
                            "source_label": "Runtime Efficiency",
                            "headline": "Slot imbalance",
                            "why_it_matters": "Risks throttling while siblings sit idle.",
                            "related_links": [
                                { "label": "Quota & models", "view": "quota", "plugin": "models" },
                                { "label": "Bad view", "view": "javascript:alert(1)" },
                                { "label": "Flywheel health", "view": "flywheel", "plugin": "flywheel" }
                            ]
                        }
                    },
                    "created_at_ms": now - 40_000,
                }),
            );
            // Expired deferred untrusted binding with unsafe URL and prose task-125 mention.
            put(
                "flywheel_binding:def-expired",
                vec!["flywheel_binding", "triage:deferred", "phase:awaiting_triage", "source:github_issues"],
                json!({
                    "binding_id": "flywheel_binding:def-expired",
                    "source_name": "github_issues",
                    "item_kind": "issue",
                    "author": "ext-user",
                    "trusted_author": false,
                    "title": "External bug mentioning task-125",
                    "body": "See task-125 for details",
                    "url": "javascript:alert(1)",
                    "priority": 2,
                    "revision_fingerprint": "gh:exp-1",
                    "triage_state": { "state": "deferred", "deferred_by": "human:owner", "deferred_at": now - 9_000, "until_ms": now - 1_000 },
                    "execution_phase": "awaiting_triage",
                    "created_at_ms": now - 30_000,
                }),
            );
            // Future deferred binding stays hidden.
            put(
                "flywheel_binding:def-future",
                vec!["flywheel_binding", "triage:deferred", "phase:awaiting_triage", "source:github_issues"],
                json!({
                    "binding_id": "flywheel_binding:def-future",
                    "source_name": "github_issues",
                    "item_kind": "issue",
                    "author": "ext-user",
                    "trusted_author": false,
                    "title": "Still snoozed",
                    "body": "Later",
                    "priority": 2,
                    "revision_fingerprint": "gh:fut-1",
                    "triage_state": { "state": "deferred", "deferred_by": "human:owner", "deferred_at": now - 1_000, "until_ms": now + 3_600_000 },
                    "execution_phase": "awaiting_triage",
                    "created_at_ms": now - 20_000,
                }),
            );
        },
        |mut c| {
            c.config_path = Some(cfg_path.clone());
            c
        },
    )
    .await;

    let sum = http_json(u.addr, "GET", "/api/tasks/summary", &[], None, 200).await;
    assert_eq!(sum["needs_you_counts"]["triage"], 3, "resolved & future-deferred excluded");

    let dash = http_json(u.addr, "GET", "/api/flywheel/dashboard?window=24h", &[], None, 200).await;
    assert_eq!(dash["summary"]["pending_triage_count"], 3, "dashboard count matches tasks summary");

    let list = http_json(u.addr, "GET", "/api/tasks?view=needs_you&include_proposals=true", &[], None, 200).await;
    let items = list["triage_items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let find = |id: &str| items.iter().find(|i| i["id"] == id).unwrap();

    let coord = find("flywheel_binding:open-coord");
    assert!(!coord["ask"].as_str().unwrap().starts_with("Suite:"), "ask={}", coord["ask"]);
    let rtasks = coord["context"]["related_tasks"].as_array().unwrap();
    assert_eq!(rtasks.len(), 2);
    assert_eq!(rtasks[0]["id"], "task-125");
    assert_eq!(rtasks[0]["exists"], true);
    assert_eq!(rtasks[0]["title"], "Add receipt dedup");
    assert_eq!(rtasks[0]["status"], "blocked");
    assert_eq!(rtasks[1]["id"], "task-999");
    assert_eq!(rtasks[1]["exists"], false);

    let ctx_item = find("flywheel_binding:open-ctx");
    let links = ctx_item["context"]["related_links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "disabled models and invalid view filtered: {links:?}");
    assert_eq!(links[0]["view"], "flywheel");

    let exp = find("flywheel_binding:def-expired");
    assert!(exp.get("url").is_none() || exp["url"].is_null(), "unsafe URL stripped");
    assert_eq!(exp["context"]["re_triage_reason"], "defer_expired");
    assert!(exp["context"].get("related_tasks").is_none(), "untrusted prose never links tasks");
}

#[tokio::test]
async fn tasks_m23_lazy_discussion_shared_scoping_deleted_origin_and_three_part_decide() {
    let (u, _db, store) = Ui::start_seeded(
        "tasks_m23_api.db",
        |s, _| {
            let human = Caller::human("owner").unwrap();
            let worker = Caller::agent("worker1").unwrap();
            s.commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-shared".into()),
                        tags: vec!["message".into()],
                        owner: "human:owner".into(),
                        body: json!({
                            "body": "Split this request into two tasks",
                            "author": "human:owner",
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-gone".into()),
                        tags: vec!["message".into()],
                        owner: "human:owner".into(),
                        body: json!({
                            "body": "Will be deleted",
                            "author": "human:owner",
                        }),
                    },
                ],
            )
            .unwrap();
            s.commit_as(
                &worker,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("act-root".into()),
                        tags: vec!["message".into(), "channel:ops".into()],
                        owner: "agent:worker1".into(),
                        body: json!({
                            "body": "[task] internal coordination",
                            "author": "agent:worker1",
                            "channel": "ops",
                            "thread_id": "act-root",
                            "node_id": "t-sib-a",
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-q-paired".into()),
                        tags: vec!["message".into()],
                        owner: "agent:worker1".into(),
                        body: json!({
                            "body": "Which rollout option?",
                            "author": "agent:worker1",
                            "node_id": "t-dec-m23",
                        }),
                    },
                ],
            )
            .unwrap();
        },
        |c| c,
    )
    .await;

    let count_messages = || {
        store
            .node_query(impromptu_store::NodeQuery {
                tags: vec!["message".into()],
                limit: Some(200),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .filter(|n| !n.deleted)
            .count()
    };
    let initial_msgs = count_messages();

    // 1. Lazy 0:1 task: POST + GET create zero empty chat threads/messages.
    http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({ "id": "t-zero", "title": "Standalone task", "status": "in_progress" })),
        201,
    )
    .await;
    let d0 = http_json(u.addr, "GET", "/api/tasks/t-zero", &[], None, 200).await;
    assert!(d0["discussion_thread_id"].is_null());
    assert!(d0["thread_id"].is_null());
    assert_eq!(d0["shared_thread"], false);
    assert_eq!(d0["thread"].as_array().unwrap().len(), 0);
    assert_eq!(count_messages(), initial_msgs, "GET must not create an empty thread");

    // First PATCH reply lazily creates and CAS-binds discussion_thread_id;
    // second PATCH reply and Chat POST /api/reply share that exact thread.
    let r1 = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-zero",
        &[],
        Some(&json!({ "reply": "First steering note" })),
        200,
    )
    .await;
    let tid = r1["discussion_thread_id"].as_str().unwrap().to_string();
    assert_eq!(r1["reply_id"].as_str(), Some(tid.as_str()));
    assert_eq!(r1["task"]["discussion_thread_id"].as_str(), Some(tid.as_str()));

    let r2 = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-zero",
        &[],
        Some(&json!({ "reply": "Second steering note" })),
        200,
    )
    .await;
    assert_eq!(r2["discussion_thread_id"].as_str(), Some(tid.as_str()));
    assert_ne!(r2["reply_id"].as_str(), Some(tid.as_str()));

    let chat_rep = http_json(
        u.addr,
        "POST",
        "/api/reply",
        &[],
        Some(&json!({ "thread_id": tid, "body": "Reply from Chat" })),
        201,
    )
    .await;
    let chat_id = chat_rep["message"]["id"].as_str().unwrap().to_string();

    let d1 = http_json(u.addr, "GET", "/api/tasks/t-zero", &[], None, 200).await;
    assert_eq!(d1["discussion_thread_id"].as_str(), Some(tid.as_str()));
    assert_eq!(d1["thread_channel"], "main");
    let bodies: Vec<&str> = d1["thread"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["body"].as_str())
        .collect();
    assert!(bodies.contains(&"First steering note"), "bodies={bodies:?}");
    assert!(bodies.contains(&"Second steering note"), "bodies={bodies:?}");
    assert!(bodies.contains(&"Reply from Chat"), "bodies={bodies:?}");
    assert!(d1["thread"].as_array().unwrap().iter().any(|m| m["id"] == chat_id));

    // 2. Deleted origin renders calm stub and reply falls back to a fresh canonical thread.
    http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({
            "id": "t-del-orig",
            "title": "Deleted origin task",
            "origin_message_id": "msg-gone",
        })),
        201,
    )
    .await;
    let human = Caller::human("owner").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::DeleteNode {
                id: "msg-gone".into(),
                actor: human.principal.clone(),
            }],
        )
        .unwrap();
    let d_del = http_json(u.addr, "GET", "/api/tasks/t-del-orig", &[], None, 200).await;
    // StoreRead::Node filters out soft-deleted rows (deleted=0), so build_origin_entry emits
    // the calm unavailable stub (and "Origin message deleted" when a deleted Node is supplied).
    assert_eq!(d_del["origins"][0]["exists"], false);
    assert_eq!(d_del["origins"][0]["stub"], "Origin message unavailable");
    let r_del = http_json(
        u.addr,
        "PATCH",
        "/api/tasks/t-del-orig",
        &[],
        Some(&json!({ "reply": "Continue after deleted origin" })),
        200,
    )
    .await;
    let new_tid = r_del["discussion_thread_id"].as_str().unwrap();
    assert_ne!(new_tid, "msg-gone");
    assert_eq!(r_del["reply_id"].as_str(), Some(new_tid));

    // 3. 1:N shared discussion thread + activity_thread separation.
    for sid in ["t-sib-a", "t-sib-b"] {
        http_json(
            u.addr,
            "POST",
            "/api/tasks",
            &[],
            Some(&json!({
                "id": sid,
                "title": format!("Sibling {sid}"),
                "channel": "ops",
                "origin_message_id": "msg-shared",
            })),
            201,
        )
        .await;
    }
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PatchNode {
                id: "t-sib-a".into(),
                patch: json!({
                    "thread_id": "act-root",
                    "activity_thread_id": "act-root",
                }),
                actor: human.principal.clone(),
            }],
        )
        .unwrap();
    let d_sib = http_json(u.addr, "GET", "/api/tasks/t-sib-a", &[], None, 200).await;
    assert_eq!(d_sib["discussion_thread_id"], "msg-shared");
    assert_eq!(d_sib["thread_channel"], "main");
    assert_eq!(d_sib["shared_thread"], true);
    assert_eq!(d_sib["activity_thread_id"], "act-root");
    assert!(d_sib["thread"].as_array().unwrap().iter().all(|m| m["id"] != "act-root"));
    assert!(d_sib["activity_thread"].as_array().unwrap().iter().any(|m| m["id"] == "act-root"));
    assert!(d_sib["activity_thread"].as_array().unwrap().iter().all(|m| m["id"] != "msg-shared"));

    // 4. 3-part decision open/resolve pairs with swarm WaitTarget & clears paired message wait.
    http_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[],
        Some(&json!({ "id": "t-dec-m23", "title": "Rollout decision", "status": "in_progress" })),
        201,
    )
    .await;
    // Non-human decider fails before mutating the task.
    http_json(
        u.addr,
        "POST",
        "/api/tasks/t-dec-m23/decide",
        &[],
        Some(&json!({
            "action": "open",
            "why_blocked": "Need ruling",
            "decider": "agent:worker1",
        })),
        400,
    )
    .await;
    let unchanged = http_json(u.addr, "GET", "/api/tasks/t-dec-m23", &[], None, 200).await;
    assert_eq!(unchanged["task"]["status"], "in_progress");

    let opened = http_json(
        u.addr,
        "POST",
        "/api/tasks/t-dec-m23/decide",
        &[],
        Some(&json!({
            "action": "open",
            "kind": "choice",
            "why_blocked": "Canary needs a rollout cap.",
            "options": ["10%", "50%"],
            "recommendation": "10% — safest blast radius",
            "decider": "human:owner",
        })),
        200,
    )
    .await;
    assert_eq!(opened["task"]["status"], "needs_decision");
    assert_eq!(opened["task"]["decision"]["why_blocked"], "Canary needs a rollout cap.");
    assert_eq!(opened["task"]["decision"]["options"], json!(["10%", "50%"]));
    assert_eq!(opened["task"]["decision"]["recommendation"], "10% — safest blast radius");
    assert_eq!(opened["task"]["decision"]["decider"], "human:owner");
    assert!(
        opened["task"]["waiting_on"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["wait_target"] == "human:owner" && w["kind"] == "human" && w["id"] == "owner"),
        "expected WaitTarget human:owner: {}",
        opened["task"]["waiting_on"]
    );
    let dec_id = opened["task"]["decision"]["id"].as_str().unwrap().to_string();

    // Link paired question message with the same human WaitTarget and verify resolve clears both.
    let mut dec_val = opened["task"]["decision"].clone();
    dec_val["message_id"] = json!("msg-q-paired");
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PatchNode {
                id: "t-dec-m23".into(),
                patch: json!({ "decision": dec_val }),
                actor: human.principal.clone(),
            }],
        )
        .unwrap();
    impromptu_swarm::set_waiting_on_typed(
        &store,
        &Caller::agent("worker1").unwrap(),
        impromptu_swarm::SetWaitingOnReq {
            node_id: "msg-q-paired".into(),
            add: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let resolved = http_json(
        u.addr,
        "POST",
        "/api/tasks/t-dec-m23/decide",
        &[],
        Some(&json!({
            "action": "resolve",
            "decision_id": dec_id,
            "answer": "10%",
        })),
        200,
    )
    .await;
    assert_eq!(resolved["task"]["status"], "in_progress");
    assert_eq!(resolved["task"]["waiting_on"], json!([]));
    assert_eq!(resolved["task"]["decision_history"][0]["why_blocked"], "Canary needs a rollout cap.");
    assert_eq!(resolved["task"]["decision_history"][0]["recommendation"], "10% — safest blast radius");
    let q_node = store.node_get("msg-q-paired").unwrap().unwrap();
    assert!(impromptu_swarm::collect_waiting_tags(&q_node.tags).is_empty());
}
