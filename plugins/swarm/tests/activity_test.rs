//! Behavioral tests for live pre-LLM per-thread agent activity (`activity.rs` + `AttentionCap`
//! `swarm_wake` projection + `actors.rs` / `register_agent_spec` lifecycle cleanup).

use impromptu_core::Event;
use impromptu_store::{Caller, CommitOp, Handle, MemoryBackend, NodePutReq, Store, StoreEvent};
use impromptu_swarm::wake_router::EDGE_LEADS;
use impromptu_swarm::role_fork::META_FORK_ORIGIN_NODE;
use impromptu_swarm::{
    actor_get, actor_patch_meta, actor_upsert, collect_activity_snapshot, collect_thread_activity,
    configure_swarm_store, delivered_wake_node_id, format_fork_wake_prompt, mark_actor_offline,
    mark_actor_retired_as, now_epoch_ms, promote_turn_activity, promote_turn_thinking,
    record_fork_consumed_wake, record_turn_end, record_turn_start, record_turn_tool_call,
    register_agent_spec, ActivityPhase, ActorUpsertReq, AttentionCap, StoreAgentSpec,
    ThreadActivity, ThreadActivityOpts, WakeRouter, ACTIVE_TURN_META_KEYS,
    DEFAULT_PENDING_WAKE_TTL_MS, EDGE_WORKING_ON, EVENT_CRON_TICK, EVENT_WAKE_DELIVER,
    EVENT_WAKE_DISPATCH, EVENT_WORKER_ERROR, META_ACTIVE_NODE, META_ACTIVE_NODES,
    META_ACTIVE_PHASE, META_ACTIVE_SINCE_MS, META_ACTIVE_THREAD, META_ACTIVE_TOOL,
    META_ACTIVE_TURN, META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS, META_FORK_OF,
    META_FORK_ORIGIN_THREAD, TAG_SWARM_WAKE,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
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
        &human("admin"),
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
