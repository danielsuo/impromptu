//! Hermetic integration tests for standing (`lifecycle = "standing"`) peer-runtime deployments
//! ([`impromptu_agents::StandingSupervisor`]).

use async_trait::async_trait;
use impromptu_agents::wire::{
    AgentCapabilities, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy,
    CancelReason, DefaultAgentPreset, DoorClass, InteractionDecision, InteractionPayload,
    InteractionRequest, InteractionVerdict, MessageRole, PolicyAction, RuntimeSessionHandle,
    SessionIsolation, SessionOpenMode, SessionStatus, TurnCompletionStatus, TurnFailure,
    TurnFailureCode, TurnInput,
};
use impromptu_agents::{
    filter_self_wake, load_standing_state, register_agent_graph_schemas,
    register_session_command_handlers, set_standing_manually_stopped, AgentCommandNode,
    AgentCommandSpec, AgentCommandStatus, AgentCoordinator, AgentEventSink, AgentPermissionPolicy,
    AgentRuntime, AgentsConfigSet, CommandHandlerRegistry, CoordinatorBridgeConfig,
    DefaultCommandHandlerRegistry, McpBridgeDescriptor, McpWaitingHandler, PlannedWaitOps,
    PolicyEvaluation, StandingSupervisor, StandingSupervisorConfig, DECIDED_BY_POLICY_TIMEOUT,
    DEFAULT_INTERACTION_TIMEOUT_MS, DEFAULT_STANDING_STALL_TIMEOUT, EDGE_LEADS,
    EVENT_PERMISSION_AUTO_ALLOWED, EVENT_TURN_STALLED, EVENT_WAKE_DELIVER, MANAGED_BY_AGENTS,
    OP_SESSION_TURN_CANCEL,
};
use impromptu_core::state::{
    epoch_now_ms, Caller, CommitMeta, CommitOp, Handle, Precondition, StoreEvent,
};
use impromptu_store::{
    host_protected_writes_rules, in_memory_store, CommandExecutor, CommandExecutorConfig,
    ProtectedWrites, Store, StoreCommandLeaseBackend,
};
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::{oneshot, Notify};

#[derive(Clone)]
struct OpenRecord {
    session_id: String,
    runtime_session_id: String,
    open_mode: SessionOpenMode,
    cwd: String,
    model: Option<String>,
    at: Instant,
    mcp: Option<McpBridgeDescriptor>,
    sink: AgentEventSink,
}

#[derive(Clone)]
struct TurnRecord {
    runtime_session_id: String,
    turn_id: String,
    prompt: String,
}

struct FakeStandingRuntime {
    desc: AgentRuntimeDescriptor,
    next_id: AtomicU64,
    opens: Mutex<Vec<OpenRecord>>,
    open_errors: Mutex<VecDeque<String>>,
    open_attempt_times: Mutex<Vec<Instant>>,
    sinks: Mutex<BTreeMap<String, AgentEventSink>>,
    turns: Mutex<Vec<TurnRecord>>,
    closes: Mutex<Vec<String>>,
    hold_gate: Arc<Notify>,
    interaction_waiters: Mutex<BTreeMap<String, oneshot::Sender<InteractionDecision>>>,
    received_decisions: Mutex<Vec<InteractionDecision>>,
    fail_next_quota: Mutex<bool>,
    fail_turns: Mutex<VecDeque<String>>,
}

impl FakeStandingRuntime {
    fn new(runtime_id: &str, can_resume: bool) -> Arc<Self> {
        Arc::new(Self {
            desc: AgentRuntimeDescriptor {
                runtime_id: runtime_id.into(),
                display_name: format!("Fake {runtime_id}"),
                provider_family: "synthetic".into(),
                runtime_version: Some("1.0.0".into()),
                capabilities: AgentCapabilities {
                    resume: can_resume,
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
                    agent_id: runtime_id.into(),
                    display_name: Some(format!("Fake {runtime_id}")),
                    model: Some("fake-pro".into()),
                    mcp_capabilities: vec!["store".into(), "swarm".into(), "tasks".into()],
                    isolation: SessionIsolation::Shared,
                    tool_policy: AgentToolPolicy::default(),
                    ..Default::default()
                },
            },
            next_id: AtomicU64::new(0),
            opens: Mutex::new(Vec::new()),
            open_errors: Mutex::new(VecDeque::new()),
            open_attempt_times: Mutex::new(Vec::new()),
            sinks: Mutex::new(BTreeMap::new()),
            turns: Mutex::new(Vec::new()),
            closes: Mutex::new(Vec::new()),
            hold_gate: Arc::new(Notify::new()),
            interaction_waiters: Mutex::new(BTreeMap::new()),
            received_decisions: Mutex::new(Vec::new()),
            fail_next_quota: Mutex::new(false),
            fail_turns: Mutex::new(VecDeque::new()),
        })
    }

    fn opens(&self) -> Vec<OpenRecord> {
        self.opens.lock().unwrap().clone()
    }
    fn turns(&self) -> Vec<TurnRecord> {
        self.turns.lock().unwrap().clone()
    }
    fn push_open_error(&self, err: impl Into<String>) {
        self.open_errors.lock().unwrap().push_back(err.into());
    }
    fn push_turn_error(&self, err: impl Into<String>) {
        self.fail_turns.lock().unwrap().push_back(err.into());
    }
}

