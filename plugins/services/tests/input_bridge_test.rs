use impromptu_core::{Context, Input};
use impromptu_turn::{DoorClass, Part, ToolCall};
use impromptu_services::inbox::{create_inbox_node_and_emit, InboxCreateSpec};
use impromptu_services::{
    parse_inbox_input_response, store_get_input_handler, INPUT_REQUESTED_EVENT, INPUT_REQUEST_KIND,
    INPUT_RESPONDED_EVENT,
};
use impromptu_store::{human_caller, CommitOp, Handle, NodeQuery, Precondition, Store};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn mk_get_input_call(args: serde_json::Value, ctx: Option<Arc<Context>>) -> Input {
    let i = Input::new("get_input", impromptu_core::Event::new("tool", args), 1); match ctx { Some(c) => i.with_ctx(c), None => i }
}

async fn wait_for_pending_input_node(store: &Store, prompt_substr: &str) -> impromptu_store::Node {
    for _ in 0..100 {
        let nodes = store
            .node_query(NodeQuery {
                tags: vec!["inbox".into()],
                ..Default::default()
            })
            .unwrap();
        if let Some(n) = nodes.into_iter().find(|n| {
            n.body["kind"] == INPUT_REQUEST_KIND
                && n.body["status"] == "pending"
                && n.body["prompt"]
                    .as_str()
                    .is_some_and(|p| p.contains(prompt_substr))
        }) {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for pending input_request node matching '{prompt_substr}'");
}

#[tokio::test]
async fn store_get_input_handler_round_trips_requested_and_responded_with_schema_and_media() {
    let store = impromptu_store::in_memory_store();
    let mut human_sub = store.subscribe(&[Handle::Role("human".into())]).unwrap();

    let mut ctx = Context::default();
    let gi = store_get_input_handler(store.clone(), "worker1", Some(ctx.cancel.clone()));
    gi.register(&mut ctx);
    let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
    let state = None;

    let store_bg = store.clone();
    let responder = tokio::spawn(async move {
        // Wait for human subscription notification and pending inbox node.
        let note = tokio::time::timeout(Duration::from_secs(2), human_sub.recv())
            .await
            .expect("human sub notification")
            .expect("notification present");
        assert!(note.matched_handles.contains(&Handle::Role("human".into())));

        let node = wait_for_pending_input_node(&store_bg, "Approve release?").await;
        assert_eq!(node.body["inbox_kind"], INPUT_REQUEST_KIND);
        assert_eq!(node.body["request_id"], node.id);
        assert_eq!(node.body["agent"], "worker1");

        let mut next_body = node.body.clone();
        next_body["status"] = json!("responded");
        next_body["response"] = json!({
            "data": {"approved": true, "note": "ship it"},
            "media": [
                {"mime_type": "image/png", "blob_sha256": "A".repeat(64)}
            ]
        });
        store_bg
            .commit(
                &[Precondition::NodeVersion {
                    id: node.id.clone(),
                    expected: node.version,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags: vec!["inbox".into()],
                        owner: "human:owner".into(),
                        body: next_body.clone(),
                    },
                    CommitOp::EmitEvent {
                        kind: INPUT_RESPONDED_EVENT.into(),
                        actor: human_caller().principal,
                        target: node.id.clone(),
                        payload: next_body,
                    },
                ],
            )
            .unwrap();
    });

    let out = tool
        .invoke(
            mk_get_input_call(
                json!({
                    "prompt": "Approve release?",
                    "input_schema": {
                        "type": "object",
                        "properties": {
                            "approved": {"type": "boolean"},
                            "note": {"type": "string"}
                        },
                        "required": ["approved"]
                    },
                    "accept_media": ["image/*"],
                    "timeout_ms": 5000
                }),
                None,
            ),
            state,
        )
        .await
        .unwrap();

    responder.await.unwrap();

    let resp: impromptu_services::InputResponse =
        serde_json::from_str(out.as_text().unwrap()).unwrap();
    assert_eq!(resp.value, json!({"approved": true, "note": "ship it"}));
    assert_eq!(
        resp.parts,
        vec![Part::FileUri {
            mime_type: "image/png".into(),
            uri: format!("/api/blobs/{}", "a".repeat(64)),
        }]
    );

    let evs = store.events_since(0, None).unwrap();
    assert!(evs.iter().any(|e| e.kind == INPUT_REQUESTED_EVENT && e.actor == "agent:worker1"));
    assert!(evs.iter().any(|e| e.kind == INPUT_RESPONDED_EVENT && e.actor == "human:owner"));
}

#[tokio::test]
async fn store_get_input_handler_supports_text_coercion_cancel_and_timeout() {
    let store = impromptu_store::in_memory_store();
    let cancel = CancellationToken::new();
    let mut ctx = Context::default();
    let gi = store_get_input_handler(store.clone(), "worker2", Some(cancel.clone()));
    gi.register(&mut ctx);
    let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
    let state = None;

    // 1. Text response coerced against boolean schema via event-only `input.responded`.
    let store_bg = store.clone();
    let t1 = tokio::spawn(async move {
        let node = wait_for_pending_input_node(&store_bg, "Proceed?").await;
        store_bg
            .commit(
                &[],
                &[CommitOp::EmitEvent {
                    kind: INPUT_RESPONDED_EVENT.into(),
                    actor: "human:owner".into(),
                    target: node.id,
                    payload: json!({
                        "status": "responded",
                        "text": "yes"
                    }),
                }],
            )
            .unwrap();
    });
    let out = tool
        .invoke(
            mk_get_input_call(
                json!({
                    "prompt": "Proceed?",
                    "input_schema": {"type": "boolean"},
                    "timeout_ms": 5000
                }),
                None,
            ),
            state.clone(),
        )
        .await
        .unwrap();
    t1.await.unwrap();
    let resp: impromptu_services::InputResponse =
        serde_json::from_str(out.as_text().unwrap()).unwrap();
    assert_eq!(resp.value, json!(true));

    // 2. Cancelled inbox node returns Err("cancelled").
    let store_bg = store.clone();
    let t2 = tokio::spawn(async move {
        let node = wait_for_pending_input_node(&store_bg, "Cancel me").await;
        let mut body = node.body.clone();
        body["status"] = json!("cancelled");
        store_bg
            .commit(
                &[Precondition::NodeVersion {
                    id: node.id.clone(),
                    expected: node.version,
                }],
                &[CommitOp::PutNode {
                    id: Some(node.id),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body,
                }],
            )
            .unwrap();
    });
    let err_cancel = tool
        .invoke(
            mk_get_input_call(json!({"prompt": "Cancel me", "timeout_ms": 5000}), None),
            state.clone(),
        )
        .await
        .unwrap_err();
    t2.await.unwrap();
    assert_eq!(err_cancel, "cancelled");

    // 3. Timeout returns Err("deadline exceeded") and marks node expired.
    let err_timeout = tool
        .invoke(
            mk_get_input_call(json!({"prompt": "No reply", "timeout_ms": 40}), None),
            state.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(err_timeout, "deadline exceeded");
    let mut marked_expired = false;
    for _ in 0..50 {
        let found = store
            .node_query(NodeQuery {
                tags: vec!["inbox".into()],
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .find(|n| n.body["prompt"] == "No reply");
        if found.as_ref().is_some_and(|n| n.body["status"] == "expired") {
            marked_expired = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(marked_expired, "timed-out node must transition to expired");

    // 4. GetInput::into_door_confirm works seamlessly over Store Inbox, and CancellationToken aborts cleanly.
    let door_confirm = gi.into_door_confirm();
    let store_bg = store.clone();
    let t3 = tokio::spawn(async move {
        let node = wait_for_pending_input_node(&store_bg, "Confirm one_way action 'run_shell'").await;
        let mut body = node.body.clone();
        body["status"] = json!("responded");
        body["response"] = json!({"value": true});
        store_bg
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(node.id),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body,
                }],
            )
            .unwrap();
    });
    let tc = ToolCall {
        id: "tc1".into(),
        name: "run_shell".into(),
        args: json!({"cmd": "echo hi"}),
        signature: None,
    };
    door_confirm(&tc, DoorClass::OneWay).await.unwrap();
    t3.await.unwrap();

    let cancel_bg = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        cancel_bg.cancel();
    });
    let err_tok = door_confirm(&tc, DoorClass::OneWay).await.unwrap_err();
    assert_eq!(err_tok, "cancelled");
}

#[test]
fn create_inbox_node_and_emit_is_race_safe_under_concurrent_allocation() {
    let store = impromptu_store::in_memory_store();
    let ids: Vec<String> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        for idx in 0..8 {
            let st = store.clone();
            handles.push(s.spawn(move || {
                let (id, _) = create_inbox_node_and_emit(
                    &st,
                    InboxCreateSpec {
                        id_prefix: "inbox_input",
                        node_owner: format!("worker{idx}"),
                        event_kind: INPUT_REQUESTED_EVENT.into(),
                        event_actor: format!("worker{idx}"),
                        handles: vec!["role:human".into()],
                    },
                    |id| json!({"kind": INPUT_REQUEST_KIND, "request_id": id, "status": "pending"}),
                )
                .unwrap();
                id
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let uniq: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(uniq.len(), 8, "concurrent allocation must produce 8 unique ids: {ids:?}");
    let nodes = store
        .node_query(NodeQuery {
            tags: vec!["inbox".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(nodes.len(), 8);
}

#[test]
fn parse_inbox_input_response_validates_blob_sha256_and_null_value_precedence() {
    for bad_sha in ["../../admin", "abc123", "0123?foo=bar", &format!("{}z", "a".repeat(63))] {
        let err = parse_inbox_input_response(
            &json!({
                "text": "ok",
                "media": [{"mime_type": "image/png", "blob_sha256": bad_sha}]
            }),
            None,
        )
        .unwrap_err();
        assert!(err.contains("64 hex chars"), "expected sha validation error for {bad_sha}: {err}");
    }

    let parsed = parse_inbox_input_response(
        &json!({"value": null, "data": null, "text": "yes"}),
        Some(&json!({"type": "boolean"})),
    )
    .unwrap();
    assert_eq!(parsed.value, json!(true));

    let explicit_null = parse_inbox_input_response(&json!({"value": null}), None).unwrap();
    assert_eq!(explicit_null.value, json!(null));
}

#[tokio::test]
async fn unified_inbox_review_digest_and_ui_prompt_blocked_kind_round_trip() {
    use impromptu_services::rpc::UiPromptRequest;
    use impromptu_services::inbox::{
        acknowledge_digest_inbox_node, create_digest_inbox_node, create_review_request_inbox_node,
        resolve_review_inbox_node, INBOX_KIND_DIGEST, INBOX_KIND_REVIEW_REQUEST,
    };
    use impromptu_services::input_bridge::request_ui_prompt_via_inbox;
    use impromptu_store::{human_caller, Caller, CommitOp};

    let store = impromptu_store::in_memory_store();
    let human = human_caller();
    let agent = Caller::new("worker1");

    // 1. Review request inbox node + CAS human resolution (reject non-human & double-resolve).
    let (rev_id, _) = create_review_request_inbox_node(
        &store,
        "worker1",
        "Review CL 1040",
        "Verify method specs",
        Some("task-10"),
        None,
    )
    .unwrap();
    let rev_node = store.node_get(&rev_id).unwrap().unwrap();
    assert_eq!(rev_node.body["inbox_kind"], INBOX_KIND_REVIEW_REQUEST);
    assert_eq!(rev_node.body["blocked_kind"], INBOX_KIND_REVIEW_REQUEST);

    assert!(resolve_review_inbox_node(&store, &agent, &rev_id, "approve", None).is_err());
    let resolved_rev =
        resolve_review_inbox_node(&store, &human, &rev_id, "approve", Some("lgtm")).unwrap();
    assert_eq!(resolved_rev.body["status"], "resolved");
    assert_eq!(resolved_rev.body["verdict"], "approve");
    assert!(resolve_review_inbox_node(&store, &human, &rev_id, "changes", None).is_err());

    // 2. Task in `in_review` resolved via unified review helper:
    //    - Wrong-kind node rejected fail-closed
    //    - Duplicate reviewer cannot double-count toward required_approvals >= 2
    //    - Later `changes` verdict from same reviewer supersedes prior `approve`
    store
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-in-rev".into()),
                    tags: vec!["task".into()],
                    owner: "worker2".into(),
                    body: json!({
                        "title": "Harden inbox",
                        "status": "in_review",
                        "owner": "worker2",
                        "required_approvals": 2,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("not-a-review".into()),
                    tags: vec!["note".into()],
                    owner: "worker2".into(),
                    body: json!({"status": "pending", "text": "plain note"}),
                },
            ],
        )
        .unwrap();
    assert!(resolve_review_inbox_node(&store, &human, "not-a-review", "approve", None).is_err());
    assert!(acknowledge_digest_inbox_node(&store, &human, "not-a-review", "acknowledge").is_err());

    let rev_dup1 =
        resolve_review_inbox_node(&store, &human, "task-in-rev", "approve", Some("round 1"))
            .unwrap();
    assert_eq!(rev_dup1.body["status"], "in_review");
    let rev_dup2 =
        resolve_review_inbox_node(&store, &human, "task-in-rev", "approve", Some("dup vote"))
            .unwrap();
    assert_eq!(
        rev_dup2.body["status"], "in_review",
        "same reviewer approving twice must not reach required_approvals=2"
    );
    let rev_task =
        resolve_review_inbox_node(&store, &human, "task-in-rev", "changes", Some("fix nit"))
            .unwrap();
    assert_eq!(rev_task.body["status"], "in_progress");
    assert_eq!(rev_task.body["reviews"].as_array().unwrap().len(), 3);

    // 3. Proactive digest node + human acknowledge.
    let (dig_id, _) = create_digest_inbox_node(
        &store,
        "cron",
        "Daily Friction Digest",
        "2 repeated tool failures observed",
        Some("cron.tick"),
        None,
    )
    .unwrap();
    let dig_node = store.node_get(&dig_id).unwrap().unwrap();
    assert_eq!(dig_node.body["inbox_kind"], INBOX_KIND_DIGEST);
    assert!(acknowledge_digest_inbox_node(&store, &agent, &dig_id, "acknowledge").is_err());
    let acked = acknowledge_digest_inbox_node(&store, &human, &dig_id, "acknowledge").unwrap();
    assert_eq!(acked.body["status"], "resolved");
    assert_eq!(acked.body["action"], "acknowledge");
    assert!(acknowledge_digest_inbox_node(&store, &human, &dig_id, "dismiss").is_err());

    // 4. `request_ui_prompt_via_inbox` carries `blocked_kind` through Inbox node & response.
    let store_bg = store.clone();
    let resolver = tokio::spawn(async move {
        let node = wait_for_pending_input_node(&store_bg, "Approve one-way step?").await;
        assert_eq!(node.body["blocked_kind"], "one_way_gate");
        let mut body = node.body.clone();
        body["status"] = json!("responded");
        body["response"] = json!({"value": "confirmed"});
        store_bg
            .commit(
                &[Precondition::NodeVersion {
                    id: node.id.clone(),
                    expected: node.version,
                }],
                &[CommitOp::PutNode {
                    id: Some(node.id),
                    tags: vec!["inbox".into()],
                    owner: "worker1".into(),
                    body,
                }],
            )
            .unwrap();
    });
    let ui_resp = request_ui_prompt_via_inbox(
        &store,
        "worker1",
        &UiPromptRequest {
            prompt: "Approve one-way step?".into(),
            blocked_kind: Some("one_way_gate".into()),
            title: Some("Gate".into()),
            timeout_ms: Some(5000),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    resolver.await.unwrap();
    assert_eq!(ui_resp.value, json!("confirmed"));
    assert_eq!(ui_resp.blocked_kind.as_deref(), Some("one_way_gate"));
}

#[tokio::test]
async fn store_get_input_timeout_marks_expired_not_cancelled_under_commit_latency() {
    use impromptu_store::{StoreBackend, StoreSubscription, TableSchema};
    use std::sync::Arc;

    // Wraps a StoreBackend with a realistic multi-millisecond commit delay (mirroring SQLite/RPC
    // inbox node creation) so `run_get_input`'s outer `sleep(timeout_ms)` fires before an inner
    // deadline started after `create_inbox_node_and_emit`.
    struct DelayedCommitBackend {
        inner: Arc<dyn StoreBackend>,
        commit_delay: Duration,
    }
    impl StoreBackend for DelayedCommitBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn read(
            &self,
            q: impromptu_store::StoreRead,
        ) -> Result<impromptu_store::StoreReadResult, String> {
            self.inner.read(q)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            std::thread::sleep(self.commit_delay);
            self.inner.commit(pre, ops)
        }
        fn subscribe(&self, handles: &[impromptu_store::Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    let inner = impromptu_store::in_memory_store();
    let delayed = impromptu_store::Store::from_backend(Arc::new(DelayedCommitBackend {
        inner: inner.backend().clone(),
        commit_delay: Duration::from_millis(12),
    }));

    let mut ctx = Context::default();
    let gi = store_get_input_handler(delayed.clone(), "worker4", None);
    gi.register(&mut ctx);
    let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();

    let err = tool
        .invoke(
            mk_get_input_call(json!({"prompt": "Slow store prompt", "timeout_ms": 40}), None),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, "deadline exceeded");

    let mut final_status = None;
    for _ in 0..50 {
        let node = inner
            .node_query(NodeQuery {
                tags: vec!["inbox".into()],
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .find(|n| n.body["prompt"] == "Slow store prompt");
        if let Some(n) = node {
            let s = n.body["status"].as_str().unwrap_or("").to_string();
            if s != "pending" {
                final_status = Some(s);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        final_status.as_deref(),
        Some("expired"),
        "timed-out inbox node must be marked expired, not cancelled"
    );
}

#[test]
fn ui_prompt_method_spec_and_blocked_kind_contract() {
    use impromptu_core::rpc::MethodSpec;
    use impromptu_services::rpc::{UiPromptRequest, UiPromptResponse, METHOD_UI_PROMPT};

    let spec = MethodSpec::rpc::<UiPromptRequest, UiPromptResponse>(METHOD_UI_PROMPT);
    spec.validate().unwrap();
    assert!(spec.input_schema["properties"]["blocked_kind"].is_object());

    let req: UiPromptRequest = serde_json::from_value(json!({
        "prompt": "Confirm destructive write",
        "blocked_kind": "one_way_gate",
        "title": "Action blocked",
        "timeout_ms": 5000
    }))
    .unwrap();
    assert_eq!(req.blocked_kind.as_deref(), Some("one_way_gate"));
    assert_eq!(req.title.as_deref(), Some("Action blocked"));

    // Reject unknown fields fail-closed.
    assert!(serde_json::from_value::<UiPromptRequest>(json!({
        "prompt": "ok",
        "unknown_field": 1
    }))
    .is_err());

    let resp: UiPromptResponse = serde_json::from_value(json!({
        "value": true,
        "blocked_kind": "one_way_gate"
    }))
    .unwrap();
    assert_eq!(resp.value, json!(true));
    assert_eq!(resp.blocked_kind.as_deref(), Some("one_way_gate"));
}

