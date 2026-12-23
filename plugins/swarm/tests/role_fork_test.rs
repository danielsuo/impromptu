//! Integration tests for generic standing-role prefix-forked burst concurrency (`role_fork.rs`),
//! append-only tail receipt / `trace_id` merging, crash recovery, and byte-stable KV-cache
//! prefix invariance across `plugins/swarm`.

use agent_test_common as common;
use async_trait::async_trait;
use common::{reply_text, write_executable, write_file};
use impromptu_core::{CancellationToken, Context, Event, EventQueue, Func, Input, Output, Plugin};
use impromptu_store::backend::{CommitError, CommitOp, Handle, NodeQuery, StoreEvent};
use impromptu_store::{
    in_memory_store, open_store_path, Caller, NodePutReq, ProtectedWrites, Store,
};
use impromptu_swarm::activity::{
    record_turn_start, META_ACTIVE_NODE, META_ACTIVE_THREAD, META_ACTIVE_TURN,
    META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS,
};
use impromptu_swarm::{
    actor_get, actor_patch_meta, actor_upsert, canonicalize_json, classify_actor_lifecycle,
    configure_swarm_store, consume_pending_tail_receipts, derive_state_home_from_tape_path,
    fork_of_tag, fork_prefix_snapshot_path, fork_receipt_id, fork_trunk_tag,
    format_fork_wake_prompt, format_tail_receipts_message, is_fork_actor, is_fork_actor_retired,
    is_human_or_external_wake_item, list_fork_receipts, load_fork_prefix_snapshot,
    persist_fork_receipt, record_actor_turn_checkpoint, register_agent_spec, reply_in_store,
    retire_fork_actor, wire_store_agent_lifecycle, write_fork_prefix_snapshot, ActorBridge,
    ActorBridgeConfig, ActorLifecycle, ActorUpsertReq, AgentSpawnArgs, AgentStopArgs,
    AttentionCap, ForkPrefixSnapshot, ForkReceipt, ForkReceiptStatus, ForkSkipReason, ReplyReq,
    RoleForkConfig, RoleForkPolicy, Spawn, SpawnConfig, SpawnHandle, SpawnLimits, StoreAgentSpec,
    StoreWiringOpts, TurnCheckpoint, WakeForkDecision, WakeRouter, DEFAULT_MAX_TAIL_RECEIPTS,
    EDGE_KIND_APPROVES, EDGE_KIND_CLAIMS, ENV_FORK_OF, ENV_FORK_ORIGIN_NODE,
    ENV_FORK_ORIGIN_THREAD, ENV_FORK_PREFIX_PATH, ENV_FORK_PRINCIPAL, ENV_FORK_TURN_ID,
    ENV_SWARM_AGENT, EVENT_TASK_APPROVED, EVENT_TASK_PROMOTED, EVENT_WAKE_DELIVER,
    FORK_FOLLOWUP_SOURCE, FORK_PREFIX_SNAPSHOT_VERSION, FORK_RECEIPT_PREFIX, FORK_RECOVERY_SOURCE,
    FORK_WAKE_PREFIX, MAX_FORK_PREFIX_SNAPSHOT_BYTES, MAX_RECEIPT_SUMMARY_CHARS,
    META_FORKED_FROM_TURN_ID, META_FORK_OF, META_FORK_ORIGIN_NODE, META_FORK_ORIGIN_THREAD,
    META_LAST_COMMITTED_PREFIX_PATH, META_LAST_COMMITTED_SESSION_ID,
    META_LAST_COMMITTED_TAPE_PATH, META_LAST_COMMITTED_TURN_ID, META_LAST_TURN_STATUS,
    META_LAST_TURN_SUMMARY, META_SESSION_ID, META_TRACE_ID, PAYLOAD_FORK_DISPATCH_ID,
    PAYLOAD_FORK_FOLLOWUP, PAYLOAD_FORK_RECOVERY, PROC_SCHEME, REPLY_BOUNDARY_PROMPT,
    TAG_FORK_RECEIPT, TAG_FORK_RECEIPT_CONSUMED, TAG_FORK_RECEIPT_DEFERRED,
    TAG_FORK_RECEIPT_UNCONSUMED, WAKE_REASON_FEEDBACK_PROMOTED,
};
use impromptu_tape::BranchMode;
use impromptu_turn::{
    ChunkSink, ContextToolExt, ContextTurnExt, FuncToolExt, Message, Model, ModelReply,
    OutputTurnExt, StatePatch, ToolCall, Turn, TurnState,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[derive(Clone, Debug)]
struct CapturedCall {
    messages: Vec<Message>,
    tools: Vec<Value>,
}

struct RecordingModel {
    calls: Arc<Mutex<Vec<CapturedCall>>>,
    replies: Mutex<Vec<String>>,
}

impl RecordingModel {
    fn new(replies: impl IntoIterator<Item = impl Into<String>>) -> (Arc<Self>, Arc<Mutex<Vec<CapturedCall>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut list: Vec<String> = replies.into_iter().map(Into::into).collect();
        list.reverse();
        (Arc::new(Self { calls: Arc::clone(&calls), replies: Mutex::new(list) }), calls)
    }
}

#[async_trait]
impl Model for RecordingModel {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        _on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.calls.lock().unwrap().push(CapturedCall {
            messages: messages.to_vec(),
            tools: tools.to_vec(),
        });
        let text = self.replies.lock().unwrap().pop().unwrap_or_else(|| "ok".to_string());
        reply_text(&text)
    }
}

fn new_store() -> Store {
    let st = in_memory_store();
    configure_swarm_store(&st);
    st
}

fn put_post(store: &Store, id: &str, author: &Caller, body: &str, tags: &[&str]) {
    let mut t: Vec<String> = tags.iter().map(|s| (*s).to_string()).collect();
    if !t.iter().any(|x| x == "post") {
        t.push("post".to_string());
    }
    store
        .node_put(
            author,
            NodePutReq {
                id: Some(id.to_string()),
                tags: t,
                body: json!({ "body": body }),
                ..NodePutReq::default()
            },
        )
        .expect("put post");
}

fn upsert_standing_trunk(
    store: &Store,
    principal: &str,
    role: &str,
    active_thread: Option<&str>,
    committed_turn_id: Option<&str>,
    tape_path: Option<&Path>,
    extra_tags: &[&str],
) {
    let mut tags = vec!["standing".to_string(), format!("role:{role}")];
    tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
    let mut meta = json!({
        "channel": "ops",
        "model": "test-model-v1",
        META_ACTIVE_TURN: active_thread.is_some(),
    });
    if let Some(th) = active_thread {
        meta[META_ACTIVE_THREAD] = json!(th);
        meta[META_ACTIVE_NODE] = json!(th);
    }
    if let Some(tid) = committed_turn_id {
        meta[META_LAST_COMMITTED_TURN_ID] = json!(tid);
    }
    if let Some(tp) = tape_path {
        meta[META_LAST_COMMITTED_TAPE_PATH] = json!(tp.to_string_lossy().into_owned());
    }
    actor_upsert(
        store,
        &Caller::human("admin").unwrap(),
        ActorUpsertReq {
            id: Some(principal.to_string()),
            tags,
            handles: vec![format!("role:{role}")],
            spec: Some(json!({
                "role": role,
                "model": "test-model-v1",
                "system_prompt": "You are a concise standing coordinator.",
                "stack": "base,swarm",
            })),
            meta: Some(meta),
            ..ActorUpsertReq::default()
        },
    )
    .expect("upsert trunk");
}

fn emit_wake(store: &Store, target_bare: &str, payload: Value) -> StoreEvent {
    let target = format!("agent:{target_bare}");
    let mut pl = payload;
    if let Some(obj) = pl.as_object_mut() {
        obj.entry("target").or_insert_with(|| json!(target));
    }
    store
        .emit_event(&Caller::human("alice").unwrap(), EVENT_WAKE_DELIVER, &target, Some(pl))
        .expect("emit wake.deliver")
}

fn emit_system_wake(store: &Store, target_bare: &str, payload: Value) -> StoreEvent {
    let target = format!("agent:{target_bare}");
    let mut pl = payload;
    if let Some(obj) = pl.as_object_mut() {
        obj.entry("target").or_insert_with(|| json!(target));
    }
    store
        .emit_event(&Caller::raw("store"), EVENT_WAKE_DELIVER, &target, Some(pl))
        .expect("emit wake.deliver")
}

/// Writes a fake `imp` subprocess that records its argv (one line per arg, NUL-delimited in `.argv`)
/// and selected `IMP_*`/`XDG_STATE_HOME` env vars keyed by `IMP_FORK_ORIGIN_THREAD`, optionally
/// blocks until `<gate_dir>/release` (or `<gate_dir>/release-<thread>`) exists, and exits with
/// `exit_code` (or the contents of `<gate_dir>/exit-<thread>`).
fn write_gated_fake_imp(dir: &Path, gate_dir: &Path, wait_for_gate: bool, default_exit: i32) -> PathBuf {
    fs::create_dir_all(gate_dir).unwrap();
    let gate = gate_dir.display();
    let wait_block = if wait_for_gate {
        format!(
            r#"
i=0
while [ ! -f "{gate}/release" ] && [ ! -f "{gate}/release-$th" ] && [ "$i" -lt 200 ]; do
  sleep 0.025
  i=$((i + 1))
done
"#
        )
    } else {
        String::new()
    };
    let script = format!(
        r#"#!/bin/sh
set -u
th="${{IMP_FORK_ORIGIN_THREAD:-unknown}}"
tag="$th.$$"
printf '%s\0' "$@" > "{gate}/$tag.argv.tmp"
mv "{gate}/$tag.argv.tmp" "{gate}/$tag.argv"
{{
  printf 'IMP_FORK_OF=%s\n' "${{IMP_FORK_OF:-}}"
  printf 'IMP_FORK_PRINCIPAL=%s\n' "${{IMP_FORK_PRINCIPAL:-}}"
  printf 'IMP_FORK_TURN_ID=%s\n' "${{IMP_FORK_TURN_ID:-}}"
  printf 'IMP_FORK_ORIGIN_THREAD=%s\n' "${{IMP_FORK_ORIGIN_THREAD:-}}"
  printf 'IMP_FORK_ORIGIN_NODE=%s\n' "${{IMP_FORK_ORIGIN_NODE:-}}"
  printf 'IMP_FORK_PREFIX_PATH=%s\n' "${{IMP_FORK_PREFIX_PATH:-}}"
  printf 'SWARM_AGENT=%s\n' "${{SWARM_AGENT:-}}"
  printf 'IMP_SESSION_ID=%s\n' "${{IMP_SESSION_ID:-}}"
  printf 'XDG_STATE_HOME=%s\n' "${{XDG_STATE_HOME:-}}"
  printf 'IMP_STORE_AUTH_TOKEN=%s\n' "${{IMP_STORE_AUTH_TOKEN:-}}"
  printf 'IMP_STORE_ADMIN_TOKEN=%s\n' "${{IMP_STORE_ADMIN_TOKEN:-}}"
  printf 'CUSTOM_ROLE_ENV=%s\n' "${{CUSTOM_ROLE_ENV:-}}"
}} > "{gate}/$tag.env.tmp"
mv "{gate}/$tag.env.tmp" "{gate}/$tag.env"
printf '%s' "${{IMP_PROMPT:-}}" > "{gate}/$tag.prompt.tmp"
mv "{gate}/$tag.prompt.tmp" "{gate}/$tag.prompt"
echo "$$" > "{gate}/started-$th"
{wait_block}
code={default_exit}
if [ -f "{gate}/exit-$th" ]; then
  code=$(cat "{gate}/exit-$th")
fi
exit "$code"
"#
    );
    write_executable(&dir.join("fake-imp.sh"), &script)
}

fn read_recorded_argv(gate_dir: &Path, thread: &str) -> Vec<String> {
    let prefix = format!("{thread}.");
    let entry = fs::read_dir(gate_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".argv"))
        })
        .unwrap_or_else(|| panic!("missing argv file for thread {thread} in {}", gate_dir.display()));
    let bytes = fs::read(entry).unwrap();
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

fn read_recorded_env(gate_dir: &Path, thread: &str) -> BTreeMap<String, String> {
    let prefix = format!("{thread}.");
    let entry = fs::read_dir(gate_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".env"))
        })
        .unwrap_or_else(|| panic!("missing env file for thread {thread}"));
    fs::read_to_string(entry)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

fn read_recorded_prompt(gate_dir: &Path, thread: &str) -> Vec<u8> {
    let prefix = format!("{thread}.");
    let entry = fs::read_dir(gate_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".prompt"))
        })
        .unwrap_or_else(|| panic!("missing prompt file for thread {thread}"));
    fs::read(entry).unwrap()
}

fn flag_value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    argv.windows(2).find(|w| w[0] == flag).map(|w| w[1].as_str())
}

async fn wait_until(label: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {label}");
}

fn drain_queue(q: &EventQueue) -> Vec<Event> {
    let mut out = Vec::new();
    while let Some(ev) = q.try_pop() {
        out.push(ev);
    }
    out
}

struct Harness {
    spawn: SpawnHandle,
    bridge: ActorBridge,
    sink: EventQueue,
    ctx: Context,
}

fn build_harness(
    store: Store,
    self_principal: &str,
    bin: PathBuf,
    state_dir: PathBuf,
    fork_cfg: RoleForkConfig,
    max_children: usize,
) -> Harness {
    build_harness_with_custom_cmd(
        store,
        self_principal,
        bin,
        state_dir,
        fork_cfg,
        max_children,
        true,
    )
}

fn build_harness_with_custom_cmd(
    store: Store,
    self_principal: &str,
    bin: PathBuf,
    state_dir: PathBuf,
    fork_cfg: RoleForkConfig,
    max_children: usize,
    allow_custom_cmd: bool,
) -> Harness {
    let sink = EventQueue::default();
    let sc = SpawnConfig {
        self_principal: self_principal.to_string(),
        persistent: false,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd,
        imp_binary: bin,
        state_dir: Some(state_dir),
        stop_grace: Duration::from_millis(250),
        parent_sink: Some(sink.clone()),
        ..SpawnConfig::default()
    };
    let limits = SpawnLimits {
        max_children,
        max_depth: 4,
        initial_backoff_ms: 50,
        max_backoff_ms: 200,
        max_rapid_crashes: 5,
        stable_uptime_secs: 1,
    };
    let spawn = Spawn::new(sc);
    let handle = spawn.handle();
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store,
        extra_stores: Vec::new(),
        spawn: handle.clone(),
        default_model: None,
        config_path: None,
        store_socket: None,
        store_secret: None,
        auth_scope: None,
        human_sink: None,
        poll_control_events: false,
    })
    .with_role_fork(fork_cfg);

    let mut ctx = Context::default();
    limits.register(&mut ctx).expect("register limits");
    spawn.register(&mut ctx).expect("register spawn");
    bridge.register(&mut ctx).expect("register bridge");
    handle.set_parent_sink(Some(sink.clone()));
    Harness { spawn: handle, bridge, sink, ctx }
}

fn make_sample_receipt(trunk: &str, idx: usize, created_at_ms: i64) -> ForkReceipt {
    let fp = format!("{trunk}-f-{idx:04}");
    ForkReceipt {
        id: fork_receipt_id(trunk, &fp),
        trunk: format!("agent:{trunk}"),
        origin_thread: format!("t-{idx}"),
        origin_node: Some(format!("p-{idx}")),
        fork_principal: fp,
        forked_from_turn_id: "sess-trunk:turn-2".to_string(),
        session_id: Some(format!("sess-fork-{idx}")),
        trace_id: Some(format!("trace-fork-{idx}")),
        tape_path: None,
        status: ForkReceiptStatus::Completed,
        exit_code: Some(0),
        handled: true,
        touched_nodes: vec![format!("reply-{idx}")],
        touched_tasks: Vec::new(),
        summary: format!("handled thread t-{idx}"),
        source_wake_seq: idx as u64 + 1,
        created_at_ms,
        consumed: false,
        consumed_at_ms: None,
        delivered_via: None,
    }
}

#[test]
fn config_parsing_is_role_agnostic_and_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        r#"
[swarm.pools.lead]
lifecycle = "standing"
max_forks = 4

[swarm.pools.Triage]
lifecycle = "standing"
max_forks = 3
model = "triage-model"
skills = ["research", "verify"]
stack = ["base", "swarm"]
command = []
args = ["--verbose"]
[swarm.pools.Triage.env]
CUSTOM_ROLE_ENV = "hello"

[swarm.pools.worker]
lifecycle = "scoped"
scope = "task"
max_concurrent = 4
max_forks = 9

[swarm.pools.auditor]
lifecycle = "oneshot"
max_concurrent = 2
max_forks = 2

[swarm.pools.implicit]
max_forks = 2

[swarm.pools.external]
lifecycle = "standing"
max_forks = 2
command = ["/usr/bin/custom-agent", "--mode", "fast"]
supports_fork = true
"#,
    );

    let cfg = RoleForkConfig::from_config_path(Some(&cfg_path)).expect("valid config");
    assert!(cfg.any_enabled());
    assert_eq!(cfg.policy_for_role(Some("lead")).unwrap().max_forks, 4);
    assert_eq!(cfg.policy_for_role(Some("role:LEAD")).unwrap().max_forks, 4);
    let triage = cfg.policy_for_role(Some("role:triage")).expect("triage policy");
    assert_eq!(triage.max_forks, 3);
    assert_eq!(triage.model.as_deref(), Some("triage-model"));
    assert_eq!(triage.stack.as_deref(), Some("base,swarm"));
    assert_eq!(triage.command, None);
    assert_eq!(triage.args, vec!["--verbose"]);
    assert_eq!(triage.env.get("CUSTOM_ROLE_ENV").map(String::as_str), Some("hello"));
    assert!(cfg.policy_for_role(Some("worker")).is_none(), "scoped pools are not standing forks");
    assert!(cfg.policy_for_role(Some("auditor")).is_none(), "oneshot pools are not standing forks");
    assert!(
        cfg.policy_for_role(Some("implicit")).is_none(),
        "omitted lifecycle defaults to scoped, not standing"
    );
    let ext = cfg.policy_for_role(Some("external")).expect("external policy");
    assert!(ext.supports_fork);
    assert_eq!(ext.command.as_deref().unwrap()[0], "/usr/bin/custom-agent");

    for bad in [
        json!({ "swarm": { "pools": "nope" } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "bogus" } } } }),
        json!({ "swarm": { "pools": { "triage": { "max_forks": -1 } } } }),
        json!({ "swarm": { "pools": { "triage": { "max_forks": "3" } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing", "supports_fork": "yes" } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing", "command": "" } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing", "command": "/usr/bin/custom-agent" } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing", "command": ["   "] } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing", "env": { "K": 42 } } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing", "stack": 123 } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing", "unknown_field": true } } } }),
        json!({ "swarm": { "pools": { "triage": { "lifecycle": "standing" }, "Triage": { "lifecycle": "standing" } } } }),
    ] {
        assert!(
            RoleForkConfig::from_config_value(&bad).is_err(),
            "expected fail-closed error for {bad}"
        );
    }

    // ActorBridge::register fails closed when config_path has malformed [swarm.pools].
    let bad_path = write_file(
        &tmp.path().join("bad.toml"),
        "[swarm.pools.triage]\nmax_forks = \"invalid\"\n",
    );
    let spawn = Spawn::new(SpawnConfig::default());
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store: new_store(),
        extra_stores: Vec::new(),
        spawn: spawn.handle(),
        default_model: None,
        config_path: Some(bad_path),
        store_socket: None,
        store_secret: None,
        auth_scope: None,
        human_sink: None,
        poll_control_events: false,
    });
    let mut ctx = Context::default();
    assert!(bridge.register(&mut ctx).is_err());
}

#[tokio::test]
async fn role_agnostic_lead_and_custom_triage_fork_and_idle_trunk_stays_direct() {
    let tmp = TempDir::new().unwrap();
    let alice = Caller::human("alice").unwrap();
    let tape_home = tmp.path().join("xdg");
    let trunk_tape = tape_home
        .join("impromptu/trajectories/2026-12-20/sess-1.jsonl");
    fs::create_dir_all(trunk_tape.parent().unwrap()).unwrap();
    fs::write(&trunk_tape, "{}\n").unwrap();
    assert_eq!(derive_state_home_from_tape_path(&trunk_tape).as_deref(), Some(tape_home.as_path()));

    for (principal, role, max_forks, extra_tags) in [
        ("lead", "lead", 4usize, &[][..]),
        ("triage-bot", "triage", 3usize, &["role:standing"][..]),
    ] {
        let store = new_store();
        put_post(&store, "t1", &alice, "first thread", &[]);
        put_post(&store, "t2", &alice, "second thread", &[]);
        let gate = tmp.path().join(format!("gate-{principal}"));
        let bin = write_gated_fake_imp(&tmp.path().join(format!("bin-{principal}")), &gate, true, 0);

        let mut env = BTreeMap::new();
        env.insert("CUSTOM_ROLE_ENV".into(), "ok-val".into());
        env.insert("IMP_STORE_AUTH_TOKEN".into(), "spoofed-auth".into());
        env.insert("IMP_STORE_ADMIN_TOKEN".into(), "spoofed-admin".into());
        let policy = RoleForkPolicy { max_forks, env, ..RoleForkPolicy::default() };
        let cfg = RoleForkConfig::default().with_role(role, policy);
        let h = build_harness(
            store.clone(),
            principal,
            bin,
            tmp.path().join(format!("state-{principal}")),
            cfg,
            8,
        );

        // Idle trunk handles single wake directly (0 forks).
        upsert_standing_trunk(
            &store,
            principal,
            role,
            None,
            Some("sess-1:turn-3"),
            Some(&trunk_tape),
            extra_tags,
        );
        let idle_wake = emit_wake(&store, principal, json!({ "node_id": "t1", "thread_id": "t1" }));
        let canon = format!("agent:{principal}");
        let dec = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, &canon, &idle_wake, None, store.now_ms())
            .await
            .unwrap();
        assert_eq!(dec, WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle));
        assert_eq!(h.bridge.role_fork().active_fork_count(principal, &h.spawn), 0);

        // Mark trunk busy on t1; wake on t2 forks cleanly.
        actor_patch_meta(
            &store,
            &Caller::new(principal),
            principal,
            vec![
                (META_ACTIVE_TURN.into(), Some(json!(true))),
                (META_ACTIVE_THREAD.into(), Some(json!("t1"))),
                (META_ACTIVE_NODE.into(), Some(json!("t1"))),
            ],
            None,
        )
        .unwrap();
        let w2 = emit_wake(&store, principal, json!({ "node_id": "t2", "thread_id": "t2" }));
        let dec2 = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, &canon, &w2, None, store.now_ms())
            .await
            .unwrap();
        let WakeForkDecision::Forked { fork_principal, origin_thread, forked_from_turn_id } = dec2
        else {
            panic!("expected Forked for role:{role}, got {dec2:?}");
        };
        assert!(fork_principal.starts_with(&format!("{principal}-f-")));
        assert_eq!(origin_thread, "t2");
        assert_eq!(forked_from_turn_id, "sess-1:turn-3");

        wait_until("fork started", Duration::from_secs(5), || {
            gate.join("started-t2").exists()
        })
        .await;

        let argv = read_recorded_argv(&gate, "t2");
        let expected_fork_arg = format!("{}@sess-1:turn-3", trunk_tape.display());
        assert_eq!(flag_value(&argv, "--fork"), Some(expected_fork_arg.as_str()), "argv={argv:?}");
        assert_eq!(flag_value(&argv, "--role"), Some(role), "argv={argv:?}");
        assert_eq!(flag_value(&argv, "--model"), Some("test-model-v1"), "argv={argv:?}");
        assert_eq!(flag_value(&argv, "--stack"), Some("base,swarm"), "argv={argv:?}");

        let rec_env = read_recorded_env(&gate, "t2");
        assert_eq!(rec_env.get(ENV_FORK_OF).map(String::as_str), Some(principal));
        assert_eq!(rec_env.get(ENV_FORK_TURN_ID).map(String::as_str), Some("sess-1:turn-3"));
        assert_eq!(rec_env.get(ENV_FORK_ORIGIN_THREAD).map(String::as_str), Some("t2"));
        assert_eq!(rec_env.get(ENV_FORK_ORIGIN_NODE).map(String::as_str), Some("t2"));
        assert_eq!(
            rec_env.get("XDG_STATE_HOME").map(String::as_str),
            Some(tape_home.to_string_lossy().as_ref())
        );
        assert_eq!(rec_env.get("CUSTOM_ROLE_ENV").map(String::as_str), Some("ok-val"));
        assert_eq!(rec_env.get("IMP_STORE_AUTH_TOKEN").map(String::as_str), Some(""));
        assert_eq!(rec_env.get("IMP_STORE_ADMIN_TOKEN").map(String::as_str), Some(""));

        // Fork actor carries active_turn/active_node/active_thread and preserves them across a
        // `-p` turn.start whose payload omits explicit node_id/thread_id.
        let fork_actor = actor_get(&store, &fork_principal).unwrap().expect("fork actor");
        assert!(is_fork_actor(&fork_actor));
        assert!(fork_actor.tags.contains(&"ephemeral".to_string()));
        assert!(fork_actor.tags.contains(&fork_of_tag(principal)));
        assert!(!fork_actor.tags.contains(&"standing".to_string()));
        assert_eq!(fork_actor.meta[META_ACTIVE_TURN], json!(true));
        assert_eq!(fork_actor.meta[META_ACTIVE_THREAD], json!("t2"));
        assert_eq!(fork_actor.meta[META_ACTIVE_NODE], json!("t2"));
        assert_eq!(fork_actor.meta[META_FORK_OF], json!(principal));
        assert_eq!(fork_actor.meta[META_FORKED_FROM_TURN_ID], json!("sess-1:turn-3"));
        assert_eq!(fork_actor.meta[META_FORK_ORIGIN_THREAD], json!("t2"));
        assert_eq!(fork_actor.meta[META_FORK_ORIGIN_NODE], json!("t2"));

        let after_ts = record_turn_start(&store, &fork_principal, &json!({ "turn": 1 }), None)
            .unwrap()
            .expect("updated fork actor");
        assert_eq!(after_ts.meta[META_ACTIVE_TURN], json!(true));
        assert_eq!(after_ts.meta[META_ACTIVE_THREAD], json!("t2"));
        assert_eq!(after_ts.meta[META_ACTIVE_NODE], json!("t2"));

        // Release fork and verify clean retirement + zero idle wake.
        fs::write(gate.join("release"), "ok").unwrap();
        wait_until("fork retired", Duration::from_secs(5), || {
            actor_get(&store, &fork_principal)
                .ok()
                .flatten()
                .is_some_and(|a| is_fork_actor_retired(&a))
                && h.bridge.role_fork().active_forks_for(principal).is_empty()
        })
        .await;
        let retired = actor_get(&store, &fork_principal).unwrap().unwrap();
        assert!(retired.offline);
        assert!(retired.endpoints.is_empty());
        assert!(retired.tags.contains(&"ephemeral".to_string()));
        assert!(retired.tags.contains(&"retired".to_string()));
        assert!(retired.tags.contains(&"offline".to_string()));
        assert!(retired.tags.contains(&fork_of_tag(principal)));
        assert_eq!(retired.meta["retired"], json!(true));
        assert_eq!(retired.meta["lifecycle"], json!("retired"));
        assert_ne!(retired.meta.get(META_ACTIVE_TURN).and_then(Value::as_bool), Some(true));
        assert_eq!(
            classify_actor_lifecycle(&retired, 60, store.now_ms()),
            ActorLifecycle::EphemeralRetired
        );
        assert!(drain_queue(&h.sink).is_empty(), "clean fork must not wake idle trunk");
    }
}