#[async_trait]
impl AgentRuntime for FakeStandingRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.desc
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        self.open_attempt_times.lock().unwrap().push(Instant::now());
        if let Some(err) = self.open_errors.lock().unwrap().pop_front() {
            return Err(err);
        }
        let rsid = match &spec.open_mode {
            SessionOpenMode::Resume { runtime_session_id } => runtime_session_id.clone(),
            _ => format!("rs-{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1),
        };
        let mcp = events.mcp_bridge().cloned();
        self.sinks
            .lock()
            .unwrap()
            .insert(rsid.clone(), events.clone());
        self.opens.lock().unwrap().push(OpenRecord {
            session_id: spec.session_id,
            runtime_session_id: rsid.clone(),
            open_mode: spec.open_mode,
            cwd: spec.cwd,
            model: spec.model.clone(),
            at: Instant::now(),
            mcp,
            sink: events,
        });
        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model: spec.model.or_else(|| Some("fake-pro".into())),
            resolved_account_id: None,
            initial_checkpoint: None,
        })
    }

    async fn start_turn(&self, runtime_session_id: &str, input: TurnInput) -> Result<(), String> {
        let sink = self
            .sinks
            .lock()
            .unwrap()
            .get(runtime_session_id)
            .cloned()
            .ok_or_else(|| format!("unknown session '{runtime_session_id}'"))?;
        self.turns.lock().unwrap().push(TurnRecord {
            runtime_session_id: runtime_session_id.into(),
            turn_id: input.turn_id.clone(),
            prompt: input.prompt.clone(),
        });
        let tid = input.turn_id;
        let prompt = input.prompt;
        let quota_fail = {
            let mut q = self.fail_next_quota.lock().unwrap();
            let v = *q;
            *q = false;
            v
        };
        if quota_fail {
            tokio::spawn(async move {
                let _ = sink
                    .emit(
                        Some(&tid),
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Failed,
                            message: None,
                            stop_reason: Some("quota".into()),
                            error: Some(TurnFailure::new(
                                TurnFailureCode::QuotaBlocked,
                                "rate limit reached",
                            )),
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
            });
            return Ok(());
        }
        if let Some(err_msg) = self.fail_turns.lock().unwrap().pop_front() {
            tokio::spawn(async move {
                let _ = sink
                    .emit(
                        Some(&tid),
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Failed,
                            message: None,
                            stop_reason: Some("error".into()),
                            error: Some(TurnFailure::new(TurnFailureCode::RuntimeError, err_msg)),
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
            });
            return Ok(());
        }
        if prompt.contains("ASK_APPROVAL") || prompt.contains("ASK_SHELL_RO") {
            let iid = format!("ix-{tid}");
            let is_shell_ro = prompt.contains("ASK_SHELL_RO");
            let is_300s = prompt.contains("ASK_APPROVAL_300S");
            let (tx, rx) = oneshot::channel();
            self.interaction_waiters
                .lock()
                .unwrap()
                .insert(iid.clone(), tx);
            let request = if is_shell_ro {
                InteractionRequest {
                    interaction_id: iid,
                    title: "Run which imp gcloud && gcloud config list".into(),
                    timeout_ms: Some(300_000),
                    payload: InteractionPayload::Permission {
                        tool_name: "run_command".into(),
                        door: DoorClass::OneWay,
                        scope: None,
                        input_preview: json!({
                            "CommandLine": "which imp gcloud && gcloud config list",
                            "SafeToAutoRun": false,
                        }),
                        reason: None,
                    },
                }
            } else {
                InteractionRequest {
                    interaction_id: iid,
                    title: "Approve action".into(),
                    timeout_ms: Some(if is_300s { 300_000 } else { 15_000 }),
                    payload: InteractionPayload::Permission {
                        tool_name: "deploy".into(),
                        door: DoorClass::OneWay,
                        scope: Some("workspace".into()),
                        input_preview: json!({}),
                        reason: Some("test".into()),
                    },
                }
            };
            tokio::spawn(async move {
                let _ = sink
                    .emit(Some(&tid), AgentEvent::InteractionRequested { request })
                    .await;
                if let Ok(dec) = rx.await {
                    let msg = if dec.verdict == InteractionVerdict::Deny {
                        format!(
                            "continuing without tool: {}",
                            dec.reason.as_deref().unwrap_or("denied")
                        )
                    } else {
                        "approved".to_string()
                    };
                    let _ = sink
                        .emit(
                            Some(&tid),
                            AgentEvent::TurnCompleted {
                                turn_id: tid.clone(),
                                status: TurnCompletionStatus::Completed,
                                message: Some(msg),
                                stop_reason: Some("end_turn".into()),
                                error: None,
                                usage: None,
                                checkpoint: None,
                            },
                        )
                        .await;
                }
            });
            return Ok(());
        }
        let gate = Arc::clone(&self.hold_gate);
        tokio::spawn(async move {
            if prompt.contains("HOLD_TURN") {
                gate.notified().await;
            }
            let _ = sink
                .emit(
                    Some(&tid),
                    AgentEvent::TurnCompleted {
                        turn_id: tid.clone(),
                        status: TurnCompletionStatus::Completed,
                        message: Some("ok".into()),
                        stop_reason: Some("end_turn".into()),
                        error: None,
                        usage: None,
                        checkpoint: None,
                    },
                )
                .await;
        });
        Ok(())
    }

    async fn cancel_turn(&self, _rsid: &str, _reason: CancelReason) -> Result<(), String> {
        Ok(())
    }

    async fn reply_interaction(
        &self,
        _rsid: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        self.received_decisions.lock().unwrap().push(decision.clone());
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
        self.closes
            .lock()
            .unwrap()
            .push(runtime_session_id.to_string());
        self.sinks.lock().unwrap().remove(runtime_session_id);
        Ok(())
    }
}

fn make_store() -> Arc<Store> {
    let store = Arc::new(
        in_memory_store()
            .with_protected_writes(ProtectedWrites::from(host_protected_writes_rules())),
    );
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    store
}

fn make_coord(store: Arc<Store>, rt_root: &std::path::Path) -> Arc<AgentCoordinator> {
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

fn fast_sup_cfg(dir: &std::path::Path) -> StandingSupervisorConfig {
    StandingSupervisorConfig {
        poll_interval: Duration::from_millis(15),
        heartbeat_interval: Duration::from_millis(40),
        close_timeout: Duration::from_millis(500),
        default_cwd: Some(dir.to_path_buf()),
        config_dir: Some(dir.to_path_buf()),
    }
}

async fn wait_until<F: FnMut() -> bool>(label: &str, mut pred: F) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {label}");
}

async fn mcp_call(client: &Client, mcp: &McpBridgeDescriptor, name: &str, args: Value) -> Value {
    let resp: Value = client
        .post(&mcp.endpoint_url)
        .bearer_auth(mcp.bearer_token())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": args },
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(resp.get("error").is_none(), "mcp error for {name}: {resp}");
    assert_ne!(resp["result"]["isError"], true, "tool error for {name}: {resp}");
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

fn emit_wake(store: &Store, actor: &Caller, target: &str, payload: Value) -> StoreEvent {
    store
        .emit_event(actor, EVENT_WAKE_DELIVER, target, Some(payload))
        .unwrap()
}

#[test]
fn standing_deploy_config_validates_fail_closed_and_filters_self_wakes() {
    let ok = AgentsConfigSet::from_toml_str(
        r##"
[agents.lead-prof]
runtime = "alpha"
mcp_capabilities = ["store", "swarm", "tasks"]

[deploy.peer-lead]
type = "lead-prof"
principal = "agent:custom-lead"
handles = ["role:lead", "type:lead-prof"]
leads = ["imp::sandbox", "#lab"]
cwd = "repo"
lifecycle = "standing"
max_concurrent = 1
restart = { policy = "on_failure", min_backoff_ms = 25, max_backoff_ms = 200 }
"##,
    )
    .unwrap();
    let d = &ok.deployments["peer-lead"];
    assert_eq!(d.principal, "custom-lead");
    assert_eq!(d.actor_id(), "agent:custom-lead");
    assert_eq!(d.leads, vec!["channel:imp::sandbox", "channel:lab"]);
    assert_eq!(d.restart.backoff_for_attempt(1), Duration::from_millis(25));
    assert_eq!(d.restart.backoff_for_attempt(2), Duration::from_millis(50));
    assert_eq!(d.restart.backoff_for_attempt(10), Duration::from_millis(200));

    for bad in [
        "[agents.p]\nruntime = \"alpha\"\n[deploy.p]\ntype = \"p\"\n",
        "[agents.p]\nruntime = \"alpha\"\n[deploy.p]\ntype = \"p\"\nlifecycle = \"standing\"\ntarget = \"inproc://\"\n",
        "[agents.p]\nruntime = \"alpha\"\n[deploy.p]\ntype = \"p\"\nlifecycle = \"standing\"\nmax_forks = 1\n",
        "[agents.p]\nruntime = \"alpha\"\n[deploy.p]\ntype = \"p\"\nlifecycle = \"standing\"\nbinding = \"task_claim\"\n",
        "[agents.p]\nruntime = \"alpha\"\n[deploy.p]\ntype = \"p\"\nlifecycle = \"standing\"\nprincipal = \"agents\"\n",
        "[agents.p]\nruntime = \"alpha\"\n[deploy.p]\ntype = \"p\"\nlifecycle = \"standing\"\nworkspace = \"isolated\"\n",
    ] {
        assert!(AgentsConfigSet::from_toml_str(bad).is_err(), "must reject: {bad}");
    }

    let ev = StoreEvent {
        seq: 7,
        kind: EVENT_WAKE_DELIVER.into(),
        actor: "store".into(),
        target: "agent:custom-lead".into(),
        payload: json!({
            "actor": "agent:custom-lead",
            "items": [
                { "actor": "agent:custom-lead", "node_id": "m1", "reason": "reply" },
                { "actor": "human:owner", "node_id": "m2", "reason": "human_post" },
            ]
        }),
        created_at: 100,
        client_op_id: None,
    };
    let filtered = filter_self_wake(&ev, "agent:custom-lead", "custom-lead").unwrap();
    assert_eq!(filtered["actor"], "human:owner");
    assert_eq!(filtered["node_id"], "m2");
    assert_eq!(filtered["coalesced_count"], 1);
}

#[tokio::test]
async fn standing_lead_persists_session_queues_wakes_bridges_principal_and_handles_interaction() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let human = Caller::human("owner").unwrap();
    let router = Caller::agent("wake-router").unwrap();

    // Pre-deploy stale wake must be skipped on initial boot.
    let stale = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "reason": "human_post", "summary": "STALE" }),
    );

    // Seed a human root message on `main` for thread resolution and MCP calls.
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-root-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: human.principal.clone(),
                body: json!({ "body": "Hello lead", "channel": "main", "created_at": 1000 }),
            }],
        )
        .unwrap();

    let toml_cfg = format!(
        r#"
[plugins.agents]
file_checkpoints_enabled = false

[agents.lead-profile]
runtime = "alpha"
display_name = "Alpha Lead"
mcp_capabilities = ["store", "swarm", "tasks"]

[agents.lead-profile.tool_policy]
two_way = "allow"

[deploy.alpha-lead]
type = "lead-profile"
principal = "peer-lead"
handles = ["role:lead", "type:lead-profile"]
leads = ["imp::sandbox"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 30, max_backoff_ms = 200 }}
"#,
        work.display()
    );
    let cfg = AgentsConfigSet::from_toml_str(&toml_cfg).unwrap();
    let rt = FakeStandingRuntime::new("alpha", true);
    #[derive(Default)]
    struct RecordingWaiting(Mutex<Vec<(String, Vec<String>)>>);
    #[async_trait]
    impl McpWaitingHandler for RecordingWaiting {
        async fn plan_initial_waits(
            &self,
            caller: &Caller,
            _node_id: &str,
            targets: &[String],
        ) -> Result<PlannedWaitOps, String> {
            self.0
                .lock()
                .unwrap()
                .push((caller.principal.clone(), targets.to_vec()));
            Ok(PlannedWaitOps {
                tags: targets.iter().map(|t| format!("stub_wait:{t}")).collect(),
                ops: Vec::new(),
            })
        }
        async fn set_waiting_on(
            &self,
            _store: &Arc<dyn impromptu_core::state::StoreBackend>,
            _caller: &Caller,
            _request: Value,
        ) -> Result<Value, String> {
            Err("unused in standing_test".into())
        }
    }
    let waiting = Arc::new(RecordingWaiting::default());
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.set_waiting_handler(waiting.clone());
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();

    let sup = StandingSupervisor::new(coord.clone(), fast_sup_cfg(tmp.path()));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());

    wait_until("standing session opened", || {
        store
            .node_get("agent:peer-lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["runtime_session_id"].is_string())
    }).await;

    // Verify non-ephemeral standing actor node + leads edge + close guard.
    let actor = store.node_get("agent:peer-lead").unwrap().unwrap();
    for tag in ["actor", "agent", "standing", "role:lead", "type:lead-profile", "runtime:alpha"] {
        assert!(actor.has_tag(tag), "missing {tag} in {:?}", actor.tags);
    }
    assert!(!actor.has_tag("offline"));
    assert!(!actor.tags.iter().any(|t| t == "ephemeral" || t.starts_with("ephemeral_for:")));
    assert_eq!(actor.body["spec"]["keep_alive"], true);
    assert_eq!(actor.body["meta"]["lifecycle"], "standing");
    assert_eq!(actor.body["meta"]["managed_by"], MANAGED_BY_AGENTS);
    let leads = store
        .edge_list_kind(Some("agent:peer-lead"), None, Some(EDGE_LEADS))
        .unwrap();
    assert_eq!(leads.len(), 1);
    assert_eq!(leads[0].dst, Handle::Node("channel:imp::sandbox".into()).as_str());

    let open0 = rt.opens()[0].clone();
    let sid = open0.session_id.clone();
    let rsid = open0.runtime_session_id.clone();
    assert_eq!(open0.cwd, work.to_string_lossy());
    assert!(open0.at <= Instant::now());
    assert!(rt.turns().is_empty(), "stale wake {} must not fire", stale.seq);

    let close_err = coord.close_session(&sid).await.unwrap_err();
    assert!(close_err.contains("[invalid_session_state]"), "{close_err}");

    // MCP bridge executes as `agent:peer-lead` (NOT `agent:lead-profile` or `agent:agents`).
    let mcp = open0.mcp.expect("MCP bridge auto-attached");
    let client = Client::builder().no_proxy().build().unwrap();
    let rep = mcp_call(
        &client,
        &mcp,
        "store_reply",
        json!({
            "body": "Confirm plan?",
            "thread_id": "msg-root-1",
            "waiting_on": ["human:owner"],
        }),
    )
    .await;
    let rep_node = store.node_get(rep["message_id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(rep_node.owner, "agent:peer-lead");
    assert_eq!(rep_node.body["author"], "agent:peer-lead");
    assert!(rep_node.has_tag("channel:main"));
    assert!(rep_node.has_tag("stub_wait:human:owner"));
    assert_eq!(
        *waiting.0.lock().unwrap(),
        vec![("agent:peer-lead".to_string(), vec!["human:owner".to_string()])]
    );
    let created_task = mcp_call(
        &client,
        &mcp,
        "task_create",
        json!({
            "title": "Follow-up slice",
            "channel": "imp::sandbox",
            "origin_message_id": "msg-root-1",
            "acceptance": ["verified"],
            "file_scopes": ["agent/**"],
        }),
    )
    .await;
    let task_node = store.node_get(created_task["task_id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(task_node.owner, "agent:peer-lead");
    assert!(task_node.body.get("thread_id").is_none());

    // Self-authored wake & wake for another lead are ignored without starting a turn.
    let self_caller = Caller::agent("peer-lead").unwrap();
    let _ = emit_wake(&store, &self_caller, "agent:peer-lead", json!({ "reason": "self" }));
    let self_relayed = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "agent:peer-lead", "reason": "reply" }),
    );
    let _ = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({ "actor": "human:owner", "reason": "human_post" }),
    );
    wait_until("self wake cursor flushed", || {
        load_standing_state(store.as_ref(), "peer-lead", "alpha-lead")
            .unwrap()
            .is_some_and(|s| s.wake_cursor >= self_relayed.seq)
    }).await;
    assert!(rt.turns().is_empty());

    // Wake 1 pauses in WaitingInteraction; heartbeat advances; Wake 2 queues sequentially.
    let w1 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-root-1",
            "summary": "ASK_APPROVAL",
        }),
    );
    wait_until("waiting interaction", || {
        coord
            .get_session(&sid)
            .unwrap()
            .is_some_and(|s| s.status == SessionStatus::WaitingInteraction)
            && !coord.inbox_broker().pending_for_session(&sid).is_empty()
    }).await;
    let mid_actor = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert_eq!(mid_actor.body["meta"]["active_turn"], true);
    assert_eq!(mid_actor.body["meta"]["active_thread"], "msg-root-1");
    assert!(
        load_standing_state(store.as_ref(), "peer-lead", "alpha-lead")
            .unwrap()
            .unwrap()
            .wake_cursor
            < w1.seq,
        "cursor must not advance before turn completes"
    );
    let hb_before = mid_actor.body["heartbeat_ms"].as_i64().unwrap();

    let w2 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "reason": "mention", "summary": "SECOND_WAKE" }),
    );
    wait_until("heartbeat advances and w2 queued while paused", || {
        let hb = store.node_get("agent:peer-lead").unwrap().unwrap().body["heartbeat_ms"]
            .as_i64()
            .unwrap_or(0);
        let q = sup.statuses().first().map_or(0, |s| s.queued_wakes);
        hb > hb_before && q == 2
    }).await;
    assert_eq!(rt.turns().len(), 1, "w2 must wait until w1 finishes");

    let iid = coord.inbox_broker().pending_for_session(&sid)[0]
        .interaction_id
        .clone();
    coord
        .resolve_interaction(&iid, InteractionDecision::allow_once(&iid))
        .unwrap();

    wait_until("both wakes completed", || {
        store
            .node_get("agent:peer-lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w2.seq))
    }).await;
    let done_actor = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert!(done_actor.body["meta"].get("active_turn").is_none());
    assert!(done_actor.body["meta"]["last_turn_done_ms"].as_i64().unwrap() > 0);
    assert_eq!(rt.opens().len(), 1, "strictly one session open across wakes");
    let turns = rt.turns();
    assert_eq!(turns.len(), 2);
    assert!(!turns[0].turn_id.is_empty());
    assert_eq!(turns[0].runtime_session_id, rsid);
    assert_eq!(turns[1].runtime_session_id, rsid);
    assert!(turns[1].prompt.contains("SECOND_WAKE"));

    // Pause via `manually_stopped` -> offline + closed; wake emitted while paused waits; resume.
    set_standing_manually_stopped(store.as_ref(), "peer-lead", true).unwrap();
    wait_until("paused offline", || {
        let a = store.node_get("agent:peer-lead").unwrap().unwrap();
        let s = coord.get_session(&sid).unwrap().unwrap();
        a.has_tag("offline") && s.status == SessionStatus::Closed
    }).await;
    let w3 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "reason": "mention", "summary": "AFTER_PAUSE" }),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(rt.turns().len(), 2, "must not run while manually_stopped");

    set_standing_manually_stopped(store.as_ref(), "peer-lead", false).unwrap();
    wait_until("resumed and consumed w3", || {
        store
            .node_get("agent:peer-lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w3.seq))
    }).await;
    let opens = rt.opens();
    assert_eq!(opens.len(), 2);
    assert_eq!(opens[1].session_id, sid);
    assert_eq!(
        opens[1].open_mode,
        SessionOpenMode::Resume {
            runtime_session_id: rsid.clone()
        }
    );

    // Clean shutdown marks actor offline and closes session.
    sup.shutdown().await;
    assert!(store.node_get("agent:peer-lead").unwrap().unwrap().has_tag("offline"));
    assert_eq!(coord.get_session(&sid).unwrap().unwrap().status, SessionStatus::Closed);
}

