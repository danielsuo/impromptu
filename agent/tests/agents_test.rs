//! Hermetic unit, edge-case, `MockAgentRuntime` end-to-end, and `core::rpc` v1 tests for
//! `impromptu_agents` (`agent/`).

use async_trait::async_trait;
use impromptu_agents::wire::{
    self, agent_origin, agent_runtime_method_specs, export_wire_schemas,
    validate_agent_runtime_contracts, wire_schema_bundle, AgentCapabilities, AgentEvent,
    AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy, AgentUsageEvent, AgentUsageReport,
    CancelReason, CredentialBinding, DefaultAgentPreset, DiffFileStatus, DiffFileSummary,
    DisjointTokenUsage, DoorClass, ElicitationMode, HookPhase, InteractionDecision,
    InteractionPayload, InteractionRequest, InteractionVerdict, McpMountSpec, McpMountTransport,
    MessageRole, PolicyAction, PoolHealthSignals, QuestionOption, QuestionPrompt, QuotaConstraint,
    QuotaPoolKind, QuotaProfile, QuotaSnapshot, RuntimeSessionHandle, RuntimeUsageSnapshot,
    SessionCheckpoint, SessionIsolation, SessionOpenMode, SessionStatus, SharingScope, SteerInput,
    SubagentStatus, TokenJob, ToolCallPhase, TurnCompletionStatus, TurnFailureCode, TurnInput,
    UsageCallOutcome, UsageContextTier, UsageCost, UsageCostSource, UsageProvenance,
    UsageSourceKind, UsageTarget, AGENT_RUNTIME_CONTRACT, AGENT_RUNTIME_CONTRACT_VERSION,
    NATIVE_IMP_ORIGIN,
};
use impromptu_agents::{
    compute_key_fp8, effective_bucket_key, effective_bucket_keys, is_subscription_bucket_key,
    plugin_builder_with, register_agent_graph_schemas, should_skip_legacy_trace_ingest,
    validate_key_fp8, AgentCoordinator, AgentEventSink, AgentProfileConfig, AgentProfileSource,
    AgentRegistry, AgentRuntime, Agents, AgentsConfigSet, CreateSessionRequest, ForkSessionRequest,
    IngestOutcome, InteractionContext, InteractionResolveParams, PendingInteractionInfo,
    PolicyEvaluation, ResumeSessionRequest, SessionGetParams, TapeReadParams, UsageBridge,
    AGENTS_PLUGIN_TOML, DECISION_NODE_TAG, EDGE_DERIVED_FROM, EDGE_KIND_INBOX_RELATES_TO,
    EDGE_RELATES_TO, EDGE_WORKING_ON, INBOX_KIND_DECISION_REQUEST, INBOX_KIND_INPUT_REQUEST,
    INBOX_KIND_TOOL_ACCESS_REQUEST,
    METHOD_AGENTS_INTERACTION_RESOLVE, METHOD_AGENTS_PROFILES_LIST, METHOD_AGENTS_RUNTIMES_LIST,
    METHOD_AGENTS_SESSIONS_LIST, METHOD_AGENTS_SESSION_GET, METHOD_AGENTS_TAPE_READ,
    METHOD_AGENTS_USAGE_SNAPSHOT, METHOD_AGENTS_WIRE_SCHEMAS, PLUGIN_NAME,
};
use impromptu_core::plugin::{PluginManifest, METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO};
use impromptu_core::rpc::{validate_json_schema, validate_schema_definition};
use impromptu_core::{Context, Plugin};
use impromptu_core::state::{Caller, CommitOp, Precondition, StoreBackendExt};
use impromptu_store::{in_memory_store, Store};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// In-memory synthetic MockAgentRuntime (zero concrete vendor/CLI coupling)
// ---------------------------------------------------------------------------

struct MockSessionState {
    spec: AgentSessionSpec,
    sink: AgentEventSink,
    steers: Vec<SteerInput>,
    cancels: Vec<CancelReason>,
    decisions: Vec<InteractionDecision>,
    pending_reply: BTreeMap<String, oneshot::Sender<InteractionDecision>>,
    reverted: Vec<String>,
    closed: bool,
    pulled_usage: RuntimeUsageSnapshot,
}

#[derive(Clone)]
struct MockAgentRuntime {
    descriptor: AgentRuntimeDescriptor,
    next_id: Arc<AtomicU64>,
    sessions: Arc<Mutex<BTreeMap<String, MockSessionState>>>,
    turn_plan: Arc<Mutex<BTreeMap<String, TurnBehavior>>>,
}

#[derive(Clone)]
enum TurnBehavior {
    FullEventSweep {
        interaction: InteractionRequest,
        usage: Box<AgentUsageReport>,
        reply: String,
    },
    AwaitSteerThenComplete {
        reply_prefix: String,
    },
    HoldInteraction {
        interaction: InteractionRequest,
    },
    SimpleReply(String),
}

impl MockAgentRuntime {
    fn new(runtime_id: &str, caps: AgentCapabilities) -> Self {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "max_turns": { "type": "integer", "minimum": 1, "maximum": 200 },
                "approval_mode": { "type": "string", "enum": ["strict", "balanced", "auto"] },
                "sandbox": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "network": { "type": "boolean" },
                        "max_procs": { "type": "integer", "minimum": 1 },
                        "writable_roots": { "type": "array", "items": { "type": "string", "minLength": 1 } }
                    }
                }
            }
        });
        let descriptor = AgentRuntimeDescriptor {
            runtime_id: runtime_id.into(),
            display_name: format!("Mock Runtime ({runtime_id})"),
            provider_family: "acme_ai".into(),
            runtime_version: Some("1.0.0".into()),
            capabilities: caps,
            config_schema: schema,
            default_config: json!({
                "max_turns": 16,
                "approval_mode": "balanced",
                "sandbox": { "network": false, "max_procs": 32 }
            }),
            default_preset: DefaultAgentPreset {
                agent_id: runtime_id.into(),
                display_name: Some(format!("Default {runtime_id}")),
                model: Some("acme-m1".into()),
                effort: Some("high".into()),
                mcp_capabilities: vec!["store".into(), "tasks".into()],
                system_prompt_append: None,
                isolation: SessionIsolation::Shared,
                tool_policy: AgentToolPolicy::default(),
            },
        };
        Self {
            descriptor,
            next_id: Arc::new(AtomicU64::new(1)),
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            turn_plan: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    fn full_caps(runtime_id: &str) -> Self {
        Self::new(
            runtime_id,
            AgentCapabilities {
                resume: true,
                fork: true,
                revert: true,
                steer: true,
                cancel: true,
                mcp_attach: true,
                hooks: true,
                interactive_permissions: true,
                interactive_questions: true,
                interactive_elicitation: true,
                subagents: true,
                live_usage: true,
                live_quota: true,
            },
        )
    }

    fn plan_turn(&self, turn_id: &str, behavior: TurnBehavior) {
        self.turn_plan
            .lock()
            .unwrap()
            .insert(turn_id.into(), behavior);
    }

    fn set_pulled_usage(&self, rsid: &str, snap: RuntimeUsageSnapshot) {
        self.sessions
            .lock()
            .unwrap()
            .get_mut(rsid)
            .unwrap()
            .pulled_usage = snap;
    }

    fn session_spec(&self, rsid: &str) -> AgentSessionSpec {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .unwrap()
            .spec
            .clone()
    }

    fn decisions(&self, rsid: &str) -> Vec<InteractionDecision> {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .unwrap()
            .decisions
            .clone()
    }

    fn steers(&self, rsid: &str) -> Vec<SteerInput> {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .unwrap()
            .steers
            .clone()
    }

    fn cancels(&self, rsid: &str) -> Vec<CancelReason> {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .unwrap()
            .cancels
            .clone()
    }

    fn is_closed(&self, rsid: &str) -> bool {
        self.sessions.lock().unwrap().get(rsid).unwrap().closed
    }

    fn sink_for(&self, rsid: &str) -> AgentEventSink {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .unwrap()
            .sink
            .clone()
    }

    fn simulate_crash(&self, rsid: &str, reason: &str) -> AgentEventSink {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .unwrap()
            .sink
            .clone()
            .tap_reason(reason)
    }
}

trait SinkTap {
    fn tap_reason(self, _reason: &str) -> Self;
}
impl SinkTap for AgentEventSink {
    fn tap_reason(self, _reason: &str) -> Self {
        self
    }
}

#[async_trait]
impl AgentRuntime for MockAgentRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.descriptor
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        sink: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let rsid = match &spec.open_mode {
            SessionOpenMode::Resume { runtime_session_id } => runtime_session_id.clone(),
            SessionOpenMode::Create | SessionOpenMode::Fork { .. } => format!(
                "{}-native-{}",
                self.descriptor.runtime_id,
                self.next_id.fetch_add(1, Ordering::Relaxed)
            ),
        };
        self.sessions.lock().unwrap().insert(
            rsid.clone(),
            MockSessionState {
                spec,
                sink,
                steers: vec![],
                cancels: vec![],
                decisions: vec![],
                pending_reply: BTreeMap::new(),
                reverted: vec![],
                closed: false,
                pulled_usage: RuntimeUsageSnapshot::default(),
            },
        );
        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model: Some("acme-m1".into()),
            resolved_account_id: None,
            initial_checkpoint: None,
        })
    }

    async fn start_turn(&self, rsid: &str, input: TurnInput) -> Result<(), String> {
        let plan = self
            .turn_plan
            .lock()
            .unwrap()
            .remove(&input.turn_id)
            .unwrap_or_else(|| TurnBehavior::SimpleReply(format!("echo:{}", input.prompt)));
        let sink = self
            .sessions
            .lock()
            .unwrap()
            .get(rsid)
            .ok_or_else(|| format!("unknown mock session '{rsid}'"))?
            .sink
            .clone();
        let sessions = self.sessions.clone();
        let rsid_owned = rsid.to_string();
        let tid = input.turn_id.clone();

        tokio::spawn(async move {
            match plan {
                TurnBehavior::FullEventSweep {
                    interaction,
                    usage,
                    reply,
                } => {
                    let (tx, rx) = oneshot::channel();
                    sessions
                        .lock()
                        .unwrap()
                        .get_mut(&rsid_owned)
                        .unwrap()
                        .pending_reply
                        .insert(interaction.interaction_id.clone(), tx);

                    sink.emit(
                        Some(&tid),
                        AgentEvent::ThoughtDelta {
                            delta: "planning edit".into(),
                            item_id: None,
                        },
                    )
                    .await
                    .unwrap();
                    sink.emit(
                        Some(&tid),
                        AgentEvent::ToolCall {
                            call_id: "call-1".into(),
                            tool_name: "write_file".into(),
                            phase: ToolCallPhase::Started,
                            door: Some(DoorClass::TwoWay),
                            input: Some(json!({"path": "src/lib.rs"})),
                            output: None,
                            is_error: false,
                        },
                    )
                    .await
                    .unwrap();
                    sink.emit(
                        Some(&tid),
                        AgentEvent::InteractionRequested {
                            request: interaction,
                        },
                    )
                    .await
                    .unwrap();
                    let decision = rx.await.unwrap();
                    assert!(decision.verdict.is_approved());

                    sink.emit(
                        Some(&tid),
                        AgentEvent::ToolCall {
                            call_id: "call-1".into(),
                            tool_name: "write_file".into(),
                            phase: ToolCallPhase::Completed,
                            door: Some(DoorClass::TwoWay),
                            input: None,
                            output: Some(json!({"written": 42})),
                            is_error: false,
                        },
                    )
                    .await
                    .unwrap();
                    sink.emit(
                        Some(&tid),
                        AgentEvent::DiffUpdated {
                            files: vec![DiffFileSummary {
                                path: "src/lib.rs".into(),
                                status: DiffFileStatus::Modified,
                                additions: 12,
                                deletions: 3,
                            }],
                            unified_diff: Some("@@ -1,1 +1,2 @@\n+pub fn ok() {}\n".into()),
                            checkpoint_id: Some("ckpt-native-1".into()),
                        },
                    )
                    .await
                    .unwrap();
                    sink.emit(
                        Some(&tid),
                        AgentEvent::SubagentUpdated {
                            subagent_id: "sub-1".into(),
                            status: SubagentStatus::Completed,
                            name: Some("helper".into()),
                            summary: Some("verified invariants".into()),
                        },
                    )
                    .await
                    .unwrap();
                    sink.emit(
                        Some(&tid),
                        AgentEvent::HookFired {
                            hook_name: "stop".into(),
                            phase: HookPhase::Completed,
                            stop_hook_active: false,
                            blocked: false,
                            detail: Some("stop check passed".into()),
                        },
                    )
                    .await
                    .unwrap();
                    sink.emit(
                        Some(&tid),
                        AgentEvent::MessageDelta {
                            role: MessageRole::Assistant,
                            delta: reply.clone(),
                            item_id: None,
                        },
                    )
                    .await
                    .unwrap();
                    sink.emit(
                        Some(&tid),
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Completed,
                            message: Some(reply),
                            stop_reason: Some("end_turn".into()),
                            error: None,
                            usage: Some(usage),
                            checkpoint: Some(SessionCheckpoint {
                                checkpoint_id: "ckpt-native-1".into(),
                                session_id: String::new(),
                                turn_seq: 0,
                                turn_id: String::new(),
                                runtime_ref: Some("git:aaa111".into()),
                                workspace_ref: Some("ws:snap-1".into()),
                                tape_seq: 0,
                                created_at_ms: 0,
                                label: Some("after turn 1".into()),
                            }),
                        },
                    )
                    .await
                    .unwrap();
                }
                TurnBehavior::AwaitSteerThenComplete { reply_prefix } => {
                    let steer_text = loop {
                        if let Some(s) = sessions
                            .lock()
                            .unwrap()
                            .get(&rsid_owned)
                            .and_then(|st| st.steers.first().map(|x| x.prompt.clone()))
                        {
                            break s;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    };
                    let msg = format!("{reply_prefix}:{steer_text}");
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
                TurnBehavior::HoldInteraction { interaction } => {
                    let (tx, rx) = oneshot::channel();
                    sessions
                        .lock()
                        .unwrap()
                        .get_mut(&rsid_owned)
                        .unwrap()
                        .pending_reply
                        .insert(interaction.interaction_id.clone(), tx);
                    let _ = sink
                        .emit(
                            Some(&tid),
                            AgentEvent::InteractionRequested {
                                request: interaction,
                            },
                        )
                        .await;
                    if let Ok(decision) = rx.await {
                        if decision.verdict == InteractionVerdict::Deny
                            && decision.decided_by.as_deref()
                                == Some(impromptu_agents::DECIDED_BY_POLICY_TIMEOUT)
                        {
                            let _ = sink
                                .emit(
                                    Some(&tid),
                                    AgentEvent::TurnCompleted {
                                        turn_id: tid.clone(),
                                        status: TurnCompletionStatus::Completed,
                                        message: decision.reason.clone(),
                                        stop_reason: Some("permission_timeout_denied".into()),
                                        error: None,
                                        usage: None,
                                        checkpoint: None,
                                    },
                                )
                                .await;
                        } else if decision.verdict == InteractionVerdict::Timeout {
                            let _ = sink
                                .emit(
                                    Some(&tid),
                                    AgentEvent::TurnCompleted {
                                        turn_id: tid.clone(),
                                        status: TurnCompletionStatus::Failed,
                                        message: None,
                                        stop_reason: Some("interaction_timeout".into()),
                                        error: Some(wire::TurnFailure::new(
                                            TurnFailureCode::Timeout,
                                            "interaction timed out",
                                        )),
                                        usage: None,
                                        checkpoint: None,
                                    },
                                )
                                .await;
                        }
                    }
                }
                TurnBehavior::SimpleReply(msg) => {
                    let _ = sink
                        .emit(
                            Some(&tid),
                            AgentEvent::MessageDelta {
                                role: MessageRole::Assistant,
                                delta: msg.clone(),
                                item_id: None,
                            },
                        )
                        .await;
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
            }
        });
        Ok(())
    }

    async fn steer_turn(&self, rsid: &str, input: SteerInput) -> Result<(), String> {
        self.sessions
            .lock()
            .unwrap()
            .get_mut(rsid)
            .ok_or_else(|| format!("unknown session '{rsid}'"))?
            .steers
            .push(input);
        Ok(())
    }

    async fn cancel_turn(&self, rsid: &str, reason: CancelReason) -> Result<(), String> {
        self.sessions
            .lock()
            .unwrap()
            .get_mut(rsid)
            .ok_or_else(|| format!("unknown session '{rsid}'"))?
            .cancels
            .push(reason);
        Ok(())
    }

    async fn reply_interaction(
        &self,
        rsid: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        let tx = {
            let mut g = self.sessions.lock().unwrap();
            let st = g
                .get_mut(rsid)
                .ok_or_else(|| format!("unknown session '{rsid}'"))?;
            st.decisions.push(decision.clone());
            st.pending_reply.remove(&decision.interaction_id)
        };
        if let Some(tx) = tx {
            let _ = tx.send(decision);
        }
        Ok(())
    }

    async fn revert_session(
        &self,
        rsid: &str,
        checkpoint: &SessionCheckpoint,
    ) -> Result<SessionCheckpoint, String> {
        self.sessions
            .lock()
            .unwrap()
            .get_mut(rsid)
            .ok_or_else(|| format!("unknown session '{rsid}'"))?
            .reverted
            .push(checkpoint.checkpoint_id.clone());
        Ok(checkpoint.clone())
    }

    async fn close_session(&self, rsid: &str) -> Result<(), String> {
        self.sessions
            .lock()
            .unwrap()
            .get_mut(rsid)
            .ok_or_else(|| format!("unknown session '{rsid}'"))?
            .closed = true;
        Ok(())
    }

    async fn usage_snapshot(&self, rsid: &str) -> Result<RuntimeUsageSnapshot, String> {
        Ok(self
            .sessions
            .lock()
            .unwrap()
            .get(rsid)
            .ok_or_else(|| format!("unknown session '{rsid}'"))?
            .pulled_usage
            .clone())
    }
}

fn new_schema_store() -> Arc<Store> {
    let store = Arc::new(in_memory_store());
    store.register_graph_schemas(register_agent_graph_schemas).expect("register agent schemas");
    store
}

async fn wait_until_pending(coord: &AgentCoordinator, sid: &str) -> PendingInteractionInfo {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(p) = coord
                .inbox_broker()
                .pending_for_session(sid)
                .into_iter()
                .next()
            {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("timed out waiting for pending interaction")
}

// ---------------------------------------------------------------------------
// 1. Wire schemas, all 8 AgentEvent variants & plugin.toml contract checks
// ---------------------------------------------------------------------------

#[test]
fn wire_schemas_and_all_eight_events_round_trip() {
    let schemas = export_wire_schemas();
    for required in [
        "AgentRuntimeDescriptor",
        "AgentCapabilities",
        "AgentSessionSpec",
        "AgentEvent",
        "AgentEventEnvelope",
        "AgentUsageEvent",
        "InteractionDecision",
        "InteractionRequest",
        "QuotaProfile",
        "QuotaSnapshot",
        "SessionCheckpoint",
    ] {
        let sc = schemas
            .get(required)
            .unwrap_or_else(|| panic!("missing exported wire schema '{required}'"));
        validate_schema_definition(sc)
            .unwrap_or_else(|e| panic!("invalid JSON Schema for '{required}': {e}"));
    }

    let bundle = wire_schema_bundle();
    assert_eq!(bundle["contract"], AGENT_RUNTIME_CONTRACT);
    assert_eq!(bundle["version"], AGENT_RUNTIME_CONTRACT_VERSION);
    assert_eq!(agent_runtime_method_specs().len(), 9);

    let event_schema = &schemas["AgentEvent"];
    let events = vec![
        AgentEvent::MessageDelta {
            role: MessageRole::Assistant,
            delta: "hello".into(),
            item_id: None,
        },
        AgentEvent::ThoughtDelta {
            delta: "thinking".into(),
            item_id: None,
        },
        AgentEvent::ToolCall {
            call_id: "tc-1".into(),
            tool_name: "read_file".into(),
            phase: ToolCallPhase::Progress,
            door: Some(DoorClass::Read),
            input: Some(json!({"path": "Cargo.toml"})),
            output: None,
            is_error: false,
        },
        AgentEvent::InteractionRequested {
            request: InteractionRequest {
                interaction_id: "ix-1".into(),
                title: "Allow write?".into(),
                timeout_ms: Some(10_000),
                payload: InteractionPayload::Permission {
                    tool_name: "edit_file".into(),
                    door: DoorClass::TwoWay,
                    scope: Some("src/**".into()),
                    input_preview: json!({"path": "src/lib.rs"}),
                    reason: Some("apply patch".into()),
                },
            },
        },
        AgentEvent::DiffUpdated {
            files: vec![DiffFileSummary {
                path: "src/lib.rs".into(),
                status: DiffFileStatus::Modified,
                additions: 5,
                deletions: 1,
            }],
            unified_diff: Some("+line".into()),
            checkpoint_id: Some("ckpt-1".into()),
        },
        AgentEvent::HookFired {
            hook_name: "pre_tool".into(),
            phase: HookPhase::Started,
            stop_hook_active: false,
            blocked: false,
            detail: None,
        },
        AgentEvent::SubagentUpdated {
            subagent_id: "sa-1".into(),
            status: SubagentStatus::Running,
            name: Some("reviewer".into()),
            summary: None,
        },
        AgentEvent::TurnCompleted {
            turn_id: "t-1".into(),
            status: TurnCompletionStatus::Completed,
            message: Some("done".into()),
            stop_reason: Some("end_turn".into()),
            error: None,
            usage: None,
            checkpoint: Some(SessionCheckpoint {
                checkpoint_id: "ckpt-1".into(),
                session_id: "asess-000001".into(),
                turn_seq: 1,
                turn_id: "t-1".into(),
                runtime_ref: Some("rev-1".into()),
                workspace_ref: None,
                tape_seq: 8,
                created_at_ms: 1_700_000_000_000,
                label: None,
            }),
        },
    ];
    assert_eq!(events.len(), 8);
    for ev in &events {
        let encoded = serde_json::to_value(ev).expect("serialize AgentEvent");
        validate_json_schema(event_schema, &encoded)
            .unwrap_or_else(|e| panic!("AgentEvent failed its exported schema: {e:?}\n{encoded}"));
        let decoded: AgentEvent = serde_json::from_value(encoded).expect("deserialize AgentEvent");
        assert_eq!(&decoded, ev);
    }

    // Fail-closed unknown field rejection on wire payloads.
    let bad = serde_json::from_value::<AgentCapabilities>(json!({"resume": true, "bogus": 1}));
    assert!(bad.is_err(), "unknown fields must be rejected");

    // Coordinator manifest + peer runtime `[contracts] agent_runtime = 1` parsing.
    let coord_spec: PluginManifest =
        toml::from_str(AGENTS_PLUGIN_TOML).expect("parse agents/plugin.toml");
    assert_eq!(coord_spec.name.as_deref(), Some(PLUGIN_NAME));
    assert!(validate_agent_runtime_contracts(&coord_spec.contracts).is_err());

    let peer_spec: PluginManifest = toml::from_str(
        r#"
        name = "sample-rt"
        version = "0.1.0"
        rpc_version = 1
        [contracts]
        agent_runtime = 1
        "#,
    )
    .expect("parse peer runtime plugin.toml");
    validate_agent_runtime_contracts(&peer_spec.contracts).expect("valid agent_runtime = 1");
    assert!(
        validate_agent_runtime_contracts(&BTreeMap::from([("agent_runtime".into(), 2_u32)]))
            .unwrap_err()
            .contains("unsupported")
    );

    // In-process core::Plugin registration exposes Arc<AgentCoordinator> extension.
    let plugin = Agents::from_host(&impromptu_store::tools::DefaultPluginStoreHost)
        .expect("in-memory Agents");
    let mut ctx = Context::new();
    plugin.register(&mut ctx).expect("register plugin");
    assert!(ctx.extensions.get::<Arc<AgentCoordinator>>().is_some());
}

// ---------------------------------------------------------------------------
// 2. Edge Case 1: Strict fail-closed runtime_config & config.toml validation
// ---------------------------------------------------------------------------

#[test]
fn runtime_config_schema_validation_fails_closed_with_exact_paths() {
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));

    // Unknown top-level key in `[agents.<id>].runtime_config`.
    let reg = AgentRegistry::new();
    reg.register_runtime(rt.clone()).unwrap();
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [agents.reviewer]
        runtime = "alpha"
        [agents.reviewer.runtime_config]
        nonexistent_knob = true
        "#,
    )
    .unwrap();
    let err = reg.apply_config(cfg).unwrap_err();
    assert_eq!(err.path, "agents.reviewer.runtime_config.nonexistent_knob");
    assert!(
        err.message.contains("nonexistent_knob"),
        "expected offending key in error: {err}"
    );

    // Type mismatch on scalar key -> exact field path.
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [agents.reviewer]
        runtime = "alpha"
        [agents.reviewer.runtime_config]
        max_turns = "forty"
        "#,
    )
    .unwrap();
    let err = reg.apply_config(cfg).unwrap_err();
    assert_eq!(err.path, "agents.reviewer.runtime_config.max_turns");

    // Nested object violation -> exact nested dotted path.
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [agents.reviewer]
        runtime = "alpha"
        [agents.reviewer.runtime_config.sandbox]
        max_procs = 0
        "#,
    )
    .unwrap();
    let err = reg.apply_config(cfg).unwrap_err();
    assert_eq!(err.path, "agents.reviewer.runtime_config.sandbox.max_procs");

    // Nested array element violation + enum mismatch.
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [agents.reviewer]
        runtime = "alpha"
        [agents.reviewer.runtime_config]
        approval_mode = "yolo"
        "#,
    )
    .unwrap();
    let err = reg.apply_config(cfg).unwrap_err();
    assert_eq!(err.path, "agents.reviewer.runtime_config.approval_mode");

    // Plugin-level `[plugins.<id>]` unknown key rejected with exact dotted plugin path.
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [plugins.alpha]
        enabled = true
        ghost_flag = 123
        "#,
    )
    .unwrap();
    let err = reg.apply_config(cfg).unwrap_err();
    assert_eq!(err.path, "plugins.alpha.ghost_flag");
    assert!(err.message.contains("ghost_flag"));

    // Per-session runtime_config_override also fails closed.
    let Err(err) = reg.resolve_for_session("alpha", Some(&json!({"sandbox": {"extra": 1}}))) else {
        panic!("expected schema failure on runtime_config_override");
    };
    assert_eq!(err.path, "sessions.alpha.runtime_config.sandbox.extra");

    // Unknown MCP capability rejected fail-closed.
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [agents.reviewer]
        runtime = "alpha"
        mcp_capabilities = ["store", "root_kernel"]
        "#,
    )
    .unwrap();
    let err = reg.apply_config(cfg).unwrap_err();
    assert_eq!(err.path, "agents.reviewer.mcp_capabilities[1]");
    assert!(err.message.contains("root_kernel"));

    // Malformed TOML and unknown `[agents.<id>]` fields fail loudly (never unwrap_or_default).
    assert!(AgentsConfigSet::from_toml_str("[agents.bad\nruntime = 1").is_err());
    let err = AgentsConfigSet::from_toml_str(
        r#"
        [agents.bad]
        runtime = "alpha"
        surprise_field = true
        "#,
    )
    .unwrap_err();
    assert_eq!(err.path, "agents.bad");

    // Invalid runtime default_config rejected at register_runtime time.
    let mut broken = (*rt).clone();
    broken.descriptor.runtime_id = "broken".into();
    broken.descriptor.default_preset.agent_id = "broken".into();
    broken.descriptor.default_config = json!({"max_turns": 0});
    let err = reg.register_runtime(Arc::new(broken)).unwrap_err();
    assert_eq!(err.path, "plugins.broken.default_config.max_turns");
}