#[tokio::test]
async fn busy_trunk_burst_spawns_three_parallel_forks_without_duplicate_delivery() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    store.install_hook_plugin(&WakeRouter::default()).unwrap();
    store.install_hook_plugin(&AttentionCap { window_ms: 0, ..AttentionCap::default() }).unwrap();

    let alice = Caller::human("alice").unwrap();
    for id in ["t1", "t2", "t3", "t4"] {
        put_post(&store, id, &alice, &format!("request on {id}"), &[]);
    }
    upsert_standing_trunk(&store, "triage", "triage", Some("t1"), Some("sess-t:turn-5"), None, &[]);

    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(3));
    let h = build_harness(store.clone(), "triage", bin, tmp.path().join("state"), cfg, 8);

    let w2 = emit_wake(&store, "triage", json!({ "node_id": "t2", "thread_id": "t2" }));
    let w3 = emit_wake(&store, "triage", json!({ "node_id": "t3", "thread_id": "t3" }));
    let w4 = emit_wake(&store, "triage", json!({ "node_id": "t4", "thread_id": "t4" }));

    // Relay all 3 concurrently AND verify the per-seq decision cache deduplicates a racing caller.
    let (r2, r3, r4) = tokio::join!(
        h.bridge.relay_wake_deliver(&w2),
        h.bridge.relay_wake_deliver(&w3),
        h.bridge.relay_wake_deliver(&w4),
    );
    assert!(r2.unwrap() && r3.unwrap() && r4.unwrap());

    let cached_w2 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w2, None, store.now_ms())
        .await
        .unwrap();
    assert!(matches!(cached_w2, WakeForkDecision::Forked { .. }));

    wait_until("all 3 forks concurrently started", Duration::from_secs(5), || {
        ["t2", "t3", "t4"].iter().all(|t| gate.join(format!("started-{t}")).exists())
    })
    .await;
    assert_eq!(h.bridge.role_fork().active_fork_count("triage", &h.spawn), 3);
    let forks = h.bridge.role_fork().active_forks_for("triage");
    assert_eq!(forks.len(), 3);
    for th in ["t2", "t3", "t4"] {
        let argv = read_recorded_argv(&gate, th);
        assert_eq!(flag_value(&argv, "--fork"), Some("sess-t:turn-5"));
        let prompt = flag_value(&argv, "-p").expect("fork prompt via -p");
        assert!(prompt.starts_with(FORK_WAKE_PREFIX));
        assert!(prompt.contains(th));
    }

    // WakeRouter must NOT expand `@role:triage` to any live `fork_of:triage` actor.
    let before_seq = store.head_seq().unwrap();
    put_post(&store, "t5", &alice, "ping @role:triage please check", &["channel:ops"]);
    let new_wakes: Vec<String> = store
        .events_since(before_seq, Some(100))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER)
        .map(|e| e.target)
        .collect();
    for f in &forks {
        assert!(
            !new_wakes.iter().any(|t| t == &format!("agent:{f}")),
            "fork {f} must never be woken by WakeRouter; got {new_wakes:?}"
        );
    }

    // Trunk metadata untouched while forks run.
    let trunk = actor_get(&store, "triage").unwrap().unwrap();
    assert_eq!(trunk.meta[META_LAST_COMMITTED_TURN_ID], json!("sess-t:turn-5"));
    assert_eq!(trunk.meta[META_ACTIVE_THREAD], json!("t1"));
    assert!(drain_queue(&h.sink).is_empty(), "zero duplicate delivery to trunk");

    // Release all 3 forks -> all retire to EphemeralRetired, 3 unconsumed receipts, 0 trunk wakes.
    fs::write(gate.join("release"), "go").unwrap();
    wait_until("all 3 forks retired", Duration::from_secs(5), || {
        forks.iter().all(|f| {
            actor_get(&store, f)
                .ok()
                .flatten()
                .is_some_and(|a| {
                    classify_actor_lifecycle(&a, 60, store.now_ms())
                        == ActorLifecycle::EphemeralRetired
                })
        }) && list_fork_receipts(&store, "triage", true).map(|v| v.len()).unwrap_or(0) == 3
    })
    .await;
    assert_eq!(h.bridge.role_fork().active_fork_count("triage", &h.spawn), 0);
    assert!(drain_queue(&h.sink).is_empty(), "zero idle wakes after 3 clean forks");
}

#[tokio::test]
async fn same_thread_followups_serialize_fifo_without_double_fork_or_double_reply() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    put_post(&store, "t1", &alice, "root 1", &[]);
    put_post(&store, "t2", &alice, "root 2", &[]);
    let t1_reply = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            node_id: Some("t1".into()),
            body: "follow-up on t1".into(),
            ..ReplyReq::default()
        },
    )
    .unwrap();
    let m2 = reply_in_store(
        &store,
        &alice,
        ReplyReq { node_id: Some("t2".into()), body: "m2 on t2".into(), ..ReplyReq::default() },
    )
    .unwrap();
    let m3 = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            node_id: Some(m2.message.id.clone()),
            body: "m3 nested on t2".into(),
            ..ReplyReq::default()
        },
    )
    .unwrap();

    upsert_standing_trunk(&store, "triage", "triage", Some("t1"), Some("sess-t:turn-2"), None, &[]);
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(3));
    let h = build_harness(store.clone(), "triage", bin, tmp.path().join("state"), cfg, 8);

    // Reply on trunk's active thread t1 goes straight to trunk.
    let w_t1 = emit_wake(&store, "triage", json!({ "node_id": t1_reply.message.id }));
    let d_t1 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_t1, None, store.now_ms())
        .await
        .unwrap();
    assert_eq!(d_t1, WakeForkDecision::DeliverToTrunk(ForkSkipReason::SameThreadAsTrunk));

    // M1 on t2 spawns F1.
    let w_m1 = emit_wake(&store, "triage", json!({ "node_id": "t2", "thread_id": "t2" }));
    let d_m1 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_m1, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, .. } = d_m1 else {
        panic!("expected Forked, got {d_m1:?}");
    };
    wait_until("f1 started", Duration::from_secs(5), || gate.join("started-t2").exists()).await;

    // Even if trunk becomes idle while F1 is still running on t2, M2 and M3 MUST queue behind F1.
    let w_m2 = emit_wake(&store, "triage", json!({ "node_id": m2.message.id }));
    let w_m3 = emit_wake(&store, "triage", json!({ "node_id": m3.message.id }));
    let d_m2 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_m2, Some(false), store.now_ms())
        .await
        .unwrap();
    let d_m3 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_m3, Some(false), store.now_ms())
        .await
        .unwrap();
    assert_eq!(
        d_m2,
        WakeForkDecision::QueuedOnFork {
            fork_principal: f1.clone(),
            origin_thread: "t2".into(),
            queued_len: 1,
        }
    );
    assert_eq!(
        d_m3,
        WakeForkDecision::QueuedOnFork {
            fork_principal: f1.clone(),
            origin_thread: "t2".into(),
            queued_len: 2,
        }
    );
    assert_eq!(h.bridge.role_fork().active_fork_count("triage", &h.spawn), 1);
    assert!(drain_queue(&h.sink).is_empty(), "queued follow-ups must wait until F1 exits");

    // Release F1 -> M2 then M3 drain in strict FIFO order, marked fork_followup=true.
    fs::write(gate.join("release"), "ok").unwrap();
    let mut delivered = Vec::new();
    wait_until("2 follow-ups delivered", Duration::from_secs(5), || {
        delivered.extend(drain_queue(&h.sink));
        delivered.len() >= 2
    })
    .await;
    assert_eq!(delivered.len(), 2, "delivered={delivered:?}");
    assert_eq!(delivered[0].payload[PAYLOAD_FORK_FOLLOWUP], json!(true));
    assert_eq!(delivered[1].payload[PAYLOAD_FORK_FOLLOWUP], json!(true));
    assert_eq!(delivered[0].payload["source"], json!(FORK_FOLLOWUP_SOURCE));
    assert_eq!(delivered[0].payload["node_id"], json!(m2.message.id));
    assert_eq!(delivered[1].payload["node_id"], json!(m3.message.id));
    assert_eq!(
        delivered[0].payload["payload"]["prior_fork_receipt_id"],
        json!(fork_receipt_id("triage", &f1))
    );

    // Drained follow-up wakes are never re-forked.
    let fu_ev = emit_wake(&store, "triage", delivered[0].payload["payload"].clone());
    let d_fu = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &fu_ev, Some(true), store.now_ms())
        .await
        .unwrap();
    assert_eq!(d_fu, WakeForkDecision::DeliverToTrunk(ForkSkipReason::Followup));
}

#[tokio::test]
async fn fallback_guards_cap_cold_disabled_nested_custom_cmd_and_audit_noise() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    for id in ["t1", "t2", "t3", "t4", "t5"] {
        put_post(&store, id, &alice, &format!("msg {id}"), &[]);
    }
    put_post(&store, "audit-1", &Caller::new("system"), "[task] task-1 todo -> done", &[]);

    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let custom_gate = tmp.path().join("custom-gate");
    let custom_bin = write_gated_fake_imp(&tmp.path().join("custom-bin"), &custom_gate, false, 0);

    let cfg = RoleForkConfig::default()
        .with_role("triage", RoleForkPolicy::with_max_forks(1))
        .with_role("disabled", RoleForkPolicy::with_max_forks(0))
        .with_role(
            "ext_no_fork",
            RoleForkPolicy {
                max_forks: 2,
                command: Some(vec![custom_bin.to_string_lossy().into_owned()]),
                supports_fork: false,
                ..RoleForkPolicy::default()
            },
        )
        .with_role(
            "ext_fork",
            RoleForkPolicy {
                max_forks: 2,
                command: Some(vec![custom_bin.to_string_lossy().into_owned(), "--custom".into()]),
                supports_fork: true,
                ..RoleForkPolicy::default()
            },
        );
    let h = build_harness(store.clone(), "triage", bin.clone(), tmp.path().join("state"), cfg, 4);
    let rf = h.bridge.role_fork();

    // Cold 0-turn trunk.
    upsert_standing_trunk(&store, "cold", "triage", Some("t1"), None, None, &[]);
    let w_cold = emit_wake(&store, "cold", json!({ "node_id": "t2" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:cold", &w_cold, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::ColdTrunk)
    );

    // Errored/denied/preempted turns never advance last_committed_turn_id; .b2 suffix preserved.
    let tape_file = tmp.path().join("branch.jsonl");
    fs::write(
        &tape_file,
        format!(
            "{}\n",
            json!({ "id": "sess-c:turn-1.b2", "kind": "turn.done", "input": { "turn": 1 } })
        ),
    )
    .unwrap();
    for bad_status in ["error", "denied", "preempted"] {
        record_actor_turn_checkpoint(
            &store,
            "cold",
            &TurnCheckpoint {
                status: Some(bad_status.into()),
                turn: Some(1),
                session_id: Some("sess-c".into()),
                tape_path: Some(tape_file.to_string_lossy().into_owned()),
                ..TurnCheckpoint::default()
            },
        )
        .unwrap();
        assert!(actor_get(&store, "cold").unwrap().unwrap().meta.get(META_LAST_COMMITTED_TURN_ID).is_none());
    }
    record_actor_turn_checkpoint(
        &store,
        "cold",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-c".into()),
            tape_path: Some(tape_file.to_string_lossy().into_owned()),
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    assert_eq!(
        actor_get(&store, "cold").unwrap().unwrap().meta[META_LAST_COMMITTED_TURN_ID],
        json!("sess-c:turn-1.b2")
    );

    // max_forks = 0 -> Disabled.
    upsert_standing_trunk(&store, "off", "disabled", Some("t1"), Some("s:turn-1"), None, &[]);
    let w_off = emit_wake(&store, "off", json!({ "node_id": "t2" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:off", &w_off, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::Disabled)
    );

    // Nested fork suppression.
    upsert_standing_trunk(
        &store,
        "triage-f-nest",
        "triage",
        Some("t1"),
        Some("s:turn-1"),
        None,
        &["fork_of:triage"],
    );
    let w_nest = emit_wake(&store, "triage-f-nest", json!({ "node_id": "t2" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:triage-f-nest", &w_nest, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::NestedFork)
    );

    // Custom non-imp command without supports_fork -> graceful fallback (never executed).
    upsert_standing_trunk(&store, "ext0", "ext_no_fork", Some("t1"), Some("s:turn-1"), None, &[]);
    let w_ext0 = emit_wake(&store, "ext0", json!({ "node_id": "t2" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:ext0", &w_ext0, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::CustomCommandUnsupported)
    );
    assert!(!custom_gate.join("started-t2").exists());

    // Custom non-imp command WITH supports_fork = true -> receives --custom --fork <turn_id>.
    upsert_standing_trunk(&store, "ext1", "ext_fork", Some("t1"), Some("s:turn-9"), None, &[]);
    let w_ext1 = emit_wake(&store, "ext1", json!({ "node_id": "t5" }));
    let d_ext1 =
        rf.route_wake(&store, &h.spawn, "agent:ext1", &w_ext1, None, store.now_ms()).await.unwrap();
    let WakeForkDecision::Forked { fork_principal: ext_fp, .. } = d_ext1 else {
        panic!("expected opt-in custom fork, got {d_ext1:?}");
    };
    wait_until("custom fork retired", Duration::from_secs(5), || {
        custom_gate.join("started-t5").exists()
            && actor_get(&store, &ext_fp).ok().flatten().is_some_and(|a| is_fork_actor_retired(&a))
    })
    .await;
    let custom_argv = read_recorded_argv(&custom_gate, "t5");
    assert_eq!(custom_argv, vec!["--custom", "--fork", "s:turn-9"]);
    let custom_prompt =
        String::from_utf8(read_recorded_prompt(&custom_gate, "t5")).expect("valid UTF-8 IMP_PROMPT");
    assert!(custom_prompt.starts_with(FORK_WAKE_PREFIX), "prompt={custom_prompt}");
    assert!(custom_prompt.contains("t5"), "prompt={custom_prompt}");

    // Audit noise, recovery, urgent, multi-thread coalesced, and max_forks overflow.
    upsert_standing_trunk(&store, "triage", "triage", Some("t1"), Some("s:turn-2"), None, &[]);
    let w_audit = emit_wake(&store, "triage", json!({ "node_id": "audit-1" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_audit, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::AuditNoise)
    );
    let w_rec = emit_wake(&store, "triage", json!({ "node_id": "t2", PAYLOAD_FORK_RECOVERY: true }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_rec, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::Recovery)
    );
    let w_urg = emit_wake(&store, "triage", json!({ "node_id": "t2", "urgent": true }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_urg, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::Urgent)
    );
    let w_multi = emit_wake(
        &store,
        "triage",
        json!({ "items": [{ "node_id": "t2" }, { "node_id": "t3" }] }),
    );
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_multi, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::MultiThreadCoalesced)
    );

    // Fill max_forks = 1 on t2; t3 overflows to trunk.
    let w2 = emit_wake(&store, "triage", json!({ "node_id": "t2" }));
    let d2 = rf.route_wake(&store, &h.spawn, "agent:triage", &w2, None, store.now_ms()).await.unwrap();
    assert!(matches!(d2, WakeForkDecision::Forked { .. }));
    let w3 = emit_wake(&store, "triage", json!({ "node_id": "t3" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:triage", &w3, None, store.now_ms()).await.unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::MaxForksReached)
    );
    fs::write(gate.join("release"), "ok").unwrap();
    wait_until("t2 fork done", Duration::from_secs(5), || {
        rf.active_forks_for("triage").is_empty()
    })
    .await;

    // SpawnLimits.max_children = 1 bounds forks even when max_forks = 4, without error-receipt spam.
    let store2 = new_store();
    for id in ["t1", "t2", "t3"] {
        put_post(&store2, id, &alice, id, &[]);
    }
    upsert_standing_trunk(&store2, "triage", "triage", Some("t1"), Some("s:turn-1"), None, &[]);
    let gate2 = tmp.path().join("gate2");
    let bin2 = write_gated_fake_imp(&tmp.path().join("bin2"), &gate2, true, 0);
    let h2 = build_harness(
        store2.clone(),
        "triage",
        bin2,
        tmp.path().join("state2"),
        RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(4)),
        1,
    );
    let a = emit_wake(&store2, "triage", json!({ "node_id": "t2" }));
    let b = emit_wake(&store2, "triage", json!({ "node_id": "t3" }));
    assert!(matches!(
        h2.bridge.role_fork().route_wake(&store2, &h2.spawn, "agent:triage", &a, None, store2.now_ms()).await.unwrap(),
        WakeForkDecision::Forked { .. }
    ));
    let db = h2
        .bridge
        .role_fork()
        .route_wake(&store2, &h2.spawn, "agent:triage", &b, None, store2.now_ms())
        .await
        .unwrap();
    assert!(matches!(db, WakeForkDecision::DeliverToTrunk(ForkSkipReason::SpawnFailed(_))), "db={db:?}");
    assert!(
        list_fork_receipts(&store2, "triage", false).unwrap().is_empty(),
        "capacity-limit fallback must not emit a SpawnFailed error receipt"
    );
    fs::write(gate2.join("release"), "ok").unwrap();
    wait_until("h2 fork done", Duration::from_secs(5), || {
        h2.bridge.role_fork().active_forks_for("triage").is_empty()
    })
    .await;
}

#[tokio::test]
async fn passive_tail_receipt_folding_cap_16_and_failed_fork_immediate_recovery() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    for id in ["t1", "t-clean", "t-crash", "t-acted-crash", "t-turn-err", "t-abort", "t-spawn-err"] {
        put_post(&store, id, &alice, &format!("body {id}"), &[]);
    }
    upsert_standing_trunk(&store, "triage", "triage", Some("t1"), Some("sess-0:turn-4"), None, &[]);

    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(4));
    let h = build_harness(store.clone(), "triage", bin, tmp.path().join("state"), cfg, 8);
    let rf = h.bridge.role_fork();

    // 1. Clean fork with reply + task + session_id/trace_id + huge summary -> compact passive receipt.
    let w_clean = emit_wake(&store, "triage", json!({ "node_id": "t-clean" }));
    let WakeForkDecision::Forked { fork_principal: fp_clean, .. } =
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_clean, None, store.now_ms()).await.unwrap()
    else {
        panic!("expected clean fork");
    };
    wait_until("clean fork started", Duration::from_secs(5), || {
        gate.join("started-t-clean").exists()
    })
    .await;
    let fork_caller = Caller::new(&fp_clean);
    put_post(&store, "reply-z", &fork_caller, "answered", &[]);
    store
        .commit_as(
            &fork_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-a".into()),
                tags: vec!["task".into(), "status:todo".into()],
                owner: format!("agent:{fp_clean}"),
                body: json!({ "title": "follow up" }),
            }],
        )
        .unwrap();
    let long_summary = format!("Replied and filed task-a.\n{}", "x".repeat(600));
    actor_patch_meta(
        &store,
        &fork_caller,
        &fp_clean,
        vec![
            (META_SESSION_ID.into(), Some(json!("sess-clean-1"))),
            (META_TRACE_ID.into(), Some(json!("trace-clean-1"))),
            (META_LAST_TURN_STATUS.into(), Some(json!("completed"))),
            (META_LAST_TURN_SUMMARY.into(), Some(json!(long_summary))),
        ],
        None,
    )
    .unwrap();
    fs::write(gate.join("release-t-clean"), "ok").unwrap();
    wait_until("clean receipt persisted", Duration::from_secs(5), || {
        store.node_get(&fork_receipt_id("triage", &fp_clean)).ok().flatten().is_some()
    })
    .await;
    let rnode = store.node_get(&fork_receipt_id("triage", &fp_clean)).unwrap().unwrap();
    assert!(rnode.has_tag("state"));
    assert!(rnode.has_tag(TAG_FORK_RECEIPT));
    assert!(rnode.has_tag(TAG_FORK_RECEIPT_UNCONSUMED));
    let rec: ForkReceipt = serde_json::from_value(rnode.body).unwrap();
    assert_eq!(rec.status, ForkReceiptStatus::Completed);
    assert!(rec.handled);
    assert!(!rec.consumed);
    assert_eq!(rec.session_id.as_deref(), Some("sess-clean-1"));
    assert_eq!(rec.trace_id.as_deref(), Some("trace-clean-1"));
    assert_eq!(rec.forked_from_turn_id, "sess-0:turn-4");
    assert!(rec.touched_nodes.contains(&"reply-z".to_string()));
    assert_eq!(rec.touched_tasks, vec!["task-a".to_string()]);
    assert!(rec.summary.chars().count() <= MAX_RECEIPT_SUMMARY_CHARS);
    assert!(!rec.summary.contains('\n'));
    assert!(drain_queue(&h.sink).is_empty(), "0 idle wakes on clean fork");

    // 2. Crashed fork before acting -> immediate recovery wake + error receipt + Store mirror dedup.
    fs::write(gate.join("exit-t-crash"), "17").unwrap();
    let w_crash = emit_wake(&store, "triage", json!({ "node_id": "t-crash", "note": "keep-me" }));
    let WakeForkDecision::Forked { fork_principal: fp_crash, .. } =
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_crash, None, store.now_ms()).await.unwrap()
    else {
        panic!("expected crash fork");
    };
    let seq_before_crash = store.head_seq().unwrap();
    fs::write(gate.join("release-t-crash"), "ok").unwrap();
    wait_until("recovery wake pushed", Duration::from_secs(5), || {
        h.sink.has_pending(|ev| ev.payload.get(PAYLOAD_FORK_RECOVERY).and_then(Value::as_bool) == Some(true))
    })
    .await;
    let evs = drain_queue(&h.sink);
    assert_eq!(evs.len(), 1, "evs={evs:?}");
    assert_eq!(evs[0].payload["source"], json!(FORK_RECOVERY_SOURCE));
    assert_eq!(evs[0].payload["error_receipt_id"], json!(fork_receipt_id("triage", &fp_crash)));
    assert_eq!(evs[0].payload["payload"]["note"], json!("keep-me"));
    let dispatch_id = evs[0].payload[PAYLOAD_FORK_DISPATCH_ID].as_str().unwrap().to_string();
    let crash_rec: ForkReceipt = serde_json::from_value(
        store.node_get(&fork_receipt_id("triage", &fp_crash)).unwrap().unwrap().body,
    )
    .unwrap();
    assert_eq!(crash_rec.status, ForkReceiptStatus::Failed);
    assert_eq!(crash_rec.exit_code, Some(17));
    assert!(!crash_rec.handled);
    assert!(crash_rec.consumed);
    assert_eq!(crash_rec.delivered_via.as_deref(), Some("recovery"));

    // Mirrored durable Store wake.deliver exists and is deduplicated by relay_wake_deliver.
    wait_until("durable recovery mirror emitted", Duration::from_secs(5), || {
        store
            .events_since(seq_before_crash, Some(50))
            .unwrap()
            .iter()
            .any(|e| e.payload.get(PAYLOAD_FORK_DISPATCH_ID).and_then(Value::as_str) == Some(&dispatch_id))
    })
    .await;
    let mirror = store
        .events_since(seq_before_crash, Some(50))
        .unwrap()
        .into_iter()
        .find(|e| e.payload.get(PAYLOAD_FORK_DISPATCH_ID).and_then(Value::as_str) == Some(&dispatch_id))
        .unwrap();
    assert!(!h.bridge.relay_wake_deliver(&mirror).await.unwrap());

    // 3. Crashed fork AFTER replying -> handled=true, NO recovery double-reply, passive Failed receipt.
    fs::write(gate.join("exit-t-acted-crash"), "1").unwrap();
    let w_ac = emit_wake(&store, "triage", json!({ "node_id": "t-acted-crash" }));
    let WakeForkDecision::Forked { fork_principal: fp_ac, .. } =
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_ac, None, store.now_ms()).await.unwrap()
    else {
        panic!("expected acted-crash fork");
    };
    wait_until("acted-crash started", Duration::from_secs(5), || {
        gate.join("started-t-acted-crash").exists()
    })
    .await;
    put_post(&store, "reply-before-crash", &Caller::new(&fp_ac), "already replied", &[]);
    fs::write(gate.join("release-t-acted-crash"), "ok").unwrap();
    wait_until("acted-crash receipt", Duration::from_secs(5), || {
        store.node_get(&fork_receipt_id("triage", &fp_ac)).ok().flatten().is_some()
    })
    .await;
    let ac_rec: ForkReceipt =
        serde_json::from_value(store.node_get(&fork_receipt_id("triage", &fp_ac)).unwrap().unwrap().body)
            .unwrap();
    assert_eq!(ac_rec.status, ForkReceiptStatus::Failed);
    assert!(ac_rec.handled);
    assert!(!ac_rec.consumed);
    assert!(drain_queue(&h.sink).is_empty(), "must not double-reply after fork already acted");

    // 4. Exit 0 after turn.error without acting -> Failed + immediate recovery.
    let w_te = emit_wake(&store, "triage", json!({ "node_id": "t-turn-err" }));
    let WakeForkDecision::Forked { fork_principal: fp_te, .. } =
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_te, None, store.now_ms()).await.unwrap()
    else {
        panic!("expected turn-err fork");
    };
    wait_until("turn-err started", Duration::from_secs(5), || {
        gate.join("started-t-turn-err").exists()
    })
    .await;
    actor_patch_meta(
        &store,
        &Caller::new(&fp_te),
        &fp_te,
        vec![(META_LAST_TURN_STATUS.into(), Some(json!("error")))],
        None,
    )
    .unwrap();
    fs::write(gate.join("release-t-turn-err"), "ok").unwrap();
    wait_until("turn-err recovery", Duration::from_secs(5), || {
        h.sink.has_pending(|ev| ev.payload.get("error_receipt_id") == Some(&json!(fork_receipt_id("triage", &fp_te))))
    })
    .await;
    drain_queue(&h.sink);

    // 5. Aborted fork (tool_stop) without acting -> Aborted + immediate recovery.
    let w_ab = emit_wake(&store, "triage", json!({ "node_id": "t-abort" }));
    let WakeForkDecision::Forked { fork_principal: fp_ab, .. } =
        rf.route_wake(&store, &h.spawn, "agent:triage", &w_ab, None, store.now_ms()).await.unwrap()
    else {
        panic!("expected abort fork");
    };
    wait_until("abort fork started", Duration::from_secs(5), || {
        gate.join("started-t-abort").exists()
    })
    .await;
    h.spawn
        .tool_stop(AgentStopArgs {
            principal: fp_ab.clone(),
            delete: None,
            reason: Some("test_abort".into()),
        })
        .await
        .unwrap();
    wait_until("abort recovery", Duration::from_secs(5), || {
        h.sink.has_pending(|ev| ev.payload.get("error_receipt_id") == Some(&json!(fork_receipt_id("triage", &fp_ab))))
    })
    .await;
    let ab_rec: ForkReceipt =
        serde_json::from_value(store.node_get(&fork_receipt_id("triage", &fp_ab)).unwrap().unwrap().body)
            .unwrap();
    assert_eq!(ab_rec.status, ForkReceiptStatus::Aborted);
    drain_queue(&h.sink);

    // 6. Spawn failure (missing binary) -> DeliverToTrunk(SpawnFailed) + durable SpawnFailed receipt.
    let store_bad = new_store();
    put_post(&store_bad, "t1", &alice, "t1", &[]);
    put_post(&store_bad, "t-spawn-err", &alice, "t-spawn-err", &[]);
    upsert_standing_trunk(&store_bad, "triage", "triage", Some("t1"), Some("s:turn-1"), None, &[]);
    let h_bad = build_harness(
        store_bad.clone(),
        "triage",
        tmp.path().join("does-not-exist-imp"),
        tmp.path().join("state-bad"),
        RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(2)),
        4,
    );
    let w_se = emit_wake(&store_bad, "triage", json!({ "node_id": "t-spawn-err" }));
    let d_se = h_bad
        .bridge
        .role_fork()
        .route_wake(&store_bad, &h_bad.spawn, "agent:triage", &w_se, None, store_bad.now_ms())
        .await
        .unwrap();
    assert!(matches!(d_se, WakeForkDecision::DeliverToTrunk(ForkSkipReason::SpawnFailed(_))));
    let bad_recs = list_fork_receipts(&store_bad, "triage", true).unwrap();
    assert_eq!(bad_recs.len(), 1);
    assert_eq!(bad_recs[0].status, ForkReceiptStatus::SpawnFailed);

    // 7. Bounded cap of 16 latest unconsumed receipts; older 4 stay deferred & queryable in Store.
    let store_cap = new_store();
    let caller = Caller::new("triage");
    for i in 0..20 {
        let r = make_sample_receipt("triage", i, 1_000 + i as i64);
        persist_fork_receipt(&store_cap, &caller, &r, true).unwrap();
    }
    let batch =
        consume_pending_tail_receipts(&store_cap, &caller, "triage", DEFAULT_MAX_TAIL_RECEIPTS)
            .unwrap();
    assert_eq!(batch.receipts.len(), 16);
    assert_eq!(batch.older_deferred, 4);
    assert_eq!(batch.receipts.first().unwrap().origin_thread, "t-4");
    assert_eq!(batch.receipts.last().unwrap().origin_thread, "t-19");
    let msg = format_tail_receipts_message(&batch);
    assert!(msg.starts_with(FORK_RECEIPT_PREFIX));
    assert!(msg.contains("trace-fork-19"));
    assert!(msg.contains("4"));

    let deferred_nodes = store_cap
        .node_query(NodeQuery {
            tags: vec![TAG_FORK_RECEIPT_DEFERRED.into()],
            ..NodeQuery::default()
        })
        .unwrap();
    let consumed_nodes = store_cap
        .node_query(NodeQuery {
            tags: vec![TAG_FORK_RECEIPT_CONSUMED.into()],
            ..NodeQuery::default()
        })
        .unwrap();
    assert_eq!(deferred_nodes.len(), 4);
    assert_eq!(consumed_nodes.len(), 16);
    assert_eq!(list_fork_receipts(&store_cap, "triage", false).unwrap().len(), 20);
    let second =
        consume_pending_tail_receipts(&store_cap, &caller, "triage", DEFAULT_MAX_TAIL_RECEIPTS)
            .unwrap();
    assert!(second.receipts.is_empty() && second.older_deferred == 0);
}

