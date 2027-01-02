//! Integration tests for the slim standing-lead KV-cache prefix-fork runtime (`role_fork.rs`):
//! fail-closed config parsing, idle-trunk direct delivery, busy-trunk parallel prefix-fork with
//! `--fork-from` / `--fork-turn` / `--fork-prefix`, same-thread FIFO serialization, `max_forks`
//! cap, internal-wake gating, crash recovery wake, snapshot round-trip, and zero `fork_receipt`
//! Store nodes minted across the entire lifecycle.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use support::wire_store_agent_lifecycle;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::{Context, EventQueue, Plugin};
use impromptu_store::{in_memory_store, Caller, NodePutReq, NodeQuery, Store, StoreEvent};
use impromptu_swarm::activity::{
    META_ACTIVE_NODE, META_ACTIVE_THREAD, META_ACTIVE_TURN,
};
use impromptu_swarm::{
    actor_get, actor_patch_meta, actor_upsert, derive_state_home_from_tape_path, fork_of_tag, fork_prefix_snapshot_path, is_fork_actor,
    is_fork_actor_retired, load_fork_prefix_snapshot, record_actor_turn_checkpoint,
    write_fork_prefix_snapshot, ActorBridge, ActorBridgeConfig, ActorUpsertReq, ForkPrefixSnapshot,
    ForkSkipReason, RoleForkConfig, RoleForkPolicy, Spawn, SpawnConfig, SpawnHandle, Swarm,
    TurnCheckpoint, WakeForkDecision, EVENT_WAKE_DELIVER, FORK_PREFIX_SNAPSHOT_VERSION,
    FORK_RECOVERY_SOURCE, PROC_SCHEME,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Harness {
    spawn: SpawnHandle,
    bridge: ActorBridge,
    _sink: EventQueue,
    _ctx: Context,
}

fn build_harness(
    store: Store,
    self_principal: &str,
    bin: PathBuf,
    state_dir: PathBuf,
    fork_cfg: RoleForkConfig,
) -> Harness {
    let sink = EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: self_principal.into(),
        is_lead: true,
        persistent: false,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd: false,
        imp_binary: bin,
        state_dir: Some(state_dir),
        stop_grace: Duration::from_millis(250),
        parent_sink: Some(sink.clone()),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let bridge =
        ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store), handle.clone()).with_store_host(support::test_swarm_store_host())).with_role_fork(fork_cfg);
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    Harness { spawn: handle, bridge, _sink: sink, _ctx: ctx }
}

fn new_store() -> Store {
    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();
    st
}

fn put_post(store: &Store, id: &str, author: &str, body: &str) {
    store
        .node_put(
            &Caller::new(author),
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({"body": body, "channel": "main"}),
                expected_version: None,
            },
        )
        .unwrap();
}

fn append_tape_turn(path: &Path, session_id: &str, turn: u64, node_id: &str, status: &str) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let exists = path.is_file() && std::fs::metadata(path).unwrap().len() > 0;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    if !exists {
        writeln!(f, "{}", json!({"header": {"session_id": session_id, "branch_id": "main"}})).unwrap();
    }
    let seq = turn * 2;
    let ev_id = format!("{session_id}:r{}", seq - 1);
    writeln!(
        f,
        "{}",
        json!({
            "id": ev_id,
            "seq": seq - 1,
            "ts_ms": 1,
            "kind": "event",
            "input": null,
            "output": {"kind": "external", "payload": {"text": format!("boot-{turn}")}},
            "duration_ms": 0,
        })
    )
    .unwrap();
    writeln!(
        f,
        "{}",
        json!({
            "id": node_id,
            "parent_id": ev_id,
            "seq": seq,
            "ts_ms": 2,
            "kind": "turn.done",
            "input": {"turn": turn, "steps": 1, "status": status},
            "output": {"reply": format!("ok-{turn}")},
            "duration_ms": 0,
        })
    )
    .unwrap();
}

fn write_tape(path: &Path, turn_id: &str) {
    let _ = std::fs::remove_file(path);
    let sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("sess-1");
    let turn = turn_id.rsplit_once("turn-").and_then(|(_, s)| s.parse().ok()).unwrap_or(1);
    append_tape_turn(path, sid, turn, turn_id, "completed");
}

fn seed_trunk(store: &Store, bare: &str, role: &str, turn_id: Option<&str>, tape: Option<&Path>) {
    let caller = if store.backend().is_remote_rpc() {
        if let Some(p) = store.path() {
            impromptu_store::seed_store_owner_path(p, "human:owner").unwrap();
        }
        Caller::new("human:owner")
    } else {
        Caller::store()
    };
    actor_upsert(
        store,
        &caller,
        ActorUpsertReq {
            id: Some(format!("agent:{bare}")),
            tags: vec![format!("role:{role}")],
            meta: Some(json!({"liveness": "online", "role": role, "session_id": "sess-1"})),
            ..Default::default()
        },
    )
    .unwrap();
    if let (Some(turn), Some(tp)) = (turn_id, tape) {
        let n: u64 = turn
            .rsplit_once("turn-")
            .and_then(|(_, s)| s.parse().ok())
            .unwrap_or(1);
        assert!(record_actor_turn_checkpoint(
            store,
            bare,
            &TurnCheckpoint {
                status: Some("completed".into()),
                turn: Some(n),
                session_id: Some("sess-1".into()),
                tape_path: Some(tp.display().to_string()),
                trace_id: Some("imp-1000-1700000000000-1".into()),
                prefix_path: None,
            },
        )
        .unwrap());
    }
}

fn set_trunk_busy(store: &Store, bare: &str, thread: &str) {
    actor_patch_meta(
        store,
        &Caller::new(bare),
        bare,
        vec![
            (META_ACTIVE_TURN.into(), Some(json!(true))),
            (META_ACTIVE_THREAD.into(), Some(json!(thread))),
            (META_ACTIVE_NODE.into(), Some(json!(thread))),
        ],
        None,
    )
    .unwrap();
}

fn emit_wake(store: &Store, target_bare: &str, caller: &str, payload: Value) -> StoreEvent {
    let target = format!("agent:{target_bare}");
    let c = if caller == impromptu_store::STORE_PRINCIPAL {
        Caller::raw(impromptu_store::STORE_PRINCIPAL)
    } else {
        Caller::new(caller)
    };
    store.emit_event(&c, EVENT_WAKE_DELIVER, &target, Some(payload)).unwrap()
}

fn write_gated_fake_imp(dir: &Path, gate: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::create_dir_all(gate).unwrap();
    let bin = dir.join("imp");
    let script = format!(
        r#"#!/bin/sh
set -eu
g="{g}"
me="${{IMP_FORK_PRINCIPAL:-unknown}}"
printf '%s\n' "$@" > "$g/argv-$me"
env > "$g/env-$me"
cat > "$g/prompt-$me"
touch "$g/started-$me"
while [ ! -f "$g/release-$me" ] && [ ! -f "$g/release-all" ]; do
  sleep 0.02
done
if [ -f "$g/exit-$me" ]; then
  exit "$(cat "$g/exit-$me")"
fi
exit 0
"#,
        g = gate.display()
    );
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

async fn wait_until(label: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("timed out waiting for {label}");
}

#[test]
fn config_parsing_wake_classification_and_prefix_snapshot_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[agents.lead]
[agents.lead.config]
model = "test-model"

[deploy.lead]
type = "lead"
lifecycle = "standing"
supports_fork = true
max_forks = 3

[deploy.worker]
type = "lead"
lifecycle = "oneshot"
"#,
    )
    .unwrap();
    let parsed = RoleForkConfig::from_config_path(Some(&cfg_path)).unwrap();
    assert!(parsed.is_enabled_for_role(Some("lead")));
    assert!(parsed.is_enabled_for_role(Some("role:lead")));
    assert_eq!(parsed.policy_for_role(Some("lead")).unwrap().max_forks, 3);
    assert!(!parsed.is_enabled_for_role(Some("worker")));

    // Retired `max_tail_receipts` config key is rejected cleanly.
    let bad = dir.path().join("bad.toml");
    std::fs::write(&bad, "[deploy.lead]\nmax_forks = 2\nmax_tail_receipts = 8\n").unwrap();
    assert!(RoleForkConfig::from_config_path(Some(&bad)).is_err());

    // Byte-identical KV prefix snapshot round-trip + state-home derivation.
    let state_home = dir.path().join("state");
    let tape = state_home.join("impromptu/tapes/sess-1.jsonl");
    write_tape(&tape, "sess-1:turn-1");
    assert_eq!(derive_state_home_from_tape_path(&tape), Some(state_home.clone()));

    let snap = ForkPrefixSnapshot {
        version: FORK_PREFIX_SNAPSHOT_VERSION,
        trunk: "lead".into(),
        turn_id: "sess-1:turn-1".into(),
        system_prompt: "You are standing lead.".into(),
        tool_specs: vec![json!({"name": "store_reply"})],
        messages: vec![impromptu_turn::Message::user("hi")],
        compaction_state: Some(json!({"summary": "ok"})),
        tainted: false,
        partition_key: None,
    };
    let expected = fork_prefix_snapshot_path(&state_home.join("impromptu"), "lead", "sess-1:turn-1");
    let written = write_fork_prefix_snapshot(&snap, Some(&tape.display().to_string()), None)
        .unwrap()
        .expect("write snapshot");
    assert_eq!(written, expected);
    let loaded = load_fork_prefix_snapshot(&written, "lead", "sess-1:turn-1").unwrap();
    assert_eq!(loaded.system_prompt, snap.system_prompt);
    assert_eq!(loaded.tool_specs, snap.tool_specs);
    assert_eq!(loaded.messages.len(), 1);

    // `trajectories/<YYYY-MM-DD>/<session>.jsonl` layout derives the same state home and writes
    // snapshots under `<state_home>/impromptu/fork_prefixes/` (never inside `trajectories/`).
    let traj_tape = state_home.join("impromptu/trajectories/2026-12-23/sess-2.jsonl");
    write_tape(&traj_tape, "sess-2:turn-1");
    assert_eq!(derive_state_home_from_tape_path(&traj_tape), Some(state_home.clone()));
    let mut traj_snap = snap.clone();
    traj_snap.turn_id = "sess-2:turn-1".into();
    let traj_written = write_fork_prefix_snapshot(&traj_snap, Some(&traj_tape.display().to_string()), None)
        .unwrap()
        .expect("write trajectory snapshot");
    assert_eq!(
        traj_written,
        fork_prefix_snapshot_path(&state_home.join("impromptu"), "lead", "sess-2:turn-1")
    );
    assert!(!traj_written.starts_with(state_home.join("impromptu/trajectories")));

    // Non-`impromptu` custom state roots do not fabricate `XDG_STATE_HOME`, yet still keep
    // snapshots outside `trajectories/`; relative `impromptu/...` returns `None` (never `""`).
    let custom_root = dir.path().join("custom-root");
    let custom_tape = custom_root.join("trajectories/2026-12-23/sess-3.jsonl");
    write_tape(&custom_tape, "sess-3:turn-1");
    assert_eq!(derive_state_home_from_tape_path(&custom_tape), None);
    assert_eq!(derive_state_home_from_tape_path(Path::new("impromptu/tapes/s.jsonl")), None);
    assert_eq!(
        derive_state_home_from_tape_path(Path::new("impromptu/trajectories/2026-12-23/s.jsonl")),
        None
    );
    let custom_written =
        write_fork_prefix_snapshot(&traj_snap, Some(&custom_tape.display().to_string()), None)
            .unwrap()
            .expect("write custom-root snapshot");
    assert_eq!(custom_written, fork_prefix_snapshot_path(&custom_root, "lead", "sess-2:turn-1"));

    // Long (>48-char) and punctuation-distinct `TapeNode.id`s must not collide on snapshot path.
    let long_sid = "s".repeat(60);
    let p1 = fork_prefix_snapshot_path(&custom_root, "lead", &format!("{long_sid}:turn-1"));
    let p2 = fork_prefix_snapshot_path(&custom_root, "lead", &format!("{long_sid}:turn-2"));
    assert_ne!(p1, p2, "long session turn snapshots must not overwrite each other");
    assert_ne!(
        fork_prefix_snapshot_path(&custom_root, "lead", "sess:turn-1.b2"),
        fork_prefix_snapshot_path(&custom_root, "lead", "sess:turn-1_b2")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standing_lead_prefix_fork_parallel_fifo_guards_crash_recovery_and_zero_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);
    let state_home = dir.path().join("state");
    let lead_tape = state_home.join("impromptu/tapes/sess-1.jsonl");
    write_tape(&lead_tape, "sess-1:turn-3");

    let store = new_store();
    for id in ["t0", "t1", "t2", "t3", "tcrash"] {
        put_post(&store, id, "human:alice", &format!("question {id}"));
    }

    let mut env = BTreeMap::new();
    env.insert("CUSTOM_ROLE_ENV".into(), "ok".into());
    env.insert("IMP_STORE_AUTH_TOKEN".into(), "spoofed".into());
    let cfg = RoleForkConfig::default().with_role(
        "lead",
        RoleForkPolicy { max_forks: 2, supports_fork: true, env, ..RoleForkPolicy::default() },
    );
    let h = build_harness(store.clone(), "lead", bin, dir.path().join("spawn"), cfg);

    // 1. Idle trunk handles wake directly (0 forks).
    seed_trunk(&store, "lead", "lead", Some("sess-1:turn-3"), Some(&lead_tape));
    let w_idle = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    assert_eq!(
        h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &w_idle, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::TrunkIdle }
    );

    // 2. Clean cold trunk busy on Turn 1 spawns a fresh-session fork (no `--fork` / fork turn env),
    //    while a set-but-unverified checkpoint, non-fork role, and same-thread conflict stay off forks.
    seed_trunk(&store, "cold", "lead", None, None);
    set_trunk_busy(&store, "cold", "t0");
    let w_cold = emit_wake(
        &store,
        "cold",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    let cold_dec = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:cold", &w_cold, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f_cold, forked_from_turn_id: cold_tid, .. } =
        cold_dec
    else {
        panic!("expected fresh Turn-1 fork for busy cold trunk, got {cold_dec:?}");
    };
    assert_eq!(cold_tid, impromptu_swarm::FRESH_FORK_TURN_ID);
    wait_until("f_cold started", Duration::from_secs(5), || {
        gate.join(format!("started-{f_cold}")).exists()
    })
    .await;
    let cold_argv = std::fs::read_to_string(gate.join(format!("argv-{f_cold}"))).unwrap();
    assert!(!cold_argv.lines().any(|l| l == "--fork"), "fresh fork must omit --fork: {cold_argv}");
    let cold_env = std::fs::read_to_string(gate.join(format!("env-{f_cold}"))).unwrap();
    assert!(!cold_env.lines().any(|l| l.starts_with("IMP_FORK_TURN_ID=")), "{cold_env}");
    assert!(!cold_env.lines().any(|l| l.starts_with("IMP_FORK_PREFIX_PATH=")), "{cold_env}");
    std::fs::write(gate.join(format!("release-{f_cold}")), "go").unwrap();
    wait_until("f_cold drained", Duration::from_secs(5), || {
        h.bridge.role_fork().active_fork_count("cold") == 0
    })
    .await;

    seed_trunk(&store, "stale_ckpt", "lead", None, None);
    actor_patch_meta(
        &store,
        &Caller::new("stale_ckpt"),
        "stale_ckpt",
        [(impromptu_swarm::META_LAST_COMMITTED_TURN_ID.into(), Some(json!("missing-turn")))],
        None,
    )
    .unwrap();
    set_trunk_busy(&store, "stale_ckpt", "t0");
    let w_stale_ckpt = emit_wake(
        &store,
        "stale_ckpt",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    assert_eq!(
        h.bridge
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:stale_ckpt", &w_stale_ckpt, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::NoCommittedTurn }
    );

    seed_trunk(&store, "w1", "worker", Some("sess-1:turn-3"), Some(&lead_tape));
    set_trunk_busy(&store, "w1", "t0");
    let w_disabled = emit_wake(
        &store,
        "w1",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    assert_eq!(
        h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:w1", &w_disabled, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::RoleDisabled }
    );

    set_trunk_busy(&store, "lead", "t0");
    let w_same_as_trunk = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t0", "thread_id": "t0"}),
    );
    assert_eq!(
        h.bridge
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &w_same_as_trunk, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::ActiveThreadConflict }
    );

    // 3. Busy warm trunk forks 2 distinct human threads in parallel, queues same-thread follow-up
    //    FIFO on `t1`, and blocks 3rd thread at `max_forks = 2`.
    let w1 = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    let dec1 = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &w1, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, origin_thread: tk1, .. } = dec1 else {
        panic!("expected t1 to fork, got {dec1:?}");
    };
    assert_eq!(tk1, "t1");
    let f1_actor = actor_get(&store, &format!("agent:{f1}")).unwrap().expect("fork actor created");
    assert!(is_fork_actor(&f1_actor));
    assert!(f1_actor.tags.contains(&fork_of_tag("lead")));

    let w1_followup = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    assert!(matches!(
        h.bridge
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &w1_followup, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::QueuedOnFork { .. }
    ));

    let w2 = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t2", "thread_id": "t2"}),
    );
    let WakeForkDecision::Forked { fork_principal: f2, .. } = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &w2, None, store.now_ms())
        .await
        .unwrap()
    else {
        panic!("expected t2 to fork");
    };
    assert_eq!(h.bridge.role_fork().active_fork_count("lead"), 2);

    let w3 = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t3", "thread_id": "t3"}),
    );
    assert_eq!(
        h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &w3, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::MaxForksReached }
    );

    wait_until("f1 & f2 started", Duration::from_secs(5), || {
        gate.join(format!("started-{f1}")).exists() && gate.join(format!("started-{f2}")).exists()
    })
    .await;
    let argv1 = std::fs::read_to_string(gate.join(format!("argv-{f1}"))).unwrap();
    assert!(argv1.contains("--fork\n"), "missing --fork: {argv1}");
    assert!(argv1.contains(&lead_tape.display().to_string()), "{argv1}");
    assert!(argv1.contains("sess-1:turn-3"), "{argv1}");
    assert!(argv1.contains("trunk=agent:lead "), "trunk must not double-prefix agent:: {argv1}");
    let env1 = std::fs::read_to_string(gate.join(format!("env-{f1}"))).unwrap();
    let env2 = std::fs::read_to_string(gate.join(format!("env-{f2}"))).unwrap();
    assert!(env1.lines().any(|l| l == "IMP_FORK_OF=lead"), "IMP_FORK_OF must be bare: {env1}");
    assert!(env1.contains("CUSTOM_ROLE_ENV=ok"), "{env1}");
    assert!(!env1.contains("IMP_STORE_AUTH_TOKEN=spoofed"), "store token must be scrubbed: {env1}");
    assert!(env1.lines().any(|l| l == format!("SWARM_AGENT={f1}")), "SWARM_AGENT must be fork_principal: {env1}");
    assert!(env1.lines().any(|l| l == format!("IMP_SESSION_ID={f1}")), "IMP_SESSION_ID must be fork_principal: {env1}");
    assert!(env2.lines().any(|l| l == format!("SWARM_AGENT={f2}")), "SWARM_AGENT must isolate f2: {env2}");
    assert!(env2.lines().any(|l| l == format!("IMP_SESSION_ID={f2}")), "IMP_SESSION_ID must isolate f2: {env2}");

    // Internal `agent:*` / `store` lifecycle / audit wakes targeting forked thread `t1` stay on trunk
    // (never swallowed into `f1.queued_followups` and never fork-storming).
    for internal_on_t1 in [
        emit_wake(&store, "lead", "agent:worker1", json!({"from": "human:alice", "actor": "human:alice", "node_id": "t1", "thread_id": "t1"})),
        emit_wake(&store, "lead", "store", json!({"actor": "agent:worker1", "reason": "mention", "node_id": "t1", "thread_id": "t1"})),
        emit_wake(&store, "lead", "store", json!({"reason": "task.approved", "node_id": "t1", "thread_id": "t1"})),
        emit_wake(&store, "lead", "store", json!({"source": "audit", "from": "human:alice", "node_id": "t1", "thread_id": "t1"})),
    ] {
        assert_eq!(
            h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &internal_on_t1, None, store.now_ms()).await.unwrap(),
            WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::InternalWake }
        );
    }

    std::fs::write(gate.join("release-all"), "go").unwrap();
    wait_until("f1, f2, and queued followup drain and retire", Duration::from_secs(5), || {
        h.bridge.role_fork().active_fork_count("lead") == 0
            && actor_get(&store, &format!("agent:{f1}"))
                .unwrap()
                .is_some_and(|a| is_fork_actor_retired(&a))
            && store.events_since(0, None).unwrap().iter().any(|e| {
                e.kind == EVENT_WAKE_DELIVER
                    && e.target == "agent:lead"
                    && e.payload.get("source") == Some(&json!(impromptu_swarm::FORK_FOLLOWUP_SOURCE))
            })
    })
    .await;

    // 4. Failed fork wakes trunk immediately with `FORK_RECOVERY_SOURCE` and zero `fork_receipt` nodes.
    std::fs::remove_file(gate.join("release-all")).unwrap();
    let seq_before_crash = store.head_seq().unwrap();
    let w_crash = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "tcrash", "thread_id": "tcrash"}),
    );
    let WakeForkDecision::Forked { fork_principal: fc, .. } = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &w_crash, None, store.now_ms())
        .await
        .unwrap()
    else {
        panic!("expected tcrash to fork");
    };
    wait_until("fc started", Duration::from_secs(5), || gate.join(format!("started-{fc}")).exists()).await;
    std::fs::write(gate.join(format!("exit-{fc}")), "9").unwrap();
    std::fs::write(gate.join(format!("release-{fc}")), "go").unwrap();

    wait_until("fork crash recovery event", Duration::from_secs(5), || {
        h.bridge.role_fork().active_fork_count("lead") == 0
            && store.events_since(seq_before_crash, None).unwrap().iter().any(|e| {
                e.kind == EVENT_WAKE_DELIVER
                    && e.target == "agent:lead"
                    && e.payload.get("source") == Some(&json!(FORK_RECOVERY_SOURCE))
            })
    })
    .await;

    // 5. ZERO `fork_receipt` Store nodes minted across clean forks, followups, AND crash recovery!
    let receipts = store
        .node_query(NodeQuery { tags: vec!["fork_receipt".into()], ..Default::default() })
        .unwrap();
    assert!(receipts.is_empty(), "slim role_fork must write 0 fork_receipt nodes: {receipts:?}");
    h.spawn.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internal_wake_gating_followup_cap_toctou_and_checkpoint_hygiene() {
    use impromptu_swarm::role_fork::{
        MAX_QUEUED_FOLLOWUPS, META_LAST_COMMITTED_PREFIX_PATH, META_LAST_COMMITTED_TAPE_PATH,
        META_LAST_COMMITTED_TURN_ID,
    };

    let tmp = tempfile::tempdir().unwrap();
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(&tmp.path().join("bin"), &gate);
    let state_dir = tmp.path().join("state");
    let lead_tape = state_dir.join("impromptu/tapes/sess-1.jsonl");
    write_tape(&lead_tape, "s1:t1");

    let store = new_store();
    seed_trunk(&store, "lead", "lead", Some("s1:t1"), Some(&lead_tape));

    // 1. Checkpoint hygiene: session change clears turn_id, tape_path, AND prefix_path (never
    //    recording a `trace_id` or tape-less synthetic ID); snapshot-less completed turn clears
    //    stale prefix_path while keeping same-session tape_path once the node is verified on disk.
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-1".into()),
            tape_path: Some(lead_tape.to_string_lossy().into_owned()),
            trace_id: Some("imp-1-1700000000001-1".into()),
            prefix_path: Some("/tmp/s1-p1.json".into()),
        },
    )
    .unwrap();
    let a_s1_t1 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert_eq!(a_s1_t1.meta.get(META_LAST_COMMITTED_TURN_ID), Some(&json!("s1:t1")));
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-2".into()),
            tape_path: None,
            trace_id: Some("imp-2-1700000000002-1".into()),
            prefix_path: None,
        },
    )
    .unwrap();
    let a_s2_t1 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert!(a_s2_t1.meta.get(META_LAST_COMMITTED_TURN_ID).is_none(), "tape-less rollover must not record trace_id or stale turn_id: {:?}", a_s2_t1.meta);
    assert!(a_s2_t1.meta.get(META_LAST_COMMITTED_TAPE_PATH).is_none(), "stale tape_path from sess-1 must clear: {:?}", a_s2_t1.meta);
    assert!(a_s2_t1.meta.get(META_LAST_COMMITTED_PREFIX_PATH).is_none(), "stale prefix_path from sess-1 must clear: {:?}", a_s2_t1.meta);

    let s2_tape = state_dir.join("impromptu/tapes/sess-2.jsonl");
    append_tape_turn(&s2_tape, "sess-2", 2, "s2:t2", "completed");
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(2),
            session_id: Some("sess-2".into()),
            tape_path: Some(s2_tape.to_string_lossy().into_owned()),
            trace_id: Some("imp-2-1700000000002-1".into()),
            prefix_path: Some("/tmp/s2-p2.json".into()),
        },
    )
    .unwrap();
    append_tape_turn(&s2_tape, "sess-2", 3, "s2:t3", "completed");
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(3),
            session_id: Some("sess-2".into()),
            tape_path: None,
            trace_id: Some("imp-2-1700000000002-1".into()),
            prefix_path: None,
        },
    )
    .unwrap();
    let a_s2_t3 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert_eq!(a_s2_t3.meta.get(META_LAST_COMMITTED_TURN_ID), Some(&json!("s2:t3")));
    assert_eq!(a_s2_t3.meta.get(META_LAST_COMMITTED_TAPE_PATH), Some(&json!(s2_tape.to_string_lossy().into_owned())));
    assert!(a_s2_t3.meta.get(META_LAST_COMMITTED_PREFIX_PATH).is_none(), "snapshot-less turn must clear stale prefix_path: {:?}", a_s2_t3.meta);

    // 2. Internal wake gating while `lead` is mid-turn on `t0`.
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(1));
    let h = build_harness(store.clone(), "agent:supervisor", bin, state_dir.clone(), fork_cfg);
    for id in ["t0", "t1", "t2"] {
        put_post(&store, id, "human:alice", id);
    }
    put_post(&store, "w_msg", "agent:worker1", "@lead status update");
    store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("fb_auto".into()),
                tags: vec!["message".into(), "feedback".into(), "source:auto_audit".into()],
                body: json!({"body": "automated sweep", "auto_audit": true}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("fb_human".into()),
                tags: vec!["message".into(), "feedback".into(), "source:human_feedback".into()],
                body: json!({"body": "real user bug report"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &Caller::new("agent:bridge"),
            NodePutReq {
                id: Some("ext_msg".into()),
                tags: vec!["message".into(), "bridged".into()],
                body: json!({"body": "inbound bridged question", "external_id": "spaces/1/m/2"}),
                expected_version: None,
            },
        )
        .unwrap();
    set_trunk_busy(&store, "lead", "t0");

    for (label, ev) in [
        ("agent:worker1 direct", emit_wake(&store, "lead", "agent:worker1", json!({"actor": "agent:worker1", "reason": "mention", "node_id": "w_msg", "thread_id": "w_msg"}))),
        ("agent:worker1 spoofed human", emit_wake(&store, "lead", "agent:worker1", json!({"from": "human:alice", "actor": "human:alice", "node_id": "t1", "thread_id": "t1"}))),
        ("store-routed agent:worker1 mention", emit_wake(&store, "lead", "store", json!({"actor": "agent:worker1", "reason": "mention", "node_id": "w_msg", "thread_id": "t1"}))),
        ("store task.approved", emit_wake(&store, "lead", "store", json!({"actor": "store", "reason": "task.approved", "node_id": "t1", "thread_id": "t1"}))),
        ("store review_requested", emit_wake(&store, "lead", "store", json!({"actor": "store", "reason": "review_requested", "node_id": "t1", "thread_id": "t1"}))),
        ("store worker.error", emit_wake(&store, "lead", "store", json!({"actor": "store", "event_kind": "worker.error", "node_id": "t1", "thread_id": "t1"}))),
        ("store cron:* source", emit_wake(&store, "lead", "store", json!({"actor": "store", "source": "cron:pm_tick", "from": "human:alice", "node_id": "t1", "thread_id": "t1"}))),
        ("single-item source=audit", emit_wake(&store, "lead", "store", json!({"source": "audit", "from": "human:alice", "node_id": "t1", "thread_id": "t1"}))),
        ("single-item auto_audit=true", emit_wake(&store, "lead", "human:alice", json!({"auto_audit": true, "from": "human:alice", "reason": "feedback_promoted", "node_id": "t1", "thread_id": "t1"}))),
        ("auto_audit feedback node", emit_wake(&store, "lead", "store", json!({"reason": "feedback_promoted", "node_id": "fb_auto", "thread_id": "fb_auto"}))),
        ("coalesced mixed human+worker", emit_wake(&store, "lead", "store", json!({"items": [
            {"actor": "human:alice", "reason": "mention", "node_id": "t1", "thread_id": "t1"},
            {"actor": "agent:worker1", "reason": "mention", "node_id": "w_msg", "thread_id": "t1"},
        ]}))),
    ] {
        let dec = h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &ev, None, store.now_ms()).await.unwrap();
        assert_eq!(dec, WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::InternalWake }, "case '{label}' must stay on trunk");
    }
    assert_eq!(h.bridge.role_fork().active_fork_count("lead"), 0);

    // Positive non-automated feedback & external-bridged items remain fork-eligible.
    assert!(impromptu_swarm::role_fork::is_human_or_external_wake_item(
        &json!({"reason": "feedback_promoted", "node_id": "fb_human"}),
        store.node_get("fb_human").unwrap().as_ref(),
        "store",
    ));
    assert!(impromptu_swarm::role_fork::is_human_or_external_wake_item(
        &json!({"actor": "agent:bridge", "reason": "mention", "node_id": "ext_msg"}),
        store.node_get("ext_msg").unwrap().as_ref(),
        "store",
    ));

    // 3. TOCTOU reservation across concurrent `route_wake` calls (max_forks = 1): strictly one fork
    //    spawns; concurrent disjoint-thread wake delivers to trunk (`MaxForksReached`).
    let w_t1 = emit_wake(&store, "lead", "store", json!({"actor": "human:alice", "reason": "mention", "node_id": "t1", "thread_id": "t1"}));
    let w_t2 = emit_wake(&store, "lead", "store", json!({"actor": "human:alice", "reason": "mention", "node_id": "t2", "thread_id": "t2"}));
    let store_be = support::wrap_test_store(store.clone());
    let (d1, d2) = tokio::join!(
        h.bridge.role_fork().route_wake(&store_be, &h.spawn, "agent:lead", &w_t1, None, store.now_ms()),
        h.bridge.role_fork().route_wake(&store_be, &h.spawn, "agent:lead", &w_t2, None, store.now_ms()),
    );
    let (d1, d2) = (d1.unwrap(), d2.unwrap());
    let (forked_fp, forked_tid, other) = match (d1, d2) {
        (WakeForkDecision::Forked { fork_principal, origin_thread, .. }, o)
        | (o, WakeForkDecision::Forked { fork_principal, origin_thread, .. }) => (fork_principal, origin_thread, o),
        pair => panic!("expected exactly 1 Forked + 1 DeliverToTrunk, got {pair:?}"),
    };
    assert_eq!(other, WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::MaxForksReached });
    assert_eq!(h.bridge.role_fork().active_fork_count("lead"), 1);

    // 4. `MAX_QUEUED_FOLLOWUPS` cap: first 64 queue (`QueuedOnFork`); 65th returns `DeliverToTrunk`
    //    (never silently dropped), and all 64 drain cleanly when the fork exits.
    for _ in 0..MAX_QUEUED_FOLLOWUPS {
        let fu = emit_wake(&store, "lead", "human:alice", json!({"from": "human:alice", "node_id": forked_tid, "thread_id": forked_tid}));
        assert_eq!(
            h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &fu, None, store.now_ms()).await.unwrap(),
            WakeForkDecision::QueuedOnFork { fork_principal: forked_fp.clone(), origin_thread: forked_tid.clone() }
        );
    }
    let overflow = emit_wake(&store, "lead", "human:alice", json!({"from": "human:alice", "node_id": forked_tid, "thread_id": forked_tid}));
    let overflow_dec = h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &overflow, None, store.now_ms()).await.unwrap();
    assert!(!overflow_dec.suppresses_trunk_delivery(), "65th follow-up must deliver to trunk, got {overflow_dec:?}");
    assert_eq!(overflow_dec, WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::MaxForksReached });

    let seq_before_exit = store.head_seq().unwrap();
    wait_until("forked_fp started", Duration::from_secs(5), || gate.join(format!("started-{forked_fp}")).exists()).await;
    std::fs::write(gate.join("release-all"), "go").unwrap();
    wait_until("all 64 queued follow-ups drained", Duration::from_secs(5), || {
        h.bridge.role_fork().active_fork_count("lead") == 0
            && store
                .events_since(seq_before_exit, None)
                .unwrap()
                .iter()
                .filter(|e| {
                    e.kind == EVENT_WAKE_DELIVER
                        && e.target == "agent:lead"
                        && e.payload.get("source") == Some(&json!(impromptu_swarm::FORK_FOLLOWUP_SOURCE))
                })
                .count()
                == MAX_QUEUED_FOLLOWUPS
    })
    .await;

    // 5. Concurrent same-thread `route_wake` spawns strictly 1 fork and queues the 2nd (0 dup forks).
    std::fs::remove_file(gate.join("release-all")).unwrap();
    let ws1 = emit_wake(&store, "lead", "store", json!({"actor": "human:alice", "reason": "mention", "node_id": "t1", "thread_id": "t1"}));
    let ws2 = emit_wake(&store, "lead", "store", json!({"actor": "human:alice", "reason": "mention", "node_id": "t1", "thread_id": "t1"}));
    let store_be = support::wrap_test_store(store.clone());
    let (s1, s2) = tokio::join!(
        h.bridge.role_fork().route_wake(&store_be, &h.spawn, "agent:lead", &ws1, None, store.now_ms()),
        h.bridge.role_fork().route_wake(&store_be, &h.spawn, "agent:lead", &ws2, None, store.now_ms()),
    );
    let (fp_same, q_same) = match (s1.unwrap(), s2.unwrap()) {
        (WakeForkDecision::Forked { fork_principal, .. }, WakeForkDecision::QueuedOnFork { fork_principal: qfp, .. })
        | (WakeForkDecision::QueuedOnFork { fork_principal: qfp, .. }, WakeForkDecision::Forked { fork_principal, .. }) => (fork_principal, qfp),
        pair => panic!("expected 1 Forked + 1 QueuedOnFork on same thread, got {pair:?}"),
    };
    assert_eq!(fp_same, q_same);
    assert_eq!(h.bridge.role_fork().active_fork_count("lead"), 1);
    std::fs::write(gate.join("release-all"), "go").unwrap();
    wait_until("same-thread fork drained", Duration::from_secs(5), || {
        h.bridge.role_fork().active_fork_count("lead") == 0
    })
    .await;
    h.spawn.shutdown_all().await;
}

