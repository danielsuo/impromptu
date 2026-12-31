//! Standalone OOP `BridgeStoreBackend` + in-process `PluginStoreHost` parity tests for
//! `impromptu_agents` (`W5.1-agents`), covering:
//! 1. Full session/turn/tape/checkpoint/revert/usage/quota/dashboard/close lifecycle over
//!    `run_plugin_io_with_env` + `exec_store_bridge_rpc` (on both multi-thread and current-thread
//!    Tokio runtimes — zero `Handle::block_on` panics) and over the real `impromptu-agents`
//!    subprocess binary (`0` `impromptu_store` normal deps).
//! 2. Fail-closed `plugin.hello` capability gating (`graph.read`, `graph.write`, `events.emit`),
//!    `noop` `store_target` rejection, URI password redaction on invalid `StoreTarget`, and
//!    strict `human:<id>` caller preservation on `agents/interaction_resolve` (never downgraded to
//!    `agent:agents` over the Store bridge).
//! 3. `PendingInteraction::wait()` & `PendingInteraction::drop` over remote `BridgeStoreBackend`
//!    (`is_remote_rpc() == true`, immediately-closed `subscribe()`): bounded `spawn_blocking`
//!    polling for external Store resolution, panic-free async `Drop`, and immediate
//!    `"store_closed"` abort on closed local backends.

use impromptu_agents::wire::{
    agent_origin, AgentCapabilities, AgentEvent, AgentEventEnvelope, AgentRuntimeDescriptor,
    AgentSessionSpec, AgentToolPolicy, AgentUsageReport, CredentialBinding, DefaultAgentPreset,
    DisjointTokenUsage, DoorClass, EmptyParams, InteractionDecision, InteractionPayload,
    InteractionRequest, InteractionVerdict, QuotaSnapshot, RuntimeSessionHandle, SessionCheckpoint,
    SessionIsolation, SessionOpenMode, SessionStatus, TurnCompletionStatus, TurnFailure,
    TurnFailureCode, TurnInput, UsageCallOutcome, UsageContextTier, UsageCost, UsageCostSource,
    UsageSourceKind, METHOD_RUNTIME_DESCRIBE, METHOD_RUNTIME_SESSION_CLOSE,
    METHOD_RUNTIME_SESSION_OPEN, METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_START,
    METHOD_RUNTIME_USAGE_SNAPSHOT,
};
use impromptu_agents::{
    effective_bucket_key, register_agent_graph_schemas, run_plugin_io_with_env,
    run_plugin_io_with_env_and_host, CreateSessionRequest, InboxBroker, InteractionContext,
    InteractionResolveParams, QuotaOverviewParams, SessionFilterParams, SessionGetParams,
    SessionRevertParams, SyncRuntimesParams, TapeReadParams, TurnStartParams, TurnStartResult,
    AGENTS_BIN_NAME, AGENTS_PLUGIN_TOML, METHOD_AGENTS_CHECKPOINTS_LIST, METHOD_AGENTS_DASHBOARD,
    METHOD_AGENTS_EVENT_INGEST, METHOD_AGENTS_INTERACTION_RESOLVE, METHOD_AGENTS_QUOTA_OVERVIEW,
    METHOD_AGENTS_QUOTA_WAKES_LIST, METHOD_AGENTS_QUOTA_WAKE_CANCEL, METHOD_AGENTS_SESSIONS_LIST,
    METHOD_AGENTS_SESSION_CLOSE, METHOD_AGENTS_SESSION_CREATE, METHOD_AGENTS_SESSION_GET,
    METHOD_AGENTS_SESSION_REVERT, METHOD_AGENTS_SYNC_RUNTIMES, METHOD_AGENTS_TAPE_READ,
    METHOD_AGENTS_TURN_START, METHOD_HOST_AGENT_RUNTIME_CALL, PLUGIN_NAME,
};
use impromptu_core::plugin::{
    Capability, PluginManifest, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::state::{
    epoch_now_ms, BridgeStoreBackend, Caller, CommitError, CommitMeta, CommitOp, CommitResult,
    Handle, Precondition, StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    BRIDGE_STORE_METHODS, PERMISSION_DENIED_PREFIX, STORE_SOCKET_ENV,
};
use impromptu_core::CancellationToken;
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{exec_store_bridge_rpc, in_memory_store, Store};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;

const SYNTH_RUNTIME_ID: &str = "synth";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

fn locate_agents_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-agents") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return pb;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(3) {
            let cand = dir.join(AGENTS_BIN_NAME);
            if cand.is_file() {
                return cand;
            }
        }
    }
    if let (Ok(srcdir), Ok(ws)) = (
        std::env::var("TEST_SRCDIR"),
        std::env::var("TEST_WORKSPACE"),
    ) {
        let base = PathBuf::from(srcdir).join(ws);
        let mut stack = vec![base];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.file_name().and_then(|n| n.to_str()) == Some(AGENTS_BIN_NAME) {
                    return p;
                }
            }
        }
    }
    panic!("could not locate compiled {AGENTS_BIN_NAME} binary");
}

fn new_validated_store() -> Store {
    let store = in_memory_store();
    store
        .register_graph_schemas(register_agent_graph_schemas)
        .expect("register agent graph schemas");
    store
}

struct SynthSess {
    session_id: String,
    cwd: PathBuf,
    seq: u64,
}

