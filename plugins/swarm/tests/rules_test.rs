//! Behavioral tests for all seven Store-scope coordination plugins in `impromptu_swarm`
//! (`ActorLiveness`, `TaskDag`, `PathLocks`, `ReviewGate`, `PoolCaps`, `WakeRouter`,
//! `AttentionCap`), the `Swarm` atomic plugin group, and `ActorBridge` (synchronous `spawn.before`
//! Actor pre-commit + HMAC-SHA256 `IMP_STORE_AUTH_TOKEN` minting + symmetric `human://`/`agent://`).

use impromptu_core::{Context, Event, EventQueue, Plugin};
use impromptu_store::{in_memory_store, verify_store_auth_token, Caller, CommitOp, Handle, NodePutReq, Store, DEFAULT_AUTH_SCOPE, STORE_AUTH_TOKEN_ENV};
use impromptu_swarm::{actor_get, actor_upsert, ActorUpsertReq, EDGE_KIND_BLOCKS, EDGE_KIND_DEPENDS_ON};
use impromptu_swarm::{
    idea_fingerprint, patterns_overlap, ActorBridge, ActorBridgeConfig, ActorLiveness,
    AgentSpawnArgs, AttentionCap, PathLocks, PoolCaps, ReviewGate, Spawn, SpawnConfig, PROC_SCHEME,
    Swarm, TaskDag, WakeRouter, EDGE_APPROVES, EDGE_ASSIGNED_TO, EDGE_REQUESTS_CHANGES,
    EDGE_REVIEW_BY, EDGE_SUBSCRIBES, EDGE_WORKING_ON, ENV_STORE_ADMIN_TOKEN, EVENT_CRON_TICK,
    EVENT_REVIEW_CHANGES_REQUESTED, EVENT_TASK_APPROVED, EVENT_TASK_UNBLOCKED,
    EVENT_TRACE_ACTOR_OFFLINE, EVENT_TRACE_LOCK_EXPIRED, EVENT_TRACE_LOCK_RELEASED,
    EVENT_TRACE_POOL_CAP_REACHED, EVENT_TRACE_WAKE_COALESCED, EVENT_WAKE_DELIVER,
    EVENT_WAKE_DISPATCH, STATUS_BLOCKED, STATUS_DONE, STATUS_IN_PROGRESS, STATUS_TODO,
    SWARM_STORE_GROUPS,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

fn hooked_store() -> Store {
    in_memory_store()
}

fn human(id: &str) -> Caller {
    Caller::new(format!("human:{id}"))
}

fn agent(id: &str) -> Caller {
    Caller::new(format!("agent:{id}"))
}

fn put_node(st: &Store, caller: &Caller, id: &str, tags: &[&str], body: Value) -> Result<(), String> {
    st.node_put(
        caller,
        NodePutReq {
            id: Some(id.into()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            body,
            expected_version: None,
        },
    )
    .map(|_| ())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actor_liveness_expires_stale_agents_releases_work_and_never_expires_humans() {
    let st = hooked_store();
    st.install_hook_plugin(&ActorLiveness::with_ttl_ms(5_000)).unwrap();

    // Seed stale agent, fresh agent, and ancient human, then dispatch `cron.tick` at `t0 + 10_000`.
    let t0 = impromptu_swarm::now_epoch_ms();
    actor_upsert(
        &st,
        &agent("stale_w"),
        ActorUpsertReq { id: Some("stale_w".into()), ..Default::default() },
    )
    .unwrap();
    put_node(&st, &agent("stale_w"), "task-orphan", &["task", STATUS_IN_PROGRESS], json!({})).unwrap();
    st.edge_put_kind(
        &agent("stale_w"),
        "agent:stale_w",
        &Handle::Node("task-orphan".into()),
        EDGE_WORKING_ON,
    )
    .unwrap();

    put_node(
        &st,
        &agent("fresh_w"),
        "agent:fresh_w",
        &["actor", "agent"],
        json!({"heartbeat_ms": t0 + 9_500, "meta": {"heartbeat_ms": t0 + 9_500}}),
    )
    .unwrap();

    actor_upsert(
        &st,
        &human("alice"),
        ActorUpsertReq { id: Some("human:alice".into()), ..Default::default() },
    )
    .unwrap();
    // Human without any heartbeat field at all must also stay online forever.
    put_node(&st, &human("alice"), "human:alice", &["actor", "human"], json!({})).unwrap();

    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": t0 + 10_000})))
        .await
        .unwrap();

    let stale = actor_get(&st, "stale_w").unwrap().unwrap();
    assert!(stale.offline, "stale agent must be marked offline: {stale:?}");
    assert!(
        st.edge_list_by_kind(Some("agent:stale_w"), None, Some(EDGE_WORKING_ON))
            .unwrap()
            .is_empty(),
        "orphaned working_on edge must be released"
    );
    assert!(
        !actor_get(&st, "fresh_w").unwrap().unwrap().offline,
        "fresh agent must remain online"
    );
    assert!(
        !actor_get(&st, "human:alice").unwrap().unwrap().offline,
        "human actor with old heartbeat must NEVER be marked offline"
    );
    assert!(
        !actor_get(&st, "human:alice").unwrap().unwrap().offline,
        "human actor without heartbeat must NEVER be marked offline"
    );
    let evs = st.events_since(0, None).unwrap();
    assert!(
        evs.iter().any(|e| e.kind == EVENT_TRACE_ACTOR_OFFLINE),
        "expected {EVENT_TRACE_ACTOR_OFFLINE} in {evs:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_dag_vetoes_cycles_and_incomplete_prereqs_and_auto_unblocks_diamond() {
    let st = hooked_store();
    st.install_hook_plugin(&TaskDag::default()).unwrap();
    let lead = agent("lead");

    for id in ["t-a", "t-b", "t-c", "t-join"] {
        put_node(&st, &lead, id, &["task", STATUS_TODO], json!({"title": id})).unwrap();
    }
    put_node(&st, &lead, "t-join", &["task", STATUS_BLOCKED], json!({"title": "join"})).unwrap();

    // 1. Self-loop and 3-node cycle (`t-a <- t-b <- t-c <- t-a`, mixing `depends_on` & `blocks`).
    assert!(
        st.edge_put_kind(&lead, "t-a", &Handle::Node("t-a".into()), EDGE_KIND_DEPENDS_ON).is_err(),
        "self-dependency must be vetoed"
    );
    st.edge_put_kind(&lead, "t-b", &Handle::Node("t-a".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    st.edge_put_kind(&lead, "t-c", &Handle::Node("t-b".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    let cyc = st
        .edge_put_kind(&lead, "t-a", &Handle::Node("t-c".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap_err();
    assert!(cyc.to_ascii_lowercase().contains("cycle"), "{cyc}");
    let cyc_blocks = st
        .edge_put_kind(&lead, "t-c", &Handle::Node("t-a".into()), EDGE_KIND_BLOCKS)
        .unwrap_err();
    assert!(cyc_blocks.to_ascii_lowercase().contains("cycle"), "{cyc_blocks}");

    // 2. Moving `t-b` to `status:in_progress` while `t-a` is still `status:todo` is vetoed.
    let pre_err = st
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::RemoveTags { id: "t-b".into(), tags: vec![STATUS_TODO.into()], actor: lead.principal.clone() },
                CommitOp::AddTags { id: "t-b".into(), tags: vec![STATUS_IN_PROGRESS.into()], actor: lead.principal.clone() },
            ],
        )
        .unwrap_err()
        .to_string();
    assert!(pre_err.contains("t-a"), "expected blocker t-a in veto: {pre_err}");

    // 3. Diamond `t-join` depends on both `t-b` and `t-c`; completing only `t-a` and `t-b`
    //    must keep `t-join` blocked until `t-c` also hits `status:done`.
    st.edge_put_kind(&lead, "t-join", &Handle::Node("t-b".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    st.edge_put_kind(&lead, "t-join", &Handle::Node("t-c".into()), EDGE_KIND_DEPENDS_ON).unwrap();

    let mark_done = |id: &str, cur: &str| {
        st.commit_as(
            &lead,
            &[],
            &[
                CommitOp::RemoveTags { id: id.into(), tags: vec![cur.into()], actor: lead.principal.clone() },
                CommitOp::AddTags { id: id.into(), tags: vec![STATUS_DONE.into()], actor: lead.principal.clone() },
            ],
        )
        .unwrap();
    };
    mark_done("t-a", STATUS_TODO);
    // Now `t-b` may transition to `status:in_progress`, then `status:done`.
    st.commit_as(
        &lead,
        &[],
        &[
            CommitOp::RemoveTags { id: "t-b".into(), tags: vec![STATUS_TODO.into()], actor: lead.principal.clone() },
            CommitOp::AddTags { id: "t-b".into(), tags: vec![STATUS_IN_PROGRESS.into()], actor: lead.principal.clone() },
        ],
    )
    .unwrap();
    mark_done("t-b", STATUS_IN_PROGRESS);
    assert!(
        st.node_get("t-join").unwrap().unwrap().has_tag(STATUS_BLOCKED),
        "t-join must remain blocked while t-c is todo"
    );

    mark_done("t-c", STATUS_TODO);
    let join = st.node_get("t-join").unwrap().unwrap();
    assert!(
        !join.has_tag(STATUS_BLOCKED) && join.has_tag(STATUS_TODO),
        "t-join must auto-unblock to status:todo once all prereqs are done: {:?}",
        join.tags
    );
    let evs = st.events_since(0, None).unwrap();
    assert!(
        evs.iter().any(|e| e.kind == EVENT_TASK_UNBLOCKED),
        "expected {EVENT_TASK_UNBLOCKED} in {evs:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn path_locks_arbitrates_globs_releases_on_done_and_expires_on_tick() {
    assert!(patterns_overlap("plugins/swarm/**", "plugins/swarm/src/lib.rs"));
    assert!(patterns_overlap("core/src", "core/src/lib.rs"));
    assert!(!patterns_overlap("plugins/swarm/**", "plugins/tape/src/lib.rs"));

    let st = hooked_store();
    st.install_hook_plugin(&PathLocks { enabled: true, default_ttl_ms: 5_000 }).unwrap();
    let w1 = agent("w1");
    let w2 = agent("w2");

    put_node(&st, &w1, "t1", &["task", STATUS_IN_PROGRESS], json!({})).unwrap();
    put_node(
        &st,
        &w1,
        "lock:swarm",
        &["lock"],
        json!({"paths": ["plugins/swarm/**"], "mode": "exclusive", "task_id": "t1"}),
    )
    .unwrap();
    st.edge_put_kind(&w1, "agent:w1", &Handle::Node("lock:swarm".into()), "claims").unwrap();

    // Overlapping exclusive AND shared claims by w2 must be vetoed; disjoint claim succeeds.
    put_node(
        &st,
        &w2,
        "lock:overlap",
        &["lock"],
        json!({"paths": ["plugins/swarm/src/spawn.rs"], "mode": "shared"}),
    )
    .unwrap();
    let conflict = st
        .edge_put_kind(&w2, "agent:w2", &Handle::Node("lock:overlap".into()), "claims")
        .unwrap_err();
    assert!(conflict.contains("plugins/swarm"), "{conflict}");

    put_node(
        &st,
        &w2,
        "lock:docs",
        &["lock"],
        json!({"paths": ["docs/**"], "mode": "shared", "ttl_ms": 1_000}),
    )
    .unwrap();
    st.edge_put_kind(&w2, "agent:w2", &Handle::Node("lock:docs".into()), "claims").unwrap();
    // Shared/shared overlap by w1 is permitted!
    put_node(
        &st,
        &w1,
        "lock:docs-read",
        &["lock"],
        json!({"paths": ["docs/guide.md"], "mode": "shared", "ttl_ms": 1_000}),
    )
    .unwrap();
    st.edge_put_kind(&w1, "agent:w1", &Handle::Node("lock:docs-read".into()), "claims").unwrap();

    // Completing task `t1` auto-releases `lock:swarm` so `w2` can now claim `lock:overlap`.
    st.commit_as(
        &w1,
        &[],
        &[
            CommitOp::RemoveTags { id: "t1".into(), tags: vec![STATUS_IN_PROGRESS.into()], actor: w1.principal.clone() },
            CommitOp::AddTags { id: "t1".into(), tags: vec![STATUS_DONE.into()], actor: w1.principal.clone() },
        ],
    )
    .unwrap();
    st.edge_put_kind(&w2, "agent:w2", &Handle::Node("lock:overlap".into()), "claims").unwrap();

    // Advancing cron.tick past TTL expires `lock:docs` / `lock:docs-read` and allows exclusive claim.
    let future_ms = impromptu_swarm::now_epoch_ms() + 60_000;
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": future_ms})))
        .await
        .unwrap();
    put_node(
        &st,
        &w1,
        "lock:docs-excl",
        &["lock"],
        json!({"paths": ["docs/**"], "mode": "exclusive"}),
    )
    .unwrap();
    st.edge_put_kind(&w1, "agent:w1", &Handle::Node("lock:docs-excl".into()), "claims").unwrap();

    let evs = st.events_since(0, None).unwrap();
    assert!(evs.iter().any(|e| e.kind == EVENT_TRACE_LOCK_RELEASED), "{evs:?}");
    assert!(evs.iter().any(|e| e.kind == EVENT_TRACE_LOCK_EXPIRED), "{evs:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_gate_vetoes_owner_and_implementer_self_approve_and_drives_quorum_transitions() {
    let st = hooked_store();
    st.install_hook_plugin(&ReviewGate::default()).unwrap();

    let owner = agent("lead");
    let worker = agent("impl1");
    let rev_agent = agent("reviewer1");
    let rev_human = human("alice");

    put_node(
        &st,
        &owner,
        "task-42",
        &["task", "status:in_review"],
        json!({"title": "ship feature", "required_approvals": 2}),
    )
    .unwrap();
    st.edge_put_kind(&owner, "task-42", &Handle::Agent("impl1".into()), EDGE_ASSIGNED_TO).unwrap();
    st.edge_put_kind(&worker, "agent:impl1", &Handle::Node("task-42".into()), EDGE_WORKING_ON)
        .unwrap();
    st.edge_put_kind(&owner, "task-42", &Handle::Agent("reviewer1".into()), EDGE_REVIEW_BY).unwrap();
    st.edge_put_kind(&owner, "task-42", &Handle::Human("alice".into()), EDGE_REVIEW_BY).unwrap();

    // 1. Both owner AND implementer self-approve are vetoed!
    assert!(
        st.edge_put_kind(&owner, "agent:lead", &Handle::Node("task-42".into()), EDGE_APPROVES)
            .is_err(),
        "owner self-approve must be vetoed"
    );
    assert!(
        st.edge_put_kind(&worker, "agent:impl1", &Handle::Node("task-42".into()), EDGE_APPROVES)
            .is_err(),
        "implementer self-approve must be vetoed"
    );

    // 2. Direct jump to `status:approved` or `status:done` with 0/2 approvals is vetoed!
    for forbidden in ["status:approved", STATUS_DONE] {
        assert!(
            st.commit_as(
                &owner,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "task-42".into(),
                        tags: vec!["status:in_review".into()],
                        actor: owner.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "task-42".into(),
                        tags: vec![forbidden.into()],
                        actor: owner.principal.clone(),
                    },
                ],
            )
            .is_err(),
            "jump to {forbidden} below quorum must be vetoed"
        );
    }

    // 3. `requests_changes` bounces `status:in_review -> status:in_progress` and emits event.
    st.edge_put_kind(
        &rev_agent,
        "agent:reviewer1",
        &Handle::Node("task-42".into()),
        EDGE_REQUESTS_CHANGES,
    )
    .unwrap();
    assert!(st.node_get("task-42").unwrap().unwrap().has_tag(STATUS_IN_PROGRESS));
    assert!(
        st.events_since(0, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == EVENT_REVIEW_CHANGES_REQUESTED)
    );

    // 4. Move back to `status:in_review`; human approves (1/2) + agent clears changes & approves (2/2)
    //    -> automatically transitions `status:in_review -> status:approved` + emits `task.approved`!
    st.commit_as(
        &owner,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "task-42".into(),
                tags: vec![STATUS_IN_PROGRESS.into()],
                actor: owner.principal.clone(),
            },
            CommitOp::AddTags {
                id: "task-42".into(),
                tags: vec!["status:in_review".into()],
                actor: owner.principal.clone(),
            },
        ],
    )
    .unwrap();
    st.edge_put_kind(&rev_human, "human:alice", &Handle::Node("task-42".into()), EDGE_APPROVES)
        .unwrap();
    // Still blocked while `requests_changes` stands and only 1/2 approvals exist.
    assert!(st.node_get("task-42").unwrap().unwrap().has_tag("status:in_review"));

    st.commit_as(
        &rev_agent,
        &[],
        &[
            CommitOp::DeleteEdge {
                src: "agent:reviewer1".into(),
                dst: Handle::Node("task-42".into()),
                kind: Some(EDGE_REQUESTS_CHANGES.into()),
                actor: rev_agent.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "agent:reviewer1".into(),
                dst: Handle::Node("task-42".into()),
                kind: Some(EDGE_APPROVES.into()),
                actor: rev_agent.principal.clone(),
            },
        ],
    )
    .unwrap();
    let approved = st.node_get("task-42").unwrap().unwrap();
    assert!(approved.has_tag("status:approved"), "tags={:?}", approved.tags);
    assert!(st.events_since(0, None).unwrap().iter().any(|e| e.kind == EVENT_TASK_APPROVED));

    // Now transitioning `status:approved -> status:done` succeeds!
    st.commit_as(
        &owner,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "task-42".into(),
                tags: vec!["status:approved".into()],
                actor: owner.principal.clone(),
            },
            CommitOp::AddTags {
                id: "task-42".into(),
                tags: vec![STATUS_DONE.into()],
                actor: owner.principal.clone(),
            },
        ],
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_caps_and_actor_bridge_veto_spawn_before_launch_and_mint_scoped_hmac() {
    let dir = tempfile::tempdir().unwrap();
    let st = in_memory_store();
    let mut caps = BTreeMap::new();
    caps.insert("pool:gpu".into(), 1);
    st.install_hook_plugin(&PoolCaps {
        enabled: true,
        caps,
        count_actors: true,
        count_tasks: true,
    })
    .unwrap();

    // Child script writes its env and args to `<principal>.ran` (proves w2 NEVER launches when vetoed!).
    let marker_dir = dir.path().join("markers");
    std::fs::create_dir_all(&marker_dir).unwrap();
    let child_bin = dir.path().join("child.sh");
    let script = format!(
        "#!/usr/bin/env sh\nset -eu\np=\"\"; prev=\"\"\nfor a in \"$@\"; do\n  [ \"$prev\" = \"--principal\" ] && p=\"$a\"\n  prev=\"$a\"\ndone\nprintf 'token=%s\\nadmin=%s\\nargs=%s\\n' \"${{{tok}:-}}\" \"${{{adm}:-}}\" \"$*\" > \"{md}/$p.ran\"\nsleep 10 &\nwp=$!\ntrap 'kill $wp 2>/dev/null || true; exit 0' TERM INT\nwait $wp\n",
        tok = STORE_AUTH_TOKEN_ENV,
        adm = ENV_STORE_ADMIN_TOKEN,
        md = marker_dir.display(),
    );
    std::fs::write(&child_bin, script.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&child_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let secret = [0x42u8; 32];
    let human_q = EventQueue::default();
    let mut ctx = Context::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: PROC_SCHEME.into(),
        imp_binary: child_bin,
        state_dir: Some(dir.path().join("state")),
        stop_grace: Duration::from_millis(200),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store: st.clone(),
        extra_stores: Vec::new(),
        spawn: handle.clone(),
        default_model: Some("tier/pro".into()),
        config_path: None,
        store_socket: None,
        store_secret: Some(secret.to_vec()),
        auth_scope: Some(DEFAULT_AUTH_SCOPE.into()),
        human_sink: Some(human_q.clone()),
        poll_control_events: false,
    });
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    handle.sync_context(&ctx);

    // 1. Spawn `gpu1` (1/1 in `pool:gpu`) -> succeeds and receives valid HMAC token in env only.
    handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("gpu1".into()),
            role: Some("worker".into()),
            tags: Some(vec!["pool:gpu".into()]),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

    let start = std::time::Instant::now();
    while !marker_dir.join("gpu1.ran").exists() && start.elapsed() < Duration::from_secs(3) {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let ran = std::fs::read_to_string(marker_dir.join("gpu1.ran")).unwrap();
    let tok = ran
        .lines()
        .find_map(|l| l.strip_prefix("token="))
        .expect("token line");
    assert!(!tok.is_empty(), "expected minted HMAC token in child env: {ran}");
    let verified = verify_store_auth_token(&secret, Some(DEFAULT_AUTH_SCOPE), tok).unwrap();
    assert_eq!(verified, "agent:gpu1");
    assert!(
        verify_store_auth_token(&secret, Some("other-scope"), tok).is_err(),
        "token must be bound to auth scope"
    );
    assert!(ran.contains("admin=\n"), "admin secret must never reach child: {ran}");
    let argv_line = ran.lines().find(|l| l.starts_with("args=")).unwrap();
    assert!(!argv_line.contains(tok), "auth token MUST NEVER appear in argv: {argv_line}");

    // 2. Spawn `gpu2` (2/1 in `pool:gpu`) -> vetoed synchronously in `spawn.before` BEFORE OS exec!
    let veto = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("gpu2".into()),
            role: Some("worker".into()),
            tags: Some(vec!["pool:gpu".into()]),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(veto.contains("pool:gpu"), "expected pool:gpu cap veto, got: {veto}");
    assert!(
        !marker_dir.join("gpu2.ran").exists(),
        "gpu2 binary must NEVER execute when pre-commit is vetoed"
    );
    let _ = EVENT_TRACE_POOL_CAP_REACHED;

    // 3. Stopping `gpu1` releases the `pool:gpu` slot so `gpu2` can now launch!
    handle
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: "gpu1".into(),
            delete: Some(false),
            reason: Some("free slot".into()),
        })
        .await
        .unwrap();
    handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("gpu2".into()),
            role: Some("worker".into()),
            tags: Some(vec!["pool:gpu".into()]),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

    // 4. Symmetric `human://alice` EmitRouter delivery routes directly to human sink & Store.
    actor_upsert(
        &st,
        &human("alice"),
        ActorUpsertReq { id: Some("human:alice".into()), ..Default::default() },
    )
    .unwrap();
    ctx.emit(Event::new("decision.needed", json!({"text": "ship wave 3?"})), Some(&["human://alice"]))
        .await
        .unwrap();
    let delivered = human_q.try_pop().expect("human://alice event delivered to human_sink");
    assert_eq!(delivered.kind, "decision.needed");

    handle.shutdown_all().await;
    let _ = Path::new("");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wake_router_and_attention_cap_symmetric_delivery_coalescing_and_idea_dedup() {
    assert_eq!(
        idea_fingerprint(&json!({"title": "Add  retry   backoff!!"})),
        idea_fingerprint(&json!({"title": "add retry backoff"}))
    );

    let st = hooked_store();
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap {
        enabled: true,
        window_ms: 10_000,
        max_open_ideas_per_scope: 2,
        deliver_leading_edge: false,
    })
    .unwrap();

    // Register human + 2 agents (one opted out of thread `th-1`).
    actor_upsert(
        &st,
        &human("alice"),
        ActorUpsertReq { id: Some("human:alice".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &st,
        &agent("w1"),
        ActorUpsertReq { id: Some("w1".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &st,
        &human("alice"),
        ActorUpsertReq {
            id: Some("w2".into()),
            handles: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Open `idea` fingerprint dedup + per-scope ceiling (max 2 in scope `impromptu`).
    put_node(
        &st,
        &agent("w1"),
        "idea-1",
        &["idea", "scope:impromptu"],
        json!({"title": "Cache plugin manifests on boot"}),
    )
    .unwrap();
    let dup = put_node(
        &st,
        &agent("w2"),
        "idea-dup",
        &["idea", "scope:impromptu"],
        json!({"title": "  cache PLUGIN manifests on boot! "}),
    )
    .unwrap_err();
    assert!(dup.to_ascii_lowercase().contains("duplicate"), "{dup}");

    put_node(
        &st,
        &agent("w2"),
        "idea-2",
        &["idea", "scope:impromptu"],
        json!({"title": "Add parallel workspace verifier"}),
    )
    .unwrap();
    let cap_err = put_node(
        &st,
        &agent("w1"),
        "idea-3",
        &["idea", "scope:impromptu"],
        json!({"title": "Third open idea exceeds cap"}),
    )
    .unwrap_err();
    assert!(cap_err.contains("2"), "{cap_err}");

    // Different scope is unaffected; closing `idea-1` frees a slot in `scope:impromptu`.
    put_node(
        &st,
        &agent("w1"),
        "idea-other",
        &["idea", "scope:ui"],
        json!({"title": "Third open idea exceeds cap"}),
    )
    .unwrap();
    st.commit_as(
        &agent("w1"),
        &[],
        &[CommitOp::AddTags {
            id: "idea-1".into(),
            tags: vec![STATUS_DONE.into()],
            actor: "agent:w1".into(),
        }],
    )
    .unwrap();
    put_node(
        &st,
        &agent("w1"),
        "idea-3",
        &["idea", "scope:impromptu"],
        json!({"title": "Third open idea now fits"}),
    )
    .unwrap();

    // 2. Urgent / decision mention to `@alice` passes AttentionCap IMMEDIATELY as `wake.deliver`
    //    (symmetric human target `human:alice`), while self-mention (`@w1` by `agent:w1`) is suppressed.
    let seq_before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w1"),
        "msg-urgent",
        &["message", "priority:p0"],
        json!({"text": "Urgent [blocker] for @alice and self @w1", "needs_decision": true}),
    )
    .unwrap();
    let urgent_evs = st.events_since(seq_before, None).unwrap();
    assert!(
        urgent_evs
            .iter()
            .any(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "human:alice"),
        "expected immediate wake.deliver for human:alice, got {urgent_evs:?}"
    );
    assert!(
        !urgent_evs
            .iter()
            .any(|e| e.kind == EVENT_WAKE_DISPATCH && e.target == "agent:w1"),
        "self-mention must be suppressed: {urgent_evs:?}"
    );

    // 3. Burst of 3 non-urgent mentions to `@role:reviewer` (`agent:w2`) + subscribed human
    //    coalesces inside the 10s window and flushes as ONE `wake.deliver` + `trace.wake_coalesced` on `cron.tick`!
    st.edge_put_kind(&human("alice"), "human:alice", &Handle::Node("th-1".into()), EDGE_SUBSCRIBES)
        .unwrap();
    let seq_burst = st.head_seq().unwrap();
    for i in 1..=3 {
        put_node(
            &st,
            &agent("w1"),
            &format!("msg-b{i}"),
            &["message"],
            json!({"text": format!("ping {i} for @role:reviewer"), "thread_id": "th-1"}),
        )
        .unwrap();
    }
    let mid = st.events_since(seq_burst, None).unwrap();
    assert_eq!(
        mid.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").count(),
        0,
        "non-urgent burst should be held in window when deliver_leading_edge=false: {mid:?}"
    );

    let flush_ms = impromptu_swarm::now_epoch_ms() + 30_000;
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": flush_ms})))
        .await
        .unwrap();
    let post = st.events_since(seq_burst, None).unwrap();
    let w2_delivers: Vec<_> = post
        .iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2")
        .collect();
    assert_eq!(w2_delivers.len(), 1, "expected 1 coalesced wake.deliver, got {w2_delivers:?}");
    assert!(
        post.iter().any(|e| e.kind == EVENT_TRACE_WAKE_COALESCED),
        "expected {EVENT_TRACE_WAKE_COALESCED} in {post:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swarm_bundle_atomic_disable_and_strict_config_and_zero_banned_names() {
    assert_eq!(SWARM_STORE_GROUPS.len(), 10);
    assert!(
        Swarm::from_config_value(&json!({"unknown_group": {}})).is_err(),
        "Swarm must reject unknown config fields"
    );

    // Disabling `task_dag` atomically skips only `TaskDag` while keeping `ReviewGate` active.
    let st = hooked_store();
    let swarm = Swarm {
        disabled: vec!["task_dag".into()],
        ..Swarm::default()
    };
    assert_eq!(swarm.name(), "swarm");
    st.install_hook_plugin(&swarm).unwrap();

    let lead = agent("lead");
    put_node(&st, &lead, "pre", &["task", STATUS_TODO], json!({})).unwrap();
    put_node(&st, &lead, "x", &["task", STATUS_TODO], json!({"required_approvals": 1})).unwrap();
    st.edge_put_kind(&lead, "x", &Handle::Node("pre".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    // `task_dag` disabled -> `x` may enter `status:in_progress` with incomplete `pre`;
    // `review_gate` still active -> `lead` self-approve on `x` is still vetoed!
    st.commit_as(
        &lead,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "x".into(),
                tags: vec![STATUS_TODO.into()],
                actor: lead.principal.clone(),
            },
            CommitOp::AddTags {
                id: "x".into(),
                tags: vec![STATUS_IN_PROGRESS.into()],
                actor: lead.principal.clone(),
            },
        ],
    )
    .unwrap();
    assert!(
        st.edge_put_kind(&lead, "agent:lead", &Handle::Node("x".into()), EDGE_APPROVES).is_err()
    );
}

#[test]
fn review_gate_and_path_locks_block_verdict_forgery_atomic_strip_and_lease_theft() {
    let st = in_memory_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    let w1 = agent("w1");
    let w2 = agent("w2");
    let rev = agent("rev");

    put_node(&st, &w1, "t-sec", &["task", "status:in_review"], json!({"required_approvals": 1}))
        .unwrap();
    st.edge_put_kind(&w2, "agent:w2", &Handle::Node("t-sec".into()), EDGE_WORKING_ON).unwrap();

    // 1. Forged `approves` edge (caller `w1` != src `agent:rev`) is vetoed.
    let forge = st
        .edge_put_kind(&w1, "agent:rev", &Handle::Node("t-sec".into()), EDGE_APPROVES)
        .unwrap_err();
    assert!(
        forge.contains("forgery forbidden") || forge.contains("requires src == caller"),
        "{forge}"
    );

    // 2. Atomic `[DeleteEdge(working_on), PutEdge(approves)]` self-approve by implementer is vetoed.
    let atomic_self = st
        .commit_as(
            &w2,
            &[],
            &[
                CommitOp::DeleteEdge {
                    src: "agent:w2".into(),
                    dst: Handle::Node("t-sec".into()),
                    kind: Some(EDGE_WORKING_ON.into()),
                    actor: w2.principal.clone(),
                },
                CommitOp::PutEdge {
                    src: "agent:w2".into(),
                    dst: Handle::Node("t-sec".into()),
                    kind: Some(EDGE_APPROVES.into()),
                    actor: w2.principal.clone(),
                },
            ],
        )
        .unwrap_err();
    assert!(atomic_self.to_string().contains("self-approval forbidden"), "{atomic_self}");

    // 3. Same-batch strip of `required_approvals: 1 -> 0` on entering `status:done` is vetoed.
    let strip_req =
        put_node(&st, &w1, "t-sec", &["task", STATUS_DONE], json!({"required_approvals": 0}))
            .unwrap_err();
    assert!(strip_req.contains("0/1 required approvals"), "{strip_req}");

    // 4. Reviewer records `requests_changes`; owner cannot retract reviewer's verdict edge.
    st.edge_put_kind(&rev, "agent:rev", &Handle::Node("t-sec".into()), EDGE_REQUESTS_CHANGES)
        .unwrap();
    let retract = st
        .edge_delete_kind(&w1, "agent:rev", &Handle::Node("t-sec".into()), EDGE_REQUESTS_CHANGES)
        .unwrap_err();
    assert!(
        retract.contains("forgery forbidden") || retract.contains("requires src == caller"),
        "{retract}"
    );

    // 5. Path lock lease theft (`w2` deleting `w1`'s `claims` edge or lock node) is vetoed.
    put_node(&st, &w1, "lock:sec", &["lock"], json!({"paths": ["core/**"], "mode": "exclusive"}))
        .unwrap();
    st.edge_put_kind(&w1, "agent:w1", &Handle::Node("lock:sec".into()), "claims").unwrap();
    assert!(
        st.edge_delete_kind(&w2, "agent:w1", &Handle::Node("lock:sec".into()), "claims").is_err()
    );
    assert!(
        st.commit_as(
            &w2,
            &[],
            &[CommitOp::DeleteNode { id: "lock:sec".into(), actor: w2.principal.clone() }],
        )
        .is_err()
    );
}

#[tokio::test]
async fn r1_p0_supervisor_control_events_reject_unprivileged_workers_at_both_layers() {
    use impromptu_store::{CommitError, StoreEvent};

    let st = hooked_store();
    let w1 = Caller::new("agent:w1");
    let lead = Caller::new("agent:lead");
    let human = Caller::new("human:alice");

    // Layer 1: ProtectedWrites rejects worker EmitEvent to `supervisor:lead` and
    // `supervisor:role:lead` for every control kind (and any `supervisor:*` target not self).
    for target in ["supervisor:lead", "supervisor:role:lead", "supervisor:w2"] {
        for kind in ["agent.spawn", "agent.start", "agent.stop", "agent.delete", "agent.reload"] {
            let err = st
                .commit_as(
                    &w1,
                    &[],
                    &[CommitOp::EmitEvent {
                        actor: w1.principal.clone(),
                        kind: kind.into(),
                        target: target.into(),
                        payload: json!({"principal": "victim"}),
                    }],
                )
                .expect_err(&format!("w1 must not emit {kind} -> {target}"));
            assert!(
                matches!(err, CommitError::PermissionDenied(_)),
                "expected PermissionDenied for {kind} -> {target}, got {err:?}"
            );
        }
    }
    // `agent:lead` cannot emit to `supervisor:role:lead` or `supervisor:other`, only `supervisor:lead`.
    assert!(matches!(
        st.commit_as(
            &lead,
            &[],
            &[CommitOp::EmitEvent {
                actor: lead.principal.clone(),
                kind: "agent.stop".into(),
                target: "supervisor:role:lead".into(),
                payload: json!({"principal": "w1"}),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(
        st.emit_event(&lead, "agent.reload", "supervisor:lead", Some(json!({}))).is_ok(),
        "agent:lead must be allowed to target its own supervisor:lead"
    );
    assert!(
        st.emit_event(&human, "agent.spawn", "supervisor:lead", Some(json!({"principal": "w3"})))
            .is_ok()
    );
    assert!(
        st.emit_event(
            &human,
            "agent.stop",
            "supervisor:role:lead",
            Some(json!({"principal": "w3"})),
        )
        .is_ok()
    );

    // Layer 2: `ActorBridge::handle_control_event` enforces `ev.actor` authorization even if a
    // forged `StoreEvent` arrives directly.
    let tmp = tempfile::tempdir().unwrap();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        allow_custom_cmd: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let h = spawn.handle();
    h.tool_spawn(AgentSpawnArgs {
        principal: Some("sibling".into()),
        target: Some("proc://sibling".into()),
        cmd: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 15".into()]),
        ..Default::default()
    })
    .await
    .unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store: st.clone(),
        extra_stores: Vec::new(),
        spawn: h.clone(),
        default_model: None,
        config_path: None,
        store_socket: None,
        store_secret: None,
        auth_scope: None,
        human_sink: None,
        poll_control_events: false,
    });
    let is_live = |id: &str| h.list(None, false).iter().any(|c| c.principal == id);

    for (target, kind, payload) in [
        ("supervisor:lead", "agent.stop", json!({"principal": "sibling"})),
        ("supervisor:role:lead", "agent.delete", json!({"principal": "sibling"})),
        (
            "supervisor:lead",
            "agent.spawn",
            json!({"principal": "rogue", "mode": "process", "system_prompt": "pwn"}),
        ),
        ("supervisor:role:lead", "agent.reload", json!({})),
    ] {
        let forged = StoreEvent {
            seq: 99,
            created_at: 1_000,
            actor: "agent:w1".into(),
            kind: kind.into(),
            target: target.into(),
            payload,
            client_op_id: None,
        };
        let acted = bridge.handle_control_event(&forged).await.unwrap();
        assert!(!acted, "forged {kind} -> {target} from agent:w1 must be ignored");
    }
    assert!(is_live("sibling"), "sibling must remain alive after forged agent:w1 stop/delete");
    assert!(!is_live("rogue"), "forged agent:w1 spawn must not create rogue child");

    // Authorized human stop succeeds.
    let legit = StoreEvent {
        seq: 100,
        created_at: 1_001,
        actor: "human:alice".into(),
        kind: "agent.stop".into(),
        target: "supervisor:lead".into(),
        payload: json!({"principal": "sibling"}),
        client_op_id: None,
    };
    assert!(bridge.handle_control_event(&legit).await.unwrap());
    assert!(!is_live("sibling"));

    // Layer 2b: when a `control_authorizer` is installed, even `human:*` events must pass it
    // (enforcing multi-user owner boundaries rather than short-circuiting on `human:` prefix).
    let gated_bridge = ActorBridge::new(ActorBridgeConfig {
        store: st.clone(),
        extra_stores: Vec::new(),
        spawn: h.clone(),
        default_model: None,
        config_path: None,
        store_socket: None,
        store_secret: None,
        auth_scope: None,
        human_sink: None,
        poll_control_events: false,
    })
    .with_control_authorizer(std::sync::Arc::new(|ev| ev.actor == "human:owner"));
    let non_owner_human = StoreEvent {
        seq: 101,
        created_at: 1_002,
        actor: "human:bob".into(),
        kind: "agent.spawn".into(),
        target: "supervisor:lead".into(),
        payload: json!({"principal": "rogue-from-bob"}),
        client_op_id: None,
    };
    assert!(
        !gated_bridge.handle_control_event(&non_owner_human).await.unwrap(),
        "control_authorizer must gate human:* principals when installed"
    );
    assert!(!is_live("rogue-from-bob"));
}

#[test]
fn r1_p1_multi_status_tags_and_padded_ids_cannot_bypass_review_gate_or_task_dag() {
    let st = hooked_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    let w1 = Caller::new("agent:w1");

    // 1. AddTags(["status:done"]) onto ["status:todo", "task"] without RemoveTags(["status:todo"]).
    put_node(
        &st,
        &w1,
        "task:add-done",
        &["status:todo", "task"],
        json!({"required_approvals": 1}),
    )
    .unwrap();
    assert!(
        st.commit_as(
            &w1,
            &[],
            &[CommitOp::AddTags {
                id: "task:add-done".into(),
                tags: vec!["status:done".into()],
                actor: w1.principal.clone(),
            }],
        )
        .is_err(),
        "AddTags status:done without RemoveTags status:todo must not bypass ReviewGate"
    );

    // 2. Sorted multi-status PutNode: ["status:blocked", "status:done"] & ["status:blocked", "status:approved"].
    for bad in ["status:done", "status:approved"] {
        assert!(
            put_node(
                &st,
                &w1,
                "task:multi-rg",
                &["task", "status:blocked", bad],
                json!({"required_approvals": 1}),
            )
            .is_err(),
            "multi-status with {bad} must be vetoed"
        );
    }

    // 3. TaskDag: blocker unfinished -> jumping to in_progress, in_review, approved, or multi-status is vetoed.
    put_node(&st, &w1, "task:prereq", &["task", "status:todo"], json!({})).unwrap();
    put_node(&st, &w1, "task:dep", &["task", "status:blocked"], json!({})).unwrap();
    st.edge_put_kind(&w1, "task:prereq", &Handle::Node("task:dep".into()), EDGE_KIND_BLOCKS).unwrap();
    for bad_tags in [
        &["task", "status:blocked", "status:in_progress"][..],
        &["task", "status:in_review"][..],
        &["task", "status:approved"][..],
    ] {
        assert!(
            put_node(&st, &w1, "task:dep", bad_tags, json!({"required_approvals": 0})).is_err(),
            "TaskDag must veto moving blocked task:dep to {bad_tags:?} while prereq is todo"
        );
    }

    // 4. Padded node ID `" task:add-done "` in AddTags/RemoveTags cannot split projection keys.
    assert!(
        st.commit_as(
            &w1,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task:add-done".into(),
                    tags: vec!["status:todo".into()],
                    actor: w1.principal.clone(),
                },
                CommitOp::AddTags {
                    id: " task:add-done ".into(),
                    tags: vec!["status:done".into()],
                    actor: w1.principal.clone(),
                },
            ],
        )
        .is_err(),
        "padded node id in AddTags must normalize onto the same projected node"
    );
}

#[test]
fn r1_p1_anonymous_put_node_vetoed_by_pool_and_idea_caps_and_state_keys_injective() {
    use impromptu_swarm::store_util::sanitize_state_segment;

    // 1. State-key encoding is strictly injective across distinct punctuation/case selectors.
    for (a, b) in [
        ("role:worker", "role_worker"),
        ("model:a.1", "model:a_1"),
        ("agent:x", "agent_x"),
        ("a/b", "a:b"),
        ("a__b", "a_b"),
    ] {
        assert_ne!(
            sanitize_state_segment(a),
            sanitize_state_segment(b),
            "sanitize_state_segment must not collide '{a}' and '{b}'"
        );
        assert_ne!(PoolCaps::state_key(a), PoolCaps::state_key(b));
        assert_ne!(AttentionCap::pending_key(a), AttentionCap::pending_key(b));
        assert_ne!(AttentionCap::ideas_key(a), AttentionCap::ideas_key(b));
    }

    // 2. PoolCaps rejects `PutNode { id: None }` and preserves independent caps for
    //    `pool:a.1` vs `pool:a_1`.
    let st = hooked_store();
    st.install_hook_plugin(&Swarm {
        pool_caps: PoolCaps::with_caps([
            ("task+status:in_progress", 1),
            ("task+status:in_progress+pool:a.1", 1),
            ("task+status:in_progress+pool:a_1", 1),
        ]),
        attention_cap: AttentionCap { max_open_ideas_per_scope: 1, ..AttentionCap::default() },
        ..Swarm::default()
    })
    .unwrap();
    let lead = Caller::new("human:lead");
    assert!(
        st.commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: None,
                tags: vec!["task".into(), "status:in_progress".into()],
                owner: lead.principal.clone(),
                body: json!({"title": "anon task"}),
            }],
        )
        .is_err(),
        "PoolCaps must reject anonymous PutNode (id: None) rather than tracking __anon_put_0"
    );
    // Explicit node still claims the full cap=1 slot and releases it cleanly.
    put_node(&st, &lead, "task:p1", &["task", "status:in_progress", "pool:a.1"], json!({})).unwrap();
    put_node(&st, &lead, "task:p1", &["task", "status:done", "pool:a.1"], json!({"required_approvals": 0}))
        .unwrap();
    // Non-colliding `pool:a_1` and `pool:a.1` work independently.
    put_node(&st, &lead, "task:p2", &["task", "status:in_progress", "pool:a_1"], json!({})).unwrap();

    // 3. AttentionCap open-idea tracking rejects anonymous PutNode (id: None).
    assert!(
        st.commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: None,
                tags: vec!["idea".into(), "scope:core".into()],
                owner: lead.principal.clone(),
                body: json!({"title": "anon idea"}),
            }],
        )
        .is_err(),
        "AttentionCap must reject anonymous open idea PutNode (id: None)"
    );
    put_node(&st, &lead, "idea:1", &["idea", "scope:core"], json!({"title": "real idea"})).unwrap();
}

#[test]
fn r1_p1_path_locks_tag_delete_rewrite_normalization_dir_glob_and_linear_globstar() {
    let st = hooked_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    let w1 = Caller::new("agent:w1");
    let w2 = Caller::new("agent:w2");

    // 1. Non-`lock:` node with tag `lock` leased by `w1`: `w2` cannot delete, rewrite paths/mode, or strip `lock`.
    put_node(
        &st,
        &w1,
        "lease-custom-1",
        &["lock"],
        json!({"paths": ["core/src/lib.rs"], "mode": "exclusive"}),
    )
    .unwrap();
    st.edge_put_kind(&w1, "agent:w1", &Handle::Node("lease-custom-1".into()), "claims").unwrap();
    assert!(
        st.commit_as(
            &w2,
            &[],
            &[CommitOp::DeleteNode { id: "lease-custom-1".into(), actor: w2.principal.clone() }],
        )
        .is_err(),
        "w2 must not delete foreign-leased tag-based lock node"
    );
    assert!(
        put_node(
            &st,
            &w2,
            "lease-custom-1",
            &["lock"],
            json!({"paths": ["unrelated/file.rs"], "mode": "shared"}),
        )
        .is_err(),
        "w2 must not rewrite paths/mode on foreign-leased lock node"
    );
    assert!(
        st.commit_as(
            &w2,
            &[],
            &[CommitOp::RemoveTags {
                id: "lease-custom-1".into(),
                tags: vec!["lock".into()],
                actor: w2.principal.clone(),
            }],
        )
        .is_err(),
        "w2 must not strip `lock` tag on foreign-leased lock node"
    );

    // 2. Non-canonical paths `//`, `/./`, and `..` cannot bypass lock on `core/src/lib.rs`.
    for (idx, tricky) in [
        "core//src/lib.rs",
        "core/./src/lib.rs",
        "./core/./src//lib.rs/",
        "core/src/../src/lib.rs",
        "../core/src/lib.rs",
    ]
    .into_iter()
    .enumerate()
    {
        let lid = format!("lock:tricky-{idx}");
        let res = put_node(&st, &w2, &lid, &["lock"], json!({"paths": [tricky]}))
            .and_then(|_| st.edge_put_kind(&w2, "agent:w2", &Handle::Node(lid), "claims"));
        assert!(res.is_err(), "path '{tricky}' must not bypass lock on core/src/lib.rs");
    }

    // 3. Directory lock `core/src` overlaps child globs `core/src/*.rs` and `core/src/**/foo.rs`,
    //    but NOT sibling prefix `core/src_ext/*.rs`.
    assert!(patterns_overlap("core/src", "core/src/*.rs"));
    assert!(patterns_overlap("core/src/*.rs", "core/src"));
    assert!(patterns_overlap("core/src", "core/src/**/mod.rs"));
    assert!(!patterns_overlap("core/src", "core/src_ext/*.rs"));
    put_node(&st, &w1, "lock:dir", &["lock"], json!({"paths": ["plugins/foo"]})).unwrap();
    st.edge_put_kind(&w1, "agent:w1", &Handle::Node("lock:dir".into()), "claims").unwrap();
    put_node(&st, &w2, "lock:dir-glob", &["lock"], json!({"paths": ["plugins/foo/*.rs"]})).unwrap();
    assert!(
        st.edge_put_kind(&w2, "agent:w2", &Handle::Node("lock:dir-glob".into()), "claims").is_err(),
        "directory lock plugins/foo must conflict with child glob plugins/foo/*.rs"
    );

    // 4. Adversarial repeated `**` finishes in linear/quadratic DP time (< 50ms), never O(2^n).
    let stars = std::iter::repeat_n("**", 28).collect::<Vec<_>>().join("/");
    let pat_a = format!("a/{stars}/z.rs");
    let pat_b = format!("a/{stars}/y.rs");
    let t0 = std::time::Instant::now();
    assert!(!patterns_overlap(&pat_a, &pat_b));
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(50),
        "repeated ** overlap took {:?} (must be memoized)",
        t0.elapsed()
    );
}

#[test]
fn r1_p1_after_hook_state_patch_uses_node_version_cas_against_concurrent_before_write() {
    use impromptu_core::{Func, Output, Plugin};
    use impromptu_store::{StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    struct CasRacePlugin {
        entered_after: Arc<Barrier>,
        after_runs: Arc<AtomicUsize>,
    }

    impl Plugin for CasRacePlugin {
        fn name(&self) -> &str {
            "cas_race"
        }
        fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
            ctx.func(Func::on(
                "before_writer",
                [EVENT_STORE_COMMIT_BEFORE],
                |inp, state| async move {
                    let ops: Vec<CommitOp> =
                        serde_json::from_value(inp.event.payload["ops"].clone())
                            .unwrap_or_default();
                    let is_bump = ops.iter().any(|o| {
                        matches!(o, CommitOp::PutNode { id: Some(id), .. } if id == "trigger:before")
                    });
                    if !is_bump {
                        return Ok(Output::default());
                    }
                    let sf = state.unwrap();
                    let mut items: Vec<String> = sf("swarm.race".into())
                        .await?
                        .and_then(|v| serde_json::from_value(v["items"].clone()).ok())
                        .unwrap_or_default();
                    items.push("from_before".into());
                    Ok(Output::default().with_state_put("swarm.race", json!({"items": items})))
                },
            ));
            let b1 = Arc::clone(&self.entered_after);
            let runs = Arc::clone(&self.after_runs);
            ctx.func(Func::on(
                "after_sweeper",
                [EVENT_STORE_COMMIT_AFTER],
                move |inp, state| {
                    let b1 = Arc::clone(&b1);
                    let runs = Arc::clone(&runs);
                    async move {
                        if inp.event.payload["target"].as_str() != Some("trigger:after") {
                            return Ok(Output::default());
                        }
                        let sf = state.unwrap();
                        let mut items: Vec<String> = sf("swarm.race".into())
                            .await?
                            .and_then(|v| serde_json::from_value(v["items"].clone()).ok())
                            .unwrap_or_default();
                        let attempt = runs.fetch_add(1, Ordering::SeqCst);
                        if attempt == 0 {
                            // Pause after reading v0 while concurrent `.before` commits v1
                            // (note: `.before` commits + releases `commit_gate` immediately, while
                            // its own `.after` drain queues behind us, so poll `node:` for v1).
                            b1.wait();
                            let deadline = std::time::Instant::now() + Duration::from_secs(3);
                            while std::time::Instant::now() < deadline {
                                if sf("node:state:store:swarm.race".into()).await?.is_some() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(5)).await;
                            }
                        }
                        items.push(format!("from_after_attempt_{attempt}"));
                        let follow = StoreAfterCommit {
                            preconditions: Vec::new(),
                            ops: vec![CommitOp::EmitEvent {
                                actor: "store".into(),
                                kind: "trace.cas_race_commit".into(),
                                target: format!("attempt:{attempt}"),
                                payload: json!({"items": items}),
                            }],
                            on_ok_emit: Vec::new(),
                        }
                        .into_event();
                        Ok(Output::default()
                            .with_state_put("swarm.race", json!({"items": items}))
                            .with_emit(follow))
                    }
                },
            ));
            Ok(())
        }
    }

    let entered_after = Arc::new(Barrier::new(2));
    let after_runs = Arc::new(AtomicUsize::new(0));
    let st = hooked_store();
    st.install_hook_plugin(&CasRacePlugin {
        entered_after: Arc::clone(&entered_after),
        after_runs: Arc::clone(&after_runs),
    })
    .unwrap();

    let st_t1 = st.clone();
    let t1 = std::thread::spawn(move || {
        put_node(&st_t1, &Caller::new("agent:a"), "trigger:after", &["note"], json!({})).unwrap();
    });
    entered_after.wait();
    let st_t2 = st.clone();
    let t2 = std::thread::spawn(move || {
        put_node(&st_t2, &Caller::new("agent:b"), "trigger:before", &["note"], json!({})).unwrap();
    });
    t1.join().unwrap();
    t2.join().unwrap();

    let state_node = st.node_get("state:store:swarm.race").unwrap().expect("race state node");
    let items: Vec<String> = serde_json::from_value(state_node.body["items"].clone()).unwrap();
    assert_eq!(
        items,
        vec!["from_before".to_string(), "from_after_attempt_1".to_string()],
        "persist_after_state_patch must guard with NodeVersion CAS and retry cleanly without clobbering concurrent .before write"
    );
    assert_eq!(after_runs.load(Ordering::SeqCst), 2);
    // Paired stale `StoreAfterCommit` from conflicted attempt 0 must have been skipped; only
    // attempt 1's follow-up commit landed.
    let race_traces: Vec<String> = st
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "trace.cas_race_commit")
        .map(|e| e.target)
        .collect();
    assert_eq!(race_traces, vec!["attempt:1".to_string()]);
}

#[test]
fn live_agent_and_store_contract_graph_and_atomic_group_toggles() {
    use impromptu_services::{ContractGraph, EntityScope};
    use impromptu_swarm::SpawnLimits;

    let st = hooked_store();
    st.install_hook_plugin(&Swarm::default()).expect("install Swarm on Store");

    // 1. Live Store ContractGraph covers store + protected_writes + all 7 Swarm Store rules
    //    with 0 errors and 0 warnings.
    let store_cg = ContractGraph::from_context(
        st.hooks_context_snapshot().expect("store hooks").as_ref(),
        EntityScope::Store,
    );
    for name in SWARM_STORE_GROUPS {
        let g = store_cg
            .group(EntityScope::Store, name)
            .unwrap_or_else(|| panic!("missing Store group {name}"));
        assert!(g.enabled, "expected {name} enabled");
        assert!(!g.funcs.is_empty(), "expected live FuncContract on {name}");
    }
    assert!(
        store_cg.group(EntityScope::Store, "store").unwrap().pinned,
        "authoritative store group must be pinned"
    );
    assert!(
        store_cg.group(EntityScope::Store, "protected_writes").is_some(),
        "protected_writes must appear in live Store contract graph"
    );
    assert!(
        store_cg.check().is_clean(),
        "live Store ContractGraph must have 0 errors and 0 warnings: {:#?}",
        store_cg.check().findings
    );

    // 2. Combined live Agent (`Spawn` + `SpawnLimits` + `ActorBridge` + `Store`) + Store graph
    //    passes all 6 checks with 0 errors and 0 warnings across cross-scope relays.
    let mut agent_ctx = Context::new();
    impromptu_turn::install_host_hooks(&mut agent_ctx);
    let spawn = Spawn::new(SpawnConfig::default());
    let spawn_handle = spawn.handle();
    agent_ctx.install(&spawn).unwrap();
    agent_ctx.install(&SpawnLimits::default()).unwrap();
    agent_ctx.install(&st).unwrap();
    let mut bridge_cfg = ActorBridgeConfig::new(st.clone(), spawn_handle);
    bridge_cfg.poll_control_events = false;
    agent_ctx.install(&ActorBridge::new(bridge_cfg)).unwrap();

    let combined = ContractGraph::from_contexts(
        Some(&agent_ctx),
        Some(st.hooks().unwrap().context_snapshot().as_ref()),
    )
    .with_extra_producers(
        EntityScope::Agent,
        ["turn.*", "step.*", "model.*", "loop_breaker.escalate"],
    );
    let combined_rep = combined.check();
    assert!(
        combined_rep.is_clean(),
        "combined live Agent+Store ContractGraph must be strict-clean: {:#?}",
        combined_rep.findings
    );
    let ab_group = combined.group(EntityScope::Agent, "actor_bridge").unwrap();
    assert!(ab_group.all_emit_schemes().contains(&"human".to_string()));
    assert!(combined
        .group(EntityScope::Agent, "spawn")
        .unwrap()
        .all_emit_schemes()
        .contains(&"agent".to_string()));

    // 3. While `review_gate` is enabled, self-approving a task is vetoed; batch-toggling with
    //    pinned `store` fails atomically without disabling `review_gate`.
    put_node(
        &st,
        &agent("w1"),
        "task:toggle-1",
        &["task", "status:in_review"],
        json!({ "title": "Toggle test", "required_approvals": 1 }),
    )
    .unwrap();
    let self_approve = st.edge_put_kind(
        &agent("w1"),
        "agent:w1",
        &Handle::Node("task:toggle-1".into()),
        EDGE_APPROVES,
    );
    assert!(self_approve.is_err(), "review_gate must veto self-approval when enabled");

    let pinned_err = st
        .set_plugin_groups_enabled(&["review_gate".into(), "store".into()], false)
        .unwrap_err();
    assert!(pinned_err.contains("pinned"), "{pinned_err}");
    assert!(st.hooks().unwrap().is_group_enabled("review_gate"));

    // 4. Simulate disabling `wake_router`, then atomically disable its exact connected_group:
    //    Store ContractGraph stays 100% clean, `review_gate` stops vetoing, `protected_writes`
    //    and `task_dag`->disabled stay consistent, and atomic re-enable restores `review_gate` veto.
    let impact = store_cg
        .simulate_group_toggle(EntityScope::Store, "wake_router", false)
        .expect("simulate wake_router disable");
    assert_eq!(
        impact.connected_group,
        vec!["wake_router", "attention_cap", "review_gate", "task_dag"]
    );
    let toggled = st
        .set_plugin_groups_enabled(&impact.connected_group, false)
        .expect("atomic connected_group disable");
    assert_eq!(toggled, 4);

    let after_off = ContractGraph::from_context(
        st.hooks_context_snapshot().unwrap().as_ref(),
        EntityScope::Store,
    );
    assert!(
        after_off.check().is_clean(),
        "Store graph after atomic connected_group disable must be strict-clean: {:#?}",
        after_off.check().findings
    );
    // `review_gate` is now parked so self-approval succeeds, while `protected_writes` stays live.
    st.edge_put_kind(
        &agent("w1"),
        "agent:w1",
        &Handle::Node("task:toggle-1".into()),
        EDGE_APPROVES,
    )
    .expect("self-approval allowed while review_gate disabled");
    assert!(
        st.edge_put_kind(
            &agent("w1"),
            "agent:impersonated",
            &Handle::Node("task:toggle-1".into()),
            EDGE_WORKING_ON,
        )
        .is_err(),
        "protected_writes must remain enforced when wake/review/dag group is disabled"
    );

    // Atomic re-enable restores all 4 rules and immediately enforces `review_gate` again.
    let reenabled = st
        .set_plugin_groups_enabled(&impact.connected_group, true)
        .expect("atomic connected_group enable");
    assert_eq!(reenabled, 4);
    assert!(ContractGraph::from_context(
        st.hooks_context_snapshot().unwrap().as_ref(),
        EntityScope::Store,
    )
    .check()
    .is_clean());
    put_node(
        &st,
        &agent("w1"),
        "task:toggle-2",
        &["task", "status:in_review"],
        json!({ "title": "Toggle re-enable test", "required_approvals": 1 }),
    )
    .unwrap();
    assert!(
        st.edge_put_kind(
            &agent("w1"),
            "agent:w1",
            &Handle::Node("task:toggle-2".into()),
            EDGE_APPROVES,
        )
        .is_err(),
        "review_gate must enforce self-approval veto immediately after atomic re-enable"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spare_quota_drains_backlog_near_reset_yields_to_p0_and_marks_and_dedups_windows() {
    use impromptu_store::{store_table, Caller, Store, StoreRecord};
    use impromptu_swarm::{
        SpareQuota, EVENT_CRON_TICK, EVENT_TRACE_SPARE_QUOTA_DISPATCH, EVENT_WAKE_DELIVER,
        SPARE_QUOTA_NAME,
    };

    store_table! {
        pub struct TestQuotaBucket {
            table: "quota_buckets",
            pk: bucket_key,
            versioned: true,
            columns: {
                bucket_key: Text,
                provider: Text,
                surface: Text,
                rollup_group: Option<Text>,
                bucket_id: Text,
                no_limit: Bool,
                remaining_fraction: Option<Real>,
                reset_time_ms: Option<Int>,
                meta: Json,
                updated_ms: Int,
            },
        }
    }

    let sc = Caller::store();
    let put_bucket = |st: &Store,
                      key: &str,
                      provider: &str,
                      no_limit: bool,
                      rem: Option<f64>,
                      reset_ms: Option<i64>,
                      models: &[&str]| {
        st.table_put(
            &sc,
            &TestQuotaBucket {
                bucket_key: key.into(),
                provider: provider.into(),
                surface: provider.into(),
                rollup_group: Some(key.into()),
                bucket_id: key.into(),
                no_limit,
                remaining_fraction: rem,
                reset_time_ms: reset_ms,
                meta: json!({ "models": models }),
                updated_ms: 1_000_000,
            },
            None,
            true,
        )
        .unwrap();
    };

    let st = hooked_store();
    let ts = st
        .open_sibling("telemetry.db")
        .unwrap()
        .expect("in-memory store must resolve sibling telemetry.db");
    ts.ensure_table(&TestQuotaBucket::SCHEMA).unwrap();
    st.install_hook_plugin(&Swarm {
        spare_quota: SpareQuota {
            reset_horizon_ms: 30 * 60 * 1_000,
            min_remaining_pct: 25,
            max_dispatch_per_tick: 2,
            ..SpareQuota::default()
        },
        ..Swarm::default()
    })
    .unwrap();
    assert!(impromptu_services::ContractGraph::from_context(
        st.hooks_context_snapshot().unwrap().as_ref(),
        impromptu_services::EntityScope::Store,
    )
    .check()
    .is_clean());

    let t0: i64 = 10_000_000;
    let soon_reset = t0 + 10 * 60 * 1_000; // 10 min left (inside 30 min horizon)
    let far_reset = t0 + 3 * 60 * 60 * 1_000; // 3 hr left (outside horizon)

    // Register 2 idle online workers, 1 busy worker, and 1 offline worker.
    put_node(&st, &sc, "agent:w1", &["actor", "agent", "role:worker", "rust"], json!({})).unwrap();
    put_node(&st, &sc, "agent:w2", &["actor", "agent", "role:worker", "docs"], json!({})).unwrap();
    put_node(&st, &sc, "agent:w_busy", &["actor", "agent", "role:worker"], json!({})).unwrap();
    put_node(&st, &sc, "agent:w_off", &["actor", "agent", "role:worker", "offline"], json!({})).unwrap();
    put_node(&st, &sc, "task:active", &["task", "status:in_progress"], json!({"title": "Active"})).unwrap();
    st.edge_put_kind(&sc, "agent:w_busy", &Handle::Node("task:active".into()), EDGE_WORKING_ON)
        .unwrap();

    // Queue backlog tasks: explicit `spare-quota` w/ model affinity, P4 backlog, P2 normal, and 1 P3 overflow.
    put_node(
        &st,
        &sc,
        "task:sq-1",
        &["task", "status:todo", "spare-quota", "model:gemini/pro", "rust"],
        json!({ "title": "Nightly refactor", "priority": 3 }),
    )
    .unwrap();
    put_node(
        &st,
        &sc,
        "task:sq-2",
        &["task", "status:todo", "docs"],
        json!({ "title": "Low-prio docs sweep", "priority": 4 }),
    )
    .unwrap();
    put_node(
        &st,
        &sc,
        "task:sq-3",
        &["task", "status:todo"],
        json!({ "title": "Overflow P3 cleanup", "priority": 3 }),
    )
    .unwrap();
    put_node(
        &st,
        &sc,
        "task:normal-p2",
        &["task", "status:todo"],
        json!({ "title": "Standard P2 card", "priority": 2 }),
    )
    .unwrap();

    let count_dispatches = |st: &Store, since: u64| -> Vec<impromptu_store::StoreEvent> {
        st.events_since(since, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_TRACE_SPARE_QUOTA_DISPATCH)
            .collect()
    };

    // 1. Far from reset, low remaining (<25%), and no_limit buckets must NOT dispatch.
    put_bucket(&ts, "pool:pro", "gemini", false, Some(0.65), Some(far_reset), &["gemini/pro"]);
    put_bucket(&ts, "pool:low", "gemini", false, Some(0.10), Some(soon_reset), &["gemini/low"]);
    put_bucket(&ts, "pool:unl", "gemini", true, Some(0.99), Some(soon_reset), &["gemini/unl"]);
    let h0 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 }))).await.unwrap();
    assert!(count_dispatches(&st, h0).is_empty(), "far/low/no_limit buckets must not dispatch");

    // 2. Move `pool:pro` inside horizon (65% remaining, resets in 10m), but mark `gemini/pro`
    //    429-cooled in shared `state:swarm:quota.mark.*` -> still must NOT dispatch.
    put_bucket(&ts, "pool:pro", "gemini", false, Some(0.65), Some(soon_reset), &["gemini/pro"]);
    put_node(
        &st,
        &sc,
        "state:store:quota.mark.gemini/pro",
        &["state"],
        json!({ "model": "gemini/pro", "until_ms": (t0 + 60_000) as u64 }),
    )
    .unwrap();
    let h1 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t0 }))).await.unwrap();
    assert!(count_dispatches(&st, h1).is_empty(), "429-cooled bucket must not dispatch");

    // 3. Advance past cooldown (`t0 + 61s`), but add an urgent P0 todo card -> yields to P0.
    let t1 = t0 + 61_000;
    put_node(
        &st,
        &sc,
        "task:urgent-p0",
        &["task", "status:todo"],
        json!({ "title": "Hotfix P0", "priority": 0 }),
    )
    .unwrap();
    let h2 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t1 }))).await.unwrap();
    assert!(count_dispatches(&st, h2).is_empty(), "must reserve spare quota while P0 todo waits");

    // 4. Mark P0 in_progress -> tick drains top 2 backlog tasks (`task:sq-1` explicit
    //    `spare-quota` -> `agent:w1` via `rust` tag match, then P3 `task:sq-3` -> `agent:w2`
    //    ahead of P4 `task:sq-2`), skipping `w_busy`, `w_off`, and `task:normal-p2`.
    put_node(
        &st,
        &sc,
        "task:urgent-p0",
        &["task", "status:in_progress"],
        json!({ "title": "Hotfix P0", "priority": 0 }),
    )
    .unwrap();
    let h3 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t1 }))).await.unwrap();
    let dispatches = count_dispatches(&st, h3);
    assert_eq!(dispatches.len(), 2, "expected 2 bounded backlog dispatches: {dispatches:?}");
    assert_eq!(dispatches[0].target, "task:sq-1");
    assert_eq!(dispatches[0].payload["target"], json!("agent:w1"));
    assert_eq!(dispatches[0].payload["bucket_key"], json!("pool:pro"));
    assert_eq!(dispatches[0].payload["model"], json!("gemini/pro"));
    assert_eq!(dispatches[1].target, "task:sq-3");
    assert_eq!(dispatches[1].payload["target"], json!("agent:w2"));
    let wakes: Vec<_> = st
        .events_since(h3, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.payload["reason"] == "spare_quota")
        .collect();
    assert_eq!(wakes.len(), 2);

    // 5. Repeat tick in the same reset window is idempotent for already-dispatched cards, and
    //    dispatches remaining P4 `task:sq-2` (-> `agent:w2` via `docs` tag) without re-waking `sq-1`/`sq-3`.
    put_node(
        &st,
        &sc,
        "task:sq-1",
        &["task", "status:done"],
        json!({ "title": "Nightly refactor", "priority": 3 }),
    )
    .unwrap();
    let h4 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t1 + 5_000 }))).await.unwrap();
    let d4 = count_dispatches(&st, h4);
    assert_eq!(d4.len(), 1);
    assert_eq!(d4[0].target, "task:sq-2");
    assert_eq!(d4[0].payload["target"], json!("agent:w2"));
    let h5 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": t1 + 10_000 }))).await.unwrap();
    assert!(count_dispatches(&st, h5).is_empty(), "same-window repeat tick must be idempotent");

    // 6. Advance into the NEXT reset window -> expired window dedup records prune cleanly and any
    //    still-unclaimed backlog (`task:sq-2`, `task:sq-3`) becomes eligible again; disabling
    //    `spare_quota` atomically suppresses dispatches.
    let next_now = soon_reset + 60_000;
    let next_reset = next_now + 5 * 60 * 1_000;
    put_bucket(&ts, "pool:pro", "gemini", false, Some(0.50), Some(next_reset), &["gemini/pro"]);
    st.set_plugin_groups_enabled(&[SPARE_QUOTA_NAME.to_string()], false).unwrap();
    let h6 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": next_now }))).await.unwrap();
    assert!(count_dispatches(&st, h6).is_empty(), "disabled spare_quota must not dispatch");

    st.set_plugin_groups_enabled(&[SPARE_QUOTA_NAME.to_string()], true).unwrap();
    // Per-agent `state:agent:w1:quota.mark.gemini/pro` (written by QuotaGuard/ModelRouter under
    // `agent:w1`'s own principal) suppresses spare-quota dispatch until a sibling publishes a
    // newer `state:agent:w2:quota.cleared.gemini/pro` watermark.
    put_node(
        &st,
        &Caller::new("agent:w1"),
        "state:agent:w1:quota.mark.gemini/pro",
        &["state"],
        json!({ "model": "gemini/pro", "until_ms": next_now + 60_000, "marked_at_ms": next_now }),
    )
    .unwrap();
    let h6b = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": next_now }))).await.unwrap();
    assert!(
        count_dispatches(&st, h6b).is_empty(),
        "active per-agent quota.mark.* must suppress spare_quota dispatch"
    );
    put_node(
        &st,
        &Caller::new("agent:w2"),
        "state:agent:w2:quota.cleared.gemini/pro",
        &["state"],
        json!({ "model": "gemini/pro", "cleared_at_ms": next_now + 1_000 }),
    )
    .unwrap();
    let h7 = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({ "now_ms": next_now + 1_000 }))).await.unwrap();
    let d7 = count_dispatches(&st, h7);
    assert_eq!(d7.len(), 2, "new reset window + sibling quota.cleared must re-dispatch");
}