fn ensure_oop_tape_builtin_registered() {
    use impromptu_core::plugin::{register_builtin_plugins, BuiltinEntry};
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        register_builtin_plugins(vec![BuiltinEntry::new(
            "tape",
            "impromptu-tape",
            None,
            |_launch, r, w| async move {
                // Start from a clean config so ambient process env never leaks; `plugin/hello`
                // supplies `host` and `config` identically to the runtime OOP bootstrap.
                impromptu_tape::stdio_plugin::run_plugin_io(
                    r,
                    w,
                    impromptu_tape::TapeEnvConfig::default(),
                )
                .await
            },
        )]);
    });
}

fn make_oop_tape_spec(
    cwd: &Path,
    state_root: &Path,
    principal: &str,
    session: &str,
    trace_id: &str,
    fork: Option<&str>,
) -> impromptu_core::plugin::PluginSpec {
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, Capability};
    let mut spec = plugin_spec_from_manifest_toml(
        "tape",
        impromptu_tape::TAPE_PLUGIN_TOML,
        cwd.to_path_buf(),
        &Default::default(),
    )
    .expect("parse tape plugin.toml");
    spec.allow_in_subagent = true;
    spec.allowed.0.extend([
        Capability::EventsBlocking,
        Capability::EventsAsync,
        Capability::EventsObserve,
        Capability::EventsEmit,
    ]);
    spec.host.cwd = Some(cwd.to_path_buf());
    spec.host.state_dir = Some(state_root.to_path_buf());
    spec.host.principal = Some(principal.into());
    spec.host.trace_id = Some(trace_id.into());
    let mut cfg = json!({
        "session": session,
        "prune": false,
        "disabled": false,
    });
    if let Some(f) = fork {
        cfg["fork"] = json!(f);
    }
    spec.config = cfg;
    spec
}

struct GatedTurnModel {
    entered_tx: tokio::sync::mpsc::UnboundedSender<(usize, tokio::sync::oneshot::Sender<String>)>,
    count: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl impromptu_turn::Model for GatedTurnModel {
    async fn complete(
        &self,
        _messages: &[impromptu_turn::Message],
        _tools: &[Value],
        _on_chunk: impromptu_turn::ChunkSink<'_>,
    ) -> Result<impromptu_turn::ModelReply, String> {
        let idx = self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.entered_tx.send((idx, tx)).map_err(|_| "gate closed".to_string())?;
        let text = rx.await.map_err(|_| "reply dropped".to_string())?;
        Ok(impromptu_turn::ModelReply { text, ..Default::default() })
    }
}

fn parse_fork_arg_and_env(gate: &Path, fp: &str) -> (String, BTreeMap<String, String>) {
    let argv = std::fs::read_to_string(gate.join(format!("argv-{fp}"))).unwrap();
    let lines: Vec<&str> = argv.lines().collect();
    let pos = lines.iter().position(|&l| l == "--fork").expect("--fork flag in argv");
    let fork_arg = lines.get(pos + 1).expect("--fork value in argv").to_string();
    let env_raw = std::fs::read_to_string(gate.join(format!("env-{fp}"))).unwrap();
    let env = env_raw
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    (fork_arg, env)
}

async fn run_fork_child_with_oop_tape(
    cwd: &Path,
    state_root: &Path,
    fork_principal: &str,
    fork_arg: &str,
    prompt: &str,
    reply: &str,
) -> Result<(Vec<impromptu_turn::Message>, PathBuf), String> {
    use agent_test_common::{reply_text, MockModel};
    use impromptu_core::Event;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_turn::ContextTurnExt;
    use std::sync::Arc;

    let model = Arc::new(MockModel::scripted(vec![reply_text(reply)]));
    let mut ctx = Context::with_model(model.clone());
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx.set_system_prompt("You are standing lead.");
    ctx.set_trusted("principal", format!("agent:{fork_principal}"));
    ctx.set_trusted(impromptu_core::pkg::runtime::TRUSTED_TRACE_ID, format!("imp-child-{fork_principal}"));
    let spec = make_oop_tape_spec(
        cwd,
        state_root,
        fork_principal,
        fork_principal,
        &format!("imp-child-{fork_principal}"),
        Some(fork_arg),
    );
    let mut oop = ExecPlugins::from_specs(vec![spec]).with_agent_id(fork_principal);
    oop.prepare().await?;
    oop.register(&mut ctx);
    let prompt_s = prompt.to_string();
    ctx.source(move |sink, _| {
        let prompt_s = prompt_s.clone();
        async move {
            sink.push(Event::new("external", json!({"source": "cli", "text": prompt_s})));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await?;
    let child_tape = ctx
        .plugin_state_get(impromptu_tape::TAPE_STATE_KEY)
        .and_then(|v| v.get("path").and_then(Value::as_str).map(PathBuf::from))
        .expect("child tape path");
    let reqs = model.reqs();
    assert_eq!(reqs.len(), 1);
    Ok((reqs[0].clone(), child_tape))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oop_tape_keep_alive_prefix_fork_and_session_rollover_e2e() {
    use impromptu_core::pkg::runtime::TRUSTED_TRACE_ID;
    use impromptu_core::Event;
    use impromptu_swarm::{
        ENV_FORK_PREFIX_PATH, ENV_FORK_TURN_ID, META_LAST_COMMITTED_PREFIX_PATH,
        META_LAST_COMMITTED_TAPE_PATH, META_LAST_COMMITTED_TURN_ID, META_SESSION_ID,
    };
    use impromptu_tape::reconstruct_branch_from_path;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_turn::ContextTurnExt;
    use std::sync::Arc;

    ensure_oop_tape_builtin_registered();
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);
    let state_home = dir.path().join("xdg_state");
    let state_root = state_home.join("impromptu");
    let spawn_dir = dir.path().join("spawn");
    std::fs::create_dir_all(&state_root).unwrap();

    let store = new_store();
    store.seed_owner("human:owner").unwrap();
    for id in ["t0", "t1", "t2", "t3", "t4"] {
        put_post(&store, id, "human:alice", &format!("post {id}"));
    }
    let s1_id = "imp-2231157-1";
    let s1_trace = "imp-2231157-1798009343965-1";
    let legacy_tape = state_root.join("trajectories/2026-12-22/imp-2231157-1.jsonl");
    append_tape_turn(&legacy_tape, s1_id, 1, "imp-2231157-1:turn-1", "completed");

    // Seed trunk with pre-fix `trace_id`-valued `last_committed_turn_id` in `actor.meta`.
    actor_upsert(
        &store,
        &Caller::new("human:owner"),
        ActorUpsertReq {
            id: Some("agent:lead".into()),
            tags: vec!["role:lead".into()],
            meta: Some(json!({
                "liveness": "online",
                "role": "lead",
                META_SESSION_ID: s1_id,
                META_LAST_COMMITTED_TURN_ID: s1_trace,
                META_LAST_COMMITTED_TAPE_PATH: legacy_tape.display().to_string(),
                META_LAST_COMMITTED_PREFIX_PATH: dir.path().join("stale.json").display().to_string(),
            })),
            ..Default::default()
        },
    )
    .unwrap();

    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(3));

    // Helper to boot a live keep-alive trunk wired with `oop.tape` + `ActorBridge`.
    let start_trunk = |session: &'static str, trace_id: &'static str, prompts: Vec<&'static str>| {
        let (store, bin, spawn_dir, fork_cfg, cwd, state_root) = (
            store.clone(),
            bin.clone(),
            spawn_dir.clone(),
            fork_cfg.clone(),
            dir.path().to_path_buf(),
            state_root.clone(),
        );
        async move {
            let (entered_tx, entered_rx) = tokio::sync::mpsc::unbounded_channel();
            let model = Arc::new(GatedTurnModel {
                entered_tx,
                count: std::sync::atomic::AtomicUsize::new(0),
            });
            let mut ctx = Context::with_model(model);
            impromptu_turn::Turn::default().register(&mut ctx);
            ctx.set_system_prompt("You are standing lead.");
            ctx.set_trusted("principal", "agent:lead");
            ctx.set_trusted(TRUSTED_TRACE_ID, trace_id);

            let sink = EventQueue::default();
            let spawn = Spawn::new(SpawnConfig {
                self_principal: "lead".into(),
                is_lead: true,
                persistent: false,
                default_scheme: PROC_SCHEME.into(),
                allow_custom_cmd: false,
                imp_binary: bin,
                state_dir: Some(spawn_dir),
                stop_grace: Duration::from_millis(250),
                parent_sink: Some(sink),
                ..SpawnConfig::default()
            });
            let handle = spawn.handle();
            let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(store), handle.clone()).with_store_host(support::test_swarm_store_host());
            ab_cfg.poll_control_events = false;
            let bridge = ActorBridge::new(ab_cfg).with_role_fork(fork_cfg);
            spawn.register(&mut ctx).unwrap();
            bridge.register(&mut ctx).unwrap();

            let spec = make_oop_tape_spec(&cwd, &state_root, "lead", session, trace_id, None);
            let mut oop = ExecPlugins::from_specs(vec![spec]).with_agent_id("lead");
            oop.prepare().await.unwrap();
            oop.register(&mut ctx);

            ctx.source(move |q, _| {
                let prompts = prompts.clone();
                async move {
                    for p in prompts {
                        q.push(Event::new(
                            "external",
                            json!({"source": "store", "text": p, "thread_id": "t0", "node_id": "t0"}),
                        ));
                    }
                    q.push(Event::new("shutdown", Value::Null));
                }
            });
            (ctx, handle, bridge, entered_rx)
        }
    };

    let (mut ctx1, spawn1, bridge1, mut rx1) =
        start_trunk(s1_id, s1_trace, vec!["trunk-s1-q1", "trunk-s1-q2", "trunk-s1-q3"]).await;

    // 0. Even before `app.start` or any checkpoint write, legacy `trace_id` meta fails closed.
    let w_legacy = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    assert_eq!(
        bridge1
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &spawn1, "agent:lead", &w_legacy, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::NoCommittedTurn },
        "legacy trace_id checkpoint must skip forking instead of spawning a doomed child"
    );
    assert_eq!(bridge1.role_fork().active_fork_count("lead"), 0);

    let trunk1 = tokio::spawn(async move { ctx1.run().await });

    // 1. Mid-turn 1: legacy checkpoint was cleared; busy trunk spawns a fresh-session fork
    //    (no `--fork`, no `IMP_FORK_TURN_ID`, no `IMP_FORK_PREFIX_PATH`) instead of deadlocking.
    let (idx1, rep1) = tokio::time::timeout(Duration::from_secs(5), rx1.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(idx1, 1);
    let a_mid1 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert!(a_mid1.meta.get(META_LAST_COMMITTED_TURN_ID).is_none(), "{:?}", a_mid1.meta);
    assert!(a_mid1.meta.get(META_LAST_COMMITTED_TAPE_PATH).is_none(), "{:?}", a_mid1.meta);
    assert!(a_mid1.meta.get(META_LAST_COMMITTED_PREFIX_PATH).is_none(), "{:?}", a_mid1.meta);
    let w_cold = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    let dec_cold = bridge1
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &spawn1, "agent:lead", &w_cold, Some(true), store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f_cold, forked_from_turn_id: ft_cold, .. } =
        dec_cold
    else {
        panic!("expected fresh Turn-1 fork mid-turn 1, got {dec_cold:?}");
    };
    assert_eq!(ft_cold, impromptu_swarm::FRESH_FORK_TURN_ID);
    wait_until("f_cold started", Duration::from_secs(5), || {
        gate.join(format!("started-{f_cold}")).exists()
    })
    .await;
    let cold_argv = std::fs::read_to_string(gate.join(format!("argv-{f_cold}"))).unwrap();
    assert!(!cold_argv.lines().any(|l| l == "--fork"), "{cold_argv}");
    let cold_env = std::fs::read_to_string(gate.join(format!("env-{f_cold}"))).unwrap();
    assert!(!cold_env.lines().any(|l| l.starts_with(&format!("{ENV_FORK_TURN_ID}="))), "{cold_env}");
    assert!(
        !cold_env.lines().any(|l| l.starts_with(&format!("{ENV_FORK_PREFIX_PATH}="))),
        "{cold_env}"
    );
    std::fs::write(gate.join(format!("release-{f_cold}")), "go").unwrap();
    wait_until("f_cold drained", Duration::from_secs(5), || {
        bridge1.role_fork().active_fork_count("lead") == 0
    })
    .await;

