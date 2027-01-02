//! Behavioral regression tests for cache-first two-tier standing dispatch:
//! Tier 1 (same-thread mid-turn steering & turn-boundary coalescing on the warm session)
//! and Tier 2 (bounded, thread-affine overflow sessions with OOO cursor persistence and
//! automatic idle reclaim).

use async_trait::async_trait;
use impromptu_agents::wire::{
    AgentCapabilities, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy,
    CancelReason, DefaultAgentPreset, DoorClass, InteractionDecision, InteractionPayload,
    InteractionRequest, RuntimeSessionHandle, SessionIsolation, SessionOpenMode, SessionStatus,
    SteerInput, TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput,
};
use impromptu_agents::{
    load_standing_state, register_agent_graph_schemas, request_standing_turn_cancel,
    set_standing_manually_stopped, AgentCoordinator, AgentEventSink, AgentRuntime, AgentsConfigSet,
    CoordinatorBridgeConfig, StandingDispatchPolicy, StandingSupervisor, StandingSupervisorConfig,
    EVENT_WAKE_DELIVER,
};
use impromptu_core::state::{Caller, CommitOp, Handle, StoreEvent};
use impromptu_store::{host_protected_writes_rules, in_memory_store, ProtectedWrites, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::oneshot;

#[derive(Clone, Debug)]
struct OpenRec {
    session_id: String,
    runtime_session_id: String,
    system_prompt_append: Option<String>,
}

#[derive(Clone, Debug)]
struct TurnRec {
    runtime_session_id: String,
    turn_id: String,
    prompt: String,
}

#[derive(Clone, Debug)]
struct SteerRec {
    runtime_session_id: String,
    turn_id: String,
    prompt: String,
}

struct ControlledRuntime {
    desc: AgentRuntimeDescriptor,
    next_perm: AtomicU64,
    active_sessions: AtomicUsize,
    peak_sessions: AtomicUsize,
    opens: Mutex<Vec<OpenRec>>,
    closes: Mutex<Vec<String>>,
    open_errors: Mutex<VecDeque<String>>,
    steer_errors: Mutex<VecDeque<String>>,
    sinks: Mutex<BTreeMap<String, AgentEventSink>>,
    turns: Mutex<Vec<TurnRec>>,
    steers: Mutex<Vec<SteerRec>>,
    cancels: Mutex<Vec<(String, CancelReason)>>,
    interaction_waiters: Mutex<BTreeMap<String, oneshot::Sender<InteractionDecision>>>,
}

impl ControlledRuntime {
    fn new(can_steer: bool) -> Arc<Self> {
        Arc::new(Self {
            desc: AgentRuntimeDescriptor {
                runtime_id: "alpha".into(),
                display_name: "Controlled Alpha".into(),
                provider_family: "synthetic".into(),
                runtime_version: Some("1.0.0".into()),
                capabilities: AgentCapabilities {
                    resume: true,
                    steer: can_steer,
                    cancel: true,
                    mcp_attach: true,
                    interactive_permissions: true,
                    interactive_questions: true,
                    interactive_elicitation: true,
                    ..Default::default()
                },
                config_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {}
                }),
                default_config: json!({}),
                default_preset: DefaultAgentPreset {
                    agent_id: "alpha".into(),
                    display_name: Some("Controlled Alpha".into()),
                    model: Some("alpha-pro".into()),
                    mcp_capabilities: vec!["store".into(), "swarm".into(), "tasks".into()],
                    isolation: SessionIsolation::Shared,
                    tool_policy: AgentToolPolicy::default(),
                    ..Default::default()
                },
            },
            next_perm: AtomicU64::new(0),
            active_sessions: AtomicUsize::new(0),
            peak_sessions: AtomicUsize::new(0),
            opens: Mutex::new(Vec::new()),
            closes: Mutex::new(Vec::new()),
            open_errors: Mutex::new(VecDeque::new()),
            steer_errors: Mutex::new(VecDeque::new()),
            sinks: Mutex::new(BTreeMap::new()),
            turns: Mutex::new(Vec::new()),
            steers: Mutex::new(Vec::new()),
            cancels: Mutex::new(Vec::new()),
            interaction_waiters: Mutex::new(BTreeMap::new()),
        })
    }

    fn opens(&self) -> Vec<OpenRec> {
        self.opens.lock().unwrap().clone()
    }

    fn turns(&self) -> Vec<TurnRec> {
        self.turns.lock().unwrap().clone()
    }

    fn steers(&self) -> Vec<SteerRec> {
        self.steers.lock().unwrap().clone()
    }

    fn find_turn(&self, needle: &str) -> Option<TurnRec> {
        self.turns
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.prompt.contains(needle))
            .cloned()
    }

    async fn complete_turn(&self, rsid: &str, turn_id: &str, message: Option<&str>) {
        let sink = self
            .sinks
            .lock()
            .unwrap()
            .get(rsid)
            .cloned()
            .expect("live session sink");
        sink.emit(
            Some(turn_id),
            AgentEvent::TurnCompleted {
                turn_id: turn_id.to_string(),
                status: TurnCompletionStatus::Completed,
                message: message.map(str::to_string),
                stop_reason: Some("end_turn".into()),
                error: None,
                usage: None,
                checkpoint: None,
            },
        )
        .await
        .expect("emit TurnCompleted");
    }

    async fn fail_turn(&self, rsid: &str, turn_id: &str, code: TurnFailureCode, msg: &str) {
        let sink = self
            .sinks
            .lock()
            .unwrap()
            .get(rsid)
            .cloned()
            .expect("live session sink");
        sink.emit(
            Some(turn_id),
            AgentEvent::TurnCompleted {
                turn_id: turn_id.to_string(),
                status: TurnCompletionStatus::Failed,
                message: None,
                stop_reason: Some("error".into()),
                error: Some(TurnFailure::new(code, msg)),
                usage: None,
                checkpoint: None,
            },
        )
        .await
        .expect("emit failed TurnCompleted");
    }

    async fn emit_permission(&self, rsid: &str, turn_id: &str, cmd: &str) -> String {
        let n = self.next_perm.fetch_add(1, Ordering::Relaxed) + 1;
        let iid = format!("perm_{n}");
        let (tx, _rx) = oneshot::channel();
        self.interaction_waiters
            .lock()
            .unwrap()
            .insert(iid.clone(), tx);
        let sink = self
            .sinks
            .lock()
            .unwrap()
            .get(rsid)
            .cloned()
            .expect("live session sink");
        let request = InteractionRequest {
            interaction_id: iid.clone(),
            title: format!("Run {cmd}"),
            timeout_ms: Some(120_000),
            payload: InteractionPayload::Permission {
                tool_name: "Bash".into(),
                door: DoorClass::OneWay,
                scope: Some(format!("exact:{cmd}")),
                input_preview: json!({ "command": cmd }),
                reason: None,
            },
        };
        sink.emit(Some(turn_id), AgentEvent::InteractionRequested { request })
            .await
            .expect("emit InteractionRequested");
        iid
    }
}