#[tokio::test]
async fn byte_identical_kv_cache_prefix_across_tape_fork_and_tail_receipt_merge() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("store.db");
    let xdg_home = tmp.path().join("xdg");
    let imp_state_dir = xdg_home.join("impromptu");
    fs::create_dir_all(&imp_state_dir).unwrap();

    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            r#"
[store]
path = "{}"
watch = true

[swarm.pools.triage]
lifecycle = "standing"
max_forks = 3
"#,
            db_path.display()
        ),
    );

    let store = open_store_path(&db_path).expect("open sqlite store");
    configure_swarm_store(&store);
    upsert_standing_trunk(&store, "triage", "triage", None, None, None, &[]);

    let build_agent_ctx = |principal: &str,
                           model: Arc<RecordingModel>,
                           bm: &BranchMode,
                           session: &str,
                           trace: &str|
     -> (Context, PathBuf, bool) {
        let mut ctx = Context::with_model(model);
        Turn::default().register(&mut ctx);
        ctx.set_system_prompt("Static triage system prompt.".to_string());
        ctx.set_trusted("trace_id", json!(trace));

        let wired = wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                cfg_path: Some(&cfg_path),
                principal: Some(principal),
                role: Some("triage"),
                force_keep_alive_watch: false,
                ..StoreWiringOpts::default()
            },
        )
        .expect("wire store");

        // Apply BranchMode and attach Tape BEFORE ActorBridge so in-proc Tape (priority i32::MAX)
        // runs ahead of actor_bridge.fork_tail (matching oop.tape at i32::MAX - 1 in production).
        bm.apply(&mut ctx);
        let (tape_path, tape) = bm.tape_run(&imp_state_dir, session).into_tape().expect("into_tape");
        let mut ts = ctx.turn_state();
        ts.plugin_state.insert(
            "tape".into(),
            json!({
                "session_id": session,
                "path": tape_path.to_string_lossy().into_owned(),
            }),
        );
        ctx.set_turn_state(ts);
        tape.attach(&mut ctx);

        let spawn = Spawn::new(SpawnConfig {
            self_principal: principal.to_string(),
            default_scheme: PROC_SCHEME.into(),
            state_dir: Some(tmp.path().join(format!("spawn-{principal}"))),
            ..SpawnConfig::default()
        });
        let bridge = ActorBridge::new(ActorBridgeConfig {
            store: store.clone(),
            extra_stores: Vec::new(),
            spawn: spawn.handle(),
            default_model: None,
            config_path: Some(cfg_path.clone()),
            store_socket: None,
            store_secret: None,
            auth_scope: None,
            human_sink: None,
            poll_control_events: false,
        });
        spawn.register(&mut ctx).unwrap();
        bridge.register(&mut ctx).unwrap();
        (ctx, tape_path, wired.watcher_bg)
    };

    // (0) Run trunk through 2 turns (k = 2).
    let (trunk_model, trunk_calls) =
        RecordingModel::new(["trunk reply 1", "trunk reply 2"]);
    let (mut trunk_ctx, trunk_tape_path, trunk_watcher_bg) = build_agent_ctx(
        "triage",
        trunk_model,
        &BranchMode::Fresh,
        "sess-trunk",
        "trace-trunk-1",
    );
    assert!(trunk_watcher_bg, "standing trunk keeps watcher_bg = true");
    let trunk_sys = trunk_ctx.system_prompt();
    assert_eq!(
        trunk_sys.matches(REPLY_BOUNDARY_PROMPT).count(),
        1,
        "REPLY_BOUNDARY_PROMPT appended once"
    );

    trunk_ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({ "source": "u", "text": "turn 1 prompt" })));
        sink.push(Event::new("external", json!({ "source": "u", "text": "turn 2 prompt" })));
        sink.push(Event::new("shutdown", Value::Null));
    });
    trunk_ctx.run().await.expect("trunk run");

    let trunk_tape_bytes_before = fs::read(&trunk_tape_path).expect("read trunk tape");
    let trunk_actor = actor_get(&store, "triage").unwrap().unwrap();
    let committed_turn_id = trunk_actor
        .meta
        .get(META_LAST_COMMITTED_TURN_ID)
        .and_then(Value::as_str)
        .expect("committed turn id recorded by actor_bridge.fork_tail")
        .to_string();
    assert_eq!(committed_turn_id, "sess-trunk:turn-2");

    let trunk_call_2 = trunk_calls.lock().unwrap().last().cloned().expect("trunk call 2");
    let trunk_tools_bytes = serde_json::to_vec(&trunk_call_2.tools).unwrap();
    // Committed `system + turns[0..k]` from trunk's TurnState (plugins/turn's `stamp_wire_messages`
    // appends a transient `now: <UTC>` line strictly to the trailing `user` message on the wire
    // without persisting it into TurnState/Tape, so prior wire messages match `..len - 1` and the
    // full committed `0..k` matches `trunk_committed_msgs` byte-for-byte).
    let trunk_committed_msgs = trunk_ctx.turn_state().messages;
    let trunk_committed_len = trunk_committed_msgs.len();
    let trunk_committed_bytes = serde_json::to_vec(trunk_committed_msgs.as_slice()).unwrap();
    let trunk_prior_wire_len = trunk_call_2.messages.len().saturating_sub(1);
    let trunk_prior_wire_bytes =
        serde_json::to_vec(&trunk_call_2.messages[..trunk_prior_wire_len]).unwrap();

    // Register a fork actor with `fork_of:triage` and verify its watcher is disabled even though
    // config.toml has `[store].watch = true`.
    actor_upsert(
        &store,
        &Caller::human("admin").unwrap(),
        ActorUpsertReq {
            id: Some("triage-f-0001".into()),
            tags: vec!["ephemeral".into(), "fork_of:triage".into(), "role:triage".into()],
            meta: Some(json!({
                "ephemeral": true,
                META_FORK_OF: "triage",
                META_FORK_ORIGIN_THREAD: "t2",
            })),
            ..ActorUpsertReq::default()
        },
    )
    .unwrap();

    // Re-wiring a context that already contains REPLY_BOUNDARY_PROMPT must not duplicate it.
    {
        let mut dedup_ctx = Context::default();
        dedup_ctx.set_system_prompt(trunk_sys.clone());
        wire_store_agent_lifecycle(
            &mut dedup_ctx,
            StoreWiringOpts {
                cfg_path: Some(&cfg_path),
                principal: Some("triage-f-0001"),
                role: Some("triage"),
                ..StoreWiringOpts::default()
            },
        )
        .expect("wire dedup ctx");
        assert_eq!(
            dedup_ctx.system_prompt().matches(REPLY_BOUNDARY_PROMPT).count(),
            1,
            "REPLY_BOUNDARY_PROMPT must never be duplicated"
        );
    }

    // (a) Fork at turn k+1 via real BranchMode::resolve(..., fork = Some("<tape_path>@<turn_id>"))
    // (the direct-open spec emitted by `resolve_fork_target` when the trunk tape exists on disk),
    // and also confirm bare `<turn_id>` resolves cleanly.
    let _bare_bm = BranchMode::resolve(&imp_state_dir, None, Some(&committed_turn_id))
        .expect("resolve bare fork turn id");
    let direct_fork_spec = format!("{}@{committed_turn_id}", trunk_tape_path.display());
    let fork_bm = BranchMode::resolve(&imp_state_dir, None, Some(&direct_fork_spec))
        .expect("resolve direct path@turn_id fork target");
    let (fork_model, fork_calls) = RecordingModel::new(["fork reply on t2"]);
    let (mut fork_ctx, fork_tape_path, fork_watcher_bg) = build_agent_ctx(
        "triage-f-0001",
        fork_model,
        &fork_bm,
        "sess-fork-1",
        "trace-fork-1",
    );
    assert!(!fork_watcher_bg, "fork actor must disable background StoreWatcher");
    assert_ne!(fork_tape_path, trunk_tape_path, "fork must write to isolated tape file");
    assert_eq!(
        fork_ctx.system_prompt().as_bytes(),
        trunk_sys.as_bytes(),
        "system prompt must be byte-identical between trunk and fork"
    );

    let wake_a = emit_wake(&store, "triage", json!({ "z": 1, "a": { "d": 4, "b": 2 }, "node_id": "t2" }));
    let mut wake_b = wake_a.clone();
    wake_b.payload = json!({ "node_id": "t2", "a": { "b": 2, "d": 4 }, "z": 1, "target": "agent:triage" });
    let prompt_a = format_fork_wake_prompt(&wake_a, "t2", Some("t2"), "triage", "triage-f-0001", &committed_turn_id);
    let prompt_b = format_fork_wake_prompt(&wake_b, "t2", Some("t2"), "triage", "triage-f-0001", &committed_turn_id);
    assert_eq!(prompt_a.as_bytes(), prompt_b.as_bytes(), "fork wake prompt must be byte-deterministic");
    assert_eq!(
        serde_json::to_vec(&canonicalize_json(&wake_a.payload)).unwrap(),
        serde_json::to_vec(&canonicalize_json(&wake_b.payload)).unwrap()
    );

    fork_ctx.source(move |sink, _| {
        let p = prompt_a.clone();
        async move {
            sink.push(Event::new("external", json!({ "source": "cli", "text": p })));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    fork_ctx.run().await.expect("fork run");

    // Trunk's tape file is 100% untouched byte-for-byte!
    assert_eq!(
        fs::read(&trunk_tape_path).unwrap(),
        trunk_tape_bytes_before,
        "fork must never mutate trunk's tape file"
    );
    let fork_call = fork_calls.lock().unwrap().first().cloned().expect("fork model call");
    assert_eq!(
        serde_json::to_vec(&fork_call.tools).unwrap(),
        trunk_tools_bytes,
        "tools schema must be byte-identical between trunk and fork"
    );
    assert!(fork_call.messages.len() > trunk_committed_len);
    assert_eq!(
        serde_json::to_vec(&fork_call.messages[..trunk_prior_wire_len]).unwrap(),
        trunk_prior_wire_bytes,
        "prior wire messages before trailing transient now: stamp must match byte-for-byte"
    );
    assert_eq!(
        serde_json::to_vec(&fork_call.messages[..trunk_committed_len]).unwrap(),
        trunk_committed_bytes,
        "system + committed turns[0..k] must be byte-identical between trunk and fork"
    );
    let fork_last = serde_json::to_string(fork_call.messages.last().unwrap()).unwrap();
    assert!(fork_last.contains(FORK_WAKE_PREFIX), "dynamic fork context strictly at tail");

    // (b) Persist a compact ForkReceipt and resume trunk for turn k+1 (and k+2).
    let receipt = make_sample_receipt("triage", 1, store.now_ms());
    persist_fork_receipt(&store, &Caller::new("triage"), &receipt, true).unwrap();

    let resume_bm = BranchMode::resolve(&imp_state_dir, Some(&committed_turn_id), None)
        .expect("resume trunk");
    let (trunk2_model, trunk2_calls) =
        RecordingModel::new(["trunk reply 3", "trunk reply 4"]);
    let (mut trunk2_ctx, _resumed_path, _) = build_agent_ctx(
        "triage",
        trunk2_model,
        &resume_bm,
        "sess-trunk",
        "trace-trunk-2",
    );
    assert_eq!(trunk2_ctx.system_prompt().as_bytes(), trunk_sys.as_bytes());
    trunk2_ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({ "source": "u", "text": "turn 3 prompt" })));
        sink.push(Event::new("external", json!({ "source": "u", "text": "turn 4 prompt" })));
        sink.push(Event::new("shutdown", Value::Null));
    });
    trunk2_ctx.run().await.expect("trunk resume run");

    let calls2 = trunk2_calls.lock().unwrap().clone();
    assert_eq!(calls2.len(), 2);
    let call3 = &calls2[0];
    assert_eq!(serde_json::to_vec(&call3.tools).unwrap(), trunk_tools_bytes);
    assert_eq!(
        serde_json::to_vec(&call3.messages[..trunk_committed_len]).unwrap(),
        trunk_committed_bytes,
        "trunk prefix 0..k must be byte-identical after tail receipt merge"
    );
    assert_eq!(
        serde_json::to_vec(&call3.messages[..trunk_committed_len]).unwrap(),
        serde_json::to_vec(&fork_call.messages[..trunk_committed_len]).unwrap(),
        "wire prefix 0..k must be byte-identical between fork k+1 and trunk k+1"
    );
    let tail_json = serde_json::to_string(&call3.messages[trunk_committed_len..]).unwrap();
    assert!(tail_json.contains(FORK_RECEIPT_PREFIX), "receipt folded at tail: {tail_json}");
    assert!(tail_json.contains("trace-fork-1"));
    assert!(tail_json.contains("sess-fork-1"));
    assert!(tail_json.contains("sess-trunk:turn-2"));

    // Turn 4 keeps turn 3's committed prefix (including the folded receipt!) byte-identical
    // and does NOT re-inject the receipt.
    let call4 = &calls2[1];
    let call3_prior_len = call3.messages.len().saturating_sub(1);
    assert_eq!(
        serde_json::to_vec(&call4.messages[..call3_prior_len]).unwrap(),
        serde_json::to_vec(&call3.messages[..call3_prior_len]).unwrap()
    );
    let call4_new = serde_json::to_string(&call4.messages[call3.messages.len()..]).unwrap();
    assert!(!call4_new.contains(FORK_RECEIPT_PREFIX), "consumed receipt must not repeat");
    assert!(list_fork_receipts(&store, "triage", true).unwrap().is_empty());
}

struct GatedFirstTurnModel {
    calls: Arc<Mutex<Vec<CapturedCall>>>,
    first_entered: Arc<tokio::sync::Notify>,
    release_first: Arc<tokio::sync::Notify>,
    count: Mutex<usize>,
}

#[async_trait]
impl Model for GatedFirstTurnModel {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        _on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let idx = {
            let mut c = self.count.lock().unwrap();
            let cur = *c;
            *c += 1;
            cur
        };
        self.calls.lock().unwrap().push(CapturedCall {
            messages: messages.to_vec(),
            tools: tools.to_vec(),
        });
        if idx == 0 {
            self.first_entered.notify_waiters();
            self.release_first.notified().await;
            reply_text("done t1")
        } else {
            reply_text(&format!("done turn {idx}"))
        }
    }
}

#[tokio::test]
async fn fork_aware_store_watcher_suppresses_forked_wake_and_folds_receipt_on_next_wake() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("watch.db");
    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            r#"
[store]
path = "{}"
watch = true

[swarm.pools.triage]
lifecycle = "standing"
max_forks = 2
"#,
            db_path.display()
        ),
    );
    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);
    let alice = Caller::human("alice").unwrap();
    for id in ["t1", "t2", "t3"] {
        put_post(&store, id, &alice, &format!("watcher msg {id}"), &[]);
    }
    upsert_standing_trunk(&store, "triage", "triage", None, Some("sess-w:turn-1"), None, &[]);

    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);

    let calls = Arc::new(Mutex::new(Vec::new()));
    let first_entered = Arc::new(tokio::sync::Notify::new());
    let release_first = Arc::new(tokio::sync::Notify::new());
    let model = Arc::new(GatedFirstTurnModel {
        calls: Arc::clone(&calls),
        first_entered: Arc::clone(&first_entered),
        release_first: Arc::clone(&release_first),
        count: Mutex::new(0),
    });

    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let wired = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("triage"),
            role: Some("triage"),
            force_keep_alive_watch: true,
            ..StoreWiringOpts::default()
        },
    )
    .expect("wire store");
    assert!(wired.watcher_bg);

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "triage".into(),
        persistent: true,
        default_scheme: PROC_SCHEME.into(),
        imp_binary: bin,
        state_dir: Some(tmp.path().join("state")),
        stop_grace: Duration::from_millis(250),
        config_path: Some(cfg_path.clone()),
        ..SpawnConfig::default()
    });
    let spawn_h = spawn.handle();
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store: store.clone(),
        extra_stores: Vec::new(),
        spawn: spawn_h.clone(),
        default_model: None,
        config_path: Some(cfg_path.clone()),
        store_socket: None,
        store_secret: None,
        auth_scope: None,
        human_sink: None,
        poll_control_events: false,
    });
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let stop_notify = Arc::new(tokio::sync::Notify::new());
    let stop_c = Arc::clone(&stop_notify);
    ctx.source(move |sink, _| {
        let stop_c = Arc::clone(&stop_c);
        async move {
            sink.push(Event::new(
                "external",
                json!({ "source": "u", "text": "handle t1", "thread_id": "t1", "node_id": "t1" }),
            ));
            stop_c.notified().await;
            sink.push(Event::new("shutdown", Value::Null));
        }
    });

    let entered_fut = first_entered.notified();
    let runner = tokio::spawn(async move { ctx.run().await });
    tokio::time::timeout(Duration::from_secs(5), entered_fut)
        .await
        .expect("trunk entered turn 1");

    // Emit wake.deliver on distinct thread t2 while trunk is mid-turn on t1.
    // The fork-aware StoreWatcher intercepts it, spawns a fork, and suppresses trunk delivery.
    emit_wake(&store, "triage", json!({ "node_id": "t2", "thread_id": "t2", "marker": "FORK_ONLY_T2" }));
    wait_until("watcher spawned t2 fork", Duration::from_secs(5), || {
        gate.join("started-t2").exists()
    })
    .await;

    // Release trunk turn 1 AND release the t2 fork -> trunk must NOT run a turn for t2 or its receipt.
    release_first.notify_waiters();
    fs::write(gate.join("release-t2"), "ok").unwrap();
    wait_until("t2 fork receipt persisted", Duration::from_secs(5), || {
        list_fork_receipts(&store, "triage", true).map(|v| v.len()).unwrap_or(0) == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "trunk must stay idle (no duplicate t2 turn, no idle receipt wake)"
    );

    // Emit wake.deliver on t3 while trunk is idle -> delivered directly to trunk with t2's receipt at tail!
    emit_wake(&store, "triage", json!({ "node_id": "t3", "thread_id": "t3", "marker": "IDLE_T3" }));
    wait_until("trunk woke for t3", Duration::from_secs(5), || {
        calls.lock().unwrap().len() >= 2
    })
    .await;
    let recorded = calls.lock().unwrap().clone();
    let call2_json = serde_json::to_string(&recorded[1].messages).unwrap();
    assert!(call2_json.contains("IDLE_T3"), "call2={call2_json}");
    assert!(call2_json.contains(FORK_RECEIPT_PREFIX), "t2 receipt folded on t3: {call2_json}");
    assert!(!call2_json.contains("FORK_ONLY_T2"), "t2 wake must not have leaked to trunk");

    stop_notify.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), runner)
        .await
        .expect("runner stopped")
        .unwrap()
        .expect("ctx.run ok");
}

