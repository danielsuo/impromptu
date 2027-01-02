//! Behavioral tests for live pre-LLM per-thread agent activity (`activity.rs` + `AttentionCap`
//! `swarm_wake` projection + `actors.rs` / `register_agent_spec` lifecycle cleanup).

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::Event;
use impromptu_store::{
    Caller, CommitError, CommitOp, CommitResult, Handle, MemoryBackend, NodePutReq, Precondition,
    Store, StoreBackend, StoreEvent, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    STORE_PRINCIPAL,
};
use impromptu_swarm::activity::{clear_interrupted_turn, collect_activity_snapshot_for_thread};
use impromptu_swarm::actor_bridge::EVENT_AGENT_PAGE_IN_FAILED;
use impromptu_swarm::role_fork::META_FORK_ORIGIN_NODE;
use impromptu_swarm::wake_router::EDGE_LEADS;
use impromptu_swarm::{
    actor_get, actor_patch_meta, actor_upsert, clear_steered_active_thread,
    collect_activity_snapshot, collect_thread_activity, delivered_wake_node_id, format_fork_wake_prompt, is_human_message_wake_payload,
    mark_actor_offline, mark_actor_retired_as, now_epoch_ms, promote_turn_activity,
    promote_turn_thinking, record_fork_consumed_wake, record_turn_end, record_turn_start,
    record_turn_steered_nodes, record_turn_tool_call, register_agent_spec, ActivityPhase,
    ActorUpsertReq, AttentionCap, DeliveredWakeState, StoreAgentSpec, ThreadActivity,
    ThreadActivityOpts, WakeRouter, ACTIVE_TURN_META_KEYS, DEFAULT_PENDING_WAKE_TTL_MS,
    EDGE_WORKING_ON, EVENT_CRON_TICK, EVENT_WAKE_DELIVER, EVENT_WAKE_DISPATCH,
    EVENT_WORKER_ERROR, MAX_DELIVERED_WAKES_PER_ACTOR, META_ACTIVE_NODE, META_ACTIVE_NODES,
    META_ACTIVE_PHASE, META_ACTIVE_SINCE_MS, META_ACTIVE_THREAD, META_ACTIVE_TOOL,
    META_ACTIVE_TURN, META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS, META_FORK_OF,
    META_FORK_ORIGIN_THREAD, TAG_RETIRED, TAG_SWARM_WAKE,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;

fn human(id: &str) -> Caller {
    Caller::human(id).expect("valid human caller")
}

fn agent(id: &str) -> Caller {
    Caller::new(format!("agent:{id}"))
}

fn clocked_store(with_hooks: bool, window_ms: i64, deliver_leading_edge: bool) -> (Store, Arc<AtomicI64>) {
    let clk = Arc::new(AtomicI64::new(now_epoch_ms()));
    let c = Arc::clone(&clk);
    let backend = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    let st = Store::from_backend(backend);
    st.seed_owner("human:admin").unwrap();
    configure_swarm_store(&st);
    if with_hooks {
        st.install_hook_plugin(&WakeRouter::default()).unwrap();
        st.install_hook_plugin(&AttentionCap {
            enabled: true,
            window_ms,
            deliver_leading_edge,
        })
        .unwrap();
    }
    (st, clk)
}

fn register_agent(st: &Store, id: &str, roles: &[&str], extra_tags: &[&str]) {
    let mut handles = vec![format!("agent:{id}")];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    handles.extend(extra_tags.iter().map(|t| (*t).to_string()));
    actor_upsert(
        st,
        &Caller::store(),
        ActorUpsertReq { id: Some(id.into()), handles, ..Default::default() },
    )
    .unwrap();
}

fn bind_channel_lead(st: &Store, lead_actor: &str, channel: &str) {
    st.edge_put_kind(
        &Caller::new(lead_actor),
        lead_actor,
        &Handle::Node(format!("channel:{channel}")),
        EDGE_LEADS,
    )
    .unwrap();
}

fn put_node(st: &Store, caller: &Caller, id: &str, tags: &[&str], body: Value) {
    st.node_put(
        caller,
        NodePutReq {
            id: Some(id.into()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            body,
            expected_version: None,
        },
    )
    .unwrap();
}

fn wake_deliver_events(st: &Store) -> Vec<StoreEvent> {
    st.events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER)
        .collect()
}

#[track_caller]
fn assert_activity(
    map: &std::collections::BTreeMap<String, ThreadActivity>,
    thread_id: &str,
    phase: ActivityPhase,
    agents: &[&str],
) {
    let got = map.get(thread_id).unwrap_or_else(|| panic!("missing activity for {thread_id}: {map:?}"));
    assert_eq!(got.phase, phase, "phase mismatch for {thread_id}: {got:?}");
    let expected: Vec<String> = agents.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(got.agents, expected, "agents mismatch for {thread_id}: {got:?}");
}

#[test]
fn pre_llm_wake_projects_immediately_and_skips_when_no_online_agent_or_disabled() {
    // 1. Swarm hooks disabled -> zero bogus @lead looking…
    let (disabled, dclk) = clocked_store(false, 0, true);
    register_agent(&disabled, "lead", &["lead"], &[]);
    put_node(&disabled, &human("alice"), "msg-0", &["message"], json!({ "body": "hi @lead" }));
    let act = collect_thread_activity(&disabled, dclk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(act.is_empty(), "disabled hooks must not fabricate activity: {act:?}");

    // 2. Zero agents online -> zero bogus @lead looking…
    let (empty, eclk) = clocked_store(true, 0, true);
    put_node(&empty, &human("alice"), "msg-0", &["message"], json!({ "body": "hello" }));
    let act = collect_thread_activity(&empty, eclk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(act.is_empty(), "zero agents must not fabricate activity: {act:?}");

    // 3. Online lead + human post -> immediate wake.deliver + projected swarm_wake node BEFORE turn.start.
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    bind_channel_lead(&st, "agent:lead", "main");
    put_node(
        &st,
        &human("alice"),
        "msg-1",
        &["message", "channel:main"],
        json!({ "body": "Can you check this @lead?", "author": "human:alice" }),
    );

    let wakes = wake_deliver_events(&st);
    assert!(!wakes.is_empty(), "expected synchronous wake.deliver on human post");
    let wake_node = st
        .node_get(&delivered_wake_node_id("agent:lead"))
        .unwrap()
        .expect("AttentionCap must project delivered wake node for SSE");
    assert!(wake_node.tags.iter().any(|t| t == "state"));
    assert!(wake_node.tags.iter().any(|t| t == TAG_SWARM_WAKE));

    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&act, "msg-1", ActivityPhase::Looking, &["lead"]);

    // 4. Offline lead -> unconsumed wake does NOT render.
    mark_actor_offline(&st, "lead");
    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(act.is_empty(), "offline lead must not show looking: {act:?}");
}

#[test]
fn turn_start_dedups_wake_resolves_reply_chain_and_promotes_once_per_turn() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "reviewer", &["reviewer"], &[]);

    put_node(&st, &human("alice"), "msg-root", &["message"], json!({ "body": "root @lead" }));
    put_node(
        &st,
        &agent("lead"),
        "reply-1",
        &["message"],
        json!({ "body": "first reply", "parent_id": "msg-root" }),
    );
    st.edge_put_kind(&agent("lead"), "reply-1", &Handle::Node("msg-root".into()), "reply_to")
        .unwrap();
    put_node(
        &st,
        &human("alice"),
        "reply-2",
        &["message"],
        json!({ "body": "nested reply @lead", "parent_id": "reply-1" }),
    );
    st.edge_put_kind(&human("alice"), "reply-2", &Handle::Node("reply-1".into()), "reply_to")
        .unwrap();

    let wakes = wake_deliver_events(&st);
    let last_seq = wakes.last().unwrap().seq;
    let user_input = format!(
        "[store:default seq={last_seq} kind=wake.deliver] {}",
        json!({ "node_id": "reply-2", "source_seq": last_seq })
    );
    let started = record_turn_start(&st, "agent:lead", &json!({ "user_input": user_input }), None)
        .unwrap()
        .expect("lead updated");
    assert_eq!(started.meta[META_ACTIVE_TURN], json!(true));
    assert_eq!(started.meta[META_ACTIVE_PHASE], json!("looking"));
    assert_eq!(started.meta[META_ACTIVE_THREAD], json!("msg-root"));

    // Deduplicated with pending wake: single "lead" entry, no "agent:" prefix.
    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&act, "msg-root", ActivityPhase::Looking, &["lead"]);
    assert!(!act.contains_key("reply-2"));

    // First tool call promotes lead -> Working; repeat call is an idempotent zero-write no-op.
    let promoted = promote_turn_activity(&st, "lead").unwrap().expect("promoted");
    assert_eq!(promoted.meta[META_ACTIVE_PHASE], json!("working"));
    let seq_after_promote = st.head_seq().unwrap();
    let again = promote_turn_activity(&st, "lead").unwrap().expect("still active");
    assert_eq!(again.version, promoted.version, "second promote must not bump actor version");
    assert_eq!(st.head_seq().unwrap(), seq_after_promote, "second promote must not write to Store");
    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&act, "msg-root", ActivityPhase::Working, &["lead"]);

    // Blocking on a permission prompt (`active_phase = "waiting"`) projects as Waiting.
    impromptu_swarm::actor_patch_meta(
        &st,
        &agent("lead"),
        "agent:lead",
        vec![(META_ACTIVE_PHASE.into(), Some(json!("waiting")))],
        None,
    )
    .unwrap();
    let act_wait =
        collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&act_wait, "msg-root", ActivityPhase::Waiting, &["lead"]);

    // End lead's turn; promoting while idle is a no-op.
    record_turn_end(&st, "lead", None).unwrap();
    assert!(promote_turn_activity(&st, "lead").unwrap().is_none());
    assert!(collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap().is_empty());

    // Reviewer starts on a task-audit reference linked to msg-root -> promotes to Reviewing.
    put_node(
        &st,
        &agent("lead"),
        "task-42",
        &["task"],
        json!({ "title": "Fix widget", "thread_id": "msg-root", "status": "in_review" }),
    );
    record_turn_start(&st, "reviewer", &json!({ "node_id": "task-42" }), None).unwrap();
    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&act, "msg-root", ActivityPhase::Looking, &["reviewer"]);
    promote_turn_activity(&st, "reviewer").unwrap();
    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&act, "msg-root", ActivityPhase::Reviewing, &["reviewer"]);
}

#[test]
fn handoff_replacement_linked_task_working_on_and_ephemeral_for() {
    let (st, clk) = clocked_store(false, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "worker1", &["worker"], &[]);
    register_agent(&st, "worker-eph", &["worker"], &["ephemeral_for:task-1"]);

    put_node(&st, &human("alice"), "msg-1", &["message"], json!({ "body": "Build feature" }));
    put_node(
        &st,
        &agent("lead"),
        "task-1",
        &["task"],
        json!({ "title": "Build feature", "thread_id": "msg-1", "status": "in_progress" }),
    );

    // Lead starts and promotes to working.
    record_turn_start(&st, "lead", &json!({ "node_id": "msg-1" }), None).unwrap();
    promote_turn_activity(&st, "lead").unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["lead"],
    );

    // worker1 has a working_on edge to task-1, but active_turn == false -> must NOT show yet.
    st.edge_put_kind(
        &agent("worker1"),
        "agent:worker1",
        &Handle::Node("task-1".into()),
        EDGE_WORKING_ON,
    )
    .unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["lead"],
    );

    // worker1 starts with empty payload (resolved via working_on -> task-1 -> msg-1) and promotes.
    clk.fetch_add(1_000, Ordering::SeqCst);
    record_turn_start(&st, "worker1", &json!({}), None).unwrap();
    promote_turn_activity(&st, "worker1").unwrap();

    // Brief overlap: sticky first-in keeps lead pinned ahead of newer worker1 until lead finishes.
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["lead", "worker1"],
    );

    // Lead finishes -> slot frees and worker1 advances cleanly.
    record_turn_end(&st, "lead", None).unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["worker1"],
    );

    // worker1 finishes (still keeping working_on edge!) -> clears to empty.
    record_turn_end(&st, "worker1", None).unwrap();
    assert!(collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap().is_empty());

    // Ephemeral worker with no trigger node & no working_on edge resolves via ephemeral_for:task-1.
    record_turn_start(&st, "worker-eph", &json!({}), None).unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Looking,
        &["worker-eph"],
    );
}

#[test]
fn many_concurrent_agents_order_and_shrink_live() {
    let (st, clk) = clocked_store(false, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "worker1", &["worker"], &[]);
    register_agent(&st, "worker2", &["worker"], &[]);
    register_agent(&st, "worker3", &["worker"], &[]);
    register_agent(&st, "reviewer", &["reviewer"], &[]);
    put_node(&st, &human("alice"), "msg-1", &["message"], json!({ "body": "Big task" }));

    // Start in ascending time: sticky first-in pins worker1, then worker2, worker3, reviewer.
    record_turn_start(&st, "worker1", &json!({ "node_id": "msg-1" }), None).unwrap();
    promote_turn_activity(&st, "worker1").unwrap();
    clk.fetch_add(100, Ordering::SeqCst);
    record_turn_start(&st, "worker2", &json!({ "node_id": "msg-1" }), None).unwrap();
    promote_turn_activity(&st, "worker2").unwrap();
    clk.fetch_add(100, Ordering::SeqCst);
    record_turn_start(&st, "worker3", &json!({ "node_id": "msg-1" }), None).unwrap();
    promote_turn_activity(&st, "worker3").unwrap();
    clk.fetch_add(100, Ordering::SeqCst);
    record_turn_start(&st, "reviewer", &json!({ "node_id": "msg-1" }), None).unwrap();
    promote_turn_activity(&st, "reviewer").unwrap();

    // 4 active: earliest-started worker1 stays pinned with its own Working phase.
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["worker1", "worker2", "worker3", "reviewer"],
    );

    // Lead also joins later as Looking -> trails earlier active agents without displacing worker1.
    clk.fetch_add(100, Ordering::SeqCst);
    record_turn_start(&st, "lead", &json!({ "node_id": "msg-1" }), None).unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["worker1", "worker2", "worker3", "reviewer", "lead"],
    );
    record_turn_end(&st, "lead", None).unwrap();

    // Shrink 4 -> 3 -> 2 -> 1 (reviewer only -> Reviewing) -> 0.
    record_turn_end(&st, "worker3", None).unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["worker1", "worker2", "reviewer"],
    );
    record_turn_end(&st, "worker1", None).unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Working,
        &["worker2", "reviewer"],
    );
    record_turn_end(&st, "worker2", None).unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-1",
        ActivityPhase::Reviewing,
        &["reviewer"],
    );
    record_turn_end(&st, "reviewer", None).unwrap();
    assert!(collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap().is_empty());
}

#[test]
fn silent_turn_done_clears_consumed_wake_and_preserves_newer_queued_wake() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);

    put_node(&st, &human("alice"), "msg-1", &["message"], json!({ "body": "first @lead" }));
    let s1 = wake_deliver_events(&st).last().unwrap().seq;

    clk.fetch_add(500, Ordering::SeqCst);
    put_node(&st, &human("alice"), "msg-2", &["message"], json!({ "body": "second @lead" }));
    let s2 = wake_deliver_events(&st).last().unwrap().seq;
    assert!(s2 > s1);

    // Lead starts and silently finishes msg-1 (seq=s1) without posting any reply.
    record_turn_start(&st, "lead", &json!({ "node_id": "msg-1", "seq": s1 }), Some(s1)).unwrap();
    record_turn_end(&st, "lead", Some(s1)).unwrap();

    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(!act.contains_key("msg-1"), "consumed msg-1 must clear silently: {act:?}");
    assert_activity(&act, "msg-2", ActivityPhase::Looking, &["lead"]);

    // Now finish msg-2 silently -> completely empty.
    record_turn_start(&st, "lead", &json!({ "node_id": "msg-2", "seq": s2 }), Some(s2)).unwrap();
    record_turn_end(&st, "lead", Some(s2)).unwrap();
    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(act.is_empty(), "all wakes consumed: {act:?}");
}

#[test]
fn worker_error_retire_offline_and_restart_clear_ghosts_but_preserve_fresh_boot_wake() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "worker1", &["worker"], &[]);
    actor_upsert(
        &st,
        &human("admin"),
        ActorUpsertReq {
            id: Some("worker2".into()),
            handles: vec!["agent:worker2".into(), "role:worker".into(), "ephemeral".into()],
            meta: Some(json!({ "ephemeral": true })),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. worker.error clears pending wake for worker1.
    put_node(&st, &human("alice"), "msg-err", &["message"], json!({ "body": "ping @worker1" }));
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-err",
        ActivityPhase::Looking,
        &["worker1"],
    );
    // Match escalation.rs: actor is the failing worker; target is the escalation recipient (lead).
    st.commit(
        &[],
        &[CommitOp::EmitEvent {
            kind: EVENT_WORKER_ERROR.into(),
            actor: "agent:worker1".into(),
            target: "agent:lead".into(),
            payload: json!({ "principal": "worker1", "role": "worker", "status": "error", "error": "boom" }),
        }],
    )
    .unwrap();
    let act = collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(!act.contains_key("msg-err"), "worker.error must clear pending wake: {act:?}");

    // 2. mark_actor_retired_as clears all ACTIVE_TURN_META_KEYS and drops activity (including wake).
    put_node(&st, &agent("lead"), "msg-ret", &["message"], json!({ "body": "work @worker2" }));
    record_turn_start(&st, "worker2", &json!({ "node_id": "msg-ret" }), None).unwrap();
    promote_turn_activity(&st, "worker2").unwrap();
    assert!(mark_actor_retired_as(&st, Some(&human("admin")), "worker2", Some("done")).unwrap());
    let w2 = actor_get(&st, "worker2").unwrap().unwrap();
    for k in ACTIVE_TURN_META_KEYS {
        assert!(w2.meta.get(*k).is_none(), "key {k} left set: {:?}", w2.meta);
    }
    assert!(!collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default())
        .unwrap()
        .contains_key("msg-ret"));

    // 3. Daemon restart after mid-turn crash: register_agent_spec clears active turn & advances consumed_wake_seq.
    put_node(&st, &human("alice"), "msg-crash", &["message"], json!({ "body": "hey @lead" }));
    let crash_seq = wake_deliver_events(&st).last().unwrap().seq;
    record_turn_start(&st, "lead", &json!({ "node_id": "msg-crash", "seq": crash_seq }), Some(crash_seq)).unwrap();
    promote_turn_activity(&st, "lead").unwrap();
    register_agent_spec(&st, "lead", Some("lead"), &StoreAgentSpec::default(), None).unwrap();
    let lead_after = actor_get(&st, "lead").unwrap().unwrap();
    for k in ACTIVE_TURN_META_KEYS {
        assert!(lead_after.meta.get(*k).is_none(), "key {k} left set after restart: {:?}", lead_after.meta);
    }
    assert!(lead_after.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0) >= crash_seq);
    assert!(
        !collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default())
            .unwrap()
            .contains_key("msg-crash"),
        "restart after mid-turn crash must clear ghost activity"
    );

    // 4. Freshly spawned idle worker booting with an unconsumed wake.deliver keeps @worker1 looking…
    put_node(&st, &human("alice"), "msg-boot", &["message"], json!({ "body": "boot @worker1" }));
    register_agent_spec(&st, "worker1", Some("worker"), &StoreAgentSpec::default(), None).unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "msg-boot",
        ActivityPhase::Looking,
        &["worker1"],
    );
}