#[async_trait]
impl AgentRuntime for ControlledRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.desc
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        if let Some(err) = self.open_errors.lock().unwrap().pop_front() {
            return Err(err);
        }
        static NEXT_RSID: AtomicU64 = AtomicU64::new(0);
        let rsid = match &spec.open_mode {
            SessionOpenMode::Resume { runtime_session_id } => runtime_session_id.clone(),
            _ => format!("rs-{}", NEXT_RSID.fetch_add(1, Ordering::Relaxed) + 1),
        };
        let cur = self.active_sessions.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_sessions.fetch_max(cur, Ordering::SeqCst);
        self.sinks.lock().unwrap().insert(rsid.clone(), events);
        self.opens.lock().unwrap().push(OpenRec {
            session_id: spec.session_id,
            runtime_session_id: rsid.clone(),
            system_prompt_append: spec.system_prompt_append,
        });
        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model: spec.model.or_else(|| Some("alpha-pro".into())),
            resolved_account_id: None,
            initial_checkpoint: None,
        })
    }

    async fn start_turn(&self, runtime_session_id: &str, input: TurnInput) -> Result<(), String> {
        if !self.sinks.lock().unwrap().contains_key(runtime_session_id) {
            return Err(format!("unknown session '{runtime_session_id}'"));
        }
        self.turns.lock().unwrap().push(TurnRec {
            runtime_session_id: runtime_session_id.to_string(),
            turn_id: input.turn_id,
            prompt: input.prompt,
        });
        Ok(())
    }

    async fn steer_turn(&self, runtime_session_id: &str, input: SteerInput) -> Result<(), String> {
        if !self.desc.capabilities.steer {
            return Err("runtime 'alpha' does not support steer".into());
        }
        if let Some(err) = self.steer_errors.lock().unwrap().pop_front() {
            return Err(err);
        }
        self.steers.lock().unwrap().push(SteerRec {
            runtime_session_id: runtime_session_id.to_string(),
            turn_id: input.turn_id,
            prompt: input.prompt,
        });
        Ok(())
    }

    async fn cancel_turn(&self, rsid: &str, reason: CancelReason) -> Result<(), String> {
        self.cancels
            .lock()
            .unwrap()
            .push((rsid.to_string(), reason));
        Ok(())
    }

    async fn reply_interaction(
        &self,
        _rsid: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        if let Some(tx) = self
            .interaction_waiters
            .lock()
            .unwrap()
            .remove(&decision.interaction_id)
        {
            let _ = tx.send(decision);
        }
        Ok(())
    }

    async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        if self
            .sinks
            .lock()
            .unwrap()
            .remove(runtime_session_id)
            .is_some()
        {
            self.active_sessions.fetch_sub(1, Ordering::SeqCst);
        }
        self.closes
            .lock()
            .unwrap()
            .push(runtime_session_id.to_string());
        Ok(())
    }
}

fn make_store() -> Arc<Store> {
    let store = Arc::new(
        in_memory_store()
            .with_protected_writes(ProtectedWrites::from(host_protected_writes_rules())),
    );
    store
        .register_graph_schemas(register_agent_graph_schemas)
        .unwrap();
    store
}

fn make_coord(store: Arc<Store>, rt_root: &Path) -> Arc<AgentCoordinator> {
    Arc::new(
        AgentCoordinator::with_bridge_config(
            store,
            Caller::agent("agents").unwrap(),
            AgentsConfigSet::default(),
            CoordinatorBridgeConfig {
                runtime_root: Some(rt_root.to_path_buf()),
                ..Default::default()
            },
        )
        .unwrap(),
    )
}

fn lead_toml(work: &Path) -> String {
    format!(
        r#"
[plugins.agents]
file_checkpoints_enabled = false

[agents.lead-profile]
runtime = "alpha"
display_name = "Alpha Lead"
mcp_capabilities = ["store", "swarm", "tasks"]

[deploy.alpha-lead]
type = "lead-profile"
principal = "lead"
handles = ["role:lead"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 50, max_backoff_ms = 200 }}
"#,
        work.display()
    )
}

fn fast_cfg(dir: &Path) -> StandingSupervisorConfig {
    StandingSupervisorConfig {
        poll_interval: Duration::from_millis(15),
        heartbeat_interval: Duration::from_millis(500),
        close_timeout: Duration::from_millis(500),
        default_cwd: Some(dir.to_path_buf()),
        config_dir: Some(dir.to_path_buf()),
    }
}

fn post_msg(store: &Store, id: &str, text: &str, parent: Option<&str>) -> u64 {
    let human = Caller::human("owner").unwrap();
    let mut body = json!({ "body": text, "channel": "main", "created_at": 1000 });
    let mut ops = Vec::new();
    if let Some(p) = parent {
        body["thread_id"] = json!(p);
        body["parent_id"] = json!(p);
    }
    ops.push(CommitOp::PutNode {
        id: Some(id.into()),
        tags: vec!["message".into(), "channel:main".into()],
        owner: human.principal.clone(),
        body,
    });
    if let Some(p) = parent {
        ops.push(CommitOp::PutEdge {
            src: id.into(),
            dst: Handle::Node(p.into()),
            kind: Some("replies_to".into()),
            actor: human.principal.clone(),
        });
    }
    let res = store.commit_as(&human, &[], &ops).unwrap();
    res.events.first().map_or(0, |e| e.seq)
}

fn emit_human_wake(store: &Store, node_id: &str, source_seq: u64, summary: &str) -> StoreEvent {
    let router = Caller::agent("router").unwrap();
    store
        .emit_event(
            &router,
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "actor": "human:owner",
                "reason": "human_post",
                "node_id": node_id,
                "source_seq": source_seq,
                "summary": summary,
            })),
        )
        .unwrap()
}