fn synth_descriptor() -> AgentRuntimeDescriptor {
    AgentRuntimeDescriptor {
        runtime_id: SYNTH_RUNTIME_ID.into(),
        display_name: "Synth Runtime".into(),
        provider_family: "synthetic".into(),
        runtime_version: Some("1.0.0".into()),
        capabilities: AgentCapabilities {
            resume: true,
            fork: true,
            revert: true,
            steer: true,
            cancel: true,
            mcp_attach: false,
            hooks: false,
            interactive_permissions: true,
            interactive_questions: true,
            interactive_elicitation: true,
            subagents: false,
            live_usage: true,
            live_quota: true,
        },
        config_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {}
        }),
        default_config: json!({}),
        default_preset: DefaultAgentPreset {
            agent_id: SYNTH_RUNTIME_ID.into(),
            display_name: Some("Synth Agent".into()),
            model: Some("synth-1".into()),
            effort: None,
            mcp_capabilities: vec![],
            system_prompt_append: None,
            isolation: SessionIsolation::Shared,
            tool_policy: AgentToolPolicy::default(),
        },
    }
}

fn build_host_registry(
    store: Store,
    bridge_calls: Arc<AtomicUsize>,
    peer_slot: Arc<Mutex<Option<RpcPeer>>>,
) -> RpcRegistry {
    let mut reg = RpcRegistry::new();
    for method in BRIDGE_STORE_METHODS {
        let st = store.clone();
        let calls = Arc::clone(&bridge_calls);
        reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let calls = Arc::clone(&calls);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                })
                .await
                .map_err(|e| {
                    RpcError::new(RpcErrorCode::InternalError, format!("bridge join: {e}"))
                })?
            }
        })
        .expect("register bridge method");
    }

    let open_seq = Arc::new(AtomicUsize::new(0));
    let sessions: Arc<Mutex<BTreeMap<String, SynthSess>>> = Arc::new(Mutex::new(BTreeMap::new()));
    reg.register_rpc(METHOD_HOST_AGENT_RUNTIME_CALL, move |params: Value| {
        let runtime_peer = Arc::clone(&peer_slot);
        let open_seq = Arc::clone(&open_seq);
        let sessions = Arc::clone(&sessions);
        async move {
            let method = params
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let sub = params.get("params").cloned().unwrap_or_else(|| json!({}));
            match method {
                METHOD_RUNTIME_DESCRIBE => Ok(serde_json::to_value(synth_descriptor()).unwrap()),
                METHOD_RUNTIME_SESSION_OPEN => {
                    let spec_val = sub.get("spec").cloned().unwrap_or(sub);
                    let spec: AgentSessionSpec = serde_json::from_value(spec_val)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
                    let rsid = match &spec.open_mode {
                        SessionOpenMode::Resume { runtime_session_id } => {
                            runtime_session_id.clone()
                        }
                        _ => format!("rt-sess-{}", open_seq.fetch_add(1, Ordering::SeqCst) + 1),
                    };
                    sessions.lock().unwrap().insert(
                        rsid.clone(),
                        SynthSess {
                            session_id: spec.session_id,
                            cwd: PathBuf::from(spec.cwd),
                            seq: 0,
                        },
                    );
                    Ok(serde_json::to_value(RuntimeSessionHandle {
                        runtime_session_id: rsid,
                        resolved_model: spec.model.or_else(|| Some("synth-1".into())),
                        resolved_account_id: Some("acct_live".into()),
                        initial_checkpoint: None,
                    })
                    .unwrap())
                }
                METHOD_RUNTIME_TURN_START => {
                    let rsid = sub["runtime_session_id"]
                        .as_str()
                        .ok_or_else(|| {
                            RpcError::new(RpcErrorCode::InvalidParams, "missing runtime_session_id")
                        })?
                        .to_string();
                    let input: TurnInput = serde_json::from_value(sub["payload"].clone())
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
                    let prompt = input.prompt.clone();
                    let tid = input.turn_id.clone();
                    if let Some(rest) = prompt.strip_prefix("write:") {
                        let cwd = sessions
                            .lock()
                            .unwrap()
                            .get(&rsid)
                            .map(|s| s.cwd.clone())
                            .expect("session cwd");
                        std::fs::write(cwd.join("note.txt"), rest).expect("write note.txt");
                    }
                    let final_event = if prompt == "rate_limit" {
                        let now = epoch_now_ms();
                        let reset_at_ms = now + 90_000;
                        let cred = CredentialBinding::Subscription {
                            account_id: "acct_live".into(),
                            plan_tier: Some("pro".into()),
                            windows: vec!["5h".into()],
                        };
                        let bucket_key =
                            effective_bucket_key("synthetic", SYNTH_RUNTIME_ID, &cred).unwrap();
                        let report = AgentUsageReport {
                            provider_family: "synthetic".into(),
                            model: "synth-1".into(),
                            credential: cred,
                            tokens: DisjointTokenUsage {
                                uncached_input_tokens: 120,
                                output_tokens: 20,
                                ..DisjointTokenUsage::default()
                            },
                            cost: UsageCost {
                                cost_source: UsageCostSource::SubscriptionShadow,
                                ..UsageCost::default()
                            },
                            call: UsageCallOutcome {
                                status_code: Some(429),
                                rate_limited: true,
                                retry_after_ms: Some(90_000),
                                ..UsageCallOutcome::default()
                            },
                            source_kind: UsageSourceKind::LiveTurn,
                            context_tier: UsageContextTier::Standard,
                            fast_mode: false,
                            dedup_key: None,
                            request_id: None,
                            quota_profiles: vec![],
                            quota_snapshots: vec![QuotaSnapshot {
                                id: String::new(),
                                bucket_key,
                                constraint_id: "5h".into(),
                                ts_ms: now,
                                remaining_fraction: Some(0.0),
                                remaining_units: Some(0.0),
                                limit_units: Some(100.0),
                                reset_at_ms: Some(reset_at_ms),
                                local_mine: None,
                                account_mine: None,
                                pool_total: None,
                                errors_429: 1,
                                latency_p50_ms: Some(25),
                                meta: None,
                            }],
                            extra: json!({}),
                        };
                        let mut fail =
                            TurnFailure::new(TurnFailureCode::QuotaBlocked, "5h quota exhausted");
                        fail.retryable = true;
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Failed,
                            message: None,
                            stop_reason: Some("rate_limited".into()),
                            error: Some(fail),
                            usage: Some(Box::new(report)),
                            checkpoint: None,
                        }
                    } else {
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Completed,
                            message: Some(format!("done:{prompt}")),
                            stop_reason: Some("end_turn".into()),
                            error: None,
                            usage: None,
                            checkpoint: None,
                        }
                    };
                    let peer = runtime_peer.lock().unwrap().clone();
                    let envelope = {
                        let mut g = sessions.lock().unwrap();
                        let s = g.get_mut(&rsid).expect("live synth session");
                        s.seq += 1;
                        AgentEventEnvelope {
                            seq: s.seq,
                            ts_ms: epoch_now_ms(),
                            session_id: s.session_id.clone(),
                            runtime_id: SYNTH_RUNTIME_ID.into(),
                            origin: agent_origin(SYNTH_RUNTIME_ID),
                            turn_id: Some(tid),
                            event: final_event,
                        }
                    };
                    if let Some(peer) = peer {
                        tokio::spawn(async move {
                            let _ = peer
                                .call(
                                    METHOD_AGENTS_EVENT_INGEST,
                                    serde_json::to_value(envelope).unwrap(),
                                    Some(CALL_TIMEOUT),
                                    None,
                                )
                                .await;
                        });
                    }
                    Ok(json!({ "ok": true }))
                }
                METHOD_RUNTIME_SESSION_REVERT => {
                    let ckpt: SessionCheckpoint = serde_json::from_value(sub["payload"].clone())
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
                    Ok(serde_json::to_value(ckpt).unwrap())
                }
                METHOD_RUNTIME_USAGE_SNAPSHOT => {
                    Ok(serde_json::to_value(impromptu_agents::wire::RuntimeUsageSnapshot::default()).unwrap())
                }
                METHOD_RUNTIME_SESSION_CLOSE => {
                    if let Some(rsid) = sub["runtime_session_id"].as_str() {
                        sessions.lock().unwrap().remove(rsid);
                    }
                    Ok(json!({ "ok": true }))
                }
                other => Err(RpcError::new(
                    RpcErrorCode::MethodNotFound,
                    format!("unknown synth runtime method '{other}'"),
                )),
            }
        }
    })
    .expect("register runtime call");
    reg
}

