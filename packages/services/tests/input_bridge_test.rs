use impromptu_core::{Context, Input};
use impromptu_core::agent::{Part, ToolCall};
use impromptu_core::tool::DoorClass;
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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
        acknowledge_digest_inbox_node, create_inbox_node_and_emit, resolve_review_inbox_node,
        InboxCreateSpec, DIGEST_ACKNOWLEDGED_EVENT, INBOX_KIND_DIGEST, INBOX_KIND_REVIEW_REQUEST,
        INBOX_NODE_KIND, REVIEW_RESPONDED_EVENT,
    };
    use impromptu_services::input_bridge::request_ui_prompt_via_inbox;
    use impromptu_store::{human_caller, Caller, CommitOp};

    let store = impromptu_store::in_memory_store();
    let human = human_caller();
    let agent = Caller::new("worker1");

    // 1. Review request inbox node + CAS human resolution (reject non-human & double-resolve).
    let (rev_id, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_rev",
            node_owner: "worker1".into(),
            event_kind: "review.requested".into(),
            event_actor: "worker1".into(),
            handles: vec!["role:human".into(), "agent:worker1".into()],
        },
        |id| {
            json!({
                "kind": INBOX_KIND_REVIEW_REQUEST,
                "inbox_kind": INBOX_KIND_REVIEW_REQUEST,
                "blocked_kind": INBOX_KIND_REVIEW_REQUEST,
                "request_id": id,
                "agent": "worker1",
                "principal": "worker1",
                "title": "Review CL 1040",
                "prompt": "Verify method specs",
                "target_ref": "task-10",
                "status": "pending",
            })
        },
    )
    .unwrap();
    let rev_node = store.node_get(&rev_id).unwrap().unwrap();
    assert_eq!(rev_node.body["inbox_kind"], INBOX_KIND_REVIEW_REQUEST);
    assert_eq!(rev_node.body["blocked_kind"], INBOX_KIND_REVIEW_REQUEST);
    assert_eq!(rev_node.tags, vec!["attention:review", INBOX_NODE_KIND, "status:pending"]);

    assert!(resolve_review_inbox_node(&store, &agent, &rev_id, "approve", None).is_err());
    let resolved_rev =
        resolve_review_inbox_node(&store, &human, &rev_id, "approve", Some("lgtm")).unwrap();
    assert_eq!(
        resolved_rev.owner, "agent:worker1",
        "inbox review resolution must preserve node.owner"
    );
    assert_eq!(resolved_rev.tags, vec![INBOX_NODE_KIND, "status:resolved"]);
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

    // Task reviews are rejected by `resolve_review_inbox_node` (must go through canonical
    // `task_review`; zero duplicate quorum math or body-only status/owner mutation in services).
    let before_task = store.node_get("task-in-rev").unwrap().unwrap();
    for verdict in ["approve", "changes"] {
        let err = resolve_review_inbox_node(&store, &human, "task-in-rev", verdict, Some("note"))
            .unwrap_err();
        assert!(err.contains("canonical task_review"), "unexpected err for {verdict}: {err}");
    }
    let after_task = store.node_get("task-in-rev").unwrap().unwrap();
    assert_eq!(after_task.version, before_task.version);
    assert_eq!(after_task.owner, before_task.owner);
    assert_eq!(after_task.tags, before_task.tags);
    assert_eq!(after_task.body["status"], "in_review");

    // Self-approval on a standalone human-owned inbox review_request is also rejected.
    let (self_rev_id, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_rev_self",
            node_owner: human.principal.clone(),
            event_kind: "review.requested".into(),
            event_actor: human.principal.clone(),
            handles: vec!["role:human".into()],
        },
        |id| {
            json!({
                "kind": INBOX_KIND_REVIEW_REQUEST,
                "inbox_kind": INBOX_KIND_REVIEW_REQUEST,
                "request_id": id,
                "status": "pending",
            })
        },
    )
    .unwrap();
    let self_err =
        resolve_review_inbox_node(&store, &human, &self_rev_id, "approve", None).unwrap_err();
    assert!(self_err.contains("self-approval forbidden"), "{self_err}");

    // 3. Proactive digest node + human acknowledge (with explicit human handle).
    let (dig_id, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_dig",
            node_owner: "cron".into(),
            event_kind: "digest.created".into(),
            event_actor: "cron".into(),
            handles: vec!["human:alice".into(), "agent:cron".into()],
        },
        |id| {
            json!({
                "kind": INBOX_KIND_DIGEST,
                "inbox_kind": INBOX_KIND_DIGEST,
                "blocked_kind": INBOX_KIND_DIGEST,
                "request_id": id,
                "agent": "cron",
                "principal": "cron",
                "title": "Daily Friction Digest",
                "prompt": "2 repeated tool failures observed",
                "summary": "2 repeated tool failures observed",
                "source": "cron.tick",
                "status": "pending",
            })
        },
    )
    .unwrap();
    let dig_node = store.node_get(&dig_id).unwrap().unwrap();
    assert_eq!(dig_node.body["inbox_kind"], INBOX_KIND_DIGEST);
    assert_eq!(dig_node.tags, vec!["attention:triage", INBOX_NODE_KIND, "status:pending"]);
    assert!(acknowledge_digest_inbox_node(&store, &agent, &dig_id, "acknowledge").is_err());
    let acked = acknowledge_digest_inbox_node(&store, &human, &dig_id, "acknowledge").unwrap();
    assert_eq!(acked.body["status"], "resolved");
    assert_eq!(acked.body["action"], "acknowledge");
    assert_eq!(acked.tags, vec![INBOX_NODE_KIND, "status:resolved"]);
    let evs = store.events_since(0, None).unwrap();
    assert!(evs.iter().any(|e| e.kind == REVIEW_RESPONDED_EVENT && e.target == rev_id));
    assert!(evs.iter().any(|e| e.kind == "digest.created"
        && e.target == dig_id
        && e.payload["handles"]
            .as_array()
            .is_some_and(|hs| hs.contains(&json!("human:alice")))));
    assert!(evs.iter().any(|e| e.kind == DIGEST_ACKNOWLEDGED_EVENT && e.target == dig_id));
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