#[tokio::test]
async fn standing_lead_crash_restart_resume_backoff_fallbacks_and_quota_reset() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let router = Caller::agent("wake-router").unwrap();

    let toml_cfg = format!(
        r#"
[plugins.agents]
file_checkpoints_enabled = false
quota_auto_resume_min_jitter_ms = 0
quota_auto_resume_max_jitter_ms = 0

[agents.lead-profile]
runtime = "alpha"
mcp_capabilities = ["store", "swarm", "tasks"]

[deploy.alpha-lead]
type = "lead-profile"
principal = "peer-lead"
handles = ["role:lead"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 40, max_backoff_ms = 160 }}
"#,
        work.display()
    );
    let cfg = AgentsConfigSet::from_toml_str(&toml_cfg).unwrap();
    let rt1 = FakeStandingRuntime::new("alpha", true);
    let coord1 = make_coord(store.clone(), &tmp.path().join("rt"));
    coord1.register_runtime(rt1.clone()).unwrap();
    coord1.apply_config(cfg.clone()).unwrap();
    let sup1 = StandingSupervisor::new(coord1.clone(), fast_sup_cfg(tmp.path()));
    assert!(sup1.reconcile(&cfg.deployments).await.is_empty());
    wait_until("initial open", || !rt1.opens().is_empty()).await;
    let sid = rt1.opens()[0].session_id.clone();
    let rsid = rt1.opens()[0].runtime_session_id.clone();

    // Complete w1 cleanly.
    let w1 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "summary": "FIRST_DONE" }),
    );
    wait_until("w1 done", || {
        store.node_get("agent:peer-lead").unwrap().unwrap().body["meta"]["consumed_wake_seq"]
            == json!(w1.seq)
    }).await;

    // Mid-turn disconnect with one transient resume failure -> backoff + Resume + redeliver w2.
    let w2 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "summary": "HOLD_TURN" }),
    );
    wait_until("w2 started", || rt1.turns().len() == 2).await;
    rt1.push_open_error("connection refused");
    rt1.opens()[0].sink.notify_disconnected("child exited").await;
    wait_until("w2 resumed and restarted", || rt1.opens().len() == 2 && rt1.turns().len() == 3).await;
    {
        let times = rt1.open_attempt_times.lock().unwrap();
        assert!(times.len() >= 3);
        assert!(times[2].duration_since(times[1]) >= Duration::from_millis(35));
    }
    assert_eq!(
        rt1.opens()[1].open_mode,
        SessionOpenMode::Resume {
            runtime_session_id: rsid.clone()
        }
    );
    rt1.hold_gate.notify_waiters();
    wait_until("w2 completed", || {
        store.node_get("agent:peer-lead").unwrap().unwrap().body["meta"]["consumed_wake_seq"]
            == json!(w2.seq)
    }).await;

    // Quota exhaustion pauses without advancing cursor, then resumes via quota_reset trigger.
    *rt1.fail_next_quota.lock().unwrap() = true;
    let w3 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "summary": "QUOTA_WAKE" }),
    );
    wait_until("quota paused", || {
        sup1.statuses().first().is_some_and(|s| s.quota_paused)
    }).await;
    assert_eq!(
        store.node_get("agent:peer-lead").unwrap().unwrap().body["meta"]["consumed_wake_seq"],
        json!(w2.seq)
    );
    let now = epoch_now_ms();
    coord1
        .schedule_quota_auto_resume(&sid, "synthetic:default", None, now - 10, None, now)
        .unwrap()
        .expect("scheduled quota wake");
    wait_until("quota wake completed w3", || {
        store.node_get("agent:peer-lead").unwrap().unwrap().body["meta"]["consumed_wake_seq"]
            == json!(w3.seq)
    }).await;
    sup1.shutdown().await;

    // Host restart with fresh coordinator & runtime -> Resume same session, ZERO duplicate turns.
    let rt2 = FakeStandingRuntime::new("alpha", true);
    let coord2 = make_coord(store.clone(), &tmp.path().join("rt"));
    coord2.register_runtime(rt2.clone()).unwrap();
    coord2.apply_config(cfg.clone()).unwrap();
    let sup2 = StandingSupervisor::new(coord2.clone(), fast_sup_cfg(tmp.path()));
    assert!(sup2.reconcile(&cfg.deployments).await.is_empty());
    wait_until("restart resume", || !rt2.opens().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(rt2.opens()[0].session_id, sid);
    assert_eq!(
        rt2.opens()[0].open_mode,
        SessionOpenMode::Resume {
            runtime_session_id: rsid.clone()
        }
    );
    assert!(rt2.turns().is_empty(), "no duplicate turns after restart");

    // Unrecoverable missing native session -> fresh open with diagnostic.
    rt2.push_open_error("session not found: expired on disk");
    coord2.disconnect_runtime_sessions("alpha", "agent_runtime_restarted");
    wait_until("fresh fallback after missing session", || rt2.opens().len() == 2).await;
    assert_eq!(rt2.opens()[1].open_mode, SessionOpenMode::Create);
    assert_ne!(rt2.opens()[1].session_id, sid);
    wait_until("missing session diagnostic persisted", || {
        load_standing_state(store.as_ref(), "peer-lead", "alpha-lead")
            .unwrap()
            .and_then(|s| s.last_diagnostic)
            .is_some_and(|d| d.contains("missing native session"))
    }).await;
    sup2.shutdown().await;

    // Runtime lacking `resume` capability -> fresh open with diagnostic.
    let rt3 = FakeStandingRuntime::new("alpha", false);
    let coord3 = make_coord(store.clone(), &tmp.path().join("rt"));
    coord3.register_runtime(rt3.clone()).unwrap();
    coord3.apply_config(cfg.clone()).unwrap();
    let sup3 = StandingSupervisor::new(coord3, fast_sup_cfg(tmp.path()));
    assert!(sup3.reconcile(&cfg.deployments).await.is_empty());
    wait_until("no-resume fresh fallback", || {
        load_standing_state(store.as_ref(), "peer-lead", "alpha-lead")
            .unwrap()
            .and_then(|s| s.last_diagnostic)
            .is_some_and(|d| d.contains("lacks resume capability"))
    }).await;
    assert_eq!(rt3.opens()[0].open_mode, SessionOpenMode::Create);
    sup3.shutdown().await;
}