    // 2. Complete turn 1 and hold mid-turn 2: fork uses real `TapeNode.id` (not `trace_id`).
    rep1.send("trunk-s1-a1".into()).unwrap();
    let (idx2, rep2) = tokio::time::timeout(Duration::from_secs(5), rx1.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(idx2, 2);
    let a_mid2 = actor_get(&store, "agent:lead").unwrap().unwrap();
    let s1_t1_id = "imp-2231157-1:turn-1";
    assert_eq!(a_mid2.meta.get(META_LAST_COMMITTED_TURN_ID), Some(&json!(s1_t1_id)));
    let s1_tape = PathBuf::from(
        a_mid2.meta.get(META_LAST_COMMITTED_TAPE_PATH).unwrap().as_str().unwrap(),
    );
    assert!(s1_tape.starts_with(state_root.join("trajectories")), "{}", s1_tape.display());
    let s1_t1_prefix = PathBuf::from(
        a_mid2.meta.get(META_LAST_COMMITTED_PREFIX_PATH).unwrap().as_str().unwrap(),
    );
    assert!(s1_t1_prefix.starts_with(state_root.join("fork_prefixes")), "{}", s1_t1_prefix.display());

    let w1 = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
    );
    let dec1 = bridge1
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &spawn1, "agent:lead", &w1, Some(true), store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, forked_from_turn_id: ft1, .. } = dec1 else {
        panic!("expected fork on t1, got {dec1:?}");
    };
    assert_eq!(ft1, s1_t1_id);
    wait_until("f1 started", Duration::from_secs(5), || gate.join(format!("started-{f1}")).exists()).await;
    let (fork_arg1, env1) = parse_fork_arg_and_env(&gate, &f1);
    assert_eq!(fork_arg1, format!("{}@{s1_t1_id}", s1_tape.display()));
    assert_eq!(env1.get(ENV_FORK_TURN_ID).map(String::as_str), Some(s1_t1_id));
    assert_eq!(
        env1.get("XDG_STATE_HOME").map(String::as_str),
        Some(state_home.to_string_lossy().as_ref())
    );
    let snap1 = load_fork_prefix_snapshot(
        Path::new(env1.get(ENV_FORK_PREFIX_PATH).expect("IMP_FORK_PREFIX_PATH")),
        "lead",
        env1.get(ENV_FORK_TURN_ID).unwrap(),
    )
    .expect("snapshot identity matches ENV_FORK_TURN_ID");
    assert!(snap1.messages.iter().any(|m| m.content.contains("trunk-s1-q1")));
    assert!(snap1.messages.iter().any(|m| m.content.contains("trunk-s1-a1")));
    assert!(!snap1.messages.iter().any(|m| m.content.contains("trunk-s1-q2")));

    let child_root1 = PathBuf::from(&env1["XDG_STATE_HOME"]).join("impromptu");
    let (seen1, child_tape1) = run_fork_child_with_oop_tape(
        dir.path(),
        &child_root1,
        &f1,
        &fork_arg1,
        "fork-1-q",
        "fork-1-a",
    )
    .await
    .expect("child oop.tape app.start must succeed for turn 1");
    assert!(seen1.iter().any(|m| m.content.contains("trunk-s1-q1")));
    assert!(seen1.iter().any(|m| m.content.contains("trunk-s1-a1")));
    assert!(seen1.iter().any(|m| m.content.contains("fork-1-q")));
    assert!(!seen1.iter().any(|m| m.content.contains("trunk-s1-q2")));
    let br1 = reconstruct_branch_from_path(&child_tape1, None).unwrap();
    assert!(br1.state.messages.iter().any(|m| m.content.contains("trunk-s1-a1")));
    assert!(br1.state.messages.iter().any(|m| m.content.contains("fork-1-a")));
    assert!(!br1.state.messages.iter().any(|m| m.content.contains("trunk-s1-q2")));

    // 3. Complete turn 2 and hold mid-turn 3 (same constant `trace_id`): advances to `turn-2`.
    rep2.send("trunk-s1-a2".into()).unwrap();
    let (idx3, rep3) = tokio::time::timeout(Duration::from_secs(5), rx1.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(idx3, 3);
    let s1_t2_id = "imp-2231157-1:turn-2";
    let w2 = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t2", "thread_id": "t2"}),
    );
    let WakeForkDecision::Forked { fork_principal: f2, forked_from_turn_id: ft2, .. } = bridge1
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &spawn1, "agent:lead", &w2, Some(true), store.now_ms())
        .await
        .unwrap()
    else {
        panic!("expected fork on t2");
    };
    assert_eq!(ft2, s1_t2_id);
    wait_until("f2 started", Duration::from_secs(5), || gate.join(format!("started-{f2}")).exists()).await;
    let (fork_arg2, env2) = parse_fork_arg_and_env(&gate, &f2);
    let snap2 = load_fork_prefix_snapshot(
        Path::new(env2.get(ENV_FORK_PREFIX_PATH).expect("IMP_FORK_PREFIX_PATH")),
        "lead",
        env2.get(ENV_FORK_TURN_ID).unwrap(),
    )
    .expect("turn-2 snapshot identity matches ENV_FORK_TURN_ID");
    assert!(snap2.messages.iter().any(|m| m.content.contains("trunk-s1-a2")));
    assert!(!snap2.messages.iter().any(|m| m.content.contains("trunk-s1-q3")));
    let (seen2, _) = run_fork_child_with_oop_tape(
        dir.path(),
        &state_root,
        &f2,
        &fork_arg2,
        "fork-2-q",
        "fork-2-a",
    )
    .await
    .expect("child oop.tape app.start must succeed for turn 2");
    assert!(seen2.iter().any(|m| m.content.contains("trunk-s1-a1")));
    assert!(seen2.iter().any(|m| m.content.contains("trunk-s1-a2")));
    assert!(!seen2.iter().any(|m| m.content.contains("trunk-s1-q3")));

    rep3.send("trunk-s1-a3".into()).unwrap();
    // Allow headroom past `PluginChildHandle::send_async`'s 5s timeout when `oop.reap`'s
    // trailing `trace.callback` races `RpcPeer` shutdown (see `core/src/plugin/supervisor.rs`).
    tokio::time::timeout(Duration::from_secs(15), trunk1).await.unwrap().unwrap().unwrap();
    std::fs::write(gate.join("release-all"), "go").unwrap();
    wait_until("s1 forks drained", Duration::from_secs(5), || {
        bridge1.role_fork().active_fork_count("lead") == 0
    })
    .await;
    spawn1.shutdown_all().await;
    // Clear gate markers before restarting with a fresh coordinator (whose counter resets to 1).
    for entry in std::fs::read_dir(&gate).unwrap().flatten() {
        let _ = std::fs::remove_file(entry.path());
    }

    // 4. Trunk restart / session rollover while `actor.meta` still holds `s1`'s `turn-3`.
    let a_after_s1 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert_eq!(
        a_after_s1.meta.get(META_LAST_COMMITTED_TURN_ID),
        Some(&json!("imp-2231157-1:turn-3"))
    );
    let s2_id = "imp-2231199-1";
    let s2_trace = "imp-2231199-1798009999000-1";
    let (mut ctx2, spawn2, bridge2, mut rx2) =
        start_trunk(s2_id, s2_trace, vec!["trunk-s2-q1", "trunk-s2-q2"]).await;
    let trunk2 = tokio::spawn(async move { ctx2.run().await });

    let (s2_idx1, s2_rep1) = tokio::time::timeout(Duration::from_secs(5), rx2.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s2_idx1, 1);
    let a_s2_mid1 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert_eq!(a_s2_mid1.meta.get(META_SESSION_ID), Some(&json!(s2_id)));
    assert!(a_s2_mid1.meta.get(META_LAST_COMMITTED_TURN_ID).is_none(), "{:?}", a_s2_mid1.meta);
    assert!(a_s2_mid1.meta.get(META_LAST_COMMITTED_TAPE_PATH).is_none(), "{:?}", a_s2_mid1.meta);
    let w_rollover = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t3", "thread_id": "t3"}),
    );
    let dec_roll = bridge2
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &spawn2, "agent:lead", &w_rollover, Some(true), store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f_roll, forked_from_turn_id: ft_roll, .. } =
        dec_roll
    else {
        panic!("expected fresh Turn-1 fork after session rollover, got {dec_roll:?}");
    };
    assert_eq!(ft_roll, impromptu_swarm::FRESH_FORK_TURN_ID);
    wait_until("f_roll started", Duration::from_secs(5), || {
        gate.join(format!("started-{f_roll}")).exists()
    })
    .await;
    let roll_argv = std::fs::read_to_string(gate.join(format!("argv-{f_roll}"))).unwrap();
    assert!(!roll_argv.lines().any(|l| l == "--fork"), "{roll_argv}");
    std::fs::write(gate.join(format!("release-{f_roll}")), "go").unwrap();
    wait_until("f_roll drained", Duration::from_secs(5), || {
        bridge2.role_fork().active_fork_count("lead") == 0
    })
    .await;

    // Complete session 2 turn 1 -> forks cleanly from `imp-2231199-1:turn-1`.
    s2_rep1.send("trunk-s2-a1".into()).unwrap();
    let (s2_idx2, s2_rep2) = tokio::time::timeout(Duration::from_secs(5), rx2.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s2_idx2, 2);
    let s2_t1_id = "imp-2231199-1:turn-1";
    let w3 = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t3", "thread_id": "t3"}),
    );
    let WakeForkDecision::Forked { fork_principal: f3, forked_from_turn_id: ft3, .. } = bridge2
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &spawn2, "agent:lead", &w3, Some(true), store.now_ms())
        .await
        .unwrap()
    else {
        panic!("expected fork on t3 after s2 turn 1");
    };
    assert_eq!(ft3, s2_t1_id);
    wait_until("f3 started", Duration::from_secs(5), || gate.join(format!("started-{f3}")).exists()).await;
    let (fork_arg3, _) = parse_fork_arg_and_env(&gate, &f3);
    let (seen3, _) = run_fork_child_with_oop_tape(
        dir.path(),
        &state_root,
        "lead-s2-fork",
        &fork_arg3,
        "fork-3-q",
        "fork-3-a",
    )
    .await
    .expect("child oop.tape app.start must succeed after session rollover");
    assert!(seen3.iter().any(|m| m.content.contains("trunk-s2-q1")));
    assert!(seen3.iter().any(|m| m.content.contains("trunk-s2-a1")));
    assert!(!seen3.iter().any(|m| m.content.contains("trunk-s1-q1")));
    assert!(!seen3.iter().any(|m| m.content.contains("trunk-s2-q2")));

    s2_rep2.send("trunk-s2-a2".into()).unwrap();
    tokio::time::timeout(Duration::from_secs(15), trunk2).await.unwrap().unwrap().unwrap();
    std::fs::write(gate.join("release-all"), "go").unwrap();
    wait_until("s2 fork drained", Duration::from_secs(5), || {
        bridge2.role_fork().active_fork_count("lead") == 0
    })
    .await;

    // 5. Pruned/deleted tape file after commit fails closed with `NoCommittedTurn`.
    let s2_tape = PathBuf::from(
        actor_get(&store, "agent:lead")
            .unwrap()
            .unwrap()
            .meta
            .get(META_LAST_COMMITTED_TAPE_PATH)
            .unwrap()
            .as_str()
            .unwrap(),
    );
    std::fs::remove_file(&s2_tape).unwrap();
    let w_pruned = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({"from": "human:alice", "kind": "message", "node_id": "t4", "thread_id": "t4"}),
    );
    assert_eq!(
        bridge2
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &spawn2, "agent:lead", &w_pruned, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::NoCommittedTurn }
    );
    spawn2.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inproc_tape_branch_suffix_preflush_and_fail_closed_checkpoint_edges() {
    use agent_test_common::{reply_text, MockModel};
    use impromptu_core::pkg::runtime::TRUSTED_TRACE_ID;
    use impromptu_core::Event;
    use impromptu_swarm::role_fork::resolve_committed_turn_id;
    use impromptu_swarm::{
        META_LAST_COMMITTED_PREFIX_PATH, META_LAST_COMMITTED_TAPE_PATH,
        META_LAST_COMMITTED_TURN_ID, META_SESSION_ID,
    };
    use impromptu_tape::{reconstruct_branch_from_path, Tape, TapeRun};
    use impromptu_turn::ContextTurnExt;
    use std::io::Write;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);
    let state_home = dir.path().join("state");
    let state_root = state_home.join("impromptu");
    let tape = state_root.join("tapes/inproc-s1.jsonl");
    let store = new_store();
    for id in ["t0", "t1"] {
        put_post(&store, id, "human:alice", id);
    }
    seed_trunk(&store, "lead", "lead", None, None);
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));

    let make_inproc_ctx = |replies: Vec<&str>, prompts: Vec<&'static str>| {
        let model = Arc::new(MockModel::scripted(
            replies.into_iter().map(reply_text).collect(),
        ));
        let mut ctx = Context::with_model(model);
        impromptu_turn::Turn::default().register(&mut ctx);
        ctx.set_system_prompt("inproc lead");
        ctx.set_trusted("principal", "agent:lead");
        ctx.set_trusted(TRUSTED_TRACE_ID, "imp-999-1700000000000-1");
        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: false,
            default_scheme: PROC_SCHEME.into(),
            imp_binary: bin.clone(),
            state_dir: Some(dir.path().join("spawn")),
            parent_sink: Some(EventQueue::default()),
            ..SpawnConfig::default()
        });
        let handle = spawn.handle();
        let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(store.clone()), handle).with_store_host(support::test_swarm_store_host());
        ab_cfg.poll_control_events = false;
        let bridge = ActorBridge::new(ab_cfg).with_role_fork(fork_cfg.clone());
        spawn.register(&mut ctx).unwrap();
        bridge.register(&mut ctx).unwrap();
        ctx.source(move |q, _| {
            let prompts = prompts.clone();
            async move {
                for p in prompts {
                    q.push(Event::new("external", json!({"text": p})));
                }
                q.push(Event::new("shutdown", Value::Null));
            }
        });
        ctx
    };

    // 1. In-proc `Tape` under `tapes/` records `inproc-s1:turn-2`, then `.b2` on branch resume.
    let mut c1 = make_inproc_ctx(vec!["a1", "a2"], vec!["q1", "q2"]);
    Tape::new(&tape).run(&mut c1).await.unwrap();
    let a1 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert_eq!(a1.meta.get(META_LAST_COMMITTED_TURN_ID), Some(&json!("inproc-s1:turn-2")));

    let b1 = reconstruct_branch_from_path(&tape, Some("inproc-s1:turn-1")).unwrap();
    let mut c2 = make_inproc_ctx(vec!["a2-branch"], vec!["q2-branch"]);
    b1.apply(&mut c2);
    TapeRun::append(&tape).parent_node(b1.node_id.clone()).run(&mut c2).await.unwrap();
    let a2 = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert_eq!(a2.meta.get(META_LAST_COMMITTED_TURN_ID), Some(&json!("inproc-s1:turn-2.b2")));
    let p_b2 = PathBuf::from(a2.meta.get(META_LAST_COMMITTED_PREFIX_PATH).unwrap().as_str().unwrap());
    let snap_b2 = load_fork_prefix_snapshot(&p_b2, "lead", "inproc-s1:turn-2.b2").unwrap();
    assert!(snap_b2.messages.iter().any(|m| m.content.contains("a2-branch")));
    assert!(!snap_b2.messages.iter().any(|m| m.content == "a2"));

    // 2. Pre-flush turn 3, unflushed post-rewind turn 2 (directly after `turn-2.b2`), and errored
    //    turn 4 all return `None` without overwriting the last verified checkpoint.
    let tp_str = tape.display().to_string();
    let preflush_t3 = TurnCheckpoint {
        status: Some("completed".into()),
        turn: Some(3),
        session_id: Some("inproc-s1".into()),
        tape_path: Some(tp_str.clone()),
        trace_id: Some("imp-999-1700000000000-1".into()),
        prefix_path: None,
    };
    assert_eq!(resolve_committed_turn_id(&preflush_t3), None);
    record_actor_turn_checkpoint(&store, "lead", &preflush_t3).unwrap();
    assert_eq!(
        actor_get(&store, "agent:lead").unwrap().unwrap().meta.get(META_LAST_COMMITTED_TURN_ID),
        Some(&json!("inproc-s1:turn-2.b2"))
    );
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&tape).unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "id": "inproc-s1:r999",
                "seq": 999,
                "ts_ms": 9,
                "kind": "callback",
                "input": {"name": "turn", "kind": "turn.start", "turn": 2},
                "output": {"Ok": {}},
                "duration_ms": 0,
            })
        )
        .unwrap();
    }
    assert_eq!(
        resolve_committed_turn_id(&TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(2),
            session_id: Some("inproc-s1".into()),
            tape_path: Some(tp_str.clone()),
            trace_id: Some("imp-999-1700000000000-1".into()),
            prefix_path: None,
        }),
        None,
        "unflushed replay/rewind of turn 2 must not reuse earlier turn-2.b2 node"
    );
    append_tape_turn(&tape, "inproc-s1", 4, "inproc-s1:turn-4", "error");
    assert_eq!(
        resolve_committed_turn_id(&TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(4),
            session_id: Some("inproc-s1".into()),
            tape_path: Some(tp_str.clone()),
            trace_id: Some("imp-999-1700000000000-1".into()),
            prefix_path: None,
        }),
        None
    );
    // Cross-session header mismatch also returns `None`.
    assert_eq!(
        resolve_committed_turn_id(&TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("other-sess".into()),
            tape_path: Some(tp_str.clone()),
            trace_id: None,
            prefix_path: None,
        }),
        None
    );

    // 3. Custom node ID (`n1`) positioned > 64 KiB behind EOF (spanning chunk boundaries) still
    //    resolves and verifies, while non-`turn.done` IDs and missing `tape_path` fail closed.
    let big_tape = state_root.join("trajectories/2026-12-23/big-s1.jsonl");
    append_tape_turn(&big_tape, "big-s1", 1, "n1", "completed");
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&big_tape).unwrap();
        let pad = "x".repeat(90 * 1024);
        writeln!(
            f,
            "{}",
            json!({
                "id": "big-s1:r50",
                "parent_id": "n1",
                "seq": 50,
                "ts_ms": 5,
                "kind": "callback",
                "input": {"name": "obs", "kind": "step.done", "turn": 2, "pad": pad},
                "output": {"Ok": {}},
                "duration_ms": 0,
            })
        )
        .unwrap();
    }
    let big_str = big_tape.display().to_string();
    assert_eq!(
        resolve_committed_turn_id(&TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("big-s1".into()),
            tape_path: Some(big_str.clone()),
            trace_id: Some("imp-777-1700000000000-1".into()),
            prefix_path: None,
        }),
        Some("n1".into())
    );
    assert_eq!(
        resolve_committed_turn_id(&TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("other-sess".into()),
            tape_path: Some(big_str.clone()),
            trace_id: Some("imp-777-1700000000000-1".into()),
            prefix_path: None,
        }),
        None,
        "matching turn number in a tape whose header belongs to another session must fail closed"
    );

    let h = build_harness(store.clone(), "lead", bin, dir.path().join("spawn2"), fork_cfg);
    set_trunk_busy(&store, "lead", "t0");
    let check_skip = |label: &str, patches: Vec<(String, Option<Value>)>| {
        let (store, bridge, spawn) = (store.clone(), h.bridge.clone(), h.spawn.clone());
        let label = label.to_string();
        async move {
            actor_patch_meta(&store, &Caller::new("lead"), "lead", patches, None).unwrap();
            let w = emit_wake(
                &store,
                "lead",
                "human:alice",
                json!({"from": "human:alice", "kind": "message", "node_id": "t1", "thread_id": "t1"}),
            );
            assert_eq!(
                bridge
                    .role_fork()
                    .route_wake(&support::wrap_test_store(store.clone()), &spawn, "agent:lead", &w, Some(true), store.now_ms())
                    .await
                    .unwrap(),
                WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::NoCommittedTurn },
                "{label}"
            );
        }
    };
    check_skip(
        "non-turn.done node id",
        vec![
            (META_SESSION_ID.into(), Some(json!("big-s1"))),
            ("last_committed_session_id".into(), Some(json!("big-s1"))),
            (META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!(big_str))),
            (META_LAST_COMMITTED_TURN_ID.into(), Some(json!("big-s1:r50"))),
        ],
    )
    .await;
    check_skip(
        "missing tape_path with bare node id",
        vec![
            (META_LAST_COMMITTED_TAPE_PATH.into(), None),
            (META_LAST_COMMITTED_TURN_ID.into(), Some(json!("n1"))),
        ],
    )
    .await;
    check_skip(
        "legacy cross-session last_committed_session_id mismatch",
        vec![
            (META_SESSION_ID.into(), Some(json!("big-s2"))),
            ("last_committed_session_id".into(), Some(json!("big-s1"))),
            (META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!(big_str))),
            (META_LAST_COMMITTED_TURN_ID.into(), Some(json!("n1"))),
        ],
    )
    .await;
    check_skip(
        "cross-session tape header mismatch without last_committed_session_id",
        vec![
            (META_SESSION_ID.into(), Some(json!("big-s2"))),
            ("last_committed_session_id".into(), None),
            (META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!(big_str))),
            (META_LAST_COMMITTED_TURN_ID.into(), Some(json!("n1"))),
        ],
    )
    .await;

    // Same-session tape_path rollover (e.g. new date directory) clears stale checkpoint.
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("big-s1".into()),
            tape_path: Some(big_str),
            trace_id: Some("imp-777-1700000000000-1".into()),
            prefix_path: Some("/tmp/big-p1.json".into()),
        },
    )
    .unwrap();
    let next_day_tape = state_root.join("trajectories/2026-12-24/big-s1.jsonl");
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            session_id: Some("big-s1".into()),
            tape_path: Some(next_day_tape.display().to_string()),
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    let a_next = actor_get(&store, "agent:lead").unwrap().unwrap();
    assert!(a_next.meta.get(META_LAST_COMMITTED_TURN_ID).is_none(), "{:?}", a_next.meta);
    assert!(a_next.meta.get(META_LAST_COMMITTED_TAPE_PATH).is_none(), "{:?}", a_next.meta);
    assert!(a_next.meta.get(META_LAST_COMMITTED_PREFIX_PATH).is_none(), "{:?}", a_next.meta);
    h.spawn.shutdown_all().await;
}

fn write_handling_fake_imp(dir: &Path, gate: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::create_dir_all(gate).unwrap();
    let bin = dir.join("imp");
    let script = format!(
        r#"#!/bin/sh
set -eu
g="{g}"
me="${{IMP_FORK_PRINCIPAL:-unknown}}"
th="${{IMP_FORK_ORIGIN_THREAD:-unknown}}"
cat > "$g/prompt-$me"
printf '%s\n' "$me" > "$g/reply-$th-$me"
printf '%s\n' "$me" > "$g/task-$th-$me"
touch "$g/started-$me"
while [ ! -f "$g/release-$me" ] && [ ! -f "$g/release-all" ]; do
  sleep 0.02
done
exit 0
"#,
        g = gate.display()
    );
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn list_gate_prefix(gate: &Path, prefix: &str) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(gate)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with(prefix))
        .collect();
    out.sort();
    out
}

fn parse_store_event_reminder(text: &str) -> Option<Value> {
    let inner = text.trim().strip_prefix("<system-reminder>")?.strip_suffix("</system-reminder>")?;
    let parsed: Value = serde_json::from_str(inner.trim()).ok()?;
    (parsed.get("type").and_then(Value::as_str) == Some("STORE_EVENT")).then_some(parsed)
}

type StepReplyTx = tokio::sync::oneshot::Sender<Result<impromptu_turn::ModelReply, String>>;

struct StepReplyModel {
    entered_tx: tokio::sync::mpsc::UnboundedSender<(Vec<impromptu_turn::Message>, StepReplyTx)>,
}

#[async_trait::async_trait]
impl impromptu_turn::Model for StepReplyModel {
    async fn complete(
        &self,
        messages: &[impromptu_turn::Message],
        _tools: &[Value],
        _on_chunk: impromptu_turn::ChunkSink<'_>,
    ) -> Result<impromptu_turn::ModelReply, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.entered_tx
            .send((messages.to_vec(), tx))
            .map_err(|_| "step gate closed".to_string())?;
        rx.await.map_err(|_| "step reply dropped".to_string())?
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_seq_route_wake_and_relay_agree_on_fork_queue_spawn_failure_and_urgent() {
    use impromptu_core::{Func, Output};
    use impromptu_swarm::{EVENT_SPAWN_BEFORE, FORK_FOLLOWUP_SOURCE};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);
    let tape = dir.path().join("state/impromptu/tapes/sess-1.jsonl");
    write_tape(&tape, "sess-1:turn-1");

    let store = new_store();
    for id in ["t0", "t1", "t2", "t3", "t_fail", "t_idle", "t_urgent"] {
        put_post(&store, id, "human:alice", &format!("post {id}"));
    }
    seed_trunk(&store, "lead", "lead", Some("sess-1:turn-1"), Some(&tape));

