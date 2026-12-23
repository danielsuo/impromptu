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
    assert_eq!(sum["default_tab"], "attention");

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