#[tokio::test]
async fn standing_lead_posts_fallback_reply_dedups_store_reply_and_surfaces_errors_once() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let human = Caller::human("owner").unwrap();
    let worker = Caller::agent("worker1").unwrap();
    let router = Caller::agent("wake-router").unwrap();

    for (id, caller, body) in [
        ("msg-h1", &human, "Hello! Testing, testing"),
        ("msg-h2", &human, "Explicit reply please"),
        ("msg-h3", &human, "Retry me"),
        ("msg-a1", &worker, "Internal agent ping"),
    ] {
        store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["message".into()],
                    owner: caller.principal.clone(),
                    body: json!({ "body": body, "channel": "main", "created_at": 1000 }),
                }],
            )
            .unwrap();
    }

    let toml_cfg = format!(
        r#"
[plugins.agents]
file_checkpoints_enabled = false

[agents.lead-profile]
runtime = "alpha"
display_name = "Alpha Lead"
mcp_capabilities = ["store", "swarm", "tasks"]

[agents.lead-profile.tool_policy]
two_way = "allow"

[deploy.alpha-lead]
type = "lead-profile"
principal = "peer-lead"
handles = ["role:lead"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 60, max_backoff_ms = 120 }}
"#,
        work.display()
    );
    let cfg = AgentsConfigSet::from_toml_str(&toml_cfg).unwrap();
    let rt = FakeStandingRuntime::new("alpha", true);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(coord, fast_sup_cfg(tmp.path()));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("session opened", || !rt.opens().is_empty()).await;
    let mcp = rt.opens()[0].mcp.clone().expect("MCP bridge attached");

    let replies_to = |root_id: &str| {
        let dst = format!("node:{root_id}");
        store
            .edge_list_kind(None, Some(&dst), Some("replies_to"))
            .unwrap()
            .into_iter()
            .filter_map(|e| store.node_get(&e.src).unwrap())
            .filter(|n| !n.deleted)
            .collect::<Vec<_>>()
    };

    // 1. Human wake without store_reply posts outcome.message as a fallback thread reply.
    let w1 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "reason": "human_post", "node_id": "msg-h1", "summary": "Hello! Testing, testing" }),
    );
    wait_until("w1 completed", || {
        store
            .node_get("agent:peer-lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w1.seq))
    })
    .await;
    let r1 = replies_to("msg-h1");
    assert_eq!(r1.len(), 1, "expected 1 fallback reply, got {r1:?}");
    assert_eq!(r1[0].owner, "agent:peer-lead");
    assert_eq!(r1[0].body["body"], "ok");
    assert_eq!(r1[0].body["channel"], "main");

    // 2. Non-human wake never auto-posts outcome.message.
    let wa = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "agent:worker1", "reason": "mention", "node_id": "msg-a1", "summary": "ping" }),
    );
    wait_until("wa completed", || {
        store
            .node_get("agent:peer-lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(wa.seq))
    })
    .await;
    assert!(replies_to("msg-a1").is_empty(), "non-human wake must not auto-post");

    // 3. Human wake where the agent calls store_reply mid-turn does NOT double-post.
    let w2 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "reason": "human_post", "node_id": "msg-h2", "summary": "HOLD_TURN" }),
    );
    wait_until("w2 started", || rt.turns().len() == 3).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let _ = mcp_call(
        &client,
        &mcp,
        "store_reply",
        json!({ "body": "explicit reply", "thread_id": "msg-h2" }),
    )
    .await;
    rt.hold_gate.notify_waiters();
    wait_until("w2 completed", || {
        store
            .node_get("agent:peer-lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w2.seq))
    })
    .await;
    let r2 = replies_to("msg-h2");
    assert_eq!(r2.len(), 1, "store_reply must suppress fallback reply: {r2:?}");
    assert_eq!(r2[0].body["body"], "explicit reply");

    // 4. Repeated failures on the same human wake set last_turn_status/last_turn_error, keep the
    //    wake unconsumed, post strictly ONE error reply, then recover and clear error metadata.
    rt.push_turn_error("provider boom 503");
    rt.push_turn_error("provider boom 503");
    let w3 = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "reason": "human_post", "node_id": "msg-h3", "summary": "Retry me" }),
    );
    wait_until("w3 first failure recorded with wake unconsumed", || {
        store.node_get("agent:peer-lead").unwrap().is_some_and(|n| {
            let consumed = n.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0);
            n.body["meta"]["last_turn_status"] == json!("failed")
                && n.body["meta"]["last_turn_error"] == json!("provider boom 503")
                && consumed < w3.seq
        })
    })
    .await;

    wait_until("w3 recovered after 2 retries", || {
        store
            .node_get("agent:peer-lead")
            .unwrap()
            .is_some_and(|n| n.body["meta"]["consumed_wake_seq"] == json!(w3.seq))
    })
    .await;
    let r3 = replies_to("msg-h3");
    let err_replies: Vec<_> = r3
        .iter()
        .filter(|n| n.body.get("error").and_then(Value::as_bool) == Some(true))
        .collect();
    let ok_replies: Vec<_> = r3
        .iter()
        .filter(|n| n.body.get("error").and_then(Value::as_bool) != Some(true))
        .collect();
    assert_eq!(err_replies.len(), 1, "expected strictly 1 deduplicated error reply: {r3:?}");
    let err_text = err_replies[0].body["body"].as_str().unwrap_or("");
    assert!(
        err_text.contains("@peer-lead")
            && err_text.contains("could not respond")
            && err_text.contains("provider boom 503"),
        "unexpected error reply: {err_text}"
    );
    assert_eq!(ok_replies.len(), 1, "expected 1 recovered reply: {r3:?}");
    assert_eq!(ok_replies[0].body["body"], "ok");
    let recovered = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert_eq!(recovered.body["meta"]["last_turn_status"], "completed");
    assert!(recovered.body["meta"].get("last_turn_error").is_none());
    assert!(recovered.body["meta"].get("standing_diagnostic").is_none());
    sup.shutdown().await;
}