#[tokio::test]
async fn store_get_input_delayed_first_poll_and_commit_exceeding_timeout_mark_expired_not_cancelled(
) {
    use impromptu_services::run_get_input;
    use impromptu_services::InputRequest;
    use impromptu_store::{StoreBackend, StoreSubscription, TableSchema};
    use std::pin::Pin;
    use std::task::{Context as TaskContext, Poll};

    async fn wait_for_terminal_status(store: &Store, prompt: &str) -> Option<String> {
        for _ in 0..100 {
            let node = store
                .node_query(NodeQuery {
                    tags: vec!["inbox".into()],
                    ..Default::default()
                })
                .unwrap()
                .into_iter()
                .find(|n| n.body["prompt"] == prompt);
            if let Some(n) = node {
                let s = n.body["status"].as_str().unwrap_or("").to_string();
                if s != "pending" {
                    return Some(s);
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        None
    }

    // 1. Reproduce a delay between creating the handler future (and outer sleep) and first-polling
    //    the handler future. Without eager `started` capture before returning the lazy `async fn`,
    //    `t_started > t_sleep`, so `run_get_input`'s outer timeout drops `fut` while
    //    `Instant::now() < handler_deadline` and `InboxPendingGuard::drop` marks it `cancelled`.
    {
        struct DelayFirstPoll<F> {
            inner: Pin<Box<F>>,
            delay: Duration,
            delayed: bool,
        }
        impl<F: std::future::Future> std::future::Future for DelayFirstPoll<F> {
            type Output = F::Output;
            fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
                if !self.delayed {
                    self.delayed = true;
                    std::thread::sleep(self.delay);
                }
                self.inner.as_mut().poll(cx)
            }
        }

        let store = impromptu_store::in_memory_store();
        let gi = store_get_input_handler(store.clone(), "worker-delay", None);
        let raw_handler = gi.input_handler().expect("store_get_input_handler installs handler");
        let delayed_handler: impromptu_services::InputHandler = Arc::new(move |req| {
            let fut = raw_handler(req);
            Box::pin(DelayFirstPoll {
                inner: Box::pin(fut),
                delay: Duration::from_millis(15),
                delayed: false,
            })
        });

        let err = run_get_input(
            InputRequest {
                prompt: "Delayed first poll prompt".into(),
                input_schema: None,
                accept_media: None,
                timeout_ms: Some(40),
            },
            mk_get_input_call(json!({"prompt": "Delayed first poll prompt", "timeout_ms": 40}), None),
            Some(delayed_handler),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "deadline exceeded");
        assert_eq!(
            wait_for_terminal_status(&store, "Delayed first poll prompt").await.as_deref(),
            Some("expired"),
            "delayed first poll must still expire the inbox node, not cancel it"
        );
    }

    // 1b. Also exercise the `with_context_handler` path (`GetInput::tool()`), verifying that
    //     creating the tool future before a delay and then invoking it still expires cleanly
    //     without cancelling the inbox node when `timeout_ms` elapses.
    {
        let store = impromptu_store::in_memory_store();
        let mut ctx = Context::default();
        store_get_input_handler(store.clone(), "worker-ctx-delay", None).register(&mut ctx);
        let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
        let fut = tool.invoke(
            mk_get_input_call(
                json!({"prompt": "Delayed ctx handler prompt", "timeout_ms": 40}),
                None,
            ),
            None,
        );
        std::thread::sleep(Duration::from_millis(15));
        let err = fut.await.unwrap_err();
        assert_eq!(err, "deadline exceeded");
        assert_eq!(
            wait_for_terminal_status(&store, "Delayed ctx handler prompt").await.as_deref(),
            Some("expired"),
            "delayed context-handler invocation must expire the inbox node, not cancel it"
        );
    }

    // 2. When `commit_delay >= timeout_ms`, `create_inbox_node_and_emit` finishes on first poll
    //    after `deadline` has already passed and `wait_for_inbox_resolution_until` immediately
    //    marks the inbox node `expired`.
    {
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
            commit_delay: Duration::from_millis(50),
        }));
        let mut ctx = Context::default();
        store_get_input_handler(delayed, "worker-slow-commit", None).register(&mut ctx);
        let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();

        let err = tool
            .invoke(
                mk_get_input_call(
                    json!({"prompt": "Commit exceeds timeout prompt", "timeout_ms": 30}),
                    None,
                ),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err, "deadline exceeded");
        assert_eq!(
            wait_for_terminal_status(&inner, "Commit exceeds timeout prompt").await.as_deref(),
            Some("expired"),
            "commit exceeding timeout_ms must mark inbox node expired, not cancelled"
        );
    }

    // 3. Explicit early cancel strictly before deadline still marks the inbox node `cancelled`.
    {
        let store = impromptu_store::in_memory_store();
        let cancel = CancellationToken::new();
        let mut ctx = Context::default();
        ctx.cancel = cancel.clone();
        store_get_input_handler(store.clone(), "worker-cancel", Some(cancel.clone()))
            .register(&mut ctx);
        let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
        let ctx_arc = Arc::new(ctx);

        let store_bg = store.clone();
        let cancel_bg = cancel.clone();
        let canceller = tokio::spawn(async move {
            let _ = wait_for_pending_input_node(&store_bg, "Early cancel prompt").await;
            cancel_bg.cancel();
        });

        let err = tool
            .invoke(
                mk_get_input_call(
                    json!({"prompt": "Early cancel prompt", "timeout_ms": 5000}),
                    Some(ctx_arc),
                ),
                None,
            )
            .await
            .unwrap_err();
        canceller.await.unwrap();
        assert_eq!(err, "cancelled");
        assert_eq!(
            wait_for_terminal_status(&store, "Early cancel prompt").await.as_deref(),
            Some("cancelled"),
            "explicit cancel before deadline must mark inbox node cancelled"
        );
    }

    // 4. Timely `input.responded` before deadline still resolves `responded`.
    {
        let store = impromptu_store::in_memory_store();
        store.seed_owner("human:owner").unwrap();
        let mut ctx = Context::default();
        store_get_input_handler(store.clone(), "worker-respond", None).register(&mut ctx);
        let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();

        let store_bg = store.clone();
        let responder = tokio::spawn(async move {
            let node = wait_for_pending_input_node(&store_bg, "Timely respond prompt").await;
            let mut next_body = node.body.clone();
            next_body["status"] = json!("responded");
            next_body["response"] = json!({"value": "ok"});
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
                            owner: human_caller().principal,
                            body: next_body.clone(),
                        },
                        CommitOp::EmitEvent {
                            kind: INPUT_RESPONDED_EVENT.into(),
                            actor: human_caller().principal,
                            target: node.id,
                            payload: next_body,
                        },
                    ],
                )
                .unwrap();
        });

        let out = tool
            .invoke(
                mk_get_input_call(
                    json!({"prompt": "Timely respond prompt", "timeout_ms": 5000}),
                    None,
                ),
                None,
            )
            .await
            .unwrap();
        responder.await.unwrap();
        let parsed: serde_json::Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
        assert_eq!(parsed["value"], "ok");
        assert_eq!(
            wait_for_terminal_status(&store, "Timely respond prompt").await.as_deref(),
            Some("responded")
        );
    }

    // 5. Dropping the handler future strictly before its deadline (without cancelling a token)
    //    still marks the pending inbox node `cancelled`, never `expired`.
    {
        let store = impromptu_store::in_memory_store();
        let gi = store_get_input_handler(store.clone(), "worker-early-drop", None);
        let raw_handler = gi.input_handler().expect("store_get_input_handler installs handler");
        let mut fut = raw_handler(InputRequest {
            prompt: "Early drop before deadline".into(),
            input_schema: None,
            accept_media: None,
            timeout_ms: Some(5000),
        });
        let waiter = tokio::spawn({
            let store = store.clone();
            async move { wait_for_pending_input_node(&store, "Early drop before deadline").await }
        });
        tokio::select! {
            _ = &mut fut => panic!("input future must not resolve before human response"),
            _ = waiter => {}
        }
        drop(fut);
        assert_eq!(
            wait_for_terminal_status(&store, "Early drop before deadline").await.as_deref(),
            Some("cancelled"),
            "dropping handler future before deadline must mark inbox node cancelled"
        );
    }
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