#[test]
fn stale_ttl_expires_pending_wake_and_dead_heartbeat_and_survives_256_event_tail() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "worker1", &["worker"], &[]);

    put_node(&st, &human("alice"), "msg-wake", &["message"], json!({ "body": "hi @lead" }));
    // Push >256 unrelated events so wake.deliver falls past the 256-event tail scan;
    // the projected swarm_wake node must still surface @lead looking… while fresh.
    for i in 0..270 {
        st.commit(
            &[],
            &[CommitOp::EmitEvent {
                kind: "test.noise".into(),
                actor: "system".into(),
                target: "test:noise".into(),
                payload: json!({ "i": i }),
            }],
        )
        .unwrap();
    }
    let t0 = clk.load(Ordering::SeqCst);
    assert_activity(
        &collect_thread_activity(&st, t0, Default::default()).unwrap(),
        "msg-wake",
        ActivityPhase::Looking,
        &["lead"],
    );

    // Past pending_wake_ttl_ms (30s) -> disappears cleanly.
    let after_wake_ttl = t0 + DEFAULT_PENDING_WAKE_TTL_MS + 2_000;
    let act = collect_thread_activity(&st, after_wake_ttl, Default::default()).unwrap();
    assert!(!act.contains_key("msg-wake"), "expired pending wake must clear: {act:?}");

    // Active turn stays visible within stale_after_secs (120s), then disappears at 121s.
    put_node(&st, &human("alice"), "msg-turn", &["message"], json!({ "body": "long" }));
    record_turn_start(&st, "worker1", &json!({ "node_id": "msg-turn" }), None).unwrap();
    promote_turn_activity(&st, "worker1").unwrap();
    let opts = ThreadActivityOpts { stale_after_secs: 120, pending_wake_ttl_ms: 30_000 };
    assert_activity(
        &collect_thread_activity(&st, t0 + 119_000, opts).unwrap(),
        "msg-turn",
        ActivityPhase::Working,
        &["worker1"],
    );
    let act = collect_thread_activity(&st, t0 + 121_000, opts).unwrap();
    assert!(!act.contains_key("msg-turn"), "stale heartbeat must clear active turn: {act:?}");
}

#[tokio::test]
async fn coalesced_attention_cap_cron_flush_projects_all_items() {
    let (st, clk) = clocked_store(true, 10_000, false);
    register_agent(&st, "worker1", &["worker"], &[]);
    put_node(&st, &agent("lead"), "msg-a", &["message"], json!({ "body": "a" }));
    put_node(&st, &agent("lead"), "msg-b", &["message"], json!({ "body": "b" }));

    let t0 = clk.load(Ordering::SeqCst);
    for (id, seq) in [("msg-a", 10u64), ("msg-b", 11u64)] {
        st.dispatch_store_event(Event::new(
            EVENT_WAKE_DISPATCH,
            json!({
                "target": "agent:worker1",
                "actor": "agent:lead",
                "reason": "mention",
                "node_id": id,
                "source_seq": seq,
                "now_ms": t0,
            }),
        ))
        .await
        .unwrap();
    }
    // Not flushed yet (deliver_leading_edge = false, window_ms = 10_000).
    assert!(collect_thread_activity(&st, t0 + 1_000, Default::default()).unwrap().is_empty());

    // Flush via cron.tick after the coalescing window.
    let flush_ms = t0 + 12_000;
    clk.store(flush_ms, Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": flush_ms })))
        .await
        .unwrap();

    let act = collect_thread_activity(&st, flush_ms, Default::default()).unwrap();
    assert_activity(&act, "msg-a", ActivityPhase::Looking, &["worker1"]);
    assert_activity(&act, "msg-b", ActivityPhase::Looking, &["worker1"]);
}

#[test]
fn paged_out_wakeable_reviewer_shows_looking_clears_on_page_in_failed_and_respawn() {
    use impromptu_swarm::actor_bridge::{is_paged_out_actor, EVENT_AGENT_PAGE_IN_FAILED};
    use impromptu_swarm::{
        reply_in_store, ReplyReq, META_MANUALLY_STOPPED, TAG_OFFLINE, TAG_RETIRED,
    };

    let (st, clk) = clocked_store(true, 0, true);
    let admin = human("admin");
    let t0 = clk.load(Ordering::SeqCst);
    register_agent(&st, "lead", &["lead"], &[]);
    put_node(&st, &agent("lead"), "thread-1", &["message", "channel:main"], json!({ "body": "root" }));

    let valid_spec = |id: &str| {
        json!({
            "role": "reviewer",
            "model": "test-model-high",
            "target": format!("proc://{id}"),
        })
    };
    let make_offline = |id: &str, extra_tags: &[&str], spec: Value, meta: Value| {
        actor_upsert(
            &st,
            &admin,
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![format!("agent:{id}"), "role:reviewer".into()],
                spec: Some(spec),
                meta: Some(meta),
                ..Default::default()
            },
        )
        .unwrap();
        if !extra_tags.is_empty() {
            st.commit_as(
                &agent(id),
                &[],
                &[CommitOp::AddTags {
                    id: format!("agent:{id}"),
                    tags: extra_tags.iter().map(|t| (*t).to_string()).collect(),
                    actor: format!("agent:{id}"),
                }],
            )
            .unwrap();
        }
        mark_actor_offline(&st, id);
    };

    // Valid idle-paged-out reviewer carrying all three paged_out markers (meta, status, tag).
    make_offline(
        "reviewer",
        &["paged_out"],
        valid_spec("reviewer"),
        json!({ "paged_out": true, "status": "paged_out", "paged_out_reason": "idle_page_out" }),
    );
    // Inject stale `active_turn` while still `offline` to verify zero ghost active-turn display.
    let mut rev_node = st.node_get("agent:reviewer").unwrap().unwrap();
    rev_node.body["meta"][META_ACTIVE_TURN] = json!(true);
    rev_node.body["meta"][META_ACTIVE_THREAD] = json!("thread-1");
    rev_node.body["meta"][META_ACTIVE_PHASE] = json!("reviewing");
    st.commit_as(
        &agent("reviewer"),
        &[],
        &[CommitOp::PutNode {
            id: Some(rev_node.id.clone()),
            tags: rev_node.tags.clone(),
            owner: rev_node.owner.clone(),
            body: rev_node.body,
        }],
    )
    .unwrap();
    assert!(st.node_get("agent:reviewer").unwrap().unwrap().has_tag(TAG_OFFLINE));

    // Unrespawnable offline reviewers must never render `looking…` even on a raw `wake.deliver`.
    make_offline("rev-crashed", &[], valid_spec("rev-crashed"), json!({}));
    make_offline("rev-retired", &[TAG_RETIRED], valid_spec("rev-retired"), json!({ "paged_out": true }));
    make_offline("rev-no-spec", &[], json!({}), json!({ "paged_out": true }));
    make_offline(
        "rev-stopped",
        &[],
        valid_spec("rev-stopped"),
        json!({ "paged_out": true, META_MANUALLY_STOPPED: true }),
    );

    // 1. Before any wake: zero ghost activity (even with stale heartbeat & stale active_turn).
    let t1 = t0 + 3_600_000;
    clk.store(t1, Ordering::SeqCst);
    assert!(
        collect_thread_activity(&st, t1, Default::default()).unwrap().is_empty(),
        "paged-out reviewer without a fresh wake must not render ghost active turn"
    );

    // 2. `store_reply(to=["role:reviewer"])` wakes only `reviewer` -> renders `looking…`.
    reply_in_store(
        &st,
        &agent("lead"),
        ReplyReq {
            body: "please review".into(),
            thread_id: Some("thread-1".into()),
            to: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    for bad in ["rev-crashed", "rev-retired", "rev-no-spec", "rev-stopped"] {
        st.emit_event(
            &agent("lead"),
            EVENT_WAKE_DELIVER,
            &format!("agent:{bad}"),
            Some(json!({ "target": format!("agent:{bad}"), "node_id": "thread-1" })),
        )
        .unwrap();
    }
    let act = collect_thread_activity(&st, t1 + 100, Default::default()).unwrap();
    assert_activity(&act, "thread-1", ActivityPhase::Looking, &["reviewer"]);

    // 3. `agent.page_in_failed` clears the pending `looking…` status for `reviewer`.
    let t2 = t1 + 1_000;
    clk.store(t2, Ordering::SeqCst);
    st.emit_event(
        &agent("lead"),
        EVENT_AGENT_PAGE_IN_FAILED,
        "role:lead",
        Some(json!({
            "actor_id": "agent:reviewer",
            "principal": "reviewer",
            "node_id": "thread-1",
            "urgent": true,
            "text": "[escalation] failed to page in @reviewer",
        })),
    )
    .unwrap();
    let act_after_fail = collect_thread_activity(&st, t2 + 100, Default::default()).unwrap();
    assert!(
        !act_after_fail
            .get("thread-1")
            .is_some_and(|a| a.agents.iter().any(|h| h == "reviewer")),
        "agent.page_in_failed must clear reviewer looking status: {act_after_fail:?}"
    );

    // 4. A fresh wake after failure shows `looking…` again, and `register_agent_spec` on respawn
    //    clears `offline` + all `paged_out` markers while preserving `looking…` until turn end.
    let t3 = t2 + 2_000;
    clk.store(t3, Ordering::SeqCst);
    let before_wake = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &agent("lead"),
        ReplyReq {
            body: "retry review".into(),
            thread_id: Some("thread-1".into()),
            to: vec!["agent:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let wake_ev = st
        .events_since(before_wake, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:reviewer")
        .expect("fresh wake.deliver");
    let source_seq = wake_ev.payload["source_seq"].as_u64().unwrap_or(wake_ev.seq);
    impromptu_swarm::edges::watcher_cursor_set(&st, "reviewer", source_seq.saturating_sub(1))
        .unwrap();
    register_agent_spec(
        &st,
        "reviewer",
        Some("reviewer"),
        &StoreAgentSpec { command: Some("imp".into()), args: vec![], cwd: None, model: None },
        Some("test-model-high"),
    )
    .unwrap();
    let rev_after = actor_get(&st, "reviewer").unwrap().unwrap();
    assert!(!rev_after.offline, "respawn must clear offline tag");
    assert!(!is_paged_out_actor(&rev_after), "respawn must clear all paged_out markers: {rev_after:?}");
    assert!(rev_after.meta.get("paged_out").is_none());
    assert!(rev_after.meta.get("status").is_none());
    assert!(!rev_after.tags.iter().any(|t| t == "paged_out"));
    let act_respawned = collect_thread_activity(&st, t3 + 100, Default::default()).unwrap();
    assert_activity(&act_respawned, "thread-1", ActivityPhase::Looking, &["reviewer"]);

    record_turn_start(&st, "reviewer", &json!({ "node_id": "thread-1", "seq": wake_ev.seq }), None)
        .unwrap();
    promote_turn_activity(&st, "reviewer").unwrap();
    let act_rev = collect_thread_activity(&st, t3 + 200, Default::default()).unwrap();
    assert_activity(&act_rev, "thread-1", ActivityPhase::Reviewing, &["reviewer"]);
    record_turn_end(&st, "reviewer", Some(wake_ev.seq)).unwrap();
    let act_done = collect_thread_activity(&st, t3 + 300, Default::default()).unwrap();
    assert!(!act_done.contains_key("thread-1"), "turn end must clear activity: {act_done:?}");
}

#[test]
fn per_message_snapshot_tracks_root_reply_followup_and_sticky_first_in_slot() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "worker1", &["worker"], &[]);

    // 1. Root-post wake projects to both by_thread[root] and by_message[root].
    put_node(&st, &human("alice"), "root-1", &["message"], json!({ "body": "start @lead" }));
    let root_seq = wake_deliver_events(&st).last().unwrap().seq;
    let snap = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&snap.by_thread, "root-1", ActivityPhase::Looking, &["lead"]);
    assert_activity(&snap.by_message, "root-1", ActivityPhase::Looking, &["lead"]);

    record_turn_start(&st, "lead", &json!({ "node_id": "root-1", "seq": root_seq }), Some(root_seq)).unwrap();
    promote_turn_activity(&st, "lead").unwrap();
    let snap = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&snap.by_thread, "root-1", ActivityPhase::Working, &["lead"]);
    assert_activity(&snap.by_message, "root-1", ActivityPhase::Working, &["lead"]);

    record_turn_end(&st, "lead", Some(root_seq)).unwrap();
    let snap = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(snap.by_thread.is_empty() && snap.by_message.is_empty());

    // Older unrelated reply with no wake.
    clk.fetch_add(500, Ordering::SeqCst);
    put_node(
        &st,
        &agent("lead"),
        "reply-0",
        &["message"],
        json!({ "body": "ack", "thread_id": "root-1", "reply_to": "root-1" }),
    );

    // 2. Reply A wakes lead at t1 -> only reply-a in by_message, root-1 in by_thread.
    clk.fetch_add(500, Ordering::SeqCst);
    let t_wake_a = clk.load(Ordering::SeqCst);
    put_node(
        &st,
        &human("alice"),
        "reply-a",
        &["message"],
        json!({ "body": "check A @lead", "thread_id": "root-1", "reply_to": "root-1" }),
    );
    let seq_a = wake_deliver_events(&st).last().unwrap().seq;
    let snap = collect_activity_snapshot(&st, t_wake_a, Default::default()).unwrap();
    assert_activity(&snap.by_thread, "root-1", ActivityPhase::Looking, &["lead"]);
    assert_activity(&snap.by_message, "reply-a", ActivityPhase::Looking, &["lead"]);
    assert!(!snap.by_message.contains_key("root-1"));
    assert!(!snap.by_message.contains_key("reply-0"));

    // 3. worker1 starts and promotes to Working on reply-c at t2 > t1 BEFORE lead's turn.start!
    //    lead stays pinned in the primary channel slot (with its own Looking phase).
    clk.fetch_add(400, Ordering::SeqCst);
    put_node(
        &st,
        &human("alice"),
        "reply-c",
        &["message"],
        json!({ "body": "check C @worker1", "thread_id": "root-1", "reply_to": "root-1" }),
    );
    let seq_c = wake_deliver_events(&st)
        .into_iter()
        .rfind(|e| e.target == "agent:worker1")
        .expect("worker1 wake.deliver")
        .seq;
    record_turn_start(
        &st,
        "worker1",
        &json!({ "thread_id": "root-1", "node_id": "reply-c", "seq": seq_c }),
        Some(seq_c),
    )
    .unwrap();
    promote_turn_activity(&st, "worker1").unwrap();
    let snap = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&snap.by_thread, "root-1", ActivityPhase::Looking, &["lead", "worker1"]);
    assert_activity(&snap.by_message, "reply-a", ActivityPhase::Looking, &["lead"]);
    assert_activity(&snap.by_message, "reply-c", ActivityPhase::Working, &["worker1"]);

    // 4. lead's turn.start arrives at t3 > t2 with BOTH thread_id and node_id in `[store ...]` JSON:
    //    active_node must stay `reply-a` (not collapsed to `root-1`), and active_since_ms preserves t1.
    clk.fetch_add(400, Ordering::SeqCst);
    let ui = format!(
        "[store:default seq={seq_a} kind=wake.deliver] {}",
        json!({ "thread_id": "root-1", "node_id": "reply-a", "source_seq": seq_a })
    );
    let lead_started = record_turn_start(&st, "lead", &json!({ "user_input": ui }), Some(seq_a))
        .unwrap()
        .expect("lead started");
    assert_eq!(lead_started.meta[META_ACTIVE_NODE], json!("reply-a"));
    assert_eq!(lead_started.meta[META_ACTIVE_THREAD], json!("root-1"));
    assert_eq!(lead_started.meta[META_ACTIVE_SINCE_MS], json!(t_wake_a));
    promote_turn_activity(&st, "lead").unwrap();

    // 5. Follow-up reply B arrives while lead is mid-turn on reply A:
    //    reply-a = working, reply-b = looking, channel root stays lead Working (no regression/dup).
    clk.fetch_add(300, Ordering::SeqCst);
    put_node(
        &st,
        &human("alice"),
        "reply-b",
        &["message"],
        json!({ "body": "follow-up B @lead", "thread_id": "root-1", "reply_to": "root-1" }),
    );
    let seq_b = wake_deliver_events(&st)
        .into_iter()
        .rfind(|e| e.target == "agent:lead")
        .expect("lead follow-up wake.deliver")
        .seq;
    let snap = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&snap.by_message, "reply-a", ActivityPhase::Working, &["lead"]);
    assert_activity(&snap.by_message, "reply-b", ActivityPhase::Looking, &["lead"]);
    assert_activity(&snap.by_message, "reply-c", ActivityPhase::Working, &["worker1"]);
    assert!(!snap.by_message.contains_key("root-1"));
    assert!(!snap.by_message.contains_key("reply-0"));
    assert_activity(&snap.by_thread, "root-1", ActivityPhase::Working, &["lead", "worker1"]);

    // 6. Even after pending-wake TTL (30s) passes mid-turn, active_since_ms keeps lead pinned ahead
    //    of worker1, while the unconsumed reply-b wake expires cleanly.
    let past_wake_ttl = clk.load(Ordering::SeqCst) + DEFAULT_PENDING_WAKE_TTL_MS + 1_000;
    let snap_late = collect_activity_snapshot(&st, past_wake_ttl, Default::default()).unwrap();
    assert_activity(&snap_late.by_thread, "root-1", ActivityPhase::Working, &["lead", "worker1"]);
    assert_activity(&snap_late.by_message, "reply-a", ActivityPhase::Working, &["lead"]);
    assert!(!snap_late.by_message.contains_key("reply-b"), "expired wake must clear: {snap_late:?}");

    // 7. lead finishes reply A and reply B -> worker1 immediately takes over the primary slot.
    record_turn_end(&st, "lead", Some(seq_a)).unwrap();
    let snap_after_a = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(!snap_after_a.by_message.contains_key("reply-a"));
    assert_activity(&snap_after_a.by_message, "reply-b", ActivityPhase::Looking, &["lead"]);
    record_turn_end(&st, "lead", Some(seq_b)).unwrap();
    let snap_handoff = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&snap_handoff.by_thread, "root-1", ActivityPhase::Working, &["worker1"]);
    assert_activity(&snap_handoff.by_message, "reply-c", ActivityPhase::Working, &["worker1"]);
    assert!(!snap_handoff.by_message.contains_key("reply-b"));

    // 8. worker1 finishes -> completely cleared.
    record_turn_end(&st, "worker1", Some(seq_c)).unwrap();
    let snap_done = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(snap_done.by_thread.is_empty() && snap_done.by_message.is_empty());
}