fn hello_params(granted: &[&str], store_target: Option<&str>, agent_id: &str) -> Value {
    let mut host = json!({});
    if let Some(t) = store_target {
        host["store_target"] = json!(t);
    }
    json!({
        "rpc_version": CORE_PLUGIN_RPC_VERSION,
        "agent_id": agent_id,
        "runtime_id": 1,
        "host": host,
        "config": Value::Null,
        "granted": granted,
        "group_configs": {},
    })
}

async fn call_ok(peer: &RpcPeer, method: &str, params: Value) -> Value {
    peer.call(method, params, Some(CALL_TIMEOUT), None)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {} ({})", e.message, e.code))
}

async fn exercise_full_bridge_lifecycle() {
    let manifest: PluginManifest =
        toml::from_str(AGENTS_PLUGIN_TOML).expect("parse agents plugin.toml");
    assert_eq!(
        manifest.capabilities.allow,
        vec![
            Capability::EventsEmit.as_str().to_string(),
            Capability::GraphRead.as_str().to_string(),
            Capability::GraphWrite.as_str().to_string(),
        ],
        "agents plugin.toml must keep least-privilege Store bridge capabilities"
    );
    assert_eq!(
        manifest.capabilities.emit_allow,
        vec![
            "agents.permission_auto_allowed".to_string(),
            "agents.turn_stalled".to_string(),
            "decision.answered".to_string(),
            "decision.applied".to_string(),
            "decision.closed".to_string(),
            "decision.requested".to_string(),
            "decision.resolved".to_string(),
            "message".to_string(),
            "task.created".to_string(),
            "task.updated".to_string(),
        ]
    );

    let ws_dir = tempfile::tempdir().expect("workspace tempdir");
    let ws_str = ws_dir.path().display().to_string();
    std::fs::write(ws_dir.path().join("note.txt"), "v0").expect("seed v0");

    let store = new_validated_store();
    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let peer_slot: Arc<Mutex<Option<RpcPeer>>> = Arc::new(Mutex::new(None));
    let reg = build_host_registry(
        store.clone(),
        Arc::clone(&bridge_calls),
        Arc::clone(&peer_slot),
    );

    let (host_io, plug_io) = tokio::io::duplex(64 * 1024);
    let (plug_r, plug_w) = tokio::io::split(plug_io);
    let (host_r, host_w) = tokio::io::split(host_io);
    let plugin_task = tokio::spawn(async move {
        run_plugin_io_with_env(plug_r, plug_w, &BTreeMap::new()).await
    });
    let peer = RpcPeer::spawn(BufReader::new(host_r), host_w, reg);
    *peer_slot.lock().unwrap() = Some(peer.clone());

    let granted = ["events.emit", "graph.read", "graph.write"];
    let hello = call_ok(
        &peer,
        METHOD_PLUGIN_HELLO,
        hello_params(&granted, None, "store-plugin-host"),
    )
    .await;
    assert_eq!(hello["name"], PLUGIN_NAME);

    let synced = call_ok(
        &peer,
        METHOD_AGENTS_SYNC_RUNTIMES,
        serde_json::to_value(SyncRuntimesParams {
            plugin_ids: vec![SYNTH_RUNTIME_ID.into()],
            config_root: None,
            runtime_generations: None,
        })
        .unwrap(),
    )
    .await;
    assert_eq!(synced["runtimes"].as_array().map(Vec::len), Some(1));

    let created = call_ok(
        &peer,
        METHOD_AGENTS_SESSION_CREATE,
        serde_json::to_value(CreateSessionRequest::new(SYNTH_RUNTIME_ID, &ws_str)).unwrap(),
    )
    .await;
    let sid = created["session_id"]
        .as_str()
        .expect("session_id")
        .to_string();
    assert!(
        bridge_calls.load(Ordering::SeqCst) > 0,
        "session_create must persist through exec_store_bridge_rpc"
    );
    let stored = store
        .node_get(&sid)
        .expect("store node_get")
        .expect("persisted agent_session node");
    assert_eq!(stored.owner, "agent:agents");

    let t1: TurnStartResult = serde_json::from_value(
        call_ok(
            &peer,
            METHOD_AGENTS_TURN_START,
            serde_json::to_value(TurnStartParams {
                session_id: sid.clone(),
                turn_id: Some("turn-1".into()),
                prompt: "write:v1".into(),
                attachments: vec![],
                model_override: None,
                effort_override: None,
                wait: true,
            })
            .unwrap(),
        )
        .await,
    )
    .unwrap();
    assert_eq!(t1.turn_id, "turn-1");
    assert_eq!(
        std::fs::read_to_string(ws_dir.path().join("note.txt")).unwrap(),
        "v1"
    );

    call_ok(
        &peer,
        METHOD_AGENTS_TURN_START,
        serde_json::to_value(TurnStartParams {
            session_id: sid.clone(),
            turn_id: Some("turn-2".into()),
            prompt: "write:v2".into(),
            attachments: vec![],
            model_override: None,
            effort_override: None,
            wait: true,
        })
        .unwrap(),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(ws_dir.path().join("note.txt")).unwrap(),
        "v2"
    );

    let tape = call_ok(
        &peer,
        METHOD_AGENTS_TAPE_READ,
        serde_json::to_value(TapeReadParams {
            session_id: sid.clone(),
            after_seq: 0,
            limit: Some(50),
        })
        .unwrap(),
    )
    .await;
    assert!(!tape.as_array().unwrap().is_empty(), "tape must be persisted");

    let ckpts = call_ok(
        &peer,
        METHOD_AGENTS_CHECKPOINTS_LIST,
        serde_json::to_value(SessionGetParams {
            session_id: sid.clone(),
        })
        .unwrap(),
    )
    .await;
    let ckpt_id = ckpts
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["turn_seq"] == json!(1))
        .and_then(|c| c["checkpoint_id"].as_str())
        .expect("turn 1 checkpoint")
        .to_string();

    let reverted = call_ok(
        &peer,
        METHOD_AGENTS_SESSION_REVERT,
        serde_json::to_value(SessionRevertParams {
            session_id: sid.clone(),
            checkpoint_id: ckpt_id,
        })
        .unwrap(),
    )
    .await;
    assert_eq!(reverted["session"]["turn_count"], json!(1));
    assert_eq!(
        std::fs::read_to_string(ws_dir.path().join("note.txt")).unwrap(),
        "v1"
    );

    // Rate-limited turn schedules durable quota wake node through BridgeStoreBackend.
    call_ok(
        &peer,
        METHOD_AGENTS_TURN_START,
        serde_json::to_value(TurnStartParams {
            session_id: sid.clone(),
            turn_id: Some("turn-rl".into()),
            prompt: "rate_limit".into(),
            attachments: vec![],
            model_override: None,
            effort_override: None,
            wait: true,
        })
        .unwrap(),
    )
    .await;
    let wakes = call_ok(
        &peer,
        METHOD_AGENTS_QUOTA_WAKES_LIST,
        serde_json::to_value(SessionFilterParams {
            session_id: Some(sid.clone()),
            active_only: true,
        })
        .unwrap(),
    )
    .await;
    assert_eq!(wakes.as_array().map(Vec::len), Some(1), "wakes: {wakes}");

    let overview = call_ok(
        &peer,
        METHOD_AGENTS_QUOTA_OVERVIEW,
        serde_json::to_value(QuotaOverviewParams {
            session_id: Some(sid.clone()),
            bucket_key: None,
        })
        .unwrap(),
    )
    .await;
    assert!(overview["total_events"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(overview["quota_wakes"].as_array().map(Vec::len), Some(1));

    let dash = call_ok(
        &peer,
        METHOD_AGENTS_DASHBOARD,
        serde_json::to_value(EmptyParams::default()).unwrap(),
    )
    .await;
    assert_eq!(dash["sessions"].as_array().map(Vec::len), Some(1));

    let cancelled = call_ok(
        &peer,
        METHOD_AGENTS_QUOTA_WAKE_CANCEL,
        serde_json::to_value(SessionGetParams {
            session_id: sid.clone(),
        })
        .unwrap(),
    )
    .await;
    assert_eq!(cancelled["cancelled"], json!(1));

    let closed = call_ok(
        &peer,
        METHOD_AGENTS_SESSION_CLOSE,
        serde_json::to_value(SessionGetParams {
            session_id: sid.clone(),
        })
        .unwrap(),
    )
    .await;
    assert_eq!(closed["status"], json!(SessionStatus::Closed.as_str()));

    let fetched = call_ok(
        &peer,
        METHOD_AGENTS_SESSION_GET,
        serde_json::to_value(SessionGetParams { session_id: sid }).unwrap(),
    )
    .await;
    assert_eq!(fetched["status"], json!(SessionStatus::Closed.as_str()));

    *peer_slot.lock().unwrap() = None;
    peer.close();
    drop(peer);
    tokio::time::timeout(Duration::from_secs(5), plugin_task)
        .await
        .expect("plugin task shutdown")
        .expect("plugin task join")
        .expect("plugin clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_bridge_full_lifecycle_multi_thread() {
    exercise_full_bridge_lifecycle().await;
}

#[tokio::test(flavor = "current_thread")]
async fn standalone_bridge_full_lifecycle_current_thread_no_block_on_panic() {
    exercise_full_bridge_lifecycle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_bridge_fails_closed_on_missing_caps_noop_and_redacts_uri_passwords() {
    let ws_dir = tempfile::tempdir().expect("ws");
    let ws_str = ws_dir.path().display().to_string();

    // 1. Missing `graph.read` denies read RPCs with Forbidden + PERMISSION_DENIED_PREFIX.
    {
        let store = new_validated_store();
        let calls = Arc::new(AtomicUsize::new(0));
        let reg = build_host_registry(store, Arc::clone(&calls), Arc::new(Mutex::new(None)));
        let (host_io, plug_io) = tokio::io::duplex(16 * 1024);
        let (pr, pw) = tokio::io::split(plug_io);
        let (hr, hw) = tokio::io::split(host_io);
        let task =
            tokio::spawn(async move { run_plugin_io_with_env(pr, pw, &BTreeMap::new()).await });
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, reg);
        call_ok(
            &peer,
            METHOD_PLUGIN_HELLO,
            hello_params(&[], None, "store-plugin-host"),
        )
        .await;
        let err = peer
            .call(
                METHOD_AGENTS_SESSIONS_LIST,
                json!({}),
                Some(CALL_TIMEOUT),
                None,
            )
            .await
            .expect_err("sessions_list without graph.read must fail closed");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err:?}");
        assert!(err.message.starts_with(PERMISSION_DENIED_PREFIX), "{err:?}");
        assert!(err.message.contains("graph.read"), "{err:?}");

        let qerr = peer
            .call(
                METHOD_AGENTS_QUOTA_OVERVIEW,
                json!({}),
                Some(CALL_TIMEOUT),
                None,
            )
            .await
            .expect_err("quota_overview without graph.read must fail closed");
        assert_eq!(qerr.code, RpcErrorCode::Forbidden.code(), "{qerr:?}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "denied calls must not touch host bridge"
        );
        peer.close();
        drop(peer);
        task.await.unwrap().unwrap();
    }

    // 2. `graph.read` without `graph.write` allows reads and denies mutations fail-closed.
    {
        let store = new_validated_store();
        let calls = Arc::new(AtomicUsize::new(0));
        let peer_slot = Arc::new(Mutex::new(None));
        let reg = build_host_registry(store, Arc::clone(&calls), Arc::clone(&peer_slot));
        let (host_io, plug_io) = tokio::io::duplex(16 * 1024);
        let (pr, pw) = tokio::io::split(plug_io);
        let (hr, hw) = tokio::io::split(host_io);
        let task =
            tokio::spawn(async move { run_plugin_io_with_env(pr, pw, &BTreeMap::new()).await });
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, reg);
        *peer_slot.lock().unwrap() = Some(peer.clone());
        call_ok(
            &peer,
            METHOD_PLUGIN_HELLO,
            hello_params(&["graph.read"], None, "store-plugin-host"),
        )
        .await;
        let list = call_ok(&peer, METHOD_AGENTS_SESSIONS_LIST, json!({})).await;
        assert_eq!(list, json!([]));

        call_ok(
            &peer,
            METHOD_AGENTS_SYNC_RUNTIMES,
            serde_json::to_value(SyncRuntimesParams {
                plugin_ids: vec![SYNTH_RUNTIME_ID.into()],
                config_root: None,
                runtime_generations: None,
            })
            .unwrap(),
        )
        .await;
        let err = peer
            .call(
                METHOD_AGENTS_SESSION_CREATE,
                serde_json::to_value(CreateSessionRequest::new(SYNTH_RUNTIME_ID, &ws_str)).unwrap(),
                Some(CALL_TIMEOUT),
                None,
            )
            .await
            .expect_err("session_create without graph.write must fail closed");
        assert!(err.message.contains(PERMISSION_DENIED_PREFIX), "{err:?}");
        assert!(err.message.contains("graph.write"), "{err:?}");
        *peer_slot.lock().unwrap() = None;
        peer.close();
        drop(peer);
        task.await.unwrap().unwrap();
    }

    // 3. Invalid `host.store_target` in `plugin.hello` fails closed before any bridge call.
    {
        let store = new_validated_store();
        let calls = Arc::new(AtomicUsize::new(0));
        let reg =
            build_host_registry(store.clone(), Arc::clone(&calls), Arc::new(Mutex::new(None)));
        let (host_io, plug_io) = tokio::io::duplex(16 * 1024);
        let (pr, pw) = tokio::io::split(plug_io);
        let (hr, hw) = tokio::io::split(host_io);
        let task =
            tokio::spawn(async move { run_plugin_io_with_env(pr, pw, &BTreeMap::new()).await });
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, reg);
        let bad_hello = peer
            .call(
                METHOD_PLUGIN_HELLO,
                hello_params(
                    &["graph.read", "graph.write"],
                    Some("sqlite://"),
                    "store-plugin-host",
                ),
                Some(CALL_TIMEOUT),
                None,
            )
            .await
            .expect_err("invalid host.store_target in plugin.hello must fail closed");
        assert_eq!(bad_hello.code, RpcErrorCode::InvalidParams.code());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        peer.close();
        drop(peer);
        task.await.unwrap().unwrap();
    }

    // 4. `noop` target (both via env and via `host.store_target`) fails closed.
    for (env_noop, hello_target) in [(true, None), (false, Some("noop"))] {
        let store = new_validated_store();
        let calls = Arc::new(AtomicUsize::new(0));
        let reg = build_host_registry(store, Arc::clone(&calls), Arc::new(Mutex::new(None)));
        let (host_io, plug_io) = tokio::io::duplex(16 * 1024);
        let (pr, pw) = tokio::io::split(plug_io);
        let (hr, hw) = tokio::io::split(host_io);
        let mut env = BTreeMap::new();
        if env_noop {
            env.insert("IMP_STORE_TARGET".into(), "noop".into());
        }
        let task = tokio::spawn(async move { run_plugin_io_with_env(pr, pw, &env).await });
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, reg);
        call_ok(
            &peer,
            METHOD_PLUGIN_HELLO,
            hello_params(
                &["events.emit", "graph.read", "graph.write"],
                hello_target,
                "store-plugin-host",
            ),
        )
        .await;
        let err = peer
            .call(
                METHOD_AGENTS_SESSIONS_LIST,
                json!({}),
                Some(CALL_TIMEOUT),
                None,
            )
            .await
            .expect_err("noop store_target must fail closed");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err:?}");
        assert!(err.message.contains("noop"), "{err:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        peer.close();
        drop(peer);
        task.await.unwrap().unwrap();
    }

    // 5. Invalid `IMP_STORE_TARGET` fails closed (and redacts embedded URI passwords).
    let mut bad_sqlite_env = BTreeMap::new();
    bad_sqlite_env.insert("IMP_STORE_TARGET".into(), "sqlite://".into());
    run_plugin_io_with_env(tokio::io::empty(), tokio::io::sink(), &bad_sqlite_env)
        .await
        .expect_err("empty sqlite:// IMP_STORE_TARGET must fail closed in OOP mode");

    let secret_pw = "s3cr3tP4ssW0rd_never_leak";
    let bad_uri = format!("mysql://user:{secret_pw}@localhost:3306/db");
    let mut bad_env = BTreeMap::new();
    bad_env.insert("IMP_STORE_TARGET".into(), bad_uri);
    let host_err = run_plugin_io_with_env_and_host(
        tokio::io::empty(),
        tokio::io::sink(),
        &bad_env,
        Arc::new(DefaultPluginStoreHost),
    )
    .await
    .expect_err("unsupported URI IMP_STORE_TARGET with host must fail closed");
    assert!(
        !host_err.contains(secret_pw),
        "password leaked in host error: {host_err}"
    );
}

