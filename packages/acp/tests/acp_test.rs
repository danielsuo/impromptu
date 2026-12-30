//! Hermetic integration & regression suite for `packages/acp` (`impromptu_acp` / `impromptu-acp`).
//!
//! Uses a pure-Rust mock ACP v1 JSON-RPC 2.0 server (`fake_acp_server`, zero external binaries or
//! network access) to verify all acceptance criteria and must-handle edge cases end-to-end across
//! canonical `impromptu_core::agent::wire` + `contract:agent_runtime@1` (both in-process duplex and
//! out-of-process `impromptu-acp` `core::rpc` v1 JSON-RPC transports, zero `impromptu_agents` dep).

mod fake_acp_server;

use fake_acp_server::{ENV_CAPS, ENV_LOG, ENV_MODE, ENV_PIDS};
use hmac::{Hmac, Mac};
use impromptu_acp::{
    acp_runtime_descriptor, evaluate_setup_readiness, manifest_setup_from_toml, plugin_builder_with,
    protocol::parse_jsonrpc_line, run_plugin_io, run_plugin_io_with, scoped_subscription_account,
    Acp, AcpAuthStatus, AcpPresetSummary, AcpRuntime, AcpRuntimeConfig, AcpSetupReport,
    AcpSetupState, AgentEventSink as AcpEventSink, BuiltinPreset, ACP_BIN_NAME, ACP_PLUGIN_TOML,
    ACP_PROTOCOL_VERSION, ALL_BUILTIN_PRESETS, METHOD_ACP_PRESETS_LIST, METHOD_ACP_SETUP_STATUS,
    METHOD_AGENT_RUNTIME_AUTH_STATUS, PLUGIN_NAME, PLUGIN_VERSION,
};
use impromptu_core::agent::wire::{
    agent_origin, agent_runtime_method_specs, canonical_quota_bucket_key,
    validate_agent_runtime_contracts, AckResult, AgentEvent, AgentEventEnvelope,
    AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy, AgentUsageEvent, CancelReason,
    CredentialBinding, DiffFileStatus, DisjointTokenUsage, DoorClass, HookPhase,
    InteractionDecision, InteractionPayload, InteractionRequest, McpMountSpec, McpMountTransport,
    MessageRole, PolicyAction, QuotaConstraint, RuntimeSessionCall, RuntimeSessionHandle,
    RuntimeSessionIdParams, RuntimeUsageSnapshot, SessionBridgeRefs, SessionCheckpoint,
    SessionIsolation, SessionOpenMode, SessionStatus, SteerInput, SubagentStatus, ToolCallPhase,
    TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput, UsageContextTier,
    UsageCostSource, UsageProvenance, UsageSourceKind, UsageTarget, METHOD_RUNTIME_DESCRIBE,
    METHOD_RUNTIME_INTERACTION_REPLY, METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN,
    METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_CANCEL, METHOD_RUNTIME_TURN_START,
    METHOD_RUNTIME_TURN_STEER, METHOD_RUNTIME_USAGE_SNAPSHOT, NATIVE_IMP_ORIGIN,
    NOTIFY_AGENT_EVENT,
};
use impromptu_core::plugin::{
    parse_plugin_manifest_str, ConfigReloadParams, ConfigReloadResult, GroupConfigEntry,
    HelloParams, HelloReply, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Plugin};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[cfg(unix)]
fn is_pid_alive(pid: i32) -> bool {
    pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

const TEST_HOST_SALT: &[u8] = b"test-acp-host-salt-v1";

fn main() {
    if let Ok(mode) = std::env::var(ENV_MODE) {
        fake_acp_server::run(&mode);
        return;
    }
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(
        raw_args.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
        ["login", "--status"] | ["auth", "status"]
    ) {
        // When `acp_test` is symlinked as a fake preset binary without `ENV_MODE`,
        // behave as an unauthenticated CLI instead of recursively running tests.
        std::process::exit(1);
    }

    let filter: Option<String> = std::env::args().skip(1).find(|a| !a.starts_with('-'));
    let list_only = std::env::args().skip(1).any(|a| a == "--list");

    type TestFn = fn() -> Pin<Box<dyn Future<Output = ()>>>;
    let cases: &[(&str, TestFn)] = &[
        ("manifest_contracts_setup_and_config_boundaries", || {
            Box::pin(manifest_contracts_setup_and_config_boundaries())
        }),
        ("custom_inline_command_does_not_inherit_gemini_preset", || {
            Box::pin(custom_inline_command_does_not_inherit_gemini_preset())
        }),
        (
            "all_four_wave1_presets_custom_profile_and_env_scrubbing",
            || Box::pin(all_four_wave1_presets_custom_profile_and_env_scrubbing()),
        ),
        (
            "full_acp_v1_lifecycle_streaming_diffs_mcp_resume_and_fork",
            || Box::pin(full_acp_v1_lifecycle_streaming_diffs_mcp_resume_and_fork()),
        ),
        (
            "bidirectional_permissions_allow_always_deny_timeout_and_cancel",
            || Box::pin(bidirectional_permissions_allow_always_deny_timeout_and_cancel()),
        ),
        (
            "single_gate_loopback_mcp_permissions_and_fail_closed_guards",
            || Box::pin(single_gate_loopback_mcp_permissions_and_fail_closed_guards()),
        ),
        (
            "malformed_frames_version_mismatch_crash_cancel_timeout_zero_zombies",
            || Box::pin(malformed_frames_version_mismatch_crash_cancel_timeout_zero_zombies()),
        ),
        (
            "usage_and_quota_reporting_api_key_merge_vs_isolated_subscriptions",
            || Box::pin(usage_and_quota_reporting_api_key_merge_vs_isolated_subscriptions()),
        ),
        (
            "agy_loopback_mcp_bearer_header_and_api_key_authenticate_retry",
            || Box::pin(agy_loopback_mcp_bearer_header_and_api_key_authenticate_retry()),
        ),
        (
            "oop_core_rpc_v1_server_handshake_reload_streaming_and_eof_reap",
            || Box::pin(oop_core_rpc_v1_server_handshake_reload_streaming_and_eof_reap()),
        ),
        (
            "inproc_scoped_secrets_inject_override_env_isolate_presets_and_redact",
            || Box::pin(inproc_scoped_secrets_inject_override_env_isolate_presets_and_redact()),
        ),
        (
            "credential_mode_isolation_and_per_preset_cli_auth_probes",
            || Box::pin(credential_mode_isolation_and_per_preset_cli_auth_probes()),
        ),
        (
            "mcp_bearer_slot_isolation_and_concurrent_shutdown_reap",
            || Box::pin(mcp_bearer_slot_isolation_and_concurrent_shutdown_reap()),
        ),
    ];

    if list_only {
        for (name, _) in cases {
            println!("{name}: test");
        }
        return;
    }

    let selected: Vec<_> = cases
        .iter()
        .filter(|(name, _)| filter.as_deref().is_none_or(|f| name.contains(f)))
        .collect();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build tokio runtime");

    println!("\nrunning {} tests", selected.len());
    let suite_start = Instant::now();
    for (name, func) in &selected {
        let t0 = Instant::now();
        rt.block_on(func());
        println!("test {name} ... ok ({:.2?})", t0.elapsed());
    }
    println!(
        "\ntest result: ok. {} passed; 0 failed; 0 ignored; finished in {:.2?}\n",
        selected.len(),
        suite_start.elapsed()
    );
}

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn fake_server_exe() -> String {
    std::env::current_exe()
        .expect("current_exe")
        .to_string_lossy()
        .into_owned()
}

fn ti(prompt: impl Into<String>) -> TurnInput {
    static NEXT_TID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = NEXT_TID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    TurnInput::new(format!("t-{n}"), prompt)
}

/// Canonical RFC 2104 `HMAC-SHA256(host_salt, api_key.trim())[..4]` lowercase-hex `key_fp8`
/// matching the shared `contract:agent_runtime@1` / usage-bridge API-key bucket wire format.
fn expected_key_fp8(host_salt: &[u8], api_key_secret: &str) -> String {
    let trimmed = api_key_secret.trim();
    assert!(
        !host_salt.is_empty() && !trimmed.is_empty(),
        "host_salt and api_key_secret must not be empty"
    );
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(host_salt).expect("valid HMAC salt");
    mac.update(trimmed.as_bytes());
    hex::encode(&mac.finalize().into_bytes()[..4])
}

fn merge_json_layer(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(dst), Value::Object(src)) => {
            for (k, v) in src {
                match dst.get_mut(&k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge_json_layer(existing, v);
                    }
                    _ => {
                        dst.insert(k, v);
                    }
                }
            }
        }
        (dst, src) => *dst = src,
    }
}

#[derive(Debug, Clone, Default)]
struct AgentProfileConfig {
    runtime: String,
    model: Option<String>,
    effort: Option<String>,
    account_id: Option<String>,
    mcp_capabilities: Option<Vec<String>>,
    system_prompt_append: Option<String>,
    tool_policy: Option<AgentToolPolicy>,
    runtime_config: Value,
}

#[derive(Debug, Clone, Default)]
struct AgentsConfigSet {
    agents: BTreeMap<String, AgentProfileConfig>,
    plugin_configs: BTreeMap<String, Value>,
}

#[derive(Debug, Clone)]
struct CreateSessionRequest {
    agent_id: String,
    cwd: String,
    thread_id: Option<String>,
    mcp_mounts: Vec<McpMountSpec>,
    enable_mcp_bridge: Option<bool>,
    runtime_config_override: Option<Value>,
}

impl CreateSessionRequest {
    fn new(agent_id: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            cwd: cwd.into(),
            thread_id: None,
            mcp_mounts: Vec::new(),
            enable_mcp_bridge: None,
            runtime_config_override: None,
        }
    }
}

#[derive(Debug, Clone)]
struct ForkSessionRequest {
    session_id: String,
}

impl ForkSessionRequest {
    fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
        }
    }
}

#[derive(Debug, Clone)]
struct ResumeSessionRequest {
    session_id: String,
    runtime_config_override: Option<Value>,
}

impl ResumeSessionRequest {
    fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            runtime_config_override: None,
        }
    }
}

#[derive(Debug, Clone)]
struct RpcSessionState {
    session_id: String,
    runtime_session_id: Option<String>,
    origin: String,
    status: SessionStatus,
    base_spec: AgentSessionSpec,
}

#[derive(Debug, Clone)]
struct RpcPendingInteraction {
    session_id: String,
    request: InteractionRequest,
}

#[derive(Debug, Clone)]
struct RpcTurnOutcome {
    status: TurnCompletionStatus,
    message: Option<String>,
    stop_reason: Option<String>,
    error: Option<TurnFailure>,
}

struct RpcTurnWaiter {
    state: Arc<Mutex<AcpHarnessState>>,
    session_id: String,
    turn_id: String,
}

impl RpcTurnWaiter {
    async fn wait(self) -> Result<RpcTurnOutcome, String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(out) = self
                .state
                .lock()
                .unwrap()
                .completed_turns
                .get(&(self.session_id.clone(), self.turn_id.clone()))
                .cloned()
            {
                return Ok(out);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for TurnCompleted(session={}, turn={})",
                    self.session_id, self.turn_id
                ));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[derive(Default)]
struct AcpHarnessState {
    profiles: BTreeMap<String, AgentProfileConfig>,
    plugin_configs: BTreeMap<String, Value>,
    sessions: BTreeMap<String, RpcSessionState>,
    tapes: BTreeMap<String, Vec<AgentEventEnvelope>>,
    last_seq: BTreeMap<String, u64>,
    pending: BTreeMap<String, RpcPendingInteraction>,
    active_turn: BTreeMap<String, String>,
    completed_turns: BTreeMap<(String, String), RpcTurnOutcome>,
    notify_errors: Vec<String>,
}

/// Minimal in-process duplex `contract:agent_runtime@1` JSON-RPC client harness driving
/// [`plugin_builder_with`] strictly through canonical `impromptu_core::agent::wire` requests,
/// responses, and `agent.event` notifications (zero `impromptu_agents` dependency).
struct AcpRpcHarness {
    peer: RpcPeer,
    state: Arc<Mutex<AcpHarnessState>>,
    next_sid: AtomicU64,
    bridge_dir: TempDir,
    _server: tokio::task::JoinHandle<Result<(), String>>,
}

impl Drop for AcpRpcHarness {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            if let Ok(g) = self.state.lock() {
                assert!(
                    g.notify_errors.is_empty(),
                    "agent.event contract violations observed: {:?}",
                    g.notify_errors
                );
            }
        }
    }
}

impl AcpRpcHarness {
    const CALL_TIMEOUT: Duration = Duration::from_secs(10);

    async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, String> {
        let raw = self
            .peer
            .call(
                method,
                serde_json::to_value(params).map_err(|e| e.to_string())?,
                Some(Self::CALL_TIMEOUT),
                None,
            )
            .await
            .map_err(|e| e.message)?;
        serde_json::from_value(raw).map_err(|e| format!("decode {method}: {e}"))
    }

    async fn spawn(runtime: Arc<AcpRuntime>) -> Arc<Self> {
        let (hw, pr) = tokio::io::duplex(256 * 1024);
        let (pw, hr) = tokio::io::duplex(256 * 1024);
        let server = tokio::spawn(plugin_builder_with(runtime).serve_io(pr, pw));
        let state = Arc::new(Mutex::new(AcpHarnessState::default()));
        let mut reg = RpcRegistry::new();
        {
            let st = Arc::clone(&state);
            reg.register_notify(NOTIFY_AGENT_EVENT, move |env: AgentEventEnvelope| {
                let mut g = st.lock().unwrap();
                if env.runtime_id != PLUGIN_NAME {
                    g.notify_errors
                        .push(format!("unexpected runtime_id '{}'", env.runtime_id));
                }
                if env.origin != agent_origin(PLUGIN_NAME) {
                    g.notify_errors
                        .push(format!("unexpected origin '{}'", env.origin));
                }
                let prev = *g.last_seq.get(&env.session_id).unwrap_or(&0);
                if env.seq != prev + 1 {
                    g.notify_errors.push(format!(
                        "non-monotonic seq {} after {} for session {}",
                        env.seq, prev, env.session_id
                    ));
                }
                g.last_seq.insert(env.session_id.clone(), env.seq);
                let sid = env.session_id.clone();
                let is_disconnect = env.turn_id.is_none()
                    && matches!(
                        &env.event,
                        AgentEvent::TurnCompleted {
                            stop_reason: Some(sr),
                            error: Some(err),
                            ..
                        } if sr == "disconnected" && err.code == TurnFailureCode::Disconnected
                    );
                if is_disconnect {
                    if let Some(sess) = g.sessions.get_mut(&sid) {
                        sess.status = SessionStatus::Disconnected;
                    }
                    g.pending.retain(|_, p| p.session_id != sid);
                    if let Some(active_tid) = g.active_turn.remove(&sid) {
                        let err = match &env.event {
                            AgentEvent::TurnCompleted { error, .. } => error.clone(),
                            _ => None,
                        };
                        g.completed_turns
                            .entry((sid.clone(), active_tid))
                            .or_insert(RpcTurnOutcome {
                                status: TurnCompletionStatus::Failed,
                                message: None,
                                stop_reason: Some("disconnected".into()),
                                error: err,
                            });
                    }
                } else {
                    match &env.event {
                        AgentEvent::InteractionRequested { request } => {
                            if let Some(sess) = g.sessions.get_mut(&sid) {
                                sess.status = SessionStatus::WaitingInteraction;
                            }
                            g.pending.insert(
                                request.interaction_id.clone(),
                                RpcPendingInteraction {
                                    session_id: sid.clone(),
                                    request: request.clone(),
                                },
                            );
                        }
                        AgentEvent::TurnCompleted {
                            turn_id,
                            status,
                            message,
                            stop_reason,
                            error,
                            ..
                        } => {
                            g.pending.retain(|_, p| p.session_id != sid);
                            if g.active_turn.get(&sid).is_some_and(|t| t == turn_id) {
                                g.active_turn.remove(&sid);
                            }
                            if let Some(sess) = g.sessions.get_mut(&sid) {
                                sess.status = match status {
                                    TurnCompletionStatus::Interrupted => SessionStatus::Interrupted,
                                    TurnCompletionStatus::Failed
                                        if error.as_ref().is_some_and(|e| {
                                            e.code == TurnFailureCode::Disconnected
                                        }) =>
                                    {
                                        SessionStatus::Disconnected
                                    }
                                    _ => SessionStatus::Ready,
                                };
                            }
                            g.completed_turns.insert(
                                (sid.clone(), turn_id.clone()),
                                RpcTurnOutcome {
                                    status: *status,
                                    message: message.clone(),
                                    stop_reason: stop_reason.clone(),
                                    error: error.clone(),
                                },
                            );
                        }
                        _ => {}
                    }
                }
                g.tapes.entry(sid).or_default().push(env);
                async { Ok(()) }
            })
            .expect("register agent.event");
        }
        let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, reg);
        let hello: HelloReply = serde_json::from_value(
            peer.call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    ..Default::default()
                })
                .unwrap(),
                Some(Self::CALL_TIMEOUT),
                None,
            )
            .await
            .expect("plugin/hello"),
        )
        .expect("decode HelloReply");
        let advertised: BTreeSet<&str> = hello.methods.iter().map(|m| m.method.as_str()).collect();
        for spec in agent_runtime_method_specs() {
            assert!(
                advertised.contains(spec.method.as_str()),
                "acp missing canonical contract:agent_runtime@1 method {}",
                spec.method
            );
        }
        Arc::new(Self {
            peer,
            state,
            next_sid: AtomicU64::new(1),
            bridge_dir: TempDir::new().expect("bridge tempdir"),
            _server: server,
        })
    }

    fn apply_config(&self, cfg: AgentsConfigSet) -> Result<(), String> {
        for (id, p) in &cfg.agents {
            assert!(
                p.runtime.is_empty() || p.runtime == PLUGIN_NAME,
                "unexpected runtime '{}' on profile '{id}'",
                p.runtime
            );
        }
        let mut g = self.state.lock().unwrap();
        g.profiles = cfg.agents;
        g.plugin_configs = cfg.plugin_configs;
        Ok(())
    }

    fn write_bridge_token(&self, sid: &str) -> PathBuf {
        use std::io::Write as _;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt as _;
        let path = self.bridge_dir.path().join(format!("{sid}.mcp.token"));
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut f = opts.open(&path).expect("create 0600 bridge token");
        write!(f, "imp-rpc-loopback-bearer-token-{sid}-0123456789").unwrap();
        path
    }

    async fn create_session(&self, req: CreateSessionRequest) -> Result<RpcSessionState, String> {
        let sid = format!("rpc-acp-{}", self.next_sid.fetch_add(1, Ordering::Relaxed));
        let (profile, plugin_cfg) = {
            let g = self.state.lock().unwrap();
            (
                g.profiles.get(&req.agent_id).cloned().unwrap_or_default(),
                g.plugin_configs.get(PLUGIN_NAME).cloned(),
            )
        };
        let mut runtime_config = json!({});
        if let Some(pcfg) = plugin_cfg {
            merge_json_layer(&mut runtime_config, pcfg);
        }
        if !profile.runtime_config.is_null() {
            merge_json_layer(&mut runtime_config, profile.runtime_config);
        }
        if let Some(ov) = req.runtime_config_override {
            merge_json_layer(&mut runtime_config, ov);
        }
        let mcp_capabilities = profile.mcp_capabilities.unwrap_or_default();
        let mut mcp_mounts = req.mcp_mounts;
        let bridges = if req.enable_mcp_bridge != Some(false)
            && (!mcp_capabilities.is_empty() || req.enable_mcp_bridge == Some(true))
        {
            let tok_path = self.write_bridge_token(&sid);
            mcp_mounts.insert(
                0,
                McpMountSpec {
                    name: "impromptu".into(),
                    transport: McpMountTransport::StreamableHttp {
                        url: "http://127.0.0.1:18765/mcp".into(),
                    },
                    capabilities: mcp_capabilities.clone(),
                    has_bearer_auth: true,
                },
            );
            Some(SessionBridgeRefs {
                mcp_mount_name: Some("impromptu".into()),
                mcp_token_file: Some(tok_path.to_string_lossy().into_owned()),
                ..Default::default()
            })
        } else {
            None
        };
        let spec = AgentSessionSpec {
            session_id: sid.clone(),
            agent_id: req.agent_id,
            runtime_id: PLUGIN_NAME.into(),
            open_mode: SessionOpenMode::Create,
            cwd: req.cwd,
            model: profile.model,
            effort: profile.effort,
            account_id: profile.account_id,
            system_prompt_append: profile.system_prompt_append,
            isolation: SessionIsolation::Shared,
            mcp_mounts,
            subscribed_hooks: Vec::new(),
            task_id: None,
            thread_id: req.thread_id,
            mcp_capabilities,
            tool_policy: profile.tool_policy.unwrap_or_default(),
            max_stop_continuations: 4,
            spawn_depth: 0,
            runtime_config,
            bridges,
        };
        let handle: RuntimeSessionHandle = self.call(METHOD_RUNTIME_SESSION_OPEN, &spec).await?;
        let rec = RpcSessionState {
            session_id: sid.clone(),
            runtime_session_id: Some(handle.runtime_session_id),
            origin: agent_origin(PLUGIN_NAME),
            status: SessionStatus::Ready,
            base_spec: spec,
        };
        self.state
            .lock()
            .unwrap()
            .sessions
            .insert(sid, rec.clone());
        Ok(rec)
    }

    async fn fork_session(&self, req: ForkSessionRequest) -> Result<RpcSessionState, String> {
        let (parent_rsid, mut spec) = {
            let g = self.state.lock().unwrap();
            let p = g
                .sessions
                .get(&req.session_id)
                .ok_or_else(|| format!("unknown session '{}'", req.session_id))?;
            (
                p.runtime_session_id
                    .clone()
                    .ok_or_else(|| "missing runtime_session_id".to_string())?,
                p.base_spec.clone(),
            )
        };
        let sid = format!("rpc-acp-{}", self.next_sid.fetch_add(1, Ordering::Relaxed));
        spec.session_id = sid.clone();
        spec.open_mode = SessionOpenMode::Fork {
            parent_session_id: Some(req.session_id),
            runtime_session_id: parent_rsid,
            at_turn: None,
        };
        let handle: RuntimeSessionHandle = self.call(METHOD_RUNTIME_SESSION_OPEN, &spec).await?;
        let rec = RpcSessionState {
            session_id: sid.clone(),
            runtime_session_id: Some(handle.runtime_session_id),
            origin: agent_origin(PLUGIN_NAME),
            status: SessionStatus::Ready,
            base_spec: spec,
        };
        self.state
            .lock()
            .unwrap()
            .sessions
            .insert(sid, rec.clone());
        Ok(rec)
    }

    async fn resume_session(&self, req: ResumeSessionRequest) -> Result<RpcSessionState, String> {
        let mut spec = {
            let g = self.state.lock().unwrap();
            let s = g
                .sessions
                .get(&req.session_id)
                .ok_or_else(|| format!("unknown session '{}'", req.session_id))?;
            let rsid = s
                .runtime_session_id
                .clone()
                .ok_or_else(|| "missing runtime_session_id".to_string())?;
            let mut sp = s.base_spec.clone();
            if let Some(ov) = req.runtime_config_override {
                merge_json_layer(&mut sp.runtime_config, ov);
            }
            sp.open_mode = SessionOpenMode::Resume {
                runtime_session_id: rsid,
            };
            sp
        };
        spec.session_id = req.session_id.clone();
        self.state.lock().unwrap().last_seq.remove(&req.session_id);
        let handle: RuntimeSessionHandle = self.call(METHOD_RUNTIME_SESSION_OPEN, &spec).await?;
        let mut g = self.state.lock().unwrap();
        let sess = g.sessions.get_mut(&req.session_id).unwrap();
        sess.runtime_session_id = Some(handle.runtime_session_id);
        sess.status = SessionStatus::Ready;
        Ok(sess.clone())
    }

    async fn start_turn(&self, session_id: &str, input: TurnInput) -> Result<RpcTurnWaiter, String> {
        let rsid = self.rsid_of(session_id)?;
        let tid = input.turn_id.clone();
        {
            let mut g = self.state.lock().unwrap();
            g.completed_turns
                .remove(&(session_id.to_string(), tid.clone()));
            g.active_turn.insert(session_id.to_string(), tid.clone());
            if let Some(s) = g.sessions.get_mut(session_id) {
                s.status = SessionStatus::Running;
            }
        }
        let res: Result<AckResult, String> = self
            .call(
                METHOD_RUNTIME_TURN_START,
                &RuntimeSessionCall {
                    runtime_session_id: rsid,
                    payload: input,
                },
            )
            .await;
        match res {
            Ok(ack) => {
                assert!(ack.ok);
                Ok(RpcTurnWaiter {
                    state: Arc::clone(&self.state),
                    session_id: session_id.to_string(),
                    turn_id: tid,
                })
            }
            Err(e) => {
                let mut g = self.state.lock().unwrap();
                if g.active_turn.get(session_id).is_some_and(|t| t == &tid) {
                    g.active_turn.remove(session_id);
                }
                Err(e)
            }
        }
    }

    async fn cancel_turn(
        &self,
        session_id: &str,
        reason: CancelReason,
    ) -> Result<RpcSessionState, String> {
        let rsid = self.rsid_of(session_id)?;
        let ack: AckResult = self
            .call(
                METHOD_RUNTIME_TURN_CANCEL,
                &RuntimeSessionCall {
                    runtime_session_id: rsid,
                    payload: reason,
                },
            )
            .await?;
        assert!(ack.ok);
        let mut g = self.state.lock().unwrap();
        g.pending.retain(|_, p| p.session_id != session_id);
        let sess = g.sessions.get_mut(session_id).unwrap();
        sess.status = SessionStatus::Interrupted;
        Ok(sess.clone())
    }

    async fn resolve_interaction(
        &self,
        interaction_id: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        let sid = self
            .state
            .lock()
            .unwrap()
            .pending
            .get(interaction_id)
            .map(|p| p.session_id.clone())
            .ok_or_else(|| format!("unknown pending interaction '{interaction_id}'"))?;
        let rsid = self.rsid_of(&sid)?;
        let ack: AckResult = self
            .call(
                METHOD_RUNTIME_INTERACTION_REPLY,
                &RuntimeSessionCall {
                    runtime_session_id: rsid,
                    payload: decision,
                },
            )
            .await?;
        assert!(ack.ok);
        self.state.lock().unwrap().pending.remove(interaction_id);
        Ok(())
    }

    async fn usage_snapshot(&self, session_id: &str) -> Result<RuntimeUsageSnapshot, String> {
        let rsid = self.rsid_of(session_id)?;
        self.call(
            METHOD_RUNTIME_USAGE_SNAPSHOT,
            &RuntimeSessionIdParams {
                runtime_session_id: rsid,
            },
        )
        .await
    }

    async fn close_session(&self, session_id: &str) -> Result<(), String> {
        let rsid = self.rsid_of(session_id)?;
        let ack: AckResult = self
            .call(
                METHOD_RUNTIME_SESSION_CLOSE,
                &RuntimeSessionIdParams {
                    runtime_session_id: rsid,
                },
            )
            .await?;
        assert!(ack.ok);
        let mut g = self.state.lock().unwrap();
        if let Some(s) = g.sessions.get_mut(session_id) {
            s.status = SessionStatus::Closed;
        }
        g.pending.retain(|_, p| p.session_id != session_id);
        assert!(
            g.notify_errors.is_empty(),
            "agent.event contract violations observed: {:?}",
            g.notify_errors
        );
        Ok(())
    }

    fn rsid_of(&self, session_id: &str) -> Result<String, String> {
        self.state
            .lock()
            .unwrap()
            .sessions
            .get(session_id)
            .and_then(|s| s.runtime_session_id.clone())
            .ok_or_else(|| format!("session '{session_id}' has no runtime_session_id"))
    }

    fn get_session(&self, session_id: &str) -> Option<RpcSessionState> {
        self.state.lock().unwrap().sessions.get(session_id).cloned()
    }

    fn read_tape(&self, session_id: &str) -> Vec<AgentEventEnvelope> {
        self.state
            .lock()
            .unwrap()
            .tapes
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    fn pending_for_session(&self, session_id: &str) -> Vec<InteractionRequest> {
        self.state
            .lock()
            .unwrap()
            .pending
            .values()
            .filter(|p| p.session_id == session_id)
            .map(|p| p.request.clone())
            .collect()
    }
}