#[tokio::test]
async fn standalone_services_inbox_lifecycle_events_and_sqlite_restart_durability() {
    use impromptu_services::inbox::{INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND};
    use impromptu_services::tool_access::{resolve_tool_access_inbox_node, AoDDecision};
    use impromptu_services::{
        approve_elevation, drop_elevation, elevation_inbox_node_id, request_elevation,
        sweep_expired_elevations, ElevationRequest, PowerGroup, PrincipalRole, StoreRoster,
        TrustedContext, ELEVATION_APPROVED_EVENT, ELEVATION_DROPPED_EVENT,
        ELEVATION_EXPIRED_EVENT, ELEVATION_REQUESTED_EVENT,
    };
    use impromptu_store::open_store_path;
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("services.db");
    let store = open_store_path(&db).unwrap();

    // 1. Standalone `get_input` respond, expire, and cancel carry only the `inbox` tag and emit
    //    `services`-owned lifecycle events without requiring `packages/swarm`.
    let mut ctx = Context::default();
    store_get_input_handler(store.clone(), "worker1", Some(ctx.cancel.clone())).register(&mut ctx);
    let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();

    let store_bg = store.clone();
    let responder = tokio::spawn(async move {
        let node = wait_for_pending_input_node(&store_bg, "Confirm deploy?").await;
        assert_eq!(node.tags, vec!["attention:decision", INBOX_NODE_KIND, "status:pending"]);
        let mut next_body = node.body.clone();
        next_body["status"] = json!("responded");
        next_body["response"] = json!({ "data": "yes" });
        store_bg
            .commit_as(
                &human_caller(),
                &[Precondition::NodeVersion { id: node.id.clone(), expected: node.version }],
                &[
                    CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                        owner: node.owner.clone(),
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
        node.id
    });
    tool.invoke(mk_get_input_call(json!({ "prompt": "Confirm deploy?", "timeout_ms": 5000 }), None), None)
        .await
        .unwrap();
    let resp_id = responder.await.unwrap();
    assert_eq!(
        store.node_get(&resp_id).unwrap().unwrap().tags,
        vec![INBOX_NODE_KIND, "status:responded"]
    );

    let exp_err = tool
        .invoke(mk_get_input_call(json!({ "prompt": "Will expire?", "timeout_ms": 50 }), None), None)
        .await
        .unwrap_err();
    assert!(exp_err.contains("deadline") || exp_err.contains("timed out"), "{exp_err}");
    let mut exp_node = None;
    for _ in 0..50 {
        if let Some(n) = store
            .node_query(NodeQuery { tags: vec![INBOX_NODE_KIND.into()], ..Default::default() })
            .unwrap()
            .into_iter()
            .find(|n| n.body["prompt"] == "Will expire?" && n.body["status"] == "expired")
        {
            exp_node = Some(n);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let exp_node = exp_node.expect("expired inbox node");
    assert_eq!(exp_node.tags, vec![INBOX_NODE_KIND, "status:expired"]);

    let cancel = CancellationToken::new();
    let mut cctx = Context::default();
    store_get_input_handler(store.clone(), "worker1", Some(cancel.clone())).register(&mut cctx);
    let ctool = cctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
    let store_c = store.clone();
    let canceller = tokio::spawn(async move {
        let node = wait_for_pending_input_node(&store_c, "Will cancel?").await;
        assert_eq!(node.tags, vec!["attention:decision", INBOX_NODE_KIND, "status:pending"]);
        cancel.cancel();
        node.id
    });
    assert!(ctool
        .invoke(mk_get_input_call(json!({ "prompt": "Will cancel?", "timeout_ms": 5000 }), None), None)
        .await
        .is_err());
    let cancel_id = canceller.await.unwrap();
    let cancelled = store.node_get(&cancel_id).unwrap().unwrap();
    assert_eq!(cancelled.body["status"], "cancelled");
    assert_eq!(cancelled.tags, vec![INBOX_NODE_KIND, "status:cancelled"]);

    // 2. Pending tool-access & elevation inbox nodes persist across SQLite reopen with only the
    //    `inbox` tag, and emit `inbox_node_id` + owner `handles` on elevation lifecycle events.
    let (aod_id, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "worker1".into(),
            event_kind: "tool_access.requested".into(),
            event_actor: "worker1".into(),
            handles: vec!["role:human".into(), "agent:worker1".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "worker1",
                "tool": "run_shell_command",
                "scope": "tool:run_shell_command",
                "reason": "run check",
            })
        },
    )
    .unwrap();

    let now_ms = store.now_ms();
    let mut members = BTreeMap::new();
    members.insert("human:bob".into(), PrincipalRole::Member);
    let tenancy = StoreRoster::new(["human:owner"], members);
    let owner_ctx = TrustedContext::for_turn("human:owner", "human:owner", None, false, tenancy.clone());
    let worker_ctx = TrustedContext::for_turn("agent:worker1", "human:owner", None, false, tenancy);

    let el_approve = request_elevation(
        &store,
        &worker_ctx,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec![],
            reason: "build".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    let el_drop = request_elevation(
        &store,
        &worker_ctx,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec![],
            reason: "scratch".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    drop(store);

    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
    let reopened = open_store_path(&db).unwrap();
    let el_approve_inbox = elevation_inbox_node_id(&el_approve.id);
    let el_drop_inbox = elevation_inbox_node_id(&el_drop.id);
    for id in [&aod_id, &el_approve_inbox, &el_drop_inbox] {
        let n = reopened.node_get(id).unwrap().unwrap();
        assert_eq!(n.body["status"], "pending");
        assert_eq!(n.tags, vec!["attention:decision", INBOX_NODE_KIND, "status:pending"]);
    }

    resolve_tool_access_inbox_node(
        &reopened,
        &human_caller(),
        &aod_id,
        AoDDecision::Deny,
        None,
        None,
    )
    .unwrap();
    approve_elevation(&reopened, &owner_ctx, &el_approve.id, now_ms).unwrap();
    drop_elevation(&reopened, &worker_ctx, &el_drop.id, "no longer needed", now_ms).unwrap();

    for (id, want_status) in [
        (&aod_id, "denied"),
        (&el_approve_inbox, "approved"),
        (&el_drop_inbox, "dropped"),
    ] {
        let n = reopened.node_get(id).unwrap().unwrap();
        assert_eq!(n.body["status"], want_status);
        assert_eq!(n.tags, vec![INBOX_NODE_KIND, &format!("status:{want_status}")]);
    }

    let evs = reopened.events_since(0, None).unwrap();
    assert!(evs.iter().any(|e| e.kind == "tool_access.resolved"
        && e.target == aod_id
        && e.payload["status"] == json!("denied")));
    assert!(evs.iter().any(|e| e.kind == ELEVATION_REQUESTED_EVENT
        && e.target == el_approve.id
        && e.payload["inbox_node_id"] == json!(el_approve_inbox)
        && e.payload["handles"]
            .as_array()
            .is_some_and(|hs| hs.contains(&json!("human:owner")))));
    assert!(evs.iter().any(|e| e.kind == ELEVATION_APPROVED_EVENT
        && e.target == el_approve.id
        && e.payload["inbox_node_id"] == json!(el_approve_inbox)));
    assert!(evs.iter().any(|e| e.kind == ELEVATION_DROPPED_EVENT
        && e.target == el_drop.id
        && e.payload["inbox_node_id"] == json!(el_drop_inbox)));

    // 3. Configured non-default human owner handles and `inbox_node_id` propagate on
    //    `elevation.requested` and `elevation.expired` with zero extra tags.
    let local = impromptu_store::in_memory_store();
    let alice_tenancy = StoreRoster::solo("human:alice");
    let alice_ctx =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, alice_tenancy.clone());
    let alice_worker =
        TrustedContext::for_turn("agent:worker1", "human:alice", None, false, alice_tenancy);
    let el_exp = request_elevation(
        &local,
        &alice_worker,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec![],
            reason: "expire-check".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    let el_exp_inbox = elevation_inbox_node_id(&el_exp.id);
    let el_node = local.node_get(&el_exp_inbox).unwrap().unwrap();
    assert_eq!(el_node.tags, vec!["attention:decision", INBOX_NODE_KIND, "status:pending"]);
    assert_eq!(el_node.body["handles"], json!(["human:alice"]));
    approve_elevation(&local, &alice_ctx, &el_exp.id, now_ms).unwrap();
    let expired = sweep_expired_elevations(&local, now_ms + 60_000).unwrap();
    assert_eq!(expired, vec![el_exp.id.clone()]);
    let local_evs = local.events_since(0, None).unwrap();
    assert!(local_evs.iter().any(|e| e.kind == ELEVATION_REQUESTED_EVENT
        && e.target == el_exp.id
        && e.payload["inbox_node_id"] == json!(el_exp_inbox)
        && e.payload["handles"] == json!(["human:alice", format!("node:{el_exp_inbox}")])));
    assert!(local_evs.iter().any(|e| e.kind == ELEVATION_EXPIRED_EVENT
        && e.target == el_exp.id
        && e.payload["inbox_node_id"] == json!(el_exp_inbox)));
}

#[test]
fn typed_inbox_node_and_inbox_for_edge_round_trip_under_strict_schema_registry() {
    use impromptu_services::inbox::{
        create_decision_inbox_node, inbox_subject_handle, resolve_decision_inbox_node,
        AttentionReason, DecisionInboxReq, DecisionPromptKind, InboxGraphSchemas, InboxItemKind,
        InboxItemStatus, InboxNode, InboxSubjectEdge, DECISION_REQUESTED_EVENT,
        DECISION_RESOLVED_EVENT, EDGE_KIND_INBOX_FOR, INBOX_NODE_KIND,
    };
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, NodeKind, NodePutReq, NodeSchema, TypedNode,
    };

    let store = in_memory_store();
    store.register_schema_provider(&impromptu_store::CoreSchemaProvider(InboxGraphSchemas)).unwrap();
    // Idempotent re-registration must succeed cleanly.
    store.register_schema_provider(&impromptu_store::CoreSchemaProvider(InboxGraphSchemas)).unwrap();
    store.register_node_schema(NodeSchema::new(NodeKind::new("task").unwrap())).unwrap();
    store.set_enforce_registered_schemas(true).unwrap();
    let worker1 = Caller::agent("worker1").unwrap();

    // Canonical default AttentionReason mapping across all 6 InboxItemKinds.
    for (kind, expected) in [
        (InboxItemKind::InputRequest, AttentionReason::Decision),
        (InboxItemKind::DecisionRequest, AttentionReason::Decision),
        (InboxItemKind::ToolAccessRequest, AttentionReason::Decision),
        (InboxItemKind::ElevationRequest, AttentionReason::Decision),
        (InboxItemKind::ReviewRequest, AttentionReason::Review),
        (InboxItemKind::Digest, AttentionReason::Triage),
    ] {
        assert_eq!(kind.default_attention_reason(), expected);
    }

    // Strict schema enforcement rejects malformed `inbox` body and invalid `inbox_for` endpoints.
    assert!(store
        .node_put(
            &worker1,
            NodePutReq {
                id: Some("bad-inbox-missing".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into()],
                body: json!({ "prompt": "missing typed header fields" }),
                ..Default::default()
            },
        )
        .is_err());
    assert!(store
        .node_put(
            &worker1,
            NodePutReq {
                id: Some("bad-inbox-reason".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into()],
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "attention_reason": "urgent",
                }),
                ..Default::default()
            },
        )
        .is_err());

    store
        .node_put(
            &worker1,
            NodePutReq {
                id: Some("task-subj-1".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                body: json!({ "title": "Choose schema migration path" }),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(store
        .edge_put_kind(
            &worker1,
            "node:task-subj-1",
            &Handle::Node("task-subj-1".into()),
            EDGE_KIND_INBOX_FOR,
        )
        .is_err());

    // Choice decision requires >= 2 distinct non-empty options.
    assert!(create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            decision_kind: DecisionPromptKind::Choice,
            question: "Pick one".into(),
            title: None,
            context: None,
            options: vec!["OnlyOne".into()],
            requested_by: "agent:worker1".into(),
            target_handles: vec!["human:alice".into()],
            subject: Some(Handle::Node("task-subj-1".into())),
            metadata: None,
        },
    )
    .is_err());

    // Valid choice decision creates typed InboxNode + InboxSubjectEdge + decision.requested event.
    let (dec_id, _) = create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            decision_kind: DecisionPromptKind::Choice,
            question: "Which transport?".into(),
            title: Some("Transport choice".into()),
            context: Some("Need ruling before Wave 3".into()),
            options: vec!["unix_socket".into(), "stdio".into()],
            requested_by: "agent:worker1".into(),
            target_handles: vec!["human:alice".into()],
            subject: Some(Handle::Node("task-subj-1".into())),
            metadata: Some(json!({ "wave": 2 })),
        },
    )
    .unwrap();

    // `inbox_for` cannot link an inbox node to another inbox node.
    assert!(store
        .commit(
            &[],
            &[CommitOp::put_typed_edge::<InboxSubjectEdge>(
                "agent:worker1",
                format!("node:{dec_id}"),
                Handle::Node(dec_id.clone()),
            )
            .unwrap()],
        )
        .is_err());

    let raw = store.node_get(&dec_id).unwrap().unwrap();
    assert_eq!(raw.owner, "agent:worker1");
    assert_eq!(raw.tags, vec!["attention:decision", INBOX_NODE_KIND, "status:pending"]);
    let typed = InboxNode::from_node(&raw).unwrap();
    assert_eq!(typed.inbox_kind, InboxItemKind::DecisionRequest);
    assert_eq!(typed.status, InboxItemStatus::Pending);
    assert_eq!(typed.attention_reason, AttentionReason::Decision);
    assert_eq!(
        inbox_subject_handle(&store, &dec_id).unwrap(),
        Some(Handle::Node("task-subj-1".into()))
    );

    let agent = Caller::agent("worker2").unwrap();
    let alice = Caller::human("alice").unwrap();
    // Agents and out-of-set options are rejected; valid human choice resolves atomically.
    assert!(resolve_decision_inbox_node(&store, &agent, &dec_id, Some("stdio"), false).is_err());
    assert!(resolve_decision_inbox_node(&store, &alice, &dec_id, Some("http"), false).is_err());
    assert!(resolve_decision_inbox_node(&store, &alice, &dec_id, Some("  "), false).is_err());

    let resolved =
        resolve_decision_inbox_node(&store, &alice, &dec_id, Some("unix_socket"), false).unwrap();
    assert_eq!(resolved.owner, "agent:worker1");
    assert_eq!(resolved.tags, vec![INBOX_NODE_KIND, "status:responded"]);
    let resolved_typed = InboxNode::from_node(&resolved).unwrap();
    assert_eq!(resolved_typed.status, InboxItemStatus::Responded);
    assert_eq!(resolved_typed.payload.get("answer"), Some(&json!("unix_socket")));
    assert_eq!(resolved_typed.payload.get("resolved_by"), Some(&json!("human:alice")));
    // Terminal inbox item rejects double-resolve.
    assert!(resolve_decision_inbox_node(&store, &alice, &dec_id, Some("stdio"), false).is_err());

    let evs = store.events_since(0, None).unwrap();
    assert!(evs.iter().any(|e| e.kind == DECISION_REQUESTED_EVENT && e.target == dec_id));
    assert!(evs.iter().any(|e| e.kind == DECISION_RESOLVED_EVENT
        && e.target == dec_id
        && e.payload["answer"] == json!("unix_socket")));

    // Edge case 1: legacy pre-typed `store.db` inbox rows lacking `attention_reason`,
    // `blocked_kind`, or `attention:*` tags deserialize cleanly and infer the exact bucket.
    let legacy_store = in_memory_store();
    for (id, raw_kind, expected_kind, expected_reason) in [
        ("leg-in", "input_request", InboxItemKind::InputRequest, AttentionReason::Decision),
        ("leg-dec", "decision_request", InboxItemKind::DecisionRequest, AttentionReason::Decision),
        ("leg-aod", "tool_access_request", InboxItemKind::ToolAccessRequest, AttentionReason::Decision),
        ("leg-el", "elevation_request", InboxItemKind::ElevationRequest, AttentionReason::Decision),
        ("leg-rev", "review_request", InboxItemKind::ReviewRequest, AttentionReason::Review),
        ("leg-dig", "digest", InboxItemKind::Digest, AttentionReason::Triage),
    ] {
        let leg = legacy_store
            .node_put(
                &worker1,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![INBOX_NODE_KIND.into()],
                    body: json!({ "inbox_kind": raw_kind, "status": "pending", "prompt": "hi" }),
                    ..Default::default()
                },
            )
            .unwrap();
        let compat = InboxNode::from_node_compat(&leg).unwrap();
        assert_eq!(compat.inbox_kind, expected_kind);
        assert_eq!(compat.status, InboxItemStatus::Pending);
        assert_eq!(compat.attention_reason, expected_reason);
    }
    // Malformed legacy kind/status still fails closed (never masked by silent defaults).
    let bad_leg = legacy_store
        .node_put(
            &worker1,
            NodePutReq {
                id: Some("leg-bad".into()),
                tags: vec![INBOX_NODE_KIND.into()],
                body: json!({ "inbox_kind": "mystery_kind", "status": "pending" }),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(InboxNode::from_node_compat(&bad_leg).is_err());
}

#[tokio::test]
async fn get_input_enforces_turn_store_scope_and_isolates_inbox_prompts() {
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::{in_memory_store, Caller, StoreRouter, StoreSlot};
    use impromptu_core::tool::ContextToolExt;

    let personal = in_memory_store();
    let team_a = in_memory_store();
    let team_b = in_memory_store();
    let router = StoreRouter::from_stores(vec![
        StoreSlot { alias: "personal".into(), store: personal.clone(), default_caller: Caller::new("agent:lead"), primary: true },
        StoreSlot { alias: "team-a".into(), store: team_a.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
        StoreSlot { alias: "team-b".into(), store: team_b.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
    ])
    .unwrap()
    .with_mode("team-b", StoreAccessMode::Ro);

    let mut reg_ctx = Context::new();
    store_get_input_handler(personal.clone(), "agent:lead", None).register(&mut reg_ctx);
    let tool = reg_ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();

    let mk_ctx = |scope: serde_json::Value| {
        let mut ctx = Context::new();
        let resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> =
            Arc::new(router.clone());
        ctx.extensions.insert(resolver);
        ctx.set_trusted("principal", json!("agent:lead"));
        ctx.set_trusted(
            "stores",
            json!({
                "personal": { "primary": true, "mode": "rw", "principal": "agent:lead" },
                "team-a": { "primary": false, "mode": "rw", "principal": "agent:alice--lead" },
                "team-b": { "primary": false, "mode": "ro", "principal": "agent:alice--lead" },
            }),
        );
        ctx.set_trusted(TRUSTED_TURN_STORE, scope);
        Arc::new(ctx)
    };

    let team_a_ctx = mk_ctx(json!({
        "origin_alias": "team-a",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "provenance": "request",
    }));

    // 1. store: None and Some("team-a") write & observe strictly in team-a as agent:alice--lead.
    for (prompt, store_arg) in [("ask-none", None), ("ask-explicit", Some("team-a"))] {
        let personal_before = personal.head_seq().unwrap();
        let mut args = json!({ "prompt": prompt, "timeout_ms": 2_000 });
        if let Some(s) = store_arg {
            args["store"] = json!(s);
        }
        let t = tool.clone();
        let c = Arc::clone(&team_a_ctx);
        let fut = tokio::spawn(async move { t.invoke(mk_get_input_call(args, Some(c)), None).await });

        let node = wait_for_pending_input_node(&team_a, prompt).await;
        assert_eq!(node.body["principal"], "agent:alice--lead");
        assert_eq!(node.owner, "agent:alice--lead");
        assert_eq!(personal.head_seq().unwrap(), personal_before, "personal must stay untouched");

        // A response emitted in `personal` for the same inbox ID must never resolve team-a's prompt.
        personal
            .emit_event(
                &human_caller(),
                INPUT_RESPONDED_EVENT,
                &format!("node:{}", node.id),
                Some(json!({ "status": "responded", "response": { "value": "wrong-store" } })),
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!fut.is_finished(), "personal response must not satisfy team-a get_input");
        assert_eq!(personal.head_seq().unwrap(), personal_before + 1);

        team_a
            .emit_event(
                &Caller::new("human:bob"),
                INPUT_RESPONDED_EVENT,
                &format!("node:{}", node.id),
                Some(json!({ "status": "responded", "response": { "value": format!("ok-{prompt}") } })),
            )
            .unwrap();
        let out = fut.await.unwrap().expect("team-a get_input resolved");
        let parsed: serde_json::Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
        assert_eq!(parsed["value"], format!("ok-{prompt}"));
    }
    assert!(
        personal.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap().is_empty(),
        "zero inbox nodes may be created in personal"
    );

    let (p_seq, a_seq, b_seq) = (
        personal.head_seq().unwrap(),
        team_a.head_seq().unwrap(),
        team_b.head_seq().unwrap(),
    );

    // 2. Disallowed stores, raw paths/URIs, and spoofed args["turn_store"] fail closed.
    for bad in [
        "personal",
        "team-b",
        "/tmp/evil.db",
        "sqlite:///tmp/x",
        "postgres://u:s3cr3t_pw@h/db",
    ] {
        let err = tool
            .invoke(
                mk_get_input_call(
                    json!({ "prompt": "nope", "store": bad, "timeout_ms": 200 }),
                    Some(Arc::clone(&team_a_ctx)),
                ),
                None,
            )
            .await
            .expect_err(&format!("expected denial for {bad}"));
        assert!(err.contains("permission denied"), "{bad}: {err}");
        assert!(!err.contains("s3cr3t_pw"), "{err}");
    }
    assert!(tool
        .invoke(
            mk_get_input_call(
                json!({ "prompt": "spoof", "turn_store": { "origin_alias": "personal" } }),
                Some(Arc::clone(&team_a_ctx)),
            ),
            None,
        )
        .await
        .is_err());

    // 3. Personal wake bare cross-store write to team-a and ro team-b write fail closed.
    let personal_ctx = mk_ctx(json!({
        "origin_alias": "personal",
        "allowed_read": ["personal", "team-a", "team-b"],
        "allowed_write": ["personal"],
    }));
    let cross_err = tool
        .invoke(
            mk_get_input_call(
                json!({ "prompt": "cross", "store": "team-a", "timeout_ms": 200 }),
                Some(personal_ctx),
            ),
            None,
        )
        .await
        .unwrap_err();
    assert!(cross_err.contains("permission denied") && cross_err.contains("allowed_write"), "{cross_err}");

    let ro_ctx = mk_ctx(json!({
        "origin_alias": "team-b",
        "allowed_read": ["team-b"],
        "allowed_write": ["team-b"],
    }));
    let ro_err = tool
        .invoke(
            mk_get_input_call(json!({ "prompt": "ro", "timeout_ms": 200 }), Some(ro_ctx)),
            None,
        )
        .await
        .unwrap_err();
    assert!(ro_err.contains("permission denied") && ro_err.contains("read-only"), "{ro_err}");

    // 4. Malformed turn_store and unknown origin_alias fail closed with zero writes.
    for bad_scope in [
        json!("postgres://u:s3cr3t_pw@h/db"),
        json!({ "origin_alias": "ghost", "allowed_read": ["ghost"], "allowed_write": ["ghost"] }),
    ] {
        let err = tool
            .invoke(
                mk_get_input_call(json!({ "prompt": "bad", "timeout_ms": 200 }), Some(mk_ctx(bad_scope))),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{err}");
    }
    assert_eq!((personal.head_seq().unwrap(), team_a.head_seq().unwrap(), team_b.head_seq().unwrap()), (p_seq, a_seq, b_seq));
}