fn make_perm_request(iid: &str, timeout_ms: u64) -> InteractionRequest {
    InteractionRequest {
        interaction_id: iid.into(),
        title: format!("Allow {iid}?"),
        payload: InteractionPayload::Permission {
            tool_name: "write_file".into(),
            door: DoorClass::TwoWay,
            scope: Some("workspace".into()),
            input_preview: json!({ "path": "note.txt" }),
            reason: Some("needs approval".into()),
        },
        timeout_ms: Some(timeout_ms),
    }
}

fn make_ix_ctx(sid: &str) -> InteractionContext {
    InteractionContext {
        session_id: sid.into(),
        agent_id: SYNTH_RUNTIME_ID.into(),
        runtime_id: SYNTH_RUNTIME_ID.into(),
        turn_id: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interaction_resolve_never_downgrades_human_caller_and_remote_wait_polls_cleanly() {
    let store = new_validated_store();
    let handle = tokio::runtime::Handle::current();
    let bridge_store: Arc<dyn StoreBackend> = {
        let st = store.clone();
        Arc::new(BridgeStoreBackend::new(Arc::new(
            move |method: &str, params: Value| {
                let st = st.clone();
                let m = method.to_string();
                handle.block_on(async move {
                    exec_store_bridge_rpc(&st, PLUGIN_NAME, None, &m, params)
                })
            },
        )))
    };
    assert!(bridge_store.is_remote_rpc());

    // 1. `resolve_as` with `human:alice` over `BridgeStoreBackend` NEVER downgrades to
    // `agent:agents`: host bridge rejects foreign `human:*` caller with PermissionDenied (403),
    // leaving the interaction pending; external human resolution on the authoritative Store is
    // then picked up by `PendingInteraction::wait()`'s bounded `spawn_blocking` poll (not aborted
    // as `store_closed` despite `BridgeStoreBackend::subscribe()` being immediately closed).
    let broker = InboxBroker::new(
        Arc::clone(&bridge_store),
        Caller::agent(PLUGIN_NAME).unwrap(),
        5_000,
    );
    let broker_open = broker.clone();
    let pending1 = tokio::task::spawn_blocking(move || {
        broker_open.open(
            make_ix_ctx("sess-1"),
            make_perm_request("ix-poll-1", 4_000),
            CancellationToken::new(),
        )
    })
    .await
    .unwrap()
    .expect("open interaction over BridgeStoreBackend");
    let inbox_id1 = pending1.info().inbox_node_id.clone();

    let broker_res = broker.clone();
    let human_err = tokio::task::spawn_blocking(move || {
        broker_res.resolve_as(
            &Caller::human("alice").unwrap(),
            "ix-poll-1",
            InteractionDecision::allow_once("ix-poll-1"),
        )
    })
    .await
    .unwrap()
    .expect_err("BridgeStoreBackend must not allow committing as human:alice");
    assert!(
        human_err.starts_with(PERMISSION_DENIED_PREFIX),
        "{human_err}"
    );
    assert_eq!(
        broker.pending_count(),
        1,
        "denied resolve must keep interaction pending"
    );

    // RPC-level `agents/interaction_resolve` rejects `agent:agents` caller_principal with 403.
    let (host_io, plug_io) = tokio::io::duplex(16 * 1024);
    let (pr, pw) = tokio::io::split(plug_io);
    let (hr, hw) = tokio::io::split(host_io);
    let plug_task =
        tokio::spawn(async move { run_plugin_io_with_env(pr, pw, &BTreeMap::new()).await });
    let peer = RpcPeer::spawn(
        BufReader::new(hr),
        hw,
        build_host_registry(
            store.clone(),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(Mutex::new(None)),
        ),
    );
    call_ok(
        &peer,
        METHOD_PLUGIN_HELLO,
        hello_params(
            &["events.emit", "graph.read", "graph.write"],
            None,
            "store-plugin-host",
        ),
    )
    .await;
    let non_human = peer
        .call(
            METHOD_AGENTS_INTERACTION_RESOLVE,
            serde_json::to_value(InteractionResolveParams {
                interaction_id: "ix-poll-1".into(),
                decision: InteractionDecision::allow_once("ix-poll-1"),
                caller_principal: Some("agent:agents".into()),
            })
            .unwrap(),
            Some(CALL_TIMEOUT),
            None,
        )
        .await
        .expect_err("agent:* caller_principal must fail closed with 403");
    assert_eq!(non_human.code, RpcErrorCode::Forbidden.code());
    peer.close();
    drop(peer);
    plug_task.await.unwrap().unwrap();

    // External human commits terminal decision on Store; remote `wait()` picks it up via polling.
    let st_ext = store.clone();
    let inbox_ext = inbox_id1.clone();
    let ext_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        let cur = st_ext.node_get(&inbox_ext).unwrap().unwrap();
        let mut tags: Vec<String> = cur
            .tags
            .iter()
            .filter(|t| !t.starts_with("status:") && !t.starts_with("attention:"))
            .cloned()
            .collect();
        tags.push("status:approved".into());
        let mut body = cur.body;
        let mut dec = InteractionDecision::allow_once("ix-poll-1");
        dec.decided_by = Some("human:alice".into());
        body["status"] = json!("approved");
        body["decision"] = serde_json::to_value(&dec).unwrap();
        st_ext
            .commit_as(
                &Caller::human("alice").unwrap(),
                &[Precondition::NodeVersion {
                    id: inbox_ext,
                    expected: cur.version,
                }],
                &[CommitOp::PutNode {
                    id: Some(cur.id),
                    tags,
                    owner: cur.owner,
                    body,
                }],
            )
            .expect("external human resolution commit");
    });
    let decided = pending1.wait().await;
    ext_task.await.unwrap();
    assert_eq!(decided.verdict, InteractionVerdict::AllowOnce, "{decided:?}");
    assert_eq!(decided.decided_by.as_deref(), Some("human:alice"));

    // 2. Dropping an unresolved `PendingInteraction` on an async worker over `BridgeStoreBackend`
    // must NOT panic on `Handle::block_on` and must mark the inbox node closed.
    let broker_open2 = broker.clone();
    let pending2 = tokio::task::spawn_blocking(move || {
        broker_open2.open(
            make_ix_ctx("sess-1"),
            make_perm_request("ix-drop-2", 4_000),
            CancellationToken::new(),
        )
    })
    .await
    .unwrap()
    .expect("open second interaction");
    let inbox_id2 = pending2.info().inbox_node_id.clone();
    drop(pending2);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let status = store
            .node_get(&inbox_id2)
            .unwrap()
            .and_then(|n| n.body.get("status").and_then(Value::as_str).map(str::to_string));
        if status.as_deref() == Some("cancelled") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "dropped remote PendingInteraction never marked inbox closed (got {status:?})"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 3. Local (non-remote) backend with closed subscription still aborts immediately (`store_closed`).
    struct ClosedSubLocalBackend(Store);
    impl StoreBackend for ClosedSubLocalBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.0.as_hooked_backend().ensure_table(s)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.0.as_hooked_backend().commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.0
                .as_hooked_backend()
                .commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.0.as_hooked_backend().read(req)
        }
        fn subscribe(&self, _handles: &[Handle]) -> StoreSubscription {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            StoreSubscription::from_receiver(rx)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            StoreSubscription::from_receiver(rx)
        }
        fn is_remote_rpc(&self) -> bool {
            false
        }
    }
    let local_closed: Arc<dyn StoreBackend> = Arc::new(ClosedSubLocalBackend(new_validated_store()));
    let local_broker = InboxBroker::new(local_closed, Caller::agent(PLUGIN_NAME).unwrap(), 10_000);
    let pending_local = local_broker
        .open(
            make_ix_ctx("sess-local"),
            make_perm_request("ix-local-closed", 10_000),
            CancellationToken::new(),
        )
        .expect("open local interaction");
    let aborted = tokio::time::timeout(Duration::from_secs(1), pending_local.wait())
        .await
        .expect("closed local backend must abort immediately without waiting for timeout");
    assert_eq!(aborted.verdict, InteractionVerdict::Cancel);
    assert_eq!(aborted.reason.as_deref(), Some("store_closed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_oop_impromptu_agents_subprocess_bridges_and_inproc_host_matches() {
    let bin = locate_agents_bin();
    let store = new_validated_store();
    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let peer_slot: Arc<Mutex<Option<RpcPeer>>> = Arc::new(Mutex::new(None));
    let reg = build_host_registry(
        store.clone(),
        Arc::clone(&bridge_calls),
        Arc::clone(&peer_slot),
    );

    let mut child = tokio::process::Command::new(&bin)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove(STORE_SOCKET_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", bin.display()));
    let stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, reg);
    *peer_slot.lock().unwrap() = Some(peer.clone());

    let hello = call_ok(
        &peer,
        METHOD_PLUGIN_HELLO,
        hello_params(
            &["events.emit", "graph.read", "graph.write"],
            None,
            "store-plugin-host",
        ),
    )
    .await;
    assert_eq!(hello["name"], PLUGIN_NAME);

    call_ok(
        &peer,
        METHOD_AGENTS_SYNC_RUNTIMES,
        serde_json::to_value(SyncRuntimesParams {
            plugin_ids: vec![SYNTH_RUNTIME_ID.into()],
            config_root: None,
            runtime_generations: None,
        })
        .unwrap(),
    )
    .await;

    let ws_dir = tempfile::tempdir().expect("oop workspace");
    let created = call_ok(
        &peer,
        METHOD_AGENTS_SESSION_CREATE,
        serde_json::to_value(CreateSessionRequest::new(
            SYNTH_RUNTIME_ID,
            ws_dir.path().display().to_string(),
        ))
        .unwrap(),
    )
    .await;
    let sid = created["session_id"].as_str().unwrap().to_string();

    let oop_list = call_ok(&peer, METHOD_AGENTS_SESSIONS_LIST, json!({})).await;
    assert_eq!(oop_list.as_array().map(Vec::len), Some(1));
    assert!(bridge_calls.load(Ordering::SeqCst) >= 2);

    *peer_slot.lock().unwrap() = None;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("oop impromptu-agents exit promptly on stdin EOF")
        .expect("wait child");
    assert!(status.success(), "impromptu-agents exited with {status}");
    assert!(store.node_get(&sid).unwrap().is_some());

    // In-process `run_plugin_io_with_env_and_host` + `DefaultPluginStoreHost` opens `:memory:`
    // cleanly with identical RPC surface.
    let mut mem_env = BTreeMap::new();
    mem_env.insert("IMP_STORE_TARGET".into(), ":memory:".into());
    let (h_io, p_io) = tokio::io::duplex(16 * 1024);
    let (pr, pw) = tokio::io::split(p_io);
    let (hr, hw) = tokio::io::split(h_io);
    let host_task = tokio::spawn(async move {
        run_plugin_io_with_env_and_host(pr, pw, &mem_env, Arc::new(DefaultPluginStoreHost)).await
    });
    let hpeer = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::new());
    let hhello = call_ok(
        &hpeer,
        METHOD_PLUGIN_HELLO,
        hello_params(&[], None, "store-plugin-host"),
    )
    .await;
    assert_eq!(hhello["name"], PLUGIN_NAME);
    let hlist = call_ok(&hpeer, METHOD_AGENTS_SESSIONS_LIST, json!({})).await;
    assert_eq!(hlist, json!([]));
    hpeer.close();
    drop(hpeer);
    host_task.await.unwrap().unwrap();
}
