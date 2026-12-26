//! End-to-end HTTP + SSE integration tests for `ui/src/agents_rpc.rs` over a real `impromptu_ui`
//! server, `PluginHost`, in-process `impromptu_agents` coordinator, builtin opt-in runtime
//! plugins (`claude`, `codex`, `acp`), and a live `[contracts] agent_runtime = 1` peer plugin:
//! - Default opt-in posture (`default_enabled = false`), zero subprocess spawns, zero
//!   `setup_required` Inbox spam, and automatic **Agent Runtimes** Settings grouping.
//! - Fail-closed human-only / CSRF / taint / RBAC gating (`403` + `Cache-Control: no-store`) on
//!   every `/api/agents/*` mutation route and zero plaintext secret leaks.
//! - Full session lifecycle (`open`, `resume`, `fork`, `turn`, `steer`, `cancel`, `checkpoints`,
//!   file-level `revert`, `close`), live `GET /api/agents/sessions/{id}/events` SSE streaming,
//!   all 5 `POST /api/agents/interactions/{id}/reply` verdicts (`Allow`, `AlwaysAllow`, `Deny`,
//!   `Answer`, `ElicitationResponse`) through `InboxBroker`, and `GET /api/agents/quota` unified
//!   `effective_bucket_key` snapshots + verified `reset_at_ms` + auto-resume wake cancel.

use agent_test_common::http::raw_http;
use impromptu_agents::effective_bucket_key;
use impromptu_agents::wire::{
    agent_origin, AgentCapabilities, AgentEvent, AgentEventEnvelope, AgentRuntimeDescriptor,
    AgentSessionSpec, AgentToolPolicy, AgentUsageReport, CancelReason, CredentialBinding,
    DefaultAgentPreset, DisjointTokenUsage, DoorClass, ElicitationMode, InteractionDecision,
    InteractionPayload, InteractionRequest, InteractionVerdict, MessageRole, QuestionOption,
    QuestionPrompt, QuotaSnapshot, RuntimeSessionHandle, RuntimeUsageSnapshot, SessionCheckpoint,
    SessionIsolation, SteerInput, TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput,
    UsageCallOutcome, UsageContextTier, UsageCost, UsageCostSource, UsageSourceKind,
    METHOD_RUNTIME_DESCRIBE, METHOD_RUNTIME_INTERACTION_REPLY, METHOD_RUNTIME_SESSION_CLOSE,
    METHOD_RUNTIME_SESSION_OPEN, METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_CANCEL,
    METHOD_RUNTIME_TURN_START, METHOD_RUNTIME_TURN_STEER, METHOD_RUNTIME_USAGE_SNAPSHOT,
    NOTIFY_AGENT_EVENT,
};
use impromptu_core::plugin::{register_builtin_plugins, BuiltinEntry};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_services::inbox::{INBOX_KIND_SETUP_REQUIRED, INBOX_NODE_KIND};
use impromptu_services::plugin_host::PluginHostSetup;
use impromptu_services::plugin_setup::{HostRecipeExecutor, HostSetupProbe};
use impromptu_services::secrets::SecretStore;
use impromptu_store::{epoch_now_ms, open_store_path, NodeQuery};
use impromptu_turn::plugin::{PluginBuilder, PluginPeerSlot};

fn rpc_err(msg: impl Into<String>) -> RpcError {
    RpcError::new(RpcErrorCode::InternalError, msg.into())
}
use impromptu_ui::api_ui_drive::TurnTokenSpec;
use impromptu_ui::{ServerConfig, ServerHandle};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

const SYNTH_PLUGIN_TOML: &str = r#"
name = "synthrt"
version = "0.1.0"
rpc_version = 1
distribution = "external-only"
default_enabled = false
description = "Synthetic agent_runtime=1 peer plugin for /api/agents/* HTTP/SSE integration tests."
cmd = ["impromptu-synthrt"]
handshake = true

[contracts]
agent_runtime = 1

[capabilities]
allow = []
allow_in_subagent = false

[config_schema]
type = "object"
additionalProperties = false
"x-section" = "synthrt"
"x-title" = "Synthetic Runtime"

[config_schema.properties]
mode = { type = "string", default = "fast", title = "Mode", description = "Synthetic mode.", "x-reload" = "hot" }

[[groups]]
name = "synthrt"
scope = "agent"
kind = "capability"
default_enabled = false
description = "Synthetic agent runtime."
"#;

struct SynthSession {
    session_id: String,
    cwd: PathBuf,
    mcp_mounts: Vec<impromptu_agents::wire::McpMountSpec>,
    bridges: Option<impromptu_agents::wire::SessionBridgeRefs>,
    peer: PluginPeerSlot,
    seq: u64,
    steers: Vec<String>,
    cancels: Vec<CancelReason>,
    waiters: BTreeMap<String, oneshot::Sender<InteractionDecision>>,
    decisions: Vec<InteractionDecision>,
}

#[derive(Default)]
struct SynthRuntimeState {
    next_id: AtomicU64,
    sessions: Mutex<BTreeMap<String, SynthSession>>,
}

static SYNTH_STATE: std::sync::OnceLock<Arc<SynthRuntimeState>> = std::sync::OnceLock::new();
static REGISTER_ONCE: Once = Once::new();

fn synth_state() -> Arc<SynthRuntimeState> {
    Arc::clone(SYNTH_STATE.get_or_init(|| Arc::new(SynthRuntimeState::default())))
}

fn synth_descriptor() -> AgentRuntimeDescriptor {
    AgentRuntimeDescriptor {
        runtime_id: "synthrt".into(),
        display_name: "Synthetic Runtime".into(),
        provider_family: "synthetic".into(),
        runtime_version: Some("1.0.0".into()),
        capabilities: AgentCapabilities {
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
            agent_id: "synthrt".into(),
            display_name: Some("Synthetic Agent".into()),
            model: Some("synth-pro".into()),
            effort: Some("high".into()),
            mcp_capabilities: vec![],
            system_prompt_append: None,
            isolation: SessionIsolation::Shared,
            tool_policy: AgentToolPolicy::default(),
        },
    }
}

async fn emit_synth_event(
    peer: &PluginPeerSlot,
    state: &SynthRuntimeState,
    rsid: &str,
    turn_id: Option<String>,
    event: AgentEvent,
) {
    let env = {
        let mut g = state.sessions.lock().unwrap();
        let Some(s) = g.get_mut(rsid) else { return };
        s.seq += 1;
        AgentEventEnvelope {
            seq: s.seq,
            ts_ms: epoch_now_ms(),
            session_id: s.session_id.clone(),
            runtime_id: "synthrt".into(),
            origin: agent_origin("synthrt"),
            turn_id,
            event,
        }
    };
    if let (Ok(val), Some(p)) = (serde_json::to_value(env), peer.wait().await) {
        let _ = p.notify(NOTIFY_AGENT_EVENT, val).await;
    }
}