// ---------------------------------------------------------------------------
// 3. Edge Case 2: Default preset auto-registration & 3-layer composition
// ---------------------------------------------------------------------------

#[test]
fn default_preset_autoregistration_and_three_layer_composition() {
    let reg = AgentRegistry::new();
    let alpha = Arc::new(MockAgentRuntime::full_caps("alpha"));
    reg.register_runtime(alpha).unwrap();

    // Zero `[agents.<id>]` entries -> usable default preset automatically registered.
    let profiles = reg.list_profiles();
    assert_eq!(profiles.len(), 1);
    let preset = &profiles[0];
    assert_eq!(preset.agent_id, "alpha");
    assert_eq!(preset.runtime_id, "alpha");
    assert_eq!(preset.source, AgentProfileSource::DefaultPreset);
    assert_eq!(preset.model.as_deref(), Some("acme-m1"));
    assert_eq!(preset.mcp_capabilities, vec!["store", "tasks"]);
    assert_eq!(preset.runtime_config["max_turns"], 16);
    assert_eq!(preset.runtime_config["sandbox"]["network"], false);
    assert_eq!(preset.runtime_config["sandbox"]["max_procs"], 32);

    // Three-layer composition: descriptor.default_config -> [plugins.alpha].config -> [agents.<id>].runtime_config,
    // preserving the auto-preset alongside a specialized composed profile AND an explicit preset override.
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [plugins.alpha]
        enabled = true
        max_turns = 40
        [plugins.alpha.sandbox]
        max_procs = 64

        [agents.careful-auditor]
        runtime = "alpha"
        model = "acme-m2"
        effort = "max"
        account_id = "team-main"
        mcp_capabilities = ["tasks", "store", "diff", "store"]
        isolation = "worktree"
        system_prompt_append = "Focus on P0/P1 defects."
        [agents.careful-auditor.tool_policy]
        two_way = "allow"
        always_ask_tools = ["git_push"]
        [agents.careful-auditor.runtime_config]
        approval_mode = "strict"
        [agents.careful-auditor.runtime_config.sandbox]
        network = true

        [agents.paused-agent]
        runtime = "alpha"
        enabled = false
        "#,
    )
    .unwrap();
    reg.apply_config(cfg).unwrap();

    // Auto-registered `alpha` inherited `[plugins.alpha]` defaults while keeping sandbox.network=false.
    let auto_alpha = reg.profile("alpha").expect("auto default preset retained");
    assert_eq!(auto_alpha.source, AgentProfileSource::DefaultPreset);
    assert_eq!(auto_alpha.model.as_deref(), Some("acme-m1"));
    assert_eq!(auto_alpha.runtime_config["max_turns"], 40);
    assert_eq!(auto_alpha.runtime_config["sandbox"]["network"], false);
    assert_eq!(auto_alpha.runtime_config["sandbox"]["max_procs"], 64);

    // Composed `careful-auditor` deep-merged all 3 layers & deduplicated MCP capabilities.
    let auditor = reg.profile("careful-auditor").expect("composed profile");
    assert_eq!(auditor.source, AgentProfileSource::Configured);
    assert_eq!(auditor.model.as_deref(), Some("acme-m2"));
    assert_eq!(auditor.effort.as_deref(), Some("max"));
    assert_eq!(auditor.mcp_capabilities, vec!["tasks", "store", "diff"]);
    assert_eq!(auditor.isolation, SessionIsolation::Worktree);
    assert_eq!(auditor.account_id.as_deref(), Some("team-main"));
    assert_eq!(auditor.tool_policy.two_way, PolicyAction::Allow);
    assert_eq!(auditor.tool_policy.one_way, PolicyAction::Ask);
    assert_eq!(auditor.tool_policy.always_ask_tools, vec!["git_push"]);
    assert_eq!(
        auditor.runtime_config,
        json!({
            "max_turns": 40,
            "approval_mode": "strict",
            "sandbox": { "network": true, "max_procs": 64 }
        })
    );
    assert!(reg.profile("paused-agent").is_none());

    // Explicit `[agents.alpha]` overrides default preset cleanly (`is_default_preset = false`).
    let mut override_cfg = reg.config();
    override_cfg.agents.insert(
        "alpha".into(),
        AgentProfileConfig {
            runtime: "alpha".into(),
            model: Some("acme-m1".into()),
            mcp_capabilities: Some(vec!["cron".into()]),
            runtime_config: json!({"max_turns": 8}),
            ..Default::default()
        },
    );
    reg.apply_config(override_cfg).unwrap();
    let explicit_alpha = reg.profile("alpha").unwrap();
    assert_eq!(explicit_alpha.source, AgentProfileSource::Configured);
    assert_eq!(explicit_alpha.model.as_deref(), Some("acme-m1"));
    assert_eq!(explicit_alpha.mcp_capabilities, vec!["cron"]);
    assert_eq!(explicit_alpha.runtime_config["max_turns"], 8);
    assert_eq!(explicit_alpha.runtime_config["sandbox"]["max_procs"], 64);

    // Disabling `[plugins.alpha]` fails closed while an enabled agent references it, preserving state!
    let disabled_err = reg
        .apply_config(
            AgentsConfigSet::from_toml_str(
                r#"
                [plugins.alpha]
                enabled = false
                [agents.still-enabled]
                runtime = "alpha"
                "#,
            )
            .unwrap(),
        )
        .unwrap_err();
    assert_eq!(disabled_err.path, "agents.still-enabled.runtime");
    assert!(
        reg.profile("alpha").is_some(),
        "failed reload must be atomic"
    );

    // Disabling `[plugins.alpha]` (or `[plugins].disabled = ["alpha"]`) alongside standard host
    // `[plugins]` keys (`paths`, `allow`, `env`) parses cleanly and suppresses the auto-preset.
    reg.apply_config(
        AgentsConfigSet::from_toml_str(
            r#"
            [plugins]
            paths = ["/opt/plugins"]
            disabled = ["alpha"]
            [plugins.alpha]
            allow = ["tools"]
            max_turns = 20
            "#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(reg.list_profiles().is_empty());
}

// ---------------------------------------------------------------------------
// 4. Edge Case 3: Inbox interaction broker cancel, crash, timeout & policy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn inbox_broker_policy_cancel_disconnect_timeout_and_elicitation() {
    let store = new_schema_store();
    let coord = AgentCoordinator::new(store.clone(), Caller::agent("agents").unwrap()).unwrap();
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();

    // (a) Session Cancel while InteractionRequested is pending: Inbox card auto-dismisses, 0 waiters.
    let s_cancel = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-cancel"))
        .await
        .unwrap();
    let rsid_cancel = s_cancel.runtime_session_id.clone().unwrap();
    // Assembled at runtime so `core::redact::redact_secrets` scrubs it without tripping
    // static secret-literal export scanners.
    let secret = format!("{}{}", "sk-", "ant-api03-fixture0123456789abcdefghij");
    let secret = secret.as_str();
    rt.plan_turn(
        "t-cancel",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-cancel".into(),
                title: format!("Run deploy with {secret}?"),
                timeout_ms: Some(60_000),
                payload: InteractionPayload::Permission {
                    tool_name: "deploy_prod".into(),
                    door: DoorClass::OneWay,
                    scope: Some("prod".into()),
                    input_preview: json!({"auth": format!("Bearer {secret}")}),
                    reason: None,
                },
            },
        },
    );
    let handle = coord
        .start_turn(&s_cancel.session_id, TurnInput::new("t-cancel", "deploy"))
        .await
        .unwrap();
    let pending = wait_until_pending(&coord, &s_cancel.session_id).await;
    assert_eq!(pending.inbox_kind, INBOX_KIND_DECISION_REQUEST);
    assert_eq!(
        coord
            .get_session(&s_cancel.session_id)
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::WaitingInteraction
    );

    // OneWay permissions can NEVER be granted with AlwaysAllow.
    assert!(coord
        .resolve_interaction("ix-cancel", InteractionDecision::always_allow("ix-cancel"),)
        .unwrap_err()
        .contains("OneWay"));

    // Secret must be redacted in persisted Store inbox node; canonical `inbox` tags + edge written.
    let inbox_node = store.node_get(&pending.inbox_node_id).unwrap().unwrap();
    let inbox_json = serde_json::to_string(&inbox_node.body).unwrap();
    assert!(
        !inbox_json.contains(secret),
        "secret leaked into inbox node"
    );
    assert_eq!(inbox_node.body["inbox_kind"], INBOX_KIND_DECISION_REQUEST);
    assert_eq!(
        inbox_node.body["blocked_kind"],
        INBOX_KIND_TOOL_ACCESS_REQUEST
    );
    assert_eq!(inbox_node.body["decision_status"], "open");
    assert!(inbox_node.has_tag(DECISION_NODE_TAG));
    assert_eq!(inbox_node.body["attention_reason"], "decision");
    assert!(inbox_node.has_tag("status:pending"));
    assert!(inbox_node.has_tag("attention:decision"));
    let inbox_edges = store
        .edge_list_by_kind(
            Some(&pending.inbox_node_id),
            None,
            Some(EDGE_KIND_INBOX_RELATES_TO),
        )
        .unwrap();
    assert_eq!(inbox_edges.len(), 1);
    assert_eq!(inbox_edges[0].dst, format!("node:{}", s_cancel.session_id));

    // Cancel the turn -> zero pending waiters, inbox marked `status:cancelled`, attention stripped.
    let after_cancel = coord
        .cancel_turn(&s_cancel.session_id, CancelReason::UserRequested)
        .await
        .unwrap();
    assert_eq!(after_cancel.status, SessionStatus::Interrupted);
    assert_eq!(coord.inbox_broker().pending_count(), 0);
    let outcome = handle.wait().await.unwrap();
    assert_eq!(outcome.status, TurnCompletionStatus::Interrupted);
    let dismissed = store.node_get(&pending.inbox_node_id).unwrap().unwrap();
    assert_eq!(dismissed.body["status"], "cancelled");
    assert!(dismissed.has_tag("status:cancelled"));
    assert!(!dismissed.tags.iter().any(|t| t.starts_with("attention:")));
    assert_eq!(rt.cancels(&rsid_cancel), vec![CancelReason::UserRequested]);
    tokio::time::timeout(Duration::from_secs(2), async {
        while rt.decisions(&rsid_cancel).is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        rt.decisions(&rsid_cancel)[0].verdict,
        InteractionVerdict::Cancel
    );

    // (b) Runtime crash/disconnect while InteractionRequested is pending -> fail-closed cleanup.
    let s_crash = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-crash"))
        .await
        .unwrap();
    let rsid_crash = s_crash.runtime_session_id.clone().unwrap();
    rt.plan_turn(
        "t-crash",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-crash".into(),
                title: "Pick target".into(),
                timeout_ms: Some(60_000),
                payload: InteractionPayload::Question {
                    questions: vec![QuestionPrompt {
                        id: "env".into(),
                        prompt: "Which env?".into(),
                        options: vec![
                            QuestionOption {
                                id: "staging".into(),
                                label: "Staging".into(),
                                description: None,
                            },
                            QuestionOption {
                                id: "prod".into(),
                                label: "Prod".into(),
                                description: None,
                            },
                        ],
                        multi_select: false,
                        allow_free_text: false,
                    }],
                },
            },
        },
    );
    let crash_turn = coord
        .start_turn(&s_crash.session_id, TurnInput::new("t-crash", "ship"))
        .await
        .unwrap();
    let crash_pending = wait_until_pending(&coord, &s_crash.session_id).await;
    assert_eq!(crash_pending.inbox_kind, INBOX_KIND_DECISION_REQUEST);
    assert_eq!(
        store
            .node_get(&crash_pending.inbox_node_id)
            .unwrap()
            .unwrap()
            .body["blocked_kind"],
        INBOX_KIND_INPUT_REQUEST
    );
    // Reject invalid question option fail-closed.
    assert!(coord
        .resolve_interaction(
            "ix-crash",
            InteractionDecision::answer(
                "ix-crash",
                BTreeMap::from([("env".into(), vec!["invalid".into()])]),
            ),
        )
        .is_err());
    rt.simulate_crash(&rsid_crash, "exit code 137")
        .notify_disconnected("exit code 137")
        .await;
    let crash_out = crash_turn.wait().await.unwrap();
    assert_eq!(crash_out.status, TurnCompletionStatus::Failed);
    assert_eq!(
        crash_out.error.as_ref().map(|e| e.code),
        Some(TurnFailureCode::Disconnected)
    );
    assert_eq!(coord.inbox_broker().pending_count(), 0);
    assert_eq!(
        coord
            .get_session(&s_crash.session_id)
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Disconnected
    );
    let crash_inbox = store
        .node_get(&crash_pending.inbox_node_id)
        .unwrap()
        .unwrap();
    assert_eq!(crash_inbox.body["status"], "cancelled");

    // (c) Timeout while pending -> auto-expires (`status:expired`) with zero leaked waiters.
    let s_to = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-timeout"))
        .await
        .unwrap();
    rt.plan_turn(
        "t-to",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-to".into(),
                title: "Approve edit".into(),
                timeout_ms: Some(25),
                payload: InteractionPayload::Permission {
                    tool_name: "edit_file".into(),
                    door: DoorClass::TwoWay,
                    scope: None,
                    input_preview: json!({}),
                    reason: None,
                },
            },
        },
    );
    let to_turn = coord
        .start_turn(&s_to.session_id, TurnInput::new("t-to", "edit"))
        .await
        .unwrap();
    let to_out = tokio::time::timeout(Duration::from_secs(2), to_turn.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(to_out.status, TurnCompletionStatus::Completed);
    assert_eq!(
        to_out.stop_reason.as_deref(),
        Some("permission_timeout_denied")
    );
    assert!(
        to_out
            .message
            .as_deref()
            .is_some_and(|m| m.contains(
                "Permission request timed out after 25ms without user approval; tool was not executed."
            )),
        "unexpected timeout denial message: {:?}",
        to_out.message
    );
    assert_eq!(coord.inbox_broker().pending_count(), 0);
    let to_inbox = store
        .node_get(&format!("inbox-{}-ix-to", s_to.session_id))
        .unwrap()
        .unwrap();
    assert_eq!(to_inbox.body["status"], "cancelled");
    assert_eq!(to_inbox.body["decision_status"], "cancelled");
    assert_eq!(to_inbox.body["close_reason"], "timed out after 25ms");
    assert_eq!(to_inbox.body["timed_out"], true);
    assert!(to_inbox.body["expired_at_ms"].as_i64().is_some());
    assert_eq!(
        to_inbox.body["deadline_ms"].as_i64(),
        to_inbox.body["created_at_ms"].as_i64().map(|c| c + 25)
    );

    // (d) Direct policy + scoped AlwaysAllow + MCP Elicitation schema check + external Store wakeup.
    let broker = coord.inbox_broker();
    let policy = AgentToolPolicy {
        denied_tools: vec!["rm_rf".into()],
        ..Default::default()
    };
    let read_req = InteractionRequest {
        interaction_id: "ix-r".into(),
        title: "Read".into(),
        timeout_ms: None,
        payload: InteractionPayload::Permission {
            tool_name: "read_file".into(),
            door: DoorClass::Read,
            scope: None,
            input_preview: json!({}),
            reason: None,
        },
    };
    assert!(matches!(
        broker.evaluate_policy(&s_to.session_id, &policy, &read_req),
        PolicyEvaluation::Immediate(d) if d.verdict == InteractionVerdict::AllowOnce
    ));
    let deny_req = InteractionRequest {
        interaction_id: "ix-d".into(),
        title: "Delete".into(),
        timeout_ms: None,
        payload: InteractionPayload::Permission {
            tool_name: "rm_rf".into(),
            door: DoorClass::Read,
            scope: None,
            input_preview: json!({}),
            reason: None,
        },
    };
    assert!(matches!(
        broker.evaluate_policy(&s_to.session_id, &policy, &deny_req),
        PolicyEvaluation::Immediate(d) if d.verdict == InteractionVerdict::Deny
    ));

    let scoped_perm = InteractionRequest {
        interaction_id: "ix-aa".into(),
        title: "Edit docs".into(),
        timeout_ms: Some(5_000),
        payload: InteractionPayload::Permission {
            tool_name: "edit_file".into(),
            door: DoorClass::TwoWay,
            scope: Some("docs/**".into()),
            input_preview: json!({}),
            reason: None,
        },
    };
    let pi = broker
        .open(
            InteractionContext {
                session_id: s_to.session_id.clone(),
                agent_id: "alpha".into(),
                runtime_id: "alpha".into(),
                turn_id: None,
            },
            scoped_perm.clone(),
            CancellationToken::new(),
        )
        .unwrap();
    broker
        .resolve("ix-aa", InteractionDecision::always_allow("ix-aa"))
        .unwrap();
    assert_eq!(pi.wait().await.verdict, InteractionVerdict::AlwaysAllow);
    // Same scope now auto-allows, while a different scope still requires Inbox.
    assert!(matches!(
        broker.evaluate_policy(&s_to.session_id, &policy, &scoped_perm),
        PolicyEvaluation::Immediate(d) if d.verdict == InteractionVerdict::AllowOnce
    ));
    let other_scope = InteractionRequest {
        interaction_id: "ix-aa2".into(),
        title: "Edit core".into(),
        timeout_ms: None,
        payload: InteractionPayload::Permission {
            tool_name: "edit_file".into(),
            door: DoorClass::TwoWay,
            scope: Some("core/**".into()),
            input_preview: json!({}),
            reason: None,
        },
    };
    assert_eq!(
        broker.evaluate_policy(&s_to.session_id, &policy, &other_scope),
        PolicyEvaluation::RequiresInbox
    );

    // MCP form elicitation validates `content` against `requested_schema` fail-closed.
    let elicit = broker
        .open(
            InteractionContext {
                session_id: s_to.session_id.clone(),
                agent_id: "alpha".into(),
                runtime_id: "alpha".into(),
                turn_id: None,
            },
            InteractionRequest {
                interaction_id: "ix-elicit".into(),
                title: "Configure ticket".into(),
                timeout_ms: Some(5_000),
                payload: InteractionPayload::Elicitation {
                    server_name: "tracker".into(),
                    message: "Provide priority".into(),
                    mode: ElicitationMode::Form,
                    requested_schema: Some(json!({
                        "type": "object",
                        "required": ["priority"],
                        "additionalProperties": false,
                        "properties": { "priority": { "type": "integer", "minimum": 0, "maximum": 4 } }
                    })),
                    url: None,
                },
            },
            CancellationToken::new(),
        )
        .unwrap();
    assert!(broker
        .resolve(
            "ix-elicit",
            InteractionDecision::accept("ix-elicit", Some(json!({"priority": 9}))),
        )
        .is_err());
    let elicit_node_id = elicit.info().inbox_node_id.clone();
    // Resolve externally via Store commit to verify StoreSubscription wakeup!
    let cur = store.node_get(&elicit_node_id).unwrap().unwrap();
    let mut next_body = cur.body.clone();
    next_body["status"] = json!("resolved");
    next_body["decision"] = serde_json::to_value(InteractionDecision::accept(
        "ix-elicit",
        Some(json!({"priority": 1})),
    ))
    .unwrap();
    store
        .commit_as(
            &Caller::human("alice").unwrap(),
            &[Precondition::NodeVersion {
                id: elicit_node_id.clone(),
                expected: cur.version,
            }],
            &[CommitOp::PutNode {
                id: Some(elicit_node_id),
                tags: vec!["inbox".into(), "status:resolved".into()],
                owner: cur.owner,
                body: next_body,
            }],
        )
        .unwrap();
    let ext_dec = tokio::time::timeout(Duration::from_secs(2), elicit.wait())
        .await
        .unwrap();
    assert_eq!(ext_dec.verdict, InteractionVerdict::Accept);
    assert_eq!(ext_dec.content, Some(json!({"priority": 1})));
    assert_eq!(broker.pending_count(), 0);
}