#[tokio::test]
async fn registered_imp_trunk_forks_natively_and_custom_cmd_guards_and_imp_prompt() {
    let tmp = TempDir::new().unwrap();
    let alice = Caller::human("alice").unwrap();
    let store = new_store();
    for id in ["t1", "t2", "t3", "t4", "t5", "t6", "t7"] {
        put_post(&store, id, &alice, &format!("msg {id}"), &[]);
    }

    let gate = tmp.path().join("gate-native");
    let bin = write_gated_fake_imp(&tmp.path().join("bin-native"), &gate, false, 0);
    let custom_gate = tmp.path().join("gate-custom");
    let custom_bin = write_gated_fake_imp(&tmp.path().join("bin-custom"), &custom_gate, false, 0);

    let cfg = RoleForkConfig::default()
        .with_role("triage", RoleForkPolicy::with_max_forks(3))
        .with_role(
            "ext_fork",
            RoleForkPolicy {
                max_forks: 2,
                command: Some(vec![custom_bin.to_string_lossy().into_owned(), "--ext".into()]),
                supports_fork: true,
                ..RoleForkPolicy::default()
            },
        );
    // Default production posture: supports_fork = false on `triage`, allow_custom_cmd = false.
    let h = build_harness_with_custom_cmd(
        store.clone(),
        "triage",
        bin.clone(),
        tmp.path().join("state-native"),
        cfg.clone(),
        8,
        false,
    );
    let rf = h.bridge.role_fork();

    let current_exe = std::env::current_exe().unwrap().display().to_string();
    for (principal, cmd, args, thread) in [
        (
            "triage",
            bin.display().to_string(),
            vec!["--principal".into(), "triage".into(), "--role".into(), "triage".into(), "run".into(), "--keep-alive".into()],
            "t2",
        ),
        (
            "triage-exe",
            current_exe,
            vec!["--principal".into(), "triage-exe".into()],
            "t3",
        ),
        (
            "triage-rel",
            "/opt/other-release/imp".to_string(),
            vec!["--principal".into(), "triage-rel".into(), "run".into(), "--keep-alive".into()],
            "t4",
        ),
    ] {
        register_agent_spec(
            &store,
            principal,
            Some("triage"),
            &StoreAgentSpec {
                model: Some("native-model".into()),
                command: Some(cmd),
                args,
                cwd: Some(tmp.path().to_path_buf()),
            },
            Some("native-model"),
        )
        .expect("register_agent_spec");
        actor_patch_meta(
            &store,
            &Caller::new(principal),
            principal,
            vec![
                (META_ACTIVE_TURN.into(), Some(json!(true))),
                (META_ACTIVE_THREAD.into(), Some(json!("t1"))),
                (META_ACTIVE_NODE.into(), Some(json!("t1"))),
                (META_LAST_COMMITTED_TURN_ID.into(), Some(json!("sess-reg:turn-2"))),
            ],
            None,
        )
        .unwrap();
        let wake = emit_wake(&store, principal, json!({ "node_id": thread }));
        let canon = format!("agent:{principal}");
        let dec = rf.route_wake(&store, &h.spawn, &canon, &wake, None, store.now_ms()).await.unwrap();
        let WakeForkDecision::Forked { fork_principal, .. } = dec else {
            panic!("expected native fork for registered trunk {principal}, got {dec:?}");
        };
        wait_until("registered native fork retired", Duration::from_secs(5), || {
            gate.join(format!("started-{thread}")).exists()
                && actor_get(&store, &fork_principal)
                    .ok()
                    .flatten()
                    .is_some_and(|a| is_fork_actor_retired(&a))
        })
        .await;
        let argv = read_recorded_argv(&gate, thread);
        assert_eq!(flag_value(&argv, "--principal"), Some(fork_principal.as_str()), "argv={argv:?}");
        assert_eq!(flag_value(&argv, "--role"), Some("triage"), "argv={argv:?}");
        assert_eq!(flag_value(&argv, "--model"), Some("native-model"), "argv={argv:?}");
        assert_eq!(flag_value(&argv, "--fork"), Some("sess-reg:turn-2"), "argv={argv:?}");
        assert!(argv.iter().any(|a| a == "run"), "native argv must include `run`: {argv:?}");
        assert!(
            flag_value(&argv, "-p").is_some_and(|p| p.starts_with(FORK_WAKE_PREFIX)),
            "native argv must include `-p`: {argv:?}"
        );
        assert!(
            read_recorded_prompt(&gate, thread).is_empty(),
            "native fork must not receive IMP_PROMPT"
        );
    }

    // Non-host spec["command"] without native imp args stays classified as custom.
    register_agent_spec(
        &store,
        "ext-spec",
        Some("triage"),
        &StoreAgentSpec {
            model: None,
            command: Some("/usr/bin/non-imp-bot".into()),
            args: vec!["--mode".into(), "fast".into()],
            cwd: Some(tmp.path().to_path_buf()),
        },
        None,
    )
    .unwrap();
    actor_patch_meta(
        &store,
        &Caller::new("ext-spec"),
        "ext-spec",
        vec![
            (META_ACTIVE_TURN.into(), Some(json!(true))),
            (META_ACTIVE_THREAD.into(), Some(json!("t1"))),
            (META_LAST_COMMITTED_TURN_ID.into(), Some(json!("sess-ext:turn-1"))),
        ],
        None,
    )
    .unwrap();
    let w_ext_spec = emit_wake(&store, "ext-spec", json!({ "node_id": "t5" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:ext-spec", &w_ext_spec, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::CustomCommandUnsupported)
    );

    // Opt-in custom command with allow_custom_cmd = false degrades cleanly (0 SpawnFailed receipts).
    upsert_standing_trunk(&store, "ext-opt", "ext_fork", Some("t1"), Some("s:turn-1"), None, &[]);
    let w_denied = emit_wake(&store, "ext-opt", json!({ "node_id": "t6" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:ext-opt", &w_denied, None, store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::CustomCommandUnsupported)
    );
    assert!(
        list_fork_receipts(&store, "ext-opt", false).unwrap().is_empty(),
        "disabled allow_custom_cmd must not persist spurious SpawnFailed receipts"
    );
    assert!(!custom_gate.join("started-t6").exists());

    // Opt-in custom command with allow_custom_cmd = true receives bounded valid UTF-8 IMP_PROMPT.
    let h_allow = build_harness_with_custom_cmd(
        store.clone(),
        "ext-opt",
        bin,
        tmp.path().join("state-custom"),
        cfg,
        8,
        true,
    );
    let huge_utf8 = "é".repeat(40_000); // 80,000 bytes of 2-byte UTF-8 scalars
    let w_huge = emit_wake(&store, "ext-opt", json!({ "node_id": "t7", "body": huge_utf8 }));
    let dec_huge = h_allow
        .bridge
        .role_fork()
        .route_wake(&store, &h_allow.spawn, "agent:ext-opt", &w_huge, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: fp_huge, .. } = dec_huge else {
        panic!("expected custom fork with allow_custom_cmd=true, got {dec_huge:?}");
    };
    wait_until("huge custom fork retired", Duration::from_secs(5), || {
        custom_gate.join("started-t7").exists()
            && actor_get(&store, &fp_huge).ok().flatten().is_some_and(|a| is_fork_actor_retired(&a))
    })
    .await;
    let prompt_bytes = read_recorded_prompt(&custom_gate, "t7");
    assert!(prompt_bytes.len() <= 65_536, "IMP_PROMPT exceeded 64 KiB: {}", prompt_bytes.len());
    assert!(prompt_bytes.len() >= 65_535, "expected near-cap truncation: {}", prompt_bytes.len());
    let prompt_str = std::str::from_utf8(&prompt_bytes).expect("IMP_PROMPT must stay valid UTF-8");
    assert!(prompt_str.starts_with(FORK_WAKE_PREFIX));
}

#[test]
fn protected_writes_blocks_fork_receipt_spoofing_and_malformed_drain_dos() {
    let store = in_memory_store().with_protected_writes(ProtectedWrites::default());
    configure_swarm_store(&store);
    let trunk = Caller::new("triage");
    let worker = Caller::new("worker");

    let expected_id = fork_receipt_id("triage", "triage-f-0001");
    assert_eq!(expected_id, "state:agent:triage:fork-receipt:triage-f-0001");

    // persist_fork_receipt rejects IDs outside the trunk's protected state namespace.
    let mut bad_id_rec = make_sample_receipt("triage", 1, 1_000);
    bad_id_rec.id = "fork-receipt:triage-f-0001".into();
    assert!(persist_fork_receipt(&store, &trunk, &bad_id_rec, true).is_err());

    let receipt_tags = vec![
        "state".to_string(),
        TAG_FORK_RECEIPT.to_string(),
        fork_trunk_tag("triage"),
        TAG_FORK_RECEIPT_UNCONSUMED.to_string(),
    ];

    // Direct write into `state:agent:triage:fork-receipt:*` by a scoped non-trunk caller is denied.
    let evil = make_sample_receipt("triage", 99, 99_999);
    for owner in ["agent:worker", "agent:triage"] {
        let err = store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some(evil.id.clone()),
                    tags: receipt_tags.clone(),
                    owner: owner.to_string(),
                    body: serde_json::to_value(&evil).unwrap(),
                }],
            )
            .expect_err("foreign write into trunk state namespace must fail");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "got {err:?}");
    }

    // Worker injects 20 spoofed valid-looking receipts + 1 malformed `{}` node outside trunk's
    // state namespace carrying the exact receipt tags (attempting injection, cap eviction, & DoS).
    for i in 0..20 {
        let mut spoof = make_sample_receipt("triage", 100 + i, 50_000 + i as i64);
        spoof.id = format!("fork-receipt:spoof-{i}");
        spoof.summary = "INJECTED_PROMPT_PAYLOAD".into();
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some(spoof.id.clone()),
                    tags: receipt_tags.clone(),
                    owner: "agent:worker".into(),
                    body: serde_json::to_value(&spoof).unwrap(),
                }],
            )
            .expect("worker write to unprotected id succeeds");
    }
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("state:agent:worker:fork-receipt:malformed".into()),
                tags: receipt_tags.clone(),
                owner: "agent:worker".into(),
                body: json!({}),
            }],
        )
        .unwrap();

    // Even corrupt/mismatched/out-of-namespace nodes owned by trunk itself are skipped cleanly.
    let mut wrong_trunk = make_sample_receipt("triage", 200, 60_000);
    wrong_trunk.trunk = "agent:other".into();
    let mut wrong_id = make_sample_receipt("triage", 201, 60_001);
    wrong_id.id = "state:agent:triage:fork-receipt:other-id".into();
    let mut legacy = make_sample_receipt("triage", 202, 60_002);
    legacy.id = "fork-receipt:legacy".into();
    store
        .commit_as(
            &trunk,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("state:agent:triage:fork-receipt:corrupt".into()),
                    tags: receipt_tags.clone(),
                    owner: "agent:triage".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some(fork_receipt_id("triage", "triage-f-0200")),
                    tags: receipt_tags.clone(),
                    owner: "agent:triage".into(),
                    body: serde_json::to_value(&wrong_trunk).unwrap(),
                },
                CommitOp::PutNode {
                    id: Some(fork_receipt_id("triage", "triage-f-0201")),
                    tags: receipt_tags.clone(),
                    owner: "agent:triage".into(),
                    body: serde_json::to_value(&wrong_id).unwrap(),
                },
                CommitOp::PutNode {
                    id: Some(legacy.id.clone()),
                    tags: receipt_tags,
                    owner: "agent:triage".into(),
                    body: serde_json::to_value(&legacy).unwrap(),
                },
            ],
        )
        .unwrap();

    // Two legitimate receipts (older timestamps than the 20 spoofed entries).
    let r1 = make_sample_receipt("triage", 1, 1_000);
    let r2 = make_sample_receipt("triage", 2, 2_000);
    persist_fork_receipt(&store, &trunk, &r1, true).unwrap();
    persist_fork_receipt(&store, &trunk, &r2, true).unwrap();

    let listed = list_fork_receipts(&store, "triage", true).expect("resilient list");
    assert_eq!(
        listed.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec![r1.id.as_str(), r2.id.as_str()]
    );
    let batch = consume_pending_tail_receipts(&store, &trunk, "triage", DEFAULT_MAX_TAIL_RECEIPTS)
        .expect("drain must not fail on spoofed or corrupt nodes");
    assert_eq!(batch.older_deferred, 0, "spoofed nodes must not evict real receipts");
    assert_eq!(
        batch.receipts.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec![r1.id.as_str(), r2.id.as_str()]
    );
    let msg = format_tail_receipts_message(&batch);
    assert!(!msg.contains("INJECTED_PROMPT_PAYLOAD"));
    assert!(store
        .node_get("fork-receipt:spoof-0")
        .unwrap()
        .unwrap()
        .has_tag(TAG_FORK_RECEIPT_UNCONSUMED));

    // P2.2: retire_fork_actor CAS fallback removes both agent- and store-sourced `status:starting`.
    for (id, store_sourced) in [("lead-f-early-a", false), ("lead-f-early-s", true)] {
        let fork_caller = Caller::new(id);
        let mut tags = vec!["ephemeral".into(), "fork_of:lead".into()];
        if !store_sourced {
            tags.push("status:starting".into());
        }
        actor_upsert(
            &store,
            &fork_caller,
            ActorUpsertReq {
                id: Some(id.into()),
                tags,
                meta: Some(json!({ "ephemeral": true, META_FORK_OF: "lead" })),
                ..ActorUpsertReq::default()
            },
        )
        .unwrap();
        let mut store_tags = vec!["role:lead".into()];
        if store_sourced {
            store_tags.push("status:starting".into());
        }
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::AddTags {
                    id: format!("agent:{id}"),
                    tags: store_tags,
                    actor: "store".into(),
                }],
            )
            .unwrap();
        assert!(retire_fork_actor(&store, Some(&fork_caller), id, Some("early_exit")).unwrap());
        let retired = actor_get(&store, id).unwrap().unwrap();
        assert!(is_fork_actor_retired(&retired), "retired={retired:?}");
        assert!(
            !retired.tags.iter().any(|t| t == "status:starting"),
            "status:starting must be cleared on {id}: {:?}",
            retired.tags
        );
    }
}

#[tokio::test]
async fn coalesced_and_items_only_turn_start_blocks_same_thread_double_fork() {
    let tmp = TempDir::new().unwrap();
    let alice = Caller::human("alice").unwrap();
    let store = new_store();
    for id in ["t1", "t2", "t3", "t4"] {
        put_post(&store, id, &alice, &format!("root {id}"), &[]);
    }
    let t2_reply = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            node_id: Some("t2".into()),
            body: "reply on t2".into(),
            ..ReplyReq::default()
        },
    )
    .unwrap();
    // Store `meta.active_thread` only records `t1` (single-valued), matching real `AttentionCap`.
    upsert_standing_trunk(&store, "triage", "triage", Some("t1"), Some("sess-c:turn-1"), None, &[]);

    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, false, 0);
    let cfg = RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(3));
    let mut h = build_harness(store.clone(), "triage", bin, tmp.path().join("state"), cfg, 8);
    let q = EventQueue::default();
    let stop = CancellationToken::new();

    // Coalesced [t1, t2_reply] wake inside `[store ...] <json>`.
    let coalesced = json!({
        "node_id": "t1",
        "items": [
            { "node_id": "t1" },
            { "post_id": t2_reply.message.id },
        ]
    });
    h.ctx
        .dispatch_event(
            Event::new(
                "turn.start",
                json!({
                    "turn": 2,
                    "user_input": format!("[store wake.deliver #1] {coalesced}"),
                }),
            ),
            1,
            &q,
            &stop,
        )
        .await
        .expect("dispatch turn.start");

    let rf = h.bridge.role_fork().clone();
    for (label, payload) in [
        ("t1", json!({ "node_id": "t1" })),
        ("t2", json!({ "node_id": "t2" })),
        ("t2_reply", json!({ "post_id": t2_reply.message.id })),
    ] {
        let w = emit_wake(&store, "triage", payload);
        assert_eq!(
            rf.route_wake(&store, &h.spawn, "agent:triage", &w, Some(true), store.now_ms())
                .await
                .unwrap(),
            WakeForkDecision::DeliverToTrunk(ForkSkipReason::SameThreadAsTrunk),
            "expected SameThreadAsTrunk for {label}"
        );
    }

    // Distinct thread `t3` still forks while trunk handles coalesced [t1, t2].
    let w3 = emit_wake(&store, "triage", json!({ "node_id": "t3" }));
    let d3 = rf
        .route_wake(&store, &h.spawn, "agent:triage", &w3, Some(true), store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: fp3, .. } = d3 else {
        panic!("expected t3 to fork, got {d3:?}");
    };
    wait_until("t3 fork retired", Duration::from_secs(5), || {
        actor_get(&store, &fp3).ok().flatten().is_some_and(|a| is_fork_actor_retired(&a))
    })
    .await;

    // End turn -> clears `local_active_threads`; next turn is items-only `message_id: t4` with
    // trailing `now:` stamp and cleared `meta.active_thread`.
    h.ctx
        .dispatch_event(
            Event::new("turn.done", json!({ "turn": 2, "status": "completed" })),
            2,
            &q,
            &stop,
        )
        .await
        .expect("dispatch turn.done");
    actor_patch_meta(
        &store,
        &Caller::new("triage"),
        "triage",
        vec![(META_ACTIVE_THREAD.into(), None), (META_ACTIVE_NODE.into(), None)],
        None,
    )
    .unwrap();
    h.ctx
        .dispatch_event(
            Event::new(
                "turn.start",
                json!({
                    "turn": 3,
                    "user_input": "[store:main wake.deliver #2] {\"items\":[{\"message_id\":\"t4\"}]}\nnow: 2026-12-20T17:00:00Z",
                }),
            ),
            3,
            &q,
            &stop,
        )
        .await
        .expect("dispatch turn.start 2");

    let w4 = emit_wake(&store, "triage", json!({ "message_id": "t4" }));
    assert_eq!(
        rf.route_wake(&store, &h.spawn, "agent:triage", &w4, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::SameThreadAsTrunk)
    );
    let w2_after = emit_wake(&store, "triage", json!({ "node_id": "t2" }));
    let d2_after = rf
        .route_wake(&store, &h.spawn, "agent:triage", &w2_after, Some(true), store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: fp2, .. } = d2_after else {
        panic!("expected t2 to fork after prior coalesced turn ended, got {d2_after:?}");
    };
    wait_until("t2 fork retired", Duration::from_secs(5), || {
        actor_get(&store, &fp2).ok().flatten().is_some_and(|a| is_fork_actor_retired(&a))
    })
    .await;
}

#[test]
fn large_tape_turn_done_doubling_scan_and_verified_only_checkpoint() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    upsert_standing_trunk(&store, "triage", "triage", None, None, None, &[]);
    upsert_standing_trunk(&store, "cold", "triage", None, None, None, &[]);

    let tape_path = tmp.path().join("xdg/impromptu/trajectories/2026-12-20/sess-big.jsonl");
    fs::create_dir_all(tape_path.parent().unwrap()).unwrap();
    let missing_path = tmp.path().join("xdg/impromptu/trajectories/2026-12-20/missing.jsonl");

    // Cold trunk with missing tape_path must remain cold (no synthetic `{sid}:turn-1`).
    record_actor_turn_checkpoint(
        &store,
        "cold",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-cold".into()),
            tape_path: Some(missing_path.to_string_lossy().into_owned()),
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    assert!(actor_get(&store, "cold")
        .unwrap()
        .unwrap()
        .meta
        .get(META_LAST_COMMITTED_TURN_ID)
        .is_none());

    // >200 KiB `turn.done` record with `.b2` branch suffix (exceeds initial 64 KiB window).
    let padding = "x".repeat(200 * 1024);
    let earlier = json!({ "id": "sess-big:turn-1", "kind": "turn.done", "input": { "turn": 1 } });
    let big_done = json!({
        "id": "sess-big:turn-1.b2",
        "kind": "turn.done",
        "input": { "turn": 1 },
        "plugin_state": { "knowledge": padding },
    });
    fs::write(&tape_path, format!("{earlier}\n{big_done}\n")).unwrap();

    record_actor_turn_checkpoint(
        &store,
        "triage",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-big".into()),
            tape_path: Some(tape_path.to_string_lossy().into_owned()),
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    let a1 = actor_get(&store, "triage").unwrap().unwrap();
    assert_eq!(a1.meta[META_LAST_COMMITTED_TURN_ID], json!("sess-big:turn-1.b2"));
    assert_eq!(
        a1.meta[META_LAST_COMMITTED_TAPE_PATH],
        json!(tape_path.to_string_lossy().into_owned())
    );

    // Unflushed turn 2 on existing file AND missing/pruned file for turn 3 must preserve the last
    // verified checkpoint instead of overwriting it with `{sid}:turn-{turn}`.
    for (turn, path) in [(2, &tape_path), (3, &missing_path)] {
        record_actor_turn_checkpoint(
            &store,
            "triage",
            &TurnCheckpoint {
                status: Some("completed".into()),
                turn: Some(turn),
                session_id: Some("sess-big".into()),
                tape_path: Some(path.to_string_lossy().into_owned()),
                ..TurnCheckpoint::default()
            },
        )
        .unwrap();
        let cur = actor_get(&store, "triage").unwrap().unwrap();
        assert_eq!(cur.meta[META_LAST_COMMITTED_TURN_ID], json!("sess-big:turn-1.b2"));
        assert_eq!(
            cur.meta[META_LAST_COMMITTED_TAPE_PATH],
            json!(tape_path.to_string_lossy().into_owned())
        );
    }

    // When `tape_path` is None, session_id-only `{sid}:turn-{turn}` fallback still applies.
    record_actor_turn_checkpoint(
        &store,
        "cold",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(4),
            session_id: Some("sess-mem".into()),
            tape_path: None,
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    assert_eq!(
        actor_get(&store, "cold").unwrap().unwrap().meta[META_LAST_COMMITTED_TURN_ID],
        json!("sess-mem:turn-4")
    );
}

#[tokio::test]
async fn claims_edge_isolation_and_correlated_scope_mutual_exclusion() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    store.install_hook_plugin(&WakeRouter::default()).unwrap();
    let alice = Caller::human("alice").unwrap();
    let triage_caller = Caller::agent("triage").unwrap();

    // Create task-42 on thread t-42, a lock node lock-task-42, and a linked review node review-42.
    put_post(&store, "t1", &alice, "unrelated thread", &[]);
    put_post(&store, "t-42", &alice, "task thread", &[]);
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-42".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Fix fork overlap",
                    "thread_id": "t-42",
                    "status": "approved",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("review-42".into()),
                tags: vec!["review".into()],
                body: json!({ "task_id": "task-42" }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    store
        .edge_put_kind(&alice, "review-42", &Handle::Node("task-42".into()), EDGE_KIND_APPROVES)
        .unwrap();

    // Configure standing trunk + RoleFork harness.
    upsert_standing_trunk(&store, "triage", "triage", Some("lock-task-42"), Some("sess-t:turn-3"), None, &[]);
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(3));
    let h = build_harness(store.clone(), "triage", bin, tmp.path().join("state"), cfg, 8);

    // 1. Claims edge isolation: adding & deleting `claims` edge + mutating `lock-task-42`
    //    must NOT match `Handle::Agent("triage")` or emit `wake.dispatch` / `wake.deliver`.
    let seq_before = store.events_since(0, None).unwrap().last().map(|e| e.seq).unwrap_or(0);
    store
        .node_put(
            &triage_caller,
            NodePutReq {
                id: Some("lock-task-42".into()),
                tags: vec!["lock".into()],
                body: json!({ "task_id": "task-42", "holder": "agent:triage" }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    store
        .edge_put_kind(
            &triage_caller,
            "agent:triage",
            &Handle::Node("lock-task-42".into()),
            EDGE_KIND_CLAIMS,
        )
        .unwrap();
    store
        .edge_delete_kind(
            &triage_caller,
            "agent:triage",
            &Handle::Node("lock-task-42".into()),
            EDGE_KIND_CLAIMS,
        )
        .unwrap();

    let handles = [Handle::Agent("triage".into())];
    let claim_events = store.events_since(seq_before, None).unwrap();
    for ev in &claim_events {
        assert!(
            !store.event_matches_handles(ev, &handles),
            "claims/lock event {ev:?} must NOT match agent:triage handle"
        );
        assert!(
            ev.kind != EVENT_WAKE_DELIVER && ev.kind != "wake.dispatch",
            "claims/lock mutation must NOT emit wake event: {ev:?}"
        );
    }

    // 2. Trunk is active on `lock-task-42` (correlated to `task-42` / `t-42`).
    //    A `task_approved` wake for `task-42` MUST route to trunk (SameThreadAsTrunk), NOT fork!
    let w_approved_while_trunk_on_lock = emit_wake(
        &store,
        "triage",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": EVENT_TASK_APPROVED,
        }),
    );
    let d_lock_overlap = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_approved_while_trunk_on_lock, None, store.now_ms())
        .await
        .unwrap();
    assert_eq!(
        d_lock_overlap,
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::SameThreadAsTrunk)
    );

    // 3. Move trunk onto unrelated `t1`: an internal `task_approved` wake stays on the trunk
    //    (`InternalWake`), while a concurrent human wake on `task-42` / `t-42` spawns fork F1.
    upsert_standing_trunk(&store, "triage", "triage", Some("t1"), Some("sess-t:turn-4"), None, &[]);
    let w_internal_approved = emit_wake(
        &store,
        "triage",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": EVENT_TASK_APPROVED,
        }),
    );
    let d_internal = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_internal_approved, None, store.now_ms())
        .await
        .unwrap();
    assert_eq!(d_internal, WakeForkDecision::DeliverToTrunk(ForkSkipReason::InternalWake));
    let w_spawn = emit_wake(
        &store,
        "triage",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": "human_post",
            "actor": "human:alice",
        }),
    );
    let d_spawn = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_spawn, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, .. } = d_spawn else {
        panic!("expected Forked, got {d_spawn:?}");
    };
    wait_until("f1 started", Duration::from_secs(5), || gate.join("started-t-42").exists()).await;

    // 4. While F1 is active, correlated wakes for `t-42`, `review-42`, `lock-task-42`, and a
    //    coalesced multi-thread wake `[t-42, t-99]` MUST ALL queue on F1 (no sibling fork).
    for (label, payload) in [
        ("thread root t-42", json!({ "node_id": "t-42" })),
        ("linked review-42", json!({ "node_id": "review-42" })),
        ("lock node lock-task-42", json!({ "node_id": "lock-task-42" })),
        (
            "coalesced multi-thread [t-42, t-99]",
            json!({
                "node_id": "t-99",
                "reason": "coalesced",
                "items": [
                    { "node_id": "t-42", "thread_id": "t-42" },
                    { "node_id": "t-99", "thread_id": "t-99" },
                ],
            }),
        ),
    ] {
        let w = emit_wake(&store, "triage", payload);
        let d = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:triage", &w, None, store.now_ms())
            .await
            .unwrap();
        assert!(
            matches!(d, WakeForkDecision::QueuedOnFork { ref fork_principal, .. } if fork_principal == &f1),
            "{label} must queue on active fork {f1}, got {d:?}"
        );
    }
    assert_eq!(h.bridge.role_fork().active_fork_count("triage", &h.spawn), 1);

    fs::write(gate.join("release"), "ok").unwrap();
    wait_until("f1 exits", Duration::from_secs(5), || {
        h.bridge.role_fork().active_fork_count("triage", &h.spawn) == 0
    })
    .await;
}

