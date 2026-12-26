//! Behavioral tests for the unified `waiting:<target>` node-tag contract,
//! `set_waiting_on` tool, `WakeRouter` wake delivery, convenience wiring
//! (`store_reply`, `task_*`, `goal_upsert`), review/terminal auto-clear, and
//! SQLite restart durability.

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
    actor_upsert, configure_swarm_store, register_swarm_domain_tools, reply_in_store,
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
    actor_upsert(
        st,
        &human("admin"),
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
    // Task created via canonical `plugins/tasks` (never emits `waiting:*`); raw `waiting:*` in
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
    std::fs::read_to_string(&p).expect("read plugins/swarm/plugin.toml")
}

#[test]
fn commit_time_validator_rejects_malformed_waiting_tags_across_callers_and_ops() {
    use impromptu_store::{CommitOp, Precondition};
    use impromptu_swarm::{
        merge_tags, node_merge, validate_waiting_before_commit, MergeTagsReq, NodeMergeReq,
        EVENT_TAGS_MERGED, MAX_WAIT_TARGETS_PER_NODE,
    };

    let st = setup_full_swarm_store(Vec::new());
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
            patch: json!({ "status": "done", "required_approvals": 0 }),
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
            patch: json!({ "status": "done", "required_approvals": 0 }),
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
        PrincipalRole, TenancyMode, TrustedContext, ELEVATION_CONSUMED_EVENT,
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
    let alice_tenancy = TenancyMode::multi_user(["human:alice"], members);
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
        PowerGroup, TenancyMode, TrustedContext,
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
    let open = || {
        RpcStoreOpener::default()
            .with_config_path(Some(cfg_path.as_path()))
            .open(&StoreTarget::Sqlite(db.clone()))
            .unwrap()
    };

    let tenancy = TenancyMode::single_user("human:owner");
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
async fn pulse_collect_waiting_hook_and_manifest_contract_cleanliness() {
    use impromptu_core::plugin::parse_plugin_manifest_str;
    use impromptu_services::contracts::{ContractGraph, EntityScope};
    use impromptu_swarm::{PULSE_COLLECT_WAITING, PULSE_SOURCE_WAITING, SWARM_DOMAIN_TOOL_NAMES};
    use impromptu_turn::{DoorClass, FuncToolExt};
    use std::path::Path;

    let st = setup_full_swarm_store(Vec::new());
    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("t-p0".into()),
            tags: vec!["task".into(), "waiting:human:owner".into(), "waiting:external:ci".into()],
            body: json!({ "title": "Approve rollback", "summary": "Urgent", "priority": 0 }),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &agent("worker1"),
        NodePutReq {
            id: Some("t-p2".into()),
            tags: vec!["task".into(), "waiting:human:alice".into(), "waiting:agent:rev1".into()],
            body: json!({ "title": "Pick copy", "priority": 2 }),
            expected_version: None,
        },
    )
    .unwrap();
    // Terminal node with stale wait seeded directly on backend must be skipped.
    st.backend()
        .commit(
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("t-done".into()),
                tags: vec!["task".into(), "status:done".into(), "waiting:human:owner".into()],
                owner: "agent:worker1".into(),
                body: json!({ "title": "Already done", "status": "done", "priority": 0 }),
            }],
        )
        .unwrap();

    let mut ctx = Context::new();
    let router = StoreRouter::new(st.clone(), agent("cos"));
    register_swarm_domain_tools(&mut ctx, &router);
    assert_eq!(ctx.funcs.iter().filter(|f| f.is_tool()).count(), SWARM_DOMAIN_TOOL_NAMES.len());
    let cg = ContractGraph::from_context(&ctx, EntityScope::Agent).check();
    assert!(cg.is_clean(), "ContractGraph must stay clean: {:#?}", cg.findings);

    let collector = ctx
        .funcs
        .iter()
        .find(|f| f.name == PULSE_COLLECT_WAITING)
        .expect("pulse.collect.waiting registered")
        .clone();
    assert!(!collector.is_tool());
    assert!(collector.on.is_empty());
    assert_eq!(collector.door(), DoorClass::Read);

    let out = collector
        .invoke(
            Input::new(
                PULSE_COLLECT_WAITING,
                Event::new(PULSE_COLLECT_WAITING, json!({ "since_ms": 0 })),
                1,
            ),
            None,
        )
        .await
        .unwrap();
    let items = out.value["items"].as_array().expect("items array");
    assert_eq!(items.len(), 2, "expected only open non-terminal human waits: {items:?}");
    let p0 = items.iter().find(|i| i["dedup_key"] == "wait:t-p0:human:owner").unwrap();
    assert_eq!(p0["source"], PULSE_SOURCE_WAITING);
    assert_eq!(p0["tier"], "urgent");
    assert_eq!(p0["meta"]["requester"], "agent:worker1");
    let p2 = items.iter().find(|i| i["dedup_key"] == "wait:t-p2:human:alice").unwrap();
    assert_eq!(p2["tier"], "digest");
    let max_ts = p0["timestamp_ms"].as_u64().unwrap().max(p2["timestamp_ms"].as_u64().unwrap());
    assert_eq!(out.value["cursor"], json!(max_ts.to_string()));

    // `since_ms` filter, explicit non-external target, external target skip, and strict config.
    let future = collector
        .invoke(
            Input::new(
                PULSE_COLLECT_WAITING,
                Event::new(PULSE_COLLECT_WAITING, json!({ "since_ms": max_ts + 1 })),
                2,
            ),
            None,
        )
        .await
        .unwrap();
    assert!(future.value["items"].as_array().unwrap().is_empty());
    let agent_only = collector
        .invoke(
            Input::new(
                PULSE_COLLECT_WAITING,
                Event::new(PULSE_COLLECT_WAITING, json!({ "config": { "target": "agent:rev1" } })),
                3,
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(agent_only.value["items"].as_array().unwrap().len(), 1);
    let ext_only = collector
        .invoke(
            Input::new(
                PULSE_COLLECT_WAITING,
                Event::new(PULSE_COLLECT_WAITING, json!({ "config": { "target": "external:ci" } })),
                4,
            ),
            None,
        )
        .await
        .unwrap();
    assert!(ext_only.value["items"].as_array().unwrap().is_empty());
    assert!(collector
        .invoke(
            Input::new(
                PULSE_COLLECT_WAITING,
                Event::new(PULSE_COLLECT_WAITING, json!({ "config": { "bogus": true } })),
                5
            ),
            None
        )
        .await
        .is_err());

    // `plugins/swarm/plugin.toml` declares sole `waiting:` ownership and `wait.*` lifecycle emits.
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
    // sources outside `plugins/swarm` (and none in `plugins/services/tests`).
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if repo_root.join("plugins/services/src/inbox.rs").is_file() {
        let mut dirs = vec![
            repo_root.join("core/src"),
            repo_root.join("imp/src"),
            repo_root.join("ui/src"),
            repo_root.join("plugins/services/tests"),
        ];
        if let Ok(entries) = std::fs::read_dir(repo_root.join("plugins")) {
            for ent in entries.flatten() {
                if ent.file_name() != "swarm" && ent.path().join("src").is_dir() {
                    dirs.push(ent.path().join("src"));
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
        assert!(leaks.is_empty(), "raw waiting: literal found outside plugins/swarm: {leaks:?}");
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
    use impromptu_turn::{ContextToolExt, ContextTurnExt, ToolCall};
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
            vec![ToolCall {
                id: "r1".into(),
                name: "store_reply".into(),
                args: json!({ "body": body, "to": to }),
                signature: None,
            }],
            0,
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
            vec![ToolCall { id: "r2".into(), name: "store_reply".into(), args, signature: None }],
            0,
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
    st.install_hook_plugin(&Swarm::default()).unwrap();
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "lead", &["lead"]);
    register_human(&st, "alice");
    st.register_schema_provider(&WaitingGraphSchemas).unwrap();
    impromptu_tasks::register_tasks_schemas_on_store(&st).unwrap();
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
    st.register_schema_provider(&WaitingGraphSchemas).unwrap();
    st.register_schema_provider(&InboxGraphSchemas).unwrap();

    // 1. Canonical `plugins/tasks` `task.needs_decision` omits `payload.status` (putting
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
    assert!(snap.items.iter().any(|i| i.node_id == ask_id && i.thread_id.as_deref() == Some("msg-root")));
    assert!(snap.items.iter().any(|i| i.node_id == "goal-3" && i.linked_message_ids.contains(&"msg-root".into())));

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

    // Standalone `plugins/tasks` (no `Swarm` hooks) emits `task.reviewed` and leaves `waiting:*`
    // untouched with zero `wait.{opened,resolved}` events.
    let raw = in_memory_store();
    impromptu_tasks::configure_tasks_store(&raw).unwrap();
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
    assert!(!impromptu_swarm::waiting::is_multi_user_store(&pol_st));
    pol_st
        .node_put(
            &human("alice"),
            NodePutReq {
                id: Some("policy:rbac".into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "tenancy": { "mode": "multi_user" } }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(impromptu_swarm::waiting::is_multi_user_store(&pol_st));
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
