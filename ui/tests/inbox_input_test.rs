//! Integration & Chrome CDP tests for Track #7 (`CL-7B`):
//! CAS-guarded `POST /api/inbox/{id}/respond`, `GET /api/inbox`, and `input-prompt` UI.

use impromptu_turn::OutputTurnExt;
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
use impromptu_core::{Context, Input};
use impromptu_turn::Part;
use impromptu_services::input_bridge::{parse_inbox_input_response, store_get_input_handler};
use impromptu_store::CommitOp;
use serde_json::{json, Value};
use std::sync::Arc;

#[tokio::test]
async fn inbox_respond_cas_schema_media_and_event_emission() {
    let (u, _db, store) = Ui::start_seeded("inbox_respond_api.db", |_, _| {}, |c| c).await;

    // 1. Seed a pending input_request, an AOD tool_access_request, and a schema+media input_request.
    for op in [
        CommitOp::PutNode {
            id: Some("inbox_input_1".into()),
            tags: vec!["inbox".into()],
            owner: "agent:worker1".into(),
            body: json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_1",
                "agent": "worker1",
                "prompt": "Pick deployment target",
                "input_schema": { "type": "string", "enum": ["staging", "prod"] },
                "status": "pending"
            }),
        },
        CommitOp::PutNode {
            id: Some("inbox_input_2".into()),
            tags: vec!["inbox".into()],
            owner: "agent:worker2".into(),
            body: json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_2",
                "agent": "worker2",
                "prompt": "Upload architecture note and confirm budget",
                "input_schema": {
                    "type": "object",
                    "required": ["budget"],
                    "properties": {
                        "budget": { "type": "integer", "minimum": 1 }
                    }
                },
                "accept_media": ["text/plain", "image/*"],
                "status": "pending"
            }),
        },
        CommitOp::PutNode {
            id: Some("inbox_aod_1".into()),
            tags: vec!["inbox".into()],
            owner: "agent:worker3".into(),
            body: json!({
                "kind": "tool_access_request",
                "principal": "worker3",
                "scope": "fs.write",
                "reason": "Need write grant",
                "status": "pending"
            }),
        },
    ] {
        store.commit(&[], &[op]).unwrap();
    }

    // 2. GET /api/inbox plays cleanly with both input_request and AOD inbox nodes.
    let list_all = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    assert_eq!(list_all.status, 200);
    let list_j: Value = serde_json::from_str(list_all.body()).unwrap();
    assert_eq!(list_j["pending_count"], 3);
    assert_eq!(list_j["pending_input_count"], 2);
    assert_eq!(list_j["count"], 3);

    // 3. Responding to an AOD node via /respond must return 400 (wrong inbox kind).
    let wrong_kind = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"text":"ok"}"#),
    )
    .await;
    assert_eq!(wrong_kind.status, 400);

    // 4. Schema mismatch must return 400.
    let bad_enum = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"value":"invalid-env"}"#),
    )
    .await;
    assert_eq!(bad_enum.status, 400);

    // 5. Explicit "value": null must NOT shadow "text".
    let ok_1 = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"value":null,"text":"staging"}"#),
    )
    .await;
    assert_eq!(ok_1.status, 200, "respond failed: {}", ok_1.body());
    let ok_1_j: Value = serde_json::from_str(ok_1.body()).unwrap();
    assert_eq!(ok_1_j["item"]["status"], "responded");
    assert_eq!(ok_1_j["item"]["response"]["value"], "staging");

    // 6. Verify atomic "input.responded" StoreEvent was emitted.
    let events = store.events_since(0, Some(200)).unwrap();
    let resp_ev = events
        .iter()
        .find(|e| e.kind == "input.responded" && e.target == "inbox_input_1")
        .expect("missing input.responded event");
    assert_eq!(resp_ev.payload["status"], "responded");
    assert_eq!(resp_ev.payload["response"]["value"], "staging");

    // 7. Second respond to already-responded item must fail with 409 Conflict.
    let dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"value":"prod"}"#),
    )
    .await;
    assert_eq!(dup.status, 409);

    // 8. Upload a text/plain blob and an application/pdf blob to test accept_media validation.
    let txt_blob = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=spec.txt",
        &[("content-type", "text/plain")],
        Some("architecture spec"),
    )
    .await;
    assert_eq!(txt_blob.status, 201);
    let txt_sha =
        serde_json::from_str::<Value>(txt_blob.body()).unwrap()["id"].as_str().unwrap().to_string();

    let pdf_blob = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=disallowed.pdf",
        &[("content-type", "application/pdf")],
        Some("%PDF-1.4"),
    )
    .await;
    assert_eq!(pdf_blob.status, 201);
    let pdf_sha =
        serde_json::from_str::<Value>(pdf_blob.body()).unwrap()["id"].as_str().unwrap().to_string();

    // Disallowed MIME must fail with 400.
    let bad_mime_body = json!({
        "data": { "budget": 50 },
        "media": [{ "blob_sha256": pdf_sha, "mime_type": "application/pdf" }]
    })
    .to_string();
    let bad_mime = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_2/respond",
        &[("content-type", "application/json")],
        Some(&bad_mime_body),
    )
    .await;
    assert_eq!(bad_mime.status, 400, "expected 400 for disallowed mime: {}", bad_mime.body());

    // Valid structured object + allowed text/plain blob succeeds and records Part::FileUri
    // solely in canonical `parts` (no redundant `media` key that would duplicate parts in CL-7A).
    let good_media_body = json!({
        "data": { "budget": 250 },
        "media": [{ "blob_sha256": txt_sha, "mime_type": "text/plain" }]
    })
    .to_string();
    let ok_2 = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_2/respond",
        &[("content-type", "application/json")],
        Some(&good_media_body),
    )
    .await;
    assert_eq!(ok_2.status, 200, "expected 200 for valid media: {}", ok_2.body());
    let ok_2_j: Value = serde_json::from_str(ok_2.body()).unwrap();
    assert_eq!(ok_2_j["item"]["response"]["value"]["budget"], 250);
    assert!(
        ok_2_j["item"]["response"].get("media").is_none(),
        "redundant media key must not be persisted alongside parts"
    );
    assert_eq!(ok_2_j["item"]["response"]["parts"][0]["uri"], format!("/api/blobs/{txt_sha}"));
    // Direct cross-crate CL-7A parser check: must produce exactly 1 Part::FileUri.
    let parsed_cl7a = parse_inbox_input_response(&ok_2_j["item"]["response"], None).unwrap();
    assert_eq!(parsed_cl7a.value["budget"], 250);
    assert_eq!(parsed_cl7a.parts.len(), 1);
    assert_eq!(
        parsed_cl7a.parts[0],
        Part::FileUri { mime_type: "text/plain".into(), uri: format!("/api/blobs/{txt_sha}") }
    );

    // 9. Live end-to-end CL-7A `store_get_input_handler` (`get_input` tool) <-> CL-7B
    //    `POST /api/inbox/{id}/respond` with a media attachment: wakes via `input.responded`
    //    and delivers exactly 1 Part::FileUri (proving zero duplicate parts across CL-7A/CL-7B).
    let mut ctx = Context::default();
    let gi = store_get_input_handler(store.clone(), "headless-agent", Some(ctx.cancel.clone()));
    gi.register(&mut ctx);
    let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
    let state = None;
    let ctx_arc = Arc::new(ctx);
    let addr = u.addr;
    let sha_for_e2e = txt_sha.clone();
    let wait_task = tokio::spawn(async move {
        tool.invoke(
            Input::new(
                "get_input",
                impromptu_core::Event::new(
                    "tool",
                    json!({
                        "prompt": "Approve rollout with notes?",
                        "input_schema": { "type": "boolean" },
                        "accept_media": ["text/plain"],
                        "timeout_ms": 15_000
                    }),
                ),
                1,
            )
            .with_ctx(ctx_arc),
            state,
        )
        .await
    });
    // Wait for CL-7A to create the pending inbox_input_* node, then respond via CL-7B HTTP API.
    let mut created_id = String::new();
    for _ in 0..100 {
        let list =
            raw_http(addr, "GET", "/api/inbox?status=pending&kind=input_request", &[], None).await;
        let lj: Value = serde_json::from_str(list.body()).unwrap();
        if let Some(first) = lj["items"].as_array().and_then(|a| a.first()) {
            created_id = first["id"].as_str().unwrap().to_string();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(!created_id.is_empty(), "CL-7A did not create pending inbox node");
    let e2e_body = json!({
        "value": true,
        "media": [{ "blob_sha256": sha_for_e2e, "mime_type": "text/plain" }]
    })
    .to_string();
    let e2e_resp = raw_http(
        addr,
        "POST",
        &format!("/api/inbox/{created_id}/respond"),
        &[("content-type", "application/json")],
        Some(&e2e_body),
    )
    .await;
    assert_eq!(e2e_resp.status, 200, "e2e respond failed: {}", e2e_resp.body());
    let agent_got = wait_task.await.unwrap().expect("CL-7A get_input tool failed");
    let parsed_out: Value = serde_json::from_str(agent_got.as_text().unwrap_or("")).unwrap();
    assert_eq!(parsed_out["value"], json!(true));
    assert_eq!(
        parsed_out["parts"].as_array().map(|a| a.len()),
        Some(1),
        "expected exactly 1 serialized part in get_input output: {parsed_out}"
    );
    assert_eq!(
        agent_got.parts().len(),
        1,
        "expected exactly 1 part (no CL-7A/CL-7B duplication), got {:?}",
        agent_got.parts()
    );
    assert_eq!(
        agent_got.parts()[0],
        Part::FileUri { mime_type: "text/plain".into(), uri: format!("/api/blobs/{txt_sha}") }
    );

    u.end().await;
}

#[tokio::test]
async fn http_unified_inbox_approvals_reviews_and_digests_round_trip() {
    let (u, _, store) = Ui::start_seeded(
        "unified_inbox_http",
        |store, _| {
            for op in [
                CommitOp::PutNode {
                    id: Some("inbox_input_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "kind": "input_request",
                        "inbox_kind": "input_request",
                        "blocked_kind": "input_request",
                        "request_id": "inbox_input_u1",
                        "agent": "worker1",
                        "prompt": "Pick target",
                        "status": "pending"
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_aod_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "tool_access_request",
                        "inbox_kind": "tool_access_request",
                        "blocked_kind": "tool_access_request",
                        "status": "pending",
                        "principal": "worker1",
                        "tool": "run_shell",
                        "scope": "exec:cargo test",
                        "reason": "Verify crate",
                        "choices": ["allow_once", "allow_session", "amend", "deny"]
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_aod_amend_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "tool_access_request",
                        "inbox_kind": "tool_access_request",
                        "blocked_kind": "tool_access_request",
                        "status": "pending",
                        "principal": "worker1",
                        "tool": "run_shell",
                        "scope": "exec:cargo",
                        "target": "cargo clippy",
                        "reason": "Verify clippy",
                        "choices": ["allow_once", "allow_session", "amend", "deny"]
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-review-u1".into()),
                    tags: vec!["task".into()],
                    owner: "agent:worker2".into(),
                    body: json!({
                        "title": "Review API polish",
                        "description": "Approve unified inbox changes",
                        "status": "in_review",
                        "owner": "worker2",
                        "reviewers": ["human"],
                        "required_approvals": 1
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-changes-u1".into()),
                    tags: vec!["task".into()],
                    owner: "agent:worker2".into(),
                    body: json!({
                        "title": "Review changes path",
                        "description": "Request changes regression",
                        "status": "in_review",
                        "owner": "worker2",
                        "reviewers": ["human"],
                        "required_approvals": 1
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_dig_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "digest",
                        "inbox_kind": "digest",
                        "blocked_kind": "digest",
                        "agent": "cron",
                        "title": "Proactive Cron Digest",
                        "summary": "All nightly checks passed",
                        "source": "cron.tick",
                        "status": "pending"
                    }),
                },
            ] {
                store.commit(&[], &[op]).unwrap();
            }
        },
        |c| c,
    )
    .await;

    // 1. Unified GET /api/inbox returns all 4 categories with `by_kind` counts and `blocked_kind`.
    let list_res = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    assert_eq!(list_res.status, 200);
    let body: Value = serde_json::from_str(list_res.body()).unwrap();
    assert_eq!(body["pending_count"], 6);
    assert_eq!(body["by_kind"]["input_request"], 1);
    assert_eq!(body["by_kind"]["tool_access_request"], 2);
    assert_eq!(body["by_kind"]["review_request"], 2);
    assert_eq!(body["by_kind"]["digest"], 1);
    assert_eq!(body["items"].as_array().unwrap().len(), 6);

    // 2. Resolve tool_access_request (`allow_session` + `amend` with `amended_target`); double-respond -> 409.
    let aod_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"decision":"allow_session"}"#),
    )
    .await;
    assert_eq!(aod_res.status, 200);
    let aod_json: Value = serde_json::from_str(aod_res.body()).unwrap();
    assert_eq!(aod_json["item"]["kind"], "tool_access_request");
    assert_eq!(aod_json["item"]["blocked_kind"], "tool_access_request");
    assert_ne!(aod_json["item"]["status"], "pending");

    let amend_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_amend_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"decision":"amend","amended_target":"cargo test"}"#),
    )
    .await;
    assert_eq!(amend_res.status, 200);
    let grants = impromptu_services::tool_access::list_active_tool_grants(
        &store,
        Some("worker1"),
        impromptu_store::epoch_now_ms(),
    )
    .unwrap();
    assert!(
        grants.iter().any(|g| g.target.as_deref() == Some("cargo test")),
        "expected ToolGrant with amended_target='cargo test', got {grants:?}"
    );

    let aod_dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"decision":"deny"}"#),
    )
    .await;
    assert_eq!(aod_dup.status, 409);

    // 3. Approve + Request-Changes on in_review tasks; `changes` task remains visible in `status=resolved` with verdict & comment.
    let rev_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-review-u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"verdict":"approve","comment":"ship it"}"#),
    )
    .await;
    assert_eq!(rev_res.status, 200);
    let task_node = store.node_get("task-review-u1").unwrap().unwrap();
    assert_eq!(task_node.body["status"], "approved");

    let changes_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-changes-u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"verdict":"changes","comment":"needs test"}"#),
    )
    .await;
    assert_eq!(changes_res.status, 200);
    assert_eq!(store.node_get("task-changes-u1").unwrap().unwrap().body["status"], "in_progress");

    let resolved_list = raw_http(u.addr, "GET", "/api/inbox?status=resolved", &[], None).await;
    let resolved_json: Value = serde_json::from_str(resolved_list.body()).unwrap();
    let changes_item = resolved_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "task-changes-u1")
        .expect("changes-reviewed task must remain visible in resolved inbox");
    assert_eq!(changes_item["verdict"], "changes");
    assert_eq!(changes_item["comment"], "needs test");
    let rev_dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-review-u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"verdict":"changes"}"#),
    )
    .await;
    assert_eq!(rev_dup.status, 409);

    // 4. Acknowledge proactive digest -> status becomes `resolved`; double-ack -> 409.
    let dig_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_dig_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"action":"acknowledge"}"#),
    )
    .await;
    assert_eq!(dig_res.status, 200);
    let dig_node = store.node_get("inbox_dig_u1").unwrap().unwrap();
    assert_eq!(dig_node.body["status"], "resolved");
    let dig_dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_dig_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"action":"dismiss"}"#),
    )
    .await;
    assert_eq!(dig_dup.status, 409);

    // Only the unanswered input_request remains pending.
    let final_list = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    let final_json: Value = serde_json::from_str(final_list.body()).unwrap();
    assert_eq!(final_json["pending_count"], 1);
    assert_eq!(final_json["by_kind"]["input_request"], 1);
    assert_eq!(final_json["by_kind"]["tool_access_request"], 0);
    assert_eq!(final_json["by_kind"]["review_request"], 0);
    assert_eq!(final_json["by_kind"]["digest"], 0);

    u.end().await;
}