#[tokio::test]
async fn completed_task_fork_absorbs_redundant_lifecycle_wakes_and_preserves_round2_reopen() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    put_post(&store, "t1", &alice, "trunk thread", &[]);
    put_post(&store, "t-42", &alice, "task thread", &[]);
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-42".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Ship fix",
                    "thread_id": "t-42",
                    "status": "approved",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();

    upsert_standing_trunk(
        &store,
        "coordinator",
        "coordinator",
        Some("t1"),
        Some("sess-t:turn-2"),
        None,
        &[],
    );
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("coordinator", RoleForkPolicy::with_max_forks(2));
    let h = build_harness(store.clone(), "coordinator", bin, tmp.path().join("state"), cfg, 8);

    // 1. Spawn fork F1 for a concurrent human request on `task-42` (F1 will close `task-42` done).
    let w_approved = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": "human_post",
            "actor": "human:alice",
        }),
    );
    let d_spawn = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:coordinator", &w_approved, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, .. } = d_spawn else {
        panic!("expected Forked, got {d_spawn:?}");
    };
    wait_until("f1 started", Duration::from_secs(5), || gate.join("started-t-42").exists()).await;

    // 2. While F1 is running, queue 3 redundant task-lifecycle wakes + 1 genuine human reply.
    let human_reply = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            node_id: Some("t-42".into()),
            body: "please also double check metrics".into(),
            ..ReplyReq::default()
        },
    )
    .unwrap();
    let w_sub_done = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": "subscription",
            "event_kind": "node.put",
        }),
    );
    let w_promoted = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": EVENT_TASK_PROMOTED,
        }),
    );
    let w_dup_approved = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": EVENT_TASK_APPROVED,
        }),
    );
    let w_human = emit_wake(
        &store,
        "coordinator",
        json!({
            "node_id": human_reply.message.id,
            "thread_id": "t-42",
            "reason": "mention",
            "event_kind": "node.put",
        }),
    );
    for w in [&w_sub_done, &w_promoted, &w_dup_approved, &w_human] {
        let d = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", w, None, store.now_ms())
            .await
            .unwrap();
        assert!(
            matches!(d, WakeForkDecision::QueuedOnFork { ref fork_principal, .. } if fork_principal == &f1),
            "expected QueuedOnFork on {f1}, got {d:?}"
        );
    }

    // 3. F1 marks `task-42` done and exits cleanly.
    store
        .node_put(
            &Caller::agent(&f1).unwrap(),
            NodePutReq {
                id: Some("task-42".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Ship fix",
                    "thread_id": "t-42",
                    "status": "done",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    fs::write(gate.join("release"), "ok").unwrap();

    // Only the genuine human reply drains to trunk; the 3 task-lifecycle wakes are absorbed.
    let mut delivered = Vec::new();
    wait_until("f1 completes and drains human followup", Duration::from_secs(5), || {
        delivered.extend(drain_queue(&h.sink));
        h.bridge.role_fork().active_fork_count("coordinator", &h.spawn) == 0
            && !delivered.is_empty()
    })
    .await;
    tokio::task::yield_now().await;
    delivered.extend(drain_queue(&h.sink));
    assert_eq!(delivered.len(), 1, "expected only 1 human followup, got {delivered:?}");
    assert_eq!(delivered[0].payload[PAYLOAD_FORK_FOLLOWUP], json!(true));
    assert_eq!(delivered[0].payload["node_id"], json!(human_reply.message.id));

    // 4. Late post-completion `subscription` (`status:done`), `task_promoted`, and duplicate
    //    `task_approved` MUST be suppressed (`AlreadyHandledByFork`), even if trunk is idle!
    for (label, reason) in [
        ("late subscription done", "subscription"),
        ("late task_promoted", EVENT_TASK_PROMOTED),
        ("late duplicate task_approved", EVENT_TASK_APPROVED),
    ] {
        let w_late = emit_system_wake(
            &store,
            "coordinator",
            json!({
                "node_id": "task-42",
                "thread_id": "t-42",
                "reason": reason,
            }),
        );
        let d_late = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", &w_late, Some(false), store.now_ms())
            .await
            .unwrap();
        assert_eq!(
            d_late,
            WakeForkDecision::AlreadyHandledByFork {
                fork_principal: f1.clone(),
                origin_thread: "t-42".into(),
            },
            "{label} must be suppressed as AlreadyHandledByFork"
        );
    }

    // 5. New human reply on `t-42` MUST NOT be suppressed!
    let human_reply_2 = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            node_id: Some("t-42".into()),
            body: "one more human question".into(),
            ..ReplyReq::default()
        },
    )
    .unwrap();
    let w_human_2 = emit_wake(
        &store,
        "coordinator",
        json!({
            "node_id": human_reply_2.message.id,
            "thread_id": "t-42",
            "reason": "mention",
        }),
    );
    let d_human_2 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:coordinator", &w_human_2, Some(false), store.now_ms())
        .await
        .unwrap();
    assert_eq!(
        d_human_2,
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle),
        "new human message must NOT be suppressed"
    );

    // 6. Round-2 reopen: `task-42` moves back to `in_progress` -> `approved` -> new `task_approved`
    //    (with source_seq > task_done_seq). Must NOT be suppressed!
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-42".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({
                    "title": "Ship fix",
                    "thread_id": "t-42",
                    "status": "in_progress",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-42".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Ship fix",
                    "thread_id": "t-42",
                    "status": "approved",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    let w_round2 = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": EVENT_TASK_APPROVED,
        }),
    );
    let d_round2 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:coordinator", &w_round2, Some(false), store.now_ms())
        .await
        .unwrap();
    assert_eq!(
        d_round2,
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle),
        "round-2 reopened task_approved must NOT be suppressed"
    );
}

#[tokio::test]
async fn failed_fork_recovery_never_absorbs_queued_task_lifecycle_wakes() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    put_post(&store, "t1", &alice, "trunk thread", &[]);
    put_post(&store, "t-43", &alice, "task thread", &[]);
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-43".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Crash test",
                    "thread_id": "t-43",
                    "status": "approved",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();

    upsert_standing_trunk(&store, "triage", "triage", Some("t1"), Some("sess-t:turn-2"), None, &[]);
    let gate = tmp.path().join("gate");
    // Unacted crash: exit_code=1 with no posts/tool actions.
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 1);
    let cfg = RoleForkConfig::default().with_role("triage", RoleForkPolicy::with_max_forks(3));
    let h = build_harness(store.clone(), "triage", bin, tmp.path().join("state"), cfg, 8);

    let w_approved = emit_system_wake(
        &store,
        "triage",
        json!({
            "node_id": "task-43",
            "thread_id": "t-43",
            "reason": "human_post",
            "actor": "human:alice",
        }),
    );
    let d_spawn = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_approved, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, .. } = d_spawn else {
        panic!("expected Forked, got {d_spawn:?}");
    };
    wait_until("f1 started", Duration::from_secs(5), || gate.join("started-t-43").exists()).await;

    let w_sub_done = emit_system_wake(
        &store,
        "triage",
        json!({
            "node_id": "task-43",
            "thread_id": "t-43",
            "reason": "subscription",
        }),
    );
    let d_q = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_sub_done, None, store.now_ms())
        .await
        .unwrap();
    assert!(matches!(d_q, WakeForkDecision::QueuedOnFork { .. }));

    // Even if task-43 moved to done externally, crashing fork must NOT absorb wakes.
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-43".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Crash test",
                    "thread_id": "t-43",
                    "status": "done",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    fs::write(gate.join("release"), "ok").unwrap();

    let mut delivered = Vec::new();
    wait_until("recovery + queued followup delivered", Duration::from_secs(5), || {
        delivered.extend(drain_queue(&h.sink));
        delivered.len() >= 2
    })
    .await;
    assert_eq!(delivered.len(), 2, "expected recovery + queued wakeup, got {delivered:?}");
    assert_eq!(delivered[0].payload[PAYLOAD_FORK_RECOVERY], json!(true));
    assert_eq!(delivered[0].payload["source"], json!(FORK_RECOVERY_SOURCE));
    assert_eq!(delivered[1].payload[PAYLOAD_FORK_FOLLOWUP], json!(true));

    // Subsequent task_approved after crash must NOT be suppressed (`AlreadyHandledByFork`).
    let w_retry = emit_system_wake(
        &store,
        "triage",
        json!({
            "node_id": "task-43",
            "thread_id": "t-43",
            "reason": EVENT_TASK_APPROVED,
        }),
    );
    let d_retry = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:triage", &w_retry, Some(false), store.now_ms())
        .await
        .unwrap();
    assert_eq!(
        d_retry,
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle),
        "failed fork {f1} must NOT suppress subsequent wakes"
    );
}

#[tokio::test]
async fn non_terminal_fork_never_poisons_first_approval_or_reopen_via_blocked_body_or_scan_cap() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    put_post(&store, "t1", &alice, "trunk thread", &[]);
    for (tid, th) in [("task-50", "t-50"), ("task-51", "t-51"), ("task-52", "t-52"), ("task-53", "t-53")] {
        put_post(&store, th, &alice, "task thread", &[]);
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec![
                        "task".into(),
                        if tid == "task-50" { "status:in_review".into() } else { "status:approved".into() },
                    ],
                    body: json!({
                        "title": format!("Work {tid}"),
                        "thread_id": th,
                        "status": if tid == "task-50" { "in_review" } else { "approved" },
                    }),
                    ..NodePutReq::default()
                },
            )
            .unwrap();
    }

    upsert_standing_trunk(
        &store,
        "coordinator",
        "coordinator",
        Some("t1"),
        Some("sess-t:turn-2"),
        None,
        &[],
    );
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("coordinator", RoleForkPolicy::with_max_forks(2));
    let h = build_harness(store.clone(), "coordinator", bin, tmp.path().join("state"), cfg, 8);

    // Part A: Non-terminal human ping on `task-50` (`status:in_review`) spawns F1.
    let w_ping = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-50",
            "thread_id": "t-50",
            "reason": "mention",
            "actor": "human:alice",
        }),
    );
    let d_f1 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:coordinator", &w_ping, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, .. } = d_f1 else {
        panic!("expected Forked, got {d_f1:?}");
    };
    wait_until("f1 started", Duration::from_secs(5), || gate.join("started-t-50").exists()).await;

    // While F1 is running, reviewer approves `task-50` -> `task_approved` queues on F1.
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-50".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Work task-50",
                    "thread_id": "t-50",
                    "status": "approved",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    let w_app_concurrent = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-50",
            "thread_id": "t-50",
            "reason": EVENT_TASK_APPROVED,
        }),
    );
    let d_q = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:coordinator", &w_app_concurrent, None, store.now_ms())
        .await
        .unwrap();
    assert!(matches!(d_q, WakeForkDecision::QueuedOnFork { ref fork_principal, .. } if fork_principal == &f1));

    // Release F1 (exits cleanly without approving/promoting/completing task-50).
    // The concurrent first `task_approved` MUST survive and drain to trunk!
    fs::write(gate.join("release"), "ok").unwrap();
    let mut delivered = Vec::new();
    wait_until("f1 exits and delivers first task_approved", Duration::from_secs(5), || {
        delivered.extend(drain_queue(&h.sink));
        h.bridge.role_fork().active_fork_count("coordinator", &h.spawn) == 0
            && !delivered.is_empty()
    })
    .await;
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].payload[PAYLOAD_FORK_FOLLOWUP], json!(true));
    assert_eq!(delivered[0].payload["node_id"], json!("task-50"));

    // Post-exit `task_approved` for `task-50` MUST also NOT be suppressed by non-terminal F1.
    let w_app_post = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-50",
            "thread_id": "t-50",
            "reason": EVENT_TASK_APPROVED,
        }),
    );
    let d_post = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:coordinator", &w_app_post, Some(false), store.now_ms())
        .await
        .unwrap();
    assert_eq!(d_post, WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle));

    // Part B: Reopen via `status:blocked`, body-only `"status": "in_progress"`, and scan-cap > 1024.
    for batch in [&[("task-51", "t-51"), ("task-52", "t-52")][..], &[("task-53", "t-53")][..]] {
        fs::remove_file(gate.join("release")).unwrap();
        for &(tid, th) in batch {
            let w = emit_system_wake(
                &store,
                "coordinator",
                json!({
                    "node_id": tid,
                    "thread_id": th,
                    "reason": "human_post",
                    "actor": "human:alice",
                }),
            );
            let d = h
                .bridge
                .role_fork()
                .route_wake(&store, &h.spawn, "agent:coordinator", &w, Some(true), store.now_ms())
                .await
                .unwrap();
            let WakeForkDecision::Forked { fork_principal: fp, .. } = d else {
                panic!("expected fork for {tid}: {d:?}");
            };
            wait_until(&format!("{tid} started"), Duration::from_secs(5), || {
                gate.join(format!("started-{th}")).exists()
            })
            .await;
            // Have the fork close `tid` done so `terminal_handled_tasks` is genuinely populated
            // (ensuring the reopen & scan-cap assertions below are non-vacuous).
            store
                .node_put(
                    &Caller::agent(&fp).unwrap(),
                    NodePutReq {
                        id: Some(tid.into()),
                        tags: vec!["task".into(), "status:done".into()],
                        body: json!({ "title": format!("Work {tid}"), "thread_id": th, "status": "done" }),
                        ..NodePutReq::default()
                    },
                )
                .unwrap();
        }
        fs::write(gate.join("release"), "ok").unwrap();
        wait_until("batch forks exit", Duration::from_secs(5), || {
            h.bridge.role_fork().active_fork_count("coordinator", &h.spawn) == 0
        })
        .await;
    }

    // Sanity check: prior to reopen/scan-cap, a pure lifecycle wake on task-51 IS absorbed.
    let w_51_pre = emit_system_wake(
        &store,
        "coordinator",
        json!({ "node_id": "task-51", "thread_id": "t-51", "reason": EVENT_TASK_APPROVED }),
    );
    assert!(matches!(
        h.bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", &w_51_pre, Some(false), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::AlreadyHandledByFork { .. }
    ));

    // 1) Reopen task-51 via `status:blocked` -> `status:approved`.
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-51".into()),
                tags: vec!["task".into(), "status:blocked".into()],
                body: json!({ "title": "Work task-51", "thread_id": "t-51", "status": "blocked" }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-51".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({ "title": "Work task-51", "thread_id": "t-51", "status": "approved" }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    let w_51 = emit_system_wake(
        &store,
        "coordinator",
        json!({ "node_id": "task-51", "thread_id": "t-51", "reason": EVENT_TASK_APPROVED }),
    );
    assert_eq!(
        h.bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", &w_51, Some(false), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle)
    );

    // 2) Reopen task-52 via body-only `"status": "in_progress"` (no status:* tag) -> `status:approved`.
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-52".into()),
                tags: vec!["task".into()],
                body: json!({ "title": "Work task-52", "thread_id": "t-52", "status": "in_progress" }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-52".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({ "title": "Work task-52", "thread_id": "t-52", "status": "approved" }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    let w_52 = emit_system_wake(
        &store,
        "coordinator",
        json!({ "node_id": "task-52", "thread_id": "t-52", "reason": EVENT_TASK_APPROVED }),
    );
    assert_eq!(
        h.bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", &w_52, Some(false), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle)
    );

    // 3) Advance log > 1024 events past task-53's fork so scan truncates -> fail-open (TrunkIdle).
    for i in 0..1030 {
        store.emit_event(&alice, "trace.noop", "store", Some(json!({ "i": i }))).unwrap();
    }
    let w_53 = emit_system_wake(
        &store,
        "coordinator",
        json!({ "node_id": "task-53", "thread_id": "t-53", "reason": EVENT_TASK_APPROVED }),
    );
    assert_eq!(
        h.bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", &w_53, Some(false), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle)
    );
}