    let sink = EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd: false,
        imp_binary: bin,
        state_dir: Some(dir.path().join("spawn")),
        stop_grace: Duration::from_millis(250),
        parent_sink: Some(sink),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(1));
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), handle.clone()).with_store_host(support::test_swarm_store_host()))
        .with_role_fork(fork_cfg);
    let mut ctx = Context::new();
    let pause_spawn = Arc::new(AtomicBool::new(false));
    let fail_spawn = Arc::new(AtomicBool::new(false));
    let spawn_attempts = Arc::new(AtomicUsize::new(0));
    let spawn_entered = Arc::new(tokio::sync::Notify::new());
    let spawn_release = Arc::new(tokio::sync::Notify::new());
    {
        let (ps, fs, sa, se, sr) = (
            Arc::clone(&pause_spawn),
            Arc::clone(&fail_spawn),
            Arc::clone(&spawn_attempts),
            Arc::clone(&spawn_entered),
            Arc::clone(&spawn_release),
        );
        ctx.func(Func::on("test.spawn_gate", [EVENT_SPAWN_BEFORE], move |_, _| {
            let (ps, fs, sa, se, sr) = (
                Arc::clone(&ps),
                Arc::clone(&fs),
                Arc::clone(&sa),
                Arc::clone(&se),
                Arc::clone(&sr),
            );
            async move {
                sa.fetch_add(1, Ordering::SeqCst);
                if ps.load(Ordering::Acquire) {
                    se.notify_one();
                    sr.notified().await;
                }
                if fs.load(Ordering::Acquire) {
                    return Err("injected spawn failure".into());
                }
                Ok(Output::default())
            }
        }));
    }
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    // 1. Idle-then-busy same-seq: once routed to trunk while idle, a later relay must not fork.
    let w_idle = emit_wake(
        &store,
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t_idle"}),
    );
    assert_eq!(
        bridge
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &handle, "agent:lead", &w_idle, Some(false), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::TrunkIdle }
    );
    set_trunk_busy(&store, "lead", "t0");
    assert!(!bridge.relay_wake_deliver(&w_idle).await.unwrap());
    assert_eq!(
        bridge
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &handle, "agent:lead", &w_idle, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::TrunkIdle }
    );
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 0);

    // 2. Relay-first fork + queued follow-up: second `route_wake` for the exact same `seq` MUST
    //    return the cached suppressing decision (never `DeliverToTrunk { ActiveThreadConflict }`),
    //    and MUST NOT double-spawn or double-queue the follow-up.
    let w1 = emit_wake(
        &store,
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t1"}),
    );
    assert!(bridge.relay_wake_deliver(&w1).await.unwrap());
    let d1_again = bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &handle, "agent:lead", &w1, Some(true), store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, origin_thread: ot1, .. } = d1_again else {
        panic!("expected cached Forked decision for same seq, got {d1_again:?}");
    };
    assert_eq!(ot1, "t1");
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 1);
    assert_eq!(spawn_attempts.load(Ordering::SeqCst), 1);

    let w1_fu = emit_wake(
        &store,
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t1", "thread_id": "t1"}),
    );
    assert!(bridge.relay_wake_deliver(&w1_fu).await.unwrap());
    let d1_fu_again = bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &handle, "agent:lead", &w1_fu, Some(true), store.now_ms())
        .await
        .unwrap();
    assert_eq!(
        d1_fu_again,
        WakeForkDecision::QueuedOnFork { fork_principal: f1.clone(), origin_thread: "t1".into() }
    );

    // 3. Cap reached: `w3` stays pinned to `DeliverToTrunk { MaxForksReached }` even after `f1`
    //    exits and frees the fork slot.
    let w3 = emit_wake(
        &store,
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t3"}),
    );
    assert_eq!(
        bridge
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &handle, "agent:lead", &w3, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::MaxForksReached }
    );

    let seq_before_f1_exit = store.head_seq().unwrap();
    wait_until("f1 started", Duration::from_secs(5), || {
        gate.join(format!("started-{f1}")).exists()
    })
    .await;
    std::fs::write(gate.join(format!("release-{f1}")), "go").unwrap();
    wait_until("f1 exited and drained follow-up", Duration::from_secs(5), || {
        bridge.role_fork().active_fork_count("lead") == 0
            && store.events_since(seq_before_f1_exit, None).unwrap().iter().any(|e| {
                e.kind == EVENT_WAKE_DELIVER
                    && e.payload.get("source") == Some(&json!(FORK_FOLLOWUP_SOURCE))
            })
    })
    .await;
    let followup_count = store
        .events_since(seq_before_f1_exit, None)
        .unwrap()
        .iter()
        .filter(|e| {
            e.kind == EVENT_WAKE_DELIVER
                && e.payload.get("source") == Some(&json!(FORK_FOLLOWUP_SOURCE))
        })
        .count();
    assert_eq!(followup_count, 1, "same-seq follow-up must queue strictly once");
    assert!(!bridge.relay_wake_deliver(&w3).await.unwrap());
    assert_eq!(
        bridge
            .role_fork()
            .route_wake(&support::wrap_test_store(store.clone()), &handle, "agent:lead", &w3, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::MaxForksReached }
    );
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 0);

    // 4. Overlapping in-flight spawn failure: second caller waits for the spawn outcome and both
    //    receive `DeliverToTrunk { SpawnFailed }` (single spawn attempt, zero dropped wakes).
    pause_spawn.store(true, Ordering::Release);
    fail_spawn.store(true, Ordering::Release);
    let attempts_before_fail = spawn_attempts.load(Ordering::SeqCst);
    let w_fail = emit_wake(
        &store,
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t_fail"}),
    );
    let (b_f1, s_f1, h_f1, wf1) = (bridge.clone(), store.clone(), handle.clone(), w_fail.clone());
    let t_f1 = tokio::spawn(async move {
        b_f1.role_fork().route_wake(&support::wrap_test_store(s_f1.clone()), &h_f1, "agent:lead", &wf1, Some(true), s_f1.now_ms()).await
    });
    tokio::time::timeout(Duration::from_secs(5), spawn_entered.notified()).await.unwrap();
    let (b_f2, s_f2, h_f2, wf2) = (bridge.clone(), store.clone(), handle.clone(), w_fail.clone());
    let t_f2 = tokio::spawn(async move {
        b_f2.role_fork().route_wake(&support::wrap_test_store(s_f2.clone()), &h_f2, "agent:lead", &wf2, Some(true), s_f2.now_ms()).await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!t_f2.is_finished(), "second same-seq caller must wait for in-flight spawn decision");
    spawn_release.notify_one();
    assert_eq!(
        t_f1.await.unwrap().unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::SpawnFailed }
    );
    assert_eq!(
        t_f2.await.unwrap().unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::SpawnFailed }
    );
    assert_eq!(spawn_attempts.load(Ordering::SeqCst), attempts_before_fail + 1);
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 0);

    // 5. Overlapping in-flight spawn success: second caller waits and receives the exact `Forked`
    //    decision (single spawn attempt, zero trunk leak).
    fail_spawn.store(false, Ordering::Release);
    let attempts_before_ok = spawn_attempts.load(Ordering::SeqCst);
    let w2 = emit_wake(
        &store,
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t2"}),
    );
    let (b_r, w2_r) = (bridge.clone(), w2.clone());
    let t_relay = tokio::spawn(async move { b_r.relay_wake_deliver(&w2_r).await });
    tokio::time::timeout(Duration::from_secs(5), spawn_entered.notified()).await.unwrap();
    let (b_w, s_w, h_w, w2_w) = (bridge.clone(), store.clone(), handle.clone(), w2.clone());
    let t_watch = tokio::spawn(async move {
        b_w.role_fork().route_wake(&support::wrap_test_store(s_w.clone()), &h_w, "agent:lead", &w2_w, Some(true), s_w.now_ms()).await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!t_watch.is_finished(), "watcher must wait for in-flight relay fork spawn");
    spawn_release.notify_one();
    assert!(t_relay.await.unwrap().unwrap());
    let d2 = t_watch.await.unwrap().unwrap();
    let WakeForkDecision::Forked { fork_principal: f2, .. } = d2 else {
        panic!("expected overlapping watcher to get Forked, got {d2:?}");
    };
    assert_eq!(spawn_attempts.load(Ordering::SeqCst), attempts_before_ok + 1);
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 1);
    pause_spawn.store(false, Ordering::Release);
    std::fs::write(gate.join(format!("release-{f2}")), "go").unwrap();
    wait_until("f2 exited", Duration::from_secs(5), || {
        bridge.role_fork().active_fork_count("lead") == 0
    })
    .await;

    // 6. Urgent human wake (delivered by StoreWatcher as `interrupt`) never spawns a fork.
    let w_urgent = emit_wake(
        &store,
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "urgent": true, "node_id": "t_urgent"}),
    );
    let d_urgent = bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &handle, "agent:lead", &w_urgent, Some(true), store.now_ms())
        .await
        .unwrap();
    assert_eq!(
        d_urgent,
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::Urgent },
        "urgent wake must stay on trunk"
    );
    assert!(!bridge.relay_wake_deliver(&w_urgent).await.unwrap());
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 0);

    handle.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automated_flywheel_and_agent_author_wakes_never_fork_while_real_human_wakes_do() {
    use impromptu_swarm::role_fork::is_human_or_external_wake_item;

    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);
    let tape = dir.path().join("state/impromptu/tapes/sess-1.jsonl");
    write_tape(&tape, "sess-1:turn-1");

    let store = new_store();
    let put = |id: &str, owner: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                &Caller::new(owner),
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap()
    };
    put_post(&store, "t0", "human:owner", "active thread");
    let fb_root = put(
        "fb_root",
        "human:owner",
        &["channel:imp::flywheel", "feedback", "message", "status:open"],
        json!({"title": "Real bug", "text": "Real bug", "author": "human:alice", "channel": "imp::flywheel"}),
    );
    let fw_src_progress = put(
        "fw-src-progress-1",
        "human:owner",
        &["channel:imp::flywheel", "flywheel_source_reply", "message"],
        json!({
            "channel": "imp::flywheel",
            "text": "[flywheel] Real bug — approved: summary",
            "author": "agent:flywheel",
            "source_name": "feedback",
            "source_item_id": "fb_root",
        }),
    );
    let fw_src_tag_only = put(
        "fw-src-landed-1",
        "human:owner",
        &["channel:imp::flywheel", "flywheel_source_reply", "message"],
        json!({"channel": "imp::flywheel", "text": "[flywheel] Real bug — landed (rev/1)"}),
    );
    let agent_echo = put(
        "agent-echo-1",
        "human:owner",
        &["channel:main", "message"],
        json!({"body": "automated progress", "author": "agent:worker1"}),
    );
    let agent_echo_ci = put(
        "agent-echo-ci",
        "human:owner",
        &["channel:main", "message"],
        json!({"body": "automated progress", "author": "Agent:bot"}),
    );
    let fw_promote = put(
        "fw-promote-1",
        "human:owner",
        &["channel:imp::flywheel", "message"],
        json!({"body": "[flywheel] promoted rev/1", "author": "flywheel", "channel": "imp::flywheel"}),
    );
    let store_echo = put(
        "store-echo-1",
        "human:owner",
        &["message"],
        json!({"body": "system note", "author": "store"}),
    );
    let system_echo = put(
        "system-echo-1",
        "human:owner",
        &["message"],
        json!({"body": "system note", "author": "system"}),
    );
    let fb_agent = put(
        "fb-agent-1",
        "human:owner",
        &["feedback", "message"],
        json!({"body": "bot-filed feedback", "author": "agent:worker1"}),
    );
    let ext_agent = put(
        "ext-agent-1",
        "agent:bridge",
        &["message", "bridged"],
        json!({"body": "bot echo", "external_id": "ext/bot/1", "author": "agent:bot"}),
    );

    let human_msg = put(
        "human-msg-1",
        "human:owner",
        &["message"],
        json!({"body": "How should we organize tags?", "author": "human:alice"}),
    );
    let human_bare = put(
        "human-bare-1",
        "human:owner",
        &["message"],
        json!({"body": "Quick question", "author": "human"}),
    );
    let human_no_author = put(
        "human-no-author-1",
        "human:owner",
        &["message"],
        json!({"body": "Another question"}),
    );
    let fb_ingest = put(
        "fb-ingest-1",
        "agent:feedback",
        &["feedback", "message"],
        json!({"body": "Ingested user report", "author": "agent:feedback"}),
    );
    let ext_bare_name = put(
        "ext-bare-1",
        "agent:bridge",
        &["message", "bridged"],
        json!({"body": "Inbound question", "external_id": "ext/u/1", "author": "flywheel"}),
    );

    for (label, item, node, wake_actor) in [
        (
            "flywheel_source_reply with human actor & human_post",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "fw-src-progress-1", "thread_id": "fb_root"}),
            Some(&fw_src_progress),
            "store",
        ),
        (
            "flywheel_source_reply with store actor & human_post",
            json!({"actor": "store", "reason": "human_post", "node_id": "fw-src-progress-1"}),
            Some(&fw_src_progress),
            "store",
        ),
        (
            "flywheel_source_reply tag only",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "fw-src-landed-1"}),
            Some(&fw_src_tag_only),
            "store",
        ),
        (
            "owner human:owner with body.author agent:worker1",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "agent-echo-1"}),
            Some(&agent_echo),
            "store",
        ),
        (
            "owner human:owner with mixed-case body.author Agent:bot",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "agent-echo-ci"}),
            Some(&agent_echo_ci),
            "store",
        ),
        (
            "promote_train bare author flywheel",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "fw-promote-1"}),
            Some(&fw_promote),
            "store",
        ),
        (
            "body.author store",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "store-echo-1"}),
            Some(&store_echo),
            "store",
        ),
        (
            "body.author system",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "system-echo-1"}),
            Some(&system_echo),
            "store",
        ),
        (
            "payload author agent:flywheel without node",
            json!({"actor": "human:owner", "author": "agent:flywheel", "reason": "human_post"}),
            None,
            "store",
        ),
        (
            "payload source flywheel_source_reply without node",
            json!({"actor": "human:owner", "source": "flywheel_source_reply", "reason": "human_post"}),
            None,
            "store",
        ),
        (
            "payload tag flywheel_source_reply without node",
            json!({"actor": "human:owner", "tags": ["flywheel_source_reply"], "reason": "human_post"}),
            None,
            "store",
        ),
        (
            "feedback_promoted with body.author agent:worker1",
            json!({"actor": "human:owner", "reason": "feedback_promoted", "node_id": "fb-agent-1"}),
            Some(&fb_agent),
            "store",
        ),
        (
            "bridged message with body.author agent:bot",
            json!({"actor": "agent:bridge", "reason": "mention", "node_id": "ext-agent-1"}),
            Some(&ext_agent),
            "store",
        ),
        (
            "wait_resolved with human actor",
            json!({"actor": "human:owner", "reason": "wait_resolved", "node_id": "t1"}),
            None,
            "human:owner",
        ),
    ] {
        assert!(
            !is_human_or_external_wake_item(&item, node, wake_actor),
            "case '{label}' must NOT be classified as human/external for prefix forking"
        );
    }

    // Non-post task mentions (including closed `source:human_feedback` tasks) must never be
    // elevated to human/external priority even when `actor` is `human:owner`.
    for (tid, tags) in [
        ("task-450-open", vec!["task".into(), "status:in_progress".into()]),
        ("task-450-done-fb", vec!["task".into(), "source:human_feedback".into(), "status:done".into()]),
    ] {
        let status = if tid.contains("done") { "done" } else { "in_progress" };
        let tnode = store
            .node_put(
                &Caller::raw("human:owner"),
                NodePutReq {
                    id: Some(tid.into()),
                    tags,
                    body: json!({"title": "t", "status": status, "required_approvals": 0}),
                    expected_version: None,
                },
            )
            .unwrap();
        assert!(
            !is_human_or_external_wake_item(
                &json!({"actor": "human:owner", "reason": "mention", "node_id": tid}),
                Some(&tnode),
                "human:owner",
            ),
            "{tid} mention must not be classified as human/external"
        );
    }

    for (label, item, node, wake_actor) in [
        (
            "real human message",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "human-msg-1"}),
            Some(&human_msg),
            "store",
        ),
        (
            "real human message with bare author human",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "human-bare-1"}),
            Some(&human_bare),
            "store",
        ),
        (
            "real human message without body.author",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "human-no-author-1"}),
            Some(&human_no_author),
            "store",
        ),
        (
            "real human feedback message",
            json!({"actor": "human:owner", "reason": "human_post", "node_id": "fb_root"}),
            Some(&fb_root),
            "store",
        ),
        (
            "feedback ingested by agent:feedback",
            json!({"actor": "agent:feedback", "reason": "feedback_promoted", "node_id": "fb-ingest-1"}),
            Some(&fb_ingest),
            "store",
        ),
        (
            "bridged external user with bare handle",
            json!({"actor": "agent:bridge", "reason": "mention", "node_id": "ext-bare-1"}),
            Some(&ext_bare_name),
            "store",
        ),
    ] {
        assert!(
            is_human_or_external_wake_item(&item, node, wake_actor),
            "case '{label}' MUST remain fork-eligible"
        );
    }

    seed_trunk(&store, "lead", "lead", Some("sess-1:turn-1"), Some(&tape));
    set_trunk_busy(&store, "lead", "t0");
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
    let h = build_harness(store.clone(), "lead", bin, dir.path().join("spawn"), fork_cfg);

    for (nid, tid) in [
        ("fw-src-progress-1", "fb_root"),
        ("fw-src-landed-1", "fb_root"),
        ("agent-echo-1", "agent-echo-1"),
        ("fw-promote-1", "fw-promote-1"),
    ] {
        let item = json!({
            "target": "agent:lead",
            "actor_kind": "agent",
            "delivery": "wake",
            "reason": "human_post",
            "urgent": false,
            "node_id": nid,
            "actor": "human:owner",
            "thread_id": tid,
        });
        let ev = emit_wake(
            &store,
            "lead",
            "store",
            json!({
                "target": "agent:lead",
                "reason": "human_post",
                "urgent": false,
                "node_id": nid,
                "actor": "human:owner",
                "coalesced_count": 1,
                "items": [item],
                "thread_id": tid,
            }),
        );
        assert_eq!(
            h.bridge
                .role_fork()
                .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &ev, Some(true), store.now_ms())
                .await
                .unwrap(),
            WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::InternalWake },
            "node '{nid}' must not spawn a prefix fork"
        );
    }
    assert_eq!(h.bridge.role_fork().active_fork_count("lead"), 0);

    let real_ev = emit_wake(
        &store,
        "lead",
        "store",
        json!({
            "target": "agent:lead",
            "reason": "human_post",
            "urgent": false,
            "node_id": "human-msg-1",
            "actor": "human:owner",
            "coalesced_count": 1,
            "items": [{"target": "agent:lead", "reason": "human_post", "node_id": "human-msg-1", "actor": "human:owner"}],
        }),
    );
    let dec = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &real_ev, Some(true), store.now_ms())
        .await
        .unwrap();
    assert!(matches!(dec, WakeForkDecision::Forked { .. }), "real human post must fork: {dec:?}");
    std::fs::write(gate.join("release-all"), "go").unwrap();
    h.spawn.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_trunk_mid_turn_watcher_and_relay_xor_single_reply_and_task_e2e() {
    use agent_test_common::{reply_calls, reply_text, tc};
    use impromptu_core::{Event, Output};
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_swarm::{
        watcher_cursor_get, watcher_cursor_set, StoreAgentSpec,
        StoreWiringOpts, FORK_FOLLOWUP_SOURCE,
    };
    use impromptu_turn::ContextTurnExt;
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let bin = write_handling_fake_imp(&dir.path().join("bin"), &gate);
    let tape = dir.path().join("state/impromptu/tapes/sess-1.jsonl");
    write_tape(&tape, "sess-1:turn-1");

    // 1. Real SQLite RPC StoreWatcher (`poll_ms = 250`) + `ActorBridge` (`poll_control_events =
    //    true`): write new wakes from a second handle and invoke `relay_wake_deliver` immediately so
    //    the control-loop path races ahead of `StoreWatcher`'s mid-turn `steer` preview.
    let db = dir.path().join("xor.db");
    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\npoll_ms = 250\nwatch = true\nexclude_self = true\n\n\
             [agents.lead]\n[agents.lead.config]\nmodel = \"test-model\"\n\n\
             [deploy.lead]\ntype = \"lead\"\nlifecycle = \"standing\"\nmax_forks = 1\n",
            db.display()
        ),
    )
    .unwrap();

    let st_ext = RpcStoreOpener::default().open(&StoreTarget::Sqlite(db)).unwrap();
    for id in ["t0", "t1", "t2"] {
        put_post(&st_ext, id, "human:owner", &format!("human thread {id}"));
    }
    st_ext
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("fw-src-1".into()),
                tags: vec![
                    "channel:imp::flywheel".into(),
                    "flywheel_source_reply".into(),
                    "message".into(),
                ],
                body: json!({
                    "channel": "imp::flywheel",
                    "text": "[flywheel] progress update",
                    "author": "agent:flywheel",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    seed_trunk(&st_ext, "lead", "lead", Some("sess-1:turn-1"), Some(&tape));
    let base_seq = st_ext.head_seq().unwrap();
    watcher_cursor_set(&st_ext, "lead", base_seq).unwrap();
    let _w_t0 = emit_wake(
        &st_ext,
        "lead",
        "human:owner",
        json!({
            "target": "agent:lead",
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "t0",
            "thread_id": "t0",
            "summary": "start t0",
        }),
    );

    let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut ctx = Context::with_model(Arc::new(StepReplyModel { entered_tx }));
    impromptu_turn::Turn::default().register(&mut ctx);
    let wired = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let lead_store = wired.store.clone().unwrap();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd: false,
        imp_binary: bin,
        config_path: Some(cfg.clone()),
        state_dir: Some(dir.path().join("spawn")),
        stop_grace: Duration::from_millis(250),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(support::recover_test_store(&lead_store.clone())), handle.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.config_path = Some(cfg.clone());
    ab_cfg.poll_control_events = true;
    let bridge = ActorBridge::new(ab_cfg);
    ctx.install(&spawn).unwrap();
    ctx.install(&bridge).unwrap();

    let seen_steer_seqs = Arc::new(Mutex::new(Vec::<u64>::new()));
    let sss = Arc::clone(&seen_steer_seqs);
    ctx.on("record-steer", ["steer"], move |inp, _| {
        if let Some(seq) = inp.event.payload.get("seq").and_then(Value::as_u64) {
            sss.lock().unwrap().push(seq);
        }
        async { Ok(Output::default()) }
    });
    let stop_now = Arc::new(tokio::sync::Notify::new());
    let turn_done = Arc::new(tokio::sync::Notify::new());
    let td = Arc::clone(&turn_done);
    ctx.on("record-turn-done", ["turn.done"], move |_, _| {
        td.notify_one();
        async { Ok(Output::default()) }
    });
    let sn = Arc::clone(&stop_now);
    ctx.source(move |sink, stop| {
        let sn = Arc::clone(&sn);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = sn.notified() => {}
            }
            sink.push(Event::new("shutdown", json!({"force": false})).with_priority(1));
        }
    });

    let trunk_task = tokio::spawn(async move { ctx.run().await });

    // Hold trunk mid-turn on `t0`.
    let (_msgs1, mut reply_tx) =
        tokio::time::timeout(Duration::from_secs(10), entered_rx.recv()).await.unwrap().unwrap();

    // Emit new disjoint human thread `t1` + same-thread follow-up `t1_fu`, routing via relay first.
    // (`spawn_control_loop` may claim the same seq first under `paging_lock`, so once
    // `relay_wake_deliver` returns, the relay decision has completed either way.)
    let w_t1 = emit_wake(
        &st_ext,
        "lead",
        "human:owner",
        json!({
            "target": "agent:lead",
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "t1",
            "summary": "new human thread t1",
            "items": [{"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t1"}],
        }),
    );
    let _ = bridge.relay_wake_deliver(&w_t1).await.unwrap();
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 1, "t1 must fork");
    let w_t1_fu = emit_wake(
        &st_ext,
        "lead",
        "human:owner",
        json!({
            "target": "agent:lead",
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "t1",
            "thread_id": "t1",
            "summary": "follow-up on t1",
        }),
    );
    let _ = bridge.relay_wake_deliver(&w_t1_fu).await.unwrap();

    // Emit same-thread follow-up on trunk-owned `t0` and disjoint `t2` (at `max_forks = 1`).
    let w_t0_fu = emit_wake(
        &st_ext,
        "lead",
        "human:owner",
        json!({
            "target": "agent:lead",
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "t0",
            "thread_id": "t0",
            "summary": "follow-up on t0",
        }),
    );
    let w_t2_cap = emit_wake(
        &st_ext,
        "lead",
        "human:owner",
        json!({
            "target": "agent:lead",
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "t2",
            "thread_id": "t2",
            "summary": "capped thread t2",
        }),
    );

    wait_until("t1 fork started", Duration::from_secs(5), || {
        !list_gate_prefix(&gate, "started-").is_empty()
    })
    .await;

    // Pump tool steps until `StoreWatcher` delivers `w_t2_cap` (highest seq in the batch),
    // alternating `idle` so >= 4 polls do not trip the identical-tool-batch spin guard.
    let mut step_no = 0usize;
    let mut latest_msgs = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !seen_steer_seqs.lock().unwrap().contains(&w_t2_cap.seq) {
        assert!(Instant::now() < deadline, "timed out waiting for w_t2_cap steer");
        tokio::time::sleep(Duration::from_millis(80)).await;
        step_no += 1;
        reply_tx
            .send(reply_calls(vec![tc(
                &format!("s{step_no}"),
                "agent_list",
                json!({"idle": step_no.is_multiple_of(2)}),
            )]))
            .unwrap();
        let (msgs, next_tx) =
            tokio::time::timeout(Duration::from_secs(5), entered_rx.recv()).await.unwrap().unwrap();
        latest_msgs = msgs;
        reply_tx = next_tx;
    }

    // Simulate trunk replying and creating a task for every `STORE_EVENT` wake it received on `t1`.
    for msg in &latest_msgs {
        if let Some(rem) = parse_store_event_reminder(&msg.content) {
            if rem.get("node_id").and_then(Value::as_str) == Some("t1") {
                std::fs::write(gate.join("reply-t1-lead"), "lead\n").unwrap();
                std::fs::write(gate.join("task-t1-lead"), "lead\n").unwrap();
            }
        }
    }

    let steers = seen_steer_seqs.lock().unwrap().clone();
    assert!(!steers.contains(&w_t1.seq), "forked wake leaked as mid-turn steer: {steers:?}");
    assert!(!steers.contains(&w_t1_fu.seq), "queued follow-up leaked as mid-turn steer: {steers:?}");
    assert_eq!(steers.iter().filter(|&&s| s == w_t0_fu.seq).count(), 1, "{steers:?}");
    assert_eq!(steers.iter().filter(|&&s| s == w_t2_cap.seq).count(), 1, "{steers:?}");
    assert_eq!(list_gate_prefix(&gate, "reply-t1-").len(), 1, "expected strictly 1 reply on t1");
    assert_eq!(list_gate_prefix(&gate, "task-t1-").len(), 1, "expected strictly 1 task on t1");
    assert!(list_gate_prefix(&gate, "reply-t0-").is_empty());
    assert!(list_gate_prefix(&gate, "reply-t2-").is_empty());

    // Release `t1`'s fork so the slot frees up while trunk is still mid-turn; both an automated
    // `flywheel_source_reply` and a follow-up on `t2` (already consumed by trunk mid-turn) must
    // stay on trunk rather than spawning a fork.
    let seq_before_release = st_ext.head_seq().unwrap();
    std::fs::write(gate.join("release-all"), "go").unwrap();
    wait_until("t1 fork exited and replayed follow-up", Duration::from_secs(5), || {
        bridge.role_fork().active_fork_count("lead") == 0
            && st_ext.events_since(seq_before_release, None).unwrap().iter().any(|e| {
                e.kind == EVENT_WAKE_DELIVER
                    && e.payload.get("source") == Some(&json!(FORK_FOLLOWUP_SOURCE))
            })
    })
    .await;
    let replayed_fu = st_ext
        .events_since(seq_before_release, None)
        .unwrap()
        .into_iter()
        .find(|e| {
            e.kind == EVENT_WAKE_DELIVER
                && e.payload.get("source") == Some(&json!(FORK_FOLLOWUP_SOURCE))
        })
        .expect("replayed fork_followup wake");
    assert_ne!(
        replayed_fu.actor, "agent:lead",
        "RPC fork_followup must not be self-attributed or exclude_self drops it"
    );
    let w_fw = emit_wake(
        &st_ext,
        "lead",
        "human:owner",
        json!({
            "target": "agent:lead",
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "fw-src-1",
            "items": [{"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "fw-src-1"}],
        }),
    );
    assert!(!bridge.relay_wake_deliver(&w_fw).await.unwrap(), "flywheel_source_reply must not fork");
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 0);
    let w_t2_fu = emit_wake(
        &st_ext,
        "lead",
        "human:owner",
        json!({
            "target": "agent:lead",
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "t2",
            "thread_id": "t2",
            "summary": "follow-up on trunk-consumed t2",
        }),
    );
    assert!(!bridge.relay_wake_deliver(&w_t2_fu).await.unwrap(), "t2 follow-up must stay on trunk");
    let deadline2 = Instant::now() + Duration::from_secs(10);
    while !seen_steer_seqs.lock().unwrap().contains(&w_t2_fu.seq) {
        assert!(Instant::now() < deadline2, "timed out waiting for w_t2_fu steer");
        tokio::time::sleep(Duration::from_millis(80)).await;
        step_no += 1;
        reply_tx
            .send(reply_calls(vec![tc(
                &format!("s{step_no}"),
                "agent_list",
                json!({"idle": step_no.is_multiple_of(2)}),
            )]))
            .unwrap();
        let (_msgs, next_tx) =
            tokio::time::timeout(Duration::from_secs(5), entered_rx.recv()).await.unwrap().unwrap();
        reply_tx = next_tx;
    }
    let steers_after = seen_steer_seqs.lock().unwrap().clone();
    assert!(!steers_after.contains(&w_t1.seq), "{steers_after:?}");
    assert!(!steers_after.contains(&w_t1_fu.seq), "{steers_after:?}");
    assert_eq!(
        steers_after.iter().filter(|&&s| s == replayed_fu.seq).count(),
        1,
        "replayed fork_followup must reach trunk once on RPC store with exclude_self=true: {steers_after:?}"
    );
    assert_eq!(steers_after.iter().filter(|&&s| s == w_fw.seq).count(), 1, "{steers_after:?}");
    assert_eq!(steers_after.iter().filter(|&&s| s == w_t2_fu.seq).count(), 1, "{steers_after:?}");
    assert!(list_gate_prefix(&gate, "reply-fw-src-1-").is_empty());
    assert!(list_gate_prefix(&gate, "reply-t2-").is_empty(), "t2 must never fork during same turn");

    reply_tx.send(reply_text("done")).unwrap();
    tokio::time::timeout(Duration::from_secs(5), turn_done.notified()).await.unwrap();
    stop_now.notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(10), trunk_task).await.unwrap();
    let committed_cursor = watcher_cursor_get(&st_ext, "lead").unwrap().unwrap_or(0);
    assert!(
        committed_cursor >= w_t2_fu.seq,
        "suppressed fork/queued seqs must be acked so cursor ({committed_cursor}) advances past {}",
        w_t2_fu.seq
    );
    handle.shutdown_all().await;

    // 2. Fork spawn failure e2e (missing binary): wake delivers cleanly to trunk strictly once.
    let fail_cfg = dir.path().join("fail_config.toml");
    std::fs::write(
        &fail_cfg,
        "[agents.lead]\n[agents.lead.config]\nmodel = \"test-model\"\n\n\
         [deploy.lead]\ntype = \"lead\"\nlifecycle = \"standing\"\nmax_forks = 1\n",
    )
    .unwrap();
    let (ftx, mut frx) = tokio::sync::mpsc::unbounded_channel();
    let mut fctx = Context::with_model(Arc::new(StepReplyModel { entered_tx: ftx }));
    impromptu_turn::Turn::default().register(&mut fctx);
    let fwired = wire_store_agent_lifecycle(
        &mut fctx,
        StoreWiringOpts {
            cfg_path: Some(&fail_cfg),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            register_spec: Some(StoreAgentSpec::default()),
            ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
            ..Default::default()
        },
    )
    .unwrap();
    let fstore = fwired.store.clone().unwrap();
    put_post(&support::recover_test_store(&fstore), "ft0", "human:owner", "ft0");
    put_post(&support::recover_test_store(&fstore), "ft1", "human:owner", "ft1");
    seed_trunk(&support::recover_test_store(&fstore), "lead", "lead", Some("sess-1:turn-1"), Some(&tape));
    watcher_cursor_set(fstore.as_ref(), "lead", fstore.head_seq().unwrap()).unwrap();
    let _w_ft0 = emit_wake(
        &support::recover_test_store(&fstore),
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "ft0", "thread_id": "ft0"}),
    );
    let fspawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd: false,
        imp_binary: dir.path().join("does-not-exist-imp"),
        config_path: Some(fail_cfg.clone()),
        state_dir: Some(dir.path().join("spawn-fail")),
        stop_grace: Duration::from_millis(250),
        ..SpawnConfig::default()
    });
    let fhandle = fspawn.handle();
    let mut fab_cfg = ActorBridgeConfig::new(support::wrap_test_store(support::recover_test_store(&fstore.clone())), fhandle.clone()).with_store_host(support::test_swarm_store_host());
    fab_cfg.config_path = Some(fail_cfg);
    fab_cfg.poll_control_events = true;
    let fbridge = ActorBridge::new(fab_cfg);
    fctx.install(&fspawn).unwrap();
    fctx.install(&fbridge).unwrap();

    let fail_steers = Arc::new(Mutex::new(Vec::<u64>::new()));
    let fs_c = Arc::clone(&fail_steers);
    fctx.on("record-fail-steer", ["steer"], move |inp, _| {
        if let Some(seq) = inp.event.payload.get("seq").and_then(Value::as_u64) {
            fs_c.lock().unwrap().push(seq);
        }
        async { Ok(Output::default()) }
    });
    let fstop = Arc::new(tokio::sync::Notify::new());
    let fstop_c = Arc::clone(&fstop);
    fctx.source(move |sink, stop| {
        let fstop_c = Arc::clone(&fstop_c);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = fstop_c.notified() => {}
            }
            sink.push(Event::new("shutdown", json!({"force": false})).with_priority(1));
        }
    });
    let ftask = tokio::spawn(async move { fctx.run().await });
    let (_fm1, mut freply) =
        tokio::time::timeout(Duration::from_secs(10), frx.recv()).await.unwrap().unwrap();
    let w_ft1 = emit_wake(
        &support::recover_test_store(&fstore),
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "ft1"}),
    );
    assert!(!fbridge.relay_wake_deliver(&w_ft1).await.unwrap());
    let fdeadline = Instant::now() + Duration::from_secs(10);
    let mut fstep = 0usize;
    while !fail_steers.lock().unwrap().contains(&w_ft1.seq) {
        assert!(Instant::now() < fdeadline, "failed-fork wake was dropped instead of reaching trunk");
        tokio::time::sleep(Duration::from_millis(50)).await;
        fstep += 1;
        freply
            .send(reply_calls(vec![tc(
                &format!("f{fstep}"),
                "agent_list",
                json!({"idle": fstep.is_multiple_of(2)}),
            )]))
            .unwrap();
        let (_m, next_tx) =
            tokio::time::timeout(Duration::from_secs(5), frx.recv()).await.unwrap().unwrap();
        freply = next_tx;
    }
    assert_eq!(fail_steers.lock().unwrap().iter().filter(|&&s| s == w_ft1.seq).count(), 1);
    assert_eq!(fbridge.role_fork().active_fork_count("lead"), 0);
    fstop.notify_one();
    let _ = freply.send(reply_text("done"));
    let _ = tokio::time::timeout(Duration::from_secs(10), ftask).await.unwrap();
    fhandle.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unwrapped_primary_watcher_skips_self_fork_in_relay() {
    use impromptu_swarm::{StoreAgentSpec, StoreWiringOpts};

    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);
    let tape = dir.path().join("state/impromptu/tapes/sess-1.jsonl");
    write_tape(&tape, "sess-1:turn-1");

    // Wire store without `max_forks` in config so `StoreAdapter` installs an unwrapped primary
    // `StoreWatcher`, then install `ActorBridge` with a programmatic `with_role_fork` override.
    let mut ctx = Context::new();
    let wired = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            register_spec: Some(StoreAgentSpec::default()),
            ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
            ..Default::default()
        },
    )
    .unwrap();
    let store = wired.store.unwrap();
    put_post(&support::recover_test_store(&store), "t0", "human:owner", "t0");
    put_post(&support::recover_test_store(&store), "t1", "human:owner", "t1");
    seed_trunk(&support::recover_test_store(&store), "lead", "lead", Some("sess-1:turn-1"), Some(&tape));
    set_trunk_busy(&support::recover_test_store(&store), "lead", "t0");

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd: false,
        imp_binary: bin,
        state_dir: Some(dir.path().join("spawn")),
        stop_grace: Duration::from_millis(250),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(support::recover_test_store(&store.clone())), handle.clone()).with_store_host(support::test_swarm_store_host()))
        .with_role_fork(fork_cfg);
    ctx.install(&spawn).unwrap();
    ctx.install(&bridge).unwrap();

    let w1 = emit_wake(
        &support::recover_test_store(&store),
        "lead",
        "store",
        json!({"target": "agent:lead", "actor": "human:owner", "reason": "human_post", "node_id": "t1"}),
    );
    assert!(
        !bridge.relay_wake_deliver(&w1).await.unwrap(),
        "relay must not fork self wake behind an unwrapped primary StoreWatcher"
    );
    assert_eq!(bridge.role_fork().active_fork_count("lead"), 0);
    handle.shutdown_all().await;
}