#[tokio::test]
async fn coalesced_reply_wakes_attribute_to_each_reply_and_clear_on_turn_end_or_ttl() {
    let (st, clk) = clocked_store(true, 10_000, false);
    register_agent(&st, "lead", &["lead"], &[]);
    put_node(&st, &agent("worker1"), "root-c", &["message"], json!({ "body": "root" }));
    put_node(&st, &agent("worker1"), "r-old", &["message"], json!({ "body": "old", "thread_id": "root-c" }));
    put_node(&st, &agent("worker1"), "r-1", &["message"], json!({ "body": "one", "thread_id": "root-c" }));
    put_node(&st, &agent("worker1"), "r-2", &["message"], json!({ "body": "two", "thread_id": "root-c" }));

    let t0 = clk.load(Ordering::SeqCst);
    for (id, seq) in [("r-1", 20u64), ("r-2", 21u64)] {
        st.dispatch_store_event(Event::new(
            EVENT_WAKE_DISPATCH,
            json!({
                "target": "agent:lead",
                "actor": "agent:worker1",
                "reason": "mention",
                "node_id": id,
                "source_seq": seq,
                "now_ms": t0,
            }),
        ))
        .await
        .unwrap();
    }
    let flush_ms = t0 + 12_000;
    clk.store(flush_ms, Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": flush_ms })))
        .await
        .unwrap();

    let snap = collect_activity_snapshot(&st, flush_ms, Default::default()).unwrap();
    assert_activity(&snap.by_thread, "root-c", ActivityPhase::Looking, &["lead"]);
    assert_activity(&snap.by_message, "r-1", ActivityPhase::Looking, &["lead"]);
    assert_activity(&snap.by_message, "r-2", ActivityPhase::Looking, &["lead"]);
    assert!(!snap.by_message.contains_key("root-c"));
    assert!(!snap.by_message.contains_key("r-old"));

    // TTL expiry clears both coalesced reply wakes.
    let expired = collect_activity_snapshot(
        &st,
        flush_ms + DEFAULT_PENDING_WAKE_TTL_MS + 1_000,
        Default::default(),
    )
    .unwrap();
    assert!(expired.by_thread.is_empty() && expired.by_message.is_empty());

    // Starting a turn from the coalesced wake.deliver tracks both r-1 and r-2 and clears both on end.
    let wake_ev = wake_deliver_events(&st).last().unwrap().clone();
    let ui = format!("[store seq={} kind=wake.deliver] {}", wake_ev.seq, wake_ev.payload);
    let started = record_turn_start(&st, "lead", &json!({ "user_input": ui }), None)
        .unwrap()
        .expect("lead started");
    assert_eq!(started.meta[META_ACTIVE_NODES], json!(["r-1", "r-2"]));
    promote_turn_activity(&st, "lead").unwrap();
    let active = collect_activity_snapshot(&st, flush_ms + 100, Default::default()).unwrap();
    assert_activity(&active.by_message, "r-1", ActivityPhase::Working, &["lead"]);
    assert_activity(&active.by_message, "r-2", ActivityPhase::Working, &["lead"]);
    assert_activity(&active.by_thread, "root-c", ActivityPhase::Working, &["lead"]);

    record_turn_end(&st, "lead", None).unwrap();
    let lead_after = actor_get(&st, "lead").unwrap().unwrap();
    assert!(lead_after.meta.get(META_ACTIVE_NODES).is_none());
    let done = collect_activity_snapshot(&st, flush_ms + 200, Default::default()).unwrap();
    assert!(done.by_thread.is_empty() && done.by_message.is_empty(), "coalesced batch must clear: {done:?}");
}

#[test]
fn thread_reply_wake_carries_root_thread_id_and_prefix_fork_lifecycle_clears_cleanly() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    bind_channel_lead(&st, "agent:lead", "main");

    // Trunk is busy on root-other while a human posts a nested reply inside root-1.
    put_node(&st, &human("alice"), "root-other", &["message"], json!({ "body": "other @lead" }));
    let other_wake = wake_deliver_events(&st).last().unwrap().clone();
    record_turn_start(&st, "lead", &json!({ "node_id": "root-other" }), Some(other_wake.seq)).unwrap();
    promote_turn_thinking(&st, "lead").unwrap();
    assert_activity(
        &collect_thread_activity(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap(),
        "root-other",
        ActivityPhase::Thinking,
        &["lead"],
    );
    record_turn_tool_call(&st, "lead", Some("read_file")).unwrap();
    assert_eq!(actor_get(&st, "lead").unwrap().unwrap().meta[META_ACTIVE_TOOL], json!("read_file"));
    // `promote_turn_thinking` must never regress `working` back to `thinking`.
    promote_turn_thinking(&st, "lead").unwrap();
    assert_eq!(actor_get(&st, "lead").unwrap().unwrap().meta[META_ACTIVE_PHASE], json!("working"));

    // Create root-1 -> reply-1 -> reply-2 (thread-initiated follow-up).
    clk.fetch_add(1_000, Ordering::SeqCst);
    put_node(&st, &human("alice"), "root-1", &["message"], json!({ "body": "start thread" }));
    put_node(
        &st,
        &agent("lead"),
        "reply-1",
        &["message"],
        json!({ "body": "initial answer", "reply_to": "root-1", "thread_id": "root-1" }),
    );
    clk.fetch_add(500, Ordering::SeqCst);
    let t_reply = clk.load(Ordering::SeqCst);
    put_node(
        &st,
        &human("alice"),
        "reply-2",
        &["message"],
        json!({ "body": "follow-up @lead", "reply_to": "reply-1" }),
    );

    // Both `wake.deliver` and projected `swarm_wake` must include `thread_id = "root-1"`.
    let reply_wake = wake_deliver_events(&st)
        .into_iter()
        .rfind(|e| e.target == "agent:lead" && e.payload["node_id"] == "reply-2")
        .expect("reply-2 wake.deliver");
    assert_eq!(reply_wake.payload["thread_id"], json!("root-1"));
    let wake_node = st.node_get(&delivered_wake_node_id("agent:lead")).unwrap().expect("swarm_wake node");
    let wakes = wake_node.body["wakes"].as_array().expect("wakes array");
    let proj_reply = wakes.iter().find(|w| w["node_id"] == "reply-2").expect("projected reply-2 wake");
    assert_eq!(proj_reply["thread_id"], json!("root-1"));

    // Clear the earlier root-1 wake by simulating it being consumed, leaving only reply-2 pending.
    let root1_wake = wake_deliver_events(&st)
        .into_iter()
        .find(|e| e.target == "agent:lead" && e.payload["node_id"] == "root-1");
    if let Some(rw) = root1_wake {
        record_fork_consumed_wake(&st, "lead", rw.seq, &rw.payload).unwrap();
    }

    // Spawn a prefix fork `lead-f-a1b2c3` with a `[fork_wake]` turn.start prompt.
    register_agent(&st, "lead-f-a1b2c3", &["lead"], &["ephemeral", "fork_of:lead"]);
    actor_patch_meta(
        &st,
        &agent("lead-f-a1b2c3"),
        "lead-f-a1b2c3",
        [
            (META_FORK_OF.into(), Some(json!("lead"))),
            (META_FORK_ORIGIN_THREAD.into(), Some(json!("root-1"))),
            (META_FORK_ORIGIN_NODE.into(), Some(json!("reply-2"))),
        ],
        None,
    )
    .unwrap();
    let fork_prompt = format_fork_wake_prompt(
        &reply_wake,
        "root-1",
        Some("reply-2"),
        "lead",
        "lead-f-a1b2c3",
        "turn-1",
    );
    clk.fetch_add(100, Ordering::SeqCst);
    let fork_started = record_turn_start(
        &st,
        "lead-f-a1b2c3",
        &json!({ "user_input": fork_prompt }),
        None,
    )
    .unwrap()
    .expect("fork started");
    assert_eq!(fork_started.meta[META_ACTIVE_THREAD], json!("root-1"));
    assert_eq!(fork_started.meta[META_ACTIVE_NODE], json!("reply-2"));

    // Fork transitions looking -> thinking -> working and folds into a single `@lead` badge on root-1.
    promote_turn_thinking(&st, "lead-f-a1b2c3").unwrap();
    let snap_think = collect_activity_snapshot(&st, t_reply + 150, Default::default()).unwrap();
    assert_activity(&snap_think.by_thread, "root-1", ActivityPhase::Thinking, &["lead"]);
    assert_activity(&snap_think.by_message, "reply-2", ActivityPhase::Thinking, &["lead"]);
    assert!(!snap_think.by_message.contains_key("root-1"));

    record_turn_tool_call(&st, "lead-f-a1b2c3", Some("grep")).unwrap();
    let snap_work = collect_activity_snapshot(&st, t_reply + 200, Default::default()).unwrap();
    assert_activity(&snap_work.by_thread, "root-1", ActivityPhase::Working, &["lead"]);
    assert_activity(&snap_work.by_thread, "root-other", ActivityPhase::Working, &["lead"]);

    // Fork finishes cleanly: root-1 clears immediately while trunk stays active on root-other,
    // and `active_tool` is cleared from the fork's meta.
    clk.fetch_add(200, Ordering::SeqCst);
    record_turn_end(&st, "lead-f-a1b2c3", None).unwrap();
    let fork_after = actor_get(&st, "lead-f-a1b2c3").unwrap().unwrap();
    assert!(fork_after.meta.get(META_ACTIVE_TOOL).is_none());
    let snap_after_fork = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert!(!snap_after_fork.by_thread.contains_key("root-1"), "completed fork must clear root-1: {snap_after_fork:?}");
    assert!(!snap_after_fork.by_message.contains_key("reply-2"));
    assert_activity(&snap_after_fork.by_thread, "root-other", ActivityPhase::Working, &["lead"]);

    // Persisting `record_fork_consumed_wake` also clears the wake on the trunk even if the fork node is retired/gone.
    record_fork_consumed_wake(&st, "lead", reply_wake.seq, &reply_wake.payload).unwrap();
    let trunk_after = actor_get(&st, "lead").unwrap().unwrap();
    assert!(trunk_after.meta[META_FORK_CONSUMED_SEQS].as_array().unwrap().contains(&json!(reply_wake.seq)));
    // Trunk's `consumed_wake_seq` must NOT have been bumped past unrelated wakes.
    assert_eq!(trunk_after.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0), 0);

    // Trunk ends -> everything clears, including `active_tool`.
    record_turn_end(&st, "lead", None).unwrap();
    assert!(actor_get(&st, "lead").unwrap().unwrap().meta.get(META_ACTIVE_TOOL).is_none());
    let snap_done = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst) + 10, Default::default()).unwrap();
    assert!(snap_done.by_thread.is_empty(), "all activity must clear: {snap_done:?}");
}

#[test]
fn fork_consumed_seqs_prunes_below_floor_before_evicting_out_of_order() {
    let (st, _clk) = clocked_store(false, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);

    // Seed 512 entries (`1..=512`) with contiguous `consumed_wake_seq = 100`.
    let initial: Vec<u64> = (1..=512).collect();
    actor_patch_meta(
        &st,
        &agent("lead"),
        "lead",
        [
            (META_CONSUMED_WAKE_SEQ.into(), Some(json!(100))),
            (META_FORK_CONSUMED_SEQS.into(), Some(json!(initial))),
        ],
        None,
    )
    .unwrap();

    // Adding `513` crosses the 512 cap: entries `<= 100` are pruned first, preserving `101..=513`.
    record_fork_consumed_wake(&st, "lead", 513, &json!({})).unwrap();
    let read_seqs = || -> Vec<u64> {
        actor_get(&st, "lead")
            .unwrap()
            .unwrap()
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(Value::as_u64)
            .collect()
    };
    let expected_after_prune: Vec<u64> = (101..=513).collect();
    assert_eq!(read_seqs(), expected_after_prune);

    // Fill to 512 out-of-order entries (`101..=612`); a stale `source_seq = 50` (<= 100) must be
    // pruned without evicting `101`, while `613` FIFO-evicts `101`.
    let full_ooo: Vec<u64> = (101..=612).collect();
    actor_patch_meta(
        &st,
        &agent("lead"),
        "lead",
        [(META_FORK_CONSUMED_SEQS.into(), Some(json!(full_ooo)))],
        None,
    )
    .unwrap();
    record_fork_consumed_wake(&st, "lead", 50, &json!({"source_seq": 42})).unwrap();
    assert_eq!(read_seqs(), full_ooo);

    record_fork_consumed_wake(&st, "lead", 613, &json!({})).unwrap();
    let expected_evicted: Vec<u64> = (102..=613).collect();
    assert_eq!(read_seqs(), expected_evicted);
}

#[test]
fn steered_active_nodes_uncapped_reply_clear_and_interrupt_recovery() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    bind_channel_lead(&st, "agent:lead", "main");

    // Primary thread turn starts and promotes to Working.
    put_node(&st, &human("alice"), "root-primary", &["message", "channel:main"], json!({ "body": "primary" }));
    let primary_wake = wake_deliver_events(&st).last().unwrap().clone();
    record_turn_start(
        &st,
        "lead",
        &json!({ "node_id": "root-primary", "seq": primary_wake.seq }),
        Some(primary_wake.seq),
    )
    .unwrap();
    promote_turn_activity(&st, "lead").unwrap();

    // Post 36 distinct steered human threads (> 32) while trunk is busy: all sit in waiting_by_*.
    let mut steered_ids = Vec::new();
    for i in 0..36usize {
        clk.fetch_add(10, Ordering::SeqCst);
        let id = format!("steer-{i:02}");
        put_node(&st, &human("alice"), &id, &["message", "channel:main"], json!({ "body": format!("steer #{i}") }));
        steered_ids.push(id);
    }
    let pre_snap = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&pre_snap.by_thread, "root-primary", ActivityPhase::Working, &["lead"]);
    for (idx, id) in steered_ids.iter().enumerate() {
        assert!(!pre_snap.by_thread.contains_key(id), "mid-step steer {id} must not be working yet");
        let w = pre_snap.waiting_by_thread.get(id).unwrap_or_else(|| panic!("missing waiting for {id}"));
        assert_eq!(w.agent, "lead");
        assert_eq!(w.ahead, idx);
        assert!(!w.offline);
    }

    // Flush all 36 steered nodes (with duplicates) into meta.active_nodes -> all 37 preserved (no cap).
    let mut with_dups = steered_ids.clone();
    with_dups.push("steer-00".into());
    record_turn_steered_nodes(&st, "lead", &with_dups).unwrap();
    let actor = actor_get(&st, "lead").unwrap().unwrap();
    assert_eq!(actor.meta[META_ACTIVE_NODE], json!("root-primary"));
    assert_eq!(actor.meta[META_ACTIVE_THREAD], json!("root-primary"));
    let active_arr = actor.meta[META_ACTIVE_NODES].as_array().unwrap();
    assert_eq!(active_arr.len(), 37, "primary + all 36 steered nodes must be preserved without cap");

    let active_snap = collect_activity_snapshot(&st, clk.load(Ordering::SeqCst), Default::default()).unwrap();
    assert_activity(&active_snap.by_thread, "root-primary", ActivityPhase::Working, &["lead"]);
    for id in &steered_ids {
        assert_activity(&active_snap.by_thread, id, ActivityPhase::Working, &["lead"]);
        assert!(!active_snap.waiting_by_thread.contains_key(id));
    }

    // Replying to primary thread must NOT clear primary active_node/active_nodes.
    clear_steered_active_thread(&st, "lead", "root-primary", Some(st.head_seq().unwrap() + 100), &[])
        .unwrap();
    assert_eq!(
        actor_get(&st, "lead").unwrap().unwrap().meta[META_ACTIVE_NODES].as_array().unwrap().len(),
        37
    );

    // Replying to steer-05 clears steer-05 from active_nodes, records source_seq in fork_consumed_seqs,
    // and prunes steer-05 from swarm_wake locally while leaving primary and other steers intact.
    let reply_seq_05 = st.head_seq().unwrap();
    clear_steered_active_thread(&st, "lead", "steer-05", Some(reply_seq_05), &[]).unwrap();
    let after_05 = actor_get(&st, "lead").unwrap().unwrap();
    let arr_05 = after_05.meta[META_ACTIVE_NODES].as_array().unwrap();
    assert_eq!(arr_05.len(), 36);
    assert!(!arr_05.contains(&json!("steer-05")));
    let wake_node_05 = st.node_get(&delivered_wake_node_id("agent:lead")).unwrap().unwrap();
    let wake_st_05: DeliveredWakeState = serde_json::from_value(wake_node_05.body).unwrap();
    assert!(!wake_st_05.wakes.iter().any(|w| w.node_id == "steer-05"));

    // Newer wake on steer-06 arriving AFTER reply_seq must be preserved, not cleared.
    let old_reply_seq = st.head_seq().unwrap();
    clk.fetch_add(10, Ordering::SeqCst);
    put_node(
        &st,
        &human("alice"),
        "steer-06-followup",
        &["message", "channel:main"],
        json!({ "body": "newer on 06", "thread_id": "steer-06", "reply_to": "steer-06" }),
    );
    record_turn_steered_nodes(&st, "lead", &["steer-06-followup".into()]).unwrap();
    clear_steered_active_thread(&st, "lead", "steer-06", Some(old_reply_seq), &[]).unwrap();
    let after_06 = actor_get(&st, "lead").unwrap().unwrap();
    let arr_06 = after_06.meta[META_ACTIVE_NODES].as_array().unwrap();
    assert!(!arr_06.contains(&json!("steer-06")), "older wake <= reply_seq clears");
    assert!(arr_06.contains(&json!("steer-06-followup")), "newer wake > reply_seq must stay");

    // clear_interrupted_turn clears meta.active_nodes WITHOUT consuming unanswered wakes.
    clear_interrupted_turn(&st, "lead").unwrap();
    let interrupted = actor_get(&st, "lead").unwrap().unwrap();
    assert!(interrupted.meta.get(META_ACTIVE_NODES).is_none());
    let past_ttl = clk.load(Ordering::SeqCst) + DEFAULT_PENDING_WAKE_TTL_MS + 5_000;
    let recovered = collect_activity_snapshot(&st, past_ttl, Default::default()).unwrap();
    assert!(recovered.by_thread.is_empty());
    assert!(recovered.waiting_by_thread.contains_key("root-primary"));
    assert!(recovered.waiting_by_thread.contains_key("steer-00"));
    assert!(!recovered.waiting_by_thread.contains_key("steer-05"), "already replied steer stays cleared");
}

