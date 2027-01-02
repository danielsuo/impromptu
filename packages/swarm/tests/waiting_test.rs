//! Behavioral tests for the unified `waiting:<target>` node-tag contract,
//! `set_waiting_on` tool, `WakeRouter` wake delivery, convenience wiring
//! (`store_reply`, `task_*`, `goal_upsert`), review/terminal auto-clear, and
//! SQLite restart durability.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use support::register_swarm_schemas_on_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::{Context, Event, Input};
use impromptu_store::tags::{query_tags, QueryTagsReq};
use impromptu_store::{
    in_memory_store, normalize_tag, open_store_path, Caller, NodePutReq, NodeQuery, Store,
    StoreEvent, StoreRouter, MAX_TAG_LEN,
};
use impromptu_tasks::{review_task_in_store as task_review, DefectClass, ReviewVerdict, TaskReviewReq};
use impromptu_tasks::{
    create_task_in_store, update_task_in_store, TaskCreateReq, TaskStatus, TaskUpdateReq,
    TasksConfig,
};
use impromptu_swarm::{
    actor_upsert, register_swarm_domain_tools, reply_in_store,
    set_waiting_on, ActorUpsertReq, AttentionCap, ReplyReq,
    SetWaitingOnReq, Swarm, WaitTarget, WaitTargetKind, WakeRouter, EVENT_WAIT_OPENED,
    EVENT_WAIT_RESOLVED, EVENT_WAKE_DELIVER, WAITING_TAG_PREFIX, WAIT_REASON_CLOSED,
    WAIT_REASON_REPLIED, WAIT_REASON_REVIEWED,
};
use serde_json::{json, Value};

fn agent(id: &str) -> Caller {
    Caller::new(id)
}

fn human(id: &str) -> Caller {
    Caller::human(id).expect("valid human caller")
}

fn setup_store(st: Store) -> Store {
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap {
        enabled: true,
        window_ms: 0,
        deliver_leading_edge: true,
    })
    .unwrap();
    st
}

fn register_agent(st: &Store, id: &str, roles: &[&str]) {
    let mut handles = vec![format!("agent:{id}")];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    let caller = if st.backend().is_remote_rpc() {
        if let Some(p) = st.path() {
            impromptu_store::seed_store_owner_path(p, "human:owner").unwrap();
        }
        Caller::new("human:owner")
    } else {
        Caller::store()
    };
    actor_upsert(
        st,
        &caller,
        ActorUpsertReq { id: Some(id.into()), handles, ..Default::default() },
    )
    .unwrap();
}

fn register_human(st: &Store, id: &str) {
    actor_upsert(
        st,
        &human(id),
        ActorUpsertReq {
            id: Some(format!("human:{id}")),
            handles: vec![format!("human:{id}")],
            ..Default::default()
        },
    )
    .unwrap();
}

fn wakes(evs: &[StoreEvent]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = evs
        .iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER)
        .map(|e| (e.target.clone(), e.payload["reason"].as_str().unwrap_or("").to_string()))
        .collect();
    out.sort();
    out
}

fn events_of<'a>(evs: &'a [StoreEvent], kind: &str) -> Vec<&'a StoreEvent> {
    evs.iter().filter(|e| e.kind == kind).collect()
}

#[test]
fn wait_target_validation_and_lossless_round_trip() {
    let valid = [
        ("human:owner", WaitTargetKind::Human, true),
        ("human:alice_1.dev", WaitTargetKind::Human, true),
        ("agent:worker-1", WaitTargetKind::Agent, true),
        ("agent:default", WaitTargetKind::Agent, true),
        ("role:reviewer", WaitTargetKind::Role, true),
        ("role:eng/security-reviewer", WaitTargetKind::Role, true),
        ("external:ci", WaitTargetKind::External, false),
        ("external:github/pr-42", WaitTargetKind::External, false),
    ];
    for (raw, kind, wakes_on_open) in valid {
        let parsed = WaitTarget::parse(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(parsed.kind(), kind);
        assert_eq!(parsed.wakes_on_open(), wakes_on_open);
        let tag = parsed.to_tag();
        assert_eq!(tag, format!("{WAITING_TAG_PREFIX}{raw}"));
        assert_eq!(normalize_tag(&tag).unwrap(), tag);
        assert_eq!(WaitTarget::from_tag(&tag).unwrap(), parsed);
    }

    let too_long = format!("external:{}", "a".repeat(MAX_TAG_LEN));
    let invalid = [
        "",
        "   ",
        "owner",
        "human:",
        "agent:",
        "role:",
        "external:",
        "waiting:human:owner",
        "wl:blocked",
        "status:done",
        "store:root",
        "human:store",
        "human:me",
        "human:all",
        "human:agent",
        "human:agent:worker1",
        "agent:human",
        "agent:owner",
        "agent:store",
        "agent:human:owner",
        "agent:a/b",
        "human:a/b",
        "human:Alice",
        "human:alice-",
        "human:-alice",
        "human:alice bob",
        "human:a..b",
        "role:a//b",
        "role:/lead",
        "role:lead/",
        "role:../admin",
        "role:role",
        "role:all",
        "external:ci:1",
        "external:ci*",
        too_long.as_str(),
    ];
    for raw in invalid {
        assert!(WaitTarget::parse(raw).is_err(), "expected '{raw}' to be rejected");
    }
}

#[test]
fn set_waiting_on_multi_target_cas_idempotency_and_wakes() {
    let st = setup_store(in_memory_store());
    register_human(&st, "alice");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "rev1", &["eng/reviewer"]);

    let doc = st
        .node_put(
            &agent("lead"),
            NodePutReq {
                id: Some("doc-1".into()),
                tags: vec!["knowledge".into(), "spec".into(), "wl:keep".into()],
                body: json!({ "title": "RFC" }),
                expected_version: None,
            },
        )
        .unwrap();

    // Add human, nested role, and external targets simultaneously.
    let before = st.head_seq().unwrap();
    let r1 = set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "doc-1".into(),
            add: vec!["human:alice".into(), "role:eng/reviewer".into(), "external:ci".into()],
            reason: Some("need sign-off".into()),
            expected_version: Some(doc.version),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r1.changed);
    assert_eq!(r1.waiting_on, vec!["external:ci", "human:alice", "role:eng/reviewer"]);
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(events_of(&evs, EVENT_WAIT_OPENED).len(), 3);
    // `external:ci` emits no wake; `human:alice` and `role:eng/reviewer` wake.
    assert_eq!(
        wakes(&evs),
        vec![
            ("agent:rev1".into(), "wait_opened".into()),
            ("human:alice".into(), "wait_opened".into()),
        ]
    );

    // Queryable via `tags_query(prefix="waiting:")` and `node_query`.
    let tq =
        query_tags(&st, QueryTagsReq { prefix: Some("waiting:".into()), ..Default::default() })
            .unwrap();
    assert_eq!(tq.tags.len(), 3);
    let nq = st
        .node_query(NodeQuery { tags: vec!["waiting:human:alice".into()], ..Default::default() })
        .unwrap();
    assert_eq!(nq.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["doc-1"]);

    // Idempotent re-add: no commit, no duplicate `wait.opened`, no wake.
    let before = st.head_seq().unwrap();
    let r2 = set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "doc-1".into(),
            add: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!r2.changed);
    assert_eq!(r2.version, r1.version);
    assert!(st.events_since(before, None).unwrap().is_empty());

    // Stale CAS version fails cleanly.
    let cas_err = set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "doc-1".into(),
            remove: vec!["external:ci".into()],
            expected_version: Some(doc.version),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(cas_err.contains("PreconditionFailed"), "{cas_err}");

    // Human clears their own wait -> wakes requester `agent:lead`, leaves other waits intact.
    let before = st.head_seq().unwrap();
    let r3 = set_waiting_on(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "doc-1".into(),
            remove: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r3.removed, vec!["human:alice"]);
    assert_eq!(r3.waiting_on, vec!["external:ci", "role:eng/reviewer"]);
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(events_of(&evs, EVENT_WAIT_RESOLVED).len(), 1);
    assert_eq!(wakes(&evs), vec![("agent:lead".into(), "wait_resolved".into())]);

    // Requester clears remaining waits -> no self-wake loop; non-waiting tags untouched.
    let before = st.head_seq().unwrap();
    let r4 = set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq { node_id: "doc-1".into(), clear: true, ..Default::default() },
    )
    .unwrap();
    assert_eq!(r4.removed, vec!["external:ci", "role:eng/reviewer"]);
    assert!(r4.waiting_on.is_empty());
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(events_of(&evs, EVENT_WAIT_RESOLVED).len(), 2);
    assert!(wakes(&evs).is_empty(), "requester must not self-wake: {evs:?}");

    let final_doc = st.node_get("doc-1").unwrap().unwrap();
    assert_eq!(final_doc.tags, vec!["knowledge", "spec", "wl:keep"]);

    // `set` replaces cleanly and rejects conflicting flag combos.
    assert!(set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "doc-1".into(),
            set: Some(vec!["external:ci".into()]),
            clear: true,
            ..Default::default()
        },
    )
    .is_err());
    let before = st.head_seq().unwrap();
    let r5 = set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "doc-1".into(),
            set: Some(vec!["external:ci".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r5.waiting_on, vec!["external:ci"]);
    assert!(wakes(&st.events_since(before, None).unwrap()).is_empty());
}

#[tokio::test]
async fn authorization_and_domain_tool_registration() {
    let st = setup_store(in_memory_store());
    register_human(&st, "owner");
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "worker2", &["worker"]);

    // Human-authored message: agent can attach a wait, cannot clear a human-placed wait on
    // someone else, while the targeted agent CAN clear a human-placed wait on itself.
    st.node_put(
        &human("owner"),
        NodePutReq {
            id: Some("msg-h".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "please check" }),
            expected_version: None,
        },
    )
    .unwrap();
    set_waiting_on(
        &st,
        &human("owner"),
        SetWaitingOnReq {
            node_id: "msg-h".into(),
            add: vec!["agent:worker1".into(), "human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(set_waiting_on(
        &st,
        &agent("worker2"),
        SetWaitingOnReq {
            node_id: "msg-h".into(),
            remove: vec!["agent:worker1".into()],
            ..Default::default()
        },
    )
    .is_err());
    assert!(set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "msg-h".into(),
            remove: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .is_err());
    let cleared = set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "msg-h".into(),
            remove: vec!["agent:worker1".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cleared.waiting_on, vec!["human:owner"]);

    // Internal store-owned, inbox, and other actor nodes are rejected for agents.
    st.node_put(
        &Caller::store(),
        NodePutReq {
            id: Some("sys-1".into()),
            tags: vec!["internal".into()],
            body: json!({}),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("inbox-1".into()),
            tags: vec!["inbox".into(), "waiting:human:owner".into()],
            body: json!({ "status": "pending" }),
            expected_version: None,
        },
    )
    .unwrap();
    for forbidden in ["sys-1", "inbox-1", "agent:worker2"] {
        assert!(
            set_waiting_on(
                &st,
                &agent("worker1"),
                SetWaitingOnReq {
                    node_id: forbidden.into(),
                    add: vec!["external:ci".into()],
                    ..Default::default()
                },
            )
            .is_err(),
            "expected {forbidden} to be rejected"
        );
    }

    // Store-owned collaborative goal IS allowed, and `set_waiting_on` tool works via Context.
    st.node_put(
        &Caller::store(),
        NodePutReq {
            id: Some("goal-auto".into()),
            tags: vec!["goal".into(), "status:active".into()],
            body: json!({ "title": "Auto", "status": "active" }),
            expected_version: None,
        },
    )
    .unwrap();
    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &StoreRouter::new(st.clone(), agent("worker1")));
    let tool = ctx.funcs.iter().find(|f| f.name == "set_waiting_on").expect("registered");
    let out = tool
        .invoke(
            Input::new(
                "set_waiting_on",
                Event::new("tool.call", json!({ "node_id": "goal-auto", "add": ["human:owner"] })),
                1,
            ),
            None,
        )
        .await
        .unwrap();
    let val: Value = serde_json::from_str(out.as_text().expect("tool text")).unwrap();
    assert_eq!(val["waiting_on"], json!(["human:owner"]));
    // Rejects non-waiting / reserved tag spoofing via tool boundary.
    assert!(tool
        .invoke(
            Input::new(
                "set_waiting_on",
                Event::new("tool.call", json!({ "node_id": "goal-auto", "add": ["wl:forged"] })),
                1,
            ),
            None,
        )
        .await
        .is_err());
    // Rejects `store` principal via tool boundary.
    let mut store_ctx = Context::new();
    register_swarm_domain_tools(&mut store_ctx, &StoreRouter::new(st, Caller::store()));
    let store_tool = store_ctx.funcs.iter().find(|f| f.name == "set_waiting_on").unwrap();
    assert!(store_tool
        .invoke(
            Input::new(
                "set_waiting_on",
                Event::new("tool.call", json!({ "node_id": "goal-auto", "clear": true })),
                1,
            ),
            None,
        )
        .await
        .is_err());
}

#[test]
fn store_reply_waiting_on_and_human_reply_wakes_requester() {
    let st = setup_store(in_memory_store());
    register_human(&st, "alice");
    register_agent(&st, "worker1", &["worker"]);

    let before = st.head_seq().unwrap();
    let asked = reply_in_store(
        &st,
        &agent("worker1"),
        ReplyReq {
            body: "Should we enable strict mode?".into(),
            waiting_on: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(asked.message.has_tag("waiting:human:alice"));
    assert_eq!(asked.event.kind, "message");
    assert!(wakes(&st.events_since(before, None).unwrap())
        .contains(&("human:alice".into(), "wait_opened".into())));

    // Human replies to the message -> clears `waiting:human:alice` and wakes `agent:worker1`.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &human("alice"),
        ReplyReq {
            body: "Yes, enable it.".into(),
            thread_id: Some(asked.message.id.clone()),
            node_id: Some(asked.message.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let refreshed = st.node_get(&asked.message.id).unwrap().unwrap();
    assert!(!refreshed.has_tag("waiting:human:alice"));
    let evs = st.events_since(before, None).unwrap();
    let resolved = events_of(&evs, EVENT_WAIT_RESOLVED);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["reason"], json!(WAIT_REASON_REPLIED));
    assert_eq!(resolved[0].payload["requester"], json!("agent:worker1"));
    assert!(wakes(&evs).contains(&("agent:worker1".into(), "wait_resolved".into())));
}

#[test]
fn task_goal_review_lifecycle_and_terminal_auto_clear() {
    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "rev1", &["reviewer"]);
    register_agent(&st, "rev2", &["reviewer"]);

    let tcfg = TasksConfig::default();
    // Task created via canonical `packages/tasks` (never emits `waiting:*`); raw `waiting:*` in
    // `tags` is stripped as managed, and `set_waiting_on` owns `waiting:*` tags explicitly.
    let created = create_task_in_store(
        &st,
        &agent("lead"),
        TaskCreateReq {
            title: "Ship waiting tags".into(),
            owner: Some("worker1".into()),
            reviewers: vec!["rev1".into(), "rev2".into()],
            tags: vec!["backend".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!created.node.has_tag("waiting:bogus"));
    let created_res = set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: created.task.id.clone(),
            add: vec!["external:spec".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let created_node = st.node_get(&created_res.node_id).unwrap().unwrap();
    assert!(created_node.has_tag("waiting:external:spec"));

    // Updating topic tags preserves existing `waiting:*`; moving to `in_review` + opening reviewer waits.
    let in_rev = update_task_in_store(&st, &agent("worker1"), &tcfg, TaskUpdateReq { task_id: created.task.id.clone(),
            add_tags: vec!["v2".into()],
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(in_rev.node.has_tag("waiting:external:spec"));
    let in_rev_res = set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: created.task.id.clone(),
            add: vec!["agent:rev1".into(), "agent:rev2".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let in_rev_node = st.node_get(&in_rev_res.node_id).unwrap().unwrap();
    assert!(in_rev_node.has_tag("waiting:external:spec"));
    assert!(in_rev_node.has_tag("waiting:agent:rev1"));
    assert!(in_rev_node.has_tag("waiting:agent:rev2"));

    // `rev1` requests changes -> clears `rev1`, keeps `rev2`, sets `waiting:agent:worker1`.
    let before = st.head_seq().unwrap();
    let ch = task_review(
        &st,
        &agent("rev1"),
        TaskReviewReq {
            task_id: created.task.id.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("Handle empty input".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert!(!ch.node.has_tag("waiting:agent:rev1"));
    assert!(ch.node.has_tag("waiting:agent:rev2"));
    assert!(ch.node.has_tag("waiting:agent:worker1"));
    let evs = st.events_since(before, None).unwrap();
    assert!(events_of(&evs, EVENT_WAIT_RESOLVED).iter().any(|e| {
        e.payload["wait_target"] == json!("agent:rev1")
            && e.payload["reason"] == json!(WAIT_REASON_REVIEWED)
    }));

    // Re-entering `in_review` + resetting reviewer waits clears `waiting:agent:worker1` and restores `rev1`.
    update_task_in_store(
        &st,
        &agent("worker1"),
        &tcfg,
        TaskUpdateReq {
            task_id: created.task.id.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let re_rev = set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: created.task.id.clone(),
            add: vec!["agent:rev1".into(), "agent:rev2".into()],
            remove: vec!["agent:worker1".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!st.node_get(&re_rev.node_id).unwrap().unwrap().has_tag("waiting:agent:worker1"));
    assert!(st.node_get(&re_rev.node_id).unwrap().unwrap().has_tag("waiting:agent:rev1"));
    assert!(st.node_get(&re_rev.node_id).unwrap().unwrap().has_tag("waiting:agent:rev2"));
    assert!(st.node_get(&re_rev.node_id).unwrap().unwrap().has_tag("waiting:external:spec"));

    // Both reviewers approve -> clears reviewer waits.
    for r in ["rev1", "rev2"] {
        task_review(
            &st,
            &agent(r),
            TaskReviewReq {
                task_id: created.task.id.clone(),
                verdict: ReviewVerdict::Approve,
                comment: Some("LGTM".into()),
                defect_class: None,
                store: None,
            },
        )
        .unwrap();
    }
    let approved = st.node_get(&created.task.id).unwrap().unwrap();
    assert!(!approved.has_tag("waiting:agent:rev1"));
    assert!(!approved.has_tag("waiting:agent:rev2"));
    assert!(approved.has_tag("waiting:external:spec"));

    // Closing `done` strips only the still-open `waiting:external:spec` with `reason = "closed"`.
    let before = st.head_seq().unwrap();
    let _done = update_task_in_store(&st, &agent("lead"), &tcfg, TaskUpdateReq { task_id: created.task.id.clone(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    let done_node = st.node_get(&created.task.id).unwrap().unwrap();
    assert!(!done_node.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)));
    let resolved = events_of(&st.events_since(before, None).unwrap(), EVENT_WAIT_RESOLVED)
        .into_iter()
        .map(|e| (e.payload["wait_target"].clone(), e.payload["reason"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(resolved, vec![(json!("external:spec"), json!(WAIT_REASON_CLOSED))]);

    // Task with no explicit reviewers holding `waiting:role:reviewer` clears it on review.
    let unassigned_rev = create_task_in_store(
        &st,
        &agent("worker1"),
        TaskCreateReq {
            title: "Needs any reviewer".into(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let unassigned_node = set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: unassigned_rev.task.id.clone(),
            add: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let _ = &st;
    assert!(st.node_get(&unassigned_node.node_id).unwrap().unwrap().has_tag("waiting:role:reviewer"));
    let rev_out = task_review(
        &st,
        &agent("rev1"),
        TaskReviewReq {
            task_id: unassigned_rev.task.id,
            verdict: ReviewVerdict::Approve,
            comment: None,
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert!(!rev_out.node.has_tag("waiting:role:reviewer"));

    // `changes` with `defect_class` also applies review wait transitions and paired events.
    let defect_task = create_task_in_store(
        &st,
        &agent("worker1"),
        TaskCreateReq {
            title: "Defect-tagged review".into(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let defect_node = set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: defect_task.task.id.clone(),
            add: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let _ = &st;
    assert!(st.node_get(&defect_node.node_id).unwrap().unwrap().has_tag("waiting:role:reviewer"));
    let before = st.head_seq().unwrap();
    let defect_ch = task_review(
        &st,
        &agent("rev1"),
        TaskReviewReq {
            task_id: defect_task.task.id,
            verdict: ReviewVerdict::Changes,
            comment: Some("Check boundary".into()),
            defect_class: Some(DefectClass::Boundary),
            store: None,
        },
    )
    .unwrap();
    assert!(!defect_ch.node.has_tag("waiting:role:reviewer"));
    assert!(defect_ch.node.has_tag("waiting:agent:worker1"));
    let defect_evs = st.events_since(before, None).unwrap();
    assert!(events_of(&defect_evs, EVENT_WAIT_RESOLVED).iter().any(|e| {
        e.payload["wait_target"] == json!("role:reviewer")
            && e.payload["reason"] == json!(WAIT_REASON_REVIEWED)
    }));
    assert!(events_of(&defect_evs, EVENT_WAIT_OPENED)
        .iter()
        .any(|e| e.payload["wait_target"] == json!("agent:worker1")));

    // Legacy `goal` node `waiting_on` stays readable and is auto-cleared on `status:archived`.
    let gid = st
        .node_put(
            &agent("lead"),
            NodePutReq {
                id: Some("goal-legacy-wait".into()),
                tags: vec!["goal".into(), "status:active".into(), "waiting:human:owner".into()],
                body: json!({"title": "Unified waits"}),
                expected_version: None,
            },
        )
        .unwrap()
        .id;
    assert!(st.node_get(&gid).unwrap().unwrap().has_tag("waiting:human:owner"));
    let before = st.head_seq().unwrap();
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some(gid.clone()),
            tags: vec!["goal".into(), "status:archived".into(), "waiting:human:owner".into()],
            body: json!({"title": "Unified waits"}),
            expected_version: None,
        },
    )
    .unwrap();
    assert!(!st.node_get(&gid).unwrap().unwrap().has_tag("waiting:human:owner"));
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(events_of(&evs, EVENT_WAIT_RESOLVED).len(), 1);
    assert_eq!(
        events_of(&evs, EVENT_WAIT_RESOLVED)[0].payload["reason"],
        json!(WAIT_REASON_CLOSED)
    );

    // Direct `node_put` moving feedback (`closed`), request (`cancelled`), and inbox (`responded`)
    // to terminal status auto-clears leftover `waiting:*` tags via `WakeRouter` and wakes requester.
    let imm = setup_store(in_memory_store());
    register_human(&imm, "owner");
    register_agent(&imm, "worker1", &["worker"]);
    for (id, kind, status, want_reason) in [
        ("fb-1", "feedback", "closed", WAIT_REASON_CLOSED),
        ("req-1", "request", "cancelled", WAIT_REASON_CLOSED),
        ("inb-1", "inbox", "responded", "responded"),
        ("inb-cancel", "inbox", "cancelled", WAIT_REASON_CLOSED),
    ] {
        imm.node_put(
            &agent("worker1"),
            NodePutReq {
                id: Some(id.into()),
                tags: vec![kind.into(), "waiting:human:owner".into()],
                body: json!({ "status": "pending", "principal": "agent:worker1" }),
                expected_version: None,
            },
        )
        .unwrap();
        let before = imm.head_seq().unwrap();
        imm.node_put(
            &human("owner"),
            NodePutReq {
                id: Some(id.into()),
                tags: vec![kind.into(), format!("status:{status}"), "waiting:human:owner".into()],
                body: json!({
                    "status": status,
                    "principal": "agent:worker1",
                    "responded_by": "human:owner",
                }),
                expected_version: None,
            },
        )
        .unwrap();
        let after = imm.node_get(id).unwrap().unwrap();
        assert!(!after.has_tag("waiting:human:owner"), "{id} still had wait tag");
        let evs = imm.events_since(before, None).unwrap();
        assert!(
            events_of(&evs, EVENT_WAIT_RESOLVED)
                .iter()
                .any(|e| e.target == id && e.payload["reason"] == json!(want_reason)),
            "{id} missing wait.resolved({want_reason}): {evs:?}"
        );
        assert!(
            wakes(&evs).contains(&("agent:worker1".into(), "wait_resolved".into())),
            "{id} missing wait_resolved wake for requester: {evs:?}"
        );
    }
}

#[test]
fn waiting_tags_and_requester_survive_sqlite_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    {
        let st = open_store_path(&db).unwrap();
        configure_swarm_store(&st);
        register_human(&st, "owner");
        register_agent(&st, "worker1", &["worker"]);
        st.node_put(
            &human("owner"),
            NodePutReq {
                id: Some("msg-persist".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "Ship?" }),
                expected_version: None,
            },
        )
        .unwrap();
        set_waiting_on(
            &st,
            &agent("worker1"),
            SetWaitingOnReq {
                node_id: "msg-persist".into(),
                add: vec!["human:owner".into(), "external:ci".into()],
                ..Default::default()
            },
        )
        .unwrap();
    }

    // Reopen fresh SQLite-backed Store; tags and `node_tag_index` requester survive restart.
    let st = open_store_path(&db).unwrap();
    configure_swarm_store(&st);
    let matches = st
        .node_query(NodeQuery { tags: vec!["waiting:human:owner".into()], ..Default::default() })
        .unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].id, "msg-persist");
    assert!(matches[0].has_tag("waiting:external:ci"));
    let sources = impromptu_swarm::load_waiting_tag_sources(&st, "msg-persist");
    assert_eq!(sources.get("waiting:human:owner").map(String::as_str), Some("agent:worker1"));

    let before = st.head_seq().unwrap();
    let res = set_waiting_on(
        &st,
        &human("owner"),
        SetWaitingOnReq {
            node_id: "msg-persist".into(),
            remove: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res.waiting_on, vec!["external:ci"]);
    let evs = st.events_since(before, None).unwrap();
    let resolved = events_of(&evs, EVENT_WAIT_RESOLVED);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["wait_target"], json!("human:owner"));
    assert_eq!(resolved[0].payload["requester"], json!("agent:worker1"));
    assert_eq!(resolved[0].payload["resolved_by"], json!("human:owner"));
}
fn setup_full_swarm_store(disabled: Vec<String>) -> Store {
    let st = in_memory_store();
    configure_swarm_store(&st);
    let swarm = Swarm {
        disabled,
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Swarm::default()
    };
    st.install_hook_plugin(&swarm).unwrap();
    st
}

fn locate_swarm_bin() -> std::path::PathBuf {
    use std::path::PathBuf;
    for p in [option_env!("CARGO_BIN_EXE_impromptu-swarm"), option_env!("IMP_SWARM_BIN_REL")]
        .into_iter()
        .flatten()
    {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return std::fs::canonicalize(&pb).unwrap_or(pb);
        }
    }
    let self_exe = std::env::current_exe().unwrap();
    let dir = self_exe.parent().unwrap();
    for base in [Some(dir), dir.parent()].into_iter().flatten() {
        for name in ["impromptu-swarm", "impromptu_swarm_bin", "impromptu_swarm"] {
            let candidate = base.join(name);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    panic!("could not locate impromptu-swarm binary next to {}", self_exe.display());
}

fn read_swarm_plugin_toml() -> String {
    use std::path::PathBuf;
    if let Some(rel) = option_env!("IMP_SWARM_MANIFEST_REL") {
        let p = PathBuf::from(rel);
        if p.exists() {
            return std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
        }
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    std::fs::read_to_string(&p).expect("read packages/swarm/plugin.toml")
}

#[test]
fn commit_time_validator_rejects_malformed_waiting_tags_across_callers_and_ops() {
    use impromptu_store::{CommitOp, Precondition};
    use impromptu_swarm::{
        merge_tags, node_merge, validate_waiting_before_commit, MergeTagsReq, NodeMergeReq,
        EVENT_TAGS_MERGED, MAX_WAIT_TARGETS_PER_NODE,
    };

    let st = setup_full_swarm_store(Vec::new());
    st.seed_owner("human:owner").unwrap();
    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("base-1".into()),
            tags: vec![
                "task".into(),
                "waiting-room".into(),
                "not-waiting:foo".into(),
                "waiting:human:owner".into(),
                "waiting:agent:worker1".into(),
                "waiting:role:eng/reviewer".into(),
                "waiting:external:ci".into(),
            ],
            body: json!({ "title": "Valid multi-target", "status": "todo" }),
            expected_version: None,
        },
    )
    .unwrap();
    let base = st.node_get("base-1").unwrap().unwrap();
    assert!(base.has_tag("waiting-room"));
    assert!(base.has_tag("not-waiting:foo"));
    assert_eq!(impromptu_swarm::collect_wait_targets(&base.tags).len(), 4);

    let bad_tags = [
        "waiting:",
        "waiting:foo:bar",
        "waiting:human:",
        "waiting:human:Alice",
        "waiting:human:a/b",
        "waiting:human:a..b",
        "waiting:human:store",
        "waiting:agent:owner",
        "waiting:role:a//b",
        "waiting:external:ci:1",
        "waiting: human:owner",
        "waiting:human:alice bob",
        "waiting:human:alice-",
        "WAITING:human:owner",
        "-waiting:foo:bar",
        "-waiting:human:owner",
        " -waiting:human:alice",
    ];
    let callers = [agent("worker1"), human("owner"), Caller::store()];
    for caller in &callers {
        for bad in bad_tags {
            let put_op = CommitOp::PutNode {
                id: Some("bad-node".into()),
                tags: vec!["note".into(), bad.into()],
                owner: caller.principal.clone(),
                body: json!({}),
            };
            let add_op = CommitOp::AddTags {
                id: "base-1".into(),
                tags: vec![bad.into()],
                actor: caller.principal.clone(),
            };
            let rem_op = CommitOp::RemoveTags {
                id: "base-1".into(),
                tags: vec![bad.into()],
                actor: caller.principal.clone(),
            };
            let merge_ev = CommitOp::EmitEvent {
                kind: EVENT_TAGS_MERGED.into(),
                actor: caller.principal.clone(),
                target: "topic".into(),
                payload: json!({ "source_tag": "topic", "target_tag": bad, "moved_tags": 0 }),
            };
            for (label, op) in [
                ("PutNode", put_op),
                ("AddTags", add_op),
                ("RemoveTags", rem_op),
                ("tags.merged", merge_ev),
            ] {
                assert!(
                    validate_waiting_before_commit(std::slice::from_ref(&op)).is_err(),
                    "sync validator allowed {label} '{bad}'"
                );
                assert!(
                    st.commit_as(caller, &[], &[op]).is_err(),
                    "hook allowed caller={} {label} '{bad}'",
                    caller.principal
                );
            }
        }
    }

    // `merge_tags` rejects malformed source/target even when zero carrier nodes match.
    for (src, dst) in [
        ("topic", "waiting:foo:bar"),
        ("waiting:foo:bar", "topic"),
        ("topic", "-waiting:human:owner"),
        ("topic", "waiting:human:Alice"),
    ] {
        assert!(
            merge_tags(
                &st,
                &human("owner"),
                MergeTagsReq {
                    source_tag: Some(src.into()),
                    target_tag: Some(dst.into()),
                    ..Default::default()
                },
            )
            .is_err(),
            "merge_tags allowed '{src}' -> '{dst}'"
        );
    }

    // `MAX_WAIT_TARGETS_PER_NODE` enforced across existing state + `AddTags`;
    // atomic `AddTags` + `RemoveTags` swap at the cap succeeds.
    let mut cap_tags = vec!["note".to_string()];
    for i in 0..MAX_WAIT_TARGETS_PER_NODE {
        cap_tags.push(format!("waiting:external:job-{i}"));
    }
    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("cap-1".into()),
            tags: cap_tags,
            body: json!({}),
            expected_version: None,
        },
    )
    .unwrap();
    assert!(st
        .commit_as(
            &agent("worker1"),
            &[],
            &[CommitOp::AddTags {
                id: "cap-1".into(),
                tags: vec!["waiting:external:overflow".into()],
                actor: "agent:worker1".into(),
            }],
        )
        .is_err());
    st.commit_as(
        &agent("worker1"),
        &[],
        &[
            CommitOp::AddTags {
                id: "cap-1".into(),
                tags: vec!["waiting:external:swap".into()],
                actor: "agent:worker1".into(),
            },
            CommitOp::RemoveTags {
                id: "cap-1".into(),
                tags: vec!["waiting:external:job-0".into()],
                actor: "agent:worker1".into(),
            },
        ],
    )
    .unwrap();

    // Seed a legacy malformed tag directly on the backend: `node_merge` rejects it,
    // non-`store` callers cannot `RemoveTags` it, and `PatchNode` terminal close lets
    // `store` auto-clear it cleanly without wedging.
    st.backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("legacy-src".into()),
                    tags: vec!["task".into(), "waiting:foo:bar".into()],
                    owner: "agent:worker1".into(),
                    body: json!({ "status": "todo" }),
                },
                CommitOp::PutNode {
                    id: Some("legacy-dst".into()),
                    tags: vec!["task".into()],
                    owner: "agent:worker1".into(),
                    body: json!({ "status": "todo" }),
                },
            ],
        )
        .unwrap();
    assert!(node_merge(
        &st,
        &human("owner"),
        NodeMergeReq {
            source_node_id: "legacy-src".into(),
            target_node_id: "legacy-dst".into(),
            ..Default::default()
        },
    )
    .is_err());
    assert!(st
        .commit_as(
            &human("owner"),
            &[],
            &[CommitOp::RemoveTags {
                id: "legacy-src".into(),
                tags: vec!["waiting:foo:bar".into()],
                actor: "human:owner".into(),
            }],
        )
        .is_err());
    st.commit_as(
        &human("owner"),
        &[Precondition::NodeVersion { id: "legacy-src".into(), expected: 1 }],
        &[CommitOp::PatchNode {
            id: "legacy-src".into(),
            patch: json!({ "status": "done", "required_approvals": 0, "resolution": "already_shipped" }),
            actor: "human:owner".into(),
        }],
    )
    .unwrap();
    assert!(!st.node_get("legacy-src").unwrap().unwrap().has_tag("waiting:foo:bar"));

    // `PatchNode` terminal close also clears valid multi-target waits on `base-1`.
    let before = st.head_seq().unwrap();
    st.commit_as(
        &human("owner"),
        &[],
        &[CommitOp::PatchNode {
            id: "base-1".into(),
            patch: json!({ "status": "done", "required_approvals": 0, "resolution": "already_shipped" }),
            actor: "human:owner".into(),
        }],
    )
    .unwrap();
    let after = st.node_get("base-1").unwrap().unwrap();
    assert!(impromptu_swarm::collect_wait_targets(&after.tags).is_empty());
    assert!(after.has_tag("waiting-room"));
    assert_eq!(events_of(&st.events_since(before, None).unwrap(), EVENT_WAIT_RESOLVED).len(), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn services_events_drive_waiting_tags_solely_through_swarm() {
    use impromptu_services::inbox::{
        acknowledge_digest_inbox_node, create_inbox_node_and_emit, resolve_review_inbox_node,
        InboxCreateSpec, INBOX_KIND_DIGEST, INBOX_KIND_REVIEW_REQUEST,
        INBOX_KIND_TOOL_ACCESS_REQUEST,
    };
    use impromptu_services::tool_access::{resolve_tool_access_inbox_node, AoDDecision};
    use impromptu_services::{
        approve_elevation, drop_elevation, elevation_inbox_node_id, request_elevation,
        store_get_input_handler, sweep_expired_elevations, ElevationRequest, PowerGroup,
        PrincipalRole, StoreRoster, TrustedContext, ELEVATION_CONSUMED_EVENT,
        INPUT_REQUESTED_EVENT, INPUT_REQUEST_KIND, INPUT_RESPONDED_EVENT,
    };
    use impromptu_store::{human_caller, CommitOp, Precondition};
    use std::collections::BTreeMap;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    async fn wait_for_tagged_input(store: &Store, prompt: &str) -> impromptu_store::Node {
        for _ in 0..200 {
            if let Some(n) = store
                .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
                .unwrap()
                .into_iter()
                .find(|n| {
                    n.body["kind"] == INPUT_REQUEST_KIND
                        && n.body["status"] == "pending"
                        && n.body["prompt"] == prompt
                        && n.has_tag("waiting:human:owner")
                })
            {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for swarm-tagged input_request '{prompt}'");
    }

    let st = setup_full_swarm_store(Vec::new());
    st.seed_owner("human:owner").unwrap();
    register_human(&st, "owner");
    register_human(&st, "alice");
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "worker2", &["worker"]);

    // 1. `get_input` respond (preserving `node.tags.clone()`), spoof guard, event-only respond,
    //    expire, and cancel.
    let mut ctx = Context::default();
    store_get_input_handler(st.clone(), "worker1", Some(ctx.cancel.clone())).register(&mut ctx);
    let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();

    let before_in = st.head_seq().unwrap();
    let st_bg = st.clone();
    let responder = tokio::spawn(async move {
        let node = wait_for_tagged_input(&st_bg, "Confirm deploy?").await;
        // Idempotent duplicate `input.requested` emits no second `wait.opened`.
        let dup_before = st_bg.head_seq().unwrap();
        st_bg
            .commit_as(
                &agent("worker1"),
                &[],
                &[CommitOp::EmitEvent {
                    kind: INPUT_REQUESTED_EVENT.into(),
                    actor: "agent:worker1".into(),
                    target: node.id.clone(),
                    payload: json!({ "node_id": node.id, "status": "pending", "handles": ["role:human"] }),
                }],
            )
            .unwrap();
        assert!(
            events_of(&st_bg.events_since(dup_before, None).unwrap(), EVENT_WAIT_OPENED).is_empty()
        );

        let fresh = st_bg.node_get(&node.id).unwrap().unwrap();
        let mut next_body = fresh.body.clone();
        next_body["status"] = json!("responded");
        next_body["responded_by"] = json!("human:owner");
        next_body["response"] = json!({ "data": "yes" });
        st_bg
            .commit_as(
                &human_caller(),
                &[Precondition::NodeVersion { id: fresh.id.clone(), expected: fresh.version }],
                &[
                    CommitOp::PutNode {
                        id: Some(fresh.id.clone()),
                        tags: fresh.tags.clone(),
                        owner: fresh.owner.clone(),
                        body: next_body.clone(),
                    },
                    CommitOp::EmitEvent {
                        kind: INPUT_RESPONDED_EVENT.into(),
                        actor: human_caller().principal,
                        target: fresh.id.clone(),
                        payload: next_body,
                    },
                ],
            )
            .unwrap();
        fresh.id
    });
    tool.invoke(
        Input::new(
            "get_input",
            Event::new("tool", json!({ "prompt": "Confirm deploy?", "timeout_ms": 5000 })),
            1,
        ),
        None,
    )
    .await
    .unwrap();
    let resp_id = responder.await.unwrap();
    assert!(!st.node_get(&resp_id).unwrap().unwrap().has_tag("waiting:human:owner"));
    let in_evs = st.events_since(before_in, None).unwrap();
    assert_eq!(
        events_of(&in_evs, EVENT_WAIT_OPENED).into_iter().filter(|e| e.target == resp_id).count(),
        1
    );
    let in_res: Vec<_> = events_of(&in_evs, EVENT_WAIT_RESOLVED)
        .into_iter()
        .filter(|e| e.target == resp_id)
        .collect();
    assert_eq!(in_res.len(), 1);
    assert_eq!(in_res[0].payload["reason"], json!("responded"));
    let in_wakes = wakes(&in_evs);
    assert!(in_wakes.contains(&("human:owner".into(), "wait_opened".into())), "{in_wakes:?}");
    assert!(in_wakes.contains(&("agent:worker1".into(), "wait_resolved".into())), "{in_wakes:?}");

    // Event-only `input.responded` from a human clears `waiting:human:owner`.
    let (ev_only_id, _) = create_inbox_node_and_emit(
        &st,
        InboxCreateSpec {
            id_prefix: "inbox_ev",
            node_owner: "worker1".into(),
            event_kind: INPUT_REQUESTED_EVENT.into(),
            event_actor: "worker1".into(),
            handles: vec!["role:human".into()],
        },
        |id| json!({ "kind": INPUT_REQUEST_KIND, "request_id": id, "principal": "worker1", "status": "pending" }),
    )
    .unwrap();
    assert!(st.node_get(&ev_only_id).unwrap().unwrap().has_tag("waiting:human:owner"));
    // Spoofed event-only `input.responded` from an unprivileged agent must not clear the wait.
    st.commit_as(
        &agent("worker2"),
        &[],
        &[CommitOp::EmitEvent {
            kind: INPUT_RESPONDED_EVENT.into(),
            actor: "agent:worker2".into(),
            target: ev_only_id.clone(),
            payload: json!({ "request_id": ev_only_id, "data": "spoof" }),
        }],
    )
    .unwrap();
    assert!(st.node_get(&ev_only_id).unwrap().unwrap().has_tag("waiting:human:owner"));
    st.commit_as(
        &human_caller(),
        &[],
        &[CommitOp::EmitEvent {
            kind: INPUT_RESPONDED_EVENT.into(),
            actor: human_caller().principal,
            target: ev_only_id.clone(),
            payload: json!({ "request_id": ev_only_id, "cancelled": true }),
        }],
    )
    .unwrap();
    assert!(!st.node_get(&ev_only_id).unwrap().unwrap().has_tag("waiting:human:owner"));

    // Expire and cancel clear `waiting:human:owner`.
    assert!(tool
        .invoke(
            Input::new(
                "get_input",
                Event::new("tool", json!({ "prompt": "Will expire?", "timeout_ms": 60 })),
                1
            ),
            None,
        )
        .await
        .is_err());
    let mut exp_node = None;
    for _ in 0..100 {
        if let Some(n) = st
            .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
            .unwrap()
            .into_iter()
            .find(|n| {
                n.body["prompt"] == "Will expire?"
                    && n.body["status"] == "expired"
                    && !n.has_tag("waiting:human:owner")
            })
        {
            exp_node = Some(n);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let exp_node = exp_node.expect("expired inbox node cleared");

    let cancel = CancellationToken::new();
    let mut cctx = Context::default();
    store_get_input_handler(st.clone(), "worker1", Some(cancel.clone())).register(&mut cctx);
    let ctool = cctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
    let st_c = st.clone();
    let canceller = tokio::spawn(async move {
        let node = wait_for_tagged_input(&st_c, "Will cancel?").await;
        cancel.cancel();
        node.id
    });
    assert!(ctool
        .invoke(
            Input::new(
                "get_input",
                Event::new("tool", json!({ "prompt": "Will cancel?", "timeout_ms": 5000 })),
                1
            ),
            None,
        )
        .await
        .is_err());
    let cancel_id = canceller.await.unwrap();
    assert!(!st.node_get(&cancel_id).unwrap().unwrap().has_tag("waiting:human:owner"));

    // 2. Tool-access approve & deny.
    let mk_aod = |store: &Store, reason: &str| {
        create_inbox_node_and_emit(
            store,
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
                    "reason": reason,
                })
            },
        )
        .unwrap()
        .0
    };
    let aod_ok = mk_aod(&st, "approve me");
    let aod_no = mk_aod(&st, "deny me");
    assert!(st.node_get(&aod_ok).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(st.node_get(&aod_no).unwrap().unwrap().has_tag("waiting:human:owner"));
    resolve_tool_access_inbox_node(
        &st,
        &human_caller(),
        &aod_ok,
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .unwrap();
    resolve_tool_access_inbox_node(&st, &human_caller(), &aod_no, AoDDecision::Deny, None, None)
        .unwrap();
    assert!(!st.node_get(&aod_ok).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!st.node_get(&aod_no).unwrap().unwrap().has_tag("waiting:human:owner"));

    // 3. Elevation open (including non-default `human:alice` tenancy), approve, drop, expire, consume.
    let now_ms = st.now_ms();
    let mut members = BTreeMap::new();
    members.insert("human:bob".into(), PrincipalRole::Member);
    let alice_tenancy = StoreRoster::new(["human:alice"], members);
    let alice_ctx =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, alice_tenancy.clone());
    let worker_ctx =
        TrustedContext::for_turn("agent:worker1", "human:alice", None, false, alice_tenancy);
    let el_req = |reason: &str| ElevationRequest {
        power_group: PowerGroup::ShellAndFiles,
        scopes: vec![],
        reason: reason.into(),
        ttl_ms: 60_000,
    };
    let el_app = request_elevation(&st, &worker_ctx, el_req("build"), now_ms).unwrap();
    let el_drop = request_elevation(&st, &worker_ctx, el_req("scratch"), now_ms).unwrap();
    let el_app_inbox = elevation_inbox_node_id(&el_app.id);
    let el_drop_inbox = elevation_inbox_node_id(&el_drop.id);
    assert!(st.node_get(&el_app_inbox).unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(!st.node_get(&el_app_inbox).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(st.node_get(&el_drop_inbox).unwrap().unwrap().has_tag("waiting:human:alice"));

    approve_elevation(&st, &alice_ctx, &el_app.id, now_ms).unwrap();
    drop_elevation(&st, &worker_ctx, &el_drop.id, "done", now_ms).unwrap();
    assert!(!st.node_get(&el_app_inbox).unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(!st.node_get(&el_drop_inbox).unwrap().unwrap().has_tag("waiting:human:alice"));

    // Seed stale wait directly on backend and confirm `sweep_expired_elevations` clears it via
    // `elevation.expired`, and `elevation.consumed` clears a stale wait as well.
    st.backend()
        .commit(
            &[],
            &[CommitOp::AddTags {
                id: el_app_inbox.clone(),
                tags: vec!["waiting:human:alice".into()],
                actor: "store".into(),
            }],
        )
        .unwrap();
    assert_eq!(sweep_expired_elevations(&st, now_ms + 60_000).unwrap(), vec![el_app.id.clone()]);
    assert!(!st.node_get(&el_app_inbox).unwrap().unwrap().has_tag("waiting:human:alice"));

    st.backend()
        .commit(
            &[],
            &[CommitOp::AddTags {
                id: el_drop_inbox.clone(),
                tags: vec!["waiting:human:alice".into()],
                actor: "store".into(),
            }],
        )
        .unwrap();
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::EmitEvent {
            kind: ELEVATION_CONSUMED_EVENT.into(),
            actor: "agent:worker1".into(),
            target: el_drop.id.clone(),
            payload: json!({ "id": el_drop.id, "inbox_node_id": el_drop_inbox }),
        }],
    )
    .unwrap();
    assert!(!st.node_get(&el_drop_inbox).unwrap().unwrap().has_tag("waiting:human:alice"));

    // 4. Review request (inbox + task preserving non-human waits) and digest with explicit handle.
    let (rev_id, _) = create_inbox_node_and_emit(
        &st,
        InboxCreateSpec {
            id_prefix: "inbox_rev",
            node_owner: "worker1".into(),
            event_kind: "review.requested".into(),
            event_actor: "worker1".into(),
            handles: vec!["role:human".into()],
        },
        |id| json!({ "kind": INBOX_KIND_REVIEW_REQUEST, "inbox_kind": INBOX_KIND_REVIEW_REQUEST, "request_id": id, "status": "pending" }),
    )
    .unwrap();
    assert!(st.node_get(&rev_id).unwrap().unwrap().has_tag("waiting:human:owner"));
    resolve_review_inbox_node(&st, &human_caller(), &rev_id, "approve", Some("lgtm")).unwrap();
    assert!(!st.node_get(&rev_id).unwrap().unwrap().has_tag("waiting:human:owner"));

    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("task-rev-1".into()),
            tags: vec![
                "task".into(),
                "waiting:human:owner".into(),
                "waiting:agent:worker2".into(),
                "waiting:external:ci".into(),
            ],
            body: json!({ "title": "Review me", "status": "in_review", "required_approvals": 2 }),
            expected_version: None,
        },
    )
    .unwrap();
    let task_rev_err =
        resolve_review_inbox_node(&st, &human_caller(), "task-rev-1", "approve", None).unwrap_err();
    assert!(task_rev_err.contains("canonical task_review"), "{task_rev_err}");
    task_review(
        &st,
        &human_caller(),
        TaskReviewReq {
            task_id: "task-rev-1".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    let task_after = st.node_get("task-rev-1").unwrap().unwrap();
    assert_eq!(task_after.owner, "agent:worker1");
    assert!(!task_after.has_tag("waiting:human:owner"));
    assert!(task_after.has_tag("waiting:agent:worker2"));
    assert!(task_after.has_tag("waiting:external:ci"));

    let (dig_id, _) = create_inbox_node_and_emit(
        &st,
        InboxCreateSpec {
            id_prefix: "inbox_dig",
            node_owner: "worker1".into(),
            event_kind: "digest.created".into(),
            event_actor: "worker1".into(),
            handles: vec!["human:alice".into(), "agent:worker1".into()],
        },
        |id| json!({ "kind": INBOX_KIND_DIGEST, "inbox_kind": INBOX_KIND_DIGEST, "request_id": id, "status": "pending" }),
    )
    .unwrap();
    assert!(st.node_get(&dig_id).unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(!st.node_get(&dig_id).unwrap().unwrap().has_tag("waiting:human:owner"));
    acknowledge_digest_inbox_node(&st, &human("alice"), &dig_id, "acknowledge").unwrap();
    assert!(!st.node_get(&dig_id).unwrap().unwrap().has_tag("waiting:human:alice"));

    // Verify paired reasons recorded across the lifecycle.
    let all_evs = st.events_since(0, None).unwrap();
    for (id, reason) in [
        (ev_only_id.as_str(), "cancelled"),
        (exp_node.id.as_str(), "expired"),
        (cancel_id.as_str(), WAIT_REASON_CLOSED),
        (aod_ok.as_str(), "approved"),
        (aod_no.as_str(), "denied"),
        (el_app_inbox.as_str(), "approved"),
        (el_app_inbox.as_str(), "expired"),
        (el_drop_inbox.as_str(), "dropped"),
        (el_drop_inbox.as_str(), "consumed"),
        (dig_id.as_str(), "resolved"),
        ("task-rev-1", "reviewed"),
    ] {
        assert!(
            events_of(&all_evs, EVENT_WAIT_RESOLVED)
                .iter()
                .any(|e| e.target == id && e.payload["reason"] == json!(reason)),
            "missing wait.resolved({reason}) for {id}"
        );
    }

    // 5. Fast approve/respond & terminal replay: already-terminal node never opens a wait and
    //    emits `wait.resolved` only when a wait tag was actually open.
    let before_fast = st.head_seq().unwrap();
    st.commit_as(
        &human_caller(),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("inbox-fast".into()),
                tags: vec!["inbox".into()],
                owner: "human:owner".into(),
                body: json!({ "kind": INPUT_REQUEST_KIND, "status": "pending" }),
            },
            CommitOp::EmitEvent {
                kind: INPUT_REQUESTED_EVENT.into(),
                actor: "human:owner".into(),
                target: "inbox-fast".into(),
                payload: json!({ "node_id": "inbox-fast", "status": "pending" }),
            },
            CommitOp::PutNode {
                id: Some("inbox-fast".into()),
                tags: Vec::new(),
                owner: "human:owner".into(),
                body: json!({ "kind": INPUT_REQUEST_KIND, "status": "responded" }),
            },
            CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: "human:owner".into(),
                target: "inbox-fast".into(),
                payload: json!({ "node_id": "inbox-fast", "status": "responded" }),
            },
        ],
    )
    .unwrap();
    assert!(impromptu_swarm::collect_wait_targets(
        &st.node_get("inbox-fast").unwrap().unwrap().tags
    )
    .is_empty());
    let fast_evs = st.events_since(before_fast, None).unwrap();
    assert!(events_of(&fast_evs, EVENT_WAIT_OPENED).is_empty());
    assert!(events_of(&fast_evs, EVENT_WAIT_RESOLVED).is_empty());

    // Replaying `input.requested` against a terminal node with a stale wait clears it once.
    st.backend()
        .commit(
            &[],
            &[CommitOp::AddTags {
                id: "inbox-fast".into(),
                tags: vec!["waiting:human:owner".into()],
                actor: "store".into(),
            }],
        )
        .unwrap();
    let before_replay = st.head_seq().unwrap();
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::EmitEvent {
            kind: INPUT_REQUESTED_EVENT.into(),
            actor: "agent:worker1".into(),
            target: "inbox-fast".into(),
            payload: json!({ "node_id": "inbox-fast", "status": "pending" }),
        }],
    )
    .unwrap();
    assert!(!st.node_get("inbox-fast").unwrap().unwrap().has_tag("waiting:human:owner"));
    let replay_evs = st.events_since(before_replay, None).unwrap();
    assert!(events_of(&replay_evs, EVENT_WAIT_OPENED).is_empty());
    assert_eq!(events_of(&replay_evs, EVENT_WAIT_RESOLVED).len(), 1);

    // 6. Disabling `wake_router` still keeps `Swarm`'s `waiting:*` reconciliation active.
    let no_wr = setup_full_swarm_store(vec!["wake_router".into()]);
    no_wr.seed_owner("human:owner").unwrap();
    let aod_nw = mk_aod(&no_wr, "without wake_router");
    assert!(no_wr.node_get(&aod_nw).unwrap().unwrap().has_tag("waiting:human:owner"));
    resolve_tool_access_inbox_node(&no_wr, &human_caller(), &aod_nw, AoDDecision::Deny, None, None)
        .unwrap();
    assert!(!no_wr.node_get(&aod_nw).unwrap().unwrap().has_tag("waiting:human:owner"));
}

#[test]
fn oop_rpc_swarm_validates_and_persists_services_waits_across_sqlite_restart() {
    use impromptu_services::inbox::{
        create_inbox_node_and_emit, InboxCreateSpec, INBOX_KIND_TOOL_ACCESS_REQUEST,
    };
    use impromptu_services::tool_access::{resolve_tool_access_inbox_node, AoDDecision};
    use impromptu_services::{
        approve_elevation, elevation_inbox_node_id, request_elevation, ElevationRequest,
        PowerGroup, StoreRoster, TrustedContext,
    };
    use impromptu_store::{human_caller, CommitOp, RpcStoreOpener, StoreOpener, StoreTarget};

    let bin = locate_swarm_bin();
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = dir.path().join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = read_swarm_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n",
            plug_dir.display()
        ),
    )
    .unwrap();

    let db = dir.path().join("oop_waiting.db");
    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
    let open = || {
        RpcStoreOpener::default()
            .with_config_path(Some(cfg_path.as_path()))
            .open(&StoreTarget::Sqlite(db.clone()))
            .unwrap()
    };

    let tenancy = StoreRoster::solo("human:owner");
    let owner_ctx =
        TrustedContext::for_turn("human:owner", "human:owner", None, false, tenancy.clone());
    let worker_ctx = TrustedContext::for_turn("agent:worker1", "human:owner", None, false, tenancy);

    let (aod_id, el_id, el_inbox, now_ms) = {
        let st = open();
        // Malformed `waiting:*` rejected over RPC by OOP `impromptu-swarm` on raw `CommitOp::PutNode`
        // (including leading-dash / mixed-case spellings before backend normalization).
        for bad in [
            "waiting:",
            "waiting:foo:bar",
            "waiting:human:",
            "-waiting:foo:bar",
            "-waiting:human:owner",
            "waiting:human:Alice",
            "WAITING:human:owner",
        ] {
            assert!(
                st.commit_as(
                    &agent("worker1"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("rpc-bad".into()),
                        tags: vec!["note".into(), bad.into()],
                        owner: "agent:worker1".into(),
                        body: json!({}),
                    }],
                )
                .is_err(),
                "OOP RPC allowed PutNode '{bad}'"
            );
        }
        // `Store::node_put` normalizes tags client-side before sending `CommitOp::PutNode`;
        // tags that remain malformed after normalization are still rejected over RPC.
        for bad in [
            "waiting:",
            "waiting:foo:bar",
            "waiting:human:",
            "-waiting:foo:bar",
            "waiting:human:store",
            "waiting:agent:owner",
        ] {
            assert!(
                st.node_put(
                    &agent("worker1"),
                    NodePutReq {
                        id: Some("rpc-bad".into()),
                        tags: vec!["note".into(), bad.into()],
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .is_err(),
                "OOP RPC allowed node_put '{bad}'"
            );
        }
        let (aod_id, _) = create_inbox_node_and_emit(
            &st,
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
                    "reason": "rpc check",
                })
            },
        )
        .unwrap();
        assert!(st
            .commit_as(
                &human_caller(),
                &[],
                &[CommitOp::AddTags {
                    id: aod_id.clone(),
                    tags: vec!["waiting:foo:bar".into()],
                    actor: "human:owner".into(),
                }],
            )
            .is_err());
        assert!(st
            .commit_as(
                &human_caller(),
                &[],
                &[CommitOp::RemoveTags {
                    id: aod_id.clone(),
                    tags: vec!["waiting:foo:bar".into()],
                    actor: "human:owner".into(),
                }],
            )
            .is_err());
        let now_ms = st.now_ms();
        let el = request_elevation(
            &st,
            &worker_ctx,
            ElevationRequest {
                power_group: PowerGroup::ShellAndFiles,
                scopes: vec![],
                reason: "rpc build".into(),
                ttl_ms: 60_000,
            },
            now_ms,
        )
        .unwrap();
        let el_inbox = elevation_inbox_node_id(&el.id);
        (aod_id, el.id, el_inbox, now_ms)
    };

    let reopened = open();
    let mut waiting_ids: Vec<String> = reopened
        .node_query(NodeQuery { tags: vec!["waiting:human:owner".into()], ..Default::default() })
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    waiting_ids.sort();
    let mut expected = vec![aod_id.clone(), el_inbox.clone()];
    expected.sort();
    assert_eq!(waiting_ids, expected);

    resolve_tool_access_inbox_node(
        &reopened,
        &human_caller(),
        &aod_id,
        AoDDecision::Deny,
        None,
        None,
    )
    .unwrap();
    approve_elevation(&reopened, &owner_ctx, &el_id, now_ms).unwrap();
    assert!(reopened
        .node_query(NodeQuery { tags: vec!["waiting:human:owner".into()], ..Default::default() })
        .unwrap()
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_manifest_contract_cleanliness() {
    use impromptu_core::plugin::parse_plugin_manifest_str;
    use impromptu_core::tool::FuncToolExt;
    use impromptu_services::contracts::{ContractGraph, EntityScope};
    use impromptu_swarm::SWARM_DOMAIN_TOOL_NAMES;
    use std::path::Path;

    let st = setup_full_swarm_store(Vec::new());
    let mut ctx = Context::new();
    let router = StoreRouter::new(st.clone(), agent("cos"));
    register_swarm_domain_tools(&mut ctx, &router);
    assert_eq!(ctx.funcs.iter().filter(|f| f.is_tool()).count(), SWARM_DOMAIN_TOOL_NAMES.len());
    assert_eq!(ctx.funcs.len(), SWARM_DOMAIN_TOOL_NAMES.len());
    let cg = ContractGraph::from_context(&ctx, EntityScope::Agent).check();
    assert!(cg.is_clean(), "ContractGraph must stay clean: {:#?}", cg.findings);

    // `packages/swarm/plugin.toml` declares sole `waiting:` ownership and `wait.*` lifecycle emits.
    let raw = read_swarm_plugin_toml();
    let doc: toml::Value = toml::from_str(&raw).expect("parse plugin.toml");
    assert_eq!(
        doc.get("owns_tags")
            .and_then(toml::Value::as_array)
            .map(|a| { a.iter().filter_map(toml::Value::as_str).collect::<Vec<_>>() }),
        Some(vec![WAITING_TAG_PREFIX, impromptu_swarm::ATTENTION_TAG_PREFIX])
    );
    let (spec, _) = parse_plugin_manifest_str("swarm", Path::new("."), &raw, None).unwrap();
    assert!(spec.lifecycle_emits.contains(&EVENT_WAIT_OPENED.to_string()));
    assert!(spec.lifecycle_emits.contains(&EVENT_WAIT_RESOLVED.to_string()));
    let wr = spec.groups.iter().find(|g| g.name == "wake_router").unwrap();
    assert!(wr.state_reads.contains(&"tag_entries:*".to_string()));

    // Matcher regression check: Rust struct fields, paths, comments, and non-tag strings do not
    // trigger, while raw `waiting:` tag string literals (cooked, raw, byte, formatted, embedded) do.
    for non_leak in [
        "pub struct TaskEnrichInput { pub descendant_waiting: Value }",
        "let view = TaskEnrichInput { descendant_waiting: json!([]) };",
        "pub struct WaitSet { pub waiting: Vec<String> }",
        "use impromptu_swarm::waiting::WAITING_TAG_PREFIX;",
        "'waiting: loop { break 'waiting; }",
        "// waiting:owner\n/* waiting:role:reviewer /* nested */ waiting:human:alice */",
        "let q = '\"'; let b = b'\"'; pub descendant_waiting: Value;",
        r#"let msg = "descendant_waiting: 0";"#,
        r#"let other = "awaiting:owner";"#,
        r#"let err = "GET /api/waiting: failed";"#,
        r#"let path = "crate::waiting::WaitTarget";"#,
        r#"let log = "timed out waiting: retrying";"#,
        r#"let tail = "still waiting:";"#,
    ] {
        assert!(
            !contains_waiting_tag_literal(non_leak),
            "expected non-leak to be ignored: {non_leak}"
        );
    }
    for leak in [
        r#"let tag = "waiting:owner";"#,
        r#"const PREFIX: &str = "waiting:";"#,
        r#"let tag = "waiting:role:reviewer";"#,
        r#"let prefix = "waiting:human:";"#,
        r#"let anchored = "^waiting:";"#,
        r#"let fmt_tag = format!("waiting:{target}");"#,
        r###"let raw_tag = r#"waiting:owner"#;"###,
        r#"let byte_tag = b"waiting:owner";"#,
        r#"let raw_byte_tag = br"waiting:owner";"#,
        r#"let c_tag = c"waiting:owner";"#,
        r###"let raw_c_tag = cr#"waiting:owner"#;"###,
        r#"let embedded = "tags: waiting:owner";"#,
        r#"let escaped = "line1\nwaiting:owner";"#,
        r#"let nested_quote = "[\"waiting:owner\"]";"#,
        r#"let after_char = '"'; let tag = "waiting:owner";"#,
        r#"let after_byte_char = b'"'; let tag = "waiting:owner";"#,
        r#"let after_esc = '\''; let tag = "waiting:owner";"#,
    ] {
        assert!(contains_waiting_tag_literal(leak), "expected waiting: literal to trigger: {leak}");
    }

    // When running in a full workspace checkout, verify zero raw `waiting:` literals in Rust
    // sources outside `packages/swarm` (and none in `packages/services/tests`).
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if repo_root.join("packages/services/src/inbox.rs").is_file() {
        let mut dirs = vec![
            repo_root.join("core/src"),
            repo_root.join("imp/src"),
            repo_root.join("agent/src"),
            repo_root.join("clients/web/src"),
            repo_root.join("packages/services/tests"),
        ];
        for container in ["packages", "state"] {
            if let Ok(entries) = std::fs::read_dir(repo_root.join(container)) {
                for ent in entries.flatten() {
                    if ent.file_name() != "swarm" && ent.path().join("src").is_dir() {
                        dirs.push(ent.path().join("src"));
                    }
                }
            }
        }
        let mut leaks = Vec::new();
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    let body = std::fs::read_to_string(&p).unwrap();
                    if contains_waiting_tag_literal(&body) {
                        leaks.push(p.display().to_string());
                    }
                }
            }
        }
        assert!(leaks.is_empty(), "raw waiting: literal found outside packages/swarm: {leaks:?}");
    }
}

/// Returns `true` if Rust source `body` contains a string literal carrying a raw `waiting:` tag
/// (e.g. `"waiting:"` or `"waiting:owner"`), ignoring comments and non-string tokens such as
/// `descendant_waiting: Value` struct fields or `waiting::` module paths.
fn contains_waiting_tag_literal(body: &str) -> bool {
    if !body.contains(WAITING_TAG_PREFIX) {
        return false;
    }
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut depth = 1usize;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'\'' => i = skip_char_literal_or_tick(body, i),
            b'"' => {
                let (lit, next) = read_cooked_string(body, i + 1);
                if literal_has_waiting_tag(&lit) {
                    return true;
                }
                i = next;
            }
            b'r' | b'b' | b'c' => {
                let raw_after_r = if bytes[i] == b'r' {
                    Some(i + 1)
                } else if bytes.get(i + 1) == Some(&b'r') {
                    Some(i + 2)
                } else {
                    None
                };
                if let Some(after_r) = raw_after_r {
                    let mut j = after_r;
                    while bytes.get(j) == Some(&b'#') {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'"') {
                        let hashes = j - after_r;
                        let start = j + 1;
                        let mut k = start;
                        let end = loop {
                            if k >= bytes.len() {
                                i = bytes.len();
                                break k;
                            }
                            if bytes[k] == b'"'
                                && bytes
                                    .get(k + 1..k + 1 + hashes)
                                    .is_some_and(|s| s.iter().all(|&b| b == b'#'))
                            {
                                i = k + 1 + hashes;
                                break k;
                            }
                            k += 1;
                        };
                        if literal_has_waiting_tag(&body[start..end]) {
                            return true;
                        }
                        continue;
                    }
                }
                if matches!(bytes[i], b'b' | b'c') && bytes.get(i + 1) == Some(&b'"') {
                    let (lit, next) = read_cooked_string(body, i + 2);
                    if literal_has_waiting_tag(&lit) {
                        return true;
                    }
                    i = next;
                    continue;
                }
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    false
}

fn skip_char_literal_or_tick(body: &str, quote_idx: usize) -> usize {
    let rest = &body[quote_idx + 1..];
    if let Some(esc) = rest.strip_prefix('\\') {
        let mut chars = esc.chars();
        let after = match chars.next() {
            Some('x') => {
                let _ = (chars.next(), chars.next());
                chars.as_str()
            }
            Some('u') if chars.as_str().starts_with('{') => match chars.as_str().find('}') {
                Some(end) => &chars.as_str()[end + 1..],
                None => return quote_idx + 1,
            },
            Some(_) => chars.as_str(),
            None => return quote_idx + 1,
        };
        if after.starts_with('\'') {
            return body.len() - after.len() + 1;
        }
        return quote_idx + 1;
    }
    let mut chars = rest.chars();
    if let Some(ch) = chars.next() {
        if !matches!(ch, '\'' | '\n' | '\r') && chars.as_str().starts_with('\'') {
            return quote_idx + 2 + ch.len_utf8();
        }
    }
    quote_idx + 1
}

fn read_cooked_string(body: &str, start: usize) -> (String, usize) {
    let mut out = String::new();
    let mut chars = body[start..].char_indices();
    while let Some((off, ch)) = chars.next() {
        match ch {
            '"' => return (out, start + off + 1),
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, '0')) => out.push('\0'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, '"')) => out.push('"'),
                Some((_, '\'')) => out.push('\''),
                Some((_, 'x')) => {
                    if let Some(b) =
                        chars.as_str().get(..2).and_then(|h| u8::from_str_radix(h, 16).ok())
                    {
                        let _ = (chars.next(), chars.next());
                        out.push(b as char);
                    } else {
                        out.push_str("\\x");
                    }
                }
                Some((_, '\n' | '\r')) => {
                    while chars.as_str().starts_with([' ', '\t', '\n', '\r']) {
                        let _ = chars.next();
                    }
                }
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
                None => break,
            },
            other => out.push(other),
        }
    }
    (out, body.len())
}

fn literal_has_waiting_tag(lit: &str) -> bool {
    let bytes = lit.as_bytes();
    let pat_len = WAITING_TAG_PREFIX.len();
    for (idx, _) in lit.match_indices(WAITING_TAG_PREFIX) {
        let valid_start = idx == 0 || {
            let prev = bytes[idx - 1];
            !prev.is_ascii_alphanumeric() && !matches!(prev, b'_' | b'-' | b':' | b'/')
        };
        let valid_end = match bytes.get(idx + pat_len) {
            Some(next) => !next.is_ascii_whitespace() && *next != b':',
            None => idx == 0 || !bytes[idx - 1].is_ascii_whitespace(),
        };
        if valid_start && valid_end {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn store_reply_tool_enforces_trusted_allowed_peers_fail_closed() {
    use impromptu_core::{Context, EventQueue};
    use impromptu_store::StoreRouter;
    use impromptu_swarm::register_swarm_domain_tools;
    use impromptu_core::tool::{ContextToolExt, ToolInvocation};
    use tokio_util::sync::CancellationToken;

    let st = setup_store(in_memory_store());
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "worker2", &["worker"]);

    let mut ctx = Context::default();
    ctx.set_trusted("principal", json!("agent:worker1"));
    ctx.set_trusted("agent_id", json!("worker1"));
    ctx.set_trusted("allowed_peers", json!(["lead"]));
    register_swarm_domain_tools(&mut ctx, &StoreRouter::new(st.clone(), agent("worker1")));

    async fn call_reply(ctx: &mut Context, body: &str, to: Vec<&str>) -> Result<String, String> {
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        ctx.invoke_tools_checked(
            vec![ToolInvocation {
                id: "r1".into(),
                name: "store_reply".into(),
                args: json!({ "body": body, "to": to }),
            }],
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted")
        .remove(0)
        .output
    }

    // Broadcast (empty `to`) and allowed peer (`lead`) succeed.
    call_reply(&mut ctx, "broadcast ok", vec![]).await.expect("empty to allowed");
    call_reply(&mut ctx, "ping lead", vec!["lead"]).await.expect("lead in allowed_peers");

    // Unlisted direct peer (`worker2`) and broad role target (`role:worker`) fail closed.
    let err_peer = call_reply(&mut ctx, "hi peer", vec!["worker2"]).await.unwrap_err();
    assert!(
        err_peer.contains("allowed_peers")
            || err_peer.contains("denied")
            || err_peer.contains("not allowed"),
        "expected allowed_peers error for worker2, got: {err_peer}"
    );
    let err_role = call_reply(&mut ctx, "hi role", vec!["role:worker"]).await.unwrap_err();
    assert!(
        err_role.contains("allowed_peers")
            || err_role.contains("denied")
            || err_role.contains("not allowed"),
        "expected allowed_peers error for role:worker, got: {err_role}"
    );

    // P1-2: prose `@worker2`, `@role:worker`, and `waiting_on` peer targets are also blocked.
    async fn call_reply_full(ctx: &mut Context, args: serde_json::Value) -> Result<String, String> {
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        ctx.invoke_tools_checked(
            vec![ToolInvocation { id: "r2".into(), name: "store_reply".into(), args }],
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted")
        .remove(0)
        .output
    }
    let err_prose_actor =
        call_reply_full(&mut ctx, json!({ "body": "@worker2 hi", "to": [] })).await.unwrap_err();
    assert!(err_prose_actor.contains("peer ACL denied"), "{err_prose_actor}");
    let err_prose_role =
        call_reply_full(&mut ctx, json!({ "body": "@role:worker hi", "to": ["lead"] }))
            .await
            .unwrap_err();
    assert!(err_prose_role.contains("peer ACL denied"), "{err_prose_role}");
    let err_wait_actor = call_reply_full(
        &mut ctx,
        json!({ "body": "ping", "to": [], "waiting_on": ["agent:worker2"] }),
    )
    .await
    .unwrap_err();
    assert!(err_wait_actor.contains("peer ACL denied"), "{err_wait_actor}");
    let err_wait_role = call_reply_full(
        &mut ctx,
        json!({ "body": "ping", "to": [], "waiting_on": ["role:worker"] }),
    )
    .await
    .unwrap_err();
    assert!(err_wait_role.contains("peer ACL denied"), "{err_wait_role}");

    // Human mentions and waiting_on human remain allowed even with restricted peer ACL.
    call_reply_full(
        &mut ctx,
        json!({ "body": "needs @owner input", "to": ["lead"], "waiting_on": ["human:owner"] }),
    )
    .await
    .expect("human mention/wait should pass");

    // P1-4(2): multi-role target carrying ["worker", "reviewer"] passes when allowed_peers = ["role:reviewer"].
    register_agent(&st, "dual_peer", &["worker", "reviewer"]);
    let mut dual_ctx = Context::default();
    dual_ctx.set_trusted("principal", json!("agent:worker1"));
    dual_ctx.set_trusted("agent_id", json!("worker1"));
    dual_ctx.set_trusted("allowed_peers", json!(["role:reviewer"]));
    register_swarm_domain_tools(&mut dual_ctx, &StoreRouter::new(st.clone(), agent("worker1")));
    call_reply(&mut dual_ctx, "review request", vec!["dual_peer"])
        .await
        .expect("multi-role peer matching role:reviewer must succeed");

    // P1-2 (WakeRouter): raw `node_put` message authored by restricted actor suppresses disallowed
    // peer wakes while preserving allowed wakes.
    register_agent(&st, "restricted_raw", &["worker"]);
    st.node_put(
        &agent("restricted_raw"),
        NodePutReq {
            id: Some("agent:restricted_raw".into()),
            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
            body: json!({
                "id": "restricted_raw",
                "spec": { "role": "worker", "allowed_peers": ["lead"] }
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let before_wr = st.head_seq().unwrap();
    st.node_put(
        &agent("restricted_raw"),
        NodePutReq {
            id: Some("msg-raw-acl".into()),
            tags: vec!["message".into(), "channel:general".into()],
            body: json!({ "body": "@worker2 @lead bypass test", "channel": "general" }),
            ..Default::default()
        },
    )
    .unwrap();
    let wr_evs = st.events_since(before_wr, None).unwrap();
    let woken_targets: Vec<&str> =
        events_of(&wr_evs, EVENT_WAKE_DELIVER).iter().map(|e| e.target.as_str()).collect();
    assert!(
        woken_targets.contains(&"agent:lead"),
        "expected allowed target agent:lead in wakes: {woken_targets:?}"
    );
    assert!(
        !woken_targets.contains(&"agent:worker2"),
        "disallowed peer agent:worker2 must be suppressed by WakeRouter: {woken_targets:?}"
    );
}

#[tokio::test]
async fn typed_awaits_edge_and_attention_reason_lifecycle_under_strict_schema() {
    use impromptu_store::{Handle, NodeKind, NodeSchema};
    use impromptu_swarm::{
        classify_human_attention, list_active_waits, set_waiting_on_typed, AttentionReason,
        AwaitsEdge, SetWaitingOnReq, WaitingGraphSchemas, EDGE_KIND_AWAITS,
    };

    let st = setup_store(in_memory_store());
    st.seed_owner("human:owner").unwrap();
    st.seed_owner("human:alice").unwrap();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "lead", &["lead"]);
    register_human(&st, "alice");
    st.register_schema_provider(&impromptu_store::CoreSchemaProvider(WaitingGraphSchemas)).unwrap();
    st.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    for kind in ["inbox", "actor", "agent", "human"] {
        let _ = st.register_node_schema(NodeSchema::new(NodeKind::new(kind).unwrap()));
    }
    st.set_enforce_registered_schemas(true).unwrap();

    let awaits_dsts = |store: &Store, nid: &str| -> Vec<Handle> {
        let mut out: Vec<Handle> = store
            .edges_typed::<AwaitsEdge>(Some(nid), None)
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect();
        out.sort_by_key(|a| a.as_str());
        out
    };

    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("task-aw-1".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            body: json!({ "title": "Typed awaits lifecycle", "owner": "agent:worker1" }),
            ..Default::default()
        },
    )
    .unwrap();

    // Strict schema rejects node->node and external-target `awaits` edges, as well as actor->actor.
    assert!(st
        .edge_put_kind(
            &agent("worker1"),
            "task-aw-1",
            &Handle::Node("task-aw-1".into()),
            EDGE_KIND_AWAITS,
        )
        .is_err());
    assert!(st
        .edge_put_kind(
            &agent("worker1"),
            "agent:worker1",
            &Handle::Human("alice".into()),
            EDGE_KIND_AWAITS,
        )
        .is_err());

    // Raw invalid `attention:*` tags and orphan `attention:review` without a human wait are rejected.
    assert!(st
        .node_put(
            &agent("worker1"),
            NodePutReq {
                id: Some("task-aw-1".into()),
                tags: vec![
                    "task".into(),
                    "status:in_progress".into(),
                    "waiting:human:alice".into(),
                    "attention:urgent".into(),
                ],
                body: json!({ "title": "Typed awaits lifecycle" }),
                ..Default::default()
            },
        )
        .is_err());
    assert!(st
        .node_put(
            &agent("worker1"),
            NodePutReq {
                id: Some("task-aw-1".into()),
                tags: vec![
                    "task".into(),
                    "status:in_progress".into(),
                    "waiting:agent:lead".into(),
                    "attention:review".into(),
                ],
                body: json!({ "title": "Typed awaits lifecycle" }),
                ..Default::default()
            },
        )
        .is_err());

    // `set_waiting_on_typed` sets waiting + attention tags AND syncs canonical `AwaitsEdge`s.
    let res = set_waiting_on_typed(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "task-aw-1".into(),
            set: Some(vec!["human:alice".into(), "agent:lead".into()]),
            reason: Some("need human review + lead ack".into()),
            attention_reason: Some(AttentionReason::Review),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res.attention_reason, Some(AttentionReason::Review));
    let n = st.node_get("task-aw-1").unwrap().unwrap();
    assert_eq!(classify_human_attention(&n), Some(AttentionReason::Review));
    assert_eq!(
        awaits_dsts(&st, "task-aw-1"),
        vec![Handle::Agent("lead".into()), Handle::Human("alice".into())]
    );

    let snap = list_active_waits(&st).unwrap();
    let row = snap.items.iter().find(|w| w.node_id == "task-aw-1").unwrap();
    assert_eq!(row.attention_reason, Some(AttentionReason::Review));

    // Re-targeting from human+agent to agent-only drops the human `awaits` edge AND clears `attention:review`.
    let res2 = set_waiting_on_typed(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "task-aw-1".into(),
            set: Some(vec!["agent:lead".into()]),
            reason: Some("human done".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res2.attention_reason, None);
    let n2 = st.node_get("task-aw-1").unwrap().unwrap();
    assert!(!n2.tags.iter().any(|t| t.starts_with("attention:")));
    assert_eq!(awaits_dsts(&st, "task-aw-1"), vec![Handle::Agent("lead".into())]);

    // Edge case 3: setting stalled human wait and transitioning task to terminal `status:done`
    // atomically removes every `waiting:*` tag, `attention:*` tag, and `AwaitsEdge` (zero orphans).
    set_waiting_on_typed(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "task-aw-1".into(),
            set: Some(vec!["role:human".into(), "agent:lead".into()]),
            reason: Some("worker lease expired".into()),
            attention_reason: Some(AttentionReason::Stalled),
            ..Default::default()
        },
    )
    .unwrap();
    let n_stalled = st.node_get("task-aw-1").unwrap().unwrap();
    assert_eq!(classify_human_attention(&n_stalled), Some(AttentionReason::Stalled));
    assert_eq!(
        awaits_dsts(&st, "task-aw-1"),
        vec![Handle::Agent("lead".into()), Handle::Role("human".into())]
    );

    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("task-aw-1".into()),
            tags: vec![
                "task".into(),
                "status:done".into(),
                "waiting:role:human".into(),
                "waiting:agent:lead".into(),
                "attention:stalled".into(),
            ],
            body: json!({
                "title": "Typed awaits lifecycle",
                "status": "done",
                "required_approvals": 0,
                "resolution": "already_shipped",
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let n_done = st.node_get("task-aw-1").unwrap().unwrap();
    assert!(!n_done.tags.iter().any(|t| t.starts_with("waiting:") || t.starts_with("attention:")));
    assert!(
        awaits_dsts(&st, "task-aw-1").is_empty(),
        "terminal task must leave zero orphaned awaits edges"
    );

    // Message thread reply by awaited human clears `waiting:human:alice`, `attention:decision`,
    // and its `AwaitsEdge` atomically.
    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("msg-aw-root".into()),
            tags: vec!["message".into(), "channel:general".into()],
            body: json!({ "body": "Need sign-off?", "channel": "general" }),
            ..Default::default()
        },
    )
    .unwrap();
    set_waiting_on_typed(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "msg-aw-root".into(),
            set: Some(vec!["human:alice".into()]),
            reason: Some("awaiting alice reply".into()),
            attention_reason: Some(AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(awaits_dsts(&st, "msg-aw-root"), vec![Handle::Human("alice".into())]);
    reply_in_store(
        &st,
        &human("alice"),
        ReplyReq {
            thread_id: Some("msg-aw-root".into()),
            body: "Approved!".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let msg_after = st.node_get("msg-aw-root").unwrap().unwrap();
    assert!(
        !msg_after.tags.iter().any(|t| t.starts_with("waiting:") || t.starts_with("attention:"))
    );
    assert!(awaits_dsts(&st, "msg-aw-root").is_empty());
}

#[test]
fn r2_waiting_task_needs_decision_target_hygiene_and_staged_tag_guards() {
    use impromptu_services::inbox::InboxCreateSpec;
    use impromptu_services::{
        create_typed_inbox_node_and_emit, InboxGraphSchemas, InboxItemKind, InboxNode,
        DECISION_REQUESTED_EVENT,
    };
    use impromptu_store::{CommitOp, Handle, Store};
    use impromptu_swarm::{
        set_waiting_on_typed, AttentionReason, AwaitsEdge, WaitingGraphSchemas,
    };

    let awaits_dsts = |st: &Store, node_id: &str| -> Vec<Handle> {
        st.edges_typed::<AwaitsEdge>(Some(node_id), None)
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect()
    };

    let st = setup_store(in_memory_store());
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_agent(&st, "worker1", &["worker"]);
    register_human(&st, "alice");
    register_human(&st, "owner");
    st.register_schema_provider(&impromptu_store::CoreSchemaProvider(WaitingGraphSchemas)).unwrap();
    st.register_schema_provider(&impromptu_store::CoreSchemaProvider(InboxGraphSchemas)).unwrap();

    // 1. Canonical `packages/tasks` `task.needs_decision` omits `payload.status` (putting
    //    `status:needs_decision` on `node.tags` + `node.body.decision`) and may carry a
    //    resource/node `payload.target`: it must open `waiting:role:human` + `attention:decision`
    //    + `AwaitsEdge -> role:human` (never `waiting:human:task-nd-1` or `waiting:human:prod`).
    st.commit_as(
        &agent("worker1"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("task-nd-1".into()),
                tags: vec!["task".into(), "status:needs_decision".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "title": "Pick IPC transport",
                    "status": "needs_decision",
                    "decision": {
                        "id": "dec-1",
                        "question": "stdio or unix_socket?",
                    }
                }),
            },
            CommitOp::EmitEvent {
                kind: "task.needs_decision".into(),
                actor: "agent:worker1".into(),
                target: "task-nd-1".into(),
                payload: json!({
                    "task_id": "task-nd-1",
                    "decision_id": "dec-1",
                    "question": "stdio or unix_socket?",
                    "target": "prod",
                }),
            },
        ],
    )
    .unwrap();
    let nd = st.node_get("task-nd-1").unwrap().unwrap();
    assert!(nd.has_tag("waiting:human:owner"), "tags={:?}", nd.tags);
    assert!(nd.has_tag("attention:decision"), "tags={:?}", nd.tags);
    assert!(!nd.has_tag("waiting:human:prod"), "tags={:?}", nd.tags);
    assert_eq!(awaits_dsts(&st, "task-nd-1"), vec![Handle::Human("owner".into())]);

    // Explicitly qualified `target: "human:alice"` on `decision.requested` still routes to Alice,
    // while bare resource `target: "task-42"` falls back to `waiting:human:owner` (never
    // `waiting:human:task-42`).
    let (dec_bare_id, _) = create_typed_inbox_node_and_emit(
        &st,
        InboxCreateSpec {
            id_prefix: "inbox_dec_bare",
            node_owner: "agent:worker1".into(),
            event_kind: DECISION_REQUESTED_EVENT.into(),
            event_actor: "agent:worker1".into(),
            handles: vec!["role:human".into()],
        },
        None,
        |_| {
            InboxNode::pending(InboxItemKind::DecisionRequest)
                .with_field("question", json!("Deploy target?"))
                .with_field("target", json!("task-42"))
        },
    )
    .unwrap();
    let dec_bare_n = st.node_get(&dec_bare_id).unwrap().unwrap();
    assert!(dec_bare_n.has_tag("waiting:human:owner"), "tags={:?}", dec_bare_n.tags);
    assert!(!dec_bare_n.has_tag("waiting:human:task-42"), "tags={:?}", dec_bare_n.tags);

    let (dec_alice_id, _) = create_typed_inbox_node_and_emit(
        &st,
        InboxCreateSpec {
            id_prefix: "inbox_dec_alice",
            node_owner: "agent:worker1".into(),
            event_kind: DECISION_REQUESTED_EVENT.into(),
            event_actor: "agent:worker1".into(),
            handles: vec!["role:human".into()],
        },
        None,
        |_| {
            InboxNode::pending(InboxItemKind::DecisionRequest)
                .with_field("question", json!("Approve cutover?"))
                .with_field("target", json!("human:alice"))
        },
    )
    .unwrap();
    let dec_alice_n = st.node_get(&dec_alice_id).unwrap().unwrap();
    assert!(dec_alice_n.has_tag("waiting:human:alice"), "tags={:?}", dec_alice_n.tags);

    // 2. Direct `AddTags` / `RemoveTags` cannot bypass fail-closed `attention:*` invariants.
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-auto-rev".into()),
            tags: vec![
                "task".into(),
                "status:in_review".into(),
                "waiting:role:reviewer".into(),
            ],
            owner: "agent:worker1".into(),
            body: json!({ "title": "Autonomous review" }),
        }],
    )
    .unwrap();
    let add_on_auto = st
        .commit_as(
            &human("owner"),
            &[],
            &[CommitOp::AddTags {
                id: "task-auto-rev".into(),
                tags: vec!["attention:decision".into()],
                actor: "human:owner".into(),
            }],
        )
        .unwrap_err()
        .to_string();
    assert!(
        add_on_auto.contains("waiting:role:human or waiting:human:<id>"),
        "unexpected err: {add_on_auto}"
    );
    // `attention:stalled` IS allowed on an autonomous agent/role wait via `AddTags`.
    st.commit_as(
        &human("owner"),
        &[],
        &[CommitOp::AddTags {
            id: "task-auto-rev".into(),
            tags: vec!["attention:stalled".into()],
            actor: "human:owner".into(),
        }],
    )
    .unwrap();

    // Adding a second conflicting `attention:*` tag onto a human-waiting node fails closed.
    let dup_attn = st
        .commit_as(
            &human("owner"),
            &[],
            &[CommitOp::AddTags {
                id: "task-nd-1".into(),
                tags: vec!["attention:review".into()],
                actor: "human:owner".into(),
            }],
        )
        .unwrap_err()
        .to_string();
    assert!(dup_attn.contains("at most one 'attention:*' tag"), "err={dup_attn}");

    // Removing the only human wait tag while leaving `attention:decision` behind fails closed.
    st.commit_as(
        &human("alice"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-mixed-wait".into()),
            tags: vec![
                "task".into(),
                "status:in_review".into(),
                "waiting:human:alice".into(),
                "waiting:role:reviewer".into(),
                "attention:decision".into(),
            ],
            owner: "human:alice".into(),
            body: json!({ "title": "Mixed wait" }),
        }],
    )
    .unwrap();
    let orphan_rm = st
        .commit_as(
            &human("alice"),
            &[],
            &[CommitOp::RemoveTags {
                id: "task-mixed-wait".into(),
                tags: vec!["waiting:human:alice".into()],
                actor: "human:alice".into(),
            }],
        )
        .unwrap_err()
        .to_string();
    assert!(
        orphan_rm.contains("waiting:role:human or waiting:human:<id>"),
        "err={orphan_rm}"
    );

    // 3. Clearing a human wait while explicitly requesting `AttentionReason::Stalled` preserves
    //    `attention:stalled` even when it was already set on the node.
    st.commit_as(
        &human("alice"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-keep-stalled".into()),
            tags: vec![
                "task".into(),
                "status:in_progress".into(),
                "waiting:human:alice".into(),
                "attention:stalled".into(),
            ],
            owner: "human:alice".into(),
            body: json!({ "title": "Keep stalled on clear" }),
        }],
    )
    .unwrap();
    let res_keep = set_waiting_on_typed(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "task-keep-stalled".into(),
            clear: true,
            attention_reason: Some(AttentionReason::Stalled),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res_keep.attention_reason, Some(AttentionReason::Stalled));
    let kept = st.node_get("task-keep-stalled").unwrap().unwrap();
    assert!(!kept.has_tag("waiting:human:alice"), "tags={:?}", kept.tags);
    assert!(kept.has_tag("attention:stalled"), "tags={:?}", kept.tags);

    // 4. Expanded `AWAITS_SOURCE_NODE_KINDS` (`post`, `proposal`, `page`, `spec`, `cl_watch`,
    //    `gdoc`, `artifact_version`) emit typed `AwaitsEdge`s, while custom-tagged Store nodes
    //    still succeed cleanly in `set_waiting_on_typed` without regressing on schema checks.
    for kind in ["post", "proposal", "page", "spec", "cl_watch", "gdoc", "artifact_version"] {
        let nid = format!("src-{kind}");
        st.commit_as(
            &human("alice"),
            &[],
            &[CommitOp::PutNode {
                id: Some(nid.clone()),
                tags: vec![kind.into()],
                owner: "human:alice".into(),
                body: json!({ "title": nid }),
            }],
        )
        .unwrap();
        set_waiting_on_typed(
            &st,
            &human("alice"),
            SetWaitingOnReq {
                node_id: nid.clone(),
                add: vec!["human:alice".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(awaits_dsts(&st, &nid), vec![Handle::Human("alice".into())], "kind={kind}");
    }
    st.commit_as(
        &human("alice"),
        &[],
        &[CommitOp::PutNode {
            id: Some("custom-widget-1".into()),
            tags: vec!["custom_widget".into()],
            owner: "human:alice".into(),
            body: json!({ "title": "Custom tagged node" }),
        }],
    )
    .unwrap();
    let custom_res = set_waiting_on_typed(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "custom-widget-1".into(),
            add: vec!["human:alice".into()],
            attention_reason: Some(AttentionReason::Triage),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(custom_res.changed);
    assert_eq!(custom_res.waiting_on, vec!["human:alice".to_string()]);
    assert_eq!(custom_res.attention_reason, Some(AttentionReason::Triage));
    assert!(awaits_dsts(&st, "custom-widget-1").is_empty());
}

#[tokio::test]
async fn goal_3_repro_guardrail_sync_and_human_reply_auto_clear() {
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::{
        classify_human_attention, fork_conversation, list_active_waits,
        looks_like_human_decision_ask, resolve_human_reply_waits_in_store,
        transition_legacy_goal_status, AttentionReason, ForkReq, LegacyGoalStatus,
        ATTENTION_TAG_PREFIX, EDGE_KIND_AWAITS, WAIT_REASON_GOAL_WAITING, WAIT_REASON_THREAD_ASK,
    };

    let st = setup_full_swarm_store(Vec::new());
    register_human(&st, "owner");
    register_human(&st, "alice");
    register_human(&st, "bob");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "pm-goal-3", &["pm"]);
    register_agent(&st, "pm-task-9", &["pm"]);

    // Originating human message matching Chat UI `/api/commit` shape (owner=human:owner, author=human:alice).
    st.node_put(
        &human("owner"),
        NodePutReq {
            id: Some("msg-root".into()),
            tags: vec!["message".into()],
            body: json!({
                "body": "Ship the standalone server and companion app today.",
                "author": "human:alice",
                "created_at": 1_000,
            }),
            expected_version: None,
        },
    )
    .unwrap();

    // Legacy `goal-3` shepherded by `pm-goal-3`, plus a spun-off PM goal and a peeled-off sibling
    // task sharing `origin_thread_id = msg-root`, plus an unrelated inbox wait and an external wait.
    let seed_legacy_goal = |id: &str, title: &str, pm_owner: &str| {
        st.commit_as(
            &agent("lead"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["goal".into(), "status:active".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": title,
                        "status": "active",
                        "owner": pm_owner,
                        "origin_message_id": "msg-root",
                        "origin_thread_id": "msg-root",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: id.into(),
                    dst: Handle::Node("msg-root".into()),
                    kind: Some("derived_from".into()),
                },
            ],
        )
        .unwrap();
    };
    seed_legacy_goal("goal-3", "Ship standalone server and companion app", "agent:pm-goal-3");
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "goal-3".into(),
            add: vec!["external:app-store".into()],
            ..Default::default()
        },
    )
    .unwrap();
    seed_legacy_goal("goal-9", "Spun-off sibling goal", "agent:pm-task-9");
    create_task_in_store(
        &st,
        &agent("lead"),
        TaskCreateReq {
            id: Some("task-peel".into()),
            title: "Peeled-off sibling task".into(),
            goal_id: Some("none".into()),
            allow_unbound: Some(true),
            origin_message_id: Some("msg-root".into()),
            ..Default::default()
        },
    )
    .unwrap();
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some("inbox-keep".into()),
            tags: vec!["inbox".into(), "waiting:human:owner".into()],
            body: json!({ "status": "pending", "thread_id": "msg-root" }),
            expected_version: None,
        },
    )
    .unwrap();

    let mut pm_ctx = Context::new();
    register_swarm_domain_tools(&mut pm_ctx, &StoreRouter::new(st.clone(), agent("pm-goal-3")));
    async fn invoke_reply(ctx: &Context, args: Value) -> Result<impromptu_core::Output, String> {
        let tool = ctx.funcs.iter().find(|f| f.name == "store_reply").expect("store_reply");
        tool.invoke(Input::new("store_reply", Event::new("tool.call", args), 1), None).await
    }

    // 1. Plain milestone/completion updates, negated notes, code/URL/blockquote `?`, and agent
    //    handoffs pass without blocking or opening any `waiting:human:*` tag.
    for body in [
        "@alice Server is verified and ready to test. No decision needed right now.",
        "@owner All slices landed! See https://example.org/docs?tab=1 and `/?view=tasks`.\n> Is example.dev available?\n```sh\necho 'ready?'\n```",
        "@alice Good news — we don't need your approval to finish this cleanup.",
    ] {
        assert!(!looks_like_human_decision_ask(body), "unexpected ask match: {body}");
        invoke_reply(
            &pm_ctx,
            json!({ "thread_id": "msg-root", "node_id": "msg-root", "body": body }),
        )
        .await
        .expect("routine update must pass without waiting_on");
    }
    invoke_reply(
        &pm_ctx,
        json!({
            "thread_id": "msg-root",
            "node_id": "msg-root",
            "to": ["role:lead"],
            "body": "[peel-off] Should we route this separately?",
        }),
    )
    .await
    .expect("agent handoff must not trigger human waiting_on guardrail");
    assert_eq!(st.node_get("goal-3").unwrap().unwrap().body["status"], json!("active"));
    assert!(!st.node_get("goal-3").unwrap().unwrap().has_tag("waiting:human:owner"));

    // 2. Both `goal-3` decision-ask shapes (direct `?` and "say the word") are blocked BEFORE
    //    posting when `waiting_on` is omitted, while explicit `waiting_on: []` is allowed.
    let ask_q = "@alice `org.example.app` works great. Want me to switch the committed repo defaults to `org.example.app` now?";
    let ask_word = "@alice Recommendation for shipping today: use `org.example.app`. Say the word and I'll flip the defaults right now.";
    for ask in [ask_q, ask_word] {
        let seq_before = st.head_seq().unwrap();
        let err = invoke_reply(
            &pm_ctx,
            json!({ "thread_id": "msg-root", "node_id": "msg-root", "body": ask }),
        )
        .await
        .expect_err("untagged human decision ask must be rejected before posting");
        assert!(err.contains("waiting_on: [\"human:owner\"]"), "{err}");
        assert!(err.contains("goal-3"), "{err}");
        assert!(err.contains("waiting_on: []"), "{err}");
        assert_eq!(st.head_seq().unwrap(), seq_before, "nothing may be committed on rejection");
    }
    invoke_reply(
        &pm_ctx,
        json!({
            "thread_id": "msg-root",
            "node_id": "msg-root",
            "body": "@alice Optional note — want to peek later?",
            "waiting_on": [],
        }),
    )
    .await
    .expect("explicit waiting_on: [] opts out cleanly");
    assert!(!st.node_get("goal-3").unwrap().unwrap().has_tag("waiting:human:owner"));

    // 3. Isolated branch ask neither syncs to `goal-3` nor clears parent waits on reply.
    let branch = fork_conversation(
        &st,
        &human("owner"),
        ForkReq { parent_id: "msg-root".into(), title: Some("Side branch".into()), ..Default::default() },
    )
    .unwrap();
    let br_ask = reply_in_store(
        &st,
        &agent("pm-goal-3"),
        ReplyReq {
            thread_id: Some(branch.branch.id.clone()),
            body: "Branch-only question?".into(),
            waiting_on: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!st.node_get("goal-3").unwrap().unwrap().has_tag("waiting:human:owner"));

    // 4. PM posts decision ask with `waiting_on: ["human:owner", "human:alice"]` -> syncs strictly
    //    to `goal-3` (not `goal-9` or `task-peel`), flips `goal-3` to `waiting_on_human`, and
    //    emits paired `wait.opened` without double-waking the human.
    let before_ask = st.head_seq().unwrap();
    let out = invoke_reply(
        &pm_ctx,
        json!({
            "thread_id": "msg-root",
            "node_id": "msg-root",
            "body": ask_q,
            "waiting_on": ["human:owner", "human:alice"],
        }),
    )
    .await
    .expect("tagged decision ask succeeds");
    let ask_val: Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
    let ask_id = ask_val["message"]["id"].as_str().unwrap().to_string();
    let g3 = st.node_get("goal-3").unwrap().unwrap();
    assert!(g3.has_tag("waiting:human:owner"));
    assert!(g3.has_tag("waiting:human:alice"));
    assert!(g3.has_tag("waiting:external:app-store"));
    assert!(g3.has_tag("status:waiting_on_human"));
    assert!(g3.has_tag("attention:decision"));
    assert_eq!(classify_human_attention(&g3), Some(AttentionReason::Decision));
    assert!(!g3.has_tag("status:active"));
    assert_eq!(g3.body["status"], json!("waiting_on_human"));
    assert_eq!(
        st.edge_list_kind(Some("goal-3"), None, Some(EDGE_KIND_AWAITS)).unwrap().len(),
        2
    );
    assert!(!st.node_get("goal-9").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!st.node_get("task-peel").unwrap().unwrap().has_tag("waiting:human:owner"));

    let ask_evs = st.events_since(before_ask, None).unwrap();
    let opened = events_of(&ask_evs, EVENT_WAIT_OPENED);
    assert_eq!(opened.len(), 4, "2 on reply + 2 synced on goal-3");
    assert!(opened.iter().any(|e| {
        e.target == "goal-3"
            && e.payload["reason"] == json!(WAIT_REASON_THREAD_ASK)
            && e.payload["wake_via_lifecycle"] == json!(true)
            && e.payload["requester"] == json!("agent:pm-goal-3")
    }));
    let ask_wakes = wakes(&ask_evs);
    assert_eq!(
        ask_wakes.iter().filter(|w| w == &&("human:owner".into(), "wait_opened".into())).count(),
        1
    );
    let snap = list_active_waits(&st).unwrap();
    assert!(snap.items.iter().any(|i| i.node_id == ask_id
        && i.thread_id.as_deref() == Some("msg-root")
        && i.channel.as_deref() == Some("main")));
    assert!(snap.items.iter().any(|i| i.node_id == "goal-3"
        && i.linked_message_ids.contains(&"msg-root".into())
        && i.channel.as_deref() == Some("main")
        && i.linked_channels.is_empty()));

    // Non-main channel attribution & multi-channel linked work attribution on ActiveWaitNode.
    st.node_put(
        &agent("pm-goal-3"),
        NodePutReq {
            id: Some("msg-ops-root".into()),
            tags: vec!["message".into(), "channel:imp::ops".into(), "waiting:human:owner".into()],
            body: json!({ "author": "agent:pm-goal-3", "body": "Ops decision?", "channel": "imp::ops" }),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &agent("pm-goal-3"),
        NodePutReq {
            id: Some("msg-ops-reply".into()),
            tags: vec!["message".into(), "waiting:human:owner".into()],
            body: json!({ "author": "agent:pm-goal-3", "body": "Follow-up", "thread_id": "msg-ops-root" }),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &agent("pm-goal-3"),
        NodePutReq {
            id: Some("task-cross-ch".into()),
            tags: vec!["task".into(), "status:in_progress".into(), "waiting:human:owner".into()],
            body: json!({
                "title": "Cross-channel task",
                "status": "in_progress",
                "origin_message_ids": ["msg-root", "msg-ops-reply"]
            }),
            expected_version: None,
        },
    )
    .unwrap();
    let ch_snap = list_active_waits(&st).unwrap();
    let ops_root_item = ch_snap.items.iter().find(|i| i.node_id == "msg-ops-root").unwrap();
    assert_eq!(ops_root_item.channel.as_deref(), Some("imp::ops"));
    let ops_reply_item = ch_snap.items.iter().find(|i| i.node_id == "msg-ops-reply").unwrap();
    assert_eq!(ops_reply_item.thread_id.as_deref(), Some("msg-ops-root"));
    assert_eq!(ops_reply_item.channel.as_deref(), Some("imp::ops"));
    let cross_item = ch_snap.items.iter().find(|i| i.node_id == "task-cross-ch").unwrap();
    assert_eq!(cross_item.linked_channels.get("msg-root").map(String::as_str), Some("main"));
    assert_eq!(cross_item.linked_channels.get("msg-ops-root").map(String::as_str), Some("imp::ops"));
    assert_eq!(cross_item.linked_channels.get("msg-ops-reply").map(String::as_str), Some("imp::ops"));
    // Clean up temporary channel-attribution nodes so downstream assertions see unchanged state.
    for id in ["task-cross-ch", "msg-ops-reply", "msg-ops-root"] {
        st.node_delete(&agent("pm-goal-3"), id, None).unwrap();
    }

    // Follow-up ask while `goal-3` is already waiting does not block.
    invoke_reply(
        &pm_ctx,
        json!({ "thread_id": "msg-root", "node_id": "msg-root", "body": ask_word }),
    )
    .await
    .expect("follow-up while already waiting passes");

    // Isolated-branch human reply clears only the branch-local wait, never parent/goal-3.
    reply_in_store(
        &st,
        &human("owner"),
        ReplyReq {
            thread_id: Some(branch.branch.id.clone()),
            body: "Branch answer.".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!st.node_get(&br_ask.message.id).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(st.node_get("goal-3").unwrap().unwrap().has_tag("waiting:human:owner"));

    // `human:bob` replying (even with spoofed `body.author: human:alice`) cannot clear alice/owner.
    st.node_put(
        &human("bob"),
        NodePutReq {
            id: Some("msg-bob".into()),
            tags: vec!["message".into()],
            body: json!({
                "body": "Chiming in from bob.",
                "author": "human:alice",
                "thread_id": "msg-root",
                "reply_to": "msg-root",
            }),
            expected_version: None,
        },
    )
    .unwrap();
    assert!(st.node_get(&ask_id).unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(st.node_get(&ask_id).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(st.node_get("goal-3").unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(st.node_get("goal-3").unwrap().unwrap().has_tag("waiting:human:owner"));

    // 5. Multi-human wait: add `human:bob`, then `alice` replies via direct `PutNode` targeting
    //    `msg-root` (NOT `ask_id`) with `owner=human:owner, body.author=human:alice`.
    //    Clears owner + alice on child reply and `goal-3`, keeps `bob` and `waiting_on_human`.
    set_waiting_on(
        &st,
        &agent("pm-goal-3"),
        SetWaitingOnReq { node_id: "goal-3".into(), add: vec!["human:bob".into()], ..Default::default() },
    )
    .unwrap();
    let before_reply = st.head_seq().unwrap();
    let reply_res = st
        .commit_as(
            &human("owner"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-alice-reply".into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "body": "Yeah let's do it.",
                        "author": "human:alice",
                        "thread_id": "msg-root",
                        "reply_to": "msg-root",
                        "created_at": 2_000,
                    }),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "msg-alice-reply".into(),
                    dst: Handle::Node("msg-root".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();
    let ask_after = st.node_get(&ask_id).unwrap().unwrap();
    assert!(!ask_after.has_tag("waiting:human:owner"));
    assert!(!ask_after.has_tag("waiting:human:alice"));
    let g3_mid = st.node_get("goal-3").unwrap().unwrap();
    assert!(!g3_mid.has_tag("waiting:human:owner"));
    assert!(!g3_mid.has_tag("waiting:human:alice"));
    assert!(g3_mid.has_tag("waiting:human:bob"));
    assert!(g3_mid.has_tag("waiting:external:app-store"));
    assert_eq!(g3_mid.body["status"], json!("waiting_on_human"));
    assert!(st.node_get("inbox-keep").unwrap().unwrap().has_tag("waiting:human:owner"));
    let rep_evs = st.events_since(before_reply, None).unwrap();
    let resolved = events_of(&rep_evs, EVENT_WAIT_RESOLVED);
    assert_eq!(resolved.len(), 4);
    assert!(resolved.iter().all(|e| {
        e.payload["reason"] == json!(WAIT_REASON_REPLIED)
            && e.payload["requester"] == json!("agent:pm-goal-3")
    }));
    // Idempotent second pass clears nothing.
    let alice_msg = reply_res.nodes.iter().find(|n| n.id == "msg-alice-reply").unwrap();
    assert_eq!(resolve_human_reply_waits_in_store(&st, &human("owner"), alice_msg, &[]).unwrap(), 0);

    // Once `bob` also replies, `goal-3` clears `waiting:human:bob` and returns to `status:active`.
    reply_in_store(
        &st,
        &human("bob"),
        ReplyReq {
            thread_id: Some("msg-root".into()),
            body: "Looks good to me too.".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let g3_done = st.node_get("goal-3").unwrap().unwrap();
    assert!(!g3_done.has_tag("waiting:human:bob"));
    assert!(g3_done.has_tag("waiting:external:app-store"));
    assert!(g3_done.has_tag("status:active"));
    assert!(!g3_done.has_tag("status:waiting_on_human"));
    assert!(!g3_done.tags.iter().any(|t| t.starts_with(ATTENTION_TAG_PREFIX)));
    assert_eq!(classify_human_attention(&g3_done), None);
    assert!(st.edge_list_kind(Some("goal-3"), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());
    assert_eq!(g3_done.body["status"], json!("active"));

    // 6. `transition_legacy_goal_status(WaitingOnHuman)` opens default `waiting:human:owner`,
    //    `version > 1` edit of an older human reply does NOT clear it, and `Shipped` (both via
    //    helper and direct `node_put`) clears waits with `closed`.
    let before_gu = st.head_seq().unwrap();
    let g3_wait = transition_legacy_goal_status(
        &st,
        &agent("pm-goal-3"),
        "goal-3",
        LegacyGoalStatus::WaitingOnHuman,
        None,
    )
    .unwrap();
    assert!(g3_wait.has_tag("waiting:human:owner"));
    assert!(g3_wait.has_tag("status:waiting_on_human"));
    assert!(g3_wait.has_tag("attention:decision"));
    assert!(events_of(&st.events_since(before_gu, None).unwrap(), EVENT_WAIT_OPENED)
        .iter()
        .any(|e| e.target == "goal-3" && e.payload["reason"] == json!(WAIT_REASON_GOAL_WAITING)));

    let edited = st
        .node_put(
            &human("owner"),
            NodePutReq {
                id: Some("msg-alice-reply".into()),
                tags: vec!["message".into()],
                body: json!({
                    "body": "Yeah let's do it. (typo edit)",
                    "author": "human:alice",
                    "thread_id": "msg-root",
                    "reply_to": "msg-root",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(edited.version > 1);
    assert!(st.node_get("goal-3").unwrap().unwrap().has_tag("waiting:human:owner"));

    let before_ship = st.head_seq().unwrap();
    let g3_ship = transition_legacy_goal_status(
        &st,
        &agent("pm-goal-3"),
        "goal-3",
        LegacyGoalStatus::Shipped,
        None,
    )
    .unwrap();
    assert!(!g3_ship.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)));
    assert!(!g3_ship.tags.iter().any(|t| t.starts_with(ATTENTION_TAG_PREFIX)));
    assert!(st.edge_list_kind(Some("goal-3"), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());
    assert!(events_of(&st.events_since(before_ship, None).unwrap(), EVENT_WAIT_RESOLVED)
        .iter()
        .any(|e| e.target == "goal-3" && e.payload["reason"] == json!(WAIT_REASON_CLOSED)));

    // `set_waiting_on` flips legacy `goal-9` to `status:waiting_on_human`, non-privileged agents
    // cannot clear a human-placed wait via `Active`, and direct `status:shipped` clears on commit.
    set_waiting_on(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "goal-9".into(),
            add: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(st.node_get("goal-9").unwrap().unwrap().has_tag("status:waiting_on_human"));
    assert!(matches!(
        transition_legacy_goal_status(
            &st,
            &agent("pm-task-9"),
            "goal-9",
            LegacyGoalStatus::Active,
            None,
        ),
        Err(impromptu_store::CommitError::PermissionDenied(_))
    ));
    let before_g9_ship = st.head_seq().unwrap();
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some("goal-9".into()),
            tags: vec![
                "goal".into(),
                "status:shipped".into(),
                "waiting:human:alice".into(),
                "attention:decision".into(),
            ],
            body: json!({ "title": "Spun-off sibling goal", "status": "shipped" }),
            expected_version: None,
        },
    )
    .unwrap();
    let g9_shipped = st.node_get("goal-9").unwrap().unwrap();
    assert!(!g9_shipped.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)));
    assert!(!g9_shipped.tags.iter().any(|t| t.starts_with(ATTENTION_TAG_PREFIX)));
    assert!(events_of(&st.events_since(before_g9_ship, None).unwrap(), EVENT_WAIT_RESOLVED)
        .iter()
        .any(|e| e.target == "goal-9" && e.payload["reason"] == json!(WAIT_REASON_CLOSED)));

    // 7. Single-task thread sync keeps `task.status` orthogonal, preserves an explicit
    //    `attention:*` tag on synced `wait.opened`, and clears on human reply.
    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("msg-single".into()),
            tags: vec!["message".into()],
            body: json!({ "body": "Fix the config flag." }),
            expected_version: None,
        },
    )
    .unwrap();
    create_task_in_store(
        &st,
        &agent("lead"),
        TaskCreateReq {
            id: Some("task-single".into()),
            title: "Fix config flag".into(),
            status: Some(TaskStatus::InProgress),
            origin_message_id: Some("msg-single".into()),
            ..Default::default()
        },
    )
    .unwrap();
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "task-single".into(),
            add: vec!["human:bob".into()],
            attention_reason: Some(AttentionReason::Review),
            ..Default::default()
        },
    )
    .unwrap();
    let before_single = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &agent("lead"),
        ReplyReq {
            thread_id: Some("msg-single".into()),
            body: "Keep the old flag name?".into(),
            waiting_on: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let ts = st.node_get("task-single").unwrap().unwrap();
    assert!(ts.has_tag("waiting:human:alice"));
    assert!(ts.has_tag("status:in_progress"));
    assert!(ts.has_tag("attention:review"));
    assert!(events_of(&st.events_since(before_single, None).unwrap(), EVENT_WAIT_OPENED)
        .iter()
        .any(|e| {
            e.target == "task-single"
                && e.payload["wait_target"] == json!("human:alice")
                && e.payload["attention_reason"] == json!("review")
        }));
    reply_in_store(
        &st,
        &human("alice"),
        ReplyReq { thread_id: Some("msg-single".into()), body: "Drop it.".into(), ..Default::default() },
    )
    .unwrap();
    let ts_after = st.node_get("task-single").unwrap().unwrap();
    assert!(!ts_after.has_tag("waiting:human:alice"));
    assert!(ts_after.has_tag("waiting:human:bob"));
    assert!(ts_after.has_tag("status:in_progress"));
    // Canonical `task_update` preserves remaining waits across metadata edits and clears on `done`.
    let tcfg = TasksConfig::default();
    update_task_in_store(
        &st,
        &agent("lead"),
        &tcfg,
        TaskUpdateReq {
            task_id: "task-single".into(),
            summary: Some("Dropping old flag".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(st.node_get("task-single").unwrap().unwrap().has_tag("waiting:human:bob"));
    register_agent(&st, "rev-single", &["reviewer"]);
    task_review(
        &st,
        &agent("rev-single"),
        TaskReviewReq {
            task_id: "task-single".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert!(st.node_get("task-single").unwrap().unwrap().has_tag("waiting:human:bob"));
    let before_single_done = st.head_seq().unwrap();
    update_task_in_store(
        &st,
        &agent("lead"),
        &tcfg,
        TaskUpdateReq {
            task_id: "task-single".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    let ts_done = st.node_get("task-single").unwrap().unwrap();
    assert!(!ts_done.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)));
    assert!(!ts_done.tags.iter().any(|t| t.starts_with(ATTENTION_TAG_PREFIX)));
    assert!(events_of(&st.events_since(before_single_done, None).unwrap(), EVENT_WAIT_RESOLVED)
        .iter()
        .any(|e| {
            e.target == "task-single"
                && e.payload["wait_target"] == json!("human:bob")
                && e.payload["reason"] == json!(WAIT_REASON_CLOSED)
        }));
}

#[test]
fn waiting_message_asks_prefers_latest_thread_reply_and_reconcile_declares_nodes_read() {
    use impromptu_core::Plugin;
    use impromptu_store::Node;
    use impromptu_swarm::{WaitTargetView, WaitingMessageAsks, BRANCH_TAG};
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    let alice = WaitTarget::parse("human:alice").unwrap();
    let mk_msg = |id: &str, body: &str, tags: Vec<String>, updated_at: i64| Node {
        id: id.to_string(),
        tags,
        owner: "agent:pm-goal-3".to_string(),
        body: json!({ "body": body, "thread_id": "msg-root" }),
        version: 1,
        updated_at,
        deleted: false,
    };
    let mut aux = BTreeMap::new();
    aux.insert("m-old".into(), mk_msg("m-old", "Earlier question?", vec!["message".into()], 1_000));
    aux.insert("m-new".into(), mk_msg("m-new", "Latest question?", vec!["message".into()], 2_000));
    aux.insert(
        "m-branch".into(),
        mk_msg("m-branch", "Branch question?", vec!["message".into(), BRANCH_TAG.into()], 3_000),
    );
    let mut waits = HashMap::new();
    waits.insert("m-old".into(), vec![WaitTargetView::from_target(alice.clone(), Some(1_000))]);
    waits.insert("m-new".into(), vec![WaitTargetView::from_target(alice.clone(), Some(2_000))]);
    waits.insert("m-branch".into(), vec![WaitTargetView::from_target(alice.clone(), Some(3_000))]);
    let goal = Node {
        id: "goal-3".into(),
        tags: vec!["goal".into()],
        owner: "agent:lead".into(),
        body: json!({ "origin_thread_id": "msg-root" }),
        version: 1,
        updated_at: 1_000,
        deleted: false,
    };
    for order in [["m-old", "m-new", "m-branch"], ["m-branch", "m-new", "m-old"]] {
        let ids: Vec<String> = order.into_iter().map(str::to_string).collect();
        let asks = WaitingMessageAsks::collect(
            &ids,
            &aux,
            &waits,
            &BTreeMap::new(),
            &BTreeSet::new(),
            |w| w.wait_target == alice,
        );
        assert_eq!(asks.thread_question_for(&goal).as_deref(), Some("Latest question?"));
    }

    let mut ctx = Context::default();
    let swarm = Swarm { disabled: vec!["wake_router".into()], ..Swarm::default() };
    Plugin::register(&swarm, &mut ctx).unwrap();
    let hook = ctx.funcs.iter().find(|f| f.name == "swarm.waiting_reconcile").unwrap();
    assert!(hook.meta["description"].as_str().is_some_and(|d| d.contains("human thread replies")));
    assert_eq!(hook.meta["requires"], json!(["store"]));
    let reads: BTreeSet<&str> = hook.meta["state_keys"]["reads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in ["node:*", "nodes?*", "edges?*", "tag_entries:*"] {
        assert!(reads.contains(expected), "missing {expected} in {reads:?}");
    }
}

#[test]
fn diff_mode_chat_wake_isolation_origin_and_wait_target_reconciliation() {
    use impromptu_store::{CommitOp, Handle, STORE_PRINCIPAL};
    use impromptu_swarm::{
        apply_diff_wait_event, classify_human_attention, is_chat_message_node,
        is_excluded_chat_post_node, is_non_post_node, is_valid_origin_message,
        origin_messages_for, query_conversation, resolve_origin_message,
        swarm_protected_writes_rules, AttentionReason, ConversationQuery, DIFF_COMMENT_TAG,
        DIFF_REVIEW_TAG, EDGE_KIND_AWAITS, EDGE_KIND_DERIVED_FROM, EVENT_DIFF_COMMENT_ADDRESSED,
        EVENT_DIFF_COMMENT_DISPATCHED, EVENT_DIFF_COMMENT_PUBLISHED, EVENT_DIFF_COMMENT_REOPENED,
        EVENT_DIFF_COMMENT_REPLIED, EVENT_DIFF_COMMENT_RESOLVED, EVENT_DIFF_REVIEW_SYNCED,
    };

    // 1. `diff:` and `change:` are mutable in `swarm_protected_writes_rules` & `configure_swarm_store`.
    let rules = swarm_protected_writes_rules();
    for prefix in ["diff:", "change:"] {
        assert!(rules.mutable_tag_prefixes.iter().any(|p| p == prefix), "missing {prefix}");
        assert!(
            rules.store_mutable_tag_prefixes.iter().any(|p| p == prefix),
            "missing store {prefix}"
        );
    }

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm {
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Swarm::default()
    })
    .unwrap();
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "worker2", &["worker"]);
    register_human(&st, "alice");
    let store_caller = Caller::raw(STORE_PRINCIPAL);

    // 2. `diff_comment` and `diff_review` stay out of Omni-Chat and never trigger human_post or
    //    prose @mention wakes (even when authored by a human or carrying a stray `message` tag).
    let before = st.head_seq().unwrap();
    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("dcmt-1".into()),
            tags: vec![
                DIFF_COMMENT_TAG.into(),
                "change:extrev:abc".into(),
                "diff:kind:question".into(),
                "diff:publish:local_only".into(),
                "channel:main".into(),
                "status:open".into(),
            ],
            body: json!({
                "change_key": "extrev:abc",
                "status": "open",
                "body": "Hey @lead @worker1 check this edge case",
                "author": { "id": "alice", "display_name": "Alice", "principal": "human:alice" },
            }),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("dcmt-stray-msg".into()),
            tags: vec![
                DIFF_COMMENT_TAG.into(),
                "message".into(),
                "channel:main".into(),
                "status:open".into(),
            ],
            body: json!({ "body": "Should never leak into Omni-Chat" }),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &store_caller,
        NodePutReq {
            id: Some("drev:extrev:abc".into()),
            tags: vec![
                DIFF_REVIEW_TAG.into(),
                "change:extrev:abc".into(),
                "diff:provider:extrev".into(),
                "diff:role:incoming".into(),
                "channel:main".into(),
                "status:open".into(),
            ],
            body: json!({
                "change_key": "extrev:abc",
                "review": { "change_ref": "review:extrev:42", "provider": "extrev", "latest_rev": "r1" },
                "synced_at_ms": 1_000,
            }),
            expected_version: None,
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert!(wakes(&evs).is_empty(), "diff nodes must not trigger human_post/mention wakes: {evs:?}");

    for id in ["dcmt-1", "dcmt-stray-msg", "drev:extrev:abc"] {
        let n = st.node_get(id).unwrap().unwrap();
        assert!(!is_chat_message_node(&n), "{id} must not be a chat message");
        assert!(is_excluded_chat_post_node(&n), "{id} must be excluded from chat posts");
        assert!(is_non_post_node(&n), "{id} must be a non-post node");
    }

    let conv = query_conversation(&st, ConversationQuery::default()).unwrap();
    assert!(conv.is_empty(), "Omni-Chat must exclude diff_comment/diff_review: {conv:?}");

    // `diff:` and `change:` tags written by a human can be rotated by an agent via ProtectedWrites.
    st.commit_as(
        &agent("worker1"),
        &[],
        &[
            CommitOp::RemoveTags {
                id: "dcmt-1".into(),
                tags: vec!["diff:publish:local_only".into(), "change:extrev:abc".into()],
                actor: "agent:worker1".into(),
            },
            CommitOp::AddTags {
                id: "dcmt-1".into(),
                tags: vec!["diff:publish:local_draft".into(), "change:extrev:def".into()],
                actor: "agent:worker1".into(),
            },
        ],
    )
    .expect("diff: and change: must be mutable tag prefixes");

    // 3. `resolve_origin_message` accepts `diff_comment` (rejects `diff_review`) and
    //    `origin_messages_for` reads structured `CommentAuthor` + `parent_id`.
    let resolved_origin = resolve_origin_message(&st, "node:dcmt-1").unwrap();
    assert_eq!(resolved_origin.id, "dcmt-1");
    assert!(is_valid_origin_message(&resolved_origin));
    assert!(resolve_origin_message(&st, "drev:extrev:abc").is_err());
    st.commit_as(
        &human("alice"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("t-from-diff".into()),
                tags: vec!["task".into(), "status:todo".into()],
                owner: "human:alice".into(),
                body: json!({ "title": "Fix comment", "status": "todo" }),
            },
            CommitOp::PutEdge {
                actor: "human:alice".into(),
                src: "t-from-diff".into(),
                dst: Handle::Node("dcmt-1".into()),
                kind: Some(EDGE_KIND_DERIVED_FROM.into()),
            },
        ],
    )
    .unwrap();
    let t_node = st.node_get("t-from-diff").unwrap().unwrap();
    let origins = origin_messages_for(&st, &t_node).unwrap();
    assert_eq!(origins.len(), 1);
    assert_eq!(origins[0].message_id, "dcmt-1");
    assert_eq!(origins[0].author.as_deref(), Some("human:alice"));
    assert!(!origins[0].deleted);

    // 4. `diff.review.synced` with `External` target sets `waiting:external:*`, zero `awaits` edge,
    //    zero `attention:*`, and ZERO wakes on open or close.
    let before = st.head_seq().unwrap();
    st.emit_event(
        &store_caller,
        EVENT_DIFF_REVIEW_SYNCED,
        "node:drev:extrev:abc",
        Some(json!({
            "review_id": "drev:extrev:abc",
            "status": "open",
            "await_targets": ["external:extrev/user/bob"],
            "await_reason": "attention_set",
            "clear_awaits": false,
        })),
    )
    .unwrap();
    let rev = st.node_get("drev:extrev:abc").unwrap().unwrap();
    assert!(rev.has_tag("waiting:external:extrev/user/bob"), "tags={:?}", rev.tags);
    assert_eq!(classify_human_attention(&rev), None);
    assert!(st
        .edge_list_kind(Some("drev:extrev:abc"), None, Some(EDGE_KIND_AWAITS))
        .unwrap()
        .is_empty());
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(events_of(&evs, EVENT_WAIT_OPENED).len(), 1);
    assert!(wakes(&evs).is_empty(), "External wait must never wake: {evs:?}");

    // Collaborative store-owned `diff_review` allows direct `set_waiting_on` by an agent.
    let direct = set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "drev:extrev:abc".into(),
            add: vec!["external:extrev/bot/ci".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(direct.waiting_on.contains(&"external:extrev/bot/ci".to_string()));

    // Closing `diff_review` clears all waits (still zero wakes for External targets).
    let before = st.head_seq().unwrap();
    st.commit_as(
        &store_caller,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "drev:extrev:abc".into(),
                tags: vec!["status:open".into()],
                actor: STORE_PRINCIPAL.into(),
            },
            CommitOp::AddTags {
                id: "drev:extrev:abc".into(),
                tags: vec!["status:closed".into()],
                actor: STORE_PRINCIPAL.into(),
            },
            CommitOp::EmitEvent {
                kind: EVENT_DIFF_REVIEW_SYNCED.into(),
                actor: STORE_PRINCIPAL.into(),
                target: "node:drev:extrev:abc".into(),
                payload: json!({
                    "review_id": "drev:extrev:abc",
                    "status": "closed",
                    "await_targets": ["human:alice"],
                    "clear_awaits": true,
                }),
            },
        ],
    )
    .unwrap();
    let rev_closed = st.node_get("drev:extrev:abc").unwrap().unwrap();
    assert!(
        !rev_closed.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)),
        "closed diff_review must clear waits: {:?}",
        rev_closed.tags
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(events_of(&evs, EVENT_WAIT_RESOLVED).len(), 2);
    assert!(
        wakes(&evs).is_empty(),
        "closing External waits on diff_review must not wake: {:?}",
        wakes(&evs)
    );

    // 5. `diff.comment.*` lifecycle: published -> replied -> spoof blocked -> dispatched ->
    //    addressed -> resolved -> reopened, plus `apply_diff_wait_event` rejecting invalid targets.
    let before = st.head_seq().unwrap();
    st.emit_event(
        &human("alice"),
        EVENT_DIFF_COMMENT_PUBLISHED,
        "node:dcmt-1",
        Some(json!({
            "comment_id": "dcmt-1",
            "await_targets": ["agent:worker1", "external:extrev/bob"],
        })),
    )
    .unwrap();
    let c1 = st.node_get("dcmt-1").unwrap().unwrap();
    assert!(c1.has_tag("waiting:agent:worker1"));
    assert!(c1.has_tag("waiting:external:extrev/bob"));
    let awaits = st.edge_list_kind(Some("dcmt-1"), None, Some(EDGE_KIND_AWAITS)).unwrap();
    assert_eq!(awaits.len(), 1);
    assert_eq!(awaits[0].dst, "agent:worker1");
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(wakes(&evs), vec![("agent:worker1".into(), "wait_opened".into())]);

    // Targeted `worker1` clears its own wait and delegates to `human:alice`; privileged external
    // wait remains intact; unrelated `worker2` cannot spoof-clear `human:alice` or spoof-resolve.
    st.emit_event(
        &agent("worker1"),
        EVENT_DIFF_COMMENT_REPLIED,
        "node:dcmt-1",
        Some(json!({
            "comment_id": "dcmt-1",
            "await_targets": ["human:alice"],
        })),
    )
    .unwrap();
    let c1 = st.node_get("dcmt-1").unwrap().unwrap();
    assert!(!c1.has_tag("waiting:agent:worker1"));
    assert!(c1.has_tag("waiting:human:alice"));
    assert!(c1.has_tag("waiting:external:extrev/bob"));
    assert_eq!(classify_human_attention(&c1), Some(AttentionReason::Review));

    st.emit_event(
        &agent("worker2"),
        EVENT_DIFF_COMMENT_RESOLVED,
        "node:dcmt-1",
        Some(json!({ "comment_id": "dcmt-1", "status": "resolved", "await_targets": [] })),
    )
    .unwrap();
    assert!(st.node_get("dcmt-1").unwrap().unwrap().has_tag("waiting:human:alice"));

    // Human dispatch clears comment waits while task runs (and targets `comment_id`, not `task_id`).
    st.emit_event(
        &human("alice"),
        EVENT_DIFF_COMMENT_DISPATCHED,
        "node:dcmt-1",
        Some(json!({
            "comment_id": "dcmt-1",
            "task_id": "t-from-diff",
            "await_targets": [],
        })),
    )
    .unwrap();
    let c1 = st.node_get("dcmt-1").unwrap().unwrap();
    assert!(!c1.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)));
    assert_eq!(classify_human_attention(&c1), None);

    // Addressed -> sets `waiting:human:alice` with `attention:review`.
    st.emit_event(
        &agent("worker1"),
        EVENT_DIFF_COMMENT_ADDRESSED,
        "node:dcmt-1",
        Some(json!({
            "comment_id": "dcmt-1",
            "await_targets": ["human:alice"],
        })),
    )
    .unwrap();
    let c1 = st.node_get("dcmt-1").unwrap().unwrap();
    assert!(c1.has_tag("waiting:human:alice"));
    assert_eq!(classify_human_attention(&c1), Some(AttentionReason::Review));

    // Resolving `diff_comment` (`status:resolved`) auto-clears waits + `awaits` edges.
    let before = st.head_seq().unwrap();
    st.commit_as(
        &human("alice"),
        &[],
        &[
            CommitOp::RemoveTags {
                id: "dcmt-1".into(),
                tags: vec!["status:open".into()],
                actor: "human:alice".into(),
            },
            CommitOp::AddTags {
                id: "dcmt-1".into(),
                tags: vec!["status:resolved".into()],
                actor: "human:alice".into(),
            },
            CommitOp::PatchNode {
                id: "dcmt-1".into(),
                patch: json!({ "status": "resolved" }),
                actor: "human:alice".into(),
            },
            CommitOp::EmitEvent {
                kind: EVENT_DIFF_COMMENT_RESOLVED.into(),
                actor: "human:alice".into(),
                target: "node:dcmt-1".into(),
                payload: json!({
                    "comment_id": "dcmt-1",
                    "status": "resolved",
                    "await_targets": [],
                }),
            },
        ],
    )
    .unwrap();
    let c1 = st.node_get("dcmt-1").unwrap().unwrap();
    assert!(!c1.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)));
    assert!(st.edge_list_kind(Some("dcmt-1"), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());
    let evs = st.events_since(before, None).unwrap();
    let res_evs = events_of(&evs, EVENT_WAIT_RESOLVED);
    assert_eq!(res_evs.len(), 1);
    assert_eq!(res_evs[0].payload["reason"], json!("resolved"));

    // Adding waits to a resolved `diff_comment` is rejected until reopened.
    assert!(set_waiting_on(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "dcmt-1".into(),
            add: vec!["agent:worker1".into()],
            ..Default::default()
        },
    )
    .is_err());

    st.commit_as(
        &human("alice"),
        &[],
        &[
            CommitOp::RemoveTags {
                id: "dcmt-1".into(),
                tags: vec!["status:resolved".into()],
                actor: "human:alice".into(),
            },
            CommitOp::AddTags {
                id: "dcmt-1".into(),
                tags: vec!["status:open".into()],
                actor: "human:alice".into(),
            },
            CommitOp::PatchNode {
                id: "dcmt-1".into(),
                patch: json!({ "status": "open" }),
                actor: "human:alice".into(),
            },
        ],
    )
    .unwrap();
    let bad_ev = StoreEvent {
        seq: 0,
        kind: EVENT_DIFF_COMMENT_REOPENED.into(),
        actor: "human:alice".into(),
        target: "node:dcmt-1".into(),
        payload: json!({ "comment_id": "dcmt-1", "await_targets": ["external:bad:colon"] }),
        created_at: 0,
        client_op_id: None,
    };
    assert!(apply_diff_wait_event(&st, &human("alice"), &bad_ev).is_err());
    let ok_ev = StoreEvent {
        payload: json!({ "comment_id": "dcmt-1", "await_targets": ["role:worker"] }),
        ..bad_ev
    };
    let applied = apply_diff_wait_event(&st, &human("alice"), &ok_ev).unwrap().unwrap();
    assert_eq!(applied.waiting_on, vec!["role:worker"]);
}

#[test]
fn task_reviewed_spoof_fails_closed_and_standalone_tasks_emits_no_wait_mutations() {
    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "rev1", &["reviewer"]);
    register_human(&st, "alice");

    let created = create_task_in_store(
        &st,
        &agent("worker1"),
        TaskCreateReq {
            title: "Spoof-guarded review".into(),
            owner: Some("agent:worker1".into()),
            status: Some(TaskStatus::InReview),
            required_approvals: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id;
    set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: tid.clone(),
            add: vec!["agent:rev1".into(), "human:alice".into(), "role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // Non-privileged agent cannot mutate waits via spoofed `task.reviewed` without a verdict edge.
    let before = st.head_seq().unwrap();
    for payload in [
        json!({ "task_id": tid, "reviewer": "human:alice", "verdict": "approve", "quorum_met": true }),
        json!({ "task_id": tid, "verdict": "changes" }),
        json!({ "task_id": tid }),
    ] {
        st.emit_event(&agent("rev1"), impromptu_tasks::EVENT_TASK_REVIEWED, &tid, Some(payload))
            .unwrap();
    }
    let untouched = st.node_get(&tid).unwrap().unwrap();
    assert!(untouched.has_tag("waiting:agent:rev1"));
    assert!(untouched.has_tag("waiting:human:alice"));
    assert!(untouched.has_tag("waiting:role:reviewer"));
    assert!(!untouched.has_tag("waiting:agent:worker1"));
    let evs = st.events_since(before, None).unwrap();
    assert!(events_of(&evs, EVENT_WAIT_RESOLVED).is_empty());
    assert!(events_of(&evs, EVENT_WAIT_OPENED).is_empty());

    // After a real 1/2 approve edge, `rev1` still cannot spoof `quorum_met: true` while `in_review`
    // or impersonate `human:alice` to clear remaining group/human waits.
    let r1 = task_review(
        &st,
        &agent("rev1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("1/2".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r1.task.status, TaskStatus::InReview);
    assert!(!r1.node.has_tag("waiting:agent:rev1"));
    st.emit_event(
        &agent("rev1"),
        impromptu_tasks::EVENT_TASK_REVIEWED,
        &tid,
        Some(json!({ "task_id": tid, "reviewer": "human:alice", "verdict": "approve", "quorum_met": true })),
    )
    .unwrap();
    let still_open = st.node_get(&tid).unwrap().unwrap();
    assert!(still_open.has_tag("waiting:role:reviewer"));
    assert!(still_open.has_tag("waiting:human:alice"));

    // Standalone `packages/tasks` (no `Swarm` hooks) emits `task.reviewed` and leaves `waiting:*`
    // untouched with zero `wait.{opened,resolved}` events.
    let raw = in_memory_store();
    raw.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    raw.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    let solo = create_task_in_store(
        &raw,
        &agent("worker1"),
        TaskCreateReq {
            title: "Standalone review".into(),
            owner: Some("agent:worker1".into()),
            status: Some(TaskStatus::InReview),
            tags: vec!["waiting:agent:rev1".into(), "waiting:role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let raw_before = raw.head_seq().unwrap();
    let solo_rev = task_review(
        &raw,
        &agent("rev1"),
        TaskReviewReq {
            task_id: solo.task.id.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("needs fix".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(solo_rev.task.status, TaskStatus::InProgress);
    assert!(solo_rev.node.has_tag("waiting:agent:rev1"));
    assert!(solo_rev.node.has_tag("waiting:role:reviewer"));
    assert!(!solo_rev.node.has_tag("waiting:agent:worker1"));
    let raw_evs = raw.events_since(raw_before, None).unwrap();
    assert_eq!(events_of(&raw_evs, impromptu_tasks::EVENT_TASK_REVIEWED).len(), 1);
    assert!(events_of(&raw_evs, EVENT_WAIT_RESOLVED).is_empty());
    assert!(events_of(&raw_evs, EVENT_WAIT_OPENED).is_empty());
}

#[test]
fn typed_tags_only_attention_ignores_freeform_stalled_escalated_and_needs_decision() {
    use impromptu_swarm::{
        classify_human_attention, infer_default_human_attention, node_is_stalled, AttentionReason,
    };

    let make_node = |id: &str, tags: &[&str], body: Value| impromptu_store::Node {
        id: id.into(),
        version: 1,
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: "agent:worker1".into(),
        body,
        updated_at: 1,
        deleted: false,
    };

    // Freeform `stalled`, `escalated`, and `needs_decision` never override AttentionReason.
    let msg_free = make_node(
        "m-free",
        &["message", "waiting:human:alice", "stalled", "escalated", "needs_decision"],
        json!({ "body": "FYI" }),
    );
    assert!(!node_is_stalled(&msg_free));
    assert_eq!(infer_default_human_attention(&msg_free), AttentionReason::Triage);
    assert_eq!(classify_human_attention(&msg_free), Some(AttentionReason::Triage));

    let review_free = make_node(
        "t-rev-free",
        &[
            "task",
            "status:in_review",
            "waiting:human:alice",
            "stalled",
            "escalated",
            "needs_decision",
        ],
        json!({ "status": "in_review", "reviewers": ["human:alice"] }),
    );
    assert!(!node_is_stalled(&review_free));
    assert_eq!(classify_human_attention(&review_free), Some(AttentionReason::Review));

    let agent_wait_free = make_node(
        "t-agent-free",
        &["task", "status:in_review", "waiting:role:reviewer", "stalled", "escalated"],
        json!({ "status": "in_review" }),
    );
    assert!(!node_is_stalled(&agent_wait_free));
    assert_eq!(classify_human_attention(&agent_wait_free), None);

    // Typed stalled tags and typed body fields still classify as Stalled.
    for (id, tags, body) in [
        ("s-attn", &["message", "waiting:human:alice", "attention:stalled"][..], json!({})),
        ("s-status", &["task", "status:stalled", "waiting:role:reviewer"][..], json!({})),
        ("s-body", &["message", "waiting:human:alice"][..], json!({ "stalled": true })),
        ("s-esc", &["message", "waiting:human:alice"][..], json!({ "escalation": true })),
    ] {
        let n = make_node(id, tags, body);
        assert!(node_is_stalled(&n), "case {id}");
        assert_eq!(classify_human_attention(&n), Some(AttentionReason::Stalled), "case {id}");
    }

    // Typed decision tags, `decision` node-kind, and typed body fields still classify as Decision.
    for (id, tags, body) in [
        ("d-attn", &["message", "waiting:human:alice", "attention:decision"][..], json!({})),
        (
            "d-status",
            &["task", "status:in_review", "status:needs_decision", "waiting:human:alice"][..],
            json!({ "reviewers": ["human:alice"] }),
        ),
        ("d-kind", &["decision", "waiting:human:alice"][..], json!({})),
        ("d-body-nd", &["message", "waiting:human:alice"][..], json!({ "needs_decision": true })),
        ("d-body-obj", &["message", "waiting:human:alice"][..], json!({ "decision": { "q": "a?" } })),
    ] {
        let n = make_node(id, tags, body);
        assert_eq!(classify_human_attention(&n), Some(AttentionReason::Decision), "case {id}");
    }
}

#[test]
fn multi_user_m01_partial_wait_clearing_and_initiator_scoped_fallbacks() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::waiting::{
        waiting_human_tags_for_handles_with_fallback, MULTI_USER_FALLBACK_WAIT_TAG,
    };
    use impromptu_swarm::{
        collect_waiting_tags, reply_in_store, transition_legacy_goal_status, LegacyGoalStatus,
        ReplyReq,
    };
    use std::collections::BTreeSet;

    // 1. Parameterized `waiting_human_tags_for_handles_with_fallback`:
    //    explicit human -> initiator fallback -> MultiUser `waiting:role:owner` / SingleUser `waiting:human:owner`.
    assert_eq!(
        waiting_human_tags_for_handles_with_fallback(&["role:human".into()], Some("human:bob"), true),
        BTreeSet::from(["waiting:human:bob".to_string()])
    );
    assert_eq!(
        waiting_human_tags_for_handles_with_fallback(&["role:human".into()], None, true),
        BTreeSet::from([MULTI_USER_FALLBACK_WAIT_TAG.to_string()])
    );
    assert_eq!(
        waiting_human_tags_for_handles_with_fallback(&["role:human".into()], Some("human:owner"), true),
        BTreeSet::from([MULTI_USER_FALLBACK_WAIT_TAG.to_string()])
    );
    assert_eq!(
        waiting_human_tags_for_handles_with_fallback(&["role:human".into()], None, false),
        BTreeSet::from(["waiting:human:owner".to_string()])
    );

    // 2. Multi-user Store (alice + bob, no human:owner):
    //    - partial wait clearing: Alice replying clears ONLY `waiting:human:alice` on both thread
    //      and synced task, leaving `waiting:human:bob` open until Bob replies.
    //    - task.needs_decision without explicit handles resolves initiating human or `role:owner`,
    //      never `waiting:human:owner`.
    let st = setup_store(in_memory_store());
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_human(&st, "alice");
    register_human(&st, "bob");
    register_agent(&st, "lead", &["lead"]);

    let root = st
        .node_put(
            &human("bob"),
            NodePutReq {
                id: Some("msg-mu-root".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "Review rollout?", "author": "human:bob", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some("task-mu-shared".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            body: json!({
                "title": "Shared multi-human decision",
                "status": "in_progress",
                "origin_thread_id": root.id,
            }),
            expected_version: None,
        },
    )
    .unwrap();

    let ask = reply_in_store(
        &st,
        &agent("lead"),
        ReplyReq {
            body: "Need sign-off from both Alice and Bob.".into(),
            thread_id: Some(root.id.clone()),
            node_id: Some(root.id.clone()),
            waiting_on: vec!["human:alice".into(), "human:bob".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        collect_waiting_tags(&st.node_get(&ask.message.id).unwrap().unwrap().tags),
        BTreeSet::from(["waiting:human:alice".into(), "waiting:human:bob".into()])
    );
    assert_eq!(
        collect_waiting_tags(&st.node_get("task-mu-shared").unwrap().unwrap().tags),
        BTreeSet::from(["waiting:human:alice".into(), "waiting:human:bob".into()])
    );

    // Alice replies: strictly `waiting:human:alice` clears; `waiting:human:bob` remains on both.
    let before_alice = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &human("alice"),
        ReplyReq {
            body: "Approved from my side.".into(),
            thread_id: Some(root.id.clone()),
            node_id: Some(root.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        collect_waiting_tags(&st.node_get(&ask.message.id).unwrap().unwrap().tags),
        BTreeSet::from(["waiting:human:bob".into()])
    );
    assert_eq!(
        collect_waiting_tags(&st.node_get("task-mu-shared").unwrap().unwrap().tags),
        BTreeSet::from(["waiting:human:bob".into()])
    );
    let alice_evs = st.events_since(before_alice, None).unwrap();
    let alice_resolved = events_of(&alice_evs, EVENT_WAIT_RESOLVED);
    assert_eq!(alice_resolved.len(), 2, "expected message + task wait.resolved: {alice_resolved:?}");
    assert!(
        alice_resolved.iter().all(|e| e.payload["wait_target"] == json!("human:alice")),
        "unexpected wait.resolved events: {alice_resolved:?}"
    );

    // Bob replies: now `waiting:human:bob` clears on both thread and synced task.
    reply_in_store(
        &st,
        &human("bob"),
        ReplyReq {
            body: "LGTM as well.".into(),
            thread_id: Some(root.id.clone()),
            node_id: Some(root.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(collect_waiting_tags(&st.node_get(&ask.message.id).unwrap().unwrap().tags).is_empty());
    assert!(collect_waiting_tags(&st.node_get("task-mu-shared").unwrap().unwrap().tags).is_empty());

    st.seed_owner("human:alice").unwrap();
    st.seed_owner("human:bob").unwrap();
    // Store-wide decision with no initiating human on MultiUser store opens `waiting:role:owner`,
    // never `waiting:human:owner`.
    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("task-mu-storewide".into()),
                tags: vec!["task".into(), "status:needs_decision".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "title": "Store-wide policy decision",
                    "status": "needs_decision",
                    "decision": { "id": "dec-sw", "question": "Rotate keys?" }
                }),
            },
            CommitOp::EmitEvent {
                kind: "task.needs_decision".into(),
                actor: "agent:lead".into(),
                target: "task-mu-storewide".into(),
                payload: json!({ "task_id": "task-mu-storewide", "decision_id": "dec-sw" }),
            },
        ],
    )
    .unwrap();
    let sw = st.node_get("task-mu-storewide").unwrap().unwrap();
    assert!(sw.has_tag(MULTI_USER_FALLBACK_WAIT_TAG), "tags={:?}", sw.tags);
    assert!(!sw.has_tag("waiting:human:owner"), "tags={:?}", sw.tags);

    // Goal transition without origin on MultiUser store also opens `waiting:role:owner`.
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some("goal-mu-none".into()),
            tags: vec!["goal".into(), "status:active".into()],
            body: json!({ "title": "Orphan goal", "status": "active" }),
            expected_version: None,
        },
    )
    .unwrap();
    let g = transition_legacy_goal_status(&st, &agent("lead"), "goal-mu-none", LegacyGoalStatus::WaitingOnHuman, None).unwrap();
    assert!(g.has_tag(MULTI_USER_FALLBACK_WAIT_TAG), "tags={:?}", g.tags);
    assert!(!g.has_tag("waiting:human:owner"), "tags={:?}", g.tags);

    // Bare agent IDs in `assigned_to`/`to` are never coerced to `waiting:human:*`; explicit
    // `human:bob` is chosen, and bare-only falls back to `waiting:role:owner`.
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some("goal-mu-bare".into()),
            tags: vec!["goal".into(), "status:active".into()],
            body: json!({
                "title": "Bare agent goal",
                "status": "active",
                "assigned_to": "worker1",
                "to": ["lead"],
            }),
            expected_version: None,
        },
    )
    .unwrap();
    let gb = transition_legacy_goal_status(&st, &agent("lead"), "goal-mu-bare", LegacyGoalStatus::WaitingOnHuman, None).unwrap();
    assert!(gb.has_tag(MULTI_USER_FALLBACK_WAIT_TAG), "tags={:?}", gb.tags);
    assert!(!gb.has_tag("waiting:human:lead") && !gb.has_tag("waiting:human:worker1"), "tags={:?}", gb.tags);

    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some("goal-mu-bob".into()),
            tags: vec!["goal".into(), "status:active".into()],
            body: json!({
                "title": "Bob goal",
                "status": "active",
                "to": ["lead", "human:owner", "human:bob"],
            }),
            expected_version: None,
        },
    )
    .unwrap();
    let gbob = transition_legacy_goal_status(&st, &agent("lead"), "goal-mu-bob", LegacyGoalStatus::WaitingOnHuman, None).unwrap();
    assert!(gbob.has_tag("waiting:human:bob"), "tags={:?}", gbob.tags);
    assert!(!gbob.has_tag("waiting:human:owner"), "tags={:?}", gbob.tags);

    // Initiator-scoped `task.needs_decision` without explicit handles resolves Bob from origin thread,
    // and Alice's unrelated `task.decided` never wipes Bob's `waiting:human:bob` in MultiUser.
    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("task-mu-bob-dec".into()),
                tags: vec!["task".into(), "status:needs_decision".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "title": "Bob decision",
                    "status": "needs_decision",
                    "origin_thread_id": root.id,
                    "decision": { "id": "dec-bob", "question": "Proceed?" }
                }),
            },
            CommitOp::EmitEvent {
                kind: "task.needs_decision".into(),
                actor: "agent:lead".into(),
                target: "task-mu-bob-dec".into(),
                payload: json!({ "task_id": "task-mu-bob-dec", "decision_id": "dec-bob" }),
            },
        ],
    )
    .unwrap();
    let bd = st.node_get("task-mu-bob-dec").unwrap().unwrap();
    assert!(bd.has_tag("waiting:human:bob"), "tags={:?}", bd.tags);
    assert!(!bd.has_tag("waiting:human:owner"), "tags={:?}", bd.tags);
    st.emit_event(&human("alice"), "task.decided", "task-mu-bob-dec", Some(json!({ "task_id": "task-mu-bob-dec" }))).unwrap();
    assert!(
        st.node_get("task-mu-bob-dec").unwrap().unwrap().has_tag("waiting:human:bob"),
        "Alice must not clear Bob's decision wait in MultiUser"
    );

    // `elevation.requested` without explicit handles never routes to its own `initiating_principal`.
    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("inbox-mu-elev".into()),
                tags: vec!["inbox".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "elevation_request",
                    "status": "pending",
                    "initiating_principal": "human:bob",
                }),
            },
            CommitOp::EmitEvent {
                kind: "elevation.requested".into(),
                actor: "agent:lead".into(),
                target: "inbox-mu-elev".into(),
                payload: json!({
                    "inbox_node_id": "inbox-mu-elev",
                    "status": "pending",
                    "initiating_principal": "human:bob",
                }),
            },
        ],
    )
    .unwrap();
    let elev = st.node_get("inbox-mu-elev").unwrap().unwrap();
    assert!(elev.has_tag(MULTI_USER_FALLBACK_WAIT_TAG), "tags={:?}", elev.tags);
    assert!(!elev.has_tag("waiting:human:bob") && !elev.has_tag("waiting:human:owner"), "tags={:?}", elev.tags);

    // `role:owner` / `role:admin` waits clear on reply only for a human holding that role.
    actor_upsert(
        &st,
        &human("alice"),
        ActorUpsertReq {
            id: Some("human:alice".into()),
            handles: vec!["human:alice".into(), "role:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let role_ask = reply_in_store(
        &st,
        &agent("lead"),
        ReplyReq {
            body: "Owner or admin approval needed.".into(),
            thread_id: Some(root.id.clone()),
            node_id: Some(root.id.clone()),
            waiting_on: vec!["role:owner".into(), "role:admin".into()],
            ..Default::default()
        },
    )
    .unwrap();
    reply_in_store(
        &st,
        &human("bob"),
        ReplyReq {
            body: "Commenting as member.".into(),
            thread_id: Some(root.id.clone()),
            node_id: Some(root.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        collect_waiting_tags(&st.node_get(&role_ask.message.id).unwrap().unwrap().tags),
        BTreeSet::from(["waiting:role:owner".into(), "waiting:role:admin".into()])
    );
    reply_in_store(
        &st,
        &human("alice"),
        ReplyReq {
            body: "Owner signed off.".into(),
            thread_id: Some(root.id.clone()),
            node_id: Some(root.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        collect_waiting_tags(&st.node_get(&role_ask.message.id).unwrap().unwrap().tags),
        BTreeSet::from(["waiting:role:admin".into()])
    );

    // Legacy goal projection hides `waiting:role:owner` goals from non-owner Bob.
    let snap = impromptu_swarm::list_active_waits(&st).unwrap();
    let bob_goals = impromptu_swarm::load_waiting_legacy_goals_as_tasks(&st, &snap, false, |w| {
        w.kind == impromptu_swarm::WaitTargetKind::Human && w.id == "bob"
    })
    .unwrap();
    assert_eq!(bob_goals.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["goal-mu-bob"]);

    // Persisted `policy:rbac` overrides actor-count heuristic even with a single human actor.
    let pol_st = in_memory_store();
    register_human(&pol_st, "alice");
    assert!(!impromptu_swarm::waiting::is_shared_store(&pol_st));
    pol_st
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("policy:rbac".into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "roster": { "owners": ["human:alice"], "members": { "human:bob": "member" } } }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(impromptu_swarm::waiting::is_shared_store(&pol_st));
}

#[test]
fn delegated_agent_waiting_rpc_enforces_caller_boundary_and_parity() {
    use impromptu_store::{CommitOp, Precondition};
    use impromptu_swarm::waiting::{handle_agent_waiting_rpc, PlannedInitialWaits};

    let st = setup_store(in_memory_store());
    register_agent(&st, "peer-lead", &["lead"]);

    // Reject non-agent, privileged, coordinator, and non-canonical callers fail-closed.
    for bad_caller in [
        "",
        "store",
        "human:owner",
        "peer-lead",
        "agent:",
        "agent:store",
        "agent:agents",
        " agent:peer-lead",
        "agent:peer-lead ",
    ] {
        let err = handle_agent_waiting_rpc(
            &st,
            json!({
                "op": "plan_initial",
                "caller": bad_caller,
                "node_id": "msg-1",
                "targets": ["human:owner"],
            }),
        )
        .unwrap_err();
        assert!(!err.is_empty(), "expected rejection for caller {bad_caller:?}");
        let set_err = handle_agent_waiting_rpc(
            &st,
            json!({
                "op": "set",
                "caller": bad_caller,
                "request": { "node_id": "msg-1", "clear": true },
            }),
        )
        .unwrap_err();
        assert!(!set_err.is_empty(), "expected set rejection for caller {bad_caller:?}");
    }

    // Reject unknown fields, invalid/blank targets, and `store` overrides.
    assert!(handle_agent_waiting_rpc(
        &st,
        json!({
            "op": "plan_initial",
            "caller": "agent:peer-lead",
            "node_id": "msg-1",
            "targets": ["human:owner"],
            "extra": true,
        }),
    )
    .is_err());
    for bad_target in ["bad", "  ", "human:all", "agent:owner"] {
        assert!(
            handle_agent_waiting_rpc(
                &st,
                json!({
                    "op": "plan_initial",
                    "caller": "agent:peer-lead",
                    "node_id": "msg-1",
                    "targets": [bad_target],
                }),
            )
            .is_err(),
            "expected invalid target rejection for {bad_target:?}"
        );
    }

    // Empty targets produce an empty plan.
    let empty: PlannedInitialWaits = serde_json::from_value(
        handle_agent_waiting_rpc(
            &st,
            json!({
                "op": "plan_initial",
                "caller": "agent:peer-lead",
                "node_id": "msg-1",
                "targets": [],
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(empty.tags.is_empty() && empty.ops.is_empty());

    // Plan initial waits and commit atomically with a new message node.
    let planned: PlannedInitialWaits = serde_json::from_value(
        handle_agent_waiting_rpc(
            &st,
            json!({
                "op": "plan_initial",
                "caller": "agent:peer-lead",
                "node_id": "msg-1",
                "targets": ["human:owner"],
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(planned.tags, vec!["waiting:human:owner"]);
    let mut tags = vec!["message".to_string(), "channel:main".to_string()];
    tags.extend(planned.tags);
    let mut ops = vec![CommitOp::PutNode {
        id: Some("msg-1".into()),
        tags,
        owner: "agent:peer-lead".into(),
        body: json!({ "body": "Confirm?", "author": "agent:peer-lead" }),
    }];
    ops.extend(planned.ops);
    let caller = Caller::agent("peer-lead").unwrap();
    st.commit_as(&caller, &[Precondition::NodeVersion { id: "msg-1".into(), expected: 0 }], &ops)
        .unwrap();
    let msg = st.node_get("msg-1").unwrap().unwrap();
    assert!(msg.has_tag("waiting:human:owner"));

    // Reject `store` override on delegated `set`.
    let override_err = handle_agent_waiting_rpc(
        &st,
        json!({
            "op": "set",
            "caller": "agent:peer-lead",
            "request": { "node_id": "msg-1", "clear": true, "store": "other" },
        }),
    )
    .unwrap_err();
    assert!(override_err.contains("store override"), "{override_err}");

    // Full add / CAS / attention_reason gating / remove / clear parity.
    let added = handle_agent_waiting_rpc(
        &st,
        json!({
            "op": "set",
            "caller": "agent:peer-lead",
            "request": {
                "node_id": "msg-1",
                "add": ["role:reviewer"],
                "attention_reason": "decision",
                "reason": "needs rollout approval",
                "expected_version": msg.version,
            },
        }),
    )
    .unwrap();
    assert_eq!(added["changed"], true);
    let after_add = st.node_get("msg-1").unwrap().unwrap();
    assert!(after_add.has_tag("waiting:human:owner"));
    assert!(after_add.has_tag("waiting:role:reviewer"));
    assert!(after_add.has_tag("attention:decision"));

    assert!(handle_agent_waiting_rpc(
        &st,
        json!({
            "op": "set",
            "caller": "agent:peer-lead",
            "request": { "node_id": "msg-1", "clear": true, "expected_version": msg.version },
        }),
    )
    .is_err());
    assert!(handle_agent_waiting_rpc(
        &st,
        json!({
            "op": "set",
            "caller": "agent:peer-lead",
            "request": {
                "node_id": "msg-1",
                "set": ["role:reviewer"],
                "attention_reason": "review",
            },
        }),
    )
    .is_err());

    handle_agent_waiting_rpc(
        &st,
        json!({
            "op": "set",
            "caller": "agent:peer-lead",
            "request": { "node_id": "msg-1", "remove": ["human:owner"], "reason": "answered" },
        }),
    )
    .unwrap();
    let after_rm = st.node_get("msg-1").unwrap().unwrap();
    assert!(!after_rm.has_tag("waiting:human:owner"));
    assert!(!after_rm.has_tag("attention:decision"));
    assert!(after_rm.has_tag("waiting:role:reviewer"));

    handle_agent_waiting_rpc(
        &st,
        json!({
            "op": "set",
            "caller": "agent:peer-lead",
            "request": { "node_id": "msg-1", "clear": true },
        }),
    )
    .unwrap();
    let after_clear = st.node_get("msg-1").unwrap().unwrap();
    assert!(!after_clear.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)));
    let evs = st.events_since(0, Some(200)).unwrap();
    assert!(evs.iter().any(|e| {
        e.kind == EVENT_WAIT_OPENED
            && e.target == "msg-1"
            && e.payload["wait_target"] == "human:owner"
    }));
    assert!(evs.iter().any(|e| {
        e.kind == EVENT_WAIT_RESOLVED
            && e.target == "msg-1"
            && e.payload["wait_target"] == "human:owner"
    }));
}

#[test]
fn automated_flywheel_and_non_human_author_posts_do_not_emit_human_post_wakes() {
    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm {
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Swarm::default()
    })
    .unwrap();
    register_agent(&st, "lead", &["lead"]);
    register_human(&st, "alice");

    let before_fw = st.head_seq().unwrap();
    for (id, tags, body) in [
        (
            "fw-tag-1",
            vec!["message".into(), "channel:main".into(), "flywheel_source_reply".into()],
            json!({ "body": "Progress update", "author": "human:alice" }),
        ),
        (
            "fw-src-1",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "Landed", "source": "flywheel_source_reply" }),
        ),
        (
            "fw-author-agent-1",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "Automated status", "author": "agent:flywheel" }),
        ),
        (
            "fw-author-bare-1",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "Automated status", "author": "flywheel" }),
        ),
        (
            "fw-prefix-1",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "[flywheel] promoted task-42" }),
        ),
    ] {
        st.node_put(
            &human("alice"),
            NodePutReq { id: Some(id.into()), tags, body, expected_version: None },
        )
        .unwrap();
    }
    let fw_evs = st.events_since(before_fw, None).unwrap();
    let fw_human_wakes: Vec<_> = wakes(&fw_evs)
        .into_iter()
        .filter(|(_, reason)| reason == "human_post")
        .collect();
    assert!(
        fw_human_wakes.is_empty(),
        "automated flywheel/non-human posts must not emit human_post wakes: {fw_human_wakes:?}"
    );

    let before_real = st.head_seq().unwrap();
    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("real-human-1".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "Hello, status check please", "author": "human:alice" }),
            expected_version: None,
        },
    )
    .unwrap();
    let real_evs = st.events_since(before_real, None).unwrap();
    assert!(
        wakes(&real_evs).iter().any(|(_, reason)| reason == "human_post"),
        "real human post must still emit human_post wake: {real_evs:?}"
    );
}

#[test]
fn changes_requested_pool_dispatched_vs_manual_and_human_owned_targets() {
    use impromptu_store::{CommitOp, Handle, STORE_PRINCIPAL};
    use impromptu_swarm::{
        classify_human_attention, AttentionReason, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_AWAITS,
        WAIT_REASON_CHANGES_REQUESTED,
    };

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_human(&st, "alice");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker-x", &["worker"]);
    register_agent(&st, "rev1", &["reviewer"]);

    let put_in_review_task = |id: &str, owner: &Caller, extra_tags: &[&str], body: Value| {
        let mut tags = vec!["task".to_string(), "status:in_review".to_string()];
        tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
        st.node_put(
            owner,
            NodePutReq { id: Some(id.into()), tags, body, expected_version: None },
        )
        .unwrap();
    };
    let request_changes = |id: &str, reviewer: &str| {
        task_review(
            &st,
            &agent(reviewer),
            TaskReviewReq {
                task_id: id.into(),
                verdict: ReviewVerdict::Changes,
                comment: Some("Please fix edge case".into()),
                defect_class: None,
                store: None,
            },
        )
        .unwrap()
    };
    let tag_source = |id: &str, tag: &str| -> Option<String> {
        impromptu_store::tags::node_tag_entries(&st, Some(id), Some(tag), None)
            .unwrap()
            .into_iter()
            .next()
            .map(|e| e.source)
    };

    // (a) Human-created non-manual task with auto_dispatched + dispatched_worker (no assigned_to
    //     or body.owner) -> waiting:agent:worker-x, never waiting:human:alice, zero attention:*.
    put_in_review_task(
        "t-pool-worker",
        &human("alice"),
        &[],
        json!({
            "title": "Auto-dispatched feedback task",
            "owner": null,
            "auto_dispatched": true,
            "dispatched_worker": "worker-x",
            "dispatched_workers": ["worker-x"],
        }),
    );
    let before = st.head_seq().unwrap();
    request_changes("t-pool-worker", "rev1");
    let n_a = st.node_get("t-pool-worker").unwrap().unwrap();
    assert!(n_a.has_tag("waiting:agent:worker-x"), "tags={:?}", n_a.tags);
    assert!(!n_a.has_tag("waiting:human:alice"), "tags={:?}", n_a.tags);
    assert!(!n_a.tags.iter().any(|t| t.starts_with("attention:")), "tags={:?}", n_a.tags);
    assert_eq!(classify_human_attention(&n_a), None);
    let evs_a = st.events_since(before, None).unwrap();
    assert!(events_of(&evs_a, EVENT_WAIT_OPENED).iter().any(|e| {
        e.target == "t-pool-worker"
            && e.payload["wait_target"] == json!("agent:worker-x")
            && e.payload["reason"] == json!(WAIT_REASON_CHANGES_REQUESTED)
    }));

    // (b1) auto_dispatched: true with dispatched_worker cleared -> waiting:role:worker.
    put_in_review_task(
        "t-pool-cleared-auto",
        &human("alice"),
        &[],
        json!({
            "title": "Cleared worker auto-dispatched",
            "owner": null,
            "auto_dispatched": true,
        }),
    );
    request_changes("t-pool-cleared-auto", "rev1");
    let n_b1 = st.node_get("t-pool-cleared-auto").unwrap().unwrap();
    assert!(n_b1.has_tag("waiting:role:worker"), "tags={:?}", n_b1.tags);
    assert!(!n_b1.has_tag("waiting:human:alice"), "tags={:?}", n_b1.tags);
    assert!(!n_b1.tags.iter().any(|t| t.starts_with("attention:")), "tags={:?}", n_b1.tags);

    // (b2) Non-empty dispatched_workers with dispatched_worker cleared -> waiting:role:worker.
    put_in_review_task(
        "t-pool-cleared-history",
        &human("alice"),
        &[],
        json!({
            "title": "Cleared worker with dispatched_workers history",
            "owner": null,
            "dispatched_workers": ["worker-x"],
        }),
    );
    request_changes("t-pool-cleared-history", "rev1");
    let n_b2 = st.node_get("t-pool-cleared-history").unwrap().unwrap();
    assert!(n_b2.has_tag("waiting:role:worker"), "tags={:?}", n_b2.tags);
    assert!(!n_b2.has_tag("waiting:human:alice"), "tags={:?}", n_b2.tags);
    assert!(!n_b2.tags.iter().any(|t| t.starts_with("attention:")), "tags={:?}", n_b2.tags);

    // (c1) Manual task with human node.owner -> still sets waiting:human:alice + attention:decision
    //      with reviewer add_actor source.
    put_in_review_task(
        "t-manual-human",
        &human("alice"),
        &["manual"],
        json!({
            "title": "Manual human task",
            "auto_dispatched": true,
            "dispatched_worker": "worker-x",
        }),
    );
    request_changes("t-manual-human", "rev1");
    let n_c1 = st.node_get("t-manual-human").unwrap().unwrap();
    assert!(n_c1.has_tag("waiting:human:alice"), "tags={:?}", n_c1.tags);
    assert!(n_c1.has_tag("attention:decision"), "tags={:?}", n_c1.tags);
    assert_eq!(classify_human_attention(&n_c1), Some(AttentionReason::Decision));
    assert_eq!(tag_source("t-manual-human", "waiting:human:alice").as_deref(), Some("agent:rev1"));
    assert_eq!(tag_source("t-manual-human", "attention:decision").as_deref(), Some("agent:rev1"));

    // (c2) Explicit body.owner = human:alice -> sets waiting:human:alice + attention:decision
    //      with reviewer source.
    put_in_review_task(
        "t-body-owner-human",
        &agent("lead"),
        &[],
        json!({
            "title": "Explicit human body owner",
            "owner": "human:alice",
            "auto_dispatched": true,
            "dispatched_worker": "worker-x",
        }),
    );
    request_changes("t-body-owner-human", "rev1");
    let n_c2 = st.node_get("t-body-owner-human").unwrap().unwrap();
    assert!(n_c2.has_tag("waiting:human:alice"), "tags={:?}", n_c2.tags);
    assert!(n_c2.has_tag("attention:decision"), "tags={:?}", n_c2.tags);
    assert_eq!(
        tag_source("t-body-owner-human", "attention:decision").as_deref(),
        Some("agent:rev1")
    );

    // (c3) Explicit assigned_to edge -> human:alice sets waiting:human:alice + attention:decision.
    put_in_review_task(
        "t-assigned-human",
        &agent("lead"),
        &[],
        json!({
            "title": "Explicit assigned_to human",
            "auto_dispatched": true,
            "dispatched_worker": "worker-x",
        }),
    );
    st.edge_put_kind(
        &agent("lead"),
        "t-assigned-human",
        &Handle::Human("alice".into()),
        EDGE_KIND_ASSIGNED_TO,
    )
    .unwrap();
    request_changes("t-assigned-human", "rev1");
    let n_c3 = st.node_get("t-assigned-human").unwrap().unwrap();
    assert!(n_c3.has_tag("waiting:human:alice"), "tags={:?}", n_c3.tags);
    assert!(n_c3.has_tag("attention:decision"), "tags={:?}", n_c3.tags);
    assert_eq!(
        tag_source("t-assigned-human", "attention:decision").as_deref(),
        Some("agent:rev1")
    );

    // (c4) Non-dispatched human-created task -> preserves node.owner fallback + reviewer source.
    put_in_review_task(
        "t-nondispatched-human",
        &human("alice"),
        &[],
        json!({ "title": "Non-dispatched human task" }),
    );
    request_changes("t-nondispatched-human", "rev1");
    let n_c4 = st.node_get("t-nondispatched-human").unwrap().unwrap();
    assert!(n_c4.has_tag("waiting:human:alice"), "tags={:?}", n_c4.tags);
    assert!(n_c4.has_tag("attention:decision"), "tags={:?}", n_c4.tags);
    assert_eq!(
        tag_source("t-nondispatched-human", "attention:decision").as_deref(),
        Some("agent:rev1")
    );

    // (d) Reviewer == resolved target -> skipped (no self-wait).
    put_in_review_task(
        "t-self-target",
        &human("alice"),
        &[],
        json!({
            "title": "Reviewer matches dispatched worker",
            "auto_dispatched": true,
            "dispatched_worker": "rev1",
        }),
    );
    st.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::EmitEvent {
            kind: impromptu_tasks::EVENT_TASK_REVIEWED.into(),
            target: "t-self-target".into(),
            actor: STORE_PRINCIPAL.into(),
            payload: json!({
                "task_id": "t-self-target",
                "reviewer": "agent:rev1",
                "verdict": "changes",
            }),
        }],
    )
    .unwrap();
    let n_d = st.node_get("t-self-target").unwrap().unwrap();
    assert!(!n_d.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)), "tags={:?}", n_d.tags);
    assert!(!n_d.tags.iter().any(|t| t.starts_with("attention:")), "tags={:?}", n_d.tags);

    // (e) agent:lead-created task with dispatched_worker -> targets worker-x, not lead.
    put_in_review_task(
        "t-lead-dispatched",
        &agent("lead"),
        &[],
        json!({
            "title": "Lead-created dispatched task",
            "owner": null,
            "dispatched_worker": "worker-x",
        }),
    );
    request_changes("t-lead-dispatched", "rev1");
    let n_e = st.node_get("t-lead-dispatched").unwrap().unwrap();
    assert!(n_e.has_tag("waiting:agent:worker-x"), "tags={:?}", n_e.tags);
    assert!(!n_e.has_tag("waiting:agent:lead"), "tags={:?}", n_e.tags);
    assert_eq!(
        st.edge_list_kind(Some("t-lead-dispatched"), None, Some(EDGE_KIND_AWAITS))
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect::<Vec<_>>(),
        vec!["agent:worker-x"]
    );
}

#[test]
fn set_waiting_on_unblocks_store_sourced_attention_under_default_protected_writes() {
    use impromptu_store::{CommitOp, STORE_PRINCIPAL};
    use impromptu_swarm::{
        set_waiting_on_typed, AttentionReason, AwaitsEdge, WaitingError, EDGE_KIND_AWAITS,
    };

    for configured in [false, true] {
        let label = if configured { "configured" } else { "default_protected_writes" };
        let st = in_memory_store();
        if configured {
            configure_swarm_store(&st);
        }
        st.install_hook_plugin(&Swarm::default()).unwrap();
        register_human(&st, "alice");
        register_human(&st, "bob");
        register_agent(&st, "lead", &["lead"]);
        register_agent(&st, "rev1", &["reviewer"]);
        register_agent(&st, "worker-x", &["worker"]);

        let awaits_dsts = |id: &str| -> Vec<String> {
            let mut dsts: Vec<String> = st
                .edge_list_kind(Some(id), None, Some(EDGE_KIND_AWAITS))
                .unwrap()
                .into_iter()
                .map(|e| e.dst)
                .collect();
            dsts.sort();
            dsts
        };

        // Seed task with reviewer-placed waiting:human:alice + store-sourced attention:decision
        // (matching the shared RPC Store catch-22 state).
        let seed_store_attn_task = |id: &str, wait_tags: &[(&str, &str)], attn_tag: &str, attn_src: &str| {
            st.node_put(
                &human("alice"),
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    body: json!({ "title": id }),
                    expected_version: None,
                },
            )
            .unwrap();
            let mut ops = Vec::new();
            for (tag, src) in wait_tags {
                ops.push(CommitOp::AddTags {
                    id: id.into(),
                    tags: vec![(*tag).into()],
                    actor: (*src).into(),
                });
                if let Some(dst) = impromptu_swarm::waiting::wait_tag_to_actor_handle(tag) {
                    ops.push(CommitOp::put_typed_edge::<AwaitsEdge>(STORE_PRINCIPAL, id, dst).unwrap());
                }
            }
            ops.push(CommitOp::AddTags {
                id: id.into(),
                tags: vec![attn_tag.into()],
                actor: attn_src.into(),
            });
            st.commit_as(&Caller::store(), &[], &ops).unwrap();
        };

        // 1. Authorized agent clears reviewer-placed waiting:human:alice + store-sourced
        //    attention:decision; sync_awaits_edges_for_node removes attention:decision and leaves
        //    zero dangling awaits edges. On configured stores, removal is synchronous (1 version bump).
        seed_store_attn_task(
            "t-clear-store-attn",
            &[("waiting:human:alice", "agent:rev1")],
            "attention:decision",
            STORE_PRINCIPAL,
        );
        let ver_before = st.node_get("t-clear-store-attn").unwrap().unwrap().version;
        let res = set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "t-clear-store-attn".into(),
                remove: vec!["human:alice".into()],
                reason: Some("reassigned to worker pool".into()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("[{label}] expected success, got {e:?}"));
        assert!(res.changed, "[{label}]");
        assert!(res.waiting_on.is_empty(), "[{label}]");
        assert_eq!(res.attention_reason, None, "[{label}]");
        let after = st.node_get("t-clear-store-attn").unwrap().unwrap();
        assert_eq!(res.version, after.version, "[{label}] returned version must match store");
        if configured {
            assert_eq!(
                after.version,
                ver_before + 1,
                "[{label}] configured store must remove attention:* synchronously in 1 commit"
            );
        }
        assert!(!after.has_tag("waiting:human:alice"), "[{label}] tags={:?}", after.tags);
        assert!(!after.has_tag("attention:decision"), "[{label}] tags={:?}", after.tags);
        assert!(awaits_dsts("t-clear-store-attn").is_empty(), "[{label}] dangling awaits edges");

        // Also verify agent-placed waiting:role:human + store-sourced attention:review clears cleanly.
        seed_store_attn_task(
            "t-clear-role-human",
            &[("waiting:role:human", "agent:rev1")],
            "attention:review",
            STORE_PRINCIPAL,
        );
        let res_role = set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "t-clear-role-human".into(),
                remove: vec!["role:human".into()],
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("[{label}] expected role:human clear success, got {e:?}"));
        assert!(res_role.waiting_on.is_empty(), "[{label}]");
        assert_eq!(res_role.attention_reason, None, "[{label}]");
        let after_role = st.node_get("t-clear-role-human").unwrap().unwrap();
        assert!(!after_role.has_tag("waiting:role:human"), "[{label}] tags={:?}", after_role.tags);
        assert!(!after_role.has_tag("attention:review"), "[{label}] tags={:?}", after_role.tags);
        assert!(awaits_dsts("t-clear-role-human").is_empty(), "[{label}] dangling awaits edges");

        // 2. Fail-closed authorization checks:
        // (a) Agent cannot clear human-sourced waiting:human:alice.
        seed_store_attn_task(
            "t-human-wait",
            &[("waiting:human:alice", "human:alice")],
            "attention:decision",
            STORE_PRINCIPAL,
        );
        assert!(
            matches!(
                set_waiting_on_typed(
                    &st,
                    &agent("lead"),
                    SetWaitingOnReq {
                        node_id: "t-human-wait".into(),
                        remove: vec!["human:alice".into()],
                        ..Default::default()
                    },
                ),
                Err(WaitingError::Forbidden(_))
            ),
            "[{label}] agent must not clear human-sourced wait"
        );

        // (b) Agent cannot clear store-sourced waiting:human:alice.
        seed_store_attn_task(
            "t-store-wait",
            &[("waiting:human:alice", STORE_PRINCIPAL)],
            "attention:decision",
            STORE_PRINCIPAL,
        );
        assert!(
            matches!(
                set_waiting_on_typed(
                    &st,
                    &agent("lead"),
                    SetWaitingOnReq {
                        node_id: "t-store-wait".into(),
                        remove: vec!["human:alice".into()],
                        ..Default::default()
                    },
                ),
                Err(WaitingError::Forbidden(_))
            ),
            "[{label}] agent must not clear store-sourced wait"
        );

        // (c) Agent cannot drop human-sourced attention:decision (neither via set_waiting_on nor
        //     via raw RemoveTags + wait.resolved).
        seed_store_attn_task(
            "t-human-attn",
            &[("waiting:human:alice", "agent:rev1")],
            "attention:decision",
            "human:alice",
        );
        assert!(
            matches!(
                set_waiting_on_typed(
                    &st,
                    &agent("lead"),
                    SetWaitingOnReq {
                        node_id: "t-human-attn".into(),
                        remove: vec!["human:alice".into()],
                        ..Default::default()
                    },
                ),
                Err(WaitingError::Forbidden(_))
            ),
            "[{label}] agent must not drop human-sourced attention:*"
        );
        assert!(
            st.commit_as(
                &agent("lead"),
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "t-human-attn".into(),
                        tags: vec!["waiting:human:alice".into()],
                        actor: "agent:lead".into(),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_WAIT_RESOLVED.into(),
                        target: "t-human-attn".into(),
                        actor: "agent:lead".into(),
                        payload: json!({ "node_id": "t-human-attn", "wait_target": "human:alice" }),
                    },
                ],
            )
            .is_err(),
            "[{label}] raw RemoveTags + wait.resolved must not defer human-sourced attention:*"
        );

        // (d) Raw RemoveTags without paired wait.resolved, wrong-target wait.resolved, PutNode,
        //     and AddTags adding non-stalled attention:* all fail closed.
        seed_store_attn_task(
            "t-raw-guards",
            &[("waiting:human:alice", "agent:rev1")],
            "attention:decision",
            STORE_PRINCIPAL,
        );
        assert!(
            st.commit_as(
                &agent("lead"),
                &[],
                &[CommitOp::RemoveTags {
                    id: "t-raw-guards".into(),
                    tags: vec!["waiting:human:alice".into()],
                    actor: "agent:lead".into(),
                }],
            )
            .is_err(),
            "[{label}] raw RemoveTags without wait.resolved must fail closed"
        );
        assert!(
            st.commit_as(
                &agent("lead"),
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "t-raw-guards".into(),
                        tags: vec!["waiting:human:alice".into()],
                        actor: "agent:lead".into(),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_WAIT_RESOLVED.into(),
                        target: "other-node".into(),
                        actor: "agent:lead".into(),
                        payload: json!({ "node_id": "other-node" }),
                    },
                ],
            )
            .is_err(),
            "[{label}] raw RemoveTags with mismatched wait.resolved target must fail closed"
        );
        assert!(
            st.commit_as(
                &agent("lead"),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("t-raw-guards".into()),
                        tags: vec![
                            "task".into(),
                            "status:in_progress".into(),
                            "attention:decision".into(),
                        ],
                        owner: "human:alice".into(),
                        body: json!({ "title": "t-raw-guards" }),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_WAIT_RESOLVED.into(),
                        target: "t-raw-guards".into(),
                        actor: "agent:lead".into(),
                        payload: json!({ "node_id": "t-raw-guards" }),
                    },
                ],
            )
            .is_err(),
            "[{label}] PutNode leaving dangling attention:decision must fail closed"
        );
        assert!(
            st.commit_as(
                &agent("lead"),
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "t-raw-guards".into(),
                        tags: vec!["waiting:human:alice".into()],
                        actor: "agent:lead".into(),
                    },
                    CommitOp::AddTags {
                        id: "t-raw-guards".into(),
                        tags: vec!["attention:review".into()],
                        actor: "agent:lead".into(),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_WAIT_RESOLVED.into(),
                        target: "t-raw-guards".into(),
                        actor: "agent:lead".into(),
                        payload: json!({ "node_id": "t-raw-guards" }),
                    },
                ],
            )
            .is_err(),
            "[{label}] AddTags adding non-stalled attention:* with zero human waits must fail closed"
        );

        // 3. Multi-target waits & attention:stalled preservation.
        // (a) Removing one of two human waits keeps attention:decision; removing the second while
        //     waiting:agent:worker-x remains strips attention:decision and keeps worker-x.
        seed_store_attn_task(
            "t-multi-human",
            &[
                ("waiting:human:alice", "agent:rev1"),
                ("waiting:human:bob", "agent:rev1"),
                ("waiting:agent:worker-x", "agent:rev1"),
            ],
            "attention:decision",
            STORE_PRINCIPAL,
        );
        let r_mid = set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "t-multi-human".into(),
                remove: vec!["human:alice".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_mid.attention_reason, Some(AttentionReason::Decision), "[{label}]");
        let n_mid = st.node_get("t-multi-human").unwrap().unwrap();
        assert!(n_mid.has_tag("waiting:human:bob"), "[{label}]");
        assert!(n_mid.has_tag("attention:decision"), "[{label}]");

        let r_end = set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "t-multi-human".into(),
                remove: vec!["human:bob".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_end.attention_reason, None, "[{label}]");
        let n_end = st.node_get("t-multi-human").unwrap().unwrap();
        assert!(!n_end.has_tag("waiting:human:bob"), "[{label}]");
        assert!(n_end.has_tag("waiting:agent:worker-x"), "[{label}]");
        assert!(!n_end.has_tag("attention:decision"), "[{label}]");
        assert_eq!(awaits_dsts("t-multi-human"), vec!["agent:worker-x"]);

        // (b) Removing last human wait while waiting:agent:worker-x remains preserves
        //     store-sourced attention:stalled.
        seed_store_attn_task(
            "t-stalled-agent-rem",
            &[
                ("waiting:human:alice", "agent:rev1"),
                ("waiting:agent:worker-x", "agent:rev1"),
            ],
            "attention:stalled",
            STORE_PRINCIPAL,
        );
        let r_stalled_rem = set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "t-stalled-agent-rem".into(),
                remove: vec!["human:alice".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_stalled_rem.attention_reason, Some(AttentionReason::Stalled), "[{label}]");
        let n_sr = st.node_get("t-stalled-agent-rem").unwrap().unwrap();
        assert!(!n_sr.has_tag("waiting:human:alice"), "[{label}]");
        assert!(n_sr.has_tag("waiting:agent:worker-x"), "[{label}]");
        assert!(n_sr.has_tag("attention:stalled"), "[{label}]");

        // (c) Clearing last wait with explicit attention_reason: Some(Stalled) preserves
        //     store-sourced attention:stalled.
        seed_store_attn_task(
            "t-stalled-keep",
            &[("waiting:human:alice", "agent:rev1")],
            "attention:stalled",
            STORE_PRINCIPAL,
        );
        let r_keep = set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "t-stalled-keep".into(),
                clear: true,
                attention_reason: Some(AttentionReason::Stalled),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_keep.attention_reason, Some(AttentionReason::Stalled), "[{label}]");
        let n_keep = st.node_get("t-stalled-keep").unwrap().unwrap();
        assert!(!n_keep.has_tag("waiting:human:alice"), "[{label}]");
        assert!(n_keep.has_tag("attention:stalled"), "[{label}]");

        // (d) Clearing all waits without explicit Stalled removes store-sourced attention:stalled.
        seed_store_attn_task(
            "t-stalled-drop",
            &[("waiting:human:alice", "agent:rev1")],
            "attention:stalled",
            STORE_PRINCIPAL,
        );
        let r_drop = set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "t-stalled-drop".into(),
                clear: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_drop.attention_reason, None, "[{label}]");
        let n_drop = st.node_get("t-stalled-drop").unwrap().unwrap();
        assert_eq!(r_drop.version, n_drop.version, "[{label}]");
        assert!(!n_drop.has_tag("waiting:human:alice"), "[{label}]");
        assert!(!n_drop.has_tag("attention:stalled"), "[{label}]");

        // Zero after-commit errors across all scenarios.
        let after_errs = st
            .hooks()
            .map(|h| h.after_errors())
            .unwrap_or_default();
        assert!(after_errs.is_empty(), "[{label}] unexpected after_errors: {after_errs:?}");
    }
}

#[test]
fn synthetic_and_non_human_replies_do_not_clear_human_waits_across_all_entrypoints() {
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::{
        resolve_human_reply_waits_in_store, ATTENTION_TAG_PREFIX, EDGE_KIND_AWAITS,
    };

    // Helper: seed a store with an active task, a thread root, and an open human decision ask
    // carrying `waiting:human:owner`, `attention:decision`, and `awaits -> human:owner`.
    let seed_scenario = |with_hooks: bool| -> (Store, String, String, String) {
        let st = in_memory_store();
        configure_swarm_store(&st);
        if with_hooks {
            st.install_hook_plugin(&Swarm::default()).unwrap();
        }
        register_human(&st, "owner");
        register_human(&st, "alice");
        register_human(&st, "bob");
        register_agent(&st, "lead", &["lead"]);
        register_agent(&st, "worker1", &["worker"]);

        let root_id = "msg-synth-root".to_string();
        st.node_put(
            &agent("lead"),
            NodePutReq {
                id: Some(root_id.clone()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "Thread root for automated note guard",
                    "channel": "main",
                    "thread_id": root_id,
                    "created_at": 1_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
        let created = create_task_in_store(
            &st,
            &agent("lead"),
            TaskCreateReq {
                title: "Active task with open human question".into(),
                owner: Some("worker1".into()),
                status: Some(TaskStatus::InProgress),
                thread_id: Some(root_id.clone()),
                channel: Some("main".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let task_id = created.task.id;
        let ask = reply_in_store(
            &st,
            &agent("lead"),
            ReplyReq {
                body: "Should we proceed with option A?".into(),
                thread_id: Some(root_id.clone()),
                node_id: Some(task_id.clone()),
                waiting_on: vec!["human:owner".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let ask_id = ask.message.id;
        let task_node = st.node_get(&task_id).unwrap().unwrap();
        assert!(task_node.has_tag("waiting:human:owner"));
        assert!(task_node.has_tag("attention:decision"));
        assert!(st
            .edge_list_kind(Some(&task_id), None, Some(EDGE_KIND_AWAITS))
            .unwrap()
            .iter()
            .any(|e| e.dst == "human:owner"));
        assert!(st.node_get(&ask_id).unwrap().unwrap().has_tag("waiting:human:owner"));
        (st, root_id, task_id, ask_id)
    };

    let assert_owner_wait_intact =
        |st: &Store, task_id: &str, ask_id: &str, before_seq: u64, label: &str| {
            let tn = st.node_get(task_id).unwrap().unwrap();
            let an = st.node_get(ask_id).unwrap().unwrap();
            assert!(
                tn.has_tag("waiting:human:owner"),
                "[{label}] task waiting:human:owner was cleared"
            );
            assert!(
                tn.has_tag("attention:decision"),
                "[{label}] task attention:decision was cleared"
            );
            assert!(
                st.edge_list_kind(Some(task_id), None, Some(EDGE_KIND_AWAITS))
                    .unwrap()
                    .iter()
                    .any(|e| e.dst == "human:owner"),
                "[{label}] task awaits edge to human:owner was removed"
            );
            assert!(
                an.has_tag("waiting:human:owner"),
                "[{label}] ask waiting:human:owner was cleared"
            );
            let evs = st.events_since(before_seq, None).unwrap();
            let resolved = events_of(&evs, EVENT_WAIT_RESOLVED);
            assert!(
                resolved.is_empty(),
                "[{label}] unexpected wait.resolved events: {resolved:?}"
            );
            let wait_wakes: Vec<_> = wakes(&evs)
                .into_iter()
                .filter(|(_, r)| r == "wait_resolved" || r == "human_post")
                .collect();
            assert!(
                wait_wakes.is_empty(),
                "[{label}] unexpected wait_resolved/human_post wakes: {wait_wakes:?}"
            );
        };

    // --- 1. Non-human `body.author` (case-insensitive + whitespace), synthetic prefixes in
    //        `body` and `text`, bridged `agent:*`, and `flywheel_source_reply` across BOTH
    //        `.after` (`reconcile_human_reply_after_commit`) and standalone sync
    //        (`resolve_human_reply_waits_in_store` -> `plan_human_reply_clear_sync`). ---
    let blocked_cases: Vec<(&str, Vec<String>, Value)> = vec![
        (
            "author-flywheel",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "[flywheel] promoted rev/1; closed status:done", "author": "flywheel" }),
        ),
        (
            "author-flywheel-upper-ws",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "automated promotion note", "author": "  FLYWHEEL \t" }),
        ),
        (
            "author-store",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "automated store note", "author": " Store " }),
        ),
        (
            "author-system",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "automated system note", "author": " SYSTEM " }),
        ),
        (
            "author-agent-flywheel",
            vec!["message".into(), "channel:main".into()],
            json!({ "text": "source sync echo", "author": "  AGENT:FLYWHEEL " }),
        ),
        (
            "author-agent-worker",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "worker status note", "author": " agent:worker-1 " }),
        ),
        (
            "bridged-agent-body",
            vec!["message".into(), "channel:main".into()],
            json!({
                "body": "bridged agent echo",
                "author": "AGENT:worker-1",
                "external_id": "ext-agent-1",
                "source": "bridge:chat",
            }),
        ),
        (
            "bridged-agent-tag",
            vec!["message".into(), "channel:main".into(), "bridged".into()],
            json!({ "body": "tag-bridged agent echo", "author": " agent:flywheel " }),
        ),
        (
            "prefix-task-body",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "  [task] task-1 review: approve by agent:rev1 (1/1 approvals)" }),
        ),
        (
            "prefix-goal-body",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "\n\t[goal] goal-1 transitioned to active" }),
        ),
        (
            "prefix-flywheel-body",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": " [flywheel] merge-train peeled task-1" }),
        ),
        (
            "prefix-task-text",
            vec!["message".into(), "channel:main".into()],
            json!({ "text": " [task] task-1 updated" }),
        ),
        (
            "prefix-goal-text",
            vec!["message".into(), "channel:main".into()],
            json!({ "text": "[goal] goal-1 updated" }),
        ),
        (
            "prefix-flywheel-text",
            vec!["message".into(), "channel:main".into()],
            json!({ "text": "  [flywheel] landed (rev/2)" }),
        ),
        (
            "flywheel-source-reply-tag",
            vec!["message".into(), "channel:main".into(), "flywheel_source_reply".into()],
            json!({ "body": "Progress update", "author": "human:owner" }),
        ),
        (
            "flywheel-source-reply-body",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "Landed", "source": "flywheel_source_reply", "author": "human:owner" }),
        ),
    ];

    for with_hooks in [true, false] {
        let mode = if with_hooks { "after_hook" } else { "sync_resolve" };
        let (st, root_id, task_id, ask_id) = seed_scenario(with_hooks);
        for (idx, (name, tags, mut body)) in blocked_cases.iter().cloned().enumerate() {
            let msg_id = format!("msg-blocked-{mode}-{idx}");
            body["thread_id"] = json!(root_id);
            body["reply_to"] = json!(root_id);
            body["created_at"] = json!(2_000 + idx as i64);
            let before = st.head_seq().unwrap();
            let res = st
                .commit_as(
                    &human("owner"),
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(msg_id.clone()),
                            tags,
                            owner: "human:owner".into(),
                            body,
                        },
                        CommitOp::PutEdge {
                            actor: "human:owner".into(),
                            src: msg_id.clone(),
                            dst: Handle::Node(root_id.clone()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            if !with_hooks {
                let committed = res.nodes.iter().find(|n| n.id == msg_id).unwrap();
                let cleared =
                    resolve_human_reply_waits_in_store(&st, &human("owner"), committed, &[])
                        .unwrap();
                assert_eq!(cleared, 0, "[{mode}/{name}] expected 0 cleared nodes");
            }
            assert_owner_wait_intact(&st, &task_id, &ask_id, before, &format!("{mode}/{name}"));
        }
    }

    // --- 2. `plan_human_reply_clear_sync` directly via `reply_in_store` (no hooks):
    //        synthetic prefixes with omitted `body.author` must NOT clear waits, while a genuine
    //        human reply with omitted `body.author` DOES clear waits. ---
    {
        let (st, root_id, task_id, ask_id) = seed_scenario(false);
        for (name, text) in [
            ("reply-prefix-task", "  [task] task-1 status: in_progress"),
            ("reply-prefix-goal", "\t[goal] goal-1 updated"),
            ("reply-prefix-flywheel", "[flywheel] promoted rev/1"),
        ] {
            let before = st.head_seq().unwrap();
            reply_in_store(
                &st,
                &human("owner"),
                ReplyReq {
                    body: text.into(),
                    thread_id: Some(root_id.clone()),
                    node_id: Some(task_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_owner_wait_intact(&st, &task_id, &ask_id, before, name);
        }
        // Genuine human reply with omitted `body.author` clears `waiting:human:owner`.
        let before = st.head_seq().unwrap();
        reply_in_store(
            &st,
            &human("owner"),
            ReplyReq {
                body: "yes, go with A".into(),
                thread_id: Some(root_id.clone()),
                node_id: Some(task_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let tn = st.node_get(&task_id).unwrap().unwrap();
        assert!(!tn.has_tag("waiting:human:owner"));
        assert!(!tn.tags.iter().any(|t| t.starts_with(ATTENTION_TAG_PREFIX)));
        assert!(st.edge_list_kind(Some(&task_id), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());
        assert!(!st.node_get(&ask_id).unwrap().unwrap().has_tag("waiting:human:owner"));
        let evs = st.events_since(before, None).unwrap();
        let resolved = events_of(&evs, EVENT_WAIT_RESOLVED);
        assert_eq!(resolved.len(), 2);
        assert!(resolved.iter().all(|e| e.payload["reason"] == json!(WAIT_REASON_REPLIED)));
    }

    // --- 3. Real human with explicit `body.author = "human:alice"` quoting `[task] ` / `[flywheel] `
    //        still clears `waiting:human:alice` (and keeps `waiting:human:bob`) across both paths. ---
    for (with_hooks, prefix_text, owner_id) in [
        (true, "[task] looks good", "alice"),
        (false, " [flywheel] ship it now", "owner"),
    ] {
        let mode = if with_hooks { "after_hook" } else { "sync_resolve" };
        let (st, root_id, task_id, ask_id) = seed_scenario(with_hooks);
        set_waiting_on(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: task_id.clone(),
                set: Some(vec!["human:alice".into(), "human:bob".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        set_waiting_on(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: ask_id.clone(),
                set: Some(vec!["human:alice".into(), "human:bob".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        let before = st.head_seq().unwrap();
        let caller = human(owner_id);
        let msg_id = format!("msg-human-prefix-{mode}");
        let res = st
            .commit_as(
                &caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(msg_id.clone()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: caller.principal.clone(),
                        body: json!({
                            "body": prefix_text,
                            "author": "human:alice",
                            "thread_id": root_id,
                            "reply_to": root_id,
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: msg_id.clone(),
                        dst: Handle::Node(root_id.clone()),
                        kind: Some("replies_to".into()),
                    },
                ],
            )
            .unwrap();
        if !with_hooks {
            let committed = res.nodes.iter().find(|n| n.id == msg_id).unwrap();
            let cleared =
                resolve_human_reply_waits_in_store(&st, &caller, committed, &[]).unwrap();
            assert_eq!(cleared, 2, "[{mode}] explicit human:* quoting prefix must clear waits");
        }
        let tn = st.node_get(&task_id).unwrap().unwrap();
        assert!(!tn.has_tag("waiting:human:alice"), "[{mode}] alice wait must clear");
        assert!(tn.has_tag("waiting:human:bob"), "[{mode}] bob wait must remain");
        assert!(!st.node_get(&ask_id).unwrap().unwrap().has_tag("waiting:human:alice"));
        let evs = st.events_since(before, None).unwrap();
        let resolved = events_of(&evs, EVENT_WAIT_RESOLVED);
        assert!(
            resolved.iter().any(|e| e.payload["wait_target"] == json!("human:alice")
                && e.payload["reason"] == json!(WAIT_REASON_REPLIED)),
            "[{mode}] expected wait.resolved for human:alice: {resolved:?}"
        );
    }

    // --- 4. Explicit `body.author = "human:owner"` and bridged human replies (both body-bridged
    //        and tag-bridged, including bridged username "system") still clear waits cleanly. ---
    let allowed_cases: Vec<(&str, Vec<String>, Value)> = vec![
        (
            "explicit-human-owner",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "Approved", "author": "human:owner" }),
        ),
        (
            "omitted-author-direct",
            vec!["message".into(), "channel:main".into()],
            json!({ "body": "Looks good to me" }),
        ),
        (
            "bridged-body-human",
            vec!["message".into(), "channel:main".into()],
            json!({
                "body": "Go ahead from chat bridge",
                "author": "alice",
                "external_id": "chat-msg-42",
                "source": "bridge:chat",
            }),
        ),
        (
            "bridged-tag-reserved-name",
            vec!["message".into(), "channel:main".into(), "bridged".into()],
            json!({ "body": "Confirmed externally", "author": "system" }),
        ),
    ];
    for with_hooks in [true, false] {
        let mode = if with_hooks { "after_hook" } else { "sync_resolve" };
        for (idx, (name, tags, mut body)) in allowed_cases.iter().cloned().enumerate() {
            let (st, root_id, task_id, ask_id) = seed_scenario(with_hooks);
            let msg_id = format!("msg-allowed-{mode}-{idx}");
            body["thread_id"] = json!(root_id);
            body["reply_to"] = json!(root_id);
            let before = st.head_seq().unwrap();
            let res = st
                .commit_as(
                    &human("owner"),
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(msg_id.clone()),
                            tags,
                            owner: "human:owner".into(),
                            body,
                        },
                        CommitOp::PutEdge {
                            actor: "human:owner".into(),
                            src: msg_id.clone(),
                            dst: Handle::Node(root_id.clone()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            if !with_hooks {
                let committed = res.nodes.iter().find(|n| n.id == msg_id).unwrap();
                let cleared =
                    resolve_human_reply_waits_in_store(&st, &human("owner"), committed, &[])
                        .unwrap();
                assert_eq!(cleared, 2, "[{mode}/{name}] expected 2 cleared nodes");
            }
            let tn = st.node_get(&task_id).unwrap().unwrap();
            assert!(!tn.has_tag("waiting:human:owner"), "[{mode}/{name}] task wait must clear");
            assert!(
                !tn.tags.iter().any(|t| t.starts_with(ATTENTION_TAG_PREFIX)),
                "[{mode}/{name}] attention tag must clear"
            );
            assert!(
                !st.node_get(&ask_id).unwrap().unwrap().has_tag("waiting:human:owner"),
                "[{mode}/{name}] ask wait must clear"
            );
            let evs = st.events_since(before, None).unwrap();
            let resolved = events_of(&evs, EVENT_WAIT_RESOLVED);
            assert_eq!(resolved.len(), 2, "[{mode}/{name}] expected 2 wait.resolved events");
            assert!(resolved.iter().all(|e| e.payload["reason"] == json!(WAIT_REASON_REPLIED)));
        }
    }
}

#[tokio::test]
async fn store_reply_structured_decision_validation_persistence_and_schema() {
    use impromptu_swarm::{
        check_side_question_tool_call, classify_human_attention, infer_default_human_attention,
        AttentionReason, WaitingGraphSchemas,
    };
    use impromptu_core::tool::{DoorClass, FuncToolExt};

    let st = setup_store(in_memory_store());
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_human(&st, "alice");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_swarm_schemas_on_store(&st).unwrap();
    st.register_schema_provider(&impromptu_store::CoreSchemaProvider(WaitingGraphSchemas)).unwrap();
    st.register_schema_provider(&impromptu_store::CoreSchemaProvider(
        impromptu_services::inbox::InboxGraphSchemas,
    ))
    .unwrap();
    for kind in ["actor", "agent", "human"] {
        let _ = st.register_node_schema(impromptu_store::NodeSchema::new(
            impromptu_store::NodeKind::new(kind).unwrap(),
        ));
    }
    st.set_enforce_registered_schemas(true).unwrap();

    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("msg-dec-root".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "How should we roll out v2?", "channel": "main" }),
            expected_version: None,
        },
    )
    .unwrap();

    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &StoreRouter::new(st.clone(), agent("lead")));
    let tool = ctx.funcs.iter().find(|f| f.name == "store_reply").expect("store_reply tool");

    // 1. JSON Schema exposes `decision` cleanly with no `oneOf` or `const` (OpenAPI 3.0 / Gemini-safe).
    let schema = tool.tool_schema().expect("store_reply schema");
    let params = &schema["parameters"];
    assert!(
        params["properties"].get("decision").is_some(),
        "store_reply schema must expose decision property: {params}"
    );
    fn assert_no_one_of_or_const(v: &Value, path: &str) {
        match v {
            Value::Object(map) => {
                assert!(!map.contains_key("oneOf"), "forbidden oneOf at {path}: {v}");
                assert!(!map.contains_key("const"), "forbidden const at {path}: {v}");
                for (k, child) in map {
                    assert_no_one_of_or_const(child, &format!("{path}.{k}"));
                }
            }
            Value::Array(arr) => {
                for (i, child) in arr.iter().enumerate() {
                    assert_no_one_of_or_const(child, &format!("{path}[{i}]"));
                }
            }
            _ => {}
        }
    }
    assert_no_one_of_or_const(params, "store_reply.parameters");

    // 2. Valid structured decision via `store_reply` persists `body.decision`, trims/dedups options,
    //    normalizes blank optional fields to omitted, does not emit `answer`/`resolved_at`, and
    //    auto-classifies `attention:decision` under strict schema enforcement.
    let before = st.head_seq().unwrap();
    let out = tool
        .invoke(
            Input::new(
                "store_reply",
                Event::new(
                    "tool.call",
                    json!({
                        "thread_id": "msg-dec-root",
                        "node_id": "msg-dec-root",
                        "body": "Two rollout options; recommending Canary 50%.",
                        "waiting_on": ["human:alice"],
                        "decision": {
                            "question": "  Which rollout window should we use?  ",
                            "why_blocked": "  Cutover requires operator sign-off.  ",
                            "options": [" Canary 10% ", "Canary 50%", "Canary 10%"],
                            "recommendation": "   Canary 50%  "
                        }
                    }),
                ),
                1,
            ),
            None,
        )
        .await
        .expect("valid structured decision reply must succeed");
    let out_json: Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
    let msg_id = out_json["message"]["id"].as_str().unwrap().to_string();
    let persisted = st.node_get(&msg_id).unwrap().unwrap();
    assert!(
        persisted.body.get("decision").is_none(),
        "canonical reply(decision=...) must not dual-write message.body.decision: {}",
        persisted.body
    );
    let dec_id = persisted.body["decision_id"]
        .as_str()
        .expect("message must record decision_id")
        .to_string();
    let dec_node = st.node_get(&dec_id).unwrap().expect("canonical Decision inbox node");
    assert!(dec_node.has_tag("inbox") && dec_node.has_tag("decision:v1"));
    assert!(dec_node.has_tag("status:pending") && dec_node.has_tag("attention:decision"));
    assert_eq!(dec_node.body["inbox_kind"], "decision_request");
    assert_eq!(dec_node.body["decision_status"], "open");
    assert_eq!(
        dec_node.body["decision_packet"],
        json!({
            "headline": "Which rollout window should we use?",
            "context": "Cutover requires operator sign-off.",
            "options": [
                { "id": "opt_0", "label": "Canary 10%", "door": "two_way" },
                { "id": "opt_1", "label": "Canary 50%", "door": "two_way" }
            ],
            "recommended_option_id": "opt_1"
        })
    );
    assert!(dec_node.body.get("answer").is_none());
    assert!(dec_node.body.get("resolved_at").is_none());
    assert_eq!(
        st.edge_list_kind(Some(&dec_id), None, Some("inbox_for")).unwrap().len(),
        1
    );
    // Prove `infer_default_human_attention` classifies the canonical inbox node as `Decision`
    // even without an explicit `attention:*` tag, and preserves legacy `body.decision` messages.
    let mut untagged_dec = dec_node.clone();
    untagged_dec.tags.retain(|t| !t.starts_with("attention:"));
    assert_eq!(infer_default_human_attention(&untagged_dec), AttentionReason::Decision);
    let mut legacy_msg = persisted.clone();
    legacy_msg.tags.retain(|t| !t.starts_with("attention:"));
    legacy_msg.body["decision"] = json!({ "question": "Legacy?" });
    assert_eq!(infer_default_human_attention(&legacy_msg), AttentionReason::Decision);
    assert_eq!(classify_human_attention(&persisted), Some(AttentionReason::Decision));
    assert!(
        persisted.has_tag("attention:decision"),
        "reply must apply attention:decision tag: {:?}",
        persisted.tags
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(events_of(&evs, EVENT_WAIT_OPENED).iter().any(|e| {
        e.target == msg_id && e.payload["attention_reason"] == json!("decision")
    }));

    // Human picking an option via reply clears both `waiting:human:alice` and `attention:decision`.
    reply_in_store(
        &st,
        &human("alice"),
        ReplyReq {
            thread_id: Some("msg-dec-root".into()),
            body: "Canary 50%".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let after_pick = st.node_get(&msg_id).unwrap().unwrap();
    assert!(!after_pick.has_tag("waiting:human:alice"));
    assert!(!after_pick.has_tag("attention:decision"));
    assert_eq!(classify_human_attention(&after_pick), None);

    // Open-ended question (`options: []`) + blank optional fields normalized to omitted.
    let open_out = tool
        .invoke(
            Input::new(
                "store_reply",
                Event::new(
                    "tool.call",
                    json!({
                        "thread_id": "msg-dec-root",
                        "body": "What target date should we pick?",
                        "waiting_on": ["role:owner"],
                        "decision": {
                            "question": "What target date works best?",
                            "why_blocked": "   ",
                            "options": [],
                            "recommendation": ""
                        }
                    }),
                ),
                2,
            ),
            None,
        )
        .await
        .expect("open-ended structured decision with role:owner must succeed");
    let open_json: Value = serde_json::from_str(open_out.as_text().unwrap()).unwrap();
    let open_msg = st.node_get(open_json["message"]["id"].as_str().unwrap()).unwrap().unwrap();
    assert!(open_msg.body.get("decision").is_none());
    let open_dec_id = open_msg.body["decision_id"].as_str().unwrap();
    let open_dec = st.node_get(open_dec_id).unwrap().unwrap();
    assert_eq!(open_dec.body["decision_packet"]["headline"], "What target date works best?");
    assert_eq!(open_dec.body["decision_packet"]["context"], "What target date should we pick?");
    assert!(open_dec.body["decision_packet"].get("recommended_option_id").is_none());
    assert!(open_msg.has_tag("attention:decision"));

    // Typed canonical options[] + recommended_option_id FK + raw IDs allowed in evidence/details.
    let typed_out = tool
        .invoke(
            Input::new(
                "store_reply",
                Event::new(
                    "tool.call",
                    json!({
                        "thread_id": "msg-dec-root",
                        "body": "Pick rollout mode.",
                        "waiting_on": ["human:alice"],
                        "decision": {
                            "headline": "Choose rollout mode for task-831",
                            "context": "Staged keeps rollback quick on node-1.",
                            "if_ignored": "Release waits.",
                            "technical_details": "msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641",
                            "evidence": [{
                                "label": "Trace",
                                "kind": "log",
                                "url": "/logs/1",
                                "snippet": "node-1798423519450-25"
                            }],
                            "options": [
                                {
                                    "id": "staged",
                                    "label": "Staged",
                                    "summary": "10% first",
                                    "tradeoff": "Slower",
                                    "what_happens_next": "Starts canary",
                                    "door": "two_way"
                                },
                                {
                                    "id": "direct",
                                    "label": "Direct",
                                    "summary": "100% now",
                                    "tradeoff": "Riskier",
                                    "what_happens_next": "Cuts over immediately",
                                    "door": "one_way"
                                }
                            ],
                            "recommended_option_id": "staged",
                            "recommendation_rationale": "Lowest risk."
                        }
                    }),
                ),
                3,
            ),
            None,
        )
        .await
        .expect("typed canonical decision reply must succeed");
    let typed_json: Value = serde_json::from_str(typed_out.as_text().unwrap()).unwrap();
    let typed_msg = st.node_get(typed_json["message"]["id"].as_str().unwrap()).unwrap().unwrap();
    assert!(typed_msg.body.get("decision").is_none());
    let typed_dec = st.node_get(typed_msg.body["decision_id"].as_str().unwrap()).unwrap().unwrap();
    let parsed = impromptu_services::decision::Decision::from_node(&typed_dec).unwrap();
    assert_eq!(parsed.packet.recommended_option_id.as_deref(), Some("staged"));
    assert_eq!(parsed.packet.options.len(), 2);

    // 3. Human-wait requirement: empty, agent-only, or external-only `waiting_on` must fail closed.
    for bad_waits in [
        json!([]),
        json!(["agent:worker1"]),
        json!(["external:ci"]),
        json!(["role:reviewer"]),
    ] {
        let seq_before = st.head_seq().unwrap();
        let err = tool
            .invoke(
                Input::new(
                    "store_reply",
                    Event::new(
                        "tool.call",
                        json!({
                            "thread_id": "msg-dec-root",
                            "body": "Pick an option.",
                            "waiting_on": bad_waits,
                            "decision": { "question": "Pick one?" }
                        }),
                    ),
                    3,
                ),
                None,
            )
            .await
            .expect_err("decision without human waiting_on must fail closed");
        assert!(err.contains("human"), "expected human-wait error, got: {err}");
        assert_eq!(st.head_seq().unwrap(), seq_before);
    }

    // 4. `/btw` read-only side-question guard rejects decision + waiting_on, and `side_question: true`
    //    is rejected before `commit_side_question_reply` even with empty `waiting_on`.
    let btw_err = check_side_question_tool_call(
        "branch-sq-dec",
        "store_reply",
        DoorClass::TwoWay,
        &json!({
            "thread_id": "branch-sq-dec",
            "body": "Aside",
            "waiting_on": ["human:alice"],
            "decision": { "question": "Aside?" }
        }),
    )
    .expect_err("/btw tool guard must reject store_reply with waiting_on + decision");
    assert!(btw_err.contains("waiting_on"), "{btw_err}");

    let sq_req: ReplyReq = serde_json::from_value(json!({
        "thread_id": "msg-dec-root",
        "body": "Side question with decision",
        "side_question": true,
        "decision": { "question": "Should this fail?" }
    }))
    .expect("deserialize side_question ReplyReq with decision");
    let sq_err = reply_in_store(&st, &human("alice"), sq_req)
        .expect_err("side_question=true with decision must fail closed before early return");
    assert!(matches!(sq_err, impromptu_swarm::StoreError::BadRequest(_)), "{sq_err:?}");

    // Existing `/btw` side-question branch also rejects `decision` even when `waiting_on` is empty.
    let btw_branch = reply_in_store(
        &st,
        &human("alice"),
        ReplyReq {
            thread_id: Some("msg-dec-root".into()),
            body: "Quick aside?".into(),
            side_question: true,
            branch_id: Some("branch-sq-dec".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let in_sq_req: ReplyReq = serde_json::from_value(json!({
        "thread_id": btw_branch.branch.as_ref().unwrap().id,
        "body": "Reply on aside",
        "decision": { "question": "Pick one?" }
    }))
    .expect("deserialize in-branch ReplyReq with decision");
    let in_sq_err = reply_in_store(&st, &agent("lead"), in_sq_req)
        .expect_err("replying on side-question branch with decision must fail closed");
    assert!(matches!(in_sq_err, impromptu_swarm::StoreError::BadRequest(_)), "{in_sq_err:?}");

    // 5. Bounds, blank entries, control characters, and unknown fields all fail closed.
    let too_long_501 = "a".repeat(501);
    let too_long_161 = "b".repeat(161);
    let bad_decisions = [
        ("blank question", json!({ "question": "   " })),
        ("question > 500 chars", json!({ "question": too_long_501 })),
        ("question control char", json!({ "question": "Pick\x00one?" })),
        ("why_blocked > 500 chars", json!({ "question": "Ok?", "why_blocked": "w".repeat(501) })),
        ("why_blocked control char", json!({ "question": "Ok?", "why_blocked": "bad\x1b[31m" })),
        ("recommendation > 500 chars", json!({ "question": "Ok?", "recommendation": "r".repeat(501) })),
        ("recommendation control char", json!({ "question": "Ok?", "recommendation": "bad\x07" })),
        ("> 6 options", json!({ "question": "Ok?", "options": ["1", "2", "3", "4", "5", "6", "7"] })),
        ("blank option", json!({ "question": "Ok?", "options": ["A", "   "] })),
        ("option > 160 chars", json!({ "question": "Ok?", "options": [too_long_161] })),
        ("option control char", json!({ "question": "Ok?", "options": ["Line 1\nLine 2"] })),
        ("unknown field", json!({ "question": "Ok?", "answer": "sneaky" })),
        (
            "invalid recommended_option_id FK",
            json!({
                "question": "Pick one?",
                "options": [
                    { "id": "a", "label": "A" },
                    { "id": "b", "label": "B" }
                ],
                "recommended_option_id": "c"
            }),
        ),
        (
            "raw msg-uuid in headline",
            json!({ "question": "Approve msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641?" }),
        ),
        (
            "raw node-ts in context",
            json!({ "question": "Approve?", "why_blocked": "See node-1798423519450-25" }),
        ),
        (
            "backslash-relative evidence url",
            json!({
                "question": "Approve?",
                "evidence": [{ "label": "bad", "kind": "link", "url": "/\\evil.example" }]
            }),
        ),
    ];
    for (label, bad_dec) in bad_decisions {
        let seq_before = st.head_seq().unwrap();
        let res = tool
            .invoke(
                Input::new(
                    "store_reply",
                    Event::new(
                        "tool.call",
                        json!({
                            "thread_id": "msg-dec-root",
                            "body": "Decision needed.",
                            "waiting_on": ["human:alice"],
                            "decision": bad_dec,
                        }),
                    ),
                    4,
                ),
                None,
            )
            .await;
        assert!(res.is_err(), "[{label}] must fail closed, got {res:?}");
        assert_eq!(st.head_seq().unwrap(), seq_before, "[{label}] must commit nothing");
    }
}

#[test]
fn owner_blocked_human_reply_stamps_owner_replied_at_ms_and_never_auto_unblocks() {
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::{
        collect_residual_bottlenecks, resolve_human_reply_waits_in_store, DispatchLedger,
        TaskDispatchConfig, ATTENTION_TAG_PREFIX,
    };
    use impromptu_tasks::BlockedKind;
    use std::collections::{HashMap, HashSet};

    // Seed a store with a thread root and a task created directly in `blocked` (`stage_entered_ms`
    // absent) or any requested `(status, blocked_kind)` + initial wait tags.
    let seed_task = |with_hooks: bool,
                     status: TaskStatus,
                     blocked_kind: Option<BlockedKind>,
                     extra_body: Value,
                     waits: &[&str]|
     -> (Store, String, String) {
        let st = in_memory_store();
        configure_swarm_store(&st);
        st.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
        st.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
        if with_hooks {
            st.install_hook_plugin(&Swarm::default()).unwrap();
        }
        register_human(&st, "owner");
        register_human(&st, "alice");
        register_human(&st, "bob");
        register_agent(&st, "lead", &["lead"]);

        let root_id = "msg-owner-blk-root".to_string();
        st.node_put(
            &agent("lead"),
            NodePutReq {
                id: Some(root_id.clone()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "Owner sign-off thread",
                    "channel": "main",
                    "thread_id": root_id,
                    "created_at": 1_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
        let decision_id = if status == TaskStatus::Blocked && blocked_kind == Some(BlockedKind::Owner)
        {
            let did = "inbox_decision_owner_blk_seed".to_string();
            st.node_put(
                &agent("lead"),
                NodePutReq {
                    id: Some(did.clone()),
                    tags: vec![
                        "attention:decision".into(),
                        "decision:v1".into(),
                        "inbox".into(),
                        "status:pending".into(),
                    ],
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "pending",
                        "request_id": did,
                        "decision_kind": "approval",
                        "title": "Approve scoped owner hold?",
                        "prompt": "Approve scoped owner hold?",
                        "context": "Awaiting explicit owner sign-off.",
                        "requested_by": "agent:lead",
                        "created_at": 1_000,
                        "decision_status": "open",
                        "decision_packet": {
                            "headline": "Approve scoped owner hold?",
                            "context": "Awaiting explicit owner sign-off.",
                            "options": [
                                { "id": "approve", "label": "Approve", "door": "two_way" },
                                { "id": "defer", "label": "Defer", "door": "two_way" }
                            ],
                            "recommended_option_id": "approve"
                        }
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            Some(did)
        } else {
            None
        };
        let created = create_task_in_store(
            &st,
            &agent("lead"),
            TaskCreateReq {
                title: "Blocked owner hold task".into(),
                status: Some(status),
                blocked_kind,
                blocked_reason: (status == TaskStatus::Blocked)
                    .then(|| "Awaiting explicit owner sign-off.".into()),
                decision_id,
                thread_id: Some(root_id.clone()),
                channel: Some("main".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let task_id = created.task.id;
        if let Some(obj) = extra_body.as_object() {
            if !obj.is_empty() {
                st.commit_as(
                    &agent("lead"),
                    &[],
                    &[CommitOp::PatchNode {
                        id: task_id.clone(),
                        patch: extra_body,
                        actor: "agent:lead".into(),
                    }],
                )
                .unwrap();
            }
        }
        if !waits.is_empty() {
            set_waiting_on(
                &st,
                &agent("lead"),
                SetWaitingOnReq {
                    node_id: task_id.clone(),
                    set: Some(waits.iter().map(|s| (*s).to_string()).collect()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        (st, root_id, task_id)
    };

    // 1. Sole `waiting:human:owner` cleared on `blocked` + `blocked_kind = "owner"` stamps
    //    `owner_replied_at_ms` across all three entrypoints (sync `reply_in_store`, sync
    //    `resolve_human_reply_waits_in_store`, and async `.after` hook), while preserving
    //    `status:blocked` + `blocked_kind = "owner"` and adding no `waiting:agent:*` tag.
    for mode in ["reply_in_store", "sync_resolve", "after_hook"] {
        let with_hooks = mode == "after_hook";
        let (st, root_id, task_id) = seed_task(
            with_hooks,
            TaskStatus::Blocked,
            Some(BlockedKind::Owner),
            json!({}),
            &["human:owner"],
        );
        assert!(
            st.node_get(&task_id).unwrap().unwrap().body.get("stage_entered_ms").is_none(),
            "[{mode}] expected direct-create blocked task to omit stage_entered_ms"
        );
        if mode == "reply_in_store" {
            reply_in_store(
                &st,
                &human("owner"),
                ReplyReq {
                    body: "Go ahead with the scoped change.".into(),
                    thread_id: Some(root_id.clone()),
                    node_id: Some(task_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        } else {
            let msg_id = format!("msg-reply-{mode}");
            let res = st
                .commit_as(
                    &human("owner"),
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(msg_id.clone()),
                            tags: vec!["message".into(), "channel:main".into()],
                            owner: "human:owner".into(),
                            body: json!({
                                "body": "Go ahead with the scoped change.",
                                "thread_id": root_id,
                                "reply_to": root_id,
                                "node_id": task_id,
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "human:owner".into(),
                            src: msg_id.clone(),
                            dst: Handle::Node(root_id.clone()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            if mode == "sync_resolve" {
                let committed = res.nodes.iter().find(|n| n.id == msg_id).unwrap();
                let cleared =
                    resolve_human_reply_waits_in_store(&st, &human("owner"), committed, &[])
                        .unwrap();
                assert_eq!(cleared, 1, "[{mode}] expected task wait cleared");
            }
        }

        let tn = st.node_get(&task_id).unwrap().unwrap();
        assert!(!tn.has_tag("waiting:human:owner"), "[{mode}] human wait must clear");
        assert!(
            !tn.tags.iter().any(|t| t.starts_with(WAITING_TAG_PREFIX)),
            "[{mode}] must not leak waiting:agent:* or other wait tags: {:?}",
            tn.tags
        );
        assert!(
            !tn.tags.iter().any(|t| t.starts_with(ATTENTION_TAG_PREFIX)),
            "[{mode}] attention tag must clear: {:?}",
            tn.tags
        );
        assert!(tn.has_tag("status:blocked"), "[{mode}] must never auto-unblock");
        assert_eq!(tn.body["status"], json!("blocked"), "[{mode}] body.status preserved");
        assert_eq!(tn.body["blocked_kind"], json!("owner"), "[{mode}] blocked_kind preserved");
        let replied_at = tn
            .body
            .get("owner_replied_at_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        assert!(replied_at > 0, "[{mode}] expected positive owner_replied_at_ms, got {:?}", tn.body);

        // `dag_reconcile` still treats the task as a blocked owner hold (never auto-unblocks).
        let bottlenecks = collect_residual_bottlenecks(
            &TaskDispatchConfig::default(),
            std::slice::from_ref(&tn),
            &[],
            &DispatchLedger::default(),
            &HashSet::new(),
            &HashMap::new(),
            replied_at,
        );
        assert!(
            bottlenecks.is_empty(),
            "[{mode}] owner-blocked task must stay excluded from dispatch bottlenecks: {bottlenecks:?}"
        );
    }

    // 2. Partial human wait clear (`human:alice` + `human:bob`, or `human:alice` + `role:human`)
    //    must NOT stamp `owner_replied_at_ms` until the last human wait is cleared.
    for other_wait in ["human:bob", "role:human"] {
        let (st, root_id, task_id) = seed_task(
            true,
            TaskStatus::Blocked,
            Some(BlockedKind::Owner),
            json!({}),
            &["human:alice", other_wait],
        );
        reply_in_store(
            &st,
            &human("alice"),
            ReplyReq {
                body: "Alice answered.".into(),
                thread_id: Some(root_id.clone()),
                node_id: Some(task_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let after_alice = st.node_get(&task_id).unwrap().unwrap();
        assert!(!after_alice.has_tag("waiting:human:alice"));
        assert!(after_alice.has_tag(&format!("waiting:{other_wait}")));
        assert!(
            after_alice.body.get("owner_replied_at_ms").is_none(),
            "[other={other_wait}] partial clear must not stamp owner_replied_at_ms"
        );
        if other_wait == "human:bob" {
            reply_in_store(
                &st,
                &human("bob"),
                ReplyReq {
                    body: "Bob answered too.".into(),
                    thread_id: Some(root_id),
                    node_id: Some(task_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let after_bob = st.node_get(&task_id).unwrap().unwrap();
            assert!(
                after_bob.body.get("owner_replied_at_ms").and_then(Value::as_i64).is_some_and(|v| v > 0),
                "clearing final human wait must stamp owner_replied_at_ms"
            );
        }
    }

    // 3. Clearing last human wait while an autonomous `waiting:agent:lead` remains still stamps
    //    `owner_replied_at_ms` and keeps `waiting:agent:lead`.
    {
        let (st, root_id, task_id) = seed_task(
            false,
            TaskStatus::Blocked,
            Some(BlockedKind::Owner),
            json!({}),
            &["human:owner", "agent:lead"],
        );
        reply_in_store(
            &st,
            &human("owner"),
            ReplyReq {
                body: "Proceed.".into(),
                thread_id: Some(root_id),
                node_id: Some(task_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let tn = st.node_get(&task_id).unwrap().unwrap();
        assert!(!tn.has_tag("waiting:human:owner"));
        assert!(tn.has_tag("waiting:agent:lead"));
        assert!(
            tn.body.get("owner_replied_at_ms").and_then(Value::as_i64).is_some_and(|v| v > 0),
            "expected owner_replied_at_ms when only autonomous wait remains"
        );
    }

    // 4. Negative cases: non-owner `blocked_kind`, non-`blocked` status, empty `delta.removed`,
    //    and synthetic replies (including `[unblock] ` nudges) must NEVER stamp `owner_replied_at_ms`.
    for (label, status, bk, extra, waits) in [
        ("external-block", TaskStatus::Blocked, Some(BlockedKind::External), json!({}), &["human:owner"][..]),
        ("parked-block", TaskStatus::Blocked, Some(BlockedKind::Parked), json!({}), &["human:owner"][..]),
        ("in-progress-with-stale-bk", TaskStatus::InProgress, None, json!({ "blocked_kind": "owner" }), &["human:owner"][..]),
        ("needs-decision", TaskStatus::NeedsDecision, None, json!({}), &["human:owner"][..]),
        ("empty-removed", TaskStatus::Blocked, Some(BlockedKind::Owner), json!({}), &[][..]),
    ] {
        let (st, root_id, task_id) = seed_task(true, status, bk, extra, waits);
        reply_in_store(
            &st,
            &human("owner"),
            ReplyReq {
                body: "Reply text.".into(),
                thread_id: Some(root_id),
                node_id: Some(task_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let tn = st.node_get(&task_id).unwrap().unwrap();
        assert!(
            tn.body.get("owner_replied_at_ms").is_none(),
            "[{label}] must not stamp owner_replied_at_ms, got {:?}",
            tn.body
        );
    }

    // Synthetic `[task] ` / `[unblock] ` replies must not clear human waits or stamp owner_replied_at_ms.
    for (label, synth_text) in [
        ("synthetic-task", "[task] task-1 updated"),
        ("synthetic-unblock", "[unblock] Please investigate and unblock `task-1` (`blocked`, P2)."),
    ] {
        let (st, root_id, task_id) = seed_task(
            true,
            TaskStatus::Blocked,
            Some(BlockedKind::Owner),
            json!({}),
            &["human:owner"],
        );
        reply_in_store(
            &st,
            &human("owner"),
            ReplyReq {
                body: synth_text.into(),
                thread_id: Some(root_id),
                node_id: Some(task_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let tn = st.node_get(&task_id).unwrap().unwrap();
        assert!(tn.has_tag("waiting:human:owner"), "[{label}] must keep waiting:human:owner");
        assert!(
            tn.body.get("owner_replied_at_ms").is_none(),
            "[{label}] synthetic reply must not stamp owner_replied_at_ms"
        );
    }
}

#[test]
fn canonical_decision_reply_sync_clarify_reopen_decide_and_isolation() {
    use impromptu_store::{CommitOp, Handle};

    let packet = json!({
        "headline": "Allow startup-order fix?",
        "context": "Worker listener starts after online marker.",
        "options": [
            { "id": "a", "label": "Fix startup order + raise timeout", "door": "two_way" },
            { "id": "b", "label": "Fix startup order only", "door": "two_way" }
        ],
        "recommended_option_id": "b"
    });
    let seed_decision = |st: &Store, id: &str, task_id: &str, thread_id: &str, extra: Value| {
        let mut body = json!({
            "inbox_kind": "decision_request",
            "status": "pending",
            "attention_reason": "decision",
            "decision_kind": "choice",
            "decision_status": "open",
            "decision_packet": packet,
            "options": packet["options"],
            "requested_by": "agent:lead",
            "principal": "agent:lead",
            "target_ref": task_id,
            "thread_id": thread_id,
        });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        st.commit_as(
            &agent("lead"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec![
                        "inbox".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                        "decision:v1".into(),
                    ],
                    owner: "agent:lead".into(),
                    body,
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: id.into(),
                    dst: Handle::Node(task_id.into()),
                    kind: Some("inbox_for".into()),
                },
            ],
        )
        .unwrap();
    };
    let setup = || {
        let st = in_memory_store();
        configure_swarm_store(&st);
        st.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
        st.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
        st.install_hook_plugin(&Swarm::default()).unwrap();
        register_human(&st, "owner");
        register_human(&st, "bob");
        register_agent(&st, "lead", &["lead"]);
        st.commit_as(
            &human("owner"),
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-shared".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:owner".into(),
                body: json!({ "body": "Shared thread", "channel": "main" }),
            }],
        )
        .unwrap();
        for tid in ["task-831", "task-other"] {
            st.commit_as(
                &agent("lead"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(tid.into()),
                    tags: vec![
                        "task".into(),
                        "status:blocked".into(),
                        "waiting:human:owner".into(),
                        "attention:decision".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": tid,
                        "status": "blocked",
                        "blocked_kind": "owner",
                        "thread_id": "msg-shared",
                    }),
                }],
            )
            .unwrap();
        }
        st
    };

    // 1. Async hook path: "What is wiring?" -> Clarifying (isolated from task-other, skips
    //    computer-approval, quorum, and other-human-targeted decisions), agent reply -> Open with
    //    inline Q&A, "Choose B" -> Answered.
    let st = setup();
    seed_decision(&st, "inbox_decision_831", "task-831", "msg-shared", json!({}));
    seed_decision(&st, "inbox_decision_other", "task-other", "msg-shared", json!({}));
    seed_decision(
        &st,
        "inbox_decision_cu",
        "task-831",
        "msg-shared",
        json!({ "metadata": { "trigger": "host_session_open" } }),
    );
    seed_decision(
        &st,
        "inbox_decision_cu_safety",
        "task-831",
        "msg-shared",
        json!({ "metadata": { "trigger": "  safety_decision_require_confirmation " } }),
    );
    seed_decision(
        &st,
        "inbox_decision_non_cu",
        "task-831",
        "msg-shared",
        json!({ "metadata": { "trigger": "cron_schedule" } }),
    );
    seed_decision(
        &st,
        "inbox_decision_quorum",
        "task-831",
        "msg-shared",
        json!({ "required_approvals": 2 }),
    );
    seed_decision(
        &st,
        "inbox_decision_bob",
        "task-831",
        "msg-shared",
        json!({ "handles": ["human:bob"] }),
    );

    let post_msg = |st: &Store, id: &str, who: &Caller, text: &str, node_id: &str| {
        st.commit_as(
            who,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: who.principal.clone(),
                body: json!({
                    "body": text,
                    "channel": "main",
                    "thread_id": "msg-shared",
                    "node_id": node_id,
                }),
            }],
        )
        .unwrap();
    };

    post_msg(&st, "msg-q1", &human("owner"), "What is wiring?", "task-831");
    let d1 = st.node_get("inbox_decision_831").unwrap().unwrap();
    assert_eq!(d1.body["decision_status"], "clarifying");
    assert!(d1.has_tag("decision:v1"));
    assert_eq!(d1.body["decision_packet"]["options"].as_array().unwrap().len(), 2);
    assert_eq!(d1.body["clarifications"][0]["question"], "What is wiring?");
    assert!(st.node_get("task-831").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert_eq!(
        st.node_get("inbox_decision_non_cu").unwrap().unwrap().body["decision_status"],
        "clarifying",
        "non-computer metadata.trigger must not be skipped"
    );
    for untouched in [
        "inbox_decision_other",
        "inbox_decision_cu",
        "inbox_decision_cu_safety",
        "inbox_decision_quorum",
        "inbox_decision_bob",
    ]
    {
        assert_eq!(
            st.node_get(untouched).unwrap().unwrap().body["decision_status"],
            "open",
            "{untouched} must stay untouched"
        );
    }

    // Synthetic agent status post must NOT reopen Clarifying.
    post_msg(&st, "msg-synth", &agent("lead"), "[task] updated note", "task-831");
    assert_eq!(
        st.node_get("inbox_decision_831").unwrap().unwrap().body["decision_status"],
        "clarifying"
    );

    // Real agent reply reopens Clarifying -> Open with Q&A inline.
    post_msg(
        &st,
        "msg-a1",
        &agent("lead"),
        "Wiring is startup setup code connecting components.",
        "task-831",
    );
    let d2 = st.node_get("inbox_decision_831").unwrap().unwrap();
    assert_eq!(d2.body["decision_status"], "open");
    assert!(d2.has_tag("decision:v1"));
    assert_eq!(
        d2.body["clarifications"][0]["answer"],
        "Wiring is startup setup code connecting components."
    );
    assert!(st.node_get("task-831").unwrap().unwrap().has_tag("waiting:human:owner"));

    // "Go with B, right?" is a confirmation question -> stays Clarifying.
    post_msg(&st, "msg-q2", &human("owner"), "Go with B, right?", "task-831");
    assert_eq!(
        st.node_get("inbox_decision_831").unwrap().unwrap().body["decision_status"],
        "clarifying"
    );
    assert!(st.node_get("task-831").unwrap().unwrap().has_tag("waiting:human:owner"));

    // "Choose B" -> Answered, clears wait on task-831, leaves task-other & guarded items open.
    post_msg(&st, "msg-d1", &human("owner"), "Choose B", "task-831");
    let d3 = st.node_get("inbox_decision_831").unwrap().unwrap();
    assert_eq!(d3.body["decision_status"], "answered");
    assert_eq!(d3.body["status"], "responded");
    assert_eq!(d3.body["chosen_option_id"], "b");
    assert_eq!(d3.body["answer_text"], "Choose B");
    assert_eq!(d3.body["answered_by"], "human:owner");
    assert!(!st.node_get("task-831").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(st.node_get("task-831").unwrap().unwrap().has_tag("status:blocked"));
    for untouched in
        ["inbox_decision_other", "inbox_decision_cu", "inbox_decision_quorum", "inbox_decision_bob"]
    {
        assert_eq!(
            st.node_get(untouched).unwrap().unwrap().body["decision_status"],
            "open",
            "{untouched} must stay open after decide"
        );
    }

    // 2. URL/code/blockquote `?` and explicit decision + trailing question classify as Decide.
    for (idx, text) in [
        "See https://example.com/run?id=1 and ship it",
        "Use `foo?` and go ahead",
        "> What is wiring?\n\nGo with recommended",
        "Choose B. Can you also update the docs?",
        "Approved, can you also add a test?",
        "Option B",
        "Option B. Can you also add a test?",
    ]
    .into_iter()
    .enumerate()
    {
        let st = setup();
        seed_decision(&st, "inbox_decision_831", "task-831", "msg-shared", json!({}));
        post_msg(&st, &format!("msg-dec-{idx}"), &human("owner"), text, "task-831");
        let dn = st.node_get("inbox_decision_831").unwrap().unwrap();
        assert_eq!(dn.body["decision_status"], "answered", "expected Decide for: {text}");
        assert!(!st.node_get("task-831").unwrap().unwrap().has_tag("waiting:human:owner"));
    }

    // 3. P1.4: option-prefixed clarifying questions and `..., or ...?` stay Clarifying.
    for (idx, text) in [
        "Option A looks risky. Why did we pick it?",
        "Option B mentions wiring. What is that?",
        "Option A, does it break rollback?",
        "Option A, or Option B?",
        "Go with A, or B?",
    ]
    .into_iter()
    .enumerate()
    {
        let st = setup();
        seed_decision(&st, "inbox_decision_831", "task-831", "msg-shared", json!({}));
        post_msg(&st, &format!("msg-cl-{idx}"), &human("owner"), text, "task-831");
        let dn = st.node_get("inbox_decision_831").unwrap().unwrap();
        assert_eq!(dn.body["decision_status"], "clarifying", "expected Clarify for: {text}");
        assert!(st.node_get("task-831").unwrap().unwrap().has_tag("waiting:human:owner"));
    }

    // 4. P1.2 & P2.5: full ApprovalPolicy gating (proposed_by, candidate_approvers, malformed
    //    required_approvals) and awaits-edge-only targeting skip auto-answer.
    let st = setup();
    seed_decision(
        &st,
        "inbox_decision_prop",
        "task-831",
        "msg-shared",
        json!({ "proposed_by": "human:owner" }),
    );
    seed_decision(
        &st,
        "inbox_decision_cand",
        "task-831",
        "msg-shared",
        json!({ "candidate_approvers": ["human:bob"] }),
    );
    seed_decision(
        &st,
        "inbox_decision_bad_req",
        "task-831",
        "msg-shared",
        json!({ "required_approvals": "2" }),
    );
    seed_decision(&st, "inbox_decision_awaits_bob", "task-831", "msg-shared", json!({}));
    st.commit_as(
        &agent("lead"),
        &[],
        &[CommitOp::PutEdge {
            actor: "agent:lead".into(),
            src: "inbox_decision_awaits_bob".into(),
            dst: Handle::Human("bob".into()),
            kind: Some(impromptu_swarm::EDGE_KIND_AWAITS.into()),
        }],
    )
    .unwrap();
    post_msg(&st, "msg-approve-guarded", &human("owner"), "Approved", "task-831");
    for id in [
        "inbox_decision_prop",
        "inbox_decision_cand",
        "inbox_decision_bad_req",
        "inbox_decision_awaits_bob",
    ] {
        assert_eq!(
            st.node_get(id).unwrap().unwrap().body["decision_status"],
            "open",
            "{id} must not auto-answer"
        );
    }

    // 5. P2.4: explicit unknown option_id fails closed instead of degrading to other_direction.
    let st = setup();
    seed_decision(&st, "inbox_decision_831", "task-831", "msg-shared", json!({}));
    st.commit_as(
        &human("owner"),
        &[],
        &[CommitOp::PutNode {
            id: Some("msg-bad-oid".into()),
            tags: vec!["message".into(), "channel:main".into()],
            owner: "human:owner".into(),
            body: json!({
                "body": "Go with this one",
                "option_id": "nonexistent",
                "channel": "main",
                "thread_id": "msg-shared",
                "node_id": "task-831",
            }),
        }],
    )
    .unwrap();
    assert_eq!(
        st.node_get("inbox_decision_831").unwrap().unwrap().body["decision_status"],
        "open"
    );

    // 6. P1.3: dual-thread topology — agent chatter on internal worker thread must NOT hijack
    //    a Clarifying decision bound to an explicit owner thread_id.
    let st = setup();
    for root in ["t-owner", "t-work"] {
        st.commit_as(
            &human("owner"),
            &[],
            &[CommitOp::PutNode {
                id: Some(root.into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:owner".into(),
                body: json!({ "body": root, "channel": "main" }),
            }],
        )
        .unwrap();
    }
    st.commit_as(
        &agent("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-dual".into()),
            tags: vec![
                "task".into(),
                "status:blocked".into(),
                "waiting:human:owner".into(),
                "attention:decision".into(),
            ],
            owner: "agent:lead".into(),
            body: json!({
                "title": "Dual thread task",
                "status": "blocked",
                "blocked_kind": "owner",
                "origin_thread_id": "t-owner",
                "thread_id": "t-work",
            }),
        }],
    )
    .unwrap();
    seed_decision(&st, "inbox_decision_dual", "task-dual", "t-owner", json!({}));
    st.commit_as(
        &human("owner"),
        &[],
        &[CommitOp::PutNode {
            id: Some("msg-dual-q".into()),
            tags: vec!["message".into(), "channel:main".into()],
            owner: "human:owner".into(),
            body: json!({
                "body": "What is wiring?",
                "channel": "main",
                "thread_id": "t-owner",
                "node_id": "task-dual",
            }),
        }],
    )
    .unwrap();
    assert_eq!(
        st.node_get("inbox_decision_dual").unwrap().unwrap().body["decision_status"],
        "clarifying"
    );
    for (mid, body) in [
        (
            "msg-work-1",
            json!({ "body": "Checking logs now", "channel": "main", "thread_id": "t-work" }),
        ),
        (
            "msg-work-2",
            json!({
                "body": "Still checking logs",
                "channel": "main",
                "thread_id": "t-work",
                "node_id": "task-dual",
            }),
        ),
    ] {
        st.commit_as(
            &agent("lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some(mid.into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "agent:lead".into(),
                body,
            }],
        )
        .unwrap();
        let dd = st.node_get("inbox_decision_dual").unwrap().unwrap();
        assert_eq!(dd.body["decision_status"], "clarifying", "{mid} must not reopen");
        assert!(dd.body["clarifications"][0]["answer"].is_null(), "{mid} must not set answer");
    }
    st.commit_as(
        &agent("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("msg-owner-ans".into()),
            tags: vec!["message".into(), "channel:main".into()],
            owner: "agent:lead".into(),
            body: json!({
                "body": "Startup listener registration.",
                "channel": "main",
                "thread_id": "t-owner",
            }),
        }],
    )
    .unwrap();
    let dd_open = st.node_get("inbox_decision_dual").unwrap().unwrap();
    assert_eq!(dd_open.body["decision_status"], "open");
    assert_eq!(dd_open.body["clarifications"][0]["answer"], "Startup listener registration.");
}

#[tokio::test]
async fn store_reply_caps_agent_human_wait_body_at_1500_chars_with_scannable_guidance() {
    use impromptu_core::{Context, Event, Input};
    use impromptu_swarm::{register_swarm_domain_tools, MAX_HUMAN_WAIT_REPLY_CHARS};

    assert_eq!(MAX_HUMAN_WAIT_REPLY_CHARS, 1_500);

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();
    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("msg-cap-root".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "Opening thread", "channel": "main" }),
            expected_version: None,
        },
    )
    .unwrap();

    let mut agent_ctx = Context::new();
    register_swarm_domain_tools(&mut agent_ctx, &StoreRouter::new(st.clone(), agent("lead")));
    let mut human_ctx = Context::new();
    register_swarm_domain_tools(&mut human_ctx, &StoreRouter::new(st.clone(), human("alice")));

    async fn invoke_reply(ctx: &Context, args: Value) -> Result<impromptu_core::Output, String> {
        let tool = ctx.funcs.iter().find(|f| f.name == "store_reply").expect("store_reply");
        tool.invoke(Input::new("store_reply", Event::new("tool.call", args), 1), None).await
    }

    // (a) Boundary: 1,500 multi-byte UTF-8 chars (> 1,500 bytes) with surrounding whitespace
    // passes; 1,501 trimmed chars fails with 0 message/wait/decision writes committed.
    let ok_utf8 = format!("  \n{}\t  ", "é".repeat(MAX_HUMAN_WAIT_REPLY_CHARS));
    assert!(ok_utf8.trim().len() > MAX_HUMAN_WAIT_REPLY_CHARS);
    assert_eq!(ok_utf8.trim().chars().count(), MAX_HUMAN_WAIT_REPLY_CHARS);
    invoke_reply(
        &agent_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": ok_utf8,
            "waiting_on": ["human:alice"],
        }),
    )
    .await
    .expect("1,500 trimmed multi-byte UTF-8 chars must pass");

    let over_1501 = format!("  {}  ", "—".repeat(MAX_HUMAN_WAIT_REPLY_CHARS + 1));
    assert_eq!(over_1501.trim().chars().count(), MAX_HUMAN_WAIT_REPLY_CHARS + 1);
    let seq_before = st.head_seq().unwrap();
    let msgs_before = st
        .node_query(NodeQuery { tags: vec!["message".into()], ..Default::default() })
        .unwrap()
        .len();
    let inbox_before = st
        .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
        .unwrap()
        .len();
    let err = invoke_reply(
        &agent_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": over_1501,
            "waiting_on": ["human:alice"],
            "decision": {
                "question": "Pick rollout mode?",
                "options": [
                    { "id": "a", "label": "Canary" },
                    { "id": "b", "label": "Full" }
                ],
                "recommended_option_id": "a"
            }
        }),
    )
    .await
    .expect_err("1,501 trimmed chars with human wait must fail before posting");
    assert!(err.starts_with("store_reply not posted:"), "{err}");
    assert!(err.contains("1501"), "{err}");
    assert!(err.contains("1500"), "{err}");
    assert!(err.contains("Context"), "{err}");
    assert!(err.contains("Situations") || err.contains("Options"), "{err}");
    assert!(err.contains("Ask"), "{err}");
    assert!(err.contains("waiting_on: []"), "{err}");
    assert!(err.contains("decision.technical_details"), "{err}");
    assert!(!err.contains("<details>"), "must not recommend raw <details> HTML: {err}");
    assert_eq!(st.head_seq().unwrap(), seq_before, "reject must commit zero events/wait.opened");
    assert_eq!(
        st.node_query(NodeQuery { tags: vec!["message".into()], ..Default::default() })
            .unwrap()
            .len(),
        msgs_before,
        "reject must commit zero message nodes"
    );
    assert_eq!(
        st.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
            .unwrap()
            .len(),
        inbox_before,
        "reject must commit zero decision:v1 inbox nodes"
    );

    // Concise <= 1,500-char body paired with a > 1,500-char decision.technical_details still passes.
    let long_details = "log-line\n".repeat(400);
    assert!(long_details.chars().count() > MAX_HUMAN_WAIT_REPLY_CHARS);
    invoke_reply(
        &agent_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": "Context: canary ready. Ask: approve rollout?",
            "waiting_on": ["human:alice"],
            "decision": {
                "question": "Approve canary rollout?",
                "options": [
                    { "id": "yes", "label": "Approve" },
                    { "id": "no", "label": "Hold" }
                ],
                "recommended_option_id": "yes",
                "technical_details": long_details
            }
        }),
    )
    .await
    .expect("concise body with > 1,500-char decision.technical_details must pass");

    // (b) All human wait targets (human:<id>, role:human, role:owner, role:admin — including mixed
    // with agent:*) reject over cap, while short 1-line asks without headings pass.
    for targets in [
        vec!["human:owner"],
        vec!["role:human"],
        vec!["role:owner"],
        vec!["role:admin"],
        vec!["agent:reviewer", "human:alice"],
        vec!["agent:lead", "role:owner"],
    ] {
        let seq_before = st.head_seq().unwrap();
        let err = invoke_reply(
            &agent_ctx,
            json!({
                "thread_id": "msg-cap-root",
                "body": "x".repeat(MAX_HUMAN_WAIT_REPLY_CHARS + 1),
                "waiting_on": targets,
            }),
        )
        .await
        .expect_err("human wait target over cap must reject");
        assert!(err.starts_with("store_reply not posted:"), "{err}");
        assert_eq!(st.head_seq().unwrap(), seq_before);
    }
    invoke_reply(
        &agent_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": "needs @owner input",
            "waiting_on": ["human:alice"],
        }),
    )
    .await
    .expect("short 1-line human-wait ask without headings must pass");

    // (c) Non-human waits, waiting_on: [], and omitted waiting_on non-ask updates pass over cap.
    let over_update = "Status update line. ".repeat(100);
    assert!(over_update.trim().chars().count() > MAX_HUMAN_WAIT_REPLY_CHARS);
    for targets in [
        vec!["agent:worker-1"],
        vec!["role:lead"],
        vec!["role:reviewer"],
        vec!["external:ci"],
        vec![],
    ] {
        invoke_reply(
            &agent_ctx,
            json!({
                "thread_id": "msg-cap-root",
                "body": over_update,
                "waiting_on": targets,
            }),
        )
        .await
        .expect("non-human or empty waiting_on over cap must pass");
    }
    invoke_reply(
        &agent_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": over_update,
        }),
    )
    .await
    .expect("omitted waiting_on routine update over cap must pass");

    // (d) Human caller via store_reply and direct reply_in_store pass over cap.
    invoke_reply(
        &human_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": "h".repeat(MAX_HUMAN_WAIT_REPLY_CHARS + 200),
            "waiting_on": ["human:alice"],
        }),
    )
    .await
    .expect("human caller via store_reply over cap must pass");

    reply_in_store(
        &st,
        &agent("lead"),
        ReplyReq {
            thread_id: Some("msg-cap-root".into()),
            body: "d".repeat(MAX_HUMAN_WAIT_REPLY_CHARS + 200),
            waiting_on: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .expect("direct reply_in_store over cap must stay uncapped");

    // (e) Malformed waiting_on and decision without a human wait fall through to canonical
    // BadRequest errors even when body exceeds 1,500 chars.
    let bad_wait_err = invoke_reply(
        &agent_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": "m".repeat(MAX_HUMAN_WAIT_REPLY_CHARS + 50),
            "waiting_on": ["not_a_valid_target"],
        }),
    )
    .await
    .expect_err("malformed waiting_on must fail with canonical BadRequest");
    assert!(
        !bad_wait_err.starts_with("store_reply not posted:"),
        "malformed waiting_on must fall through to canonical BadRequest, got: {bad_wait_err}"
    );
    assert!(
        bad_wait_err.contains("invalid wait target")
            && bad_wait_err.contains("not_a_valid_target"),
        "expected canonical waiting_on BadRequest, got: {bad_wait_err}"
    );

    let dec_no_human_err = invoke_reply(
        &agent_ctx,
        json!({
            "thread_id": "msg-cap-root",
            "body": "n".repeat(MAX_HUMAN_WAIT_REPLY_CHARS + 50),
            "waiting_on": ["agent:reviewer"],
            "decision": { "question": "Should we proceed?" },
        }),
    )
    .await
    .expect_err("decision without human wait must fail with canonical BadRequest");
    assert!(
        !dec_no_human_err.starts_with("store_reply not posted:"),
        "decision without human wait must fall through to validate_reply_decision, got: {dec_no_human_err}"
    );
    assert!(
        dec_no_human_err.contains("decision requires waiting_on to include at least one human target"),
        "expected canonical decision BadRequest, got: {dec_no_human_err}"
    );
}

#[test]
fn task_review_and_terminal_close_clear_thread_message_reviewer_waits() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::EDGE_KIND_AWAITS;

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "rev1", &["reviewer"]);
    register_agent(&st, "rev2", &["reviewer"]);
    register_human(&st, "alice");

    // 1. Task with required_approvals=2 and NO waiting:* tags on the task node itself.
    let thread_id = "fw-thread-rev-cleanup".to_string();
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::PutNode {
            id: Some(thread_id.clone()),
            tags: vec!["message".into()],
            owner: "agent:worker1".into(),
            body: json!({ "body": "Task thread root" }),
        }],
    )
    .unwrap();
    let created = create_task_in_store(
        &st,
        &agent("worker1"),
        TaskCreateReq {
            title: "Thread reviewer wait cleanup".into(),
            owner: Some("agent:worker1".into()),
            status: Some(TaskStatus::InReview),
            required_approvals: Some(2),
            thread_id: Some(thread_id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id.clone();
    assert!(st
        .node_get(&tid)
        .unwrap()
        .unwrap()
        .tags
        .iter()
        .all(|t| !t.starts_with(WAITING_TAG_PREFIX)));

    let m1 = reply_in_store(
        &st,
        &agent("worker1"),
        ReplyReq {
            thread_id: Some(thread_id.clone()),
            body: "Ready for review and owner note".into(),
            waiting_on: vec!["role:reviewer".into(), "agent:rev1".into(), "human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message
    .id;
    let m2 = reply_in_store(
        &st,
        &agent("worker1"),
        ReplyReq {
            thread_id: Some(thread_id.clone()),
            body: "Follow-up ping for pool review".into(),
            waiting_on: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message
    .id;
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::PutNode {
            id: Some("msg-other-task".into()),
            tags: vec!["message".into(), "waiting:role:reviewer".into()],
            owner: "agent:worker1".into(),
            body: json!({ "body": "Other task", "thread_id": thread_id, "task_id": "task-other" }),
        }],
    )
    .unwrap();

    // Partial 1/2 approve clears only agent:rev1, preserving waiting:role:reviewer & human:alice.
    let r1 = task_review(
        &st,
        &agent("rev1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("1/2".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r1.task.status, TaskStatus::InReview);
    let m1_mid = st.node_get(&m1).unwrap().unwrap();
    assert!(!m1_mid.has_tag("waiting:agent:rev1"));
    assert!(m1_mid.has_tag("waiting:role:reviewer"));
    assert!(m1_mid.has_tag("waiting:human:alice"));
    assert!(m1_mid.has_tag("attention:triage"));
    assert!(st.node_get(&m2).unwrap().unwrap().has_tag("waiting:role:reviewer"));

    // 2/2 approve hits quorum -> clears waiting:role:reviewer on m1 & m2 (with wake_via_lifecycle),
    // drops awaits->role:reviewer, preserves human:alice + attention:triage and msg-other-task.
    let before_r2 = st.head_seq().unwrap();
    let r2 = task_review(
        &st,
        &agent("rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("2/2".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r2.task.status, TaskStatus::Approved);
    let m1_after = st.node_get(&m1).unwrap().unwrap();
    assert!(!m1_after.has_tag("waiting:role:reviewer"));
    assert!(m1_after.has_tag("waiting:human:alice"));
    assert!(m1_after.has_tag("attention:triage"));
    let m2_after = st.node_get(&m2).unwrap().unwrap();
    assert!(!m2_after.has_tag("waiting:role:reviewer"));
    assert!(st.edge_list_kind(Some(&m2), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());
    assert!(st.node_get("msg-other-task").unwrap().unwrap().has_tag("waiting:role:reviewer"));
    let evs_r2 = st.events_since(before_r2, None).unwrap();
    let resolved_r2 = events_of(&evs_r2, EVENT_WAIT_RESOLVED);
    let m2_ev = resolved_r2
        .iter()
        .find(|e| e.target == m2)
        .expect("wait.resolved emitted for m2");
    assert_eq!(m2_ev.payload["reason"], WAIT_REASON_REVIEWED);
    assert_eq!(m2_ev.payload["wake_via_lifecycle"], true);

    // 2. Terminal transition (done) clears leftover waiting:role:reviewer on dedicated thread.
    let td_thread = "fw-thread-direct-close".to_string();
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::PutNode {
            id: Some(td_thread.clone()),
            tags: vec!["message".into()],
            owner: "agent:worker1".into(),
            body: json!({ "body": "Direct close thread root" }),
        }],
    )
    .unwrap();
    let t_done = create_task_in_store(
        &st,
        &agent("worker1"),
        TaskCreateReq {
            title: "Direct close".into(),
            owner: Some("agent:worker1".into()),
            status: Some(TaskStatus::InProgress),
            required_approvals: Some(0),
            thread_id: Some(td_thread.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let m_done = reply_in_store(
        &st,
        &agent("worker1"),
        ReplyReq {
            thread_id: Some(td_thread),
            body: "Stale review ping".into(),
            waiting_on: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message
    .id;
    update_task_in_store(
        &st,
        &human("alice"),
        &TasksConfig::default(),
        TaskUpdateReq {
            task_id: t_done.task.id,
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!st.node_get(&m_done).unwrap().unwrap().has_tag("waiting:role:reviewer"));

    // 3. Shared origin thread (thread_id == origin_thread_id) is left untouched on close.
    st.commit_as(
        &human("alice"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("shared-root".into()),
                tags: vec!["message".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Shared thread" }),
            },
            CommitOp::PutNode {
                id: Some("shared-rev-msg".into()),
                tags: vec!["message".into(), "waiting:role:reviewer".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Sibling review ping", "thread_id": "shared-root" }),
            },
            CommitOp::PutNode {
                id: Some("task-shared".into()),
                tags: vec!["task".into(), "status:done".into()],
                owner: "human:alice".into(),
                body: json!({
                    "title": "Shared-thread task",
                    "status": "done",
                    "required_approvals": 0,
                    "thread_id": "shared-root",
                    "origin_thread_id": "shared-root",
                }),
            },
        ],
    )
    .unwrap();
    assert!(st.node_get("shared-rev-msg").unwrap().unwrap().has_tag("waiting:role:reviewer"));
}

#[test]
fn decision_v1_resolution_clears_bidirectionally_linked_message_human_waits() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::EDGE_KIND_AWAITS;

    let st = in_memory_store();
    st.seed_owner("human:alice").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_human(&st, "alice");

    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("msg-dec-1".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Pick A or B?", "decision_id": "inbox_dec_1" }),
            },
            CommitOp::PutNode {
                id: Some("inbox_dec_1".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "open",
                    "title": "Pick A or B?",
                    "metadata": { "source": "swarm.reply", "message_id": "msg-dec-1" },
                }),
            },
        ],
    )
    .unwrap();
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "msg-dec-1".into(),
            add: vec!["human:alice".into(), "agent:worker1".into()],
            attention_reason: Some(impromptu_swarm::AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    set_waiting_on(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "inbox_dec_1".into(),
            add: vec!["human:alice".into()],
            attention_reason: Some(impromptu_swarm::AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();

    // Unrelated decision pointing metadata.message_id at msg-dec-1 must fail closed.
    st.commit_as(
        &human("alice"),
        &[],
        &[CommitOp::PutNode {
            id: Some("inbox_dec_spoof".into()),
            tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
            owner: "human:alice".into(),
            body: json!({
                "inbox_kind": "decision_request",
                "status": "responded",
                "decision_status": "answered",
                "resolved_by": "human:alice",
                "metadata": { "message_id": "msg-dec-1" },
            }),
        }],
    )
    .unwrap();
    let msg_still = st.node_get("msg-dec-1").unwrap().unwrap();
    assert!(msg_still.has_tag("waiting:human:alice"));
    assert!(msg_still.has_tag("attention:decision"));

    // Resolving the linked decision clears both inbox_dec_1 and msg-dec-1 human waits/attention/
    // awaits edges, keeps autonomous waiting:agent:worker1, and suppresses the duplicate wake.
    let before = st.head_seq().unwrap();
    st.commit_as(
        &human("alice"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("inbox_dec_1".into()),
                tags: vec![
                    "inbox".into(),
                    "decision:v1".into(),
                    "status:responded".into(),
                    "waiting:human:alice".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "responded",
                    "decision_status": "answered",
                    "resolved_by": "human:alice",
                    "metadata": { "source": "swarm.reply", "message_id": "msg-dec-1" },
                }),
            },
            CommitOp::EmitEvent {
                kind: "decision.resolved".into(),
                actor: "human:alice".into(),
                target: "inbox_dec_1".into(),
                payload: json!({
                    "node_id": "inbox_dec_1",
                    "status": "responded",
                    "decision_status": "answered",
                    "resolved_by": "human:alice",
                }),
            },
        ],
    )
    .unwrap();
    let dec_after = st.node_get("inbox_dec_1").unwrap().unwrap();
    assert!(!dec_after.has_tag("waiting:human:alice"));
    assert!(!dec_after.has_tag("attention:decision"));
    let msg_after = st.node_get("msg-dec-1").unwrap().unwrap();
    assert!(!msg_after.has_tag("waiting:human:alice"));
    assert!(!msg_after.has_tag("attention:decision"));
    assert!(msg_after.has_tag("waiting:agent:worker1"));
    let msg_awaits: Vec<String> = st
        .edge_list_kind(Some("msg-dec-1"), None, Some(EDGE_KIND_AWAITS))
        .unwrap()
        .into_iter()
        .map(|e| e.dst)
        .collect();
    assert_eq!(msg_awaits, vec!["agent:worker1"]);
    let evs = st.events_since(before, None).unwrap();
    let resolved = events_of(&evs, EVENT_WAIT_RESOLVED);
    let dec_evs: Vec<_> = resolved.iter().filter(|e| e.target == "inbox_dec_1").collect();
    let msg_evs: Vec<_> = resolved.iter().filter(|e| e.target == "msg-dec-1").collect();
    assert_eq!(dec_evs.len(), 1);
    assert_eq!(msg_evs.len(), 1);
    assert_ne!(dec_evs[0].payload.get("wake_via_lifecycle"), Some(&json!(true)));
    assert_eq!(msg_evs[0].payload["wake_via_lifecycle"], true);

    // When the decision node already had no waiting:* tag, msg-dec-2 still clears and carries the
    // primary wake (wake_via_lifecycle omitted).
    st.commit_as(
        &agent("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("msg-dec-2".into()),
            tags: vec!["message".into()],
            owner: "agent:lead".into(),
            body: json!({ "body": "Pick C or D?", "decision_id": "inbox_dec_2" }),
        }],
    )
    .unwrap();
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "msg-dec-2".into(),
            add: vec!["human:alice".into()],
            attention_reason: Some(impromptu_swarm::AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    let before2 = st.head_seq().unwrap();
    st.commit_as(
        &human("alice"),
        &[],
        &[CommitOp::PutNode {
            id: Some("inbox_dec_2".into()),
            tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
            owner: "human:alice".into(),
            body: json!({
                "inbox_kind": "decision_request",
                "status": "responded",
                "decision_status": "answered",
                "resolved_by": "human:alice",
                "metadata": { "message_id": "msg-dec-2" },
            }),
        }],
    )
    .unwrap();
    let msg2_after = st.node_get("msg-dec-2").unwrap().unwrap();
    assert!(!msg2_after.has_tag("waiting:human:alice"));
    assert!(!msg2_after.has_tag("attention:decision"));
    let evs2 = st.events_since(before2, None).unwrap();
    let resolved2 = events_of(&evs2, EVENT_WAIT_RESOLVED);
    let msg2_ev = resolved2.iter().find(|e| e.target == "msg-dec-2").expect("msg-dec-2 resolved");
    assert_ne!(msg2_ev.payload.get("wake_via_lifecycle"), Some(&json!(true)));
}

#[test]
fn v1_linked_decision_wait_clear_guard_resolves_reviewers_and_policy_grant_step2() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::{
        apply_policy_grant_follow_up, is_notice_dismissed, set_waiting_on_typed,
        validate_notice_snooze_dismiss, AttentionReason, WaitingError, EDGE_KIND_AWAITS,
        MAX_BRIEF_SNOOZE_HORIZON_MS,
    };

    let st = setup_full_swarm_store(Vec::new());
    st.seed_owner("human:alice").unwrap();
    register_human(&st, "alice");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "rev-a", &["reviewer"]);

    // 1. Oracle 1: bare `wait.clear` on a message linked to an open `decision:v1` fails closed
    //    with `decision_id`; non-human `cancel_linked_decision` is rejected; human
    //    `cancel_linked_decision: true` cancels without inventing `chosen_option_id`.
    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("msg-v1-1".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Choose A or B?", "decision_id": "inbox_v1_1" }),
            },
            CommitOp::PutNode {
                id: Some("inbox_v1_1".into()),
                tags: vec![
                    "inbox".into(),
                    "decision:v1".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "open",
                    "requested_by": "agent:lead",
                    "decision_packet": { "headline": "Choose A or B?", "options": [] },
                    "metadata": { "message_id": "msg-v1-1" },
                }),
            },
        ],
    )
    .unwrap();
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "msg-v1-1".into(),
            add: vec!["human:alice".into()],
            attention_reason: Some(AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    set_waiting_on(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "inbox_v1_1".into(),
            add: vec!["human:alice".into()],
            attention_reason: Some(AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();

    let bare_err = set_waiting_on_typed(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "msg-v1-1".into(),
            remove: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(bare_err, WaitingError::Conflict(_)), "{bare_err:?}");
    assert_eq!(bare_err.linked_decision_id(), Some("inbox_v1_1"));

    // Direct commit-level bare RemoveTags of waiting:human:alice also fails closed.
    let raw_err = st
        .commit_as(
            &human("alice"),
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "msg-v1-1".into(),
                    tags: vec!["waiting:human:alice".into(), "attention:decision".into()],
                    actor: "human:alice".into(),
                },
                CommitOp::DeleteEdge {
                    actor: "human:alice".into(),
                    src: "msg-v1-1".into(),
                    dst: impromptu_store::Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_AWAITS.into()),
                },
            ],
        )
        .unwrap_err();
    assert!(raw_err.to_string().contains("inbox_v1_1"), "{raw_err}");

    // P1-4: `PutNode` omitting `decision_id` (and dropping human wait) and `PatchNode` unlinking
    // `decision_id: null` both fail closed while the linked decision remains open.
    let put_strip_err = st
        .commit_as(
            &human("alice"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-v1-1".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "stripped" }),
                },
                CommitOp::DeleteEdge {
                    actor: "human:alice".into(),
                    src: "msg-v1-1".into(),
                    dst: impromptu_store::Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_AWAITS.into()),
                },
            ],
        )
        .unwrap_err();
    assert!(put_strip_err.to_string().contains("inbox_v1_1"), "{put_strip_err}");
    let patch_unlink_err = st
        .commit_as(
            &human("alice"),
            &[],
            &[CommitOp::PatchNode {
                id: "msg-v1-1".into(),
                patch: json!({ "decision_id": null }),
                actor: "human:alice".into(),
            }],
        )
        .unwrap_err();
    assert!(patch_unlink_err.to_string().contains("inbox_v1_1"), "{patch_unlink_err}");

    // Non-human cannot pass `cancel_linked_decision: true`.
    assert!(
        set_waiting_on_typed(
            &st,
            &agent("lead"),
            SetWaitingOnReq {
                node_id: "msg-v1-1".into(),
                remove: vec!["human:alice".into()],
                cancel_linked_decision: true,
                ..Default::default()
            },
        )
        .is_err()
    );
    assert_eq!(st.node_get("inbox_v1_1").unwrap().unwrap().body["decision_status"], "open");

    // Explicit human `cancel_linked_decision: true` cancels without `chosen_option_id`.
    set_waiting_on_typed(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "msg-v1-1".into(),
            remove: vec!["human:alice".into()],
            cancel_linked_decision: true,
            reason: Some("no longer needed".into()),
            ..Default::default()
        },
    )
    .expect("human cancel_linked_decision");
    let dec1 = st.node_get("inbox_v1_1").unwrap().unwrap();
    assert_eq!(dec1.body["status"], "cancelled");
    assert_eq!(dec1.body["decision_status"], "cancelled");
    assert!(dec1.body.get("chosen_option_id").is_none_or(serde_json::Value::is_null));
    assert!(!dec1.has_tag("waiting:human:alice"));
    assert!(!dec1.has_tag("attention:decision"));
    assert!(st.edge_list_kind(Some("inbox_v1_1"), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());
    let msg1 = st.node_get("msg-v1-1").unwrap().unwrap();
    assert!(!msg1.has_tag("waiting:human:alice"));
    assert!(!msg1.has_tag("attention:decision"));
    assert!(st.edge_list_kind(Some("msg-v1-1"), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());

    // 2. Answering a decision clears both nodes and writes `inbox --resolves--> node:<msg>`.
    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("msg-v1-2".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Ship it?", "decision_id": "inbox_v1_2" }),
            },
            CommitOp::PutNode {
                id: Some("inbox_v1_2".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "open",
                    "metadata": { "message_id": "msg-v1-2" },
                }),
            },
        ],
    )
    .unwrap();
    for (nid, who) in [("msg-v1-2", agent("lead")), ("inbox_v1_2", human("alice"))] {
        set_waiting_on(
            &st,
            &who,
            SetWaitingOnReq {
                node_id: nid.into(),
                add: vec!["human:alice".into()],
                attention_reason: Some(AttentionReason::Decision),
                ..Default::default()
            },
        )
        .unwrap();
    }
    st.commit_as(
        &human("alice"),
        &[],
        &[
            CommitOp::PatchNode {
                id: "inbox_v1_2".into(),
                patch: json!({
                    "status": "responded",
                    "decision_status": "answered",
                    "chosen_option_id": "yes",
                    "answered_by": "human:alice",
                }),
                actor: "human:alice".into(),
            },
            CommitOp::RemoveTags {
                id: "inbox_v1_2".into(),
                tags: vec!["status:pending".into()],
                actor: "human:alice".into(),
            },
            CommitOp::AddTags {
                id: "inbox_v1_2".into(),
                tags: vec!["status:responded".into()],
                actor: "human:alice".into(),
            },
            CommitOp::EmitEvent {
                kind: "decision.answered".into(),
                actor: "human:alice".into(),
                target: "inbox_v1_2".into(),
                payload: json!({ "node_id": "inbox_v1_2", "actor": "human:alice" }),
            },
        ],
    )
    .unwrap();
    for nid in ["msg-v1-2", "inbox_v1_2"] {
        let n = st.node_get(nid).unwrap().unwrap();
        assert!(!n.has_tag("waiting:human:alice"), "{nid} still waiting");
        assert!(!n.has_tag("attention:decision"), "{nid} still attention:decision");
        assert!(st.edge_list_kind(Some(nid), None, Some(EDGE_KIND_AWAITS)).unwrap().is_empty());
    }
    assert_eq!(
        st.edge_list_kind(Some("inbox_v1_2"), Some("node:msg-v1-2"), Some("resolves"))
            .unwrap()
            .len(),
        1
    );

    // 3. Oracle 3 + post-156601 P3: terminal task closure clears `waiting:role:reviewer` and
    //    named non-human `task.body.reviewers` waits on dedicated `task.thread_id` messages.
    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("thread-v1-t".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "[task] task-v1-t created", "task_id": "task-v1-t" }),
            },
            CommitOp::PutNode {
                id: Some("reply-v1-t".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "body": "Ready for review",
                    "thread_id": "thread-v1-t",
                    "task_id": "task-v1-t",
                }),
            },
            CommitOp::PutNode {
                id: Some("task-v1-t".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "title": "Review me",
                    "status": "in_review",
                    "thread_id": "thread-v1-t",
                    "reviewers": ["rev-a", "human:alice"],
                    "required_approvals": 0,
                }),
            },
        ],
    )
    .unwrap();
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "reply-v1-t".into(),
            add: vec!["role:reviewer".into(), "agent:rev-a".into(), "human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    // P1-1: non-owned open `inbox_for`-linked `decision:v1` is cancelled server-side on terminal
    // task close (clearing `waiting:*`, `attention:*`, and `awaits` without `chosen_option_id`).
    st.commit_as(
        &agent("worker1"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("inbox_v1_t_other".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "open",
                    "title": "Still needed?",
                }),
            },
            CommitOp::PutEdge {
                actor: "agent:worker1".into(),
                src: "inbox_v1_t_other".into(),
                dst: impromptu_store::Handle::Node("task-v1-t".into()),
                kind: Some("inbox_for".into()),
            },
        ],
    )
    .unwrap();
    set_waiting_on(
        &st,
        &human("alice"),
        SetWaitingOnReq {
            node_id: "inbox_v1_t_other".into(),
            add: vec!["human:alice".into()],
            attention_reason: Some(AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    st.commit_as(
        &agent("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-v1-t".into()),
            tags: vec!["task".into(), "status:done".into()],
            owner: "agent:lead".into(),
            body: json!({
                "title": "Review me",
                "status": "done",
                "thread_id": "thread-v1-t",
                "reviewers": ["rev-a", "human:alice"],
                "required_approvals": 0,
            }),
        }],
    )
    .unwrap();
    let reply_after = st.node_get("reply-v1-t").unwrap().unwrap();
    assert!(!reply_after.has_tag("waiting:role:reviewer"));
    assert!(!reply_after.has_tag("waiting:agent:rev-a"));
    assert!(reply_after.has_tag("waiting:human:alice"));
    let reply_awaits: Vec<String> = st
        .edge_list_kind(Some("reply-v1-t"), None, Some(EDGE_KIND_AWAITS))
        .unwrap()
        .into_iter()
        .map(|e| e.dst)
        .collect();
    assert_eq!(reply_awaits, vec!["human:alice"]);
    let other_dec = st.node_get("inbox_v1_t_other").unwrap().unwrap();
    assert_eq!(other_dec.body["status"], "cancelled");
    assert_eq!(other_dec.body["decision_status"], "cancelled");
    assert!(other_dec.body.get("chosen_option_id").is_none_or(serde_json::Value::is_null));
    assert!(!other_dec.has_tag("waiting:human:alice"));
    assert!(!other_dec.has_tag("attention:decision"));
    assert!(
        st.edge_list_kind(Some("inbox_v1_t_other"), None, Some(EDGE_KIND_AWAITS))
            .unwrap()
            .is_empty()
    );

    // 4. Canonical message `snoozed_until_ms` + revision-fenced `dismissed_at_ms`/`dismissed_rev`.
    let now_ms = st.now_ms();
    assert!(
        validate_notice_snooze_dismiss(
            &json!({ "snoozed_until_ms": now_ms + MAX_BRIEF_SNOOZE_HORIZON_MS + 1 }),
            now_ms,
            Some(1),
        )
        .is_err()
    );
    assert!(
        validate_notice_snooze_dismiss(&json!({ "dismissed_at_ms": now_ms }), now_ms, Some(1))
            .is_err()
    );
    assert!(
        validate_notice_snooze_dismiss(
            &json!({ "dismissed_at_ms": now_ms, "dismissed_rev": 5 }),
            now_ms,
            Some(1),
        )
        .is_err()
    );
    let m_cur = st.node_get("msg-v1-1").unwrap().unwrap();
    let next_rev = m_cur.version + 1;
    st.commit_as(
        &human("alice"),
        &[],
        &[CommitOp::PatchNode {
            id: "msg-v1-1".into(),
            patch: json!({
                "snoozed_until_ms": now_ms + 3_600_000,
                "dismissed_at_ms": now_ms,
                "dismissed_rev": next_rev,
            }),
            actor: "human:alice".into(),
        }],
    )
    .unwrap();
    assert!(is_notice_dismissed(&st.node_get("msg-v1-1").unwrap().unwrap()));
    st.commit_as(
        &human("alice"),
        &[],
        &[CommitOp::PatchNode {
            id: "msg-v1-1".into(),
            patch: json!({ "body": "Updated notice" }),
            actor: "human:alice".into(),
        }],
    )
    .unwrap();
    assert!(!is_notice_dismissed(&st.node_get("msg-v1-1").unwrap().unwrap()));

    // 5. Oracle 4 step 2: `apply_policy_grant_follow_up` clears ONLY the matching external grant
    //    wait, preserving unrelated `waiting:external:*` and actor waits, writes `resolves`, and
    //    advances `answered -> resolved` idempotently.
    let plain = in_memory_store();
    plain
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-pg-2".into()),
                    tags: vec![
                        "task".into(),
                        "status:blocked".into(),
                        "waiting:external:core-root-grant".into(),
                        "waiting:external:ci-green".into(),
                        "waiting:agent:worker1".into(),
                    ],
                    owner: "agent:worker1".into(),
                    body: json!({ "title": "Core task", "status": "blocked" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-pg-2".into()),
                    tags: vec![
                        "message".into(),
                        "waiting:human:alice".into(),
                        "attention:decision".into(),
                    ],
                    owner: "human:alice".into(),
                    body: json!({ "body": "Approve core", "decision_id": "inbox_pg_2" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_pg_2".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "responded",
                        "decision_status": "answered",
                        "answered_by": "human:alice",
                        "metadata": {
                            "policy_grant": {
                                "task_id": "task-pg-2",
                                "origin_message_id": "msg-pg-2",
                                "roots": ["core"],
                                "wait_target": "external:core-root-grant",
                            }
                        }
                    }),
                },
                CommitOp::PutNode {
                    id: Some("policy:flywheel.protected_root_approvals".into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "schema_version": 1,
                        "grants": [{
                            "task_id": "task-pg-2",
                            "origin_message_id": "msg-pg-2",
                            "roots": ["core"],
                            "granted_by": "human:alice",
                        }]
                    }),
                },
            ],
        )
        .unwrap();
    assert!(apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_2").unwrap());
    let t_after = plain.node_get("task-pg-2").unwrap().unwrap();
    assert!(!t_after.has_tag("waiting:external:core-root-grant"));
    assert!(t_after.has_tag("waiting:external:ci-green"));
    assert!(t_after.has_tag("waiting:agent:worker1"));
    assert_eq!(
        plain.node_get("inbox_pg_2").unwrap().unwrap().body["decision_status"],
        "resolved"
    );
    assert_eq!(
        plain
            .edge_list_kind(Some("inbox_pg_2"), Some("node:task-pg-2"), Some("resolves"))
            .unwrap()
            .len(),
        1
    );
    assert!(!apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_2").unwrap());

    // P1-5 & P2-4: `explicit_wait_target` cannot widen to unrelated `external:ci`, malformed
    // `schema_version: "bad"` is rejected, and unanswered/cancelled/external-store decisions with
    // `wait_target: "external:ci"` never strip `waiting:external:ci` on grant commit.
    assert!(!impromptu_swarm::is_matching_protected_root_wait_tag(
        "waiting:external:ci",
        &["core"],
        Some("external:ci"),
    ));
    plain
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PatchNode {
                id: "policy:flywheel.protected_root_approvals".into(),
                patch: json!({ "schema_version": "bad" }),
                actor: "store".into(),
            }],
        )
        .unwrap();
    assert!(apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_2").is_err());

    st.commit_as(
        &Caller::store(),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("task-pg-3".into()),
                tags: vec![
                    "task".into(),
                    "status:blocked".into(),
                    "waiting:external:core-root-grant".into(),
                    "waiting:external:ci".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({
                    "title": "Core task 3",
                    "status": "blocked",
                    "origin_message_id": "msg-pg-3",
                }),
            },
            CommitOp::PutNode {
                id: Some("inbox_pg_3_spoof".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "open",
                    "metadata": {
                        "policy_grant": {
                            "task_id": "task-pg-3",
                            "origin_message_id": "msg-pg-3",
                            "roots": ["core"],
                            "wait_target": "external:ci",
                        }
                    }
                }),
            },
            CommitOp::PutEdge {
                actor: "store".into(),
                src: "inbox_pg_3_spoof".into(),
                dst: impromptu_store::Handle::Node("task-pg-3".into()),
                kind: Some("inbox_for".into()),
            },
            CommitOp::PutNode {
                id: Some("inbox_pg_3_ext".into()),
                tags: vec![
                    "inbox".into(),
                    "decision:v1".into(),
                    "status:responded".into(),
                    "origin:external_store".into(),
                ],
                owner: "agent:worker1".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "responded",
                    "decision_status": "answered",
                    "metadata": {
                        "policy_grant": {
                            "task_id": "task-pg-3",
                            "origin_message_id": "msg-pg-3",
                            "roots": ["core"],
                            "wait_target": "external:ci",
                        }
                    }
                }),
            },
            CommitOp::PutEdge {
                actor: "store".into(),
                src: "inbox_pg_3_ext".into(),
                dst: impromptu_store::Handle::Node("task-pg-3".into()),
                kind: Some("inbox_for".into()),
            },
            CommitOp::PutNode {
                id: Some("policy:flywheel.protected_root_approvals".into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({
                    "schema_version": 1,
                    "grants": [{
                        "task_id": "task-pg-3",
                        "origin_message_id": "msg-pg-3",
                        "roots": ["core"],
                        "granted_by": "human:alice",
                    }]
                }),
            },
        ],
    )
    .unwrap();
    let t3 = st.node_get("task-pg-3").unwrap().unwrap();
    assert!(!t3.has_tag("waiting:external:core-root-grant"));
    assert!(t3.has_tag("waiting:external:ci"), "unrelated waiting:external:ci must remain");
    assert_eq!(
        st.node_get("inbox_pg_3_ext").unwrap().unwrap().body["decision_status"],
        "answered",
        "origin:external_store decision must not be mutated"
    );
}

#[tokio::test]
async fn policy_grant_step2_clears_deduped_linked_messages_and_gates_option_mismatch() {
    use impromptu_core::state::{Precondition, StoreAfterCommit, STORE_PRINCIPAL};
    use impromptu_store::{store_read_state_fn, CommitOp, Handle};
    use impromptu_swarm::{apply_policy_grant_follow_up, reconcile_waiting_after_commit};
    use std::sync::Arc;

    // 1. `apply_policy_grant_follow_up`:
    //    (a) distinct `origin_message_id` (earlier human post without `decision_id`) vs
    //        `metadata.message_id` (`node:`-prefixed, carrying `body.decision_id = "node:<dec>"`).
    //        Only `metadata.message_id`'s human waits clear; its external wait and `origin`'s human
    //        wait stay intact.
    //    (b) identical `origin_message_id` and `metadata.message_id` (with `node:` prefix) emits
    //        exactly one `wait.resolved` / `node.tags_removed` (no duplicate ops/preconditions).
    //    (c) `metadata.message_id` pointing to a different `decision_id` stays untouched.
    //    (d) `answered` with mismatched `option_id` returns `Err` and clears zero waits.
    let plain = in_memory_store();
    plain
        .commit_as(
            &Caller::store(),
            &[],
            &[
                // (a) distinct
                CommitOp::PutNode {
                    id: Some("task-pg-a".into()),
                    tags: vec![
                        "task".into(),
                        "status:blocked".into(),
                        "waiting:external:core-root-grant".into(),
                        "waiting:external:ci-green".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "A", "status": "blocked", "origin_message_id": "msg-orig-a" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-orig-a".into()),
                    tags: vec!["message".into(), "waiting:human:alice".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "Earlier human ask without decision_id" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-reply-a".into()),
                    tags: vec![
                        "message".into(),
                        "waiting:human:alice".into(),
                        "waiting:external:ci-green".into(),
                        "attention:decision".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Approve core?", "decision_id": "node:inbox_pg_a" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_pg_a".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "responded",
                        "decision_status": "answered",
                        "chosen_option_id": "approve",
                        "metadata": {
                            "source": "swarm.reply",
                            "message_id": "node:msg-reply-a",
                            "policy_grant": {
                                "task_id": "task-pg-a",
                                "origin_message_id": "msg-orig-a",
                                "roots": ["core"],
                                "option_id": "approve",
                                "wait_target": "external:core-root-grant",
                            }
                        }
                    }),
                },
                // (b) identical (`origin_message_id` == stripped `metadata.message_id`)
                CommitOp::PutNode {
                    id: Some("task-pg-b".into()),
                    tags: vec!["task".into(), "status:blocked".into(), "waiting:external:imp-root-grant".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "B", "status": "blocked", "origin_message_id": "msg-same-b" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-same-b".into()),
                    tags: vec!["message".into(), "waiting:human:alice".into(), "attention:decision".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "Same msg", "decision_id": "inbox_pg_b" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_pg_b".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "responded",
                        "decision_status": "answered",
                        "metadata": {
                            "source": "swarm.reply",
                            "message_id": "node:msg-same-b",
                            "policy_grant": {
                                "task_id": "task-pg-b",
                                "origin_message_id": "msg-same-b",
                                "roots": ["imp"],
                            }
                        }
                    }),
                },
                // (c) different decision_id
                CommitOp::PutNode {
                    id: Some("task-pg-c".into()),
                    tags: vec!["task".into(), "status:blocked".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "C", "status": "blocked", "origin_message_id": "msg-orig-c" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-orig-c".into()),
                    tags: vec!["message".into(), "waiting:human:alice".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "Other", "decision_id": "inbox_other" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-reply-c".into()),
                    tags: vec!["message".into(), "waiting:human:alice".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Other reply", "decision_id": "inbox_other" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_pg_c".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "responded",
                        "decision_status": "answered",
                        "metadata": {
                            "message_id": "msg-reply-c",
                            "policy_grant": {
                                "task_id": "task-pg-c",
                                "origin_message_id": "msg-orig-c",
                                "roots": ["core"],
                            }
                        }
                    }),
                },
                // (d) answered with mismatched option_id
                CommitOp::PutNode {
                    id: Some("task-pg-d".into()),
                    tags: vec!["task".into(), "status:blocked".into(), "waiting:external:core-root-grant".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "D", "status": "blocked", "origin_message_id": "msg-orig-d" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-reply-d".into()),
                    tags: vec!["message".into(), "waiting:human:alice".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Declined", "decision_id": "inbox_pg_d" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_pg_d".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "responded",
                        "decision_status": "answered",
                        "chosen_option_id": "decline",
                        "metadata": {
                            "message_id": "msg-reply-d",
                            "policy_grant": {
                                "task_id": "task-pg-d",
                                "origin_message_id": "msg-orig-d",
                                "roots": ["core"],
                                "option_id": "approve",
                            }
                        }
                    }),
                },
                CommitOp::PutNode {
                    id: Some("policy:flywheel.protected_root_approvals".into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "schema_version": 1,
                        "grants": [
                            { "task_id": "task-pg-a", "origin_message_id": "msg-orig-a", "roots": ["core"], "granted_by": "human:alice" },
                            { "task_id": "task-pg-b", "origin_message_id": "msg-same-b", "roots": ["imp"], "granted_by": "human:alice" },
                            { "task_id": "task-pg-c", "origin_message_id": "msg-orig-c", "roots": ["core"], "granted_by": "human:alice" },
                            { "task_id": "task-pg-d", "origin_message_id": "msg-orig-d", "roots": ["core"], "granted_by": "human:alice" },
                        ]
                    }),
                },
            ],
        )
        .unwrap();

    assert!(apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_a").unwrap());
    assert!(plain.node_get("msg-orig-a").unwrap().unwrap().has_tag("waiting:human:alice"));
    let reply_a = plain.node_get("msg-reply-a").unwrap().unwrap();
    assert!(!reply_a.has_tag("waiting:human:alice"));
    assert!(!reply_a.has_tag("attention:decision"));
    assert!(reply_a.has_tag("waiting:external:ci-green"));
    let task_a = plain.node_get("task-pg-a").unwrap().unwrap();
    assert!(!task_a.has_tag("waiting:external:core-root-grant"));
    assert!(task_a.has_tag("waiting:external:ci-green"));
    assert!(!apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_a").unwrap());

    let seq_b = plain.head_seq().unwrap();
    struct NoDupCommitRecorder(std::sync::Mutex<Vec<(Vec<Precondition>, Vec<CommitOp>)>>);
    impl impromptu_core::state::CommitValidator for NoDupCommitRecorder {
        fn name(&self) -> &str {
            "test.record_policy_grant_commit"
        }
        fn validate<'a>(
            &'a self,
            _ctx: &'a impromptu_core::state::CommitValidateContext,
            preconditions: &'a [Precondition],
            ops: &'a [CommitOp],
            _state: &'a Option<impromptu_core::StateFn>,
        ) -> impromptu_core::state::PipelineFut<'a, Result<(), impromptu_core::state::CommitError>> {
            self.0.lock().unwrap().push((preconditions.to_vec(), ops.to_vec()));
            Box::pin(async { Ok(()) })
        }
    }
    let recorder = Arc::new(NoDupCommitRecorder(std::sync::Mutex::new(Vec::new())));
    plain.register_commit_validator(recorder.clone()).unwrap();
    assert!(apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_b").unwrap());
    assert!(!plain.node_get("msg-same-b").unwrap().unwrap().has_tag("waiting:human:alice"));
    {
        let recorded = recorder.0.lock().unwrap();
        assert_eq!(recorded.len(), 1, "expected single commit for inbox_pg_b");
        let (pres, ops) = &recorded[0];
        let mut seen_pre = std::collections::BTreeSet::new();
        for pre in pres {
            if let Precondition::NodeVersion { id, .. } = pre {
                assert!(seen_pre.insert(id.clone()), "duplicate NodeVersion precondition for {id}");
            }
        }
        assert!(seen_pre.contains("msg-same-b"));
        assert_eq!(
            ops.iter()
                .filter(|op| matches!(op, CommitOp::RemoveTags { id, tags, .. } if id == "msg-same-b" && tags.iter().any(|t| t == "waiting:human:alice")))
                .count(),
            1,
            "identical origin_message_id and metadata.message_id must emit one waiting RemoveTags: {ops:?}"
        );
    }
    let evs_b = plain.events_since(seq_b, None).unwrap();
    assert_eq!(
        events_of(&evs_b, EVENT_WAIT_RESOLVED)
            .into_iter()
            .filter(|e| e.target == "msg-same-b")
            .count(),
        1,
        "identical origin_message_id and metadata.message_id must emit one wait.resolved"
    );
    assert!(!apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_b").unwrap());

    assert!(apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_c").unwrap());
    assert!(plain.node_get("msg-orig-c").unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(plain.node_get("msg-reply-c").unwrap().unwrap().has_tag("waiting:human:alice"));

    assert!(apply_policy_grant_follow_up(&plain, &human("alice"), "inbox_pg_d").is_err());
    assert!(plain.node_get("msg-reply-d").unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(plain.node_get("task-pg-d").unwrap().unwrap().has_tag("waiting:external:core-root-grant"));

    // 2. `reconcile_policy_grant_after_commit` (via `reconcile_waiting_after_commit` on policy
    //    `node.put`), inspecting the exact `StoreAfterCommit` preconditions/ops and committing it:
    //    - `open` and `clarifying` out-of-band cancels clear distinct `metadata.message_id` only
    //      (preserving `origin_message_id` without `decision_id` and non-human external waits)
    //    - `answered` matching `option_id` with identical `origin_message_id` & `node:`-prefixed
    //      `metadata.message_id` emits 1 `NodeVersion` precondition and 1 `wait.resolved` op
    //    - `answered` with mismatched `option_id` clears neither `origin_message_id` nor
    //      `metadata.message_id`
    //    - `metadata.message_id` pointing to a different `decision_id` stays untouched
    let rec = in_memory_store();
    rec.commit_as(
        &Caller::store(),
        &[],
        &[
            // open out-of-band cancel (distinct, node:-prefixed decision_id & message_id)
            CommitOp::PutNode {
                id: Some("t-open".into()),
                tags: vec!["task".into(), "status:blocked".into(), "waiting:external:core-root-grant".into(), "waiting:external:ci".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Open", "status": "blocked", "origin_message_id": "m-open-orig" }),
            },
            CommitOp::PutNode {
                id: Some("m-open-orig".into()),
                tags: vec!["message".into(), "waiting:human:alice".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Human origin" }),
            },
            CommitOp::PutNode {
                id: Some("m-open-reply".into()),
                tags: vec!["message".into(), "waiting:human:alice".into(), "waiting:external:ci".into(), "attention:decision".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Grant core?", "decision_id": "node:dec-open" }),
            },
            CommitOp::PutNode {
                id: Some("dec-open".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "open",
                    "metadata": {
                        "message_id": "node:m-open-reply",
                        "policy_grant": { "task_id": "t-open", "origin_message_id": "m-open-orig", "roots": ["core"] }
                    }
                }),
            },
            CommitOp::PutEdge {
                actor: "store".into(),
                src: "dec-open".into(),
                dst: Handle::Node("t-open".into()),
                kind: Some("inbox_for".into()),
            },
            // clarifying out-of-band cancel (distinct)
            CommitOp::PutNode {
                id: Some("t-clar".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Clar", "status": "blocked", "origin_message_id": "m-clar-orig" }),
            },
            CommitOp::PutNode {
                id: Some("m-clar-reply".into()),
                tags: vec!["message".into(), "waiting:human:alice".into(), "attention:decision".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Clarifying grant?", "decision_id": "dec-clar" }),
            },
            CommitOp::PutNode {
                id: Some("dec-clar".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "clarifying",
                    "metadata": {
                        "message_id": "m-clar-reply",
                        "policy_grant": { "task_id": "t-clar", "origin_message_id": "m-clar-orig", "roots": ["imp"] }
                    }
                }),
            },
            CommitOp::PutEdge {
                actor: "store".into(),
                src: "dec-clar".into(),
                dst: Handle::Node("t-clar".into()),
                kind: Some("inbox_for".into()),
            },
            // answered matching, identical origin_message_id & node:-prefixed metadata.message_id
            CommitOp::PutNode {
                id: Some("t-same".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Same", "status": "blocked", "origin_message_id": "m-same" }),
            },
            CommitOp::PutNode {
                id: Some("m-same".into()),
                tags: vec!["message".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Same", "decision_id": "dec-same" }),
            },
            CommitOp::AddTags {
                id: "m-same".into(),
                tags: vec!["waiting:human:alice".into(), "attention:decision".into()],
                actor: "store".into(),
            },
            CommitOp::PutNode {
                id: Some("dec-same".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "responded",
                    "decision_status": "answered",
                    "chosen_option_id": "approve",
                    "metadata": {
                        "message_id": "node:m-same",
                        "policy_grant": {
                            "task_id": "t-same",
                            "origin_message_id": "m-same",
                            "roots": ["core"],
                            "option_id": "approve",
                        }
                    }
                }),
            },
            CommitOp::PutEdge {
                actor: "store".into(),
                src: "dec-same".into(),
                dst: Handle::Node("t-same".into()),
                kind: Some("inbox_for".into()),
            },
            // answered mismatched option_id + sibling open decision pointing at unrelated message
            CommitOp::PutNode {
                id: Some("t-mis".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Mis", "status": "blocked", "origin_message_id": "m-mis-orig" }),
            },
            CommitOp::PutNode {
                id: Some("m-mis-orig".into()),
                tags: vec!["message".into(), "waiting:human:alice".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Mis orig", "decision_id": "dec-mis" }),
            },
            CommitOp::PutNode {
                id: Some("m-mis-reply".into()),
                tags: vec!["message".into(), "waiting:human:alice".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Mis reply", "decision_id": "dec-mis" }),
            },
            CommitOp::PutNode {
                id: Some("dec-mis".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "responded",
                    "decision_status": "answered",
                    "chosen_option_id": "decline",
                    "metadata": {
                        "message_id": "m-mis-reply",
                        "policy_grant": {
                            "task_id": "t-mis",
                            "origin_message_id": "m-mis-orig",
                            "roots": ["core"],
                            "option_id": "approve",
                        }
                    }
                }),
            },
            CommitOp::PutEdge {
                actor: "store".into(),
                src: "dec-mis".into(),
                dst: Handle::Node("t-mis".into()),
                kind: Some("inbox_for".into()),
            },
            CommitOp::PutNode {
                id: Some("m-other-dec".into()),
                tags: vec!["message".into(), "waiting:human:alice".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Unrelated", "decision_id": "dec-unrelated" }),
            },
            CommitOp::PutNode {
                id: Some("dec-wrong-link".into()),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "decision_status": "open",
                    "metadata": {
                        "message_id": "m-other-dec",
                        "policy_grant": { "task_id": "t-mis", "origin_message_id": "m-mis-orig", "roots": ["core"] }
                    }
                }),
            },
            CommitOp::PutEdge {
                actor: "store".into(),
                src: "dec-wrong-link".into(),
                dst: Handle::Node("t-mis".into()),
                kind: Some("inbox_for".into()),
            },
            CommitOp::PutNode {
                id: Some("policy:flywheel.protected_root_approvals".into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({
                    "schema_version": 1,
                    "grants": [
                        { "task_id": "t-open", "origin_message_id": "m-open-orig", "roots": ["core"], "granted_by": "human:alice" },
                        { "task_id": "t-clar", "origin_message_id": "m-clar-orig", "roots": ["imp"], "granted_by": "human:alice" },
                        { "task_id": "t-same", "origin_message_id": "m-same", "roots": ["core"], "granted_by": "human:alice" },
                        { "task_id": "t-mis", "origin_message_id": "m-mis-orig", "roots": ["core"], "granted_by": "human:alice" },
                    ]
                }),
            },
        ],
    )
    .unwrap();

    let sf = store_read_state_fn(Arc::clone(rec.backend()), STORE_PRINCIPAL);
    let policy_ev = json!({
        "seq": 1,
        "kind": "node.put",
        "actor": "human:alice",
        "target": "policy:flywheel.protected_root_approvals",
        "payload": {},
        "created_at": 1_700_000_000_000_i64,
    });
    let out = reconcile_waiting_after_commit(&policy_ev, &sf)
        .await
        .unwrap()
        .expect("expected policy_grant follow-up StoreAfterCommit");
    let sac: StoreAfterCommit = serde_json::from_value(out.payload).unwrap();
    let mut pre_ids = std::collections::BTreeSet::new();
    for pre in &sac.preconditions {
        if let Precondition::NodeVersion { id, .. } = pre {
            assert!(pre_ids.insert(id.clone()), "duplicate NodeVersion precondition for {id}");
        }
    }
    assert!(pre_ids.contains("m-same"));
    assert_eq!(
        sac.ops
            .iter()
            .filter(|op| matches!(op, CommitOp::EmitEvent { kind, target, .. } if kind == EVENT_WAIT_RESOLVED && target == "m-same"))
            .count(),
        1,
        "m-same must emit exactly one wait.resolved op: {:?}",
        sac.ops
    );
    assert_eq!(
        sac.ops
            .iter()
            .filter(|op| matches!(op, CommitOp::RemoveTags { id, tags, .. } if id == "m-same" && tags.iter().any(|t| t == "waiting:human:alice")))
            .count(),
        1,
        "m-same must emit exactly one RemoveTags for waiting:human:alice: {:?}",
        sac.ops
    );
    rec.commit_as(&Caller::store(), &sac.preconditions, &sac.ops).unwrap();

    assert_eq!(rec.node_get("dec-open").unwrap().unwrap().body["decision_status"], "cancelled");
    assert!(rec.node_get("m-open-orig").unwrap().unwrap().has_tag("waiting:human:alice"));
    let open_reply = rec.node_get("m-open-reply").unwrap().unwrap();
    assert!(!open_reply.has_tag("waiting:human:alice"));
    assert!(!open_reply.has_tag("attention:decision"));
    assert!(open_reply.has_tag("waiting:external:ci"));
    let t_open = rec.node_get("t-open").unwrap().unwrap();
    assert!(!t_open.has_tag("waiting:external:core-root-grant"));
    assert!(t_open.has_tag("waiting:external:ci"));

    assert_eq!(rec.node_get("dec-clar").unwrap().unwrap().body["decision_status"], "cancelled");
    assert!(!rec.node_get("m-clar-reply").unwrap().unwrap().has_tag("waiting:human:alice"));

    assert_eq!(rec.node_get("dec-same").unwrap().unwrap().body["decision_status"], "resolved");
    assert!(!rec.node_get("m-same").unwrap().unwrap().has_tag("waiting:human:alice"));

    assert_eq!(rec.node_get("dec-mis").unwrap().unwrap().body["decision_status"], "answered");
    assert!(rec.node_get("m-mis-orig").unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(rec.node_get("m-mis-reply").unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(rec.node_get("m-other-dec").unwrap().unwrap().has_tag("waiting:human:alice"));
    // Re-running reconciliation on the same policy node is an idempotent no-op.
    assert!(
        reconcile_waiting_after_commit(&policy_ev, &sf).await.unwrap().is_none(),
        "second reconcile_policy_grant_after_commit must be a no-op"
    );
}

#[tokio::test]
async fn store_reply_policy_grant_validation_parity_targets_and_inbox_for() {
    use impromptu_core::tool::FuncToolExt;
    use impromptu_services::decision::{
        decide_decision_with_policy_grant, decision_policy_grant, Decision, DecisionChoice,
        DecisionMutationOpts,
    };
    use impromptu_services::PolicyGrantSpec;
    use impromptu_store::CommitOp;
    use impromptu_swarm::{
        apply_policy_grant_follow_up, validate_reply_decision, ReplyDecision, ReplyPolicyGrant,
        ReplyProtectedRoot, WaitingGraphSchemas,
    };
    use std::collections::BTreeSet;

    // 1. Serialization parity: `ReplyDecision` without `policy_grant` omits the key, and
    //    `ReplyPolicyGrant` / `ReplyProtectedRoot` round-trip with `PolicyGrantSpec`.
    let plain_dec = ReplyDecision {
        question: "Ship it?".into(),
        ..Default::default()
    };
    assert_eq!(serde_json::to_value(&plain_dec).unwrap(), json!({ "question": "Ship it?" }));
    let typed_grant = ReplyPolicyGrant {
        task_id: "task-1".into(),
        origin_message_id: "msg-1".into(),
        roots: vec![ReplyProtectedRoot::Core, ReplyProtectedRoot::Imp],
        reason: Some("needed".into()),
        option_id: Some("approve".into()),
        wait_target: Some("external:protected-root-grant".into()),
    };
    let roundtrip: PolicyGrantSpec =
        serde_json::from_value(serde_json::to_value(&typed_grant).unwrap()).unwrap();
    roundtrip.validate().unwrap();
    assert_eq!(
        serde_json::to_value(&typed_grant).unwrap(),
        serde_json::to_value(&roundtrip).unwrap()
    );

    // 2. Grammar & bound parity against `PolicyGrantSpec::validate` (with one valid `one_way`
    //    option `approve` so option-binding doesn't mask grammar results).
    let waits = BTreeSet::from(["waiting:human:alice".to_string()]);
    let one_way_opts = json!([
        { "id": "approve", "label": "Approve", "door": "one_way" },
        { "id": "decline", "label": "Decline", "door": "two_way" },
    ]);
    let run_reply = |opts: Value, grant: Value| -> Result<ReplyDecision, String> {
        let raw = json!({
            "question": "Approve protected root?",
            "options": opts,
            "policy_grant": grant,
        });
        let dec: ReplyDecision = serde_json::from_value(raw).map_err(|e| e.to_string())?;
        validate_reply_decision(dec, &waits, false).map_err(String::from)
    };
    let run_services = |grant: Value| -> Result<(), String> {
        let spec: PolicyGrantSpec = serde_json::from_value(grant).map_err(|e| e.to_string())?;
        spec.validate()
    };

    // 256 × 'é' (2 UTF-8 bytes each) = 512 bytes; + 'a' = 513 bytes (only 257 chars).
    let utf8_512 = "é".repeat(256);
    let utf8_513 = format!("{utf8_512}a");
    assert_eq!(utf8_512.len(), 512);
    assert_eq!(utf8_513.len(), 513);
    let padded_513 = format!(" {}", "a".repeat(512));
    let id_257 = "t".repeat(257);

    let parity_cases = vec![
        ("valid core", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("valid imp + core", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["imp", "core"] })),
        ("reason ascii 512", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "reason": "a".repeat(512) })),
        ("reason ascii 513", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "reason": "a".repeat(513) })),
        ("reason utf8 512", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "reason": utf8_512 })),
        ("reason utf8 513", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "reason": utf8_513 })),
        ("reason padded 513", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "reason": padded_513 })),
        ("empty roots", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": [] })),
        ("duplicate roots", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core", "core"] })),
        ("unknown root", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["ui"] })),
        ("unknown field", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "extra": true })),
        ("array rejected", false, json!([{ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"] }])),
        ("empty task_id", false, json!({ "task_id": "", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("padded task_id", false, json!({ "task_id": " task-1 ", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("padded origin_id", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1 ", "roots": ["core"] })),
        ("inner space id", false, json!({ "task_id": "task 1", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("url id", false, json!({ "task_id": "https://x", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("id > 256 bytes", false, json!({ "task_id": id_257, "origin_message_id": "msg-1", "roots": ["core"] })),
        ("wildcard *", false, json!({ "task_id": "task-*", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("wildcard ?", false, json!({ "task_id": "task-1", "origin_message_id": "msg-?", "roots": ["core"] })),
        ("wildcard [", false, json!({ "task_id": "task-[1]", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("wildcard ]", false, json!({ "task_id": "task-1]", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("control task_id", false, json!({ "task_id": "task\x001", "origin_message_id": "msg-1", "roots": ["core"] })),
        ("control origin_id", false, json!({ "task_id": "task-1", "origin_message_id": "msg\x1b1", "roots": ["core"] })),
        ("blank option_id", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "option_id": "" })),
        ("ws option_id", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "option_id": "   " })),
        ("wt core-root-grant", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": "external:core-root-grant" })),
        ("wt uppercase normalized", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": " EXTERNAL:Protected-Root-Grant:Core " })),
        ("wt protected-root-approval", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["imp"], "wait_target": "external:protected-root-approval" })),
        ("wt protected-root-approval:imp", true, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["imp"], "wait_target": "external:protected-root-approval:imp" })),
        ("wt root mismatch", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["imp"], "wait_target": "external:core-root-grant" })),
        ("wt missing external:", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": "core-root-grant" })),
        ("wt waiting: prefix", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": "waiting:external:core-root-grant" })),
        ("wt empty label", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": "external:" })),
        ("wt ws label", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": "external:core root" })),
        ("wt control label", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": "external:core\x07" })),
        ("wt unrelated ci", false, json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "wait_target": "external:ci" })),
    ];
    for (name, expect_ok, grant) in parity_cases {
        let svc = run_services(grant.clone());
        let rep = run_reply(one_way_opts.clone(), grant);
        assert_eq!(svc.is_ok(), expect_ok, "[{name}] services mismatch: {svc:?}");
        assert_eq!(rep.is_ok(), svc.is_ok(), "[{name}] parity mismatch: rep={rep:?} svc={svc:?}");
    }

    // 3. Option-binding rules (plus option-level `policy_grant` rejected by `deny_unknown_fields`).
    let base_grant = json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"] });
    assert!(run_reply(one_way_opts.clone(), base_grant.clone()).is_ok());
    assert!(run_reply(
        one_way_opts.clone(),
        json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "option_id": "approve" }),
    )
    .is_ok());
    assert!(run_reply(
        one_way_opts.clone(),
        json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "option_id": " approve " }),
    )
    .is_err());
    assert!(run_reply(
        one_way_opts.clone(),
        json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "option_id": "missing" }),
    )
    .is_err());
    assert!(run_reply(
        one_way_opts.clone(),
        json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "option_id": "decline" }),
    )
    .is_err());
    // 0 one_way options with omitted option_id
    assert!(run_reply(json!([]), base_grant.clone()).is_err());
    assert!(run_reply(
        json!([{ "id": "a", "label": "A", "door": "two_way" }]),
        base_grant.clone(),
    )
    .is_err());
    // >= 2 one_way options: omitted option_id fails; explicit one_way option_id succeeds.
    let two_one_way = json!([
        { "id": "approve", "label": "Approve", "door": "one_way" },
        { "id": "purge", "label": "Purge", "door": "one_way" },
    ]);
    assert!(run_reply(two_one_way.clone(), base_grant.clone()).is_err());
    assert!(run_reply(
        two_one_way,
        json!({ "task_id": "task-1", "origin_message_id": "msg-1", "roots": ["core"], "option_id": "approve" }),
    )
    .is_ok());
    // Option-only `policy_grant` is rejected.
    assert!(serde_json::from_value::<ReplyDecision>(json!({
        "question": "Approve?",
        "options": [{ "id": "approve", "label": "Approve", "door": "one_way", "policy_grant": base_grant }],
    }))
    .is_err());

    // 4. `store_reply` tool schema, emit-time target checks, `target_ref` / `inbox_for` wiring,
    //    and end-to-end step 1 (`decide_decision_with_policy_grant`) -> step 2 cleanup.
    let st = setup_store(in_memory_store());
    st.seed_owner("human:alice").unwrap();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_human(&st, "alice");
    register_agent(&st, "lead", &["lead"]);
    register_swarm_schemas_on_store(&st).unwrap();
    st.register_schema_provider(&impromptu_store::CoreSchemaProvider(WaitingGraphSchemas)).unwrap();
    st.register_schema_provider(&impromptu_store::CoreSchemaProvider(
        impromptu_services::inbox::InboxGraphSchemas,
    ))
    .unwrap();
    for kind in ["actor", "agent", "human", "task", "goal", "kind:policy"] {
        let _ = st.register_node_schema(impromptu_store::NodeSchema::new(
            impromptu_store::NodeKind::new(kind).unwrap(),
        ));
    }
    st.set_enforce_registered_schemas(true).unwrap();

    st.commit_as(
        &Caller::store(),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("msg-thread".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Thread root", "channel": "main" }),
            },
            CommitOp::PutNode {
                id: Some("msg-human-orig".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Please fix core", "channel": "main" }),
            },
            CommitOp::PutNode {
                id: Some("msg-human-other".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Different ask", "channel": "main" }),
            },
            CommitOp::PutNode {
                id: Some("msg-agent-orig".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Agent ask", "channel": "main" }),
            },
            CommitOp::PutNode {
                id: Some("msg-reserved-orig".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:store".into(),
                body: json!({ "body": "Reserved owner", "channel": "main" }),
            },
            CommitOp::PutNode {
                id: Some("msg-ext-orig".into()),
                tags: vec!["message".into(), "origin:external_store".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "External ask" }),
            },
            CommitOp::PutNode {
                id: Some("msg-del-orig".into()),
                tags: vec!["message".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "Deleted ask" }),
            },
            CommitOp::PutNode {
                id: Some("not-a-msg".into()),
                tags: vec!["goal".into()],
                owner: "human:alice".into(),
                body: json!({ "title": "Not a message" }),
            },
            CommitOp::PutNode {
                id: Some("not-a-task".into()),
                tags: vec!["goal".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Goal", "origin_message_id": "msg-human-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-ok".into()),
                tags: vec!["task".into(), "status:blocked".into(), "waiting:external:core-root-grant".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Core fix", "status": "blocked", "origin_message_id": "msg-human-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-del".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Deleted", "origin_message_id": "msg-human-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-ext".into()),
                tags: vec!["task".into(), "status:blocked".into(), "origin:external_store".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Ext", "origin_message_id": "msg-human-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-missing-orig".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Missing orig", "origin_message_id": "msg-nope" }),
            },
            CommitOp::PutNode {
                id: Some("task-del-orig".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Del orig", "origin_message_id": "msg-del-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-nonmsg-orig".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Nonmsg orig", "origin_message_id": "not-a-msg" }),
            },
            CommitOp::PutNode {
                id: Some("task-agent-orig".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Agent orig", "origin_message_id": "msg-agent-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-reserved-orig".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Reserved orig", "origin_message_id": "msg-reserved-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-ext-orig".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Ext orig", "origin_message_id": "msg-ext-orig" }),
            },
            CommitOp::PutNode {
                id: Some("task-other-node".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": "Distinct subject", "status": "in_progress" }),
            },
        ],
    )
    .unwrap();
    st.commit_as(
        &human("alice"),
        &[],
        &[
            CommitOp::DeleteNode { id: "task-del".into(), actor: "human:alice".into() },
            CommitOp::DeleteNode { id: "msg-del-orig".into(), actor: "human:alice".into() },
        ],
    )
    .unwrap();

    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &StoreRouter::new(st.clone(), agent("lead")));
    let tool = ctx.funcs.iter().find(|f| f.name == "store_reply").expect("store_reply tool");
    let schema = tool.tool_schema().expect("store_reply schema");
    let schema_str = serde_json::to_string(&schema["parameters"]).unwrap();
    assert!(schema_str.contains("\"policy_grant\""), "schema must expose policy_grant");
    assert!(!schema_str.contains("\"oneOf\""), "schema must not contain oneOf: {schema_str}");
    assert!(!schema_str.contains("\"const\""), "schema must not contain const: {schema_str}");

    let bad_targets = [
        ("missing task", "task-nope", "msg-human-orig"),
        ("deleted task", "task-del", "msg-human-orig"),
        ("non-task", "not-a-task", "msg-human-orig"),
        ("external-store task", "task-ext", "msg-human-orig"),
        ("mismatched origin", "task-ok", "msg-human-other"),
        ("missing origin", "task-missing-orig", "msg-nope"),
        ("deleted origin", "task-del-orig", "msg-del-orig"),
        ("non-message origin", "task-nonmsg-orig", "not-a-msg"),
        ("agent-owned origin", "task-agent-orig", "msg-agent-orig"),
        ("reserved human owner", "task-reserved-orig", "msg-reserved-orig"),
        ("external-store origin", "task-ext-orig", "msg-ext-orig"),
    ];
    for (label, tid, oid) in bad_targets {
        let seq_before = st.head_seq().unwrap();
        let inbox_before = st
            .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
            .unwrap()
            .len();
        let err = tool
            .invoke(
                Input::new(
                    "store_reply",
                    Event::new(
                        "tool.call",
                        json!({
                            "thread_id": "msg-thread",
                            "body": "Approve core grant?",
                            "waiting_on": ["human:alice"],
                            "decision": {
                                "question": "Approve core edit?",
                                "options": one_way_opts,
                                "policy_grant": {
                                    "task_id": tid,
                                    "origin_message_id": oid,
                                    "roots": ["core"],
                                    "option_id": "approve",
                                }
                            }
                        }),
                    ),
                    1,
                ),
                None,
            )
            .await
            .expect_err(&format!("[{label}] must fail closed"));
        assert!(!err.is_empty());
        assert_eq!(st.head_seq().unwrap(), seq_before, "[{label}] must not commit anything");
        assert_eq!(
            st.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
                .unwrap()
                .len(),
            inbox_before,
            "[{label}] must not create inbox node"
        );
    }

    // Helper invoking valid `store_reply` with optional `node_id`.
    let invoke_ok = |node_id: Option<&str>, turn: u64| {
        let mut args = json!({
            "thread_id": "msg-thread",
            "body": "Approve core grant for task-ok?",
            "waiting_on": ["human:alice"],
            "decision": {
                "question": "Approve core edit for task-ok?",
                "options": one_way_opts,
                "policy_grant": {
                    "task_id": "task-ok",
                    "origin_message_id": "msg-human-orig",
                    "roots": ["core"],
                    "reason": "Minimal kernel fix",
                    "option_id": "approve",
                    "wait_target": "external:core-root-grant",
                }
            }
        });
        if let Some(nid) = node_id {
            args["node_id"] = json!(nid);
        }
        tool.invoke(Input::new("store_reply", Event::new("tool.call", args), turn), None)
    };

    // (a) Omitting `node_id` on a thread reply -> `target_ref = task-ok`, single `inbox_for`.
    let out_a: Value = serde_json::from_str(invoke_ok(None, 2).await.unwrap().as_text().unwrap()).unwrap();
    let msg_a_id = out_a["message"]["id"].as_str().unwrap().to_string();
    let dec_a_id = out_a["message"]["body"]["decision_id"].as_str().unwrap().to_string();
    let dec_a = st.node_get(&dec_a_id).unwrap().unwrap();
    assert_eq!(dec_a.body["target_ref"], "task-ok");
    assert_eq!(dec_a.body["metadata"]["source"], "swarm.reply");
    assert_eq!(dec_a.body["metadata"]["message_id"], msg_a_id);
    let parsed_spec = decision_policy_grant(&dec_a.body).unwrap().expect("metadata.policy_grant");
    assert_eq!(parsed_spec.task_id, "task-ok");
    assert_eq!(parsed_spec.origin_message_id, "msg-human-orig");
    assert_eq!(parsed_spec.option_id.as_deref(), Some("approve"));
    assert_eq!(parsed_spec.wait_target.as_deref(), Some("external:core-root-grant"));
    assert!(Decision::from_node(&dec_a).is_ok());
    assert!(dec_a.body["options"].as_array().unwrap().iter().all(|o| o.get("policy_grant").is_none()));
    let edges_a: Vec<String> = st
        .edge_list_kind(Some(&dec_a_id), None, Some("inbox_for"))
        .unwrap()
        .into_iter()
        .map(|e| e.dst)
        .collect();
    assert_eq!(edges_a, vec!["node:task-ok"]);

    // (b) `node_id = task-ok` -> single `inbox_for` edge (and only one `edge.put` event).
    let seq_b = st.head_seq().unwrap();
    let out_b: Value =
        serde_json::from_str(invoke_ok(Some("task-ok"), 3).await.unwrap().as_text().unwrap()).unwrap();
    let dec_b_id = out_b["message"]["body"]["decision_id"].as_str().unwrap().to_string();
    assert_eq!(st.node_get(&dec_b_id).unwrap().unwrap().body["target_ref"], "task-ok");
    assert_eq!(
        st.edge_list_kind(Some(&dec_b_id), None, Some("inbox_for")).unwrap().len(),
        1
    );
    let evs_b = st.events_since(seq_b, None).unwrap();
    assert_eq!(
        events_of(&evs_b, "edge.put")
            .into_iter()
            .filter(|e| e.payload["src"] == dec_b_id && e.payload["kind"] == "inbox_for")
            .count(),
        1,
        "node_id == policy_grant.task_id must not emit duplicate inbox_for PutEdge"
    );

    // (c) Distinct valid `node_id` -> preserves its `target_ref` + `inbox_for`, adds `node:task-ok`.
    let out_c: Value = serde_json::from_str(
        invoke_ok(Some("task-other-node"), 4).await.unwrap().as_text().unwrap(),
    )
    .unwrap();
    let dec_c_id = out_c["message"]["body"]["decision_id"].as_str().unwrap().to_string();
    assert_eq!(st.node_get(&dec_c_id).unwrap().unwrap().body["target_ref"], "task-other-node");
    let edges_c: BTreeSet<String> = st
        .edge_list_kind(Some(&dec_c_id), None, Some("inbox_for"))
        .unwrap()
        .into_iter()
        .map(|e| e.dst)
        .collect();
    assert_eq!(
        edges_c,
        BTreeSet::from(["node:task-ok".to_string(), "node:task-other-node".to_string()])
    );

    // (d) End-to-end: `decide_decision_with_policy_grant` accepts the emitted `store_reply`
    //     decision and clears `task-ok`'s grant wait + `msg_a`'s human wait.
    let st_e2e = st.clone();
    let dec_a_e2e = dec_a_id.clone();
    tokio::task::spawn_blocking(move || {
        let tenancy = impromptu_services::rbac::StoreRoster::solo("human:alice");
        decide_decision_with_policy_grant(
            &st_e2e,
            &human("alice"),
            &dec_a_e2e,
            DecisionChoice::Option { option_id: "approve".into(), note: None },
            None,
            DecisionMutationOpts {
                scope: impromptu_services::inbox::InboxResponderScope {
                    tenancy: Some(&tenancy),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .expect("step 1 must accept store_reply-emitted policy_grant decision");
        let _ = apply_policy_grant_follow_up(&st_e2e, &human("alice"), &dec_a_e2e).unwrap();
    })
    .await
    .unwrap();
    assert_eq!(st.node_get(&dec_a_id).unwrap().unwrap().body["decision_status"], "resolved");
    assert!(!st.node_get(&msg_a_id).unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(!st.node_get("task-ok").unwrap().unwrap().has_tag("waiting:external:core-root-grant"));
    // Sibling open grant decisions (including `dec_c` posted with distinct `node_id`) were
    // cancelled out-of-band by `reconcile_policy_grant_after_commit` and their message waits cleared.
    assert_eq!(st.node_get(&dec_c_id).unwrap().unwrap().body["decision_status"], "cancelled");
    let msg_c_id = out_c["message"]["id"].as_str().unwrap();
    assert!(!st.node_get(msg_c_id).unwrap().unwrap().has_tag("waiting:human:alice"));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplyPath {
    Sync,
    Async,
}

fn setup_decision_reply_store(path: ReplyPath) -> Store {
    use impromptu_store::CommitOp;

    let st = in_memory_store();
    configure_swarm_store(&st);
    if path == ReplyPath::Sync {
        st.install_hook_plugin(&Swarm::default()).unwrap();
    }
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    st.commit_as(
        &human("owner"),
        &[],
        &[CommitOp::PutNode {
            id: Some("msg-root".into()),
            tags: vec!["message".into(), "channel:main".into()],
            owner: "human:owner".into(),
            body: json!({ "body": "Please fix the issue", "channel": "main" }),
        }],
    )
    .unwrap();
    st
}

fn seed_waiting_task(st: &Store, task_id: &str, thread_id: &str) {
    use impromptu_store::CommitOp;

    st.commit_as(
        &agent("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some(task_id.into()),
            tags: vec![
                "task".into(),
                "status:blocked".into(),
                "waiting:human:owner".into(),
                "attention:decision".into(),
            ],
            owner: "agent:lead".into(),
            body: json!({
                "title": task_id,
                "status": "blocked",
                "blocked_kind": "owner",
                "thread_id": thread_id,
                "origin_message_id": thread_id,
            }),
        }],
    )
    .unwrap();
}

struct LinkedDecisionSeed<'a> {
    dec_id: &'a str,
    msg_id: &'a str,
    task_id: &'a str,
    thread_id: &'a str,
    packet: Value,
    top_options: Option<Value>,
    metadata_extra: Value,
    decision_status: &'a str,
    node_prefix_refs: bool,
}

fn seed_linked_decision(st: &Store, seed: LinkedDecisionSeed<'_>) {
    use impromptu_store::{CommitOp, Handle};

    let msg_ref = if seed.node_prefix_refs {
        format!("node:{}", seed.msg_id)
    } else {
        seed.msg_id.to_string()
    };
    let dec_ref = if seed.node_prefix_refs {
        format!("node:{}", seed.dec_id)
    } else {
        seed.dec_id.to_string()
    };
    let mut metadata = json!({
        "source": "swarm.reply",
        "message_id": msg_ref,
    });
    if let (Some(dst), Some(src)) = (metadata.as_object_mut(), seed.metadata_extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let top_options = seed
        .top_options
        .unwrap_or_else(|| seed.packet.get("options").cloned().unwrap_or(Value::Null));
    let mut dec_body = json!({
        "inbox_kind": "decision_request",
        "status": "pending",
        "attention_reason": "decision",
        "decision_kind": "choice",
        "decision_status": seed.decision_status,
        "decision_packet": seed.packet,
        "requested_by": "agent:lead",
        "principal": "agent:lead",
        "target_ref": seed.task_id,
        "thread_id": seed.thread_id,
        "handles": ["human:owner"],
        "metadata": metadata,
    });
    if !top_options.is_null() {
        dec_body["options"] = top_options;
    }
    st.commit_as(
        &Caller::store(),
        &[],
        &[
            CommitOp::PutNode {
                id: Some(seed.msg_id.into()),
                tags: vec![
                    "message".into(),
                    "channel:main".into(),
                    "waiting:human:owner".into(),
                    "attention:decision".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({
                    "body": format!("Prompt for {}", seed.dec_id),
                    "channel": "main",
                    "thread_id": seed.thread_id,
                    "decision_id": dec_ref,
                }),
            },
            CommitOp::PutNode {
                id: Some(seed.dec_id.into()),
                tags: vec![
                    "inbox".into(),
                    "decision:v1".into(),
                    "status:pending".into(),
                    "waiting:human:owner".into(),
                    "attention:decision".into(),
                ],
                owner: "agent:lead".into(),
                body: dec_body,
            },
            CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: seed.dec_id.into(),
                dst: Handle::Node(seed.task_id.into()),
                kind: Some("inbox_for".into()),
            },
        ],
    )
    .unwrap();
}

async fn apply_async_reply_reconcile(
    st: &Store,
    msg_id: &str,
    who: &Caller,
    body: Value,
) -> Option<impromptu_core::state::StoreAfterCommit> {
    use impromptu_core::state::{StoreAfterCommit, STORE_PRINCIPAL};
    use impromptu_store::{store_read_state_fn, CommitOp};
    use impromptu_swarm::reconcile_waiting_after_commit;
    use std::sync::Arc;

    st.commit_as(
        who,
        &[],
        &[CommitOp::PutNode {
            id: Some(msg_id.into()),
            tags: vec!["message".into(), "channel:main".into()],
            owner: who.principal.clone(),
            body,
        }],
    )
    .unwrap();
    let sf = store_read_state_fn(Arc::clone(st.backend()), STORE_PRINCIPAL);
    let ev = json!({
        "seq": st.head_seq().unwrap(),
        "kind": "node.put",
        "actor": who.principal,
        "target": msg_id,
        "payload": { "version": 1 },
        "created_at": 1_700_000_000_000_i64,
    });
    let out = Box::pin(reconcile_waiting_after_commit(&ev, &sf)).await.unwrap()?;
    let sac: StoreAfterCommit = serde_json::from_value(out.payload).unwrap();
    st.commit_as(&Caller::store(), &sac.preconditions, &sac.ops).unwrap();
    Some(sac)
}

async fn send_human_reply(st: &Store, path: ReplyPath, msg_id: &str, text: &str) {
    match path {
        ReplyPath::Sync => {
            let st_c = st.clone();
            let text_c = text.to_string();
            tokio::task::spawn_blocking(move || {
                reply_in_store(
                    &st_c,
                    &human("owner"),
                    ReplyReq {
                        thread_id: Some("msg-root".into()),
                        body: text_c,
                        ..Default::default()
                    },
                )
            })
            .await
            .unwrap()
            .expect("sync reply_in_store must not abort with 409");
        }
        ReplyPath::Async => {
            apply_async_reply_reconcile(
                st,
                msg_id,
                &human("owner"),
                json!({
                    "body": text,
                    "channel": "main",
                    "thread_id": "msg-root",
                }),
            )
            .await;
        }
    }
}

fn assert_decision_kept_open(
    st: &Store,
    dec_id: &str,
    msg_id: &str,
    task_id: &str,
    want_status: &str,
    ctx: &str,
) {
    let dec = st.node_get(dec_id).unwrap().unwrap();
    assert_eq!(dec.body["status"], "pending", "[{ctx}] {dec_id} status");
    assert_eq!(dec.body["decision_status"], want_status, "[{ctx}] {dec_id} decision_status");
    assert!(dec.has_tag("status:pending"), "[{ctx}] {dec_id} status:pending tag");
    assert!(dec.has_tag("waiting:human:owner"), "[{ctx}] {dec_id} waiting:human:owner");
    assert!(dec.has_tag("attention:decision"), "[{ctx}] {dec_id} attention:decision");
    assert!(dec.body.get("chosen_option_id").is_none(), "[{ctx}] {dec_id} chosen_option_id");

    let msg = st.node_get(msg_id).unwrap().unwrap();
    assert!(msg.has_tag("waiting:human:owner"), "[{ctx}] {msg_id} waiting:human:owner");
    assert!(msg.has_tag("attention:decision"), "[{ctx}] {msg_id} attention:decision");

    let task = st.node_get(task_id).unwrap().unwrap();
    assert!(task.has_tag("waiting:human:owner"), "[{ctx}] {task_id} waiting:human:owner");
}

fn pg_packet(recommended: &str) -> Value {
    json!({
        "headline": "Grant core/ approval?",
        "context": "Needs direct owner confirmation.",
        "options": [
            { "id": "grant_core", "label": "Grant core/ approval", "door": "one_way" },
            { "id": "keep_held", "label": "Keep on hold", "door": "two_way" }
        ],
        "recommended_option_id": recommended,
    })
}

fn valid_pg_spec(task_id: &str, option_id: Option<&str>) -> Value {
    let mut spec = json!({
        "task_id": task_id,
        "origin_message_id": "msg-root",
        "roots": ["core"],
        "reason": "Scoped kernel fix",
        "wait_target": "external:core-root-grant",
    });
    if let Some(oid) = option_id {
        spec["option_id"] = json!(oid);
    }
    spec
}

#[tokio::test]
async fn policy_grant_decisions_resist_chat_auto_answer_sync_and_async() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::resolve_human_reply_waits_in_store;

    // EC1a: Two open policy_grant decisions stay open on "Yes both are fine" (and other
    // free-text / one_way / recommended / default replies), preserving linked message and
    // subject task waits and emitting zero decision.answered / decision.resolved events.
    for path in [ReplyPath::Sync, ReplyPath::Async] {
        for (idx, reply) in [
            "Yes both are fine",
            "Approved",
            "grant_core",
            "Grant core/ approval",
            "choose recommended",
            "recommended",
            "default",
        ]
        .into_iter()
        .enumerate()
        {
            let st = setup_decision_reply_store(path);
            seed_waiting_task(&st, "task-pg-1", "msg-root");
            seed_waiting_task(&st, "task-pg-2", "msg-root");
            seed_waiting_task(&st, "task-pg-2-parent", "msg-root");
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-pg-1",
                    msg_id: "msg-pg-1",
                    task_id: "task-pg-1",
                    thread_id: "msg-root",
                    packet: pg_packet("grant_core"),
                    top_options: None,
                    metadata_extra: json!({ "policy_grant": valid_pg_spec("task-pg-1", Some("grant_core")) }),
                    decision_status: "open",
                    node_prefix_refs: false,
                },
            );
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-pg-2",
                    msg_id: "msg-pg-2",
                    task_id: "task-pg-2-parent",
                    thread_id: "msg-root",
                    packet: pg_packet("grant_core"),
                    top_options: None,
                    metadata_extra: json!({ "policy_grant": valid_pg_spec("task-pg-2", None) }),
                    decision_status: if idx == 1 { "clarifying" } else { "open" },
                    node_prefix_refs: true,
                },
            );
            let before = st.head_seq().unwrap();
            send_human_reply(&st, path, &format!("msg-r-{idx}"), reply).await;
            let ctx = format!("{path:?}:{reply}");
            assert_decision_kept_open(&st, "dec-pg-1", "msg-pg-1", "task-pg-1", "open", &ctx);
            assert_decision_kept_open(
                &st,
                "dec-pg-2",
                "msg-pg-2",
                "task-pg-2-parent",
                if idx == 1 { "clarifying" } else { "open" },
                &ctx,
            );
            assert!(
                st.node_get("task-pg-2").unwrap().unwrap().has_tag("waiting:human:owner"),
                "[{ctx}] policy_grant.task_id wait must stay intact"
            );
            let evs = st.events_since(before, None).unwrap();
            assert!(events_of(&evs, "decision.answered").is_empty(), "[{ctx}] decision.answered");
            assert!(events_of(&evs, "decision.resolved").is_empty(), "[{ctx}] decision.resolved");
        }
    }

    // EC1b: Explicit `body.option_id = "grant_core"` without a co-committed grant is blocked
    // on both sync (`resolve_human_reply_waits_in_store`) and async (`reconcile_waiting_after_commit`).
    for path in [ReplyPath::Sync, ReplyPath::Async] {
        let st = setup_decision_reply_store(ReplyPath::Async);
        seed_waiting_task(&st, "task-pg-oid", "msg-root");
        seed_linked_decision(
            &st,
            LinkedDecisionSeed {
                dec_id: "dec-pg-oid",
                msg_id: "msg-pg-oid",
                task_id: "task-pg-oid",
                thread_id: "msg-root",
                packet: pg_packet("grant_core"),
                top_options: None,
                metadata_extra: json!({ "policy_grant": valid_pg_spec("task-pg-oid", Some("grant_core")) }),
                decision_status: "open",
                node_prefix_refs: false,
            },
        );
        let before = st.head_seq().unwrap();
        let body = json!({
            "body": "grant_core",
            "option_id": "grant_core",
            "channel": "main",
            "thread_id": "msg-root",
        });
        match path {
            ReplyPath::Sync => {
                st.commit_as(
                    &human("owner"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("msg-oid".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: "human:owner".into(),
                        body,
                    }],
                )
                .unwrap();
                st.install_hook_plugin(&Swarm::default()).unwrap();
                let msg = st.node_get("msg-oid").unwrap().unwrap();
                let st_c = st.clone();
                let cleared = tokio::task::spawn_blocking(move || {
                    resolve_human_reply_waits_in_store(&st_c, &human("owner"), &msg, &[])
                })
                .await
                .unwrap()
                .expect("sync resolve must not abort");
                assert_eq!(cleared, 0);
            }
            ReplyPath::Async => {
                let sac = apply_async_reply_reconcile(&st, "msg-oid", &human("owner"), body).await;
                assert!(sac.is_none(), "async option_id=grant_core must emit no ops");
            }
        }
        let ctx = format!("{path:?}:option_id=grant_core");
        assert_decision_kept_open(&st, "dec-pg-oid", "msg-pg-oid", "task-pg-oid", "open", &ctx);
        let evs = st.events_since(before, None).unwrap();
        assert!(events_of(&evs, "decision.answered").is_empty(), "[{ctx}] decision.answered");
        assert!(events_of(&evs, "decision.resolved").is_empty(), "[{ctx}] decision.resolved");
    }

    // EC1c: Malformed non-null `metadata.policy_grant` and option-level `policy_grant`
    // (on either `decision_packet.options[]` or top-level `options[]`) fail closed, even when
    // the reply names a `two_way` option like "keep_held" (while explicit `null` is ordinary).
    let malformed_cases: Vec<(&str, Value, Option<Value>, Value)> = vec![
        ("string", pg_packet("grant_core"), None, json!({ "policy_grant": "core" })),
        ("bool", pg_packet("grant_core"), None, json!({ "policy_grant": true })),
        ("empty_obj", pg_packet("grant_core"), None, json!({ "policy_grant": {} })),
        (
            "bad_root",
            pg_packet("grant_core"),
            None,
            json!({ "policy_grant": { "task_id": "task-m", "origin_message_id": "msg-root", "roots": ["other"] } }),
        ),
        (
            "pinned_to_two_way",
            pg_packet("grant_core"),
            None,
            json!({ "policy_grant": valid_pg_spec("task-m", Some("keep_held")) }),
        ),
        (
            "unknown_field",
            pg_packet("grant_core"),
            None,
            json!({ "policy_grant": { "task_id": "task-m", "origin_message_id": "msg-root", "roots": ["core"], "extra": 1 } }),
        ),
        (
            "packet_option_grant",
            json!({
                "headline": "Grant core?",
                "context": "Option-level grant.",
                "options": [
                    { "id": "grant_core", "label": "Grant core", "door": "one_way", "policy_grant": valid_pg_spec("task-m", Some("grant_core")) },
                    { "id": "keep_held", "label": "Keep on hold", "door": "two_way" }
                ],
                "recommended_option_id": "grant_core"
            }),
            None,
            json!({}),
        ),
        (
            "top_option_grant",
            pg_packet("grant_core"),
            Some(json!([
                { "id": "grant_core", "label": "Grant core/ approval", "door": "one_way", "policy_grant": "bad" },
                { "id": "keep_held", "label": "Keep on hold", "door": "two_way" }
            ])),
            json!({}),
        ),
    ];
    for path in [ReplyPath::Sync, ReplyPath::Async] {
        for (label, packet, top_opts, meta) in &malformed_cases {
            for reply in ["Approved", "grant_core", "keep_held"] {
                let st = setup_decision_reply_store(path);
                seed_waiting_task(&st, "task-m", "msg-root");
                seed_linked_decision(
                    &st,
                    LinkedDecisionSeed {
                        dec_id: "dec-m",
                        msg_id: "msg-m",
                        task_id: "task-m",
                        thread_id: "msg-root",
                        packet: packet.clone(),
                        top_options: top_opts.clone(),
                        metadata_extra: meta.clone(),
                        decision_status: "open",
                        node_prefix_refs: false,
                    },
                );
                let before = st.head_seq().unwrap();
                send_human_reply(&st, path, "msg-r", reply).await;
                let ctx = format!("{path:?}:{label}:{reply}");
                assert_decision_kept_open(&st, "dec-m", "msg-m", "task-m", "open", &ctx);
                let evs = st.events_since(before, None).unwrap();
                assert!(events_of(&evs, "decision.answered").is_empty(), "[{ctx}]");
                assert!(events_of(&evs, "decision.resolved").is_empty(), "[{ctx}]");
            }
        }

        // Non-grant `one_way` option on a valid `policy_grant` decision is also blocked.
        let st = setup_decision_reply_store(path);
        seed_waiting_task(&st, "task-ow", "msg-root");
        seed_linked_decision(
            &st,
            LinkedDecisionSeed {
                dec_id: "dec-ow",
                msg_id: "msg-ow",
                task_id: "task-ow",
                thread_id: "msg-root",
                packet: json!({
                    "headline": "Grant or discard?",
                    "context": "Two one-way options.",
                    "options": [
                        { "id": "grant_core", "label": "Grant core", "door": "one_way" },
                        { "id": "drop_branch", "label": "Drop branch", "door": "one_way" },
                        { "id": "keep_held", "label": "Keep on hold", "door": "two_way" }
                    ],
                    "recommended_option_id": "drop_branch"
                }),
                top_options: None,
                metadata_extra: json!({ "policy_grant": valid_pg_spec("task-ow", Some("grant_core")) }),
                decision_status: "open",
                node_prefix_refs: false,
            },
        );
        send_human_reply(&st, path, "msg-r-ow", "drop_branch").await;
        assert_decision_kept_open(&st, "dec-ow", "msg-ow", "task-ow", "open", &format!("{path:?}:drop_branch"));
        send_human_reply(&st, path, "msg-r-rec", "choose recommended").await;
        assert_decision_kept_open(&st, "dec-ow", "msg-ow", "task-ow", "open", &format!("{path:?}:rec_one_way"));

        // Explicit `metadata.policy_grant: null` behaves like an ordinary decision.
        let st_null = setup_decision_reply_store(path);
        seed_waiting_task(&st_null, "task-null", "msg-root");
        seed_linked_decision(
            &st_null,
            LinkedDecisionSeed {
                dec_id: "dec-null",
                msg_id: "msg-null",
                task_id: "task-null",
                thread_id: "msg-root",
                packet: pg_packet("keep_held"),
                top_options: None,
                metadata_extra: json!({ "policy_grant": null }),
                decision_status: "open",
                node_prefix_refs: false,
            },
        );
        send_human_reply(&st_null, path, "msg-r-null", "Approved").await;
        assert_eq!(
            st_null.node_get("dec-null").unwrap().unwrap().body["decision_status"],
            "answered",
            "[{path:?}] null policy_grant should remain ordinary"
        );
        assert!(!st_null.node_get("msg-null").unwrap().unwrap().has_tag("waiting:human:owner"));
    }

    // EC2: Clarifying question transitions `open -> clarifying`, agent reply reopens
    // `clarifying -> open`, and explicit non-grant `two_way` option resolves to `answered`
    // and clears the linked message wait (without touching `waiting:external:core-root-grant`).
    for path in [ReplyPath::Sync, ReplyPath::Async] {
        for choice in ["keep_held", "Keep on hold", "choose keep_held", "and yes, keep_held"] {
            let st = setup_decision_reply_store(path);
            seed_waiting_task(&st, "task-ec2", "msg-root");
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-ec2",
                    msg_id: "msg-ec2",
                    task_id: "task-ec2",
                    thread_id: "msg-root",
                    packet: pg_packet("grant_core"),
                    top_options: None,
                    metadata_extra: json!({ "policy_grant": valid_pg_spec("task-ec2", Some("grant_core")) }),
                    decision_status: "open",
                    node_prefix_refs: false,
                },
            );
            let ctx = format!("{path:?}:{choice}");
            send_human_reply(&st, path, "msg-q", "Which files does this touch?").await;
            assert_decision_kept_open(&st, "dec-ec2", "msg-ec2", "task-ec2", "clarifying", &ctx);

            match path {
                ReplyPath::Sync => {
                    let st_c = st.clone();
                    tokio::task::spawn_blocking(move || {
                        reply_in_store(
                            &st_c,
                            &agent("lead"),
                            ReplyReq {
                                thread_id: Some("msg-root".into()),
                                body: "Only core/src/state/approval.rs.".into(),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .unwrap()
                    .unwrap();
                }
                ReplyPath::Async => {
                    apply_async_reply_reconcile(
                        &st,
                        "msg-a",
                        &agent("lead"),
                        json!({
                            "body": "Only core/src/state/approval.rs.",
                            "channel": "main",
                            "thread_id": "msg-root",
                        }),
                    )
                    .await;
                }
            }
            assert_decision_kept_open(&st, "dec-ec2", "msg-ec2", "task-ec2", "open", &ctx);

            send_human_reply(&st, path, "msg-choose", choice).await;
            let dec = st.node_get("dec-ec2").unwrap().unwrap();
            assert_eq!(dec.body["status"], "responded", "[{ctx}]");
            assert_eq!(dec.body["decision_status"], "answered", "[{ctx}]");
            assert_eq!(dec.body["chosen_option_id"], "keep_held", "[{ctx}]");
            assert!(!dec.has_tag("waiting:human:owner"), "[{ctx}]");
            assert!(!st.node_get("msg-ec2").unwrap().unwrap().has_tag("waiting:human:owner"), "[{ctx}]");
            assert!(!st.node_get("task-ec2").unwrap().unwrap().has_tag("waiting:human:owner"), "[{ctx}]");
        }
    }

    // EC3: Mixed thread (policy_grant decision + ordinary two_way decision + plain waiting msg)
    // and scoped reply (`node_id = task-ord`) keep the policy_grant decision, its linked message,
    // and its subject task waiting while resolving the ordinary decision and plain wait.
    for path in [ReplyPath::Sync, ReplyPath::Async] {
        for scoped_to_ord in [false, true] {
            let st = setup_decision_reply_store(path);
            seed_waiting_task(&st, "task-pg", "msg-root");
            seed_waiting_task(&st, "task-ord", "msg-root");
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-pg",
                    msg_id: "msg-pg",
                    task_id: "task-pg",
                    thread_id: "msg-root",
                    packet: pg_packet("grant_core"),
                    top_options: None,
                    metadata_extra: json!({ "policy_grant": valid_pg_spec("task-pg", Some("grant_core")) }),
                    decision_status: "open",
                    node_prefix_refs: false,
                },
            );
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-ord",
                    msg_id: "msg-ord",
                    task_id: "task-ord",
                    thread_id: "msg-root",
                    packet: json!({
                        "headline": "Apply docs tweak?",
                        "context": "Small wording update.",
                        "options": [
                            { "id": "apply", "label": "Apply tweak", "door": "two_way" },
                            { "id": "skip", "label": "Skip", "door": "two_way" }
                        ],
                        "recommended_option_id": "apply"
                    }),
                    top_options: None,
                    metadata_extra: json!({}),
                    decision_status: "open",
                    node_prefix_refs: false,
                },
            );
            st.commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("msg-plain".into()),
                    tags: vec!["message".into(), "channel:main".into(), "waiting:human:owner".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "body": "Plain waiting note",
                        "channel": "main",
                        "thread_id": "msg-root",
                    }),
                }],
            )
            .unwrap();

            let before = st.head_seq().unwrap();
            match path {
                ReplyPath::Sync => {
                    let st_c = st.clone();
                    tokio::task::spawn_blocking(move || {
                        reply_in_store(
                            &st_c,
                            &human("owner"),
                            ReplyReq {
                                thread_id: Some("msg-root".into()),
                                node_id: scoped_to_ord.then(|| "task-ord".into()),
                                body: "Yes, approved".into(),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .unwrap()
                    .expect("mixed-thread sync reply must not abort with 409");
                }
                ReplyPath::Async => {
                    let mut body = json!({
                        "body": "Yes, approved",
                        "channel": "main",
                        "thread_id": "msg-root",
                    });
                    if scoped_to_ord {
                        body["node_id"] = json!("task-ord");
                    }
                    apply_async_reply_reconcile(&st, "msg-mix", &human("owner"), body).await;
                }
            }
            let ctx = format!("{path:?}:scoped={scoped_to_ord}");
            assert_decision_kept_open(&st, "dec-pg", "msg-pg", "task-pg", "open", &ctx);
            let ord = st.node_get("dec-ord").unwrap().unwrap();
            assert_eq!(ord.body["decision_status"], "answered", "[{ctx}] dec-ord");
            assert_eq!(ord.body["status"], "responded", "[{ctx}] dec-ord");
            assert!(!st.node_get("msg-ord").unwrap().unwrap().has_tag("waiting:human:owner"), "[{ctx}]");
            assert!(!st.node_get("task-ord").unwrap().unwrap().has_tag("waiting:human:owner"), "[{ctx}]");
            assert!(!st.node_get("msg-plain").unwrap().unwrap().has_tag("waiting:human:owner"), "[{ctx}]");
            let evs = st.events_since(before, None).unwrap();
            assert!(
                events_of(&evs, "decision.answered").iter().all(|e| e.target != "dec-pg"),
                "[{ctx}] dec-pg must not emit decision.answered"
            );
            assert!(
                events_of(&evs, "decision.resolved").iter().all(|e| e.target != "dec-pg"),
                "[{ctx}] dec-pg must not emit decision.resolved"
            );
        }
    }
}

#[tokio::test]
async fn conjunction_led_mixed_question_decision_replies_sync_and_async() {
    let packet = json!({
        "headline": "Approve scoped test-only fix?",
        "context": "Avoids a startup timing flake.",
        "options": [
            { "id": "a", "label": "Approve scoped test-only fix", "door": "two_way" },
            { "id": "b", "label": "Defer until it recurs", "door": "two_way" }
        ],
        "recommended_option_id": "a"
    });

    let decide_cases = [
        "How do I open the linked decision? And yes I approve the scoped test only fix",
        "It says resolve linked decision first but I don't know how to access that? And shouldn't I be able to resolve it via chat and that should resolve the canonical view state item related to this? And yes I approve the scoped test only fix",
        "Why did it flake? Also, go ahead.",
        "Is this tracked? Anyway, lgtm",
        "Is this tracked? Anyways, lgtm.",
        "Can we clean that up later? But yes, proceed.",
        "Which one is smaller? So pick option 2.",
        "Will it rerun? Either way, ship it.",
        "Did it pass once? Still, approve.",
        "Any blocker? Otherwise, go ahead.",
        "Quick question, is it reversible? Plus, approved.",
        "Where is the log? Btw, lgtm.",
        "Did you check the timeout? Oh, yes, go ahead.",
        "And yes, approved, can you also add a test?",
    ];

    let clarify_cases = [
        "And should I approve?",
        "And yes, wait, what happens next?",
        "Why did it fail? And I don't approve.",
        "And if approved, does it restart?",
        "Also, approve, or wait?",
        "And yes, approve, right?",
        "And approve?",
        "Also approve, or wait?",
        "And yes approve, right?",
    ];

    for path in [ReplyPath::Sync, ReplyPath::Async] {
        for (idx, text) in decide_cases.into_iter().enumerate() {
            let st = setup_decision_reply_store(path);
            seed_waiting_task(&st, "task-c", "msg-root");
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-c",
                    msg_id: "msg-c",
                    task_id: "task-c",
                    thread_id: "msg-root",
                    packet: packet.clone(),
                    top_options: None,
                    metadata_extra: json!({}),
                    decision_status: "open",
                    node_prefix_refs: false,
                },
            );
            send_human_reply(&st, path, &format!("msg-d-{idx}"), text).await;
            let dec = st.node_get("dec-c").unwrap().unwrap();
            assert_eq!(dec.body["decision_status"], "answered", "[{path:?}] expected Decide: {text}");
            assert!(
                !st.node_get("msg-c").unwrap().unwrap().has_tag("waiting:human:owner"),
                "[{path:?}] expected linked msg wait cleared: {text}"
            );
            assert!(
                !st.node_get("task-c").unwrap().unwrap().has_tag("waiting:human:owner"),
                "[{path:?}] expected task wait cleared: {text}"
            );
        }

        for (idx, text) in clarify_cases.into_iter().enumerate() {
            let st = setup_decision_reply_store(path);
            seed_waiting_task(&st, "task-c", "msg-root");
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-c",
                    msg_id: "msg-c",
                    task_id: "task-c",
                    thread_id: "msg-root",
                    packet: packet.clone(),
                    top_options: None,
                    metadata_extra: json!({}),
                    decision_status: "open",
                    node_prefix_refs: false,
                },
            );
            send_human_reply(&st, path, &format!("msg-q-{idx}"), text).await;
            assert_decision_kept_open(
                &st,
                "dec-c",
                "msg-c",
                "task-c",
                "clarifying",
                &format!("{path:?}:Clarify:{text}"),
            );
        }

        for (idx, (text, want_id)) in [
            ("and yes, option a", "a"),
            ("also, choose option b", "b"),
            ("either way, go with a", "a"),
        ]
        .into_iter()
        .enumerate()
        {
            let st = setup_decision_reply_store(path);
            seed_waiting_task(&st, "task-c", "msg-root");
            seed_linked_decision(
                &st,
                LinkedDecisionSeed {
                    dec_id: "dec-c",
                    msg_id: "msg-c",
                    task_id: "task-c",
                    thread_id: "msg-root",
                    packet: packet.clone(),
                    top_options: None,
                    metadata_extra: json!({}),
                    decision_status: "open",
                    node_prefix_refs: false,
                },
            );
            send_human_reply(&st, path, &format!("msg-o-{idx}"), text).await;
            let dec = st.node_get("dec-c").unwrap().unwrap();
            assert_eq!(dec.body["decision_status"], "answered", "[{path:?}] {text}");
            assert_eq!(dec.body["chosen_option_id"], want_id, "[{path:?}] {text}");
        }
    }
}

#[tokio::test]
async fn store_reply_decision_flattens_multiline_context_roots_nested_thread_and_wires_lead_prompt() {
    use impromptu_core::agent::SystemPrompt;
    use impromptu_core::tool::{DoorClass, FuncToolExt};
    use impromptu_services::inbox::InboxResponseValidator;
    use impromptu_services::RoleToolPolicyConfig;
    use impromptu_swarm::{
        StoreWiringOpts, LEAD_AUTONOMY_PROMPT, REPLY_BOUNDARY_PROMPT,
    };

    let st = setup_store(in_memory_store());
    st.register_commit_validator(std::sync::Arc::new(InboxResponseValidator::default()))
        .unwrap();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_human(&st, "alice");
    register_agent(&st, "lead", &["lead"]);

    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("msg-ml-root".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "Plan the rollout", "author": "human:alice", "channel": "main" }),
            expected_version: None,
        },
    )
    .unwrap();
    let child = reply_in_store(
        &st,
        &human("alice"),
        ReplyReq {
            thread_id: Some("msg-ml-root".into()),
            body: "Also check canary".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &StoreRouter::new(st.clone(), agent("lead")));
    let tool = ctx.funcs.iter().find(|f| f.name == "store_reply").expect("store_reply");
    let desc = tool.tool_schema().unwrap()["description"].as_str().unwrap().to_string();
    assert!(desc.contains("Decision Card") && desc.contains("decision"), "{desc}");

    // Untagged human-directed question directs the agent to proceed autonomously or emit a Decision Card.
    let err = tool
        .invoke(
            Input::new(
                "store_reply",
                Event::new(
                    "tool.call",
                    json!({ "thread_id": "msg-ml-root", "body": "Should I run the canary?" }),
                ),
                1,
            ),
            None,
        )
        .await
        .expect_err("untagged question must fail");
    for needle in ["store_reply not posted:", "proceed autonomously", "Decision Card", "`decision`"] {
        assert!(err.contains(needle), "missing '{needle}' in {err}");
    }

    // Multi-line body without `why_blocked` on a nested reply commits past InboxResponseValidator,
    // flattens `context`, preserves raw body in `technical_details`, anchors to thread root, and
    // records `channel` + `thread:<root>` tag.
    let out = tool
        .invoke(
            Input::new(
                "store_reply",
                Event::new(
                    "tool.call",
                    json!({
                        "thread_id": child.message.id,
                        "body": "Line one.\nLine two.",
                        "waiting_on": ["human:alice"],
                        "decision": {
                            "question": "Pick rollout?",
                            "options": ["Canary", "Full"],
                            "recommendation": "Canary"
                        }
                    }),
                ),
                2,
            ),
            None,
        )
        .await
        .expect("multi-line decision reply must pass InboxResponseValidator");
    let out_json: Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
    let msg_id = out_json["message"]["id"].as_str().unwrap();
    let msg = st.node_get(msg_id).unwrap().unwrap();
    let dec_id = msg.body["decision_id"].as_str().unwrap();
    let dec = st.node_get(dec_id).unwrap().unwrap();
    assert_eq!(dec.body["decision_packet"]["context"], "Line one. Line two.");
    assert_eq!(dec.body["decision_packet"]["technical_details"], "Line one.\nLine two.");
    assert_eq!(dec.body["decision_packet"]["recommended_option_id"], "opt_0");
    assert_eq!(dec.body["thread_id"], "msg-ml-root");
    assert_eq!(dec.body["channel"], "main");
    assert!(dec.has_tag("thread:msg-ml-root"), "tags={:?}", dec.tags);

    // Native lead default role policy allows `store_reply` (two_way) and `wire_store_agent_lifecycle`
    // injects `LEAD_AUTONOMY_PROMPT` for `lead`/`lead-*` (not `worker`).
    let lead_pol = RoleToolPolicyConfig::default_for_role("lead");
    assert_eq!(lead_pol.max_door, Some(DoorClass::TwoWay));
    assert!(!lead_pol.deny.iter().any(|d| d == "store_reply"));
    assert!(REPLY_BOUNDARY_PROMPT.contains("Decision Card") && REPLY_BOUNDARY_PROMPT.contains("`decision`"));

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lead_prompt.db");
    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\n", db.display())).unwrap();
    for (role, principal, expect_lead) in [
        ("lead", "lead", true),
        ("lead-ops", "lead-ops", true),
        ("worker", "worker-1", false),
    ] {
        let mut wctx = Context::new();
        support::wire_store_agent_lifecycle(
            &mut wctx,
            StoreWiringOpts {
                cfg_path: Some(&cfg),
                principal: Some(principal),
                role: Some(role),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(wctx.funcs.iter().any(|f| f.name == "store_reply"));
        let sp = wctx.extensions.get::<SystemPrompt>().map(|s| s.0.clone()).unwrap_or_default();
        assert!(sp.contains(REPLY_BOUNDARY_PROMPT), "role={role} sp={sp}");
        assert_eq!(sp.contains(LEAD_AUTONOMY_PROMPT), expect_lead, "role={role} sp={sp}");
    }
}