#[tokio::test]
async fn standing_lead_times_out_stalled_turn_and_clears_thinking_state() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let human = Caller::human("owner").unwrap();
    let router = Caller::agent("wake-router").unwrap();

    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-stall".into()),
                tags: vec!["message".into()],
                owner: human.principal.clone(),
                body: json!({ "body": "HOLD_TURN", "channel": "main", "created_at": 1000 }),
            }],
        )
        .unwrap();

    let toml_cfg = format!(
        r#"
[plugins.agents]
file_checkpoints_enabled = false

[agents.lead-profile]
runtime = "alpha"
display_name = "Alpha Lead"
mcp_capabilities = ["store", "swarm", "tasks"]

[deploy.alpha-lead]
type = "lead-profile"
principal = "peer-lead"
handles = ["role:lead"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 5000, max_backoff_ms = 5000 }}
"#,
        work.display()
    );
    let cfg = AgentsConfigSet::from_toml_str(&toml_cfg).unwrap();
    let rt = FakeStandingRuntime::new("alpha", true);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(coord, fast_sup_cfg(tmp.path()))
        .with_turn_timeout(Some(Duration::from_millis(120)));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("session opened", || !rt.opens().is_empty()).await;

    let w = emit_wake(
        &store,
        &router,
        "agent:peer-lead",
        json!({ "actor": "human:owner", "reason": "human_post", "node_id": "msg-stall", "summary": "HOLD_TURN" }),
    );
    wait_until("stalled turn timed out and surfaced error", || {
        let actor_ok = store.node_get("agent:peer-lead").unwrap().is_some_and(|n| {
            n.body["meta"].get("active_turn").and_then(Value::as_bool) != Some(true)
                && n.body["meta"]["last_turn_status"] == json!("failed")
                && n.body["meta"]["last_turn_error"]
                    .as_str()
                    .is_some_and(|e| e.contains("timed out"))
        });
        let has_reply = !store
            .edge_list_kind(None, Some("node:msg-stall"), Some("replies_to"))
            .unwrap()
            .is_empty();
        actor_ok && has_reply
    })
    .await;

    let actor = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert!(actor.body["meta"].get("active_phase").is_none(), "actor={actor:?}");
    let consumed = actor.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0);
    assert!(consumed < w.seq, "timed-out wake must remain unconsumed");
    let replies: Vec<_> = store
        .edge_list_kind(None, Some("node:msg-stall"), Some("replies_to"))
        .unwrap()
        .into_iter()
        .filter_map(|e| store.node_get(&e.src).unwrap())
        .collect();
    assert_eq!(replies.len(), 1, "replies={replies:?}");
    assert_eq!(replies[0].body["error"], true);
    assert!(replies[0].body["body"].as_str().unwrap_or("").contains("timed out"));
    sup.shutdown().await;
}

#[tokio::test]
async fn standing_reconcile_preserves_custom_display_name_until_cleared() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let human = Caller::human("owner").unwrap();

    let toml_cfg = format!(
        r#"
[plugins.agents]
file_checkpoints_enabled = false

[agents.lead-profile]
runtime = "alpha"
display_name = "Alpha Lead"
mcp_capabilities = ["store", "swarm", "tasks"]

[deploy.alpha-lead]
type = "lead-profile"
principal = "peer-lead"
handles = ["role:lead"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 5000, max_backoff_ms = 5000 }}
"#,
        work.display()
    );
    let cfg = AgentsConfigSet::from_toml_str(&toml_cfg).unwrap();
    let start_once = |rt_dir: &str| {
        let store = store.clone();
        let cfg = cfg.clone();
        let root = tmp.path().to_path_buf();
        let rt_path = root.join(rt_dir);
        async move {
            let rt = FakeStandingRuntime::new("alpha", true);
            let coord = make_coord(store, &rt_path);
            coord.register_runtime(rt.clone()).unwrap();
            coord.apply_config(cfg.clone()).unwrap();
            let sup = StandingSupervisor::new(coord, fast_sup_cfg(&root));
            assert!(sup.reconcile(&cfg.deployments).await.is_empty());
            wait_until("session opened", || !rt.opens().is_empty()).await;
            sup.shutdown().await;
        }
    };

    start_once("rt1").await;
    let initial = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert_eq!(initial.body["spec"]["display_name"], json!("Alpha Lead"));

    // User rename with meta.display_name_custom = true survives supervisor restart.
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PatchNode {
                id: "agent:peer-lead".into(),
                actor: human.principal.clone(),
                patch: json!({
                    "spec": { "display_name": "Captain Lead" },
                    "meta": { "display_name_custom": true },
                }),
            }],
        )
        .unwrap();
    start_once("rt2").await;
    let renamed = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert_eq!(renamed.body["spec"]["display_name"], json!("Captain Lead"));
    assert_eq!(renamed.body["meta"]["display_name_custom"], json!(true));

    // Blank display_name falls back to profile.display_name on restart.
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PatchNode {
                id: "agent:peer-lead".into(),
                actor: human.principal.clone(),
                patch: json!({ "spec": { "display_name": "   " } }),
            }],
        )
        .unwrap();
    start_once("rt3").await;
    let blank_reset = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert_eq!(blank_reset.body["spec"]["display_name"], json!("Alpha Lead"));

    // Clearing meta.display_name_custom lets profile.display_name refresh again.
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PatchNode {
                id: "agent:peer-lead".into(),
                actor: human.principal.clone(),
                patch: json!({
                    "spec": { "display_name": "Stale Name" },
                    "meta": { "display_name_custom": null },
                }),
            }],
        )
        .unwrap();
    start_once("rt4").await;
    let cleared = store.node_get("agent:peer-lead").unwrap().unwrap();
    assert_eq!(cleared.body["spec"]["display_name"], json!("Alpha Lead"));
}