#[test]
fn human_wakes_no_ttl_no_cap_internal_isolation_and_strict_classification() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    bind_channel_lead(&st, "agent:lead", "main");

    // Strict human-message classification audit.
    assert!(is_human_message_wake_payload(
        &json!({"reason": "human_post", "actor": "human:alice", "node_id": "m1"}),
        None
    ));
    assert!(is_human_message_wake_payload(
        &json!({"reason": "mention", "actor": "human:alice", "node_id": "m2"}),
        None
    ));
    assert!(!is_human_message_wake_payload(
        &json!({"reason": "task_approved", "actor": "human:alice", "node_id": "t1"}),
        None
    ));
    assert!(!is_human_message_wake_payload(
        &json!({"reason": "role:lead", "actor": "human:alice", "node_id": "t2"}),
        None
    ));
    assert!(!is_human_message_wake_payload(
        &json!({"reason": "event:task.promoted", "actor": "human:alice", "node_id": "t3"}),
        None
    ));
    assert!(!is_human_message_wake_payload(
        &json!({"reason": "mention", "actor": "agent:worker", "node_id": "m3"}),
        None
    ));

    // Legacy DeliveredWakeState JSON without human/urgent/queued_at_ms deserializes cleanly.
    let legacy: DeliveredWakeState = serde_json::from_value(json!({
        "target": "agent:lead",
        "wakes": [
            { "node_id": "leg-h", "source_seq": 10, "at_ms": 1000, "reason": "human_post" },
            { "node_id": "leg-i", "source_seq": 11, "at_ms": 1000, "reason": "mention" }
        ]
    }))
    .unwrap();
    assert!(legacy.wakes[0].is_human());
    assert!(!legacy.wakes[1].is_human());
    assert_eq!(legacy.wakes[0].effective_queued_at_ms(9999), 1000);

    // 105 unconsumed human wakes aged 7 days + 30 interleaved internal wakes.
    let t0 = clk.load(Ordering::SeqCst);
    for i in 0..105usize {
        clk.fetch_add(100, Ordering::SeqCst);
        let id = format!("hq-{i:03}");
        put_node(&st, &human("alice"), &id, &["message", "channel:main"], json!({ "body": format!("msg {i}") }));
        if i < 30 {
            let tid = format!("task-int-{i:02}");
            put_node(&st, &human("alice"), &tid, &["task", "status:approved"], json!({ "title": "t" }));
            let wake_pl = json!({
                "target": "agent:lead",
                "actor": "human:alice",
                "reason": if i % 3 == 0 { "task_approved" } else if i % 3 == 1 { "role:lead" } else { "event:task.promoted" },
                "node_id": tid,
                "source_seq": st.head_seq().unwrap(),
                "now_ms": clk.load(Ordering::SeqCst),
            });
            futures_lite_block_on(st.dispatch_store_event(Event::new(EVENT_WAKE_DISPATCH, wake_pl)))
                .unwrap();
        }
    }

    // Check internal wake cap (<= 16) while all 105 human wakes remain retained immediately.
    let wake_node_now = st.node_get(&delivered_wake_node_id("agent:lead")).unwrap().unwrap();
    let st_now: DeliveredWakeState = serde_json::from_value(wake_node_now.body).unwrap();
    assert_eq!(st_now.wakes.iter().filter(|w| w.is_human()).count(), 105);
    assert!(
        st_now.wakes.iter().filter(|w| !w.is_human()).count() <= MAX_DELIVERED_WAKES_PER_ACTOR,
        "internal wakes must stay capped at {MAX_DELIVERED_WAKES_PER_ACTOR}"
    );

    // Advance 7 days: keep lead online via heartbeat so we verify Looking expires at 30s while
    // all 105 human wakes stay in waiting_by_* with exact ahead 0..=104 (and internal wakes expire).
    let seven_days_later = t0 + 7 * 86_400_000;
    clk.store(seven_days_later, Ordering::SeqCst);
    actor_patch_meta(&st, &agent("lead"), "lead", [("heartbeat_ms".into(), Some(json!(seven_days_later)))], None)
        .unwrap();
    let snap = collect_activity_snapshot(&st, seven_days_later, Default::default()).unwrap();
    assert!(snap.by_thread.is_empty(), "collect_thread_activity must NOT emit Looking past 30s TTL");
    assert_eq!(snap.waiting_by_thread.len(), 105);
    for i in 0..105usize {
        let id = format!("hq-{i:03}");
        let w = snap.waiting_by_thread.get(&id).unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(w.ahead, i);
        assert!(!w.offline);
    }

    // Delivering one more internal wake prunes all 7-day-old internal wakes without dropping any human wake.
    let one_more = json!({
        "target": "agent:lead",
        "actor": "agent:worker",
        "reason": "mention",
        "node_id": "hq-000",
        "source_seq": st.head_seq().unwrap() + 1,
        "now_ms": seven_days_later,
    });
    futures_lite_block_on(st.dispatch_store_event(Event::new(EVENT_WAKE_DISPATCH, one_more)))
        .unwrap();
    let wake_node_after = st.node_get(&delivered_wake_node_id("agent:lead")).unwrap().unwrap();
    let st_after: DeliveredWakeState = serde_json::from_value(wake_node_after.body).unwrap();
    assert_eq!(st_after.wakes.iter().filter(|w| w.is_human()).count(), 105);
    assert_eq!(st_after.wakes.iter().filter(|w| !w.is_human()).count(), 0);
}

fn futures_lite_block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

#[test]
fn offline_retired_scoped_ahead_transient_errors_and_fork_consumed_pinning() {
    let (st, clk) = clocked_store(true, 0, true);
    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "retired-bot", &["worker"], &["ephemeral"]);
    bind_channel_lead(&st, "agent:lead", "main");

    // 1. Urgent ranks ahead of older non-urgent; thread-scoped snapshot computes global ahead first.
    put_node(&st, &human("alice"), "m-normal-1", &["message", "channel:main"], json!({ "body": "first" }));
    clk.fetch_add(100, Ordering::SeqCst);
    put_node(&st, &human("alice"), "m-normal-2", &["message", "channel:main"], json!({ "body": "second" }));
    clk.fetch_add(100, Ordering::SeqCst);
    put_node(
        &st,
        &human("alice"),
        "m-urgent",
        &["message", "channel:main", "priority:0"],
        json!({ "body": "urgent [blocker]", "urgent": true }),
    );
    // Deleted message + non-message task + retired agent wake must all be omitted.
    put_node(&st, &human("alice"), "m-deleted", &["message", "channel:main"], json!({ "body": "bye" }));
    st.node_delete(&human("alice"), "m-deleted", None).unwrap();
    put_node(&st, &human("alice"), "m-ret", &["message"], json!({ "body": "hi @retired-bot" }));
    assert!(mark_actor_retired_as(&st, Some(&human("admin")), "retired-bot", Some("done")).unwrap());

    // Transient worker.error & agent.page_in_failed clear Looking ONLY, NOT waiting_by_*!
    st.commit_as(
        &agent("lead"),
        &[],
        &[CommitOp::EmitEvent {
            kind: EVENT_WORKER_ERROR.into(),
            actor: "agent:lead".into(),
            target: "agent:lead".into(),
            payload: json!({ "principal": "lead", "error": "transient" }),
        }],
    )
    .unwrap();
    st.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::EmitEvent {
            kind: EVENT_AGENT_PAGE_IN_FAILED.into(),
            actor: STORE_PRINCIPAL.into(),
            target: "agent:lead".into(),
            payload: json!({ "actor_id": "agent:lead", "error": "transient" }),
        }],
    )
    .unwrap();
    let t_now = clk.load(Ordering::SeqCst);
    let snap_err = collect_activity_snapshot(&st, t_now, Default::default()).unwrap();
    assert!(snap_err.by_thread.is_empty(), "transient error clears Looking");
    assert_eq!(snap_err.waiting_by_thread["m-urgent"].ahead, 0);
    assert_eq!(snap_err.waiting_by_thread["m-normal-1"].ahead, 1);
    assert_eq!(snap_err.waiting_by_thread["m-normal-2"].ahead, 2);
    assert!(!snap_err.waiting_by_thread.contains_key("m-deleted"));
    assert!(!snap_err.waiting_by_thread.contains_key("m-ret"));

    // Thread-scoped snapshot for `m-normal-2` must preserve global `ahead == 2`.
    let scope_ids: HashSet<&str> = ["m-normal-2"].into_iter().collect();
    let scoped = collect_activity_snapshot_for_thread(&st, t_now, Default::default(), "m-normal-2", &scope_ids)
        .unwrap();
    assert_eq!(scoped.waiting_by_thread.len(), 1);
    assert_eq!(scoped.waiting_by_thread["m-normal-2"].ahead, 2);

    // 2. When ALL agents are offline AND pending_wake_ttl_ms == 0, non-retired offline targets
    //    still emit ThreadWaiting { offline: true, .. } and queued_wakes.
    mark_actor_offline(&st, "lead");
    let opts_zero_ttl = ThreadActivityOpts { pending_wake_ttl_ms: 0, ..Default::default() };
    let snap_off = collect_activity_snapshot(&st, t_now, opts_zero_ttl).unwrap();
    assert!(snap_off.by_thread.is_empty());
    assert!(snap_off.waiting_by_thread["m-urgent"].offline);
    assert_eq!(snap_off.waiting_by_thread["m-normal-1"].ahead, 1);
    assert_eq!(snap_off.queued_wakes.len(), 1);
    assert_eq!(snap_off.queued_wakes[0].body.target, "agent:lead");

    // 3. Trimming fork_consumed_seqs past 512 must NOT evict a source_seq still in unpruned swarm_wake.
    let wake_node = st.node_get(&delivered_wake_node_id("agent:lead")).unwrap().unwrap();
    let ws: DeliveredWakeState = serde_json::from_value(wake_node.body).unwrap();
    let pinned_seq = ws.wakes.iter().find(|w| w.node_id == "m-urgent").unwrap().source_seq;
    assert!(pinned_seq > 0);
    let mut seqs: Vec<u64> = vec![pinned_seq];
    for s in 10_000u64..(10_000 + 511) {
        seqs.push(s);
    }
    actor_patch_meta(&st, &agent("lead"), "lead", [(META_FORK_CONSUMED_SEQS.into(), Some(json!(seqs)))], None)
        .unwrap();
    // Add one more OOO seq (not touching swarm_wake since pinned_seq is already in fork_consumed_seqs
    // on the non-pruned remote path — simulate remote by adding a seq directly via a second call).
    // Re-seed swarm_wake with pinned_seq so it is unpruned when trimming triggers.
    st.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::PutNode {
            id: Some(delivered_wake_node_id("agent:lead")),
            tags: vec!["state".into(), TAG_SWARM_WAKE.into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(ws),
        }],
    )
    .unwrap();
    record_fork_consumed_wake(&st, "lead", 20_000, &json!({})).unwrap();
    let after_trim: Vec<u64> = actor_get(&st, "lead")
        .unwrap()
        .unwrap()
        .meta[META_FORK_CONSUMED_SEQS]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_u64)
        .collect();
    assert!(
        after_trim.contains(&pinned_seq),
        "unpruned swarm_wake source_seq {pinned_seq} must not be evicted on trim"
    );
}