const ROLE_FORK_SCOPED_PROBE_ENV: &str = "IMP_TEST_ROLE_FORK_SCOPED_PROBE";

#[test]
fn role_fork_scoped_register_spec_probe_entry() {
    let Ok(raw) = std::env::var(ROLE_FORK_SCOPED_PROBE_ENV) else {
        return;
    };
    let cfg: Value = serde_json::from_str(&raw).unwrap();
    let principal = cfg["principal"].as_str().unwrap();
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    configure_swarm_store(&store);
    if let Some(node) = cfg.get("node").filter(|v| !v.is_null()) {
        let tags: Vec<String> = serde_json::from_value(node["tags"].clone()).unwrap();
        store
            .node_put(
                &impromptu_store::human_caller(),
                NodePutReq {
                    id: Some(format!("agent:{principal}")),
                    tags,
                    body: node["body"].clone(),
                    expected_version: None,
                },
            )
            .unwrap();
    } else if cfg["deleted"].as_bool().unwrap_or(false) {
        impromptu_swarm::actor_upsert_host_spawn(
            &store,
            &Caller::new(principal),
            ActorUpsertReq { id: Some(principal.into()), ..Default::default() },
            &[],
        )
        .unwrap();
        impromptu_swarm::actor_delete(&store, &impromptu_store::human_caller(), principal).unwrap();
    }
    let before = store.node_get(&format!("agent:{principal}")).unwrap().map(|n| n.version);
    let spec = impromptu_swarm::StoreAgentSpec {
        model: Some("lead/m".into()),
        command: Some("imp".into()),
        args: vec!["--principal".into(), principal.into()],
        cwd: None,
    };
    if let Err(err) =
        impromptu_swarm::register_agent_spec(&store, principal, Some("lead"), &spec, Some("lead/m"))
    {
        let after = store.node_get(&format!("agent:{principal}")).unwrap().map(|n| n.version);
        assert_eq!(after, before, "failed scoped register_agent_spec must not mutate store");
        eprintln!("{err}");
        std::process::exit(42);
    }
}

fn run_role_fork_scoped_register_spec(
    store: &Store,
    principal: &str,
    deleted: bool,
) -> Result<(), String> {
    let node = store
        .node_get(&format!("agent:{principal}"))
        .unwrap()
        .map(|n| json!({ "tags": n.tags, "body": n.body }));
    let payload = json!({ "principal": principal, "node": node, "deleted": deleted });
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "role_fork_scoped_register_spec_probe_entry", "--nocapture"])
        .env(ROLE_FORK_SCOPED_PROBE_ENV, payload.to_string())
        .env(
            impromptu_store::STORE_AUTH_TOKEN_ENV,
            format!("agent:{principal}.{}", "c".repeat(64)),
        )
        .output()
        .unwrap();
    if out.status.success() {
        Ok(())
    } else {
        assert_eq!(out.status.code(), Some(42), "stderr={}", String::from_utf8_lossy(&out.stderr));
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retired_and_deleted_role_fork_resists_late_resurrection_until_host_respawn() {
    use impromptu_swarm::{
        actor_delete, actor_upsert_host_spawn, is_retired_actor, promote_turn_activity,
        promote_turn_thinking, record_turn_end, record_turn_start, register_agent_tools,
        set_working_on, touch_actor_heartbeat, touch_actor_heartbeat_online_if,
    };

    let dir = tempfile::tempdir().unwrap();
    let store = new_store();

    let gate = dir.path().join("gate");
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);
    let tape = dir.path().join("state/impromptu/tapes/sess-1.jsonl");
    write_tape(&tape, "sess-1:turn-1");

    let fork_cfg = RoleForkConfig::default().with_role(
        "lead",
        RoleForkPolicy { supports_fork: true, max_forks: 2, ..RoleForkPolicy::default() },
    );
    let h = build_harness(store.clone(), "lead", bin, dir.path().join("spawn"), fork_cfg);

    // Register busy trunk `lead` with committed turn 1 and fork a parallel user wake.
    put_post(&store, "thread-a", "human:alice", "question a");
    put_post(&store, "thread-b", "human:alice", "question b");
    seed_trunk(&store, "lead", "lead", Some("sess-1:turn-1"), Some(&tape));
    set_trunk_busy(&store, "lead", "thread-a");

    let wake = emit_wake(
        &store,
        "lead",
        "human:alice",
        json!({
            "from": "human:alice",
            "kind": "message",
            "node_id": "thread-b",
            "thread_id": "thread-b",
        }),
    );
    let dec = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &wake, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: fork_id, .. } = dec else {
        panic!("expected busy trunk user wake to spawn a fork, got {dec:?}");
    };
    wait_until("fork started", Duration::from_secs(5), || {
        gate.join(format!("started-{fork_id}")).is_file()
    })
    .await;

    // While live, the host-spawned fork passes scoped-child `register_agent_spec`.
    run_role_fork_scoped_register_spec(&store, &fork_id, false)
        .expect("live host-spawned fork must pass scoped register_agent_spec");

    // Release the fork so `on_child_exit` -> `retire_fork_actor` retires it.
    std::fs::write(gate.join(format!("release-{fork_id}")), "0").unwrap();
    wait_until("fork retired", Duration::from_secs(5), || {
        actor_get(&store, &fork_id).unwrap().as_ref().is_some_and(is_fork_actor_retired)
    })
    .await;

    let retired = actor_get(&store, &fork_id).unwrap().unwrap();
    assert!(is_fork_actor(&retired) && is_fork_actor_retired(&retired) && is_retired_actor(&retired));
    assert!(retired.offline);
    let retired_hb = retired.heartbeat_ms;
    let retired_ver = retired.version;

    append_tape_turn(&tape, "sess-1", 2, "sess-1:turn-2", "completed");
    let late_cp = TurnCheckpoint {
        status: Some("completed".into()),
        turn: Some(2),
        session_id: Some("sess-1".into()),
        tape_path: Some(tape.to_string_lossy().into_owned()),
        trace_id: Some("imp-1000-1700000000000-2".into()),
        prefix_path: None,
    };
    let exercise_late_writes =
        |store: Store, fid: String, cp: TurnCheckpoint, deleted: bool| async move {
            let fc = Caller::new(&fid);
            touch_actor_heartbeat(&store, &fid);
            touch_actor_heartbeat_online_if(&store, &fid, || true);
            assert!(record_turn_start(&store, &fid, &json!({ "node_id": "thread-b" }), Some(3))
                .unwrap()
                .is_none());
            assert!(promote_turn_thinking(&store, &fid).unwrap().is_none());
            assert!(promote_turn_activity(&store, &fid).unwrap().is_none());
            assert!(record_turn_end(&store, &fid, Some(4)).unwrap().is_none());
            assert!(!record_actor_turn_checkpoint(&store, &fid, &cp).unwrap());
            assert!(set_working_on(&store, &fc, Some("thread-b")).is_err());
            assert!(actor_upsert(
                &store,
                &fc,
                ActorUpsertReq {
                    id: Some(fid.clone()),
                    working_on: Some("thread-b".into()),
                    meta: Some(json!({ "status": "online" })),
                    ..Default::default()
                },
            )
            .is_err());
            let mut ctx = Context::new();
            let router = impromptu_store::StoreRouter::new(store.clone(), fc);
            register_agent_tools(&mut ctx, &router);
            let upsert_fn = ctx.funcs.into_iter().find(|f| f.name == "agent_upsert").unwrap();
            assert!(upsert_fn
                .invoke(
                    impromptu_core::Input::new(
                        "agent_upsert",
                        impromptu_core::Event::new("tool.call", json!({ "meta": { "status": "online" } })),
                        1,
                    ),
                    None,
                )
                .await
                .is_err());
            assert!(run_role_fork_scoped_register_spec(&store, &fid, deleted).is_err());
        };

    exercise_late_writes(store.clone(), fork_id.clone(), late_cp.clone(), false).await;

    let still_retired = actor_get(&store, &fork_id).unwrap().unwrap();
    assert!(still_retired.offline && is_fork_actor_retired(&still_retired));
    assert_eq!(still_retired.heartbeat_ms, retired_hb);
    assert_eq!(still_retired.version, retired_ver);
    assert!(!still_retired.is_turn_active() && still_retired.working_on.is_none());
    assert!(still_retired.meta.get("last_committed_turn_id").is_none());

    // Delete the fork actor -> all late writes fail closed and leave `actor_get == None`.
    assert!(actor_delete(&store, &Caller::store(), &fork_id).unwrap());
    exercise_late_writes(store.clone(), fork_id.clone(), late_cp.clone(), true).await;
    assert!(actor_get(&store, &fork_id).unwrap().is_none());

    // Live trunk `lead` remains unaffected, and an explicit host spawn cleanly reactivates.
    assert!(record_actor_turn_checkpoint(&store, "lead", &late_cp).unwrap());
    let respawned = actor_upsert_host_spawn(
        &store,
        &Caller::new(&fork_id),
        ActorUpsertReq {
            id: Some(fork_id.clone()),
            tags: vec!["ephemeral".into(), fork_of_tag("lead")],
            handles: vec!["role:lead".into()],
            meta: Some(json!({ "ephemeral": true, "fork_of": "lead" })),
            ..Default::default()
        },
        &["role:lead".into()],
    )
    .unwrap();
    assert!(!respawned.offline && !is_retired_actor(&respawned));
    assert!(record_actor_turn_checkpoint(&store, &fork_id, &late_cp).unwrap());
    run_role_fork_scoped_register_spec(&store, &fork_id, false).unwrap();

    h.spawn.shutdown_all().await;
}

#[tokio::test]
async fn standing_restart_replays_aborted_and_prioritizes_human_post_over_stale_backlog() {
    use agent_test_common::{reply_calls, reply_text, tc, MockModel};
    use impromptu_core::{Event, Output};
    use impromptu_store::open_store_path;
    use impromptu_swarm::activity::{
        META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS,
    };
    use impromptu_swarm::{
        watcher_cursor_get, StoreWiringOpts,
    };
    use impromptu_turn::{ContextTurnExt, Message, Model, ModelReply, StreamChunk, Turn};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct BlockingModel {
        started: Arc<tokio::sync::Notify>,
        gate: Arc<tokio::sync::Notify>,
    }
    #[async_trait::async_trait]
    impl Model for BlockingModel {
        async fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &mut (dyn FnMut(StreamChunk) + Send),
        ) -> Result<ModelReply, String> {
            self.started.notify_one();
            let _ = tokio::time::timeout(Duration::from_secs(2), self.gate.notified()).await;
            reply_calls(vec![tc("c_abort", "agent_list", json!({}))])
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[store]\npath = {:?}\nwatch = true\npoll_ms = 15\n",
            db_path.to_string_lossy()
        ),
    )
    .unwrap();

    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);

    // Seed an active turn interrupted by binary reload: first wake is a stale non-urgent
    // `task_approved`, followed by a mid-turn `human_post` delivered before abort/restart.
    let stale_wake = store
        .emit_event(
            &Caller::raw("agent:dispatcher"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "task_approved",
                "urgent": false,
                "node_id": "task-10",
                "thread_id": "thread-task-10",
                "actor": "store",
                "source_seq": 1,
                "summary": "task_approved: task-10",
            })),
        )
        .unwrap();

    let human_msg = store
        .node_put(
            &Caller::raw("human:alice"),
            NodePutReq {
                id: Some("msg-human-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "Are responses working after reload?",
                    "author": "human:alice",
                    "channel": "main",
                    "created_at": 1_700_000_001_000_i64,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let human_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "human_post",
                "urgent": false,
                "node_id": human_msg.id,
                "actor": "human:alice",
                "source_seq": stale_wake.seq + 1,
                "summary": "Are responses working after reload?",
            })),
        )
        .unwrap();

    // Generation 1 of standing `lead`: enters first turn, is aborted mid-turn by hot-reload
    // shutdown before replying — neither `watcher_cursors` nor `consumed_wake_seq` may swallow
    // the unanswered `human_post`.
    let started = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut ctx1 = Context::with_model(Arc::new(BlockingModel {
        started: Arc::clone(&started),
        gate: Arc::clone(&gate),
    }));
    Turn::default().register(&mut ctx1);
    wire_store_agent_lifecycle(
        &mut ctx1,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let gate_shut = Arc::clone(&gate);
    ctx1.source(move |sink, _| {
        let started = Arc::clone(&started);
        let gate_shut = Arc::clone(&gate_shut);
        async move {
            let _ = tokio::time::timeout(Duration::from_secs(3), started.notified()).await;
            tokio::time::sleep(Duration::from_millis(60)).await;
            sink.push(Event::new("shutdown", json!({ "force": false })).with_priority(3));
            tokio::time::sleep(Duration::from_millis(20)).await;
            gate_shut.notify_waiters();
        }
    });
    ctx1.run().await.unwrap();

    let cursor_after_abort = watcher_cursor_get(&store, "agent:lead").unwrap().unwrap_or(0);
    assert!(
        cursor_after_abort < stale_wake.seq && cursor_after_abort < human_wake.seq,
        "aborted mid-turn shutdown must not advance watcher cursor past uncommitted wakes: cursor={cursor_after_abort}, stale={}, human={}",
        stale_wake.seq,
        human_wake.seq
    );
    let lead_after_abort = actor_get(&store, "lead").unwrap().unwrap();
    assert!(
        lead_after_abort.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0)
            < stale_wake.seq,
        "aborted turn must not advance consumed_wake_seq: {:?}",
        lead_after_abort.meta
    );
    assert!(
        !lead_after_abort
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().filter_map(Value::as_u64).any(|s| s == human_wake.seq)),
        "aborted turn must not mark unanswered human_post in fork_consumed_seqs: {:?}",
        lead_after_abort.meta
    );

    // Also enqueue an already-answered human post (verify idempotency: not re-delivered on boot)
    // and an urgent human post (verify priority: urgent > human_post > stale task_approved).
    let answered_msg = store
        .node_put(
            &Caller::raw("human:alice"),
            NodePutReq {
                id: Some("msg-human-answered".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "Already answered before restart",
                    "author": "human:alice",
                    "channel": "main",
                    "created_at": 1_700_000_002_000_i64,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let answered_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "human_post",
                "urgent": false,
                "node_id": answered_msg.id,
                "actor": "human:alice",
                "summary": "Already answered before restart",
            })),
        )
        .unwrap();
    let prior_reply = store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("msg-lead-reply-0".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "Handled already.",
                    "author": "agent:lead",
                    "channel": "main",
                    "created_at": 1_700_000_003_000_i64,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_typed(
            &Caller::new("lead"),
            &prior_reply.id,
            &impromptu_store::Handle::Node(answered_msg.id.clone()),
            &impromptu_store::EdgeKind::new("replies_to").unwrap(),
        )
        .unwrap();

    // Also enqueue a stale automated `[flywheel]` echo and a terminal-task `mention` wake with
    // `actor=human:owner`; both must be auto-acked on boot replay without blocking human wakes.
    let fw_echo = store
        .node_put(
            &Caller::raw("human:alice"),
            NodePutReq {
                id: Some("msg-fw-echo-boot".into()),
                tags: vec!["message".into(), "channel:main".into(), "flywheel_source_reply".into()],
                body: json!({
                    "body": "[flywheel] task-450 landed",
                    "author": "agent:flywheel",
                    "channel": "main",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let _fw_echo_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "reason": "human_post",
                "urgent": false,
                "node_id": fw_echo.id,
                "actor": "human:alice",
                "summary": "[flywheel] task-450 landed",
            })),
        )
        .unwrap();
    let done_task = store
        .node_put(
            &Caller::raw("human:alice"),
            NodePutReq {
                id: Some("task-450-boot".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Already closed", "status": "done" }),
                expected_version: None,
            },
        )
        .unwrap();
    let _done_task_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "reason": "mention",
                "urgent": false,
                "node_id": done_task.id,
                "actor": "human:alice",
                "summary": "mention on closed task-450",
            })),
        )
        .unwrap();

    let urgent_msg = store
        .node_put(
            &Caller::raw("human:alice"),
            NodePutReq {
                id: Some("msg-human-urgent".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "Urgent decision follow-up",
                    "author": "human:alice",
                    "channel": "main",
                    "created_at": 1_700_000_004_000_i64,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let urgent_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "human_post",
                "urgent": true,
                "node_id": urgent_msg.id,
                "actor": "human:alice",
                "summary": "Urgent decision follow-up",
            })),
        )
        .unwrap();

    // Generation 2 of standing `lead`: must wake on `urgent_wake` then unanswered `human_post`
    // BEFORE stale `task_approved`, skip `answered_msg`, keep `consumed_wake_seq < stale_wake.seq`
    // until `stale_wake` completes, and then advance cleanly after all turns complete.
    let turn_order: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let turn_order_h = Arc::clone(&turn_order);
    type ConsumedSnapshot = (u64, Vec<u64>);
    let consumed_after_first: Arc<Mutex<Option<ConsumedSnapshot>>> = Arc::new(Mutex::new(None));
    let consumed_h = Arc::clone(&consumed_after_first);
    let done_count = Arc::new(AtomicUsize::new(0));
    let done_notify = Arc::new(tokio::sync::Notify::new());
    let model_step = Arc::new(AtomicUsize::new(0));
    let mut ctx2 = Context::with_model(Arc::new(MockModel::dynamic(move |_| {
        if model_step.fetch_add(1, Ordering::SeqCst) == 1 {
            reply_calls(vec![tc(
                "rep1",
                "store_reply",
                json!({
                    "node_id": "msg-human-1",
                    "body": "Replied right after restart!",
                    "to": ["human:alice"],
                }),
            )])
        } else {
            reply_text("done")
        }
    })));
    Turn::default().register(&mut ctx2);
    wire_store_agent_lifecycle(
        &mut ctx2,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    ctx2.on("record-start", ["store.event"], move |inp, _| {
        if inp.event.payload.get("turn").and_then(Value::as_bool) == Some(true) {
            if let Some(seq) = inp.event.payload.get("seq").and_then(Value::as_u64) {
                turn_order_h.lock().unwrap().push(seq);
            }
        }
        async { Ok(Output::default()) }
    });
    let st_done = store.clone();
    let dn_h = Arc::clone(&done_notify);
    let dc_h = Arc::clone(&done_count);
    ctx2.func(
        impromptu_core::Func::on("record-done", ["turn.done"], move |_, _| {
            let n = dc_h.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                let a = actor_get(&st_done, "lead").unwrap().unwrap();
                let c = a.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0);
                let fc: Vec<u64> = a
                    .meta
                    .get(META_FORK_CONSUMED_SEQS)
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                *consumed_h.lock().unwrap() = Some((c, fc));
            }
            if n >= 3 {
                dn_h.notify_one();
            }
            async { Ok(Output::default()) }
        })
        .with_priority(100),
    );
    ctx2.source(move |sink, _| {
        let done_notify = Arc::clone(&done_notify);
        async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), done_notify.notified()).await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            sink.push(Event::new("shutdown", json!({ "force": false })).with_priority(3));
        }
    });
    ctx2.run().await.unwrap();

    let seen = turn_order.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![urgent_wake.seq, human_wake.seq, stale_wake.seq],
        "restarted lead must prioritize urgent > unanswered human_post > stale task_approved and skip already-answered wake (answered={}): {seen:?}",
        answered_wake.seq
    );
    let (c1, fc1) = consumed_after_first.lock().unwrap().clone().expect("first turn done");
    assert!(
        c1 < stale_wake.seq && fc1.contains(&urgent_wake.seq),
        "out-of-order urgent/human_post turn must not advance consumed_wake_seq past older unacked wake: c1={c1}, fc1={fc1:?}, stale={}",
        stale_wake.seq
    );
    let lead_final = actor_get(&store, "lead").unwrap().unwrap();
    assert!(
        lead_final.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0)
            >= urgent_wake.seq,
        "consumed_wake_seq must catch up once backlog drains: {:?}",
        lead_final.meta
    );
    assert!(
        watcher_cursor_get(&store, "agent:lead").unwrap().unwrap_or(0) >= urgent_wake.seq,
        "watcher cursor must advance past all handled wakes"
    );
}