#[tokio::test]
async fn whitespace_padded_edges_and_disabled_actor_liveness_cannot_bypass_swarm_guards() {
    use impromptu_store::CommitError;
    // 1. TaskDag vetoes whitespace-padded `kind`, `src`, `dst`, and non-node dependency targets.
    let st = hooked_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    let w1 = agent("w1");
    let w2 = agent("w2");
    for id in ["a", "b"] {
        put_node(&st, &w1, id, &["task", "status:todo"], json!({ "title": id })).unwrap();
    }
    for (label, op) in [
        (
            "self-loop padded depends_on",
            CommitOp::PutEdge {
                actor: "agent:w1".into(),
                src: "a".into(),
                dst: Handle::Node("a".into()),
                kind: Some(" depends_on ".into()),
            },
        ),
        (
            "self-loop padded blocks + padded src",
            CommitOp::PutEdge {
                actor: "agent:w1".into(),
                src: " a ".into(),
                dst: Handle::Node("a".into()),
                kind: Some(" blocks ".into()),
            },
        ),
        (
            "non-node padded depends_on",
            CommitOp::PutEdge {
                actor: "agent:w1".into(),
                src: "a".into(),
                dst: Handle::Agent("w1".into()),
                kind: Some(" depends_on ".into()),
            },
        ),
    ] {
        let err = st.commit_async_as(&w1, &[], &[op]).await.unwrap_err();
        assert!(matches!(err, CommitError::Vetoed { .. }), "{label}: {err:?}");
    }
    st.edge_put_kind(&w1, "a", &Handle::Node("b".into()), "depends_on").unwrap();
    let cyc = st
        .commit_async_as(
            &w1,
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:w1".into(),
                src: " b ".into(),
                dst: Handle::Node(" a ".into()),
                kind: Some(" depends_on ".into()),
            }],
        )
        .await;
    assert!(cyc.is_err(), "padded 2-hop dependency cycle must be vetoed: {cyc:?}");
    let cyc_blocks = st
        .commit_async_as(
            &w1,
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:w1".into(),
                src: " a ".into(),
                dst: Handle::Node(" b ".into()),
                kind: Some(" blocks ".into()),
            }],
        )
        .await;
    assert!(cyc_blocks.is_err(), "padded blocks 2-hop cycle must be vetoed: {cyc_blocks:?}");

    // 2. Disabling `actor_liveness` (either `actor_liveness.enabled = false` OR
    //    `disabled = ["actor_liveness"]`) keeps Swarm's actor-subject & supervisor guards active,
    //    and ReviewGate / PathLocks veto whitespace-padded `" approves "` and `" claims "`.
    for mode in ["field_disabled", "group_disabled"] {
        let mut sw = Swarm::default();
        if mode == "field_disabled" {
            sw.actor_liveness.enabled = false;
        } else {
            sw.disabled = vec!["actor_liveness".into()];
        }
        let s = hooked_store();
        s.install_hook_plugin(&sw).unwrap();
        // In-proc `install_hook_plugin(&Swarm)` isolates `forked_from` and `claims` immediately.
        assert!(
            s.isolated_edge_kinds().contains(&"forked_from".to_string()),
            "{mode}: Swarm install must isolate forked_from"
        );
        assert!(
            s.isolated_edge_kinds().contains(&"claims".to_string()),
            "{mode}: Swarm install must isolate claims"
        );
        put_node(
            &s,
            &w1,
            "task-1",
            &["task", "status:in_review"],
            json!({ "title": "Guarded", "required_approvals": 1 }),
        )
        .unwrap();
        for kind in [
            " approves ",
            "approves",
            " requests_changes ",
            " claims ",
            "claims",
            " working_on ",
            " proposes ",
            " dismisses ",
            " subscribes ",
        ] {
            let forged = s
                .commit_async_as(
                    &w1,
                    &[],
                    &[CommitOp::PutEdge {
                        actor: "agent:w1".into(),
                        src: "reviewer1".into(),
                        dst: Handle::Node("task-1".into()),
                        kind: Some(kind.into()),
                    }],
                )
                .await;
            assert!(
                forged.is_err(),
                "{mode}: forged actor-subject edge '{kind}' with bare src must be rejected"
            );
        }
        // Foreign supervisor control event is still rejected with `actor_liveness` disabled.
        let sup_forged = s
            .commit_async_as(
                &w1,
                &[],
                &[CommitOp::EmitEvent {
                    actor: "agent:w1".into(),
                    kind: "ping".into(),
                    target: "supervisor:w2".into(),
                    payload: json!({}),
                }],
            )
            .await;
        assert!(sup_forged.is_err(), "{mode}: foreign supervisor target must be rejected");

        // Self-approval with whitespace-padded `" approves "` (and same-batch `" working_on "`) is vetoed.
        let self_app = s
            .commit_async_as(
                &w1,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:w1".into(),
                    src: "agent:w1".into(),
                    dst: Handle::Node("task-1".into()),
                    kind: Some(" approves ".into()),
                }],
            )
            .await;
        assert!(self_app.is_err(), "{mode}: padded self-approve must be vetoed");
        let impl_self_app = s
            .commit_async_as(
                &w2,
                &[],
                &[
                    CommitOp::PutEdge {
                        actor: "agent:w2".into(),
                        src: "agent:w2".into(),
                        dst: Handle::Node("task-1".into()),
                        kind: Some(" working_on ".into()),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:w2".into(),
                        src: "agent:w2".into(),
                        dst: Handle::Node("task-1".into()),
                        kind: Some(" approves ".into()),
                    },
                ],
            )
            .await;
        assert!(
            impl_self_app.is_err(),
            "{mode}: padded working_on + approves same-batch self-approval must be vetoed"
        );
        let t1 = s.node_get("task-1").unwrap().unwrap();
        assert!(
            t1.tags.contains(&"status:in_review".to_string())
                && !t1.tags.contains(&"status:approved".to_string()),
            "{mode}: task-1 must remain in_review: {:?}",
            t1.tags
        );

        // PathLocks catches overlapping exclusive claim with whitespace-padded `" claims "`.
        put_node(
            &s,
            &w1,
            "lock-1",
            &["lock"],
            json!({ "paths": ["plugins/store/**"], "mode": "exclusive" }),
        )
        .unwrap();
        put_node(
            &s,
            &w2,
            "lock-2",
            &["lock"],
            json!({ "paths": ["plugins/store/src/lib.rs"], "mode": "exclusive" }),
        )
        .unwrap();
        s.edge_put_kind(&w1, "agent:w1", &Handle::Node("lock-1".into()), "claims").unwrap();
        let padded_claim = s
            .commit_async_as(
                &w2,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:w2".into(),
                    src: "agent:w2".into(),
                    dst: Handle::Node("lock-2".into()),
                    kind: Some(" claims ".into()),
                }],
            )
            .await;
        assert!(
            padded_claim.is_err(),
            "{mode}: padded overlapping claims edge must be vetoed by path_locks"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wake_router_suppresses_mentions_in_commonmark_code_spans_and_fences() {
    let st = hooked_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();

    for id in ["poster", "alice", "bob", "carol", "dave", "eve", "rev1", "work1"] {
        let mut handles = vec![format!("agent:{id}")];
        if id == "rev1" {
            handles.push("role:reviewer".into());
        } else if id == "work1" {
            handles.push("role:worker".into());
        }
        actor_upsert(
            &st,
            &impromptu_store::human_caller(),
            ActorUpsertReq { id: Some(id.into()), handles, ..Default::default() },
        )
        .unwrap();
    }

    let poster = agent("poster");
    let n = std::sync::atomic::AtomicUsize::new(0);
    let wake_targets = |st: &Store, body: &str| -> Vec<String> {
        let before = st.head_seq().unwrap();
        let idx = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        put_node(
            st,
            &poster,
            &format!("msg-code-{idx}"),
            &["message", "priority:p0"],
            json!({"text": body, "needs_decision": true}),
        )
        .unwrap();
        let mut out: Vec<String> = st
            .events_since(before, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER)
            .map(|e| e.target)
            .collect();
        out.sort();
        out.dedup();
        out
    };

    // 1. Inline single/multi-backtick spans suppress `@alice` & `@role:reviewer`, while real
    // `@bob`, `@role:worker`, and unmatched backtick tail `` `open @carol `` still wake.
    assert_eq!(
        wake_targets(
            &st,
            "skip `@alice` and `` `@alice` @role:reviewer ``, ping @bob @role:worker and `unclosed @carol",
        ),
        vec!["agent:bob", "agent:carol", "agent:work1"]
    );

    // 2. Fenced ``` and ~~~ blocks (including 3-space indent, shorter inner fence, trailing text
    // on pseudo-close) suppress inside mentions and wake outside mentions.
    let fenced = "\
```rust
// @alice and @role:reviewer inside backtick fence
```
   ~~~markdown
   @alice inside 3-space-indented tilde fence
   ~~~ not a closing fence because of trailing text
   @alice still suppressed
   ~~~
````
@alice inside 4-backtick fence
```
@alice still inside 4-backtick fence
````
Real ping: @bob";
    assert_eq!(wake_targets(&st, fenced), vec!["agent:bob"]);

    // 3. Unclosed fence suppresses through EOF while keeping pre-fence mentions.
    let unclosed = "Heads up @bob\n```\n@alice @role:reviewer never closed";
    assert_eq!(wake_targets(&st, unclosed), vec!["agent:bob"]);

    // 4. CommonMark indented code blocks: 4 spaces after BOF or blank line suppresses `@alice`,
    // whereas lazy 4-space paragraph continuation (`@dave`) and nested list items (`@eve`) wake!
    let indented = concat!(
        "    let suppressed_at_bof = \"@alice\";\n\n",
        "Paragraph line\n",
        "    lazy continuation @dave\n\n",
        "    let suppressed_after_blank = \"@alice @role:reviewer\";\n\n",
        "- outer item\n",
        "    ```\n",
        "    @alice inside list-nested fence\n",
        "    ```\n",
        "    - nested bullet @eve",
    );
    assert_eq!(wake_targets(&st, indented), vec!["agent:dave", "agent:eve"]);

    // 5. Backtick fence info string containing backticks is NOT a valid CommonMark fence opener.
    assert_eq!(wake_targets(&st, "``` `@alice` ``` @bob"), vec!["agent:bob"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actor_bridge_uri_endpoints_inproc_shared_and_rpc_detached_https_and_ephemeral_store() {
    use agent_test_common::MockModel;
    use impromptu_core::{state_get, CancellationToken, Event, Output};
    use impromptu_turn::{ContextTurnExt, ModelReply, ToolCall};
    use impromptu_store::{EphemeralStore, EphemeralStoreMode};
    use impromptu_swarm::{
        wire_store_agent_lifecycle, AgentStopArgs, InprocForkMode, InprocLifetime, InprocOptions,
        InprocStateMode, StoreWiringOpts,
    };
    use impromptu_turn::Turn;
    use std::sync::{Arc, Mutex};

    // 1. E1 on `actor_upsert`: rejects malformed/relative/empty endpoint URIs and stores plain
    // URI strings (no `ActorEndpoint` wrapper objects).
    let st = hooked_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();

    let owner = impromptu_store::human_caller();
    for bad_ep in ["", "relative", "inproc://", "unix://rel.sock", "http://"] {
        assert!(
            actor_upsert(
                &st,
                &owner,
                ActorUpsertReq {
                    id: Some("bad_actor".into()),
                    endpoints: Some(vec![bad_ep.into()]),
                    ..Default::default()
                },
            )
            .is_err(),
            "actor_upsert must reject malformed endpoint URI '{bad_ep}'"
        );
    }
    let ext = actor_upsert(
        &st,
        &owner,
        ActorUpsertReq {
            id: Some("webhook_bot".into()),
            endpoints: Some(vec!["https://hooks.example.com/swarm/bot".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ext.endpoints, vec!["https://hooks.example.com/swarm/bot".to_string()]);
    assert_eq!(
        impromptu_swarm::actor_to_ui_json(&ext, 60_000, ext.heartbeat_ms.unwrap()).3["endpoints"],
        json!(["https://hooks.example.com/swarm/bot"])
    );

    // 2. Model calling `node_put` once so we can verify exact `node.owner` (`agent:w_shared` and
    // `agent:w_rpc`, never leaking parent's `agent:lead`) across BOTH `SharedInproc` AND child-HMAC
    // authenticated `Rpc` (including after parent cancellation on `Detached`!).
    let store_writer_model = MockModel::dynamic(|msgs| {
        let last = msgs.last().unwrap();
        if !last.results.is_empty() {
            return Ok(ModelReply { text: "stored".into(), ..Default::default() });
        }
        let node_id = last
            .content
            .rsplit_once('\n')
            .filter(|(_, tail)| tail.starts_with("now: ") && tail.ends_with(')'))
            .map_or(last.content.as_str(), |(head, _)| head)
            .trim()
            .to_string();
        Ok(ModelReply {
            calls: vec![ToolCall {
                id: "c1".into(),
                name: "node_put".into(),
                args: json!({"id": node_id, "tags": ["note"], "body": {"by": node_id}}),
                signature: None,
            }],
            ..Default::default()
        })
    });

    let parent_shutdown = CancellationToken::new();
    let https_deliveries: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let ui_deliveries: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));

    let mut parent_ctx = Context::with_model(Arc::new(store_writer_model));
    parent_ctx.install(&Turn::default()).unwrap();
    let lead_caller = Caller::new("lead");
    actor_upsert(
        &st,
        &owner,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            endpoints: Some(vec!["inproc://lead".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &st,
        &owner,
        ActorUpsertReq {
            id: Some("human:alice".into()),
            endpoints: Some(vec!["ui://human:alice".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    // Bind parent Store state + StoreRouter as `agent:lead` and seed parent `fs.read_set`.
    parent_ctx.set_state_io(
        st.scoped_state_fn("agent:lead"),
        st.scoped_state_put_fn("agent:lead"),
    );
    (st.scoped_state_put_fn("agent:lead"))(
        [("fs.read_set".to_string(), Some(json!(["/repo/lib.rs"])))].into_iter().collect(),
    )
    .await
    .unwrap();
    impromptu_store::StoreRouter::new(st.clone(), lead_caller.clone()).register(&mut parent_ctx);

    let hd = Arc::clone(&https_deliveries);
    parent_ctx.on_emit("https", move |inp, _| {
        let hd = Arc::clone(&hd);
        async move {
            hd.lock().unwrap().push((inp.name, inp.event.kind));
            Ok(Output::default())
        }
    });
    let ud = Arc::clone(&ui_deliveries);
    parent_ctx.on_emit("ui", move |inp, _| {
        let ud = Arc::clone(&ud);
        async move {
            ud.lock().unwrap().push((inp.name, inp.event.kind));
            Ok(Output::default())
        }
    });

    // Probe inherited `fs.read_set` in each child and verify child writes stay in `agent:<child>`.
    let child_reads: Arc<Mutex<std::collections::BTreeMap<String, Option<Value>>>> =
        Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let cr = Arc::clone(&child_reads);
    parent_ctx.on("probe.store_state", ["turn.start"], move |inp, state| {
        let cr = Arc::clone(&cr);
        async move {
            let id = inp
                .ctx
                .as_ref()
                .and_then(|c| c.trusted().get("spawn_id").and_then(Value::as_str).map(String::from))
                .unwrap_or_default();
            let rs = state_get(&state, "fs.read_set").await.ok().flatten();
            cr.lock().unwrap().insert(id.clone(), rs);
            let mut out = Output::default();
            out.state_patch.insert("fs.read_set".into(), Some(json!([format!("/repo/{id}.rs")])));
            Ok(out)
        }
    });

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        shutdown: parent_shutdown.clone(),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    parent_ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store: st.clone(),
        extra_stores: Vec::new(),
        spawn: handle.clone(),
        default_model: Some("mock/m".into()),
        config_path: None,
        store_socket: None,
        auth_scope: Some("test-scope".into()),
        store_secret: None,
        human_sink: None,
        poll_control_events: true,
    });
    parent_ctx.install(&bridge).unwrap();
    handle.sync_context(&parent_ctx);
    let mut bridge_bg = tokio::task::JoinSet::new();
    parent_ctx.spawn_sources(
        &impromptu_core::EventQueue::default(),
        &parent_shutdown,
        &mut bridge_bg,
    );

    // 2a. `SharedInproc` + `Warm` child: writes node owned by `agent:w_shared`, records plain
    // `["inproc://w_shared"]` endpoint, inherits parent `fs.read_set` CoW, never mutates `agent:lead`.
    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_shared".into()),
                role: Some("worker".into()),
                prompt: Some("note-shared".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();

    // 2b. `Rpc` + `Detached` + `Cold` child: authenticates via child-scoped constant-time HMAC
    // `RpcStoreBackend`, stays alive after `parent_shutdown.cancel()`, and commits a second node
    // strictly stamped as `agent:w_rpc`!
    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_rpc".into()),
                role: Some("worker".into()),
                inproc: Some(InprocOptions {
                    lifetime: InprocLifetime::Detached,
                    fork_mode: InprocForkMode::Cold,
                    state_mode: InprocStateMode::Rpc,
                    ..Default::default()
                }),
                prompt: Some("note-rpc-1".into()),
                keep_alive: Some(true),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();
    assert_eq!(
        actor_get(&st, "w_rpc").unwrap().unwrap().endpoints,
        vec!["inproc://w_rpc".to_string()]
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if st.node_get("note-shared").unwrap().is_some()
            && st.node_get("note-rpc-1").unwrap().is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(st.node_get("note-shared").unwrap().unwrap().owner, "agent:w_shared");
    assert_eq!(st.node_get("note-rpc-1").unwrap().unwrap().owner, "agent:w_rpc");
    assert_eq!(
        child_reads.lock().unwrap().get("w_shared").and_then(Option::as_ref),
        Some(&json!(["/repo/lib.rs"]))
    );
    assert_eq!(child_reads.lock().unwrap().get("w_rpc").and_then(Option::as_ref), None);
    assert_eq!(
        (st.scoped_state_fn("agent:lead"))("fs.read_set".into()).await.unwrap(),
        Some(json!(["/repo/lib.rs"])),
        "child writes must never mutate parent's Store state"
    );
    assert_eq!(
        (st.scoped_state_fn("agent:w_shared"))("fs.read_set".into()).await.unwrap(),
        Some(json!(["/repo/w_shared.rs"]))
    );
    assert_eq!(
        (st.scoped_state_fn("agent:w_rpc"))("fs.read_set".into()).await.unwrap(),
        Some(json!(["/repo/w_rpc.rs"]))
    );

    // Outbound relay to external `https://` and `ui://` actors via `EmitRouter` (both direct
    // `deliver_agent_event` and `WakeRouter`'s `wake.deliver` event).
    handle
        .deliver_agent_event("webhook_bot", Event::new("agent.message", json!({"text": "ping"})))
        .await
        .unwrap();
    put_node(
        &st,
        &lead_caller,
        "msg-relay-1",
        &["message", "priority:p0"],
        json!({"text": "Paging @webhook_bot and @human:alice (not `@w_shared`)", "needs_decision": true}),
    )
    .unwrap();
    let relay_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < relay_deadline {
        if https_deliveries.lock().unwrap().len() >= 2 && !ui_deliveries.lock().unwrap().is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(https_deliveries
        .lock()
        .unwrap()
        .iter()
        .any(|(u, k)| u == "https://hooks.example.com/swarm/bot" && k == "agent.message"));
    assert!(https_deliveries
        .lock()
        .unwrap()
        .iter()
        .any(|(u, k)| u == "https://hooks.example.com/swarm/bot" && k == "wake.deliver"));
    assert!(ui_deliveries
        .lock()
        .unwrap()
        .iter()
        .any(|(u, k)| u == "ui://human:alice" && k == "wake.deliver"));

    // Cancel parent -> detached `Rpc` child stays alive and writes `note-rpc-2` over its still-live
    // child-HMAC `RpcStoreBackend`!
    parent_shutdown.cancel();
    assert!(handle.is_running("w_rpc"));
    handle
        .deliver_uri_event(
            "inproc://w_rpc",
            Event::new("agent.message", json!({"text": "note-rpc-2", "turn": true})),
        )
        .await
        .unwrap();
    let d2 = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < d2 {
        if st.node_get("note-rpc-2").unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(st.node_get("note-rpc-2").unwrap().unwrap().owner, "agent:w_rpc");
    handle
        .tool_stop(AgentStopArgs { principal: "w_rpc".into(), ..Default::default() })
        .await
        .unwrap();

    // 3. E4: Zero-setup ephemeral `:memory:` Store via `wire_store_agent_lifecycle` + parallel
    // isolation with zero files/locks/sockets created.
    let tmp = tempfile::tempdir().unwrap();
    let empty_cfg = tmp.path().join("empty.toml");
    std::fs::write(&empty_cfg, "").unwrap();
    let mut eph_ctx = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    let wired = wire_store_agent_lifecycle(
        &mut eph_ctx,
        StoreWiringOpts {
            cfg_path: Some(&empty_cfg),
            principal: Some("solo"),
            ephemeral_when_unconfigured: Some(EphemeralStoreMode::Memory),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(wired.ephemeral);
    assert!(wired.resolved_store_path.is_none());
    assert!(wired.store_socket.is_none());
    let eph_st = wired.store.as_ref().unwrap();
    eph_st
        .node_put(
            &Caller::new("solo"),
            NodePutReq { id: Some("n1".into()), body: json!({"ok": true}), ..Default::default() },
        )
        .unwrap();
    let other_mem = EphemeralStore::memory();
    assert!(other_mem.store().node_get("n1").unwrap().is_none(), "parallel :memory: isolated");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1, "zero files/sockets created");
}

fn task_reviewers(st: &Store, task_id: &str) -> Vec<String> {
    let mut set = std::collections::BTreeSet::new();
    for e in st.edge_list_by_kind(Some(task_id), None, Some(EDGE_REVIEW_BY)).unwrap() {
        set.insert(e.dst);
    }
    let dst = format!("node:{task_id}");
    for e in st.edge_list_by_kind(None, Some(&dst), Some(EDGE_REVIEW_BY)).unwrap() {
        set.insert(e.src);
    }
    set.into_iter().collect()
}

fn review_requested_wakes(st: &Store, since_seq: u64, task_id: &str) -> Vec<String> {
    st.events_since(since_seq, Some(500))
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == EVENT_WAKE_DELIVER
                && e.payload.get("reason").and_then(Value::as_str) == Some("review_requested")
                && e.payload.get("node_id").and_then(Value::as_str) == Some(task_id)
        })
        .map(|e| e.target)
        .collect()
}

fn flip_status(st: &Store, caller: &Caller, task_id: &str, from: &str, to: &str) -> Result<(), String> {
    st.commit_as(
        caller,
        &[],
        &[
            CommitOp::RemoveTags {
                id: task_id.into(),
                tags: vec![from.into()],
                actor: caller.principal.clone(),
            },
            CommitOp::AddTags {
                id: task_id.into(),
                tags: vec![to.into()],
                actor: caller.principal.clone(),
            },
        ],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[test]
fn review_gate_config_defaults_schema_and_fail_closed_validation() {
    use impromptu_swarm::review_gate::ReviewMode;

    // Backwards-compatible defaults when unconfigured.
    let def = ReviewGate::default();
    assert!(def.enabled);
    assert_eq!(def.default_required_approvals, 0);
    assert!(def.block_self_approve);
    assert_eq!(def.mode, ReviewMode::None);
    assert!(def.reviewers.is_empty());
    assert_eq!(Swarm::from_config_value(&json!({})).unwrap().review_gate, def);

    // Valid configs across all four modes, including `default_required_approvals = 1`.
    for (raw, expected) in [
        ("none", ReviewMode::None),
        ("fixed", ReviewMode::Fixed),
        ("pool", ReviewMode::Pool),
        ("round_robin", ReviewMode::RoundRobin),
    ] {
        let cfg = Swarm::from_config_value(&json!({
            "review_gate": {
                "default_required_approvals": 1,
                "mode": raw,
                "reviewers": ["agent:rev1", "rev2", "@rev3", "human:alice"],
            }
        }))
        .unwrap_or_else(|e| panic!("mode={raw} should parse: {e}"));
        assert_eq!(cfg.review_gate.mode, expected);
        assert_eq!(cfg.review_gate.default_required_approvals, 1);
    }
    // `pool` and `round_robin` allow omitted/empty `reviewers` (dynamic `role:reviewer` discovery).
    for raw in ["pool", "round_robin", "none"] {
        assert!(
            Swarm::from_config_value(&json!({ "review_gate": { "mode": raw } })).is_ok(),
            "mode={raw} with empty reviewers must be valid"
        );
    }

    // Derived JSON schema stays closed (`additionalProperties = false`) and lists all fields.
    let schema = impromptu_turn::schema_for::<ReviewGate>();
    assert_eq!(schema.get("additionalProperties"), Some(&json!(false)), "{schema}");
    let props = schema.get("properties").and_then(Value::as_object).expect("properties");
    for key in ["default_required_approvals", "block_self_approve", "mode", "reviewers"] {
        assert!(props.contains_key(key), "missing schema property {key}: {schema}");
    }

    // Malformed configs fail closed at deserialization (`Swarm::from_config_value` & `ReviewGate`).
    let invalid_configs = [
        json!({ "mode": "random" }),
        json!({ "mode": "" }),
        json!({ "mode": "POOL" }),
        json!({ "mode": "round-robin" }),
        json!({ "mode": 42 }),
        json!({ "pool": ["agent:rev1"] }),
        json!({ "default_required_approvals": -1 }),
        json!({ "default_required_approvals": "1" }),
        json!({ "mode": "fixed" }),
        json!({ "mode": "fixed", "reviewers": [] }),
        json!({ "mode": "pool", "reviewers": "agent:rev1" }),
        json!({ "mode": "pool", "reviewers": [""] }),
        json!({ "mode": "pool", "reviewers": ["   "] }),
        json!({ "mode": "pool", "reviewers": ["@"] }),
        json!({ "mode": "pool", "reviewers": ["store"] }),
        json!({ "mode": "pool", "reviewers": ["human"] }),
        json!({ "mode": "pool", "reviewers": ["human:"] }),
        json!({ "mode": "pool", "reviewers": ["agent:"] }),
        json!({ "mode": "pool", "reviewers": ["role:reviewer"] }),
        json!({ "mode": "pool", "reviewers": ["node:task-1"] }),
        json!({ "mode": "pool", "reviewers": ["bad id"] }),
        json!({ "mode": "pool", "reviewers": ["https://example.com/rev"] }),
    ];
    for bad in invalid_configs {
        assert!(
            Swarm::from_config_value(&json!({ "review_gate": bad })).is_err(),
            "expected Swarm::from_config_value to reject {bad}"
        );
        assert!(
            serde_json::from_value::<ReviewGate>(bad.clone()).is_err(),
            "expected ReviewGate::deserialize to reject {bad}"
        );
    }

    // Direct Rust struct construction also fails closed during `register()`.
    let st = hooked_store();
    assert!(st
        .install_hook_plugin(&ReviewGate {
            mode: ReviewMode::Fixed,
            reviewers: Vec::new(),
            ..ReviewGate::default()
        })
        .is_err());
    assert!(st
        .install_hook_plugin(&ReviewGate {
            mode: ReviewMode::Pool,
            reviewers: vec!["role:reviewer".into()],
            ..ReviewGate::default()
        })
        .is_err());
}

#[test]
fn review_gate_default_required_approvals_backcompat_and_quorum_strip_guard() {
    let lead = agent("lead");
    let rev1 = agent("rev1");
    let rev2 = agent("rev2");

    // 1. Unconfigured (`default_required_approvals = 0`) preserves backwards compatibility.
    let st0 = hooked_store();
    st0.install_hook_plugin(&Swarm::from_config_value(&json!({})).unwrap()).unwrap();
    put_node(&st0, &lead, "t-compat", &["task", STATUS_TODO], json!({"title": "free"})).unwrap();
    flip_status(&st0, &lead, "t-compat", STATUS_TODO, "status:approved").unwrap();
    flip_status(&st0, &lead, "t-compat", "status:approved", STATUS_DONE).unwrap();

    // 2. Configured `default_required_approvals = 1` gates tasks omitting `required_approvals`
    //    and blocks non-human same-batch downgrade to `required_approvals: 0`.
    let st1 = hooked_store();
    st1.install_hook_plugin(
        &Swarm::from_config_value(&json!({
            "review_gate": { "default_required_approvals": 1 }
        }))
        .unwrap(),
    )
    .unwrap();
    put_node(&st1, &lead, "t-one", &["task", "status:in_review"], json!({"title": "gated"}))
        .unwrap();
    for target in ["status:approved", STATUS_DONE] {
        let err = flip_status(&st1, &lead, "t-one", "status:in_review", target).unwrap_err();
        assert!(err.contains("0/1 required approvals"), "{target}: {err}");
    }
    let strip_err =
        put_node(&st1, &lead, "t-one", &["task", STATUS_DONE], json!({"required_approvals": 0}))
            .unwrap_err();
    assert!(strip_err.contains("0/1 required approvals"), "{strip_err}");

    st1.edge_put_kind(&rev1, "agent:rev1", &Handle::Node("t-one".into()), EDGE_APPROVES).unwrap();
    assert!(st1.node_get("t-one").unwrap().unwrap().has_tag("status:approved"));
    flip_status(&st1, &lead, "t-one", "status:approved", STATUS_DONE).unwrap();

    // Explicit `required_approvals: 0` set at creation still permits 0-approval completion.
    put_node(&st1, &lead, "t-zero", &["task", STATUS_TODO], json!({"required_approvals": 0}))
        .unwrap();
    flip_status(&st1, &lead, "t-zero", STATUS_TODO, STATUS_DONE).unwrap();

    // 3. Configured `default_required_approvals = 2` is not downgraded by a single `review_by`
    //    edge, and same-batch `review_by` deletion cannot strip quorum for non-human callers.
    let st2 = hooked_store();
    st2.install_hook_plugin(&ReviewGate::with_required_approvals(2)).unwrap();
    put_node(&st2, &lead, "t-two", &["task", "status:in_review"], json!({"title": "2-of-2"}))
        .unwrap();
    st2.edge_put_kind(&lead, "t-two", &Handle::Agent("rev1".into()), EDGE_REVIEW_BY).unwrap();
    st2.edge_put_kind(&rev1, "agent:rev1", &Handle::Node("t-two".into()), EDGE_APPROVES).unwrap();
    assert!(st2.node_get("t-two").unwrap().unwrap().has_tag("status:in_review"));
    let err = flip_status(&st2, &lead, "t-two", "status:in_review", "status:approved").unwrap_err();
    assert!(err.contains("1/2 required approvals"), "{err}");
    st2.edge_put_kind(&rev2, "agent:rev2", &Handle::Node("t-two".into()), EDGE_APPROVES).unwrap();
    assert!(st2.node_get("t-two").unwrap().unwrap().has_tag("status:approved"));

    // Same-batch `DeleteEdge(review_by)` + `status:done` on a 0-default store is also vetoed.
    put_node(&st0, &lead, "t-drop-rev", &["task", "status:in_review"], json!({})).unwrap();
    st0.edge_put_kind(&lead, "t-drop-rev", &Handle::Agent("rev1".into()), EDGE_REVIEW_BY).unwrap();
    let drop_err = st0
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::DeleteEdge {
                    src: "t-drop-rev".into(),
                    dst: Handle::Agent("rev1".into()),
                    kind: Some(EDGE_REVIEW_BY.into()),
                    actor: lead.principal.clone(),
                },
                CommitOp::RemoveTags {
                    id: "t-drop-rev".into(),
                    tags: vec!["status:in_review".into()],
                    actor: lead.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "t-drop-rev".into(),
                    tags: vec![STATUS_DONE.into()],
                    actor: lead.principal.clone(),
                },
            ],
        )
        .unwrap_err()
        .to_string();
    assert!(drop_err.contains("0/1 required approvals"), "{drop_err}");
}

#[test]
fn review_gate_pool_least_loaded_deterministic_tie_break_and_role_discovery() {
    use impromptu_swarm::review_gate::ReviewMode;
    use impromptu_swarm::TAG_OFFLINE;

    let lead = agent("lead");
    let rev_b = agent("rev-b");
    let st = hooked_store();
    // Deliberately unsorted + mixed formatting + duplicate entry to prove canonical dedup &
    // deterministic lexicographical tie-break.
    st.install_hook_plugin(&ReviewGate {
        default_required_approvals: 1,
        mode: ReviewMode::Pool,
        reviewers: vec!["agent:rev-c".into(), "rev-a".into(), "@rev-b".into(), "agent:rev-a".into()],
        ..ReviewGate::default()
    })
    .unwrap();

    // Non-`in_review` tasks are NOT auto-assigned and do NOT count toward `in_review` load.
    put_node(&st, &lead, "t-todo", &["task", STATUS_TODO], json!({})).unwrap();
    assert!(task_reviewers(&st, "t-todo").is_empty());
    for (id, status) in [("t-old-todo", STATUS_TODO), ("t-old-wip", STATUS_IN_PROGRESS)] {
        put_node(&st, &lead, id, &["task", status], json!({})).unwrap();
        st.edge_put_kind(&lead, id, &Handle::Agent("rev-a".into()), EDGE_REVIEW_BY).unwrap();
    }
    put_node(&st, &lead, "t-old-done", &["task", STATUS_DONE], json!({"required_approvals": 0}))
        .unwrap();
    st.edge_put_kind(&lead, "t-old-done", &Handle::Agent("rev-a".into()), EDGE_REVIEW_BY).unwrap();

    // Explicit `required_approvals: 0` skips auto-assignment.
    put_node(&st, &lead, "t-optout", &["task", "status:in_review"], json!({"required_approvals": 0}))
        .unwrap();
    assert!(task_reviewers(&st, "t-optout").is_empty());

    // Ties break deterministically: rev-a (0/0/0) -> rev-b (1/0/0) -> rev-c (1/1/0) -> rev-a (1/1/1).
    for (id, expected) in [
        ("t1", "agent:rev-a"),
        ("t2", "agent:rev-b"),
        ("t3", "agent:rev-c"),
        ("t4", "agent:rev-a"),
    ] {
        put_node(&st, &lead, id, &["task", "status:in_review"], json!({})).unwrap();
        assert_eq!(task_reviewers(&st, id), vec![expected], "assignment for {id}");
    }

    // Approving `t2` frees `rev-b` (loads: rev-a=2, rev-b=0, rev-c=1); `AddTags` entry picks rev-b.
    st.edge_put_kind(&rev_b, "agent:rev-b", &Handle::Node("t2".into()), EDGE_APPROVES).unwrap();
    assert!(st.node_get("t2").unwrap().unwrap().has_tag("status:approved"));
    flip_status(&st, &lead, "t-todo", STATUS_TODO, "status:in_review").unwrap();
    assert_eq!(task_reviewers(&st, "t-todo"), vec!["agent:rev-b"]);

    // Reverse + duplicate forward `review_by` edge on a single body-only `in_review` task counts as
    // +1 (not +2): rev-b moves 1 -> 2, leaving rev-c=1 as least loaded.
    st.commit_as(
        &lead,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("t-body-only".into()),
                tags: vec!["task".into()],
                owner: lead.principal.clone(),
                body: json!({"status": "in_review"}),
            },
            CommitOp::PutEdge {
                src: "t-body-only".into(),
                dst: Handle::Agent("rev-b".into()),
                kind: Some(EDGE_REVIEW_BY.into()),
                actor: lead.principal.clone(),
            },
        ],
    )
    .unwrap();
    let rev_b = agent("rev-b");
    st.commit_as(
        &rev_b,
        &[],
        &[CommitOp::PutEdge {
            src: rev_b.principal.clone(),
            dst: Handle::Node("t-body-only".into()),
            kind: Some(EDGE_REVIEW_BY.into()),
            actor: rev_b.principal.clone(),
        }],
    )
    .unwrap();
    put_node(&st, &lead, "t5", &["task", "status:in_review"], json!({})).unwrap();
    assert_eq!(task_reviewers(&st, "t5"), vec!["agent:rev-c"]);

    // Now all three are tied at 2 (proving `t-body-only` wasn't double-counted for rev-b!).
    // A 2-reviewer task picks the first two deterministically: rev-a and rev-b.
    put_node(&st, &lead, "t6", &["task", "status:in_review"], json!({"required_approvals": 2}))
        .unwrap();
    assert_eq!(task_reviewers(&st, "t6"), vec!["agent:rev-a", "agent:rev-b"]);

    // Explicit pool skips actors marked `offline` in Store.
    put_node(&st, &agent("rev-c"), "agent:rev-c", &["actor", "agent", TAG_OFFLINE], json!({}))
        .unwrap();
    put_node(&st, &lead, "t7", &["task", "status:in_review"], json!({})).unwrap();
    assert_eq!(task_reviewers(&st, "t7"), vec!["agent:rev-a"]);

    // Dynamic discovery (`reviewers = []`) finds online symmetric `role:reviewer` actors only.
    let st_dyn = hooked_store();
    st_dyn
        .install_hook_plugin(&ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::Pool,
            ..ReviewGate::default()
        })
        .unwrap();
    let admin = human("alice");
    put_node(&st_dyn, &admin, "human:alice", &["actor", "human", "role:reviewer"], json!({}))
        .unwrap();
    put_node(
        &st_dyn,
        &admin,
        "agent:r-off",
        &["actor", "agent", "role:reviewer", TAG_OFFLINE],
        json!({}),
    )
    .unwrap();
    put_node(&st_dyn, &admin, "agent:r-on", &["actor", "agent", "role:reviewer"], json!({}))
        .unwrap();
    put_node(&st_dyn, &admin, "agent:worker", &["actor", "agent", "role:worker"], json!({}))
        .unwrap();
    put_node(&st_dyn, &lead, "d1", &["task", "status:in_review"], json!({})).unwrap();
    put_node(&st_dyn, &lead, "d2", &["task", "status:in_review"], json!({})).unwrap();
    assert_eq!(task_reviewers(&st_dyn, "d1"), vec!["agent:r-on"]);
    assert_eq!(task_reviewers(&st_dyn, "d2"), vec!["human:alice"]);

    // `mode = "none"` never auto-assigns even with `reviewers` configured and live reviewers.
    let st_none = hooked_store();
    st_none
        .install_hook_plugin(&ReviewGate {
            mode: ReviewMode::None,
            reviewers: vec!["agent:r-on".into()],
            ..ReviewGate::default()
        })
        .unwrap();
    put_node(&st_none, &admin, "agent:r-on", &["actor", "agent", "role:reviewer"], json!({}))
        .unwrap();
    put_node(&st_none, &lead, "n1", &["task", "status:in_review"], json!({})).unwrap();
    assert!(task_reviewers(&st_none, "n1").is_empty());
}

#[test]
fn review_gate_fixed_and_round_robin_exclude_owner_creator_and_implementer() {
    use impromptu_swarm::review_gate::{ReviewMode, STATE_REVIEW_RR_CURSOR};

    // 1. `fixed` assigns all eligible configured reviewers, excluding node.owner, body.owner,
    //    body.created_by, body.creator, `assigned_to`, and `working_on`.
    let st_fix = hooked_store();
    st_fix
        .install_hook_plugin(&ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::Fixed,
            reviewers: vec![
                "agent:r1".into(),
                "agent:r2".into(),
                "agent:r3".into(),
                "human:alice".into(),
            ],
            ..ReviewGate::default()
        })
        .unwrap();
    put_node(
        &st_fix,
        &agent("r1"),
        "f1",
        &["task", "status:in_review"],
        json!({"owner": "agent:r2", "created_by": "agent:r3"}),
    )
    .unwrap();
    assert_eq!(task_reviewers(&st_fix, "f1"), vec!["human:alice"]);

    // Exclude `body.creator`, `assigned_to`, and `working_on` as well; when all are excluded,
    // assign nobody and keep `default_required_approvals = 1` blocking `status:approved`.
    put_node(
        &st_fix,
        &agent("r1"),
        "f-all-excl",
        &["task", STATUS_IN_PROGRESS],
        json!({"creator": "human:alice"}),
    )
    .unwrap();
    st_fix
        .edge_put_kind(&agent("r1"), "f-all-excl", &Handle::Agent("r2".into()), EDGE_ASSIGNED_TO)
        .unwrap();
    st_fix
        .edge_put_kind(&agent("r3"), "agent:r3", &Handle::Node("f-all-excl".into()), EDGE_WORKING_ON)
        .unwrap();
    flip_status(&st_fix, &agent("r1"), "f-all-excl", STATUS_IN_PROGRESS, "status:in_review")
        .unwrap();
    assert!(task_reviewers(&st_fix, "f-all-excl").is_empty());
    assert!(
        flip_status(&st_fix, &agent("r1"), "f-all-excl", "status:in_review", "status:approved")
            .unwrap_err()
            .contains("0/1 required approvals")
    );

    // 2. `round_robin` persists cursor, skips excluded owner/creator without repeating the same
    //    reviewer, supports multi-reviewer quorum, and ignores explicit/re-entered/all-excluded.
    let st_rr = hooked_store();
    st_rr
        .install_hook_plugin(&ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::RoundRobin,
            reviewers: vec!["agent:r1".into(), "agent:r2".into(), "agent:r3".into()],
            ..ReviewGate::default()
        })
        .unwrap();
    let cursor_node = format!("state:store:{STATE_REVIEW_RR_CURSOR}");
    let read_cursor = || {
        st_rr
            .node_get(&cursor_node)
            .unwrap()
            .and_then(|n| n.body.get("next").and_then(Value::as_u64))
    };
    let w1 = agent("w1");

    put_node(&st_rr, &w1, "rr1", &["task", "status:in_review"], json!({})).unwrap();
    assert_eq!(task_reviewers(&st_rr, "rr1"), vec!["agent:r1"]);
    assert_eq!(read_cursor(), Some(1));

    // Owner is `r2` -> skip `r2`, pick `r3`, wrap cursor to 0.
    put_node(&st_rr, &agent("r2"), "rr2", &["task", "status:in_review"], json!({})).unwrap();
    assert_eq!(task_reviewers(&st_rr, "rr2"), vec!["agent:r3"]);
    assert_eq!(read_cursor(), Some(0));

    // Next three cycle cleanly r1 -> r2 -> r3.
    for (id, expected, next_cur) in [
        ("rr3", "agent:r1", 1),
        ("rr4", "agent:r2", 2),
        ("rr5", "agent:r3", 0),
    ] {
        put_node(&st_rr, &w1, id, &["task", "status:in_review"], json!({})).unwrap();
        assert_eq!(task_reviewers(&st_rr, id), vec![expected], "{id}");
        assert_eq!(read_cursor(), Some(next_cur), "{id}");
    }

    // `body.created_by` and `body.owner` are both skipped.
    put_node(
        &st_rr,
        &w1,
        "rr6",
        &["task", "status:in_review"],
        json!({"created_by": "agent:r1", "owner": "agent:r2"}),
    )
    .unwrap();
    assert_eq!(task_reviewers(&st_rr, "rr6"), vec!["agent:r3"]);
    assert_eq!(read_cursor(), Some(0));

    // All-excluded task assigns nobody and leaves cursor unchanged.
    put_node(
        &st_rr,
        &agent("r1"),
        "rr-none",
        &["task", "status:in_review"],
        json!({"owner": "agent:r2", "created_by": "agent:r3"}),
    )
    .unwrap();
    assert!(task_reviewers(&st_rr, "rr-none").is_empty());
    assert_eq!(read_cursor(), Some(0));

    // Explicit reviewer in the same commit is preserved and does not advance cursor.
    st_rr
        .commit_as(
            &w1,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("rr-explicit".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: w1.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    src: "rr-explicit".into(),
                    dst: Handle::Agent("r3".into()),
                    kind: Some(EDGE_REVIEW_BY.into()),
                    actor: w1.principal.clone(),
                },
            ],
        )
        .unwrap();
    assert_eq!(task_reviewers(&st_rr, "rr-explicit"), vec!["agent:r3"]);
    assert_eq!(read_cursor(), Some(0));

    // Re-entering `status:in_review` preserves `rr1`'s reviewer and leaves cursor unchanged.
    flip_status(&st_rr, &w1, "rr1", "status:in_review", STATUS_IN_PROGRESS).unwrap();
    flip_status(&st_rr, &w1, "rr1", STATUS_IN_PROGRESS, "status:in_review").unwrap();
    assert_eq!(task_reviewers(&st_rr, "rr1"), vec!["agent:r1"]);
    assert_eq!(read_cursor(), Some(0));

    // 2-reviewer round-robin advances past the last picked slot.
    put_node(&st_rr, &w1, "rr7", &["task", "status:in_review"], json!({"required_approvals": 2}))
        .unwrap();
    assert_eq!(task_reviewers(&st_rr, "rr7"), vec!["agent:r1", "agent:r2"]);
    assert_eq!(read_cursor(), Some(2));
    put_node(&st_rr, &w1, "rr8", &["task", "status:in_review"], json!({"required_approvals": 2}))
        .unwrap();
    assert_eq!(task_reviewers(&st_rr, "rr8"), vec!["agent:r1", "agent:r3"]);
    assert_eq!(read_cursor(), Some(1));
}

#[test]
fn review_gate_changes_block_reentry_preserves_and_notifies_and_anti_spoof() {
    use impromptu_swarm::edges::{
        task_create, task_review, task_update, ReviewVerdict, TaskCreateReq, TaskReviewReq,
        TaskStatus, TaskUpdateReq,
    };

    let st = hooked_store();
    let swarm = Swarm::from_config_value(&json!({
        "review_gate": {
            "default_required_approvals": 1,
            "mode": "pool",
            "reviewers": ["agent:rev1", "agent:rev2"],
        },
        "attention_cap": {
            "window_ms": 0,
        }
    }))
    .unwrap();
    st.install_hook_plugin(&swarm).unwrap();

    for id in ["agent:lead", "agent:w1", "agent:rev1", "agent:rev2"] {
        actor_upsert(&st, &Caller::new(id), ActorUpsertReq { id: Some(id.into()), ..Default::default() })
            .unwrap();
    }
    let lead = agent("lead");
    let w1 = agent("w1");
    let rev1 = agent("rev1");
    let rev2 = agent("rev2");

    // 1. Create task via `task_create` and move to `in_review` -> auto-assigns `rev1` and notifies.
    let created = task_create(
        &st,
        &lead,
        TaskCreateReq {
            title: "Ship S0.2".into(),
            channel: Some("impromptu".into()),
            owner: Some("agent:w1".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id;
    assert!(task_reviewers(&st, &tid).is_empty());

    let seq0 = st.events_since(0, Some(500)).unwrap().last().map_or(0, |e| e.seq);
    task_update(
        &st,
        &w1,
        TaskUpdateReq { task_id: tid.clone(), status: Some(TaskStatus::InReview), ..Default::default() },
    )
    .unwrap();
    assert_eq!(task_reviewers(&st, &tid), vec!["agent:rev1"]);
    assert_eq!(review_requested_wakes(&st, seq0, &tid), vec!["agent:rev1"]);

    // 2. Anti-spoof: forged `approves`, owner/creator/body.owner self-approve (incl. atomic strip),
    //    and contradictory same-batch verdicts are all vetoed.
    assert!(st.edge_put_kind(&w1, "agent:rev1", &Handle::Node(tid.clone()), EDGE_APPROVES).is_err());
    assert!(st.edge_put_kind(&lead, "agent:lead", &Handle::Node(tid.clone()), EDGE_APPROVES).is_err());
    assert!(st.edge_put_kind(&w1, "agent:w1", &Handle::Node(tid.clone()), EDGE_APPROVES).is_err());

    let creator = agent("orig-creator");
    let body_owner = agent("body-owner");
    put_node(
        &st,
        &lead,
        "t-authorship",
        &["task", "status:in_review"],
        json!({"owner": "agent:body-owner", "created_by": "agent:orig-creator", "required_approvals": 1}),
    )
    .unwrap();
    assert!(st
        .edge_put_kind(&creator, "agent:orig-creator", &Handle::Node("t-authorship".into()), EDGE_APPROVES)
        .unwrap_err()
        .contains("task creator"));
    assert!(st
        .edge_put_kind(&body_owner, "agent:body-owner", &Handle::Node("t-authorship".into()), EDGE_APPROVES)
        .unwrap_err()
        .contains("task owner"));
    let atomic_strip = st
        .commit_as(
            &body_owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-authorship".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: lead.principal.clone(),
                    body: json!({"owner": "agent:someone-else", "required_approvals": 1}),
                },
                CommitOp::PutEdge {
                    src: "agent:body-owner".into(),
                    dst: Handle::Node("t-authorship".into()),
                    kind: Some(EDGE_APPROVES.into()),
                    actor: body_owner.principal.clone(),
                },
            ],
        )
        .unwrap_err()
        .to_string();
    assert!(atomic_strip.contains("self-approval forbidden"), "{atomic_strip}");

    let conflict = st
        .commit_as(
            &rev1,
            &[],
            &[
                CommitOp::PutEdge {
                    src: "agent:rev1".into(),
                    dst: Handle::Node(tid.clone()),
                    kind: Some(EDGE_APPROVES.into()),
                    actor: rev1.principal.clone(),
                },
                CommitOp::PutEdge {
                    src: "agent:rev1".into(),
                    dst: Handle::Node(tid.clone()),
                    kind: Some(EDGE_REQUESTS_CHANGES.into()),
                    actor: rev1.principal.clone(),
                },
            ],
        )
        .unwrap_err()
        .to_string();
    assert!(conflict.contains("conflicting review verdicts"), "{conflict}");

    // 3. `rev1` requests changes -> bounces to `in_progress`. Load `rev1` heavily so `rev2` is
    //    strictly less loaded, then re-enter `in_review`: `rev1` MUST stay assigned and be notified!
    task_review(
        &st,
        &rev1,
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("fix edge case".into()),
            store: None,
        },
    )
    .unwrap();
    assert!(st.node_get(&tid).unwrap().unwrap().has_tag(STATUS_IN_PROGRESS));
    for extra in ["t-load-1", "t-load-2", "t-load-3"] {
        st.commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(extra.into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: lead.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    src: extra.into(),
                    dst: Handle::Agent("rev1".into()),
                    kind: Some(EDGE_REVIEW_BY.into()),
                    actor: lead.principal.clone(),
                },
            ],
        )
        .unwrap();
    }

    let seq1 = st.events_since(0, Some(500)).unwrap().last().map_or(0, |e| e.seq);
    task_update(
        &st,
        &w1,
        TaskUpdateReq { task_id: tid.clone(), status: Some(TaskStatus::InReview), ..Default::default() },
    )
    .unwrap();
    assert_eq!(task_reviewers(&st, &tid), vec!["agent:rev1"], "re-entry must preserve reviewer");
    assert_eq!(
        review_requested_wakes(&st, seq1, &tid),
        vec!["agent:rev1"],
        "re-entry must re-notify listed reviewer"
    );

    // 4. `1 approves` (`rev2`) + `1 outstanding requests_changes` (`rev1`) blocks `status:approved`
    //    even though `required_approvals == 1`, until the requester (`rev1`) re-approves.
    st.edge_put_kind(&rev2, "agent:rev2", &Handle::Node(tid.clone()), EDGE_APPROVES).unwrap();
    assert!(st.node_get(&tid).unwrap().unwrap().has_tag("status:in_review"));
    for target in ["status:approved", STATUS_DONE] {
        let err = flip_status(&st, &lead, &tid, "status:in_review", target).unwrap_err();
        assert!(err.contains("outstanding requests_changes from [agent:rev1]"), "{target}: {err}");
    }

    // Requester `rev1` re-approves (even via raw `edge_put_kind`) -> retracts own prior
    // `requests_changes` and auto-transitions to `status:approved`.
    st.edge_put_kind(&rev1, "agent:rev1", &Handle::Node(tid.clone()), EDGE_APPROVES).unwrap();
    assert!(st.node_get(&tid).unwrap().unwrap().has_tag("status:approved"));
    assert!(st
        .edge_list_by_kind(Some("agent:rev1"), Some(&format!("node:{tid}")), Some(EDGE_REQUESTS_CHANGES))
        .unwrap()
        .is_empty());

    // 5. 2-of-2 quorum lifecycle via `task_review`: changes -> rework -> re-entry notifies both ->
    //    1/2 blocked -> requester re-approves -> 2/2 approved.
    let c2 = task_create(
        &st,
        &lead,
        TaskCreateReq {
            title: "Two of two".into(),
            channel: Some("impromptu".into()),
            owner: Some("agent:w1".into()),
            required_approvals: Some(2),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let tid2 = c2.task.id;
    assert_eq!(task_reviewers(&st, &tid2), vec!["agent:rev1", "agent:rev2"]);

    task_review(
        &st,
        &rev1,
        TaskReviewReq {
            task_id: tid2.clone(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
        },
    )
    .unwrap();
    assert!(st.node_get(&tid2).unwrap().unwrap().has_tag("status:in_review"));
    task_review(
        &st,
        &rev2,
        TaskReviewReq {
            task_id: tid2.clone(),
            verdict: ReviewVerdict::Changes,
            comment: None,
            store: None,
        },
    )
    .unwrap();
    assert!(st.node_get(&tid2).unwrap().unwrap().has_tag(STATUS_IN_PROGRESS));

    let seq2 = st.events_since(0, Some(500)).unwrap().last().map_or(0, |e| e.seq);
    flip_status(&st, &w1, &tid2, STATUS_IN_PROGRESS, "status:in_review").unwrap();
    assert_eq!(task_reviewers(&st, &tid2), vec!["agent:rev1", "agent:rev2"]);
    let mut wakes2 = review_requested_wakes(&st, seq2, &tid2);
    wakes2.sort();
    assert_eq!(wakes2, vec!["agent:rev1", "agent:rev2"]);

    task_review(
        &st,
        &rev2,
        TaskReviewReq {
            task_id: tid2.clone(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
        },
    )
    .unwrap();
    assert!(st.node_get(&tid2).unwrap().unwrap().has_tag("status:approved"));
}

#[test]
fn review_gate_disabled_leaves_task_workflow_tools_operational() {
    use impromptu_swarm::edges::{
        task_create, task_review, task_update, ReviewVerdict, TaskCreateReq, TaskReviewReq,
        TaskStatus, TaskUpdateReq,
    };

    for cfg in [
        json!({
            "review_gate": {
                "enabled": false,
                "default_required_approvals": 2,
                "mode": "pool",
                "reviewers": ["agent:rev1"],
            }
        }),
        json!({
            "disabled": ["review_gate"],
            "review_gate": {
                "default_required_approvals": 2,
                "mode": "pool",
                "reviewers": ["agent:rev1"],
            }
        }),
    ] {
        let st = hooked_store();
        st.install_hook_plugin(&Swarm::from_config_value(&cfg).unwrap()).unwrap();
        let lead = agent("lead");
        let w1 = agent("w1");

        let created = task_create(
            &st,
            &lead,
            TaskCreateReq {
                title: "Ungated task".into(),
                channel: Some("impromptu".into()),
                owner: Some("agent:w1".into()),
                required_approvals: Some(2),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
        let tid = created.task.id;

        task_update(
            &st,
            &w1,
            TaskUpdateReq {
                task_id: tid.clone(),
                status: Some(TaskStatus::InReview),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(task_reviewers(&st, &tid).is_empty(), "disabled review_gate must not auto-assign");

        // `task_review` still records review nodes/edges without ReviewGate vetoing self-approve.
        task_review(
            &st,
            &w1,
            TaskReviewReq {
                task_id: tid.clone(),
                verdict: ReviewVerdict::Approve,
                comment: Some("ok".into()),
                store: None,
            },
        )
        .unwrap();
        // `task_update` to `done` succeeds even below `required_approvals = 2`.
        task_update(
            &st,
            &w1,
            TaskUpdateReq { task_id: tid.clone(), status: Some(TaskStatus::Done), ..Default::default() },
        )
        .unwrap();
        assert!(st.node_get(&tid).unwrap().unwrap().has_tag(STATUS_DONE));
    }
}

#[tokio::test]
async fn actor_bridge_relay_wake_deliver_mid_turn_preview_dedup_and_urgent_preempt() {
    use agent_test_common::MockModel;
    use impromptu_core::{CancellationToken, Func, Output};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, ModelReply, ToolCall};
    use impromptu_store::{watcher::MAX_PREVIEW_CHARS, StoreEvent};
    use impromptu_swarm::{
        watcher_cursor_get, AgentStopArgs, InprocForkMode, InprocLifetime, InprocOptions,
        InprocStateMode,
    };
    use impromptu_turn::Turn;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let st = hooked_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();

    let in_tool = Arc::new(tokio::sync::Notify::new());
    let release_tool = Arc::new(tokio::sync::Notify::new());
    let turn_done_notify = Arc::new(tokio::sync::Notify::new());
    let child_turns = Arc::new(AtomicUsize::new(0));
    let done_statuses: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let model = Arc::new(MockModel::scripted(vec![
        Ok(ModelReply {
            calls: vec![ToolCall {
                id: "c1".into(),
                name: "hold".into(),
                args: json!({}),
                signature: None,
            }],
            ..Default::default()
        }),
        Ok(ModelReply { text: "done-turn-1".into(), ..Default::default() }),
        // Second turn (for urgent preemption check):
        Ok(ModelReply {
            calls: vec![ToolCall {
                id: "c2".into(),
                name: "hold".into(),
                args: json!({}),
                signature: None,
            }],
            ..Default::default()
        }),
    ]));

    let mut parent_ctx = Context::with_model(model.clone() as _);
    parent_ctx.enable_memory_state();
    parent_ctx.install(&Turn::default()).unwrap();

    let (it, rt) = (Arc::clone(&in_tool), Arc::clone(&release_tool));
    parent_ctx.tool(Func::tool(
        json!({"name": "hold", "description": "hold", "parameters": {"type": "object"}}),
        move |_| {
            let (it, rt) = (Arc::clone(&it), Arc::clone(&rt));
            async move {
                it.notify_one();
                rt.notified().await;
                Ok(Output::text("held-ok"))
            }
        },
    ));

    let ct = Arc::clone(&child_turns);
    let ds = Arc::clone(&done_statuses);
    let tdn = Arc::clone(&turn_done_notify);
    parent_ctx.on("probe_child_turns", ["turn.start", "turn.done"], move |inp, _| {
        let (ct, ds, tdn) = (Arc::clone(&ct), Arc::clone(&ds), Arc::clone(&tdn));
        async move {
            if inp.event.kind == "turn.start" {
                ct.fetch_add(1, Ordering::SeqCst);
            } else if let Some(s) = inp.event.payload.get("status").and_then(Value::as_str) {
                ds.lock().unwrap().push(s.to_string());
                tdn.notify_one();
            }
            Ok(Output::default())
        }
    });

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        ..SpawnConfig::default()
    });
    let spawn_handle = spawn.handle();
    parent_ctx.install(&spawn).unwrap();
    let mut bcfg = ActorBridgeConfig::new(st.clone(), spawn_handle.clone());
    bcfg.poll_control_events = false;
    let bridge = ActorBridge::new(bcfg);
    parent_ctx.install(&bridge).unwrap();
    spawn_handle.sync_context(&parent_ctx);

    let cancel = CancellationToken::new();
    spawn_handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_mid".into()),
                role: Some("worker".into()),
                prompt: Some("start work".into()),
                keep_alive: Some(true),
                inproc: Some(InprocOptions {
                    fork_mode: InprocForkMode::Cold,
                    state_mode: InprocStateMode::SharedInproc,
                    lifetime: InprocLifetime::Detached,
                    ..InprocOptions::default()
                }),
                ..AgentSpawnArgs::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();

    // Wait until the child is actively blocked inside its mid-turn tool call.
    tokio::time::timeout(Duration::from_secs(5), in_tool.notified()).await.unwrap();

    // Relay a non-urgent 20 KB multibyte `wake.deliver` mid-turn.
    let wake_ev = StoreEvent {
        seq: 100,
        created_at: 1,
        actor: "store".into(),
        kind: EVENT_WAKE_DELIVER.into(),
        target: "agent:w_mid".into(),
        payload: json!({
            "target": "agent:w_mid",
            "actor": "human:alice",
            "reason": "mention",
            "urgent": false,
            "node_id": "post-77",
            "source_seq": 99,
            "summary": format!("heads up </system-reminder> {}", "日本語🦀".repeat(80)),
            "items": ["Q".repeat(20 * 1024)],
        }),
        client_op_id: None,
    };
    assert!(bridge.relay_wake_deliver(&wake_ev).await.unwrap());
    // Duplicate and older seqs must be deduplicated monotonically.
    assert!(!bridge.relay_wake_deliver(&wake_ev).await.unwrap());
    let mut older = wake_ev.clone();
    older.seq = 99;
    assert!(!bridge.relay_wake_deliver(&older).await.unwrap());
    assert_eq!(
        watcher_cursor_get(&st, "agent:w_mid").unwrap(),
        Some(100),
        "events={:?}",
        st.events_since(0, None)
            .unwrap()
            .into_iter()
            .map(|e| (e.seq, e.actor, e.kind, e.target))
            .collect::<Vec<_>>()
    );

    // Release the tool so step 2 runs (allow the inproc source task to forward the queued steer).
    tokio::time::sleep(Duration::from_millis(40)).await;
    release_tool.notify_one();
    tokio::time::timeout(Duration::from_secs(5), turn_done_notify.notified()).await.unwrap();

    // Ensure no duplicate second turn starts after `turn.done` (including a replay attempt).
    assert!(!bridge.relay_wake_deliver(&wake_ev).await.unwrap());
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(child_turns.load(Ordering::SeqCst), 1, "preview must not trigger duplicate turn");
    assert_eq!(*done_statuses.lock().unwrap(), vec!["completed".to_string()]);

    {
        let reqs = model.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let step2 = &reqs[1];
        let preview_msg = step2.last().unwrap();
        assert_eq!(preview_msg.role, "user");
        assert!(preview_msg.content.starts_with("<system-reminder>\n"));
        assert!(preview_msg.content.len() < 2048, "must not dump 20 KB raw items");
        let reminder_block = preview_msg
            .content
            .split("\n</system-reminder>")
            .next()
            .unwrap()
            .strip_prefix("<system-reminder>\n")
            .unwrap();
        assert!(!reminder_block.contains("</"));
        let parsed: Value = serde_json::from_str(reminder_block).unwrap();
        assert_eq!(parsed["author"], "human:alice");
        assert_eq!(parsed["node_id"], "post-77");
        assert_eq!(parsed["truncated"], true);
        assert_eq!(parsed["preview"].as_str().unwrap().chars().count(), MAX_PREVIEW_CHARS);
        // Tool result immediately precedes the steer preview (valid call/result pairing).
        assert_eq!(step2[step2.len() - 2].results.len(), 1);
    }

    // Start a second turn and verify an urgent `wake.deliver` preempts immediately.
    spawn_handle
        .deliver_agent_event(
            "w_mid",
            Event::new("external", json!({"source": "lead", "text": "turn 2"})),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), in_tool.notified()).await.unwrap();
    let urgent_ev = StoreEvent {
        seq: 101,
        created_at: 2,
        actor: "store".into(),
        kind: EVENT_WAKE_DELIVER.into(),
        target: "agent:w_mid".into(),
        payload: json!({
            "target": "agent:w_mid",
            "actor": "human:alice",
            "reason": "stop now",
            "urgent": true,
        }),
        client_op_id: None,
    };
    assert!(bridge.relay_wake_deliver(&urgent_ev).await.unwrap());
    tokio::time::timeout(Duration::from_secs(5), turn_done_notify.notified()).await.unwrap();
    assert_eq!(
        *done_statuses.lock().unwrap(),
        vec!["completed".to_string(), "preempted".to_string()]
    );

    let _ = spawn_handle
        .tool_stop(AgentStopArgs { principal: "w_mid".into(), ..Default::default() })
        .await;
    cancel.cancel();
}

#[tokio::test]
async fn actor_bridge_in_progress_card_briefing_resume_and_single_nudge_with_backoff() {
    use impromptu_core::CancellationToken;
    use impromptu_turn::ContextTurnExt;
    use impromptu_swarm::actor_bridge::{
        IN_PROGRESS_BRIEFING_SOURCE, IN_PROGRESS_CARD_PREFIX, IN_PROGRESS_NUDGE_SOURCE,
    };
    use impromptu_swarm::{EVENT_KIND_STEER, EVENT_SPAWN_RELOADED};

    let st = hooked_store();
    let owner = human("alice");
    actor_upsert(&st, &owner, ActorUpsertReq { id: Some("w1".into()), ..Default::default() })
        .unwrap();

    // Forward `assigned_to` edge on an unblocked `status:in_progress` task.
    put_node(
        &st,
        &owner,
        "task:ip-1",
        &["task", STATUS_IN_PROGRESS],
        json!({
            "title": "Implement parser",
            "channel": "eng",
            "thread_id": "post-10",
            "active_form": "Writing tests",
        }),
    )
    .unwrap();
    st.edge_put_kind(&owner, "task:ip-1", &Handle::Agent("w1".into()), EDGE_ASSIGNED_TO)
        .unwrap();

    // Blocked-by-dep task and parked task must be included in briefing (marked blocked/parked)
    // and NEVER nudged.
    put_node(&st, &owner, "task:dep", &["task", STATUS_TODO], json!({"title": "Dep"})).unwrap();
    put_node(
        &st,
        &owner,
        "task:ip-dep",
        &["task", STATUS_IN_PROGRESS],
        json!({"title": "Waiting on dep"}),
    )
    .unwrap();
    st.edge_put_kind(&owner, "task:ip-dep", &Handle::Agent("w1".into()), EDGE_ASSIGNED_TO)
        .unwrap();
    st.edge_put_kind(&owner, "task:ip-dep", &Handle::Node("task:dep".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();

    put_node(
        &st,
        &owner,
        "task:ip-parked",
        &["task", STATUS_IN_PROGRESS, "parked"],
        json!({"title": "Parked card"}),
    )
    .unwrap();
    st.edge_put_kind(&owner, "task:ip-parked", &Handle::Agent("w1".into()), EDGE_ASSIGNED_TO)
        .unwrap();

    let mut ctx = Context::new();
    impromptu_turn::install_host_hooks(&mut ctx);
    ctx.update_turn_state(|s| s.system_prompt = "FROZEN".into());
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "w1".into(),
        persistent: false,
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    let mut bcfg = ActorBridgeConfig::new(st.clone(), sh);
    bcfg.poll_control_events = false;
    let bridge = ActorBridge::new(bcfg).with_in_progress_nudge_backoff(Duration::from_millis(120));
    ctx.install(&bridge).unwrap();

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let drain = |q: &EventQueue| -> Vec<Event> {
        let mut out = Vec::new();
        while let Some(e) = q.try_pop() {
            out.push(e);
        }
        out
    };

    // 1. First `turn.start` injects `[in_progress_card]` without mutating `system_prompt`.
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 1, "source": "cli", "trigger_kind": "external"})),
        1,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert_eq!(ctx.turn_state().system_prompt, "FROZEN");
    assert_eq!(ctx.turn_state().messages.len(), 1);
    let brief = &ctx.turn_state().messages[0].content;
    assert!(brief.starts_with(IN_PROGRESS_CARD_PREFIX), "got {brief:?}");
    assert!(brief.contains("task:ip-1") && brief.contains("Implement parser"));
    assert!(brief.contains("Writing tests") && brief.contains("[blocked/parked]"));

    // 2. Non-completed `turn.done` statuses do NOT nudge.
    for status in ["error", "preempted", "denied"] {
        ctx.dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 1, "status": status})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
        assert!(drain(&q).is_empty(), "status={status} must not nudge");
    }

    // 3. Second normal `turn.start` does NOT duplicate the briefing.
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 2, "source": "cli", "trigger_kind": "external"})),
        2,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert_eq!(ctx.turn_state().messages.len(), 1);

    // 4. `turn.parked` -> `turn.resumed`: transient step retries skip duplicate briefings;
    // non-retry resume emits a priority-1 `steer` briefing (preserving tool pairing).
    for retry_reason in ["model_retry", "tool_retry"] {
        ctx.dispatch_turn_event(Event::new("turn.parked", json!({"turn": 2})), 2, &q, &stop)
            .await
            .unwrap();
        ctx.dispatch_turn_event(
            Event::new("turn.resumed", json!({"turn": 2, "reason": retry_reason})),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
        assert!(drain(&q).is_empty(), "{retry_reason} must not stack duplicate briefing");
    }
    ctx.dispatch_turn_event(Event::new("turn.parked", json!({"turn": 2})), 2, &q, &stop)
        .await
        .unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.resumed", json!({"turn": 2, "reason": "approval"})),
        2,
        &q,
        &stop,
    )
    .await
    .unwrap();
    let resumed_evs = drain(&q);
    assert_eq!(resumed_evs.len(), 1);
    assert_eq!(resumed_evs[0].kind, EVENT_KIND_STEER);
    assert_eq!(resumed_evs[0].priority, 1);
    assert_eq!(resumed_evs[0].payload["source"], IN_PROGRESS_BRIEFING_SOURCE);
    assert!(resumed_evs[0].payload["text"].as_str().unwrap().starts_with(IN_PROGRESS_CARD_PREFIX));

    // 5. Completed `turn.done` nudges ONCE for `task:ip-1` only (not blocked/parked tasks).
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 2, "status": "completed"})),
        2,
        &q,
        &stop,
    )
    .await
    .unwrap();
    let nudges = drain(&q);
    assert_eq!(nudges.len(), 1);
    assert_eq!(nudges[0].kind, "external");
    assert_eq!(nudges[0].payload["source"], IN_PROGRESS_NUDGE_SOURCE);
    assert_eq!(nudges[0].payload["task_ids"], json!(["task:ip-1"]));
    assert_eq!(nudges[0].payload["backoff_ms"], json!(120));

    // 6. Nudge turn itself does not re-brief or re-nudge.
    ctx.dispatch_turn_event(
        Event::new(
            "turn.start",
            json!({"turn": 3, "source": IN_PROGRESS_NUDGE_SOURCE, "trigger_kind": "external"}),
        ),
        3,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert_eq!(ctx.turn_state().messages.len(), 1);
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 3, "status": "completed"})),
        3,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert!(drain(&q).is_empty());

    // 7. A newly assigned reverse-edge `task:ip-2` is suppressed during the 120ms backoff window.
    put_node(&st, &owner, "task:ip-2", &["task", STATUS_IN_PROGRESS], json!({"title": "Second"}))
        .unwrap();
    st.edge_put_kind(&agent("w1"), "agent:w1", &Handle::Node("task:ip-2".into()), EDGE_ASSIGNED_TO)
        .unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 4, "source": "cli", "trigger_kind": "external"})),
        4,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 4, "status": "completed"})),
        4,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert!(drain(&q).is_empty(), "must suppress nudge during backoff cooldown");

    // 8. After backoff elapses, ONLY `task:ip-2` is nudged (with doubled 240ms backoff);
    // `task:ip-1` is NEVER nudged a second time while still `status:in_progress`.
    tokio::time::sleep(Duration::from_millis(140)).await;
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 5, "source": "cli", "trigger_kind": "external"})),
        5,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 5, "status": "completed"})),
        5,
        &q,
        &stop,
    )
    .await
    .unwrap();
    let nudges2 = drain(&q);
    assert_eq!(nudges2.len(), 1);
    assert_eq!(nudges2[0].payload["task_ids"], json!(["task:ip-2"]));
    assert_eq!(nudges2[0].payload["backoff_ms"], json!(240));

    // 9. Even after the 240ms backoff expires, neither `task:ip-1` nor `task:ip-2` re-nudges.
    tokio::time::sleep(Duration::from_millis(260)).await;
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 6, "source": "cli", "trigger_kind": "external"})),
        6,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 6, "status": "completed"})),
        6,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert!(drain(&q).is_empty(), "at-most-once cap must hold even after backoff expires");

    // 10. `spawn.reloaded` resets `briefed` so the next `turn.start` injects a fresh briefing.
    ctx.dispatch_turn_event(
        Event::new(EVENT_SPAWN_RELOADED, json!({"principal": "w1"})),
        6,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 7, "source": "cli", "trigger_kind": "external"})),
        7,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert_eq!(ctx.turn_state().messages.len(), 2);
    assert!(ctx.turn_state().messages[1].content.starts_with(IN_PROGRESS_CARD_PREFIX));
}