#[tokio::test]
async fn rpc_safe_pruning_attention_cap_cron_sweep_and_cas_concurrency() {
    struct ToggleRemoteBackend {
        inner: Arc<MemoryBackend>,
        remote: Arc<AtomicBool>,
        store_commits: Arc<AtomicUsize>,
        inject_conflict_once: Arc<AtomicBool>,
        conflict_target: String,
    }
    impl ToggleRemoteBackend {
        fn touches_conflict_target(&self, ops: &[CommitOp]) -> bool {
            ops.iter().any(|op| match op {
                CommitOp::PutNode { id: Some(id), .. } => id == &self.conflict_target,
                CommitOp::DeleteNode { id, .. } => id == &self.conflict_target,
                _ => false,
            })
        }
        fn guard_store_commit(&self, ops: &[CommitOp], is_store_caller: bool) -> Result<(), CommitError> {
            let touches_wake = self.touches_conflict_target(ops);
            if !is_store_caller && !touches_wake {
                return Ok(());
            }
            self.store_commits.fetch_add(1, Ordering::SeqCst);
            if self.remote.load(Ordering::SeqCst) {
                return Err(CommitError::PermissionDenied("remote Caller::store forbidden".into()));
            }
            if touches_wake && self.inject_conflict_once.swap(false, Ordering::SeqCst) {
                // Simulate concurrent AttentionCap append of `msg-injected` before CAS commit.
                if let Ok(StoreReadResult::Node(Some(cur))) =
                    self.inner.read(StoreRead::Node { id: self.conflict_target.clone() })
                {
                    if let Ok(mut ws) = serde_json::from_value::<DeliveredWakeState>(cur.body) {
                        ws.wakes.push(impromptu_swarm::DeliveredWake {
                            node_id: "msg-injected".into(),
                            thread_id: None,
                            source_seq: 999_999,
                            at_ms: self.inner.now_ms(),
                            reason: Some("human_post".into()),
                            human: Some(true),
                            urgent: false,
                            queued_at_ms: Some(self.inner.now_ms()),
                        });
                        let _ = self.inner.commit(
                            &[],
                            &[CommitOp::PutNode {
                                id: Some(self.conflict_target.clone()),
                                tags: vec!["state".into(), TAG_SWARM_WAKE.into()],
                                owner: STORE_PRINCIPAL.into(),
                                body: json!(ws),
                            }],
                        );
                    }
                }
            }
            Ok(())
        }
    }
    impl StoreBackend for ToggleRemoteBackend {
        fn is_remote_rpc(&self) -> bool {
            self.remote.load(Ordering::SeqCst)
        }
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(q)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.guard_store_commit(ops, false)?;
            self.inner.commit(preconditions, ops)
        }
        fn commit_as_caller(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.guard_store_commit(ops, caller == STORE_PRINCIPAL)?;
            self.inner.commit_as_caller(caller, preconditions, ops, delegated_tags)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    let clk = Arc::new(AtomicI64::new(now_epoch_ms()));
    let c = Arc::clone(&clk);
    let inner = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    let remote_flag = Arc::new(AtomicBool::new(false));
    let store_commits = Arc::new(AtomicUsize::new(0));
    let inject_conflict = Arc::new(AtomicBool::new(false));
    let wake_nid = delivered_wake_node_id("agent:lead");
    let backend = Arc::new(ToggleRemoteBackend {
        inner: Arc::clone(&inner),
        remote: Arc::clone(&remote_flag),
        store_commits: Arc::clone(&store_commits),
        inject_conflict_once: Arc::clone(&inject_conflict),
        conflict_target: wake_nid.clone(),
    });
    let st = Store::from_backend(backend);
    impromptu_store::seed_store_owner(inner.as_ref(), "human:admin").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap { enabled: true, window_ms: 0, deliver_leading_edge: true })
        .unwrap();
    register_agent(&st, "lead", &["lead"], &[]);
    bind_channel_lead(&st, "agent:lead", "main");

    // 1. Local CAS conflict retry preserves concurrently appended human wake.
    put_node(&st, &human("alice"), "msg-1", &["message", "channel:main"], json!({ "body": "one" }));
    put_node(&st, &human("alice"), "msg-concurrent", &["message", "channel:main"], json!({ "body": "c" }));
    let seq1 = wake_deliver_events(&st).first().unwrap().seq;
    inject_conflict.store(true, Ordering::SeqCst);
    record_turn_end(&st, "lead", Some(seq1)).unwrap();
    assert!(!inject_conflict.load(Ordering::SeqCst), "CAS conflict hook must have fired");
    let after_cas = st.node_get(&wake_nid).unwrap().expect("concurrent wake kept node alive");
    let ws_cas: DeliveredWakeState = serde_json::from_value(after_cas.body).unwrap();
    assert!(!ws_cas.wakes.iter().any(|w| w.node_id == "msg-1"), "consumed msg-1 pruned");
    assert!(ws_cas.wakes.iter().any(|w| w.node_id == "msg-concurrent"), "concurrent append preserved");
    assert!(ws_cas.wakes.iter().any(|w| w.node_id == "msg-injected"), "mid-CAS injected wake preserved");

    // 2. Remote RPC: record_turn_end / record_fork_consumed_wake skip Caller::store() (0 store commits),
    //    and AttentionCap cron.tick prunes the consumed entry cleanly.
    put_node(&st, &human("alice"), "msg-2", &["message", "channel:main"], json!({ "body": "two" }));
    let seq2 = wake_deliver_events(&st).last().unwrap().seq;
    let commits_before = store_commits.load(Ordering::SeqCst);
    remote_flag.store(true, Ordering::SeqCst);
    record_turn_end(&st, "lead", Some(seq2.max(999_999))).unwrap();
    record_fork_consumed_wake(&st, "lead", seq2, &json!({})).unwrap();
    assert_eq!(
        store_commits.load(Ordering::SeqCst),
        commits_before,
        "remote RPC must never attempt Caller::store() prune"
    );
    assert!(
        st.node_get(&wake_nid).unwrap().is_some_and(|n| !n.deleted),
        "remote RPC must leave swarm_wake node for Store-side AttentionCap pruning"
    );
    // Switch back to store-side execution for AttentionCap cron.tick sweep.
    remote_flag.store(false, Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": clk.load(Ordering::SeqCst) })))
        .await
        .unwrap();
    assert!(
        st.node_get(&wake_nid).unwrap().is_none_or(|n| n.deleted),
        "AttentionCap cron.tick must delete empty swarm_wake node"
    );

    // 3. Retired target: AttentionCap cron.tick deletes its swarm_wake node and skips new appends.
    register_agent(&st, "temp-worker", &["worker"], &["ephemeral"]);
    put_node(&st, &human("alice"), "msg-temp", &["message"], json!({ "body": "hi @temp-worker" }));
    let temp_nid = delivered_wake_node_id("agent:temp-worker");
    assert!(st.node_get(&temp_nid).unwrap().is_some_and(|n| !n.deleted));
    assert!(mark_actor_retired_as(&st, Some(&human("admin")), "temp-worker", Some("done")).unwrap());
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": clk.load(Ordering::SeqCst) })))
        .await
        .unwrap();
    assert!(
        st.node_get(&temp_nid).unwrap().is_none_or(|n| n.deleted),
        "cron.tick must delete retired target's swarm_wake node"
    );
    // Even if a direct wake.dispatch targets the retired agent, AttentionCap skips projecting it.
    st.dispatch_store_event(Event::new(
        EVENT_WAKE_DISPATCH,
        json!({
            "target": "agent:temp-worker",
            "actor": "human:alice",
            "reason": "human_post",
            "node_id": "msg-temp",
            "source_seq": 999_998,
            "now_ms": clk.load(Ordering::SeqCst),
        }),
    ))
    .await
    .unwrap();
    assert!(
        st.node_get(&temp_nid).unwrap().is_none_or(|n| n.deleted),
        "AttentionCap must skip wake projection for retired target (tag={TAG_RETIRED})"
    );
}

#[tokio::test]
async fn attention_cap_cron_tick_cas_preserves_concurrent_human_wake_and_due_delivery() {
    use impromptu_core::{Context, Func, Input, Output, Plugin};
    use impromptu_store::{StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_APPLY};
    use impromptu_swarm::attention_cap::WakeProjectionIndex;
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::sync::Notify;

    /// Pauses `run_after_worker` on an armed human `node.put` before `WakeRouter` runs so
    /// `dispatch_store_event("cron.tick")` reads the pre-append `swarm_wake` version `V` and
    /// enqueues its `StoreAfterCommit`s behind the pending human `AfterBatch`.
    #[derive(Clone)]
    struct AfterGate {
        armed_target: Arc<Mutex<Option<String>>>,
        after_entered: Arc<Notify>,
        release_after: Arc<Notify>,
        tick_armed: Arc<AtomicBool>,
        tick_ran: Arc<Notify>,
    }

    impl Plugin for AfterGate {
        fn name(&self) -> &str {
            "test_after_gate"
        }
        fn register(&self, ctx: &mut Context) -> Result<(), String> {
            let g_after = self.clone();
            ctx.func(
                Func::on(
                    "test_after_gate.pause_post",
                    [EVENT_STORE_COMMIT_AFTER],
                    move |inp: Input, _| {
                        let g = g_after.clone();
                        async move {
                            let is_put = inp.event.payload.get("kind").and_then(Value::as_str)
                                == Some("node.put");
                            let target = inp.event.payload.get("target").and_then(Value::as_str);
                            let matched = is_put
                                && target.is_some_and(|t| {
                                    let mut slot = g.armed_target.lock().unwrap();
                                    if slot.as_deref() == Some(t) {
                                        slot.take();
                                        true
                                    } else {
                                        false
                                    }
                                });
                            if matched {
                                g.after_entered.notify_one();
                                g.release_after.notified().await;
                            }
                            Ok(Output::default())
                        }
                    },
                )
                .with_priority(-100),
            );
            let g_tick = self.clone();
            ctx.func(
                Func::on("test_after_gate.after_tick", [EVENT_CRON_TICK], move |_, _| {
                    let g = g_tick.clone();
                    async move {
                        if g.tick_armed.swap(false, Ordering::SeqCst) {
                            g.tick_ran.notify_one();
                        }
                        Ok(Output::default())
                    }
                })
                .with_priority(100),
            );
            Ok(())
        }
    }

    async fn race_post_and_tick(
        st: &Store,
        gate: &AfterGate,
        msg_id: &str,
        tags: &[&str],
        body_text: &str,
        tick_ms: i64,
    ) -> Vec<StoreAfterCommit> {
        let bound = Duration::from_secs(10);
        *gate.armed_target.lock().unwrap() = Some(msg_id.to_string());
        gate.tick_armed.store(true, Ordering::SeqCst);

        let st_post = st.clone();
        let id = msg_id.to_string();
        let tag_vec: Vec<String> = tags.iter().map(|t| (*t).to_string()).collect();
        let text = body_text.to_string();
        let post_task = tokio::spawn(async move {
            st_post
                .commit_async_as(
                    &human("alice"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id),
                        tags: tag_vec,
                        owner: "human:alice".into(),
                        body: json!({ "body": text }),
                    }],
                )
                .await
        });

        tokio::time::timeout(bound, gate.after_entered.notified())
            .await
            .expect("human node.put entered after-worker before WakeRouter");

        let st_tick = st.clone();
        let tick_task = tokio::spawn(async move {
            st_tick
                .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": tick_ms })))
                .await
        });

        // On the current-thread test runtime, `dispatch_store_event` runs synchronously from
        // `tick_ran.notify_one()` through state-patch commit, `after_tx.send`, and dropping
        // `commit_gate` before suspending on `wait_drained()`.
        tokio::time::timeout(bound, gate.tick_ran.notified())
            .await
            .expect("cron.tick completed AttentionCap::on_tick while post after-batch paused");

        gate.release_after.notify_one();

        tokio::time::timeout(bound, post_task)
            .await
            .expect("post_task completed")
            .unwrap()
            .unwrap();
        let outputs = tokio::time::timeout(bound, tick_task)
            .await
            .expect("tick_task completed")
            .unwrap()
            .unwrap();
        outputs
            .into_iter()
            .flat_map(|o| o.emit)
            .filter(|ev| ev.kind == EVENT_STORE_COMMIT_APPLY)
            .map(|ev| serde_json::from_value::<StoreAfterCommit>(ev.payload).unwrap())
            .collect()
    }

    fn commit_touching<'a>(
        commits: &'a [StoreAfterCommit],
        nid: &str,
    ) -> Option<&'a StoreAfterCommit> {
        commits.iter().find(|c| {
            c.ops.iter().any(|op| match op {
                CommitOp::PutNode { id: Some(id), .. } => id == nid,
                CommitOp::DeleteNode { id, .. } => id == nid,
                _ => false,
            })
        })
    }

    fn mark_consumed_without_local_prune(st: &Store, id: &str, seq: u64) {
        actor_patch_meta(
            st,
            &agent(id),
            id,
            [(META_CONSUMED_WAKE_SEQ.into(), Some(json!(seq)))],
            None,
        )
        .unwrap();
    }

    fn read_wake_ids(st: &Store, nid: &str) -> Vec<String> {
        let node = st
            .node_get(nid)
            .unwrap()
            .filter(|n| !n.deleted)
            .unwrap_or_else(|| panic!("expected live swarm_wake node {nid}"));
        let ws: DeliveredWakeState = serde_json::from_value(node.body).unwrap();
        ws.wakes.into_iter().map(|w| w.node_id).collect()
    }

    fn read_wake_index(st: &Store) -> WakeProjectionIndex {
        st.node_get("state:store:swarm.attention.wake_index")
            .unwrap()
            .filter(|n| !n.deleted)
            .map(|n| serde_json::from_value(n.body).unwrap())
            .unwrap_or_default()
    }

    let (st, clk) = clocked_store(true, 10_000, false);
    let gate = AfterGate {
        armed_target: Arc::new(Mutex::new(None)),
        after_entered: Arc::new(Notify::new()),
        release_after: Arc::new(Notify::new()),
        tick_armed: Arc::new(AtomicBool::new(false)),
        tick_ran: Arc::new(Notify::new()),
    };
    st.install_hook_plugin(&gate).unwrap();

    register_agent(&st, "lead", &["lead"], &[]);
    register_agent(&st, "peer", &["worker"], &[]);
    register_agent(&st, "temp-ret", &["worker"], &["ephemeral"]);
    register_agent(&st, "worker1", &["worker"], &[]);
    bind_channel_lead(&st, "agent:lead", "main");

    let lead_nid = delivered_wake_node_id("agent:lead");
    let peer_nid = delivered_wake_node_id("agent:peer");
    let temp_nid = delivered_wake_node_id("agent:temp-ret");
    let worker_nid = delivered_wake_node_id("agent:worker1");
    let t0 = clk.load(Ordering::SeqCst);

    // 1. Sweep DeleteNode race: concurrent human wake on `lead` survives, while unrelated
    //    `peer` (consumed) and `temp-ret` (retired) still prune in their own CAS-guarded commits.
    put_node(&st, &human("alice"), "msg-old", &["message", "channel:main"], json!({ "body": "old" }));
    let lead_old_seq = wake_deliver_events(&st).last().unwrap().seq;
    put_node(&st, &human("alice"), "msg-peer-old", &["message"], json!({ "body": "hi @peer" }));
    let peer_old_seq = wake_deliver_events(&st).last().unwrap().seq;
    put_node(&st, &human("alice"), "msg-temp-old", &["message"], json!({ "body": "hi @temp-ret" }));

    mark_consumed_without_local_prune(&st, "lead", lead_old_seq);
    mark_consumed_without_local_prune(&st, "peer", peer_old_seq);
    assert!(mark_actor_retired_as(&st, Some(&human("admin")), "temp-ret", Some("done")).unwrap());
    assert!(
        st.node_get(&temp_nid).unwrap().is_none_or(|n| n.deleted),
        "mark_actor_retired_as must immediately prune retired temp-ret swarm_wake via .after"
    );
    // Re-seed a pre-existing stale retired `swarm_wake` + `wake_index` entry to exercise the
    // `cron.tick` sweep's CAS-guarded `DeleteNode` on retired targets alongside `lead`/`peer`.
    put_node(
        &st,
        &Caller::store(),
        &temp_nid,
        &["state", TAG_SWARM_WAKE],
        json!(DeliveredWakeState {
            target: "agent:temp-ret".into(),
            wakes: vec![impromptu_swarm::DeliveredWake {
                node_id: "msg-temp-old".into(),
                thread_id: None,
                source_seq: 1,
                at_ms: t0,
                reason: Some("human_post".into()),
                human: Some(true),
                urgent: false,
                queued_at_ms: Some(t0),
            }],
        }),
    );
    let mut widx_seed = read_wake_index(&st);
    widx_seed.targets.insert("agent:temp-ret".into());
    put_node(
        &st,
        &Caller::store(),
        "state:store:swarm.attention.wake_index",
        &["state"],
        json!(widx_seed),
    );

    let lead_v1 = st.node_get(&lead_nid).unwrap().unwrap().version;
    let peer_v1 = st.node_get(&peer_nid).unwrap().unwrap().version;
    let temp_v1 = st.node_get(&temp_nid).unwrap().unwrap().version;

    let commits1 = race_post_and_tick(
        &st,
        &gate,
        "msg-race-del",
        &["message", "channel:main"],
        "fresh human message during tick delete",
        t0,
    )
    .await;

    assert_eq!(
        read_wake_ids(&st, &lead_nid),
        vec!["msg-race-del"],
        "stale cron.tick DeleteNode must not destroy concurrently appended human wake"
    );
    for (nid, expected) in [(&lead_nid, lead_v1), (&peer_nid, peer_v1), (&temp_nid, temp_v1)] {
        let c = commit_touching(&commits1, nid)
            .unwrap_or_else(|| panic!("expected cron.tick StoreAfterCommit for {nid}"));
        assert_eq!(c.ops.len(), 1, "each swept target must use its own StoreAfterCommit: {c:?}");
        assert_eq!(
            c.preconditions,
            vec![Precondition::NodeVersion { id: nid.clone(), expected }],
            "swept target {nid} must be CAS-guarded at observed version {expected}"
        );
    }
    assert!(
        st.node_get(&peer_nid).unwrap().is_none_or(|n| n.deleted),
        "unrelated consumed peer swarm_wake must still be deleted"
    );
    assert!(
        st.node_get(&temp_nid).unwrap().is_none_or(|n| n.deleted),
        "unrelated retired temp-ret swarm_wake must still be deleted"
    );
    assert!(
        read_wake_index(&st).targets.contains("agent:lead"),
        "agent:lead must remain indexed after concurrent human wake wins the race"
    );

    // 2. Sweep partial-prune PutNode race: `msg-race-del` consumed, `msg-p2` unconsumed,
    //    concurrent `msg-race-put` arrives before stale PutNode([msg-p2]) applies.
    let race_del_seq = wake_deliver_events(&st).last().unwrap().seq;
    put_node(&st, &human("alice"), "msg-p2", &["message", "channel:main"], json!({ "body": "p2" }));
    mark_consumed_without_local_prune(&st, "lead", race_del_seq);
    let lead_v2 = st.node_get(&lead_nid).unwrap().unwrap().version;

    let commits2 = race_post_and_tick(
        &st,
        &gate,
        "msg-race-put",
        &["message", "channel:main"],
        "fresh human message during tick partial prune",
        t0,
    )
    .await;

    assert_eq!(
        read_wake_ids(&st, &lead_nid),
        vec!["msg-p2", "msg-race-put"],
        "stale cron.tick partial-prune PutNode must not overwrite concurrently appended human wake"
    );
    let lead_c2 = commit_touching(&commits2, &lead_nid).expect("partial-prune commit for lead");
    assert_eq!(lead_c2.ops.len(), 1);
    assert_eq!(
        lead_c2.preconditions,
        vec![Precondition::NodeVersion { id: lead_nid.clone(), expected: lead_v2 }]
    );

    // Subsequent clean cron.tick after consuming remaining `lead` wakes deletes `lead_nid` and
    // clears `lead`, `peer`, and `temp-ret` from `wake_index`.
    let lead_done_seq = wake_deliver_events(&st).last().unwrap().seq;
    mark_consumed_without_local_prune(&st, "lead", lead_done_seq);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 })))
        .await
        .unwrap();
    assert!(st.node_get(&lead_nid).unwrap().is_none_or(|n| n.deleted));
    assert!(read_wake_index(&st).targets.is_empty());

    // 3. Due coalesced flush PutNode race when `swarm_wake` is initially absent (`expected: 0`)
    //    and when already present (`expected: V > 0`): concurrent human wake survives AND the
    //    coalesced `wake.deliver` is still emitted in a separate unguarded commit.
    assert!(st.node_get(&worker_nid).unwrap().is_none_or(|n| n.deleted));
    put_node(&st, &agent("lead"), "msg-routine-1", &["message"], json!({ "body": "r1" }));
    st.dispatch_store_event(Event::new(
        EVENT_WAKE_DISPATCH,
        json!({
            "target": "agent:worker1",
            "actor": "agent:lead",
            "reason": "mention",
            "node_id": "msg-routine-1",
            "source_seq": 100,
            "now_ms": t0,
        }),
    ))
    .await
    .unwrap();
    let t1 = t0 + 12_000;
    clk.store(t1, Ordering::SeqCst);
    let commits3 = race_post_and_tick(
        &st,
        &gate,
        "msg-race-due-0",
        &["message"],
        "hi @worker1 urgent-ish",
        t1,
    )
    .await;

    assert_eq!(
        read_wake_ids(&st, &worker_nid),
        vec!["msg-race-due-0"],
        "due flush PutNode (expected: 0) must not clobber concurrently created human swarm_wake"
    );
    let w_c3 = commit_touching(&commits3, &worker_nid).expect("due projection commit (absent)");
    assert_eq!(w_c3.ops.len(), 1, "due projection must be separate from EmitEvent(wake.deliver)");
    assert_eq!(
        w_c3.preconditions,
        vec![Precondition::NodeVersion { id: worker_nid.clone(), expected: 0 }]
    );
    assert!(
        wake_deliver_events(&st).iter().any(|e| {
            e.target == "agent:worker1"
                && e.payload.get("node_id").and_then(Value::as_str) == Some("msg-routine-1")
        }),
        "due wake.deliver must still commit when its swarm_wake projection loses CAS"
    );

    let worker_v1 = st.node_get(&worker_nid).unwrap().unwrap().version;
    assert!(worker_v1 > 0);
    put_node(&st, &agent("lead"), "msg-routine-2", &["message"], json!({ "body": "r2" }));
    st.dispatch_store_event(Event::new(
        EVENT_WAKE_DISPATCH,
        json!({
            "target": "agent:worker1",
            "actor": "agent:lead",
            "reason": "mention",
            "node_id": "msg-routine-2",
            "source_seq": 101,
            "now_ms": t1,
        }),
    ))
    .await
    .unwrap();
    let t2 = t1 + 12_000;
    clk.store(t2, Ordering::SeqCst);
    let commits4 = race_post_and_tick(
        &st,
        &gate,
        "msg-race-due-v",
        &["message"],
        "hi @worker1 follow-up",
        t2,
    )
    .await;

    assert_eq!(
        read_wake_ids(&st, &worker_nid),
        vec!["msg-race-due-0", "msg-race-due-v"],
        "due flush PutNode (expected: V) must not clobber concurrently appended human wake"
    );
    let w_c4 = commit_touching(&commits4, &worker_nid).expect("due projection commit (present)");
    assert_eq!(w_c4.ops.len(), 1);
    assert_eq!(
        w_c4.preconditions,
        vec![Precondition::NodeVersion { id: worker_nid.clone(), expected: worker_v1 }]
    );
    assert!(
        wake_deliver_events(&st).iter().any(|e| {
            e.target == "agent:worker1"
                && e.payload.get("node_id").and_then(Value::as_str) == Some("msg-routine-2")
        }),
        "second due wake.deliver must still commit when its swarm_wake projection loses CAS"
    );

    let after_errs = st.hooks().expect("hooked store").after_errors();
    assert!(
        after_errs.is_empty(),
        "benign cron.tick CAS conflicts must not record after_errors: {after_errs:?}"
    );
}
#[test]
fn m1_3d2_store_matches_turn_origin_and_isolated_activity_updates() {
    use impromptu_swarm::activity::store_matches_turn_origin;

    // Exact match when scoped; empty/whitespace fails closed; unscoped targets primary only.
    assert!(store_matches_turn_origin("personal", true, Some("personal")));
    assert!(!store_matches_turn_origin("team-a", false, Some("personal")));
    assert!(store_matches_turn_origin("team-a", false, Some("team-a")));
    assert!(!store_matches_turn_origin("personal", true, Some("team-a")));
    assert!(!store_matches_turn_origin("personal", true, Some("")));
    assert!(!store_matches_turn_origin("team-a", false, Some("")));
    assert!(!store_matches_turn_origin("personal", true, Some(" personal ")));
    assert!(store_matches_turn_origin("personal", true, None));
    assert!(!store_matches_turn_origin("team-a", false, None));

    let personal = Store::from_backend(Arc::new(MemoryBackend::new()));
    personal.seed_owner("human:alice").unwrap();
    let team_a = Store::from_backend(Arc::new(MemoryBackend::new()));
    team_a.seed_owner("human:alice").unwrap();
    configure_swarm_store(&personal);
    configure_swarm_store(&team_a);
    actor_upsert(
        &personal,
        &human("alice"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &team_a,
        &human("alice"),
        ActorUpsertReq { id: Some("alice--lead".into()), ..Default::default() },
    )
    .unwrap();
    let team_head = team_a.head_seq().unwrap();

    let targets = [
        ("personal", true, &personal, "lead"),
        ("team-a", false, &team_a, "alice--lead"),
    ];
    for origin in [Some("personal"), None, Some("")] {
        for (alias, primary, st, p) in targets {
            if !store_matches_turn_origin(alias, primary, origin) {
                continue;
            }
            record_turn_start(
                st,
                p,
                &json!({"thread_id": "CANARY_THREAD", "node_id": "CANARY_THREAD", "seq": 7}),
                Some(7),
            )
            .unwrap();
            promote_turn_thinking(st, p).unwrap();
            record_turn_steered_nodes(st, p, &["CANARY_STEER".into()]).unwrap();
            record_turn_tool_call(st, p, Some("read_file")).unwrap();
            clear_steered_active_thread(st, p, "CANARY_STEER", Some(8), &[]).unwrap();
            record_fork_consumed_wake(st, p, 9, &json!({"node_id": "CANARY_THREAD"})).unwrap();
            clear_interrupted_turn(st, p).unwrap();
            record_turn_end(st, p, Some(10)).unwrap();
        }
    }
    assert_eq!(team_a.head_seq().unwrap(), team_head, "team-a must receive 0 activity writes");
    let team_actor = actor_get(&team_a, "alice--lead").unwrap().unwrap();
    for key in [
        META_ACTIVE_TURN,
        META_ACTIVE_THREAD,
        META_ACTIVE_NODE,
        META_ACTIVE_NODES,
        META_ACTIVE_PHASE,
        META_ACTIVE_TOOL,
        META_FORK_CONSUMED_SEQS,
        META_CONSUMED_WAKE_SEQ,
    ] {
        assert!(team_actor.meta.get(key).is_none(), "unexpected {key} on team-a actor");
    }
    let snap =
        collect_activity_snapshot(&team_a, team_a.now_ms(), ThreadActivityOpts::default()).unwrap();
    assert!(!serde_json::to_string(&snap).unwrap().contains("CANARY_"));
    assert_eq!(
        actor_get(&personal, "lead").unwrap().unwrap().meta[META_CONSUMED_WAKE_SEQ],
        json!(10)
    );

    // Shutdown marks both offline without leaking active turn fields.
    mark_actor_offline(&personal, "lead");
    mark_actor_offline(&team_a, "alice--lead");
    assert!(actor_get(&team_a, "alice--lead").unwrap().unwrap().offline);
}

#[tokio::test]
async fn retired_and_deleted_agent_after_hooks_prune_all_three_keys_and_indexes_under_protected_writes()
{
    use impromptu_store::{format_state_node_id, ProtectedWrites, StoreHooks};
    use impromptu_swarm::attention_cap::{
        PendingWakeBucket, PendingWakeIndex, WakeProjectionIndex,
    };
    use impromptu_swarm::{
        actor_delete, swarm_protected_writes_rules, DeliveredWake, WakeCursorState,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let clk = Arc::new(AtomicI64::new(now_epoch_ms()));
    let c = Arc::clone(&clk);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    let pw = ProtectedWrites::default().with_rules(swarm_protected_writes_rules());
    let hooks = StoreHooks::with_default_policy("prune-test", Arc::clone(&backend), pw).unwrap();
    let st = Store::from_backend_unhooked(backend).with_hooks(hooks);
    st.seed_owner("human:admin").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap {
        enabled: true,
        window_ms: 10_000,
        deliver_leading_edge: false,
    })
    .unwrap();

    let t0 = clk.load(Ordering::SeqCst);
    register_agent(&st, "ret-ephem", &["worker"], &["ephemeral"]);
    register_agent(&st, "ret-meta", &["worker"], &["ephemeral"]);
    register_agent(&st, "del-ephem", &["worker"], &["ephemeral"]);
    register_agent(&st, "live-agent", &["worker"], &[]);
    register_agent(&st, "offline-agent", &["worker"], &[]);
    register_agent(&st, "offline-ephem", &["worker"], &["ephemeral"]);
    actor_upsert(
        &st,
        &human("alice"),
        ActorUpsertReq {
            id: Some("human:alice".into()),
            handles: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "offline-agent");
    mark_actor_offline(&st, "offline-ephem");

    let pending_nid = |target: &str| {
        format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key(target)).unwrap()
    };
    let cursor_nid = |target: &str| {
        format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key(target)).unwrap()
    };

    let all_targets = [
        "agent:ret-ephem",
        "agent:ret-meta",
        "agent:del-ephem",
        "agent:live-agent",
        "agent:offline-agent",
        "agent:offline-ephem",
        "human:alice",
        "role:lead",
        "store",
    ];
    let mut p_idx = PendingWakeIndex { targets: BTreeMap::new() };
    let mut w_idx = WakeProjectionIndex { targets: BTreeSet::new() };
    for target in all_targets {
        let flush_at = if target == "agent:live-agent" { t0 } else { t0 + 600_000 };
        let bucket = PendingWakeBucket {
            target: target.into(),
            last_delivered_ms: t0,
            flush_at_ms: flush_at,
            items: if target == "agent:live-agent" {
                vec![json!({
                    "target": target,
                    "actor": "agent:offline-agent",
                    "reason": "mention",
                    "node_id": "msg-flush",
                    "source_seq": 55,
                })]
            } else {
                Vec::new()
            },
        };
        put_node(&st, &Caller::store(), &pending_nid(target), &["state"], json!(bucket));
        let ws = DeliveredWakeState {
            target: target.into(),
            wakes: vec![DeliveredWake {
                node_id: "msg-seed".into(),
                thread_id: None,
                source_seq: 10,
                at_ms: t0,
                reason: Some("human_post".into()),
                human: Some(true),
                urgent: false,
                queued_at_ms: Some(t0),
            }],
        };
        put_node(
            &st,
            &Caller::store(),
            &delivered_wake_node_id(target),
            &["state", TAG_SWARM_WAKE],
            json!(ws),
        );
        put_node(
            &st,
            &Caller::store(),
            &cursor_nid(target),
            &["state"],
            json!(WakeCursorState { last_seq: 10, recent_keys: vec!["10:m:n".into()] }),
        );
        p_idx.targets.insert(target.into(), flush_at);
        w_idx.targets.insert(target.into());
    }
    put_node(
        &st,
        &Caller::store(),
        "state:store:swarm.attention.pending_index",
        &["state"],
        json!(p_idx),
    );
    put_node(
        &st,
        &Caller::store(),
        "state:store:swarm.attention.wake_index",
        &["state"],
        json!(w_idx),
    );

    // Seed non-actor / reserved / ambiguous state nodes that must NEVER be deleted.
    let protected_ids = [
        "state:store:swarm.attention.ideas.sample",
        "state:store:swarm.goal_sync.sample",
        "state:store:swarm.locks.index",
        "state:store:swarm.attention.pending.agent_nothex",
        "state:store:swarm.wake.cursor.agent_3alowercasehex",
    ];
    for nid in protected_ids {
        put_node(&st, &Caller::store(), nid, &["state"], json!({ "keep": true }));
    }

    // 1. Retire via `mark_actor_retired_as` -> immediate .after cleanup (no cron.tick!).
    assert!(mark_actor_retired_as(&st, Some(&human("admin")), "ret-ephem", Some("done")).unwrap());
    for nid in [
        pending_nid("agent:ret-ephem"),
        delivered_wake_node_id("agent:ret-ephem"),
        cursor_nid("agent:ret-ephem"),
    ] {
        assert!(
            st.node_get(&nid).unwrap().is_none_or(|n| n.deleted),
            "mark_actor_retired_as must immediately prune {nid}"
        );
    }

    // 2. Retire via `actor_patch_meta` (`meta.retired = true`) -> immediate .after cleanup.
    actor_patch_meta(&st, &human("admin"), "ret-meta", [("retired".into(), Some(json!(true)))], None)
        .unwrap();
    for nid in [
        pending_nid("agent:ret-meta"),
        delivered_wake_node_id("agent:ret-meta"),
        cursor_nid("agent:ret-meta"),
    ] {
        assert!(
            st.node_get(&nid).unwrap().is_none_or(|n| n.deleted),
            "meta.retired=true must immediately prune {nid}"
        );
    }

    // 3. Delete via `actor_delete` -> immediate .after cleanup.
    assert!(actor_delete(&st, &human("admin"), "del-ephem").unwrap());
    for nid in [
        pending_nid("agent:del-ephem"),
        delivered_wake_node_id("agent:del-ephem"),
        cursor_nid("agent:del-ephem"),
    ] {
        assert!(
            st.node_get(&nid).unwrap().is_none_or(|n| n.deleted),
            "actor_delete must immediately prune {nid}"
        );
    }

    // Verify both indexes removed all 3 retired/deleted targets and kept all others.
    let pidx_after: PendingWakeIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.pending_index").unwrap().unwrap().body,
    )
    .unwrap();
    let widx_after: WakeProjectionIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.wake_index").unwrap().unwrap().body,
    )
    .unwrap();
    for gone in ["agent:ret-ephem", "agent:ret-meta", "agent:del-ephem"] {
        assert!(!pidx_after.targets.contains_key(gone), "pending_index kept {gone}");
        assert!(!widx_after.targets.contains(gone), "wake_index kept {gone}");
    }

    // 4. Flushing a due pending bucket on `cron.tick` removes the target from `pending_index` and
    //    persists the empty cooldown bucket (`last_delivered_ms = now_ms`) until `window_ms` expires.
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 + 1_000 })))
        .await
        .unwrap();
    let pidx_after_flush: PendingWakeIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.pending_index").unwrap().unwrap().body,
    )
    .unwrap();
    assert!(
        !pidx_after_flush.targets.contains_key("agent:live-agent"),
        "flushed target must be removed from pending_index"
    );
    let flushed_live: PendingWakeBucket = serde_json::from_value(
        st.node_get(&pending_nid("agent:live-agent"))
            .unwrap()
            .expect("flushed bucket must be retained while inside window_ms cooldown")
            .body,
    )
    .unwrap();
    assert!(flushed_live.items.is_empty());
    assert_eq!(flushed_live.flush_at_ms, 0);
    assert_eq!(flushed_live.last_delivered_ms, t0 + 1_000);

    // 5. All non-retired agents, humans, roles, store, indexes, and reserved keys remain intact.
    for kept in [
        "agent:offline-agent",
        "agent:offline-ephem",
        "human:alice",
        "role:lead",
        "store",
    ] {
        assert!(
            st.node_get(&pending_nid(kept)).unwrap().is_some_and(|n| !n.deleted),
            "pending row for {kept} must be preserved"
        );
        assert!(
            st.node_get(&cursor_nid(kept)).unwrap().is_some_and(|n| !n.deleted),
            "cursor row for {kept} must be preserved"
        );
    }
    assert!(
        st.node_get(&delivered_wake_node_id("agent:live-agent"))
            .unwrap()
            .is_some_and(|n| !n.deleted),
        "live agent wake row must be preserved"
    );
    assert!(
        st.node_get(&cursor_nid("agent:live-agent")).unwrap().is_some_and(|n| !n.deleted),
        "live agent cursor row must be preserved"
    );
    for nid in protected_ids {
        assert!(
            st.node_get(nid).unwrap().is_some_and(|n| !n.deleted),
            "protected state node {nid} must never be deleted"
        );
    }
    assert!(st.node_get("state:store:swarm.attention.pending_index").unwrap().is_some());
    assert!(st.node_get("state:store:swarm.attention.wake_index").unwrap().is_some());

    let after_errs = st.hooks().expect("hooked store").after_errors();
    assert!(
        after_errs.is_empty(),
        "ProtectedWrites must permit in-process STORE_PRINCIPAL state pruning: {after_errs:?}"
    );
}