// ---------------------------------------------------------------------------
// 5. Edge Case 4: Unified usage/quota dedup & effective_bucket_key matrix
// ---------------------------------------------------------------------------

#[test]
fn unified_usage_dedup_precedence_and_bucket_isolation_matrix() {
    let salt = b"host-salt-unit-test";
    let fp8 = compute_key_fp8(salt, "sk-live-shared-secret-key").unwrap();
    assert_eq!(fp8.len(), 8);
    assert_eq!(
        fp8,
        compute_key_fp8(salt, "sk-live-shared-secret-key").unwrap()
    );
    assert_ne!(fp8, compute_key_fp8(salt, "sk-live-different-key").unwrap());
    validate_key_fp8(&fp8).unwrap();
    assert!(validate_key_fp8("sk-live-raw-secret").is_err());
    assert!(validate_key_fp8("DEADBEEF").is_err());

    // Shared API key `key_fp8` produces the EXACT same bucket for native `imp` and peer agent runtime.
    let api_cred = CredentialBinding::ApiKey {
        key_fp8: fp8.clone(),
        scope: None,
    };
    let imp_bucket = effective_bucket_key("provider_a", "imp", &api_cred).unwrap();
    let peer_bucket = effective_bucket_key("provider_a", "runtime_a", &api_cred).unwrap();
    assert_eq!(imp_bucket, format!("provider_a:api_key:{fp8}:default"));
    assert_eq!(imp_bucket, peer_bucket);
    assert!(!is_subscription_bucket_key(&imp_bucket));

    // Subscription buckets stay strictly isolated per runtime, account, and window.
    let sub_a = CredentialBinding::Subscription {
        account_id: "personal".into(),
        plan_tier: Some("max".into()),
        windows: vec!["five_hour".into(), "weekly".into()],
    };
    let sub_b = CredentialBinding::Subscription {
        account_id: "personal".into(),
        plan_tier: Some("pro".into()),
        windows: vec!["five_hour".into()],
    };
    let (sub_a_primary, sub_a_sec) =
        effective_bucket_keys("provider_a", "runtime_a", &sub_a).unwrap();
    let (sub_b_primary, sub_b_sec) =
        effective_bucket_keys("provider_b", "runtime_b", &sub_b).unwrap();
    assert_eq!(sub_a_primary, "runtime_a:sub:personal:five_hour");
    assert_eq!(sub_a_sec, vec!["runtime_a:sub:personal:weekly"]);
    assert_eq!(sub_b_primary, "runtime_b:sub:personal:five_hour");
    assert!(sub_b_sec.is_empty());
    assert_ne!(sub_a_primary, sub_b_primary);
    assert_ne!(sub_a_primary, imp_bucket);
    assert!(is_subscription_bucket_key(&sub_a_primary));

    // Single-ingest origin guard.
    assert!(should_skip_legacy_trace_ingest(Some("agent:runtime_a")));
    assert!(!should_skip_legacy_trace_ingest(Some(NATIVE_IMP_ORIGIN)));
    assert!(!should_skip_legacy_trace_ingest(None));

    let make_event = |origin_rt: &str,
                      agent_id: &str,
                      sid: &str,
                      tid: &str,
                      source: UsageSourceKind,
                      cred: CredentialBinding,
                      uncached: u64,
                      billed: Option<f64>,
                      shadow: Option<f64>| AgentUsageEvent {
        id: String::new(),
        dedup_key: String::new(),
        ts_ms: 1_700_000_000_000,
        provenance: UsageProvenance {
            agent_id: agent_id.into(),
            session_id: Some(sid.into()),
            turn_id: Some(tid.into()),
            turn_seq: Some(1),
            task_id: Some("task-1".into()),
            job: TokenJob::Interactive,
            host: "test-host".into(),
            source_kind: source,
            request_id: None,
        },
        target: UsageTarget {
            runtime_id: origin_rt.into(),
            provider_family: "provider_a".into(),
            model: "model-x".into(),
            credential: cred,
            effective_bucket_key: String::new(),
            secondary_bucket_keys: vec![],
            context_tier: UsageContextTier::Standard,
            fast_mode: false,
        },
        tokens: DisjointTokenUsage {
            uncached_input_tokens: uncached,
            cache_read_tokens: 50,
            cache_write_5m_tokens: 10,
            output_tokens: 40,
            thinking_tokens: 5,
            ..Default::default()
        },
        cost: UsageCost {
            billed_usd: billed,
            shadow_usd: shadow,
            cost_source: if billed.is_some() {
                UsageCostSource::RuntimeReported
            } else {
                UsageCostSource::SubscriptionShadow
            },
        },
        call: UsageCallOutcome::default(),
        extra: json!({}),
    };

    let forwarded = Arc::new(Mutex::new(Vec::<(String, UsageSourceKind)>::new()));
    let fw_clone = forwarded.clone();
    let bridge = UsageBridge::with_forwarder(Arc::new(move |orig, ev| {
        fw_clone
            .lock()
            .unwrap()
            .push((orig.into(), ev.provenance.source_kind));
    }));

    // Order A: LiveTurn first, then HarnessTranscript & ProviderSyncApi -> strictly deduplicated.
    assert!(matches!(
        bridge
            .ingest_event(
                "agent:runtime_a",
                make_event(
                    "runtime_a",
                    "coder",
                    "s1",
                    "t1",
                    UsageSourceKind::LiveTurn,
                    api_cred.clone(),
                    1_000,
                    Some(0.25),
                    None,
                ),
            )
            .unwrap(),
        IngestOutcome::Inserted { .. }
    ));
    assert!(matches!(
        bridge
            .ingest_event(
                "agent:runtime_a",
                make_event(
                    "runtime_a",
                    "coder",
                    "s1",
                    "t1",
                    UsageSourceKind::HarnessTranscript,
                    api_cred.clone(),
                    9_999,
                    Some(9.99),
                    None,
                ),
            )
            .unwrap(),
        IngestOutcome::Deduplicated {
            existing_source: UsageSourceKind::LiveTurn,
            ignored_source: UsageSourceKind::HarnessTranscript,
            ..
        }
    ));
    assert!(matches!(
        bridge
            .ingest_event(
                "agent:runtime_a",
                make_event(
                    "runtime_a",
                    "coder",
                    "s1",
                    "t1",
                    UsageSourceKind::ProviderSyncApi,
                    api_cred.clone(),
                    8_888,
                    Some(8.88),
                    None,
                ),
            )
            .unwrap(),
        IngestOutcome::Deduplicated {
            existing_source: UsageSourceKind::LiveTurn,
            ignored_source: UsageSourceKind::ProviderSyncApi,
            ..
        }
    ));

    // Native `imp` on the SAME API key merges into `imp_bucket` while preserving runtime/origin split!
    bridge
        .ingest_event(
            NATIVE_IMP_ORIGIN,
            make_event(
                "imp",
                "native-lead",
                "imp-s1",
                "t1",
                UsageSourceKind::LiveTurn,
                api_cred.clone(),
                500,
                Some(0.10),
                None,
            ),
        )
        .unwrap();

    let api_sum = bridge.bucket_summary(&imp_bucket).unwrap();
    assert_eq!(api_sum.event_count, 2);
    assert!(!api_sum.is_subscription);
    assert_eq!(api_sum.totals.uncached_input_tokens, 1_500);
    assert!((api_sum.billed_usd - 0.35).abs() < 1e-9);
    assert_eq!(
        api_sum.by_runtime["runtime_a"].totals.uncached_input_tokens,
        1_000
    );
    assert_eq!(api_sum.by_runtime["imp"].totals.uncached_input_tokens, 500);
    assert_eq!(api_sum.by_origin["agent:runtime_a"].event_count, 1);
    assert_eq!(api_sum.by_origin["imp"].event_count, 1);
    assert_eq!(api_sum.by_agent["coder"].event_count, 1);
    assert_eq!(api_sum.by_agent["native-lead"].event_count, 1);

    // Order B (upgrade ladder): ProviderSyncApi -> HarnessTranscript -> LiveTurn -> duplicate LiveTurn.
    assert!(matches!(
        bridge
            .ingest_event(
                "agent:runtime_a",
                make_event(
                    "runtime_a",
                    "sub-coder",
                    "s2",
                    "t1",
                    UsageSourceKind::ProviderSyncApi,
                    sub_a.clone(),
                    200,
                    None,
                    Some(0.05),
                ),
            )
            .unwrap(),
        IngestOutcome::Inserted { .. }
    ));
    assert!(matches!(
        bridge
            .ingest_event(
                "agent:runtime_a",
                make_event(
                    "runtime_a",
                    "sub-coder",
                    "s2",
                    "t1",
                    UsageSourceKind::HarnessTranscript,
                    sub_a.clone(),
                    220,
                    None,
                    Some(0.06),
                ),
            )
            .unwrap(),
        IngestOutcome::Upgraded {
            from: UsageSourceKind::ProviderSyncApi,
            to: UsageSourceKind::HarnessTranscript,
            ..
        }
    ));
    assert!(matches!(
        bridge
            .ingest_event(
                "agent:runtime_a",
                make_event(
                    "runtime_a",
                    "sub-coder",
                    "s2",
                    "t1",
                    UsageSourceKind::LiveTurn,
                    sub_a.clone(),
                    250,
                    None,
                    Some(0.08),
                ),
            )
            .unwrap(),
        IngestOutcome::Upgraded {
            from: UsageSourceKind::HarnessTranscript,
            to: UsageSourceKind::LiveTurn,
            ..
        }
    ));
    assert!(matches!(
        bridge
            .ingest_event(
                "agent:runtime_a",
                make_event(
                    "runtime_a",
                    "sub-coder",
                    "s2",
                    "t1",
                    UsageSourceKind::LiveTurn,
                    sub_a.clone(),
                    250,
                    None,
                    Some(0.08),
                ),
            )
            .unwrap(),
        IngestOutcome::Deduplicated { .. }
    ));

    // Separate runtime_b subscription stays in its own isolated bucket.
    bridge
        .ingest_event(
            "agent:runtime_b",
            make_event(
                "runtime_b",
                "other-coder",
                "s3",
                "t1",
                UsageSourceKind::LiveTurn,
                sub_b.clone(),
                700,
                None,
                Some(0.20),
            ),
        )
        .unwrap();

    // Positive billed_usd on subscription & mismatched origin fail closed.
    assert!(bridge
        .ingest_event(
            "agent:runtime_b",
            make_event(
                "runtime_b",
                "other-coder",
                "s3",
                "t2",
                UsageSourceKind::LiveTurn,
                sub_b,
                10,
                Some(1.0),
                None,
            ),
        )
        .is_err());
    assert!(bridge
        .ingest_event(
            "agent:runtime_b",
            make_event(
                "runtime_a",
                "coder",
                "s4",
                "t1",
                UsageSourceKind::LiveTurn,
                api_cred,
                10,
                Some(0.01),
                None,
            ),
        )
        .is_err());

    let sum_sub_5h = bridge.bucket_summary(&sub_a_primary).unwrap();
    let sum_sub_wk = bridge
        .bucket_summary("runtime_a:sub:personal:weekly")
        .unwrap();
    let sum_sub_b = bridge.bucket_summary(&sub_b_primary).unwrap();
    assert_eq!(sum_sub_5h.event_count, 1);
    assert_eq!(sum_sub_5h.totals.uncached_input_tokens, 250);
    assert_eq!(sum_sub_5h.billed_usd, 0.0);
    assert!((sum_sub_5h.shadow_usd - 0.08).abs() < 1e-9);
    assert_eq!(sum_sub_wk.totals.uncached_input_tokens, 250);
    assert_eq!(sum_sub_b.event_count, 1);
    assert_eq!(sum_sub_b.totals.uncached_input_tokens, 700);
    assert_eq!(bridge.event_count(), 4);
    // Forwarder fired only on inserts and upgrades (never on deduplicated duplicates).
    assert_eq!(forwarded.lock().unwrap().len(), 6);
}