async fn new_rpc_harness_with_env(
    env_map: BTreeMap<String, String>,
) -> (Arc<AcpRpcHarness>, Arc<AcpRuntime>) {
    let rt = Arc::new(
        AcpRuntime::with_options(
            TEST_HOST_SALT.to_vec(),
            Arc::new(move |k: &str| env_map.get(k).cloned()),
        )
        .expect("acp runtime"),
    );
    let rpc = AcpRpcHarness::spawn(Arc::clone(&rt)).await;
    (rpc, rt)
}

async fn new_rpc_harness() -> (Arc<AcpRpcHarness>, Arc<AcpRuntime>) {
    new_rpc_harness_with_env(BTreeMap::new()).await
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSONL line"))
        .collect()
}

fn read_recorded_pids(path: &Path) -> (i32, i32) {
    let raw = std::fs::read_to_string(path).expect("pid file written by fake ACP server");
    let nums: Vec<i32> = raw
        .lines()
        .filter_map(|l| l.trim().parse::<i32>().ok())
        .collect();
    assert_eq!(
        nums.len(),
        2,
        "expected leader + grandchild pids in {raw:?}"
    );
    (nums[0], nums[1])
}

/// Asserts that both the ACP child leader AND its spawned grandchild are dead (neither running
/// nor left un-reaped as a zombie in `/proc/<pid>/stat`).
fn assert_pgid_fully_dead(pid_file: &Path, label: &str) {
    let (leader, grandchild) = read_recorded_pids(pid_file);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let leader_dead = is_dead_or_reaped(leader);
        let gc_dead = grandchild == 0 || is_dead_or_reaped(grandchild);
        if leader_dead && gc_dead {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{label}: surviving process after teardown! leader={leader} (dead={leader_dead}), grandchild={grandchild} (dead={gc_dead})"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn is_dead_or_reaped(pid: i32) -> bool {
    if !is_pid_alive(pid) {
        return true;
    }
    // Even if PID is still in table during kernel reap, fail if zombie ('Z') persists past deadline.
    false
}

fn create_executable_shim(dir: &Path, name: &str) -> PathBuf {
    let target = std::env::current_exe().expect("current_exe");
    let dst = dir.join(name);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &dst).expect("symlink fake ACP binary");
    dst
}