#[tokio::test]
async fn attention_cap_cron_tick_backlog_sweep_drains_over_500_orphans_with_grace_backoff_and_saturation_guard()
{
    use impromptu_store::{format_state_node_id, StoreAfterCommit, EVENT_STORE_COMMIT_APPLY};
    use impromptu_swarm::attention_cap::PendingWakeBucket;
    use impromptu_swarm::{DeliveredWake, WakeCursorState};

    struct CountingBackend {
        inner: Arc<MemoryBackend>,
        nodes_queries: Arc<AtomicUsize>,
    }
    impl StoreBackend for CountingBackend {
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(q, StoreRead::Nodes { .. }) {
                self.nodes_queries.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.read(q)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    let clk = Arc::new(AtomicI64::new(1_700_000_000_000));
    let c = Arc::clone(&clk);
    let inner = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    let nodes_queries = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(CountingBackend {
        inner: Arc::clone(&inner),
        nodes_queries: Arc::clone(&nodes_queries),
    });
    let st = Store::from_backend(backend);
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap {
        enabled: true,
        window_ms: 10_000,
        deliver_leading_edge: false,
    })
    .unwrap();

    let t0 = clk.load(Ordering::SeqCst);
    register_agent(&st, "live-keep", &["worker"], &[]);
    register_agent(&st, "off-keep", &["worker"], &[]);
    mark_actor_offline(&st, "off-keep");

    let pending_nid = |target: &str| {
        format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key(target)).unwrap()
    };
    let cursor_nid = |target: &str| {
        format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key(target)).unwrap()
    };

    // Seed 620 orphaned rows (> 500): 200 swarm_wake, 20 legacy wake without swarm_wake tag,
    // 200 attention.pending, 200 wake.cursor (all absent actors at t0).
    let mut orphan_ids = Vec::with_capacity(620);
    let mut seed_ops = Vec::with_capacity(620);
    for i in 0..200 {
        let target = format!("agent:ghost-wake-{i:03}");
        let nid = delivered_wake_node_id(&target);
        orphan_ids.push(nid.clone());
        seed_ops.push(CommitOp::PutNode {
            id: Some(nid),
            tags: vec!["state".into(), TAG_SWARM_WAKE.into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(DeliveredWakeState {
                target,
                wakes: vec![DeliveredWake {
                    node_id: "m".into(),
                    thread_id: None,
                    source_seq: 1,
                    at_ms: t0,
                    reason: None,
                    human: Some(false),
                    urgent: false,
                    queued_at_ms: None,
                }],
            }),
        });
    }
    for i in 0..20 {
        let target = format!("agent:ghost-legacy-wake-{i:03}");
        let nid = delivered_wake_node_id(&target);
        orphan_ids.push(nid.clone());
        seed_ops.push(CommitOp::PutNode {
            id: Some(nid),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(DeliveredWakeState { target, wakes: Vec::new() }),
        });
    }
    for i in 0..200 {
        let target = format!("agent:ghost-pend-{i:03}");
        let nid = pending_nid(&target);
        orphan_ids.push(nid.clone());
        seed_ops.push(CommitOp::PutNode {
            id: Some(nid),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(PendingWakeBucket {
                target,
                last_delivered_ms: t0,
                flush_at_ms: 0,
                items: Vec::new(),
            }),
        });
    }
    for i in 0..200 {
        let target = format!("agent:ghost-cur-{i:03}");
        let nid = cursor_nid(&target);
        orphan_ids.push(nid.clone());
        seed_ops.push(CommitOp::PutNode {
            id: Some(nid),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(WakeCursorState { last_seq: 1, recent_keys: Vec::new() }),
        });
    }
    for chunk in seed_ops.chunks(100) {
        st.commit_as(&Caller::store(), &[], chunk).unwrap();
    }

    // Seed protected / live / offline / reserved nodes.
    let keep_ids = vec![
        delivered_wake_node_id("agent:live-keep"),
        pending_nid("agent:live-keep"),
        cursor_nid("agent:live-keep"),
        delivered_wake_node_id("agent:off-keep"),
        pending_nid("agent:off-keep"),
        cursor_nid("agent:off-keep"),
        cursor_nid("human:alice"),
        cursor_nid("role:lead"),
        cursor_nid("store"),
        "state:store:swarm.attention.ideas.keep".to_string(),
        "state:store:swarm.goal_sync.keep".to_string(),
        "state:store:swarm.locks.index".to_string(),
    ];
    for nid in &keep_ids {
        let tags = if nid.contains(".attention.wake.") {
            vec!["state", TAG_SWARM_WAKE]
        } else {
            vec!["state"]
        };
        put_node(&st, &Caller::store(), nid, &tags, json!({ "keep": true }));
    }

    // Advance clock past grace window for the 620 old orphans, and seed a brand-new mid-spawn
    // absent-actor state node at `t_sweep` (age 0s < grace window).
    let t_sweep = t0 + 120_000;
    clk.store(t_sweep, Ordering::SeqCst);
    let mid_spawn_nid = cursor_nid("agent:mid-spawn-worker");
    put_node(
        &st,
        &Caller::store(),
        &mid_spawn_nid,
        &["state"],
        json!(WakeCursorState { last_seq: 9, recent_keys: Vec::new() }),
    );

    // Multi-tick bounded drain: each tick emits <= 150 single-op CAS-guarded DeleteNode commits.
    let mut ticks = 0usize;
    let mut total_delete_commits = 0usize;
    loop {
        ticks += 1;
        assert!(ticks <= 10, "backlog drain did not converge within 10 ticks");
        let outputs = st
            .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_sweep })))
            .await
            .unwrap();
        let deletes: Vec<StoreAfterCommit> = outputs
            .into_iter()
            .flat_map(|o| o.emit)
            .filter(|ev| ev.kind == EVENT_STORE_COMMIT_APPLY)
            .map(|ev| serde_json::from_value::<StoreAfterCommit>(ev.payload).unwrap())
            .filter(|c| c.ops.iter().any(|op| matches!(op, CommitOp::DeleteNode { .. })))
            .collect();
        assert!(
            deletes.len() <= 150,
            "tick {ticks} exceeded 150 delete cap: {}",
            deletes.len()
        );
        for c in &deletes {
            assert_eq!(c.ops.len(), 1, "each delete must be single-op: {c:?}");
            assert_eq!(c.preconditions.len(), 1, "each delete must be CAS-guarded: {c:?}");
        }
        total_delete_commits += deletes.len();
        if deletes.is_empty() {
            break;
        }
    }
    assert!(ticks >= 5, "620 orphans capped at <=150/tick must take >=5 ticks, took {ticks}");
    assert_eq!(total_delete_commits, 620, "expected all 620 orphans drained");
    for nid in &orphan_ids {
        assert!(
            st.node_get(nid).unwrap().is_none_or(|n| n.deleted),
            "orphan {nid} should have been drained"
        );
    }
    assert!(
        st.node_get(&mid_spawn_nid).unwrap().is_some_and(|n| !n.deleted),
        "freshly created mid-spawn state node must be spared during grace window"
    );
    for nid in &keep_ids {
        assert!(
            st.node_get(nid).unwrap().is_some_and(|n| !n.deleted),
            "non-orphan / protected node {nid} must survive backlog sweep"
        );
    }

    // Idle throttle backoff (>= 5m): subsequent ticks before +5m issue ZERO StoreRead::Nodes scans.
    let q_after_clean = nodes_queries.load(Ordering::SeqCst);
    for delta in [30_000, 120_000, 299_000] {
        clk.store(t_sweep + delta, Ordering::SeqCst);
        st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_sweep + delta })))
            .await
            .unwrap();
    }
    assert_eq!(
        nodes_queries.load(Ordering::SeqCst),
        q_after_clean,
        "steady-state cron.tick within 5m backoff must perform 0 StoreRead::Nodes scans"
    );

    // After >= 5m, backoff expires and the previously-fresh mid-spawn node (now past grace) is pruned.
    let t_after_backoff = t_sweep + 300_000;
    clk.store(t_after_backoff, Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_after_backoff })))
        .await
        .unwrap();
    assert!(
        st.node_get(&mid_spawn_nid).unwrap().is_none_or(|n| n.deleted),
        "absent-actor state node must be pruned once past grace window and 5m backoff"
    );

    // Full 500-row live non-orphan page must back off cleanly (no infinite tight-loop drain).
    let mut live_ops = Vec::with_capacity(500);
    for i in 0..500 {
        live_ops.push(CommitOp::PutNode {
            id: Some(format!("state:store:custom.live.{i:04}")),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({ "i": i }),
        });
    }
    for chunk in live_ops.chunks(100) {
        st.commit_as(&Caller::store(), &[], chunk).unwrap();
    }
    let t_sat = t_after_backoff + 600_000;
    clk.store(t_sat, Ordering::SeqCst);
    let q_before_sat = nodes_queries.load(Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_sat })))
        .await
        .unwrap();
    let q_after_sat = nodes_queries.load(Ordering::SeqCst);
    assert!(q_after_sat > q_before_sat, "saturated pass should have executed scan");
    clk.store(t_sat + 10_000, Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_sat + 10_000 })))
        .await
        .unwrap();
    assert_eq!(
        nodes_queries.load(Ordering::SeqCst),
        q_after_sat,
        "full 500-row live page with 0 orphans must back off instead of tight-looping"
    );

    let after_errs = st.hooks().expect("hooked store").after_errors();
    assert!(after_errs.is_empty(), "unexpected after_errors: {after_errs:?}");
}