// ---------------------------------------------------------------------------
// 6. Edge Case 5: Full MockAgentRuntime lifecycle E2E + Store restart Resume
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mock_runtime_full_lifecycle_e2e_and_store_restart_resume() {
    let store = new_schema_store();
    let cfg = AgentsConfigSet::from_toml_str(
        r#"
        [plugins.agents]
        max_stop_continuations = 1
        max_spawn_depth = 2

        [plugins.alpha]
        max_turns = 24

        [agents.builder]
        runtime = "alpha"
        mcp_capabilities = ["store", "tasks", "diff"]
        [agents.builder.runtime_config]
        approval_mode = "strict"
        "#,
    )
    .unwrap();
    let coord = AgentCoordinator::new(store.clone(), Caller::agent("agents").unwrap()).unwrap();
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();
    coord.apply_config(cfg.clone()).unwrap();

    // Enforce max_spawn_depth & MCP capability attenuation fail-closed.
    let mut too_deep = CreateSessionRequest::new("builder", "/tmp/proj");
    too_deep.spawn_depth = 3;
    assert!(coord.create_session(too_deep).await.is_err());

    let mut bad_mcp = CreateSessionRequest::new("builder", "/tmp/proj");
    bad_mcp.mcp_mounts = vec![McpMountSpec {
        name: "imp".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:9999/mcp".into(),
        },
        capabilities: vec!["swarm".into()],
        has_bearer_auth: true,
    }];
    assert!(coord
        .create_session(bad_mcp)
        .await
        .unwrap_err()
        .contains("swarm"));

    // 1. CREATE
    let mut create_req = CreateSessionRequest::new("builder", "/tmp/proj");
    create_req.task_id = Some("task-0042".into());
    create_req.thread_id = Some("thread-0007".into());
    create_req.mcp_mounts = vec![McpMountSpec {
        name: "impromptu".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:9999/mcp".into(),
        },
        capabilities: vec!["store".into(), "diff".into()],
        has_bearer_auth: true,
    }];
    create_req.subscribed_hooks = vec!["stop".into()];
    let session = coord.create_session(create_req).await.unwrap();
    let sid = session.session_id.clone();
    let rsid = session.runtime_session_id.clone().unwrap();
    assert_eq!(session.status, SessionStatus::Ready);
    assert_eq!(session.origin, agent_origin("alpha"));
    assert_eq!(
        coord
            .find_by_runtime_session_id("alpha", &rsid)
            .unwrap()
            .unwrap()
            .session_id,
        sid
    );
    let sent_spec = rt.session_spec(&rsid);
    assert_eq!(sent_spec.runtime_config["max_turns"], 24);
    assert_eq!(sent_spec.runtime_config["approval_mode"], "strict");
    assert_eq!(sent_spec.mcp_mounts[0].capabilities, vec!["store", "diff"]);
    let work_edges = store
        .edge_list_by_kind(Some(&sid), None, Some(EDGE_WORKING_ON))
        .unwrap();
    assert_eq!(work_edges.len(), 1);
    assert_eq!(work_edges[0].dst, "node:task-0042");

    // 2. TURN START -> all 8 AgentEvent variants + InteractionRequested/Decision + LiveTurn usage
    let fp8 = compute_key_fp8(b"salt", "sk-e2e-key").unwrap();
    let bucket = format!("acme_ai:api_key:{fp8}:default");
    rt.plan_turn(
        "t1",
        TurnBehavior::FullEventSweep {
            interaction: InteractionRequest {
                interaction_id: "ix-t1".into(),
                title: "Allow write_file on src/lib.rs?".into(),
                timeout_ms: Some(10_000),
                payload: InteractionPayload::Permission {
                    tool_name: "write_file".into(),
                    door: DoorClass::TwoWay,
                    scope: Some("src/lib.rs".into()),
                    input_preview: json!({"path": "src/lib.rs"}),
                    reason: None,
                },
            },
            usage: Box::new(AgentUsageReport {
                source_kind: UsageSourceKind::LiveTurn,
                provider_family: "acme_ai".into(),
                model: "acme-m1".into(),
                credential: CredentialBinding::ApiKey {
                    key_fp8: fp8.clone(),
                    scope: None,
                },
                tokens: DisjointTokenUsage {
                    uncached_input_tokens: 400,
                    cache_read_tokens: 100,
                    output_tokens: 80,
                    thinking_tokens: 20,
                    ..Default::default()
                },
                cost: UsageCost {
                    billed_usd: Some(0.04),
                    shadow_usd: None,
                    cost_source: UsageCostSource::RuntimeReported,
                },
                call: UsageCallOutcome {
                    duration_ms: 320,
                    status_code: Some(200),
                    ..Default::default()
                },
                context_tier: UsageContextTier::Standard,
                fast_mode: false,
                request_id: Some("req-1".into()),
                dedup_key: None,
                quota_profiles: vec![],
                quota_snapshots: vec![],
                extra: json!({}),
            }),
            reply: "Implemented feature.".into(),
        },
    );
    let h1 = coord
        .start_turn(&sid, TurnInput::new("t1", "implement feature"))
        .await
        .unwrap();
    let p1 = wait_until_pending(&coord, &sid).await;
    coord
        .resolve_interaction(&p1.interaction_id, InteractionDecision::allow_once("ix-t1"))
        .unwrap();
    let out1 = h1.wait().await.unwrap();
    assert_eq!(out1.status, TurnCompletionStatus::Completed);
    let ckpt1 = out1.checkpoint.expect("turn 1 checkpoint");
    assert_eq!(ckpt1.checkpoint_id, "ckpt-native-1");
    assert_eq!(ckpt1.turn_seq, 1);

    let after_t1 = coord.get_session(&sid).unwrap().unwrap();
    assert_eq!(after_t1.status, SessionStatus::Ready);
    assert_eq!(after_t1.turn_count, 1);
    assert_eq!(after_t1.stop_continuations, 1);
    assert!(after_t1.stop_circuit_open);

    // Durable monotonic agent_tape recorded all 9 events & assistant message linked to thread-0007.
    let tape = coord.read_tape(&sid, 0, None).unwrap();
    assert_eq!(tape.len(), 9);
    for (i, env) in tape.iter().enumerate() {
        assert_eq!(env.seq, (i + 1) as u64);
        assert_eq!(env.origin, "agent:alpha");
    }
    let msg_node = store
        .node_get(&format!("msg-{sid}-t1-s9"))
        .unwrap()
        .expect("assistant message projected to thread");
    assert_eq!(msg_node.body["text"], "Implemented feature.");
    assert_eq!(msg_node.body["origin"], "agent:alpha");
    assert_eq!(
        store
            .edge_list_by_kind(
                Some(&msg_node.id),
                Some("node:thread-0007"),
                Some(EDGE_RELATES_TO)
            )
            .unwrap()
            .len(),
        1
    );

    // 3. TURN 2 + mid-turn STEER
    rt.plan_turn(
        "t2",
        TurnBehavior::AwaitSteerThenComplete {
            reply_prefix: "steered".into(),
        },
    );
    let h2 = coord
        .start_turn(&sid, TurnInput::new("t2", "refine"))
        .await
        .unwrap();
    coord
        .steer_turn(&sid, SteerInput::new("t2", "keep diff minimal"))
        .await
        .unwrap();
    let out2 = h2.wait().await.unwrap();
    assert_eq!(out2.message.as_deref(), Some("steered:keep diff minimal"));
    assert_eq!(rt.steers(&rsid).len(), 1);
    assert_eq!(coord.get_session(&sid).unwrap().unwrap().turn_count, 2);

    // 4. FORK at turn 1 -> independent child session + `derived_from` edge
    let mut fork_req = ForkSessionRequest::new(&sid);
    fork_req.at_turn = Some(1);
    let forked = coord.fork_session(fork_req).await.unwrap();
    assert_ne!(forked.session_id, sid);
    assert_ne!(forked.runtime_session_id, Some(rsid.clone()));
    assert_eq!(forked.parent_session_id.as_deref(), Some(sid.as_str()));
    assert_eq!(forked.forked_from_turn, Some(1));
    assert_eq!(forked.turn_count, 1);
    assert_eq!(forked.checkpoints.len(), 1);
    assert_eq!(
        store
            .edge_list_by_kind(
                Some(&forked.session_id),
                Some(&format!("node:{sid}")),
                Some(EDGE_DERIVED_FROM)
            )
            .unwrap()
            .len(),
        1
    );
    let hf = coord
        .start_turn(&forked.session_id, TurnInput::new("tf1", "branch work"))
        .await
        .unwrap();
    assert_eq!(
        hf.wait().await.unwrap().message.as_deref(),
        Some("echo:branch work")
    );
    assert_eq!(
        coord
            .get_session(&forked.session_id)
            .unwrap()
            .unwrap()
            .turn_count,
        2
    );

    // 5. REVERT parent back to turn-1 checkpoint
    let reverted = coord
        .revert_session(&sid, &ckpt1.checkpoint_id)
        .await
        .unwrap();
    assert_eq!(reverted.status, SessionStatus::Ready);
    assert_eq!(reverted.turn_count, 1);
    assert_eq!(
        reverted.reverted_to_checkpoint.as_deref(),
        Some("ckpt-native-1")
    );
    assert_eq!(reverted.checkpoints.len(), 1);

    // 6. USAGE SNAPSHOT: merges pulled quota profile/snapshot & deduplicates lower-priority transcript
    rt.set_pulled_usage(
        &rsid,
        RuntimeUsageSnapshot {
            session_id: Some(sid.clone()),
            totals: DisjointTokenUsage::default(),
            billed_usd: 0.0,
            shadow_usd: 0.0,
            events: vec![AgentUsageEvent {
                id: String::new(),
                dedup_key: String::new(),
                ts_ms: 1_700_000_000_500,
                provenance: UsageProvenance {
                    agent_id: "builder".into(),
                    session_id: Some(sid.clone()),
                    turn_id: Some("t1".into()),
                    turn_seq: Some(1),
                    task_id: None,
                    job: TokenJob::Interactive,
                    host: "local".into(),
                    source_kind: UsageSourceKind::HarnessTranscript,
                    request_id: None,
                },
                target: UsageTarget {
                    runtime_id: "alpha".into(),
                    provider_family: "acme_ai".into(),
                    model: "acme-m1".into(),
                    credential: CredentialBinding::ApiKey {
                        key_fp8: fp8,
                        scope: None,
                    },
                    effective_bucket_key: String::new(),
                    secondary_bucket_keys: vec![],
                    context_tier: UsageContextTier::Standard,
                    fast_mode: false,
                },
                tokens: DisjointTokenUsage {
                    uncached_input_tokens: 99_999,
                    ..Default::default()
                },
                cost: UsageCost {
                    billed_usd: Some(9.99),
                    shadow_usd: None,
                    cost_source: UsageCostSource::PriceSchedule,
                },
                call: UsageCallOutcome::default(),
                extra: json!({}),
            }],
            quota_profiles: vec![QuotaProfile {
                bucket_key: bucket.clone(),
                provider: "acme_ai".into(),
                surface: "api_key".into(),
                bucket_id: String::new(),
                rollup_group: None,
                display_name: "Acme Shared API Key".into(),
                pool_kind: QuotaPoolKind::Account,
                sharing_scope: SharingScope::SharedUser,
                stale_after_ms: 300_000,
                updated_ms: 1_700_000_001_000,
                errors_429_tracked: true,
                circuit_open_until_ms: None,
                constraints: Vec::<QuotaConstraint>::new(),
                health_signals: Some(PoolHealthSignals::default()),
                meta: None,
            }],
            quota_snapshots: vec![
                QuotaSnapshot {
                    id: String::new(),
                    bucket_key: bucket.clone(),
                    constraint_id: "rpm".into(),
                    ts_ms: 1_700_000_001_000,
                    remaining_fraction: Some(0.82),
                    remaining_units: Some(820.0),
                    limit_units: Some(1_000.0),
                    reset_at_ms: Some(1_700_000_060_000),
                    local_mine: None,
                    account_mine: None,
                    pool_total: None,
                    errors_429: 0,
                    latency_p50_ms: Some(320),
                    meta: None,
                },
                QuotaSnapshot {
                    id: String::new(),
                    bucket_key: bucket.clone(),
                    constraint_id: "tpm".into(),
                    ts_ms: 1_700_000_001_000,
                    remaining_fraction: Some(0.35),
                    remaining_units: Some(35_000.0),
                    limit_units: Some(100_000.0),
                    reset_at_ms: Some(1_700_000_060_000),
                    local_mine: None,
                    account_mine: None,
                    pool_total: None,
                    errors_429: 0,
                    latency_p50_ms: None,
                    meta: None,
                },
            ],
        },
    );
    let usnap = coord.usage_snapshot(&sid).await.unwrap();
    assert_eq!(usnap.events.len(), 1);
    assert_eq!(usnap.totals.uncached_input_tokens, 400);
    assert_eq!(usnap.totals.computed_total_tokens(), 600);
    assert!((usnap.billed_usd - 0.04).abs() < 1e-9);
    assert_eq!(usnap.quota_profiles.len(), 1);
    assert_eq!(usnap.quota_snapshots.len(), 2);
    assert_eq!(
        coord
            .usage_bridge()
            .bucket_summary(&bucket)
            .unwrap()
            .latest_quota
            .unwrap()
            .remaining_fraction,
        Some(0.35)
    );

    // 7. CLOSE (idempotent) + rejects start_turn while closed
    let closed = coord.close_session(&sid).await.unwrap();
    assert_eq!(closed.status, SessionStatus::Closed);
    assert!(closed.closed_at_ms.is_some());
    assert!(rt.is_closed(&rsid));
    assert_eq!(
        coord.close_session(&sid).await.unwrap().status,
        SessionStatus::Closed
    );
    assert!(coord
        .start_turn(&sid, TurnInput::new("t-bad", "nope"))
        .await
        .is_err());

    // 8. SIMULATED RESTART + RESUME on persisted Store state (durable runtime_session_id + tape seq)
    let prev_tape_seq = closed.last_tape_seq;
    let coord2 = AgentCoordinator::new(store.clone(), Caller::agent("agents").unwrap()).unwrap();
    coord2.register_runtime(rt.clone()).unwrap();
    coord2.apply_config(cfg).unwrap();
    let resumed = coord2
        .resume_session(ResumeSessionRequest::new(&sid))
        .await
        .unwrap();
    assert_eq!(resumed.status, SessionStatus::Ready);
    assert_eq!(resumed.runtime_session_id.as_deref(), Some(rsid.as_str()));
    assert_eq!(
        rt.session_spec(&rsid).open_mode,
        SessionOpenMode::Resume {
            runtime_session_id: rsid.clone(),
        }
    );
    let h3 = coord2
        .start_turn(&sid, TurnInput::new("t3", "after restart"))
        .await
        .unwrap();
    assert_eq!(
        h3.wait().await.unwrap().message.as_deref(),
        Some("echo:after restart")
    );
    let new_events = coord2.read_tape(&sid, prev_tape_seq, None).unwrap();
    assert_eq!(new_events.len(), 2);
    assert_eq!(new_events[0].seq, prev_tape_seq + 1);
    coord2.close_session(&sid).await.unwrap();

    // Capability guard: a runtime with all optional capabilities false rejects resume/fork/steer/revert.
    let minimal = Arc::new(MockAgentRuntime::new(
        "minimal",
        AgentCapabilities::default(),
    ));
    coord2.register_runtime(minimal).unwrap();
    let smin = coord2
        .create_session(CreateSessionRequest::new("minimal", "/tmp/min"))
        .await
        .unwrap();
    assert!(coord2
        .fork_session(ForkSessionRequest::new(&smin.session_id))
        .await
        .unwrap_err()
        .contains("fork"));
    coord2.close_session(&smin.session_id).await.unwrap();
    assert!(coord2
        .resume_session(ResumeSessionRequest::new(&smin.session_id))
        .await
        .unwrap_err()
        .contains("resume"));
}

// ---------------------------------------------------------------------------
// 7. Out-of-process `core::rpc` v1 handshake, config.reload & RPC endpoints
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oop_rpc_handshake_config_reload_and_methods_round_trip() {
    let store = new_schema_store();
    let coord = Arc::new(
        AgentCoordinator::new(store, Caller::agent("agents").unwrap()).expect("coordinator"),
    );
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();
    let sess = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/rpc"))
        .await
        .unwrap();
    rt.plan_turn(
        "t-rpc",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-rpc".into(),
                title: "Allow patch?".into(),
                timeout_ms: Some(30_000),
                payload: InteractionPayload::Permission {
                    tool_name: "edit_file".into(),
                    door: DoorClass::TwoWay,
                    scope: None,
                    input_preview: json!({}),
                    reason: None,
                },
            },
        },
    );
    let _turn = coord
        .start_turn(&sess.session_id, TurnInput::new("t-rpc", "patch"))
        .await
        .unwrap();
    let _ = wait_until_pending(&coord, &sess.session_id).await;

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let srv = tokio::spawn({
        let builder = plugin_builder_with(coord.clone());
        async move { builder.serve_io(srv_r, srv_w).await }
    });
    let (cli_r, mut cli_w) = tokio::io::split(client_io);
    let mut lines = BufReader::new(cli_r).lines();

    async fn rpc_call(
        w: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        let mut s = serde_json::to_string(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))
        .unwrap();
        s.push('\n');
        w.write_all(s.as_bytes()).await.unwrap();
        w.flush().await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    // Handshake `initialize` succeeds and advertises `agents` + `config/reload`.
    let init = rpc_call(
        &mut cli_w,
        &mut lines,
        0,
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": 1,
            "agent_id": "ui-plugin-host",
            "host": { "principal": "human:owner" }
        }),
    )
    .await;
    assert_eq!(init["result"]["name"], PLUGIN_NAME, "init: {init}");

    // `config/reload` updates coordinator settings WITHOUT wiping registered runtimes/profiles.
    let reload = rpc_call(
        &mut cli_w,
        &mut lines,
        1,
        METHOD_CONFIG_RELOAD,
        json!({"config": {"default_interaction_timeout_ms": 120_000}}),
    )
    .await;
    assert_eq!(reload["result"]["ok"], true, "reload: {reload}");
    assert_eq!(
        coord
            .registry()
            .coordinator_config()
            .default_interaction_timeout_ms,
        120_000
    );

    let schemas = rpc_call(
        &mut cli_w,
        &mut lines,
        2,
        METHOD_AGENTS_WIRE_SCHEMAS,
        json!({}),
    )
    .await;
    assert_eq!(schemas["result"]["contract"], "agent_runtime");
    let runtimes = rpc_call(
        &mut cli_w,
        &mut lines,
        3,
        METHOD_AGENTS_RUNTIMES_LIST,
        json!({}),
    )
    .await;
    assert_eq!(runtimes["result"].as_array().unwrap().len(), 1);
    let profiles = rpc_call(
        &mut cli_w,
        &mut lines,
        4,
        METHOD_AGENTS_PROFILES_LIST,
        json!({}),
    )
    .await;
    assert_eq!(profiles["result"][0]["agent_id"], "alpha");
    let sessions = rpc_call(
        &mut cli_w,
        &mut lines,
        5,
        METHOD_AGENTS_SESSIONS_LIST,
        json!({}),
    )
    .await;
    assert_eq!(sessions["result"].as_array().unwrap().len(), 1);
    let got = rpc_call(
        &mut cli_w,
        &mut lines,
        6,
        METHOD_AGENTS_SESSION_GET,
        serde_json::to_value(SessionGetParams {
            session_id: sess.session_id.clone(),
        })
        .unwrap(),
    )
    .await;
    assert_eq!(got["result"]["status"], "waiting_interaction");

    // Trusted `ui-plugin-host` rejects missing, blank, `agent:*`, and `store` `caller_principal`
    // without dropping the pending interaction.
    let forbidden_code = impromptu_core::rpc::RpcErrorCode::Forbidden.code();
    for (idx, bad_caller) in [None, Some("   "), Some("agent:worker1"), Some("store")]
        .into_iter()
        .enumerate()
    {
        let denied = rpc_call(
            &mut cli_w,
            &mut lines,
            70 + idx as u64,
            METHOD_AGENTS_INTERACTION_RESOLVE,
            serde_json::to_value(InteractionResolveParams {
                interaction_id: "ix-rpc".into(),
                decision: InteractionDecision::always_allow("ix-rpc"),
                caller_principal: bad_caller.map(str::to_string),
            })
            .unwrap(),
        )
        .await;
        assert_eq!(
            denied["error"]["code"],
            json!(forbidden_code),
            "bad caller {bad_caller:?} must fail Forbidden: {denied}"
        );
    }

    // Non-UI / agent-bound / anonymous RPC hosts cannot spoof `caller_principal = "human:alice"`.
    for (label, hello_params, claimed) in [
        ("anon", json!({"rpc_version": 1}), Some("human:alice")),
        (
            "worker_host",
            json!({"rpc_version": 1, "agent_id": "worker1"}),
            Some("human:alice"),
        ),
        (
            "spoofed_ui_host_agent_principal",
            json!({
                "rpc_version": 1,
                "agent_id": "ui-plugin-host",
                "host": { "principal": "agent:worker1" }
            }),
            Some("human:alice"),
        ),
        (
            "mismatched_human_host",
            json!({
                "rpc_version": 1,
                "agent_id": "cli",
                "host": { "principal": "human:bob" }
            }),
            Some("human:alice"),
        ),
    ] {
        let (sc, ss) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(ss);
        let stask = tokio::spawn({
            let b = plugin_builder_with(coord.clone());
            async move { b.serve_io(sr, sw).await }
        });
        let (cr, mut cw) = tokio::io::split(sc);
        let mut slines = BufReader::new(cr).lines();
        let h = rpc_call(&mut cw, &mut slines, 0, METHOD_PLUGIN_HELLO, hello_params).await;
        assert_eq!(h["result"]["name"], PLUGIN_NAME, "{label}: {h}");
        let denied = rpc_call(
            &mut cw,
            &mut slines,
            1,
            METHOD_AGENTS_INTERACTION_RESOLVE,
            serde_json::to_value(InteractionResolveParams {
                interaction_id: "ix-rpc".into(),
                decision: InteractionDecision::allow_once("ix-rpc"),
                caller_principal: claimed.map(str::to_string),
            })
            .unwrap(),
        )
        .await;
        assert_eq!(
            denied["error"]["code"],
            json!(forbidden_code),
            "{label} must fail Forbidden: {denied}"
        );
        drop(cw);
        drop(slines);
        let _ = tokio::time::timeout(Duration::from_secs(2), stask).await;
    }
    assert_eq!(coord.inbox_broker().pending_count(), 1);

    let mut spoofed_dec = InteractionDecision::allow_once("ix-rpc");
    spoofed_dec.decided_by = Some("human:mallory".into());
    let resolved = rpc_call(
        &mut cli_w,
        &mut lines,
        7,
        METHOD_AGENTS_INTERACTION_RESOLVE,
        serde_json::to_value(InteractionResolveParams {
            interaction_id: "ix-rpc".into(),
            decision: spoofed_dec,
            caller_principal: Some("human:alice".into()),
        })
        .unwrap(),
    )
    .await;
    assert_eq!(resolved["result"]["interaction_id"], "ix-rpc");
    let resolved_node_id = resolved["result"]["inbox_node_id"].as_str().unwrap();
    let resolved_node = coord.store().node_get(resolved_node_id).unwrap().unwrap();
    assert_eq!(resolved_node.body["decision"]["decided_by"], "human:alice");
    assert_eq!(resolved_node.body["response"]["parts"], json!([]));
    assert!(!resolved_node.body["response"]["value"].is_null());

    let tape = rpc_call(
        &mut cli_w,
        &mut lines,
        8,
        METHOD_AGENTS_TAPE_READ,
        serde_json::to_value(TapeReadParams {
            session_id: sess.session_id.clone(),
            after_seq: 0,
            limit: Some(10),
        })
        .unwrap(),
    )
    .await;
    assert_eq!(tape["result"].as_array().unwrap().len(), 1);

    let usnap = rpc_call(
        &mut cli_w,
        &mut lines,
        9,
        METHOD_AGENTS_USAGE_SNAPSHOT,
        serde_json::to_value(SessionGetParams {
            session_id: sess.session_id.clone(),
        })
        .unwrap(),
    )
    .await;
    assert_eq!(usnap["result"]["session_id"], sess.session_id);

    drop(cli_w);
    drop(lines);
    srv.await.unwrap().unwrap();
    coord.close_session(&sess.session_id).await.unwrap();
}