async fn wait_until<F: FnMut() -> bool>(label: &str, timeout: Duration, mut pred: F) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {label}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_thread_followups_steer_mid_turn_into_same_warm_session() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("ws");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let s1 = post_msg(&store, "msg-a1", "FIRST_A", None);
    let s2 = post_msg(&store, "msg-a2", "FOLLOW_A2", Some("msg-a1"));
    let s3 = post_msg(&store, "msg-a3", "FOLLOW_A3", Some("msg-a1"));

    let cfg = AgentsConfigSet::from_toml_str(&lead_toml(&work)).unwrap();
    let rt = ControlledRuntime::new(true);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(Arc::clone(&coord), fast_cfg(tmp.path()));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("primary open", Duration::from_secs(3), || {
        !rt.opens().is_empty()
    })
    .await;
    let rsid = rt.opens()[0].runtime_session_id.clone();

    let w1 = emit_human_wake(&store, "msg-a1", s1, "FIRST_A");
    wait_until("turn 1 started", Duration::from_secs(3), || {
        rt.find_turn("FIRST_A").is_some()
    })
    .await;
    let t1 = rt.find_turn("FIRST_A").unwrap();

    // Two same-thread follow-ups arrive while turn 1 is actively running.
    let _w2 = emit_human_wake(&store, "msg-a2", s2, "FOLLOW_A2");
    let w3 = emit_human_wake(&store, "msg-a3", s3, "FOLLOW_A3");
    wait_until(
        "follow-ups steered mid-turn",
        Duration::from_secs(1),
        || {
            let joined: String = rt.steers().into_iter().map(|s| s.prompt).collect();
            joined.contains("FOLLOW_A2") && joined.contains("FOLLOW_A3")
        },
    )
    .await;

    for st in rt.steers() {
        assert_eq!(st.runtime_session_id, rsid);
        assert_eq!(st.turn_id, t1.turn_id);
    }
    assert_eq!(rt.opens().len(), 1, "zero overflow sessions spawned");
    assert_eq!(rt.turns().len(), 1, "no second turn started");
    assert!(
        load_standing_state(store.as_ref(), "lead", "alpha-lead")
            .unwrap()
            .unwrap()
            .wake_cursor
            < w1.seq,
        "cursor must stay behind active turn until completion"
    );

    wait_until(
        "active_nodes includes steered wakes",
        Duration::from_secs(2),
        || {
            store.node_get("agent:lead").unwrap().is_some_and(|n| {
                n.body["meta"]["active_nodes"]
                    .as_array()
                    .is_some_and(|arr| {
                        let ids: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                        ids.contains(&"msg-a1")
                            && ids.contains(&"msg-a2")
                            && ids.contains(&"msg-a3")
                    })
            })
        },
    )
    .await;

    rt.complete_turn(&rsid, &t1.turn_id, Some("handled all three"))
        .await;
    wait_until("cursor advances through w3", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w3.seq))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        rt.turns().len(),
        1,
        "steered wakes must not re-run as extra turns"
    );
    assert_eq!(rt.opens().len(), 1);
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_steerable_same_thread_followups_coalesce_into_single_followup_turn() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("ws");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let s1 = post_msg(&store, "msg-a1", "FIRST_A", None);
    let s2 = post_msg(&store, "msg-a2", "COALESCE_1", Some("msg-a1"));
    let s3 = post_msg(&store, "msg-a3", "COALESCE_2", Some("msg-a1"));
    let s4 = post_msg(&store, "msg-a4", "COALESCE_3", Some("msg-a1"));

    let cfg = AgentsConfigSet::from_toml_str(&lead_toml(&work)).unwrap();
    let rt = ControlledRuntime::new(false);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(Arc::clone(&coord), fast_cfg(tmp.path()));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("primary open", Duration::from_secs(3), || {
        !rt.opens().is_empty()
    })
    .await;
    let rsid = rt.opens()[0].runtime_session_id.clone();

    let _w1 = emit_human_wake(&store, "msg-a1", s1, "FIRST_A");
    wait_until("turn 1 started", Duration::from_secs(3), || {
        rt.find_turn("FIRST_A").is_some()
    })
    .await;
    let t1 = rt.find_turn("FIRST_A").unwrap();

    let _w2 = emit_human_wake(&store, "msg-a2", s2, "COALESCE_1");
    let _w3 = emit_human_wake(&store, "msg-a3", s3, "COALESCE_2");
    let w4 = emit_human_wake(&store, "msg-a4", s4, "COALESCE_3");
    wait_until("all 3 follow-ups queued", Duration::from_secs(3), || {
        sup.statuses().first().is_some_and(|s| s.queued_wakes == 4)
    })
    .await;
    assert!(rt.steers().is_empty());
    assert_eq!(rt.opens().len(), 1);

    rt.complete_turn(&rsid, &t1.turn_id, Some("done 1")).await;
    wait_until("turn 2 started", Duration::from_secs(3), || {
        rt.turns().len() >= 2
    })
    .await;
    let t2 = rt.turns()[1].clone();
    assert_eq!(t2.runtime_session_id, rsid);
    let p1 = t2.prompt.find("COALESCE_1").expect("COALESCE_1 in turn 2");
    let p2 = t2
        .prompt
        .find("COALESCE_2")
        .expect("COALESCE_2 coalesced into turn 2");
    let p3 = t2
        .prompt
        .find("COALESCE_3")
        .expect("COALESCE_3 coalesced into turn 2");
    assert!(
        p1 < p2 && p2 < p3,
        "coalesced wakes must preserve FIFO order"
    );

    rt.complete_turn(&rsid, &t2.turn_id, Some("done 2-4")).await;
    wait_until("cursor advances through w4", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w4.seq))
    })
    .await;
    assert_eq!(
        rt.turns().len(),
        2,
        "3 follow-ups must run as 1 coalesced turn, not 3"
    );
    assert_eq!(rt.opens().len(), 1, "zero overflow sessions spawned");
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_policy_overflows_disjoint_thread_when_primary_blocked_on_permission() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("ws");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let sa = post_msg(&store, "msg-a", "THREAD_A_PERM", None);
    let sb = post_msg(&store, "msg-b", "THREAD_B_URGENT", None);

    let cfg = AgentsConfigSet::from_toml_str(&lead_toml(&work)).unwrap();
    let rt = ControlledRuntime::new(true);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(Arc::clone(&coord), fast_cfg(tmp.path()));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("primary open", Duration::from_secs(3), || {
        !rt.opens().is_empty()
    })
    .await;
    let primary = rt.opens()[0].clone();

    let wa = emit_human_wake(&store, "msg-a", sa, "THREAD_A_PERM");
    wait_until("turn A started", Duration::from_secs(3), || {
        rt.find_turn("THREAD_A_PERM").is_some()
    })
    .await;
    let ta = rt.find_turn("THREAD_A_PERM").unwrap();
    let iid = rt
        .emit_permission(&primary.runtime_session_id, &ta.turn_id, "rm -rf /tmp/x")
        .await;
    wait_until("waiting interaction", Duration::from_secs(3), || {
        coord
            .get_session(&primary.session_id)
            .unwrap()
            .is_some_and(|s| s.status == SessionStatus::WaitingInteraction)
    })
    .await;

    let wb = emit_human_wake(&store, "msg-b", sb, "THREAD_B_URGENT");
    wait_until("overflow handles thread B", Duration::from_secs(8), || {
        rt.find_turn("THREAD_B_URGENT").is_some()
    })
    .await;
    let tb = rt.find_turn("THREAD_B_URGENT").unwrap();
    assert_ne!(tb.runtime_session_id, primary.runtime_session_id);
    assert!(
        rt.steers().is_empty(),
        "must not steer into permission-blocked turn"
    );
    let opens = rt.opens();
    assert_eq!(opens.len(), 2);
    assert_eq!(
        opens[1].system_prompt_append, primary.system_prompt_append,
        "overflow session must share byte-identical system prompt for prefix cache"
    );
    let ov_rec = coord.get_session(&opens[1].session_id).unwrap().unwrap();
    assert!(ov_rec.standing_deploy.is_none());
    assert!(
        ov_rec.thread_id.is_none(),
        "overflow session must leave thread_id unset and scope per turn via TurnContext"
    );
    assert_eq!(
        ov_rec.parent_session_id.as_deref(),
        Some(primary.session_id.as_str())
    );

    rt.complete_turn(&tb.runtime_session_id, &tb.turn_id, Some("reply B"))
        .await;
    wait_until("thread B recorded OOO", Duration::from_secs(3), || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["fork_consumed_seqs"]
                .as_array()
                .is_some_and(|arr| arr.contains(&json!(wb.seq)) && arr.contains(&json!(sb)))
        })
    })
    .await;
    assert!(
        load_standing_state(store.as_ref(), "lead", "alpha-lead")
            .unwrap()
            .unwrap()
            .wake_cursor
            < wa.seq
    );
    let mid_consumed = store.node_get("agent:lead").unwrap().unwrap().body["meta"]
        .get("consumed_wake_seq")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(
        mid_consumed < sa,
        "consumed_wake_seq ({mid_consumed}) must stay below unfinished thread A source_seq ({sa})"
    );

    coord
        .resolve_interaction(&iid, InteractionDecision::allow_once(&iid))
        .unwrap();
    rt.complete_turn(&primary.runtime_session_id, &ta.turn_id, Some("reply A"))
        .await;
    wait_until("cursor advances through wb", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(wb.seq))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        rt.turns()
            .iter()
            .filter(|t| t.prompt.contains("THREAD_B_URGENT"))
            .count(),
        1,
        "zero duplicate processing of thread B"
    );
    let done_actor = store.node_get("agent:lead").unwrap().unwrap();
    assert!(done_actor.body["meta"].get("fork_consumed_seqs").is_none());
    assert_eq!(thread_reply_texts(&store, "msg-a"), vec!["reply A"]);
    assert_eq!(thread_reply_texts(&store, "msg-b"), vec!["reply B"]);
    sup.shutdown().await;
}

fn emit_agent_wake(store: &Store, node_id: &str, source_seq: u64, summary: &str) -> StoreEvent {
    let router = Caller::agent("router").unwrap();
    store
        .emit_event(
            &router,
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "actor": "agent:worker-1",
                "reason": "task_update",
                "node_id": node_id,
                "source_seq": source_seq,
                "summary": summary,
            })),
        )
        .unwrap()
}

fn thread_reply_texts(store: &Store, root_id: &str) -> Vec<String> {
    let dst = Handle::Node(root_id.to_string()).as_str();
    let mut out = Vec::new();
    for edge in store
        .edge_list_kind(None, Some(&dst), Some("replies_to"))
        .unwrap()
    {
        if let Some(node) = store.node_get(&edge.src).unwrap() {
            if !node.deleted && node.owner == "agent:lead" {
                if let Some(txt) = node.body.get("text").and_then(Value::as_str) {
                    out.push(txt.to_string());
                }
            }
        }
    }
    out
}