#[tokio::test]
async fn retired_agent_prune_cas_race_preserves_concurrent_respawn_pending_wake_cursor_and_indexes()
{
    use impromptu_core::{Context, Func, Input, Output, Plugin};
    use impromptu_store::{format_state_node_id, EVENT_STORE_COMMIT_AFTER};
    use impromptu_swarm::attention_cap::{
        PendingWakeBucket, PendingWakeIndex, WakeProjectionIndex,
    };
    use impromptu_swarm::{DeliveredWake, WakeCursorState};
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct RespawnGate {
        armed: Arc<AtomicBool>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        tick_armed: Arc<AtomicBool>,
        tick_ran: Arc<Notify>,
    }
    impl Plugin for RespawnGate {
        fn name(&self) -> &str {
            "test_respawn_gate"
        }
        fn register(&self, ctx: &mut Context) -> Result<(), String> {
            let g1 = self.clone();
            ctx.func(
                Func::on("test_respawn_gate.pause", [EVENT_STORE_COMMIT_AFTER], move |inp: Input, _| {
                    let g = g1.clone();
                    async move {
                        let is_put = inp.event.payload.get("kind").and_then(Value::as_str)
                            == Some("node.put");
                        let target = inp.event.payload.get("target").and_then(Value::as_str);
                        if is_put
                            && target == Some("msg-respawn-wake")
                            && g.armed.swap(false, Ordering::SeqCst)
                        {
                            g.entered.notify_one();
                            g.release.notified().await;
                        }
                        Ok(Output::default())
                    }
                })
                .with_priority(-100),
            );
            let g2 = self.clone();
            ctx.func(
                Func::on("test_respawn_gate.after_tick", [EVENT_CRON_TICK], move |_, _| {
                    let g = g2.clone();
                    async move {
                        if g.tick_armed.swap(false, Ordering::SeqCst) {
                            g.tick_ran.notify_one();
                        }
                        Ok(Output::default())
                    }
                })
                .with_priority(100),
            );
            Ok(())
        }
    }

    let (st, clk) = clocked_store(true, 10_000, false);
    let gate = RespawnGate {
        armed: Arc::new(AtomicBool::new(false)),
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
        tick_armed: Arc::new(AtomicBool::new(false)),
        tick_ran: Arc::new(Notify::new()),
    };
    st.install_hook_plugin(&gate).unwrap();

    let t0 = clk.load(Ordering::SeqCst);
    register_agent(&st, "racer", &["worker"], &["ephemeral"]);
    let pending_nid =
        format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key("agent:racer")).unwrap();
    let wake_nid = delivered_wake_node_id("agent:racer");
    let cursor_nid =
        format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key("agent:racer")).unwrap();

    // Retire `racer`, then seed stale pre-respawn state rows + indexes at t0 so `cron.tick`
    // observes `racer` as retired and queues CAS deletes while a concurrent re-spawn + wake runs.
    assert!(mark_actor_retired_as(&st, Some(&human("admin")), "racer", Some("done")).unwrap());
    put_node(
        &st,
        &Caller::store(),
        &pending_nid,
        &["state"],
        json!(PendingWakeBucket {
            target: "agent:racer".into(),
            last_delivered_ms: t0,
            flush_at_ms: t0 + 600_000,
            items: Vec::new(),
        }),
    );
    put_node(
        &st,
        &Caller::store(),
        &wake_nid,
        &["state", TAG_SWARM_WAKE],
        json!(DeliveredWakeState {
            target: "agent:racer".into(),
            wakes: vec![DeliveredWake {
                node_id: "msg-stale".into(),
                thread_id: None,
                source_seq: 1,
                at_ms: t0,
                reason: Some("human_post".into()),
                human: Some(true),
                urgent: false,
                queued_at_ms: Some(t0),
            }],
        }),
    );
    put_node(
        &st,
        &Caller::store(),
        &cursor_nid,
        &["state"],
        json!(WakeCursorState { last_seq: 1, recent_keys: vec!["1:m:stale".into()] }),
    );
    put_node(
        &st,
        &Caller::store(),
        "state:store:swarm.attention.pending_index",
        &["state"],
        json!(PendingWakeIndex { targets: BTreeMap::from([("agent:racer".into(), t0 + 600_000)]) }),
    );
    put_node(
        &st,
        &Caller::store(),
        "state:store:swarm.attention.wake_index",
        &["state"],
        json!(WakeProjectionIndex { targets: BTreeSet::from(["agent:racer".into()]) }),
    );

    // Pause a human post in `.after` right before WakeRouter runs; run cron.tick while `racer` is
    // STILL retired so cron.tick reads stale versions V and queues CAS deletes behind the paused
    // after-batch; then respawn `racer` and update pending/cursor before releasing the post so
    // WakeRouter + AttentionCap advance wake + cursor + pending to V+1 ahead of the stale deletes.
    let bound = Duration::from_secs(10);
    gate.armed.store(true, Ordering::SeqCst);
    gate.tick_armed.store(true, Ordering::SeqCst);

    let st_post = st.clone();
    let post_task = tokio::spawn(async move {
        st_post
            .commit_async_as(
                &human("alice"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("msg-respawn-wake".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "fresh work @racer" }),
                }],
            )
            .await
    });
    tokio::time::timeout(bound, gate.entered.notified()).await.unwrap();

    let t_tick = t0 + 120_000;
    clk.store(t_tick, Ordering::SeqCst);
    let st_tick = st.clone();
    let tick_task = tokio::spawn(async move {
        st_tick
            .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_tick })))
            .await
    });
    tokio::time::timeout(bound, gate.tick_ran.notified()).await.unwrap();

    // Concurrent re-spawn + new pending item committed directly to backend while the after-worker
    // is paused so `WakeRouter` + `AttentionCap` see the respawned live actor ahead of the queued
    // stale `cron.tick` CAS deletes (avoiding waiting on the paused after-worker).
    st.backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:racer".into()),
                    tags: vec![
                        "actor".into(),
                        "agent".into(),
                        "role:worker".into(),
                        "handle:agent:racer".into(),
                    ],
                    owner: "human:admin".into(),
                    body: json!({
                        "handles": ["agent:racer", "role:worker"],
                        "meta": { "heartbeat_ms": t_tick },
                    }),
                },
                CommitOp::PutNode {
                    id: Some(pending_nid.clone()),
                    tags: vec!["state".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!(PendingWakeBucket {
                        target: "agent:racer".into(),
                        last_delivered_ms: t_tick,
                        flush_at_ms: t_tick + 600_000,
                        items: vec![json!({ "node_id": "msg-respawn-pending" })],
                    }),
                },
            ],
        )
        .unwrap();

    gate.release.notify_one();
    tokio::time::timeout(bound, post_task).await.unwrap().unwrap().unwrap();
    tokio::time::timeout(bound, tick_task).await.unwrap().unwrap().unwrap();

    // All 3 live rows + both index entries must survive the stale CAS deletes!
    let live_pending: PendingWakeBucket =
        serde_json::from_value(st.node_get(&pending_nid).unwrap().expect("pending kept").body)
            .unwrap();
    assert_eq!(live_pending.items.len(), 1);
    let live_wake: DeliveredWakeState =
        serde_json::from_value(st.node_get(&wake_nid).unwrap().expect("wake kept").body).unwrap();
    assert!(
        live_wake.wakes.iter().any(|w| w.node_id == "msg-respawn-wake"),
        "concurrent respawn human wake must survive stale delete: {live_wake:?}"
    );
    let live_cursor: WakeCursorState =
        serde_json::from_value(st.node_get(&cursor_nid).unwrap().expect("cursor kept").body)
            .unwrap();
    assert!(live_cursor.last_seq > 1, "concurrent respawn cursor must survive: {live_cursor:?}");
    let pidx: PendingWakeIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.pending_index").unwrap().unwrap().body,
    )
    .unwrap();
    assert!(pidx.targets.contains_key("agent:racer"), "pending_index must preserve agent:racer");
    let widx: WakeProjectionIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.wake_index").unwrap().unwrap().body,
    )
    .unwrap();
    assert!(widx.targets.contains("agent:racer"), "wake_index must preserve agent:racer");

    let after_errs = st.hooks().expect("hooked store").after_errors();
    assert!(after_errs.is_empty(), "benign CAS conflicts must record 0 after_errors: {after_errs:?}");
}

#[tokio::test]
async fn attention_cap_preserves_post_flush_cooldown_for_leading_edge_and_non_leading_edge() {
    use impromptu_store::format_state_node_id;
    use impromptu_swarm::attention_cap::{PendingWakeBucket, PendingWakeIndex};

    let pending_nid = |target: &str| {
        format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key(target)).unwrap()
    };
    let routine_wake = |target: &str, now_ms: i64, id: &str, seq: u64| {
        Event::new(
            EVENT_WAKE_DISPATCH,
            json!({
                "target": target,
                "actor_kind": "agent",
                "actor": "agent:sender",
                "reason": "mention",
                "urgent": false,
                "node_id": id,
                "source_seq": seq,
                "now_ms": now_ms,
            }),
        )
    };

    // 1. `deliver_leading_edge = true`, `window_ms = 30_000`.
    let (st, clk) = clocked_store(true, 30_000, true);
    let t0 = 1_700_000_000_000i64;
    clk.store(t0, Ordering::SeqCst);
    register_agent(&st, "sender", &["worker"], &[]);
    register_agent(&st, "w1", &["worker"], &[]);
    register_agent(&st, "w2", &["worker"], &[]);

    // Leading-edge wake at t0 delivers immediately for both w1 and w2.
    st.dispatch_store_event(routine_wake("agent:w1", t0, "m-w1-0", 1)).await.unwrap();
    st.dispatch_store_event(routine_wake("agent:w2", t0, "m-w2-0", 2)).await.unwrap();
    assert_eq!(
        wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w1").count(),
        1,
        "w1 leading-edge wake at t0 must deliver immediately"
    );
    assert_eq!(
        wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w2").count(),
        1,
        "w2 leading-edge wake at t0 must deliver immediately"
    );

    // Buffered wakes at t0 + 10_000 coalesce until t0 + 30_000.
    clk.store(t0 + 10_000, Ordering::SeqCst);
    st.dispatch_store_event(routine_wake("agent:w1", t0 + 10_000, "m-w1-1", 3)).await.unwrap();
    st.dispatch_store_event(routine_wake("agent:w2", t0 + 10_000, "m-w2-1", 4)).await.unwrap();
    assert_eq!(wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w1").count(), 1);
    assert_eq!(wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w2").count(), 1);

    // `cron.tick` flush at t0 + 30_000 delivers both buffered wakes, removes both from
    // `pending_index`, and retains the empty cooldown buckets with `last_delivered_ms = t0 + 30_000`.
    clk.store(t0 + 30_000, Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 + 30_000 })))
        .await
        .unwrap();
    assert_eq!(wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w1").count(), 2);
    assert_eq!(wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w2").count(), 2);
    let pidx: PendingWakeIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.pending_index").unwrap().unwrap().body,
    )
    .unwrap();
    assert!(!pidx.targets.contains_key("agent:w1"));
    assert!(!pidx.targets.contains_key("agent:w2"));
    for target in ["agent:w1", "agent:w2"] {
        let bucket: PendingWakeBucket = serde_json::from_value(
            st.node_get(&pending_nid(target))
                .unwrap()
                .unwrap_or_else(|| panic!("cooldown bucket for {target} must survive flush"))
                .body,
        )
        .unwrap();
        assert!(bucket.items.is_empty());
        assert_eq!(bucket.flush_at_ms, 0);
        assert_eq!(bucket.last_delivered_ms, t0 + 30_000);
    }

    // Routine wake for w1 at t0 + 31_000 must coalesce (NOT deliver immediately) with
    // `flush_at_ms == t0 + 60_000`.
    clk.store(t0 + 31_000, Ordering::SeqCst);
    st.dispatch_store_event(routine_wake("agent:w1", t0 + 31_000, "m-w1-2", 5)).await.unwrap();
    assert_eq!(
        wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w1").count(),
        2,
        "routine wake at t0 + 31_000 must coalesce inside post-flush cooldown"
    );
    let w1_bucket: PendingWakeBucket =
        serde_json::from_value(st.node_get(&pending_nid("agent:w1")).unwrap().unwrap().body)
            .unwrap();
    assert_eq!(w1_bucket.items.len(), 1);
    assert_eq!(w1_bucket.flush_at_ms, t0 + 60_000);

    // Routine wake for w2 at t0 + 60_000 (no intervening buffered wake) is outside cooldown and
    // delivers immediately.
    clk.store(t0 + 60_000, Ordering::SeqCst);
    st.dispatch_store_event(routine_wake("agent:w2", t0 + 60_000, "m-w2-2", 6)).await.unwrap();
    assert_eq!(
        wake_deliver_events(&st).iter().filter(|e| e.target == "agent:w2").count(),
        3,
        "routine wake at exact cooldown expiry t0 + 60_000 must deliver immediately"
    );

    // 2. `deliver_leading_edge = false`, `window_ms = 30_000`: post-flush wake at t0 + 31_000
    //    anchors `flush_at_ms == t0 + 60_000` (not `t0 + 61_000`).
    let (st_nole, clk_nole) = clocked_store(true, 30_000, false);
    clk_nole.store(t0, Ordering::SeqCst);
    register_agent(&st_nole, "sender", &["worker"], &[]);
    register_agent(&st_nole, "w3", &["worker"], &[]);

    st_nole.dispatch_store_event(routine_wake("agent:w3", t0, "m-w3-0", 1)).await.unwrap();
    assert_eq!(wake_deliver_events(&st_nole).len(), 0);
    clk_nole.store(t0 + 30_000, Ordering::SeqCst);
    st_nole
        .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 + 30_000 })))
        .await
        .unwrap();
    assert_eq!(wake_deliver_events(&st_nole).len(), 1);
    let pidx_nole: PendingWakeIndex = serde_json::from_value(
        st_nole.node_get("state:store:swarm.attention.pending_index").unwrap().unwrap().body,
    )
    .unwrap();
    assert!(!pidx_nole.targets.contains_key("agent:w3"));

    clk_nole.store(t0 + 31_000, Ordering::SeqCst);
    st_nole
        .dispatch_store_event(routine_wake("agent:w3", t0 + 31_000, "m-w3-1", 2))
        .await
        .unwrap();
    let w3_bucket: PendingWakeBucket =
        serde_json::from_value(st_nole.node_get(&pending_nid("agent:w3")).unwrap().unwrap().body)
            .unwrap();
    assert_eq!(
        w3_bucket.flush_at_ms,
        t0 + 60_000,
        "non-leading-edge wake inside post-flush cooldown must anchor flush_at_ms to last_delivered_ms + window_ms"
    );
    assert!(st.hooks().unwrap().after_errors().is_empty());
    assert!(st_nole.hooks().unwrap().after_errors().is_empty());
}