// ---------------------------------------------------------------------------
// 8. R1 review regressions: assigned_to actor edge, multi-turn AlwaysAllow,
//    plugin.toml config_schema + on_hello, strip_required, bucket guards,
//    post-revert thread replies, and concurrent close during open_session
// ---------------------------------------------------------------------------

struct GatedOpenRuntime {
    desc: AgentRuntimeDescriptor,
    opened: Arc<tokio::sync::Notify>,
    proceed: Arc<tokio::sync::Notify>,
    closed_ids: Mutex<Vec<String>>,
}

#[async_trait]
impl AgentRuntime for GatedOpenRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.desc
    }

    async fn open_session(
        &self,
        _spec: AgentSessionSpec,
        _events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        self.opened.notify_waiters();
        self.proceed.notified().await;
        Ok(RuntimeSessionHandle {
            runtime_session_id: "gated-rsid-1".into(),
            ..Default::default()
        })
    }

    async fn start_turn(&self, _rsid: &str, _input: TurnInput) -> Result<(), String> {
        Ok(())
    }

    async fn cancel_turn(&self, _rsid: &str, _reason: CancelReason) -> Result<(), String> {
        Ok(())
    }

    async fn reply_interaction(
        &self,
        _rsid: &str,
        _decision: InteractionDecision,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        self.closed_ids
            .lock()
            .unwrap()
            .push(runtime_session_id.into());
        Ok(())
    }
}

#[tokio::test]
async fn r1_review_regressions_edges_always_allow_manifest_and_guards() {
    use impromptu_agents::{
        validate_runtime_config, validate_runtime_config_layer, AgentsCoordinatorConfig,
        EDGE_ASSIGNED_TO,
    };
    use impromptu_core::state::{ActorHandleKind, EdgeKind, EdgeSchema, Handle, NodeQuery};
    use tokio::sync::Notify;

    async fn rpc_req(
        w: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        let mut s = serde_json::to_string(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))
        .unwrap();
        s.push('\n');
        w.write_all(s.as_bytes()).await.unwrap();
        w.flush().await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    let canonical_assigned_to = || {
        EdgeSchema::any(EdgeKind::new(EDGE_ASSIGNED_TO).unwrap()).with_to_actors([
            ActorHandleKind::Human,
            ActorHandleKind::Agent,
            ActorHandleKind::Role,
        ])
    };

    // (P1-1) `EDGE_ASSIGNED_TO` matches canonical `AssignedToEdge` in BOTH registration orders,
    // emits typed actor `Handle`s, and rejects bare/node handles fail-closed.
    let store_agents_first = Arc::new(in_memory_store());
    store_agents_first.register_graph_schemas(register_agent_graph_schemas).unwrap();
    store_agents_first
        .register_graph_schemas(|r| r.register_edge(canonical_assigned_to()))
        .unwrap();

    let store_tasks_first = Arc::new(in_memory_store());
    store_tasks_first
        .register_graph_schemas(|r| r.register_edge(canonical_assigned_to()))
        .unwrap();
    let coord_edge =
        AgentCoordinator::new(store_tasks_first.clone(), Caller::agent("agents").unwrap()).unwrap();
    coord_edge
        .register_runtime(Arc::new(MockAgentRuntime::full_caps("alpha")))
        .unwrap();
    for (raw, expected) in [
        ("agent:worker1", Handle::Agent("worker1".into())),
        ("human:owner", Handle::Human("owner".into())),
        ("role:reviewer", Handle::Role("reviewer".into())),
    ] {
        let mut req = CreateSessionRequest::new("alpha", "/tmp/ws-edge");
        req.assignee = Some(raw.into());
        let rec = coord_edge.create_session(req).await.unwrap();
        assert_eq!(rec.assignee.as_deref(), Some(raw));
        let edges = store_tasks_first
            .edge_list_by_kind(Some(&rec.session_id), None, Some(EDGE_ASSIGNED_TO))
            .unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(Handle::parse(&edges[0].dst).unwrap(), expected);
    }
    for bad in ["node:task-1", "worker1", "other:foo"] {
        let mut req = CreateSessionRequest::new("alpha", "/tmp/ws-edge");
        req.assignee = Some(bad.into());
        assert!(
            coord_edge.create_session(req).await.is_err(),
            "expected non-actor assignee '{bad}' to be rejected"
        );
    }

    // (P1-2) Session-scoped `AlwaysAllow` survives turn completion AND `cancel_turn`, and is
    // cleared only on full session teardown (`close_session` / disconnect).
    let coord = Arc::new(
        AgentCoordinator::new(new_schema_store(), Caller::agent("agents").unwrap()).unwrap(),
    );
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();
    let s = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-aa"))
        .await
        .unwrap();
    let mk_perm = |id: &str| InteractionRequest {
        interaction_id: id.into(),
        title: "Write file".into(),
        timeout_ms: Some(5_000),
        payload: InteractionPayload::Permission {
            tool_name: "write_file".into(),
            door: DoorClass::TwoWay,
            scope: Some("src/**".into()),
            input_preview: json!({"path": "src/lib.rs"}),
            reason: None,
        },
    };
    let empty_usage = || {
        Box::new(AgentUsageReport {
            provider_family: "vendor".into(),
            model: "m1".into(),
            credential: CredentialBinding::Subscription {
                account_id: "acct".into(),
                plan_tier: None,
                windows: vec![],
            },
            tokens: DisjointTokenUsage::default(),
            cost: UsageCost::default(),
            call: UsageCallOutcome::default(),
            source_kind: UsageSourceKind::LiveTurn,
            context_tier: UsageContextTier::Standard,
            fast_mode: false,
            dedup_key: None,
            request_id: None,
            quota_profiles: vec![],
            quota_snapshots: vec![],
            extra: json!({}),
        })
    };

    // Turn 1: prompt opens in Inbox; user grants `AlwaysAllow`; turn completes.
    rt.plan_turn(
        "t-aa-1",
        TurnBehavior::FullEventSweep {
            interaction: mk_perm("ix-aa-1"),
            usage: empty_usage(),
            reply: "wrote-1".into(),
        },
    );
    let h1 = coord
        .start_turn(&s.session_id, TurnInput::new("t-aa-1", "turn 1"))
        .await
        .unwrap();
    let p1 = wait_until_pending(&coord, &s.session_id).await;
    assert_eq!(p1.interaction_id, "ix-aa-1");
    coord
        .resolve_interaction("ix-aa-1", InteractionDecision::always_allow("ix-aa-1"))
        .unwrap();
    let o1 = h1.wait().await.unwrap();
    assert_eq!(o1.status, TurnCompletionStatus::Completed);
    assert_eq!(o1.message.as_deref(), Some("wrote-1"));

    // Turn 2: same `(tool_name, scope)` auto-allows without opening an Inbox prompt.
    rt.plan_turn(
        "t-aa-2",
        TurnBehavior::FullEventSweep {
            interaction: mk_perm("ix-aa-2"),
            usage: empty_usage(),
            reply: "wrote-2".into(),
        },
    );
    let o2 = coord
        .start_turn(&s.session_id, TurnInput::new("t-aa-2", "turn 2"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(o2.status, TurnCompletionStatus::Completed);
    assert_eq!(o2.message.as_deref(), Some("wrote-2"));
    assert!(coord
        .inbox_broker()
        .pending_for_session(&s.session_id)
        .is_empty());
    let rsid = s.runtime_session_id.clone().unwrap();
    assert_eq!(
        rt.decisions(&rsid).last().unwrap().verdict,
        InteractionVerdict::AllowOnce
    );

    // Turn 3 cancelled on an unrelated tool; Turn 4 still honors session `AlwaysAllow`.
    rt.plan_turn(
        "t-aa-3",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-aa-other".into(),
                title: "Other tool".into(),
                timeout_ms: Some(5_000),
                payload: InteractionPayload::Permission {
                    tool_name: "run_cmd".into(),
                    door: DoorClass::TwoWay,
                    scope: None,
                    input_preview: json!({}),
                    reason: None,
                },
            },
        },
    );
    let h3 = coord
        .start_turn(&s.session_id, TurnInput::new("t-aa-3", "turn 3"))
        .await
        .unwrap();
    let _ = wait_until_pending(&coord, &s.session_id).await;
    coord
        .cancel_turn(&s.session_id, CancelReason::UserRequested)
        .await
        .unwrap();
    assert_eq!(
        h3.wait().await.unwrap().status,
        TurnCompletionStatus::Interrupted
    );

    rt.plan_turn(
        "t-aa-4",
        TurnBehavior::FullEventSweep {
            interaction: mk_perm("ix-aa-4"),
            usage: empty_usage(),
            reply: "wrote-4".into(),
        },
    );
    let o4 = coord
        .start_turn(&s.session_id, TurnInput::new("t-aa-4", "turn 4"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(o4.message.as_deref(), Some("wrote-4"));

    // Closing and resuming the session clears prior `AlwaysAllow` grants (re-prompts on Turn 5).
    coord.close_session(&s.session_id).await.unwrap();
    coord
        .resume_session(ResumeSessionRequest::new(&s.session_id))
        .await
        .unwrap();
    rt.plan_turn(
        "t-aa-5",
        TurnBehavior::FullEventSweep {
            interaction: mk_perm("ix-aa-5"),
            usage: empty_usage(),
            reply: "wrote-5".into(),
        },
    );
    let h5 = coord
        .start_turn(&s.session_id, TurnInput::new("t-aa-5", "turn 5"))
        .await
        .unwrap();
    let p5 = wait_until_pending(&coord, &s.session_id).await;
    assert_eq!(p5.interaction_id, "ix-aa-5");
    coord
        .resolve_interaction("ix-aa-5", InteractionDecision::allow_once("ix-aa-5"))
        .unwrap();
    assert_eq!(h5.wait().await.unwrap().message.as_deref(), Some("wrote-5"));

    // (P1-3) `plugin.toml` `[groups.config_schema]` matches `AgentsCoordinatorConfig` 1:1 AND
    // OOP `plugin.hello` validates & applies boot config (failing closed on invalid payloads).
    let manifest: PluginManifest = toml::from_str(AGENTS_PLUGIN_TOML).unwrap();
    let gschema = manifest.groups[0].config_schema.as_ref().unwrap();
    let def_cfg = AgentsCoordinatorConfig::default();
    validate_json_schema(gschema, &serde_json::to_value(&def_cfg).unwrap()).unwrap();
    validate_json_schema(
        gschema,
        &json!({
            "default_agent": "alpha",
            "default_interaction_timeout_ms": 15000,
            "max_stop_continuations": 16,
            "max_spawn_depth": 16,
            "auto_register_default_presets": false,
            "allowed_mcp_capabilities": ["store", "tasks"]
        }),
    )
    .unwrap();
    let props = gschema["properties"].as_object().unwrap();
    assert_eq!(props["max_spawn_depth"]["default"], def_cfg.max_spawn_depth);
    assert_eq!(
        props["max_stop_continuations"]["default"],
        def_cfg.max_stop_continuations
    );
    assert_eq!(def_cfg.default_interaction_timeout_ms, 180_000);
    assert_eq!(
        props["default_interaction_timeout_ms"]["default"],
        def_cfg.default_interaction_timeout_ms
    );
    assert_eq!(
        props["permission_policy"]["default"],
        json!(def_cfg.permission_policy)
    );
    assert_eq!(props["permission_policy"]["default"], "auto_allow_read_only");
    assert_eq!(props["permission_policy"]["title"], "Agent Permissions");
    assert_eq!(
        props["permission_policy"]["x-enum-labels"],
        json!({
            "auto_allow_read_only": "Auto-allow read-only",
            "always_ask": "Always ask",
            "auto_allow_in_workspace": "Auto-allow in workspace",
            "auto_allow_all": "Turbo (auto-allow all)",
        })
    );
    assert!(validate_json_schema(gschema, &json!({"permission_policy": "auto_allow_all"})).is_ok());
    assert!(validate_json_schema(gschema, &json!({"permission_policy": "allow_all"})).is_err());
    assert_eq!(
        props["auto_register_default_presets"]["default"],
        def_cfg.auto_register_default_presets
    );
    assert_eq!(
        props["allowed_mcp_capabilities"]["default"],
        json!(def_cfg.allowed_mcp_capabilities)
    );
    assert!(validate_json_schema(gschema, &json!({"max_spawn_depth": 17})).is_err());
    assert!(validate_json_schema(gschema, &json!({"max_stop_continuations": 17})).is_err());
    assert!(validate_json_schema(gschema, &json!({"unknown_key": true})).is_err());

    // Valid boot config via `plugin.hello` (`config` + `group_configs.agents`) applies at startup.
    {
        let c_rpc = Arc::new(
            AgentCoordinator::new(new_schema_store(), Caller::agent("agents").unwrap()).unwrap(),
        );
        c_rpc
            .register_runtime(Arc::new(MockAgentRuntime::full_caps("alpha")))
            .unwrap();
        let (cli, srv_io) = tokio::io::duplex(32 * 1024);
        let (srv_r, srv_w) = tokio::io::split(srv_io);
        let (cli_r, mut cli_w) = tokio::io::split(cli);
        let mut lines = BufReader::new(cli_r).lines();
        let builder = plugin_builder_with(c_rpc.clone());
        let task = tokio::spawn(async move { builder.serve_io(srv_r, srv_w).await });
        let hello = rpc_req(
            &mut cli_w,
            &mut lines,
            1,
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": 1,
                "agent_id": "host",
                "runtime_id": 9,
                "granted": [],
                "config": { "max_stop_continuations": 4 },
                "group_configs": {
                    "agents": {
                        "enabled": true,
                        "config": {
                            "default_agent": "alpha",
                            "permission_policy": "always_ask",
                            "default_interaction_timeout_ms": 12345,
                            "max_spawn_depth": 2
                        }
                    }
                }
            }),
        )
        .await;
        assert_eq!(hello["result"]["name"], PLUGIN_NAME);
        let applied = c_rpc.registry().coordinator_config();
        assert_eq!(applied.default_agent.as_deref(), Some("alpha"));
        assert_eq!(applied.max_spawn_depth, 2);
        assert_eq!(applied.max_stop_continuations, 4);
        assert_eq!(applied.default_interaction_timeout_ms, 12_345);
        assert_eq!(
            applied.permission_policy,
            impromptu_agents::AgentPermissionPolicy::AlwaysAsk
        );
        assert_eq!(
            c_rpc.inbox_broker().permission_policy(),
            impromptu_agents::AgentPermissionPolicy::AlwaysAsk
        );
        drop(cli_w);
        drop(lines);
        task.await.unwrap().unwrap();
    }
    // Invalid boot config fails closed on `plugin.hello`.
    {
        let c_bad = Arc::new(
            AgentCoordinator::new(new_schema_store(), Caller::agent("agents").unwrap()).unwrap(),
        );
        let (cli, srv_io) = tokio::io::duplex(32 * 1024);
        let (srv_r, srv_w) = tokio::io::split(srv_io);
        let (cli_r, mut cli_w) = tokio::io::split(cli);
        let mut lines = BufReader::new(cli_r).lines();
        let builder = plugin_builder_with(c_bad);
        let task = tokio::spawn(async move { builder.serve_io(srv_r, srv_w).await });
        let bad_hello = rpc_req(
            &mut cli_w,
            &mut lines,
            1,
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": 1,
                "agent_id": "host",
                "runtime_id": 10,
                "granted": [],
                "config": { "max_spawn_depth": 99 }
            }),
        )
        .await;
        assert!(
            bad_hello.get("error").is_some(),
            "expected fail-closed error on invalid boot config: {bad_hello}"
        );
        drop(cli_w);
        drop(lines);
        let _ = task.await.unwrap();
    }

    // (P2-1) `strip_required` preserves a property literally named `"required"` and literal values.
    let schema_with_required_prop = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["mode", "required"],
        "properties": {
            "mode": { "type": "string" },
            "required": { "type": "boolean" },
            "literal": { "type": "object", "const": { "required": ["x"] } }
        }
    });
    validate_runtime_config_layer(
        "alpha",
        &schema_with_required_prop,
        &json!({ "required": true, "literal": { "required": ["x"] } }),
        "agents.a.runtime_config",
    )
    .unwrap();
    assert!(validate_runtime_config_layer(
        "alpha",
        &schema_with_required_prop,
        &json!({ "required": "not-bool" }),
        "agents.a.runtime_config",
    )
    .is_err());
    assert!(validate_runtime_config(
        "alpha",
        &schema_with_required_prop,
        &json!({ "required": true }),
        "agents.a.runtime_config",
    )
    .is_err());

    // (P2-2) `usage_bridge`: enterprise reserved-surface & double-prefix guard + secondary bucket
    // class enforcement & dedup against `primary`.
    for bad_pool in [
        "sub:acct:5h",
        "api_key:deadbeef:default",
        "cloud:sub:acct:5h",
        "cloud:api_key:deadbeef:default",
    ] {
        assert!(
            effective_bucket_key(
                "cloud",
                "alpha",
                &CredentialBinding::Enterprise {
                    pool_key: bad_pool.into(),
                    account_id: None,
                },
            )
            .is_err(),
            "expected reserved enterprise pool_key '{bad_pool}' to be rejected"
        );
    }
    for (pool, want) in [
        ("pool-a", "cloud:enterprise:pool-a"),
        ("cloud:pool-a", "cloud:enterprise:pool-a"),
        ("cloud:enterprise:pool-a", "cloud:enterprise:pool-a"),
        ("cloud:region-east:pool-a", "cloud:region-east:pool-a"),
    ] {
        let got = effective_bucket_key(
            "cloud",
            "alpha",
            &CredentialBinding::Enterprise {
                pool_key: pool.into(),
                account_id: None,
            },
        )
        .unwrap();
        assert_eq!(got, want);
        assert!(!is_subscription_bucket_key(&got));
    }
    let mk_sub_ev = |secondary: Vec<String>| AgentUsageEvent {
        id: String::new(),
        dedup_key: String::new(),
        ts_ms: 1_700_000_010_000,
        provenance: UsageProvenance {
            agent_id: "alpha".into(),
            session_id: Some("s1".into()),
            turn_id: Some("t1".into()),
            turn_seq: Some(1),
            task_id: None,
            host: "h".into(),
            job: TokenJob::default(),
            request_id: None,
            source_kind: UsageSourceKind::LiveTurn,
        },
        target: UsageTarget {
            runtime_id: "alpha".into(),
            provider_family: "vendor".into(),
            model: "m1".into(),
            credential: CredentialBinding::Subscription {
                account_id: "acct".into(),
                plan_tier: None,
                windows: vec!["w5h".into()],
            },
            effective_bucket_key: String::new(),
            secondary_bucket_keys: secondary,
            context_tier: UsageContextTier::Standard,
            fast_mode: false,
        },
        tokens: DisjointTokenUsage {
            uncached_input_tokens: 100,
            output_tokens: 25,
            ..Default::default()
        },
        cost: UsageCost {
            billed_usd: None,
            shadow_usd: Some(0.01),
            cost_source: UsageCostSource::SubscriptionShadow,
        },
        call: UsageCallOutcome::default(),
        extra: json!({}),
    };
    let bridge = UsageBridge::new();
    assert!(bridge
        .ingest_event(
            "agent:alpha",
            mk_sub_ev(vec!["vendor:api_key:deadbeef:default".into()]),
        )
        .is_err());
    bridge
        .ingest_event(
            "agent:alpha",
            mk_sub_ev(vec![
                "alpha:sub:acct:w5h".into(),
                "alpha:sub:acct:w7d".into(),
                "alpha:sub:acct:w7d".into(),
            ]),
        )
        .unwrap();
    let stored = &bridge.events()[0];
    assert_eq!(stored.target.effective_bucket_key, "alpha:sub:acct:w5h");
    assert_eq!(
        stored.target.secondary_bucket_keys,
        vec!["alpha:sub:acct:w7d".to_string()]
    );

    // (P2-3a) Post-revert thread replies never collide with pre-revert `msg-{sid}-t{N}` nodes.
    let s_rev = new_schema_store();
    let c_rev = AgentCoordinator::new(s_rev.clone(), Caller::agent("agents").unwrap()).unwrap();
    let rt_rev = Arc::new(MockAgentRuntime::full_caps("alpha"));
    c_rev.register_runtime(rt_rev.clone()).unwrap();
    let mut creq = CreateSessionRequest::new("alpha", "/tmp/ws-rev");
    creq.thread_id = Some("thread-rev-1".into());
    let srev = c_rev.create_session(creq).await.unwrap();
    for (tid, reply) in [("tr-1", "first-t1"), ("tr-2", "first-t2")] {
        rt_rev.plan_turn(tid, TurnBehavior::SimpleReply(reply.into()));
        c_rev
            .start_turn(&srev.session_id, TurnInput::new(tid, tid))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let ckpt1 = c_rev
        .get_session(&srev.session_id)
        .unwrap()
        .unwrap()
        .checkpoints[0]
        .checkpoint_id
        .clone();
    c_rev
        .revert_session(&srev.session_id, &ckpt1)
        .await
        .unwrap();
    rt_rev.plan_turn("tr-2b", TurnBehavior::SimpleReply("revised-t2".into()));
    c_rev
        .start_turn(&srev.session_id, TurnInput::new("tr-2b", "redo t2"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let msgs = s_rev
        .node_query(NodeQuery {
            tags: vec![
                "message".into(),
                format!("agent_session:{}", srev.session_id),
            ],
            ..Default::default()
        })
        .unwrap();
    let texts: Vec<&str> = msgs
        .iter()
        .filter_map(|n| n.body["text"].as_str())
        .collect();
    assert_eq!(msgs.len(), 3);
    assert!(texts.contains(&"revised-t2"), "got {texts:?}");

    // (P2-3b) Concurrent `close_session` while `open_session` is awaiting closes orphaned `rsid`
    // and keeps the session `Closed` (never resurrects to `Ready`).
    let opened = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());
    let gated = Arc::new(GatedOpenRuntime {
        desc: MockAgentRuntime::full_caps("gated").descriptor().clone(),
        opened: opened.clone(),
        proceed: proceed.clone(),
        closed_ids: Mutex::new(Vec::new()),
    });
    let c_race = Arc::new(
        AgentCoordinator::new(new_schema_store(), Caller::agent("agents").unwrap()).unwrap(),
    );
    c_race.register_runtime(gated.clone()).unwrap();
    let c_create = c_race.clone();
    let opened_wait = opened.notified();
    let create_fut = tokio::spawn(async move {
        c_create
            .create_session(CreateSessionRequest::new("gated", "/tmp/ws-race"))
            .await
    });
    opened_wait.await;
    let creating_id = c_race.list_sessions().unwrap()[0].session_id.clone();
    let closed_rec = c_race.close_session(&creating_id).await.unwrap();
    assert_eq!(closed_rec.status, SessionStatus::Closed);
    proceed.notify_waiters();
    let after_open = create_fut.await.unwrap().unwrap();
    assert_eq!(after_open.status, SessionStatus::Closed);
    assert_eq!(
        c_race.get_session(&creating_id).unwrap().unwrap().status,
        SessionStatus::Closed
    );
    assert_eq!(
        *gated.closed_ids.lock().unwrap(),
        vec!["gated-rsid-1".to_string()]
    );
}

#[tokio::test]
async fn rpc_disconnect_sentinel_and_sync_unregister_with_dependent_profiles() {
    use impromptu_agents::wire::{
        AckResult, AgentEventEnvelope, TurnFailure, METHOD_RUNTIME_DESCRIBE,
        METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN, METHOD_RUNTIME_TURN_START,
    };
    use impromptu_agents::RpcAgentRuntimeCaller;

    struct StubRpcCaller;

    #[async_trait]
    impl RpcAgentRuntimeCaller for StubRpcCaller {
        async fn call_runtime_rpc(
            &self,
            plugin_id: &str,
            method: &str,
            params: Value,
        ) -> Result<Value, String> {
            match method {
                METHOD_RUNTIME_DESCRIBE => {
                    let rt = MockAgentRuntime::full_caps(plugin_id);
                    Ok(serde_json::to_value(rt.descriptor()).unwrap())
                }
                METHOD_RUNTIME_SESSION_OPEN => {
                    let sid = params["session_id"].as_str().unwrap_or("s");
                    Ok(serde_json::to_value(RuntimeSessionHandle {
                        runtime_session_id: format!("{plugin_id}-{sid}"),
                        resolved_model: None,
                        resolved_account_id: None,
                        initial_checkpoint: None,
                    })
                    .unwrap())
                }
                METHOD_RUNTIME_TURN_START | METHOD_RUNTIME_SESSION_CLOSE => {
                    Ok(serde_json::to_value(AckResult { ok: true }).unwrap())
                }
                other => Err(format!("unexpected rpc method {other}")),
            }
        }
    }

    let store = new_schema_store();
    let coord = Arc::new(
        AgentCoordinator::new(store, Caller::agent("agents").unwrap()).expect("coordinator"),
    );
    let caller: Arc<dyn RpcAgentRuntimeCaller> = Arc::new(StubRpcCaller);
    let warns = coord
        .sync_rpc_runtimes(&["alpha".into(), "beta".into()], Arc::clone(&caller))
        .await;
    assert!(warns.is_empty(), "{warns:?}");

    // 1. OOP disconnect sentinel (`turn_id: "disconnect"`, `stop_reason: "disconnected"`,
    //    `TurnFailureCode::Disconnected`) must fail the active turn, mark session Disconnected,
    //    and unbind the router (instead of being dropped by `on_turn_done`).
    let sess = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/rpc-disc"))
        .await
        .unwrap();
    let handle = coord
        .start_turn(&sess.session_id, TurnInput::new("t-live-1", "hi"))
        .await
        .unwrap();
    let delivered = coord
        .event_router()
        .dispatch(AgentEventEnvelope {
            seq: 1,
            session_id: sess.session_id.clone(),
            runtime_id: "alpha".into(),
            origin: agent_origin("alpha"),
            turn_id: None,
            ts_ms: 1_000,
            event: AgentEvent::TurnCompleted {
                turn_id: "disconnect".into(),
                status: TurnCompletionStatus::Failed,
                message: None,
                stop_reason: Some("disconnected".into()),
                error: Some(TurnFailure::new(
                    TurnFailureCode::Disconnected,
                    "child exited unexpectedly",
                )),
                usage: None,
                checkpoint: None,
            },
        })
        .await
        .unwrap();
    assert!(delivered);
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle.wait())
        .await
        .expect("disconnect sentinel must unblock active turn")
        .unwrap();
    assert_eq!(
        outcome.error.as_ref().map(|e| e.code),
        Some(TurnFailureCode::Disconnected)
    );
    assert_eq!(
        coord.get_session(&sess.session_id).unwrap().unwrap().status,
        SessionStatus::Disconnected
    );
    // Subsequent events for the disconnected session are no longer routed.
    let after = coord
        .event_router()
        .dispatch(AgentEventEnvelope {
            seq: 2,
            session_id: sess.session_id.clone(),
            runtime_id: "alpha".into(),
            origin: agent_origin("alpha"),
            turn_id: None,
            ts_ms: 1_001,
            event: AgentEvent::MessageDelta {
                role: MessageRole::Assistant,
                delta: "stale".into(),
                item_id: None,
            },
        })
        .await
        .unwrap();
    assert!(!after, "router must unbind session on disconnect");

    // 2. Disabling `alpha` while an enabled `[agents.my-alpha]` profile and `default_agent`
    //    reference it must still unregister `alpha` cleanly and keep sibling `beta` intact.
    let cfg = AgentsConfigSet::from_root_value(&json!({
        "plugins": {
            "agents": { "default_agent": "my-alpha" },
            "alpha": { "enabled": true },
            "beta": { "enabled": true }
        },
        "agents": {
            "my-alpha": { "runtime": "alpha" },
            "my-beta": { "runtime": "beta" }
        }
    }))
    .unwrap();
    coord.apply_config(cfg).unwrap();
    let disable_warns = coord
        .sync_rpc_runtimes(&["beta".into()], Arc::clone(&caller))
        .await;
    assert!(
        coord.registry().runtime("alpha").is_none(),
        "disabled runtime 'alpha' must be unregistered even with dependent profile/default_agent"
    );
    assert!(coord.registry().profile("my-alpha").is_none());
    assert!(coord.registry().profile("my-beta").is_some());
    assert!(coord.registry().coordinator_config().default_agent.is_none());
    assert!(!disable_warns.is_empty(), "expected deferral warnings");

    // 3. `config/reload` defers `default_agent` naming a disabled auto-registered preset while
    //    still rejecting unknown agent IDs fail-closed.
    let disabled_cfg = AgentsConfigSet::from_root_value(&json!({
        "plugins": {
            "alpha": { "enabled": false },
            "beta": { "enabled": true }
        }
    }))
    .unwrap();
    coord.apply_config(disabled_cfg).unwrap();
    let (cli_io, srv_io) = tokio::io::duplex(32 * 1024);
    let (srv_r, srv_w) = tokio::io::split(srv_io);
    let (cli_r, mut cli_w) = tokio::io::split(cli_io);
    let mut lines = BufReader::new(cli_r).lines();
    let builder = plugin_builder_with(Arc::clone(&coord));
    let srv = tokio::spawn(async move { builder.serve_io(srv_r, srv_w).await });
    for (id, method, params, expect_ok) in [
        (1, METHOD_PLUGIN_HELLO, json!({ "rpc_version": 1 }), true),
        (
            2,
            METHOD_CONFIG_RELOAD,
            json!({ "config": { "default_agent": "alpha", "max_spawn_depth": 3 } }),
            true,
        ),
        (
            3,
            METHOD_CONFIG_RELOAD,
            json!({ "config": { "default_agent": "does-not-exist" } }),
            false,
        ),
    ] {
        let line = format!(
            "{}\n",
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
        );
        cli_w.write_all(line.as_bytes()).await.unwrap();
        cli_w.flush().await.unwrap();
        let resp: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        if expect_ok {
            assert!(resp.get("result").is_some(), "id={id} failed: {resp}");
        } else {
            assert!(resp.get("error").is_some(), "id={id} should fail closed: {resp}");
        }
    }
    assert!(coord.registry().coordinator_config().default_agent.is_none());
    assert_eq!(coord.registry().coordinator_config().max_spawn_depth, 3);
    drop(cli_w);
    drop(lines);
    srv.await.unwrap().unwrap();
}