#[tokio::test]
async fn multi_item_wake_never_partially_drops_human_or_unhandled_task() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    put_post(&store, "t1", &alice, "trunk thread", &[]);
    put_post(&store, "t-42", &alice, "handled thread", &[]);
    put_post(&store, "t-99", &alice, "unhandled thread", &[]);
    let human_msg_99 = reply_in_store(
        &store,
        &alice,
        ReplyReq { node_id: Some("t-99".into()), body: "human on t-99".into(), ..ReplyReq::default() },
    )
    .unwrap();
    let human_msg_42 = reply_in_store(
        &store,
        &alice,
        ReplyReq { node_id: Some("t-42".into()), body: "human on t-42".into(), ..ReplyReq::default() },
    )
    .unwrap();
    for (tid, th) in [("task-42", "t-42"), ("task-99", "t-42")] {
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    body: json!({ "title": tid, "thread_id": th, "status": "approved" }),
                    ..NodePutReq::default()
                },
            )
            .unwrap();
    }

    upsert_standing_trunk(
        &store,
        "coordinator",
        "coordinator",
        Some("t1"),
        Some("sess-t:turn-2"),
        None,
        &[],
    );
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("coordinator", RoleForkPolicy::with_max_forks(2));
    let h = build_harness(store.clone(), "coordinator", bin, tmp.path().join("state"), cfg, 8);

    // Spawn F1 on task-42 ONLY (via a concurrent human request; internal lifecycle wakes stay on trunk).
    let w_42 = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": "human_post",
            "actor": "human:alice",
        }),
    );
    let d_f1 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:coordinator", &w_42, None, store.now_ms())
        .await
        .unwrap();
    let WakeForkDecision::Forked { fork_principal: f1, .. } = d_f1 else {
        panic!("expected Forked, got {d_f1:?}");
    };
    wait_until("f1 started", Duration::from_secs(5), || gate.join("started-t-42").exists()).await;

    // While F1 is active, queue two mixed multi-item wakes:
    // (a) [task-42 (handled), human_msg_99 on t-99]
    // (b) [task-42 (handled), task-99 (unhandled, also on t-42)]
    let w_mix_human = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": "subscription",
            "items": [
                { "node_id": "task-42", "thread_id": "t-42", "reason": "subscription" },
                { "node_id": human_msg_99.message.id, "thread_id": "t-99", "reason": "human_post", "actor": "human:alice" },
            ],
        }),
    );
    let w_mix_task = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": EVENT_TASK_APPROVED,
            "items": [
                { "node_id": "task-42", "thread_id": "t-42", "reason": EVENT_TASK_APPROVED },
                { "node_id": "task-99", "thread_id": "t-42", "reason": EVENT_TASK_APPROVED },
            ],
        }),
    );
    for w in [&w_mix_human, &w_mix_task] {
        let d = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", w, None, store.now_ms())
            .await
            .unwrap();
        assert!(matches!(d, WakeForkDecision::QueuedOnFork { ref fork_principal, .. } if fork_principal == &f1));
    }

    // F1 closes `task-42` done (so `task-42` is genuinely in `terminal_handled_tasks`) and exits
    // -> BOTH mixed batches MUST survive and drain to trunk!
    store
        .node_put(
            &Caller::agent(&f1).unwrap(),
            NodePutReq {
                id: Some("task-42".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Work task-42", "thread_id": "t-42", "status": "done" }),
                ..NodePutReq::default()
            },
        )
        .unwrap();
    fs::write(gate.join("release"), "ok").unwrap();
    let mut delivered = Vec::new();
    wait_until("both mixed followups survive", Duration::from_secs(5), || {
        delivered.extend(drain_queue(&h.sink));
        h.bridge.role_fork().active_fork_count("coordinator", &h.spawn) == 0
            && delivered.len() >= 2
    })
    .await;
    assert_eq!(delivered.len(), 2, "expected both mixed batches to survive: {delivered:?}");
    assert_eq!(delivered[0].payload["payload"]["original_wake_seq"], json!(w_mix_human.seq));
    assert_eq!(delivered[1].payload["payload"]["original_wake_seq"], json!(w_mix_task.seq));

    // Post-exit mixed batches sharing `origin_thread = "t-42"` (`multi_thread == false`):
    // Neither `[task-42 (handled), task-99 (unhandled)]` nor `[task-42, human_msg_42]` may be
    // suppressed as `AlreadyHandledByFork`!
    let w_post_mix_task = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": EVENT_TASK_APPROVED,
            "items": [
                { "node_id": "task-42", "thread_id": "t-42", "reason": EVENT_TASK_APPROVED },
                { "node_id": "task-99", "thread_id": "t-42", "reason": EVENT_TASK_APPROVED },
            ],
        }),
    );
    let w_post_mix_human = emit_system_wake(
        &store,
        "coordinator",
        json!({
            "node_id": "task-42",
            "thread_id": "t-42",
            "reason": "subscription",
            "items": [
                { "node_id": "task-42", "thread_id": "t-42", "reason": "subscription" },
                { "node_id": human_msg_42.message.id, "thread_id": "t-42", "reason": "mention", "actor": "human:alice" },
            ],
        }),
    );
    for (label, w) in [("post mix task-99", &w_post_mix_task), ("post mix human_msg_42", &w_post_mix_human)] {
        let d = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:coordinator", w, Some(false), store.now_ms())
            .await
            .unwrap();
        assert_eq!(
            d,
            WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle),
            "{label} must NOT be suppressed as AlreadyHandledByFork"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn prefix_fork_survives_restart_readopts_recovers_dead_fork_and_supports_explicit_stop() {
    use impromptu_swarm::{
        has_fork_inflight, is_live_detached_fork_pid, is_live_non_zombie_pid,
        terminate_detached_fork_pid, META_FORK_CONSUMED_SEQS,
    };

    let tmp = TempDir::new().unwrap();
    let alice = Caller::human("alice").unwrap();
    let store = new_store();
    for id in ["t1", "t2", "t3", "t4"] {
        put_post(&store, id, &alice, &format!("msg {id}"), &[]);
    }
    upsert_standing_trunk(
        &store,
        "coordinator",
        "coordinator",
        Some("t1"),
        Some("sess-t:turn-5"),
        None,
        &[],
    );

    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let state_dir = tmp.path().join("state");
    let cfg =
        RoleForkConfig::default().with_role("coordinator", RoleForkPolicy::with_max_forks(4));
    let h1 = build_harness(
        store.clone(),
        "coordinator",
        bin.clone(),
        state_dir.clone(),
        cfg.clone(),
        8,
    );

    let spawn_fork = |h: &Harness, th: &str, marker: &str| {
        let store = store.clone();
        let h_bridge = h.bridge.clone();
        let h_spawn = h.spawn.clone();
        let th = th.to_string();
        let marker = marker.to_string();
        async move {
            let w = emit_wake(
                &store,
                "coordinator",
                json!({ "node_id": th, "thread_id": th, "marker": marker }),
            );
            let d = h_bridge
                .role_fork()
                .route_wake(&store, &h_spawn, "agent:coordinator", &w, Some(true), store.now_ms())
                .await
                .unwrap();
            let WakeForkDecision::Forked { fork_principal, .. } = d else {
                panic!("expected Forked for {th}, got {d:?}");
            };
            (w, fork_principal)
        }
    };

    let (w_t2, f_live) = spawn_fork(&h1, "t2", "LIVE_T2").await;
    let (w_t3, f_dead) = spawn_fork(&h1, "t3", "DEAD_T3").await;
    let (_w_t4, f_stop) = spawn_fork(&h1, "t4", "STOP_T4").await;

    wait_until("all 3 forks started", Duration::from_secs(5), || {
        gate.join("started-t2").exists()
            && gate.join("started-t3").exists()
            && gate.join("started-t4").exists()
    })
    .await;

    // Queue same-thread follow-ups on both the surviving fork and the soon-to-crash fork.
    let w_t2_fu = emit_wake(
        &store,
        "coordinator",
        json!({ "node_id": "t2", "thread_id": "t2", "marker": "FU_T2_1" }),
    );
    let w_t3_fu = emit_wake(
        &store,
        "coordinator",
        json!({ "node_id": "t3", "thread_id": "t3", "marker": "FU_T3_1" }),
    );
    for (w, expected) in [(&w_t2_fu, &f_live), (&w_t3_fu, &f_dead)] {
        let d = h1
            .bridge
            .role_fork()
            .route_wake(&store, &h1.spawn, "agent:coordinator", w, Some(true), store.now_ms())
            .await
            .unwrap();
        assert!(
            matches!(d, WakeForkDecision::QueuedOnFork { ref fork_principal, .. } if fork_principal == expected),
            "expected QueuedOnFork({expected}), got {d:?}"
        );
    }

    let pid_of = |fp: &str| -> u32 {
        actor_get(&store, fp)
            .unwrap()
            .unwrap()
            .meta
            .get("pid")
            .and_then(Value::as_u64)
            .unwrap() as u32
    };
    let (pid_live, pid_dead, pid_stop) = (pid_of(&f_live), pid_of(&f_dead), pid_of(&f_stop));

    // Graceful supervisor restart preserves all detached `proc://` prefix forks.
    h1.spawn.shutdown_for_restart().await;
    drop(h1);
    for (fp, pid) in [(&f_live, pid_live), (&f_dead, pid_dead), (&f_stop, pid_stop)] {
        assert!(
            is_live_detached_fork_pid(pid, Some(fp), Some("coordinator")),
            "detached prefix fork {fp} (pid {pid}) must survive shutdown_for_restart"
        );
        assert!(
            !is_fork_actor_retired(&actor_get(&store, fp).unwrap().unwrap()),
            "surviving fork {fp} must not be retired on shutdown_for_restart"
        );
    }
    // PID-reuse guard: wrong principal must never terminate a live fork.
    assert!(!terminate_detached_fork_pid(
        pid_live,
        "coordinator-f-wrong",
        Some("coordinator"),
        Duration::from_millis(50),
    ));
    assert!(is_live_non_zombie_pid(pid_live));

    // Simulate `f_dead` dying mid-turn during restart before committing a turn or receipt.
    assert!(terminate_detached_fork_pid(
        pid_dead,
        &f_dead,
        Some("coordinator"),
        Duration::from_millis(250),
    ));
    assert!(!is_live_non_zombie_pid(pid_dead));

    // Boot replacement supervisor `h2` and reconcile persisted in-flight forks.
    let h2 = build_harness(store.clone(), "coordinator", bin, state_dir, cfg, 8);
    h2.bridge.reconcile_persisted_forks().await;
    // Second reconcile must be strictly idempotent (zero duplicate recovery/follow-up wakes).
    h2.bridge.reconcile_persisted_forks().await;

    assert_eq!(h2.bridge.role_fork().active_fork_count("coordinator", &h2.spawn), 2);
    assert!(is_fork_actor_retired(&actor_get(&store, &f_dead).unwrap().unwrap()));
    assert!(!has_fork_inflight(&store, &actor_get(&store, &f_dead).unwrap().unwrap()));

    let recovered = drain_queue(&h2.sink);
    assert_eq!(
        recovered.len(),
        2,
        "expected exactly 1 recovery wake + 1 queued follow-up for dead fork: {recovered:?}"
    );
    assert_eq!(recovered[0].payload[PAYLOAD_FORK_RECOVERY], json!(true));
    assert_eq!(recovered[0].payload["payload"]["marker"], json!("DEAD_T3"));
    assert_eq!(recovered[1].payload[PAYLOAD_FORK_FOLLOWUP], json!(true));
    assert_eq!(recovered[1].payload["payload"]["original_wake_seq"], json!(w_t3_fu.seq));

    // Replaying `w_t3` (already failed+recovered) must not spawn a duplicate fork.
    let d_t3_replay = h2
        .bridge
        .role_fork()
        .route_wake(&store, &h2.spawn, "agent:coordinator", &w_t3, Some(true), store.now_ms())
        .await
        .unwrap();
    assert!(
        matches!(d_t3_replay, WakeForkDecision::AlreadyHandledByFork { .. }),
        "replayed dead-fork wake must be suppressed: {d_t3_replay:?}"
    );

    // Replaying `w_t2` and sending a new follow-up on `t2` attach to the re-adopted live fork.
    let d_t2_replay = h2
        .bridge
        .role_fork()
        .route_wake(&store, &h2.spawn, "agent:coordinator", &w_t2, Some(true), store.now_ms())
        .await
        .unwrap();
    assert!(
        matches!(d_t2_replay, WakeForkDecision::QueuedOnFork { ref fork_principal, queued_len: 1, .. } if fork_principal == &f_live),
        "replayed live-fork wake must dedup onto adopted fork: {d_t2_replay:?}"
    );
    let w_t2_fu2 = emit_wake(
        &store,
        "coordinator",
        json!({ "node_id": "t2", "thread_id": "t2", "marker": "FU_T2_2" }),
    );
    let d_t2_fu2 = h2
        .bridge
        .role_fork()
        .route_wake(&store, &h2.spawn, "agent:coordinator", &w_t2_fu2, Some(true), store.now_ms())
        .await
        .unwrap();
    assert!(
        matches!(d_t2_fu2, WakeForkDecision::QueuedOnFork { ref fork_principal, queued_len: 2, .. } if fork_principal == &f_live),
        "new same-thread wake must queue onto adopted fork: {d_t2_fu2:?}"
    );

    // Complete `f_live` cleanly (marking `last_turn_status = completed` as `ActorBridge` does).
    record_actor_turn_checkpoint(
        &store,
        &f_live,
        &TurnCheckpoint {
            status: Some("completed".into()),
            summary: Some("handled t2 across restart".into()),
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    fs::write(gate.join("release-t2"), "ok").unwrap();
    wait_until("adopted f_live exited", Duration::from_secs(5), || {
        !is_live_non_zombie_pid(pid_live)
    })
    .await;
    h2.bridge.reconcile_persisted_forks().await;

    let receipts = list_fork_receipts(&store, "coordinator", false).unwrap();
    let live_rec = receipts.iter().find(|r| r.fork_principal == f_live).expect("f_live receipt");
    assert_eq!(live_rec.status, ForkReceiptStatus::Completed);
    assert!(live_rec.handled);
    let trunk_after = actor_get(&store, "coordinator").unwrap().unwrap();
    let consumed: Vec<u64> = trunk_after
        .meta
        .get(META_FORK_CONSUMED_SEQS)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    assert!(consumed.contains(&w_t2.seq), "completed fork wake must be marked consumed: {consumed:?}");
    let drained_t2 = drain_queue(&h2.sink);
    assert_eq!(drained_t2.len(), 2, "expected both t2 follow-ups and zero recovery: {drained_t2:?}");
    assert_eq!(drained_t2[0].payload["payload"]["original_wake_seq"], json!(w_t2_fu.seq));
    assert_eq!(drained_t2[1].payload["payload"]["original_wake_seq"], json!(w_t2_fu2.seq));

    // Explicit `agent_stop` on a re-adopted detached fork still kills its OS process cleanly.
    let stop_res = h2
        .spawn
        .tool_stop(AgentStopArgs {
            principal: f_stop.clone(),
            delete: Some(false),
            reason: Some("operator_cancel".into()),
        })
        .await
        .unwrap();
    assert_eq!(stop_res["status"], json!("stopped"), "stop_res={stop_res}");
    assert!(
        !is_live_non_zombie_pid(pid_stop),
        "explicit tool_stop must terminate re-adopted detached fork pid {pid_stop}"
    );
    assert_eq!(h2.bridge.role_fork().active_fork_count("coordinator", &h2.spawn), 0);
}

fn fork_consumed_seqs(store: &Store, bare: &str) -> Vec<u64> {
    actor_get(store, bare)
        .unwrap()
        .and_then(|a| a.meta.get(META_FORK_CONSUMED_SEQS).cloned())
        .and_then(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()))
        .unwrap_or_default()
}

struct ScriptedModel {
    calls: Arc<Mutex<Vec<CapturedCall>>>,
    replies: Mutex<Vec<ModelReply>>,
}

impl ScriptedModel {
    fn new(replies: Vec<ModelReply>) -> (Arc<Self>, Arc<Mutex<Vec<CapturedCall>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rev = replies;
        rev.reverse();
        (Arc::new(Self { calls: Arc::clone(&calls), replies: Mutex::new(rev) }), calls)
    }
}

#[async_trait]
impl Model for ScriptedModel {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        _on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.calls.lock().unwrap().push(CapturedCall {
            messages: messages.to_vec(),
            tools: tools.to_vec(),
        });
        Ok(self.replies.lock().unwrap().pop().unwrap_or_else(|| ModelReply {
            text: "ok".into(),
            ..ModelReply::default()
        }))
    }
}

#[tokio::test]
async fn busy_trunk_gates_internal_wakes_and_forks_human_external_and_feedback() {
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let alice = Caller::human("alice").unwrap();
    let worker = Caller::agent("worker-1").unwrap();
    let reviewer = Caller::agent("reviewer-1").unwrap();
    let sibling_fork = Caller::agent("lead-f-0001").unwrap();
    let bridge_agent = Caller::agent("chat-bridge").unwrap();
    let fb_agent = Caller::agent("feedback").unwrap();

    put_post(&store, "t1", &alice, "active trunk thread", &[]);
    put_post(&store, "p-human-unattr", &alice, "unattributed human post", &[]);
    put_post(&store, "p-worker", &worker, "worker handoff", &[]);
    put_post(&store, "p-fb-human", &fb_agent, "button clipped on mobile", &["feedback"]);
    put_post(
        &store,
        "p-fb-audit",
        &fb_agent,
        "automated audit finding",
        &["feedback", "source:auto_audit"],
    );
    store
        .node_put(
            &bridge_agent,
            NodePutReq {
                id: Some("p-bridged".into()),
                tags: vec!["post".into()],
                body: json!({
                    "body": "hello from external bridge",
                    "external_id": "ext-msg-99",
                    "author": "human:carol",
                }),
                ..NodePutReq::default()
            },
        )
        .unwrap();

    upsert_standing_trunk(&store, "lead", "lead", Some("t1"), Some("sess-l:turn-3"), None, &[]);
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(4));
    let h = build_harness(store.clone(), "lead", bin, tmp.path().join("state"), cfg, 8);

    // 1. Routine internal lifecycle reasons & event_kinds stay on trunk (`InternalWake`).
    let mut internal_wakes = Vec::new();
    for (idx, reason) in [
        EVENT_TASK_APPROVED,
        "task.approved",
        EVENT_TASK_PROMOTED,
        "task_done",
        "task_blocked",
        "task_dispatch.started",
        "task_dispatch.failed",
        "worker.error",
        "worker_error",
        "goal_stale",
        "changes_requested",
        "review_requested",
        "review.approved",
        "edge.put",
        "edge_put",
        "node.tags_added",
        "spare_quota",
        "agent_error",
        "error_relay",
        "wake.retry_exhausted",
        "cron.fired",
        "watchdog.stall",
    ]
    .into_iter()
    .enumerate()
    {
        let th = format!("t-int-{idx}");
        internal_wakes.push((
            format!("reason={reason}"),
            emit_system_wake(
                &store,
                "lead",
                json!({ "node_id": th, "thread_id": th, "reason": reason, "actor": "store" }),
            ),
        ));
    }
    internal_wakes.push((
        "event_kind=task_dispatch.retry".into(),
        emit_system_wake(
            &store,
            "lead",
            json!({
                "node_id": "t-int-ek",
                "thread_id": "t-int-ek",
                "reason": "role:lead",
                "event_kind": "task_dispatch.retry",
                "actor": "human:alice",
            }),
        ),
    ));

    // Internal agent messages (store-forwarded and direct caller) + spoofed payload.actor.
    for (label, actor_str, caller, reason) in [
        ("worker", "agent:worker-1", &worker, "role:lead"),
        ("reviewer", "agent:reviewer-1", &reviewer, "mention"),
        ("fork", "agent:lead-f-0001", &sibling_fork, "reply"),
    ] {
        let th_s = format!("t-ag-store-{label}");
        internal_wakes.push((
            format!("store-forwarded {label}"),
            emit_system_wake(
                &store,
                "lead",
                json!({ "node_id": "p-worker", "thread_id": th_s, "reason": reason, "actor": actor_str }),
            ),
        ));
        let th_d = format!("t-ag-direct-{label}");
        internal_wakes.push((
            format!("direct {label}"),
            store
                .emit_event(
                    caller,
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "node_id": th_d,
                        "thread_id": th_d,
                        "reason": reason,
                    })),
                )
                .unwrap(),
        ));
    }
    internal_wakes.push((
        "spoofed top-level actor".into(),
        store
            .emit_event(
                &worker,
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "t-spoof-1",
                    "thread_id": "t-spoof-1",
                    "reason": "human_post",
                    "actor": "human:alice",
                })),
            )
            .unwrap(),
    ));
    internal_wakes.push((
        "spoofed single-item actor".into(),
        store
            .emit_event(
                &worker,
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "actor": "human:alice",
                    "items": [{ "node_id": "t-spoof-2", "thread_id": "t-spoof-2", "reason": "mention" }],
                })),
            )
            .unwrap(),
    ));

    // Automated/audit feedback must never fork.
    for (label, pl) in [
        (
            "auto_audit=true",
            json!({ "node_id": "t-aa-1", "thread_id": "t-aa-1", "reason": WAKE_REASON_FEEDBACK_PROMOTED, "actor": "agent:feedback", "auto_audit": true }),
        ),
        (
            "source=auto_audit",
            json!({ "node_id": "t-aa-2", "thread_id": "t-aa-2", "reason": WAKE_REASON_FEEDBACK_PROMOTED, "actor": "agent:feedback", "source": "auto_audit" }),
        ),
        (
            "source=demo-audit",
            json!({ "node_id": "t-aa-3", "thread_id": "t-aa-3", "reason": WAKE_REASON_FEEDBACK_PROMOTED, "actor": "agent:feedback", "source": "demo-audit-1" }),
        ),
        (
            "source=cron",
            json!({ "node_id": "t-aa-4", "thread_id": "t-aa-4", "reason": WAKE_REASON_FEEDBACK_PROMOTED, "actor": "store", "source": "cron:nightly" }),
        ),
        (
            "node tagged source:auto_audit",
            json!({ "node_id": "p-fb-audit", "thread_id": "p-fb-audit", "reason": WAKE_REASON_FEEDBACK_PROMOTED, "actor": "agent:feedback" }),
        ),
    ] {
        internal_wakes.push((label.into(), emit_system_wake(&store, "lead", pl)));
    }

    // Mixed/coalesced internal burst on one thread stays on trunk.
    internal_wakes.push((
        "coalesced internal burst".into(),
        emit_system_wake(
            &store,
            "lead",
            json!({
                "actor": "store",
                "items": [
                    { "node_id": "t-burst", "thread_id": "t-burst", "reason": "role:lead", "actor": "agent:worker-1" },
                    { "node_id": "t-burst", "thread_id": "t-burst", "reason": "task.approved", "actor": "store" },
                    { "node_id": "t-burst", "thread_id": "t-burst", "reason": "goal_stale", "actor": "store" },
                    { "node_id": "t-burst", "thread_id": "t-burst", "reason": "worker.error", "actor": "store" },
                ],
            }),
        ),
    ));

    let mut internal_seqs = Vec::new();
    for (label, ev) in &internal_wakes {
        internal_seqs.push(ev.seq);
        let dec = h
            .bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:lead", ev, Some(true), store.now_ms())
            .await
            .unwrap();
        assert_eq!(
            dec,
            WakeForkDecision::DeliverToTrunk(ForkSkipReason::InternalWake),
            "expected InternalWake for {label}"
        );
        assert!(!dec.suppresses_trunk_delivery(), "{label} must not suppress trunk delivery");
    }
    assert_eq!(h.bridge.role_fork().active_fork_count("lead", &h.spawn), 0);
    assert!(fork_consumed_seqs(&store, "lead").is_empty(), "internal wakes must remain unconsumed");
    assert!(
        actor_get(&store, "lead").unwrap().unwrap().meta.get(META_CONSUMED_WAKE_SEQ).is_none(),
        "consumed_wake_seq must not advance for skipped internal wakes"
    );

    // Direct classifier checks for external principal prefixes and non-owner agent on bridged node.
    let bridged_node = store.node_get("p-bridged").unwrap().unwrap();
    assert!(is_human_or_external_wake_item(&json!({ "actor": "ext:u1" }), None, "store"));
    assert!(is_human_or_external_wake_item(&json!({ "actor": "user:u2" }), None, "store"));
    assert!(!is_human_or_external_wake_item(
        &json!({ "actor": "agent:worker-1", "reason": "reply" }),
        Some(&bridged_node),
        "store"
    ));

    // 2. Concurrent human, external, bridged, and user-feedback wakes still fork while busy.
    let eligible_batches = [
        vec![
            (
                "t-h-direct",
                json!({ "node_id": "t-h-direct", "thread_id": "t-h-direct", "reason": "mention", "actor": "human:alice" }),
            ),
            (
                "p-human-unattr",
                json!({ "node_id": "p-human-unattr", "thread_id": "p-human-unattr", "reason": "channel", "actor": "store" }),
            ),
            (
                "t-ext-actor",
                json!({ "node_id": "t-ext-actor", "thread_id": "t-ext-actor", "reason": "mention", "actor": "external:chat-u1" }),
            ),
            (
                "t-ext-source",
                json!({ "node_id": "t-ext-source", "thread_id": "t-ext-source", "reason": "role:lead", "actor": "agent:chat-bridge", "source": "bridge:chat" }),
            ),
        ],
        vec![
            (
                "p-bridged",
                json!({ "node_id": "p-bridged", "thread_id": "p-bridged", "reason": "role:lead", "actor": "agent:chat-bridge" }),
            ),
            (
                "t-fb-prom",
                json!({ "node_id": "t-fb-prom", "thread_id": "t-fb-prom", "reason": WAKE_REASON_FEEDBACK_PROMOTED, "actor": "agent:feedback" }),
            ),
            (
                "p-fb-human",
                json!({ "node_id": "p-fb-human", "thread_id": "p-fb-human", "reason": "channel", "actor": "store" }),
            ),
            (
                "t-mixed-human",
                json!({
                    "actor": "store",
                    "items": [
                        { "node_id": "t-mixed-human", "thread_id": "t-mixed-human", "reason": "task.approved", "actor": "store" },
                        { "node_id": "t-mixed-human", "thread_id": "t-mixed-human", "reason": "reply", "actor": "human:alice" },
                    ],
                }),
            ),
        ],
    ];
    for batch in eligible_batches {
        for (th, pl) in &batch {
            let ev = emit_system_wake(&store, "lead", pl.clone());
            let dec = h
                .bridge
                .role_fork()
                .route_wake(&store, &h.spawn, "agent:lead", &ev, Some(true), store.now_ms())
                .await
                .unwrap();
            assert!(
                matches!(dec, WakeForkDecision::Forked { .. }),
                "expected Forked for {th}, got {dec:?}"
            );
            wait_until(&format!("{th} started"), Duration::from_secs(5), || {
                gate.join(format!("started-{th}")).exists()
            })
            .await;
        }
        for (th, _) in &batch {
            fs::write(gate.join(format!("release-{th}")), "ok").unwrap();
        }
        wait_until("eligible batch exited", Duration::from_secs(5), || {
            h.bridge.role_fork().active_fork_count("lead", &h.spawn) == 0
        })
        .await;
    }
    let consumed = fork_consumed_seqs(&store, "lead");
    for seq in internal_seqs {
        assert!(!consumed.contains(&seq), "internal seq {seq} must never enter fork_consumed_seqs");
    }
}

#[tokio::test]
async fn watcher_queues_internal_wakes_unconsumed_and_drains_on_trunk_while_human_forks() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("watch-gate.db");
    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            r#"
[store]
path = "{}"
watch = true

[swarm.pools.lead]
lifecycle = "standing"
max_forks = 2
"#,
            db_path.display()
        ),
    );
    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);
    let alice = Caller::human("alice").unwrap();
    let worker = Caller::agent("worker-7").unwrap();
    put_post(&store, "t1", &alice, "trunk active", &[]);
    put_post(&store, "t2", &worker, "worker done", &[]);
    put_post(&store, "t-human", &alice, "urgent question", &[]);
    upsert_standing_trunk(&store, "lead", "lead", None, Some("sess-wg:turn-1"), None, &[]);

    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);

    let calls = Arc::new(Mutex::new(Vec::new()));
    let first_entered = Arc::new(tokio::sync::Notify::new());
    let release_first = Arc::new(tokio::sync::Notify::new());
    let model = Arc::new(GatedFirstTurnModel {
        calls: Arc::clone(&calls),
        first_entered: Arc::clone(&first_entered),
        release_first: Arc::clone(&release_first),
        count: Mutex::new(0),
    });

    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let wired = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            ..StoreWiringOpts::default()
        },
    )
    .expect("wire store");
    assert!(wired.watcher_bg);

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        persistent: true,
        default_scheme: PROC_SCHEME.into(),
        imp_binary: bin,
        state_dir: Some(tmp.path().join("state")),
        stop_grace: Duration::from_millis(250),
        config_path: Some(cfg_path.clone()),
        ..SpawnConfig::default()
    });
    let spawn_h = spawn.handle();
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store: store.clone(),
        extra_stores: Vec::new(),
        spawn: spawn_h.clone(),
        default_model: None,
        config_path: Some(cfg_path.clone()),
        store_socket: None,
        store_secret: None,
        auth_scope: None,
        human_sink: None,
        poll_control_events: false,
    });
    let rf = bridge.role_fork().clone();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let stop_notify = Arc::new(tokio::sync::Notify::new());
    let stop_c = Arc::clone(&stop_notify);
    ctx.source(move |sink, _| {
        let stop_c = Arc::clone(&stop_c);
        async move {
            sink.push(Event::new(
                "external",
                json!({ "source": "u", "text": "handle t1", "thread_id": "t1", "node_id": "t1" }),
            ));
            stop_c.notified().await;
            sink.push(Event::new("shutdown", Value::Null));
        }
    });

    let entered_fut = first_entered.notified();
    let runner = tokio::spawn(async move { ctx.run().await });
    tokio::time::timeout(Duration::from_secs(5), entered_fut)
        .await
        .expect("trunk entered turn 1");

    // Emit 5 internal wakes BEFORE a concurrent human wake while trunk is busy on t1.
    // (`open_store_path` forbids external callers from authenticating as reserved `store`, so emit
    // the worker wake directly as `agent:worker-7` and lifecycle wakes with `payload.actor = "store"`.)
    let internal_specs = [
        ("t2", "INT_WORKER_T2", "role:lead", "agent:worker-7", &worker),
        ("t3", "INT_APPROVED_T3", "task.approved", "store", &alice),
        ("t4", "INT_DISPATCH_T4", "task_dispatch.failed", "store", &alice),
        ("t5", "INT_GOAL_T5", "goal_stale", "store", &alice),
        ("t6", "INT_WERR_T6", "worker.error", "store", &alice),
    ];
    let mut internal_seqs = Vec::new();
    for (th, marker, reason, actor, caller) in internal_specs {
        let ev = store
            .emit_event(
                caller,
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": th,
                    "thread_id": th,
                    "reason": reason,
                    "actor": actor,
                    "preview": marker,
                    "marker": marker,
                })),
            )
            .expect("emit internal wake.deliver");
        internal_seqs.push(ev.seq);
    }
    let w_human = emit_wake(
        &store,
        "lead",
        json!({
            "node_id": "t-human",
            "thread_id": "t-human",
            "reason": "mention",
            "actor": "human:alice",
            "preview": "HUMAN_FORK_ONLY",
            "marker": "HUMAN_FORK_ONLY",
        }),
    );

    wait_until("watcher spawned t-human fork", Duration::from_secs(5), || {
        gate.join("started-t-human").exists()
    })
    .await;
    for (th, _, _, _, _) in internal_specs {
        assert!(!gate.join(format!("started-{th}")).exists(), "internal {th} must not spawn fork");
    }
    assert_eq!(rf.active_fork_count("lead", &spawn_h), 1);

    // While trunk is still mid-turn on t1, internal wakes remain unconsumed.
    let consumed_mid = fork_consumed_seqs(&store, "lead");
    for seq in &internal_seqs {
        assert!(!consumed_mid.contains(seq), "internal seq {seq} consumed mid-turn");
    }
    let trunk_cursor = actor_get(&store, "lead")
        .unwrap()
        .unwrap()
        .meta
        .get(META_CONSUMED_WAKE_SEQ)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(
        trunk_cursor < internal_seqs[0],
        "trunk consumed_wake_seq={trunk_cursor} must stay below first internal seq {}",
        internal_seqs[0]
    );

    // Complete the human fork first, then release trunk turn 1 so all 5 internal wakes drain.
    // Wait for both `persist_fork_receipt` and the subsequent `record_fork_consumed_wake` write.
    fs::write(gate.join("release-t-human"), "ok").unwrap();
    wait_until("t-human receipt persisted and wake consumed", Duration::from_secs(5), || {
        list_fork_receipts(&store, "lead", true).map(|v| v.len()).unwrap_or(0) == 1
            && fork_consumed_seqs(&store, "lead").contains(&w_human.seq)
    })
    .await;
    let consumed_after_fork = fork_consumed_seqs(&store, "lead");
    assert!(consumed_after_fork.contains(&w_human.seq), "human fork wake marked consumed");
    for seq in &internal_seqs {
        assert!(!consumed_after_fork.contains(seq), "internal seq {seq} must stay unconsumed");
    }

    release_first.notify_waiters();
    wait_until("all 5 internal wakes drained on trunk", Duration::from_secs(8), || {
        let guard = calls.lock().unwrap();
        let Some(last) = guard.last() else { return false };
        let joined = serde_json::to_string(&last.messages).unwrap();
        internal_specs.iter().all(|(_, marker, _, _, _)| joined.contains(marker))
            && joined.contains(FORK_RECEIPT_PREFIX)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    let recorded = calls.lock().unwrap().clone();
    let last = recorded.last().unwrap();
    for (th, marker, _, _, _) in internal_specs {
        assert!(!gate.join(format!("started-{th}")).exists(), "internal {th} must never fork");
        let hits = last
            .messages
            .iter()
            .filter(|m| m.role == "user" && m.content.contains(marker))
            .count();
        assert_eq!(hits, 1, "expected exactly 1 trunk delivery for {marker}, got {hits}");
    }
    for (i, c) in recorded.iter().enumerate() {
        let s = serde_json::to_string(&c.messages).unwrap();
        assert!(!s.contains("HUMAN_FORK_ONLY"), "human forked wake leaked into trunk call {i}");
    }

    stop_notify.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), runner)
        .await
        .expect("runner stopped")
        .unwrap()
        .expect("ctx.run ok");
}