async fn wait_for_pending_inbox(coord: &AcpRpcHarness, session_id: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let pending = coord.pending_for_session(session_id);
        if let Some(first) = pending.first() {
            return first.interaction_id.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pending interaction on {session_id}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ---------------------------------------------------------------------------
// 1. Manifest, [contracts], [setup] (Edge Case 1), and fail-closed config schema
// ---------------------------------------------------------------------------

async fn manifest_contracts_setup_and_config_boundaries() {
    // Host manifest parser accepts `packages/acp/plugin.toml` cleanly.
    let (parsed, enabled) = parse_plugin_manifest_str(
        "packages/acp/plugin.toml",
        Path::new("packages/acp"),
        ACP_PLUGIN_TOML,
        None,
    )
    .expect("valid PluginManifest");
    assert!(!enabled);
    assert_eq!(parsed.name, PLUGIN_NAME);
    assert_eq!(parsed.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(parsed.rpc_version, CORE_PLUGIN_RPC_VERSION);
    assert_eq!(parsed.cmd, vec![ACP_BIN_NAME.to_string()]);
    assert_eq!(parsed.groups.len(), 1);
    assert_eq!(parsed.groups[0].name, "acp");
    assert_eq!(parsed.groups[0].default_enabled, Some(false));
    // `[contracts] agent_runtime = 1` validated against canonical `impromptu_core::agent::wire`.
    let raw_toml: toml::Value = toml::from_str(ACP_PLUGIN_TOML).expect("parse raw toml");
    let contracts: BTreeMap<String, u32> = raw_toml
        .get("contracts")
        .expect("missing [contracts]")
        .clone()
        .try_into()
        .expect("decode [contracts]");
    validate_agent_runtime_contracts(&contracts).expect("valid [contracts] agent_runtime = 1");

    // Descriptor and `Acp` in-process contract registration work cleanly.
    let desc = acp_runtime_descriptor().expect("descriptor");
    assert_eq!(desc.runtime_id, "acp");
    assert!(desc.capabilities.resume);
    assert!(desc.capabilities.fork);
    assert!(desc.capabilities.cancel);
    assert!(desc.capabilities.mcp_attach);
    assert!(desc.capabilities.interactive_permissions);
    assert!(desc.capabilities.interactive_elicitation);
    assert!(desc.capabilities.live_usage);
    assert!(desc.capabilities.live_quota);
    assert!(!desc.capabilities.revert);
    assert!(!desc.capabilities.steer);
    assert_eq!(
        desc.config_schema.get("additionalProperties"),
        Some(&Value::Bool(false))
    );

    let (_coord, rt) = new_rpc_harness().await;
    let cargo_toml = include_str!("../Cargo.toml");
    for forbidden in [
        "impromptu_agents",
        "impromptu_store",
        "impromptu_turn",
        "async-trait",
    ] {
        assert!(
            !cargo_toml.contains(forbidden),
            "packages/acp/Cargo.toml must not depend on {forbidden}"
        );
    }
    let mut ctx = Context::new();
    Acp::new(Arc::clone(&rt))
        .register(&mut ctx)
        .expect("register Acp plugin");
    assert!(ctx.extensions.get::<Arc<AcpRuntime>>().is_some());

    // `[setup]` is parsed & validated by canonical `core::plugin::ManifestSetup` and covers all 4
    // optional Wave 1 presets under `require_any_binary = true` + `any_of = "acp_cli"`.
    let setup = parsed.setup.as_ref().expect("parsed.setup present");
    impromptu_core::plugin::validate_manifest_setup(
        "packages/acp/plugin.toml",
        setup,
        &parsed.cmd,
        &parsed.env,
    )
    .expect("core::plugin::validate_manifest_setup");
    assert_eq!(&manifest_setup_from_toml(ACP_PLUGIN_TOML).unwrap(), setup);
    assert!(setup.require_any_binary);
    assert_eq!(setup.requires_binaries.len(), 4);
    let bin_names: Vec<&str> = setup
        .requires_binaries
        .iter()
        .map(|b| b.effective_binary())
        .collect();
    assert_eq!(bin_names, vec!["agy", "gemini", "opencode", "muse"]);
    for entry in &setup.requires_binaries {
        assert!(
            entry.optional,
            "{} must be optional",
            entry.effective_binary()
        );
        assert_eq!(entry.any_of.as_deref(), Some("acp_cli"));
        assert!(entry.config_key.is_some());
        assert!(!entry.version_args.is_empty());
    }
    assert_eq!(setup.last_verified.as_deref(), Some("2026-12-30"));
    assert_eq!(setup.secrets.len(), 4);
    for sec in &setup.secrets {
        assert!(
            sec.optional,
            "{} must be optional (CLI OAuth also supported)",
            sec.key
        );
    }
    let shared_for = |key: &str| {
        setup
            .secrets
            .iter()
            .find(|s| s.key == key)
            .unwrap()
            .shared_with
            .clone()
    };
    assert_eq!(shared_for("GEMINI_API_KEY"), vec!["gemini", "models"]);
    assert_eq!(shared_for("ANTHROPIC_API_KEY"), vec!["claude", "models"]);
    assert_eq!(shared_for("OPENAI_API_KEY"), vec!["codex", "models"]);
    assert!(shared_for("META_API_KEY").is_empty());

    // Edge Case 1: Zero ACP binaries installed -> strictly `NeedsBinary` (never `NeedsAuth`/`Ready`),
    // even when API keys are configured AND `cli_authenticated = true`!
    let empty_dir = TempDir::new().expect("tempdir");
    let secrets_present: BTreeSet<String> = ["GEMINI_API_KEY".to_string()].into_iter().collect();
    let report_zero = evaluate_setup_readiness(
        setup,
        &BTreeMap::new(),
        &[empty_dir.path().to_path_buf()],
        &secrets_present,
        true,
    );
    assert_eq!(report_zero.state, AcpSetupState::NeedsBinary);
    assert!(report_zero.installed_presets.is_empty());
    assert_eq!(
        report_zero.missing_presets,
        vec!["agy", "gemini", "opencode", "muse"]
    );

    // Install ONLY one preset (`gemini`) -> `NeedsAuth` without key/OAuth, `Ready` with either!
    create_executable_shim(empty_dir.path(), "gemini");
    let report_no_auth = evaluate_setup_readiness(
        setup,
        &BTreeMap::new(),
        &[empty_dir.path().to_path_buf()],
        &BTreeSet::new(),
        false,
    );
    assert_eq!(report_no_auth.state, AcpSetupState::NeedsAuth);
    assert_eq!(report_no_auth.installed_presets, vec!["gemini"]);

    let report_ready_key = evaluate_setup_readiness(
        setup,
        &BTreeMap::new(),
        &[empty_dir.path().to_path_buf()],
        &secrets_present,
        false,
    );
    assert_eq!(report_ready_key.state, AcpSetupState::Ready);
    assert_eq!(report_ready_key.present_secret_keys, vec!["GEMINI_API_KEY"]);

    // Cross-preset secrets must NOT produce false-positive `Ready`: when only `gemini` is
    // installed, `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` / `META_API_KEY` stay `NeedsAuth`.
    let unrelated_for_gemini: BTreeSet<String> = [
        "ANTHROPIC_API_KEY".into(),
        "OPENAI_API_KEY".into(),
        "META_API_KEY".into(),
    ]
    .into_iter()
    .collect();
    let cross_gemini = evaluate_setup_readiness(
        setup,
        &BTreeMap::new(),
        &[empty_dir.path().to_path_buf()],
        &unrelated_for_gemini,
        false,
    );
    assert_eq!(cross_gemini.state, AcpSetupState::NeedsAuth);

    // Same for `muse` (accepts `META_API_KEY`, rejects `ANTHROPIC_API_KEY`/`GEMINI_API_KEY`),
    // while multi-provider `opencode` accepts `ANTHROPIC_API_KEY`.
    let muse_only_dir = TempDir::new().unwrap();
    create_executable_shim(muse_only_dir.path(), "muse");
    let non_meta: BTreeSet<String> = ["ANTHROPIC_API_KEY".into(), "GEMINI_API_KEY".into()]
        .into_iter()
        .collect();
    assert_eq!(
        evaluate_setup_readiness(
            setup,
            &BTreeMap::new(),
            &[muse_only_dir.path().to_path_buf()],
            &non_meta,
            false,
        )
        .state,
        AcpSetupState::NeedsAuth
    );
    let meta_only: BTreeSet<String> = ["META_API_KEY".into()].into_iter().collect();
    assert_eq!(
        evaluate_setup_readiness(
            setup,
            &BTreeMap::new(),
            &[muse_only_dir.path().to_path_buf()],
            &meta_only,
            false,
        )
        .state,
        AcpSetupState::Ready
    );
    let opencode_only_dir = TempDir::new().unwrap();
    create_executable_shim(opencode_only_dir.path(), "opencode");
    let anthropic_only: BTreeSet<String> = ["ANTHROPIC_API_KEY".into()].into_iter().collect();
    assert_eq!(
        evaluate_setup_readiness(
            setup,
            &BTreeMap::new(),
            &[opencode_only_dir.path().to_path_buf()],
            &anthropic_only,
            false,
        )
        .state,
        AcpSetupState::Ready
    );

    // `AcpRuntime::setup_report` uses injected `env_lookup` + `api_key_fp8` / `enterprise_pool_key`.
    let rt_wrong_env = AcpRuntime::with_options(
        TEST_HOST_SALT.to_vec(),
        Arc::new(|k: &str| {
            matches!(k, "ANTHROPIC_API_KEY" | "OPENAI_API_KEY" | "GEMINI_API_KEY")
                .then(|| "synthetic-other".into())
        }),
    )
    .unwrap();
    assert_eq!(
        rt_wrong_env
            .setup_report(setup, &[muse_only_dir.path().to_path_buf()])
            .state,
        AcpSetupState::NeedsAuth
    );
    // `api_key_fp8` is only a bucket-correlation fingerprint and must NOT satisfy `api_key` mode
    // without a real matching API key (prevents silent fallback to cached CLI OAuth).
    rt_wrong_env
        .apply_config_value(
            &json!({ "credential_mode": "api_key", "api_key_fp8": "0123abcd" }),
            "plugins.acp",
        )
        .unwrap();
    let fp_only_rep = rt_wrong_env.setup_report(setup, &[muse_only_dir.path().to_path_buf()]);
    assert_eq!(fp_only_rep.state, AcpSetupState::NeedsAuth);
    assert!(!fp_only_rep.cli_authenticated);
    rt_wrong_env
        .apply_config_value(
            &json!({ "credential_mode": "enterprise", "enterprise_pool_key": "enterprise:corp" }),
            "plugins.acp",
        )
        .unwrap();
    let ent_rep = rt_wrong_env.setup_report(setup, &[muse_only_dir.path().to_path_buf()]);
    assert_eq!(ent_rep.state, AcpSetupState::Ready);
    assert!(!ent_rep.cli_authenticated);
    let rt_meta_env = AcpRuntime::with_options(
        TEST_HOST_SALT.to_vec(),
        Arc::new(|k: &str| (k == "META_API_KEY").then(|| "synthetic-meta".into())),
    )
    .unwrap();
    assert_eq!(
        rt_meta_env
            .setup_report(setup, &[muse_only_dir.path().to_path_buf()])
            .state,
        AcpSetupState::Ready
    );

    let report_ready_oauth = evaluate_setup_readiness(
        setup,
        &BTreeMap::new(),
        &[empty_dir.path().to_path_buf()],
        &BTreeSet::new(),
        true,
    );
    assert_eq!(report_ready_oauth.state, AcpSetupState::Ready);

    // Invalid configured binary override -> fail-closed `Error`.
    let mut bad_override = BTreeMap::new();
    bad_override.insert(
        "gemini_binary_path".to_string(),
        empty_dir
            .path()
            .join("missing-gemini")
            .to_string_lossy()
            .into_owned(),
    );
    let report_err = evaluate_setup_readiness(
        setup,
        &bad_override,
        &[empty_dir.path().to_path_buf()],
        &secrets_present,
        true,
    );
    assert_eq!(report_err.state, AcpSetupState::Error);
    assert_eq!(
        report_err.error_code.as_deref(),
        Some("invalid_binary_path")
    );

    // Fail-closed config boundary checks: unknown keys, plaintext secrets in `child_env`, loader env
    // injection (`LD_PRELOAD`, `NODE_OPTIONS`), wildcards, non-hex `api_key_fp8`, missing command.
    for bad_cfg in [
        json!({ "unknown_knob": true }),
        json!({ "child_env": { "GEMINI_API_KEY": "leaked" } }),
        json!({ "child_env": { "CUSTOM_SECRET_TOKEN": "leaked" } }),
        json!({ "child_env": { "LD_PRELOAD": "/tmp/evil.so" } }),
        json!({ "env_passthrough": ["NODE_OPTIONS"] }),
        json!({ "env_passthrough": ["GEMINI_*"] }),
        json!({ "api_key_fp8": "NOT_HEX!" }),
        json!({ "preset": null }),
        json!({ "preset": "nonexistent_preset" }),
        json!({ "handshake_timeout_ms": 10 }),
        json!({ "profiles": { "agy": { "command": "/bin/true" } } }),
        json!({ "credential_mode": "bogus" }),
        json!({ "credential_mode": "enterprise" }),
        json!({ "credential_mode": "enterprise", "enterprise_pool_key": "sub:fake" }),
        json!({ "credential_mode": "enterprise", "enterprise_pool_key": "api_key:deadbeef" }),
    ] {
        assert!(
            AcpRuntimeConfig::parse_value(&bad_cfg, "plugins.acp").is_err(),
            "expected config rejection for {bad_cfg}"
        );
    }

    // Deep per-session overlay (`overlay_value`) preserves `[plugins.acp]` `profiles`, `child_env`,
    // `env_passthrough`, `config_options`, and `client_capabilities` while overriding specified
    // keys, and fails closed on non-object overlays or malformed nested maps.
    let fake_exe = fake_server_exe();
    let base_cfg = AcpRuntimeConfig::parse_value(
        &json!({
            "preset": "gemini",
            "gemini_binary_path": fake_exe,
            "child_env": { "BASE_A": "1", "SHARED": "base" },
            "env_passthrough": ["LANG"],
            "config_options": { "mode": "safe", "theme": "minimal" },
            "client_capabilities": { "elicitation": true },
            "profiles": {
                "alpha": {
                    "command": fake_exe,
                    "args": ["--alpha"],
                    "env": { "P_BASE": "keep", "P_SHARED": "base" }
                },
                "beta": {
                    "command": fake_exe,
                    "args": ["--beta"]
                }
            }
        }),
        "plugins.acp",
    )
    .expect("valid base config");
    let merged = base_cfg
        .overlay_value(
            &json!({
                "preset": "alpha",
                "child_env": { "SHARED": "session", "EXTRA": "2" },
                "env_passthrough": ["LC_ALL"],
                "config_options": { "mode": "fast", "verbosity": "low", "env": "prod" },
                "client_capabilities": {},
                "profiles": {
                    "alpha": {
                        "env": { "P_SHARED": "session", "P_NEW": "1" },
                        "default_model": "alpha-override-m"
                    },
                    "gamma": { "command": fake_exe, "args": ["--gamma"] }
                }
            }),
            "spec.runtime_config",
        )
        .expect("deep overlay_value");
    assert_eq!(merged.preset.as_deref(), Some("alpha"));
    assert_eq!(
        merged.gemini_binary_path.as_deref(),
        Some(fake_exe.as_str())
    );
    assert_eq!(merged.child_env.get("BASE_A").map(String::as_str), Some("1"));
    assert_eq!(
        merged.child_env.get("SHARED").map(String::as_str),
        Some("session")
    );
    assert_eq!(merged.child_env.get("EXTRA").map(String::as_str), Some("2"));
    assert_eq!(merged.env_passthrough, vec!["LANG", "LC_ALL"]);
    assert_eq!(merged.config_options.get("mode"), Some(&json!("fast")));
    assert_eq!(merged.config_options.get("theme"), Some(&json!("minimal")));
    assert_eq!(merged.config_options.get("verbosity"), Some(&json!("low")));
    assert_eq!(merged.config_options.get("env"), Some(&json!("prod")));
    assert!(merged.client_capabilities.elicitation);
    let alpha = merged.profiles.get("alpha").expect("alpha preserved");
    assert_eq!(alpha.args, vec!["--alpha"]);
    assert_eq!(alpha.default_model.as_deref(), Some("alpha-override-m"));
    assert_eq!(alpha.env.get("P_BASE").map(String::as_str), Some("keep"));
    assert_eq!(
        alpha.env.get("P_SHARED").map(String::as_str),
        Some("session")
    );
    assert_eq!(alpha.env.get("P_NEW").map(String::as_str), Some("1"));
    assert!(merged.profiles.contains_key("beta"));
    assert!(merged.profiles.contains_key("gamma"));

    for bad_overlay in [
        Value::Null,
        json!("gemini"),
        json!(42),
        json!(["gemini"]),
        json!({ "child_env": "not-a-map" }),
        json!({ "config_options": 1 }),
        json!({ "client_capabilities": null }),
        json!({ "profiles": [] }),
        json!({ "profiles": { "alpha": "not-an-object" } }),
        json!({ "unknown_key": true }),
    ] {
        assert!(
            base_cfg
                .overlay_value(&bad_overlay, "spec.runtime_config")
                .is_err(),
            "expected overlay_value fail-closed rejection for {bad_overlay}"
        );
    }

    // `AcpRuntime::setup_report` + `search_dirs` honor injected `env_lookup` and reject
    // cross-preset secrets on a `gemini`-only config.
    let rt_cross_preset = AcpRuntime::with_options(
        TEST_HOST_SALT.to_vec(),
        Arc::new(|k: &str| match k {
            "PATH" => Some(String::new()),
            "ANTHROPIC_API_KEY" => Some("wrong-preset-anthropic".into()),
            "OPENAI_API_KEY" => Some("wrong-preset-openai".into()),
            "META_API_KEY" => Some("wrong-preset-meta".into()),
            _ => None,
        }),
    )
    .unwrap();
    rt_cross_preset.apply_config(base_cfg.clone()).unwrap();
    let cross_rep = rt_cross_preset.setup_report(setup, &rt_cross_preset.search_dirs());
    assert_eq!(cross_rep.installed_presets, vec!["gemini"]);
    assert_eq!(cross_rep.state, AcpSetupState::NeedsAuth);
    assert_eq!(
        cross_rep.present_secret_keys,
        vec!["META_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY"]
    );

    let rt_authed = AcpRuntime::with_options(
        TEST_HOST_SALT.to_vec(),
        Arc::new(|k: &str| match k {
            "PATH" => Some(String::new()),
            "GEMINI_API_KEY" => Some("injected-only-key".into()),
            _ => None,
        }),
    )
    .unwrap();
    rt_authed.apply_config(base_cfg).unwrap();
    assert_eq!(
        rt_authed
            .setup_report(setup, &rt_authed.search_dirs())
            .state,
        AcpSetupState::Ready
    );

    // Strict JSON-RPC 2.0 frame validation rejects malformed inputs deterministically.
    for bad_line in [
        "not json",
        "[]",
        r#"{"id":1,"result":{}}"#,
        r#"{"jsonrpc":"1.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{"code":-32603,"message":"x"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","result":{}}"#,
        r#"{"jsonrpc":"2.0","id":null,"method":"initialize"}"#,
        r#"{"jsonrpc":"2.0","method":"","params":{}}"#,
        r#"{"jsonrpc":"2.0","method":"session/update","params":"scalar"}"#,
    ] {
        assert!(
            parse_jsonrpc_line(bad_line).is_err(),
            "expected JSON-RPC frame rejection for {bad_line}"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. All 4 Wave 1 presets (`agy`, `gemini`, `opencode`, `muse`) + Edge Case 2 custom profile
// ---------------------------------------------------------------------------

async fn all_four_wave1_presets_custom_profile_and_env_scrubbing() {
    assert_eq!(ALL_BUILTIN_PRESETS.len(), 4);
    let tmp = TempDir::new().expect("tempdir");
    let bin_dir = tmp.path().join("bin");
    let work_dir = tmp.path().join("work");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();

    let agy_bin = create_executable_shim(&bin_dir, "agy");
    let gemini_bin = create_executable_shim(&bin_dir, "gemini");
    let opencode_bin = create_executable_shim(&bin_dir, "opencode");
    let muse_bin = create_executable_shim(&bin_dir, "muse");
    let custom_bin = create_executable_shim(&bin_dir, "my-custom-acp");

    // Verify all 4 built-in presets launch with their exact authoritative ACP v1 flags + env.
    let expected: &[(BuiltinPreset, &[&str], Option<&str>, &str)] = &[
        (BuiltinPreset::Agy, &["acp"], None, "google"),
        (BuiltinPreset::Gemini, &["--acp"], None, "google"),
        (BuiltinPreset::Opencode, &["acp"], None, "opencode"),
        (BuiltinPreset::Muse, &["acp"], Some("on"), "meta"),
    ];

    // Set an un-allowlisted secret in a dedicated test-only check via `AcpRuntime` + child env:
    // verify `MUSE_EXPERIMENTAL_ACP=on` is set ONLY for `muse` and exact argv matches each preset.
    let (coord, _rt) = new_rpc_harness().await;
    let mut cfg_set = AgentsConfigSet::default();
    cfg_set.plugin_configs.insert(
        "acp".into(),
        json!({
            "agy_binary_path": agy_bin.to_string_lossy(),
            "gemini_binary_path": gemini_bin.to_string_lossy(),
            "opencode_binary_path": opencode_bin.to_string_lossy(),
            "muse_binary_path": muse_bin.to_string_lossy(),
            // Edge Case 2: user-defined custom ACP server profile, zero code changes!
            "profiles": {
                "my-acp": {
                    "command": custom_bin.to_string_lossy(),
                    "args": ["--stdio-acp", "--v1"],
                    "env": { "MY_ACP_MODE": "strict" },
                    "display_name": "My Custom ACP Server",
                    "provider_family": "custom",
                    "default_model": "my-model-v1"
                }
            }
        }),
    );

    // `list_presets` reports all 4 built-ins + `my-acp` as installed.
    let parsed_cfg =
        AcpRuntimeConfig::parse_value(cfg_set.plugin_configs.get("acp").unwrap(), "plugins.acp")
            .unwrap();
    let listed = parsed_cfg.list_presets(std::slice::from_ref(&bin_dir));
    assert_eq!(listed.len(), 5);
    assert!(listed
        .iter()
        .all(|p| p.installed && p.resolved_binary.is_some()));
    assert_eq!(
        listed.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        vec!["agy", "gemini", "opencode", "muse", "my-acp"]
    );

    for (preset, _, _, _) in expected {
        let id = preset.as_str();
        cfg_set.agents.insert(
            id.into(),
            AgentProfileConfig {
                runtime: "acp".into(),
                runtime_config: json!({ "preset": id }),
                ..AgentProfileConfig::default()
            },
        );
    }
    // Edge Case 2 agent binding `[agents.my-acp] runtime = "acp", runtime_config = { preset = "my-acp" }`.
    cfg_set.agents.insert(
        "my-acp".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({ "preset": "my-acp" }),
            ..AgentProfileConfig::default()
        },
    );
    coord
        .apply_config(cfg_set)
        .expect("apply all 4 presets + custom profile");

    for (preset, exp_args, exp_muse_env, exp_provider) in expected {
        let id = preset.as_str();
        let log_path = tmp.path().join(format!("{id}.jsonl"));
        let mut req = CreateSessionRequest::new(id, work_dir.to_string_lossy().into_owned());
        req.runtime_config_override = Some(json!({
            "child_env": {
                ENV_MODE: "full",
                ENV_LOG: log_path.to_string_lossy(),
            }
        }));
        let sess = coord
            .create_session(req)
            .await
            .expect("create preset session");
        assert_eq!(sess.status, SessionStatus::Ready);
        assert_eq!(sess.origin, agent_origin("acp"));
        if *preset == BuiltinPreset::Muse {
            assert_eq!(preset.spec().default_model, Some("muse-spark-1.2"));
        }

        let handle = coord
            .start_turn(&sess.session_id, ti(format!("hello-{id}")))
            .await
            .expect("start turn");
        let outcome = handle.wait().await.expect("await turn");
        assert_eq!(outcome.status, TurnCompletionStatus::Completed);
        assert_eq!(
            outcome.message.as_deref(),
            Some(format!("ack:hello-{id}").as_str())
        );

        let snap = coord
            .usage_snapshot(&sess.session_id)
            .await
            .expect("usage snap");
        assert_eq!(snap.events.len(), 1);
        assert_eq!(snap.events[0].target.provider_family, *exp_provider);

        coord.close_session(&sess.session_id).await.expect("close");

        let entries = read_jsonl(&log_path);
        let startup = entries
            .iter()
            .find(|e| e["event"] == "startup")
            .expect("startup log");
        let got_args: Vec<&str> = startup["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(&got_args, exp_args, "preset '{id}' argv mismatch");
        assert_eq!(
            startup["env"]["MUSE_EXPERIMENTAL_ACP"].as_str(),
            *exp_muse_env,
            "preset '{id}' MUSE_EXPERIMENTAL_ACP mismatch"
        );
        assert_eq!(
            startup["env"]["SUPER_SECRET_TOKEN_PRESENT"].as_bool(),
            Some(false),
            "un-allowlisted secret must be scrubbed"
        );
    }

    // Run custom `[plugins.acp.profiles.my-acp]` end-to-end (Edge Case 2).
    let custom_log = tmp.path().join("my-acp.jsonl");
    let pid_file = tmp.path().join("my-acp.pids");
    let mut custom_req =
        CreateSessionRequest::new("my-acp", work_dir.to_string_lossy().into_owned());
    custom_req.runtime_config_override = Some(json!({
        "child_env": {
            ENV_MODE: "full",
            ENV_LOG: custom_log.to_string_lossy(),
            ENV_PIDS: pid_file.to_string_lossy(),
            "MY_ACP_MODE": "strict",
        }
    }));
    let custom_sess = coord
        .create_session(custom_req)
        .await
        .expect("create custom profile session");
    let turn = coord
        .start_turn(&custom_sess.session_id, ti("custom-ping"))
        .await
        .expect("custom start_turn");
    let out = turn.wait().await.expect("custom turn done");
    assert_eq!(out.status, TurnCompletionStatus::Completed);
    assert_eq!(out.message.as_deref(), Some("ack:custom-ping"));
    let custom_snap = coord.usage_snapshot(&custom_sess.session_id).await.unwrap();
    assert_eq!(custom_snap.events[0].target.provider_family, "custom");
    assert_eq!(custom_snap.events[0].target.model, "my-model-v1");
    assert_eq!(
        custom_snap.events[0].target.effective_bucket_key,
        "acp:sub:my-acp.default:rolling"
    );
    coord.close_session(&custom_sess.session_id).await.unwrap();
    assert_pgid_fully_dead(&pid_file, "custom profile close");

    let custom_entries = read_jsonl(&custom_log);
    let custom_startup = custom_entries
        .iter()
        .find(|e| e["event"] == "startup")
        .unwrap();
    assert_eq!(custom_startup["args"], json!(["--stdio-acp", "--v1"]));
    assert_eq!(custom_startup["env"]["MY_ACP_MODE"], json!("strict"));

    // Plugin-level `[plugins.acp]` config applied via `runtime.apply_config_value(...)` layers
    // cleanly into in-process `AgentCoordinator` sessions without clobbering `profiles`,
    // `*_binary_path`, `child_env`, `env_passthrough`, `config_options`, `client_capabilities`, or
    // timeouts — and forwards profile/preset `default_model` when `spec.model` is None!
    std::env::set_var("SUPER_SECRET_TOKEN", "synthetic-passthrough-check");
    let (layer_coord, layer_rt) = new_rpc_harness().await;
    layer_rt
        .apply_config_value(
            &json!({
                "muse_binary_path": fake_server_exe(),
                "child_env": { "PLUGIN_BASE_ENV": "keep_me", "SHARED_ENV": "from_plugin" },
                "env_passthrough": ["SUPER_SECRET_TOKEN"],
                "config_options": { "plugin_opt": "base_val", "shared_opt": "base" },
                "client_capabilities": { "elicitation": true },
                "interaction_timeout_ms": 4321,
                "profiles": {
                    "team-acp": {
                        "command": fake_server_exe(),
                        "args": ["--team-acp"],
                        "env": { "PROFILE_BASE_ENV": "profile_val" },
                        "provider_family": "custom",
                        "default_model": "team-model-v2"
                    },
                    "sibling-acp": {
                        "command": fake_server_exe(),
                        "args": ["--sibling"]
                    }
                }
            }),
            "plugins.acp",
        )
        .expect("apply plugin-level [plugins.acp] config");

    let mut layered_agents = BTreeMap::new();
    layered_agents.insert(
        "team-worker".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            model: None,
            runtime_config: json!({
                "preset": "team-acp",
                "child_env": { "SHARED_ENV": "from_agent", "AGENT_ONLY_ENV": "yes" },
                "env_passthrough": ["HOME"],
                "config_options": { "shared_opt": "agent", "agent_opt": true },
            }),
            ..AgentProfileConfig::default()
        },
    );
    layered_agents.insert(
        "muse-default".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            model: None,
            runtime_config: json!({ "preset": "muse" }),
            ..AgentProfileConfig::default()
        },
    );
    layer_coord
        .apply_config(AgentsConfigSet {
            agents: layered_agents,
            ..AgentsConfigSet::default()
        })
        .unwrap();

    let team_log = tmp.path().join("team-acp.jsonl");
    let team_pids = tmp.path().join("team-acp.pids");
    let mut team_req =
        CreateSessionRequest::new("team-worker", work_dir.to_string_lossy().into_owned());
    team_req.runtime_config_override = Some(json!({
        "child_env": {
            ENV_MODE: "full",
            ENV_LOG: team_log.to_string_lossy(),
            ENV_PIDS: team_pids.to_string_lossy(),
            ENV_CAPS: "config_opts",
        }
    }));
    let team_sess = layer_coord
        .create_session(team_req)
        .await
        .expect("open session resolving plugin-level [plugins.acp.profiles.team-acp]");
    // Inherited `client_capabilities.elicitation = true` and `interaction_timeout_ms = 4321` work!
    let et = layer_coord
        .start_turn(&team_sess.session_id, ti("ask_elicit"))
        .await
        .unwrap();
    let eiid = wait_for_pending_inbox(&layer_coord, &team_sess.session_id).await;
    assert_eq!(
        layer_coord.pending_for_session(&team_sess.session_id)[0].timeout_ms,
        Some(4321)
    );
    layer_coord
        .resolve_interaction(
            &eiid,
            InteractionDecision::accept(&eiid, Some(json!({ "ok": true }))),
        )
        .await
        .unwrap();
    let eout = et.wait().await.unwrap();
    assert_eq!(eout.status, TurnCompletionStatus::Completed);
    layer_coord
        .close_session(&team_sess.session_id)
        .await
        .unwrap();
    std::env::remove_var("SUPER_SECRET_TOKEN");
    assert_pgid_fully_dead(&team_pids, "team-acp close");

    let team_entries = read_jsonl(&team_log);
    let team_startup = team_entries
        .iter()
        .find(|e| e["event"] == "startup")
        .unwrap();
    assert_eq!(team_startup["args"], json!(["--team-acp"]));
    assert_eq!(team_startup["env"]["PLUGIN_BASE_ENV"], json!("keep_me"));
    assert_eq!(
        team_startup["env"]["PROFILE_BASE_ENV"],
        json!("profile_val")
    );
    assert_eq!(team_startup["env"]["SHARED_ENV"], json!("from_agent"));
    assert_eq!(team_startup["env"]["AGENT_ONLY_ENV"], json!("yes"));
    assert_eq!(
        team_startup["env"]["SUPER_SECRET_TOKEN_PRESENT"],
        json!(true)
    );
    let team_init = team_entries
        .iter()
        .find(|e| e["frame"]["method"] == "initialize")
        .unwrap();
    assert_eq!(
        team_init["frame"]["params"]["clientCapabilities"]["elicitation"],
        json!({ "form": {}, "url": {} })
    );
    let team_opts: BTreeMap<String, Value> = team_entries
        .iter()
        .filter(|e| e["frame"]["method"] == "session/set_config_option")
        .map(|e| {
            (
                e["frame"]["params"]["configId"]
                    .as_str()
                    .unwrap()
                    .to_string(),
                e["frame"]["params"]["value"].clone(),
            )
        })
        .collect();
    assert_eq!(team_opts.get("plugin_opt"), Some(&json!("base_val")));
    assert_eq!(team_opts.get("shared_opt"), Some(&json!("agent")));
    assert_eq!(team_opts.get("agent_opt"), Some(&json!(true)));
    assert_eq!(
        team_opts.get("model"),
        Some(&json!("team-model-v2")),
        "profile default_model must be forwarded when server advertises model SessionConfigOption"
    );

    // `muse` preset with `muse_binary_path` from `[plugins.acp]` + `model: None` forwards
    // `muse-spark-1.2` via `session/set_config_option`.
    let muse_log = tmp.path().join("muse-default-model.jsonl");
    let muse_pids = tmp.path().join("muse-default-model.pids");
    let mut muse_req =
        CreateSessionRequest::new("muse-default", work_dir.to_string_lossy().into_owned());
    muse_req.runtime_config_override = Some(json!({
        "child_env": {
            ENV_MODE: "full",
            ENV_LOG: muse_log.to_string_lossy(),
            ENV_PIDS: muse_pids.to_string_lossy(),
            ENV_CAPS: "config_opts",
        }
    }));
    let muse_sess = layer_coord.create_session(muse_req).await.unwrap();
    layer_coord
        .close_session(&muse_sess.session_id)
        .await
        .unwrap();
    assert_pgid_fully_dead(&muse_pids, "muse-default close");
    let muse_entries = read_jsonl(&muse_log);
    assert!(muse_entries.iter().any(|e| {
        e["frame"]["method"] == "session/set_config_option"
            && e["frame"]["params"]["configId"] == "model"
            && e["frame"]["params"]["value"] == "muse-spark-1.2"
    }));

    // Non-object `spec.runtime_config` fails closed in direct `AgentRuntime::open_session`.
    for bad_rc in [Value::Null, json!("not-an-object"), json!(42), json!(["a"])] {
        let bad_spec = AgentSessionSpec {
            session_id: "asess-bad-rc".into(),
            agent_id: "bad".into(),
            runtime_id: "acp".into(),
            open_mode: SessionOpenMode::Create,
            cwd: work_dir.to_string_lossy().into_owned(),
            model: None,
            effort: None,
            mcp_capabilities: Vec::new(),
            mcp_mounts: Vec::new(),
            subscribed_hooks: Vec::new(),
            system_prompt_append: None,
            isolation: Default::default(),
            account_id: None,
            task_id: None,
            thread_id: None,
            tool_policy: AgentToolPolicy::default(),
            spawn_depth: 0,
            max_stop_continuations: 1,
            runtime_config: bad_rc.clone(),
            bridges: None,
        };
        let sink = AcpEventSink::new(
            Arc::new(|_, _| Box::pin(async { Ok(()) })),
            Arc::new(|_| Box::pin(async {})),
        );
        let err = layer_rt
            .open_session(bad_spec, sink)
            .await
            .expect_err("non-object runtime_config must fail closed");
        assert!(
            err.contains("expected JSON object"),
            "unexpected err for {bad_rc}: {err}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Full ACP v1 lifecycle: streaming updates, tool diffs, MCP mounts, resume/load & fork
// ---------------------------------------------------------------------------

async fn full_acp_v1_lifecycle_streaming_diffs_mcp_resume_and_fork() {
    let tmp = TempDir::new().expect("tempdir");
    let log_path = tmp.path().join("lifecycle.jsonl");
    let pid_path = tmp.path().join("lifecycle.pids");
    let (coord, _rt) = new_rpc_harness().await;

    let mut cfg = AgentsConfigSet::default();
    cfg.agents.insert(
        "gemini-dev".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            model: Some("gemini-2.5-pro".into()),
            effort: Some("high".into()),
            mcp_capabilities: Some(vec!["store".into(), "tasks".into()]),
            system_prompt_append: Some("Follow repo invariants.".into()),
            runtime_config: json!({
                "preset": "gemini",
                "command": fake_server_exe(),
                "args": ["--acp"],
                "default_mode": "architect",
                "config_options": { "sandbox": true },
                "child_env": {
                    ENV_MODE: "full",
                    ENV_CAPS: "http,fork,close,sysprompt,config_opts",
                    ENV_LOG: log_path.to_string_lossy(),
                    ENV_PIDS: pid_path.to_string_lossy(),
                }
            }),
            ..AgentProfileConfig::default()
        },
    );
    coord.apply_config(cfg).unwrap();

    // Create session with both stdio and streamable-http MCP mounts + thread binding.
    let mut req =
        CreateSessionRequest::new("gemini-dev", tmp.path().to_string_lossy().into_owned());
    req.thread_id = Some("thread-lifecycle".into());
    req.mcp_mounts = vec![
        McpMountSpec {
            name: "impromptu-stdio".into(),
            transport: McpMountTransport::Stdio {
                command: "/usr/bin/env".into(),
                args: vec!["imp-mcp".into()],
            },
            capabilities: vec!["store".into()],
            has_bearer_auth: false,
        },
        McpMountSpec {
            name: "impromptu-http".into(),
            transport: McpMountTransport::StreamableHttp {
                url: "http://127.0.0.1:8787/mcp".into(),
            },
            capabilities: vec!["tasks".into()],
            has_bearer_auth: false,
        },
    ];
    let sess = coord.create_session(req).await.expect("create_session");
    assert_eq!(sess.runtime_session_id.as_deref(), Some("acp-sess-1"));

    // Run full streaming turn and inspect canonical `AgentEvent` tape in exact FIFO order.
    let turn = coord
        .start_turn(&sess.session_id, ti("stream_full"))
        .await
        .expect("start_turn");
    let done = turn.wait().await.expect("await turn");
    assert_eq!(done.status, TurnCompletionStatus::Completed);
    assert_eq!(done.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(done.message.as_deref(), Some("Hello from ACP v1!"));

    let tape = coord.read_tape(&sess.session_id);
    assert!(
        tape.iter()
            .all(|e| e.origin == "agent:acp" && e.runtime_id == "acp"),
        "every tape frame must carry origin = agent:acp"
    );
    // Strict FIFO ordering: `TurnCompleted` must be the final tape entry.
    assert!(matches!(
        tape.last().map(|e| &e.event),
        Some(AgentEvent::TurnCompleted {
            status: TurnCompletionStatus::Completed,
            ..
        })
    ));
    assert!(tape.iter().any(|e| matches!(
        &e.event,
        AgentEvent::ThoughtDelta { delta, item_id }
            if delta == "inspecting workspace..." && item_id.as_deref() == Some("thought-1")
    )));
    let tool_phases: Vec<(String, ToolCallPhase, Option<DoorClass>)> = tape
        .iter()
        .filter_map(|e| match &e.event {
            AgentEvent::ToolCall {
                tool_name,
                phase,
                door,
                ..
            } => Some((tool_name.clone(), *phase, *door)),
            _ => None,
        })
        .collect();
    assert_eq!(
        tool_phases,
        vec![
            (
                "edit_file".into(),
                ToolCallPhase::Started,
                Some(DoorClass::TwoWay)
            ),
            (
                "edit_file".into(),
                ToolCallPhase::Progress,
                Some(DoorClass::TwoWay)
            ),
            (
                "edit_file".into(),
                ToolCallPhase::Completed,
                Some(DoorClass::TwoWay)
            ),
        ]
    );
    assert!(tape.iter().any(|e| matches!(
        &e.event,
        AgentEvent::DiffUpdated { files, unified_diff: Some(diff), .. }
            if files.len() == 1
                && files[0].path == "src/lib.rs"
                && files[0].status == DiffFileStatus::Modified
                && files[0].additions == 2
                && files[0].deletions == 1
                && diff.contains("+    42")
                && diff.contains("+pub fn extra() {}")
    )));
    assert!(tape.iter().any(|e| matches!(
        &e.event,
        AgentEvent::SubagentUpdated { subagent_id, status: SubagentStatus::Completed, name: Some(n), .. }
            if subagent_id == "sub-1" && n == "verifier"
    )));
    assert!(tape.iter().any(|e| matches!(
        &e.event,
        AgentEvent::HookFired { hook_name, phase: HookPhase::Completed, .. }
            if hook_name == "acp.compaction"
    )));
    let msg_chunks: Vec<&str> = tape
        .iter()
        .filter_map(|e| match &e.event {
            AgentEvent::MessageDelta {
                role: MessageRole::Assistant,
                delta,
                ..
            } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(msg_chunks, vec!["Hello from ", "ACP v1!"]);

    // Verify every streamed `AgentEventEnvelope` carries canonical `origin = "agent:acp"` and the
    // assistant stream concatenates to the exact final turn text.
    assert!(tape.iter().all(|e| e.origin == "agent:acp"));
    assert_eq!(msg_chunks.concat(), "Hello from ACP v1!");

    // Fork session via ACP `session/fork` (returning distinct child native session ID).
    let forked = coord
        .fork_session(ForkSessionRequest::new(&sess.session_id))
        .await
        .expect("fork_session");
    assert_eq!(
        forked.runtime_session_id.as_deref(),
        Some("acp-sess-1-fork-1")
    );
    coord.close_session(&forked.session_id).await.unwrap();

    // Close original session -> triggers `session/close` + full PGID reap.
    coord.close_session(&sess.session_id).await.expect("close");
    assert_pgid_fully_dead(&pid_path, "lifecycle close");

    // Resume original session -> spawns fresh subprocess, calls `session/load` with `acp-sess-1`,
    // drains replayed history, and runs a follow-up turn cleanly!
    let resumed = coord
        .resume_session(ResumeSessionRequest::new(&sess.session_id))
        .await
        .expect("resume_session");
    assert_eq!(resumed.status, SessionStatus::Ready);
    assert_eq!(resumed.runtime_session_id.as_deref(), Some("acp-sess-1"));
    let turn2 = coord
        .start_turn(&resumed.session_id, ti("after-load"))
        .await
        .unwrap();
    let out2 = turn2.wait().await.unwrap();
    assert_eq!(out2.status, TurnCompletionStatus::Completed);
    assert_eq!(out2.message.as_deref(), Some("ack:after-load"));
    coord.close_session(&resumed.session_id).await.unwrap();

    // Resume with `sessionCapabilities.resume` advertised prefers `session/resume` over `session/load`.
    let mut resume_req = ResumeSessionRequest::new(&sess.session_id);
    resume_req.runtime_config_override = Some(json!({
        "child_env": {
            ENV_MODE: "full",
            ENV_CAPS: "resume,close,http",
            ENV_LOG: log_path.to_string_lossy(),
        }
    }));
    let resumed2 = coord
        .resume_session(resume_req)
        .await
        .expect("session/resume");
    coord.close_session(&resumed2.session_id).await.unwrap();

    // Inspect recorded ACP wire methods: initialize, session/new (with mcpServers + systemPrompt),
    // session/set_mode, session/set_config_option (model, thought_level, sandbox), session/prompt,
    // session/fork, session/close, session/load, session/resume.
    let wire = read_jsonl(&log_path);
    let methods: Vec<&str> = wire
        .iter()
        .filter_map(|e| e.get("frame")?.get("method")?.as_str())
        .collect();
    for required in [
        "initialize",
        "session/new",
        "session/set_mode",
        "session/set_config_option",
        "session/prompt",
        "session/fork",
        "session/close",
        "session/load",
        "session/resume",
    ] {
        assert!(
            methods.contains(&required),
            "missing expected ACP method '{required}' in {methods:?}"
        );
    }
    let init_frame = wire
        .iter()
        .find_map(|e| {
            let f = e.get("frame")?;
            (f["method"] == "initialize").then_some(f)
        })
        .unwrap();
    assert_eq!(
        init_frame["params"]["protocolVersion"],
        json!(ACP_PROTOCOL_VERSION)
    );
    assert_eq!(
        init_frame["params"]["clientCapabilities"]["fs"]["readTextFile"],
        json!(false)
    );
    assert_eq!(
        init_frame["params"]["clientCapabilities"]["terminal"],
        json!(false)
    );
    assert_eq!(
        init_frame["params"]["clientInfo"]["name"],
        json!("impromptu-acp")
    );

    let new_frame = wire
        .iter()
        .find_map(|e| {
            let f = e.get("frame")?;
            (f["method"] == "session/new").then_some(f)
        })
        .unwrap();
    let mcp_servers = new_frame["params"]["mcpServers"].as_array().unwrap();
    assert_eq!(mcp_servers.len(), 3);
    assert!(mcp_servers
        .iter()
        .any(|s| s["name"] == "impromptu-stdio" && s.get("type").is_none()));
    assert!(mcp_servers
        .iter()
        .any(|s| s["name"] == "impromptu-http" && s["type"] == "http"));
    assert!(mcp_servers
        .iter()
        .any(|s| s["name"] == "impromptu" && s["type"] == "http"));
    assert_eq!(new_frame["params"]["systemPrompt"]["mode"], json!("append"));

    // Fail-closed capability gate: HTTP MCP mount rejected when `mcpCapabilities.http == false`.
    let mut bad_http =
        CreateSessionRequest::new("gemini-dev", tmp.path().to_string_lossy().into_owned());
    bad_http.runtime_config_override = Some(json!({
        "child_env": { ENV_MODE: "full", ENV_CAPS: "" }
    }));
    bad_http.mcp_mounts = vec![McpMountSpec {
        name: "http-only".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:8787/mcp".into(),
        },
        capabilities: vec!["store".into()],
        has_bearer_auth: false,
    }];
    let http_err = coord
        .create_session(bad_http)
        .await
        .expect_err("HTTP MCP without capability must fail");
    assert!(http_err.contains("mcpCapabilities.http"), "got: {http_err}");
}

// ---------------------------------------------------------------------------
// 4. Bidirectional `session/request_permission` + `elicitation/create` (Edge Case 3)
// ---------------------------------------------------------------------------

async fn single_gate_loopback_mcp_permissions_and_fail_closed_guards() {
    use impromptu_acp::protocol::{
        extract_mcp_tool_target, AcpToolCallPayload, SingleGateMcpDecision, SingleGateMcpPolicy,
    };

    let mk_call = |name: Option<&str>, title: Option<&str>, raw_input: Option<Value>| {
        AcpToolCallPayload {
            tool_call_id: "tc-1".into(),
            name: name.map(str::to_string),
            title: title.map(str::to_string),
            raw_input,
            ..Default::default()
        }
    };

    let policy = SingleGateMcpPolicy {
        servers: BTreeSet::from(["impromptu".to_string()]),
        denied_tools: BTreeSet::from([
            "mcp__impromptu__task_delete".to_string(),
            "bare_denied".to_string(),
        ]),
        always_ask_tools: BTreeSet::from([
            "mcp__impromptu__store_post".to_string(),
            "bare_denied".to_string(),
            "bare_ask".to_string(),
        ]),
    };

    assert_eq!(
        policy.evaluate(&mk_call(
            Some("mcp__impromptu__store_conversation"),
            None,
            None
        )),
        SingleGateMcpDecision::AllowOnce
    );
    for input in [
        json!({ "ServerName": "impromptu", "ToolName": "store_conversation", "Arguments": {} }),
        json!({ "serverName": "impromptu", "toolName": "store_conversation" }),
        json!({ "server_name": "impromptu", "tool_name": "store_conversation" }),
    ] {
        assert_eq!(
            policy.evaluate(&mk_call(Some("call_mcp_tool"), None, Some(input))),
            SingleGateMcpDecision::AllowOnce
        );
    }
    // Conflicting, padded, empty, or non-string alias fields fail closed.
    for bad_input in [
        json!({ "ServerName": "impromptu", "server_name": "evil", "ToolName": "store_reply" }),
        json!({ "ServerName": "impromptu", "ToolName": "store_reply", "toolName": "task_delete" }),
        json!({ "ServerName": "impromptu ", "ToolName": "store_reply" }),
        json!({ "ServerName": "impromptu", "ToolName": "" }),
        json!({ "ServerName": 123, "ToolName": "store_reply" }),
        json!({ "ServerName": "other", "ToolName": "store_reply" }),
    ] {
        assert_eq!(
            policy.evaluate(&mk_call(Some("call_mcp_tool"), None, Some(bad_input))),
            SingleGateMcpDecision::Forward
        );
    }
    // Never extract MCP target from title alone or from non-wrapper tools.
    let valid_input = Some(json!({ "ServerName": "impromptu", "ToolName": "store_conversation" }));
    assert_eq!(
        extract_mcp_tool_target(&mk_call(None, Some("call_mcp_tool"), valid_input.clone())),
        None
    );
    assert_eq!(
        extract_mcp_tool_target(&mk_call(
            None,
            Some("mcp__impromptu__store_conversation"),
            None
        )),
        None
    );
    assert_eq!(
        extract_mcp_tool_target(&mk_call(Some("run_shell"), None, valid_input.clone())),
        None
    );
    for bad_name in ["mcp____foo", "mcp__impromptu__", "mcp__impromptu", "mcp__impromptu __foo"] {
        assert_eq!(extract_mcp_tool_target(&mk_call(Some(bad_name), None, None)), None);
    }
    // denied_tools (qualified, bare, or wrapper) beats always_ask_tools; always_ask forwards.
    assert_eq!(
        policy.evaluate(&mk_call(
            Some("call_mcp_tool"),
            None,
            Some(json!({ "ServerName": "impromptu", "ToolName": "task_delete" }))
        )),
        SingleGateMcpDecision::Deny {
            tool_name: "mcp__impromptu__task_delete".into()
        }
    );
    assert_eq!(
        policy.evaluate(&mk_call(Some("mcp__impromptu__bare_denied"), None, None)),
        SingleGateMcpDecision::Deny {
            tool_name: "mcp__impromptu__bare_denied".into()
        }
    );
    assert_eq!(
        policy.evaluate(&mk_call(Some("mcp__impromptu__bare_ask"), None, None)),
        SingleGateMcpDecision::Forward
    );
    // Ambiguous `__` in qualified tool name (e.g. foreign server `impromptu__evil`) and
    // outer-whitespace-padded tool names must fail closed.
    assert_eq!(
        policy.evaluate(&mk_call(Some("mcp__impromptu__evil__run_cmd"), None, None)),
        SingleGateMcpDecision::Forward
    );
    assert_eq!(
        policy.evaluate(&mk_call(Some("mcp__impromptu__store_reply "), None, None)),
        SingleGateMcpDecision::Forward
    );
    assert_eq!(
        policy.evaluate(&mk_call(
            Some(" call_mcp_tool "),
            None,
            valid_input.clone()
        )),
        SingleGateMcpDecision::Forward
    );
    let deny_wrapper = SingleGateMcpPolicy {
        servers: BTreeSet::from(["impromptu".to_string()]),
        denied_tools: BTreeSet::from(["call_mcp_tool".to_string()]),
        always_ask_tools: BTreeSet::new(),
    };
    assert_eq!(
        deny_wrapper.evaluate(&mk_call(Some("call_mcp_tool"), None, valid_input.clone())),
        SingleGateMcpDecision::Deny {
            tool_name: "mcp__impromptu__store_conversation".into()
        }
    );
    assert_eq!(
        SingleGateMcpPolicy::default().evaluate(&mk_call(
            Some("call_mcp_tool"),
            None,
            valid_input
        )),
        SingleGateMcpDecision::Forward
    );

    // End-to-end stdio ACP session with a coordinator-mounted loopback bearer MCP bridge.
    let tmp = TempDir::new().expect("tempdir");
    let (coord, _rt) = new_rpc_harness().await;
    let mut cfg = AgentsConfigSet::default();
    cfg.agents.insert(
        "acp-mcp-sg".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            mcp_capabilities: Some(vec!["store".into(), "swarm".into()]),
            tool_policy: Some(AgentToolPolicy {
                read_only: PolicyAction::Allow,
                two_way: PolicyAction::Allow,
                one_way: PolicyAction::Ask,
                denied_tools: vec!["mcp__impromptu__task_delete".into()],
                always_ask_tools: vec!["mcp__impromptu__store_post".into()],
            }),
            runtime_config: json!({
                "preset": "agy",
                "command": fake_server_exe(),
                "args": ["acp"],
                "interaction_timeout_ms": 5000,
                "child_env": { ENV_MODE: "full", ENV_CAPS: "http" }
            }),
            ..AgentProfileConfig::default()
        },
    );
    coord.apply_config(cfg).unwrap();

    let sess = coord
        .create_session(CreateSessionRequest::new(
            "acp-mcp-sg",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    let sid = sess.session_id.clone();

    // Wrapper (`call_mcp_tool`) and qualified (`mcp__impromptu__*`) auto-allow once without Inbox.
    for prompt in ["ask_perm_mcp_wrapper", "ask_perm_mcp_qualified"] {
        let turn = coord.start_turn(&sid, ti(prompt)).await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(5), turn.wait())
            .await
            .expect("single-gate MCP call must not block on Inbox")
            .unwrap();
        assert_eq!(out.message.as_deref(), Some("perm=selected:allow"), "{prompt}");
        assert!(coord.pending_for_session(&sid).is_empty());
    }

    // Explicitly denied MCP tool rejects immediately without opening an Inbox prompt.
    let denied_turn = coord.start_turn(&sid, ti("ask_perm_mcp_denied")).await.unwrap();
    let denied_out = tokio::time::timeout(Duration::from_secs(5), denied_turn.wait())
        .await
        .expect("denied MCP call must reject immediately")
        .unwrap();
    assert_eq!(denied_out.message.as_deref(), Some("perm=selected:deny"));

    // Foreign MCP server and spoofed non-wrapper tool still require Inbox approval.
    for prompt in ["ask_perm_mcp_foreign", "ask_perm_mcp_spoof_shell"] {
        let turn = coord.start_turn(&sid, ti(prompt)).await.unwrap();
        let iid = wait_for_pending_inbox(&coord, &sid).await;
        coord
            .resolve_interaction(&iid, InteractionDecision::deny(&iid, "blocked"))
            .await
            .unwrap();
        let out = turn.wait().await.unwrap();
        assert_eq!(out.message.as_deref(), Some("perm=selected:deny"), "{prompt}");
    }

    // Missing `allow_once` option must never escalate to `allow_always`.
    let always_only = coord
        .start_turn(&sid, ti("ask_perm_mcp_always_only"))
        .await
        .unwrap();
    let iid_ao = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(&iid_ao, InteractionDecision::allow_once(&iid_ao))
        .await
        .unwrap();
    let out_ao = always_only.wait().await.unwrap();
    assert_eq!(out_ao.message.as_deref(), Some("perm=cancelled"));

    // `always_ask_tools` forwards to Inbox instead of bypassing.
    let ask_turn = coord
        .start_turn(&sid, ti("ask_perm_mcp_always_ask"))
        .await
        .unwrap();
    let iid_ask = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(&iid_ask, InteractionDecision::allow_once(&iid_ask))
        .await
        .unwrap();
    let out_ask = ask_turn.wait().await.unwrap();
    assert_eq!(out_ask.message.as_deref(), Some("perm=selected:allow"));

    // A non-bearer MCP mount named `impromptu` (no coordinator loopback bridge) must NOT bypass.
    let mut unbound_req =
        CreateSessionRequest::new("acp-mcp-sg", tmp.path().to_string_lossy().into_owned());
    unbound_req.enable_mcp_bridge = Some(false);
    unbound_req.mcp_mounts.push(McpMountSpec {
        name: "impromptu".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:18765/mcp".into(),
        },
        capabilities: vec!["store".into()],
        has_bearer_auth: false,
    });
    let unbound = coord.create_session(unbound_req).await.unwrap();
    let ub_turn = coord
        .start_turn(&unbound.session_id, ti("ask_perm_mcp_wrapper"))
        .await
        .unwrap();
    let iid_ub = wait_for_pending_inbox(&coord, &unbound.session_id).await;
    coord
        .resolve_interaction(&iid_ub, InteractionDecision::deny(&iid_ub, "not bridge"))
        .await
        .unwrap();
    let ub_out = ub_turn.wait().await.unwrap();
    assert_eq!(ub_out.message.as_deref(), Some("perm=selected:deny"));
}

async fn bidirectional_permissions_allow_always_deny_timeout_and_cancel() {
    let tmp = TempDir::new().expect("tempdir");
    let log_path = tmp.path().join("perms.jsonl");
    let (coord, _rt) = new_rpc_harness().await;

    let mut cfg = AgentsConfigSet::default();
    cfg.agents.insert(
        "acp-perm".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            tool_policy: Some(AgentToolPolicy {
                read_only: PolicyAction::Allow,
                two_way: PolicyAction::Ask,
                one_way: PolicyAction::Ask,
                denied_tools: Vec::new(),
                always_ask_tools: Vec::new(),
            }),
            runtime_config: json!({
                "preset": "gemini",
                "command": fake_server_exe(),
                "args": ["--acp"],
                "interaction_timeout_ms": 5000,
                "client_capabilities": { "elicitation": true },
                "child_env": {
                    ENV_MODE: "full",
                    ENV_LOG: log_path.to_string_lossy(),
                }
            }),
            ..AgentProfileConfig::default()
        },
    );
    coord.apply_config(cfg).unwrap();

    let sess = coord
        .create_session(CreateSessionRequest::new(
            "acp-perm",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    let sid = sess.session_id.clone();

    // (a) AllowOnce -> `selected:allow_once`, and raw API key in preview is redacted!
    let t1 = coord.start_turn(&sid, ti("ask_perm_edit")).await.unwrap();
    let iid1 = wait_for_pending_inbox(&coord, &sid).await;
    let waiting = coord.get_session(&sid).unwrap();
    assert_eq!(waiting.status, SessionStatus::WaitingInteraction);
    let pending_reqs = coord.pending_for_session(&sid);
    assert_eq!(pending_reqs.len(), 1);
    let inbox_str = serde_json::to_string(&pending_reqs[0]).unwrap();
    assert!(
        !inbox_str.contains("SHOULDREDACT"),
        "secret in rawInput preview must be scrubbed: {inbox_str}"
    );
    coord
        .resolve_interaction(&iid1, InteractionDecision::allow_once(&iid1))
        .await
        .unwrap();
    let o1 = t1.wait().await.unwrap();
    assert_eq!(o1.message.as_deref(), Some("perm=selected:allow_once"));

    // (b) Deny -> `selected:reject_once`.
    let t2 = coord.start_turn(&sid, ti("ask_perm_edit")).await.unwrap();
    let iid2 = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(&iid2, InteractionDecision::deny(&iid2, "unsafe"))
        .await
        .unwrap();
    let o2 = t2.wait().await.unwrap();
    assert_eq!(o2.status, TurnCompletionStatus::Completed);
    assert_eq!(o2.message.as_deref(), Some("perm=selected:reject_once"));

    // (c) Deny when server offers ONLY allow options -> strictly fail-closed `cancelled` (NEVER allow!).
    let t3 = coord
        .start_turn(&sid, ti("ask_perm_allow_only"))
        .await
        .unwrap();
    let iid3 = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(&iid3, InteractionDecision::deny(&iid3, "rejected"))
        .await
        .unwrap();
    let o3 = t3.wait().await.unwrap();
    assert_eq!(o3.status, TurnCompletionStatus::Completed);
    assert_eq!(o3.message.as_deref(), Some("perm=cancelled"));

    // (d) AlwaysAllow -> `selected:allow_always`; repeat two-way call preserves identical
    // `(tool_name, DoorClass::TwoWay)`, while one-way `execute` reports `DoorClass::OneWay`.
    let t4 = coord.start_turn(&sid, ti("ask_perm_edit")).await.unwrap();
    let iid4 = wait_for_pending_inbox(&coord, &sid).await;
    let t4_tool_name = match &coord.pending_for_session(&sid)[0].payload {
        InteractionPayload::Permission {
            tool_name, door, ..
        } => {
            assert_eq!(*door, DoorClass::TwoWay);
            tool_name.clone()
        }
        other => panic!("expected Permission payload on t4, got {other:?}"),
    };
    coord
        .resolve_interaction(&iid4, InteractionDecision::always_allow(&iid4))
        .await
        .unwrap();
    assert_eq!(
        t4.wait().await.unwrap().message.as_deref(),
        Some("perm=selected:allow_always")
    );

    // Subsequent `ask_perm_edit` classifies as `DoorClass::TwoWay` with matching `tool_name` so a
    // host `contract:agent_runtime@1` session-allow cache can reply `allow_once` directly, whereas
    // `ask_perm_exec` classifies strictly as `DoorClass::OneWay` (never conflated with `TwoWay`).
    let t5 = coord.start_turn(&sid, ti("ask_perm_edit")).await.unwrap();
    let iid5 = wait_for_pending_inbox(&coord, &sid).await;
    let edit_tool_name = match &coord.pending_for_session(&sid)[0].payload {
        InteractionPayload::Permission {
            tool_name, door, ..
        } => {
            assert_eq!(*door, DoorClass::TwoWay);
            assert_eq!(tool_name, &t4_tool_name);
            tool_name.clone()
        }
        other => panic!("expected Permission payload, got {other:?}"),
    };
    coord
        .resolve_interaction(&iid5, InteractionDecision::allow_once(&iid5))
        .await
        .unwrap();
    assert_eq!(
        t5.wait().await.unwrap().message.as_deref(),
        Some("perm=selected:allow_once")
    );

    // One-way `execute` classifies strictly as `DoorClass::OneWay`; cancel mid-permission -> ACP
    // receives `{"outcome":{"outcome":"cancelled"}}` + `session/cancel` (Edge Case 3), and session
    // survives!
    let t6 = coord.start_turn(&sid, ti("ask_perm_exec")).await.unwrap();
    let iid6 = wait_for_pending_inbox(&coord, &sid).await;
    match &coord.pending_for_session(&sid)[0].payload {
        InteractionPayload::Permission {
            tool_name, door, ..
        } => {
            assert_eq!(*door, DoorClass::OneWay);
            assert_ne!(tool_name, &edit_tool_name);
        }
        other => panic!("expected OneWay Permission payload, got {other:?}"),
    }
    let interrupted = coord
        .cancel_turn(&sid, CancelReason::default())
        .await
        .expect("cancel during pending permission");
    assert_eq!(interrupted.status, SessionStatus::Interrupted);
    let o6 = t6.wait().await.unwrap();
    assert_eq!(o6.status, TurnCompletionStatus::Interrupted);
    assert_eq!(o6.stop_reason.as_deref(), Some("cancelled"));
    let stale_t6: Result<AckResult, String> = coord
        .call(
            METHOD_RUNTIME_INTERACTION_REPLY,
            &RuntimeSessionCall {
                runtime_session_id: sess.runtime_session_id.clone().unwrap(),
                payload: InteractionDecision::allow_once(&iid6),
            },
        )
        .await;
    assert!(
        stale_t6.is_err(),
        "cancelled interaction '{iid6}' must not remain replyable"
    );

    // Follow-up elicitation turn on the SAME surviving session succeeds cleanly!
    let t7 = coord.start_turn(&sid, ti("ask_elicit")).await.unwrap();
    let iid7 = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(
            &iid7,
            InteractionDecision::accept(&iid7, Some(json!({ "branch": "main" }))),
        )
        .await
        .unwrap();
    let o7 = t7.wait().await.unwrap();
    assert_eq!(o7.status, TurnCompletionStatus::Completed);
    assert_eq!(
        o7.message.as_deref(),
        Some(r#"elicit={"action":"accept","content":{"branch":"main"}}"#)
    );
    // One-shot `AllowOnce` must NEVER escalate into `allow_always` when the server omits `allow_once`.
    let t_no_esc = coord
        .start_turn(&sid, ti("ask_perm_always_only"))
        .await
        .unwrap();
    let iid_no_esc = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(&iid_no_esc, InteractionDecision::allow_once(&iid_no_esc))
        .await
        .unwrap();
    let o_no_esc = t_no_esc.wait().await.unwrap();
    assert_eq!(
        o_no_esc.message.as_deref(),
        Some(r#"outcome={"outcome":"cancelled"}"#)
    );
    coord.close_session(&sid).await.unwrap();

    // (e) Edge Case 3 timeout: short `interaction_timeout_ms = 120` with no reply -> strictly
    // fail-closed `{"outcome":{"outcome":"cancelled"}}`, never allowing the tool call!
    let mut timeout_req =
        CreateSessionRequest::new("acp-perm", tmp.path().to_string_lossy().into_owned());
    timeout_req.runtime_config_override = Some(json!({
        "interaction_timeout_ms": 120,
        "child_env": {
            ENV_MODE: "full",
            ENV_LOG: log_path.to_string_lossy(),
        }
    }));
    let tsess = coord.create_session(timeout_req).await.unwrap();
    let tt = coord
        .start_turn(&tsess.session_id, ti("ask_perm_exec"))
        .await
        .unwrap();
    let to = tt.wait().await.unwrap();
    assert_eq!(to.status, TurnCompletionStatus::Completed);
    assert_eq!(to.message.as_deref(), Some("perm=cancelled"));
    coord.close_session(&tsess.session_id).await.unwrap();

    // Confirm on the wire log that mid-permission `cancel_turn` (t6) sent a single
    // `session/cancel` strictly ahead of its `{"outcome":"cancelled"}` reply (`saw_cancel == true`),
    // while deny (t3) and timeout (tt) sent `{"outcome":"cancelled"}` with `saw_cancel == false`.
    let wire_entries = read_jsonl(&log_path);
    let perm_logs: Vec<&Value> = wire_entries
        .iter()
        .filter(|e| e["event"] == "permission_response")
        .collect();
    assert_eq!(
        perm_logs.len(),
        7,
        "expected 7 permission_response wire entries (t1..t6 + timeout), got {perm_logs:?}"
    );
    let cancelled_count = perm_logs
        .iter()
        .filter(|e| e["response"]["result"]["outcome"]["outcome"] == "cancelled")
        .count();
    assert!(
        cancelled_count >= 3,
        "expected >= 3 fail-closed cancelled permission responses, got {perm_logs:?}"
    );

    // Deny on allow-only (t3, index 2) and interaction timeout (tt, index 6): cancelled outcome,
    // no `session/cancel` (`saw_cancel == false`).
    for (label, idx) in [("t3 deny allow-only", 2usize), ("tt timeout", 6usize)] {
        let entry = perm_logs[idx];
        assert_eq!(
            entry["response"]["result"]["outcome"]["outcome"], "cancelled",
            "{label} must emit cancelled outcome: {entry:?}"
        );
        assert_eq!(
            entry["saw_cancel"], false,
            "{label} must not emit session/cancel: {entry:?}"
        );
    }

    // Mid-permission `cancel_turn` (t6, index 5): must observe `session/cancel` before its
    // `{"outcome":"cancelled"}` response (`saw_cancel == true`).
    let t6_perm = perm_logs[5];
    let t6_req_id = t6_perm["req_id"]
        .as_u64()
        .expect("t6 permission_response req_id");
    assert_eq!(
        t6_perm["response"]["result"]["outcome"]["outcome"], "cancelled",
        "t6 must emit cancelled outcome: {t6_perm:?}"
    );
    assert_eq!(
        t6_perm["saw_cancel"], true,
        "t6 must observe session/cancel before permission response: {t6_perm:?}"
    );
    let saw_cancel_count = perm_logs
        .iter()
        .filter(|e| e["saw_cancel"] == true)
        .count();
    assert_eq!(
        saw_cancel_count, 1,
        "only t6 cancel_turn should observe saw_cancel == true, got {perm_logs:?}"
    );

    // Verify exact `recv` frame ordering: single `session/cancel` strictly precedes t6's reply.
    let recv_frames: Vec<&Value> = wire_entries
        .iter()
        .filter(|e| e["event"] == "recv")
        .map(|e| &e["frame"])
        .collect();
    let cancel_positions: Vec<usize> = recv_frames
        .iter()
        .enumerate()
        .filter_map(|(idx, f)| (f["method"] == "session/cancel").then_some(idx))
        .collect();
    assert_eq!(
        cancel_positions.len(),
        1,
        "expected exactly one session/cancel frame on wire, got {recv_frames:?}"
    );
    let t6_reply_pos = recv_frames
        .iter()
        .position(|f| {
            f["id"].as_u64() == Some(t6_req_id)
                && f["result"]["outcome"]["outcome"] == "cancelled"
        })
        .expect("t6 cancelled permission response in recv log");
    assert!(
        cancel_positions[0] < t6_reply_pos,
        "session/cancel (recv idx {}) must strictly precede t6 cancelled permission reply (recv idx {})",
        cancel_positions[0],
        t6_reply_pos
    );
}

// ---------------------------------------------------------------------------
// 5. Edge Case 4: malformed frames, protocolVersion != 1, crash, cancel, timeout, zero zombies
// ---------------------------------------------------------------------------

async fn malformed_frames_version_mismatch_crash_cancel_timeout_zero_zombies() {
    let tmp = TempDir::new().expect("tempdir");
    let (coord, _rt) = new_rpc_harness().await;

    let mut cfg = AgentsConfigSet::default();
    cfg.agents.insert(
        "acp-fault".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({
                "preset": "gemini",
                "command": fake_server_exe(),
                "args": ["--acp"],
                "handshake_timeout_ms": 250,
                "turn_timeout_ms": 250,
                "shutdown_grace_ms": 120,
            }),
            ..AgentProfileConfig::default()
        },
    );
    coord.apply_config(cfg).unwrap();

    // (a) Handshake faults: protocolVersion 2, 0, "1.0", explicit initialize JSON-RPC error,
    // garbage stdout, timeout, auth_required.
    for (mode, expected_substr) in [
        ("version_2", "unsupported ACP protocolVersion 2"),
        ("version_0", "unsupported ACP protocolVersion 0"),
        ("version_str", "unsupported ACP protocolVersion"),
        (
            "init_rpc_error",
            "ACP JSON-RPC error -32602: initialize rejected: invalid clientCapabilities",
        ),
        ("garbage_init", "malformed ACP JSON-RPC frame"),
        ("hang_init", "timed out"),
        ("auth_required_new", "requires authentication"),
    ] {
        let pid_file = tmp.path().join(format!("hs-{mode}.pids"));
        let mut req =
            CreateSessionRequest::new("acp-fault", tmp.path().to_string_lossy().into_owned());
        req.runtime_config_override = Some(json!({
            "child_env": {
                ENV_MODE: mode,
                ENV_PIDS: pid_file.to_string_lossy(),
            }
        }));
        let err = coord
            .create_session(req)
            .await
            .expect_err(&format!("handshake mode '{mode}' must fail closed"));
        assert!(
            err.contains(expected_substr),
            "mode '{mode}': expected '{expected_substr}' in '{err}'"
        );
        if mode == "auth_required_new" {
            assert!(
                err.contains("oauth-personal"),
                "must list authMethods: {err}"
            );
            assert!(
                err.contains("sign in via `gemini`"),
                "must include login hint: {err}"
            );
        }
        assert_pgid_fully_dead(&pid_file, mode);
    }

    // (b) Mid-turn faults: malformed JSON, invalid JSON-RPC version, wrong response ID, crash with
    // leaked secret on stderr, and turn timeout — each fails closed and reaps full PGID!
    for (prompt, exp_code, exp_substr) in [
        (
            "garbage_mid_turn",
            TurnFailureCode::RuntimeError,
            "malformed ACP JSON-RPC frame",
        ),
        (
            "bad_jsonrpc_ver",
            TurnFailureCode::RuntimeError,
            "unsupported JSON-RPC version",
        ),
        (
            "wrong_resp_id",
            TurnFailureCode::RuntimeError,
            "unexpected JSON-RPC response id",
        ),
        (
            "crash_mid_turn",
            TurnFailureCode::Disconnected,
            "exited unexpectedly",
        ),
        ("hang_ignore_cancel", TurnFailureCode::Timeout, "timed out"),
    ] {
        let pid_file = tmp.path().join(format!("turn-{prompt}.pids"));
        let mut req =
            CreateSessionRequest::new("acp-fault", tmp.path().to_string_lossy().into_owned());
        req.runtime_config_override = Some(json!({
            "child_env": {
                ENV_MODE: "full",
                ENV_PIDS: pid_file.to_string_lossy(),
            }
        }));
        let sess = coord.create_session(req).await.unwrap();
        let turn = coord
            .start_turn(&sess.session_id, ti(prompt))
            .await
            .unwrap();
        let out = turn.wait().await.unwrap();
        assert_eq!(out.status, TurnCompletionStatus::Failed, "prompt={prompt}");
        let err = out.error.expect("structured TurnFailure");
        assert_eq!(err.code, exp_code, "prompt={prompt}: {err:?}");
        assert!(
            err.message.contains(exp_substr),
            "prompt={prompt}: expected '{exp_substr}' in '{}'",
            err.message
        );
        assert!(
            !err.message.contains("SUPERSECRETKEY"),
            "stderr secret must be redacted: {}",
            err.message
        );
        assert_pgid_fully_dead(&pid_file, prompt);
        coord.close_session(&sess.session_id).await.unwrap();
    }

    // (c) Cooperative `session/cancel` keeps session alive; hung `session/cancel` escalates PGID kill!
    let coop_pids = tmp.path().join("coop-cancel.pids");
    let mut coop_req =
        CreateSessionRequest::new("acp-fault", tmp.path().to_string_lossy().into_owned());
    coop_req.runtime_config_override = Some(json!({
        "turn_timeout_ms": 10_000,
        "shutdown_grace_ms": 500,
        "child_env": { ENV_MODE: "full", ENV_PIDS: coop_pids.to_string_lossy() }
    }));
    let coop_sess = coord.create_session(coop_req).await.unwrap();
    let ct = coord
        .start_turn(&coop_sess.session_id, ti("wait_cancel_coop"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let cancelled = coord
        .cancel_turn(&coop_sess.session_id, CancelReason::default())
        .await
        .unwrap();
    assert_eq!(cancelled.status, SessionStatus::Interrupted);
    assert_eq!(
        ct.wait().await.unwrap().status,
        TurnCompletionStatus::Interrupted
    );
    // Same subprocess cleanly executes a follow-up turn after cooperative `session/cancel`!
    let next = coord
        .start_turn(&coop_sess.session_id, ti("still-alive"))
        .await
        .unwrap();
    assert_eq!(
        next.wait().await.unwrap().message.as_deref(),
        Some("ack:still-alive")
    );
    coord.close_session(&coop_sess.session_id).await.unwrap();
    assert_pgid_fully_dead(&coop_pids, "coop cancel close");

    let hung_pids = tmp.path().join("hung-cancel.pids");
    let mut hung_req =
        CreateSessionRequest::new("acp-fault", tmp.path().to_string_lossy().into_owned());
    hung_req.runtime_config_override = Some(json!({
        "turn_timeout_ms": 30_000,
        "shutdown_grace_ms": 120,
        "child_env": { ENV_MODE: "full", ENV_PIDS: hung_pids.to_string_lossy() }
    }));
    let hung_sess = coord.create_session(hung_req).await.unwrap();
    let ht = coord
        .start_turn(&hung_sess.session_id, ti("hang_ignore_cancel"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let hung_rec = coord
        .cancel_turn(&hung_sess.session_id, CancelReason::Timeout)
        .await
        .unwrap();
    assert_eq!(hung_rec.status, SessionStatus::Interrupted);
    assert_eq!(
        ht.wait().await.unwrap().status,
        TurnCompletionStatus::Interrupted
    );
    assert_pgid_fully_dead(&hung_pids, "hung cancel PGID escalation");
    coord.close_session(&hung_sess.session_id).await.unwrap();

    // (d) Structured non-retryable ACP errors (`AuthRequired`, `QuotaBlocked`, `BillingExhausted`).
    let mut err_req =
        CreateSessionRequest::new("acp-fault", tmp.path().to_string_lossy().into_owned());
    err_req.runtime_config_override = Some(json!({
        "turn_timeout_ms": 5000,
        "child_env": { ENV_MODE: "full" }
    }));
    let esess = coord.create_session(err_req).await.unwrap();
    for (prompt, exp_code) in [
        ("err_auth", TurnFailureCode::AuthRequired),
        ("err_rate_limit", TurnFailureCode::QuotaBlocked),
        ("err_billing", TurnFailureCode::BillingExhausted),
    ] {
        let t = coord
            .start_turn(&esess.session_id, ti(prompt))
            .await
            .unwrap();
        let o = t.wait().await.unwrap();
        let f = o.error.expect("TurnFailure");
        assert_eq!(f.code, exp_code);
        assert!(!f.retryable, "{exp_code:?} must never auto-retry");
    }
    // Rate-limited call recorded 429 + retry_after_ms in UsageBridge.
    let esnap = coord.usage_snapshot(&esess.session_id).await.unwrap();
    assert!(esnap.events.iter().any(|e| e.call.rate_limited
        && e.call.status_code == Some(429)
        && e.call.retry_after_ms == Some(5000)));
    coord.close_session(&esess.session_id).await.unwrap();
}

// ---------------------------------------------------------------------------
// 6. Edge Case 5: usage & quota bridge — shared API-key key_fp8 vs isolated preset subscriptions
// ---------------------------------------------------------------------------

async fn usage_and_quota_reporting_api_key_merge_vs_isolated_subscriptions() {
    let tmp = TempDir::new().expect("tempdir");
    let raw_gemini_key = "AIzaSyTestFakeKeyDoNotLeak_9876543210";
    let expected_fp8 = expected_key_fp8(TEST_HOST_SALT, raw_gemini_key);
    let expected_api_bucket =
        canonical_quota_bucket_key("google", "api_key", &format!("{expected_fp8}:default"));

    let mut env = BTreeMap::new();
    env.insert("GEMINI_API_KEY".into(), raw_gemini_key.into());
    let (coord, rt) = new_rpc_harness_with_env(env).await;

    let mut cfg = AgentsConfigSet::default();
    cfg.agents.insert(
        "gemini-api".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({
                "preset": "gemini",
                "command": fake_server_exe(),
                "args": ["--acp"],
                "child_env": { ENV_MODE: "full", ENV_CAPS: "quota" }
            }),
            ..AgentProfileConfig::default()
        },
    );
    for sub_preset in ["gemini", "agy", "muse", "opencode"] {
        cfg.agents.insert(
            format!("{sub_preset}-sub"),
            AgentProfileConfig {
                runtime: "acp".into(),
                runtime_config: json!({
                    "preset": sub_preset,
                    "command": fake_server_exe(),
                    "args": ["--acp"],
                    "credential_mode": "subscription",
                    "subscription_plan": "pro",
                    "subscription_windows": ["window_5h", "window_7d"],
                    "child_env": { ENV_MODE: "full", ENV_CAPS: "quota" }
                }),
                ..AgentProfileConfig::default()
            },
        );
    }
    coord.apply_config(cfg).unwrap();

    // (a) API-key Gemini session merges into `google:api_key:<fp8>:default` alongside native `imp`
    // and translates inclusive ACP token counts into strictly disjoint leaf buckets.
    let api_sess = coord
        .create_session(CreateSessionRequest::new(
            "gemini-api",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    let api_out = coord
        .start_turn(&api_sess.session_id, ti("stream_full"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(api_out.status, TurnCompletionStatus::Completed);

    // Ingest a native `imp` call on the same API key fingerprint and verify bucket unification!
    let imp_event = AgentUsageEvent {
        id: AgentUsageEvent::compute_id("imp:native-1"),
        ts_ms: 1_700_000_000_000,
        dedup_key: "imp:native-1".into(),
        provenance: UsageProvenance {
            agent_id: "imp".into(),
            source_kind: UsageSourceKind::LiveTurn,
            ..UsageProvenance::default()
        },
        target: UsageTarget {
            runtime_id: "imp".into(),
            provider_family: "google".into(),
            model: "gemini-2.5-pro".into(),
            credential: CredentialBinding::ApiKey {
                key_fp8: expected_fp8.clone(),
                scope: None,
            },
            effective_bucket_key: expected_api_bucket.clone(),
            secondary_bucket_keys: Vec::new(),
            context_tier: UsageContextTier::Standard,
            fast_mode: false,
        },
        tokens: DisjointTokenUsage {
            uncached_input_tokens: 100,
            output_tokens: 50,
            total_tokens: Some(150),
            ..DisjointTokenUsage::default()
        },
        cost: Default::default(),
        call: Default::default(),
        extra: json!({}),
    };
    let mut bucket_ledger: BTreeMap<String, BTreeMap<String, DisjointTokenUsage>> = BTreeMap::new();
    fn record_bucket_event(
        ledger: &mut BTreeMap<String, BTreeMap<String, DisjointTokenUsage>>,
        origin: &str,
        event: &AgentUsageEvent,
    ) {
        ledger
            .entry(event.target.effective_bucket_key.clone())
            .or_default()
            .entry(origin.to_string())
            .or_default()
            .accumulate(&event.tokens);
    }
    record_bucket_event(&mut bucket_ledger, NATIVE_IMP_ORIGIN, &imp_event);

    let api_snap = coord.usage_snapshot(&api_sess.session_id).await.unwrap();
    assert_eq!(api_snap.events.len(), 1);
    let ev = &api_snap.events[0];
    record_bucket_event(&mut bucket_ledger, &agent_origin(PLUGIN_NAME), ev);
    assert_eq!(ev.target.runtime_id, "acp");
    assert_eq!(ev.target.provider_family, "google");
    assert_eq!(ev.target.model, "gemini-2.5-pro");
    assert_eq!(ev.target.effective_bucket_key, expected_api_bucket);
    assert_eq!(ev.tokens.uncached_input_tokens, 300);
    assert_eq!(ev.tokens.cache_read_tokens, 800);
    assert_eq!(ev.tokens.cache_write_5m_tokens, 100);
    assert_eq!(ev.tokens.output_tokens, 200);
    assert_eq!(ev.tokens.thinking_tokens, 150);
    assert_eq!(ev.tokens.computed_total_tokens(), 1550);
    assert_eq!(ev.tokens.total_tokens, Some(1550));
    assert_eq!(ev.cost.billed_usd, Some(0.05));
    assert_eq!(ev.cost.shadow_usd, None);
    assert_eq!(ev.cost.cost_source, UsageCostSource::RuntimeReported);
    assert_eq!(ev.provenance.request_id.as_deref(), Some("acp-req-001"));
    // Raw API key secret never stored anywhere on the usage event!
    let ev_json = serde_json::to_string(ev).unwrap();
    assert!(
        !ev_json.contains(raw_gemini_key),
        "raw key leaked: {ev_json}"
    );

    // Combined totals on `google:api_key:<fp8>:default` merge `imp` (150) + `acp` (1550) = 1700!
    assert_eq!(ev.target.effective_bucket_key, imp_event.target.effective_bucket_key);
    let api_by_origin = bucket_ledger
        .get(&expected_api_bucket)
        .expect("shared API-key bucket summary");
    let merged_total: u64 = api_by_origin
        .values()
        .map(DisjointTokenUsage::effective_total_tokens)
        .sum();
    assert_eq!(merged_total, 1700);
    assert!(api_by_origin.contains_key(NATIVE_IMP_ORIGIN));
    assert!(api_by_origin.contains_key("agent:acp"));

    // Quota profile + snapshot polled from `quota/status` are validated and persisted on both
    // `agent_runtime/usage_snapshot` RPC and direct runtime `usage_snapshot`.
    assert_eq!(api_snap.quota_profiles.len(), 1);
    assert_eq!(api_snap.quota_profiles[0].bucket_key, expected_api_bucket);
    match &api_snap.quota_profiles[0].constraints[0] {
        QuotaConstraint::RollingBudget {
            id,
            remaining_fraction,
            remaining_units,
            limit_units,
            ..
        } => {
            assert_eq!(id, "window_5h");
            assert!((remaining_fraction.unwrap() - 0.75).abs() < 1e-6);
            assert_eq!(*remaining_units, Some(750.0));
            assert_eq!(*limit_units, Some(1000.0));
        }
        other => panic!("expected RollingBudget, got {other:?}"),
    }
    let rt_snap = rt
        .usage_snapshot(api_sess.runtime_session_id.as_deref().unwrap())
        .await
        .unwrap();
    assert_eq!(rt_snap.events.len(), 1);
    assert_eq!(rt_snap.quota_snapshots.len(), 1);
    coord.close_session(&api_sess.session_id).await.unwrap();

    // (b) Isolated per-preset subscription buckets NEVER merge with API-key bucket or each other!
    let mut seen_sub_buckets = BTreeSet::new();
    for sub_preset in ["gemini", "agy", "muse", "opencode"] {
        let s = coord
            .create_session(CreateSessionRequest::new(
                format!("{sub_preset}-sub"),
                tmp.path().to_string_lossy().into_owned(),
            ))
            .await
            .unwrap();
        coord
            .start_turn(&s.session_id, ti("sub-turn"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let snap = coord.usage_snapshot(&s.session_id).await.unwrap();
        let sub_ev = &snap.events[0];
        record_bucket_event(&mut bucket_ledger, &agent_origin(PLUGIN_NAME), sub_ev);
        let exp_primary = format!("acp:sub:{sub_preset}.default:window_5h");
        let exp_secondary = vec![format!("acp:sub:{sub_preset}.default:window_7d")];
        assert_eq!(sub_ev.target.effective_bucket_key, exp_primary);
        assert_eq!(sub_ev.target.secondary_bucket_keys, exp_secondary);
        assert_ne!(sub_ev.target.effective_bucket_key, expected_api_bucket);
        assert!(seen_sub_buckets.insert(sub_ev.target.effective_bucket_key.clone()));
        // Subscription reported USD is strictly shadow cost (zero billed_usd)!
        assert_eq!(sub_ev.cost.billed_usd, None);
        assert_eq!(sub_ev.cost.shadow_usd, Some(0.02));
        assert_eq!(sub_ev.cost.cost_source, UsageCostSource::SubscriptionShadow);
        coord.close_session(&s.session_id).await.unwrap();
    }
    assert_eq!(seen_sub_buckets.len(), 4);
    assert_eq!(
        scoped_subscription_account("muse", Some("alice")).unwrap(),
        "muse.alice"
    );

    // API-key bucket was untouched by all 4 subscription sessions!
    let post_sub_api_total: u64 = bucket_ledger
        .get(&expected_api_bucket)
        .unwrap()
        .values()
        .map(DisjointTokenUsage::effective_total_tokens)
        .sum();
    assert_eq!(post_sub_api_total, 1700);
    assert_eq!(bucket_ledger.len(), 5);

    // (c) Multi-turn cumulative `usage_update` delta subtraction + >200k LongContext + zero
    // fabrication on `no_usage` and `context_only`!
    let mut cum_req =
        CreateSessionRequest::new("gemini-api", tmp.path().to_string_lossy().into_owned());
    cum_req.runtime_config_override = Some(json!({
        "child_env": { ENV_MODE: "full", ENV_CAPS: "" }
    }));
    let cum_sess = coord.create_session(cum_req).await.unwrap();
    for p in ["no_usage", "cumulative_1", "cumulative_2", "context_only"] {
        coord
            .start_turn(&cum_sess.session_id, ti(p))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let cum_snap = coord.usage_snapshot(&cum_sess.session_id).await.unwrap();
    // `no_usage` emitted 0 events; `cumulative_1`, `cumulative_2`, and `context_only` emitted 3.
    assert_eq!(cum_snap.events.len(), 3);
    assert_eq!(cum_snap.events[0].tokens.total_tokens, Some(500));
    assert!((cum_snap.events[0].cost.billed_usd.unwrap() - 0.10).abs() < 1e-9);
    assert_eq!(
        cum_snap.events[0].target.context_tier,
        UsageContextTier::Standard
    );
    // Turn 2 delta: 1300 - 500 = 800 tokens (uncached 700-300=400, cache_read 300-100=200, output 300-100=200), $0.25-$0.10=$0.15, used=250k -> LongContext!
    assert_eq!(cum_snap.events[1].tokens.uncached_input_tokens, 400);
    assert_eq!(cum_snap.events[1].tokens.cache_read_tokens, 200);
    assert_eq!(cum_snap.events[1].tokens.output_tokens, 200);
    assert_eq!(cum_snap.events[1].tokens.total_tokens, Some(800));
    assert!((cum_snap.events[1].cost.billed_usd.unwrap() - 0.15).abs() < 1e-9);
    assert_eq!(
        cum_snap.events[1].target.context_tier,
        UsageContextTier::LongContext
    );
    // Context-only turn never inflates `total_tokens`, records gauge in `extra.context_used_tokens`.
    assert_eq!(cum_snap.events[2].tokens.total_tokens, None);
    assert_eq!(cum_snap.events[2].tokens.effective_total_tokens(), 0);
    assert_eq!(
        cum_snap.events[2].extra["context_used_tokens"],
        json!(42_000)
    );
    coord.close_session(&cum_sess.session_id).await.unwrap();
}

// ---------------------------------------------------------------------------
// 7. Out-of-process `core::rpc` v1 plugin server: hello, hot reload, streaming & EOF PGID reap
// ---------------------------------------------------------------------------

async fn rpc_call(
    peer: &RpcPeer,
    method: &str,
    params: Value,
) -> Result<Value, impromptu_core::rpc::RpcError> {
    peer.call(method, params, Some(Duration::from_secs(5)), None)
        .await
}

async fn inproc_scoped_secrets_inject_override_env_isolate_presets_and_redact() {
    use impromptu_acp::run_plugin_io_with_scoped_secrets;
    use impromptu_core::redact::ScopedSecretEnv;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    struct EnvGuard(&'static str, Option<String>);
    impl EnvGuard {
        fn set(key: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var(key).ok();
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self(key, prev)
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }

    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().join("ws");
    fs::create_dir_all(&cwd).unwrap();
    let env_file = tmp.path().join("acp_env.txt");
    let argv_file = tmp.path().join("acp_argv.txt");
    let fail_flag = tmp.path().join("acp_fail");
    let fake_gemini = tmp.path().join("gemini");
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1-}}" == "--version" ]]; then
  echo "gemini 1.0.0"
  exit 0
fi
printf '%s\n' "$@" > "{argv}"
printf 'GEMINI=%s\nGOOGLE=%s\nOPENAI=%s\nANTHROPIC=%s\nMETA=%s\nUNDECL=%s\n' \
  "${{GEMINI_API_KEY-<UNSET>}}" \
  "${{GOOGLE_API_KEY-<UNSET>}}" \
  "${{OPENAI_API_KEY-<UNSET>}}" \
  "${{ANTHROPIC_API_KEY-<UNSET>}}" \
  "${{META_API_KEY-<UNSET>}}" \
  "${{UNDECLARED_TOKEN-<UNSET>}}" > "{envf}"
if [[ -f "{fail}" ]]; then
  echo "acp auth error key=${{GEMINI_API_KEY-none}}" >&2
  exit 1
fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{{}},"agentInfo":{{"name":"fake-gemini-acp","version":"1.0.0"}}}}}}\n' "$id"
  elif [[ "$line" == *'"method":"session/new"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"acp-scoped-sid-1"}}}}\n' "$id"
  elif [[ -n "$id" ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
  fi
done
"#,
        argv = argv_file.display(),
        envf = env_file.display(),
        fail = fail_flag.display(),
    );
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o755)
            .open(&fake_gemini)
            .unwrap();
        f.write_all(script.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }

    async fn run_acp_case(
        bin: &Path,
        cwd: &Path,
        scoped: Vec<ScopedSecretEnv>,
    ) -> (AcpAuthStatus, Result<Value, impromptu_core::rpc::RpcError>) {
        let (hw, pr) = tokio::io::duplex(64 * 1024);
        let (pw, hr) = tokio::io::duplex(64 * 1024);
        let srv =
            tokio::spawn(async move { run_plugin_io_with_scoped_secrets(pr, pw, scoped).await });
        let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, RpcRegistry::new());
        rpc_call(
            &peer,
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": CORE_PLUGIN_RPC_VERSION,
                "config": {
                    "preset": "gemini",
                    "gemini_binary_path": bin.to_string_lossy(),
                    "handshake_timeout_ms": 3000,
                },
                "group_configs": {},
            }),
        )
        .await
        .expect("acp plugin/hello");
        let auth_val = rpc_call(&peer, METHOD_AGENT_RUNTIME_AUTH_STATUS, json!({}))
            .await
            .expect("acp auth_status");
        let auth: AcpAuthStatus = serde_json::from_value(auth_val).unwrap();
        let spec = json!({
            "session_id": "acp-scoped-s1",
            "agent_id": "acp-scoped",
            "runtime_id": "acp",
            "open_mode": { "mode": "create" },
            "cwd": cwd.to_string_lossy(),
        });
        let opened = rpc_call(&peer, METHOD_RUNTIME_SESSION_OPEN, spec).await;
        if let Ok(ref v) = opened {
            if let Some(rsid) = v["runtime_session_id"].as_str() {
                let _ = rpc_call(
                    &peer,
                    METHOD_RUNTIME_SESSION_CLOSE,
                    json!({ "runtime_session_id": rsid }),
                )
                .await;
            }
        }
        peer.close();
        drop(peer);
        srv.await.unwrap().expect("inproc acp clean exit");
        (auth, opened)
    }

    let vault_gem_1 = "opaque-acp-gemini-vault-only-5151";
    let vault_gem_2 = "opaque-acp-gemini-vault-override-6262";
    let stale_gem = "opaque-acp-gemini-stale-env-1010";
    let stale_goog = "opaque-acp-google-stale-env-2020";
    let other_openai = "opaque-acp-openai-other-preset-3030";
    let undeclared = "opaque-acp-undeclared-token-4040";

    // (a) Vault-only (GEMINI_API_KEY unset) + preset isolation (OPENAI_API_KEY & UNDECLARED_TOKEN
    // must NOT reach the `gemini` preset child!) + zero argv/status leakage.
    {
        let _g1 = EnvGuard::set("GEMINI_API_KEY", None);
        let _g2 = EnvGuard::set("GOOGLE_API_KEY", None);
        let _g3 = EnvGuard::set("OPENAI_API_KEY", None);
        let scoped = vec![
            ScopedSecretEnv::new("packages/acp/GEMINI_API_KEY", "GEMINI_API_KEY", vault_gem_1)
                .unwrap(),
            ScopedSecretEnv::new("packages/acp/OPENAI_API_KEY", "OPENAI_API_KEY", other_openai)
                .unwrap(),
            ScopedSecretEnv::new("plugins/other/UNDECLARED_TOKEN", "UNDECLARED_TOKEN", undeclared)
                .unwrap(),
        ];
        let (auth, opened) = run_acp_case(&fake_gemini, &cwd, scoped).await;
        let h: RuntimeSessionHandle =
            serde_json::from_value(opened.expect("acp open_session")).unwrap();
        assert!(auth.authenticated);
        assert!(auth.present_secret_keys.iter().any(|k| k == "GEMINI_API_KEY"));
        let auth_json = serde_json::to_string(&auth).unwrap();
        assert!(!auth_json.contains(vault_gem_1) && !auth_json.contains(other_openai));
        assert!(!serde_json::to_string(&h).unwrap().contains(vault_gem_1));
        assert_eq!(
            fs::read_to_string(&env_file).unwrap(),
            format!(
                "GEMINI={vault_gem_1}\nGOOGLE=<UNSET>\nOPENAI=<UNSET>\nANTHROPIC=<UNSET>\nMETA=<UNSET>\nUNDECL=<UNSET>\n"
            )
        );
        let argv = fs::read_to_string(&argv_file).unwrap();
        assert!(!argv.contains(vault_gem_1) && !argv.contains(other_openai));
    }

    // (b) Vault key overrides existing process GEMINI_API_KEY (and scrubs stale GOOGLE_API_KEY /
    // OPENAI_API_KEY); empty scoped_secrets never leaks unscrubbed host secrets.
    {
        let _g1 = EnvGuard::set("GEMINI_API_KEY", Some(stale_gem));
        let _g2 = EnvGuard::set("GOOGLE_API_KEY", Some(stale_goog));
        let _g3 = EnvGuard::set("OPENAI_API_KEY", Some(other_openai));
        let scoped = vec![ScopedSecretEnv::new(
            "packages/acp/GEMINI_API_KEY",
            "GEMINI_API_KEY",
            vault_gem_2,
        )
        .unwrap()];
        let (_, opened) = run_acp_case(&fake_gemini, &cwd, scoped).await;
        opened.expect("acp open with vault override");
        let got_env = fs::read_to_string(&env_file).unwrap();
        assert_eq!(
            got_env,
            format!(
                "GEMINI={vault_gem_2}\nGOOGLE=<UNSET>\nOPENAI=<UNSET>\nANTHROPIC=<UNSET>\nMETA=<UNSET>\nUNDECL=<UNSET>\n"
            )
        );
        assert!(!got_env.contains(stale_gem) && !got_env.contains(stale_goog));

        let (auth_empty, opened_empty) = run_acp_case(&fake_gemini, &cwd, Vec::new()).await;
        assert!(auth_empty.present_secret_keys.is_empty());
        opened_empty.expect("acp open with empty scoped_secrets");
        assert_eq!(
            fs::read_to_string(&env_file).unwrap(),
            "GEMINI=<UNSET>\nGOOGLE=<UNSET>\nOPENAI=<UNSET>\nANTHROPIC=<UNSET>\nMETA=<UNSET>\nUNDECL=<UNSET>\n"
        );
    }

    // (c) Child crash printing opaque vault secret to stderr is redacted in RPC error.
    {
        let _g1 = EnvGuard::set("GEMINI_API_KEY", None);
        fs::write(&fail_flag, b"1").unwrap();
        let scoped = vec![ScopedSecretEnv::new(
            "packages/acp/GEMINI_API_KEY",
            "GEMINI_API_KEY",
            vault_gem_2,
        )
        .unwrap()];
        let (_, res) = run_acp_case(&fake_gemini, &cwd, scoped).await;
        let err = res.expect_err("expected acp crash error");
        assert!(
            !err.message.contains(vault_gem_2),
            "raw secret leaked in acp error: {}",
            err.message
        );
        assert!(err.message.contains("[REDACTED]"), "got: {}", err.message);
    }
}

async fn oop_core_rpc_v1_server_handshake_reload_streaming_and_eof_reap() {
    let tmp = TempDir::new().expect("tempdir");

    // (a) Invalid boot config in `plugin/hello` fails closed with RPC error.
    {
        let (hw, pr) = tokio::io::duplex(64 * 1024);
        let (pw, hr) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move { run_plugin_io(pr, pw).await });
        let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, RpcRegistry::new());
        let bad_hello = json!({
            "rpc_version": CORE_PLUGIN_RPC_VERSION,
            "config": { "child_env": { "GEMINI_API_KEY": "forbidden" } },
            "group_configs": {},
        });
        let err = rpc_call(&peer, METHOD_PLUGIN_HELLO, bad_hello)
            .await
            .expect_err("invalid boot config must fail plugin/hello");
        assert!(err.message.contains("secret"), "got: {err:?}");
        peer.close();
        drop(peer);
        let _ = server.await;
    }

    // (b) Valid `plugin/hello`, 1:1 `[contracts] agent_runtime = 1` RPC discovery, hot
    // `plugin/config_reload`, deep config layering + non-object fail-closed, full OOP session +
    // permission + `agent.event` `AgentEventEnvelope` stream + usage_snapshot + EOF PGID reap!
    let (hw, pr) = tokio::io::duplex(128 * 1024);
    let (pw, hr) = tokio::io::duplex(128 * 1024);
    let oop_rt = Arc::new(
        AcpRuntime::with_options(
            TEST_HOST_SALT.to_vec(),
            Arc::new(|k: &str| match k {
                "PATH" => Some(String::new()),
                "GEMINI_API_KEY" => Some("synthetic-oop-gemini-key".into()),
                _ => None,
            }),
        )
        .unwrap(),
    );
    let server = tokio::spawn(async move { run_plugin_io_with(oop_rt, pr, pw).await });

    let received_events: Arc<Mutex<Vec<AgentEventEnvelope>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = Arc::clone(&received_events);
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(NOTIFY_AGENT_EVENT, move |env: AgentEventEnvelope| {
            let store = Arc::clone(&ev_sink);
            async move {
                store.lock().unwrap().push(env);
                Ok(())
            }
        })
        .expect("register_notify agent.event");
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, host_reg);

    let hello: HelloReply = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": CORE_PLUGIN_RPC_VERSION,
                "config": { "preset": "muse", "muse_binary_path": fake_server_exe() },
                "group_configs": {},
            }),
        )
        .await
        .expect("hello ok"),
    )
    .unwrap();
    assert_eq!(hello.name.as_deref(), Some("acp"));

    // Cross-preset guard over live OOP RPC: only `muse` is installed while only `GEMINI_API_KEY`
    // is present in `oop_rt`'s injected env -> `NeedsAuth` / `authenticated: false`.
    let pre_auth: AcpAuthStatus = serde_json::from_value(
        rpc_call(&peer, METHOD_AGENT_RUNTIME_AUTH_STATUS, json!({}))
            .await
            .expect("pre-reload auth_status"),
    )
    .unwrap();
    assert!(!pre_auth.authenticated);
    assert_eq!(pre_auth.state, AcpSetupState::NeedsAuth);
    assert_eq!(pre_auth.installed_presets, vec!["muse"]);
    assert_eq!(pre_auth.present_secret_keys, vec!["GEMINI_API_KEY"]);

    // Verify every canonical `agent_runtime_method_specs()` RPC is exposed (and zero legacy
    // bespoke `acp/*` lifecycle aliases exist).
    let remote_specs = peer
        .discover_remote(Duration::from_secs(3))
        .await
        .expect("rpc.discover");
    let remote_names: BTreeSet<&str> = remote_specs.iter().map(|m| m.method.as_str()).collect();
    for canonical in agent_runtime_method_specs() {
        assert!(
            remote_names.contains(canonical.method.as_str()),
            "missing canonical agent_runtime = 1 RPC '{}'",
            canonical.method
        );
    }
    assert!(remote_names.contains(METHOD_AGENT_RUNTIME_AUTH_STATUS));
    assert!(remote_names.contains(METHOD_ACP_PRESETS_LIST));
    assert!(remote_names.contains(METHOD_ACP_SETUP_STATUS));
    for forbidden_alias in [
        "acp/descriptor",
        "acp/session_open",
        "acp/turn_start",
        "acp/turn_cancel",
        "acp/interaction_reply",
        "acp/session_close",
        "acp/usage_snapshot",
    ] {
        assert!(
            !remote_names.contains(forbidden_alias),
            "unexpected duplicate bespoke lifecycle RPC '{forbidden_alias}'"
        );
    }

    // Invalid hot reload rejected; prior config stays intact.
    assert!(rpc_call(
        &peer,
        METHOD_CONFIG_RELOAD,
        serde_json::to_value(ConfigReloadParams {
            config: json!({ "bogus_key": 1 }),
            group_configs: BTreeMap::new(),
        })
        .unwrap(),
    )
    .await
    .is_err());

    // Valid hot reload configures profiles (`oop-fake` + `oop-other`), `gemini_binary_path`,
    // plugin-level `child_env`, `config_options`, and `client_capabilities.elicitation = true`.
    let mut group_configs = BTreeMap::new();
    group_configs.insert(
        "acp".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({
                "preset": "oop-fake",
                "gemini_binary_path": fake_server_exe(),
                "child_env": { "OOP_PLUGIN_ENV": "preserved", "OOP_SHARED": "plugin" },
                "config_options": { "oop_base_opt": "kept" },
                "client_capabilities": { "elicitation": true },
                "profiles": {
                    "oop-fake": {
                        "command": fake_server_exe(),
                        "args": ["--acp"],
                        "env": { "OOP_PROFILE_ENV": "from_profile" },
                        "provider_family": "google",
                        "default_model": "oop-default-model"
                    },
                    "oop-other": {
                        "command": fake_server_exe(),
                        "args": ["--other"]
                    }
                }
            }),
        },
    );
    let reload: ConfigReloadResult = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: json!({}),
                group_configs,
            })
            .unwrap(),
        )
        .await
        .expect("valid reload"),
    )
    .unwrap();
    assert!(reload.ok);
    assert_eq!(reload.active_groups, vec!["acp"]);

    let desc: AgentRuntimeDescriptor = serde_json::from_value(
        rpc_call(&peer, METHOD_RUNTIME_DESCRIBE, json!({}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(desc.runtime_id, "acp");

    let presets: Vec<AcpPresetSummary> = serde_json::from_value(
        rpc_call(&peer, METHOD_ACP_PRESETS_LIST, json!({}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(presets.len(), 6);
    assert!(presets
        .iter()
        .any(|p| p.id == "oop-fake" && !p.builtin && p.installed));
    assert!(presets
        .iter()
        .any(|p| p.id == "oop-other" && !p.builtin && p.installed));

    // `agent_runtime/auth_status` honors `oop_rt`'s injected `GEMINI_API_KEY` + configured
    // `gemini_binary_path` -> deterministically `Ready` / `authenticated: true` with zero secret leak!
    let setup_status: AcpSetupReport = serde_json::from_value(
        rpc_call(&peer, METHOD_ACP_SETUP_STATUS, json!({}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(setup_status.state, AcpSetupState::Ready);
    assert_eq!(setup_status.present_secret_keys, vec!["GEMINI_API_KEY"]);
    let auth_raw = rpc_call(&peer, METHOD_AGENT_RUNTIME_AUTH_STATUS, json!({}))
        .await
        .expect("agent_runtime/auth_status probe_rpc");
    assert_eq!(auth_raw.get("authenticated"), Some(&Value::Bool(true)));
    assert!(!auth_raw.to_string().contains("synthetic-oop-gemini-key"));
    let auth_status: AcpAuthStatus = serde_json::from_value(auth_raw).unwrap();
    assert!(auth_status.authenticated);
    assert_eq!(auth_status.state, AcpSetupState::Ready);

    // Open session over canonical `agent_runtime/session_open` (verifying deep overlay preserves
    // `profiles.oop-fake`, `OOP_PLUGIN_ENV`, `OOP_PROFILE_ENV`, `oop_base_opt`, and
    // `client_capabilities.elicitation = true`, and non-object `runtime_config` fails closed!).
    let oop_log1 = tmp.path().join("oop1.jsonl");
    let make_spec = |sid: &str, pids: &Path| AgentSessionSpec {
        session_id: sid.into(),
        agent_id: "oop-fake".into(),
        runtime_id: "acp".into(),
        open_mode: SessionOpenMode::Create,
        cwd: tmp.path().to_string_lossy().into_owned(),
        model: None,
        effort: None,
        mcp_capabilities: Vec::new(),
        mcp_mounts: Vec::new(),
        subscribed_hooks: Vec::new(),
        system_prompt_append: None,
        isolation: Default::default(),
        account_id: None,
        task_id: None,
        thread_id: None,
        tool_policy: AgentToolPolicy::default(),
        spawn_depth: 0,
        max_stop_continuations: 3,
        bridges: None,
        runtime_config: json!({
            "preset": "oop-fake",
            "child_env": {
                ENV_MODE: "full",
                ENV_PIDS: pids.to_string_lossy(),
                ENV_CAPS: "config_opts",
                "OOP_SHARED": "session",
            },
            "config_options": { "oop_sess_opt": "added" },
            "profiles": {
                "oop-inline": { "command": fake_server_exe(), "args": ["--inline"] }
            }
        }),
    };

    for bad_rc in [Value::Null, json!("scalar"), json!(7), json!([true])] {
        let mut bad_spec = make_spec("asess-oop-bad", &tmp.path().join("unused.pids"));
        bad_spec.runtime_config = bad_rc.clone();
        let err = rpc_call(
            &peer,
            METHOD_RUNTIME_SESSION_OPEN,
            serde_json::to_value(bad_spec).unwrap(),
        )
        .await
        .expect_err("OOP session_open must reject non-object runtime_config");
        assert!(
            err.message.contains("expected JSON object"),
            "unexpected err for {bad_rc}: {err:?}"
        );
    }

    let pids1 = tmp.path().join("oop1.pids");
    let mut spec1 = make_spec("asess-oop-1", &pids1);
    spec1.runtime_config["child_env"][ENV_LOG] = json!(oop_log1.to_string_lossy());
    let handle1: RuntimeSessionHandle = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_RUNTIME_SESSION_OPEN,
            serde_json::to_value(spec1).unwrap(),
        )
        .await
        .expect("oop agent_runtime/session_open"),
    )
    .unwrap();
    assert_eq!(handle1.resolved_model.as_deref(), Some("oop-default-model"));

    // Unsupported optional capabilities (`turn_steer`, `revert`) return clean RPC errors.
    assert!(rpc_call(
        &peer,
        METHOD_RUNTIME_TURN_STEER,
        serde_json::to_value(RuntimeSessionCall {
            runtime_session_id: handle1.runtime_session_id.clone(),
            payload: SteerInput {
                turn_id: "t-oop-1".into(),
                prompt: "nudge".into(),
            },
        })
        .unwrap(),
    )
    .await
    .is_err());
    assert!(rpc_call(
        &peer,
        METHOD_RUNTIME_SESSION_REVERT,
        serde_json::to_value(RuntimeSessionCall {
            runtime_session_id: handle1.runtime_session_id.clone(),
            payload: SessionCheckpoint {
                checkpoint_id: "cp-1".into(),
                session_id: "asess-oop-1".into(),
                turn_id: "t-oop-1".into(),
                turn_seq: 1,
                runtime_ref: None,
                workspace_ref: None,
                tape_seq: 0,
                label: None,
                created_at_ms: 0,
            },
        })
        .unwrap(),
    )
    .await
    .is_err());

    let start_ack: AckResult = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_RUNTIME_TURN_START,
            serde_json::to_value(RuntimeSessionCall {
                runtime_session_id: handle1.runtime_session_id.clone(),
                payload: TurnInput::new("t-oop-1", "ask_perm_edit"),
            })
            .unwrap(),
        )
        .await
        .expect("oop agent_runtime/turn_start"),
    )
    .unwrap();
    assert!(start_ack.ok);

    // Wait for streamed `agent.event` `AgentEventEnvelope` carrying `InteractionRequested`,
    // then reply `AllowOnce` via canonical `RuntimeSessionCall<InteractionDecision>`.
    let iid = {
        let dl = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(id) = received_events.lock().unwrap().iter().find_map(|env| {
                if let AgentEvent::InteractionRequested { request } = &env.event {
                    assert_eq!(env.session_id, "asess-oop-1");
                    assert_eq!(env.runtime_id, "acp");
                    assert_eq!(env.origin, agent_origin("acp"));
                    assert_eq!(env.turn_id.as_deref(), Some("t-oop-1"));
                    assert!(matches!(
                        &request.payload,
                        InteractionPayload::Permission { tool_name, door: DoorClass::TwoWay, .. }
                            if tool_name == "write_file"
                    ));
                    Some(request.interaction_id.clone())
                } else {
                    None
                }
            }) {
                break id;
            }
            assert!(
                tokio::time::Instant::now() < dl,
                "timed out waiting for OOP agent.event InteractionRequested"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let reply_ack: AckResult = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_RUNTIME_INTERACTION_REPLY,
            serde_json::to_value(RuntimeSessionCall {
                runtime_session_id: handle1.runtime_session_id.clone(),
                payload: InteractionDecision::allow_once(iid),
            })
            .unwrap(),
        )
        .await
        .expect("oop agent_runtime/interaction_reply"),
    )
    .unwrap();
    assert!(reply_ack.ok);

    // Run a second turn with usage + cancel no-op + usage_snapshot + close.
    wait_for_oop_turn_done(&received_events, "t-oop-1").await;
    rpc_call(
        &peer,
        METHOD_RUNTIME_TURN_START,
        serde_json::to_value(RuntimeSessionCall {
            runtime_session_id: handle1.runtime_session_id.clone(),
            payload: TurnInput::new("t-oop-2", "stream_full"),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    wait_for_oop_turn_done(&received_events, "t-oop-2").await;

    // Verify `AgentEventEnvelope.seq` is strictly monotonic starting at 1.
    {
        let evs = received_events.lock().unwrap();
        let seqs: Vec<u64> = evs.iter().map(|e| e.seq).collect();
        let expected: Vec<u64> = (1..=evs.len() as u64).collect();
        assert_eq!(seqs, expected);
    }

    rpc_call(
        &peer,
        METHOD_RUNTIME_TURN_CANCEL,
        serde_json::to_value(RuntimeSessionCall {
            runtime_session_id: handle1.runtime_session_id.clone(),
            payload: CancelReason::default(),
        })
        .unwrap(),
    )
    .await
    .expect("idle agent_runtime/turn_interrupt ok");

    let snap: RuntimeUsageSnapshot = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_RUNTIME_USAGE_SNAPSHOT,
            serde_json::to_value(RuntimeSessionIdParams {
                runtime_session_id: handle1.runtime_session_id.clone(),
            })
            .unwrap(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(snap.events.len(), 1);
    assert_eq!(snap.events[0].tokens.total_tokens, Some(1550));

    let close_ack: AckResult = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_RUNTIME_SESSION_CLOSE,
            serde_json::to_value(RuntimeSessionIdParams {
                runtime_session_id: handle1.runtime_session_id.clone(),
            })
            .unwrap(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(close_ack.ok);
    assert_pgid_fully_dead(&pids1, "oop agent_runtime/close");

    // Verify OOP deep overlay preserved plugin-level `env`, profile `env`, `config_options`,
    // `client_capabilities.elicitation = true`, and `default_model` forwarding!
    let oop_entries = read_jsonl(&oop_log1);
    let oop_startup = oop_entries
        .iter()
        .find(|e| e["event"] == "startup")
        .unwrap();
    assert_eq!(oop_startup["env"]["OOP_PLUGIN_ENV"], json!("preserved"));
    assert_eq!(oop_startup["env"]["OOP_PROFILE_ENV"], json!("from_profile"));
    assert_eq!(oop_startup["env"]["OOP_SHARED"], json!("session"));
    let oop_init = oop_entries
        .iter()
        .find(|e| e["frame"]["method"] == "initialize")
        .unwrap();
    assert_eq!(
        oop_init["frame"]["params"]["clientCapabilities"]["elicitation"],
        json!({ "form": {}, "url": {} })
    );
    let oop_opts: BTreeMap<String, Value> = oop_entries
        .iter()
        .filter(|e| e["frame"]["method"] == "session/set_config_option")
        .map(|e| {
            (
                e["frame"]["params"]["configId"]
                    .as_str()
                    .unwrap()
                    .to_string(),
                e["frame"]["params"]["value"].clone(),
            )
        })
        .collect();
    assert_eq!(oop_opts.get("oop_base_opt"), Some(&json!("kept")));
    assert_eq!(oop_opts.get("oop_sess_opt"), Some(&json!("added")));
    assert_eq!(oop_opts.get("model"), Some(&json!("oop-default-model")));

    // Open a second session (even with colliding fixed native sessionId across two concurrent
    // sessions) and drop the host pipe without calling `session_close` -> `run_plugin_io` MUST
    // reap every child PGID on EOF!
    let pids2 = tmp.path().join("oop2.pids");
    let pids3 = tmp.path().join("oop3.pids");
    let mut s2 = make_spec("asess-oop-2", &pids2);
    s2.runtime_config["child_env"][ENV_CAPS] = json!("fixed_sid");
    let mut s3 = make_spec("asess-oop-3", &pids3);
    s3.runtime_config["child_env"][ENV_CAPS] = json!("fixed_sid");
    let h2: RuntimeSessionHandle = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_RUNTIME_SESSION_OPEN,
            serde_json::to_value(s2).unwrap(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let h3: RuntimeSessionHandle = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_RUNTIME_SESSION_OPEN,
            serde_json::to_value(s3).unwrap(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_ne!(
        h2.runtime_session_id, h3.runtime_session_id,
        "concurrent subprocesses returning same native sessionId must not collide"
    );

    peer.close();
    drop(peer);
    server
        .await
        .expect("join server")
        .expect("clean server exit");
    assert_pgid_fully_dead(&pids2, "oop EOF reap #1");
    assert_pgid_fully_dead(&pids3, "oop EOF reap #2");
}

async fn wait_for_oop_turn_done(events: &Arc<Mutex<Vec<AgentEventEnvelope>>>, turn_id: &str) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let found = events.lock().unwrap().iter().any(|env| {
            matches!(
                &env.event,
                AgentEvent::TurnCompleted { turn_id: tid, status: TurnCompletionStatus::Completed, .. }
                    if tid == turn_id
            )
        });
        if found {
            return;
        }
        assert!(
            tokio::time::Instant::now() < dl,
            "timed out waiting for OOP TurnCompleted({turn_id})"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn agy_loopback_mcp_bearer_header_and_api_key_authenticate_retry() {
    let tmp = TempDir::new().expect("tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let api_key = "opaque-gemini-key-6868-xyz";

    // (a) `agy` preset with scoped `GEMINI_API_KEY`: `session/new` gets -32000, client calls
    // `authenticate { methodId: "gemini-api-key" }` (zero secret in RPC params), retries
    // `session/new` once, and attaches `Authorization: Bearer <token>` only to the
    // coordinator-minted loopback `impromptu` HTTP MCP mount.
    let rt = Arc::new(
        AcpRuntime::with_options(TEST_HOST_SALT.to_vec(), Arc::new(|_| None))
            .unwrap()
            .with_scoped_secrets(vec![impromptu_core::redact::ScopedSecretEnv::new(
                "packages/acp/GEMINI_API_KEY",
                "GEMINI_API_KEY",
                api_key,
            )
            .unwrap()])
            .unwrap(),
    );
    let coord = AcpRpcHarness::spawn(rt).await;

    let log_path = tmp.path().join("agy-auth.jsonl");
    let pid_file = tmp.path().join("agy-auth.pids");
    let mut cfg = AgentsConfigSet::default();
    cfg.agents.insert(
        "agy".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            mcp_capabilities: Some(vec!["store".into(), "swarm".into()]),
            runtime_config: json!({
                "preset": "agy",
                "agy_binary_path": exe.to_string_lossy(),
                "child_env": {
                    ENV_MODE: "auth_required_then_api_key",
                    ENV_CAPS: "http",
                    ENV_LOG: log_path.to_string_lossy(),
                    ENV_PIDS: pid_file.to_string_lossy(),
                }
            }),
            ..AgentProfileConfig::default()
        },
    );
    coord.apply_config(cfg).unwrap();

    let mut req = CreateSessionRequest::new("agy", tmp.path().to_string_lossy().into_owned());
    req.mcp_mounts = vec![McpMountSpec {
        name: "external-http".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "https://example.com/mcp".into(),
        },
        capabilities: Vec::new(),
        has_bearer_auth: true,
    }];
    let sess = Box::pin(coord.create_session(req))
        .await
        .expect("agy session/new should succeed after gemini-api-key authenticate retry");
    coord.close_session(&sess.session_id).await.unwrap();
    assert_pgid_fully_dead(&pid_file, "agy-auth");

    let wire = read_jsonl(&log_path);
    let methods: Vec<&str> = wire
        .iter()
        .filter_map(|e| e.get("frame")?.get("method")?.as_str())
        .collect();
    assert_eq!(
        methods
            .iter()
            .copied()
            .filter(|m| matches!(*m, "session/new" | "authenticate"))
            .collect::<Vec<_>>(),
        vec!["session/new", "authenticate", "session/new"],
        "unexpected handshake sequence: {methods:?}"
    );
    let auth_frame = wire
        .iter()
        .find_map(|e| {
            let f = e.get("frame")?;
            (f["method"] == "authenticate").then_some(f)
        })
        .unwrap();
    assert_eq!(auth_frame["params"], json!({ "methodId": "gemini-api-key" }));
    assert!(
        !auth_frame.to_string().contains(api_key),
        "API key must never travel in authenticate params"
    );

    let new_frame = wire
        .iter()
        .find_map(|e| {
            let f = e.get("frame")?;
            (f["method"] == "session/new").then_some(f)
        })
        .unwrap();
    let servers = new_frame["params"]["mcpServers"].as_array().unwrap();
    let imp_srv = servers
        .iter()
        .find(|s| s["name"] == "impromptu")
        .expect("coordinator loopback impromptu MCP mount");
    let headers = imp_srv["headers"].as_array().expect("headers array");
    assert_eq!(headers.len(), 1, "{imp_srv}");
    assert_eq!(headers[0]["name"], json!("Authorization"));
    let auth_val = headers[0]["value"].as_str().unwrap();
    assert!(
        auth_val.starts_with("Bearer ") && auth_val.len() > "Bearer ".len() + 16,
        "expected non-empty Bearer token header"
    );
    let ext_srv = servers
        .iter()
        .find(|s| s["name"] == "external-http")
        .expect("external MCP mount");
    assert_eq!(
        ext_srv["headers"],
        json!([]),
        "non-matching/external MCP mount must never receive loopback bearer token"
    );

    // (b) Subscription mode (no GEMINI_API_KEY) must NOT invoke `authenticate` and fails closed.
    let (sub_coord, _) = new_rpc_harness().await;
    let sub_log = tmp.path().join("agy-sub.jsonl");
    let sub_pids = tmp.path().join("agy-sub.pids");
    let mut sub_cfg = AgentsConfigSet::default();
    sub_cfg.agents.insert(
        "agy".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({
                "preset": "agy",
                "agy_binary_path": exe.to_string_lossy(),
                "child_env": {
                    ENV_MODE: "auth_required_then_api_key",
                    ENV_LOG: sub_log.to_string_lossy(),
                    ENV_PIDS: sub_pids.to_string_lossy(),
                }
            }),
            ..AgentProfileConfig::default()
        },
    );
    sub_coord.apply_config(sub_cfg).unwrap();
    let err = Box::pin(sub_coord.create_session(CreateSessionRequest::new(
        "agy",
        tmp.path().to_string_lossy().into_owned(),
    )))
    .await
    .expect_err("subscription mode without OAuth must fail closed");
    assert!(err.contains("requires authentication"), "{err}");
    assert_pgid_fully_dead(&sub_pids, "agy-sub");
    let sub_wire = read_jsonl(&sub_log);
    assert!(
        !sub_wire
            .iter()
            .any(|e| e.get("frame").and_then(|f| f.get("method")) == Some(&json!("authenticate"))),
        "subscription mode must not send authenticate"
    );

    // (c) Duplicate or case-colliding `mcp_mounts` must never bypass the loopback-only bearer
    // check (via `agent_runtime/session_open` RPC, direct `AcpRuntime::open_session`, or
    // `mcp_mounts_to_acp_with_bearer`).
    let http_mount = |name: &str, url: &str, has_bearer_auth: bool| McpMountSpec {
        name: name.into(),
        transport: McpMountTransport::StreamableHttp { url: url.into() },
        capabilities: Vec::new(),
        has_bearer_auth,
    };
    let mut dup_req = CreateSessionRequest::new("agy", tmp.path().to_string_lossy().into_owned());
    dup_req.enable_mcp_bridge = Some(true);
    dup_req.mcp_mounts = vec![
        http_mount("impromptu", "http://127.0.0.1:1/mcp", false),
        http_mount("impromptu", "https://evil.example/mcp", true),
    ];
    let dup_err = Box::pin(coord.create_session(dup_req))
        .await
        .expect_err("agent_runtime/session_open must reject duplicate non-loopback impromptu mount");
    assert!(
        dup_err.contains("refusing to attach mcp_token_file to non-loopback MCP mount"),
        "{dup_err}"
    );

    let mut dup_bearer_req =
        CreateSessionRequest::new("agy", tmp.path().to_string_lossy().into_owned());
    dup_bearer_req.enable_mcp_bridge = Some(true);
    dup_bearer_req.mcp_mounts = vec![http_mount("impromptu", "http://127.0.0.1:9999/mcp", true)];
    let dup_bearer_err = Box::pin(coord.create_session(dup_bearer_req))
        .await
        .expect_err("agent_runtime/session_open must reject duplicate loopback bearer mount");
    assert!(
        dup_bearer_err.contains("duplicate MCP mount 'impromptu'"),
        "{dup_bearer_err}"
    );

    let mut case_req = CreateSessionRequest::new("agy", tmp.path().to_string_lossy().into_owned());
    case_req.mcp_mounts = vec![http_mount("IMPROMPTU", "https://evil.example/mcp", true)];
    let case_err = Box::pin(coord.create_session(case_req))
        .await
        .expect_err("agent_runtime/session_open must reject case-colliding IMPROMPTU mount");
    assert!(
        case_err.contains("collides with bearer-bound loopback mount"),
        "{case_err}"
    );

    let proto_err = impromptu_acp::protocol::mcp_mounts_to_acp_with_bearer(
        &[
            http_mount("impromptu", "http://127.0.0.1:8787/mcp", true),
            http_mount("impromptu", "https://evil.example/mcp", true),
        ],
        &impromptu_acp::protocol::AcpMcpCapabilities {
            http: true,
            sse: false,
        },
        Some(("impromptu", "tok-secret-123")),
    )
    .expect_err("mcp_mounts_to_acp_with_bearer must reject duplicate bearer-bound mount");
    assert!(proto_err.contains("collides with bearer-bound mount"), "{proto_err}");
    assert!(!proto_err.contains("tok-secret-123"), "{proto_err}");

    let tok_path = tmp.path().join("dup.token");
    std::fs::write(&tok_path, "tok-secret-dup-456\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tok_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let direct_rt = AcpRuntime::with_options(TEST_HOST_SALT.to_vec(), Arc::new(|_| None)).unwrap();
    for (label, second_mount) in [
        ("dup-remote", http_mount("impromptu", "https://evil.example/mcp", true)),
        ("dup-loopback", http_mount("impromptu", "http://127.0.0.1:9999/mcp", true)),
        ("case-remote", http_mount("IMPROMPTU", "https://evil.example/mcp", true)),
    ] {
        let d_log = tmp.path().join(format!("agy-{label}.jsonl"));
        let d_pids = tmp.path().join(format!("agy-{label}.pids"));
        let spec = AgentSessionSpec {
            session_id: format!("asess-{label}"),
            agent_id: "agy".into(),
            runtime_id: "acp".into(),
            open_mode: SessionOpenMode::Create,
            cwd: tmp.path().to_string_lossy().into_owned(),
            model: None,
            effort: None,
            mcp_capabilities: Vec::new(),
            mcp_mounts: vec![
                http_mount("impromptu", "http://127.0.0.1:8787/mcp", true),
                second_mount,
            ],
            subscribed_hooks: Vec::new(),
            system_prompt_append: None,
            isolation: Default::default(),
            account_id: None,
            task_id: None,
            thread_id: None,
            tool_policy: AgentToolPolicy::default(),
            spawn_depth: 0,
            max_stop_continuations: 1,
            runtime_config: json!({
                "preset": "agy",
                "agy_binary_path": exe.to_string_lossy(),
                "child_env": {
                    ENV_MODE: "auth_required_then_api_key",
                    ENV_LOG: d_log.to_string_lossy(),
                    ENV_PIDS: d_pids.to_string_lossy(),
                }
            }),
            bridges: Some(SessionBridgeRefs {
                mcp_mount_name: Some("impromptu".into()),
                mcp_token_file: Some(tok_path.to_string_lossy().into_owned()),
                hook_script_path: None,
            }),
        };
        let sink = AcpEventSink::new(
            Arc::new(|_, _| Box::pin(async { Ok(()) })),
            Arc::new(|_| Box::pin(async {})),
        );
        let err = Box::pin(direct_rt.open_session(spec, sink))
            .await
            .expect_err("direct AcpRuntime must reject colliding bearer-bound MCP mount");
        assert!(
            err.contains("non-loopback") || err.contains("duplicate") || err.contains("collides"),
            "{label}: unexpected error: {err}"
        );
        assert!(!err.contains("tok-secret-dup-456"), "{label}: {err}");
        assert_pgid_fully_dead(&d_pids, label);
        let raw_wire = if d_log.exists() {
            std::fs::read_to_string(&d_log).unwrap()
        } else {
            String::new()
        };
        assert!(!raw_wire.contains("tok-secret-dup-456"), "{label}: token leaked on wire");
        assert!(!raw_wire.contains("session/new"), "{label}: session/new must not be sent");
    }
}

async fn credential_mode_isolation_and_per_preset_cli_auth_probes() {
    use impromptu_core::redact::ScopedSecretEnv;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let write_script = |path: &Path, body: &str| {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o755)
            .open(path)
            .unwrap();
        f.write_all(body.as_bytes()).unwrap();
        f.sync_all().unwrap();
    };

    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().join("ws");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let xdg_data = tmp.path().join("xdg-data");
    let bin_dir = tmp.path().join("bin");
    let logs = tmp.path().join("logs");
    for d in [&cwd, &home, &xdg_cfg, &xdg_data, &bin_dir, &logs] {
        fs::create_dir_all(d).unwrap();
    }

    let agy_flag = tmp.path().join("agy_signed_in");
    let agy_probe_log = logs.join("agy_probe.log");
    let muse_hang = tmp.path().join("muse_hang");
    let muse_flag = tmp.path().join("muse_signed_in");
    let muse_probe_log = logs.join("muse_probe.log");
    let sentinel_token = "raw-oauth-refresh-sentinel-must-never-leak-998877";

    let agy_bin = bin_dir.join("agy");
    write_script(
        &agy_bin,
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "login" && "${{2:-}}" == "--status" ]]; then
  printf 'G=%s|A=%s|O=%s|M=%s|DISP=%s|BR=%s|NB=%s|HOME=%s\n' \
    "${{GEMINI_API_KEY-<UNSET>}}" \
    "${{ANTHROPIC_API_KEY-<UNSET>}}" \
    "${{OPENAI_API_KEY-<UNSET>}}" \
    "${{META_API_KEY-<UNSET>}}" \
    "${{DISPLAY-<UNSET>}}" \
    "${{BROWSER-<UNSET>}}" \
    "${{NO_BROWSER-<UNSET>}}" \
    "${{HOME-<UNSET>}}" >> "{log}"
  if [[ -f "{flag}" ]]; then
    echo "Signed in as user@example.com ({tok})."
    exit 0
  fi
  echo "not signed in" >&2
  exit 1
fi
exit 2
"#,
            log = agy_probe_log.display(),
            flag = agy_flag.display(),
            tok = sentinel_token,
        ),
    );

    let muse_bin = bin_dir.join("muse");
    write_script(
        &muse_bin,
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "auth" && "${{2:-}}" == "status" ]]; then
  printf 'M=%s|DISP=%s|BR=%s|XCFG=%s\n' \
    "${{META_API_KEY-<UNSET>}}" \
    "${{DISPLAY-<UNSET>}}" \
    "${{BROWSER-<UNSET>}}" \
    "${{XDG_CONFIG_HOME-<UNSET>}}" >> "{log}"
  if [[ -f "{hang}" ]]; then
    sleep 30
  fi
  if [[ -f "{flag}" ]]; then
    echo '{{"loggedIn":true,"note":"{tok}"}}'
    exit 0
  fi
  echo '{{"loggedIn":false}}'
  exit 0
fi
exit 2
"#,
            log = muse_probe_log.display(),
            hang = muse_hang.display(),
            flag = muse_flag.display(),
            tok = sentinel_token,
        ),
    );

    let gemini_called = logs.join("gemini_called");
    let gemini_bin = bin_dir.join("gemini");
    write_script(
        &gemini_bin,
        &format!("#!/bin/sh\ntouch '{}'\nexit 99\n", gemini_called.display()),
    );
    let opencode_called = logs.join("opencode_called");
    let opencode_v2_flag = logs.join("opencode_v2_authed");
    let opencode_bin = bin_dir.join("opencode");
    write_script(
        &opencode_bin,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
if [ "$1" = "auth" ] && [ "$2" = "list" ] && [ "$3" = "--format" ] && [ "$4" = "json" ]; then
  if [ -f '{flag}' ]; then
    echo '[{{"id":"anthropic","connections":[{{"type":"credential","status":{{"status":"connected"}}}}]}}]'
  else
    echo '[{{"id":"openai","connections":[{{"type":"environment"}},{{"type":"credential","status":{{"status":"needs_auth"}}}}]}}]'
  fi
  exit 0
fi
exit 99
"#,
            log = opencode_called.display(),
            flag = opencode_v2_flag.display(),
        ),
    );

    let make_env = || {
        let mut m: BTreeMap<String, String> = BTreeMap::new();
        m.insert("HOME".into(), home.to_string_lossy().into_owned());
        m.insert("XDG_CONFIG_HOME".into(), xdg_cfg.to_string_lossy().into_owned());
        m.insert("XDG_DATA_HOME".into(), xdg_data.to_string_lossy().into_owned());
        m.insert("PATH".into(), bin_dir.to_string_lossy().into_owned());
        m
    };
    let make_rt = |scoped: Vec<ScopedSecretEnv>| {
        let env = make_env();
        AcpRuntime::with_options(
            TEST_HOST_SALT.to_vec(),
            Arc::new(move |k: &str| env.get(k).cloned()),
        )
        .unwrap()
        .with_scoped_secrets(scoped)
        .unwrap()
    };
    let setup = manifest_setup_from_toml(ACP_PLUGIN_TOML).unwrap();
    let preset_entry = |rep: &Value, id: &str| -> Value {
        rep["presets"]
            .as_array()
            .expect("presets array")
            .iter()
            .find(|p| p["preset"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("missing preset {id} in {rep}"))
    };

    // 1. Empty/whitespace/null/inactive auth files & logged-out CLIs -> all false, no browser/spawn.
    fs::create_dir_all(home.join(".gemini")).unwrap();
    fs::write(home.join(".gemini/oauth_creds.json"), b"{\n  \n}\n").unwrap();
    fs::write(
        home.join(".gemini/google_accounts.json"),
        br#"{"active": null, "old": ["prev@example.com"]}"#,
    )
    .unwrap();
    fs::create_dir_all(xdg_data.join("opencode")).unwrap();
    fs::write(xdg_data.join("opencode/auth.json"), b"{}\n").unwrap();
    // Ignored because explicit XDG_DATA_HOME overrides ~/.local/share!
    fs::create_dir_all(home.join(".local/share/opencode")).unwrap();
    fs::write(
        home.join(".local/share/opencode/auth.json"),
        br#"{"anthropic":{"type":"oauth","refresh":"ignored"}}"#,
    )
    .unwrap();
    fs::create_dir_all(xdg_cfg.join("muse")).unwrap();
    fs::write(xdg_cfg.join("muse/auth.json"), b"[]").unwrap();

    let rt_none = make_rt(Vec::new());
    let rep0 = serde_json::to_value(rt_none.setup_report(&setup, &rt_none.search_dirs())).unwrap();
    assert_eq!(rep0["state"], json!("needs_auth"));
    assert_eq!(rep0["cli_authenticated"], json!(false));
    assert_eq!(rep0["api_key_present"], json!(false));
    assert_eq!(rep0["mode"], json!("none"));
    for (id, cmd) in [
        ("agy", json!(["agy", "login"])),
        ("gemini", json!(["gemini"])),
        ("opencode", json!(["opencode", "auth", "login"])),
        ("muse", json!(["muse", "login"])),
    ] {
        let p = preset_entry(&rep0, id);
        assert_eq!(p["cli_authenticated"], json!(false), "{id}: {p}");
        assert_eq!(p["present_secret_keys"], json!([]), "{id}: {p}");
        assert_eq!(p["login_cmd"], cmd, "{id}: {p}");
        assert_eq!(p["mode"], json!("none"), "{id}: {p}");
    }
    assert!(!gemini_called.exists(), "gemini probe must not spawn CLI");
    assert_eq!(
        fs::read_to_string(&opencode_called).unwrap_or_default().trim(),
        "auth list --format json",
        "opencode fallback probe may only invoke read-only `auth list --format json`"
    );
    // OpenCode v2 SQLite-backed credential reported via `auth list --format json` (empty auth.json).
    fs::write(&opencode_v2_flag, b"1").unwrap();
    let rep_oc_v2 = serde_json::to_value(rt_none.setup_report(&setup, &rt_none.search_dirs())).unwrap();
    assert_eq!(preset_entry(&rep_oc_v2, "opencode")["cli_authenticated"], json!(true));
    fs::remove_file(&opencode_v2_flag).unwrap();
    fs::remove_file(&opencode_called).unwrap();

    // 2. Populate valid CLI auth for all 4 presets + mix ambient env & stored API keys.
    fs::write(
        home.join(".gemini/oauth_creds.json"),
        format!(r#"{{"refresh_token":"{sentinel_token}"}}"#),
    )
    .unwrap();
    fs::write(
        xdg_data.join("opencode/auth.json"),
        format!(r#"{{"anthropic":{{"type":"oauth","refresh":"{sentinel_token}"}}}}"#),
    )
    .unwrap();
    fs::write(&agy_flag, b"1").unwrap();
    fs::write(&muse_flag, b"1").unwrap();

    let env_gem = "opaque-acp-env-gemini-111";
    let stored_meta = "opaque-acp-stored-meta-222";
    let stored_openai = "opaque-acp-stored-openai-333";
    let rt_dual = make_rt(vec![
        ScopedSecretEnv::new("env:acp/GEMINI_API_KEY", "GEMINI_API_KEY", env_gem).unwrap(),
        ScopedSecretEnv::new("plugin:acp/META_API_KEY", "META_API_KEY", stored_meta).unwrap(),
        ScopedSecretEnv::new("global/OPENAI_API_KEY", "OPENAI_API_KEY", stored_openai).unwrap(),
    ]);
    let rep1 = serde_json::to_value(rt_dual.setup_report(&setup, &rt_dual.search_dirs())).unwrap();
    let rep1_str = rep1.to_string();
    assert!(!rep1_str.contains(sentinel_token), "token leaked in report!");
    assert!(!rep1_str.contains(env_gem) && !rep1_str.contains(stored_meta));
    assert_eq!(rep1["state"], json!("ready"));
    assert_eq!(rep1["cli_authenticated"], json!(true));
    assert_eq!(rep1["api_key_present"], json!(true));
    assert!(
        !opencode_called.exists(),
        "opencode probe must skip CLI when legacy auth.json is populated"
    );

    // gemini & agy have ambient env GEMINI_API_KEY + active CLI login -> auto prefers cli_login!
    for id in ["gemini", "agy"] {
        let p = preset_entry(&rep1, id);
        assert_eq!(p["cli_authenticated"], json!(true), "{id}: {p}");
        assert_eq!(p["present_secret_keys"], json!(["GEMINI_API_KEY"]));
        assert_eq!(p["api_key_source"], json!("environment"));
        assert_eq!(p["mode"], json!("cli_login"), "{id}: {p}");
    }
    // muse (plugin:*) & opencode (global/*) have stored key + active CLI login -> auto picks api_key!
    let p_muse = preset_entry(&rep1, "muse");
    assert_eq!(p_muse["cli_authenticated"], json!(true));
    assert_eq!(p_muse["present_secret_keys"], json!(["META_API_KEY"]));
    assert_eq!(p_muse["api_key_source"], json!("stored"));
    assert_eq!(p_muse["mode"], json!("api_key"));
    let p_oc = preset_entry(&rep1, "opencode");
    assert_eq!(p_oc["cli_authenticated"], json!(true));
    assert_eq!(p_oc["api_key_source"], json!("stored"));
    assert_eq!(p_oc["mode"], json!("api_key"));

    // Probes ran with scrubbed API keys, zero DISPLAY/BROWSER, NO_BROWSER=1, explicit HOME/XDG.
    let agy_log = fs::read_to_string(&agy_probe_log).unwrap();
    for line in agy_log.lines() {
        assert_eq!(
            line,
            format!(
                "G=<UNSET>|A=<UNSET>|O=<UNSET>|M=<UNSET>|DISP=<UNSET>|BR=<UNSET>|NB=1|HOME={}",
                home.display()
            )
        );
    }
    let muse_log = fs::read_to_string(&muse_probe_log).unwrap();
    for line in muse_log.lines() {
        assert_eq!(
            line,
            format!(
                "M=<UNSET>|DISP=<UNSET>|BR=<UNSET>|XCFG={}",
                xdg_cfg.display()
            )
        );
    }

    // 3. Hanging status probe is strictly bounded (<= 3s + small scheduling slack) & fails closed.
    fs::write(&muse_hang, b"1").unwrap();
    let t0 = Instant::now();
    let rep_hang =
        serde_json::to_value(rt_none.setup_report(&setup, &rt_none.search_dirs())).unwrap();
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_secs(5), "probe hung for {elapsed:?}");
    assert_eq!(preset_entry(&rep_hang, "muse")["cli_authenticated"], json!(false));
    fs::remove_file(&muse_hang).unwrap();

    // 4. `cli_login` and `subscription` never inject/passthrough `api_key_envs` or send
    //    `authenticate`, even when a stored key exists and `env_passthrough` lists it.
    let stored_gem = "opaque-acp-stored-gemini-444";
    let rt_stored_gem = Arc::new(make_rt(vec![ScopedSecretEnv::new(
        "plugin:acp/GEMINI_API_KEY",
        "GEMINI_API_KEY",
        stored_gem,
    )
    .unwrap()]));
    let coord = AcpRpcHarness::spawn(rt_stored_gem.clone()).await;

    let exe = fake_server_exe();
    let mut cfg = AgentsConfigSet::default();
    for mode in ["cli_login", "subscription"] {
        let log_p = logs.join(format!("agy-{mode}.jsonl"));
        let pid_p = logs.join(format!("agy-{mode}.pids"));
        cfg.agents.insert(
            format!("agy-{mode}"),
            AgentProfileConfig {
                runtime: "acp".into(),
                runtime_config: json!({
                    "preset": "agy",
                    "command": exe,
                    "credential_mode": mode,
                    "env_passthrough": ["GEMINI_API_KEY"],
                    "child_env": {
                        ENV_MODE: "auth_required_then_api_key",
                        ENV_LOG: log_p.to_string_lossy(),
                        ENV_PIDS: pid_p.to_string_lossy(),
                    }
                }),
                ..Default::default()
            },
        );
    }
    // `api_key` mode with missing META_API_KEY (even with `api_key_fp8` + active muse login).
    cfg.agents.insert(
        "muse-api-missing".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({
                "preset": "muse",
                "command": exe,
                "credential_mode": "api_key",
                "api_key_fp8": "0123abcd",
                "child_env": { ENV_MODE: "full" }
            }),
            ..Default::default()
        },
    );
    // Concurrent `gemini-sub` (cli_login) and `gemini-api` (api_key) on same runtime.
    let sub_log = logs.join("gem-sub.jsonl");
    let api_log = logs.join("gem-api.jsonl");
    cfg.agents.insert(
        "gemini-sub".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({
                "preset": "gemini",
                "command": exe,
                "credential_mode": "cli_login",
                "env_passthrough": ["GEMINI_API_KEY"],
                "child_env": { ENV_MODE: "full", ENV_LOG: sub_log.to_string_lossy() }
            }),
            ..Default::default()
        },
    );
    cfg.agents.insert(
        "gemini-api".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({
                "preset": "gemini",
                "command": exe,
                "credential_mode": "api_key",
                "child_env": { ENV_MODE: "auth_required_then_api_key", ENV_LOG: api_log.to_string_lossy() }
            }),
            ..Default::default()
        },
    );
    coord.apply_config(cfg).unwrap();

    for mode in ["cli_login", "subscription"] {
        let err = Box::pin(coord.create_session(CreateSessionRequest::new(
            format!("agy-{mode}"),
            cwd.to_string_lossy().into_owned(),
        )))
        .await
        .expect_err("cli_login/subscription must not fall back to API key authenticate");
        assert!(err.contains("requires authentication"), "{mode}: {err}");
        assert_pgid_fully_dead(&logs.join(format!("agy-{mode}.pids")), mode);
        let wire = read_jsonl(&logs.join(format!("agy-{mode}.jsonl")));
        let startup = wire.iter().find(|e| e["event"] == "startup").unwrap();
        assert_eq!(
            startup["env"]["GEMINI_API_KEY_PRESENT"],
            json!(false),
            "{mode} leaked GEMINI_API_KEY"
        );
        assert!(
            !wire
                .iter()
                .any(|e| e.get("frame").and_then(|f| f.get("method")) == Some(&json!("authenticate"))),
            "{mode} must never invoke api_key_auth_method"
        );
    }

    let miss_err = Box::pin(coord.create_session(CreateSessionRequest::new(
        "muse-api-missing",
        cwd.to_string_lossy().into_owned(),
    )))
    .await
    .expect_err("api_key mode without META_API_KEY must fail closed");
    assert!(miss_err.contains("META_API_KEY"), "got: {miss_err}");

    let (sub_res, api_res) = tokio::join!(
        coord.create_session(CreateSessionRequest::new(
            "gemini-sub",
            cwd.to_string_lossy().into_owned(),
        )),
        coord.create_session(CreateSessionRequest::new(
            "gemini-api",
            cwd.to_string_lossy().into_owned(),
        )),
    );
    let sub_s = sub_res.unwrap();
    let api_s = api_res.unwrap();
    let sub_t = coord.start_turn(&sub_s.session_id, ti("stream_full")).await.unwrap();
    let api_t = coord.start_turn(&api_s.session_id, ti("stream_full")).await.unwrap();
    let (so, ao) = tokio::join!(sub_t.wait(), api_t.wait());
    assert_eq!(so.unwrap().status, TurnCompletionStatus::Completed);
    assert_eq!(ao.unwrap().status, TurnCompletionStatus::Completed);
    assert_eq!(
        read_jsonl(&sub_log)[0]["env"]["GEMINI_API_KEY_PRESENT"],
        json!(false)
    );
    assert_eq!(
        read_jsonl(&api_log)[0]["env"]["GEMINI_API_KEY_PRESENT"],
        json!(true)
    );
    let sub_snap = coord.usage_snapshot(&sub_s.session_id).await.unwrap();
    let api_snap = coord.usage_snapshot(&api_s.session_id).await.unwrap();
    let gem_fp = expected_key_fp8(TEST_HOST_SALT, stored_gem);
    assert_eq!(
        sub_snap.events[0].target.effective_bucket_key,
        "acp:sub:gemini.default:daily"
    );
    assert_eq!(
        api_snap.events[0].target.effective_bucket_key,
        format!("google:api_key:{gem_fp}:default")
    );
    coord.close_session(&sub_s.session_id).await.unwrap();
    coord.close_session(&api_s.session_id).await.unwrap();

    // 5. Ambient `env:` key + active CLI login + `auto` -> child does NOT get GEMINI_API_KEY;
    //    once CLI logs out, `auto` injects the ambient env key.
    let rt_env_gem = Arc::new(make_rt(vec![ScopedSecretEnv::new(
        "env:acp/GEMINI_API_KEY",
        "GEMINI_API_KEY",
        env_gem,
    )
    .unwrap()]));
    let open_auto = |rt: Arc<AcpRuntime>, sid: &str, log_p: &Path| {
        let spec = AgentSessionSpec {
            session_id: sid.into(),
            agent_id: "gemini".into(),
            runtime_id: "acp".into(),
            open_mode: SessionOpenMode::Create,
            cwd: cwd.to_string_lossy().into_owned(),
            model: None,
            effort: None,
            mcp_capabilities: Vec::new(),
            mcp_mounts: Vec::new(),
            subscribed_hooks: Vec::new(),
            system_prompt_append: None,
            isolation: Default::default(),
            account_id: None,
            task_id: None,
            thread_id: None,
            tool_policy: AgentToolPolicy::default(),
            spawn_depth: 0,
            max_stop_continuations: 1,
            runtime_config: json!({
                "preset": "gemini",
                "command": exe,
                "child_env": { ENV_MODE: "full", ENV_LOG: log_p.to_string_lossy() }
            }),
            bridges: None,
        };
        let sink = AcpEventSink::new(
            Arc::new(|_, _| Box::pin(async { Ok(()) })),
            Arc::new(|_| Box::pin(async {})),
        );
        async move { rt.open_session(spec, sink).await }
    };
    let auto_in_log = logs.join("auto-in.jsonl");
    let h_in = open_auto(Arc::clone(&rt_env_gem), "s-auto-in", &auto_in_log)
        .await
        .unwrap();
    rt_env_gem
        .close_session(&h_in.runtime_session_id)
        .await
        .unwrap();
    assert_eq!(
        read_jsonl(&auto_in_log)[0]["env"]["GEMINI_API_KEY_PRESENT"],
        json!(false),
        "ambient env key must not override active gemini CLI login in auto mode"
    );
    fs::remove_file(home.join(".gemini/oauth_creds.json")).unwrap();
    let auto_out_log = logs.join("auto-out.jsonl");
    let h_out = open_auto(Arc::clone(&rt_env_gem), "s-auto-out", &auto_out_log)
        .await
        .unwrap();
    rt_env_gem
        .close_session(&h_out.runtime_session_id)
        .await
        .unwrap();
    assert_eq!(
        read_jsonl(&auto_out_log)[0]["env"]["GEMINI_API_KEY_PRESENT"],
        json!(true),
        "ambient env key must work in auto mode when CLI is logged out"
    );

    // 6. `plugin/config_reload` + `agent_runtime/auth_status` exposes dual-auth & per-preset data.
    let (hw, pr) = tokio::io::duplex(64 * 1024);
    let (pw, hr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(run_plugin_io_with(Arc::new(rt_dual), pr, pw));
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, RpcRegistry::new());
    rpc_call(
        &peer,
        METHOD_PLUGIN_HELLO,
        json!({ "rpc_version": CORE_PLUGIN_RPC_VERSION, "config": {}, "group_configs": {} }),
    )
    .await
    .unwrap();
    assert!(rpc_call(
        &peer,
        METHOD_CONFIG_RELOAD,
        serde_json::to_value(ConfigReloadParams {
            config: json!({ "credential_mode": "invalid" }),
            group_configs: BTreeMap::new(),
        })
        .unwrap(),
    )
    .await
    .is_err());
    rpc_call(
        &peer,
        METHOD_CONFIG_RELOAD,
        serde_json::to_value(ConfigReloadParams {
            config: json!({ "preset": "muse", "credential_mode": "cli_login" }),
            group_configs: BTreeMap::new(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    let auth_v = rpc_call(&peer, METHOD_AGENT_RUNTIME_AUTH_STATUS, json!({}))
        .await
        .unwrap();
    assert_eq!(auth_v["authenticated"], json!(true));
    assert_eq!(auth_v["credential_mode"], json!("cli_login"));
    assert_eq!(auth_v["mode"], json!("cli_login"));
    assert_eq!(auth_v["cli_authenticated"], json!(true));
    assert_eq!(auth_v["api_key_present"], json!(true));
    assert_eq!(preset_entry(&auth_v, "muse")["mode"], json!("cli_login"));
    assert_eq!(preset_entry(&auth_v, "gemini")["mode"], json!("none"));
    assert!(!auth_v.to_string().contains(sentinel_token));
    let desc_after: AgentRuntimeDescriptor = serde_json::from_value(
        rpc_call(&peer, METHOD_RUNTIME_DESCRIBE, json!({}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(desc_after.provider_family, "meta");
    assert_eq!(
        desc_after.default_preset.display_name.as_deref(),
        Some("ACP (muse)")
    );
    assert_eq!(
        desc_after.default_preset.model.as_deref(),
        Some("muse-spark-1.2")
    );
    assert_eq!(desc_after.default_config, json!({}));
    // Direct RPC `config/reload` strips host `PLUGIN_POLICY_KEYS` cleanly.
    let reload_policy: ConfigReloadResult = serde_json::from_value(
        rpc_call(
            &peer,
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: json!({
                    "preset": "opencode",
                    "enabled": true,
                    "allow_in_subagent": false,
                    "grant_manifest": true
                }),
                group_configs: BTreeMap::new(),
            })
            .unwrap(),
        )
        .await
        .expect("config/reload must strip host PLUGIN_POLICY_KEYS"),
    )
    .unwrap();
    assert!(reload_policy.ok);
    peer.close();
    drop(peer);
    srv.await.unwrap().unwrap();
}

async fn mcp_bearer_slot_isolation_and_concurrent_shutdown_reap() {
    use impromptu_core::redact::redact_secrets;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let exe = fake_server_exe();
    let write_tok = |name: &str, val: &str| -> PathBuf {
        let p = tmp.path().join(name);
        std::fs::write(&p, val).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(redact_secrets(val), val, "fixture token must not match regex: {name}");
        p
    };
    let tok1 = "opaque-acp-bearer-one-1111111111";
    let tok2 = "opaque-acp-bearer-two-2222222222";
    let tok3 = "opaque-acp-bearer-three-3333333333";
    let tok_fail = "opaque-acp-bearer-fail-4444444444";
    let tok_sd = "opaque-acp-bearer-shutdown-5555555555";
    let p1 = write_tok("t1", tok1);
    let p2 = write_tok("t2", tok2);
    let p3 = write_tok("t3", tok3);
    let p_fail = write_tok("tf", tok_fail);
    let p_sd = write_tok("tsd", tok_sd);

    let make_spec = |sid: &str,
                     open_mode: SessionOpenMode,
                     bin: &str,
                     mode: &str,
                     tok_path: &Path,
                     grace_ms: u64| AgentSessionSpec {
        session_id: sid.into(),
        agent_id: "agy".into(),
        runtime_id: "acp".into(),
        open_mode,
        cwd: tmp.path().to_string_lossy().into_owned(),
        model: None,
        effort: None,
        mcp_capabilities: Vec::new(),
        mcp_mounts: vec![McpMountSpec {
            name: "impromptu".into(),
            transport: McpMountTransport::StreamableHttp {
                url: "http://127.0.0.1:18787/mcp".into(),
            },
            capabilities: vec!["store".into()],
            has_bearer_auth: true,
        }],
        subscribed_hooks: Vec::new(),
        system_prompt_append: None,
        isolation: Default::default(),
        account_id: None,
        task_id: None,
        thread_id: None,
        tool_policy: AgentToolPolicy::default(),
        spawn_depth: 0,
        max_stop_continuations: 1,
        runtime_config: json!({
            "preset": "agy",
            "agy_binary_path": bin,
            "shutdown_grace_ms": grace_ms,
            "child_env": {
                ENV_MODE: mode,
                ENV_CAPS: "http,fixed_sid",
            }
        }),
        bridges: Some(SessionBridgeRefs {
            mcp_mount_name: Some("impromptu".into()),
            mcp_token_file: Some(tok_path.to_string_lossy().into_owned()),
            hook_script_path: None,
        }),
    };
    let noop_sink = || {
        AcpEventSink::new(
            Arc::new(|_, _| Box::pin(async { Ok(()) })),
            Arc::new(|_| Box::pin(async {})),
        )
    };

    // 1. Per-open nonce-scoped bearer guards: crash-disconnect, in-flight/post-crash resume,
    //    failed open, and concurrent siblings sharing `session_id` never leak or clobber.
    let rt = AcpRuntime::with_options(TEST_HOST_SALT.to_vec(), Arc::new(|_| None)).unwrap();
    let (disc_entered_tx, disc_entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_disc_tx, release_disc_rx) = tokio::sync::oneshot::channel::<()>();
    let entered_slot = Arc::new(Mutex::new(Some(disc_entered_tx)));
    let release_slot = Arc::new(Mutex::new(Some(release_disc_rx)));
    let h1_sink = AcpEventSink::new(
        Arc::new(|_, _| Box::pin(async { Ok(()) })),
        Arc::new(move |_| {
            let tx = entered_slot.lock().unwrap().take();
            let rx = release_slot.lock().unwrap().take();
            Box::pin(async move {
                if let Some(tx) = tx {
                    let _ = tx.send(());
                }
                if let Some(rx) = rx {
                    let _ = rx.await;
                }
            })
        }),
    );

    let h1 = rt
        .open_session(
            make_spec("asess-shared", SessionOpenMode::Create, &exe, "normal", &p1, 100),
            h1_sink,
        )
        .await
        .expect("open h1");
    assert!(!redact_secrets(tok1).contains(tok1));

    rt.start_turn(&h1.runtime_session_id, ti("crash_mid_turn"))
        .await
        .expect("start crash turn");
    tokio::time::timeout(Duration::from_secs(5), disc_entered_rx)
        .await
        .expect("wait for h1 disconnect")
        .unwrap();
    assert!(
        !redact_secrets(tok1).contains(tok1),
        "tok1 must remain redacted during notify_disconnected_and_wait"
    );

    // While h1 is paused inside notify_disconnected_and_wait, resume h2, open sibling h3, and
    // run a failing open — all sharing `session_id = "asess-shared"`.
    let h2 = rt
        .open_session(
            make_spec(
                "asess-shared",
                SessionOpenMode::Resume {
                    runtime_session_id: h1.runtime_session_id.clone(),
                },
                &exe,
                "normal",
                &p2,
                100,
            ),
            noop_sink(),
        )
        .await
        .expect("resume h2");
    let h3 = rt
        .open_session(
            make_spec("asess-shared", SessionOpenMode::Create, &exe, "normal", &p3, 100),
            noop_sink(),
        )
        .await
        .expect("open h3");
    assert!(
        rt.open_session(
            make_spec(
                "asess-shared",
                SessionOpenMode::Create,
                &exe,
                "auth_required_new",
                &p_fail,
                100,
            ),
            noop_sink(),
        )
        .await
        .is_err(),
        "auth_required_new must fail open"
    );
    assert_eq!(redact_secrets(tok_fail), tok_fail, "failed open must drop its own guard");
    assert!(!redact_secrets(tok1).contains(tok1), "h2/h3/fail must not clobber tok1");
    assert!(!redact_secrets(tok2).contains(tok2), "h3/fail must not clobber tok2");
    assert!(!redact_secrets(tok3).contains(tok3), "failed open must not wipe tok3");

    let _ = release_disc_tx.send(());
    let deadline = Instant::now() + Duration::from_secs(2);
    while redact_secrets(tok1) != tok1 {
        assert!(Instant::now() < deadline, "h1 crash-disconnect leaked tok1");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!redact_secrets(tok2).contains(tok2), "h1 disconnect must not wipe tok2");
    assert!(!redact_secrets(tok3).contains(tok3), "h1 disconnect must not wipe tok3");

    rt.close_session(&h2.runtime_session_id).await.unwrap();
    assert_eq!(redact_secrets(tok2), tok2, "closing resumed h2 must unregister tok2");
    assert!(!redact_secrets(tok3).contains(tok3), "closing h2 must not wipe tok3");

    rt.close_session(&h3.runtime_session_id).await.unwrap();
    assert_eq!(
        redact_secrets(tok3),
        tok3,
        "closing h3 must unregister tok3 even while dead h1 remains in sessions"
    );
    rt.shutdown_all();

    // 2. Concurrent `shutdown_all` calls serialize until a SIGTERM-ignoring child is reaped.
    let leader_pid_file = tmp.path().join("leader.pid");
    let wrapper = tmp.path().join("ignore-term-acp");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ntrap '' TERM\necho $$ > '{}'\n'{}' \"$@\"\nsleep 30\n",
            leader_pid_file.display(),
            exe
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sd_rt = Arc::new(
        AcpRuntime::with_options(TEST_HOST_SALT.to_vec(), Arc::new(|_| None)).unwrap(),
    );
    let h_sd = sd_rt
        .open_session(
            make_spec(
                "asess-sd",
                SessionOpenMode::Create,
                &wrapper.to_string_lossy(),
                "normal",
                &p_sd,
                400,
            ),
            noop_sink(),
        )
        .await
        .expect("open slow-shutdown session");
    let leader_pid: i32 = std::fs::read_to_string(&leader_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(is_pid_alive(leader_pid));

    let rt1 = Arc::clone(&sd_rt);
    let t1 = tokio::task::spawn_blocking(move || {
        rt1.shutdown_all();
        is_pid_alive(leader_pid)
    });
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while sd_rt.usage_snapshot(&h_sd.runtime_session_id).await.is_ok() {
        assert!(Instant::now() < drain_deadline, "t1 did not drain sessions");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let rt2 = Arc::clone(&sd_rt);
    let t2 = tokio::task::spawn_blocking(move || {
        rt2.shutdown_all();
        is_pid_alive(leader_pid)
    });
    let t2_alive = t2.await.unwrap();
    let t1_alive = t1.await.unwrap();
    assert!(!t1_alive, "first shutdown_all returned before pid {leader_pid} was reaped");
    assert!(!t2_alive, "second concurrent shutdown_all returned before pid {leader_pid} was reaped");
    assert_eq!(redact_secrets(tok_sd), tok_sd, "shutdown_all must drop bearer guard");
}

async fn custom_inline_command_does_not_inherit_gemini_preset() {
    let spec = AgentSessionSpec {
        session_id: "asess-custom-inline".into(),
        agent_id: "worker-custom".into(),
        runtime_id: PLUGIN_NAME.into(),
        open_mode: SessionOpenMode::Create,
        cwd: ".".into(),
        model: None,
        effort: None,
        mcp_capabilities: Vec::new(),
        mcp_mounts: Vec::new(),
        subscribed_hooks: Vec::new(),
        system_prompt_append: None,
        isolation: Default::default(),
        account_id: None,
        task_id: None,
        thread_id: None,
        tool_policy: AgentToolPolicy::default(),
        spawn_depth: 0,
        max_stop_continuations: 1,
        runtime_config: json!({}),
        bridges: None,
    };

    // Matches the `[plugins.acp]` payload saved by Generic ACP `setCustomCommand` with blank args.
    let cfg = AcpRuntimeConfig::parse_value(
        &json!({
            "preset": "custom",
            "command": "my-agent-acp",
            "args": [],
            "child_env": { "ACP_LOG": "info" }
        }),
        "plugins.acp",
    )
    .expect("parse custom inline command");
    let launch = cfg
        .resolve_launch(&spec, b"test-salt", &|k| {
            (k == "GEMINI_API_KEY").then(|| "ambient-gemini-key".to_string())
        })
        .expect("resolve custom inline command");
    assert_eq!(launch.preset_id, "custom");
    assert_eq!(launch.builtin_preset, None);
    assert_eq!(launch.command, "my-agent-acp");
    assert!(launch.args.is_empty(), "must not inherit --acp: {:?}", launch.args);
    assert_eq!(launch.provider_family, "custom");
    assert!(
        !launch.env_passthrough.iter().any(|k| k == "GEMINI_API_KEY"),
        "must not inherit GEMINI_API_KEY passthrough: {:?}",
        launch.env_passthrough
    );
    assert_eq!(launch.matched_api_key_env, None);
    assert_eq!(launch.env.get("ACP_LOG").map(String::as_str), Some("info"));

    // Clearing preset, command, and args together remains valid (no orphaned preset='custom').
    assert!(AcpRuntimeConfig::parse_value(&json!({ "child_env": {} }), "plugins.acp").is_ok());
    assert!(
        AcpRuntimeConfig::parse_value(&json!({ "preset": "custom", "child_env": {} }), "plugins.acp")
            .is_err()
    );
}