// ---------------------------------------------------------------------------
// Regression tests: atomic WaitingInteraction visibility & concurrency races
// ---------------------------------------------------------------------------

type CommitHookFn = Arc<
    dyn Fn(
            &impromptu_store::MemoryBackend,
            &[Precondition],
            &[CommitOp],
        ) -> Option<Result<impromptu_store::CommitResult, impromptu_store::CommitError>>
        + Send
        + Sync,
>;
type PostCommitHookFn =
    Arc<dyn Fn(&impromptu_store::MemoryBackend, &[CommitOp]) + Send + Sync>;
type ReadHookFn = Arc<
    dyn Fn(&impromptu_store::StoreRead) -> Option<Result<impromptu_store::StoreReadResult, String>>
        + Send
        + Sync,
>;

struct InterceptingBackend {
    inner: Arc<impromptu_store::MemoryBackend>,
    before_commit: Mutex<Option<CommitHookFn>>,
    after_commit: Mutex<Option<PostCommitHookFn>>,
    before_read: Mutex<Option<ReadHookFn>>,
    commit_count: AtomicU64,
}

impl InterceptingBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(impromptu_store::MemoryBackend::new()),
            before_commit: Mutex::new(None),
            after_commit: Mutex::new(None),
            before_read: Mutex::new(None),
            commit_count: AtomicU64::new(0),
        })
    }

    fn set_before_commit(&self, hook: Option<CommitHookFn>) {
        *self.before_commit.lock().unwrap() = hook;
    }

    fn set_after_commit(&self, hook: Option<PostCommitHookFn>) {
        *self.after_commit.lock().unwrap() = hook;
    }

    fn set_before_read(&self, hook: Option<ReadHookFn>) {
        *self.before_read.lock().unwrap() = hook;
    }

    fn commit_count(&self) -> u64 {
        self.commit_count.load(Ordering::SeqCst)
    }

    fn run_commit(
        &self,
        pre: &[Precondition],
        ops: &[CommitOp],
        do_inner: impl FnOnce() -> Result<impromptu_store::CommitResult, impromptu_store::CommitError>,
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.commit_count.fetch_add(1, Ordering::SeqCst);
        let before = self.before_commit.lock().unwrap().clone();
        if let Some(hook) = before {
            if let Some(res) = hook(&self.inner, pre, ops) {
                return res;
            }
        }
        let res = do_inner()?;
        let after = self.after_commit.lock().unwrap().clone();
        if let Some(hook) = after {
            hook(&self.inner, ops);
        }
        Ok(res)
    }
}

impl impromptu_store::StoreBackend for InterceptingBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.run_commit(preconditions, ops, || self.inner.commit(preconditions, ops))
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &impromptu_store::CommitMeta,
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.run_commit(preconditions, ops, || {
            self.inner
                .commit_with_meta(caller, preconditions, ops, meta)
        })
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.run_commit(preconditions, ops, || {
            self.inner
                .commit_as_caller(caller, preconditions, ops, delegated_tags)
        })
    }

    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        let before = self.before_read.lock().unwrap().clone();
        if let Some(hook) = before {
            if let Some(res) = hook(&req) {
                return res;
            }
        }
        self.inner.read(req)
    }

    fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[impromptu_store::Handle]>,
        filter: &impromptu_store::WatchFilter,
    ) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_filtered(handles, filter)
    }
}

fn ops_put_inbox(ops: &[CommitOp]) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            CommitOp::PutNode { id: Some(id), .. } if id.starts_with("inbox-")
        )
    })
}

fn ops_put_session(ops: &[CommitOp], sid: &str) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            CommitOp::PutNode { id: Some(id), .. } if id == sid
        )
    })
}

fn read_session_status_from_backend(
    backend: &impromptu_store::MemoryBackend,
    sid: &str,
) -> Option<SessionStatus> {
    use impromptu_core::state::{StoreBackend, StoreRead, StoreReadResult, TypedNode};
    let StoreReadResult::Node(Some(node)) = backend
        .read(StoreRead::Node {
            id: sid.to_string(),
        })
        .ok()?
    else {
        return None;
    };
    let rec = impromptu_agents::AgentSessionRecord::from_node(&node).ok()?;
    Some(rec.status)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_interaction_publishes_waiting_interaction_before_exposing_pending() {
    let backend = InterceptingBackend::new();
    let store = Arc::new(Store::from_backend(backend.clone()));
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let coord = AgentCoordinator::new(store.clone(), Caller::agent("agents").unwrap()).unwrap();
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();

    let sess = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-ec1"))
        .await
        .unwrap();
    let sid = sess.session_id.clone();

    let status_at_inbox_commit = Arc::new(Mutex::new(None::<SessionStatus>));
    let inbox_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (sid_b, inbox_seen_b) = (sid.clone(), inbox_seen.clone());
    // Delay any standalone `agent_session` PutNode occurring after the inbox node commit so a
    // non-atomic post-`open` update deterministically exposes `Running` to `pending_for_session`.
    backend.set_before_commit(Some(Arc::new(move |_inner, _pre, ops| {
        if inbox_seen_b.load(Ordering::SeqCst) && ops_put_session(ops, &sid_b) && !ops_put_inbox(ops)
        {
            std::thread::sleep(Duration::from_millis(120));
        }
        None
    })));
    let (sid_a, status_a, inbox_seen_a) = (
        sid.clone(),
        status_at_inbox_commit.clone(),
        inbox_seen.clone(),
    );
    backend.set_after_commit(Some(Arc::new(move |inner, ops| {
        if ops_put_inbox(ops) {
            *status_a.lock().unwrap() = read_session_status_from_backend(inner, &sid_a);
            inbox_seen_a.store(true, Ordering::SeqCst);
        }
    })));

    rt.plan_turn(
        "t-ec1",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-ec1".into(),
                title: "Approve action".into(),
                timeout_ms: Some(30_000),
                payload: InteractionPayload::Permission {
                    tool_name: "deploy".into(),
                    door: DoorClass::OneWay,
                    scope: None,
                    input_preview: json!({}),
                    reason: None,
                },
            },
        },
    );
    let handle = coord
        .start_turn(&sid, TurnInput::new("t-ec1", "go"))
        .await
        .unwrap();

    let pending = wait_until_pending(&coord, &sid).await;
    assert_eq!(pending.interaction_id, "ix-ec1");
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction,
        "session must already be WaitingInteraction when pending_for_session first returns non-empty"
    );
    assert_eq!(
        *status_at_inbox_commit.lock().unwrap(),
        Some(SessionStatus::WaitingInteraction),
        "agent_session must already be WaitingInteraction at the instant inbox node commits"
    );

    backend.set_before_commit(None);
    backend.set_after_commit(None);
    coord
        .cancel_turn(&sid, CancelReason::UserRequested)
        .await
        .unwrap();
    let _ = handle.wait().await;
}

fn make_perm_request(iid: &str, title: &str) -> InteractionRequest {
    InteractionRequest {
        interaction_id: iid.into(),
        title: title.into(),
        timeout_ms: Some(30_000),
        payload: InteractionPayload::Permission {
            tool_name: "deploy".into(),
            door: DoorClass::OneWay,
            scope: None,
            input_preview: json!({}),
            reason: None,
        },
    }
}

fn make_ix_ctx(sid: &str, turn_id: Option<&str>) -> InteractionContext {
    InteractionContext {
        session_id: sid.into(),
        agent_id: "alpha".into(),
        runtime_id: "alpha".into(),
        turn_id: turn_id.map(str::to_string),
    }
}