#[tokio::test]
async fn standing_lead_restart_applies_updated_model_on_resume_and_resets_when_cleared() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();

    let run_with_model = |rt_dir: &str, model: Option<&str>| {
        let store = store.clone();
        let root = tmp.path().to_path_buf();
        let rt_path = root.join(rt_dir);
        let model_line = model.map_or_else(String::new, |m| format!("model = \"{m}\"\n"));
        let toml_cfg = format!(
            r#"
[plugins.agents]
file_checkpoints_enabled = false

[agents.lead-profile]
runtime = "alpha"
{model_line}mcp_capabilities = ["store", "swarm", "tasks"]

[deploy.alpha-lead]
type = "lead-profile"
principal = "peer-lead"
handles = ["role:lead"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 5000, max_backoff_ms = 5000 }}
"#,
            work.display()
        );
        async move {
            let cfg = AgentsConfigSet::from_toml_str(&toml_cfg).unwrap();
            let rt = FakeStandingRuntime::new("alpha", true);
            let coord = make_coord(store, &rt_path);
            coord.register_runtime(rt.clone()).unwrap();
            coord.apply_config(cfg.clone()).unwrap();
            let sup = StandingSupervisor::new(coord.clone(), fast_sup_cfg(&root));
            assert!(sup.reconcile(&cfg.deployments).await.is_empty());
            wait_until("session opened", || !rt.opens().is_empty()).await;
            let open = rt.opens()[0].clone();
            wait_until("session ready", || {
                coord
                    .get_session(&open.session_id)
                    .unwrap()
                    .is_some_and(|r| r.status == SessionStatus::Ready)
            })
            .await;
            let persisted_model = coord.get_session(&open.session_id).unwrap().unwrap().model;
            sup.shutdown().await;
            (open, persisted_model)
        }
    };

    let (o1, m1) = run_with_model("rt1", Some("sonnet")).await;
    assert_eq!(o1.model.as_deref(), Some("sonnet"));
    assert_eq!(m1.as_deref(), Some("sonnet"));

    // Switching to another explicit model within the same provider resumes the session with the
    // new model and persists it on the `agent_session` record.
    let (o2, m2) = run_with_model("rt2", Some("opus")).await;
    assert_eq!(o2.session_id, o1.session_id);
    assert!(matches!(o2.open_mode, SessionOpenMode::Resume { .. }));
    assert_eq!(o2.model.as_deref(), Some("opus"));
    assert_eq!(m2.as_deref(), Some("opus"));

    // Clearing the explicit model back to provider default opens a fresh session so ACP servers
    // cannot retain the prior session's model option.
    let (o3, m3) = run_with_model("rt3", None).await;
    assert_ne!(o3.session_id, o1.session_id);
    assert!(matches!(o3.open_mode, SessionOpenMode::Create));
    assert_eq!(o3.model, None);
    assert_eq!(m3, None);
}

fn standing_lead_toml(work: &std::path::Path, extra_coord: &str) -> String {
    format!(
        r#"
[plugins.agents]
file_checkpoints_enabled = false
{extra_coord}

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
restart = {{ policy = "on_failure", min_backoff_ms = 5000, max_backoff_ms = 5000 }}
"#,
        work.display()
    )
}