#[tokio::test]
async fn fork_prefix_snapshot_enforces_byte_identical_post_compaction_prefix_and_guards_host_tools()
{
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("snap.db");
    let xdg_home = tmp.path().join("xdg");
    let imp_state_dir = xdg_home.join("impromptu");
    fs::create_dir_all(&imp_state_dir).unwrap();
    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            r#"
[store]
path = "{}"
watch = false

[swarm.pools.lead]
lifecycle = "standing"
max_forks = 2
"#,
            db_path.display()
        ),
    );
    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);
    upsert_standing_trunk(&store, "lead", "lead", None, None, None, &[]);

    let make_tool = |name: &'static str, reply: &'static str| {
        Func::tool(
            json!({
                "name": name,
                "description": format!("tool {name}"),
                "parameters": { "type": "object", "properties": {} },
            }),
            move |_inp: Input| async move { Ok(Output::text(reply)) },
        )
    };

    let build_ctx = |principal: &str,
                     model: Arc<ScriptedModel>,
                     bm: &BranchMode,
                     session: &str,
                     is_trunk: bool|
     -> (Context, PathBuf) {
        let mut ctx = Context::with_model(model);
        Turn::default().register(&mut ctx);
        ctx.set_system_prompt(if is_trunk {
            "Static lead prompt.".to_string()
        } else {
            format!("Divergent fork prompt for {principal}.")
        });
        wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                cfg_path: Some(&cfg_path),
                principal: Some(principal),
                role: Some("lead"),
                force_keep_alive_watch: false,
                ..StoreWiringOpts::default()
            },
        )
        .expect("wire store");

        // Interleave host-only UI/cron tools only on the standing trunk.
        ctx.tool(make_tool("shared_ping", "pong"));
        if is_trunk {
            ctx.tool(make_tool("ui_construct", "ui-ok"));
            ctx.tool(make_tool("cron_trigger_create", "cron-ok"));
        }
        ctx.tool(make_tool("shared_tail", "tail-ok"));

        // Simulate `oop.skills` emitting extra UI-bundled skills on trunk, fewer on fork, plus a
        // trailing `<skill_hint>` on the fork's first turn.
        let hint_sent = Arc::new(Mutex::new(false));
        ctx.func(Func::on("test.skills", ["turn.start"], move |_inp, _| {
            let hint_sent = Arc::clone(&hint_sent);
            async move {
                if is_trunk {
                    Ok(Output::default().with_patch(StatePatch {
                        append_system: Some(
                            "### Available Skills\n- core-skill\n- ui-skill-a\n- ui-skill-b".into(),
                        ),
                        ..StatePatch::default()
                    }))
                } else {
                    let mut append_messages = Vec::new();
                    let mut sent = hint_sent.lock().unwrap();
                    if !*sent {
                        *sent = true;
                        append_messages.push(Message::user("<skill_hint name=\"core-skill\"/>"));
                    }
                    Ok(Output::default().with_patch(StatePatch {
                        append_system: Some("### Available Skills\n- core-skill".into()),
                        append_messages,
                        ..StatePatch::default()
                    }))
                }
            }
        }));

        if is_trunk {
            // Simulate proactive compaction on turn 2 step 2 (immediately after a tool result).
            let compacted = Arc::new(Mutex::new(false));
            ctx.func(Func::on("test.compaction", ["step.start"], move |inp, _| {
                let compacted = Arc::clone(&compacted);
                async move {
                    if inp.seq != 2 {
                        return Ok(Output::default());
                    }
                    let Some(c) = inp.ctx.as_deref() else {
                        return Ok(Output::default());
                    };
                    let st = c.turn_state();
                    let has_tool_result = st.messages.last().is_some_and(|m| !m.results.is_empty());
                    if !has_tool_result {
                        return Ok(Output::default());
                    }
                    let mut done = compacted.lock().unwrap();
                    if *done {
                        return Ok(Output::default());
                    }
                    *done = true;
                    let sys = st.messages[0].clone();
                    let tail_call = st.messages[st.messages.len() - 2].clone();
                    let tail_res = st.messages[st.messages.len() - 1].clone();
                    let mut psp = BTreeMap::new();
                    psp.insert(
                        "compaction".into(),
                        json!({
                            "compaction_count": 1,
                            "prefix_anchor": 2,
                            "last_input_tokens": 12345,
                        }),
                    );
                    psp.insert(
                        "compaction.config".into(),
                        json!({
                            "threshold_tokens": 512000,
                            "strategy": "cache_preserving",
                            "local_history_path": "/trunk/history.jsonl",
                            "spawn_depth": 0,
                        }),
                    );
                    Ok(Output::default().with_patch(StatePatch {
                        replace_messages: Some(vec![
                            sys,
                            Message::user("[Compacted history] summary of turn 1"),
                            tail_call,
                            tail_res,
                        ]),
                        plugin_state_patch: psp,
                        ..StatePatch::default()
                    }))
                }
            }));
        }

        bm.apply(&mut ctx);
        let (tape_path, tape) =
            bm.tape_run(&imp_state_dir, session).into_tape().expect("into_tape");
        let mut ts = ctx.turn_state();
        ts.plugin_state.insert(
            "tape".into(),
            json!({
                "session_id": session,
                "path": tape_path.to_string_lossy().into_owned(),
            }),
        );
        if !is_trunk {
            ts.plugin_state.insert(
                "compaction.config".into(),
                json!({
                    "local_history_path": "/fork/history.jsonl",
                    "spawn_depth": 1,
                }),
            );
        }
        ctx.set_turn_state(ts);
        tape.attach(&mut ctx);

        let spawn = Spawn::new(SpawnConfig {
            self_principal: principal.to_string(),
            default_scheme: PROC_SCHEME.into(),
            state_dir: Some(tmp.path().join(format!("spawn-{principal}"))),
            ..SpawnConfig::default()
        });
        let bridge = ActorBridge::new(ActorBridgeConfig {
            store: store.clone(),
            extra_stores: Vec::new(),
            spawn: spawn.handle(),
            default_model: None,
            config_path: Some(cfg_path.clone()),
            store_socket: None,
            store_secret: None,
            auth_scope: None,
            human_sink: None,
            poll_control_events: false,
        });
        spawn.register(&mut ctx).unwrap();
        bridge.register(&mut ctx).unwrap();
        (ctx, tape_path)
    };

    // Run trunk: background turn=0 tool call, turn 1, turn 2 (tool call + step.start compaction),
    // pause to inspect checkpoint, then turn 3 to capture trunk's exact next-turn wire prefix.
    let (trunk_model, trunk_calls) = ScriptedModel::new(vec![
        ModelReply { text: "trunk reply 1".into(), ..ModelReply::default() },
        ModelReply {
            calls: vec![ToolCall {
                id: "c-ping-1".into(),
                name: "shared_ping".into(),
                args: json!({}),
                signature: None,
            }],
            ..ModelReply::default()
        },
        ModelReply { text: "trunk reply 2 post-compaction".into(), ..ModelReply::default() },
        ModelReply { text: "trunk reply 3".into(), ..ModelReply::default() },
    ]);
    let (mut trunk_ctx, trunk_tape_path) =
        build_ctx("lead", trunk_model, &BranchMode::Fresh, "sess-lead-1", true);
    let bg_q = EventQueue::default();
    let bg_stop = CancellationToken::new();
    let bg_res = trunk_ctx
        .invoke_tool_checked(
            ToolCall {
                id: "bg-0".into(),
                name: "shared_ping".into(),
                args: json!({}),
                signature: None,
            },
            0,
            0,
            &bg_q,
            &bg_stop,
        )
        .await
        .expect("bg tool");
    assert_eq!(bg_res.output.as_deref(), Ok("pong"));

    let run_turn3 = Arc::new(tokio::sync::Notify::new());
    let run_turn3_c = Arc::clone(&run_turn3);
    trunk_ctx.source(move |sink, _| {
        let run_turn3_c = Arc::clone(&run_turn3_c);
        async move {
            sink.push(Event::new("external", json!({ "source": "u", "text": "turn 1 prompt" })));
            sink.push(Event::new("external", json!({ "source": "u", "text": "turn 2 prompt" })));
            run_turn3_c.notified().await;
            sink.push(Event::new("external", json!({ "source": "u", "text": "turn 3 prompt" })));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    let trunk_runner = tokio::spawn(async move { trunk_ctx.run().await });

    let committed_turn_id = "sess-lead-1:turn-2";
    wait_until("trunk committed turn 2", Duration::from_secs(5), || {
        actor_get(&store, "lead")
            .ok()
            .flatten()
            .and_then(|a| {
                a.meta.get(META_LAST_COMMITTED_TURN_ID).and_then(Value::as_str).map(str::to_string)
            })
            .as_deref()
            == Some(committed_turn_id)
    })
    .await;

    let trunk_actor = actor_get(&store, "lead").unwrap().unwrap();
    assert_eq!(
        trunk_actor.meta.get(META_LAST_COMMITTED_SESSION_ID).and_then(Value::as_str),
        Some("sess-lead-1")
    );
    let expected_snap_path = fork_prefix_snapshot_path(&imp_state_dir, "lead", committed_turn_id);
    assert_eq!(
        trunk_actor.meta.get(META_LAST_COMMITTED_PREFIX_PATH).and_then(Value::as_str),
        Some(expected_snap_path.to_string_lossy().as_ref())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&expected_snap_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "snapshot must be persisted 0600");
    }
    let snap = load_fork_prefix_snapshot(&expected_snap_path, "lead", committed_turn_id).unwrap();
    assert_eq!(snap.version, FORK_PREFIX_SNAPSHOT_VERSION);
    assert!(
        snap.messages.iter().any(|m| m.content.contains("[Compacted history]")),
        "snapshot must capture post-compaction view"
    );
    assert!(
        !snap.messages.iter().any(|m| m.content == "turn 1 prompt"),
        "snapshot must not contain dropped pre-compaction turn 1"
    );

    // Finish trunk turn 3 so we have the trunk's actual next-turn wire call after checkpoint k.
    run_turn3.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), trunk_runner)
        .await
        .expect("trunk done")
        .unwrap()
        .expect("trunk run ok");
    let t_calls = trunk_calls.lock().unwrap().clone();
    assert_eq!(t_calls.len(), 4, "expected turn1, turn2-s1, turn2-s2, turn3");
    let trunk_turn2_s2 = &t_calls[2];
    let trunk_turn3 = &t_calls[3];
    let k = snap.messages.len();
    assert_eq!(
        serde_json::to_vec(&trunk_turn3.messages[..k]).unwrap(),
        serde_json::to_vec(&snap.messages).unwrap(),
        "snapshot must match trunk turn-3 wire prefix[0..k] byte-for-byte"
    );

    // Confirm raw BranchMode tape replay diverges (orphan turn=0 tool / duplicated tool result).
    let direct_spec = format!("{}@{committed_turn_id}", trunk_tape_path.display());
    let fork_bm = BranchMode::resolve(&imp_state_dir, None, Some(&direct_spec)).unwrap();
    let mut raw_ctx = Context::default();
    fork_bm.apply(&mut raw_ctx);
    assert_ne!(
        serde_json::to_vec(raw_ctx.turn_state().messages.as_slice()).unwrap(),
        serde_json::to_vec(&snap.messages).unwrap(),
        "raw tape replay should diverge so snapshot hydration is genuinely exercised"
    );

    // Register and run ephemeral fork `lead-f-0001` lacking UI/cron tools and UI skills.
    actor_upsert(
        &store,
        &Caller::human("admin").unwrap(),
        ActorUpsertReq {
            id: Some("lead-f-0001".into()),
            tags: vec!["ephemeral".into(), "fork_of:lead".into(), "role:lead".into()],
            meta: Some(json!({
                "ephemeral": true,
                META_FORK_OF: "lead",
                META_FORK_ORIGIN_THREAD: "t-fork",
                META_FORKED_FROM_TURN_ID: committed_turn_id,
            })),
            ..ActorUpsertReq::default()
        },
    )
    .unwrap();
    let (fork_model, fork_calls) = ScriptedModel::new(vec![
        ModelReply {
            calls: vec![
                ToolCall {
                    id: "fc-ui".into(),
                    name: "ui_construct".into(),
                    args: json!({}),
                    signature: None,
                },
                ToolCall {
                    id: "fc-ping".into(),
                    name: "shared_ping".into(),
                    args: json!({}),
                    signature: None,
                },
            ],
            ..ModelReply::default()
        },
        ModelReply { text: "fork done 1".into(), ..ModelReply::default() },
        ModelReply { text: "fork done 2".into(), ..ModelReply::default() },
    ]);
    let (mut fork_ctx, _) = build_ctx("lead-f-0001", fork_model, &fork_bm, "sess-fork-1", false);
    let wake = emit_wake(&store, "lead", json!({ "node_id": "t-fork", "thread_id": "t-fork" }));
    let fork_prompt =
        format_fork_wake_prompt(&wake, "t-fork", Some("t-fork"), "lead", "lead-f-0001", committed_turn_id);
    fork_ctx.source(move |sink, _| {
        let p = fork_prompt.clone();
        async move {
            sink.push(Event::new("external", json!({ "source": "cli", "text": p })));
            sink.push(Event::new("external", json!({ "source": "cli", "text": "fork turn 2" })));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    fork_ctx.run().await.expect("fork run ok");

    let f_calls = fork_calls.lock().unwrap().clone();
    assert_eq!(f_calls.len(), 3, "expected fork turn1-s1, turn1-s2, turn2");
    let fork_c1 = &f_calls[0];
    let fork_c2 = &f_calls[1];
    let fork_c3 = &f_calls[2];

    // Byte-identical `system + tools + turns[0..k]` against trunk's committed & turn-3 wire call.
    let trunk_tools_bytes = serde_json::to_vec(&trunk_turn3.tools).unwrap();
    assert_eq!(trunk_tools_bytes, serde_json::to_vec(&trunk_turn2_s2.tools).unwrap());
    assert_eq!(serde_json::to_vec(&fork_c1.tools).unwrap(), trunk_tools_bytes);
    let tool_names: Vec<&str> =
        fork_c1.tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(tool_names.contains(&"ui_construct") && tool_names.contains(&"cron_trigger_create"));
    assert_eq!(fork_c1.messages[0].content.as_bytes(), trunk_turn3.messages[0].content.as_bytes());
    assert!(fork_c1.messages[0].content.contains("- ui-skill-b"));
    assert!(!fork_c1.messages[0].content.contains("lead-f-0001"));
    assert_eq!(
        serde_json::to_vec(&fork_c1.messages[..k]).unwrap(),
        serde_json::to_vec(&trunk_turn3.messages[..k]).unwrap(),
        "fork call #1 system + turns[0..k] must be byte-identical to trunk turn 3"
    );
    assert_eq!(fork_c1.messages.len(), k + 2, "only trailing skill hint + fork wake prompt");
    assert_eq!(fork_c1.messages[k].content, "<skill_hint name=\"core-skill\"/>");
    assert!(fork_c1.messages[k + 1].content.starts_with(FORK_WAKE_PREFIX));
    assert!(fork_c1.messages[k + 1].content.contains("lead-f-0001"));

    // Host-only tool is rejected with a clear error while installed shared tool succeeds.
    let results: Vec<_> = fork_c2
        .messages
        .iter()
        .skip(k)
        .flat_map(|m| m.results.iter())
        .collect();
    let ui_res = results.iter().find(|r| r.id == "fc-ui").expect("ui_construct result");
    let ui_err = ui_res.output.as_ref().expect_err("ui_construct must be denied in fork");
    assert!(
        ui_err.contains("only available on the standing 'lead' host process")
            && ui_err.contains("lead-f-0001"),
        "unexpected ui_construct err: {ui_err}"
    );
    let ping_res = results.iter().find(|r| r.id == "fc-ping").expect("shared_ping result");
    assert_eq!(ping_res.output.as_deref(), Ok("pong"));

    // Compaction state copied verbatim; compaction.config preserves fork's path & spawn_depth.
    let fork_ts = fork_ctx.turn_state();
    assert_eq!(
        fork_ts.plugin_state.get("compaction"),
        Some(&json!({
            "compaction_count": 1,
            "prefix_anchor": 2,
            "last_input_tokens": 12345,
        }))
    );
    assert_eq!(
        fork_ts.plugin_state.get("compaction.config"),
        Some(&json!({
            "threshold_tokens": 512000,
            "strategy": "cache_preserving",
            "local_history_path": "/fork/history.jsonl",
            "spawn_depth": 1,
        }))
    );

    // Fork turn 2 keeps `system + tools + turns[0..k]` pinned without wiping turn 1's reply.
    assert_eq!(serde_json::to_vec(&fork_c3.tools).unwrap(), trunk_tools_bytes);
    assert_eq!(
        serde_json::to_vec(&fork_c3.messages[..k]).unwrap(),
        serde_json::to_vec(&trunk_turn3.messages[..k]).unwrap()
    );
    assert!(fork_c3.messages.iter().any(|m| m.content == "fork done 1"));

    // Store writes from the hydrated fork still enforce caller principal `agent:lead-f-0001`.
    put_post(&store, "t-fork", &Caller::human("alice").unwrap(), "fork root", &[]);
    let fq = EventQueue::default();
    let fstop = CancellationToken::new();
    let reply_res = fork_ctx
        .invoke_tool_checked(
            ToolCall {
                id: "fc-reply".into(),
                name: "store_reply".into(),
                args: json!({ "body": "fork reply audit", "thread_id": "t-fork" }),
                signature: None,
            },
            2,
            1,
            &fq,
            &fstop,
        )
        .await
        .expect("store_reply");
    let reply_json: Value =
        serde_json::from_str(&reply_res.output.expect("store_reply ok")).unwrap();
    let reply_id = reply_json["message"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing message.id in {reply_json}"));
    let reply_node = store.node_get(reply_id).unwrap().unwrap();
    assert_eq!(reply_node.owner, "agent:lead-f-0001");

    // Snapshot validation (trunk/turn/version mismatch, symlink) + retention pinning + size cap.
    assert!(load_fork_prefix_snapshot(&expected_snap_path, "other", committed_turn_id).is_err());
    assert!(load_fork_prefix_snapshot(&expected_snap_path, "lead", "sess-lead-1:turn-9").is_err());
    let bad_ver_path = tmp.path().join("bad-ver.json");
    let mut bad_snap = snap.clone();
    bad_snap.version = FORK_PREFIX_SNAPSHOT_VERSION + 1;
    fs::write(&bad_ver_path, serde_json::to_vec(&bad_snap).unwrap()).unwrap();
    assert!(load_fork_prefix_snapshot(&bad_ver_path, "lead", committed_turn_id).is_err());
    #[cfg(unix)]
    {
        let link_path = tmp.path().join("snap-link.json");
        std::os::unix::fs::symlink(&expected_snap_path, &link_path).unwrap();
        assert!(load_fork_prefix_snapshot(&link_path, "lead", committed_turn_id).is_err());
    }

    let ret_root = tmp.path().join("ret-state");
    let pinned = BTreeSet::from(["s:turn-1".to_string()]);
    let mut written = Vec::new();
    for i in 1..=6 {
        let tid = format!("s:turn-{i}");
        let s = ForkPrefixSnapshot::capture("lead", &tid, Some("s"), &TurnState::default());
        let p = write_fork_prefix_snapshot(&s, None, Some(&ret_root), &pinned)
            .unwrap()
            .expect("written");
        written.push(p);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(written[0].is_file(), "pinned s:turn-1 must survive pruning");
    assert!(!written[1].exists(), "unpinned oldest s:turn-2 must be pruned");
    assert!(written[5].is_file(), "newest s:turn-6 must survive");

    let mut huge = ForkPrefixSnapshot::capture("lead", "s:turn-huge", Some("s"), &TurnState::default());
    huge.system_prompt = "x".repeat(MAX_FORK_PREFIX_SNAPSHOT_BYTES + 1);
    assert_eq!(
        write_fork_prefix_snapshot(&huge, None, Some(&ret_root), &BTreeSet::new()).unwrap(),
        None
    );
}

#[tokio::test]
async fn stale_cross_session_checkpoint_is_cold_trunk_and_fork_env_affinity_and_scrubbing() {
    if let Ok(mode) = std::env::var("IMP_TEST_FORK_ENV_MODE") {
        let tmp = TempDir::new().unwrap();
        let store = new_store();
        let state_dir = tmp.path().join("state");
        let gate = tmp.path().join("gate");
        let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
        let cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
        let h = build_harness(store.clone(), "lead", bin, state_dir.clone(), cfg, 4);
        match mode.as_str() {
            "trunk" => {
                upsert_standing_trunk(
                    &store,
                    "lead",
                    "lead",
                    Some("t1"),
                    Some("sess-env:turn-1"),
                    None,
                    &[],
                );
                let snap = ForkPrefixSnapshot::capture(
                    "lead",
                    "sess-env:turn-1",
                    Some("sess-env"),
                    &TurnState::default(),
                );
                let snap_path = write_fork_prefix_snapshot(
                    &snap,
                    None,
                    Some(&state_dir),
                    &BTreeSet::new(),
                )
                .unwrap()
                .unwrap();
                let w = emit_wake(&store, "lead", json!({ "node_id": "t2", "thread_id": "t2" }));
                let dec = h
                    .bridge
                    .role_fork()
                    .route_wake(&store, &h.spawn, "agent:lead", &w, Some(true), store.now_ms())
                    .await
                    .unwrap();
                let WakeForkDecision::Forked { fork_principal, .. } = dec else {
                    panic!("expected Forked, got {dec:?}");
                };
                assert_ne!(fork_principal, "lead-pinned");
                wait_until("fork t2 started", Duration::from_secs(5), || {
                    gate.join("started-t2").exists()
                })
                .await;
                let fenv = read_recorded_env(&gate, "t2");
                assert_eq!(fenv.get(ENV_SWARM_AGENT).map(String::as_str), Some("lead-pinned"));
                assert_eq!(fenv.get("IMP_SESSION_ID").map(String::as_str), Some("lead-pinned"));
                assert_eq!(
                    fenv.get(ENV_FORK_PREFIX_PATH).map(String::as_str),
                    Some(snap_path.to_string_lossy().as_ref())
                );

                // Non-fork child gets isolated SWARM_AGENT and spoofed IMP_FORK_PREFIX_PATH removed.
                h.spawn
                    .tool_spawn(AgentSpawnArgs {
                        target: Some(format!("{PROC_SCHEME}://worker-iso")),
                        principal: Some("worker-iso".into()),
                        role: Some("worker".into()),
                        prompt: Some("hi".into()),
                        env: Some(BTreeMap::from([(
                            ENV_FORK_PREFIX_PATH.to_string(),
                            "/tmp/spoofed-prefix.json".to_string(),
                        )])),
                        ..AgentSpawnArgs::default()
                    })
                    .await
                    .expect("spawn worker-iso");
                wait_until("worker-iso started", Duration::from_secs(5), || {
                    gate.join("started-unknown").exists()
                })
                .await;
                let wenv = read_recorded_env(&gate, "unknown");
                assert_eq!(wenv.get(ENV_SWARM_AGENT).map(String::as_str), Some("worker-iso"));
                assert_eq!(wenv.get("IMP_SESSION_ID").map(String::as_str), Some("worker-iso"));
                assert_eq!(wenv.get(ENV_FORK_PREFIX_PATH).map(String::as_str), Some(""));
                assert_eq!(wenv.get(ENV_FORK_OF).map(String::as_str), Some(""));
                fs::write(gate.join("release"), "ok").unwrap();
                wait_until("fork exited", Duration::from_secs(5), || {
                    h.bridge.role_fork().active_fork_count("lead", &h.spawn) == 0
                })
                .await;
            }
            "fork_parent" => {
                h.spawn
                    .tool_spawn(AgentSpawnArgs {
                        target: Some(format!("{PROC_SCHEME}://child-of-fork")),
                        principal: Some("child-of-fork".into()),
                        role: Some("worker".into()),
                        prompt: Some("hi".into()),
                        ..AgentSpawnArgs::default()
                    })
                    .await
                    .expect("spawn child-of-fork");
                wait_until("child-of-fork started", Duration::from_secs(5), || {
                    gate.join("started-unknown").exists()
                })
                .await;
                let cenv = read_recorded_env(&gate, "unknown");
                for key in [
                    ENV_FORK_OF,
                    ENV_FORK_PRINCIPAL,
                    ENV_FORK_TURN_ID,
                    ENV_FORK_ORIGIN_THREAD,
                    ENV_FORK_ORIGIN_NODE,
                    ENV_FORK_PREFIX_PATH,
                ] {
                    assert_eq!(cenv.get(key).map(String::as_str), Some(""), "{key} must be scrubbed");
                }
                assert_eq!(cenv.get(ENV_SWARM_AGENT).map(String::as_str), Some("child-of-fork"));
                fs::write(gate.join("release"), "ok").unwrap();
            }
            "trunk_unset_env" => {
                upsert_standing_trunk(
                    &store,
                    "lead",
                    "lead",
                    Some("t1"),
                    Some("sess-env:turn-1"),
                    None,
                    &[],
                );
                let snap = ForkPrefixSnapshot::capture(
                    "lead",
                    "sess-env:turn-1",
                    Some("sess-env"),
                    &TurnState::default(),
                );
                let _ = write_fork_prefix_snapshot(&snap, None, Some(&state_dir), &BTreeSet::new())
                    .unwrap()
                    .unwrap();
                let w = emit_wake(&store, "lead", json!({ "node_id": "t2", "thread_id": "t2" }));
                let dec = h
                    .bridge
                    .role_fork()
                    .route_wake(&store, &h.spawn, "agent:lead", &w, Some(true), store.now_ms())
                    .await
                    .unwrap();
                assert!(matches!(dec, WakeForkDecision::Forked { .. }), "dec={dec:?}");
                wait_until("fork t2 started", Duration::from_secs(5), || {
                    gate.join("started-t2").exists()
                })
                .await;
                let fenv = read_recorded_env(&gate, "t2");
                assert_eq!(
                    fenv.get(ENV_SWARM_AGENT).map(String::as_str),
                    Some("lead"),
                    "fork must unconditionally fall back SWARM_AGENT to trunk_bare when unset"
                );
                assert_eq!(
                    fenv.get("IMP_SESSION_ID").map(String::as_str),
                    Some("lead"),
                    "fork must align IMP_SESSION_ID with trunk_bare fallback when unset"
                );
                fs::write(gate.join("release"), "ok").unwrap();
                wait_until("fork exited", Duration::from_secs(5), || {
                    h.bridge.role_fork().active_fork_count("lead", &h.spawn) == 0
                })
                .await;
            }
            other => panic!("unexpected IMP_TEST_FORK_ENV_MODE={other}"),
        }
        return;
    }

    // Part A: stale cross-session checkpoint returns ColdTrunk until the new session commits.
    let tmp = TempDir::new().unwrap();
    let store = new_store();
    let gate = tmp.path().join("gate");
    let bin = write_gated_fake_imp(tmp.path(), &gate, true, 0);
    let cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
    let mut h = build_harness(store.clone(), "lead", bin, tmp.path().join("state"), cfg, 4);

    // Legacy actor (no META_LAST_COMMITTED_SESSION_ID) with stale `sess-old:turn-5`.
    upsert_standing_trunk(&store, "lead", "lead", Some("t1"), Some("sess-old:turn-5"), None, &[]);
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint { session_id: Some("sess-new".into()), ..TurnCheckpoint::default() },
    )
    .unwrap();
    let w1 = emit_wake(&store, "lead", json!({ "node_id": "t2", "thread_id": "t2" }));
    assert_eq!(
        h.bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:lead", &w1, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::ColdTrunk)
    );

    // Explicit META_LAST_COMMITTED_SESSION_ID = "sess-new", then `turn.start` opens "sess-new-2"
    // (even if Store META_SESSION_ID lags behind as "sess-new", local_session_id blocks the fork).
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-new".into()),
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    h.ctx.update_turn_state(|s| {
        s.plugin_state.insert("tape".into(), json!({ "session_id": "sess-new-2" }));
    });
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    h.ctx
        .dispatch_turn_event(
            Event::new("turn.start", json!({ "turn": 1, "thread_id": "t1", "node_id": "t1" })),
            1,
            &q,
            &stop,
        )
        .await
        .expect("dispatch turn.start");
    actor_patch_meta(
        &store,
        &Caller::agent("lead").unwrap(),
        "lead",
        vec![(META_SESSION_ID.into(), Some(json!("sess-new")))],
        None,
    )
    .unwrap();
    let w2 = emit_wake(&store, "lead", json!({ "node_id": "t3", "thread_id": "t3" }));
    assert_eq!(
        h.bridge
            .role_fork()
            .route_wake(&store, &h.spawn, "agent:lead", &w2, Some(true), store.now_ms())
            .await
            .unwrap(),
        WakeForkDecision::DeliverToTrunk(ForkSkipReason::ColdTrunk)
    );

    // Once `sess-new-2` commits turn 1, a concurrent human wake forks cleanly.
    record_actor_turn_checkpoint(
        &store,
        "lead",
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-new-2".into()),
            ..TurnCheckpoint::default()
        },
    )
    .unwrap();
    let w3 = emit_wake(&store, "lead", json!({ "node_id": "t4", "thread_id": "t4" }));
    let d3 = h
        .bridge
        .role_fork()
        .route_wake(&store, &h.spawn, "agent:lead", &w3, Some(true), store.now_ms())
        .await
        .unwrap();
    assert!(
        matches!(d3, WakeForkDecision::Forked { ref forked_from_turn_id, .. } if forked_from_turn_id == "sess-new-2:turn-1"),
        "expected fork from sess-new-2:turn-1, got {d3:?}"
    );
    fs::write(gate.join("release"), "ok").unwrap();
    wait_until("t4 fork exited", Duration::from_secs(5), || {
        h.bridge.role_fork().active_fork_count("lead", &h.spawn) == 0
    })
    .await;

    // Part B: run env-sensitive affinity & scrubbing checks in isolated child processes.
    let exe = std::env::current_exe().unwrap();
    let test_name = "stale_cross_session_checkpoint_is_cold_trunk_and_fork_env_affinity_and_scrubbing";
    let mut trunk_cmd = std::process::Command::new(&exe);
    trunk_cmd
        .args(["--exact", test_name, "--nocapture"])
        .env("IMP_TEST_FORK_ENV_MODE", "trunk")
        .env(ENV_SWARM_AGENT, "lead-pinned");
    for key in [
        ENV_FORK_OF,
        ENV_FORK_PRINCIPAL,
        ENV_FORK_TURN_ID,
        ENV_FORK_ORIGIN_THREAD,
        ENV_FORK_ORIGIN_NODE,
        ENV_FORK_PREFIX_PATH,
    ] {
        trunk_cmd.env_remove(key);
    }
    let out_trunk = trunk_cmd.output().expect("run trunk env child");
    assert!(
        out_trunk.status.success(),
        "trunk env child failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out_trunk.stdout),
        String::from_utf8_lossy(&out_trunk.stderr)
    );

    let out_fork = std::process::Command::new(&exe)
        .args(["--exact", test_name, "--nocapture"])
        .env("IMP_TEST_FORK_ENV_MODE", "fork_parent")
        .env(ENV_SWARM_AGENT, "lead-pinned")
        .env(ENV_FORK_OF, "lead")
        .env(ENV_FORK_PRINCIPAL, "lead-f-0001")
        .env(ENV_FORK_TURN_ID, "sess-old:turn-1")
        .env(ENV_FORK_ORIGIN_THREAD, "t-old")
        .env(ENV_FORK_ORIGIN_NODE, "n-old")
        .env(ENV_FORK_PREFIX_PATH, "/tmp/old-prefix.json")
        .output()
        .expect("run fork_parent env child");
    assert!(
        out_fork.status.success(),
        "fork_parent env child failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out_fork.stdout),
        String::from_utf8_lossy(&out_fork.stderr)
    );

    let mut unset_cmd = std::process::Command::new(&exe);
    unset_cmd
        .args(["--exact", test_name, "--nocapture"])
        .env("IMP_TEST_FORK_ENV_MODE", "trunk_unset_env")
        .env_remove(ENV_SWARM_AGENT);
    for key in [
        ENV_FORK_OF,
        ENV_FORK_PRINCIPAL,
        ENV_FORK_TURN_ID,
        ENV_FORK_ORIGIN_THREAD,
        ENV_FORK_ORIGIN_NODE,
        ENV_FORK_PREFIX_PATH,
    ] {
        unset_cmd.env_remove(key);
    }
    let out_unset = unset_cmd.output().expect("run trunk_unset_env child");
    assert!(
        out_unset.status.success(),
        "trunk_unset_env child failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out_unset.stdout),
        String::from_utf8_lossy(&out_unset.stderr)
    );
}

#[tokio::test]
async fn trunk_vs_fork_serialized_request_prefix_parity_with_skills_taint_and_post_turn_start_guard()
{
    use impromptu_turn::{
        ContextTurnExt, DoorClass, Message, Model, ModelReply, StatePatch, StreamChunk, ToolCall,
        Turn,
    };

    type CapturedRequests = Arc<Mutex<Vec<Vec<u8>>>>;

    #[derive(Clone)]
    struct SerializedCaptureModel {
        replies: Arc<Mutex<std::collections::VecDeque<ModelReply>>>,
        captured: CapturedRequests,
    }
    impl SerializedCaptureModel {
        fn new(replies: Vec<ModelReply>) -> (Arc<Self>, CapturedRequests) {
            let captured = Arc::new(Mutex::new(Vec::new()));
            (
                Arc::new(Self {
                    replies: Arc::new(Mutex::new(replies.into_iter().collect())),
                    captured: Arc::clone(&captured),
                }),
                captured,
            )
        }
    }
    #[async_trait::async_trait]
    impl Model for SerializedCaptureModel {
        async fn complete(
            &self,
            msgs: &[Message],
            tools: &[Value],
            _stream: &mut (dyn FnMut(StreamChunk) + Send),
        ) -> Result<ModelReply, String> {
            let system = msgs.first().filter(|m| m.role == "system").map(|m| m.content.as_str()).unwrap_or("");
            let wire_req = json!({
                "system": system,
                "tools": tools,
                "messages": msgs,
            });
            self.captured.lock().unwrap().push(serde_json::to_vec(&wire_req).unwrap());
            Ok(self.replies.lock().unwrap().pop_front().unwrap_or_default())
        }
    }

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("parity.db");
    let imp_state_dir = tmp.path().join("xdg").join("impromptu");
    fs::create_dir_all(&imp_state_dir).unwrap();
    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            r#"
[store]
path = "{}"
watch = false

[swarm.pools.lead]
lifecycle = "standing"
max_forks = 2
"#,
            db_path.display()
        ),
    );
    let store = open_store_path(&db_path).unwrap();
    configure_swarm_store(&store);
    upsert_standing_trunk(&store, "lead", "lead", None, None, None, &[]);

    let trunk_skills_sync = json!({
        "frozen_index": "## Available Skills\n- core-skill\n- ui-skill",
        "frozen_pinned": "<pinned_skills>\n<pinned_skill name=\"flywheel\"/>\n</pinned_skills>",
        "frozen_pinned_names": ["flywheel"],
        "frozen_pinned_digest": "sha256:abc123",
    });
    let trunk_skills_state = json!({ "loaded_count": 2, "pinned_skills": ["flywheel"] });
    let trunk_skills_loaded = json!({ "loaded": ["core-skill", "ui-skill"], "matched": [] });
    let trunk_skills_guard = json!({ "rules": {} });

    let make_tool = |name: &str, door: DoorClass, reply: &'static str| {
        Func::tool(
            json!({
                "name": name,
                "description": format!("tool {name}"),
                "parameters": { "type": "object", "properties": {} },
            }),
            move |_inp: Input| async move { Ok(Output::text(reply)) },
        )
        .with_door(door)
    };

    let build_ctx = |principal: &str,
                     model: Arc<SerializedCaptureModel>,
                     bm: &BranchMode,
                     session: &str,
                     is_trunk: bool,
                     mutate_post_turn_start: bool|
     -> (Context, PathBuf) {
        let mut ctx = Context::with_model(model);
        Turn::default().register(&mut ctx);
        ctx.set_system_prompt(if is_trunk {
            "Static lead prompt.".to_string()
        } else {
            format!("Divergent fork prompt for {principal}.")
        });
        wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                cfg_path: Some(&cfg_path),
                principal: Some(principal),
                role: Some("lead"),
                force_keep_alive_watch: false,
                ..StoreWiringOpts::default()
            },
        )
        .expect("wire store");

        ctx.tool(make_tool("shared_ping", DoorClass::Read, "pong"));
        ctx.tool(make_tool("shared_edit", DoorClass::TwoWay, "edited"));
        if is_trunk {
            ctx.tool(make_tool("ui_construct", DoorClass::Read, "ui-ok"));
            ctx.tool(make_tool("cron_trigger_create", DoorClass::TwoWay, "cron-ok"));
        }

        let sync_clone = trunk_skills_sync.clone();
        let st_clone = trunk_skills_state.clone();
        let loaded_clone = trunk_skills_loaded.clone();
        let guard_clone = trunk_skills_guard.clone();
        ctx.func(Func::on("test.skills_parity", ["turn.start"], move |inp, _| {
            let sync_clone = sync_clone.clone();
            let st_clone = st_clone.clone();
            let loaded_clone = loaded_clone.clone();
            let guard_clone = guard_clone.clone();
            async move {
                let mut psp = BTreeMap::new();
                if is_trunk {
                    psp.insert("skills.sync".into(), sync_clone);
                    psp.insert("skills".into(), st_clone);
                    psp.insert("skills.loaded".into(), loaded_clone);
                    psp.insert("skills.guard".into(), guard_clone);
                    psp.insert("skills.config".into(), json!({ "role": "lead", "scope": "trunk" }));
                    Ok(Output::default().with_patch(StatePatch {
                        append_system: Some("### Available Skills\n- core-skill\n- ui-skill".into()),
                        tainted: Some(true),
                        plugin_state_patch: psp,
                        ..StatePatch::default()
                    }))
                } else {
                    // Simulate divergent fork skill catalog & config before `actor_bridge.fork_tail`
                    // hydrates `ForkPrefixSnapshot` at `priority = i32::MAX`. Real `oop.skills`
                    // only initializes `skills.sync` when `existing_sync` is `None` (first turn).
                    let first_turn = inp.seq <= 1;
                    if first_turn {
                        psp.insert(
                            "skills.sync".into(),
                            json!({ "frozen_index": "## Divergent Fork Skills\n- wrong-skill" }),
                        );
                    }
                    psp.insert("skills.config".into(), json!({ "role": "lead", "scope": "fork-local" }));
                    Ok(Output::default().with_patch(StatePatch {
                        append_system: if first_turn {
                            Some("### Divergent Fork Skills\n- wrong-skill".into())
                        } else {
                            None
                        },
                        plugin_state_patch: psp,
                        ..StatePatch::default()
                    }))
                }
            }
        }));

        if mutate_post_turn_start {
            ctx.func(Func::on("test.drift_injector", ["step.start"], |_inp, _| async move {
                Ok(Output::default().with_patch(StatePatch {
                    append_system: Some("UNEXPECTED_DRIFT".into()),
                    ..StatePatch::default()
                }))
            }));
        }

        bm.apply(&mut ctx);
        let (tape_path, tape) =
            bm.tape_run(&imp_state_dir, session).into_tape().expect("into_tape");
        let mut ts = ctx.turn_state();
        ts.plugin_state.insert(
            "tape".into(),
            json!({
                "session_id": session,
                "path": tape_path.to_string_lossy().into_owned(),
            }),
        );
        ctx.set_turn_state(ts);
        tape.attach(&mut ctx);

        let spawn = Spawn::new(SpawnConfig {
            self_principal: principal.to_string(),
            default_scheme: PROC_SCHEME.into(),
            state_dir: Some(tmp.path().join(format!("spawn-{principal}"))),
            ..SpawnConfig::default()
        });
        let bridge = ActorBridge::new(ActorBridgeConfig {
            store: store.clone(),
            extra_stores: Vec::new(),
            spawn: spawn.handle(),
            default_model: None,
            config_path: Some(cfg_path.clone()),
            store_socket: None,
            store_secret: None,
            auth_scope: None,
            human_sink: None,
            poll_control_events: false,
        });
        spawn.register(&mut ctx).unwrap();
        bridge.register(&mut ctx).unwrap();
        (ctx, tape_path)
    };

    // 1. Run trunk Turn 1 (tainted = true! `apply_tool_policy_now` strips TwoWay tools on a normal
    //    unpinned run, wait: verify trunk itself vs fork uses identical committed wire state!).
    let (trunk_model, trunk_captured) = SerializedCaptureModel::new(vec![
        ModelReply { text: "trunk turn 1".into(), ..ModelReply::default() },
        ModelReply { text: "trunk turn 2".into(), ..ModelReply::default() },
    ]);
    let (mut trunk_ctx, trunk_tape_path) =
        build_ctx("lead", trunk_model, &BranchMode::Fresh, "sess-parity", true, false);
    let run_turn2 = Arc::new(tokio::sync::Notify::new());
    let run_turn2_c = Arc::clone(&run_turn2);
    trunk_ctx.source(move |sink, _| {
        let run_turn2_c = Arc::clone(&run_turn2_c);
        async move {
            sink.push(Event::new("external", json!({ "source": "u", "text": "hello trunk" })));
            run_turn2_c.notified().await;
            sink.push(Event::new("external", json!({ "source": "u", "text": "trunk turn 2" })));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    let trunk_runner = tokio::spawn(async move { trunk_ctx.run().await });

    let committed_turn_id = "sess-parity:turn-1";
    wait_until("trunk committed turn 1", Duration::from_secs(5), || {
        actor_get(&store, "lead")
            .ok()
            .flatten()
            .and_then(|a| {
                a.meta.get(META_LAST_COMMITTED_TURN_ID).and_then(Value::as_str).map(str::to_string)
            })
            .as_deref()
            == Some(committed_turn_id)
    })
    .await;

    let snap_path = fork_prefix_snapshot_path(&imp_state_dir, "lead", committed_turn_id);
    let snap = load_fork_prefix_snapshot(&snap_path, "lead", committed_turn_id).unwrap();
    assert!(snap.tainted, "snapshot must record trunk tainted=true");
    assert_eq!(snap.skills_state.get("skills.sync"), Some(&trunk_skills_sync));
    assert_eq!(snap.skills_state.get("skills"), Some(&trunk_skills_state));
    assert_eq!(snap.skills_state.get("skills.loaded"), Some(&trunk_skills_loaded));
    assert_eq!(snap.skills_state.get("skills.guard"), Some(&trunk_skills_guard));
    assert!(!snap.skills_state.contains_key("skills.config"));

    run_turn2.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), trunk_runner)
        .await
        .expect("trunk done")
        .unwrap()
        .expect("trunk run ok");
    let t_bytes = trunk_captured.lock().unwrap().clone();
    assert_eq!(t_bytes.len(), 2);
    let trunk_req2: Value = serde_json::from_slice(&t_bytes[1]).unwrap();

    // 2. Register and run ephemeral fork `lead-f-0001` from committed snapshot.
    actor_upsert(
        &store,
        &Caller::human("admin").unwrap(),
        ActorUpsertReq {
            id: Some("lead-f-0001".into()),
            tags: vec!["ephemeral".into(), "fork_of:lead".into(), "role:lead".into()],
            meta: Some(json!({
                "ephemeral": true,
                META_FORK_OF: "lead",
                META_FORK_ORIGIN_THREAD: "t-parity",
                META_FORKED_FROM_TURN_ID: committed_turn_id,
            })),
            ..ActorUpsertReq::default()
        },
    )
    .unwrap();
    let direct_spec = format!("{}@{committed_turn_id}", trunk_tape_path.display());
    let fork_bm = BranchMode::resolve(&imp_state_dir, None, Some(&direct_spec)).unwrap();

    let (fork_model, fork_captured) = SerializedCaptureModel::new(vec![
        ModelReply {
            calls: vec![
                ToolCall { id: "c-ui".into(), name: "ui_construct".into(), args: json!({}), signature: None },
                ToolCall { id: "c-edit".into(), name: "shared_edit".into(), args: json!({}), signature: None },
                ToolCall { id: "c-ping".into(), name: "shared_ping".into(), args: json!({}), signature: None },
            ],
            ..ModelReply::default()
        },
        ModelReply { text: "fork done 1".into(), ..ModelReply::default() },
        ModelReply { text: "fork done 2".into(), ..ModelReply::default() },
    ]);
    let (mut fork_ctx, _) =
        build_ctx("lead-f-0001", fork_model, &fork_bm, "sess-fork-parity", false, false);
    let wake = emit_wake(&store, "lead", json!({ "node_id": "t-parity", "thread_id": "t-parity" }));
    let fork_prompt = format_fork_wake_prompt(
        &wake,
        "t-parity",
        Some("t-parity"),
        "lead",
        "lead-f-0001",
        committed_turn_id,
    );
    fork_ctx.source(move |sink, _| {
        let p = fork_prompt.clone();
        async move {
            sink.push(Event::new("external", json!({ "source": "cli", "text": p })));
            sink.push(Event::new("external", json!({ "source": "cli", "text": "fork turn 2" })));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    fork_ctx.run().await.expect("fork run ok");

    let f_bytes = fork_captured.lock().unwrap().clone();
    assert_eq!(f_bytes.len(), 3, "fork turn1-s1, turn1-s2, turn2");
    let k = snap.messages.len();
    for (idx, label) in [(0usize, "fork turn1-s1"), (2usize, "fork turn2")] {
        let freq: Value = serde_json::from_slice(&f_bytes[idx]).unwrap();
        let trunk_prefix = json!({
            "system": trunk_req2["system"],
            "tools": trunk_req2["tools"],
            "messages": trunk_req2["messages"].as_array().unwrap()[..k],
        });
        let fork_prefix = json!({
            "system": freq["system"],
            "tools": freq["tools"],
            "messages": freq["messages"].as_array().unwrap()[..k],
        });
        assert_eq!(
            serde_json::to_vec(&fork_prefix).unwrap(),
            serde_json::to_vec(&trunk_prefix).unwrap(),
            "{label}: serialized (system, tools, messages[0..k]) must be 100% byte-identical to trunk"
        );
    }

    // Verify wire tools preserved all trunk tools despite taint, while call-time enforced both
    // host-only/missing tools (`ui_construct`) and tainted `TwoWay` tools (`shared_edit`).
    let freq_s2: Value = serde_json::from_slice(&f_bytes[1]).unwrap();
    let s2_msgs = freq_s2["messages"].as_array().unwrap();
    let res_entries: Vec<&Value> = s2_msgs
        .iter()
        .skip(k)
        .filter_map(|m| m.get("results").and_then(Value::as_array))
        .flatten()
        .collect();
    let find_err = |id: &str| -> String {
        res_entries
            .iter()
            .find(|r| r.get("id").and_then(Value::as_str) == Some(id))
            .and_then(|r| r.get("output"))
            .and_then(|o| o.get("Err"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("expected Err for {id}, got {res_entries:?}"))
            .to_string()
    };
    let ui_err = find_err("c-ui");
    assert!(
        ui_err.contains("only available on the standing 'lead' host process")
            || ui_err.contains("tainted turn restricts"),
        "unexpected c-ui err: {ui_err}"
    );
    let edit_err = find_err("c-edit");
    assert!(
        edit_err.contains("tainted turn restricts 'shared_edit'"),
        "unexpected c-edit err: {edit_err}"
    );
    let ping_ok = res_entries
        .iter()
        .find(|r| r.get("id").and_then(Value::as_str) == Some("c-ping"))
        .and_then(|r| r.get("output"))
        .and_then(|o| o.get("Ok"))
        .and_then(Value::as_str);
    assert_eq!(ping_ok, Some("pong"));

    // Verify `skills` state hydrated verbatim from trunk while `skills.config` stayed fork-local.
    let fts = fork_ctx.turn_state();
    assert_eq!(fts.plugin_state.get("skills.sync"), Some(&trunk_skills_sync));
    assert_eq!(fts.plugin_state.get("skills"), Some(&trunk_skills_state));
    assert_eq!(fts.plugin_state.get("skills.loaded"), Some(&trunk_skills_loaded));
    assert_eq!(fts.plugin_state.get("skills.guard"), Some(&trunk_skills_guard));
    assert_eq!(
        fts.plugin_state.get("skills.config"),
        Some(&json!({ "role": "lead", "scope": "fork-local" }))
    );

    // 3. Post-turn.start parity guard aborts before issuing any model call if prefix drifts.
    actor_upsert(
        &store,
        &Caller::human("admin").unwrap(),
        ActorUpsertReq {
            id: Some("lead-f-0002".into()),
            tags: vec!["ephemeral".into(), "fork_of:lead".into(), "role:lead".into()],
            meta: Some(json!({
                "ephemeral": true,
                META_FORK_OF: "lead",
                META_FORK_ORIGIN_THREAD: "t-drift",
                META_FORKED_FROM_TURN_ID: committed_turn_id,
            })),
            ..ActorUpsertReq::default()
        },
    )
    .unwrap();
    let (drift_model, drift_captured) = SerializedCaptureModel::new(vec![ModelReply {
        text: "must never be called".into(),
        ..ModelReply::default()
    }]);
    let (mut drift_ctx, _) =
        build_ctx("lead-f-0002", drift_model, &fork_bm, "sess-fork-drift", false, true);
    let drift_prompt = format_fork_wake_prompt(
        &wake,
        "t-drift",
        Some("t-drift"),
        "lead",
        "lead-f-0002",
        committed_turn_id,
    );
    drift_ctx.source(move |sink, _| {
        let p = drift_prompt.clone();
        async move {
            sink.push(Event::new("external", json!({ "source": "cli", "text": p })));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    let drift_err = drift_ctx
        .run()
        .await
        .expect_err("post-turn.start prefix drift guard must abort turn before model call");
    assert!(
        drift_err.contains("prefix-fork drift detected post-turn.start"),
        "unexpected drift abort error: {drift_err}"
    );
    assert!(
        drift_captured.lock().unwrap().is_empty(),
        "post-turn.start prefix drift guard must block model call before sending busted prefix"
    );
}