fn mutate_session_in_backend(
    inner: &impromptu_store::MemoryBackend,
    sid: &str,
    mutate: impl FnOnce(&mut impromptu_agents::AgentSessionRecord),
) {
    use impromptu_core::state::{StoreBackend, StoreRead, StoreReadResult, TypedNode};
    let StoreReadResult::Node(Some(node)) = inner
        .read(StoreRead::Node {
            id: sid.to_string(),
        })
        .unwrap()
    else {
        panic!("missing agent_session '{sid}'");
    };
    let mut rec = impromptu_agents::AgentSessionRecord::from_node(&node).unwrap();
    mutate(&mut rec);
    let mut tags = vec![impromptu_agents::NODE_KIND_AGENT_SESSION.to_string()];
    tags.extend(rec.extra_tags());
    inner
        .commit_as_caller(
            "agent:agents",
            &[Precondition::NodeVersion {
                id: sid.to_string(),
                expected: node.version,
            }],
            &[CommitOp::PutNode {
                id: Some(sid.to_string()),
                tags,
                owner: node.owner,
                body: rec.to_body().unwrap(),
            }],
            &[],
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbox_open_validation_duplicate_and_commit_error_leave_clean_state() {
    let backend = InterceptingBackend::new();
    let store = Arc::new(Store::from_backend(backend.clone()));
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let coord = AgentCoordinator::new(store.clone(), Caller::agent("agents").unwrap()).unwrap();
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();

    let sess = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-ec2"))
        .await
        .unwrap();
    let sid = sess.session_id.clone();
    rt.plan_turn(
        "t-ec2",
        TurnBehavior::AwaitSteerThenComplete {
            reply_prefix: "ok".into(),
        },
    );
    let turn = coord
        .start_turn(&sid, TurnInput::new("t-ec2", "run"))
        .await
        .unwrap();
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );

    let broker = coord.inbox_broker();

    // 1. Invalid inputs (empty interaction_id, empty title, empty questions) fail cleanly.
    assert!(broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            make_perm_request("   ", "Approve"),
            CancellationToken::new(),
        )
        .is_err());
    assert!(broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            make_perm_request("ix-empty-title", "  "),
            CancellationToken::new(),
        )
        .is_err());
    assert!(broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            InteractionRequest {
                interaction_id: "ix-empty-q".into(),
                title: "Ask".into(),
                timeout_ms: Some(5_000),
                payload: InteractionPayload::Question { questions: vec![] },
            },
            CancellationToken::new(),
        )
        .is_err());
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );
    assert!(!broker.has_active_for_session(&sid));
    assert_eq!(broker.pending_count(), 0);

    // 2. Injected commit_as error leaves Running session as Running with 0 leaked state.
    backend.set_before_commit(Some(Arc::new(|_inner, _pre, ops| {
        if ops_put_inbox(ops) {
            return Some(Err(impromptu_store::CommitError::Backend(
                "injected commit error".into(),
            )));
        }
        None
    })));
    assert!(broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            make_perm_request("ix-commit-err", "Fail commit"),
            CancellationToken::new(),
        )
        .is_err());
    backend.set_before_commit(None);
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );
    assert!(!broker.has_active_for_session(&sid));
    assert_eq!(broker.pending_count(), 0);
    assert!(store
        .node_get(&format!("inbox-{sid}-ix-commit-err"))
        .unwrap()
        .is_none());

    // 3. Pre-existing inbox-{sid}-{iid} node fails immediately (1 commit, no 8x CAS retry spin).
    let pre_id = format!("inbox-{sid}-ix-preexisting");
    store
        .commit_as(
            &Caller::agent("agents").unwrap(),
            &[Precondition::NodeVersion {
                id: pre_id.clone(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(pre_id.clone()),
                owner: "agent:agents".into(),
                tags: vec!["inbox".into(), "status:pending".into()],
                body: json!({ "status": "pending" }),
            }],
        )
        .unwrap();
    let commits_before = backend.commit_count();
    assert!(broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            make_perm_request("ix-preexisting", "Already exists"),
            CancellationToken::new(),
        )
        .is_err());
    assert_eq!(
        backend.commit_count() - commits_before,
        1,
        "pre-existing inbox node must fail without spinning CAS retries"
    );
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );
    assert!(!broker.has_active_for_session(&sid));
    assert_eq!(broker.pending_count(), 0);

    // 4. Open a valid interaction; duplicate pending iid and injected commit error leave it intact.
    let live = broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            make_perm_request("ix-live", "Approve live"),
            CancellationToken::new(),
        )
        .unwrap();
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction
    );
    assert!(broker.has_active_for_session(&sid));
    assert_eq!(broker.pending_count(), 1);

    assert!(broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            make_perm_request("ix-live", "Duplicate"),
            CancellationToken::new(),
        )
        .is_err());
    backend.set_before_commit(Some(Arc::new(|_inner, _pre, ops| {
        if ops_put_inbox(ops) {
            return Some(Err(impromptu_store::CommitError::Backend(
                "injected secondary error".into(),
            )));
        }
        None
    })));
    assert!(broker
        .open(
            make_ix_ctx(&sid, Some("t-ec2")),
            make_perm_request("ix-live-err", "Fail second"),
            CancellationToken::new(),
        )
        .is_err());
    backend.set_before_commit(None);
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction
    );
    assert_eq!(broker.pending_count(), 1);

    // Resolve live interaction, then confirm a later interaction via on_interaction opens & resolves.
    broker
        .resolve("ix-live", InteractionDecision::allow_once("ix-live"))
        .unwrap();
    assert_eq!(live.wait().await.verdict, InteractionVerdict::AllowOnce);
    assert!(!broker.has_active_for_session(&sid));
    assert_eq!(broker.pending_count(), 0);

    coord
        .cancel_turn(&sid, CancelReason::UserRequested)
        .await
        .unwrap();
    let _ = turn.wait().await;

    let rsid = sess.runtime_session_id.clone().unwrap();
    rt.plan_turn(
        "t-ec2-recovery",
        TurnBehavior::HoldInteraction {
            interaction: make_perm_request("ix-recovery", "Recovery check"),
        },
    );
    let rec_turn = coord
        .start_turn(&sid, TurnInput::new("t-ec2-recovery", "recover"))
        .await
        .unwrap();
    let p = wait_until_pending(&coord, &sid).await;
    assert_eq!(p.interaction_id, "ix-recovery");
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction
    );
    let dec_before = rt.decisions(&rsid).len();
    coord
        .resolve_interaction("ix-recovery", InteractionDecision::allow_once("ix-recovery"))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while rt.decisions(&rsid).len() <= dec_before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );
    rt.sink_for(&rsid)
        .emit(
            Some("t-ec2-recovery"),
            AgentEvent::TurnCompleted {
                turn_id: "t-ec2-recovery".into(),
                status: TurnCompletionStatus::Completed,
                message: Some("recovered".into()),
                stop_reason: Some("end_turn".into()),
                error: None,
                usage: None,
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let out = rec_turn.wait().await.unwrap();
    assert_eq!(out.status, TurnCompletionStatus::Completed);
    assert!(!broker.has_active_for_session(&sid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbox_concurrent_open_resolve_and_session_cas_races() {
    let backend = InterceptingBackend::new();
    let store = Arc::new(Store::from_backend(backend.clone()));
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let coord = AgentCoordinator::new(store.clone(), Caller::agent("agents").unwrap()).unwrap();
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();

    let sess = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-ec3"))
        .await
        .unwrap();
    let sid = sess.session_id.clone();
    let rsid = sess.runtime_session_id.clone().unwrap();

    // (a) Benign concurrent agent_session write during open retries CAS and succeeds.
    rt.plan_turn(
        "t-cas",
        TurnBehavior::AwaitSteerThenComplete {
            reply_prefix: "ok".into(),
        },
    );
    let t_cas = coord
        .start_turn(&sid, TurnInput::new("t-cas", "start"))
        .await
        .unwrap();
    let collided = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (sid_c, collided_c) = (sid.clone(), collided.clone());
    backend.set_before_commit(Some(Arc::new(move |inner, _pre, ops| {
        if ops_put_inbox(ops) && !collided_c.swap(true, Ordering::SeqCst) {
            mutate_session_in_backend(inner, &sid_c, |r| {
                r.last_tape_seq += 42;
            });
        }
        None
    })));
    let cas_pending = coord
        .inbox_broker()
        .open(
            make_ix_ctx(&sid, Some("t-cas")),
            make_perm_request("ix-cas-retry", "Retry CAS"),
            CancellationToken::new(),
        )
        .unwrap();
    backend.set_before_commit(None);
    assert!(collided.load(Ordering::SeqCst));
    let after_cas = coord.get_session(&sid).unwrap().unwrap();
    assert_eq!(after_cas.status, SessionStatus::WaitingInteraction);
    assert!(after_cas.last_tape_seq >= 42);
    coord
        .resolve_interaction(
            "ix-cas-retry",
            InteractionDecision::allow_once("ix-cas-retry"),
        )
        .unwrap();
    assert_eq!(
        cas_pending.wait().await.verdict,
        InteractionVerdict::AllowOnce
    );
    coord
        .cancel_turn(&sid, CancelReason::UserRequested)
        .await
        .unwrap();
    let _ = t_cas.wait().await;

    // (b) Concurrent transition to Interrupted/Failed/Ready during open is never overwritten.
    for (idx, target_status) in [
        SessionStatus::Interrupted,
        SessionStatus::Failed,
        SessionStatus::Ready,
    ]
    .into_iter()
    .enumerate()
    {
        mutate_session_in_backend(&backend.inner, &sid, |r| {
            r.status = SessionStatus::Running;
        });
        let collided = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sid_t, collided_t) = (sid.clone(), collided.clone());
        backend.set_before_commit(Some(Arc::new(move |inner, _pre, ops| {
            if ops_put_inbox(ops) && !collided_t.swap(true, Ordering::SeqCst) {
                mutate_session_in_backend(inner, &sid_t, |r| {
                    r.status = target_status;
                });
            }
            None
        })));
        let iid = format!("ix-term-{idx}");
        let p = coord
            .inbox_broker()
            .open(
                make_ix_ctx(&sid, None),
                make_perm_request(&iid, "Race terminal"),
                CancellationToken::new(),
            )
            .unwrap();
        backend.set_before_commit(None);
        assert!(collided.load(Ordering::SeqCst));
        assert_eq!(
            coord.get_session(&sid).unwrap().unwrap().status,
            target_status,
            "open must never overwrite {target_status:?} back to WaitingInteraction"
        );
        coord
            .resolve_interaction(&iid, InteractionDecision::deny(&iid, "cleanup"))
            .unwrap();
        let _ = p.wait().await;
    }

    // (c1) Concurrent ix1 resolve while ix2 is in-flight `opening` (before pending.insert):
    //      ix1's restore sees has_active_for_session == true and preserves WaitingInteraction.
    mutate_session_in_backend(&backend.inner, &sid, |r| {
        r.status = SessionStatus::Ready;
        r.active_turn_id = None;
    });
    rt.plan_turn(
        "t-open-race",
        TurnBehavior::AwaitSteerThenComplete {
            reply_prefix: "ok".into(),
        },
    );
    let t_race = coord
        .start_turn(&sid, TurnInput::new("t-open-race", "race"))
        .await
        .unwrap();
    rt.sink_for(&rsid)
        .emit(
            Some("t-open-race"),
            AgentEvent::InteractionRequested {
                request: make_perm_request("ix-race-1", "First interaction"),
            },
        )
        .await
        .unwrap();
    let p1 = wait_until_pending(&coord, &sid).await;
    assert_eq!(p1.interaction_id, "ix-race-1");
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction
    );

    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let entered_tx = Mutex::new(Some(entered_tx));
    let release_rx = Mutex::new(Some(release_rx));
    let ix2_thread_id = Arc::new(Mutex::new(None::<std::thread::ThreadId>));
    let (sid_r, ix2_tid_hook) = (sid.clone(), ix2_thread_id.clone());
    backend.set_before_read(Some(Arc::new(move |req| {
        if matches!(req, impromptu_store::StoreRead::Node { id } if id == &sid_r)
            && *ix2_tid_hook.lock().unwrap() == Some(std::thread::current().id())
        {
            if let Some(tx) = entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(5));
            }
        }
        None
    })));

    let broker_c = coord.inbox_broker().clone();
    let (sid_ix2, ix2_tid_set) = (sid.clone(), ix2_thread_id.clone());
    let ix2_thread = std::thread::spawn(move || {
        *ix2_tid_set.lock().unwrap() = Some(std::thread::current().id());
        broker_c
            .open(
                make_ix_ctx(&sid_ix2, Some("t-open-race")),
                make_perm_request("ix-race-2", "Second interaction"),
                CancellationToken::new(),
            )
            .unwrap()
    });
    // Wait until ix2 has incremented `opening` and reached `node_get(sid)` (not yet in `pending`).
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(coord.inbox_broker().pending_for_session(&sid).len(), 1);
    assert!(coord.inbox_broker().has_active_for_session(&sid));

    let dec_before = rt.decisions(&rsid).len();
    coord
        .resolve_interaction("ix-race-1", InteractionDecision::allow_once("ix-race-1"))
        .unwrap();
    // Wait until ix1's waiter task has completed restore_running_if_idle and replied to runtime.
    tokio::time::timeout(Duration::from_secs(2), async {
        while rt.decisions(&rsid).len() <= dec_before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction,
        "ix1 resolve during ix2 opening must not clobber WaitingInteraction"
    );

    release_tx.send(()).unwrap();
    let p2 = ix2_thread.join().unwrap();
    backend.set_before_read(None);
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction
    );
    coord
        .resolve_interaction("ix-race-2", InteractionDecision::allow_once("ix-race-2"))
        .unwrap();
    assert_eq!(p2.wait().await.verdict, InteractionVerdict::AllowOnce);

    // (c2) Restore reads agent_session BEFORE ix3 opens, then ix3 bumps version before restore commits:
    //      restore hits CAS conflict, retries, sees ix3 active, and preserves WaitingInteraction.
    rt.sink_for(&rsid)
        .emit(
            Some("t-open-race"),
            AgentEvent::InteractionRequested {
                request: make_perm_request("ix-cas-r1", "First CAS race"),
            },
        )
        .await
        .unwrap();
    let _ = wait_until_pending(&coord, &sid).await;
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction
    );
    let cas_bumped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ix3_opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ix3_holder: Arc<Mutex<Option<impromptu_agents::PendingInteraction>>> =
        Arc::new(Mutex::new(None));
    let (sid_bc, cas_bumped_bc, ix3_opened_bc, ix3_holder_bc, broker_bc) = (
        sid.clone(),
        cas_bumped.clone(),
        ix3_opened.clone(),
        ix3_holder.clone(),
        coord.inbox_broker().clone(),
    );
    // Notify once the off-thread `broker.open()` has entered `OpeningGuard` (i.e. `opening`
    // contains `ix-cas-r2` so `has_active_for_session` is already `true`) AND before it attempts
    // `Store::commit` (which waits on `StoreHooks::commit_gate`). Waiting on `ix3_opening_rx`
    // instead of full `open()` completion guarantees zero deadlock even while the caller holds
    // `commit_gate`, while ensuring `has_active_for_session` sees `ix3` before any CAS-retry
    // `restore_running_if_idle` evaluates its predicate.
    let (ix3_opening_tx, ix3_opening_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let ix3_opening_tx_br = Mutex::new(Some(ix3_opening_tx));
    let ix3_opening_rx_bc = Mutex::new(Some(ix3_opening_rx));
    let ix3_open_thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> =
        Arc::new(Mutex::new(None));
    let ix3_thread_id: Arc<Mutex<Option<std::thread::ThreadId>>> = Arc::new(Mutex::new(None));
    let (ix3_open_thread_bc, ix3_tid_spawn) = (ix3_open_thread.clone(), ix3_thread_id.clone());
    let (sid_br, ix3_tid_br) = (sid.clone(), ix3_thread_id.clone());
    backend.set_before_read(Some(Arc::new(move |req| {
        if matches!(req, impromptu_store::StoreRead::Node { id } if id == &sid_br)
            && *ix3_tid_br.lock().unwrap() == Some(std::thread::current().id())
        {
            if let Some(tx) = ix3_opening_tx_br.lock().unwrap().take() {
                let _ = tx.send(());
            }
        }
        None
    })));
    backend.set_before_commit(Some(Arc::new(move |inner, _pre, ops| {
        if ops_put_session(ops, &sid_bc)
            && !ops_put_inbox(ops)
            && ops.iter().any(|op| {
                matches!(
                    op,
                    CommitOp::PutNode { body, .. } if body["status"] == "running"
                )
            })
            && !cas_bumped_bc.swap(true, Ordering::SeqCst)
        {
            // Simulate concurrent ix3 bumping agent_session while keeping WaitingInteraction,
            // then spawn the real ix3 open off-thread and wait until it has entered `opening`
            // (registered at `node_get(sid)` before `Store::commit`) so no `Store::commit` ever
            // runs recursively inside `store.commit.before` or deadlocks on `commit_gate`, yet
            // every subsequent `has_active_for_session` check sees ix3 active immediately.
            mutate_session_in_backend(inner, &sid_bc, |r| {
                r.status = SessionStatus::WaitingInteraction;
                r.updated_at_ms += 1;
            });
            if !ix3_opened_bc.swap(true, Ordering::SeqCst) {
                let (broker, sid_open, holder, tid_slot) = (
                    broker_bc.clone(),
                    sid_bc.clone(),
                    ix3_holder_bc.clone(),
                    ix3_tid_spawn.clone(),
                );
                let handle = std::thread::spawn(move || {
                    *tid_slot.lock().unwrap() = Some(std::thread::current().id());
                    let p3 = broker
                        .open(
                            make_ix_ctx(&sid_open, Some("t-open-race")),
                            make_perm_request("ix-cas-r2", "Second CAS race"),
                            CancellationToken::new(),
                        )
                        .unwrap();
                    *holder.lock().unwrap() = Some(p3);
                });
                *ix3_open_thread_bc.lock().unwrap() = Some(handle);
                if let Some(rx) = ix3_opening_rx_bc.lock().unwrap().take() {
                    rx.recv_timeout(Duration::from_secs(5))
                        .expect("off-thread ix3 must register in opening before CAS retry");
                }
            }
        }
        None
    })));

    let dec_before = rt.decisions(&rsid).len();
    coord
        .resolve_interaction("ix-cas-r1", InteractionDecision::allow_once("ix-cas-r1"))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while rt.decisions(&rsid).len() <= dec_before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    backend.set_before_commit(None);
    backend.set_before_read(None);
    if let Some(handle) = ix3_open_thread.lock().unwrap().take() {
        handle.join().unwrap();
    }
    assert!(cas_bumped.load(Ordering::SeqCst));
    assert!(ix3_opened.load(Ordering::SeqCst));
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction,
        "CAS-retried restore must re-check active interactions and keep WaitingInteraction"
    );
    let p3 = ix3_holder.lock().unwrap().take().unwrap();
    coord
        .resolve_interaction("ix-cas-r2", InteractionDecision::allow_once("ix-cas-r2"))
        .unwrap();
    let _ = p3.wait().await;

    // Emit a fresh interaction via runtime and verify resolving it restores Running.
    rt.sink_for(&rsid)
        .emit(
            Some("t-open-race"),
            AgentEvent::InteractionRequested {
                request: make_perm_request("ix-final-restore", "Final restore"),
            },
        )
        .await
        .unwrap();
    let _ = wait_until_pending(&coord, &sid).await;
    let dec_before = rt.decisions(&rsid).len();
    coord
        .resolve_interaction(
            "ix-final-restore",
            InteractionDecision::allow_once("ix-final-restore"),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while rt.decisions(&rsid).len() <= dec_before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );

    // (d) Restore after resolve never overwrites a different active_turn back to Running.
    rt.sink_for(&rsid)
        .emit(
            Some("t-open-race"),
            AgentEvent::InteractionRequested {
                request: make_perm_request("ix-stale-turn", "Stale turn check"),
            },
        )
        .await
        .unwrap();
    let _ = wait_until_pending(&coord, &sid).await;
    let (stale_entered_tx, stale_entered_rx) = std::sync::mpsc::channel::<()>();
    let (stale_release_tx, stale_release_rx) = std::sync::mpsc::channel::<()>();
    let stale_entered_tx = Mutex::new(Some(stale_entered_tx));
    let stale_release_rx = Mutex::new(Some(stale_release_rx));
    let test_tid = std::thread::current().id();
    let sid_st = sid.clone();
    backend.set_before_read(Some(Arc::new(move |req| {
        if matches!(req, impromptu_store::StoreRead::Node { id } if id == &sid_st)
            && std::thread::current().id() != test_tid
        {
            if let Some(tx) = stale_entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = stale_release_rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(5));
            }
        }
        None
    })));
    let dec_before = rt.decisions(&rsid).len();
    coord
        .resolve_interaction(
            "ix-stale-turn",
            InteractionDecision::allow_once("ix-stale-turn"),
        )
        .unwrap();
    stale_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // Advance session to a newer turn in WaitingInteraction before releasing the stale waiter.
    backend.set_before_read(None);
    coord
        .cancel_turn(&sid, CancelReason::UserRequested)
        .await
        .unwrap();
    let _ = t_race.wait().await;
    rt.plan_turn(
        "t-new-turn",
        TurnBehavior::AwaitSteerThenComplete {
            reply_prefix: "new".into(),
        },
    );
    let t_new = coord
        .start_turn(&sid, TurnInput::new("t-new-turn", "new"))
        .await
        .unwrap();
    mutate_session_in_backend(&backend.inner, &sid, |r| {
        r.status = SessionStatus::WaitingInteraction;
    });
    stale_release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while rt.decisions(&rsid).len() <= dec_before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction,
        "stale turn waiter must never overwrite a newer active_turn back to Running"
    );

    // (e) Restore after resolve never overwrites Interrupted/Failed/Ready back to Running.
    for (idx, term_status) in [
        SessionStatus::Interrupted,
        SessionStatus::Failed,
        SessionStatus::Ready,
    ]
    .into_iter()
    .enumerate()
    {
        mutate_session_in_backend(&backend.inner, &sid, |r| {
            r.status = SessionStatus::Running;
        });
        let iid = format!("ix-restore-term-{idx}");
        rt.sink_for(&rsid)
            .emit(
                Some("t-new-turn"),
                AgentEvent::InteractionRequested {
                    request: make_perm_request(&iid, "Restore terminal guard"),
                },
            )
            .await
            .unwrap();
        let _ = wait_until_pending(&coord, &sid).await;
        assert_eq!(
            coord.get_session(&sid).unwrap().unwrap().status,
            SessionStatus::WaitingInteraction
        );
        mutate_session_in_backend(&backend.inner, &sid, |r| {
            r.status = term_status;
        });
        let dec_before = rt.decisions(&rsid).len();
        coord
            .resolve_interaction(&iid, InteractionDecision::allow_once(&iid))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while rt.decisions(&rsid).len() <= dec_before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            coord.get_session(&sid).unwrap().unwrap().status,
            term_status,
            "restore after resolve must never overwrite {term_status:?} back to Running"
        );
    }

    coord
        .cancel_turn(&sid, CancelReason::UserRequested)
        .await
        .unwrap();
    let _ = t_new.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_inbox_broker_open_missing_non_session_and_read_error() {
    let backend = InterceptingBackend::new();
    let store = Arc::new(Store::from_backend(backend.clone()));
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let caller = Caller::agent("agents").unwrap();
    let broker = impromptu_agents::InboxBroker::new(store.clone(), caller.clone(), 5_000);

    // 1. Absent session_id node succeeds unchanged without creating an agent_session node.
    let p_missing = broker
        .open(
            make_ix_ctx("asess-missing", None),
            make_perm_request("ix-missing", "Missing session"),
            CancellationToken::new(),
        )
        .unwrap();
    assert!(store.node_get("asess-missing").unwrap().is_none());
    assert!(store
        .node_get("inbox-asess-missing-ix-missing")
        .unwrap()
        .is_some());
    assert_eq!(broker.pending_for_session("asess-missing").len(), 1);
    broker
        .resolve("ix-missing", InteractionDecision::allow_once("ix-missing"))
        .unwrap();
    assert_eq!(
        p_missing.wait().await.verdict,
        InteractionVerdict::AllowOnce
    );

    // 2. Non-agent_session node at session_id succeeds without modifying that node.
    store
        .commit_as(
            &caller,
            &[Precondition::NodeVersion {
                id: "note-not-session".into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some("note-not-session".into()),
                owner: caller.principal.clone(),
                tags: vec!["note".into()],
                body: json!({ "title": "plain note" }),
            }],
        )
        .unwrap();
    let note_before = store.node_get("note-not-session").unwrap().unwrap();
    let p_note = broker
        .open(
            make_ix_ctx("note-not-session", None),
            make_perm_request("ix-note", "Non-session target"),
            CancellationToken::new(),
        )
        .unwrap();
    let note_after = store.node_get("note-not-session").unwrap().unwrap();
    assert_eq!(note_after.version, note_before.version);
    assert_eq!(note_after.tags, note_before.tags);
    broker
        .resolve("ix-note", InteractionDecision::allow_once("ix-note"))
        .unwrap();
    assert_eq!(p_note.wait().await.verdict, InteractionVerdict::AllowOnce);

    // 3. Backend node_get Err propagates and leaves zero leaked opening/pending entries.
    backend.set_before_read(Some(Arc::new(|req| {
        if matches!(req, impromptu_store::StoreRead::Node { id } if id == "asess-read-err") {
            return Some(Err("injected backend read error".into()));
        }
        None
    })));
    let err = match broker.open(
        make_ix_ctx("asess-read-err", None),
        make_perm_request("ix-read-err", "Read fails"),
        CancellationToken::new(),
    ) {
        Ok(_) => panic!("expected backend read error to propagate"),
        Err(e) => e,
    };
    backend.set_before_read(None);
    assert!(err.contains("injected backend read error"), "{err}");
    assert!(!broker.has_active_for_session("asess-read-err"));
    assert_eq!(broker.pending_count(), 0);
    assert!(store
        .node_get("inbox-asess-read-err-ix-read-err")
        .unwrap()
        .is_none());
}