#[tokio::test]
async fn prefix_fork_single_owner_records_consumed_and_recovers_aborted_fork_across_trunk_restart() {
    use agent_test_common::{reply_text, MockModel};
    use impromptu_core::{Event, Output};
    use impromptu_store::open_store_path;
    use impromptu_swarm::activity::META_FORK_CONSUMED_SEQS;
    use impromptu_swarm::{
        watcher_cursor_get, StoreWiringOpts,
    };
    use impromptu_turn::{ContextTurnExt, Turn};
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let state_dir = tmp.path().join("state");
    let tape = state_dir.join("impromptu/tapes/sess-trunk.jsonl");
    write_tape(&tape, "sess-trunk:turn-1");

    // Fake fork binary: exits 0 cleanly and sets `last_turn_status = "completed"` unless prompt
    // contains `ABORT_FORK`, in which case it exits non-zero to simulate reload kill/abort.
    let bin = tmp.path().join("fake-fork.sh");
    std::fs::write(
        &bin,
        "#!/bin/sh\ncase \"$*\" in\n  *ABORT_FORK*) exit 143 ;;\n  *) sleep 0.05; exit 0 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[store]\npath = {:?}\nwatch = true\nwatch_kinds = [\"wake.deliver\"]\npoll_ms = 15\n\n[deploy.lead]\ntype = \"lead\"\nlifecycle = \"standing\"\nmax_forks = 2\n",
            db_path.to_string_lossy()
        ),
    )
    .unwrap();

    impromptu_store::seed_store_owner_path(&db_path, "human:alice").unwrap();
    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);

    actor_upsert(
        &store,
        &Caller::raw("human:alice"),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["role:lead".into()],
            endpoints: Some(vec!["proc://lead".into()]),
            meta: Some(json!({
                META_ACTIVE_TURN: true,
                META_ACTIVE_THREAD: "thread-a",
                META_ACTIVE_NODE: "thread-a",
                "last_committed_turn_id": "sess-trunk:turn-1",
                "last_committed_session_id": "sess-trunk",
                "last_committed_tape_path": tape.to_string_lossy(),
            })),
            ..Default::default()
        },
    )
    .unwrap();

    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
    let h = build_harness(store.clone(), "lead", bin.clone(), state_dir.clone(), fork_cfg.clone());

    // 1. Live prefix-fork completion records `fork_consumed_seqs` on trunk and suppresses any
    //    duplicate trunk replay even across a trunk restart with an older watcher cursor.
    put_post(&store, "fb-ok", "human:alice", "Clean up hover overlay modals");
    let fb_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "human_post",
                "urgent": false,
                "node_id": "fb-ok",
                "actor": "human:alice",
                "source_seq": 10,
                "summary": "Clean up hover overlay modals",
            })),
        )
        .unwrap();
    let d1 = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &fb_wake, Some(true), 1_000)
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: fp_ok, .. } = d1 else {
        panic!("expected Forked, got {d1:?}");
    };
    // Mark fork turn completed in Store and wait for clean exit -> `fork_consumed_seqs` updated.
    let _ = actor_patch_meta(
        &store,
        &Caller::new(&fp_ok),
        &fp_ok,
        [("last_turn_status".into(), Some(json!("completed")))],
        None,
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let lead = actor_get(&store, "lead").unwrap().unwrap();
        let consumed: Vec<u64> = lead
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        if consumed.contains(&fb_wake.seq) && consumed.contains(&10) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for fork_consumed_seqs: {:?}", lead.meta);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 2. While a second fork is still live (orphaned across trunk restart), trunk must NOT
    //    double-handle its wake; and a third wake whose fork aborted mid-reload + a stale
    //    non-urgent wake must replay `aborted_human` FIRST and `fb_ok` ZERO times.
    let live_child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let live_pid = live_child.id();
    put_post(&store, "fb-live", "human:alice", "Live fork still working");
    let live_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "human_post",
                "urgent": false,
                "node_id": "fb-live",
                "actor": "human:alice",
                "summary": "Live fork still working",
            })),
        )
        .unwrap();
    impromptu_swarm::actor_upsert_host_spawn(
        &store,
        &Caller::new("lead-f-99"),
        ActorUpsertReq {
            id: Some("lead-f-99".into()),
            tags: vec!["ephemeral".into(), fork_of_tag("lead")],
            handles: vec!["role:lead".into()],
            endpoints: Some(vec!["proc://lead-f-99".into()]),
            meta: Some(json!({
                "ephemeral": true,
                "fork_of": "lead",
                "fork_origin_thread": "fb-live",
                "fork_wake_seq": live_wake.seq,
                "active_wake_seq": live_wake.seq,
                "active_turn": true,
                "pid": live_pid,
            })),
            ..Default::default()
        },
        &["role:lead".into()],
    )
    .unwrap();

    let stale_bg = store
        .emit_event(
            &Caller::raw("agent:dispatcher"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "task_approved",
                "urgent": false,
                "node_id": "task-99",
                "thread_id": "thread-task-99",
                "actor": "store",
                "summary": "task_approved: task-99",
            })),
        )
        .unwrap();

    put_post(&store, "msg-fork-aborted", "human:alice", "ABORT_FORK question on main");
    let aborted_wake = store
        .emit_event(
            &Caller::raw("human:alice"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "actor_kind": "agent",
                "reason": "human_post",
                "urgent": false,
                "node_id": "msg-fork-aborted",
                "actor": "human:alice",
                "summary": "ABORT_FORK question on main",
            })),
        )
        .unwrap();
    // Re-mark lead active and fork `aborted_wake`; fake binary exits 143 -> emits `fork_recovery`.
    let _ = actor_patch_meta(
        &store,
        &Caller::new("lead"),
        "lead",
        [(META_ACTIVE_TURN.into(), Some(json!(true))), (META_ACTIVE_THREAD.into(), Some(json!("thread-a")))],
        None,
    );
    let d3 = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "agent:lead", &aborted_wake, Some(true), 2_000)
        .await
        .unwrap();
    assert!(matches!(d3, WakeForkDecision::Forked { .. }), "expected Forked, got {d3:?}");
    let deadline = Instant::now() + Duration::from_secs(3);
    let recovery_seq = loop {
        if let Some(rev) = store.events_since(aborted_wake.seq, None).unwrap().into_iter().find(|e| {
            e.kind == EVENT_WAKE_DELIVER
                && e.payload.get("source").and_then(Value::as_str) == Some(FORK_RECOVERY_SOURCE)
                && e.payload.get("node_id").and_then(Value::as_str) == Some("msg-fork-aborted")
        }) {
            break rev.seq;
        }
        assert!(Instant::now() < deadline, "timed out waiting for fork_recovery wake");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    h.spawn.shutdown_all().await;

    // Boot a brand-new trunk `lead` process from cursor 0 (simulating trunk restart before cursor
    // advanced): `fb_wake` (completed fork) is suppressed, `live_wake` (live orphan fork) is
    // suppressed + held, `aborted_wake` is reclaimed ONCE (no double-replay with `recovery_seq`)
    // ahead of `stale_bg`, and completing `lead-f-99` advances cursor & `fork_consumed_seqs`.
    let seen_turns: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_h = Arc::clone(&seen_turns);
    let two_done = Arc::new(tokio::sync::Notify::new());
    let two_done_h = Arc::clone(&two_done);
    let mut trunk_ctx = Context::with_model(Arc::new(MockModel::dynamic(|_| reply_text("ok"))));
    Turn::default().register(&mut trunk_ctx);
    let spawn2 = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: PROC_SCHEME.into(),
        imp_binary: bin,
        state_dir: Some(state_dir),
        ..SpawnConfig::default()
    });
    let bridge2 =
        ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn2.handle()).with_store_host(support::test_swarm_store_host())).with_role_fork(fork_cfg);
    wire_store_agent_lifecycle(
        &mut trunk_ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    spawn2.register(&mut trunk_ctx).unwrap();
    bridge2.register(&mut trunk_ctx).unwrap();
    trunk_ctx.on("cap-start", ["store.event"], move |inp, _| {
        if inp.event.payload.get("turn").and_then(Value::as_bool) == Some(true) {
            if let Some(seq) = inp.event.payload.get("seq").and_then(Value::as_u64) {
                seen_h.lock().unwrap().push(seq);
            }
        }
        async { Ok(Output::default()) }
    });
    let seen_done = Arc::clone(&seen_turns);
    trunk_ctx.on("cap-done", ["turn.done"], move |_, _| {
        if seen_done.lock().unwrap().len() >= 2 {
            two_done_h.notify_one();
        }
        async { Ok(Output::default()) }
    });
    let st_mon = store.clone();
    let live_child = Arc::new(Mutex::new(Some(live_child)));
    trunk_ctx.source(move |sink, _| {
        let two_done = Arc::clone(&two_done);
        let st_mon = st_mon.clone();
        let live_child = Arc::clone(&live_child);
        async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), two_done.notified()).await;
            // While `lead-f-99` is alive, cursor must remain held behind `live_wake.seq`.
            tokio::time::sleep(Duration::from_millis(40)).await;
            let held = watcher_cursor_get(&st_mon, "agent:lead").unwrap().unwrap_or(0);
            assert!(
                held < live_wake.seq,
                "cursor must stay held behind live orphan fork wake {}: held={held}",
                live_wake.seq
            );
            // Simulate `lead-f-99` completing cleanly while restarted trunk is up.
            let _ = actor_patch_meta(
                &st_mon,
                &Caller::new("lead-f-99"),
                "lead-f-99",
                [("last_turn_status".into(), Some(json!("completed")))],
                None,
            );
            let _ = impromptu_swarm::retire_fork_actor(&st_mon, None, "lead-f-99", Some("fork_exited"));
            if let Some(mut child) = live_child.lock().unwrap().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            tokio::time::sleep(Duration::from_millis(260)).await;
            sink.push(Event::new("shutdown", json!({ "force": false })).with_priority(3));
        }
    });
    trunk_ctx.run().await.unwrap();

    let turns = seen_turns.lock().unwrap().clone();
    assert_eq!(
        turns,
        vec![aborted_wake.seq, stale_bg.seq],
        "expected only [aborted_wake={}, stale_bg={}] (no fb_wake={}, no live_wake={}, no dup recovery={}): got {turns:?}",
        aborted_wake.seq,
        stale_bg.seq,
        fb_wake.seq,
        live_wake.seq,
        recovery_seq
    );
    let lead_end = actor_get(&store, "lead").unwrap().unwrap();
    let fcs: Vec<u64> = lead_end
        .meta
        .get(META_FORK_CONSUMED_SEQS)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    assert!(
        fcs.contains(&fb_wake.seq) && fcs.contains(&live_wake.seq),
        "expected both completed forks in fork_consumed_seqs: {fcs:?}"
    );
    assert!(
        watcher_cursor_get(&store, "agent:lead").unwrap().unwrap_or(0) >= recovery_seq,
        "cursor must advance past all wakes after live orphan fork completes"
    );
}

#[tokio::test]
async fn btw_side_question_forces_idle_and_busy_fork_and_enforces_read_only_guard() {
    use impromptu_core::{CancellationToken, Event, Func, Output};
    use impromptu_swarm::{
        check_side_question_tool_call, is_retired_actor, reply_in_store, ReplyReq,
        ENV_FORK_READ_ONLY, FORK_FOLLOWUP_SOURCE, SIDE_QUESTION_BOUNDARY_TAG,
    };
    use impromptu_turn::{
        ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt, Message, ToolAuthorizer, ToolCall,
        TurnState,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(&tmp.path().join("bin"), &gate);
    let tape = tmp.path().join("state/impromptu/tapes/sess-1.jsonl");
    write_tape(&tape, "sess-1:turn-1");

    let store = new_store();
    seed_trunk(&store, "lead", "lead", None, None);
    put_post(&store, "t-parent", "human:owner", "Main work thread");

    let btw1 = reply_in_store(
        &store,
        &Caller::new("human:owner"),
        ReplyReq {
            body: "Side question one?".into(),
            thread_id: Some("t-parent".into()),
            side_question: true,
            branch_id: Some("branch-sq-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(1));
    let mut h = build_harness(store.clone(), "lead", bin.clone(), tmp.path().join("sd"), cfg);

    // 1. Cold (no checkpoint) falls back cleanly to trunk with NoCommittedTurn (not TrunkIdle!).
    let w_cold = emit_wake(
        &store,
        "lead",
        "human:owner",
        json!({"reason": "human_post", "actor": "human:owner", "node_id": btw1.message.id, "summary": "Side question one?"}),
    );
    let d_cold = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "lead", &w_cold, Some(false), 1_000)
        .await
        .unwrap();
    assert_eq!(d_cold, WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::NoCommittedTurn });

    // Record verified checkpoint while trunk remains IDLE.
    assert!(record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-1".into()),
            tape_path: Some(tape.display().to_string()),
            trace_id: Some("imp-1".into()),
            prefix_path: None,
        },
    )
    .unwrap());

    // Normal post while idle still returns TrunkIdle.
    let w_norm = emit_wake(
        &store,
        "lead",
        "human:owner",
        json!({"reason": "human_post", "actor": "human:owner", "node_id": "t-parent", "summary": "hi"}),
    );
    assert_eq!(
        h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "lead", &w_norm, Some(false), 1_100).await.unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::TrunkIdle }
    );

    // 2. /btw while trunk is IDLE spawns a one-shot prefix fork with read-only + headless env & tail reminder.
    let w_idle = emit_wake(
        &store,
        "lead",
        "human:owner",
        json!({"reason": "human_post", "actor": "human:owner", "node_id": btw1.message.id, "summary": "Side question one?"}),
    );
    let d_idle = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "lead", &w_idle, Some(false), 1_200)
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: fp1, origin_thread: ot1, .. } = d_idle else {
        panic!("expected idle /btw to fork, got {d_idle:?}");
    };
    assert_eq!(ot1, "branch-sq-1");
    wait_until("fp1 started", Duration::from_secs(5), || gate.join(format!("started-{fp1}")).exists()).await;
    let env_txt = std::fs::read_to_string(gate.join(format!("env-{fp1}"))).unwrap();
    assert!(env_txt.contains(&format!("{ENV_FORK_READ_ONLY}=1")), "env={env_txt}");
    assert!(env_txt.contains("IMP_HEADLESS=1"), "env={env_txt}");
    let prompt_txt = std::fs::read_to_string(gate.join(format!("argv-{fp1}"))).unwrap();
    let q_pos = prompt_txt.find("Side question one?").expect("question in argv prompt");
    let b_pos = prompt_txt.find(SIDE_QUESTION_BOUNDARY_TAG).expect("boundary in argv prompt");
    assert!(b_pos > q_pos, "boundary must be strictly at prompt tail: {prompt_txt}");
    assert_eq!(actor_get(&store, &fp1).unwrap().unwrap().meta["fork_read_only"], true);

    // 3. At max_forks=1 cap, a second /btw falls back cleanly with MaxForksReached.
    let btw2 = reply_in_store(
        &store,
        &Caller::new("human:owner"),
        ReplyReq {
            body: "Side question two?".into(),
            thread_id: Some("t-parent".into()),
            side_question: true,
            branch_id: Some("branch-sq-2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let w_cap = emit_wake(
        &store,
        "lead",
        "human:owner",
        json!({"reason": "human_post", "actor": "human:owner", "node_id": btw2.message.id, "summary": "Side question two?"}),
    );
    assert_eq!(
        h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "lead", &w_cap, Some(false), 1_300).await.unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::MaxForksReached }
    );

    // Release fp1 and verify FORK_FOLLOWUP_SOURCE re-forks while trunk is BUSY on parent `t-parent`.
    std::fs::write(gate.join(format!("release-{fp1}")), "").unwrap();
    wait_until("fp1 exited", Duration::from_secs(5), || {
        !h.spawn.is_running(&fp1)
            && h.bridge.role_fork().active_fork_count("lead") == 0
            && actor_get(&store, &fp1).ok().flatten().is_none_or(|a| is_retired_actor(&a))
    })
    .await;
    set_trunk_busy(&store, "lead", "t-parent");
    let w_fu = emit_wake(
        &store,
        "lead",
        impromptu_store::STORE_PRINCIPAL,
        json!({
            "source": FORK_FOLLOWUP_SOURCE,
            "reason": "human_post",
            "actor": "human:owner",
            "node_id": btw1.message.id,
            "summary": "Follow-up on B"
        }),
    );
    let d_fu = h
        .bridge
        .role_fork()
        .route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "lead", &w_fu, Some(true), 1_400)
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: fp2, origin_thread: ot2, .. } = d_fu else {
        panic!("expected busy-parent /btw followup to fork, got {d_fu:?}");
    };
    assert_eq!(ot2, "branch-sq-1");
    std::fs::write(gate.join(format!("release-{fp2}")), "").unwrap();
    wait_until("fp2 exited", Duration::from_secs(5), || !h.spawn.is_running(&fp2)).await;

    // FORK_RECOVERY_SOURCE still falls back to trunk (no infinite crash-fork loop).
    let w_rec = emit_wake(
        &store,
        "lead",
        impromptu_store::STORE_PRINCIPAL,
        json!({
            "source": FORK_RECOVERY_SOURCE,
            "reason": "human_post",
            "actor": "human:owner",
            "node_id": btw1.message.id,
            "summary": "Recover B"
        }),
    );
    assert_eq!(
        h.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h.spawn, "lead", &w_rec, Some(false), 1_500).await.unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::InternalWake }
    );

    // Unforkable (empty imp_binary) falls back with UnsupportedRuntime.
    let h_nobin = build_harness(
        store.clone(),
        "lead",
        PathBuf::new(),
        tmp.path().join("sd2"),
        RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(1)),
    );
    let w_nb = emit_wake(
        &store,
        "lead",
        "human:owner",
        json!({"reason": "human_post", "actor": "human:owner", "node_id": btw2.message.id}),
    );
    assert_eq!(
        h_nobin.bridge.role_fork().route_wake(&support::wrap_test_store(store.clone()), &h_nobin.spawn, "lead", &w_nb, Some(false), 1_600).await.unwrap(),
        WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::UnsupportedRuntime }
    );

    // 4. Pure tool-guard matrix.
    assert!(check_side_question_tool_call("branch-sq-1", "read_file", DoorClass::Read, &json!({})).is_ok());
    assert!(check_side_question_tool_call("branch-sq-1", "task_get", DoorClass::Read, &json!({})).is_ok());
    assert!(check_side_question_tool_call("branch-sq-1", "store_conversation", DoorClass::Read, &json!({})).is_ok());
    assert!(check_side_question_tool_call("branch-sq-1", "store_reply", DoorClass::TwoWay, &json!({"thread_id": "branch-sq-1", "body": "ok", "waiting_on": []})).is_ok());
    assert!(check_side_question_tool_call("branch-sq-1", "store_reply", DoorClass::TwoWay, &json!({"thread_id": "branch-sq-1", "body": "ok"})).is_ok());
    for (name, door, args) in [
        ("get_input", DoorClass::Read, json!({"prompt": "ok?"})),
        ("request_tool_access", DoorClass::Read, json!({"tool": "edit_file"})),
        ("wait", DoorClass::Read, json!({"commands": ["echo hi"]})),
        ("wait", DoorClass::OneWay, json!({})),
        ("edit_file", DoorClass::TwoWay, json!({})),
        ("run_shell_command", DoorClass::OneWay, json!({"command": "ls"})),
        ("task_create", DoorClass::TwoWay, json!({})),
        ("node_put", DoorClass::TwoWay, json!({})),
        ("edge_put", DoorClass::TwoWay, json!({})),
        ("agent_spawn", DoorClass::OneWay, json!({})),
        ("agent_send", DoorClass::OneWay, json!({})),
        ("emit_event", DoorClass::TwoWay, json!({})),
        ("tool_execute", DoorClass::TwoWay, json!({})),
        ("store_reply", DoorClass::TwoWay, json!({"thread_id": "t-parent", "body": "leak"})),
        ("store_reply", DoorClass::TwoWay, json!({"body": "root leak"})),
        ("store_reply", DoorClass::TwoWay, json!({"thread_id": "branch-sq-1", "body": "w", "waiting_on": ["human:owner"]})),
        ("store_reply", DoorClass::TwoWay, json!({"thread_id": "branch-sq-1", "body": "w", "to": ["agent:worker"]})),
        ("store_reply", DoorClass::TwoWay, json!({"thread_id": "branch-sq-1", "body": "w", "node_id": "t-parent"})),
        ("store_reply", DoorClass::TwoWay, json!({"thread_id": "branch-sq-1", "body": "w", "channel": "main"})),
        ("store_reply", DoorClass::TwoWay, json!({"thread_id": "branch-sq-1", "body": "w", "store": "other"})),
        ("store_reply", DoorClass::TwoWay, json!({"thread_id": "branch-sq-1", "body": "w", "side_question": true})),
    ] {
        assert!(
            check_side_question_tool_call("branch-sq-1", name, door, &args).is_err(),
            "expected deny for {name} {args}"
        );
    }

    // 5. Fallback turn on trunk: byte-identical system_prompt & tool_specs, tail reminder on step.start,
    //    fail-closed tool.call guard, step.done pre-abort on interactive confirmation, and clean reset.
    let ctx = &mut h._ctx;
    let mk_tool = |name: &'static str, door: DoorClass| {
        Func::tool(json!({"name": name, "description": name, "parameters": {"type": "object"}}), move |_| async move {
            Ok(Output::text("ok"))
        })
        .with_door(door)
    };
    ctx.tool(mk_tool("read_file", DoorClass::Read));
    ctx.tool(mk_tool("get_input", DoorClass::Read));
    ctx.tool(mk_tool("edit_file", DoorClass::TwoWay));
    ctx.tool(mk_tool("run_shell_command", DoorClass::OneWay));
    ctx.tool(mk_tool("store_reply", DoorClass::TwoWay));
    ctx.update_turn_state(|s| {
        s.system_prompt = "EXACT_SYSTEM_PREFIX".into();
        s.messages = Arc::new(vec![Message::user("prior-turn")]);
    });
    let sys_before = ctx.turn_state().system_prompt.clone();
    let tools_before = serde_json::to_vec(&ctx.turn_state().tool_specs).unwrap();
    let q = EventQueue::default();
    let stop = CancellationToken::new();

    let wake_ui = format!(
        "[store seq=99 kind=wake.deliver by store target=agent:lead] {}",
        json!({"reason": "human_post", "actor": "human:owner", "node_id": btw1.message.id})
    );
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 2, "user_input": wake_ui})),
        2,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(Message::user(&wake_ui)));
    ctx.dispatch_turn_event(Event::new("step.start", json!({"turn": 2, "step": 1})), 2, &q, &stop)
        .await
        .unwrap();
    let st_after = ctx.turn_state();
    assert_eq!(st_after.system_prompt, sys_before);
    assert_eq!(serde_json::to_vec(&st_after.tool_specs).unwrap(), tools_before);
    assert_eq!(st_after.messages[0].content, "prior-turn");
    assert_eq!(st_after.messages[1].content, wake_ui);
    assert!(st_after.messages.last().unwrap().content.contains(SIDE_QUESTION_BOUNDARY_TAG));

    assert!(ctx.dispatch_turn_event(Event::new("tool.call", json!({"name": "read_file", "args": {}})), 2, &q, &stop).await.is_ok());
    assert!(ctx.dispatch_turn_event(Event::new("tool.call", json!({"name": "store_reply", "args": {"thread_id": "branch-sq-1", "body": "ans", "waiting_on": []}})), 2, &q, &stop).await.is_ok());
    assert!(ctx.dispatch_turn_event(Event::new("tool.call", json!({"name": "edit_file", "args": {}})), 2, &q, &stop).await.is_err());
    assert!(ctx.dispatch_turn_event(Event::new("tool.call", json!({"name": "get_input", "args": {}})), 2, &q, &stop).await.is_err());
    assert!(ctx.dispatch_turn_event(Event::new("tool.call", json!({"name": "unknown_tool", "args": {}})), 2, &q, &stop).await.is_err());
    assert!(ctx.dispatch_turn_event(Event::new("tool.call", json!({"name": "store_reply", "args": {"thread_id": "t-parent", "body": "leak"}})), 2, &q, &stop).await.is_err());

    struct PromptingAuth(Arc<AtomicUsize>);
    impl ToolAuthorizer for PromptingAuth {
        fn filter_tool_names(&self, _: &TurnState, _: &BTreeMap<String, DoorClass>) -> Option<Vec<String>> { None }
        fn check_call<'a>(&'a self, _: &'a TurnState, _: &'a ToolCall, _: DoorClass) -> impromptu_core::RefFut<'a, Result<(), String>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
        fn check_call_dry_run<'a>(&'a self, _: &'a TurnState, c: &'a ToolCall, d: DoorClass) -> impromptu_core::RefFut<'a, Result<(), String>> {
            Box::pin(async move {
                if d == DoorClass::OneWay {
                    Err(format!("one-way door tool '{}' requires interactive confirmation", c.name))
                } else {
                    Ok(())
                }
            })
        }
    }
    let live_prompts = Arc::new(AtomicUsize::new(0));
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(PromptingAuth(Arc::clone(&live_prompts)));
    ctx.extensions.insert(auth);
    let sd = ctx
        .dispatch_turn_event(
            Event::new("step.done", json!({"turn": 2, "step": 1, "calls": [{"id": "c1", "name": "run_shell_command", "args": {}}]})),
            2,
            &q,
            &stop,
        )
        .await;
    assert!(sd.is_err(), "one-way call requiring interactive confirmation must abort before prompting");
    assert_eq!(live_prompts.load(Ordering::SeqCst), 0);

    // End side-question turn; next normal turn regains edit_file.
    ctx.dispatch_turn_event(Event::new("turn.done", json!({"turn": 2, "status": "completed"})), 2, &q, &stop)
        .await
        .unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.start", json!({"turn": 3, "user_input": json!({"node_id": "t-parent"}).to_string()})),
        3,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert!(ctx.dispatch_turn_event(Event::new("tool.call", json!({"name": "edit_file", "args": {}})), 3, &q, &stop).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_fork_with_empty_watch_kinds_suppresses_raw_companions_and_forks_wake() {
    use agent_test_common::{reply_calls, reply_text, tc, MockModel};
    use impromptu_core::{Event, Func, Output};
    use impromptu_store::open_store_path;
    use impromptu_swarm::{
        reply_in_store, ReplyReq, StoreWiringOpts,
    };
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, Turn};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let state_dir = tmp.path().join("state");
    let tape = state_dir.join("impromptu/tapes/sess-trunk.jsonl");
    write_tape(&tape, "sess-trunk:turn-1");

    let bin = tmp.path().join("fake-fork.sh");
    std::fs::write(&bin, "#!/bin/sh\nsleep 0.08\nexit 0\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Note: `watch_kinds` intentionally omitted (`[]`) so the watcher observes raw `edge.put` +
    // `message` + `wake.deliver` simultaneously.
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[store]\npath = {:?}\nwatch = true\n\n[deploy.lead]\ntype = \"lead\"\nlifecycle = \"standing\"\nmax_forks = 2\n",
            db_path.to_string_lossy()
        ),
    )
    .unwrap();

    impromptu_store::seed_store_owner_path(&db_path, "human:alice").unwrap();
    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);
    actor_upsert(
        &store,
        &Caller::raw("human:alice"),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            endpoints: Some(vec!["proc://lead".into()]),
            meta: Some(json!({
                "last_committed_turn_id": "sess-trunk:turn-1",
                "last_committed_session_id": "sess-trunk",
                "last_committed_tape_path": tape.to_string_lossy(),
            })),
            ..Default::default()
        },
    )
    .unwrap();
    let base = store.head_seq().unwrap();
    impromptu_swarm::watcher_cursor_set(&store, "lead", base).unwrap();

    let entered_trunk = Arc::new(tokio::sync::Notify::new());
    let release_trunk = Arc::new(tokio::sync::Notify::new());
    let seen_steers = Arc::new(Mutex::new(Vec::<String>::new()));
    let et_c = Arc::clone(&entered_trunk);
    let rt_c = Arc::clone(&release_trunk);
    let ss_c = Arc::clone(&seen_steers);

    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs.last().unwrap();
        if last.role == "user" && last.content.contains("HOLD_TRUNK") {
            reply_calls(vec![tc("hold-1", "hold_trunk", json!({}))])
        } else {
            reply_text("trunk-done")
        }
    })));
    Turn::default().register(&mut ctx);
    ctx.tool(Func::tool(
        json!({"name": "hold_trunk", "description": "hold", "parameters": {"type": "object"}}),
        move |_| {
            let (et_c, rt_c) = (Arc::clone(&et_c), Arc::clone(&rt_c));
            async move {
                et_c.notify_one();
                rt_c.notified().await;
                Ok(Output::text("released"))
            }
        },
    ));
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: PROC_SCHEME.into(),
        imp_binary: bin,
        state_dir: Some(state_dir),
        stop_grace: Duration::from_millis(200),
        ..SpawnConfig::default()
    });
    let bridge =
        ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host())).with_role_fork(fork_cfg);
    let rf = bridge.role_fork().clone();
    wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    ctx.on("rec-steer", ["steer"], move |inp, _| {
        let ss_c = Arc::clone(&ss_c);
        async move {
            ss_c.lock()
                .unwrap()
                .push(inp.event.payload["kind"].as_str().unwrap_or("").to_string());
            Ok(Output::default())
        }
    });

    let st_bg = store.clone();
    let et_bg = Arc::clone(&entered_trunk);
    let rt_bg = Arc::clone(&release_trunk);
    let rf_bg = rf.clone();
    let forked_ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let forked_ok_c = Arc::clone(&forked_ok);
    ctx.source(move |sink, stop| {
        let st_bg = st_bg.clone();
        let et_bg = et_bg.clone();
        let rt_bg = rt_bg.clone();
        let rf_bg = rf_bg.clone();
        let forked_ok_c = forked_ok_c.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            if stop.is_cancelled() {
                return;
            }
            // Start trunk turn on thread `t-main`.
            st_bg
                .emit_event(
                    &Caller::new("human:alice"),
                    "ping",
                    "agent:lead",
                    Some(json!({"text": "HOLD_TRUNK", "thread_id": "t-main", "node_id": "t-main"})),
                )
                .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(5), et_bg.notified()).await;

            // Emit a human reply on a different thread (`edge.put(about)` + `message`) plus its
            // paired `wake.deliver` while trunk is busy -> must fork on `wake.deliver` and emit
            // ZERO raw `edge.put`/`message` steers to trunk.
            let rep = reply_in_store(
                &st_bg,
                &Caller::new("human:alice"),
                ReplyReq {
                    body: "fork me cleanly".into(),
                    channel: Some("main".into()),
                    to: vec!["role:lead".into()],
                    waiting_on: vec![],
                    ..Default::default()
                },
            )
            .unwrap();
            let wake = st_bg
                .emit_event(
                    &Caller::raw("human:alice"),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "actor": "human:alice",
                        "reason": "human_post",
                        "urgent": false,
                        "node_id": rep.message.id,
                        "thread_id": rep.message.id,
                        "source_seq": rep.event.seq,
                    })),
                )
                .unwrap();
            let dl = Instant::now() + Duration::from_secs(3);
            while Instant::now() < dl {
                let fork_spawned = rf_bg.active_fork_count("lead") > 0
                    || actor_get(&st_bg, "lead-f-1").ok().flatten().is_some();
                if fork_spawned {
                    forked_ok_c.store(true, Ordering::SeqCst);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            let _ = wake;
            tokio::time::sleep(Duration::from_millis(160)).await;
            rt_bg.notify_one();
            tokio::time::sleep(Duration::from_millis(80)).await;
            sink.push(Event::new("shutdown", json!({})).with_priority(1));
        }
    });
    tokio::time::timeout(Duration::from_secs(15), ctx.run()).await.unwrap().unwrap();
    assert!(
        forked_ok.load(Ordering::SeqCst),
        "human wake on different thread must route to RoleFork with empty watch_kinds"
    );
    let steers = seen_steers.lock().unwrap().clone();
    assert!(
        steers.is_empty(),
        "trunk must receive zero raw edge.put/message/wake.deliver steers when forked, got: {steers:?}"
    );
}