fn build_synth_plugin(state: Arc<SynthRuntimeState>) -> PluginBuilder {
    let mut b = PluginBuilder::new("synthrt").version("0.1.0");
    let peer = b.slot().clone();

    b = b.rpc_method(METHOD_RUNTIME_DESCRIBE, move |_p: Value| async move {
        serde_json::to_value(synth_descriptor()).map_err(|e| rpc_err(e.to_string()))
    });

    let st_open = Arc::clone(&state);
    let peer_open = peer.clone();
    b = b.rpc_method(METHOD_RUNTIME_SESSION_OPEN, move |p: Value| {
        let st = Arc::clone(&st_open);
        let peer = peer_open.clone();
        async move {
            let spec_val = p.get("spec").cloned().unwrap_or(p);
            let spec: AgentSessionSpec =
                serde_json::from_value(spec_val).map_err(|e| rpc_err(format!("bad spec: {e}")))?;
            let rsid = match &spec.open_mode {
                impromptu_agents::wire::SessionOpenMode::Resume { runtime_session_id } => {
                    runtime_session_id.clone()
                }
                _ => {
                    let n = st.next_id.fetch_add(1, Ordering::Relaxed) + 1;
                    format!("synth-rs-{n}")
                }
            };
            st.sessions.lock().unwrap().insert(
                rsid.clone(),
                SynthSession {
                    session_id: spec.session_id,
                    cwd: PathBuf::from(spec.cwd),
                    mcp_mounts: spec.mcp_mounts,
                    bridges: spec.bridges,
                    peer,
                    seq: 0,
                    steers: Vec::new(),
                    cancels: Vec::new(),
                    waiters: BTreeMap::new(),
                    decisions: Vec::new(),
                },
            );
            serde_json::to_value(RuntimeSessionHandle {
                runtime_session_id: rsid,
                resolved_model: spec.model.or_else(|| Some("synth-pro".into())),
                resolved_account_id: Some("acct_live".into()),
                initial_checkpoint: None,
            })
            .map_err(|e| rpc_err(e.to_string()))
        }
    });

    let st_turn = Arc::clone(&state);
    let peer_turn = peer.clone();
    b = b.rpc_method(METHOD_RUNTIME_TURN_START, move |p: Value| {
        let st = Arc::clone(&st_turn);
        let peer = peer_turn.clone();
        async move {
            let rsid = p["runtime_session_id"]
                .as_str()
                .ok_or_else(|| rpc_err("missing runtime_session_id"))?
                .to_string();
            let input: TurnInput =
                serde_json::from_value(p["payload"].clone()).map_err(|e| rpc_err(e.to_string()))?;
            let cwd = st
                .sessions
                .lock()
                .unwrap()
                .get(&rsid)
                .ok_or_else(|| rpc_err("unknown rsid"))?
                .cwd
                .clone();

            tokio::spawn(async move {
                let tid = input.turn_id.clone();
                let prompt = input.prompt.clone();
                if let Some(rest) = prompt.strip_prefix("write:") {
                    if let Some((rel, content)) = rest.split_once('=') {
                        let target = cwd.join(rel);
                        if let Some(parent) = target.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        let _ = fs::write(&target, content.as_bytes());
                    }
                    emit_synth_event(
                        &peer,
                        &st,
                        &rsid,
                        Some(tid.clone()),
                        AgentEvent::MessageDelta {
                            role: MessageRole::Assistant,
                            delta: format!("wrote {rest}"),
                            item_id: None,
                        },
                    )
                    .await;
                    emit_synth_event(
                        &peer,
                        &st,
                        &rsid,
                        Some(tid.clone()),
                        AgentEvent::TurnCompleted {
                            turn_id: tid,
                            status: TurnCompletionStatus::Completed,
                            message: Some(format!("wrote {rest}")),
                            stop_reason: Some("end_turn".into()),
                            error: None,
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
                } else if let Some(kind) = prompt
                    .strip_prefix("interact:")
                    .or_else(|| prompt.contains("SYNTH_INTERACT_ALLOW").then_some("allow_case"))
                {
                    let iid = format!("ix-{tid}");
                    let payload = match kind {
                        "question" => InteractionPayload::Question {
                            questions: vec![QuestionPrompt {
                                id: "q1".into(),
                                prompt: "Pick rollout mode".into(),
                                options: vec![
                                    QuestionOption {
                                        id: "canary".into(),
                                        label: "Canary".into(),
                                        description: None,
                                    },
                                    QuestionOption {
                                        id: "full".into(),
                                        label: "Full".into(),
                                        description: None,
                                    },
                                ],
                                multi_select: false,
                                allow_free_text: false,
                            }],
                        },
                        "elicitation" => InteractionPayload::Elicitation {
                            server_name: "corp-mcp".into(),
                            message: "Provide ticket ID".into(),
                            mode: ElicitationMode::Form,
                            requested_schema: Some(json!({
                                "type": "object",
                                "properties": { "ticket": { "type": "string" } },
                                "required": ["ticket"]
                            })),
                            url: None,
                        },
                        _ => InteractionPayload::Permission {
                            tool_name: format!("deploy_{kind}"),
                            door: if kind == "always_case" {
                                DoorClass::TwoWay
                            } else {
                                DoorClass::OneWay
                            },
                            scope: Some("workspace".into()),
                            input_preview: json!({ "target": kind }),
                            reason: Some(format!("Action {kind}")),
                        },
                    };
                    let (tx, rx) = oneshot::channel();
                    {
                        let mut g = st.sessions.lock().unwrap();
                        if let Some(s) = g.get_mut(&rsid) {
                            s.waiters.insert(iid.clone(), tx);
                        }
                    }
                    emit_synth_event(
                        &peer,
                        &st,
                        &rsid,
                        Some(tid.clone()),
                        AgentEvent::InteractionRequested {
                            request: InteractionRequest {
                                interaction_id: iid,
                                title: format!("Confirm {kind}"),
                                timeout_ms: Some(15_000),
                                payload,
                            },
                        },
                    )
                    .await;
                    let verdict = rx
                        .await
                        .map(|d| format!("{:?}", d.verdict))
                        .unwrap_or_else(|_| "closed".into());
                    emit_synth_event(
                        &peer,
                        &st,
                        &rsid,
                        Some(tid.clone()),
                        AgentEvent::TurnCompleted {
                            turn_id: tid,
                            status: TurnCompletionStatus::Completed,
                            message: Some(format!("resolved:{verdict}")),
                            stop_reason: Some("end_turn".into()),
                            error: None,
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
                } else if prompt == "hold" {
                    // Hold turn active so steer + cancel can run against it.
                    for _ in 0..200 {
                        let cancelled = st
                            .sessions
                            .lock()
                            .unwrap()
                            .get(&rsid)
                            .map(|s| !s.cancels.is_empty())
                            .unwrap_or(true);
                        if cancelled {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                    emit_synth_event(
                        &peer,
                        &st,
                        &rsid,
                        Some(tid.clone()),
                        AgentEvent::TurnCompleted {
                            turn_id: tid,
                            status: TurnCompletionStatus::Interrupted,
                            message: None,
                            stop_reason: Some("cancelled".into()),
                            error: None,
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
                } else if prompt == "ratelimit" {
                    let now = epoch_now_ms();
                    let reset_at_ms = now + 90_000;
                    let cred = CredentialBinding::Subscription {
                        account_id: "acct_live".into(),
                        plan_tier: Some("pro".into()),
                        windows: vec!["5h".into()],
                    };
                    let bucket_key =
                        effective_bucket_key("synthetic", "synthrt", &cred).expect("bucket");
                    let report = AgentUsageReport {
                        provider_family: "synthetic".into(),
                        model: "synth-pro".into(),
                        credential: cred,
                        tokens: DisjointTokenUsage {
                            uncached_input_tokens: 500,
                            output_tokens: 40,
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
                            latency_p50_ms: Some(30),
                            meta: None,
                        }],
                        extra: json!({}),
                    };
                    let mut failure =
                        TurnFailure::new(TurnFailureCode::QuotaBlocked, "5h quota exhausted");
                    failure.retryable = true;
                    emit_synth_event(
                        &peer,
                        &st,
                        &rsid,
                        Some(tid.clone()),
                        AgentEvent::TurnCompleted {
                            turn_id: tid,
                            status: TurnCompletionStatus::Failed,
                            message: None,
                            stop_reason: Some("rate_limited".into()),
                            error: Some(failure),
                            usage: Some(Box::new(report)),
                            checkpoint: None,
                        },
                    )
                    .await;
                } else {
                    emit_synth_event(
                        &peer,
                        &st,
                        &rsid,
                        Some(tid.clone()),
                        AgentEvent::TurnCompleted {
                            turn_id: tid,
                            status: TurnCompletionStatus::Completed,
                            message: Some("ok".into()),
                            stop_reason: Some("end_turn".into()),
                            error: None,
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
                }
            });
            Ok(json!({ "ok": true }))
        }
    });

    let st_steer = Arc::clone(&state);
    b = b.rpc_method(METHOD_RUNTIME_TURN_STEER, move |p: Value| {
        let st = Arc::clone(&st_steer);
        async move {
            let rsid = p["runtime_session_id"]
                .as_str()
                .ok_or_else(|| rpc_err("missing rsid"))?;
            let inp: SteerInput =
                serde_json::from_value(p["payload"].clone()).map_err(|e| rpc_err(e.to_string()))?;
            if let Some(s) = st.sessions.lock().unwrap().get_mut(rsid) {
                s.steers.push(inp.prompt);
            }
            Ok(json!({ "ok": true }))
        }
    });

    let st_cancel = Arc::clone(&state);
    b = b.rpc_method(METHOD_RUNTIME_TURN_CANCEL, move |p: Value| {
        let st = Arc::clone(&st_cancel);
        async move {
            let rsid = p["runtime_session_id"]
                .as_str()
                .ok_or_else(|| rpc_err("missing rsid"))?;
            let reason: CancelReason =
                serde_json::from_value(p.get("reason").cloned().unwrap_or_else(|| json!("user")))
                    .unwrap_or(CancelReason::UserRequested);
            if let Some(s) = st.sessions.lock().unwrap().get_mut(rsid) {
                s.cancels.push(reason);
            }
            Ok(json!({ "ok": true }))
        }
    });

    let st_reply = Arc::clone(&state);
    b = b.rpc_method(METHOD_RUNTIME_INTERACTION_REPLY, move |p: Value| {
        let st = Arc::clone(&st_reply);
        async move {
            let rsid = p["runtime_session_id"]
                .as_str()
                .ok_or_else(|| rpc_err("missing rsid"))?;
            let decision: InteractionDecision =
                serde_json::from_value(p["payload"].clone()).map_err(|e| rpc_err(e.to_string()))?;
            let mut g = st.sessions.lock().unwrap();
            let s = g.get_mut(rsid).ok_or_else(|| rpc_err("unknown rsid"))?;
            s.decisions.push(decision.clone());
            if let Some(tx) = s.waiters.remove(&decision.interaction_id) {
                let _ = tx.send(decision);
            }
            Ok(json!({ "ok": true }))
        }
    });

    b = b.rpc_method(METHOD_RUNTIME_SESSION_REVERT, move |p: Value| async move {
        let ckpt: SessionCheckpoint =
            serde_json::from_value(p["payload"].clone()).map_err(|e| rpc_err(e.to_string()))?;
        serde_json::to_value(ckpt).map_err(|e| rpc_err(e.to_string()))
    });

    let st_close = Arc::clone(&state);
    b = b.rpc_method(METHOD_RUNTIME_SESSION_CLOSE, move |p: Value| {
        let st = Arc::clone(&st_close);
        async move {
            if let Some(rsid) = p["runtime_session_id"].as_str() {
                st.sessions.lock().unwrap().remove(rsid);
            }
            Ok(json!({ "ok": true }))
        }
    });

    b = b.rpc_method(METHOD_RUNTIME_USAGE_SNAPSHOT, move |_p: Value| async move {
        serde_json::to_value(RuntimeUsageSnapshot::default()).map_err(|e| rpc_err(e.to_string()))
    });

    b
}

fn ensure_builtins_registered() {
    let st = synth_state();
    REGISTER_ONCE.call_once(move || {
        register_builtin_plugins(vec![
            BuiltinEntry::new(
                "agents",
                "impromptu-agents",
                Some(impromptu_agents::AGENTS_PLUGIN_TOML),
                |launch, r, w| async move {
                    impromptu_agents::run_plugin_io_with_env(r, w, &launch.spec.env).await
                },
            ),
            BuiltinEntry::new(
                "claude",
                "impromptu-claude",
                Some(include_str!("../../plugins/claude/plugin.toml")),
                |launch, r, w| async move {
                    impromptu_claude::run_plugin_io_with_scoped_secrets(
                        r,
                        w,
                        launch.spec.scoped_secrets,
                    )
                    .await
                },
            ),
            BuiltinEntry::new(
                "codex",
                "impromptu-codex",
                Some(include_str!("../../plugins/codex/plugin.toml")),
                |launch, r, w| async move {
                    impromptu_codex::run_plugin_io_with_scoped_secrets(
                        r,
                        w,
                        launch.spec.scoped_secrets,
                    )
                    .await
                },
            ),
            BuiltinEntry::new(
                "acp",
                "impromptu-acp",
                Some(include_str!("../../plugins/acp/plugin.toml")),
                |launch, r, w| async move {
                    impromptu_acp::run_plugin_io_with_scoped_secrets(
                        r,
                        w,
                        launch.spec.scoped_secrets,
                    )
                    .await
                },
            ),
            BuiltinEntry::new(
                "synthrt",
                "impromptu-synthrt",
                Some(SYNTH_PLUGIN_TOML),
                move |_launch, r, w| {
                    let st = Arc::clone(&st);
                    async move { build_synth_plugin(st).serve_io(r, w).await }
                },
            ),
        ]);
    });
}

async fn start_server(cfg: ServerConfig) -> Result<ServerHandle, String> {
    ensure_builtins_registered();
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    impromptu_ui::start_server(cfg).await
}

async fn http_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String, String) {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let has_origin = extra
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("origin") || k.eq_ignore_ascii_case("x-omit-origin"));
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if !matches!(method, "GET" | "HEAD") && !has_origin {
        headers.push(("Origin", origin.as_str()));
    }
    if body.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    for &(k, v) in extra {
        if !k.eq_ignore_ascii_case("x-omit-origin") {
            headers.push((k, v));
        }
    }
    let resp = raw_http(addr, method, path, &headers, body).await;
    (resp.status, resp.body().to_string(), resp.headers)
}

fn assert_no_store(headers: &str, label: &str) {
    let ok = headers.lines().any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("cache-control:") && lower.contains("no-store")
    });
    assert!(ok, "{label} missing Cache-Control: no-store: {headers}");
}

async fn wait_for_json<F>(addr: SocketAddr, path: &str, label: &str, pred: F) -> Value
where
    F: Fn(&Value) -> bool,
{
    let mut last = String::new();
    for _ in 0..80 {
        let (st, body, hdrs) = http_call(addr, "GET", path, &[], None).await;
        if st == 200 {
            assert_no_store(&hdrs, path);
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                if pred(&v) {
                    return v;
                }
            }
        }
        last = format!("status={st} body={body}");
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
    panic!("timed out waiting for {label} on {path}: {last}");
}

fn write_plugin_manifests(root: &std::path::Path) -> Vec<PathBuf> {
    let specs: &[(&str, &str)] = &[
        ("agents", impromptu_agents::AGENTS_PLUGIN_TOML),
        ("claude", include_str!("../../plugins/claude/plugin.toml")),
        ("codex", include_str!("../../plugins/codex/plugin.toml")),
        ("acp", include_str!("../../plugins/acp/plugin.toml")),
        ("synthrt", SYNTH_PLUGIN_TOML),
    ];
    let mut dirs = Vec::new();
    for (name, toml_src) in specs {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("plugin.toml"), toml_src).unwrap();
        dirs.push(d);
    }
    dirs
}

#[tokio::test]
async fn agents_rpc_opt_in_posture_auth_403_lifecycle_interactions_checkpoints_quota_and_sse() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let secret_store =
        Arc::new(SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false));
    let plugin_dirs = write_plugin_manifests(&tmp.path().join("plugins"));
    let paths_toml: String = plugin_dirs
        .iter()
        .map(|d| format!("\"{}\"", d.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!("[plugins]\npaths = [{paths_toml}]\n\n[plugins.agents]\nenabled = true\n"),
    )
    .unwrap();
    let setup_rt = PluginHostSetup {
        secret_store: Arc::clone(&secret_store),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(store.clone())),
    };
    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots(plugin_dirs)
        .with_plugin_setup(setup_rt);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    // 1. AC3 + EC4: claude, codex, acp are discovered with default_enabled=false, enabled=false,
    //    settings_group="agent_runtimes" ("Agent Runtimes"), and ZERO setup_required Inbox cards.
    let runtimes_init = wait_for_json(
        addr,
        "/api/agents/runtimes",
        "agents plugin online with builtin runtimes",
        |v| {
            v["agents_plugin_running"] == json!(true)
                && v["runtimes"]
                    .as_array()
                    .map(|a| a.len() >= 4)
                    .unwrap_or(false)
        },
    )
    .await;
    assert_eq!(runtimes_init["contract_group"], "agent_runtimes");
    assert_eq!(runtimes_init["contract_group_title"], "Agent Runtimes");
    for opt_in in ["claude", "codex", "acp"] {
        let row = runtimes_init["runtimes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["plugin_id"] == opt_in)
            .unwrap_or_else(|| panic!("missing builtin runtime {opt_in}: {runtimes_init}"));
        assert_eq!(row["default_enabled"], false, "{opt_in} must be opt-in");
        assert_eq!(
            row["enabled"], false,
            "{opt_in} must stay disabled by default"
        );
        assert_eq!(
            row["running"], false,
            "{opt_in} must not spawn when disabled"
        );
    }
    let setup_inbox: Vec<_> = store
        .node_query(NodeQuery {
            tags: vec![INBOX_NODE_KIND.into()],
            limit: None,
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .filter(|n| {
            n.body.get("inbox_kind").and_then(Value::as_str) == Some(INBOX_KIND_SETUP_REQUIRED)
                && n.body.get("status").and_then(Value::as_str) == Some("pending")
        })
        .collect();
    assert!(
        setup_inbox.is_empty(),
        "disabled opt-in runtimes must emit 0 setup_required Inbox cards, got {setup_inbox:?}"
    );

    // Settings endpoint groups [contracts] agent_runtime = 1 plugins under "Agent Runtimes".
    let (st_set, set_body, _) = http_call(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st_set, 200, "GET /api/settings: {set_body}");
    let set_json: Value = serde_json::from_str(&set_body).unwrap();
    for opt_in in ["claude", "codex", "acp"] {
        let sec = set_json["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["plugin"] == opt_in)
            .unwrap_or_else(|| panic!("missing settings section for {opt_in}"));
        assert_eq!(sec["contractGroup"], "agent_runtimes");
        assert_eq!(sec["contractGroupTitle"], "Agent Runtimes");
    }

    // Write-only secret stored for claude never leaks in /api/agents/runtimes or /api/plugins/setup.
    let secret_val = "synth-test-token-never-echo-778899";
    let (st_put, put_body, put_hdrs) = http_call(
        addr,
        "PUT",
        "/api/plugins/claude/secrets",
        &[],
        Some(&json!({ "key": "ANTHROPIC_API_KEY", "value": secret_val }).to_string()),
    )
    .await;
    assert_eq!(st_put, 200, "PUT secret: {put_body}");
    assert_no_store(&put_hdrs, "PUT secret");
    assert!(!put_body.contains(secret_val));
    let (st_get_sec, _, _) = http_call(addr, "GET", "/api/plugins/claude/secrets", &[], None).await;
    assert_eq!(
        st_get_sec, 405,
        "GET secrets must stay unmounted (write-only)"
    );
    let (st_rt_probe, rt_probe_body, rt_probe_hdrs) =
        http_call(addr, "GET", "/api/agents/runtimes?probe=true", &[], None).await;
    assert_eq!(st_rt_probe, 200);
    assert_no_store(&rt_probe_hdrs, "GET /api/agents/runtimes?probe=true");
    assert!(
        !rt_probe_body.contains(secret_val),
        "plaintext secret leaked in /api/agents/runtimes"
    );

    // 2. AC1 + EC1: Fail-closed human-only / CSRF / taint / agent-token 403 checks on mutations.
    let agent_tok = srv
        .mint_turn_token(TurnTokenSpec::new("turn-1", "agent:worker-untrusted"))
        .expect("mint agent turn token");
    assert!(srv.mark_turn_tainted("turn-1"));
    // Tainted GET also fails closed (403 + no-store).
    for get_route in [
        "/api/agents/runtimes",
        "/api/agents/sessions",
        "/api/agents/interactions",
        "/api/agents/quota",
    ] {
        let (st_tg, _, htg) =
            http_call(addr, "GET", get_route, &[("x-imp-tainted", "1")], None).await;
        assert_eq!(st_tg, 403, "tainted GET must be 403 on {get_route}");
        assert_no_store(&htg, get_route);
    }
    let mutation_routes = [
        (
            "/api/agents/sessions",
            json!({ "mode": "open", "agent_id": "synthrt" }),
        ),
        ("/api/agents/sessions/s1/turn", json!({ "prompt": "hi" })),
        ("/api/agents/sessions/s1/steer", json!({ "text": "stop" })),
        ("/api/agents/sessions/s1/cancel", json!({})),
        (
            "/api/agents/sessions/s1/revert",
            json!({ "checkpoint_id": "c1" }),
        ),
        ("/api/agents/sessions/s1/close", json!({})),
        ("/api/agents/sessions/s1/quota-wake/cancel", json!({})),
        (
            "/api/agents/interactions/ix-1/reply",
            json!({ "verdict": "deny" }),
        ),
    ];
    for (route, payload) in &mutation_routes {
        let body_s = payload.to_string();
        // Cross-site Origin -> 403
        let (st_evil, _, h1) = http_call(
            addr,
            "POST",
            route,
            &[("Origin", "https://evil.example")],
            Some(&body_s),
        )
        .await;
        assert_eq!(st_evil, 403, "cross-site Origin must be 403 on {route}");
        assert_no_store(&h1, route);

        // Sec-Fetch-Site: cross-site -> 403
        let (st_sfs, _, h2) = http_call(
            addr,
            "POST",
            route,
            &[("x-omit-origin", "1"), ("Sec-Fetch-Site", "cross-site")],
            Some(&body_s),
        )
        .await;
        assert_eq!(
            st_sfs, 403,
            "Sec-Fetch-Site: cross-site must be 403 on {route}"
        );
        assert_no_store(&h2, route);

        // Tainted caller -> 403
        let (st_taint, _, h3) = http_call(
            addr,
            "POST",
            route,
            &[("x-impromptu-tainted", "true")],
            Some(&body_s),
        )
        .await;
        assert_eq!(st_taint, 403, "tainted caller must be 403 on {route}");
        assert_no_store(&h3, route);

        // Tainted turn token -> 403
        let (st_tok, _, h3b) = http_call(
            addr,
            "POST",
            route,
            &[("x-imp-turn-token", agent_tok.as_str())],
            Some(&body_s),
        )
        .await;
        assert_eq!(st_tok, 403, "tainted turn token must be 403 on {route}");
        assert_no_store(&h3b, route);

        // Non-human agent principal & webmcp source -> 403
        for (k, v) in [
            ("x-impromptu-principal", "agent:worker-untrusted"),
            ("x-impromptu-source", "webmcp"),
            ("x-impromptu-provenance", "untrusted_data"),
        ] {
            let (st_agent, _, h4) = http_call(addr, "POST", route, &[(k, v)], Some(&body_s)).await;
            assert_eq!(st_agent, 403, "{k}={v} must be 403 on {route}");
            assert_no_store(&h4, route);
        }
    }

    // 3. Enable synthrt through the exact real UI route (POST /api/plugins/{id}/enable +
    //    PATCH /api/settings plugins.groups.{id}.enabled = true) and drive every /api/agents/* route!
    let base_hash = set_json["file"]["baseHash"]
        .as_str()
        .expect("settings file.baseHash");
    let (st_en_set, en_set_body, _) = http_call(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(
            &json!({
                "baseHash": base_hash,
                "ops": [{ "op": "set", "path": "plugins.synthrt.enabled", "value": true }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        st_en_set, 200,
        "PATCH /api/settings enable synthrt: {en_set_body}"
    );
    let (st_tog, tog_body, _) = http_call(
        addr,
        "POST",
        "/api/plugins/synthrt/toggle",
        &[],
        Some(&json!({ "enabled": true }).to_string()),
    )
    .await;
    assert_eq!(st_tog, 200, "POST /api/plugins/synthrt/toggle: {tog_body}");

    let rt_live = wait_for_json(
        addr,
        "/api/agents/runtimes",
        "synthrt running & synced",
        |v| {
            v["runtimes"]
                .as_array()
                .and_then(|arr| arr.iter().find(|r| r["plugin_id"] == "synthrt"))
                .map(|r| {
                    r["running"] == json!(true)
                        && r["registered"] == json!(true)
                        && r["setup"]["state"] == json!("ready")
                        && r["runtime_id"] == json!("synthrt")
                })
                .unwrap_or(false)
        },
    )
    .await;
    let synth_row = rt_live["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["plugin_id"] == "synthrt")
        .unwrap();
    assert_eq!(synth_row["capabilities"]["revert"], true);
    assert_eq!(synth_row["default_preset"]["model"], "synth-pro");
    assert_eq!(synth_row["models"], json!(["synth-pro"]));

    // Open session in isolated workspace directory.
    let ws = tmp.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("app.rs"), b"fn main() { println!(\"v0\"); }\n").unwrap();

    let (st_open, open_body, open_hdrs) = http_call(
        addr,
        "POST",
        "/api/agents/sessions",
        &[],
        Some(
            &json!({
                "mode": "open",
                "agent_id": "synthrt",
                "cwd": ws.to_string_lossy(),
                "model_override": "synth-pro"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        st_open, 201,
        "POST /api/agents/sessions (open): {open_body}"
    );
    assert_no_store(&open_hdrs, "POST /api/agents/sessions");
    let opened: Value = serde_json::from_str(&open_body).unwrap();
    let sid = opened["session"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_string();

    // Open live SSE subscription before starting turn 1.
    let mut sse_stream = TcpStream::connect(addr).await.expect("connect sse");
    let sse_req = format!(
        "GET /api/agents/sessions/{sid}/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: text/event-stream\r\n\r\n",
        addr.port()
    );
    sse_stream.write_all(sse_req.as_bytes()).await.unwrap();

    // GET /api/agents/sessions lists the newly opened session.
    let (st_list, list_body, list_hdrs) =
        http_call(addr, "GET", "/api/agents/sessions", &[], None).await;
    assert_eq!(st_list, 200, "GET /api/agents/sessions: {list_body}");
    assert_no_store(&list_hdrs, "GET /api/agents/sessions");
    let listed: Value = serde_json::from_str(&list_body).unwrap();
    assert!(listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["session_id"] == sid));

    // Turn 1 + Turn 2 mutate app.rs and create extra.txt, capturing deterministic checkpoints.
    for (p, expected) in [("write:app.rs=v1\n", "v1\n"), ("write:app.rs=v2\n", "v2\n")] {
        let (st_t, tb, th) = http_call(
            addr,
            "POST",
            &format!("/api/agents/sessions/{sid}/turn"),
            &[],
            Some(&json!({ "prompt": p, "wait": true }).to_string()),
        )
        .await;
        assert_eq!(st_t, 200, "POST turn ({p}): {tb}");
        assert_no_store(&th, "POST turn");
        assert_eq!(fs::read_to_string(ws.join("app.rs")).unwrap(), expected);
    }

    // Verify SSE stream emitted no-store headers and live agent.event data frames.
    let mut sse_buf = vec![0_u8; 8192];
    let mut sse_acc = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(n)) =
            tokio::time::timeout(Duration::from_millis(250), sse_stream.read(&mut sse_buf)).await
        {
            if n == 0 {
                break;
            }
            sse_acc.push_str(&String::from_utf8_lossy(&sse_buf[..n]));
            if sse_acc.contains("wrote app.rs=v1") {
                break;
            }
        }
    }
    assert!(
        sse_acc.to_ascii_lowercase().contains("text/event-stream"),
        "SSE must return text/event-stream: {sse_acc}"
    );
    assert!(
        sse_acc.contains("wrote app.rs=v1"),
        "SSE must deliver live turn event payload: {sse_acc}"
    );
    drop(sse_stream);

    // Checkpoints list & atomic file-level revert back to turn-1 checkpoint ("v1\n").
    let (st_ck, ck_body, ck_hdrs) = http_call(
        addr,
        "GET",
        &format!("/api/agents/sessions/{sid}/checkpoints"),
        &[],
        None,
    )
    .await;
    assert_eq!(st_ck, 200, "GET checkpoints: {ck_body}");
    assert_no_store(&ck_hdrs, "GET checkpoints");
    let ck_json: Value = serde_json::from_str(&ck_body).unwrap();
    let ckpt1_id = ck_json["checkpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["turn_seq"] == json!(1))
        .and_then(|c| c["checkpoint_id"].as_str())
        .unwrap_or_else(|| panic!("missing turn_seq=1 checkpoint: {ck_body}"))
        .to_string();

    let ckpt2_id = ck_json["checkpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["turn_seq"] == json!(2))
        .and_then(|c| c["checkpoint_id"].as_str())
        .unwrap_or_else(|| panic!("missing turn_seq=2 checkpoint: {ck_body}"))
        .to_string();

    // Missing checkpoint returns exact 404 not_found without corrupting workspace.
    let (st_bad_rev, bad_rev_body, _) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/revert"),
        &[],
        Some(&json!({ "checkpoint_id": "ckpt-missing" }).to_string()),
    )
    .await;
    assert_eq!(
        st_bad_rev, 404,
        "missing checkpoint must return 404: {bad_rev_body}"
    );
    let bad_rev_json: Value = serde_json::from_str(&bad_rev_body).unwrap();
    assert_eq!(bad_rev_json["code"], json!("not_found"), "{bad_rev_body}");
    assert_eq!(fs::read_to_string(ws.join("app.rs")).unwrap(), "v2\n");

    let (st_rev, rev_body, rev_hdrs) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/revert"),
        &[],
        Some(&json!({ "checkpoint_id": ckpt1_id }).to_string()),
    )
    .await;
    assert_eq!(st_rev, 200, "POST revert: {rev_body}");
    assert_no_store(&rev_hdrs, "POST revert");
    assert_eq!(
        fs::read_to_string(ws.join("app.rs")).unwrap(),
        "v1\n",
        "POST /revert must atomically restore turn-1 file contents"
    );

    // Reverting to the now-superseded turn-2 checkpoint returns exact 409 superseded.
    let (st_sup, sup_body, _) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/revert"),
        &[],
        Some(&json!({ "checkpoint_id": ckpt2_id }).to_string()),
    )
    .await;
    assert_eq!(
        st_sup, 409,
        "superseded checkpoint must return 409: {sup_body}"
    );
    let sup_json: Value = serde_json::from_str(&sup_body).unwrap();
    assert_eq!(sup_json["code"], json!("superseded"), "{sup_body}");
    assert_eq!(fs::read_to_string(ws.join("app.rs")).unwrap(), "v1\n");

    // Reverting another session to `sid`'s checkpoint returns exact 403 ownership_mismatch.
    let ws_other = tmp.path().join("workspace_other");
    fs::create_dir_all(&ws_other).unwrap();
    fs::write(ws_other.join("other.rs"), b"keep\n").unwrap();
    let (st_other, other_body, _) = http_call(
        addr,
        "POST",
        "/api/agents/sessions",
        &[],
        Some(
            &json!({
                "mode": "open",
                "agent_id": "synthrt",
                "cwd": ws_other.to_string_lossy()
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(st_other, 201, "POST open other session: {other_body}");
    let other_json: Value = serde_json::from_str(&other_body).unwrap();
    let other_sid = other_json["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (st_own, own_body, _) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{other_sid}/revert"),
        &[],
        Some(&json!({ "checkpoint_id": ckpt1_id }).to_string()),
    )
    .await;
    assert_eq!(
        st_own, 403,
        "foreign checkpoint must return 403: {own_body}"
    );
    let own_json: Value = serde_json::from_str(&own_body).unwrap();
    assert_eq!(own_json["code"], json!("ownership_mismatch"), "{own_body}");
    assert_eq!(
        fs::read_to_string(ws_other.join("other.rs")).unwrap(),
        "keep\n"
    );
    let (st_other_cl, other_cl_body, _) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{other_sid}/close"),
        &[],
        Some("{}"),
    )
    .await;
    assert_eq!(st_other_cl, 200, "close other session: {other_cl_body}");

    // Exercise ALL 5 interaction reply verdicts through InboxBroker!
    let interaction_cases: &[(&str, Value, InteractionVerdict)] = &[
        (
            "allow_case",
            json!({ "verdict": "allow_once" }),
            InteractionVerdict::AllowOnce,
        ),
        (
            "always_case",
            json!({ "verdict": "always_allow" }),
            InteractionVerdict::AlwaysAllow,
        ),
        (
            "deny_case",
            json!({ "verdict": "deny", "reason": "unsafe target" }),
            InteractionVerdict::Deny,
        ),
        (
            "question",
            json!({ "verdict": "answer", "answers": { "q1": ["canary"] } }),
            InteractionVerdict::Answer,
        ),
        (
            "elicitation",
            json!({ "verdict": "accept", "content": { "ticket": "IMP-42" } }),
            InteractionVerdict::Accept,
        ),
    ];
    for (kind, reply_body, expected_verdict) in interaction_cases {
        let (st_it, it_body, _) = http_call(
            addr,
            "POST",
            &format!("/api/agents/sessions/{sid}/turn"),
            &[],
            Some(&json!({ "prompt": format!("interact:{kind}") }).to_string()),
        )
        .await;
        assert!(
            st_it == 200 || st_it == 202,
            "start interact:{kind}: status={st_it} body={it_body}"
        );
        let ix_list = wait_for_json(
            addr,
            &format!("/api/agents/interactions?session_id={sid}"),
            &format!("pending interaction {kind}"),
            |v| {
                v["interactions"]
                    .as_array()
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
            },
        )
        .await;
        let iid = ix_list["interactions"][0]["request"]["interaction_id"]
            .as_str()
            .or_else(|| ix_list["interactions"][0]["interaction_id"].as_str())
            .unwrap_or_else(|| panic!("missing interaction_id: {ix_list}"))
            .to_string();

        let (st_rep, rep_body, rep_hdrs) = http_call(
            addr,
            "POST",
            &format!("/api/agents/interactions/{iid}/reply"),
            &[],
            Some(&reply_body.to_string()),
        )
        .await;
        assert_eq!(
            st_rep, 200,
            "POST /api/agents/interactions/{iid}/reply ({kind}): {rep_body}"
        );
        assert_no_store(&rep_hdrs, "POST interaction reply");

        // Wait for session to return Ready before next interaction.
        let _ = wait_for_json(
            addr,
            &format!("/api/agents/sessions/{sid}"),
            &format!("session ready after {kind}"),
            |v| v["session"]["status"] == json!("ready"),
        )
        .await;
        let recorded = synth_state()
            .sessions
            .lock()
            .unwrap()
            .values()
            .flat_map(|s| s.decisions.iter().map(|d| d.verdict))
            .any(|v| v == *expected_verdict);
        assert!(
            recorded,
            "runtime must receive verdict {expected_verdict:?}"
        );
    }

    // Steer + Cancel on a held active turn.
    let (st_hold, hold_body, _) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/turn"),
        &[],
        Some(&json!({ "prompt": "hold" }).to_string()),
    )
    .await;
    assert!(st_hold == 200 || st_hold == 202, "hold turn: {hold_body}");
    let (st_steer, steer_body, steer_hdrs) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/steer"),
        &[],
        Some(&json!({ "prompt": "focus on tests" }).to_string()),
    )
    .await;
    assert_eq!(st_steer, 200, "POST steer: {steer_body}");
    assert_no_store(&steer_hdrs, "POST steer");
    let (st_can, can_body, can_hdrs) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/cancel"),
        &[],
        Some(&json!({ "reason": "user_requested" }).to_string()),
    )
    .await;
    assert_eq!(st_can, 200, "POST cancel: {can_body}");
    assert_no_store(&can_hdrs, "POST cancel");
    let _ = wait_for_json(
        addr,
        &format!("/api/agents/sessions/{sid}"),
        "session settled after cancel",
        |v| v["session"]["status"] != json!("running"),
    )
    .await;

    // Rate-limit turn -> GET /api/agents/quota exposes unified effective_bucket_key + reset_at_ms
    // + single deduped auto-resume wake; quota-wake/cancel clears it cleanly.
    let (st_rl, rl_body, _) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/turn"),
        &[],
        Some(&json!({ "prompt": "ratelimit", "wait": true }).to_string()),
    )
    .await;
    assert_eq!(st_rl, 200, "POST ratelimit turn: {rl_body}");

    let (st_q, q_body, q_hdrs) = http_call(addr, "GET", "/api/agents/quota", &[], None).await;
    assert_eq!(st_q, 200, "GET /api/agents/quota: {q_body}");
    assert_no_store(&q_hdrs, "GET /api/agents/quota");
    let q_json: Value = serde_json::from_str(&q_body).unwrap();
    let has_bucket = q_json.to_string().contains("synthrt:sub:acct_live:5h");
    assert!(
        has_bucket,
        "GET /api/agents/quota must include unified effective_bucket_key: {q_body}"
    );
    let active_wakes = q_json["auto_resumes"]
        .as_array()
        .or_else(|| q_json["quota_wakes"].as_array())
        .or_else(|| q_json["wakes"].as_array())
        .unwrap_or_else(|| panic!("missing wakes array in /api/agents/quota: {q_body}"));
    let my_wakes: Vec<_> = active_wakes
        .iter()
        .filter(|w| w["session_id"] == sid && w["status"] == json!("active"))
        .collect();
    assert_eq!(my_wakes.len(), 1, "expected 1 scheduled wake: {q_body}");
    assert!(my_wakes[0]["reset_at_ms"].as_i64().unwrap_or(0) > 0);

    // P1.1: verify built-in `agents` shares the server's real file-backed Store (via
    // `launch.spec.env` IMP_STORE_PATH), not an ephemeral in-memory store.
    let persisted_sessions = store
        .node_query(NodeQuery {
            tags: vec![impromptu_agents::NODE_KIND_AGENT_SESSION.to_string()],
            ..Default::default()
        })
        .expect("query agent_session");
    assert!(
        persisted_sessions
            .iter()
            .any(|n| n.body.get("session_id").and_then(Value::as_str) == Some(sid.as_str())),
        "agent_session '{sid}' must persist in server Store"
    );
    let persisted_ckpts = store
        .node_query(NodeQuery {
            tags: vec![impromptu_agents::NODE_KIND_AGENT_CHECKPOINT.to_string()],
            ..Default::default()
        })
        .expect("query agent_checkpoint");
    assert!(
        persisted_ckpts.iter().any(|n| {
            n.body.get("session_id").and_then(Value::as_str) == Some(sid.as_str())
                && n.body.get("checkpoint_id").and_then(Value::as_str) == Some(ckpt1_id.as_str())
        }),
        "agent_checkpoint '{ckpt1_id}' must persist in server Store"
    );
    let persisted_triggers = store
        .node_query(NodeQuery {
            tags: vec![impromptu_agents::NODE_KIND_CRON_TRIGGER.to_string()],
            ..Default::default()
        })
        .expect("query cron_trigger");
    assert!(
        persisted_triggers.iter().any(|n| {
            n.body.get("target_session_id").and_then(Value::as_str) == Some(sid.as_str())
        }),
        "cron_trigger quota wake for '{sid}' must persist in server Store"
    );

    let (st_wc, wc_body, wc_hdrs) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/quota-wake/cancel"),
        &[],
        Some("{}"),
    )
    .await;
    assert_eq!(st_wc, 200, "POST quota-wake/cancel: {wc_body}");
    assert_no_store(&wc_hdrs, "POST quota-wake/cancel");

    // Resume + Fork + Close round-trip cleanly.
    let (st_res, res_body, _) = http_call(
        addr,
        "POST",
        "/api/agents/sessions",
        &[],
        Some(&json!({ "mode": "resume", "session_id": sid }).to_string()),
    )
    .await;
    assert_eq!(st_res, 200, "POST sessions (resume): {res_body}");

    let (st_fork, fork_body, _) = http_call(
        addr,
        "POST",
        "/api/agents/sessions",
        &[],
        Some(&json!({ "mode": "fork", "parent_session_id": sid }).to_string()),
    )
    .await;
    assert_eq!(st_fork, 201, "POST sessions (fork): {fork_body}");
    let fork_json: Value = serde_json::from_str(&fork_body).unwrap();
    let fork_sid = fork_json["session"]["session_id"].as_str().unwrap();
    assert_ne!(fork_sid, sid);

    for close_id in [fork_sid, sid.as_str()] {
        let (st_cl, cl_body, cl_hdrs) = http_call(
            addr,
            "POST",
            &format!("/api/agents/sessions/{close_id}/close"),
            &[],
            Some("{}"),
        )
        .await;
        assert_eq!(st_cl, 200, "POST close ({close_id}): {cl_body}");
        assert_no_store(&cl_hdrs, "POST close");
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn standing_peer_runtime_lead_auto_starts_at_boot_handles_interaction_and_resumes() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let store = open_store_path(&db).expect("open store");
    let secret_store =
        Arc::new(SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false));
    let plugin_dirs = write_plugin_manifests(&tmp.path().join("plugins"));
    let paths_toml: String = plugin_dirs
        .iter()
        .map(|d| format!("\"{}\"", d.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"
[plugins]
paths = [{paths_toml}]

[plugins.agents]
enabled = true
file_checkpoints_enabled = false

[plugins.synthrt]
enabled = true

[agents.synth-lead-profile]
runtime = "synthrt"
display_name = "Synth Lead"
mcp_capabilities = ["store", "swarm", "tasks"]

[agents.synth-lead-profile.tool_policy]
two_way = "allow"

[deploy.synth-lead]
type = "synth-lead-profile"
principal = "synth-lead"
handles = ["role:lead", "type:synth-lead-profile"]
leads = ["imp::sandbox"]
cwd = "{}"
lifecycle = "standing"
restart = {{ policy = "on_failure", min_backoff_ms = 50, max_backoff_ms = 500 }}
"#,
            work.display()
        ),
    )
    .unwrap();

    let make_cfg = || {
        let setup_rt = PluginHostSetup {
            secret_store: Arc::clone(&secret_store),
            probe: Arc::new(HostSetupProbe::default()),
            executor: Arc::new(HostRecipeExecutor),
            inbox_store: Some(Arc::new(store.clone())),
        };
        let mut cfg = ServerConfig::new(&db)
            .with_config_path(&cfg_path)
            .with_builtin_plugin_roots(plugin_dirs.clone())
            .with_plugin_setup(setup_rt);
        cfg.port = 0;
        cfg.hot_reload = false;
        cfg
    };

    let srv = start_server(make_cfg()).await.expect("start server");
    let addr = srv.addr();

    // Wait for boot auto-start directly via Store WITHOUT visiting /?view=runtimes or
    // /api/agents/runtimes.
    let mut actor = None;
    for _ in 0..160 {
        if let Ok(Some(n)) = store.node_get("agent:synth-lead") {
            if n.body["meta"]["session_id"].is_string()
                && n.body["meta"]["runtime_session_id"].is_string()
                && !n.has_tag("offline")
            {
                actor = Some(n);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let actor = actor.expect("standing peer lead must auto-start at boot without UI visit");
    for tag in ["actor", "agent", "standing", "role:lead", "runtime:synthrt"] {
        assert!(actor.has_tag(tag), "missing {tag} in {:?}", actor.tags);
    }
    assert!(!actor.tags.iter().any(|t| t == "ephemeral" || t.starts_with("ephemeral_for:")));
    assert_eq!(actor.body["spec"]["keep_alive"], true);
    assert_eq!(actor.body["meta"]["lifecycle"], "standing");
    let sid = actor.body["meta"]["session_id"].as_str().unwrap().to_string();
    let rsid = actor.body["meta"]["runtime_session_id"].as_str().unwrap().to_string();

    // Accidental UI close on an active standing session fails closed with 409.
    let (st_cl, cl_body, cl_hdrs) = http_call(
        addr,
        "POST",
        &format!("/api/agents/sessions/{sid}/close"),
        &[],
        Some("{}"),
    )
    .await;
    assert_eq!(st_cl, 409, "expected 409 closing active standing session: {cl_body}");
    assert_no_store(&cl_hdrs, "POST standing close");

    // Exercise live MCP `store_reply(waiting_on)` + `set_waiting_on` end-to-end through the
    // `host/agent_waiting` relay into `plugins/swarm::waiting` (zero waiting policy in L1).
    let (mcp_mount, mcp_bridges, synth_peer_slot) = {
        let st = synth_state();
        let g = st.sessions.lock().unwrap();
        let s = g.get(&rsid).expect("synth session recorded");
        let mount = s
            .mcp_mounts
            .iter()
            .find(|m| m.name == impromptu_agents::IMPROMPTU_MCP_MOUNT_NAME)
            .cloned()
            .expect("impromptu MCP mount attached");
        (mount, s.bridges.clone(), s.peer.clone())
    };
    let mcp_url = match &mcp_mount.transport {
        impromptu_agents::wire::McpMountTransport::StreamableHttp { url } => url.clone(),
        other => panic!("expected StreamableHttp MCP mount, got {other:?}"),
    };
    let mcp_rest = mcp_url.strip_prefix("http://").expect("http:// loopback MCP URL");
    let (mcp_host, mcp_path_tail) = mcp_rest.split_once('/').expect("MCP URL path");
    let mcp_addr: SocketAddr = mcp_host.parse().expect("MCP SocketAddr");
    let mcp_path = format!("/{mcp_path_tail}");
    let mcp_token = impromptu_agents::read_loopback_mcp_bearer_token(&mcp_mount, mcp_bridges.as_ref())
        .expect("read MCP bearer token")
        .expect("MCP bearer token present");
    let mcp_auth = format!("Bearer {}", mcp_token.as_str());
    let mcp_call = |tool: &str, arguments: Value| {
        let path = mcp_path.clone();
        let auth = mcp_auth.clone();
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        })
        .to_string();
        async move {
            let (st, body, _) = http_call(
                mcp_addr,
                "POST",
                &path,
                &[("x-omit-origin", "1"), ("Authorization", auth.as_str())],
                Some(&payload),
            )
            .await;
            assert_eq!(st, 200, "MCP tools/call HTTP {st}: {body}");
            serde_json::from_str::<Value>(&body).expect("MCP JSON response")
        }
    };
    let mcp_ok = |resp: Value, label: &str| -> Value {
        assert!(resp.get("error").is_none(), "{label} error: {resp}");
        assert_ne!(resp["result"]["isError"], json!(true), "{label} isError: {resp}");
        resp["result"]["structuredContent"].clone()
    };

    // Non-`agents` plugin cannot invoke `host/agent_waiting`.
    let synth_peer = synth_peer_slot.wait().await.expect("synthrt RPC peer");
    let unauth_err = synth_peer
        .call(
            impromptu_agents::METHOD_HOST_AGENT_WAITING,
            json!({
                "op": "plan_initial",
                "caller": "agent:synth-lead",
                "node_id": "msg-unauth",
                "targets": ["human:owner"],
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("non-agents plugin must be denied host/agent_waiting");
    assert!(
        unauth_err.to_string().contains("not authorized"),
        "unexpected error: {unauth_err}"
    );

    let reply = mcp_ok(
        mcp_call(
            "store_reply",
            json!({
                "body": "Should we roll out to canary first?",
                "to": ["human:owner"],
                "waiting_on": ["human:owner"],
            }),
        )
        .await,
        "store_reply waiting_on",
    );
    let reply_id = reply["message_id"].as_str().unwrap().to_string();
    let reply_node = store.node_get(&reply_id).unwrap().unwrap();
    assert_eq!(reply_node.owner, "agent:synth-lead");
    assert_eq!(reply_node.body["author"], "agent:synth-lead");
    assert!(reply_node.has_tag("channel:main"), "{:?}", reply_node.tags);
    assert!(reply_node.has_tag("waiting:human:owner"), "{:?}", reply_node.tags);
    let evs = store.events_since(0, Some(200)).unwrap();
    assert!(evs.iter().any(|e| e.kind == "message" && e.payload["message_id"] == reply_id));
    assert!(evs.iter().any(|e| {
        e.kind == "wait.opened"
            && e.target == reply_id
            && e.payload["wait_target"] == "human:owner"
    }));

    // Invalid `waiting_on` fails closed without committing an orphan message.
    let msgs_before = store
        .node_query(NodeQuery { tags: vec!["message".into()], ..Default::default() })
        .unwrap()
        .len();
    let bad_reply = mcp_call(
        "store_reply",
        json!({ "body": "Must not persist", "waiting_on": ["bad"] }),
    )
    .await;
    assert!(bad_reply.get("error").is_some() || bad_reply["result"]["isError"] == true, "{bad_reply}");
    assert_eq!(
        store
            .node_query(NodeQuery { tags: vec!["message".into()], ..Default::default() })
            .unwrap()
            .len(),
        msgs_before
    );

    // Empty `waiting_on: []` emits no `waiting:*` tags.
    let empty_reply = mcp_ok(
        mcp_call("store_reply", json!({ "body": "Standalone update", "waiting_on": [] })).await,
        "store_reply empty waiting_on",
    );
    let empty_node = store.node_get(empty_reply["message_id"].as_str().unwrap()).unwrap().unwrap();
    assert!(!empty_node.tags.iter().any(|t| t.starts_with("waiting:")));

    // `set_waiting_on`: add, stale CAS, attention_reason gating, remove, clear.
    let set_res = mcp_ok(
        mcp_call(
            "set_waiting_on",
            json!({
                "node_id": reply_id,
                "add": ["role:reviewer"],
                "attention_reason": "decision",
                "reason": "needs rollout approval",
                "expected_version": reply_node.version,
            }),
        )
        .await,
        "set_waiting_on add",
    );
    assert_eq!(set_res["changed"], true);
    let after_add = store.node_get(&reply_id).unwrap().unwrap();
    assert!(after_add.has_tag("waiting:human:owner"));
    assert!(after_add.has_tag("waiting:role:reviewer"));
    assert!(after_add.has_tag("attention:decision"));

    let stale = mcp_call(
        "set_waiting_on",
        json!({ "node_id": reply_id, "clear": true, "expected_version": reply_node.version }),
    )
    .await;
    assert!(stale.get("error").is_some() || stale["result"]["isError"] == true, "{stale}");

    let bad_attn = mcp_call(
        "set_waiting_on",
        json!({
            "node_id": reply_id,
            "set": ["role:reviewer"],
            "attention_reason": "review",
        }),
    )
    .await;
    assert!(bad_attn.get("error").is_some() || bad_attn["result"]["isError"] == true, "{bad_attn}");

    let _ = mcp_ok(
        mcp_call(
            "set_waiting_on",
            json!({ "node_id": reply_id, "remove": ["human:owner"], "reason": "answered" }),
        )
        .await,
        "set_waiting_on remove",
    );
    let after_rm = store.node_get(&reply_id).unwrap().unwrap();
    assert!(!after_rm.has_tag("waiting:human:owner"));
    assert!(!after_rm.has_tag("attention:decision"));
    assert!(after_rm.has_tag("waiting:role:reviewer"));

    let _ = mcp_ok(
        mcp_call("set_waiting_on", json!({ "node_id": reply_id, "clear": true })).await,
        "set_waiting_on clear",
    );
    let after_clear = store.node_get(&reply_id).unwrap().unwrap();
    assert!(!after_clear.tags.iter().any(|t| t.starts_with("waiting:")));
    let evs2 = store.events_since(0, Some(500)).unwrap();
    assert!(evs2.iter().any(|e| {
        e.kind == "wait.resolved"
            && e.target == reply_id
            && e.payload["wait_target"] == "human:owner"
    }));

    // Emit wake triggering a mid-turn Inbox interaction, queue a second wake, and reply over HTTP.
    let human = impromptu_store::Caller::human("owner").unwrap();
    let _w1 = store
        .emit_event(
            &human,
            "wake.deliver",
            "agent:synth-lead",
            Some(json!({ "actor": "human:owner", "reason": "human_post", "summary": "SYNTH_INTERACT_ALLOW" })),
        )
        .unwrap();
    let ix_list = wait_for_json(
        addr,
        &format!("/api/agents/interactions?session_id={sid}"),
        "standing mid-turn interaction",
        |v| v["interactions"].as_array().is_some_and(|a| !a.is_empty()),
    )
    .await;
    let iid = ix_list["interactions"][0]["request"]["interaction_id"]
        .as_str()
        .or_else(|| ix_list["interactions"][0]["interaction_id"].as_str())
        .unwrap()
        .to_string();
    let w2 = store
        .emit_event(
            &human,
            "wake.deliver",
            "agent:synth-lead",
            Some(json!({ "actor": "human:owner", "reason": "mention", "summary": "follow-up" })),
        )
        .unwrap();
    let (st_rep, rep_body, _) = http_call(
        addr,
        "POST",
        &format!("/api/agents/interactions/{iid}/reply"),
        &[],
        Some(&json!({ "verdict": "allow_once" }).to_string()),
    )
    .await;
    assert_eq!(st_rep, 200, "interaction reply failed: {rep_body}");

    let mut consumed = false;
    for _ in 0..160 {
        if let Ok(Some(n)) = store.node_get("agent:synth-lead") {
            if n.body["meta"]["consumed_wake_seq"] == json!(w2.seq)
                && n.body["meta"].get("active_turn").is_none()
            {
                assert_eq!(n.body["meta"]["session_id"], sid);
                assert_eq!(n.body["meta"]["runtime_session_id"], rsid);
                consumed = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(consumed, "both wakes must drain on the same standing session: {:?}", store.node_get("agent:synth-lead"));

    srv.shutdown().await;
    let mut went_offline = false;
    for _ in 0..60 {
        if store
            .node_get("agent:synth-lead")
            .ok()
            .flatten()
            .is_some_and(|n| n.has_tag("offline"))
        {
            went_offline = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(went_offline, "standing actor must be marked offline on shutdown: {:?}", store.node_get("agent:synth-lead"));

    // Restart server -> auto-resumes same session_id and runtime_session_id.
    let srv2 = start_server(make_cfg()).await.expect("restart server");
    let mut resumed = false;
    for _ in 0..160 {
        if let Ok(Some(n)) = store.node_get("agent:synth-lead") {
            if !n.has_tag("offline")
                && n.body["meta"]["session_id"] == sid
                && n.body["meta"]["runtime_session_id"] == rsid
            {
                resumed = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(resumed, "standing actor must auto-resume same session on restart: {:?}", store.node_get("agent:synth-lead"));
    srv2.shutdown().await;
}

#[tokio::test]
async fn concurrent_claude_codex_acp_e2e_isolation_mcp_spoof_disconnect_and_reload() {
    use impromptu_core::plugin::load_spec_from_path;
    use impromptu_services::secrets::SetSecretOptions;
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let ws = tmp.path().join("ws");
    let logs = tmp.path().join("logs");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&logs).unwrap();

    let write_exe = |name: &str, body: String| -> PathBuf {
        let p = tmp.path().join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    let fake_claude = write_exe(
        "fake-claude",
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "--version" ]]; then
  echo "2.1.81 (Claude Code)"
  exit 0
fi
if [[ "${{1:-}}" == "auth" && "${{2:-}}" == "status" ]]; then
  printf '{{"loggedIn":true,"authMethod":"claude.ai","email":"alice@example.com","subscriptionType":"max"}}\n'
  exit 0
fi
pid=$$
echo "$pid" >> "{logs}/claude.pids"
printf 'A=%s|O=%s|G=%s|M=%s|B=%s' \
  "${{ANTHROPIC_API_KEY-<UNSET>}}" \
  "${{OPENAI_API_KEY-<UNSET>}}" \
  "${{GEMINI_API_KEY-<UNSET>}}" \
  "${{META_API_KEY-<UNSET>}}" \
  "${{IMP_MCP_BEARER_IMPROMPTU-<UNSET>}}" > "{logs}/claude.env.$pid"
printf '{{"type":"system","subtype":"init","session_id":"cl-e2e-sid","model":"claude-sonnet-4-6"}}\n'
while IFS= read -r line; do
  if [[ "$line" == *'"CRASH_NOW"'* ]]; then
    echo "claude-e2e-boom" >&2
    exit 137
  elif [[ "$line" == *'"type":"user"'* ]]; then
    printf '{{"type":"result","subtype":"success","is_error":false,"result":"claude-ok","usage":{{"input_tokens":100,"output_tokens":20}}}}\n'
  fi
done
"#,
            logs = logs.display()
        ),
    );

    let fake_codex = write_exe(
        "fake-codex",
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "--version" ]]; then
  echo "codex-cli 0.115.0"
  exit 0
fi
if [[ "${{1:-}}" == "login" && "${{2:-}}" == "status" ]]; then
  exit 0
fi
pid=$$
echo "$pid" >> "{logs}/codex.pids"
printf 'O=%s|A=%s|G=%s|M=%s|B=%s|HOME=%s' \
  "${{OPENAI_API_KEY-<UNSET>}}" \
  "${{ANTHROPIC_API_KEY-<UNSET>}}" \
  "${{GEMINI_API_KEY-<UNSET>}}" \
  "${{META_API_KEY-<UNSET>}}" \
  "${{IMPROMPTU_MCP_BEARER_TOKEN-<UNSET>}}" \
  "${{CODEX_HOME-<UNSET>}}" > "{logs}/codex.env.$pid"
seq=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"userAgent":"codex-cli/0.115.0"}}}}\n' "$id"
  elif [[ "$line" == *'"method":"account/read"'* ]]; then
    if [[ -n "${{OPENAI_API_KEY-}}" ]]; then
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":{{"type":"apiKey"}},"requiresOpenaiAuth":true}}}}\n' "$id"
    else
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":{{"type":"chatgpt","email":"alice@example.com","planType":"pro"}},"requiresOpenaiAuth":true}}}}\n' "$id"
    fi
  elif [[ "$line" == *'"method":"account/rateLimits/read"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rateLimits":{{"limitId":"codex","planType":"pro","primary":{{"usedPercent":10,"windowDurationMins":300,"resetsAt":1900003600}}}}}}}}\n' "$id"
  elif [[ "$line" == *'"method":"thread/start"'* ]]; then
    seq=$((seq + 1))
    tid="thr-$pid-$seq"
    printf '%s' "$line" > "{logs}/codex.start.$tid"
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"thread":{{"id":"%s"}},"model":"gpt-5.4"}}}}\n' "$id" "$tid"
  elif [[ "$line" == *'"method":"turn/start"'* ]]; then
    seq=$((seq + 1))
    tid=$(printf '%s' "$line" | sed -n 's/.*"threadId":"\([^"]*\)".*/\1/p')
    turn_id="ct-$pid-$seq"
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"turn":{{"id":"%s","status":"inProgress"}}}}}}\n' "$id" "$turn_id"
    printf '{{"jsonrpc":"2.0","method":"thread/tokenUsage/updated","params":{{"threadId":"%s","turnId":"%s","tokenUsage":{{"last":{{"inputTokens":40,"cachedInputTokens":0,"outputTokens":10,"totalTokens":50}}}}}}}}\n' "$tid" "$turn_id"
    printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"threadId":"%s","turn":{{"id":"%s","status":"completed"}}}}}}\n' "$tid" "$turn_id"
  elif [[ -n "$id" ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
  fi
done
"#,
            logs = logs.display()
        ),
    );

    let fake_acp = write_exe(
        "fake-acp",
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "--version" ]]; then
  echo "1.2.3"
  exit 0
fi
pid=$$
echo "$pid" >> "{logs}/acp.pids"
printf 'A=%s|O=%s|G=%s|M=%s|CHILD=%s' \
  "${{ANTHROPIC_API_KEY-<UNSET>}}" \
  "${{OPENAI_API_KEY-<UNSET>}}" \
  "${{GEMINI_API_KEY-<UNSET>}}" \
  "${{META_API_KEY-<UNSET>}}" \
  "${{ACP_CHILD_TAG-<UNSET>}}" > "{logs}/acp.env.$pid"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{{"mcpCapabilities":{{"http":true}}}},"agentInfo":{{"name":"fake-acp","version":"1.2.3"}}}}}}\n' "$id"
  elif [[ "$line" == *'"method":"session/new"'* ]]; then
    printf '%s' "$line" > "{logs}/acp.new.$pid"
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"acp-%s-1"}}}}\n' "$id" "$pid"
  elif [[ "$line" == *'"method":"session/prompt"'* ]]; then
    printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"acp-%s-1","update":{{"sessionUpdate":"agent_message_chunk","messageId":"m1","content":{{"type":"text","text":"acp-ok"}}}}}}}}\n' "$pid"
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn","usage":{{"inputTokens":50,"outputTokens":15}}}}}}\n' "$id"
  elif [[ -n "$id" ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
  fi
done
"#,
            logs = logs.display()
        ),
    );

    let store = open_store_path(&db).expect("open store");
    let secret_store =
        Arc::new(SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false));
    let shared_ant_key = "opaque-e2e-shared-ant-key-11223344";
    let codex_only_key = "opaque-e2e-codex-only-key-55667788";
    secret_store
        .set_secret("ANTHROPIC_API_KEY", shared_ant_key, SetSecretOptions::for_plugin("claude"))
        .unwrap();
    secret_store
        .set_secret("ANTHROPIC_API_KEY", shared_ant_key, SetSecretOptions::for_plugin("acp"))
        .unwrap();
    secret_store
        .set_secret("OPENAI_API_KEY", codex_only_key, SetSecretOptions::for_plugin("codex"))
        .unwrap();

    let plugin_dirs = write_plugin_manifests(&tmp.path().join("plugins"));
    let paths_toml: String = plugin_dirs
        .iter()
        .map(|d| format!("\"{}\"", d.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"
[plugins]
paths = [{paths_toml}]

[plugins.agents]
enabled = true
default_agent = "my-claude"
file_checkpoints_enabled = false

[plugins.claude]
enabled = true
grant_manifest = true
binary_path = {claude:?}
credential_mode = "api_key"

[plugins.codex]
enabled = true
grant_manifest = true
binary_path = {codex:?}
credential_mode = "cli_login"
request_timeout_ms = 5000
max_restart_attempts = 0

[plugins.acp]
enabled = true
grant_manifest = true
preset = "opencode"
opencode_binary_path = {acp:?}
muse_binary_path = {acp:?}
credential_mode = "api_key"
handshake_timeout_ms = 5000
child_env = {{ ACP_CHILD_TAG = "from-child-env" }}

[plugins.synthrt]
enabled = true

[agents.my-claude]
runtime = "claude"
mcp_capabilities = ["store"]

[agents.my-codex-cli]
runtime = "codex"
mcp_capabilities = ["store"]

[agents.my-codex-api]
runtime = "codex"
mcp_capabilities = ["store"]
runtime_config = {{ credential_mode = "api_key" }}

[agents.my-acp]
runtime = "acp"
mcp_capabilities = ["store"]
"#,
            claude = fake_claude.to_string_lossy(),
            codex = fake_codex.to_string_lossy(),
            acp = fake_acp.to_string_lossy(),
        ),
    )
    .unwrap();

    // Even with `grant_manifest = true`, all three OSS runtime plugins keep
    // `allow_in_subagent = false`.
    for rt_name in ["claude", "codex", "acp"] {
        let spec = load_spec_from_path(&tmp.path().join("plugins").join(rt_name), Some(&cfg_path))
            .unwrap_or_else(|e| panic!("load {rt_name} spec: {e}"));
        assert!(!spec.allow_in_subagent, "{rt_name} must default allow_in_subagent=false");
    }

    let setup_rt = PluginHostSetup {
        secret_store: Arc::clone(&secret_store),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(store.clone())),
    };
    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots(plugin_dirs)
        .with_plugin_setup(setup_rt);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    // 1. All 4 runtimes come up Ready + registered + running (including real `^codex-cli\b`
    //    identity_match on `codex-cli 0.115.0` via HostSetupProbe) with zero secret leaks.
    let rt_json = wait_for_json(addr, "/api/agents/runtimes", "all runtimes ready", |v| {
        let Some(arr) = v["runtimes"].as_array() else { return false };
        ["claude", "codex", "acp", "synthrt"].iter().all(|id| {
            arr.iter().find(|r| r["plugin_id"] == *id).is_some_and(|r| {
                r["running"] == true && r["registered"] == true && r["setup"]["state"] == "ready"
            })
        })
    })
    .await;
    let rt_raw = rt_json.to_string();
    assert!(!rt_raw.contains(shared_ant_key) && !rt_raw.contains(codex_only_key));
    let codex_row = rt_json["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["plugin_id"] == "codex")
        .unwrap();
    assert_eq!(codex_row["setup"]["binaries"][0]["detected_version"], "0.115.0");
    assert_eq!(codex_row["setup"]["effective_access"], "cli_login");

    let (st_prof, prof_body, prof_hdrs) =
        http_call(addr, "GET", "/api/agents/profiles", &[], None).await;
    assert_eq!(st_prof, 200, "{prof_body}");
    assert_no_store(&prof_hdrs, "/api/agents/profiles");
    let prof_json: Value = serde_json::from_str(&prof_body).unwrap();
    assert_eq!(prof_json["coordinator"]["default_agent"], "my-claude");

    // 2. Open concurrent sessions across claude, codex (cli_login + api_key), acp, and synthrt.
    let open_sess = |agent_id: &str| {
        let body = json!({
            "mode": "open",
            "agent_id": agent_id,
            "cwd": ws.to_string_lossy(),
        })
        .to_string();
        async move {
            let (st, b, _) = http_call(addr, "POST", "/api/agents/sessions", &[], Some(&body)).await;
            assert_eq!(st, 201, "open session failed: {b}");
            let v: Value = serde_json::from_str(&b).unwrap();
            (
                v["session"]["session_id"].as_str().unwrap().to_string(),
                v["session"]["runtime_session_id"].as_str().unwrap().to_string(),
            )
        }
    };
    let ((cl_sid, _), (cx_cli_sid, cx_cli_rsid), (cx_api_sid, _), (acp_sid, _), (syn_sid, syn_rsid)) =
        tokio::join!(
            open_sess("my-claude"),
            open_sess("my-codex-cli"),
            open_sess("my-codex-api"),
            open_sess("my-acp"),
            open_sess("synthrt"),
        );

    // Subscribe to global /api/agents/events SSE and wait for HTTP response headers (emitted
    // strictly after `state.agents.events.subscribe()`) before running concurrent turns.
    let mut sse = TcpStream::connect(addr).await.unwrap();
    sse.write_all(
        format!(
            "GET /api/agents/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: text/event-stream\r\n\r\n",
            addr.port()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut sse_acc = String::new();
    let mut sse_buf = vec![0_u8; 8192];
    let hdr_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !sse_acc.contains("\r\n\r\n") && tokio::time::Instant::now() < hdr_deadline {
        if let Ok(Ok(n)) =
            tokio::time::timeout_at(hdr_deadline, sse.read(&mut sse_buf)).await
        {
            if n == 0 {
                break;
            }
            sse_acc.push_str(&String::from_utf8_lossy(&sse_buf[..n]));
        } else {
            break;
        }
    }
    let sse_hdrs_lc = sse_acc
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("timed out waiting for global SSE headers: {sse_acc}"))
        .0
        .to_ascii_lowercase();
    assert!(
        sse_hdrs_lc.starts_with("http/1.1 200") && sse_hdrs_lc.contains("text/event-stream"),
        "unexpected global SSE headers: {sse_hdrs_lc}"
    );

    let run_turn = |sid: String, prompt: &str| {
        let path = format!("/api/agents/sessions/{sid}/turn");
        let body = json!({ "prompt": prompt, "wait": true }).to_string();
        async move {
            let (st, b, _) = http_call(addr, "POST", &path, &[], Some(&body)).await;
            assert_eq!(st, 200, "turn {path} failed: {b}");
            serde_json::from_str::<Value>(&b).unwrap()
        }
    };
    let (cl_t, cx_cli_t, cx_api_t, acp_t) = tokio::join!(
        run_turn(cl_sid.clone(), "hello claude"),
        run_turn(cx_cli_sid.clone(), "hello codex cli"),
        run_turn(cx_api_sid.clone(), "hello codex api"),
        run_turn(acp_sid.clone(), "hello acp"),
    );
    assert_eq!(cl_t["outcome"]["status"], "completed", "{cl_t}");
    assert_eq!(cx_cli_t["outcome"]["status"], "completed", "{cx_cli_t}");
    assert_eq!(cx_api_t["outcome"]["status"], "completed", "{cx_api_t}");
    assert_eq!(acp_t["outcome"]["status"], "completed", "{acp_t}");

    let sse_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(sse_acc.contains(&cl_sid)
        && sse_acc.contains(&cx_cli_sid)
        && sse_acc.contains(&acp_sid))
        && tokio::time::Instant::now() < sse_deadline
    {
        if let Ok(Ok(n)) =
            tokio::time::timeout_at(sse_deadline, sse.read(&mut sse_buf)).await
        {
            if n == 0 {
                break;
            }
            sse_acc.push_str(&String::from_utf8_lossy(&sse_buf[..n]));
        } else {
            break;
        }
    }
    assert!(
        sse_acc.contains(&cl_sid) && sse_acc.contains(&cx_cli_sid) && sse_acc.contains(&acp_sid),
        "global /api/agents/events SSE missing runtime events: {sse_acc}"
    );
    drop(sse);

    // 3. Verify strict per-plugin secret scrubbing, credential_mode isolation, and `child_env`.
    let read_prefixed = |prefix: &str| -> Vec<String> {
        let mut out: Vec<String> = fs::read_dir(&logs)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .map(|e| fs::read_to_string(e.path()).unwrap())
            .collect();
        out.sort();
        out
    };
    let cl_envs = read_prefixed("claude.env.");
    assert_eq!(cl_envs.len(), 1, "{cl_envs:?}");
    let cl_bearer = cl_envs[0]
        .strip_prefix(&format!("A={shared_ant_key}|O=<UNSET>|G=<UNSET>|M=<UNSET>|B="))
        .unwrap_or_else(|| panic!("unexpected claude env: {}", cl_envs[0]));
    assert!(!cl_bearer.is_empty() && cl_bearer != "<UNSET>");

    let acp_envs = read_prefixed("acp.env.");
    assert_eq!(
        acp_envs,
        vec![format!("A={shared_ant_key}|O=<UNSET>|G=<UNSET>|M=<UNSET>|CHILD=from-child-env")]
    );
    let acp_new: Value = serde_json::from_str(&read_prefixed("acp.new.")[0]).unwrap();
    let acp_auth = acp_new["params"]["mcpServers"][0]["headers"][0]["value"]
        .as_str()
        .expect("acp MCP Authorization header");
    assert!(acp_auth.starts_with("Bearer ") && !acp_auth.contains(cl_bearer));

    let cx_envs = read_prefixed("codex.env.");
    assert_eq!(cx_envs.len(), 2, "cli_login and api_key must partition codex pool: {cx_envs:?}");
    assert!(
        cx_envs.iter().any(|e| e.starts_with("O=<UNSET>|A=<UNSET>|G=<UNSET>|M=<UNSET>|B=<UNSET>|HOME=")),
        "codex cli_login must scrub OPENAI_API_KEY and MCP bearer env: {cx_envs:?}"
    );
    assert!(
        cx_envs.iter().any(|e| {
            e.starts_with(&format!("O={codex_only_key}|A=<UNSET>|G=<UNSET>|M=<UNSET>|B=<UNSET>|HOME="))
                && e.contains("codex-apikey")
        }),
        "codex api_key must use isolated CODEX_HOME and no cross-plugin secrets: {cx_envs:?}"
    );

    // 4. Verify Codex's per-thread `http_headers.Authorization` authenticates against the live
    //    attenuated loopback MCP bridge (and rejects wrong token + ungranted `tasks` capability).
    let cx_start: Value = serde_json::from_str(
        &fs::read_to_string(logs.join(format!("codex.start.{cx_cli_rsid}"))).unwrap(),
    )
    .unwrap();
    let cx_mcp = &cx_start["params"]["config"]["mcp_servers"]["impromptu"];
    assert!(cx_mcp.get("type").is_none() && cx_mcp.get("bearer_token_env_var").is_none(), "{cx_mcp}");
    let cx_auth = cx_mcp["http_headers"]["Authorization"].as_str().expect("codex MCP auth");
    assert!(cx_auth.starts_with("Bearer ") && cx_auth != acp_auth && !cx_auth.contains(cl_bearer));
    let cx_url = cx_mcp["url"].as_str().unwrap().strip_prefix("http://").unwrap();
    let (cx_host, cx_tail) = cx_url.split_once('/').unwrap();
    let cx_addr: SocketAddr = cx_host.parse().unwrap();
    let cx_path = format!("/{cx_tail}");
    let query_req = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "node_query", "arguments": { "tags": ["nonexistent-tag"] } }
    })
    .to_string();
    let (st_unauth, _, _) = http_call(
        cx_addr,
        "POST",
        &cx_path,
        &[("x-omit-origin", "1"), ("Authorization", acp_auth)],
        Some(&query_req),
    )
    .await;
    assert_eq!(st_unauth, 401, "sibling runtime MCP bearer must be rejected");
    let (st_mcp_ok, mcp_ok_body, _) = http_call(
        cx_addr,
        "POST",
        &cx_path,
        &[("x-omit-origin", "1"), ("Authorization", cx_auth)],
        Some(&query_req),
    )
    .await;
    assert_eq!(st_mcp_ok, 200, "{mcp_ok_body}");
    let mcp_ok_v: Value = serde_json::from_str(&mcp_ok_body).unwrap();
    assert_ne!(mcp_ok_v["result"]["isError"], true, "{mcp_ok_v}");
    let denied_req = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "task_list", "arguments": {} }
    })
    .to_string();
    let (st_mcp_den, mcp_den_body, _) = http_call(
        cx_addr,
        "POST",
        &cx_path,
        &[("x-omit-origin", "1"), ("Authorization", cx_auth)],
        Some(&denied_req),
    )
    .await;
    assert_eq!(st_mcp_den, 200, "{mcp_den_body}");
    let mcp_den_v: Value = serde_json::from_str(&mcp_den_body).unwrap();
    assert!(
        mcp_den_v.get("error").is_some() || mcp_den_v["result"]["isError"] == true,
        "ungranted tasks capability must fail closed: {mcp_den_v}"
    );

    // 5. Shared `ANTHROPIC_API_KEY` merges `claude` and `acp` (opencode) into one `key_fp8` bucket.
    let expected_fp8 = impromptu_agents::compute_key_fp8(
        &impromptu_agents::default_key_fp8_host_salt(),
        shared_ant_key,
    )
    .unwrap();
    let expected_bucket = format!("anthropic:api_key:{expected_fp8}:default");
    let (st_q, q_body, _) = http_call(addr, "GET", "/api/agents/quota", &[], None).await;
    assert_eq!(st_q, 200, "{q_body}");
    assert!(!q_body.contains(shared_ant_key) && !q_body.contains(codex_only_key));
    let q_json: Value = serde_json::from_str(&q_body).unwrap();
    let merged = q_json["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["effective_bucket_key"] == expected_bucket)
        .unwrap_or_else(|| panic!("missing merged bucket {expected_bucket} in {q_body}"));
    assert!(merged["by_runtime"].get("claude").is_some(), "{merged}");
    assert!(merged["by_runtime"].get("acp").is_some(), "{merged}");

    // 6. Cross-runtime `host/agent_runtime_call` and `agent.event` spoofing are rejected.
    let syn_slot = synth_state()
        .sessions
        .lock()
        .unwrap()
        .get(&syn_rsid)
        .expect("synth session")
        .peer
        .clone();
    let syn_peer = syn_slot.wait().await.expect("synth peer");
    let relay_err = syn_peer
        .call(
            impromptu_agents::METHOD_HOST_AGENT_RUNTIME_CALL,
            json!({ "plugin_id": "codex", "method": METHOD_RUNTIME_DESCRIBE, "params": {} }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("non-agents plugin must be denied host/agent_runtime_call");
    assert!(relay_err.to_string().contains("not authorized"), "{relay_err}");
    for (claimed_rt, marker) in [("codex", "SPOOF_CODEX_1"), ("synthrt", "SPOOF_CODEX_2")] {
        let spoof = AgentEventEnvelope {
            seq: 999,
            ts_ms: epoch_now_ms(),
            session_id: cx_cli_sid.clone(),
            runtime_id: claimed_rt.into(),
            origin: agent_origin(claimed_rt),
            turn_id: None,
            event: AgentEvent::MessageDelta {
                role: MessageRole::Assistant,
                delta: marker.into(),
                item_id: None,
            },
        };
        let _ = syn_peer
            .notify(NOTIFY_AGENT_EVENT, serde_json::to_value(spoof).unwrap())
            .await;
    }
    // RpcPeer drains notifications sequentially (FIFO), so once a trailing legitimate event on
    // `syn_sid` lands on tape, both spoofed notifications above have been processed and dropped.
    let fence = AgentEventEnvelope {
        seq: 1000,
        ts_ms: epoch_now_ms(),
        session_id: syn_sid.clone(),
        runtime_id: "synthrt".into(),
        origin: agent_origin("synthrt"),
        turn_id: None,
        event: AgentEvent::MessageDelta {
            role: MessageRole::Assistant,
            delta: "SYNTH_SPOOF_FENCE".into(),
            item_id: None,
        },
    };
    syn_peer
        .notify(NOTIFY_AGENT_EVENT, serde_json::to_value(fence).unwrap())
        .await
        .expect("send synthrt fence event");
    wait_for_json(
        addr,
        &format!("/api/agents/sessions/{syn_sid}/tape"),
        "synthrt spoof fence event",
        |v| v.to_string().contains("SYNTH_SPOOF_FENCE"),
    )
    .await;
    let (st_tape, tape_body, _) =
        http_call(addr, "GET", &format!("/api/agents/sessions/{cx_cli_sid}/tape"), &[], None).await;
    assert_eq!(st_tape, 200, "{tape_body}");
    assert!(!tape_body.contains("SPOOF_CODEX_1") && !tape_body.contains("SPOOF_CODEX_2"), "{tape_body}");

    // 7. Mid-turn Claude crash propagates disconnect over PluginHost and allows clean resume.
    let crash_t = run_turn(cl_sid.clone(), "CRASH_NOW").await;
    assert_eq!(crash_t["outcome"]["status"], "failed", "{crash_t}");
    let cl_disc = wait_for_json(
        addr,
        &format!("/api/agents/sessions/{cl_sid}"),
        "claude session disconnected",
        |v| v["session"]["status"] == "disconnected",
    )
    .await;
    assert!(cl_disc.to_string().contains("claude-e2e-boom"), "{cl_disc}");
    let (st_res, res_body, _) = http_call(
        addr,
        "POST",
        "/api/agents/sessions",
        &[],
        Some(&json!({ "mode": "resume", "session_id": cl_sid }).to_string()),
    )
    .await;
    assert_eq!(st_res, 200, "resume crashed claude session failed: {res_body}");
    let cl_after = run_turn(cl_sid.clone(), "after crash").await;
    assert_eq!(cl_after["outcome"]["status"], "completed", "{cl_after}");

    // 8. Hot config/reload: switch ACP preset -> muse (live descriptor) and disable `claude`
    //    while `my-claude` + `default_agent` depend on it; siblings stay healthy.
    let (st_set, set_body, _) = http_call(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st_set, 200, "{set_body}");
    let base_hash = serde_json::from_str::<Value>(&set_body).unwrap()["file"]["baseHash"]
        .as_str()
        .unwrap()
        .to_string();
    let (st_patch, patch_body, _) = http_call(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(
            &json!({
                "baseHash": base_hash,
                "ops": [
                    { "op": "set", "path": "plugins.acp.preset", "value": "muse" },
                    { "op": "set", "path": "plugins.claude.enabled", "value": false }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(st_patch, 200, "{patch_body}");

    let rt_after = wait_for_json(
        addr,
        "/api/agents/runtimes",
        "acp=muse and claude unregistered",
        |v| {
            let Some(arr) = v["runtimes"].as_array() else { return false };
            let cl_off = arr
                .iter()
                .find(|r| r["plugin_id"] == "claude")
                .is_some_and(|r| r["running"] == false && r["registered"] == false);
            let acp_muse = arr.iter().find(|r| r["plugin_id"] == "acp").is_some_and(|r| {
                r["running"] == true
                    && r["registered"] == true
                    && r["provider_family"] == "meta"
                    && r["default_preset"]["display_name"] == "ACP (muse)"
                    && r["default_preset"]["model"] == "muse-spark-1.2"
            });
            let cx_on = arr
                .iter()
                .find(|r| r["plugin_id"] == "codex")
                .is_some_and(|r| r["running"] == true && r["registered"] == true);
            cl_off && acp_muse && cx_on
        },
    )
    .await;
    assert!(rt_after["coordinator"]["default_agent"].is_null(), "{rt_after}");
    assert!(
        !rt_after["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["agent_id"] == "my-claude"),
        "dependent profile my-claude must be deferred: {rt_after}"
    );
    let _ = wait_for_json(
        addr,
        &format!("/api/agents/sessions/{cl_sid}"),
        "claude disconnected on disable",
        |v| v["session"]["status"] == "disconnected",
    )
    .await;
    let cx_still_ok = run_turn(cx_cli_sid.clone(), "still alive").await;
    assert_eq!(cx_still_ok["outcome"]["status"], "completed", "{cx_still_ok}");

    // 9. Close sibling sessions and shut down; verify all spawned child PIDs are reaped.
    for sid in [&cx_cli_sid, &cx_api_sid, &acp_sid, &syn_sid] {
        let (st_c, cb, _) =
            http_call(addr, "POST", &format!("/api/agents/sessions/{sid}/close"), &[], Some("{}"))
                .await;
        assert_eq!(st_c, 200, "close {sid}: {cb}");
    }
    srv.shutdown().await;

    let mut pids = Vec::new();
    for f in ["claude.pids", "codex.pids", "acp.pids"] {
        for line in fs::read_to_string(logs.join(f)).unwrap().lines() {
            if let Ok(pid) = line.trim().parse::<u32>() {
                pids.push(pid);
            }
        }
    }
    assert!(!pids.is_empty());
    let reap_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let alive: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| {
                std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            })
            .collect();
        if alive.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < reap_deadline,
            "child CLI PIDs still alive after shutdown: {alive:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