#[tokio::test]
async fn attention_cap_on_tick_deletes_immediately_outside_cooldown_and_preserves_in_window_empty_bucket()
{
    use impromptu_store::format_state_node_id;
    use impromptu_swarm::attention_cap::{PendingWakeBucket, PendingWakeIndex};
    use std::collections::BTreeMap;

    let pending_nid = |target: &str| {
        format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key(target)).unwrap()
    };
    let t0 = 1_700_000_000_000i64;

    // 1. `window_ms <= 0` (0 and negative): flushing a due non-empty bucket deletes `pkey` immediately.
    for win in [0i64, -1_000] {
        let (st, clk) = clocked_store(true, win, true);
        clk.store(t0, Ordering::SeqCst);
        register_agent(&st, "zero-win", &["worker"], &[]);
        put_node(
            &st,
            &Caller::store(),
            &pending_nid("agent:zero-win"),
            &["state"],
            json!(PendingWakeBucket {
                target: "agent:zero-win".into(),
                last_delivered_ms: t0,
                flush_at_ms: t0,
                items: vec![json!({
                    "target": "agent:zero-win",
                    "actor": "agent:sender",
                    "reason": "mention",
                    "node_id": "m-zero",
                    "source_seq": 1,
                })],
            }),
        );
        put_node(
            &st,
            &Caller::store(),
            "state:store:swarm.attention.pending_index",
            &["state"],
            json!(PendingWakeIndex { targets: BTreeMap::from([("agent:zero-win".into(), t0)]) }),
        );
        st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 })))
            .await
            .unwrap();
        assert_eq!(wake_deliver_events(&st).len(), 1);
        assert!(
            st.node_get(&pending_nid("agent:zero-win")).unwrap().is_none_or(|n| n.deleted),
            "window_ms={win} flush must delete pending row immediately"
        );
    }

    // 2. `window_ms = 30_000`, `items.is_empty()`:
    //    - expired (`now_ms == last_delivered_ms + window_ms`) -> deleted immediately;
    //    - `last_delivered_ms <= 0` -> deleted immediately;
    //    - strictly in-window (`now_ms < last_delivered_ms + window_ms`) -> kept with original
    //      `last_delivered_ms` and `flush_at_ms == 0`.
    let (st, clk) = clocked_store(true, 30_000, true);
    let t_tick = t0 + 30_000;
    clk.store(t_tick, Ordering::SeqCst);
    register_agent(&st, "empty-expired", &["worker"], &[]);
    register_agent(&st, "empty-zero-ts", &["worker"], &[]);
    register_agent(&st, "empty-in-win", &["worker"], &[]);

    for (target, last_ms) in [
        ("agent:empty-expired", t0),
        ("agent:empty-zero-ts", 0),
        ("agent:empty-in-win", t0 + 10_000),
    ] {
        put_node(
            &st,
            &Caller::store(),
            &pending_nid(target),
            &["state"],
            json!(PendingWakeBucket {
                target: target.into(),
                last_delivered_ms: last_ms,
                flush_at_ms: t_tick,
                items: Vec::new(),
            }),
        );
    }
    put_node(
        &st,
        &Caller::store(),
        "state:store:swarm.attention.pending_index",
        &["state"],
        json!(PendingWakeIndex {
            targets: BTreeMap::from([
                ("agent:empty-expired".into(), t_tick),
                ("agent:empty-zero-ts".into(), t_tick),
                ("agent:empty-in-win".into(), t_tick),
            ]),
        }),
    );

    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_tick })))
        .await
        .unwrap();

    assert!(
        st.node_get(&pending_nid("agent:empty-expired")).unwrap().is_none_or(|n| n.deleted),
        "expired empty due bucket must be deleted immediately on cron.tick"
    );
    assert!(
        st.node_get(&pending_nid("agent:empty-zero-ts")).unwrap().is_none_or(|n| n.deleted),
        "empty due bucket with last_delivered_ms <= 0 must be deleted immediately on cron.tick"
    );
    let kept: PendingWakeBucket = serde_json::from_value(
        st.node_get(&pending_nid("agent:empty-in-win"))
            .unwrap()
            .expect("in-window empty due bucket must be retained")
            .body,
    )
    .unwrap();
    assert!(kept.items.is_empty());
    assert_eq!(kept.flush_at_ms, 0);
    assert_eq!(
        kept.last_delivered_ms,
        t0 + 10_000,
        "flushing an already-empty in-window bucket must preserve its original last_delivered_ms"
    );
    let pidx: PendingWakeIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.pending_index").unwrap().unwrap().body,
    )
    .unwrap();
    assert!(pidx.targets.is_empty());
    assert!(st.hooks().unwrap().after_errors().is_empty());
}

#[tokio::test]
async fn attention_cap_backlog_sweep_reclaims_expired_empty_cooldowns_with_cap_preservation_and_cas_safety()
{
    use impromptu_core::{Context, Func, Input, Output, Plugin};
    use impromptu_store::{
        format_state_node_id, StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_APPLY,
    };
    use impromptu_swarm::attention_cap::{PendingWakeBucket, PendingWakeIndex};
    use std::collections::BTreeMap;
    use std::time::Duration;
    use tokio::sync::Notify;

    let pending_nid = |target: &str| {
        format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key(target)).unwrap()
    };
    let t0 = 1_700_000_000_000i64;

    // 1. Exact boundary, leading-edge + post-flush + offline cleanup, `handled_nids`, and full
    //    preserved-row matrix.
    let (st, clk) = clocked_store(true, 30_000, true);
    clk.store(t0, Ordering::SeqCst);
    for id in [
        "sender",
        "lead-edge",
        "post-flush",
        "off-expired",
        "exact-bound",
        "in-window",
        "buffered",
        "flush-pos",
        "last-zero",
        "malformed",
        "handled-now",
    ] {
        register_agent(&st, id, &["worker"], &[]);
    }
    mark_actor_offline(&st, "off-expired");

    // Leading-edge wake at t0 writes an empty cooldown row for `agent:lead-edge`.
    st.dispatch_store_event(Event::new(
        EVENT_WAKE_DISPATCH,
        json!({
            "target": "agent:lead-edge",
            "actor_kind": "agent",
            "actor": "agent:sender",
            "reason": "mention",
            "urgent": false,
            "node_id": "m-le-0",
            "source_seq": 1,
            "now_ms": t0,
        }),
    ))
    .await
    .unwrap();
    // Leading-edge + buffered wake for `agent:post-flush`, flushed at t0 + 30_000.
    st.dispatch_store_event(Event::new(
        EVENT_WAKE_DISPATCH,
        json!({
            "target": "agent:post-flush",
            "actor_kind": "agent",
            "actor": "agent:sender",
            "reason": "mention",
            "urgent": false,
            "node_id": "m-pf-0",
            "source_seq": 2,
            "now_ms": t0,
        }),
    ))
    .await
    .unwrap();
    st.dispatch_store_event(Event::new(
        EVENT_WAKE_DISPATCH,
        json!({
            "target": "agent:post-flush",
            "actor_kind": "agent",
            "actor": "agent:sender",
            "reason": "mention",
            "urgent": false,
            "node_id": "m-pf-1",
            "source_seq": 3,
            "now_ms": t0 + 5_000,
        }),
    ))
    .await
    .unwrap();

    // Tick at t0 + 30_000: flushes `agent:post-flush` (retaining cooldown with `last_delivered_ms =
    // t0 + 30_000`, skipped by sweep via `handled_nids`) AND sweeps `agent:lead-edge` at its exact
    // expiry boundary (`t0 + 30_000 >= t0 + 30_000`), so no idle backoff engages!
    clk.store(t0 + 30_000, Ordering::SeqCst);
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 + 30_000 })))
        .await
        .unwrap();
    assert!(
        st.node_get(&pending_nid("agent:lead-edge")).unwrap().is_none_or(|n| n.deleted),
        "expired leading-edge cooldown bucket must be swept at exact boundary"
    );
    assert!(
        st.node_get(&pending_nid("agent:post-flush")).unwrap().is_some_and(|n| !n.deleted),
        "just-flushed cooldown bucket must survive its flush tick"
    );

    // Seed matrix for sweep tick at `t_sweep = t0 + 60_000`.
    let t_sweep = t0 + 60_000;
    clk.store(t_sweep, Ordering::SeqCst);
    let seed_bucket = |target: &str, last_ms: i64, flush_ms: i64, items: Vec<Value>| {
        put_node(
            &st,
            &Caller::store(),
            &pending_nid(target),
            &["state"],
            json!(PendingWakeBucket {
                target: target.into(),
                last_delivered_ms: last_ms,
                flush_at_ms: flush_ms,
                items,
            }),
        );
    };
    seed_bucket("agent:off-expired", t0, 0, Vec::new());
    seed_bucket("agent:exact-bound", t_sweep - 30_000, 0, Vec::new());
    seed_bucket("agent:in-window", t_sweep - 29_999, 0, Vec::new());
    seed_bucket("agent:buffered", t0, 0, vec![json!({ "node_id": "m-buf" })]);
    seed_bucket("agent:flush-pos", t0, t_sweep + 10_000, Vec::new());
    seed_bucket("agent:last-zero", 0, 0, Vec::new());
    put_node(
        &st,
        &Caller::store(),
        &pending_nid("agent:malformed"),
        &["state"],
        json!({ "not_a_bucket": true }),
    );
    seed_bucket(
        "agent:handled-now",
        t0,
        t_sweep,
        vec![json!({
            "target": "agent:handled-now",
            "actor": "agent:sender",
            "reason": "mention",
            "node_id": "m-hn",
            "source_seq": 9,
        })],
    );
    put_node(
        &st,
        &Caller::store(),
        "state:store:swarm.attention.pending_index",
        &["state"],
        json!(PendingWakeIndex {
            targets: BTreeMap::from([("agent:handled-now".into(), t_sweep)]),
        }),
    );
    for non_agent in ["human:alice", "role:lead", "store"] {
        seed_bucket(non_agent, t0, 0, Vec::new());
    }
    let reserved_ids = [
        "state:store:swarm.attention.ideas.sample",
        "state:store:swarm.goal_sync.sample",
        "state:store:swarm.locks.index",
        "state:store:swarm.attention.pending.agent_nothex",
        "state:store:swarm.wake.cursor.agent_3alowercasehex",
    ];
    for nid in reserved_ids {
        put_node(&st, &Caller::store(), nid, &["state"], json!({ "keep": true }));
    }

    let outputs = st
        .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_sweep })))
        .await
        .unwrap();
    let delete_commits: Vec<StoreAfterCommit> = outputs
        .into_iter()
        .flat_map(|o| o.emit)
        .filter(|ev| ev.kind == EVENT_STORE_COMMIT_APPLY)
        .map(|ev| serde_json::from_value::<StoreAfterCommit>(ev.payload).unwrap())
        .filter(|c| c.ops.iter().any(|op| matches!(op, CommitOp::DeleteNode { .. })))
        .collect();
    assert_eq!(delete_commits.len(), 3, "expected exactly 3 expired cooldown deletes: {delete_commits:?}");
    for c in &delete_commits {
        assert_eq!(c.ops.len(), 1);
        assert!(matches!(c.preconditions.as_slice(), [Precondition::NodeVersion { .. }]));
    }
    for swept in ["agent:post-flush", "agent:off-expired", "agent:exact-bound"] {
        assert!(
            st.node_get(&pending_nid(swept)).unwrap().is_none_or(|n| n.deleted),
            "expired empty cooldown row for {swept} must be swept"
        );
    }
    for kept in [
        "agent:in-window",
        "agent:buffered",
        "agent:flush-pos",
        "agent:last-zero",
        "agent:malformed",
        "agent:handled-now",
        "human:alice",
        "role:lead",
        "store",
    ] {
        assert!(
            st.node_get(&pending_nid(kept)).unwrap().is_some_and(|n| !n.deleted),
            "pending row for {kept} must be preserved by backlog sweep"
        );
    }
    for nid in reserved_ids {
        assert!(
            st.node_get(nid).unwrap().is_some_and(|n| !n.deleted),
            "reserved state row {nid} must be preserved"
        );
    }
    let handled_after: PendingWakeBucket = serde_json::from_value(
        st.node_get(&pending_nid("agent:handled-now")).unwrap().unwrap().body,
    )
    .unwrap();
    assert_eq!(handled_after.last_delivered_ms, t_sweep);
    assert!(st.hooks().unwrap().after_errors().is_empty());

    // 2. Respects `BACKLOG_SWEEP_MAX_DELETES_PER_TICK` (150) across 180 live expired cooldown rows.
    let (st_cap, clk_cap) = clocked_store(true, 30_000, true);
    clk_cap.store(t0, Ordering::SeqCst);
    let mut cap_ops = Vec::with_capacity(360);
    let mut cap_nids = Vec::with_capacity(180);
    for i in 0..180 {
        let id = format!("cap-a-{i:03}");
        let target = format!("agent:{id}");
        let nid = pending_nid(&target);
        cap_nids.push(nid.clone());
        cap_ops.push(CommitOp::PutNode {
            id: Some(target.clone()),
            tags: vec!["actor".into(), "agent".into(), format!("handle:{target}")],
            owner: "human:admin".into(),
            body: json!({ "handles": [target.clone()], "meta": { "heartbeat_ms": t0 } }),
        });
        cap_ops.push(CommitOp::PutNode {
            id: Some(nid),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(PendingWakeBucket {
                target,
                last_delivered_ms: t0,
                flush_at_ms: 0,
                items: Vec::new(),
            }),
        });
    }
    for chunk in cap_ops.chunks(100) {
        st_cap.commit_as(&Caller::store(), &[], chunk).unwrap();
    }
    clk_cap.store(t0 + 30_000, Ordering::SeqCst);
    let tick1_out = st_cap
        .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 + 30_000 })))
        .await
        .unwrap();
    let tick1_deletes = tick1_out
        .into_iter()
        .flat_map(|o| o.emit)
        .filter(|ev| ev.kind == EVENT_STORE_COMMIT_APPLY)
        .map(|ev| serde_json::from_value::<StoreAfterCommit>(ev.payload).unwrap())
        .filter(|c| c.ops.iter().any(|op| matches!(op, CommitOp::DeleteNode { .. })))
        .count();
    assert_eq!(tick1_deletes, 150, "first sweep tick must cap expired cooldown deletes at 150");
    let remaining_after_1 = cap_nids
        .iter()
        .filter(|nid| st_cap.node_get(nid).unwrap().is_some_and(|n| !n.deleted))
        .count();
    assert_eq!(remaining_after_1, 30);

    let tick2_out = st_cap
        .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 + 30_000 })))
        .await
        .unwrap();
    let tick2_deletes = tick2_out
        .into_iter()
        .flat_map(|o| o.emit)
        .filter(|ev| ev.kind == EVENT_STORE_COMMIT_APPLY)
        .map(|ev| serde_json::from_value::<StoreAfterCommit>(ev.payload).unwrap())
        .filter(|c| c.ops.iter().any(|op| matches!(op, CommitOp::DeleteNode { .. })))
        .count();
    assert_eq!(tick2_deletes, 30, "second sweep tick must drain remaining 30 without backoff");
    assert!(cap_nids
        .iter()
        .all(|nid| st_cap.node_get(nid).unwrap().is_none_or(|n| n.deleted)));
    assert!(st_cap.hooks().unwrap().after_errors().is_empty());

    // 3. CAS safety: stale expired-cooldown sweep delete never clobbers a concurrent `on_wake`.
    #[derive(Clone)]
    struct WakeRaceGate {
        armed: Arc<AtomicBool>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        tick_armed: Arc<AtomicBool>,
        tick_ran: Arc<Notify>,
    }
    impl Plugin for WakeRaceGate {
        fn name(&self) -> &str {
            "test_cooldown_wake_race_gate"
        }
        fn register(&self, ctx: &mut Context) -> Result<(), String> {
            let g1 = self.clone();
            ctx.func(
                Func::on(
                    "test_cooldown_wake_race_gate.pause",
                    [EVENT_STORE_COMMIT_AFTER],
                    move |inp: Input, _| {
                        let g = g1.clone();
                        async move {
                            let is_put = inp.event.payload.get("kind").and_then(Value::as_str)
                                == Some("node.put");
                            let target = inp.event.payload.get("target").and_then(Value::as_str);
                            if is_put
                                && target == Some("msg-cooldown-race")
                                && g.armed.swap(false, Ordering::SeqCst)
                            {
                                g.entered.notify_one();
                                g.release.notified().await;
                            }
                            Ok(Output::default())
                        }
                    },
                )
                .with_priority(-100),
            );
            let g2 = self.clone();
            ctx.func(
                Func::on("test_cooldown_wake_race_gate.after_tick", [EVENT_CRON_TICK], move |_, _| {
                    let g = g2.clone();
                    async move {
                        if g.tick_armed.swap(false, Ordering::SeqCst) {
                            g.tick_ran.notify_one();
                        }
                        Ok(Output::default())
                    }
                })
                .with_priority(100),
            );
            Ok(())
        }
    }

    let (st_race, clk_race) = clocked_store(true, 30_000, false);
    let gate = WakeRaceGate {
        armed: Arc::new(AtomicBool::new(false)),
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
        tick_armed: Arc::new(AtomicBool::new(false)),
        tick_ran: Arc::new(Notify::new()),
    };
    st_race.install_hook_plugin(&gate).unwrap();
    clk_race.store(t0, Ordering::SeqCst);
    register_agent(&st_race, "sender", &["worker"], &[]);
    register_agent(&st_race, "wake-racer", &["worker"], &[]);
    let racer_nid = pending_nid("agent:wake-racer");
    put_node(
        &st_race,
        &Caller::store(),
        &racer_nid,
        &["state"],
        json!(PendingWakeBucket {
            target: "agent:wake-racer".into(),
            last_delivered_ms: t0,
            flush_at_ms: 0,
            items: Vec::new(),
        }),
    );

    let bound = Duration::from_secs(10);
    gate.armed.store(true, Ordering::SeqCst);
    gate.tick_armed.store(true, Ordering::SeqCst);
    let t_race = t0 + 30_000;
    clk_race.store(t_race, Ordering::SeqCst);

    let st_post = st_race.clone();
    let post_task = tokio::spawn(async move {
        st_post
            .commit_async_as(
                &agent("sender"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("msg-cooldown-race".into()),
                    tags: vec!["message".into()],
                    owner: "agent:sender".into(),
                    body: json!({ "body": "coalesce me @wake-racer" }),
                }],
            )
            .await
    });
    tokio::time::timeout(bound, gate.entered.notified()).await.unwrap();

    let st_tick = st_race.clone();
    let tick_task = tokio::spawn(async move {
        st_tick
            .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t_race })))
            .await
    });
    tokio::time::timeout(bound, gate.tick_ran.notified()).await.unwrap();

    gate.release.notify_one();
    tokio::time::timeout(bound, post_task).await.unwrap().unwrap().unwrap();
    tokio::time::timeout(bound, tick_task).await.unwrap().unwrap().unwrap();

    let survived: PendingWakeBucket = serde_json::from_value(
        st_race
            .node_get(&racer_nid)
            .unwrap()
            .expect("concurrent on_wake bucket must survive stale expired-cooldown CAS delete")
            .body,
    )
    .unwrap();
    assert_eq!(survived.items.len(), 1);
    assert_eq!(survived.items[0]["node_id"], json!("msg-cooldown-race"));
    assert!(
        survived.flush_at_ms > 0,
        "concurrent on_wake must schedule a non-zero flush_at_ms: {survived:?}"
    );
    assert!(
        st_race.hooks().unwrap().after_errors().is_empty(),
        "benign CAS conflict on concurrent on_wake must record 0 after_errors"
    );
}

#[test]
fn activity_phase_waiting_round_trips_and_projects_on_active_turn() {
    assert_eq!(ActivityPhase::Waiting.as_str(), "waiting");
    assert_eq!(ActivityPhase::parse("waiting"), Some(ActivityPhase::Waiting));
    assert_eq!(ActivityPhase::parse(" waiting "), Some(ActivityPhase::Waiting));
    assert_eq!(serde_json::to_value(ActivityPhase::Waiting).unwrap(), json!("waiting"));
    assert_eq!(
        serde_json::from_value::<ActivityPhase>(json!("waiting")).unwrap(),
        ActivityPhase::Waiting
    );
}