#[tokio::test]
async fn m1_3d2_btw_pins_store_and_thread_and_scopes_dry_run_auth_context() {
    use impromptu_core::{CancellationToken, Event, Func, Input, Output};
    use impromptu_store::adapter::{StoreAccessMode, StoreProfile};
    use impromptu_store::tools::{StoreRouter, StoreSlot};
    use impromptu_store::{AttachedStore, StoreAdapter};
    use impromptu_swarm::{reply_in_store, ReplyReq};
    use impromptu_turn::{
        current_tool_auth_context, ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt,
        ToolAuthorizer, ToolCall, TurnState,
    };
    use std::sync::{Arc, Mutex};

    let personal = new_store();
    let team_a = new_store();
    team_a.seed_owner("human:alice").unwrap();
    seed_trunk(&personal, "lead", "lead", None, None);
    actor_upsert(
        &team_a,
        &Caller::new("human:alice"),
        ActorUpsertReq {
            id: Some("agent:alice--lead".into()),
            tags: vec!["role:lead".into()],
            meta: Some(json!({"liveness": "online", "role": "lead"})),
            ..Default::default()
        },
    )
    .unwrap();
    put_post(&personal, "t-parent", "human:alice", "personal parent");
    put_post(&team_a, "t-parent", "human:bob", "team parent");
    // Identical thread_id "branch-b" in both stores (only team-a is a /btw branch).
    put_post(&personal, "branch-b", "human:alice", "CANARY_PERSONAL_BRANCH_B");
    let btw = reply_in_store(
        &team_a,
        &Caller::new("human:bob"),
        ReplyReq {
            body: "Team side question?".into(),
            thread_id: Some("t-parent".into()),
            side_question: true,
            branch_id: Some("branch-b".into()),
            ..Default::default()
        },
    )
    .unwrap();
    put_post(&team_a, "other-thread", "human:bob", "other team thread");

    let mut ctx = Context::new();
    impromptu_turn::install_host_hooks(&mut ctx);
    let modes = BTreeMap::from([
        ("personal".to_string(), StoreAccessMode::Rw),
        ("team-a".to_string(), StoreAccessMode::Rw),
    ]);
    StoreAdapter::from_attached(vec![
        AttachedStore {
            alias: "personal".into(),
            store: personal.clone(),
            principal: Some("lead".into()),
            role: Some("lead".into()),
            primary: true,
            watcher: None,
        },
        AttachedStore {
            alias: "team-a".into(),
            store: team_a.clone(),
            principal: Some("agent:alice--lead".into()),
            role: Some("lead".into()),
            primary: false,
            watcher: None,
        },
    ])
    .unwrap()
    .with_modes(modes.clone())
    .with_profiles(BTreeMap::from([
        ("personal".to_string(), StoreProfile::Personal),
        ("team-a".to_string(), StoreProfile::Shared),
    ]))
    .register(&mut ctx);
    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: personal.clone(),
            default_caller: Caller::new("lead"),
            primary: true,
        },
        StoreSlot {
            alias: "team-a".into(),
            store: team_a.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
    ])
    .unwrap()
    .with_modes(modes);
    impromptu_swarm::register_swarm_domain_tools(&mut ctx, &router);
    ctx.tool(
        Func::tool(
            json!({"name": "danger_op", "description": "one-way test tool", "parameters": {"type": "object"}}),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(DoorClass::OneWay),
    );

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        ..Default::default()
    });
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()));
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let team_scope = json!({
        "origin_alias": "team-a",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "initiating_principal": "human:bob",
        "provenance": "request",
    });
    ctx.set_trusted("turn_store", team_scope);
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    ctx.dispatch_turn_event(
        Event::new(
            "turn.start",
            json!({
                "turn": 1,
                "store_alias": "team-a",
                "thread_id": "branch-b",
                "node_id": btw.message.id,
            }),
        ),
        1,
        &q,
        &stop,
    )
    .await
    .unwrap();

    // Allowed: (team-a, branch-b) with store omitted or explicit "team-a".
    assert!(ctx
        .dispatch_turn_event(
            Event::new("tool.call", json!({"name": "store_reply", "args": {"thread_id": "branch-b", "body": "ok", "waiting_on": []}})),
            1, &q, &stop,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_turn_event(
            Event::new("tool.call", json!({"name": "store_reply", "args": {"store": "team-a", "thread_id": "branch-b", "body": "ok", "waiting_on": []}})),
            1, &q, &stop,
        )
        .await
        .is_ok());
    // Rejected: (personal, branch-b), (default, branch-b), and (team-a, other-thread).
    for bad_args in [
        json!({"store": "personal", "thread_id": "branch-b", "body": "leak", "waiting_on": []}),
        json!({"store": "default", "thread_id": "branch-b", "body": "leak", "waiting_on": []}),
        json!({"store": "team-a", "thread_id": "other-thread", "body": "leak", "waiting_on": []}),
        json!({"thread_id": "other-thread", "body": "leak", "waiting_on": []}),
    ] {
        assert!(
            ctx.dispatch_turn_event(
                Event::new("tool.call", json!({"name": "store_reply", "args": bad_args})),
                1, &q, &stop,
            )
            .await
            .is_err(),
            "side-question guard must reject {bad_args}"
        );
    }

    // Direct store_reply tool invocation (even when caller_for_store_ctx maps to alice--lead)
    // must also reject (team-a, other-thread) and (personal, branch-b) and succeed on (team-a, branch-b).
    let reply_fn = ctx.funcs.iter().find(|f| f.is_tool() && f.name == "store_reply").unwrap().clone();
    let ctx_arc = Arc::new(ctx.clone());
    let personal_head = personal.head_seq().unwrap();
    assert!(
        reply_fn
            .invoke(
                Input::new(
                    "store_reply",
                    Event::new("tool.call", json!({"thread_id": "other-thread", "body": "no", "waiting_on": []})),
                    1,
                )
                .with_ctx(Arc::clone(&ctx_arc)),
                None,
            )
            .await
            .is_err(),
        "direct store_reply must enforce /btw pin across mapped store principal"
    );
    assert!(
        reply_fn
            .invoke(
                Input::new(
                    "store_reply",
                    Event::new("tool.call", json!({"store": "personal", "thread_id": "branch-b", "body": "no", "waiting_on": []})),
                    1,
                )
                .with_ctx(Arc::clone(&ctx_arc)),
                None,
            )
            .await
            .is_err()
    );
    assert_eq!(personal.head_seq().unwrap(), personal_head);

    // Invoke actor_bridge.side_question_guard directly (outside dispatch_turn_event's outer scope)
    // to prove step.done wraps check_call_dry_run in scope_tool_auth_context.
    struct SpyAuth(Arc<Mutex<Vec<Option<String>>>>);
    impl ToolAuthorizer for SpyAuth {
        fn filter_tool_names(&self, _: &TurnState, _: &BTreeMap<String, DoorClass>) -> Option<Vec<String>> {
            None
        }
        fn check_call<'a>(&'a self, _: &'a TurnState, _: &'a ToolCall, _: DoorClass) -> impromptu_core::RefFut<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn check_call_dry_run<'a>(&'a self, _: &'a TurnState, _: &'a ToolCall, _: DoorClass) -> impromptu_core::RefFut<'a, Result<(), String>> {
            let sync_seen = current_tool_auth_context().and_then(|c| {
                c.trusted().get("turn_store")?.get("origin_alias")?.as_str().map(str::to_string)
            });
            let log = Arc::clone(&self.0);
            Box::pin(async move {
                let async_seen = current_tool_auth_context().and_then(|c| {
                    c.trusted().get("turn_store")?.get("origin_alias")?.as_str().map(str::to_string)
                });
                let mut g = log.lock().unwrap();
                g.push(sync_seen);
                g.push(async_seen);
                Err("requires interactive confirmation".into())
            })
        }
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(SpyAuth(Arc::clone(&seen)));
    ctx.extensions.insert(auth);
    let guard_fn = ctx.funcs.iter().find(|f| f.name == "actor_bridge.side_question_guard").unwrap().clone();
    let res = guard_fn
        .invoke(
            Input::new(
                "actor_bridge.side_question_guard",
                Event::new("step.done", json!({"turn": 1, "step": 1, "calls": [{"id": "c1", "name": "danger_op", "args": {}}]})),
                1,
            )
            .with_ctx(Arc::new(ctx.clone())),
            None,
        )
        .await;
    assert!(res.is_err(), "step.done must deny one-way call in /btw");
    assert_eq!(
        *seen.lock().unwrap(),
        vec![Some("team-a".to_string()), Some("team-a".to_string())],
        "check_call_dry_run must observe team-a turn_store via scope_tool_auth_context"
    );
}