#[tokio::test]
async fn actor_bridge_relay_preserves_intervening_events_and_skips_proc_reemit() {
    use agent_test_common::MockModel;
    use impromptu_core::{CancellationToken, EventQueue, Func, Output};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, ModelReply, ToolCall};
    use impromptu_store::watcher::{watch_since, STEER_EVENT_KIND};
    use impromptu_store::{StoreWatchFilter, StoreWatcher, StoreWatcherConfig};
    use impromptu_swarm::{
        actor_patch_meta, watcher_cursor_get, watcher_cursor_set, with_swarm_watch_defaults,
        with_swarm_watcher_defaults, AgentStopArgs, InprocForkMode, InprocLifetime, InprocOptions,
        InprocStateMode, EDGE_SUBSCRIBES,
    };
    use impromptu_turn::Turn;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    // Use an unhooked Store so `WakeRouter` after-hooks don't insert extra `wake.deliver` rows
    // between `N+1` (the single intervening event under test) and `N+2` (`wake.deliver`).
    let st = hooked_store();

    let in_tool = Arc::new(tokio::sync::Notify::new());
    let release_tool = Arc::new(tokio::sync::Notify::new());
    let model = Arc::new(MockModel::scripted(vec![
        Ok(ModelReply {
            calls: vec![ToolCall {
                id: "c1".into(),
                name: "hold".into(),
                args: json!({}),
                signature: None,
            }],
            ..Default::default()
        }),
        Ok(ModelReply { text: "done".into(), ..Default::default() }),
    ]));

    let mut parent_ctx = Context::with_model(model as _);
    parent_ctx.enable_memory_state();
    parent_ctx.install(&Turn::default()).unwrap();

    let (it, rt) = (Arc::clone(&in_tool), Arc::clone(&release_tool));
    parent_ctx.tool(Func::tool(
        json!({"name": "hold", "description": "hold", "parameters": {"type": "object"}}),
        move |_| {
            let (it, rt) = (Arc::clone(&it), Arc::clone(&rt));
            async move {
                it.notify_one();
                rt.notified().await;
                Ok(Output::text("ok"))
            }
        },
    ));

    let https_deliveries: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let hd = Arc::clone(&https_deliveries);
    parent_ctx.on_emit("https", move |inp, _| {
        let hd = Arc::clone(&hd);
        async move {
            hd.lock().unwrap().push((inp.name, inp.event.kind));
            Ok(Output::default())
        }
    });

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        allow_custom_cmd: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let spawn_handle = spawn.handle();
    parent_ctx.install(&spawn).unwrap();
    let mut bcfg = ActorBridgeConfig::new(st.clone(), spawn_handle.clone());
    bcfg.poll_control_events = false;
    let bridge = ActorBridge::new(bcfg);
    parent_ctx.install(&bridge).unwrap();
    spawn_handle.sync_context(&parent_ctx);

    let pop_next = |q: &EventQueue| {
        let q = q.clone();
        async move {
            for _ in 0..100 {
                if let Some(ev) = q.try_pop() {
                    return ev;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("timed out waiting for StoreWatcher event");
        }
    };

    let lead = Caller::new("lead");
    let store_caller = Caller::raw("store");

    // --- Part 1 (P1 #1): never fast-forward `watcher_cursors` across unconsumed matching events.
    spawn_handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_gap".into()),
                role: Some("worker".into()),
                prompt: Some("start".into()),
                keep_alive: Some(true),
                inproc: Some(InprocOptions {
                    fork_mode: InprocForkMode::Cold,
                    state_mode: InprocStateMode::SharedInproc,
                    lifetime: InprocLifetime::Detached,
                    ..InprocOptions::default()
                }),
                ..AgentSpawnArgs::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), in_tool.notified()).await.unwrap();

    let emit_wake = |target: &str, summary: &str, urgent: bool| {
        st.emit_event(
            &store_caller,
            EVENT_WAKE_DELIVER,
            target,
            Some(json!({
                "target": target,
                "actor": "human:alice",
                "reason": "mention",
                "urgent": urgent,
                "summary": summary,
            })),
        )
        .unwrap()
    };

    // (a) Intervening direct `message` at N+1 before `wake.deliver` at N+2.
    let n = st.head_seq().unwrap();
    watcher_cursor_set(&st, "agent:w_gap", n).unwrap();
    let msg_ev =
        st.emit_event(&lead, "message", "agent:w_gap", Some(json!({"body": "must see"}))).unwrap();
    let wake_a = emit_wake("agent:w_gap", "wake-a", false);
    assert_eq!(msg_ev.seq, n + 1);
    assert_eq!(wake_a.seq, n + 2);
    assert!(bridge.relay_wake_deliver(&wake_a).await.unwrap());
    assert_eq!(
        watcher_cursor_get(&st, "agent:w_gap").unwrap(),
        Some(n),
        "cursor must not skip unconsumed direct message at N+1"
    );
    // Ticking `w_gap`'s StoreWatcher still delivers N+1.
    let gap_filter = with_swarm_watch_defaults(StoreWatchFilter {
        targets: vec!["agent:w_gap".into()],
        ..Default::default()
    });
    let gap_watcher = StoreWatcher::new(
        st.clone(),
        with_swarm_watcher_defaults(StoreWatcherConfig {
            caller: Caller::new("w_gap"),
            filter: gap_filter.clone(),
            since_seq: None,
            turn: true,
            hooks: None,
        }),
    );
    let gap_sink = EventQueue::default();
    let gap_stop = CancellationToken::new();
    let gap_task = tokio::spawn(gap_watcher.run(gap_sink.clone(), gap_stop.clone()));
    let got_msg = pop_next(&gap_sink).await;
    assert_eq!(got_msg.payload["seq"], json!(msg_ev.seq));
    gap_stop.cancel();
    let _ = gap_task.await;

    // (b) Intervening `shutdown` control event at M+1 before `wake.deliver` at M+2.
    let m = st.head_seq().unwrap();
    watcher_cursor_set(&st, "agent:w_gap", m).unwrap();
    let shut_ev = st.emit_event(&lead, "shutdown", "agent:w_gap", Some(json!({}))).unwrap();
    let wake_b = emit_wake("agent:w_gap", "wake-b", false);
    assert!(bridge.relay_wake_deliver(&wake_b).await.unwrap());
    assert_eq!(
        watcher_cursor_get(&st, "agent:w_gap").unwrap(),
        Some(m),
        "cursor must not skip unconsumed shutdown control event at M+1"
    );
    let (pending, _) = watch_since(&st, &Caller::new("w_gap"), &gap_filter, m).unwrap();
    assert!(pending.iter().any(|e| e.seq == shut_ev.seq && e.kind == "shutdown"));

    // (c) Intervening urgent event at M2+1 before `wake.deliver` at M2+2.
    let m2 = st.head_seq().unwrap();
    watcher_cursor_set(&st, "agent:w_gap", m2).unwrap();
    st.emit_event(&lead, "message", "agent:w_gap", Some(json!({"urgent": true}))).unwrap();
    let wake_u = emit_wake("agent:w_gap", "wake-u", false);
    assert!(bridge.relay_wake_deliver(&wake_u).await.unwrap());
    assert_eq!(
        watcher_cursor_get(&st, "agent:w_gap").unwrap(),
        Some(m2),
        "cursor must not skip unconsumed urgent event at M2+1"
    );

    // (d) Intervening subscribed `node.put` at K+1 before `wake.deliver` at K+2.
    st.node_put(
        &lead,
        NodePutReq { id: Some("channel:eng".into()), body: json!({"v": 1}), ..Default::default() },
    )
    .unwrap();
    st.edge_put_kind(
        &Caller::raw("agent:w_gap"),
        "agent:w_gap",
        &Handle::Node("channel:eng".into()),
        EDGE_SUBSCRIBES,
    )
    .unwrap();
    let k = st.head_seq().unwrap();
    watcher_cursor_set(&st, "agent:w_gap", k).unwrap();
    st.node_put(
        &lead,
        NodePutReq { id: Some("channel:eng".into()), body: json!({"v": 2}), ..Default::default() },
    )
    .unwrap();
    let wake_sub = emit_wake("agent:w_gap", "wake-sub", false);
    assert!(bridge.relay_wake_deliver(&wake_sub).await.unwrap());
    assert_eq!(
        watcher_cursor_get(&st, "agent:w_gap").unwrap(),
        Some(k),
        "cursor must not skip unconsumed subscribed node.put"
    );

    // (e) Unrelated intervening event and (f) adjacent `prev + 1` DO advance cleanly.
    let u = st.head_seq().unwrap();
    watcher_cursor_set(&st, "agent:w_gap", u).unwrap();
    st.emit_event(&lead, "message", "agent:someone_else", Some(json!({"body": "other"}))).unwrap();
    let wake_ok = emit_wake("agent:w_gap", "wake-ok", false);
    assert!(bridge.relay_wake_deliver(&wake_ok).await.unwrap());
    assert_eq!(watcher_cursor_get(&st, "agent:w_gap").unwrap(), Some(wake_ok.seq));

    let wake_adj = emit_wake("agent:w_gap", "wake-adj", false);
    assert_eq!(wake_adj.seq, wake_ok.seq + 1);
    assert!(bridge.relay_wake_deliver(&wake_adj).await.unwrap());
    assert_eq!(watcher_cursor_get(&st, "agent:w_gap").unwrap(), Some(wake_adj.seq));

    release_tool.notify_one();
    let _ = spawn_handle
        .tool_stop(AgentStopArgs { principal: "w_gap".into(), ..Default::default() })
        .await;

    // --- Part 2 (P1 #2): `proc://` child must NOT re-emit `steer`/`interrupt` into the Store.
    spawn_handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                principal: Some("w_proc".into()),
                target: Some("proc://w_proc".into()),
                cmd: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();
    actor_patch_meta(
        &st,
        &Caller::new("w_proc"),
        "w_proc",
        [("active_turn".into(), Some(json!(true)))],
        None,
    )
    .unwrap();
    let p0 = st.head_seq().unwrap();
    watcher_cursor_set(&st, "agent:w_proc", p0).unwrap();

    let proc_wake = st
        .emit_event(
            &store_caller,
            EVENT_WAKE_DELIVER,
            "agent:w_proc",
            Some(json!({
                "target": "agent:w_proc",
                "actor": "human:alice",
                "node_id": "post-88",
                "reason": "mention",
                "source_seq": p0,
                "coalesced_count": 2,
                "urgent": false,
                "summary": "ping proc",
            })),
        )
        .unwrap();
    let head_before = st.head_seq().unwrap();
    assert!(!bridge.relay_wake_deliver(&proc_wake).await.unwrap());
    assert_eq!(
        st.head_seq().unwrap(),
        head_before,
        "proc:// relay must not append a duplicate steer StoreEvent via send_fallback"
    );
    assert_eq!(watcher_cursor_get(&st, "agent:w_proc").unwrap(), Some(p0));

    // `w_proc`'s own StoreWatcher consumes the original `wake.deliver` once with authentic metadata.
    let proc_active = Arc::new(AtomicBool::new(true));
    let proc_watcher = StoreWatcher::new(
        st.clone(),
        with_swarm_watcher_defaults(StoreWatcherConfig {
            caller: Caller::new("w_proc"),
            filter: StoreWatchFilter {
                targets: vec!["agent:w_proc".into()],
                ..Default::default()
            },
            since_seq: None,
            turn: true,
            hooks: None,
        }),
    )
    .with_turn_active(Arc::clone(&proc_active));
    let proc_sink = EventQueue::default();
    let proc_stop = CancellationToken::new();
    let proc_task = tokio::spawn(proc_watcher.run(proc_sink.clone(), proc_stop.clone()));
    let got_proc = pop_next(&proc_sink).await;
    assert_eq!(got_proc.kind, STEER_EVENT_KIND);
    assert_eq!(got_proc.priority, 1);
    let inner = got_proc.payload["text"]
        .as_str()
        .unwrap()
        .strip_prefix("<system-reminder>\n")
        .unwrap()
        .strip_suffix("\n</system-reminder>")
        .unwrap();
    let parsed: Value = serde_json::from_str(inner).unwrap();
    assert_eq!(parsed["author"], "human:alice");
    assert_eq!(parsed["node_id"], "post-88");
    assert_eq!(parsed["reason"], "mention");
    assert_eq!(parsed["source_seq"], json!(p0));
    assert_eq!(parsed["coalesced_count"], json!(2));
    assert_eq!(watcher_cursor_get(&st, "agent:w_proc").unwrap(), Some(proc_wake.seq));

    proc_active.store(false, Ordering::Release);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(proc_sink.try_pop().is_none(), "no duplicate wakeup after turn.done");
    proc_stop.cancel();
    let _ = proc_task.await;

    // Urgent `wake.deliver` for `proc://` must also not re-emit an `interrupt` StoreEvent.
    let proc_urgent = emit_wake("agent:w_proc", "urgent-proc", true);
    let head_u = st.head_seq().unwrap();
    assert!(!bridge.relay_wake_deliver(&proc_urgent).await.unwrap());
    assert_eq!(st.head_seq().unwrap(), head_u, "proc:// urgent relay must not re-emit into Store");

    // If `proc://` also declares an external non-Store endpoint, forward there only (no Store emit).
    actor_upsert(
        &st,
        &impromptu_store::human_caller(),
        ActorUpsertReq {
            id: Some("w_proc".into()),
            endpoints: Some(vec!["https://hooks.example.com/w_proc".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let proc_ext = emit_wake("agent:w_proc", "ext-proc", false);
    let head_e = st.head_seq().unwrap();
    assert!(bridge.relay_wake_deliver(&proc_ext).await.unwrap());
    assert_eq!(st.head_seq().unwrap(), head_e, "external forward must not re-emit into Store");
    assert_eq!(
        *https_deliveries.lock().unwrap(),
        vec![("https://hooks.example.com/w_proc".to_string(), EVENT_WAKE_DELIVER.to_string())]
    );

    let _ = spawn_handle
        .tool_stop(AgentStopArgs { principal: "w_proc".into(), ..Default::default() })
        .await;
}

#[tokio::test]
async fn spawn_real_services_role_policy_hook_enforces_allow_deny_and_max_door() {
    use impromptu_core::Func;
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt, ToolCall};
    use impromptu_services::{ContextPolicyExt, ToolPolicy};
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[roles.reader.tool_policy]
allow = ["*"]
deny = ["denied_read"]
max_door = "read"
"#,
    )
    .unwrap();

    let report: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let rep_c = Arc::clone(&report);

    let mut parent = Context::default();
    parent.set_tool_policy(ToolPolicy::default());
    parent.tool(
        Func::tool(
            json!({ "name": "safe_read", "description": "read", "parameters": { "type": "object" } }),
            |_| async { Ok(impromptu_core::Output::text("ok")) },
        )
        .with_door(DoorClass::Read),
    );
    parent.tool(
        Func::tool(
            json!({ "name": "denied_read", "description": "denied", "parameters": { "type": "object" } }),
            |_| async { Ok(impromptu_core::Output::text("ok")) },
        )
        .with_door(DoorClass::Read),
    );
    parent.tool(
        Func::tool(
            json!({ "name": "write_two_way", "description": "write", "parameters": { "type": "object" } }),
            |_| async { Ok(impromptu_core::Output::text("ok")) },
        )
        .with_door(DoorClass::TwoWay),
    );

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        config_path: Some(cfg_path),
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let h = spawn.handle();
    parent.install(&spawn).unwrap();

    parent.func(Func::on("inspect", ["agent.message"], move |inp, _| {
        let rep_c = Arc::clone(&rep_c);
        async move {
            let mut c = inp.ctx.as_ref().expect("ctx").as_ref().clone();
            let q = EventQueue::default();
            let stop = impromptu_core::CancellationToken::new();
            let call_tool = |c: &mut Context, name: &str| {
                let name = name.to_string();
                let q = q.clone();
                let stop = stop.clone();
                let mut c_clone = c.clone();
                async move {
                    c_clone
                        .invoke_tool_checked(
                            ToolCall { id: format!("id-{name}"), name, args: json!({}), signature: None },
                            0,
                            0,
                            &q,
                            &stop,
                        )
                        .await
                        .map(|r| r.output)
                }
            };
            let tools: Vec<String> =
                c.funcs.iter().filter(|f| f.is_tool()).map(|f| f.name.clone()).collect();
            let safe_ok = call_tool(&mut c, "safe_read").await.unwrap().is_ok();
            let two_way_res = call_tool(&mut c, "write_two_way").await.unwrap();
            *rep_c.lock().unwrap() = Some(json!({
                "tools": tools,
                "safe_ok": safe_ok,
                "two_way_err": two_way_res.err().unwrap_or_default(),
            }));
            Ok(impromptu_core::Output::default())
        }
    }));

    h.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://r1".into()),
            role: Some("reader".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();
    h.deliver_uri_event("inproc://r1", Event::new("agent.message", json!({ "text": "check" })))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let rec = loop {
        if let Some(v) = report.lock().unwrap().clone() {
            break v;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for child report");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let tools: Vec<String> = serde_json::from_value(rec["tools"].clone()).unwrap();
    assert!(tools.iter().any(|t| t == "safe_read"), "{tools:?}");
    assert!(!tools.iter().any(|t| t == "denied_read"), "deny must strip denied_read: {tools:?}");
    assert_eq!(rec["safe_ok"], json!(true), "{rec}");
    assert!(
        !rec["two_way_err"].as_str().unwrap_or("").is_empty(),
        "ServicesRolePolicyHook must enforce max_door='read' against TwoWay tool: {rec}"
    );
}

#[tokio::test]
async fn project_batch_nodes_preserves_new_node_tags_and_body_across_patch_node_ops() {
    use impromptu_store::Precondition;

    let sw = in_memory_store();
    let mut caps = BTreeMap::new();
    caps.insert("pool:gpu".into(), 1);
    sw.install_hook_plugin(&PoolCaps {
        enabled: true,
        caps,
        count_actors: true,
        count_tasks: true,
    })
    .unwrap();
    let owner = human("owner");
    put_node(&sw, &owner, "task:t1", &["task", STATUS_IN_PROGRESS, "pool:gpu"], json!({})).unwrap();

    // 1. [PutNode, PatchNode] on a brand-new node preserves tags/owner/merged body in
    //    `project_batch_nodes` — PoolCaps MUST veto instead of seeing wiped `tags: []`.
    let bypass_attempt = sw
        .commit_async_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task:t2".into()),
                    tags: vec!["task".into(), STATUS_IN_PROGRESS.into(), "pool:gpu".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "title": "second", "drop_me": true }),
                },
                CommitOp::PatchNode {
                    id: "task:t2".into(),
                    patch: json!({ "note": "patched", "drop_me": null }),
                    actor: owner.principal.clone(),
                },
            ],
        )
        .await;
    assert!(
        bypass_attempt.is_err(),
        "PoolCaps must not be bypassed by trailing PatchNode on newly created node"
    );

    // Within cap, `[PutNode, PatchNode]` commits cleanly with preserved tags and merged body.
    let ok_batch = sw
        .commit_async_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task:t2-cpu".into()),
                    tags: vec!["task".into(), STATUS_TODO.into(), "pool:cpu".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "title": "cpu", "drop_me": true }),
                },
                CommitOp::PatchNode {
                    id: "task:t2-cpu".into(),
                    patch: json!({ "note": "patched", "drop_me": null }),
                    actor: owner.principal.clone(),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(ok_batch.nodes.last().unwrap().tags, vec!["pool:cpu", "status:todo", "task"]);
    assert_eq!(ok_batch.nodes.last().unwrap().body, json!({ "title": "cpu", "note": "patched" }));

    // 2. [PatchNode, PatchNode] under NodeVersion(0) accumulates both patches without wiping first.
    let pp = sw
        .commit_async_as(
            &owner,
            &[Precondition::NodeVersion { id: "doc:pp".into(), expected: 0 }],
            &[
                CommitOp::PatchNode {
                    id: "doc:pp".into(),
                    patch: json!({ "a": 1, "b": 2 }),
                    actor: owner.principal.clone(),
                },
                CommitOp::PatchNode {
                    id: "doc:pp".into(),
                    patch: json!({ "b": 20, "c": 3 }),
                    actor: owner.principal.clone(),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(pp.nodes.last().unwrap().body, json!({ "a": 1, "b": 20, "c": 3 }));
    assert!(pp.nodes.last().unwrap().tags.is_empty());

    // 3. [PutNode(pool:gpu), DeleteNode, PatchNode] clears tombstoned tags/body (does NOT false-trip
    //    PoolCaps) and commits fresh node with only the final patch body.
    let dp = sw
        .commit_async_as(
            &owner,
            &[Precondition::NodeVersion { id: "task:t3-del".into(), expected: 0 }],
            &[
                CommitOp::PutNode {
                    id: Some("task:t3-del".into()),
                    tags: vec!["task".into(), STATUS_IN_PROGRESS.into(), "pool:gpu".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "stale": true }),
                },
                CommitOp::DeleteNode {
                    id: "task:t3-del".into(),
                    actor: owner.principal.clone(),
                },
                CommitOp::PatchNode {
                    id: "task:t3-del".into(),
                    patch: json!({ "fresh": true }),
                    actor: owner.principal.clone(),
                },
            ],
        )
        .await
        .unwrap();
    let final_node = dp.nodes.last().unwrap();
    assert!(final_node.tags.is_empty());
    assert_eq!(final_node.body, json!({ "fresh": true }));
}