#[test]
fn core_agent_wire_single_type_parity() {
    use impromptu_agents::wire;
    use impromptu_core::agent::{model as core_model, models_wire as core_models, wire as core_wire};
    use std::any::TypeId;

    assert_eq!(
        TypeId::of::<core_model::TokenJob>(),
        TypeId::of::<core_models::TokenJob>()
    );
    assert_eq!(
        TypeId::of::<core_model::TokenJob>(),
        TypeId::of::<wire::TokenJob>()
    );
    assert_eq!(
        TypeId::of::<core_model::DoorClass>(),
        TypeId::of::<wire::DoorClass>()
    );
    assert_eq!(
        TypeId::of::<core_models::QuotaProfile>(),
        TypeId::of::<wire::QuotaProfile>()
    );
    assert_eq!(
        TypeId::of::<core_models::QuotaSnapshot>(),
        TypeId::of::<wire::QuotaSnapshot>()
    );
    assert_eq!(
        TypeId::of::<core_models::QuotaConstraint>(),
        TypeId::of::<wire::QuotaConstraint>()
    );
    assert_eq!(
        TypeId::of::<core_models::QuotaPoolKind>(),
        TypeId::of::<wire::QuotaPoolKind>()
    );
    assert_eq!(
        TypeId::of::<core_models::SharingScope>(),
        TypeId::of::<wire::SharingScope>()
    );
    assert_eq!(
        TypeId::of::<core_models::PoolHealthSignals>(),
        TypeId::of::<wire::PoolHealthSignals>()
    );
    assert_eq!(
        TypeId::of::<core_wire::AgentUsageReport>(),
        TypeId::of::<wire::AgentUsageReport>()
    );
    assert_eq!(
        TypeId::of::<core_wire::UsageProvenance>(),
        TypeId::of::<wire::UsageProvenance>()
    );
    assert_eq!(
        TypeId::of::<core_wire::AgentUsageEvent>(),
        TypeId::of::<wire::AgentUsageEvent>()
    );

    // Pure-Rust `{b:02x}` formatting preserves zero-padded lowercase 24-hex SHA-256 prefix.
    assert_eq!(
        wire::AgentUsageEvent::compute_id("dedup-1"),
        "uev-aa20c6c08d44eccd7e230108"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_turn_waits_for_in_flight_finish_pending_and_deferred_resolve_failure() {
    use std::sync::mpsc;

    let backend = InterceptingBackend::new();
    let store = Arc::new(Store::from_backend(backend.clone()));
    store
        .register_graph_schemas(register_agent_graph_schemas)
        .unwrap();
    let coord = AgentCoordinator::new(store.clone(), Caller::agent("agents").unwrap()).unwrap();
    let rt = Arc::new(MockAgentRuntime::full_caps("alpha"));
    coord.register_runtime(rt.clone()).unwrap();

    // Case 1: Pause `mark_terminal` on the inbox cancel commit with a short-lived timeout so
    // `PendingInteraction::wait` deterministically enters `finish_pending_async` (setting
    // `e.resolving = true` before `cancel_turn` runs `drain_session`), then invoke `cancel_turn`.
    // `cancel_turn` must not return until the in-flight `finish_pending_async` commits and removes
    // the entry (`pending_count() == 0` and persisted `status:expired` with zero `attention:*`).
    let sess_fp = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-cancel-fp-race"))
        .await
        .unwrap();
    let sid_fp = sess_fp.session_id.clone();
    rt.plan_turn(
        "t-cancel-fp-race",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-cancel-fp-race".into(),
                title: "Confirm deploy".into(),
                timeout_ms: Some(25),
                payload: InteractionPayload::Permission {
                    tool_name: "deploy_prod".into(),
                    door: DoorClass::OneWay,
                    scope: Some("prod".into()),
                    input_preview: json!({}),
                    reason: None,
                },
            },
        },
    );
    let (fp_entered_tx, fp_entered_rx) = mpsc::channel::<()>();
    let (fp_release_tx, fp_release_rx) = mpsc::channel::<()>();
    let fp_entered_tx = Mutex::new(Some(fp_entered_tx));
    let fp_release_rx = Mutex::new(fp_release_rx);
    let fp_inbox_id = format!("inbox-{sid_fp}-ix-cancel-fp-race");
    let target_fp_inbox_id = fp_inbox_id.clone();
    backend.set_before_commit(Some(Arc::new(move |_inner, _pre, ops| {
        let is_expire_commit = ops.iter().any(|op| {
            matches!(
                op,
                CommitOp::PutNode { id: Some(id), body, .. }
                    if id == &target_fp_inbox_id
                        && body.get("status").and_then(|v| v.as_str()) == Some("cancelled")
                        && body
                            .get("close_reason")
                            .and_then(|v| v.as_str())
                            .is_some_and(|r| r.starts_with("timed out after "))
            )
        });
        if is_expire_commit {
            if let Some(tx) = fp_entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
                let _ = fp_release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            }
        }
        None
    })));
    let handle_fp = coord
        .start_turn(&sid_fp, TurnInput::new("t-cancel-fp-race", "deploy"))
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || {
        fp_entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("finish_pending_async did not enter mark_terminal");
    })
    .await
    .unwrap();

    // `finish_pending_async` now holds `e.resolving = true` while paused inside `mark_terminal`.
    // Running `cancel_turn` now exercises the exact `drain_session` (`e.resolving == true` ->
    // `deferred_finish`) + `wait_for_session_drained` path.
    let coord_for_fp_cancel = coord.clone();
    let sid_fp_for_cancel = sid_fp.clone();
    let mut fp_cancel_task = tokio::spawn(async move {
        coord_for_fp_cancel
            .cancel_turn(&sid_fp_for_cancel, CancelReason::UserRequested)
            .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(60), &mut fp_cancel_task)
            .await
            .is_err(),
        "cancel_turn returned before in-flight finish_pending_async completed"
    );
    assert_eq!(coord.inbox_broker().pending_count(), 1);
    assert_eq!(
        store.node_get(&fp_inbox_id).unwrap().unwrap().body["status"],
        "pending"
    );

    fp_release_tx.send(()).unwrap();
    let after_fp_cancel = tokio::time::timeout(Duration::from_secs(3), fp_cancel_task)
        .await
        .expect("cancel_turn hung after releasing finish_pending_async")
        .unwrap()
        .unwrap();
    backend.set_before_commit(None);

    assert_eq!(after_fp_cancel.status, SessionStatus::Interrupted);
    assert_eq!(coord.inbox_broker().pending_count(), 0);
    let dismissed_fp = store.node_get(&fp_inbox_id).unwrap().unwrap();
    assert_eq!(dismissed_fp.body["status"], "cancelled");
    assert_eq!(dismissed_fp.body["decision_status"], "cancelled");
    assert!(dismissed_fp.body["close_reason"]
        .as_str()
        .is_some_and(|r| r.starts_with("timed out after ")));
    assert!(dismissed_fp.has_tag("status:cancelled"));
    assert!(!dismissed_fp.tags.iter().any(|t| t.starts_with("attention:")));
    assert_eq!(
        handle_fp.wait().await.unwrap().status,
        TurnCompletionStatus::Interrupted
    );

    // Case 2: Pause `mark_terminal` on the inbox cancel commit triggered by `cancel_turn` itself
    // (whether claimed by `finish_pending_async` via `t.cancel.cancel()` or by `drain_session`).
    // `cancel_turn` must not return until `pending_count() == 0` and `status:cancelled` is persisted.
    let sess = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-cancel-race"))
        .await
        .unwrap();
    let sid = sess.session_id.clone();
    rt.plan_turn(
        "t-cancel-race",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-cancel-race".into(),
                title: "Confirm deploy".into(),
                timeout_ms: Some(60_000),
                payload: InteractionPayload::Permission {
                    tool_name: "deploy_prod".into(),
                    door: DoorClass::OneWay,
                    scope: Some("prod".into()),
                    input_preview: json!({}),
                    reason: None,
                },
            },
        },
    );
    let handle = coord
        .start_turn(&sid, TurnInput::new("t-cancel-race", "deploy"))
        .await
        .unwrap();
    let pending = wait_until_pending(&coord, &sid).await;
    let inbox_id = pending.inbox_node_id.clone();

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let entered_tx = Mutex::new(Some(entered_tx));
    let release_rx = Mutex::new(release_rx);
    let target_inbox_id = inbox_id.clone();
    backend.set_before_commit(Some(Arc::new(move |_inner, _pre, ops| {
        let is_cancel_commit = ops.iter().any(|op| {
            matches!(
                op,
                CommitOp::PutNode { id: Some(id), body, .. }
                    if id == &target_inbox_id && body.get("status").and_then(|v| v.as_str()) == Some("cancelled")
            )
        });
        if is_cancel_commit {
            if let Some(tx) = entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            }
        }
        None
    })));

    let coord_for_cancel = coord.clone();
    let sid_for_cancel = sid.clone();
    let mut cancel_task = tokio::spawn(async move {
        coord_for_cancel
            .cancel_turn(&sid_for_cancel, CancelReason::UserRequested)
            .await
    });

    tokio::task::spawn_blocking(move || {
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("cancel mark_terminal commit did not start");
    })
    .await
    .unwrap();

    // While `mark_terminal` is paused, `cancel_turn` must still be waiting (must NOT return early
    // with `pending_count() == 1` and `status == "pending"`).
    assert!(
        tokio::time::timeout(Duration::from_millis(60), &mut cancel_task)
            .await
            .is_err(),
        "cancel_turn returned before in-flight mark_terminal completed"
    );
    assert_eq!(coord.inbox_broker().pending_count(), 1);
    assert_eq!(
        store.node_get(&inbox_id).unwrap().unwrap().body["status"],
        "pending"
    );

    release_tx.send(()).unwrap();
    let after_cancel = tokio::time::timeout(Duration::from_secs(3), cancel_task)
        .await
        .expect("cancel_turn hung after releasing mark_terminal")
        .unwrap()
        .unwrap();
    backend.set_before_commit(None);

    assert_eq!(after_cancel.status, SessionStatus::Interrupted);
    assert_eq!(coord.inbox_broker().pending_count(), 0);
    let dismissed = store.node_get(&inbox_id).unwrap().unwrap();
    assert_eq!(dismissed.body["status"], "cancelled");
    assert!(dismissed.has_tag("status:cancelled"));
    assert!(!dismissed.tags.iter().any(|t| t.starts_with("attention:")));
    assert_eq!(
        handle.wait().await.unwrap().status,
        TurnCompletionStatus::Interrupted
    );

    // Case 3: Concurrent `resolve_as` fails while `cancel_turn` runs -> `drain_session` attaches
    // `deferred_finish`, `resolve_as` executes the deferred cancel teardown, and `cancel_turn`
    // waits cleanly without deadlock and observes `pending_count() == 0` + `status:cancelled`.
    let sess2 = coord
        .create_session(CreateSessionRequest::new("alpha", "/tmp/ws-cancel-resolve-err"))
        .await
        .unwrap();
    let sid2 = sess2.session_id.clone();
    rt.plan_turn(
        "t-cancel-res-err",
        TurnBehavior::HoldInteraction {
            interaction: InteractionRequest {
                interaction_id: "ix-cancel-res-err".into(),
                title: "Approve edit".into(),
                timeout_ms: Some(60_000),
                payload: InteractionPayload::Permission {
                    tool_name: "edit_file".into(),
                    door: DoorClass::TwoWay,
                    scope: Some("src".into()),
                    input_preview: json!({}),
                    reason: None,
                },
            },
        },
    );
    let handle2 = coord
        .start_turn(&sid2, TurnInput::new("t-cancel-res-err", "edit"))
        .await
        .unwrap();
    let pending2 = wait_until_pending(&coord, &sid2).await;
    let inbox_id2 = pending2.inbox_node_id.clone();

    let (res_entered_tx, res_entered_rx) = mpsc::channel::<()>();
    let (res_release_tx, res_release_rx) = mpsc::channel::<()>();
    let res_entered_tx = Mutex::new(Some(res_entered_tx));
    let res_release_rx = Mutex::new(res_release_rx);
    let target_inbox_id2 = inbox_id2.clone();
    backend.set_before_commit(Some(Arc::new(move |_inner, _pre, ops| {
        let is_resolve_commit = ops.iter().any(|op| {
            matches!(
                op,
                CommitOp::PutNode { id: Some(id), body, .. }
                    if id == &target_inbox_id2 && body.get("status").and_then(|v| v.as_str()) == Some("responded")
            )
        });
        if is_resolve_commit {
            if let Some(tx) = res_entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
                let _ = res_release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            }
            return Some(Err(impromptu_core::state::CommitError::PermissionDenied(
                "unauthorized caller".into(),
            )));
        }
        None
    })));

    let broker_for_resolve = coord.inbox_broker().clone();
    let resolve_task = tokio::task::spawn_blocking(move || {
        broker_for_resolve.resolve_as(
            &Caller::agent("untrusted").unwrap(),
            "ix-cancel-res-err",
            InteractionDecision::allow_once("ix-cancel-res-err"),
        )
    });

    tokio::task::spawn_blocking(move || {
        res_entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("resolve_as did not enter mark_terminal");
    })
    .await
    .unwrap();

    let coord_for_cancel2 = coord.clone();
    let sid2_for_cancel = sid2.clone();
    let mut cancel_task2 = tokio::spawn(async move {
        coord_for_cancel2
            .cancel_turn(&sid2_for_cancel, CancelReason::UserRequested)
            .await
    });

    // `cancel_turn` must wait while the failing `resolve_as` still owns `resolving == true`.
    assert!(
        tokio::time::timeout(Duration::from_millis(60), &mut cancel_task2)
            .await
            .is_err(),
        "cancel_turn returned before failing resolve_as completed deferred_finish"
    );

    res_release_tx.send(()).unwrap();
    let resolve_err = tokio::time::timeout(Duration::from_secs(3), resolve_task)
        .await
        .expect("resolve_as hung")
        .unwrap()
        .expect_err("injected PermissionDenied must fail resolve_as");
    assert!(resolve_err.contains("unauthorized caller"), "{resolve_err}");

    let after_cancel2 = tokio::time::timeout(Duration::from_secs(3), cancel_task2)
        .await
        .expect("cancel_turn hung after resolve_as deferred_finish")
        .unwrap()
        .unwrap();
    backend.set_before_commit(None);

    assert_eq!(after_cancel2.status, SessionStatus::Interrupted);
    assert_eq!(coord.inbox_broker().pending_count(), 0);
    let dismissed2 = store.node_get(&inbox_id2).unwrap().unwrap();
    assert_eq!(dismissed2.body["status"], "cancelled");
    assert!(dismissed2.has_tag("status:cancelled"));
    assert!(!dismissed2.tags.iter().any(|t| t.starts_with("attention:")));
    assert_eq!(
        handle2.wait().await.unwrap().status,
        TurnCompletionStatus::Interrupted
    );
}