async fn run_turn_cancel_command(
    store: &Store,
    coord: Arc<AgentCoordinator>,
    cmd_id: &str,
    params: Value,
) -> AgentCommandNode {
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_session_command_handlers(&mut reg, coord, None).expect("register session handlers");
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), "agent:lead"));
    let mut cfg =
        CommandExecutorConfig::new("primary", "lead", "agent:lead", Some("lead".into()), "b1");
    cfg.max_result_bytes = 64 * 1024;
    let exec = CommandExecutor::new(cfg, backend, reg);
    let mut spec = AgentCommandSpec::new(
        cmd_id,
        Handle::Agent("lead".into()),
        OP_SESSION_TURN_CANCEL,
        DoorClass::TwoWay,
    );
    spec.params = params;
    let ops = spec.to_commit_ops("human:owner").expect("build command ops");
    store
        .backend()
        .commit_with_meta(
            "human:owner",
            &[Precondition::NodeVersion {
                id: cmd_id.to_string(),
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .expect("commit session.turn_cancel");
    let stop = tokio_util::sync::CancellationToken::new();
    exec.process_command(cmd_id, &stop)
        .await
        .expect("process session.turn_cancel");
    let node = store.node_get(cmd_id).unwrap().expect("cmd node exists");
    let edges = store
        .edge_list_kind(Some(cmd_id), None, Some("assigned_to"))
        .unwrap();
    AgentCommandNode::from_node_and_edges(&node, &edges).expect("parse cmd node")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standing_permission_propagates_thread_channel_deadline_and_auto_allows_read_only() {
    assert_eq!(DEFAULT_INTERACTION_TIMEOUT_MS, 60_000);
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("ws");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let human = Caller::human("owner").unwrap();
    let router = Caller::agent("router").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-root-1".into()),
                    tags: vec!["message".into(), "channel:infra".into()],
                    owner: human.principal.clone(),
                    body: json!({ "body": "root 1", "channel": "infra", "created_at": 1000 }),
                },
                CommitOp::PutNode {
                    id: Some("msg-reply-1".into()),
                    tags: vec!["message".into(), "channel:infra".into()],
                    owner: human.principal.clone(),
                    body: json!({
                        "body": "ASK_APPROVAL_300S",
                        "parent_id": "msg-root-1",
                        "channel": "infra",
                        "created_at": 1001
                    }),
                },
                CommitOp::PutNode {
                    id: Some("msg-root-2".into()),
                    tags: vec!["message".into(), "channel:ops".into()],
                    owner: human.principal.clone(),
                    body: json!({ "body": "ASK_APPROVAL", "channel": "ops", "created_at": 1002 }),
                },
            ],
        )
        .unwrap();

    let mut cfg = AgentsConfigSet::from_toml_str(&standing_lead_toml(&work, "")).unwrap();
    assert_eq!(
        cfg.coordinator.permission_policy,
        AgentPermissionPolicy::AutoAllowReadOnly
    );
    let rt = FakeStandingRuntime::new("alpha", true);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(Arc::clone(&coord), fast_sup_cfg(tmp.path()));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("session opened", || !rt.opens().is_empty()).await;
    let sid = rt.opens()[0].session_id.clone();

    // 1. Reply wake in `infra` resolves root `msg-root-1`, carries `channel: infra`, and caps
    //    the runtime's 300s hint to the 60s default with exact `deadline_ms`.
    let w1 = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-reply-1",
            "summary": "ASK_APPROVAL_300S"
        }),
    );
    wait_until("pending w1", || coord.inbox_broker().pending_count() == 1).await;
    let p1 = coord.inbox_broker().list_pending().pop().unwrap();
    assert_eq!(p1.thread_id.as_deref(), Some("msg-root-1"));
    assert_eq!(p1.channel.as_deref(), Some("infra"));
    assert_eq!(p1.timeout_ms, 60_000);
    assert_eq!(p1.deadline_ms, p1.created_at_ms + 60_000);
    let n1 = store.node_get(&p1.inbox_node_id).unwrap().unwrap();
    assert_eq!(n1.body["thread_id"], "msg-root-1");
    assert_eq!(n1.body["channel"], "infra");
    assert_eq!(n1.body["metadata"]["thread_id"], "msg-root-1");
    assert_eq!(n1.body["metadata"]["channel"], "infra");
    assert_eq!(n1.body["timeout_ms"], 60_000);
    assert_eq!(n1.body["created_at_ms"], p1.created_at_ms);
    assert_eq!(n1.body["deadline_ms"], p1.deadline_ms);
    let req_ev = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "decision.requested" && e.target == p1.inbox_node_id)
        .expect("decision.requested event");
    assert_eq!(req_ev.payload["thread_id"], "msg-root-1");
    assert_eq!(req_ev.payload["channel"], "infra");
    assert_eq!(req_ev.payload["deadline_ms"], p1.deadline_ms);

    coord
        .inbox_broker()
        .resolve_as(&human, &p1.interaction_id, InteractionDecision::allow_once(&p1.interaction_id))
        .unwrap();
    wait_until("w1 consumed", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0) >= w1.seq
        })
    })
    .await;
    assert!(coord.inbox_broker().session_turn_context(&sid, None).is_empty());

    // 2. Subsequent wake in `ops` updates to `msg-root-2` with zero stale leak from `w1`.
    let w2 = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-root-2",
            "summary": "ASK_APPROVAL"
        }),
    );
    wait_until("pending w2", || coord.inbox_broker().pending_count() == 1).await;
    let p2 = coord.inbox_broker().list_pending().pop().unwrap();
    let n2 = store.node_get(&p2.inbox_node_id).unwrap().unwrap();
    assert_eq!(n2.body["thread_id"], "msg-root-2");
    assert_eq!(n2.body["channel"], "ops");
    assert_eq!(n2.body["timeout_ms"], 15_000);
    assert_eq!(n2.body["deadline_ms"], p2.created_at_ms + 15_000);
    coord
        .inbox_broker()
        .resolve_as(&human, &p2.interaction_id, InteractionDecision::allow_once(&p2.interaction_id))
        .unwrap();
    wait_until("w2 consumed", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0) >= w2.seq
        })
    })
    .await;

    // 3. Read-only shell command auto-approves immediately under default `AutoAllowReadOnly`
    //    and emits an `agents.permission_auto_allowed` audit event with thread/channel.
    let w3 = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-root-1",
            "summary": "ASK_SHELL_RO"
        }),
    );
    wait_until("w3 auto-allowed & consumed", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0) >= w3.seq
        })
    })
    .await;
    assert_eq!(coord.inbox_broker().pending_count(), 0);
    let ro_dec = rt.received_decisions.lock().unwrap().last().cloned().unwrap();
    assert_eq!(ro_dec.verdict, InteractionVerdict::AllowOnce);
    assert_eq!(ro_dec.decided_by.as_deref(), Some("policy:auto_allow_read_only"));
    let audit = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_PERMISSION_AUTO_ALLOWED)
        .expect("auto-allow audit event");
    assert_eq!(audit.payload["command"], "which imp gcloud && gcloud config list");
    assert_eq!(audit.payload["policy"], "auto_allow_read_only");
    assert_eq!(audit.payload["thread_id"], "msg-root-1");
    assert_eq!(audit.payload["channel"], "infra");

    // 4. Switching policy to `AlwaysAsk` via `apply_config` prompts even for read-only shell.
    cfg.coordinator.permission_policy = AgentPermissionPolicy::AlwaysAsk;
    coord.apply_config(cfg.clone()).unwrap();
    let w4 = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-root-1",
            "summary": "ASK_SHELL_RO"
        }),
    );
    wait_until("pending w4 under AlwaysAsk", || {
        coord.inbox_broker().pending_count() == 1
    })
    .await;
    let p4 = coord.inbox_broker().list_pending().pop().unwrap();
    coord
        .inbox_broker()
        .resolve_as(&human, &p4.interaction_id, InteractionDecision::deny(&p4.interaction_id, "no"))
        .unwrap();
    wait_until("w4 consumed", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0) >= w4.seq
        })
    })
    .await;

    // 5. `AutoAllowInWorkspace` allows in-workspace non-destructive commands, rejects escapes
    //    and destructive commands, and respects `denied_tools` / `PolicyAction::Deny`.
    cfg.coordinator.permission_policy = AgentPermissionPolicy::AutoAllowInWorkspace;
    coord.apply_config(cfg).unwrap();
    let mk_sh = |cmd: &str| InteractionRequest {
        interaction_id: "ix-ws".into(),
        title: "Run".into(),
        timeout_ms: None,
        payload: InteractionPayload::Permission {
            tool_name: "run_command".into(),
            door: DoorClass::OneWay,
            scope: None,
            input_preview: json!({ "command": cmd }),
            reason: None,
        },
    };
    let def_pol = AgentToolPolicy::default();
    assert!(matches!(
        coord.inbox_broker().evaluate_policy_in_workspace(&sid, &def_pol, &mk_sh("mkdir -p sub"), Some(&work)),
        PolicyEvaluation::Immediate(ref d) if d.verdict == InteractionVerdict::AllowOnce
            && d.decided_by.as_deref() == Some("policy:auto_allow_in_workspace")
    ));
    assert!(matches!(
        coord.inbox_broker().evaluate_policy_in_workspace(&sid, &def_pol, &mk_sh("mkdir ../escape"), Some(&work)),
        PolicyEvaluation::RequiresInbox
    ));
    assert!(matches!(
        coord.inbox_broker().evaluate_policy_in_workspace(&sid, &def_pol, &mk_sh("rm -rf sub"), Some(&work)),
        PolicyEvaluation::RequiresInbox
    ));
    let deny_ow = AgentToolPolicy {
        one_way: PolicyAction::Deny,
        ..Default::default()
    };
    assert!(matches!(
        coord.inbox_broker().evaluate_policy_in_workspace(&sid, &deny_ow, &mk_sh("which imp"), Some(&work)),
        PolicyEvaluation::Immediate(ref d) if d.verdict == InteractionVerdict::Deny
    ));
    let denied_tool = AgentToolPolicy {
        denied_tools: vec!["run_command".into()],
        ..Default::default()
    };
    assert!(matches!(
        coord.inbox_broker().evaluate_policy_in_workspace(&sid, &denied_tool, &mk_sh("which imp"), Some(&work)),
        PolicyEvaluation::Immediate(ref d) if d.verdict == InteractionVerdict::Deny
    ));

    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standing_permission_timeout_expires_inbox_and_returns_non_fatal_denial() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("ws");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let human = Caller::human("owner").unwrap();
    let router = Caller::agent("router").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-to".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: human.principal.clone(),
                body: json!({ "body": "ASK_APPROVAL_300S", "channel": "main", "created_at": 1000 }),
            }],
        )
        .unwrap();

    let cfg = AgentsConfigSet::from_toml_str(&standing_lead_toml(
        &work,
        "default_interaction_timeout_ms = 120",
    ))
    .unwrap();
    let rt = FakeStandingRuntime::new("alpha", true);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(Arc::clone(&coord), fast_sup_cfg(tmp.path()));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("session opened", || !rt.opens().is_empty()).await;

    let w = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-to",
            "summary": "ASK_APPROVAL_300S"
        }),
    );
    wait_until("turn completed after non-fatal permission timeout", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0) >= w.seq
                && n.body["meta"]["last_turn_status"] == json!("completed")
        })
    })
    .await;

    let dec = rt.received_decisions.lock().unwrap().last().cloned().unwrap();
    assert_eq!(dec.verdict, InteractionVerdict::Deny);
    assert_eq!(dec.decided_by.as_deref(), Some(DECIDED_BY_POLICY_TIMEOUT));
    assert_eq!(
        dec.reason.as_deref(),
        Some(
            "Permission request timed out after 120ms without user approval; tool was not executed. \
             Explain what you were trying to do or ask the user how to proceed."
        )
    );
    assert_eq!(
        dec.content,
        Some(json!({
            "code": "permission_timeout",
            "timed_out": true,
            "timeout_ms": 120,
            "executed": false,
        }))
    );

    let sid = rt.opens()[0].session_id.clone();
    let inbox = store
        .node_get(&format!("inbox-{sid}-{}", dec.interaction_id))
        .unwrap()
        .expect("inbox node");
    assert_eq!(inbox.body["status"], "cancelled");
    assert_eq!(inbox.body["decision_status"], "cancelled");
    assert_eq!(inbox.body["timed_out"], true);
    assert!(inbox.body["expired_at_ms"].as_i64().is_some());
    assert_eq!(inbox.body["close_reason"], "timed out after 120ms");
    assert_eq!(
        inbox.body["deadline_ms"].as_i64(),
        inbox.body["created_at_ms"].as_i64().map(|c| c + 120)
    );
    assert_eq!(coord.inbox_broker().pending_count(), 0);

    let replies: Vec<_> = store
        .edge_list_kind(None, Some("node:msg-to"), Some("replies_to"))
        .unwrap()
        .into_iter()
        .filter_map(|e| store.node_get(&e.src).unwrap())
        .collect();
    assert_eq!(replies.len(), 1, "replies={replies:?}");
    assert!(replies[0].body["body"]
        .as_str()
        .unwrap_or("")
        .contains("continuing without tool: Permission request timed out after 120ms"));

    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standing_stall_watchdog_pauses_on_permission_clears_on_progress_and_cancels_via_command() {
    assert_eq!(DEFAULT_STANDING_STALL_TIMEOUT, Duration::from_secs(90));
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("ws");
    std::fs::create_dir_all(&work).unwrap();
    let store = make_store();
    let human = Caller::human("owner").unwrap();
    let router = Caller::agent("router").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-wd".into()),
                tags: vec!["message".into(), "channel:infra".into()],
                owner: human.principal.clone(),
                body: json!({ "body": "watchdog", "channel": "infra", "created_at": 1000 }),
            }],
        )
        .unwrap();

    let cfg = AgentsConfigSet::from_toml_str(&standing_lead_toml(&work, "")).unwrap();
    let rt = FakeStandingRuntime::new("alpha", true);
    let coord = make_coord(store.clone(), &tmp.path().join("rt"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();
    let sup = StandingSupervisor::new(Arc::clone(&coord), fast_sup_cfg(tmp.path()))
        .with_stall_timeout(Some(Duration::from_millis(120)))
        .with_turn_timeout(Some(Duration::from_secs(10)));
    assert!(sup.reconcile(&cfg.deployments).await.is_empty());
    wait_until("session opened", || !rt.opens().is_empty()).await;
    let open = rt.opens()[0].clone();
    let sid = open.session_id.clone();

    // 1. Watchdog stays paused while a permission prompt is actively counting down.
    let w1 = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-wd",
            "summary": "ASK_APPROVAL"
        }),
    );
    wait_until("permission pending", || coord.inbox_broker().pending_count() == 1).await;
    tokio::time::sleep(Duration::from_millis(220)).await;
    let actor_waiting = store.node_get("agent:lead").unwrap().unwrap();
    assert_ne!(
        actor_waiting.body["meta"].get("active_turn_stalled"),
        Some(&json!(true)),
        "watchdog must not fire while waiting on permission: {:?}",
        actor_waiting.body["meta"]
    );
    assert_eq!(
        actor_waiting.body["meta"].get("active_phase"),
        Some(&json!("waiting")),
        "standing actor must surface active_phase=waiting while blocked on permission: {:?}",
        actor_waiting.body["meta"]
    );
    let p1 = coord.inbox_broker().list_pending().pop().unwrap();
    let p1_node = store.node_get(&p1.inbox_node_id).unwrap().unwrap();
    assert!(
        p1_node.has_tag("thread:msg-wd"),
        "permission inbox node must carry thread:<id> tag for thread history: {:?}",
        p1_node.tags
    );
    coord
        .inbox_broker()
        .resolve_as(&human, &p1.interaction_id, InteractionDecision::allow_once(&p1.interaction_id))
        .unwrap();
    let p1_resolved = store.node_get(&p1.inbox_node_id).unwrap().unwrap();
    assert!(
        p1_resolved.has_tag("thread:msg-wd"),
        "resolved permission inbox node must retain thread:<id> tag: {:?}",
        p1_resolved.tags
    );
    wait_until("w1 done", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0) >= w1.seq
        })
    })
    .await;

    // 2. Hung turn triggers stall actor-meta + `agents.turn_stalled` event; progress clears it;
    //    subsequent stall is aborted via in-process `session.turn_cancel`.
    let w2 = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-wd",
            "summary": "HOLD_TURN"
        }),
    );
    wait_until("w2 stalled", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"].get("active_turn_stalled") == Some(&json!(true))
        }) && store
            .events_since(w2.seq, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == EVENT_TURN_STALLED && e.payload["stalled"] == json!(true))
    })
    .await;
    let stalled_meta = store.node_get("agent:lead").unwrap().unwrap().body["meta"].clone();
    let w2_turn_id = stalled_meta["active_turn_id"].as_str().unwrap().to_string();
    assert_eq!(stalled_meta["session_id"], json!(sid));
    assert_eq!(stalled_meta["active_thread"], json!("msg-wd"));
    assert_eq!(stalled_meta["active_stall_reason"], json!("no turn progress for 120ms"));
    assert!(stalled_meta["active_turn_stalled_at_ms"].as_i64().is_some());
    assert!(stalled_meta["active_last_progress_ms"].as_i64().is_some());
    let stall_ev = store
        .events_since(w2.seq, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_TURN_STALLED && e.payload["stalled"] == json!(true))
        .unwrap();
    assert_eq!(stall_ev.payload["event"], "imp-turn-stall");
    assert_eq!(stall_ev.payload["thread_id"], "msg-wd");
    assert_eq!(stall_ev.payload["channel"], "infra");
    assert_eq!(stall_ev.payload["session_id"], sid);
    assert_eq!(stall_ev.payload["turn_id"], w2_turn_id);

    // Emit a stream token delta -> clears stall metadata and emits `stalled: false`.
    open.sink
        .emit(
            Some(&w2_turn_id),
            AgentEvent::MessageDelta {
                role: MessageRole::Assistant,
                delta: "still working".into(),
                item_id: None,
            },
        )
        .await
        .unwrap();
    wait_until("w2 stall cleared on progress", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"].get("active_turn_stalled").is_none()
        }) && store
            .events_since(stall_ev.seq, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == EVENT_TURN_STALLED && e.payload["stalled"] == json!(false))
    })
    .await;

    // Mid-turn permission request transitions active_phase thinking -> waiting -> thinking.
    open.sink
        .emit(
            Some(&w2_turn_id),
            AgentEvent::InteractionRequested {
                request: InteractionRequest {
                    interaction_id: "ix-w2-mid".into(),
                    title: "Run echo mid".into(),
                    timeout_ms: Some(10_000),
                    payload: InteractionPayload::Permission {
                        tool_name: "Bash".into(),
                        door: DoorClass::OneWay,
                        scope: None,
                        input_preview: json!({ "command": "echo mid" }),
                        reason: Some("mid-turn check".into()),
                    },
                },
            },
        )
        .await
        .unwrap();
    wait_until("w2 active_phase=waiting", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"].get("active_phase") == Some(&json!("waiting"))
        })
    })
    .await;
    coord
        .inbox_broker()
        .resolve_as(&human, "ix-w2-mid", InteractionDecision::deny("ix-w2-mid", "nope"))
        .unwrap();
    wait_until("w2 active_phase=thinking after resolve", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"].get("active_phase") == Some(&json!("thinking"))
        })
    })
    .await;

    // Stall again, then abort via in-process `session.turn_cancel`.
    wait_until("w2 re-stalled", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"].get("active_turn_stalled") == Some(&json!(true))
        })
    })
    .await;
    let cmd1 = run_turn_cancel_command(
        &store,
        Arc::clone(&coord),
        "cmd:cancel-inproc",
        json!({
            "session_id": sid,
            "turn_id": w2_turn_id,
            "thread_id": "msg-wd",
            "channel": "infra"
        }),
    )
    .await;
    assert_eq!(cmd1.status, AgentCommandStatus::Succeeded, "cmd1={cmd1:?}");
    assert_eq!(cmd1.result.as_ref().unwrap()["cancel_requested"], json!(false));
    wait_until("w2 cancelled cleanly", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            let m = &n.body["meta"];
            m.get("active_turn").is_none()
                && m.get("active_turn_stalled").is_none()
                && m.get("active_turn_stalled_at_ms").is_none()
                && m.get("active_stall_reason").is_none()
                && m["last_turn_status"] == json!("interrupted")
                && m["consumed_wake_seq"].as_u64().unwrap_or(0) >= w2.seq
        })
    })
    .await;

    // 3. Cross-process `session.turn_cancel` (separate coordinator without `sid` live)
    //    requests cancellation via actor meta and aborts the hung standing turn cleanly.
    let w3 = emit_wake(
        &store,
        &router,
        "agent:lead",
        json!({
            "actor": "human:owner",
            "reason": "human_post",
            "node_id": "msg-wd",
            "summary": "HOLD_TURN"
        }),
    );
    wait_until("w3 stalled", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            n.body["meta"].get("active_turn_stalled") == Some(&json!(true))
                && n.body["meta"]["active_wake_seq"] == json!(w3.seq)
        })
    })
    .await;
    let w3_turn_id = store.node_get("agent:lead").unwrap().unwrap().body["meta"]["active_turn_id"]
        .as_str()
        .unwrap()
        .to_string();
    let remote_coord = make_coord(store.clone(), &tmp.path().join("rt-remote"));
    let cmd2 = run_turn_cancel_command(
        &store,
        remote_coord,
        "cmd:cancel-xproc",
        json!({
            "session_id": sid,
            "turn_id": w3_turn_id,
            "thread_id": "msg-wd",
            "channel": "infra"
        }),
    )
    .await;
    assert_eq!(cmd2.status, AgentCommandStatus::Succeeded, "cmd2={cmd2:?}");
    assert_eq!(cmd2.result.as_ref().unwrap()["cancel_requested"], json!(true));
    wait_until("w3 cancelled cross-process", || {
        store.node_get("agent:lead").unwrap().is_some_and(|n| {
            let m = &n.body["meta"];
            m.get("active_turn").is_none()
                && m.get("active_turn_stalled").is_none()
                && m.get("cancel_requested_turn_id").is_none()
                && m["last_turn_status"] == json!("interrupted")
                && m["consumed_wake_seq"].as_u64().unwrap_or(0) >= w3.seq
        })
    })
    .await;

    // Idle cross-process cancel is a no-op and must not leave stale cancel_requested_* metadata.
    let idle_remote = make_coord(store.clone(), &tmp.path().join("rt-remote-idle"));
    let cmd3 = run_turn_cancel_command(
        &store,
        idle_remote,
        "cmd:cancel-idle",
        json!({ "session_id": sid }),
    )
    .await;
    assert_eq!(cmd3.status, AgentCommandStatus::Succeeded, "cmd3={cmd3:?}");
    let idle_actor = store.node_get("agent:lead").unwrap().unwrap();
    assert!(idle_actor.body["meta"].get("cancel_requested_turn_id").is_none());
    assert!(idle_actor.body["meta"].get("cancel_requested_reason").is_none());

    sup.shutdown().await;
}