#[tokio::test]
async fn typed_waiting_on_projections_and_ui_commit_validation() {
    use impromptu_store::{human_caller, Caller, Handle};
    use impromptu_swarm::{
        configure_swarm_store, fork_conversation, reply_in_store, set_waiting_on, ForkReq,
        ReplyReq, SetWaitingOnReq, WaitTarget, WaitTargetView, EDGE_KIND_DERIVED_FROM,
        WAITING_TAG_PREFIX,
    };

    let (u, _db, store) = Ui::start_seeded("waiting_projections.db", |_, _| {}, |c| c).await;
    configure_swarm_store(&store);
    let human = human_caller();
    let worker = Caller::new("agent:worker1");
    let t_alice = WaitTarget::parse("human:alice").unwrap();
    let t_owner = WaitTarget::parse("human:owner").unwrap();
    let t_ci = WaitTarget::parse("external:ci").unwrap();
    let t_rev = WaitTarget::parse("role:reviewer").unwrap();
    let bad_tag = format!("{WAITING_TAG_PREFIX}foo:bar");
    let bad_dash = format!("-{WAITING_TAG_PREFIX}human:owner");
    let bad_case = format!("{WAITING_TAG_PREFIX}human:Alice");

    // Seed inbox node, message thread + reply, derived task, and forked branch with waits.
    store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox_wait_1".into()),
                tags: vec!["inbox".into(), t_owner.to_tag(), t_alice.to_tag()],
                owner: "agent:worker1".into(),
                body: json!({
                    "kind": "input_request",
                    "inbox_kind": "input_request",
                    "prompt": "Approve?",
                    "status": "pending",
                }),
            }],
        )
        .unwrap();

    let root = reply_in_store(
        &store,
        &worker,
        ReplyReq {
            body: "Need sign-off".into(),
            waiting_on: vec!["human:alice".into(), "external:ci".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    let reply = reply_in_store(
        &store,
        &worker,
        ReplyReq {
            body: "Also review".into(),
            thread_id: Some(root.id.clone()),
            waiting_on: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message;

    store
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-wait-1".into()),
                    tags: vec![
                        "task".into(),
                        "status:in_progress".into(),
                        t_alice.to_tag(),
                        t_ci.to_tag(),
                    ],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "title": "Ship typed waits",
                        "status": "in_progress",
                        "priority": 1,
                        "origin_message_id": root.id,
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:worker1".into(),
                    src: "task-wait-1".into(),
                    dst: Handle::Node(root.id.clone()),
                    kind: Some(EDGE_KIND_DERIVED_FROM.into()),
                },
            ],
        )
        .unwrap();

    let forked = fork_conversation(
        &store,
        &human,
        ForkReq {
            parent_id: root.id.clone(),
            title: Some("Alt branch".into()),
            ..Default::default()
        },
    )
    .unwrap();
    set_waiting_on(
        &store,
        &human,
        SetWaitingOnReq {
            node_id: forked.branch.id.clone(),
            add: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // 1. GET /api/inbox projects sorted `WaitTargetView`s.
    let inbox_r = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    assert_eq!(inbox_r.status, 200);
    let inbox_j: Value = serde_json::from_str(inbox_r.body()).unwrap();
    let inbox_item = inbox_j["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "inbox_wait_1")
        .unwrap();
    let inbox_waits: Vec<WaitTargetView> =
        serde_json::from_value(inbox_item["waiting_on"].clone()).unwrap();
    assert_eq!(
        inbox_waits,
        vec![WaitTargetView::from(&t_alice), WaitTargetView::from(&t_owner)]
    );
    assert_eq!(
        inbox_item["waiting_on"][0],
        json!({ "kind": "human", "id": "alice", "wait_target": "human:alice" })
    );

    // 2. GET /api/feed (channel + thread + `derived_goals`) projects `WaitTargetView` with `since_ms`.
    let feed_r = raw_http(u.addr, "GET", "/api/feed", &[], None).await;
    assert_eq!(feed_r.status, 200);
    let feed_j: Value = serde_json::from_str(feed_r.body()).unwrap();
    let post = feed_j["posts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == root.id)
        .unwrap();
    let post_waits: Vec<WaitTargetView> =
        serde_json::from_value(post["waiting_on"].clone()).unwrap();
    assert_eq!(post_waits.len(), 2);
    assert_eq!(post_waits[0].wait_target, t_alice);
    assert!(post_waits[0].since_ms.is_some());
    assert_eq!(post_waits[1].wait_target, t_ci);
    let dg_waits: Vec<WaitTargetView> =
        serde_json::from_value(feed_j["derived_goals"][&root.id][0]["waiting_on"].clone()).unwrap();
    assert_eq!(dg_waits, vec![WaitTargetView::from(&t_alice), WaitTargetView::from(&t_ci)]);

    let tfeed_r = raw_http(
        u.addr,
        "GET",
        &format!("/api/feed?thread_root_id={}", root.id),
        &[],
        None,
    )
    .await;
    assert_eq!(tfeed_r.status, 200);
    let tfeed_j: Value = serde_json::from_str(tfeed_r.body()).unwrap();
    let root_waits: Vec<WaitTargetView> =
        serde_json::from_value(tfeed_j["root"]["waiting_on"].clone()).unwrap();
    assert_eq!(root_waits.len(), 2);
    let rep_val = tfeed_j["replies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == reply.id)
        .unwrap();
    let rep_waits: Vec<WaitTargetView> =
        serde_json::from_value(rep_val["waiting_on"].clone()).unwrap();
    assert_eq!(rep_waits.len(), 1);
    assert_eq!(rep_waits[0].wait_target, t_rev);

    // 3. GET /api/threads/branches & /api/threads/{id}/lineage project `waiting_on`.
    let br_r = raw_http(u.addr, "GET", "/api/threads/branches", &[], None).await;
    assert_eq!(br_r.status, 200);
    let br_j: Value = serde_json::from_str(br_r.body()).unwrap();
    assert_eq!(
        br_j["items"][0]["waiting_on"],
        json!([{ "kind": "human", "id": "owner", "wait_target": "human:owner" }])
    );
    let lin_r = raw_http(
        u.addr,
        "GET",
        &format!("/api/threads/{}/lineage", forked.branch.id),
        &[],
        None,
    )
    .await;
    assert_eq!(lin_r.status, 200);
    let lin_j: Value = serde_json::from_str(lin_r.body()).unwrap();
    assert_eq!(
        lin_j["waiting_on"],
        json!([{ "kind": "human", "id": "owner", "wait_target": "human:owner" }])
    );
    let lin_root = lin_j["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == root.id)
        .unwrap();
    let lin_root_waits: Vec<WaitTargetView> =
        serde_json::from_value(lin_root["waiting_on"].clone()).unwrap();
    assert_eq!(lin_root_waits, vec![WaitTargetView::from(&t_alice), WaitTargetView::from(&t_ci)]);

    // 4. GET /api/tasks and GET /api/tasks/{id} project `waiting_on` (compatible with tasks UI).
    let tasks_r = raw_http(u.addr, "GET", "/api/tasks?view=all", &[], None).await;
    assert_eq!(tasks_r.status, 200);
    let tasks_j: Value = serde_json::from_str(tasks_r.body()).unwrap();
    let task_row = tasks_j["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "task-wait-1")
        .unwrap();
    let task_row_waits: Vec<WaitTargetView> =
        serde_json::from_value(task_row["waiting_on"].clone()).unwrap();
    assert_eq!(task_row_waits.len(), 2);
    assert_eq!(task_row_waits[0].wait_target, t_alice);
    assert!(task_row_waits[0].since_ms.is_some());
    assert_eq!(task_row_waits[1].wait_target, t_ci);
    let task_r = raw_http(u.addr, "GET", "/api/tasks/task-wait-1", &[], None).await;
    assert_eq!(task_r.status, 200);
    let task_j: Value = serde_json::from_str(task_r.body()).unwrap();
    let task_detail_waits: Vec<WaitTargetView> =
        serde_json::from_value(task_j["task"]["waiting_on"].clone()).unwrap();
    assert_eq!(task_detail_waits.len(), 2);
    assert_eq!(task_detail_waits[0].wait_target, t_alice);
    assert!(task_detail_waits[0].since_ms.is_some());
    assert_eq!(task_detail_waits[1].wait_target, t_ci);

    // 5. UI write endpoints reject malformed wait tags with HTTP 400 (even without OOP swarm hook).
    let ct = [("content-type", "application/json")];
    for (path, body) in [
        ("/api/node", json!({ "id": "ui-bad-node", "tags": ["note", bad_case], "body": {} })),
        (
            "/api/commit",
            json!({ "ops": [{ "PutNode": { "id": "ui-bad-1", "tags": ["note", bad_tag], "body": {} } }] }),
        ),
        (
            "/api/commit",
            json!({ "ops": [{ "AddTags": { "id": "task-wait-1", "tags": [bad_dash] } }] }),
        ),
        (
            "/api/commit",
            json!({ "ops": [{ "RemoveTags": { "id": "task-wait-1", "tags": [bad_tag] } }] }),
        ),
        ("/api/tags", json!({ "tag": bad_case })),
        ("/api/tags/apply", json!({ "node_id": "task-wait-1", "add": [bad_tag] })),
        ("/api/tags/apply", json!({ "node_ids": ["task-wait-1"], "remove": [bad_tag] })),
        ("/api/tags/merge", json!({ "source_tag": "topic", "target_tag": bad_tag })),
        ("/api/tasks", json!({ "title": "Bad tag task", "tags": [bad_tag] })),
    ] {
        let s = body.to_string();
        let r = raw_http(u.addr, "POST", path, &ct, Some(&s)).await;
        assert_eq!(r.status, 400, "POST {path} with {s} returned {}: {}", r.status, r.body());
    }
    for patch in [
        json!({ "tags": [bad_tag] }),
        json!({ "add_tags": [bad_dash] }),
        json!({ "remove_tags": [bad_tag] }),
    ] {
        let patch_body = patch.to_string();
        let patch_r =
            raw_http(u.addr, "PATCH", "/api/tasks/task-wait-1", &ct, Some(&patch_body)).await;
        assert_eq!(
            patch_r.status,
            400,
            "PATCH /api/tasks with {patch_body} returned {}: {}",
            patch_r.status,
            patch_r.body()
        );
    }

    // 6. GET /api/waiting indexes active waits (resolving reply root & linked task origins,
    //    excluding terminal work), and POST /api/nodes/{id}/waiting clears idempotently
    //    with paired wait.resolved events, CAS, and RBAC/untrusted enforcement.
    store
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-wait-done".into()),
                    tags: vec!["task".into(), "status:cancelled".into(), t_alice.to_tag()],
                    owner: "agent:worker1".into(),
                    body: json!({ "title": "Cancelled", "status": "cancelled", "origin_message_id": root.id }),
                },
                CommitOp::PutNode {
                    id: Some("task-wait-superseded".into()),
                    tags: vec!["task".into(), "status:in_progress".into(), "superseded".into(), t_alice.to_tag()],
                    owner: "agent:worker1".into(),
                    body: json!({ "title": "Superseded", "status": "in_progress", "origin_message_id": root.id }),
                },
            ],
        )
        .unwrap();
    let wait_r = raw_http(u.addr, "GET", "/api/waiting", &[], None).await;
    assert_eq!(wait_r.status, 200, "GET /api/waiting: {}", wait_r.body());
    let wait_j: Value = serde_json::from_str(wait_r.body()).unwrap();
    assert_eq!(wait_j["ok"], true);
    let wait_items = wait_j["items"].as_array().unwrap();
    assert!(wait_items.iter().all(|i| i["node_id"] != "task-wait-done" && i["node_id"] != "task-wait-superseded"));
    let w_rep = wait_items.iter().find(|i| i["node_id"] == reply.id).unwrap();
    assert_eq!(w_rep["kind"], "message");
    assert_eq!(w_rep["thread_id"], root.id);
    assert_eq!(w_rep["waiting_on"][0]["wait_target"], "role:reviewer");
    let w_task = wait_items.iter().find(|i| i["node_id"] == "task-wait-1").unwrap();
    assert_eq!(w_task["kind"], "task");
    assert!(w_task["linked_message_ids"].as_array().unwrap().contains(&json!(root.id)));

    // Untrusted, mismatched node_id, embedded store, malformed target, missing node, and stale CAS.
    let untrusted_r = raw_http(
        u.addr,
        "POST",
        &format!("/api/nodes/{}/waiting", root.id),
        &[("content-type", "application/json"), ("x-impromptu-provenance", "untrusted_data")],
        Some(r#"{"remove":["human:alice"]}"#),
    )
    .await;
    assert_eq!(untrusted_r.status, 403, "untrusted: {}", untrusted_r.body());
    let mismatch_r = raw_http(
        u.addr,
        "POST",
        &format!("/api/nodes/{}/waiting", root.id),
        &ct,
        Some(r#"{"node_id":"other","remove":["human:alice"]}"#),
    )
    .await;
    assert_eq!(mismatch_r.status, 400);
    let bad_store_r = raw_http(
        u.addr,
        "POST",
        &format!("/api/nodes/{}/waiting", root.id),
        &ct,
        Some(r#"{"store":"other","remove":["human:alice"]}"#),
    )
    .await;
    assert_eq!(bad_store_r.status, 400);
    let bad_target_r = raw_http(
        u.addr,
        "POST",
        &format!("/api/nodes/{}/waiting", root.id),
        &ct,
        Some(r#"{"remove":["foo:bar"]}"#),
    )
    .await;
    assert_eq!(bad_target_r.status, 400);
    let missing_r = raw_http(
        u.addr,
        "POST",
        "/api/nodes/no-such-wait-node/waiting",
        &ct,
        Some(r#"{"remove":["human:alice"]}"#),
    )
    .await;
    assert_eq!(missing_r.status, 404);
    let cas_r = raw_http(
        u.addr,
        "POST",
        &format!("/api/nodes/{}/waiting", root.id),
        &ct,
        Some(r#"{"remove":["human:alice"],"expected_version":999}"#),
    )
    .await;
    assert_eq!(cas_r.status, 409);

    // Non-human agent cannot directly clear an inbox wait.
    let agent_inbox_r = raw_http(
        u.addr,
        "POST",
        "/api/nodes/inbox_wait_1/waiting",
        &[("content-type", "application/json"), ("x-impromptu-principal", "agent:worker1")],
        Some(r#"{"remove":["human:owner"]}"#),
    )
    .await;
    assert_eq!(agent_inbox_r.status, 403, "agent inbox: {}", agent_inbox_r.body());

    // Clear human:alice on root -> emits exactly 1 wait.resolved; second call is idempotent no-op.
    let before_seq = store.head_seq().unwrap();
    let clr1 = raw_http(
        u.addr,
        "POST",
        &format!("/api/nodes/{}/waiting", root.id),
        &ct,
        Some(r#"{"remove":["human:alice"],"reason":"cleared"}"#),
    )
    .await;
    assert_eq!(clr1.status, 200, "clr1: {}", clr1.body());
    let clr1_j: Value = serde_json::from_str(clr1.body()).unwrap();
    assert_eq!(clr1_j["changed"], true);
    assert_eq!(clr1_j["removed"], json!(["human:alice"]));
    assert_eq!(
        serde_json::from_value::<Vec<WaitTargetView>>(clr1_j["waiting_on"].clone()).unwrap(),
        vec![WaitTargetView::from(&t_ci)]
    );
    let clr2 = raw_http(
        u.addr,
        "POST",
        &format!("/api/nodes/{}/waiting", root.id),
        &ct,
        Some(r#"{"remove":["human:alice"],"reason":"cleared"}"#),
    )
    .await;
    assert_eq!(clr2.status, 200, "clr2: {}", clr2.body());
    let clr2_j: Value = serde_json::from_str(clr2.body()).unwrap();
    assert_eq!(clr2_j["changed"], false);
    assert_eq!(clr2_j["version"], clr1_j["version"]);
    let resolved_evs: Vec<_> = store
        .events_since(before_seq, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == impromptu_swarm::EVENT_WAIT_RESOLVED)
        .collect();
    assert_eq!(resolved_evs.len(), 1);
    assert_eq!(resolved_evs[0].payload["node_id"], root.id);
    assert_eq!(resolved_evs[0].payload["wait_target"], "human:alice");
    assert_eq!(resolved_evs[0].payload["reason"], "cleared");
    assert_eq!(resolved_evs[0].payload["requester"], "agent:worker1");

    u.end().await;
}

#[tokio::test]
async fn goal_and_task_human_waits_surface_in_tasks_api_and_clear_on_commit_reply() {
    use impromptu_store::{human_caller, Caller, Handle};
    use impromptu_swarm::{
        configure_swarm_store, reply_in_store, set_waiting_on, ReplyReq, SetWaitingOnReq,
        WaitTarget, EVENT_WAIT_OPENED, EVENT_WAIT_RESOLVED, WAIT_REASON_REPLIED,
    };

    let (u, _db, store) = Box::pin(Ui::start_seeded(
        "goal_waiting_tasks_api.db",
        |_, _| {},
        |mut c| {
            c.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
            c
        },
    ))
    .await;
    configure_swarm_store(&store);
    let human = human_caller();
    let lead = Caller::new("agent:lead");
    let pm = Caller::new("agent:pm-goal-3");
    let t_owner = WaitTarget::parse("human:owner").unwrap();
    let t_alice = WaitTarget::parse("human:alice").unwrap();
    let t_bob = WaitTarget::parse("human:bob").unwrap();

    // Seed human-originated thread root (owner=human:owner, author=human:alice), `goal-3`
    // (tagged `goal` without `task`), a `bob`-only goal, and an `in_progress` task waiting on alice.
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-root-3".into()),
                tags: vec!["message".into()],
                owner: "human:owner".into(),
                body: json!({
                    "body": "Ship the standalone server and app today.",
                    "author": "human:alice",
                    "created_at": 1_000,
                }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("goal-3".into()),
                    tags: vec!["goal".into(), "status:active".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Ship standalone server and app",
                        "status": "active",
                        "owner": "agent:pm-goal-3",
                        "origin_message_id": "msg-root-3",
                        "origin_thread_id": "msg-root-3",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "goal-3".into(),
                    dst: Handle::Node("msg-root-3".into()),
                    kind: Some("derived_from".into()),
                },
                CommitOp::PutNode {
                    id: Some("goal-bob".into()),
                    tags: vec!["goal".into(), "status:active".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "Awaiting Bob only", "status": "active" }),
                },
            ],
        )
        .unwrap();
    set_waiting_on(
        &store,
        &lead,
        SetWaitingOnReq {
            node_id: "goal-bob".into(),
            set: Some(vec!["human:bob".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-alice-wait".into()),
                    tags: vec!["task".into(), "status:in_progress".into(), t_alice.to_tag()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "Confirm API shape", "status": "in_progress" }),
                },
                CommitOp::PutNode {
                    id: Some("task-dec-nodup".into()),
                    tags: vec!["task".into(), "status:needs_decision".into(), t_owner.to_tag()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "Already needs_decision", "status": "needs_decision" }),
                },
            ],
        )
        .unwrap();

    // PM asks a decision on `origin_thread_id` with `waiting_on: ["human:owner", "human:alice"]`.
    let before_ask = store.head_seq().unwrap();
    let ask = reply_in_store(
        &store,
        &pm,
        ReplyReq {
            thread_id: Some("msg-root-3".into()),
            node_id: Some("msg-root-3".into()),
            body: "Want me to switch defaults to org.example.app now?".into(),
            waiting_on: vec!["human:owner".into(), "human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(store
        .events_since(before_ask, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_WAIT_OPENED && e.target == "goal-3"));

    // Viewer `alice` sees `goal-3`, `task-alice-wait`, and `task-dec-nodup` (3 total, no double-count),
    // and does NOT see `goal-bob`.
    let as_alice = [("x-forwarded-user", "alice")];
    let as_bob = [("x-forwarded-user", "bob")];
    for view in ["global", "all", "attention", "needs_you"] {
        let r = raw_http(u.addr, "GET", &format!("/api/tasks?view={view}"), &as_alice, None).await;
        assert_eq!(r.status, 200, "view={view}: {}", r.body());
        let j: Value = serde_json::from_str(r.body()).unwrap();
        let rows = j["tasks"].as_array().unwrap();
        let ids: Vec<&str> = rows.iter().filter_map(|t| t["id"].as_str()).collect();
        assert!(ids.contains(&"goal-3"), "view={view} missing goal-3: {ids:?}");
        assert!(ids.contains(&"task-alice-wait"), "view={view} missing task-alice-wait: {ids:?}");
        assert!(ids.contains(&"task-dec-nodup"), "view={view} missing task-dec-nodup: {ids:?}");
        assert!(!ids.contains(&"goal-bob"), "view={view} leaked goal-bob to alice: {ids:?}");
        assert_eq!(j["total"], 3, "view={view} total: {j}");
        let g3 = rows.iter().find(|t| t["id"] == "goal-3").unwrap();
        assert_eq!(g3["attention_reason"], "decision", "view={view}: {g3}");
        assert_eq!(
            g3["attention"]["ask"],
            "Want me to switch defaults to org.example.app now?",
            "view={view}: {g3}"
        );
    }

    let sum_alice_r = raw_http(
        u.addr,
        "GET",
        "/api/tasks/summary?preset=needs_decision",
        &as_alice,
        None,
    )
    .await;
    assert_eq!(sum_alice_r.status, 200);
    let sum_alice: Value = serde_json::from_str(sum_alice_r.body()).unwrap();
    assert_eq!(sum_alice["needs_decision_count"], 3, "{sum_alice}");
    assert_eq!(sum_alice["attention_count"], 3, "{sum_alice}");
    assert_eq!(sum_alice["needs_you_counts"]["decision"], 3, "{sum_alice}");
    assert_eq!(sum_alice["count"], 3, "{sum_alice}");
    assert_eq!(sum_alice["hidden"], false);

    // Viewer `bob` sees `goal-3` (generic owner), `goal-bob`, and `task-dec-nodup`, not `task-alice-wait`.
    let bob_attn_r = raw_http(u.addr, "GET", "/api/tasks?view=attention", &as_bob, None).await;
    assert_eq!(bob_attn_r.status, 200);
    let bob_attn: Value = serde_json::from_str(bob_attn_r.body()).unwrap();
    let bob_ids: Vec<&str> = bob_attn["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(bob_ids.contains(&"goal-bob") && bob_ids.contains(&"goal-3"), "{bob_ids:?}");
    assert!(!bob_ids.contains(&"task-alice-wait"), "{bob_ids:?}");
    assert!(store.node_get("goal-bob").unwrap().unwrap().has_tag(&t_bob.to_tag()));

    // `GET /api/tasks/goal-3` returns projected detail with `body`-backed origin snippet.
    let det_r = raw_http(u.addr, "GET", "/api/tasks/goal-3", &as_alice, None).await;
    assert_eq!(det_r.status, 200, "{}", det_r.body());
    let det: Value = serde_json::from_str(det_r.body()).unwrap();
    assert_eq!(det["task"]["status"], "needs_decision");
    assert_eq!(det["task"]["attention_reason"], "decision");
    assert_eq!(det["origins"][0]["text"], "Ship the standalone server and app today.");
    assert_eq!(det["task"]["waiting_on"].as_array().unwrap().len(), 2);
    assert_eq!(det["thread_id"], "msg-root-3");

    // Standalone `/api/commit` human reply targeting `msg-root-3` (no `Swarm` hook installed on
    // `Ui::start_seeded`) clears both the child reply and `goal-3` with paired `wait.resolved`.
    let before_commit = store.head_seq().unwrap();
    let commit_body = json!({
        "client_op_id": "op-alice-reply-1",
        "ops": [
            {
                "PutNode": {
                    "id": "msg-reply-3",
                    "tags": ["message"],
                    "body": {
                        "body": "Yeah let's do it.",
                        "author": "human:alice",
                        "thread_id": "msg-root-3",
                        "reply_to": "msg-root-3",
                        "created_at": 2_000
                    }
                }
            },
            {
                "PutEdge": {
                    "src": "msg-reply-3",
                    "dst": "node:msg-root-3",
                    "kind": "replies_to"
                }
            }
        ]
    })
    .to_string();
    let cr = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("content-type", "application/json")],
        Some(&commit_body),
    )
    .await;
    assert_eq!(cr.status, 200, "{}", cr.body());

    let wait_r = raw_http(u.addr, "GET", "/api/waiting", &[], None).await;
    let wait_j: Value = serde_json::from_str(wait_r.body()).unwrap();
    let wait_items = wait_j["items"].as_array().unwrap();
    assert!(wait_items.iter().all(|i| i["node_id"] != "goal-3" && i["node_id"] != ask.message.id));
    let resolved: Vec<_> = store
        .events_since(before_commit, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAIT_RESOLVED)
        .collect();
    assert_eq!(resolved.len(), 4);
    assert!(resolved.iter().all(|e| e.payload["reason"] == json!(WAIT_REASON_REPLIED)));

    let sum_after_r = raw_http(
        u.addr,
        "GET",
        "/api/tasks/summary?preset=needs_decision",
        &as_alice,
        None,
    )
    .await;
    let sum_after: Value = serde_json::from_str(sum_after_r.body()).unwrap();
    assert_eq!(sum_after["needs_decision_count"], 2, "{sum_after}");
    assert_eq!(sum_after["needs_you_counts"]["decision"], 2, "{sum_after}");
    let attn_after_r = raw_http(u.addr, "GET", "/api/tasks?view=attention", &as_alice, None).await;
    let attn_after: Value = serde_json::from_str(attn_after_r.body()).unwrap();
    assert!(attn_after["tasks"].as_array().unwrap().iter().all(|t| t["id"] != "goal-3"));

    // Re-open via `set_waiting_on` (flips legacy goal to `status:waiting_on_human`), verify
    // metadata PATCH rejects cleanly without posting a reply, and resume via `PATCH /api/tasks/goal-3`
    // (the Tasks UI "Reply to unblock" path) -> posts reply on `msg-root-3` and clears the wait.
    let reopened = set_waiting_on(
        &store,
        &pm,
        SetWaitingOnReq {
            node_id: "goal-3".into(),
            set: Some(vec!["human:owner".into(), "human:alice".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(store.node_get("goal-3").unwrap().unwrap().has_tag("status:waiting_on_human"));
    let seq_before_bad = store.head_seq().unwrap();
    let bad_patch = json!({
        "expected_version": reopened.version,
        "title": "Rename legacy goal",
        "comment": "Should not be posted."
    })
    .to_string();
    let bad_r = raw_http(
        u.addr,
        "PATCH",
        "/api/tasks/goal-3",
        &[("content-type", "application/json"), ("x-forwarded-user", "alice")],
        Some(&bad_patch),
    )
    .await;
    assert_eq!(bad_r.status, 400, "{}", bad_r.body());
    assert_eq!(store.head_seq().unwrap(), seq_before_bad);
    let patch_body = json!({
        "expected_version": reopened.version,
        "status": "in_progress",
        "comment": "Approved, go ahead."
    })
    .to_string();
    let pr = raw_http(
        u.addr,
        "PATCH",
        "/api/tasks/goal-3",
        &[("content-type", "application/json"), ("x-forwarded-user", "alice")],
        Some(&patch_body),
    )
    .await;
    assert_eq!(pr.status, 200, "{}", pr.body());
    let pj: Value = serde_json::from_str(pr.body()).unwrap();
    assert_eq!(pj["task"]["status"], "in_progress");
    assert_eq!(pj["task"]["waiting_on"], json!([]));
    assert!(pj["reply_id"].as_str().is_some(), "{pj}");

    // Also cover the Global/drawer `PATCH` `{ status: "in_progress", reply }` payload (keeping
    // another human's wait intact until they reply, then clearing cleanly).
    let reopened_two = set_waiting_on(
        &store,
        &pm,
        SetWaitingOnReq {
            node_id: "goal-3".into(),
            set: Some(vec!["human:alice".into(), "human:bob".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let reply_alice = json!({
        "expected_version": reopened_two.version,
        "status": "in_progress",
        "reply": "Alice approves."
    })
    .to_string();
    let ra = raw_http(
        u.addr,
        "PATCH",
        "/api/tasks/goal-3",
        &[("content-type", "application/json"), ("x-forwarded-user", "alice")],
        Some(&reply_alice),
    )
    .await;
    assert_eq!(ra.status, 200, "{}", ra.body());
    let raj: Value = serde_json::from_str(ra.body()).unwrap();
    assert_eq!(raj["task"]["status"], "needs_decision", "{raj}");
    assert_eq!(raj["task"]["waiting_on"].as_array().unwrap().len(), 1, "{raj}");
    assert_eq!(raj["task"]["waiting_on"][0]["wait_target"], "human:bob");
    let reply_bob = json!({
        "expected_version": raj["node_version"],
        "status": "in_progress",
        "reply": "Bob approves."
    })
    .to_string();
    let rb = raw_http(
        u.addr,
        "PATCH",
        "/api/tasks/goal-3",
        &[("content-type", "application/json"), ("x-forwarded-user", "bob")],
        Some(&reply_bob),
    )
    .await;
    assert_eq!(rb.status, 200, "{}", rb.body());
    let rbj: Value = serde_json::from_str(rb.body()).unwrap();
    assert_eq!(rbj["task"]["status"], "in_progress", "{rbj}");
    assert_eq!(rbj["task"]["waiting_on"], json!([]));

    u.end().await;
}

#[tokio::test]
async fn inbox_task_review_uses_canonical_task_review_preserving_tags_owner_edges_and_self_veto() {
    use impromptu_store::{Caller, Handle};
    use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
    use impromptu_swarm::{
        EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY,
    };

    let (u, _, store) = Ui::start_seeded("canon_inbox_task_review", |_, _| {}, |cfg| cfg).await;
    let edges_of = |st: &impromptu_store::Store, tid: &str, kind: &str| {
        st.edge_list(None, Some(&format!("node:{tid}")))
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == kind)
            .collect::<Vec<_>>()
    };
    let ct = [("content-type", "application/json")];

    let worker = Caller::new("agent:worker-impl");
    let human = Caller::new("human:owner");
    let peer = Caller::new("agent:reviewer-peer");

    // 1. Multi-reviewer (quorum = 2) task with rich tags + `owner = agent:worker-impl`.
    store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-canon-q2".into()),
                    tags: vec![
                        "task".into(),
                        "status:in_review".into(),
                        "priority:p0".into(),
                        "channel:impromptu".into(),
                        "waiting:human:owner".into(),
                    ],
                    owner: "agent:worker-impl".into(),
                    body: json!({
                        "title": "Unify review engine",
                        "status": "in_review",
                        "owner": "agent:worker-impl",
                        "required_approvals": 2,
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:worker-impl".into(),
                    src: "agent:worker-impl".into(),
                    dst: Handle::Node("task-canon-q2".into()),
                    kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                },
            ],
        )
        .unwrap();
    store
        .edge_put_kind(
            &human,
            "human:owner",
            &Handle::Node("task-canon-q2".into()),
            EDGE_KIND_REVIEW_BY,
        )
        .unwrap();
    store
        .edge_put_kind(
            &peer,
            "agent:reviewer-peer",
            &Handle::Node("task-canon-q2".into()),
            EDGE_KIND_REVIEW_BY,
        )
        .unwrap();

    // 1a. First inbox approve (1/2) + duplicate approve (still 1/2): preserves tags & `node.owner`,
    //     clears `waiting:human:owner`, and writes canonical `approves` edge + `review` node.
    for msg in ["lgtm 1/2", "dup lgtm"] {
        let res = raw_http(
            u.addr,
            "POST",
            "/api/inbox/task-canon-q2/respond",
            &ct,
            Some(&json!({ "verdict": "approve", "comment": msg }).to_string()),
        )
        .await;
        assert_eq!(res.status, 200, "body={}", res.body());
    }
    let mid = store.node_get("task-canon-q2").unwrap().unwrap();
    assert_eq!(mid.owner, "agent:worker-impl", "must never clobber node.owner");
    assert!(mid.has_tag("status:in_review") && !mid.has_tag("status:approved"));
    assert!(mid.has_tag("priority:p0") && mid.has_tag("channel:impromptu"));
    assert!(!mid.has_tag("waiting:human:owner"));
    let approve_edges = edges_of(&store, "task-canon-q2", EDGE_KIND_APPROVES);
    assert_eq!(approve_edges.len(), 1);
    assert_eq!(approve_edges[0].src, "human:owner");

    // 1b. Peer approves -> reaches 2/2 quorum seamlessly on the same canonical edge set!
    task_review(
        &store,
        &peer,
        TaskReviewReq {
            task_id: "task-canon-q2".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("lgtm 2/2".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    let approved = store.node_get("task-canon-q2").unwrap().unwrap();
    assert_eq!(approved.owner, "agent:worker-impl");
    assert!(approved.has_tag("status:approved") && !approved.has_tag("status:in_review"));
    assert!(approved.has_tag("priority:p0") && approved.has_tag("channel:impromptu"));
    assert_eq!(approved.body["status"], "approved");

    // 2. Single-reviewer (1/1) inbox approve updates BOTH `status:approved` tag and `body.status`
    //    with zero stale `status:in_review`, preserving `node.owner` and non-status tags.
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-canon-q1".into()),
                tags: vec![
                    "task".into(),
                    "status:in_review".into(),
                    "priority:p1".into(),
                    "channel:impromptu".into(),
                ],
                owner: "agent:worker-impl".into(),
                body: json!({
                    "title": "Single pass task",
                    "status": "in_review",
                    "owner": "agent:worker-impl",
                    "reviewers": ["human:owner"],
                    "required_approvals": 1,
                }),
            }],
        )
        .unwrap();
    let r_q1 = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-canon-q1/respond",
        &ct,
        Some(r#"{"verdict":"approve","comment":"clean ship"}"#),
    )
    .await;
    assert_eq!(r_q1.status, 200, "body={}", r_q1.body());
    let n_q1 = store.node_get("task-canon-q1").unwrap().unwrap();
    assert_eq!(n_q1.owner, "agent:worker-impl");
    assert!(n_q1.has_tag("status:approved") && !n_q1.has_tag("status:in_review"));
    assert!(n_q1.has_tag("priority:p1") && n_q1.has_tag("channel:impromptu"));
    assert_eq!(n_q1.body["status"], "approved");
    assert_eq!(edges_of(&store, "task-canon-q1", EDGE_KIND_APPROVES).len(), 1);

    // 3. Inbox `changes` verdict removes `status:in_review`, flips to `status:in_progress`,
    //    preserves `node.owner` & tags, writes `requests_changes` edge + `review` node, and projects
    //    cleanly in `GET /api/inbox?status=resolved`.
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-canon-chg".into()),
                tags: vec!["task".into(), "status:in_review".into(), "priority:p1".into()],
                owner: "agent:worker-impl".into(),
                body: json!({
                    "title": "Changes bounce task",
                    "status": "in_review",
                    "owner": "agent:worker-impl",
                    "reviewers": ["human:owner"],
                    "required_approvals": 1,
                }),
            }],
        )
        .unwrap();
    let r_chg = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-canon-chg/respond",
        &ct,
        Some(r#"{"verdict":"changes","comment":"add edge-case test"}"#),
    )
    .await;
    assert_eq!(r_chg.status, 200, "body={}", r_chg.body());
    let n_chg = store.node_get("task-canon-chg").unwrap().unwrap();
    assert_eq!(n_chg.owner, "agent:worker-impl");
    assert!(n_chg.has_tag("status:in_progress") && !n_chg.has_tag("status:in_review"));
    assert!(n_chg.has_tag("priority:p1"));
    assert_eq!(n_chg.body["status"], "in_progress");
    let chg_edges = edges_of(&store, "task-canon-chg", EDGE_KIND_REQUESTS_CHANGES);
    assert_eq!(chg_edges.len(), 1);
    assert_eq!(chg_edges[0].src, "human:owner");
    let resolved = raw_http(u.addr, "GET", "/api/inbox?status=resolved", &[], None).await;
    let rj: Value = serde_json::from_str(resolved.body()).unwrap();
    let item = rj["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "task-canon-chg")
        .expect("changes-bounced task projected from canonical review node");
    assert_eq!(item["verdict"], "changes");
    assert_eq!(item["comment"], "add edge-case test");

    // 4. Self-approval via inbox UI is rejected (403 FORBIDDEN), leaving task untouched.
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-self-owned".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "human:owner".into(),
                body: json!({
                    "title": "Human-authored task",
                    "status": "in_review",
                    "owner": "human:owner",
                    "reviewers": ["human:owner"],
                    "required_approvals": 1,
                }),
            }],
        )
        .unwrap();
    let r_self = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-self-owned/respond",
        &ct,
        Some(r#"{"verdict":"approve","comment":"self lgtm"}"#),
    )
    .await;
    assert_eq!(
        r_self.status,
        403,
        "expected self-approval 403, got {}: {}",
        r_self.status,
        r_self.body()
    );
    let n_self = store.node_get("task-self-owned").unwrap().unwrap();
    assert!(n_self.has_tag("status:in_review") && !n_self.has_tag("status:approved"));
    assert!(edges_of(&store, "task-self-owned", EDGE_KIND_APPROVES).is_empty());

    // 5. Self-approval via outgoing `assigned_to` (`task -> human:owner`, creator `agent:lead`)
    //    is also rejected (403 FORBIDDEN).
    let lead = Caller::new("agent:lead");
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-self-assigned".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Human-assigned task",
                        "status": "in_review",
                        "required_approvals": 1,
                    }),
                },
                CommitOp::PutEdge {
                    src: "task-self-assigned".into(),
                    dst: Handle::Human("owner".into()),
                    kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                    actor: "agent:lead".into(),
                },
            ],
        )
        .unwrap();
    let r_self_asgn = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-self-assigned/respond",
        &ct,
        Some(r#"{"verdict":"approve","comment":"self lgtm via assigned_to"}"#),
    )
    .await;
    assert_eq!(
        r_self_asgn.status,
        403,
        "expected assigned_to self-approval 403, got {}: {}",
        r_self_asgn.status,
        r_self_asgn.body()
    );
    let n_self_asgn = store.node_get("task-self-assigned").unwrap().unwrap();
    assert!(n_self_asgn.has_tag("status:in_review") && !n_self_asgn.has_tag("status:approved"));
    assert!(edges_of(&store, "task-self-assigned", EDGE_KIND_APPROVES).is_empty());

    u.end().await;
}

#[tokio::test]
async fn unified_inbox_projects_and_resolves_all_four_attention_reasons_without_duplicates() {
    use impromptu_services::inbox::{
        create_decision_inbox_node, create_inbox_node_and_emit, DecisionInboxReq,
        DecisionPromptKind, InboxCreateSpec, DIGEST_CREATED_EVENT, INBOX_KIND_DIGEST,
    };
    use impromptu_store::{Caller, Handle, NodePutReq};
    use impromptu_swarm::{
        configure_swarm_store, set_waiting_on_typed, AttentionReason, AwaitsEdge, SetWaitingOnReq,
        EDGE_KIND_APPROVES,
    };

    let (u, _, store) = Ui::start_seeded(
        "unified_inbox_four_attention",
        |s, _| {
            configure_swarm_store(s);
            let _ = s.register_schema_provider(&impromptu_services::InboxGraphSchemas);
        },
        |c| c,
    )
    .await;
    let ct = [("content-type", "application/json")];
    let worker = Caller::agent("worker1").unwrap();
    let awaits_of = |st: &impromptu_store::Store, nid: &str| {
        st.edges_typed::<AwaitsEdge>(Some(nid), None).unwrap()
    };
    let approves_of = |st: &impromptu_store::Store, tid: &str| {
        st.edge_list(None, Some(&format!("node:{tid}")))
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EDGE_KIND_APPROVES)
            .collect::<Vec<_>>()
    };

    // 1. Decision: task waiting on human + linked canonical `decision_request` InboxNode via
    // `inbox_for` -> edge case 1: unified inbox surfaces ONLY the InboxNode (zero duplicates).
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("task-attn-dec".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                body: json!({
                    "title": "Decision-blocked task",
                    "status": "blocked",
                    "owner": "agent:worker1",
                }),
                ..Default::default()
            },
        )
        .unwrap();
    set_waiting_on_typed(
        &store,
        &worker,
        SetWaitingOnReq {
            node_id: "task-attn-dec".into(),
            set: Some(vec!["role:human".into()]),
            reason: Some("blocked on decision".into()),
            attention_reason: Some(AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    let (dec_id, _) = create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            decision_kind: DecisionPromptKind::Choice,
            question: "Ship option A or B?".into(),
            title: Some("Architecture ruling".into()),
            context: None,
            options: vec!["Option A".into(), "Option B".into()],
            requested_by: "agent:worker1".into(),
            target_handles: vec!["role:human".into()],
            subject: Some(Handle::Node("task-attn-dec".into())),
            metadata: None,
        },
    )
    .unwrap();

    // 2. Review: task in `in_review` naming human reviewer -> resolved via canonical `task_review`.
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("task-attn-rev".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({
                    "title": "Review-ready task",
                    "status": "in_review",
                    "owner": "agent:worker1",
                    "reviewers": ["role:human"],
                    "required_approvals": 1,
                }),
                ..Default::default()
            },
        )
        .unwrap();
    set_waiting_on_typed(
        &store,
        &worker,
        SetWaitingOnReq {
            node_id: "task-attn-rev".into(),
            set: Some(vec!["role:human".into()]),
            reason: Some("ready for review".into()),
            attention_reason: Some(AttentionReason::Review),
            ..Default::default()
        },
    )
    .unwrap();

    // 3. Triage: pending digest InboxNode (`attention:triage`).
    let (dig_id, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_digest",
            node_owner: "agent:lead".into(),
            event_kind: DIGEST_CREATED_EVENT.to_string(),
            event_actor: "agent:lead".into(),
            handles: vec!["role:human".into()],
        },
        |id| {
            json!({
                "request_id": id,
                "inbox_kind": INBOX_KIND_DIGEST,
                "status": "pending",
                "title": "Wave 2 checkpoint digest",
                "prompt": "All 4 checks green.",
                "principal": "agent:lead",
            })
        },
    )
    .unwrap();

    // 4. Stalled: worker-stalled task escalated to human (`attention:stalled`).
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("task-attn-stalled".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({
                    "title": "Stalled worker task",
                    "status": "in_progress",
                    "owner": "agent:worker1",
                    "stalled": true,
                }),
                ..Default::default()
            },
        )
        .unwrap();
    set_waiting_on_typed(
        &store,
        &worker,
        SetWaitingOnReq {
            node_id: "task-attn-stalled".into(),
            set: Some(vec!["role:human".into()]),
            reason: Some("lease expired after max retries".into()),
            attention_reason: Some(AttentionReason::Stalled),
            ..Default::default()
        },
    )
    .unwrap();

    // 5. Fail-closed autonomous agent handoffs (`waiting:agent:worker1`, `waiting:role:reviewer`)
    // MUST NEVER leak into the human `/api/inbox` queue unless explicitly escalated to human.
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("task-agent-only".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({
                    "title": "Autonomous reviewer handoff",
                    "status": "in_review",
                    "owner": "agent:worker1",
                    "reviewers": ["agent:reviewer1"],
                }),
                ..Default::default()
            },
        )
        .unwrap();
    set_waiting_on_typed(
        &store,
        &worker,
        SetWaitingOnReq {
            node_id: "task-agent-only".into(),
            set: Some(vec!["role:reviewer".into(), "agent:worker1".into()]),
            reason: Some("autonomous peer review".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        impromptu_swarm::classify_human_attention(
            &store.node_get("task-agent-only").unwrap().unwrap()
        ),
        None
    );

    // Single projection returns exactly 4 items (1 per reason, zero duplicate for task-attn-dec,
    // zero leakage of autonomous `task-agent-only`).
    let list = raw_http(u.addr, "GET", "/api/inbox", &[], None).await;
    assert_eq!(list.status, 200, "{}", list.body());
    let lj: Value = serde_json::from_str(list.body()).unwrap();
    assert_eq!(lj["pending_count"], json!(4), "body: {lj}");
    assert_eq!(
        lj["by_attention"],
        json!({ "decision": 1, "review": 1, "triage": 1, "stalled": 1 })
    );
    let ids: Vec<&str> =
        lj["items"].as_array().unwrap().iter().filter_map(|v| v["id"].as_str()).collect();
    assert!(ids.contains(&dec_id.as_str()) && !ids.contains(&"task-attn-dec"), "ids={ids:?}");

    // Filter by each orthogonal AttentionReason; invalid filter returns 400.
    for (reason, expected_id) in [
        ("decision", dec_id.as_str()),
        ("review", "task-attn-rev"),
        ("triage", dig_id.as_str()),
        ("stalled", "task-attn-stalled"),
    ] {
        let filtered =
            raw_http(u.addr, "GET", &format!("/api/inbox?attention={reason}"), &[], None).await;
        assert_eq!(filtered.status, 200, "reason={reason}: {}", filtered.body());
        let fj: Value = serde_json::from_str(filtered.body()).unwrap();
        let arr = fj["items"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "reason={reason}: {fj}");
        assert_eq!(arr[0]["id"], json!(expected_id));
        assert_eq!(arr[0]["attention_reason"], json!(reason));
    }
    assert_eq!(raw_http(u.addr, "GET", "/api/inbox?attention=urgent", &[], None).await.status, 400);

    // Resolve all 4 items through `/api/inbox/:id/respond`.
    let r_dec = raw_http(
        u.addr,
        "POST",
        &format!("/api/inbox/{dec_id}/respond"),
        &ct,
        Some(r#"{"answer":"Option A"}"#),
    )
    .await;
    assert_eq!(r_dec.status, 200, "{}", r_dec.body());
    let dec_j: Value = serde_json::from_str(r_dec.body()).unwrap();
    assert_eq!(dec_j["item"]["status"], json!("responded"));
    // Resolving the linked decision_request automatically clears the `inbox_for` subject task's
    // human decision wait and `AwaitsEdge` so it does not re-appear as a stale duplicate.
    let dec_subj = store.node_get("task-attn-dec").unwrap().unwrap();
    assert!(!dec_subj.tags.iter().any(|t| t.starts_with("waiting:") || t.starts_with("attention:")));
    assert!(awaits_of(&store, "task-attn-dec").is_empty());

    let r_rev = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-attn-rev/respond",
        &ct,
        Some(r#"{"verdict":"approve","comment":"ship it"}"#),
    )
    .await;
    assert_eq!(r_rev.status, 200, "{}", r_rev.body());
    let rev_node = store.node_get("task-attn-rev").unwrap().unwrap();
    assert!(rev_node.has_tag("status:approved"));
    assert_eq!(approves_of(&store, "task-attn-rev").len(), 1);
    assert!(awaits_of(&store, "task-attn-rev").is_empty());

    let r_dig = raw_http(
        u.addr,
        "POST",
        &format!("/api/inbox/{dig_id}/respond"),
        &ct,
        Some(r#"{"action":"acknowledge"}"#),
    )
    .await;
    assert_eq!(r_dig.status, 200, "{}", r_dig.body());

    let r_stl = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-attn-stalled/respond",
        &ct,
        Some(r#"{"action":"resolve"}"#),
    )
    .await;
    assert_eq!(r_stl.status, 200, "{}", r_stl.body());
    assert!(awaits_of(&store, "task-attn-stalled").is_empty());

    let after_res = raw_http(u.addr, "GET", "/api/inbox", &[], None).await;
    let after: Value = serde_json::from_str(after_res.body()).unwrap();
    assert_eq!(after["pending_count"], json!(0), "after={after}");
    assert_eq!(
        after["by_attention"],
        json!({ "decision": 0, "review": 0, "triage": 0, "stalled": 0 })
    );

    u.end().await;
}

/// R2 regression test covering:
/// - P0: `POST /api/inbox/{elev_inbox_id}/respond` enforces HTTP caller/provenance and configured
///   `TenancyMode` owner checks (rejecting non-owner member `human:bob`, agent `agent:worker1`,
///   unqualified `x-impromptu-principal: human`, and `x-impromptu-provenance: untrusted_data`
///   with `403 FORBIDDEN`, and approving only as configured owner `human:alice`).
/// - P1: Linked `Choice` `decision_request` exposes `choices` in `GET /api/inbox`, rejects invalid
///   choices on `POST /api/inbox/{task_id}/respond` without task/inbox split-brain, and resolves
///   both task + `InboxNode` on a valid choice.
/// - P2: Non-decision `inbox_for` item (`digest`) never hides an open decision on its target task,
///   and legacy tagless/fieldless `input_request` rows resolve cleanly under `InboxGraphSchemas`.
#[tokio::test]
async fn inbox_elevation_rbac_choice_validation_and_legacy_compat() {
    use impromptu_services::elevations::{
        elevation_inbox_node_id, request_elevation, Elevation, ElevationRequest, PowerGroup,
    };
    use impromptu_services::inbox::InboxCreateSpec;
    use impromptu_services::rbac::{PrincipalRole, TenancyMode, TrustedContext};
    use impromptu_services::{
        create_decision_inbox_node, create_typed_inbox_node_and_emit,
        register_inbox_graph_schemas, DecisionInboxReq, DecisionPromptKind, InboxItemKind,
        InboxNode, DIGEST_CREATED_EVENT,
    };
    use impromptu_store::{Caller, GraphSchemaRegistry, Handle};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:alice"]

[plugins.rbac.tenancy.members]
"human:bob" = "member"
"#,
    )
    .unwrap();

    // Seed a legacy tagless/fieldless `input_request` row BEFORE the UI server installs
    // `configure_swarm_store` (`WaitingGraphSchemas` + `InboxGraphSchemas`), proving legacy
    // `store.db` rows resolve and upgrade cleanly when `InboxGraphSchemas` is enforced on `/respond`.
    let (u, _db, store) = Ui::start_seeded(
        "inbox_r2_rbac_choice.db",
        |seed_store, _| {
            seed_store
                .commit_as(
                    &Caller::agent("worker1").unwrap(),
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some("legacy_input_1".into()),
                            tags: vec!["inbox".into()],
                            owner: "agent:worker1".into(),
                            body: json!({
                                "kind": "input_request",
                                "prompt": "Legacy prompt?",
                                "status": "pending",
                            }),
                        },
                        CommitOp::PutNode {
                            id: Some("custom-http-node".into()),
                            tags: vec!["custom_widget".into()],
                            owner: "agent:worker1".into(),
                            body: json!({ "title": "Custom tagged node" }),
                        },
                    ],
                )
                .unwrap();
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let w1 = Caller::agent("worker1").unwrap();

    // 1. P0: Request a Tier-3 elevation and verify strict RBAC enforcement on `/respond`.
    let mut members = BTreeMap::new();
    members.insert("human:bob".to_string(), PrincipalRole::Member);
    let tenancy = TenancyMode::multi_user(["human:alice"], members);
    let lead_ctx = TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy);
    let elev = request_elevation(
        &store,
        &lead_ctx,
        ElevationRequest {
            power_group: PowerGroup::BoardConfig,
            scopes: vec![],
            reason: "update board policy".into(),
            ttl_ms: 600_000,
        },
        1_700_000_000_000,
    )
    .unwrap();
    let elev_inbox_id = elevation_inbox_node_id(&elev.id);
    let elev_path = format!("/api/inbox/{elev_inbox_id}/respond");

    for (label, hdrs, body) in [
        (
            "non-owner human:bob approve",
            vec![
                ("content-type", "application/json"),
                ("x-impromptu-principal", "human:bob"),
            ],
            r#"{"decision":"approve"}"#,
        ),
        (
            "non-owner human:bob deny",
            vec![
                ("content-type", "application/json"),
                ("x-impromptu-principal", "human:bob"),
            ],
            r#"{"decision":"deny","reason":"nope"}"#,
        ),
        (
            "agent:worker1 approve",
            vec![
                ("content-type", "application/json"),
                ("x-impromptu-principal", "agent:worker1"),
            ],
            r#"{"decision":"approve"}"#,
        ),
        (
            "agent:lead self-approve",
            vec![
                ("content-type", "application/json"),
                ("x-impromptu-principal", "agent:lead"),
            ],
            r#"{"decision":"approve"}"#,
        ),
        (
            "unqualified bare human impersonation",
            vec![
                ("content-type", "application/json"),
                ("x-impromptu-principal", "human"),
            ],
            r#"{"decision":"approve"}"#,
        ),
        (
            "untrusted_data provenance even with owner header",
            vec![
                ("content-type", "application/json"),
                ("x-impromptu-principal", "human:alice"),
                ("x-impromptu-provenance", "untrusted_data"),
            ],
            r#"{"decision":"approve"}"#,
        ),
    ] {
        let res = raw_http(u.addr, "POST", &elev_path, &hdrs, Some(body)).await;
        assert_eq!(res.status, 403, "{label}: status={} body={}", res.status, res.body());
        let cur = store.table_get::<Elevation>(elev.id.as_str()).unwrap().unwrap();
        assert_eq!(cur.status, "pending", "{label} mutated elevation: {cur:?}");
    }

    let ok_elev = raw_http(
        u.addr,
        "POST",
        &elev_path,
        &[
            ("content-type", "application/json"),
            ("x-impromptu-principal", "human:alice"),
        ],
        Some(r#"{"decision":"approve"}"#),
    )
    .await;
    assert_eq!(ok_elev.status, 200, "owner approve: {}", ok_elev.body());
    let approved = store.table_get::<Elevation>(elev.id.as_str()).unwrap().unwrap();
    assert_eq!(approved.status, "active");
    assert_eq!(approved.approved_by.as_deref(), Some("human:alice"));

    // 2. P1: Linked `Choice` decision_request exposes `choices` and blocks invalid answer on task.
    let (dec_id, _) = create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            question: "Choose transport".into(),
            decision_kind: DecisionPromptKind::Choice,
            title: None,
            options: vec!["stdio".into(), "unix_socket".into()],
            context: Some("Plugin IPC transport".into()),
            requested_by: "agent:worker1".into(),
            target_handles: vec![],
            subject: None,
            metadata: None,
        },
    )
    .unwrap();
    store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-choice-1".into()),
                tags: vec!["task".into(), "status:needs_decision".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "title": "Wire IPC",
                    "status": "needs_decision",
                    "previous_status": "in_progress",
                    "decision": {
                        "id": "dec-ipc",
                        "kind": "question",
                        "question": "Choose transport",
                        "requested_by": "agent:worker1",
                        "requested_at_ms": 1_700_000_000_000_i64,
                        "inbox_id": dec_id,
                    }
                }),
            }],
        )
        .unwrap();

    // P2(a): A pending `digest` pointing at `task-digest-subj` via `inbox_for` must NOT hide that
    // task's own open decision.
    store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-digest-subj".into()),
                tags: vec!["task".into(), "status:needs_decision".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "title": "Task with both open decision and digest",
                    "status": "needs_decision",
                    "decision": {
                        "id": "dec-2",
                        "kind": "question",
                        "question": "Proceed?",
                        "requested_by": "agent:worker1",
                        "requested_at_ms": 1_700_000_000_000_i64,
                    }
                }),
            }],
        )
        .unwrap();
    let (_dig_id, _) = create_typed_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_dig_subj",
            node_owner: "agent:lead".into(),
            event_kind: DIGEST_CREATED_EVENT.into(),
            event_actor: "agent:lead".into(),
            handles: vec!["role:human".into()],
        },
        Some(Handle::Node("task-digest-subj".into())),
        |_| InboxNode::pending(InboxItemKind::Digest).with_field("summary", json!("Status summary")),
    )
    .unwrap();

    let get_res = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    assert_eq!(get_res.status, 200);
    let listing: Value = serde_json::from_str(get_res.body()).unwrap();
    let items = listing["items"].as_array().unwrap();
    let dec_item = items.iter().find(|it| it["id"] == json!(dec_id)).expect("choice item");
    assert_eq!(dec_item["choices"], json!(["stdio", "unix_socket"]));
    assert_eq!(dec_item["prompt"], json!("Choose transport"));
    assert!(
        items.iter().any(|it| it["id"] == json!("task-digest-subj")),
        "digest must not hide open decision on task-digest-subj: {items:?}"
    );

    let alice_ct = [
        ("content-type", "application/json"),
        ("x-impromptu-principal", "human:alice"),
    ];
    let bad_choice = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-choice-1/respond",
        &alice_ct,
        Some(r#"{"answer":"http"}"#),
    )
    .await;
    assert_eq!(bad_choice.status, 400, "bad choice: {}", bad_choice.body());
    assert!(
        bad_choice.body().contains("not one of allowed options"),
        "bad choice body: {}",
        bad_choice.body()
    );
    // Neither task nor linked InboxNode moved.
    assert!(store.node_get("task-choice-1").unwrap().unwrap().has_tag("status:needs_decision"));
    assert!(store.node_get(&dec_id).unwrap().unwrap().has_tag("status:pending"));

    let good_choice = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-choice-1/respond",
        &alice_ct,
        Some(r#"{"answer":"unix_socket"}"#),
    )
    .await;
    assert_eq!(good_choice.status, 200, "good choice: {}", good_choice.body());
    assert!(!store.node_get("task-choice-1").unwrap().unwrap().has_tag("status:needs_decision"));
    let dec_resolved = store.node_get(&dec_id).unwrap().unwrap();
    assert!(dec_resolved.has_tag("status:responded"), "tags={:?}", dec_resolved.tags);
    assert_eq!(dec_resolved.body["answer"], json!("unix_socket"));

    // 3. P2(b)+(c): Legacy tagless `status: "pending"` `input_request` linked via `inbox_for`
    //    preserves its subject's decision wait when a sibling decision resolves, and resolves
    //    cleanly under strict `InboxGraphSchemas` via `InboxNode::from_body_compat` upgrade.
    store
        .commit_as(
            &w1,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-shared-subj".into()),
                    tags: vec![
                        "message".into(),
                        "waiting:role:human".into(),
                        "attention:decision".into(),
                    ],
                    owner: "agent:worker1".into(),
                    body: json!({ "text": "Shared subject with two prompts" }),
                },
                CommitOp::put_typed_edge::<impromptu_services::InboxSubjectEdge>(
                    "agent:worker1",
                    "legacy_input_1",
                    Handle::Node("msg-shared-subj".into()),
                )
                .unwrap(),
            ],
        )
        .unwrap();
    let (sib_dec_id, _) = create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            question: "Sibling decision".into(),
            decision_kind: DecisionPromptKind::Question,
            title: None,
            options: vec![],
            context: None,
            requested_by: "agent:worker1".into(),
            target_handles: vec![],
            subject: Some(Handle::Node("msg-shared-subj".into())),
            metadata: None,
        },
    )
    .unwrap();
    let sib_ok = raw_http(
        u.addr,
        "POST",
        &format!("/api/inbox/{sib_dec_id}/respond"),
        &alice_ct,
        Some(r#"{"answer":"yes"}"#),
    )
    .await;
    assert_eq!(sib_ok.status, 200, "sib: {}", sib_ok.body());
    // Subject wait preserved because tagless `legacy_input_1` is still `body.status == "pending"`.
    let subj_mid = store.node_get("msg-shared-subj").unwrap().unwrap();
    assert!(subj_mid.has_tag("waiting:role:human"), "tags={:?}", subj_mid.tags);
    assert!(subj_mid.has_tag("attention:decision"), "tags={:?}", subj_mid.tags);

    let legacy_ok = raw_http(
        u.addr,
        "POST",
        "/api/inbox/legacy_input_1/respond",
        &alice_ct,
        Some(r#"{"text":"upgraded cleanly"}"#),
    )
    .await;
    assert_eq!(legacy_ok.status, 200, "legacy: {}", legacy_ok.body());
    let legacy_after = store.node_get("legacy_input_1").unwrap().unwrap();
    assert!(legacy_after.has_tag("status:responded"));
    assert_eq!(legacy_after.body["responded_by"], json!("human:alice"));
    let mut reg = GraphSchemaRegistry::new();
    register_inbox_graph_schemas(&mut reg).unwrap();
    reg.validate_node(Some("legacy_input_1"), None, &legacy_after.tags, &legacy_after.body)
        .expect("upgraded legacy input_request must satisfy strict InboxGraphSchemas");
    // Generic `POST /api/nodes/{id}/waiting` on a custom-tagged node succeeds under strict
    // `configure_swarm_store` (`AwaitsEdge::schema()`).
    let custom_wait = raw_http(
        u.addr,
        "POST",
        "/api/nodes/custom-http-node/waiting",
        &alice_ct,
        Some(r#"{"add":["human:alice"]}"#),
    )
    .await;
    assert_eq!(custom_wait.status, 200, "custom_wait: {}", custom_wait.body());
    // Once the last pending prompt (`legacy_input_1`) resolves, subject decision wait clears too.
    let subj_end = store.node_get("msg-shared-subj").unwrap().unwrap();
    assert!(!subj_end.has_tag("waiting:role:human"), "tags={:?}", subj_end.tags);
    assert!(!subj_end.has_tag("attention:decision"), "tags={:?}", subj_end.tags);
    // Also test `POST /api/tasks/task-digest-subj/decide` still succeeds while digest stays pending.
    let dig_task_ok = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-digest-subj/respond",
        &alice_ct,
        Some(r#"{"answer":"proceed"}"#),
    )
    .await;
    assert_eq!(dig_task_ok.status, 200, "dig_task: {}", dig_task_ok.body());

    u.end().await;
}

#[tokio::test]
async fn inbox_tool_access_net_e2e_unblocks_all_decisions_and_projects_tasks() {
    use impromptu_core::{Event, Func};
    use impromptu_services::tool_access::{
        ensure_tool_grant_table, new_session_grant_cache, register_request_tool_access,
        DEFAULT_AOD_TTL_SECS, MAX_NET_GRANT_TTL_SECS,
    };
    use impromptu_swarm::EDGE_KIND_WORKING_ON;
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
    use std::collections::BTreeSet;
    use std::time::Duration;

    let (u, _db, store) =
        Box::pin(Ui::start_seeded("inbox_tool_access_net_e2e.db", |_, _| {}, |c| c)).await;
    ensure_tool_grant_table(&store).unwrap();

    // Seed an active task and a terminal task for `agent:worker-net` (terminal edge committed
    // second so correlation must skip terminal tasks), plus an explicit `body.task_id` target.
    let human = impromptu_store::Caller::human("owner").unwrap();
    let worker = impromptu_store::Caller::agent("worker-net").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-net-active".into()),
                    tags: vec!["task".into(), "status:in_progress".into(), "priority:1".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "title": "Sync release metadata",
                        "status": "in_progress",
                        "priority": 1,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-net-done".into()),
                    tags: vec!["task".into(), "status:done".into(), "priority:2".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "title": "Already finished task",
                        "status": "done",
                        "priority": 2,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-net-explicit".into()),
                    tags: vec!["task".into(), "status:in_progress".into(), "priority:1".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "title": "Fetch checksum bundle",
                        "status": "in_progress",
                        "priority": 1,
                    }),
                },
            ],
        )
        .unwrap();
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:worker-net".into(),
                src: "agent:worker-net".into(),
                dst: impromptu_store::Handle::Node("task-net-active".into()),
                kind: Some(EDGE_KIND_WORKING_ON.into()),
            }],
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:worker-net".into(),
                src: "agent:worker-net".into(),
                dst: impromptu_store::Handle::Node("task-net-done".into()),
                kind: Some(EDGE_KIND_WORKING_ON.into()),
            }],
        )
        .unwrap();

    let mut ctx = Context::default();
    ctx.tool(
        Func::tool(
            json!({"name": "run_shell_command", "description": "shell", "parameters": {"type": "object"}}),
            |_| async { Ok(impromptu_core::Output::text("ok")) },
        )
        .with_door(DoorClass::OneWay),
    );
    let gi = store_get_input_handler(store.clone(), "agent:worker-net", Some(ctx.cancel.clone()));
    assert!(gi.is_store_backed());
    register_request_tool_access(
        &mut ctx,
        store.clone(),
        new_session_grant_cache(),
        "agent:worker-net",
        gi,
        BTreeSet::new(),
    );
    let req_tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let ctx_arc = Arc::new(ctx);
    let addr = u.addr;
    let ct = [("content-type", "application/json")];

    let spawn_aod = |args: Value| {
        let tool = req_tool.clone();
        let c = Arc::clone(&ctx_arc);
        tokio::spawn(async move {
            tool.invoke(
                Input::new("request_tool_access", Event::new("tool", args), 1).with_ctx(c),
                None,
            )
            .await
        })
    };
    let wait_pending_http = || async move {
        for _ in 0..200 {
            let res = raw_http(
                addr,
                "GET",
                "/api/inbox?status=pending&kind=tool_access_request",
                &[],
                None,
            )
            .await;
            assert_eq!(res.status, 200, "GET /api/inbox: {}", res.body());
            let body: Value = serde_json::from_str(res.body()).unwrap();
            if let Some(item) = body["items"].as_array().and_then(|a| a.first()).cloned() {
                return (body, item);
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        panic!("timed out waiting for pending tool_access_request in /api/inbox");
    };

    // 1. allow_once: rich typed fields, userinfo-scrubbed command, working_on correlation,
    //    /api/tasks* projection (no double count), 403 non-human, 400 bad ttl, 200 unblock, 409 dup.
    let fut1 = spawn_aod(json!({
        "tool": "run_shell_command",
        "action": "net",
        "target": "https://API.Example.COM/v1/releases",
        "command": "curl -fsSL https://alice:s3cr3t@api.example.com/v1/releases",
        "reason": "Fetch release metadata",
    }));
    let (list1, item1) = wait_pending_http().await;
    assert_eq!(list1["by_kind"]["tool_access_request"], 1);
    let id1 = item1["id"].as_str().unwrap().to_string();
    assert!(id1.starts_with("inbox_aod"), "got {id1}");
    assert_eq!(item1["action"], "net");
    assert_eq!(item1["scope"], "net:api.example.com");
    assert_eq!(item1["target"], "api.example.com");
    assert_eq!(item1["domain"], "api.example.com");
    let cmd1 = item1["command"].as_str().unwrap();
    assert!(cmd1.contains("api.example.com/v1/releases") && !cmd1.contains("s3cr3t"), "{cmd1}");
    assert_eq!(item1["ttl_secs"], DEFAULT_AOD_TTL_SECS);
    assert!(item1["decision"].is_null());
    assert!(item1["grant_kind"].is_null());
    assert!(item1["one_shot"].is_null());
    assert!(item1["grant_id"].is_null());
    assert!(item1["expires_at"].is_null());
    assert_eq!(item1["task_id"], "task-net-active");
    assert_eq!(item1["task_title"], "Sync release metadata");

    let tasks_res = raw_http(addr, "GET", "/api/tasks?view=all&include_proposals=true", &[], None).await;
    assert_eq!(tasks_res.status, 200, "{}", tasks_res.body());
    let tasks_json: Value = serde_json::from_str(tasks_res.body()).unwrap();
    assert_eq!(tasks_json["pending_tool_access_count"], 1);
    assert_eq!(tasks_json["pending_approvals"].as_array().unwrap().len(), 1);
    assert_eq!(tasks_json["pending_approvals"][0]["id"], id1);
    assert_eq!(tasks_json["pending_approvals"][0]["domain"], "api.example.com");
    assert_eq!(tasks_json["pending_approvals"][0]["task_id"], "task-net-active");
    assert!(tasks_json["inbox_items"].as_array().unwrap().is_empty());
    let active_row = tasks_json["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "task-net-active")
        .unwrap();
    assert_eq!(active_row["attention"]["reason"], "decision");
    assert_eq!(
        active_row["attention"]["inline_actions"],
        json!(["allow_once", "allow_session", "deny"])
    );

    for (preset, expected_count) in [
        ("needs_decision", 1),
        ("attention", 1),
        ("needs_you", 1),
        ("waiting_on_me", 1),
        ("in_progress", 2),
    ] {
        let sr = raw_http(addr, "GET", &format!("/api/tasks/summary?preset={preset}"), &[], None).await;
        assert_eq!(sr.status, 200, "{preset}: {}", sr.body());
        let sj: Value = serde_json::from_str(sr.body()).unwrap();
        assert_eq!(sj["pending_tool_access_count"], 1, "{preset}: {sj}");
        assert_eq!(sj["needs_decision_count"], 1, "{preset}: {sj}");
        assert_eq!(sj["attention_count"], 1, "{preset}: {sj}");
        assert_eq!(sj["needs_you_counts"]["decision"], 1, "{preset}: {sj}");
        assert_eq!(sj["count"], expected_count, "{preset}: {sj}");
        assert_eq!(sj["hidden"], false, "{preset}: {sj}");
    }

    let path1 = format!("/api/inbox/{id1}/respond");
    let non_human = raw_http(
        addr,
        "POST",
        &path1,
        &[("content-type", "application/json"), ("x-impromptu-principal", "agent:worker-net")],
        Some(r#"{"decision":"allow_once"}"#),
    )
    .await;
    assert_eq!(non_human.status, 403, "{}", non_human.body());
    let bad_ttl = raw_http(addr, "POST", &path1, &ct, Some(r#"{"decision":"allow_session","ttl_secs":-5}"#)).await;
    assert_eq!(bad_ttl.status, 400, "{}", bad_ttl.body());

    // `amended_target` is ignored when `decision != "amend"`.
    let r1 = raw_http(
        addr,
        "POST",
        &path1,
        &ct,
        Some(r#"{"decision":"allow_once","amended_target":"evil.example.com"}"#),
    )
    .await;
    assert_eq!(r1.status, 200, "{}", r1.body());
    let r1j: Value = serde_json::from_str(r1.body()).unwrap();
    let ri1 = &r1j["item"];
    assert_eq!(ri1["status"], "approved");
    assert_eq!(ri1["action"], "net");
    assert_eq!(ri1["target"], "api.example.com");
    assert_eq!(ri1["domain"], "api.example.com");
    assert_eq!(ri1["command"], cmd1);
    assert_eq!(ri1["ttl_secs"], DEFAULT_AOD_TTL_SECS);
    assert_eq!(ri1["decision"], "allow_once");
    assert_eq!(ri1["grant_kind"], "once");
    assert_eq!(ri1["one_shot"], true);
    let gid1 = ri1["grant_id"].as_str().unwrap().to_string();
    assert!(!gid1.is_empty());
    assert!(ri1["expires_at"].as_i64().unwrap() > 0);
    assert_eq!(ri1["task_id"], "task-net-active");
    assert_eq!(ri1["task_title"], "Sync release metadata");

    let out1 = tokio::time::timeout(Duration::from_secs(5), fut1).await.unwrap().unwrap().unwrap();
    let v1: Value = serde_json::from_str(out1.as_text().unwrap()).unwrap();
    assert_eq!(v1["status"], "granted");
    assert_eq!(v1["decision"], "allow_once");
    assert_eq!(v1["grant_id"], gid1);
    assert_eq!(v1["one_shot"], true);
    assert_eq!(v1["scope"], "net:api.example.com");

    assert_eq!(raw_http(addr, "POST", &path1, &ct, Some(r#"{"decision":"deny"}"#)).await.status, 409);
    let after1: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/tasks/summary?preset=needs_decision", &[], None).await.body(),
    )
    .unwrap();
    assert_eq!(after1["pending_tool_access_count"], 0);
    assert_eq!(after1["count"], 0);
    assert_eq!(after1["needs_you_counts"]["decision"], 0);

    // 2. allow_session: clamps TTL to MAX_NET_GRANT_TTL_SECS (14400s), unblocks, duplicate -> 409.
    let fut2 = spawn_aod(json!({
        "tool": "run_shell_command",
        "action": "net",
        "target": "crates.example.org",
        "command": "curl -s https://crates.example.org/index",
        "ttl_secs": 900,
        "reason": "Query package index",
    }));
    let (_, item2) = wait_pending_http().await;
    assert_eq!(item2["ttl_secs"], 900);
    assert_eq!(item2["domain"], "crates.example.org");
    let path2 = format!("/api/inbox/{}/respond", item2["id"].as_str().unwrap());
    let r2 = raw_http(addr, "POST", &path2, &ct, Some(r#"{"decision":"allow_session","ttl_secs":99999}"#)).await;
    assert_eq!(r2.status, 200, "{}", r2.body());
    let r2j: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(r2j["item"]["decision"], "allow_session");
    assert_eq!(r2j["item"]["grant_kind"], "session");
    assert_eq!(r2j["item"]["one_shot"], false);
    assert_eq!(r2j["item"]["ttl_secs"], MAX_NET_GRANT_TTL_SECS);
    assert!(r2j["item"]["grant_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(r2j["item"]["expires_at"].as_i64().is_some());
    let out2 = tokio::time::timeout(Duration::from_secs(5), fut2).await.unwrap().unwrap().unwrap();
    let v2: Value = serde_json::from_str(out2.as_text().unwrap()).unwrap();
    assert_eq!(v2["status"], "granted");
    assert_eq!(v2["decision"], "allow_session");
    assert_eq!(v2["grant_id"], r2j["item"]["grant_id"]);
    assert_eq!(raw_http(addr, "POST", &path2, &ct, Some(r#"{"decision":"allow_once"}"#)).await.status, 409);

    // 3. amend: rejects invalid wildcard with 400 (stays pending), then rewrites scope/target/domain.
    let fut3 = spawn_aod(json!({
        "tool": "run_shell_command",
        "action": "net",
        "target": "*.pkg.example.net",
        "command": "curl -I https://sub.pkg.example.net/x",
        "ttl_secs": 600,
        "reason": "Inspect package headers",
    }));
    let (_, item3) = wait_pending_http().await;
    let path3 = format!("/api/inbox/{}/respond", item3["id"].as_str().unwrap());
    let bad_amend = raw_http(
        addr,
        "POST",
        &path3,
        &ct,
        Some(r#"{"decision":"amend","amended_target":"*.com"}"#),
    )
    .await;
    assert_eq!(bad_amend.status, 400, "{}", bad_amend.body());
    let r3 = raw_http(
        addr,
        "POST",
        &path3,
        &ct,
        Some(r#"{"decision":"amend","amended_target":"https://Sub.Pkg.Example.NET/x","ttl_secs":1200}"#),
    )
    .await;
    assert_eq!(r3.status, 200, "{}", r3.body());
    let r3j: Value = serde_json::from_str(r3.body()).unwrap();
    assert_eq!(r3j["item"]["decision"], "amend");
    assert_eq!(r3j["item"]["scope"], "net:sub.pkg.example.net");
    assert_eq!(r3j["item"]["target"], "sub.pkg.example.net");
    assert_eq!(r3j["item"]["domain"], "sub.pkg.example.net");
    assert_eq!(r3j["item"]["ttl_secs"], 1200);
    assert_eq!(r3j["item"]["one_shot"], false);
    let out3 = tokio::time::timeout(Duration::from_secs(5), fut3).await.unwrap().unwrap().unwrap();
    let v3: Value = serde_json::from_str(out3.as_text().unwrap()).unwrap();
    assert_eq!(v3["status"], "granted");
    assert_eq!(v3["decision"], "amend");
    assert_eq!(v3["target"], "sub.pkg.example.net");
    assert_eq!(raw_http(addr, "POST", &path3, &ct, Some(r#"{"decision":"deny"}"#)).await.status, 409);

    // 4. deny: unblocks with anti-circumvention error, null grant fields, duplicate -> 409.
    let fut4 = spawn_aod(json!({
        "tool": "run_shell_command",
        "action": "net",
        "target": "denied.example.com",
        "command": "curl https://denied.example.com",
        "reason": "Check optional mirror",
    }));
    let (_, item4) = wait_pending_http().await;
    let path4 = format!("/api/inbox/{}/respond", item4["id"].as_str().unwrap());
    let r4 = raw_http(addr, "POST", &path4, &ct, Some(r#"{"decision":"deny"}"#)).await;
    assert_eq!(r4.status, 200, "{}", r4.body());
    let r4j: Value = serde_json::from_str(r4.body()).unwrap();
    assert_eq!(r4j["item"]["status"], "denied");
    assert_eq!(r4j["item"]["decision"], "deny");
    assert!(r4j["item"]["grant_kind"].is_null());
    assert!(r4j["item"]["one_shot"].is_null());
    assert!(r4j["item"]["grant_id"].is_null());
    assert!(r4j["item"]["expires_at"].is_null());
    let err4 = tokio::time::timeout(Duration::from_secs(5), fut4).await.unwrap().unwrap().unwrap_err();
    assert!(err4.starts_with("[tool_policy] action blocked"), "{err4}");
    assert_eq!(raw_http(addr, "POST", &path4, &ct, Some(r#"{"decision":"allow_once"}"#)).await.status, 409);

    // 5. Explicit `body.task_id` override + `net:<domain>` scope normalization + unlinked approval
    //    carrying `waiting:human:owner` (deduped out of `inbox_items`) + concurrent 200/409 race.
    let solo_bot = impromptu_store::Caller::agent("solo-bot").unwrap();
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox_aod_explicit".into()),
                tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                owner: "agent:worker-net".into(),
                body: json!({
                    "kind": "tool_access_request",
                    "inbox_kind": "tool_access_request",
                    "status": "pending",
                    "principal": "agent:worker-net",
                    "tool": "run_shell_command",
                    "scope": "net:Files.Example.COM",
                    "reason": "Download checksums",
                    "task_id": "task-net-explicit",
                }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &solo_bot,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox_aod_unlinked".into()),
                tags: vec![
                    "inbox".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                    "waiting:human:owner".into(),
                ],
                owner: "agent:solo-bot".into(),
                body: json!({
                    "kind": "tool_access_request",
                    "inbox_kind": "tool_access_request",
                    "status": "pending",
                    "principal": "solo-bot",
                    "tool": "run_shell_command",
                    "scope": "net:solo.example.org",
                    "action": "net",
                    "target": "solo.example.org",
                    "reason": "Check status page",
                    "ttl_secs": 300,
                }),
            }],
        )
        .unwrap();

    let (list5, _) = wait_pending_http().await;
    let items5 = list5["items"].as_array().unwrap();
    assert_eq!(items5.len(), 2);
    let exp = items5.iter().find(|i| i["id"] == "inbox_aod_explicit").unwrap();
    assert_eq!(exp["action"], "net");
    assert_eq!(exp["domain"], "files.example.com");
    assert_eq!(exp["task_id"], "task-net-explicit");
    assert_eq!(exp["task_title"], "Fetch checksum bundle");
    let unl = items5.iter().find(|i| i["id"] == "inbox_aod_unlinked").unwrap();
    assert!(unl["task_id"].is_null());
    assert!(unl["task_title"].is_null());

    let t5: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/tasks?view=all&include_proposals=true", &[], None).await.body(),
    )
    .unwrap();
    assert_eq!(t5["pending_tool_access_count"], 2);
    assert!(t5["inbox_items"].as_array().unwrap().is_empty(), "deduped: {}", t5["inbox_items"]);
    for preset in ["needs_you", "waiting_on_me", "needs_decision", "attention"] {
        let s5: Value = serde_json::from_str(
            raw_http(addr, "GET", &format!("/api/tasks/summary?preset={preset}"), &[], None)
                .await
                .body(),
        )
        .unwrap();
        assert_eq!(s5["pending_tool_access_count"], 2, "{preset}: {s5}");
        assert_eq!(s5["needs_decision_count"], 2, "{preset}: {s5}");
        assert_eq!(s5["attention_count"], 2, "{preset}: {s5}");
        assert_eq!(s5["needs_you_counts"]["decision"], 2, "{preset}: {s5}");
        assert_eq!(s5["count"], 2, "{preset}: {s5}");
    }

    let (ra, rb) = tokio::join!(
        raw_http(addr, "POST", "/api/inbox/inbox_aod_unlinked/respond", &ct, Some(r#"{"decision":"allow_once"}"#)),
        raw_http(addr, "POST", "/api/inbox/inbox_aod_unlinked/respond", &ct, Some(r#"{"decision":"deny"}"#)),
    );
    let mut statuses = [ra.status, rb.status];
    statuses.sort();
    assert_eq!(statuses, [200, 409], "ra={} rb={}", ra.body(), rb.body());

    u.end().await;
}

#[tokio::test]
async fn m03_http_controller_self_approval_and_scoped_inbox_approvals() {
    use impromptu_services::elevations::{
        elevation_inbox_node_id, request_elevation, ElevationRequest, PowerGroup,
        ELEVATIONS_POLICY_NODE_ID,
    };
    use impromptu_services::inbox::{
        create_decision_inbox_node, create_inbox_node_and_emit, DecisionInboxReq,
        DecisionPromptKind, InboxCreateSpec, INBOX_KIND_TOOL_ACCESS_REQUEST,
        TOOL_ACCESS_REQUESTED_EVENT,
    };
    use impromptu_services::{PrincipalRole, TenancyMode, TrustedContext};
    use impromptu_store::Caller;
    use impromptu_swarm::{actor_upsert, set_waiting_on, ActorUpsertReq, SetWaitingOnReq};
    use impromptu_tasks::{review_task_in_store, ReviewVerdict, TaskReviewReq};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:alice", "human:dana"]

[plugins.rbac.tenancy.members]
"human:bob" = "member"
"human:carol" = "admin"
"#,
    )
    .unwrap();

    let (u, _db, store) = Ui::start_seeded(
        "inbox_m03_scoping.db",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;

    let alice = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();
    let carol = Caller::human("carol").unwrap();
    let alice_w = Caller::agent("alice--w").unwrap();
    let alice_rev1 = Caller::agent("alice--rev1").unwrap();
    let alice_rev2 = Caller::agent("alice--rev2").unwrap();
    let alice_gc = Caller::agent("alice--rev1-f-1-f-2").unwrap();
    let bob_rev = Caller::agent("bob--rev1").unwrap();

    for (c, parent) in [
        (&alice_w, None),
        (&alice_rev1, None),
        (&alice_rev2, None),
        (&alice_gc, Some("agent:alice--rev1")),
        (&bob_rev, None),
    ] {
        actor_upsert(
            &store,
            c,
            ActorUpsertReq {
                id: Some(c.principal.clone()),
                meta: parent.map(|p| json!({ "parent_agent_id": p, "fork_of": p })),
                ..Default::default()
            },
        )
        .unwrap();
    }

    let hdrs = |p: &'static str| {
        [
            ("content-type", "application/json"),
            ("x-impromptu-principal", p),
        ]
    };

    // 1. Controller-aware self-approval 403 & 1/2 quorum cap via HTTP PATCH /api/tasks/{id}.
    for (tid, creator, req) in [
        ("t-m03-alice", &alice, 1),
        ("t-m03-alice-w", &alice_w, 1),
        ("t-m03-carol", &carol, 2),
    ] {
        store
            .commit_as(
                creator,
                &[],
                &[CommitOp::PutNode {
                    id: Some(tid.into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: creator.principal.clone(),
                    body: json!({ "title": tid, "status": "in_review", "required_approvals": req }),
                }],
            )
            .unwrap();
    }
    for tid in ["t-m03-alice", "t-m03-alice-w"] {
        for who in ["agent:alice--rev1", "agent:alice--rev1-f-1-f-2", "human:alice"] {
            let r = raw_http(
                u.addr,
                "PATCH",
                &format!("/api/tasks/{tid}"),
                &hdrs(who),
                Some(r#"{"verdict":"approve"}"#),
            )
            .await;
            assert_eq!(r.status, 403, "{who} on {tid}: {}", r.body());
        }
    }
    let r_bob_rev = raw_http(
        u.addr,
        "PATCH",
        "/api/tasks/t-m03-alice",
        &hdrs("agent:bob--rev1"),
        Some(r#"{"verdict":"approve"}"#),
    )
    .await;
    assert_eq!(r_bob_rev.status, 200, "{}", r_bob_rev.body());
    let r_bob_h = raw_http(
        u.addr,
        "PATCH",
        "/api/tasks/t-m03-alice-w",
        &hdrs("human:bob"),
        Some(r#"{"verdict":"approve"}"#),
    )
    .await;
    assert_eq!(r_bob_h.status, 200, "{}", r_bob_h.body());

    // 2/2 quorum on Carol's task: alice--rev1 -> 1/2, alice--rev2 & human:alice -> 403, bob--rev1 -> 2/2.
    assert_eq!(
        raw_http(u.addr, "PATCH", "/api/tasks/t-m03-carol", &hdrs("agent:alice--rev1"), Some(r#"{"verdict":"approve"}"#)).await.status,
        200
    );
    for dup in ["agent:alice--rev2", "human:alice"] {
        let r = raw_http(
            u.addr,
            "PATCH",
            "/api/tasks/t-m03-carol",
            &hdrs(dup),
            Some(r#"{"verdict":"approve"}"#),
        )
        .await;
        assert_eq!(r.status, 403, "dup {dup}: {}", r.body());
        assert!(r.body().contains("self-approval forbidden"), "{}", r.body());
    }
    assert!(store.node_get("t-m03-carol").unwrap().unwrap().has_tag("status:in_review"));
    assert_eq!(
        raw_http(u.addr, "PATCH", "/api/tasks/t-m03-carol", &hdrs("agent:bob--rev1"), Some(r#"{"verdict":"approve"}"#)).await.status,
        200
    );
    assert!(store.node_get("t-m03-carol").unwrap().unwrap().has_tag("status:approved"));

    // Bare "human" rejected in MultiUser review_task_in_store (and /api/inbox review_request).
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("store:meta".into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({ "profile": "shared" }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some("t-m03-bare".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "human:bob".into(),
                body: json!({ "title": "bare", "status": "in_review", "required_approvals": 1 }),
            }],
        )
        .unwrap();
    assert!(
        review_task_in_store(
            &store,
            &Caller::raw("human"),
            TaskReviewReq {
                store: None,
                task_id: "t-m03-bare".into(),
                verdict: ReviewVerdict::Approve,
                comment: None,
                defect_class: None,
            },
        )
        .is_err(),
        "bare 'human' must be rejected in MultiUser review_task_in_store"
    );

    // 2. Host-local `tool_access_request` visibility & approval scoping.
    let (aod_alice, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "agent:alice--w".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "agent:alice--w".into(),
            handles: vec!["human:alice".into(), "agent:alice--w".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "agent:alice--w",
                "tool": "run_shell_command",
                "action": "net",
                "scope": "net:alice.example.com",
                "target": "alice.example.com",
            })
        },
    )
    .unwrap();
    let (aod_team, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "agent:worker1".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "agent:worker1".into(),
            handles: vec!["role:human".into(), "agent:worker1".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "agent:worker1",
                "tool": "run_shell_command",
                "action": "net",
                "scope": "net:team.example.com",
                "target": "team.example.com",
            })
        },
    )
    .unwrap();

    let list_aod_ids = |who: &'static str| async move {
        let r = raw_http(
            u.addr,
            "GET",
            "/api/inbox?status=pending&kind=tool_access_request",
            &[("x-impromptu-principal", who)],
            None,
        )
        .await;
        assert_eq!(r.status, 200, "{who}: {}", r.body());
        let v: Value = serde_json::from_str(r.body()).unwrap();
        let ids: Vec<String> = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|it| it["id"].as_str().unwrap().to_string())
            .collect();
        (v["by_kind"]["tool_access_request"].as_u64().unwrap(), ids)
    };
    let (bob_cnt, bob_ids) = list_aod_ids("human:bob").await;
    assert_eq!(bob_cnt, 0, "bob must see 0 tool_access_requests: {bob_ids:?}");
    assert!(bob_ids.is_empty());
    let (carol_cnt, carol_ids) = list_aod_ids("human:carol").await;
    assert_eq!(carol_cnt, 1, "admin carol sees only team runner: {carol_ids:?}");
    assert_eq!(carol_ids, vec![aod_team.clone()]);
    let (alice_cnt, alice_ids) = list_aod_ids("human:alice").await;
    assert_eq!(alice_cnt, 2, "alice sees own + team runner: {alice_ids:?}");

    let r_body = raw_http(
        u.addr,
        "GET",
        &format!("/api/nodes/{aod_alice}/body"),
        &[("x-impromptu-principal", "human:bob")],
        None,
    )
    .await;
    assert!(matches!(r_body.status, 403 | 404), "got {}", r_body.status);

    for (who, id) in [
        ("human:bob", &aod_alice),
        ("human:carol", &aod_alice),
        ("human:dana", &aod_alice),
        ("human:bob", &aod_team),
    ] {
        let r = raw_http(
            u.addr,
            "POST",
            &format!("/api/inbox/{id}/respond"),
            &hdrs(who),
            Some(r#"{"decision":"allow_once"}"#),
        )
        .await;
        assert!(matches!(r.status, 403 | 404), "{who} on {id}: {} {}", r.status, r.body());
    }
    assert_eq!(
        raw_http(u.addr, "POST", &format!("/api/inbox/{aod_alice}/respond"), &hdrs("human:alice"), Some(r#"{"decision":"allow_once"}"#)).await.status,
        200
    );
    assert_eq!(
        raw_http(u.addr, "POST", &format!("/api/inbox/{aod_team}/respond"), &hdrs("human:carol"), Some(r#"{"decision":"allow_once"}"#)).await.status,
        200
    );

    // 3. `decision_request` & `input_request` waiting only on `human:alice` + Owner override.
    let (dec_id, _) = create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            decision_kind: DecisionPromptKind::Question,
            question: "Pick rollout window".into(),
            title: None,
            context: None,
            options: vec![],
            requested_by: "agent:worker1".into(),
            target_handles: vec!["human:alice".into()],
            subject: None,
            metadata: None,
        },
    )
    .unwrap();
    set_waiting_on(
        &store,
        &alice,
        SetWaitingOnReq {
            node_id: dec_id.clone(),
            set: Some(vec!["human:alice".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        raw_http(u.addr, "POST", &format!("/api/inbox/{dec_id}/respond"), &hdrs("human"), Some(r#"{"answer":"now"}"#)).await.status,
        403
    );
    assert_eq!(
        raw_http(u.addr, "POST", &format!("/api/inbox/{dec_id}/respond"), &hdrs("human:bob"), Some(r#"{"answer":"now"}"#)).await.status,
        403
    );
    assert_eq!(
        raw_http(u.addr, "POST", &format!("/api/inbox/{dec_id}/respond"), &hdrs("human:bob"), Some(r#"{"answer":"now","override_target":true}"#)).await.status,
        403
    );
    assert_eq!(
        raw_http(u.addr, "POST", &format!("/api/inbox/{dec_id}/respond"), &hdrs("human:dana"), Some(r#"{"answer":"now"}"#)).await.status,
        403
    );
    let r_ovr = raw_http(
        u.addr,
        "POST",
        &format!("/api/inbox/{dec_id}/respond"),
        &hdrs("human:dana"),
        Some(r#"{"answer":"tomorrow","override_target":true}"#),
    )
    .await;
    assert_eq!(r_ovr.status, 200, "{}", r_ovr.body());
    let dec_after = store.node_get(&dec_id).unwrap().unwrap();
    assert_eq!(dec_after.body["overridden_target"], json!("human:alice"));
    let ovr_json: Value = serde_json::from_str(r_ovr.body()).unwrap();
    assert_eq!(ovr_json["item"]["overridden_target"], json!("human:alice"));

    store
        .commit_as(
            &Caller::agent("worker1").unwrap(),
            &[],
            &[CommitOp::PutNode {
                id: Some("inp-alice-only".into()),
                tags: vec![
                    "inbox".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                ],
                owner: "agent:worker1".into(),
                body: json!({
                    "kind": "input_request",
                    "inbox_kind": "input_request",
                    "status": "pending",
                    "prompt": "Confirm release tag?",
                }),
            }],
        )
        .unwrap();
    set_waiting_on(
        &store,
        &alice,
        SetWaitingOnReq {
            node_id: "inp-alice-only".into(),
            set: Some(vec!["human:alice".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        raw_http(u.addr, "POST", "/api/inbox/inp-alice-only/respond", &hdrs("human:bob"), Some(r#"{"text":"v1"}"#)).await.status,
        403
    );
    assert_eq!(
        raw_http(u.addr, "POST", "/api/inbox/inp-alice-only/respond", &hdrs("human:alice"), Some(r#"{"text":"v1"}"#)).await.status,
        200
    );

    // 4. `elevation_request` two-person veto over HTTP.
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({
                    "self_serve_groups": [],
                    "require_two_person_elevation": true,
                    "admin_approval_groups": ["kanban_writes"],
                }),
            }],
        )
        .unwrap();
    let tenancy = TenancyMode::multi_user(
        ["human:alice", "human:dana"],
        BTreeMap::from([
            ("human:bob".into(), PrincipalRole::Member),
            ("human:carol".into(), PrincipalRole::Admin),
        ]),
    );
    let aw_ctx = TrustedContext::for_turn("agent:alice--w", "human:alice", None, false, tenancy);
    let el = request_elevation(
        &store,
        &aw_ctx,
        ElevationRequest {
            power_group: PowerGroup::KanbanWrites,
            scopes: vec![],
            reason: "http two-person".into(),
            ttl_ms: 60_000,
        },
        store.now_ms(),
    )
    .unwrap();
    let el_path = format!("/api/inbox/{}/respond", elevation_inbox_node_id(&el.id));
    assert_eq!(
        raw_http(u.addr, "POST", &el_path, &hdrs("human:alice"), Some(r#"{"decision":"approve"}"#)).await.status,
        403
    );
    let r_el_ok = raw_http(
        u.addr,
        "POST",
        &el_path,
        &hdrs("human:carol"),
        Some(r#"{"decision":"approve"}"#),
    )
    .await;
    assert_eq!(r_el_ok.status, 200, "{}", r_el_ok.body());
    let el_after = store
        .table_get::<impromptu_services::Elevation>(el.id.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(el_after.status, "active");
    assert_eq!(el_after.approved_by.as_deref(), Some("human:carol"));

    u.end().await;
}