async fn boot_sup(
    store: Arc<Store>,
    tmp: &TempDir,
    rt_dir: &str,
    rt: Arc<ControlledRuntime>,
    policy: StandingDispatchPolicy,
) -> (Arc<AgentCoordinator>, StandingSupervisor, OpenRec) {
    let work = tmp.path().join("ws");
    std::fs::create_dir_all(&work).unwrap();
    let cfg = AgentsConfigSet::from_toml_str(&lead_toml(&work)).unwrap();
    let coord = make_coord(store, &tmp.path().join(rt_dir));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(Arc::clone(&coord), fast_cfg(tmp.path()))
        .with_dispatch_policy(policy);
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("primary open", Duration::from_secs(3), || {
        !rt.opens().is_empty()
    })
    .await;
    let primary = rt.opens()[0].clone();
    (coord, sup, primary)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn short_turn_non_human_and_active_same_thread_stay_warm_with_interleaved_coalescing() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let sa1 = post_msg(&store, "msg-a1", "A1_INIT", None);
    let sa2 = post_msg(&store, "msg-a2", "A2_FOLLOW", Some("msg-a1"));
    let sb1 = post_msg(&store, "msg-b1", "B1_SHORT", None);
    let sa3 = post_msg(&store, "msg-a3", "A3_FOLLOW", Some("msg-a1"));
    let sbot = post_msg(&store, "msg-bot", "BOT_NOTE", None);

    let rt = ControlledRuntime::new(false);
    let policy = StandingDispatchPolicy {
        max_overflow_sessions: 2,
        interaction_overflow_after: Duration::from_millis(60),
        overflow_after: Duration::from_millis(400),
        same_thread_blocked_overflow_after: Duration::from_millis(400),
        ..Default::default()
    };
    let (_coord, sup, primary) = boot_sup(store.clone(), &tmp, "rt", rt.clone(), policy).await;
    let rsid = primary.runtime_session_id;

    let _wa1 = emit_human_wake(&store, "msg-a1", sa1, "A1_INIT");
    wait_until("A1 started", Duration::from_secs(3), || {
        rt.find_turn("A1_INIT").is_some()
    })
    .await;
    let ta1 = rt.find_turn("A1_INIT").unwrap();

    // Non-human wake and active same-thread human follow-up must NEVER overflow past SLA.
    let _wbot = emit_agent_wake(&store, "msg-bot", sbot, "BOT_NOTE");
    let _wa2 = emit_human_wake(&store, "msg-a2", sa2, "A2_FOLLOW");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        rt.opens().len(),
        1,
        "bot wake and active same-thread follow-up must not spawn overflow"
    );

    // Disjoint human wake B1 + interleaved A3 arrive right before A1 finishes (< overflow_after).
    let _wb1 = emit_human_wake(&store, "msg-b1", sb1, "B1_SHORT");
    let wa3 = emit_human_wake(&store, "msg-a3", sa3, "A3_FOLLOW");
    wait_until("all queued", Duration::from_secs(2), || {
        sup.statuses().first().is_some_and(|s| s.queued_wakes == 5)
    })
    .await;
    rt.complete_turn(&rsid, &ta1.turn_id, Some("reply A1"))
        .await;

    // Human wakes run ahead of bot noise; A2 + A3 coalesce without pulling B1 into Thread A.
    wait_until("turn 2 started", Duration::from_secs(3), || {
        rt.turns().len() >= 2
    })
    .await;
    let t2 = rt.turns()[1].clone();
    assert_eq!(t2.runtime_session_id, rsid);
    assert!(t2.prompt.contains("A2_FOLLOW") && t2.prompt.contains("A3_FOLLOW"));
    assert!(!t2.prompt.contains("B1_SHORT"));
    assert!(!t2.prompt.contains("BOT_NOTE"));
    rt.complete_turn(&rsid, &t2.turn_id, Some("reply A2+A3"))
        .await;

    wait_until("turn 3 (B1) started", Duration::from_secs(3), || {
        rt.turns().len() >= 3
    })
    .await;
    let t3 = rt.turns()[2].clone();
    assert_eq!(t3.runtime_session_id, rsid);
    assert!(t3.prompt.contains("B1_SHORT"));
    rt.complete_turn(&rsid, &t3.turn_id, Some("reply B1")).await;

    wait_until("turn 4 (bot) started", Duration::from_secs(3), || {
        rt.turns().len() >= 4
    })
    .await;
    let t4 = rt.turns()[3].clone();
    assert!(t4.prompt.contains("BOT_NOTE"));
    rt.complete_turn(&rsid, &t4.turn_id, None).await;

    wait_until("all consumed", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(wa3.seq))
    })
    .await;
    assert_eq!(rt.opens().len(), 1, "zero overflow sessions spawned");
    assert_eq!(thread_reply_texts(&store, "msg-b1"), vec!["reply B1"]);
    assert_eq!(thread_reply_texts(&store, "msg-a1").len(), 2);
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_turn_overflow_enforces_cap_thread_affinity_warm_reuse_and_idle_reclaim() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let sa = post_msg(&store, "msg-a", "LONG_A", None);
    let sb1 = post_msg(&store, "msg-b", "OV_B1", None);
    let sb2 = post_msg(&store, "msg-b2", "OV_B2", Some("msg-b"));
    let sc = post_msg(&store, "msg-c", "OV_C1", None);
    let sd = post_msg(&store, "msg-d", "OV_D1", None);

    let rt = ControlledRuntime::new(false);
    let policy = StandingDispatchPolicy {
        max_overflow_sessions: 2,
        interaction_overflow_after: Duration::from_millis(40),
        overflow_after: Duration::from_millis(60),
        same_thread_blocked_overflow_after: Duration::from_millis(500),
        overflow_idle_ttl: Duration::from_millis(200),
        ..Default::default()
    };
    let (coord, sup, primary) = boot_sup(store.clone(), &tmp, "rt", rt.clone(), policy).await;
    let rsid_a = primary.runtime_session_id;

    let _wa = emit_human_wake(&store, "msg-a", sa, "LONG_A");
    wait_until("A started", Duration::from_secs(3), || {
        rt.find_turn("LONG_A").is_some()
    })
    .await;
    let ta = rt.find_turn("LONG_A").unwrap();

    let _wb1 = emit_human_wake(&store, "msg-b", sb1, "OV_B1");
    let wc = emit_human_wake(&store, "msg-c", sc, "OV_C1");
    let _wd = emit_human_wake(&store, "msg-d", sd, "OV_D1");
    wait_until("B1 and C1 overflowed", Duration::from_secs(3), || {
        rt.find_turn("OV_B1").is_some() && rt.find_turn("OV_C1").is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(rt.find_turn("OV_D1").is_none(), "D1 must wait at cap=2");
    assert_eq!(rt.peak_sessions.load(Ordering::SeqCst), 3);
    assert_eq!(rt.opens().len(), 3);

    let tb1 = rt.find_turn("OV_B1").unwrap();
    let tc = rt.find_turn("OV_C1").unwrap();
    assert_ne!(tb1.runtime_session_id, rsid_a);
    assert_ne!(tc.runtime_session_id, rsid_a);
    assert_ne!(tb1.runtime_session_id, tc.runtime_session_id);

    // Enqueue B2 after D1; when B1 finishes, B2 must win B's warm affinity slot over D1.
    let wb2 = emit_human_wake(&store, "msg-b2", sb2, "OV_B2");
    wait_until("B2 queued", Duration::from_secs(2), || {
        sup.statuses().first().is_some_and(|s| s.queued_wakes == 5)
    })
    .await;
    rt.complete_turn(&tb1.runtime_session_id, &tb1.turn_id, Some("reply B1"))
        .await;
    wait_until("B2 started on warm B slot", Duration::from_secs(3), || {
        rt.find_turn("OV_B2").is_some()
    })
    .await;
    let tb2 = rt.find_turn("OV_B2").unwrap();
    assert_eq!(tb2.runtime_session_id, tb1.runtime_session_id);
    assert!(rt.find_turn("OV_D1").is_none());
    assert_eq!(rt.opens().len(), 3, "reused warm overflow session");

    // Finishing B2 lets D1 reuse the same warm idle overflow slot (still 0 extra opens).
    rt.complete_turn(&tb2.runtime_session_id, &tb2.turn_id, Some("reply B2"))
        .await;
    wait_until("D1 started on reused slot", Duration::from_secs(3), || {
        rt.find_turn("OV_D1").is_some()
    })
    .await;
    let td = rt.find_turn("OV_D1").unwrap();
    assert_eq!(td.runtime_session_id, tb1.runtime_session_id);
    assert_eq!(rt.opens().len(), 3);
    rt.complete_turn(&td.runtime_session_id, &td.turn_id, Some("reply D1"))
        .await;
    wait_until("D1 reaped", Duration::from_secs(3), || {
        sup.statuses()
            .first()
            .is_some_and(|s| s.active_overflow_turns == 1)
    })
    .await;

    // Finishing primary A while C is still active must keep C projected as active and cursor < wc.
    rt.complete_turn(&rsid_a, &ta.turn_id, Some("reply A"))
        .await;
    wait_until("C projected as active", Duration::from_secs(3), || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["active_turn"] == json!(true)
                && n.body["meta"]["active_thread"] == json!("msg-c")
        })
    })
    .await;
    assert!(
        load_standing_state(store.as_ref(), "lead", "alpha-lead")
            .unwrap()
            .unwrap()
            .wake_cursor
            < wc.seq
    );

    rt.complete_turn(&tc.runtime_session_id, &tc.turn_id, Some("reply C1"))
        .await;
    wait_until(
        "all done and idle overflow reclaimed",
        Duration::from_secs(3),
        || {
            let st = sup.statuses();
            let actor = store.node_get("agent:lead").unwrap().unwrap();
            st.first()
                .is_some_and(|s| !s.active_turn && s.queued_wakes == 0 && s.overflow_sessions == 0)
                && actor.body["meta"].get("active_turn").is_none()
                && actor.body["meta"]["consumed_wake_seq"] == json!(wb2.seq)
        },
    )
    .await;
    assert_eq!(
        rt.active_sessions.load(Ordering::SeqCst),
        1,
        "only primary stays live"
    );
    assert_eq!(rt.peak_sessions.load(Ordering::SeqCst), 3);
    assert_eq!(rt.closes.lock().unwrap().len(), 2);
    for open in rt.opens().into_iter().skip(1) {
        let ov_rec = coord.get_session(&open.session_id).unwrap().unwrap();
        assert!(ov_rec.thread_id.is_none());
        assert_eq!(ov_rec.status, SessionStatus::Closed);
        let prefix = format!("msg-{}-", open.session_id);
        for root in ["msg-b", "msg-d"] {
            let dst = Handle::Node(root.to_string()).as_str();
            let leaked: Vec<String> = store
                .edge_list_kind(None, Some(&dst), Some("relates_to"))
                .unwrap()
                .into_iter()
                .map(|e| e.src)
                .filter(|src| src.starts_with(&prefix))
                .collect();
            assert!(
                leaked.is_empty(),
                "unexpected coordinator relates_to message nodes on {root}: {leaked:?}"
            );
        }
    }
    let mut b_replies = thread_reply_texts(&store, "msg-b");
    b_replies.sort();
    assert_eq!(b_replies, vec!["reply B1", "reply B2"]);
    assert_eq!(thread_reply_texts(&store, "msg-d"), vec!["reply D1"]);
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_thread_blocked_overflow_unblocks_permission_trap_without_stealing_affinity() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let sa1 = post_msg(&store, "msg-a1", "A1_BLOCKED", None);
    let sa2 = post_msg(&store, "msg-a2", "A2_PING", Some("msg-a1"));
    let sa3 = post_msg(&store, "msg-a3", "A3_AFTER", Some("msg-a1"));

    let rt = ControlledRuntime::new(true);
    let policy = StandingDispatchPolicy {
        max_overflow_sessions: 1,
        interaction_overflow_after: Duration::from_millis(30),
        overflow_after: Duration::from_millis(60),
        same_thread_blocked_overflow_after: Duration::from_millis(250),
        overflow_idle_ttl: Duration::from_secs(10),
        ..Default::default()
    };
    let (coord, sup, primary) = boot_sup(store.clone(), &tmp, "rt", rt.clone(), policy).await;

    let _wa1 = emit_human_wake(&store, "msg-a1", sa1, "A1_BLOCKED");
    wait_until("A1 started", Duration::from_secs(3), || {
        rt.find_turn("A1_BLOCKED").is_some()
    })
    .await;
    let ta1 = rt.find_turn("A1_BLOCKED").unwrap();
    let iid = rt
        .emit_permission(&primary.runtime_session_id, &ta1.turn_id, "touch /tmp/z")
        .await;
    wait_until("waiting interaction", Duration::from_secs(3), || {
        coord
            .get_session(&primary.session_id)
            .unwrap()
            .is_some_and(|s| s.status == SessionStatus::WaitingInteraction)
    })
    .await;

    let _wa2 = emit_human_wake(&store, "msg-a2", sa2, "A2_PING");
    tokio::time::sleep(Duration::from_millis(70)).await;
    assert_eq!(
        rt.opens().len(),
        1,
        "waits past interaction_overflow_after on same thread"
    );
    assert!(
        rt.steers().is_empty(),
        "never steers into permission-blocked turn"
    );

    wait_until(
        "A2 overflows after blocked SLA",
        Duration::from_secs(3),
        || rt.find_turn("A2_PING").is_some(),
    )
    .await;
    let ta2 = rt.find_turn("A2_PING").unwrap();
    assert_ne!(ta2.runtime_session_id, primary.runtime_session_id);
    assert!(ta2
        .prompt
        .contains("without duplicating or bypassing that pending action"));
    rt.complete_turn(
        &ta2.runtime_session_id,
        &ta2.turn_id,
        Some("still waiting on approval"),
    )
    .await;
    wait_until("A2 reaped", Duration::from_secs(3), || {
        sup.statuses()
            .first()
            .is_some_and(|s| s.active_overflow_turns == 0)
    })
    .await;

    coord
        .resolve_interaction(&iid, InteractionDecision::allow_once(&iid))
        .unwrap();
    rt.complete_turn(&primary.runtime_session_id, &ta1.turn_id, Some("done A1"))
        .await;
    wait_until("primary idle", Duration::from_secs(3), || {
        sup.statuses().first().is_some_and(|s| !s.active_turn)
    })
    .await;

    // Next message on Thread A returns to the warm primary, not the idle overflow slot.
    let wa3 = emit_human_wake(&store, "msg-a3", sa3, "A3_AFTER");
    wait_until("A3 started", Duration::from_secs(3), || {
        rt.find_turn("A3_AFTER").is_some()
    })
    .await;
    let ta3 = rt.find_turn("A3_AFTER").unwrap();
    assert_eq!(ta3.runtime_session_id, primary.runtime_session_id);
    rt.complete_turn(&primary.runtime_session_id, &ta3.turn_id, Some("done A3"))
        .await;
    wait_until("A3 consumed", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(wa3.seq))
    })
    .await;
    let a_replies = thread_reply_texts(&store, "msg-a1");
    assert_eq!(a_replies.len(), 3, "replies on msg-a1: {a_replies:?}");
    for expected in ["still waiting on approval", "done A1", "done A3"] {
        assert!(
            a_replies.iter().any(|r| r == expected),
            "missing '{expected}' in msg-a1 replies: {a_replies:?}"
        );
    }
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ooo_overflow_completion_survives_restart_without_loss_or_duplicate() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let sa = post_msg(&store, "msg-a", "RESTART_A", None);
    let sb = post_msg(&store, "msg-b", "RESTART_B_DONE", None);
    let sc = post_msg(&store, "msg-c", "RESTART_C_INFLIGHT", None);

    let policy = StandingDispatchPolicy {
        max_overflow_sessions: 2,
        overflow_after: Duration::from_millis(50),
        ..Default::default()
    };
    let rt1 = ControlledRuntime::new(false);
    let (_coord1, sup1, primary1) =
        boot_sup(store.clone(), &tmp, "rt1", rt1.clone(), policy.clone()).await;

    let wa = emit_human_wake(&store, "msg-a", sa, "RESTART_A");
    wait_until("A started", Duration::from_secs(3), || {
        rt1.find_turn("RESTART_A").is_some()
    })
    .await;
    let wb = emit_human_wake(&store, "msg-b", sb, "RESTART_B_DONE");
    let wc = emit_human_wake(&store, "msg-c", sc, "RESTART_C_INFLIGHT");
    wait_until("B and C overflowed", Duration::from_secs(3), || {
        rt1.find_turn("RESTART_B_DONE").is_some() && rt1.find_turn("RESTART_C_INFLIGHT").is_some()
    })
    .await;
    let tb = rt1.find_turn("RESTART_B_DONE").unwrap();
    rt1.complete_turn(&tb.runtime_session_id, &tb.turn_id, Some("B answered"))
        .await;
    wait_until("B persisted OOO", Duration::from_secs(3), || {
        load_standing_state(store.as_ref(), "lead", "alpha-lead")
            .unwrap()
            .is_some_and(|s| s.completed_wake_seqs.contains(&wb.seq))
    })
    .await;

    // Shut down while A (primary) and C (overflow) are still in flight.
    sup1.shutdown().await;
    assert_eq!(rt1.active_sessions.load(Ordering::SeqCst), 0);
    let saved = load_standing_state(store.as_ref(), "lead", "alpha-lead")
        .unwrap()
        .unwrap();
    assert!(saved.wake_cursor < wa.seq);
    assert!(saved.completed_wake_seqs.contains(&wb.seq));
    assert!(!saved.completed_wake_seqs.contains(&wc.seq));

    // Restart with a fresh coordinator & supervisor on the same Store.
    let rt2 = ControlledRuntime::new(false);
    let (_coord2, sup2, primary2) = boot_sup(store.clone(), &tmp, "rt2", rt2.clone(), policy).await;
    assert_eq!(
        primary2.session_id, primary1.session_id,
        "resumes primary, not overflow"
    );
    assert_eq!(primary2.runtime_session_id, primary1.runtime_session_id);

    wait_until("A and C replayed", Duration::from_secs(3), || {
        rt2.find_turn("RESTART_A").is_some() && rt2.find_turn("RESTART_C_INFLIGHT").is_some()
    })
    .await;
    assert!(
        rt2.find_turn("RESTART_B_DONE").is_none(),
        "already-completed OOO wake B must not replay on restart"
    );
    let ta2 = rt2.find_turn("RESTART_A").unwrap();
    let tc2 = rt2.find_turn("RESTART_C_INFLIGHT").unwrap();
    rt2.complete_turn(&ta2.runtime_session_id, &ta2.turn_id, Some("A answered"))
        .await;
    rt2.complete_turn(&tc2.runtime_session_id, &tc2.turn_id, Some("C answered"))
        .await;
    wait_until("cursor advances through wc", Duration::from_secs(3), || {
        load_standing_state(store.as_ref(), "lead", "alpha-lead")
            .unwrap()
            .is_some_and(|s| s.wake_cursor >= wc.seq && s.completed_wake_seqs.is_empty())
    })
    .await;
    assert!(rt2.find_turn("RESTART_B_DONE").is_none());
    assert_eq!(thread_reply_texts(&store, "msg-b"), vec!["B answered"]);
    sup2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_failure_overflow_failure_cancel_and_pause_never_lose_messages() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let sa1 = post_msg(&store, "msg-a1", "S1_BASE", None);
    let sa2 = post_msg(&store, "msg-a2", "S2_STEER_FAIL", Some("msg-a1"));
    let sa3 = post_msg(&store, "msg-a3", "S3_AFTER_CANCEL", Some("msg-a1"));
    let sb = post_msg(&store, "msg-b", "OV_OPEN_FAIL", None);
    let sc = post_msg(&store, "msg-c", "OV_CANCEL_ME", None);
    let sd = post_msg(&store, "msg-d", "OV_PAUSE_ME", None);

    let rt = ControlledRuntime::new(true);
    let policy = StandingDispatchPolicy {
        max_overflow_sessions: 1,
        overflow_after: Duration::from_millis(50),
        ..Default::default()
    };
    let (_coord, sup, primary) =
        boot_sup(store.clone(), &tmp, "rt", rt.clone(), policy.clone()).await;
    let rsid = primary.runtime_session_id;

    // 1. Steer failure keeps S2 queued for the next turn without spinning; overflow open failure
    //    returns B cleanly to primary.
    rt.steer_errors
        .lock()
        .unwrap()
        .push_back("transient steer reject".into());
    rt.open_errors
        .lock()
        .unwrap()
        .push_back("spawn boom".into());
    let _wa1 = emit_human_wake(&store, "msg-a1", sa1, "S1_BASE");
    wait_until("S1 started", Duration::from_secs(3), || {
        rt.find_turn("S1_BASE").is_some()
    })
    .await;
    let t1 = rt.find_turn("S1_BASE").unwrap();
    let _wa2 = emit_human_wake(&store, "msg-a2", sa2, "S2_STEER_FAIL");
    let _wb = emit_human_wake(&store, "msg-b", sb, "OV_OPEN_FAIL");
    wait_until(
        "steer and open errors consumed",
        Duration::from_secs(3),
        || rt.steer_errors.lock().unwrap().is_empty() && rt.open_errors.lock().unwrap().is_empty(),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        rt.steers().is_empty(),
        "must not retry failed steer on same turn"
    );
    assert_eq!(
        rt.opens().len(),
        1,
        "must not spawn-storm after open failure"
    );

    rt.complete_turn(&rsid, &t1.turn_id, Some("done S1")).await;
    wait_until("S2 runs on primary", Duration::from_secs(3), || {
        rt.find_turn("S2_STEER_FAIL").is_some()
    })
    .await;
    let t2 = rt.find_turn("S2_STEER_FAIL").unwrap();
    assert_eq!(t2.runtime_session_id, rsid);

    // 2. Steer S3 into t2, then user-cancel t2 before replying -> S3 is re-queued, never lost.
    let _wa3 = emit_human_wake(&store, "msg-a3", sa3, "S3_AFTER_CANCEL");
    wait_until("S3 steered into t2", Duration::from_secs(3), || {
        rt.steers()
            .iter()
            .any(|s| s.prompt.contains("S3_AFTER_CANCEL"))
    })
    .await;
    request_standing_turn_cancel(
        store.as_ref(),
        "lead",
        Some(&t2.turn_id),
        CancelReason::UserRequested,
    )
    .unwrap();

    // B (earlier seq) runs on primary, then re-queued S3 runs on primary.
    wait_until("B runs on primary", Duration::from_secs(3), || {
        rt.find_turn("OV_OPEN_FAIL").is_some()
    })
    .await;
    let tb = rt.find_turn("OV_OPEN_FAIL").unwrap();
    assert_eq!(tb.runtime_session_id, rsid);
    rt.complete_turn(&rsid, &tb.turn_id, Some("done B")).await;

    wait_until(
        "S3 re-delivered after cancel",
        Duration::from_secs(3),
        || rt.find_turn("S3_AFTER_CANCEL").is_some(),
    )
    .await;
    let t3 = rt.find_turn("S3_AFTER_CANCEL").unwrap();
    rt.complete_turn(&rsid, &t3.turn_id, Some("done S3")).await;
    wait_until("idle after S3", Duration::from_secs(3), || {
        sup.statuses()
            .first()
            .is_some_and(|s| !s.active_turn && s.queued_wakes == 0)
    })
    .await;
    sup.shutdown().await;

    // 3. Targeted overflow cancel leaves primary alive; manual pause preserves unfinished overflow.
    let rt2 = ControlledRuntime::new(false);
    let (_coord2, sup2, p2) = boot_sup(store.clone(), &tmp, "rt2", rt2.clone(), policy).await;
    let se = post_msg(&store, "msg-e", "PRIMARY_HOLD", None);
    let _we = emit_human_wake(&store, "msg-e", se, "PRIMARY_HOLD");
    wait_until("E started", Duration::from_secs(3), || {
        rt2.find_turn("PRIMARY_HOLD").is_some()
    })
    .await;
    let wc = emit_human_wake(&store, "msg-c", sc, "OV_CANCEL_ME");
    wait_until("C overflowed", Duration::from_secs(3), || {
        rt2.find_turn("OV_CANCEL_ME").is_some()
    })
    .await;
    let tc = rt2.find_turn("OV_CANCEL_ME").unwrap();
    request_standing_turn_cancel(
        store.as_ref(),
        "lead",
        Some(&tc.turn_id),
        CancelReason::UserRequested,
    )
    .unwrap();
    wait_until("C cancelled OOO", Duration::from_secs(3), || {
        load_standing_state(store.as_ref(), "lead", "alpha-lead")
            .unwrap()
            .is_some_and(|s| s.completed_wake_seqs.contains(&wc.seq))
    })
    .await;
    assert!(
        rt2.cancels
            .lock()
            .unwrap()
            .iter()
            .all(|(id, _)| id != &p2.runtime_session_id),
        "primary turn must not be cancelled by overflow-targeted cancel"
    );

    let wd = emit_human_wake(&store, "msg-d", sd, "OV_PAUSE_ME");
    wait_until("D overflowed", Duration::from_secs(3), || {
        rt2.find_turn("OV_PAUSE_ME").is_some()
    })
    .await;
    set_standing_manually_stopped(store.as_ref(), "lead", true).unwrap();
    wait_until(
        "paused and all sessions closed",
        Duration::from_secs(3),
        || {
            sup2.statuses()
                .first()
                .is_some_and(|s| s.manually_stopped && s.overflow_sessions == 0)
                && rt2.active_sessions.load(Ordering::SeqCst) == 0
        },
    )
    .await;
    let turns_before = rt2.turns().len();
    set_standing_manually_stopped(store.as_ref(), "lead", false).unwrap();
    wait_until(
        "E and D re-dispatched after resume",
        Duration::from_secs(3),
        || {
            let after = &rt2.turns()[turns_before..];
            after.iter().any(|t| t.prompt.contains("PRIMARY_HOLD"))
                && after.iter().any(|t| t.prompt.contains("OV_PAUSE_ME"))
        },
    )
    .await;
    let after: Vec<TurnRec> = rt2.turns()[turns_before..].to_vec();
    assert!(!after.iter().any(|t| t.prompt.contains("OV_CANCEL_ME")));
    for t in after {
        rt2.complete_turn(&t.runtime_session_id, &t.turn_id, Some("ok"))
            .await;
    }
    wait_until("cursor advances through wd", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(wd.seq))
    })
    .await;
    sup2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coalescing_respects_payload_budget_without_reordering() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let s1 = post_msg(&store, "msg-a1", "HOLD_1", None);
    let s2 = post_msg(&store, "msg-a2", "SMALL_2", Some("msg-a1"));
    let s3 = post_msg(&store, "msg-a3", "BIG_3", Some("msg-a1"));
    let s4 = post_msg(&store, "msg-a4", "SMALL_4", Some("msg-a1"));

    let rt = ControlledRuntime::new(false);
    let (_coord, sup, primary) = boot_sup(
        store.clone(),
        &tmp,
        "rt",
        rt.clone(),
        StandingDispatchPolicy::default(),
    )
    .await;
    let rsid = primary.runtime_session_id;

    let _w1 = emit_human_wake(&store, "msg-a1", s1, "HOLD_1");
    wait_until("t1 started", Duration::from_secs(3), || {
        rt.find_turn("HOLD_1").is_some()
    })
    .await;
    let t1 = rt.find_turn("HOLD_1").unwrap();

    let big = format!("BIG_3_{}", "x".repeat(16 * 1024));
    let _w2 = emit_human_wake(&store, "msg-a2", s2, "SMALL_2");
    let _w3 = emit_human_wake(&store, "msg-a3", s3, &big);
    let w4 = emit_human_wake(&store, "msg-a4", s4, "SMALL_4");
    wait_until("all 4 queued", Duration::from_secs(3), || {
        sup.statuses().first().is_some_and(|s| s.queued_wakes == 4)
    })
    .await;

    rt.complete_turn(&rsid, &t1.turn_id, None).await;
    wait_until("t2 started", Duration::from_secs(3), || {
        rt.turns().len() >= 2
    })
    .await;
    let t2 = rt.turns()[1].clone();
    assert!(t2.prompt.contains("SMALL_2"));
    assert!(!t2.prompt.contains("BIG_3_"));
    assert!(
        !t2.prompt.contains("SMALL_4"),
        "must not reorder SMALL_4 ahead of BIG_3"
    );

    rt.complete_turn(&rsid, &t2.turn_id, None).await;
    wait_until("t3 started", Duration::from_secs(3), || {
        rt.turns().len() >= 3
    })
    .await;
    let t3 = rt.turns()[2].clone();
    assert!(t3.prompt.contains("BIG_3_"));
    assert!(!t3.prompt.contains("SMALL_4"));

    rt.complete_turn(&rsid, &t3.turn_id, None).await;
    wait_until("t4 started", Duration::from_secs(3), || {
        rt.turns().len() >= 4
    })
    .await;
    let t4 = rt.turns()[3].clone();
    assert!(t4.prompt.contains("SMALL_4"));
    rt.complete_turn(&rsid, &t4.turn_id, None).await;

    wait_until("w4 consumed", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w4.seq))
    })
    .await;
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_overflow_steers_followup_and_failed_overflow_turn_falls_back_to_primary() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let sa = post_msg(&store, "msg-a", "PRI_A", None);
    let sb1 = post_msg(&store, "msg-b1", "OV_STEER_B1", None);
    let sb2 = post_msg(&store, "msg-b2", "OV_STEER_B2", Some("msg-b1"));
    let sc = post_msg(&store, "msg-c", "OV_FAIL_C", None);

    let rt = ControlledRuntime::new(true);
    let policy = StandingDispatchPolicy {
        max_overflow_sessions: 2,
        overflow_after: Duration::from_millis(50),
        ..Default::default()
    };
    let (coord, sup, primary) = boot_sup(store.clone(), &tmp, "rt", rt.clone(), policy).await;
    let rsid_a = primary.runtime_session_id;

    let _wa = emit_human_wake(&store, "msg-a", sa, "PRI_A");
    wait_until("A started", Duration::from_secs(3), || {
        rt.find_turn("PRI_A").is_some()
    })
    .await;
    let ta = rt.find_turn("PRI_A").unwrap();

    let _wb1 = emit_human_wake(&store, "msg-b1", sb1, "OV_STEER_B1");
    wait_until("B1 overflowed", Duration::from_secs(3), || {
        rt.find_turn("OV_STEER_B1").is_some()
    })
    .await;
    let tb1 = rt.find_turn("OV_STEER_B1").unwrap();

    // B2 steers directly into the active warm overflow turn for Thread B (not primary, no 3rd open).
    let _wb2 = emit_human_wake(&store, "msg-b2", sb2, "OV_STEER_B2");
    wait_until("B2 steered into overflow", Duration::from_secs(3), || {
        rt.steers().iter().any(|s| s.prompt.contains("OV_STEER_B2"))
    })
    .await;
    let st = rt.steers()[0].clone();
    assert_eq!(st.runtime_session_id, tb1.runtime_session_id);
    assert_eq!(st.turn_id, tb1.turn_id);
    assert_eq!(rt.opens().len(), 2);

    // C overflows and fails -> closes failed overflow session and retries on primary.
    let wc = emit_human_wake(&store, "msg-c", sc, "OV_FAIL_C");
    wait_until("C overflowed", Duration::from_secs(3), || {
        rt.find_turn("OV_FAIL_C").is_some()
    })
    .await;
    let tc_ov = rt.find_turn("OV_FAIL_C").unwrap();
    assert_ne!(tc_ov.runtime_session_id, rsid_a);
    let ov_c_sid = rt
        .opens()
        .into_iter()
        .find(|o| o.runtime_session_id == tc_ov.runtime_session_id)
        .unwrap()
        .session_id;
    let ov_b_sid = rt
        .opens()
        .into_iter()
        .find(|o| o.runtime_session_id == tb1.runtime_session_id)
        .unwrap()
        .session_id;
    let now_ms = store.now_ms();
    assert!(coord
        .schedule_quota_auto_resume(
            &ov_c_sid,
            "alpha:acct:5h",
            Some("5h"),
            now_ms + 60_000,
            None,
            now_ms,
        )
        .unwrap()
        .is_some());
    assert_eq!(
        coord
            .list_quota_auto_resumes(Some(&ov_c_sid), true)
            .unwrap()
            .len(),
        1
    );
    rt.fail_turn(
        &tc_ov.runtime_session_id,
        &tc_ov.turn_id,
        TurnFailureCode::QuotaBlocked,
        "rate limit reached",
    )
    .await;
    rt.complete_turn(&tb1.runtime_session_id, &tb1.turn_id, Some("reply B1+B2"))
        .await;
    rt.complete_turn(&rsid_a, &ta.turn_id, Some("reply A"))
        .await;

    wait_until("C retried on primary", Duration::from_secs(3), || {
        rt.turns()
            .iter()
            .any(|t| t.prompt.contains("OV_FAIL_C") && t.runtime_session_id == rsid_a)
    })
    .await;
    assert_eq!(
        coord.get_session(&ov_c_sid).unwrap().unwrap().status,
        SessionStatus::Closed
    );
    assert!(
        coord
            .list_quota_auto_resumes(Some(&ov_c_sid), true)
            .unwrap()
            .is_empty(),
        "discarded overflow session must cancel its quota_reset auto-resume trigger"
    );
    let tc_pri = rt
        .turns()
        .into_iter()
        .find(|t| t.prompt.contains("OV_FAIL_C") && t.runtime_session_id == rsid_a)
        .unwrap();
    rt.complete_turn(&rsid_a, &tc_pri.turn_id, Some("reply C"))
        .await;
    wait_until("wc consumed", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(wc.seq))
    })
    .await;
    assert_eq!(thread_reply_texts(&store, "msg-b1"), vec!["reply B1+B2"]);
    assert_eq!(thread_reply_texts(&store, "msg-c"), vec!["reply C"]);
    assert!(coord
        .schedule_quota_auto_resume(
            &ov_b_sid,
            "alpha:acct:5h",
            Some("5h"),
            now_ms + 60_000,
            None,
            now_ms,
        )
        .unwrap()
        .is_some());
    sup.shutdown().await;
    assert_eq!(
        coord.get_session(&ov_b_sid).unwrap().unwrap().status,
        SessionStatus::Closed
    );
    assert!(
        coord
            .list_quota_auto_resumes(Some(&ov_b_sid), true)
            .unwrap()
            .is_empty(),
        "shutdown must cancel quota_reset triggers on pooled overflow sessions"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_thread_overflow_reply_does_not_swallow_primary_steered_wake_on_cancel() {
    let tmp = TempDir::new().unwrap();
    let store = make_store();
    let sa1 = post_msg(&store, "msg-a1", "ST_A1", None);
    let sa2 = post_msg(&store, "msg-a2", "ST_A2_STEERED", Some("msg-a1"));
    let sa3 = post_msg(&store, "msg-a3", "ST_A3_OVERFLOW", Some("msg-a1"));

    let rt = ControlledRuntime::new(true);
    let policy = StandingDispatchPolicy {
        max_overflow_sessions: 1,
        same_thread_blocked_overflow_after: Duration::from_millis(60),
        ..Default::default()
    };
    let (coord, sup, primary) = boot_sup(store.clone(), &tmp, "rt", rt.clone(), policy).await;
    let rsid = primary.runtime_session_id;

    let _wa1 = emit_human_wake(&store, "msg-a1", sa1, "ST_A1");
    wait_until("A1 started", Duration::from_secs(3), || {
        rt.find_turn("ST_A1").is_some()
    })
    .await;
    let ta1 = rt.find_turn("ST_A1").unwrap();

    // A2 steers into primary's active turn before primary blocks on a permission prompt.
    let _wa2 = emit_human_wake(&store, "msg-a2", sa2, "ST_A2_STEERED");
    wait_until("A2 steered", Duration::from_secs(3), || {
        rt.steers()
            .iter()
            .any(|s| s.prompt.contains("ST_A2_STEERED"))
    })
    .await;

    let _iid = rt
        .emit_permission(&rsid, &ta1.turn_id, "rm -rf /tmp/y")
        .await;
    wait_until("waiting interaction", Duration::from_secs(3), || {
        coord
            .get_session(&primary.session_id)
            .unwrap()
            .is_some_and(|s| s.status == SessionStatus::WaitingInteraction)
    })
    .await;

    // A3 overflows on the same thread and posts a reply tagged with the overflow session.
    let wa3 = emit_human_wake(&store, "msg-a3", sa3, "ST_A3_OVERFLOW");
    wait_until("A3 overflowed", Duration::from_secs(3), || {
        rt.find_turn("ST_A3_OVERFLOW").is_some()
    })
    .await;
    let ta3 = rt.find_turn("ST_A3_OVERFLOW").unwrap();
    rt.complete_turn(&ta3.runtime_session_id, &ta3.turn_id, Some("overflow A3"))
        .await;
    wait_until("A3 reaped", Duration::from_secs(3), || {
        sup.statuses()
            .first()
            .is_some_and(|s| s.active_overflow_turns == 0)
    })
    .await;

    // Cancelling primary must re-queue A2 rather than treating overflow's reply as answering A2.
    request_standing_turn_cancel(
        store.as_ref(),
        "lead",
        Some(&ta1.turn_id),
        CancelReason::UserRequested,
    )
    .unwrap();
    wait_until(
        "A2 re-queued and delivered on primary",
        Duration::from_secs(3),
        || {
            rt.turns()
                .iter()
                .any(|t| t.prompt.contains("ST_A2_STEERED") && t.runtime_session_id == rsid)
        },
    )
    .await;
    let ta2 = rt
        .turns()
        .into_iter()
        .find(|t| t.prompt.contains("ST_A2_STEERED") && t.runtime_session_id == rsid)
        .unwrap();
    rt.complete_turn(&rsid, &ta2.turn_id, Some("done A2")).await;
    wait_until("wa3 consumed", Duration::from_secs(3), || {
        store
            .node_get("agent:lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(wa3.seq))
    })
    .await;
    let mut replies = thread_reply_texts(&store, "msg-a1");
    replies.sort();
    assert_eq!(replies, vec!["done A2", "overflow A3"]);
    sup.shutdown().await;
}