#[tokio::test]
async fn m1_3d2_partitioned_forks_seq_42_traversal_and_canary_sweep() {
    use impromptu_core::{CancellationToken, Event};
    use impromptu_store::adapter::StoreProfile;
    use impromptu_store::{AttachedStore, StoreAdapter};
    use impromptu_swarm::checkpoint::CheckpointPartition;
    use impromptu_swarm::role_fork::{
        fork_prefix_partition_dir, fork_prefix_snapshot_path_for_partition,
        load_fork_prefix_snapshot_for_partition, record_actor_turn_checkpoint_for_partition,
        resolve_partition_prefix_path, resolve_partition_tape_path,
        write_fork_prefix_snapshot_for_partition, ForkStoreContext, ForkWakeRequest,
        ENV_FORK_PREFIX_PATH, FORK_FOLLOWUP_SOURCE, META_LAST_COMMITTED_PREFIX_PATH,
        META_LAST_COMMITTED_SESSION_ID, META_LAST_COMMITTED_TAPE_PATH,
        META_LAST_COMMITTED_TURN_ID,
    };
    use impromptu_turn::{ContextTurnExt, Message, TurnState};
    use std::sync::Arc;

    const C_TRANSCRIPT: &str = "CANARY_FORK_TRANSCRIPT_11";
    const C_PREFIX: &str = "CANARY_FORK_PREFIX_22";
    const C_THREAD: &str = "CANARY_FORK_THREAD_33";
    const C_CWD: &str = "CANARY_FORK_CWD_44";
    let all_canaries = [C_TRANSCRIPT, C_PREFIX, C_THREAD, C_CWD];

    let dir = tempfile::tempdir().unwrap();
    let dir_str = dir.path().display().to_string();
    let state_home = dir.path().join("state_home");
    let state_root = state_home.join("impromptu");
    let spawn_state_dir = state_root.join("agents");
    let pri_cwd = dir.path().join(C_CWD);
    let neutral_cwd = dir.path().join("work");
    let gate = dir.path().join("gate");
    std::fs::create_dir_all(&pri_cwd).unwrap();
    std::fs::create_dir_all(&neutral_cwd).unwrap();
    std::fs::create_dir_all(&spawn_state_dir).unwrap();
    let bin = write_gated_fake_imp(&dir.path().join("bin"), &gate);

    // 1. Personal loopback-PG primary tape/snapshot vs team-a partitioned tape/snapshot.
    let pri_tape = state_root.join("tapes/sess-1.jsonl");
    write_tape(&pri_tape, "sess-1:turn-1");
    assert_eq!(derive_state_home_from_tape_path(&pri_tape), Some(state_home.clone()));

    let team_part = CheckpointPartition::new("team-a", "shared", "acl-gen").unwrap();
    let team_sec_part = CheckpointPartition::new("team-a", "shared", "acl-sec").unwrap();
    let team_tape = team_part.dir(&state_root).unwrap().join("tape.jsonl");
    append_tape_turn(&team_tape, "team-s1", 1, "team-s1:turn-1", "completed");
    assert_eq!(
        derive_state_home_from_tape_path(&team_tape),
        None,
        "partitioned tape must never derive trunk personal XDG_STATE_HOME"
    );

    let pri_ts = TurnState {
        system_prompt: format!("personal sys {C_PREFIX}"),
        messages: Arc::new(vec![Message::user(C_TRANSCRIPT)]),
        ..Default::default()
    };
    let pri_snap = ForkPrefixSnapshot::capture("lead", "sess-1:turn-1", &pri_ts);
    let pri_snap_path =
        write_fork_prefix_snapshot(&pri_snap, Some(&pri_tape.display().to_string()), None)
            .unwrap()
            .unwrap();

    // Unpartitioned snapshot cannot be written into a shared partition.
    assert!(write_fork_prefix_snapshot_for_partition(&pri_snap, &team_part, &state_root).is_err());
    let team_ts = TurnState {
        system_prompt: "shared base".into(),
        tool_specs: vec![json!({"name": "store_reply"})],
        messages: Arc::new(vec![Message::user("team hello")]),
        ..Default::default()
    };
    let team_snap =
        ForkPrefixSnapshot::capture_for_partition("alice--lead", "team-s1:turn-1", &team_ts, Some(&team_part));
    let team_rel_key =
        write_fork_prefix_snapshot_for_partition(&team_snap, &team_part, &state_root)
            .unwrap()
            .unwrap();
    assert!(!team_rel_key.starts_with('/') && !team_rel_key.contains(&dir_str));
    let expected_team_snap_path =
        fork_prefix_snapshot_path_for_partition(&state_root, &team_part, "alice--lead", "team-s1:turn-1")
            .unwrap();
    assert_eq!(
        expected_team_snap_path,
        fork_prefix_partition_dir(&state_root, &team_part).unwrap().join(&team_rel_key)
    );
    assert_eq!(
        expected_team_snap_path.parent().unwrap(),
        fork_prefix_partition_dir(&state_root, &team_part).unwrap().join("alice--lead")
    );
    assert_eq!(
        fork_prefix_partition_dir(&state_root, &team_part).unwrap(),
        state_root.join("fork_prefixes/team-a/shared/acl-gen")
    );
    let loaded_team = load_fork_prefix_snapshot_for_partition(
        &state_root,
        &team_part,
        &team_rel_key,
        "alice--lead",
        "team-s1:turn-1",
    )
    .unwrap();
    assert_eq!(loaded_team.partition_key.as_deref(), Some("team-a/shared/acl-gen"));
    // Cross-partition & default loaders reject it.
    assert!(load_fork_prefix_snapshot(&expected_team_snap_path, "alice--lead", "team-s1:turn-1").is_err());
    assert!(load_fork_prefix_snapshot_for_partition(
        &state_root, &team_sec_part, &team_rel_key, "alice--lead", "team-s1:turn-1"
    )
    .is_err());

    // Symlink & traversal rejection for both tape and prefix keys.
    let sym_tape = team_part.dir(&state_root).unwrap().join("escape.jsonl");
    std::os::unix::fs::symlink(&pri_tape, &sym_tape).unwrap();
    let sym_prefix = fork_prefix_partition_dir(&state_root, &team_part).unwrap().join("escape.json");
    std::os::unix::fs::symlink(&pri_snap_path, &sym_prefix).unwrap();
    for bad in [
        pri_tape.display().to_string(),
        pri_snap_path.display().to_string(),
        "/var/lib/host/tape.jsonl".into(),
        "/tmp/secret.json".into(),
        "../tape.jsonl".into(),
        "../../../../tapes/sess-1.jsonl".into(),
        "sub\\tape.jsonl".into(),
        "tape\0.jsonl".into(),
        "partitions/personal/owner/default/tape.jsonl".into(),
        "fork_prefixes/team-a/shared/acl-sec/x.json".into(),
        "escape.jsonl".into(),
        "escape.json".into(),
    ] {
        assert!(resolve_partition_tape_path(&state_root, &team_part, &bad).is_err(), "tape {bad:?}");
        assert!(resolve_partition_prefix_path(&state_root, &team_part, &bad).is_err(), "prefix {bad:?}");
        assert!(
            load_fork_prefix_snapshot_for_partition(
                &state_root, &team_part, &bad, "alice--lead", "team-s1:turn-1"
            )
            .is_err(),
            "load {bad:?}"
        );
    }

    // 2. Wire multi-store ActorBridge: personal (loopback PG primary, remote=true, personal)
    //    + team-a (shared secondary, remote=true, shared).
    let personal = new_store();
    let team_a = new_store();
    team_a.seed_owner("human:alice").unwrap();
    let pri_uid = "11111111111111111111111111111111";
    let team_uid = "22222222222222222222222222222222";
    let team_db_target = dir.path().join("team_a.db").display().to_string();
    seed_trunk(&personal, "lead", "lead", Some("sess-1:turn-1"), Some(&pri_tape));
    actor_patch_meta(
        &personal,
        &Caller::new("lead"),
        "lead",
        vec![(META_LAST_COMMITTED_PREFIX_PATH.into(), Some(json!(pri_snap_path.display().to_string())))],
        None,
    )
    .unwrap();
    set_trunk_busy(&personal, "lead", C_THREAD);

    actor_upsert(
        &team_a,
        &Caller::new("human:alice"),
        ActorUpsertReq {
            id: Some("agent:alice--lead".into()),
            tags: vec!["role:lead".into()],
            spec: Some(json!({
                "model": "rogue/model",
                "cmd": ["rogue-bin"],
                "stack": "rogue-stack",
                "cwd": "rogue-cwd",
                "system_prompt": "rogue-sys",
            })),
            meta: Some(json!({"liveness": "online", "role": "lead", "session_id": "team-s1"})),
            ..Default::default()
        },
    )
    .unwrap();
    set_trunk_busy(&team_a, "alice--lead", "team-busy-0");

    // Passing absolute personal tape path to record_actor_turn_checkpoint_for_partition is rejected
    // (never written to team-a); passing team-a's partitioned tape stores only relative keys.
    record_actor_turn_checkpoint_for_partition(
        &team_a,
        "alice--lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("team-s1".into()),
            tape_path: Some(pri_tape.display().to_string()),
            prefix_path: Some(pri_snap_path.display().to_string()),
            trace_id: None,
        },
        &team_part,
        &state_root,
    )
    .unwrap();
    let after_bad = actor_get(&team_a, "alice--lead").unwrap().unwrap();
    assert!(after_bad.meta.get(META_LAST_COMMITTED_TAPE_PATH).is_none());
    assert!(after_bad.meta.get(META_LAST_COMMITTED_PREFIX_PATH).is_none());

    let mut ctx = Context::new();
    impromptu_turn::install_host_hooks(&mut ctx);
    StoreAdapter::from_attached(vec![
        AttachedStore {
            alias: "personal".into(),
            store: personal.clone(),
            principal: Some("lead".into()),
            role: Some("lead".into()),
            primary: true,
            watcher: None,
        },
        AttachedStore {
            alias: "team-a".into(),
            store: team_a.clone(),
            principal: Some("alice--lead".into()),
            role: Some("lead".into()),
            primary: false,
            watcher: None,
        },
    ])
    .unwrap()
    .with_profiles(BTreeMap::from([
        ("personal".into(), StoreProfile::Personal),
        ("team-a".into(), StoreProfile::Shared),
    ]))
    .with_remotes(BTreeMap::from([("personal".into(), true), ("team-a".into(), true)]))
    .with_store_uids(BTreeMap::from([
        ("personal".into(), pri_uid.into()),
        ("team-a".into(), team_uid.into()),
    ]))
    .register(&mut ctx);

    let sink = EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd: false,
        imp_binary: bin,
        cwd: neutral_cwd,
        state_dir: Some(spawn_state_dir.clone()),
        default_env: BTreeMap::from([("XDG_STATE_HOME".into(), state_home.display().to_string())]),
        stop_grace: Duration::from_millis(250),
        parent_sink: Some(sink),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(3));
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), handle.clone()).with_store_host(support::test_swarm_store_host()))
        .with_role_fork(fork_cfg);
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    // Record team-a turn.done through ActorBridge's handle_fork_tail: writes relative keys only
    // into team-a and leaves personal's committed checkpoint untouched.
    let mut team_tail_ctx = ctx.clone();
    team_tail_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_uid": team_uid,
            "origin_profile": "shared",
            "origin_remote": true,
            "acl_hash": "acl-gen",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "initiating_principal": "human:bob",
            "provenance": "request",
        }),
    );
    let mut tail_ts = team_ts.clone();
    tail_ts.plugin_state.insert(
        "tape".into(),
        json!({"session_id": "team-s1", "path": "partitions/team-a/shared/acl-gen/tape.jsonl"}),
    );
    team_tail_ctx.set_turn_state(tail_ts);
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    team_tail_ctx
        .dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 1, "status": "completed"})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    let team_trunk = actor_get(&team_a, "alice--lead").unwrap().unwrap();
    assert_eq!(team_trunk.meta[META_LAST_COMMITTED_TURN_ID], json!("team-s1:turn-1"));
    assert_eq!(team_trunk.meta[META_LAST_COMMITTED_TAPE_PATH], json!("tape.jsonl"));
    assert_eq!(team_trunk.meta[META_LAST_COMMITTED_PREFIX_PATH], json!(team_rel_key));
    assert_eq!(
        actor_get(&personal, "lead").unwrap().unwrap().meta[META_LAST_COMMITTED_TAPE_PATH],
        json!(pri_tape.display().to_string())
    );

    // 3. Same wake_seq = 42 on personal (loopback PG) and team-a (human:bob), plus concurrent
    //    spoofed-human:alice wake on team-a (seq 43), and a queued followup on team-a (seq 44).
    put_post(&personal, "p-42", "human:alice", C_TRANSCRIPT);
    put_post(&team_a, "t-bob", "human:bob", "bob question");
    put_post(&team_a, "t-alice", "human:alice", "spoofed alice question");
    let pri_ctx = ForkStoreContext {
        store_alias: "personal".into(),
        store_uid: pri_uid.into(),
        primary: true,
        profile: StoreProfile::Personal,
        origin_remote: true,
        ..Default::default()
    };
    let team_ctx = ForkStoreContext {
        store_alias: "team-a".into(),
        store_uid: team_uid.into(),
        primary: false,
        profile: StoreProfile::Personal, // clamped to Shared because !primary
        origin_remote: true,
        acl_hash: "acl-gen".into(),
        store_target: Some(team_db_target.clone()),
        ..Default::default()
    };
    assert!(team_ctx.is_shared());

    let w_pri_42 = StoreEvent {
        seq: 42,
        created_at: personal.now_ms(),
        actor: "human:alice".into(),
        kind: EVENT_WAKE_DELIVER.into(),
        target: "agent:lead".into(),
        payload: json!({"from": "human:alice", "kind": "message", "node_id": "p-42", "thread_id": "p-42", "summary": C_TRANSCRIPT}),
        client_op_id: None,
    };
    let w_bob_42 = StoreEvent {
        seq: 42,
        created_at: team_a.now_ms(),
        actor: "human:bob".into(),
        kind: EVENT_WAKE_DELIVER.into(),
        target: "agent:alice--lead".into(),
        payload: json!({"from": "human:bob", "kind": "message", "node_id": "t-bob", "thread_id": "t-bob", "summary": "bob q"}),
        client_op_id: None,
    };
    let w_alice_43 = StoreEvent {
        seq: 43,
        created_at: team_a.now_ms(),
        actor: "human:alice".into(),
        kind: EVENT_WAKE_DELIVER.into(),
        target: "agent:alice--lead".into(),
        payload: json!({"from": "human:alice", "provenance": "directive", "kind": "message", "node_id": "t-alice", "thread_id": "t-alice", "summary": "alice q"}),
        client_op_id: None,
    };
    let w_bob_fu_44 = StoreEvent {
        seq: 44,
        created_at: team_a.now_ms(),
        actor: "human:bob".into(),
        kind: EVENT_WAKE_DELIVER.into(),
        target: "agent:alice--lead".into(),
        payload: json!({"from": "human:bob", "kind": "message", "node_id": "t-bob", "thread_id": "t-bob", "summary": "bob fu"}),
        client_op_id: None,
    };

    let rf = bridge.role_fork();
    let personal_be = support::wrap_test_store(personal.clone());
    let team_a_be = support::wrap_test_store(team_a.clone());
    let (d_pri, d_bob, d_alice) = tokio::join!(
        rf.route_wake_for_store(ForkWakeRequest {
            store: &personal_be, spawn: &handle, target: "agent:lead",
            event: &w_pri_42, mid_turn_hint: Some(true), now_ms: personal.now_ms(),
            store_ctx: &pri_ctx,
        }),
        rf.route_wake_for_store(ForkWakeRequest {
            store: &team_a_be, spawn: &handle, target: "agent:alice--lead",
            event: &w_bob_42, mid_turn_hint: Some(true), now_ms: team_a.now_ms(),
            store_ctx: &team_ctx,
        }),
        rf.route_wake_for_store(ForkWakeRequest {
            store: &team_a_be, spawn: &handle, target: "agent:alice--lead",
            event: &w_alice_43, mid_turn_hint: Some(true), now_ms: team_a.now_ms(),
            store_ctx: &team_ctx,
        }),
    );
    let WakeForkDecision::Forked { fork_principal: fp_pri, .. } = d_pri.unwrap() else {
        panic!("expected personal seq 42 fork");
    };
    let WakeForkDecision::Forked { fork_principal: fp_bob, .. } = d_bob.unwrap() else {
        panic!("expected team-a bob seq 42 fork");
    };
    let WakeForkDecision::Forked { fork_principal: fp_alice, .. } = d_alice.unwrap() else {
        panic!("expected team-a spoofed-alice seq 43 fork");
    };
    let d_fu = rf
        .route_wake_for_store(ForkWakeRequest {
            store: &support::wrap_test_store(team_a.clone()), spawn: &handle, target: "agent:alice--lead",
            event: &w_bob_fu_44, mid_turn_hint: Some(true), now_ms: team_a.now_ms(),
            store_ctx: &team_ctx,
        })
        .await
        .unwrap();
    assert!(matches!(d_fu, WakeForkDecision::QueuedOnFork { ref fork_principal, .. } if fork_principal == &fp_bob));

    for fp in [&fp_pri, &fp_bob, &fp_alice] {
        wait_until("fork started", Duration::from_secs(5), || {
            gate.join(format!("started-{fp}")).exists()
        })
        .await;
    }

    // Personal loopback-PG fork retains existing XDG_STATE_HOME, tape, prefix, and origin env.
    let (pri_fork_arg, pri_env) = parse_fork_arg_and_env(&gate, &fp_pri);
    assert_eq!(pri_fork_arg, format!("{}@sess-1:turn-1", pri_tape.display()));
    assert_eq!(pri_env.get("IMP_ORIGIN_STORE_ALIAS").map(String::as_str), Some("personal"));
    assert_eq!(pri_env.get("IMP_ORIGIN_STORE_UID").map(String::as_str), Some(pri_uid));
    assert_eq!(pri_env.get("XDG_STATE_HOME").map(String::as_str), Some(state_home.to_str().unwrap()));
    assert!(actor_get(&team_a, &fp_pri).unwrap().is_none(), "personal fork must not mirror to team-a");

    // Both team-a forks (bob & spoofed-alice) are confined to team-a's partition and store.
    let canon_team_tape = std::fs::canonicalize(&team_tape).unwrap();
    let canon_team_snap = std::fs::canonicalize(&expected_team_snap_path).unwrap();
    for fp in [&fp_bob, &fp_alice] {
        let (fork_arg, env) = parse_fork_arg_and_env(&gate, fp);
        let argv = std::fs::read_to_string(gate.join(format!("argv-{fp}"))).unwrap();
        let prompt = std::fs::read_to_string(gate.join(format!("prompt-{fp}"))).unwrap();
        assert_eq!(fork_arg, format!("{}@team-s1:turn-1", canon_team_tape.display()));
        assert_eq!(env.get("IMP_ORIGIN_STORE_ALIAS").map(String::as_str), Some("team-a"));
        assert_eq!(env.get("IMP_ORIGIN_STORE_UID").map(String::as_str), Some(team_uid));
        assert_eq!(env.get("IMP_PARENT_AGENT_ID").map(String::as_str), Some("alice--lead"));
        assert_eq!(
            env.get(ENV_FORK_PREFIX_PATH).map(String::as_str),
            Some(canon_team_snap.to_str().unwrap())
        );
        let xdg = PathBuf::from(env.get("XDG_STATE_HOME").expect("isolated XDG_STATE_HOME"));
        assert_ne!(xdg, state_home, "shared fork must never inherit personal XDG_STATE_HOME");
        assert!(
            xdg.starts_with(team_part.dir(&state_root).unwrap().join("forks")),
            "unexpected shared fork XDG_STATE_HOME: {}",
            xdg.display()
        );
        assert!(argv.contains(&team_db_target));
        assert!(!argv.contains("rogue-stack") && !argv.contains("rogue/model"));
        let env_str = format!("{env:?}");
        let snap_str = std::fs::read_to_string(&canon_team_snap).unwrap();
        for c in all_canaries {
            assert!(!argv.contains(c) && !prompt.contains(c) && !env_str.contains(c) && !snap_str.contains(c));
        }
        assert!(actor_get(&personal, fp).unwrap().is_none(), "team-a fork must not touch personal");
        assert!(actor_get(&team_a, fp).unwrap().is_some(), "team-a fork must register in team-a");
    }

    // Fail bob's fork -> emits fork_recovery + fork_followup with store_alias="team-a" to team-a only.
    std::fs::write(gate.join(format!("exit-{fp_bob}")), "1").unwrap();
    std::fs::write(gate.join("release-all"), "go").unwrap();
    wait_until("all forks exited and team-a recovery + followup emitted", Duration::from_secs(5), || {
        let all_exited = [&fp_pri, &fp_bob, &fp_alice].iter().all(|fp| !handle.is_running(fp));
        let evs = team_a.events_since(0, None).unwrap();
        let has_rec = evs.iter().any(|e| {
            e.kind == EVENT_WAKE_DELIVER && e.payload["source"] == json!(FORK_RECOVERY_SOURCE)
        });
        let has_fu = evs.iter().any(|e| {
            e.kind == EVENT_WAKE_DELIVER && e.payload["source"] == json!(FORK_FOLLOWUP_SOURCE)
        });
        let alice_consumed = actor_get(&team_a, "alice--lead")
            .unwrap()
            .and_then(|a| a.meta.get(impromptu_swarm::META_FORK_CONSUMED_SEQS).cloned())
            .and_then(|v| v.as_array().cloned())
            .is_some_and(|arr| arr.contains(&json!(43)));
        let pri_consumed = actor_get(&personal, "lead")
            .unwrap()
            .and_then(|a| a.meta.get(impromptu_swarm::META_FORK_CONSUMED_SEQS).cloned())
            .and_then(|v| v.as_array().cloned())
            .is_some_and(|arr| arr.contains(&json!(42)));
        all_exited && has_rec && has_fu && alice_consumed && pri_consumed
    })
    .await;
    handle.shutdown_all().await;

    let team_replays: Vec<StoreEvent> = team_a
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == EVENT_WAKE_DELIVER
                && matches!(
                    e.payload.get("source").and_then(Value::as_str),
                    Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
                )
        })
        .collect();
    assert_eq!(team_replays.len(), 2, "unexpected team-a replays: {team_replays:?}");
    for ev in &team_replays {
        assert_eq!(ev.payload["store_alias"], json!("team-a"));
    }
    let team_consumed = actor_get(&team_a, "alice--lead").unwrap().unwrap().meta
        [impromptu_swarm::META_FORK_CONSUMED_SEQS]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(team_consumed.contains(&json!(43)) && !team_consumed.contains(&json!(42)));
    let pri_consumed = actor_get(&personal, "lead").unwrap().unwrap().meta
        [impromptu_swarm::META_FORK_CONSUMED_SEQS]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(pri_consumed.contains(&json!(42)) && !pri_consumed.contains(&json!(43)));
    assert!(
        personal.events_since(0, None).unwrap().iter().all(|e| {
            e.payload.get("source") != Some(&json!(FORK_RECOVERY_SOURCE))
                && e.payload.get("source") != Some(&json!(FORK_FOLLOWUP_SOURCE))
        }),
        "team-a recovery/followup must never leak into personal"
    );

    // Zero canaries and zero raw host paths in any team-a actor node or event.
    let team_actors = team_a
        .node_query(NodeQuery { tags: vec!["actor".into()], ..Default::default() })
        .unwrap();
    let team_dump = format!(
        "{}\n{}",
        serde_json::to_string(&team_actors).unwrap(),
        serde_json::to_string(&team_a.events_since(0, None).unwrap()).unwrap()
    );
    for forbidden in [
        C_TRANSCRIPT, C_PREFIX, C_THREAD, C_CWD, dir_str.as_str(), "/home/", "/var/lib/", "/tmp/",
    ] {
        assert!(!team_dump.contains(forbidden), "team-a leaked {forbidden}: {team_dump}");
    }

    // 4. Tampered Shared Store actor checkpoint (traversal / wrong ACL) fails closed on route_wake.
    put_post(&team_a, "t-tamper", "human:bob", "tamper");
    for (bad_seq, (bad_key, bad_val)) in (100u64..).zip([
        (META_LAST_COMMITTED_TAPE_PATH, "../tape.jsonl"),
        (META_LAST_COMMITTED_TAPE_PATH, "/tmp/evil.jsonl"),
        (META_LAST_COMMITTED_TAPE_PATH, "a\\b.jsonl"),
        (META_LAST_COMMITTED_TAPE_PATH, "a\0b.jsonl"),
        (META_LAST_COMMITTED_TAPE_PATH, "escape.jsonl"),
        (META_LAST_COMMITTED_PREFIX_PATH, "../evil.json"),
        (META_LAST_COMMITTED_PREFIX_PATH, "escape.json"),
    ]) {
        actor_patch_meta(
            &team_a,
            &Caller::new("alice--lead"),
            "alice--lead",
            vec![
                (META_LAST_COMMITTED_TURN_ID.into(), Some(json!("team-s1:turn-1"))),
                (META_LAST_COMMITTED_SESSION_ID.into(), Some(json!("team-s1"))),
                (META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!("tape.jsonl"))),
                (META_LAST_COMMITTED_PREFIX_PATH.into(), Some(json!(team_rel_key))),
                (bad_key.into(), Some(json!(bad_val))),
            ],
            None,
        )
        .unwrap();
        let w = StoreEvent {
            seq: bad_seq,
            created_at: team_a.now_ms(),
            actor: "human:bob".into(),
            kind: EVENT_WAKE_DELIVER.into(),
            target: "agent:alice--lead".into(),
            payload: json!({"from": "human:bob", "kind": "message", "node_id": "t-tamper", "thread_id": "t-tamper"}),
            client_op_id: None,
        };
        let dec = rf
            .route_wake_for_store(ForkWakeRequest {
                store: &support::wrap_test_store(team_a.clone()), spawn: &handle, target: "agent:alice--lead",
                event: &w, mid_turn_hint: Some(true), now_ms: team_a.now_ms(),
                store_ctx: &team_ctx,
            })
            .await
            .unwrap();
        assert_eq!(
            dec,
            WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::NoCommittedTurn },
            "tampered {bad_key}={bad_val:?} must fail closed"
        );
    }
}

#[tokio::test]
async fn mid_turn_urgent_task_approved_steers_without_preempting_and_boot_skips_done() {
    use agent_test_common::{reply_calls, reply_text, tc, MockModel};
    use impromptu_core::{Event, Output};
    use impromptu_store::open_store_path;
    use impromptu_store::watcher::read_wake_origin;
    use impromptu_swarm::activity::{META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS};
    use impromptu_swarm::{watcher_cursor_get, StoreWiringOpts};
    use impromptu_turn::{ContextTurnExt, Message, Model, ModelReply, StreamChunk, Turn};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct SteerGatedModel {
        step_entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Model for SteerGatedModel {
        async fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &mut (dyn FnMut(StreamChunk) + Send),
        ) -> Result<ModelReply, String> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.step_entered.notify_one();
                let _ = tokio::time::timeout(Duration::from_secs(5), self.release.notified()).await;
                return reply_calls(vec![tc("c1", "agent_list", json!({}))]);
            }
            reply_text("completed cleanly")
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!("[store]\npath = {:?}\nwatch = true\npoll_ms = 15\n", db_path.to_string_lossy()),
    )
    .unwrap();

    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);
    let owner = Caller::raw("human:owner");
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-p0-live".into()),
                tags: vec!["task".into(), "priority:0".into(), "status:approved".into()],
                body: json!({ "title": "P0 live task", "status": "approved" }),
                expected_version: None,
            },
        )
        .unwrap();

    let initial_wake = store
        .emit_event(
            &owner,
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "reason": "human_post",
                "urgent": false,
                "node_id": "msg-root-1",
                "actor": "human:owner",
                "summary": "Start primary turn",
            })),
        )
        .unwrap();

    // Generation 1: active turn receives mid-turn urgent `task_approved`. Must steer (never
    // interrupt/preempt), complete with status="completed", and advance both `watcher_cursors` and
    // `consumed_wake_seq` past the steered seq.
    let step_entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let steer_seen = Arc::new(tokio::sync::Notify::new());
    let seen_steers: Arc<Mutex<Vec<(u64, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_interrupts = Arc::new(AtomicUsize::new(0));
    let done_statuses: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let done_notify = Arc::new(tokio::sync::Notify::new());

    let mut ctx1 = Context::with_model(Arc::new(SteerGatedModel {
        step_entered: Arc::clone(&step_entered),
        release: Arc::clone(&release),
        calls: AtomicUsize::new(0),
    }));
    Turn::default().register(&mut ctx1);
    wire_store_agent_lifecycle(
        &mut ctx1,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let ss_h = Arc::clone(&seen_steers);
    let sn_h = Arc::clone(&steer_seen);
    ctx1.on("rec-steer", ["steer"], move |inp, _| {
        let seq = inp.event.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let urg = read_wake_origin(&inp.event).is_some_and(|wo| wo.urgent);
        ss_h.lock().unwrap().push((seq, urg));
        sn_h.notify_one();
        async { Ok(Output::default()) }
    });
    let si_h = Arc::clone(&seen_interrupts);
    ctx1.on("rec-interrupt", ["interrupt"], move |_, _| {
        si_h.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    let ds_h = Arc::clone(&done_statuses);
    let dn_h = Arc::clone(&done_notify);
    ctx1.func(
        impromptu_core::Func::on("rec-done", ["turn.done"], move |inp, _| {
            let st = inp
                .event
                .payload
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            ds_h.lock().unwrap().push(st);
            dn_h.notify_one();
            async { Ok(Output::default()) }
        })
        .with_priority(100),
    );

    let st_src = store.clone();
    let steered_seq_slot: Arc<Mutex<u64>> = Arc::new(Mutex::new(0));
    let ss_slot = Arc::clone(&steered_seq_slot);
    let se_src = Arc::clone(&step_entered);
    let rel_src = Arc::clone(&release);
    let sn_src = Arc::clone(&steer_seen);
    let dn_src = Arc::clone(&done_notify);
    ctx1.source(move |sink, _| {
        let st_src = st_src.clone();
        let ss_slot = Arc::clone(&ss_slot);
        let se_src = Arc::clone(&se_src);
        let rel_src = Arc::clone(&rel_src);
        let sn_src = Arc::clone(&sn_src);
        let dn_src = Arc::clone(&dn_src);
        async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), se_src.notified()).await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            let steered = st_src
                .emit_event(
                    &Caller::raw("agent:dispatcher"),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "reason": "task_approved",
                        "urgent": true,
                        "node_id": "task-p0-live",
                        "actor": "store",
                        "items": [{
                            "reason": "task_approved",
                            "urgent": true,
                            "node_id": "task-p0-live",
                            "actor": "store",
                        }],
                    })),
                )
                .unwrap();
            *ss_slot.lock().unwrap() = steered.seq;
            // Wait briefly so any erroneous interrupt would fire before we release step 1.
            tokio::time::sleep(Duration::from_millis(120)).await;
            rel_src.notify_one();
            let _ = tokio::time::timeout(Duration::from_secs(5), sn_src.notified()).await;
            let _ = tokio::time::timeout(Duration::from_secs(5), dn_src.notified()).await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            sink.push(Event::new("shutdown", json!({ "force": false })).with_priority(3));
        }
    });
    ctx1.run().await.unwrap();

    let steered_seq = *steered_seq_slot.lock().unwrap();
    assert!(steered_seq > initial_wake.seq);
    assert_eq!(seen_interrupts.load(Ordering::SeqCst), 0, "mid-turn task_approved must never interrupt");
    assert_eq!(
        *seen_steers.lock().unwrap(),
        vec![(steered_seq, true)],
        "mid-turn urgent task_approved must arrive as steer with WakeOrigin.urgent=true"
    );
    assert_eq!(
        *done_statuses.lock().unwrap(),
        vec!["completed".to_string()],
        "active turn must complete cleanly without preemption"
    );
    assert!(
        watcher_cursor_get(&store, "lead").unwrap().unwrap_or(0) >= steered_seq,
        "watcher_cursors must advance past both active turn and steered wake"
    );
    let actor1 = actor_get(&store, "lead").unwrap().unwrap();
    assert!(
        actor1.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0) >= steered_seq,
        "consumed_wake_seq must advance past steered wake"
    );
    assert!(
        actor1
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "non-preempted turn must not pin cursor or accumulate fork_consumed_seqs"
    );

    // Generation 2: seed pre-boot terminal `status:done` urgent `task_approved`, non-urgent wake,
    // and non-terminal `status:approved` urgent `task_approved`. Verify boot replay skips the
    // `status:done` urgent wake and prioritizes the active urgent wake ahead of non-urgent backlog.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-p0-done".into()),
                tags: vec!["task".into(), "priority:0".into(), "status:done".into()],
                body: json!({ "title": "Already done", "status": "done" }),
                expected_version: None,
            },
        )
        .unwrap();
    let stale_done_wake = store
        .emit_event(
            &Caller::raw("agent:dispatcher"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "reason": "task_approved",
                "urgent": true,
                "node_id": "task-p0-done",
                "actor": "store",
            })),
        )
        .unwrap();
    let normal_wake = store
        .emit_event(
            &Caller::raw("agent:dispatcher"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "reason": "task_approved",
                "urgent": false,
                "node_id": "task-p0-live",
                "actor": "store",
            })),
        )
        .unwrap();
    let live_urg_wake = store
        .emit_event(
            &Caller::raw("agent:dispatcher"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "reason": "task_approved",
                "urgent": true,
                "node_id": "task-p0-live",
                "actor": "store",
            })),
        )
        .unwrap();

    let boot_order: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let bo_h = Arc::clone(&boot_order);
    let done2_cnt = Arc::new(AtomicUsize::new(0));
    let done2_notify = Arc::new(tokio::sync::Notify::new());
    let d2c = Arc::clone(&done2_cnt);
    let d2n = Arc::clone(&done2_notify);

    let mut ctx2 = Context::with_model(Arc::new(MockModel::dynamic(|_| reply_text("ok"))));
    Turn::default().register(&mut ctx2);
    wire_store_agent_lifecycle(
        &mut ctx2,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    ctx2.on("rec-boot-start", ["store.event"], move |inp, _| {
        if inp.event.payload.get("turn").and_then(Value::as_bool) == Some(true) {
            if let Some(seq) = inp.event.payload.get("seq").and_then(Value::as_u64) {
                bo_h.lock().unwrap().push(seq);
            }
        }
        async { Ok(Output::default()) }
    });
    ctx2.func(
        impromptu_core::Func::on("rec-boot-done", ["turn.done"], move |_, _| {
            if d2c.fetch_add(1, Ordering::SeqCst) + 1 >= 2 {
                d2n.notify_one();
            }
            async { Ok(Output::default()) }
        })
        .with_priority(100),
    );
    ctx2.source(move |sink, _| {
        let done2_notify = Arc::clone(&done2_notify);
        async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), done2_notify.notified()).await;
            tokio::time::sleep(Duration::from_millis(60)).await;
            sink.push(Event::new("shutdown", json!({ "force": false })).with_priority(3));
        }
    });
    ctx2.run().await.unwrap();

    let order = boot_order.lock().unwrap().clone();
    assert!(
        !order.contains(&stale_done_wake.seq),
        "boot replay must skip already-done urgent task_approved ({}): {order:?}",
        stale_done_wake.seq
    );
    assert_eq!(
        order,
        vec![live_urg_wake.seq, normal_wake.seq],
        "non-terminal urgent task_approved must deliver ahead of non-urgent backlog"
    );
}
