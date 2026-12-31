//! Hermetic behavioral & edge-case tests for `packages/codex/` (`impromptu_codex` /
//! `impromptu-codex`) against a deterministic pure-Rust `codex app-server` JSON-RPC 2.0 server.

mod mock_server;

use hmac::{Hmac, Mac};
use impromptu_codex::{
    build_mcp_cli_overrides, codex_config_schema, codex_effective_bucket_keys,
    codex_turn_dedup_key, derive_openai_key_fp8, map_rate_limits_to_quota, normalize_account_slug,
    parse_codex_account, parse_codex_rate_limits, parse_codex_token_usage, plugin_builder_with,
    prepare_codex_home_env, resolve_codex_credential, AgentEventSink as CodexEventSink,
    AuthStatusParams, Codex, CodexAuthKind, CodexAuthMode, CodexAuthStatus, CodexCredentials,
    CodexRuntime, CodexRuntimeConfig, CredentialResolveInput, CODEX_LONG_CONTEXT_CLIFF_TOKENS,
    CODEX_PLUGIN_TOML, CODEX_RUNTIME_ID, DEFAULT_CODEX_MODEL, METHOD_RUNTIME_AUTH_STATUS,
    OPENAI_PROVIDER_FAMILY, PLUGIN_NAME,
};
use impromptu_core::agent::wire::{
    agent_origin, agent_runtime_method_specs, canonical_quota_bucket_key, AckResult, AgentEvent,
    AgentEventEnvelope, AgentRuntimeDescriptor, AgentSessionSpec, AgentUsageReport, CancelReason,
    EmptyParams, InteractionDecision, InteractionRequest, McpMountSpec, McpMountTransport,
    RuntimeSessionCall, RuntimeSessionHandle, RuntimeSessionIdParams, RuntimeUsageSnapshot,
    SessionBridgeRefs, SessionCheckpoint, SessionIsolation, SessionOpenMode, SessionStatus,
    SteerInput, TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput, UsageContextTier,
    AGENT_RUNTIME_CONTRACT, AGENT_RUNTIME_CONTRACT_VERSION, METHOD_RUNTIME_DESCRIBE,
    METHOD_RUNTIME_INTERACTION_REPLY, METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN,
    METHOD_RUNTIME_SESSION_REVERT, METHOD_RUNTIME_TURN_CANCEL, METHOD_RUNTIME_TURN_START,
    METHOD_RUNTIME_TURN_STEER, METHOD_RUNTIME_USAGE_SNAPSHOT, NOTIFY_AGENT_EVENT,
};
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, HelloParams, HelloReply, PluginManifest,
    CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::tool::ContextToolExt;
use impromptu_core::Context;
use mock_server::{run_mock_app_server_from_env, MockCodexHarness};
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::BufReader;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Subprocess entrypoint invoked ONLY by `MockCodexHarness`'s generated `fake-codex` script.
#[test]
#[ignore]
fn mock_codex_app_server_subprocess() {
    run_mock_app_server_from_env();
}

fn mock_runtime_config(mock: &MockCodexHarness) -> CodexRuntimeConfig {
    CodexRuntimeConfig {
        binary_path: Some(mock.bin_str()),
        request_timeout_ms: 5_000,
        restart_backoff_ms: 30,
        max_restart_backoff_ms: 120,
        max_restart_attempts: 4,
        ..CodexRuntimeConfig::default()
    }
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

#[derive(Debug, Clone, Default)]
struct TestProfileConfig {
    system_prompt_append: Option<String>,
    runtime_config: Value,
}

#[derive(Debug, Clone)]
struct TestCreateSession {
    agent_id: String,
    cwd: String,
    model_override: Option<String>,
    effort_override: Option<String>,
    task_id: Option<String>,
    mcp_mounts: Vec<McpMountSpec>,
    runtime_config_override: Option<Value>,
}

impl TestCreateSession {
    fn new(agent_id: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            cwd: cwd.into(),
            model_override: None,
            effort_override: None,
            task_id: None,
            mcp_mounts: Vec::new(),
            runtime_config_override: None,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
struct TestSessionState {
    session_id: String,
    runtime_session_id: Option<String>,
    status: SessionStatus,
    model: Option<String>,
    turn_count: u64,
    checkpoints: Vec<SessionCheckpoint>,
    parent_session_id: Option<String>,
    forked_from_turn: Option<u64>,
    reverted_to_checkpoint: Option<String>,
    #[serde(skip)]
    base_spec: AgentSessionSpec,
}

#[derive(Debug, Clone)]
struct TestPendingInteraction {
    session_id: String,
    request: InteractionRequest,
}

#[derive(Debug, Clone, serde::Serialize)]
struct TestTurnOutcome {
    turn_id: String,
    status: TurnCompletionStatus,
    message: Option<String>,
    stop_reason: Option<String>,
    error: Option<TurnFailure>,
    usage: Option<Box<AgentUsageReport>>,
    checkpoint: Option<SessionCheckpoint>,
}

struct TestTurnWaiter {
    state: Arc<Mutex<RpcHarnessState>>,
    session_id: String,
    turn_id: String,
}

impl TestTurnWaiter {
    async fn wait(self) -> Result<TestTurnOutcome, String> {
        let deadline = Instant::now() + TEST_TIMEOUT;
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
            if Instant::now() >= deadline {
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
struct RpcHarnessState {
    profiles: BTreeMap<String, TestProfileConfig>,
    sessions: BTreeMap<String, TestSessionState>,
    tapes: BTreeMap<String, Vec<AgentEventEnvelope>>,
    last_seq: BTreeMap<String, u64>,
    pending: BTreeMap<String, TestPendingInteraction>,
    active_turn: BTreeMap<String, String>,
    completed_turns: BTreeMap<(String, String), TestTurnOutcome>,
    notify_errors: Vec<String>,
}

/// Minimal in-process duplex `contract:agent_runtime@1` JSON-RPC client harness driving
/// [`plugin_builder_with`] strictly through canonical `impromptu_core::agent::wire` requests,
/// responses, and `agent.event` notifications (zero `impromptu_agents` dependency).
struct CodexRpcHarness {
    peer: RpcPeer,
    state: Arc<Mutex<RpcHarnessState>>,
    next_sid: AtomicU64,
    _server: tokio::task::JoinHandle<Result<(), String>>,
}

impl Drop for CodexRpcHarness {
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

impl CodexRpcHarness {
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
                Some(TEST_TIMEOUT),
                None,
            )
            .await
            .map_err(|e| e.message)?;
        serde_json::from_value(raw).map_err(|e| format!("decode {method}: {e}"))
    }

    async fn spawn(runtime: Arc<CodexRuntime>) -> Arc<Self> {
        let (hw, pr) = tokio::io::duplex(256 * 1024);
        let (pw, hr) = tokio::io::duplex(256 * 1024);
        let server = tokio::spawn(plugin_builder_with(runtime).serve_io(pr, pw));
        let state = Arc::new(Mutex::new(RpcHarnessState::default()));
        let mut reg = RpcRegistry::new();
        {
            let st = Arc::clone(&state);
            reg.register_notify(NOTIFY_AGENT_EVENT, move |env: AgentEventEnvelope| {
                let mut g = st.lock().unwrap();
                if env.runtime_id != CODEX_RUNTIME_ID {
                    g.notify_errors
                        .push(format!("unexpected runtime_id '{}'", env.runtime_id));
                }
                if env.origin != agent_origin(CODEX_RUNTIME_ID) {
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
                let is_disconnect_sentinel = env.turn_id.is_none()
                    && matches!(
                        &env.event,
                        AgentEvent::TurnCompleted {
                            stop_reason: Some(sr),
                            error: Some(err),
                            ..
                        } if sr == "disconnected" && err.code == TurnFailureCode::Disconnected
                    );
                if is_disconnect_sentinel {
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
                            .entry((sid.clone(), active_tid.clone()))
                            .or_insert(TestTurnOutcome {
                                turn_id: active_tid,
                                status: TurnCompletionStatus::Failed,
                                message: None,
                                stop_reason: Some("disconnected".into()),
                                error: err,
                                usage: None,
                                checkpoint: None,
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
                                TestPendingInteraction {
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
                            usage,
                            checkpoint,
                        } => {
                            let is_disconnected = error
                                .as_ref()
                                .is_some_and(|e| e.code == TurnFailureCode::Disconnected);
                            g.pending.retain(|_, p| p.session_id != sid);
                            if g.active_turn.get(&sid).is_some_and(|t| t == turn_id) {
                                g.active_turn.remove(&sid);
                            }
                            let seq = env.seq;
                            let ts_ms = env.ts_ms;
                            let mut recorded_ckpt = checkpoint.clone();
                            if let Some(sess) = g.sessions.get_mut(&sid) {
                                sess.status = if is_disconnected {
                                    SessionStatus::Disconnected
                                } else {
                                    SessionStatus::Ready
                                };
                                if *status == TurnCompletionStatus::Completed {
                                    sess.turn_count += 1;
                                    let turn_seq = sess.turn_count;
                                    let ckpt = recorded_ckpt.clone().unwrap_or_else(|| {
                                        SessionCheckpoint {
                                            checkpoint_id: format!("ckpt-{sid}-{turn_seq}"),
                                            session_id: sid.clone(),
                                            turn_seq,
                                            turn_id: turn_id.clone(),
                                            runtime_ref: None,
                                            workspace_ref: None,
                                            tape_seq: seq,
                                            created_at_ms: ts_ms,
                                            label: None,
                                        }
                                    });
                                    sess.checkpoints.push(ckpt.clone());
                                    recorded_ckpt = Some(ckpt);
                                }
                            }
                            g.completed_turns.insert(
                                (sid.clone(), turn_id.clone()),
                                TestTurnOutcome {
                                    turn_id: turn_id.clone(),
                                    status: *status,
                                    message: message.clone(),
                                    stop_reason: stop_reason.clone(),
                                    error: error.clone(),
                                    usage: usage.clone(),
                                    checkpoint: recorded_ckpt,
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
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, reg);
        let hello: HelloReply = serde_json::from_value(
            peer.call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    ..Default::default()
                })
                .unwrap(),
                Some(TEST_TIMEOUT),
                None,
            )
            .await
            .expect("plugin/hello"),
        )
        .expect("decode HelloReply");
        for spec in agent_runtime_method_specs() {
            assert!(
                hello.methods.iter().any(|m| m.method == spec.method),
                "codex missing canonical contract:agent_runtime@1 method {}",
                spec.method
            );
        }
        Arc::new(Self {
            peer,
            state,
            next_sid: AtomicU64::new(1),
            _server: server,
        })
    }

    fn set_profiles(&self, profiles: BTreeMap<String, TestProfileConfig>) {
        self.state.lock().unwrap().profiles = profiles;
    }

    async fn create_session(&self, req: TestCreateSession) -> Result<TestSessionState, String> {
        let sid = format!("rpc-sess-{}", self.next_sid.fetch_add(1, Ordering::Relaxed));
        let profile = self
            .state
            .lock()
            .unwrap()
            .profiles
            .get(&req.agent_id)
            .cloned()
            .unwrap_or_default();
        let mut runtime_config = match profile.runtime_config {
            Value::Object(m) => Value::Object(m),
            _ => json!({}),
        };
        if let Some(Value::Object(ov)) = req.runtime_config_override {
            if let Value::Object(ref mut base) = runtime_config {
                for (k, v) in ov {
                    base.insert(k, v);
                }
            }
        } else if let Some(other) = req.runtime_config_override {
            runtime_config = other;
        }
        let mut spec = bare_session_spec(&sid, &req.agent_id, req.cwd);
        spec.model = req.model_override;
        spec.effort = req.effort_override;
        spec.system_prompt_append = profile.system_prompt_append;
        spec.task_id = req.task_id;
        spec.mcp_mounts = req.mcp_mounts;
        spec.runtime_config = runtime_config;

        let handle: RuntimeSessionHandle = self.call(METHOD_RUNTIME_SESSION_OPEN, &spec).await?;
        let rec = TestSessionState {
            session_id: sid.clone(),
            runtime_session_id: Some(handle.runtime_session_id),
            status: SessionStatus::Ready,
            model: handle.resolved_model.or_else(|| spec.model.clone()),
            turn_count: 0,
            checkpoints: handle.initial_checkpoint.into_iter().collect(),
            parent_session_id: None,
            forked_from_turn: None,
            reverted_to_checkpoint: None,
            base_spec: spec,
        };
        self.state
            .lock()
            .unwrap()
            .sessions
            .insert(sid, rec.clone());
        Ok(rec)
    }

    async fn fork_session(
        &self,
        parent_sid: &str,
        at_turn: Option<u64>,
    ) -> Result<TestSessionState, String> {
        let (parent_rsid, parent_spec, parent_turns) = {
            let g = self.state.lock().unwrap();
            let p = g
                .sessions
                .get(parent_sid)
                .ok_or_else(|| format!("unknown session '{parent_sid}'"))?;
            (
                p.runtime_session_id
                    .clone()
                    .ok_or_else(|| "missing runtime_session_id".to_string())?,
                p.base_spec.clone(),
                p.turn_count,
            )
        };
        let sid = format!("rpc-sess-{}", self.next_sid.fetch_add(1, Ordering::Relaxed));
        let mut spec = parent_spec;
        spec.session_id = sid.clone();
        spec.open_mode = SessionOpenMode::Fork {
            parent_session_id: Some(parent_sid.to_string()),
            runtime_session_id: parent_rsid,
            at_turn,
        };
        let handle: RuntimeSessionHandle = self.call(METHOD_RUNTIME_SESSION_OPEN, &spec).await?;
        let rec = TestSessionState {
            session_id: sid.clone(),
            runtime_session_id: Some(handle.runtime_session_id),
            status: SessionStatus::Ready,
            model: handle.resolved_model.or_else(|| spec.model.clone()),
            turn_count: at_turn.unwrap_or(parent_turns),
            checkpoints: handle.initial_checkpoint.into_iter().collect(),
            parent_session_id: Some(parent_sid.to_string()),
            forked_from_turn: at_turn,
            reverted_to_checkpoint: None,
            base_spec: spec,
        };
        self.state
            .lock()
            .unwrap()
            .sessions
            .insert(sid, rec.clone());
        Ok(rec)
    }

    async fn resume_session(&self, session_id: &str) -> Result<TestSessionState, String> {
        let mut spec = {
            let g = self.state.lock().unwrap();
            let s = g
                .sessions
                .get(session_id)
                .ok_or_else(|| format!("unknown session '{session_id}'"))?;
            let rsid = s
                .runtime_session_id
                .clone()
                .ok_or_else(|| "missing runtime_session_id".to_string())?;
            let mut sp = s.base_spec.clone();
            sp.open_mode = SessionOpenMode::Resume {
                runtime_session_id: rsid,
            };
            sp
        };
        spec.session_id = session_id.to_string();
        {
            let mut g = self.state.lock().unwrap();
            g.last_seq.remove(session_id);
        }
        let handle: RuntimeSessionHandle = self.call(METHOD_RUNTIME_SESSION_OPEN, &spec).await?;
        let mut g = self.state.lock().unwrap();
        let sess = g.sessions.get_mut(session_id).unwrap();
        sess.runtime_session_id = Some(handle.runtime_session_id);
        sess.status = SessionStatus::Ready;
        if let Some(m) = handle.resolved_model {
            sess.model = Some(m);
        }
        Ok(sess.clone())
    }

    async fn revert_session(
        &self,
        session_id: &str,
        checkpoint_id: &str,
    ) -> Result<TestSessionState, String> {
        let (rsid, ckpt) = {
            let g = self.state.lock().unwrap();
            let s = g
                .sessions
                .get(session_id)
                .ok_or_else(|| format!("unknown session '{session_id}'"))?;
            let rsid = s
                .runtime_session_id
                .clone()
                .ok_or_else(|| "missing runtime_session_id".to_string())?;
            let ckpt = s
                .checkpoints
                .iter()
                .find(|c| c.checkpoint_id == checkpoint_id)
                .cloned()
                .ok_or_else(|| format!("unknown checkpoint '{checkpoint_id}'"))?;
            (rsid, ckpt)
        };
        let applied: SessionCheckpoint = self
            .call(
                METHOD_RUNTIME_SESSION_REVERT,
                &RuntimeSessionCall {
                    runtime_session_id: rsid,
                    payload: ckpt,
                },
            )
            .await?;
        let mut g = self.state.lock().unwrap();
        let sess = g.sessions.get_mut(session_id).unwrap();
        sess.turn_count = applied.turn_seq;
        sess.checkpoints.retain(|c| c.turn_seq <= applied.turn_seq);
        sess.reverted_to_checkpoint = Some(applied.checkpoint_id);
        Ok(sess.clone())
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

    async fn start_turn(&self, session_id: &str, input: TurnInput) -> Result<TestTurnWaiter, String> {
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
                Ok(TestTurnWaiter {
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

    async fn steer_turn(&self, session_id: &str, input: SteerInput) -> Result<(), String> {
        let rsid = self.rsid_of(session_id)?;
        let ack: AckResult = self
            .call(
                METHOD_RUNTIME_TURN_STEER,
                &RuntimeSessionCall {
                    runtime_session_id: rsid,
                    payload: input,
                },
            )
            .await?;
        assert!(ack.ok);
        Ok(())
    }

    async fn cancel_turn(&self, session_id: &str, reason: CancelReason) -> Result<(), String> {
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
        Ok(())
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
        let mut g = self.state.lock().unwrap();
        g.pending.remove(interaction_id);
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

    fn rsid_of(&self, session_id: &str) -> Result<String, String> {
        self.state
            .lock()
            .unwrap()
            .sessions
            .get(session_id)
            .and_then(|s| s.runtime_session_id.clone())
            .ok_or_else(|| format!("session '{session_id}' has no runtime_session_id"))
    }

    fn get_session(&self, session_id: &str) -> Option<TestSessionState> {
        self.state.lock().unwrap().sessions.get(session_id).cloned()
    }

    fn list_sessions(&self) -> Vec<TestSessionState> {
        self.state
            .lock()
            .unwrap()
            .sessions
            .values()
            .cloned()
            .collect()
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

    fn list_pending(&self) -> Vec<TestPendingInteraction> {
        self.state
            .lock()
            .unwrap()
            .pending
            .values()
            .cloned()
            .collect()
    }
}

async fn new_rpc_harness_with_codex(
    cfg: CodexRuntimeConfig,
    creds: CodexCredentials,
    runtime_root: &Path,
) -> (Arc<CodexRpcHarness>, Arc<CodexRuntime>) {
    let runtime = Arc::new(
        CodexRuntime::with_credentials(cfg, creds, Some(runtime_root.to_path_buf()))
            .expect("init CodexRuntime"),
    );
    let rpc = CodexRpcHarness::spawn(Arc::clone(&runtime)).await;
    (rpc, runtime)
}

fn bare_session_spec(session_id: &str, agent_id: &str, cwd: String) -> AgentSessionSpec {
    AgentSessionSpec {
        session_id: session_id.into(),
        agent_id: agent_id.into(),
        runtime_id: CODEX_RUNTIME_ID.into(),
        open_mode: SessionOpenMode::Create,
        cwd,
        model: None,
        effort: None,
        account_id: None,
        system_prompt_append: None,
        isolation: SessionIsolation::Shared,
        mcp_mounts: vec![],
        subscribed_hooks: vec![],
        task_id: None,
        thread_id: None,
        mcp_capabilities: vec![],
        tool_policy: Default::default(),
        max_stop_continuations: 4,
        spawn_depth: 0,
        runtime_config: json!({}),
        bridges: None,
    }
}

fn turn_input(turn_id: &str, prompt: &str) -> TurnInput {
    TurnInput {
        turn_id: turn_id.into(),
        prompt: prompt.into(),
        attachments: vec![],
        model_override: None,
        effort_override: None,
    }
}

async fn wait_for_session<F>(
    coord: &CodexRpcHarness,
    session_id: &str,
    pred: F,
) -> TestSessionState
where
    F: Fn(&TestSessionState) -> bool,
{
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        let rec = coord.get_session(session_id).expect("session exists");
        if pred(&rec) {
            return rec;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session '{session_id}'; current={rec:#?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_pending(
    coord: &CodexRpcHarness,
    min_count: usize,
) -> Vec<TestPendingInteraction> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        let pending = coord.list_pending();
        if pending.len() >= min_count {
            return pending;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {min_count} pending interactions (got {})",
            pending.len()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn is_live_non_zombie_process(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(close_paren) = stat.rfind(')') else {
        return false;
    };
    let state = stat[close_paren + 1..]
        .split_whitespace()
        .next()
        .unwrap_or("");
    state != "Z" && state != "X"
}

fn is_process_entry_present(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn find_impromptu_codex_bin() -> Option<PathBuf> {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-codex") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(candidate) = exe
            .parent()
            .and_then(Path::parent)
            .map(|d| d.join("impromptu-codex"))
        {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(p) = std::env::var_os("IMPROMPTU_CODEX_BIN") {
        let pb = PathBuf::from(&p);
        if pb.is_file() {
            return Some(pb);
        }
        if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
            let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
            let pb = PathBuf::from(srcdir).join(ws).join(&p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }
    None
}

// =========================================================================
// 1. Manifest, [setup], 1:1 config_schema, boundary, and fail-closed config
// =========================================================================

#[test]
fn manifest_setup_config_schema_and_fail_closed_validation() {
    let manifest: PluginManifest =
        toml::from_str(CODEX_PLUGIN_TOML).expect("plugin.toml parses as PluginManifest");
    assert_eq!(manifest.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(manifest.rpc_version, Some(CORE_PLUGIN_RPC_VERSION));
    assert_eq!(manifest.default_enabled, Some(false));
    assert_eq!(
        manifest.contracts.get(AGENT_RUNTIME_CONTRACT).copied(),
        Some(AGENT_RUNTIME_CONTRACT_VERSION)
    );
    assert_eq!(manifest.groups.len(), 1);
    assert_eq!(manifest.groups[0].name, PLUGIN_NAME);
    assert_eq!(manifest.groups[0].default_enabled, Some(false));

    // Verify 1:1 property and default parity between plugin.toml [config_schema] and Rust schema.
    let raw_toml: Value = toml::from_str(CODEX_PLUGIN_TOML).expect("parse raw plugin.toml");
    let toml_schema = raw_toml
        .get("config_schema")
        .expect("plugin.toml [config_schema]");
    assert_eq!(toml_schema["additionalProperties"], json!(false));
    assert_eq!(toml_schema["x-section"], json!("plugins.codex"));
    let toml_props = toml_schema["properties"].as_object().unwrap();
    let rust_schema = codex_config_schema();
    assert_eq!(rust_schema["additionalProperties"], json!(false));
    let rust_props = rust_schema["properties"].as_object().unwrap();
    let toml_keys: Vec<&String> = toml_props.keys().collect();
    let rust_keys: Vec<&String> = rust_props.keys().collect();
    assert_eq!(
        toml_keys, rust_keys,
        "plugin.toml vs Rust schema keys drift"
    );

    let default_cfg = CodexRuntimeConfig::default();
    assert_eq!(default_cfg.model, DEFAULT_CODEX_MODEL);
    let default_json = default_cfg.to_default_json();
    for (key, prop) in toml_props {
        if let Some(def) = prop.get("default") {
            assert_eq!(
                default_json.get(key),
                Some(def),
                "default mismatch on plugins.codex.{key}"
            );
        }
    }

    // Validate live core manifest + [setup] parser (plugin_spec_from_manifest_toml + validate_manifest_setup).
    let live_spec = impromptu_core::plugin::plugin_spec_from_manifest_toml(
        PLUGIN_NAME,
        CODEX_PLUGIN_TOML,
        PathBuf::from("packages/codex"),
        &impromptu_core::plugin::PluginPolicyConfig::default(),
    )
    .expect("live core plugin_spec_from_manifest_toml + validate_manifest_setup");
    let live_setup = live_spec
        .setup
        .as_ref()
        .expect("live PluginSpec carries validated ManifestSetup");
    assert_eq!(live_setup.requires_binaries.len(), 1);
    assert_eq!(live_setup.requires_binaries[0].effective_binary(), "codex");
    assert_eq!(
        live_setup.requires_binaries[0].config_key.as_deref(),
        Some("binary_path")
    );
    let live_auth = live_setup.auth.as_ref().expect("live [setup.auth]");
    assert_eq!(live_auth.probe_cmd, vec!["codex", "login", "status"]);
    assert_eq!(live_auth.login_cmd, vec!["codex", "login"]);
    assert_eq!(
        live_auth.device_login_cmd,
        vec!["codex", "login", "--device-auth"]
    );
    assert_eq!(live_auth.logout_cmd, vec!["codex", "logout"]);
    assert_eq!(live_auth.satisfies_secrets, vec!["OPENAI_API_KEY"]);
    assert_eq!(live_setup.secrets.len(), 1);
    assert_eq!(live_setup.secrets[0].key, "OPENAI_API_KEY");
    assert_eq!(live_setup.secrets[0].effective_env_var(), "OPENAI_API_KEY");
    assert!(live_setup.secrets[0].optional);
    assert_eq!(live_setup.last_verified.as_deref(), Some("2026-12-30"));
    assert_eq!(live_setup.secrets[0].shared_with, vec!["acp", "models"]);
    assert_eq!(live_setup.declared_env_vars(), vec!["OPENAI_API_KEY"]);

    // Verify raw TOML install/uninstall recipe parity across macOS, Linux, and Windows.
    let setup = raw_toml.get("setup").expect("plugin.toml [setup]");
    let bins = setup["requires_binaries"].as_array().unwrap();
    assert_eq!(bins.len(), 1);
    assert_eq!(bins[0]["binary"], json!("codex"));
    assert_eq!(bins[0]["config_key"], json!("binary_path"));
    assert_eq!(bins[0]["version_args"], json!(["--version"]));
    assert!(bins[0]["install"]["macos"].as_array().unwrap().len() >= 2);
    assert_eq!(bins[0]["install"]["linux"].as_array().unwrap().len(), 1);
    assert_eq!(bins[0]["install"]["windows"].as_array().unwrap().len(), 1);
    for os in ["macos", "linux", "windows"] {
        let inst_ids: Vec<&str> = bins[0]["install"][os]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        let uninst_ids: Vec<&str> = bins[0]["uninstall"][os]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            inst_ids, uninst_ids,
            "install/uninstall recipe parity for {os}"
        );
    }
    let auth = &setup["auth"];
    assert_eq!(auth["probe_cmd"], json!(["codex", "login", "status"]));
    assert_eq!(auth["probe_format"], json!("exit_code"));
    assert_eq!(auth["login_cmd"], json!(["codex", "login"]));
    assert_eq!(
        auth["device_login_cmd"],
        json!(["codex", "login", "--device-auth"])
    );
    assert_eq!(auth["logout_cmd"], json!(["codex", "logout"]));
    assert_eq!(auth["satisfies_secrets"], json!(["OPENAI_API_KEY"]));
    assert!(auth.get("probe_rpc").is_none());

    let secrets = setup["secrets"].as_array().unwrap();
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0]["key"], json!("OPENAI_API_KEY"));
    assert_eq!(secrets[0]["env_var"], json!("OPENAI_API_KEY"));
    assert_eq!(secrets[0]["optional"], json!(true));
    assert_eq!(secrets[0]["shared_with"], json!(["acp", "models"]));

    // Edge Case 5 (part 1): unknown fields, invalid approval_policy/sandbox_mode/effort/web_search,
    // secret-bearing extra_args, relative codex_home, or out-of-range timeouts fail loudly.
    for bad in [
        json!({ "approval_policy": "yolo" }),
        json!({ "sandbox_mode": "container-escape" }),
        json!({ "reasoning_effort": "ultra" }),
        json!({ "web_search": "always" }),
        json!({ "auth_mode": "global-write" }),
        json!({ "credential_mode": "subscription" }),
        json!({ "credential_mode": "oauth" }),
        json!({ "credential_mode": "cli_login", "auth_mode": "isolated" }),
        json!({ "unknown_key": true }),
        json!({ "model": "   " }),
        json!({ "binary_path": "codex\0bad" }),
        json!({ "codex_home": "relative/path" }),
        json!({ "request_timeout_ms": 10 }),
        json!({ "restart_backoff_ms": 500, "max_restart_backoff_ms": 100 }),
        json!({ "max_restart_attempts": 99 }),
        json!({ "extra_args": ["--api-key=sk-secret"] }),
        json!({ "extra_args": ["-c", "openai_api_key=sk-1234567890abcdefghijklmnop"] }),
    ] {
        assert!(
            CodexRuntimeConfig::from_json_value(&bad).is_err(),
            "expected config validation rejection for {bad}"
        );
    }

    // In-process Plugin facade registers cleanly with zero tools (peer agent, not L2 tool pack)
    // and strict L0+L1 dependency closure (`reqwest`-free, zero sibling L2/L3 deps).
    let mut ctx = Context::new();
    impromptu_core::Plugin::register(&Codex::default(), &mut ctx).expect("register Codex plugin");
    assert!(ContextToolExt::visible_tool_names(&ctx).is_none());
    assert!(ctx.extensions.get::<Arc<CodexRuntime>>().is_some());

    let cargo_toml = include_str!("../Cargo.toml");
    for forbidden in [
        "reqwest",
        "rusqlite",
        "hyper",
        "curl",
        "async-trait",
        "impromptu_agents",
        "impromptu_store",
        "impromptu_turn",
        "impromptu_models",
        "impromptu_swarm",
        "impromptu_ui",
    ] {
        assert!(
            !cargo_toml.contains(forbidden),
            "packages/codex/Cargo.toml must not depend on {forbidden}"
        );
    }
}

// =========================================================================
// 2. Full session lifecycle E2E: Create, streaming events, pooling, Fork,
//    Revert (thread/rollback), Resume, and contract:agent_runtime@1 parity
// =========================================================================

#[tokio::test]
async fn lifecycle_create_stream_pool_fork_revert_resume_e2e() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();
    let mock = MockCodexHarness::new(tmp.path(), json!({}));

    let (coord, runtime) = new_rpc_harness_with_codex(
        mock_runtime_config(&mock),
        CodexCredentials::default(),
        &tmp.path().join("rt"),
    )
    .await;

    let desc = runtime.descriptor();
    assert_eq!(desc.runtime_id, CODEX_RUNTIME_ID);
    assert_eq!(desc.provider_family, OPENAI_PROVIDER_FAMILY);
    assert!(desc.capabilities.resume);
    assert!(desc.capabilities.fork);
    assert!(desc.capabilities.revert);
    assert!(desc.capabilities.steer);
    assert!(desc.capabilities.cancel);
    assert!(desc.capabilities.mcp_attach);
    assert!(desc.capabilities.interactive_permissions);
    assert!(desc.capabilities.interactive_questions);
    assert!(desc.capabilities.interactive_elicitation);
    assert!(desc.capabilities.live_usage);
    assert!(desc.capabilities.live_quota);
    assert_eq!(desc.default_preset.agent_id, CODEX_RUNTIME_ID);

    // Non-interactive auth status check over pooled server (email is privacy-hashed to acct-<hex8>).
    let expected_alice = normalize_account_slug("alice@example.com");
    assert!(expected_alice.starts_with("acct-") && !expected_alice.contains("alice"));
    let auth = runtime.auth_status(None).await.expect("auth_status");
    assert!(auth.authenticated);
    assert_eq!(auth.mode, CodexAuthKind::Chatgpt);
    assert_eq!(auth.account_id.as_deref(), Some(expected_alice.as_str()));
    assert_eq!(auth.plan_tier.as_deref(), Some("pro"));
    assert_eq!(
        auth.bucket_keys,
        vec![
            format!("codex:sub:{expected_alice}:5h"),
            format!("codex:sub:{expected_alice}:7d"),
        ]
    );

    // Configure an agent profile with custom developer instructions and create session #1 with an
    // Impromptu MCP mount + runtime_config overrides.
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "codex".into(),
        TestProfileConfig {
            system_prompt_append: Some("Follow repo invariants.".into()),
            ..Default::default()
        },
    );
    coord.set_profiles(profiles);

    let mut req1 = TestCreateSession::new("codex", ws.to_string_lossy().into_owned());
    req1.model_override = Some("gpt-5.4".into());
    req1.effort_override = Some("xhigh".into());
    req1.task_id = Some("task-6700".into());
    req1.mcp_mounts = vec![McpMountSpec {
        name: "impromptu".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:8765/mcp".into(),
        },
        has_bearer_auth: false,
        capabilities: vec!["tasks".into(), "knowledge".into()],
    }];
    req1.runtime_config_override = Some(json!({
        "approval_policy": "on-request",
        "sandbox_mode": "workspace-write",
        "network_access": true,
        "web_search": "cached"
    }));
    let s1 = coord.create_session(req1).await.expect("create_session s1");
    let sid1 = s1.session_id.clone();
    assert_eq!(s1.runtime_session_id.as_deref(), Some("thr-1"));
    assert_eq!(s1.status, SessionStatus::Ready);
    assert_eq!(s1.model.as_deref(), Some("gpt-5.4"));

    let thread_start = mock
        .read_log()
        .into_iter()
        .find(|v| v["method"] == "thread/start")
        .expect("thread/start logged");
    assert_eq!(thread_start["params"]["model"], json!("gpt-5.4"));
    assert_eq!(
        thread_start["params"]["approvalPolicy"],
        json!("on-request")
    );
    assert_eq!(thread_start["params"]["sandbox"], json!("workspace-write"));
    assert_eq!(
        thread_start["params"]["developerInstructions"],
        json!("Follow repo invariants.")
    );
    assert_eq!(
        thread_start["params"]["config"]["model_reasoning_effort"],
        json!("xhigh")
    );
    assert_eq!(
        thread_start["params"]["config"]["web_search"],
        json!("cached")
    );
    assert_eq!(
        thread_start["params"]["config"]["mcp_servers"]["impromptu"]["url"],
        json!("http://127.0.0.1:8765/mcp")
    );

    // Run a rich streaming turn (thought, hook, command tool call, subagent update, unified diff,
    // deduplicated message deltas, rateLimits update, token usage, and checkpoint).
    let out1 = coord
        .start_turn(&sid1, turn_input("t-1", "RICH_TURN: verify repo"))
        .await
        .expect("start_turn t-1")
        .wait()
        .await
        .expect("wait t-1");
    assert_eq!(out1.status, TurnCompletionStatus::Completed);
    assert_eq!(out1.message.as_deref(), Some("All checks green."));

    let tape = coord.read_tape(&sid1);
    assert!(tape.iter().any(
        |e| matches!(&e.event, AgentEvent::ThoughtDelta { delta, .. } if delta.contains("Analyzing"))
    ));
    assert!(tape.iter().any(
        |e| matches!(&e.event, AgentEvent::HookFired { hook_name, .. } if hook_name == "preToolUse")
    ));
    assert!(tape.iter().any(
        |e| matches!(&e.event, AgentEvent::ToolCall { tool_name, .. } if tool_name == "command_execution")
    ));
    assert!(tape
        .iter()
        .any(|e| matches!(&e.event, AgentEvent::SubagentUpdated { .. })));
    assert!(tape.iter().any(|e| matches!(
        &e.event,
        AgentEvent::DiffUpdated { files, .. } if files.iter().any(|f| f.path == "src/lib.rs")
    )));
    let msg_concat: String = tape
        .iter()
        .filter_map(|e| match &e.event {
            AgentEvent::MessageDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(msg_concat, "All checks green.");

    // Verify `agent_runtime/usage_snapshot` reports the normalized turn usage and live rateLimits
    // quota snapshots (matching the streamed `TurnCompleted.usage` payload).
    assert!(out1.usage.is_some());
    let snap1 = coord.usage_snapshot(&sid1).await.expect("usage_snapshot");
    let events = snap1.events;
    assert_eq!(events.len(), 1);
    let ev = &events[0];
    assert_eq!(ev.target.runtime_id, CODEX_RUNTIME_ID);
    assert_eq!(ev.target.provider_family, OPENAI_PROVIDER_FAMILY);
    assert_eq!(
        ev.target.effective_bucket_key,
        format!("codex:sub:{expected_alice}:5h")
    );
    assert_eq!(
        ev.target.secondary_bucket_keys,
        vec![format!("codex:sub:{expected_alice}:7d")]
    );
    assert_eq!(ev.tokens.uncached_input_tokens, 400);
    assert_eq!(ev.tokens.cache_read_tokens, 800);
    assert_eq!(ev.tokens.output_tokens, 200);
    assert_eq!(ev.tokens.thinking_tokens, 150);
    assert_eq!(ev.tokens.computed_total_tokens(), 1550);
    assert!(!snap1.quota_snapshots.is_empty());

    // Multiplex session #2 on the SAME pooled `codex app-server` subprocess (still 1 spawn!).
    let s2 = coord
        .create_session(TestCreateSession::new(
            "codex",
            ws.to_string_lossy().into_owned(),
        ))
        .await
        .expect("create_session s2");
    assert_eq!(s2.runtime_session_id.as_deref(), Some("thr-2"));
    assert_eq!(
        runtime.total_server_spawns(),
        1,
        "compatible sessions must share one pooled codex app-server process"
    );

    // Run turn 2 on sid1, then Fork sid1 at turn 1 (`thread/fork` + `thread/rollback` trim), then
    // Revert sid1 back to turn 1 (`thread/rollback { numTurns: 1 }`).
    coord
        .start_turn(&sid1, turn_input("t-2", "second turn"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let s1_t2 = coord.get_session(&sid1).unwrap();
    assert_eq!(s1_t2.turn_count, 2);
    let ckpt_t1 = s1_t2
        .checkpoints
        .iter()
        .find(|c| c.turn_seq == 1)
        .unwrap()
        .checkpoint_id
        .clone();

    let forked = coord
        .fork_session(&sid1, Some(1))
        .await
        .expect("fork_session");
    assert!(forked
        .runtime_session_id
        .as_deref()
        .unwrap()
        .starts_with("thr-fork-"));
    assert_eq!(forked.parent_session_id.as_deref(), Some(sid1.as_str()));
    assert_eq!(forked.forked_from_turn, Some(1));

    let reverted = coord
        .revert_session(&sid1, &ckpt_t1)
        .await
        .expect("revert_session");
    assert_eq!(reverted.turn_count, 1);
    assert_eq!(
        reverted.reverted_to_checkpoint.as_deref(),
        Some(ckpt_t1.as_str())
    );

    let rollbacks: Vec<Value> = mock
        .read_log()
        .into_iter()
        .filter(|v| v["method"] == "thread/rollback")
        .collect();
    assert_eq!(rollbacks.len(), 2, "fork-at-1 trim + explicit revert");
    assert!(rollbacks
        .iter()
        .all(|r| r["params"]["numTurns"] == json!(1)));

    // Close sid1 and Resume its underlying Codex thread (`thr-1`) cleanly.
    coord.close_session(&sid1).await.expect("close s1");
    let resumed = coord
        .resume_session(&sid1)
        .await
        .expect("resume_session");
    assert_eq!(resumed.runtime_session_id.as_deref(), Some("thr-1"));
    assert_eq!(resumed.status, SessionStatus::Ready);

    let out_resumed = coord
        .start_turn(&sid1, turn_input("t-resumed", "after resume"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(out_resumed.status, TurnCompletionStatus::Completed);
    assert_eq!(out_resumed.message.as_deref(), Some("codex:after resume"));

    let pids = runtime.active_server_pids();
    assert_eq!(pids.len(), 1);
    runtime.shutdown().await;
    assert!(runtime.active_server_pids().is_empty());
    let deadline = Instant::now() + Duration::from_secs(2);
    while is_live_non_zombie_process(pids[0]) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!is_live_non_zombie_process(pids[0]));
}

// =========================================================================
// 3. Edge Case 1: Concurrent mid-turn `turn/steer` and `turn/interrupt`
//    with exact `expectedTurnId` correlation & zero deadlock
// =========================================================================

#[tokio::test]
async fn edge_case_1_mid_turn_steer_and_concurrent_interrupt_correlation() {
    let tmp = TempDir::new().unwrap();
    let mock = MockCodexHarness::new(tmp.path(), json!({}));
    let (coord, runtime) = new_rpc_harness_with_codex(
        mock_runtime_config(&mock),
        CodexCredentials::default(),
        &tmp.path().join("rt"),
    )
    .await;

    let sess = coord
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    let sid = sess.session_id;

    // Part A: Mid-turn `turn/steer` injects guidance + completes cleanly with streamed steer text.
    let h_a = coord
        .start_turn(&sid, turn_input("turn-a", "HOLD: initial plan"))
        .await
        .unwrap();

    coord
        .steer_turn(
            &sid,
            SteerInput {
                turn_id: "turn-a".into(),
                prompt: "focus on tests".into(),
            },
        )
        .await
        .expect("steer 1");

    assert!(coord
        .steer_turn(
            &sid,
            SteerInput {
                turn_id: "wrong-turn-id".into(),
                prompt: "ignored".into(),
            },
        )
        .await
        .is_err());

    coord
        .steer_turn(
            &sid,
            SteerInput {
                turn_id: "turn-a".into(),
                prompt: "wrap up [finish]".into(),
            },
        )
        .await
        .expect("steer 2 finish");

    let out_a = h_a.wait().await.expect("wait turn-a");
    assert_eq!(out_a.status, TurnCompletionStatus::Completed);
    let text = out_a.message.unwrap();
    assert!(text.contains("working on HOLD: initial plan"));
    assert!(text.contains("[steered:focus on tests]"));
    assert!(text.contains("[steered:wrap up [finish]]"));

    // Part B: Fire `turn/steer` and `turn/interrupt` concurrently on an active streaming turn.
    let h_b = coord
        .start_turn(
            &sid,
            turn_input("turn-b", "HOLD: concurrent steer and cancel"),
        )
        .await
        .unwrap();

    let (c1, c2, sid1, sid2) = (
        Arc::clone(&coord),
        Arc::clone(&coord),
        sid.clone(),
        sid.clone(),
    );
    let (steer_res, cancel_res) = tokio::join!(
        async move {
            c1.steer_turn(
                &sid1,
                SteerInput {
                    turn_id: "turn-b".into(),
                    prompt: "concurrent guidance".into(),
                },
            )
            .await
        },
        async move {
            tokio::task::yield_now().await;
            c2.cancel_turn(&sid2, CancelReason::UserRequested).await
        }
    );
    cancel_res.expect("concurrent cancel_turn");
    if let Err(e) = steer_res {
        assert!(
            e.contains("expectedTurnId")
                || e.contains("no active turn")
                || e.contains("not running"),
            "unexpected steer error: {e}"
        );
    }

    let out_b = h_b.wait().await.expect("wait turn-b");
    assert_eq!(out_b.status, TurnCompletionStatus::Interrupted);

    let ids: Vec<i64> = mock
        .read_log()
        .into_iter()
        .filter_map(|v| v.get("id").and_then(Value::as_i64))
        .collect();
    for pair in ids.windows(2) {
        assert!(
            pair[0] < pair[1],
            "non-monotonic JSON-RPC IDs: {} >= {}",
            pair[0],
            pair[1]
        );
    }

    runtime.shutdown().await;
}

// =========================================================================
// 4. Edge Case 2: Pooled `app-server` SIGKILL crash mid-turn, immediate
//    fail-closed unwinding, PGID grandchild reap, and backoff + Resume
// =========================================================================

#[tokio::test]
async fn edge_case_2_pooled_app_server_sigkill_crash_reap_and_resume() {
    let tmp = TempDir::new().unwrap();
    let mock = MockCodexHarness::new(tmp.path(), json!({ "spawn_grandchild": true }));
    let (coord, runtime) = new_rpc_harness_with_codex(
        mock_runtime_config(&mock),
        CodexCredentials::default(),
        &tmp.path().join("rt"),
    )
    .await;

    let s1 = coord
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    let s2 = coord
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(runtime.total_server_spawns(), 1);

    coord
        .start_turn(
            &s1.session_id,
            turn_input("t-ok", "checkpoint before crash"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();

    let h_blocked = coord
        .start_turn(
            &s1.session_id,
            turn_input("t-blocked", "APPROVE_CMD: rm -rf ./build"),
        )
        .await
        .unwrap();
    let h_hold = coord
        .start_turn(&s2.session_id, turn_input("t-hold", "HOLD: sibling turn"))
        .await
        .unwrap();

    let pending = wait_for_pending(&coord, 1).await;
    assert_eq!(pending.len(), 1);

    let spawns = mock.read_spawns();
    assert_eq!(spawns.len(), 1);
    let server_pid = runtime.active_server_pids()[0];
    let grandchild_pid = spawns[0]["grandchild_pid"].as_u64().map(|p| p as u32);

    kill(Pid::from_raw(server_pid as i32), Signal::SIGKILL).expect("SIGKILL fake-codex");

    let o1 = tokio::time::timeout(TEST_TIMEOUT, h_blocked.wait())
        .await
        .expect("blocked turn unblocked")
        .expect("blocked outcome");
    let o2 = tokio::time::timeout(TEST_TIMEOUT, h_hold.wait())
        .await
        .expect("held turn unblocked")
        .expect("held outcome");
    assert_eq!(o1.status, TurnCompletionStatus::Failed);
    assert_eq!(o1.error.unwrap().code, TurnFailureCode::Disconnected);
    assert_eq!(o2.status, TurnCompletionStatus::Failed);
    assert_eq!(o2.error.unwrap().code, TurnFailureCode::Disconnected);

    wait_for_session(&coord, &s1.session_id, |r| {
        r.status == SessionStatus::Disconnected
    })
    .await;
    wait_for_session(&coord, &s2.session_id, |r| {
        r.status == SessionStatus::Disconnected
    })
    .await;
    assert!(coord.list_pending().is_empty());

    let reap_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let leader_gone = !is_process_entry_present(server_pid);
        let gc_gone = grandchild_pid.is_none_or(|p| !is_live_non_zombie_process(p));
        if leader_gone && gc_gone {
            break;
        }
        assert!(
            Instant::now() < reap_deadline,
            "leader ({server_pid}, exists={}) or grandchild ({grandchild_pid:?}) not reaped",
            !leader_gone
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(runtime.active_server_pids().is_empty());

    // Subsequent `Resume` applies exponential backoff, respawns a clean `codex app-server`,
    // re-attaches via `thread/resume { threadId: "thr-1" }`, and completes a new turn.
    let resumed = coord
        .resume_session(&s1.session_id)
        .await
        .expect("resume after SIGKILL crash");
    assert_eq!(resumed.status, SessionStatus::Ready);
    assert_eq!(resumed.runtime_session_id.as_deref(), Some("thr-1"));
    assert_eq!(runtime.total_server_spawns(), 2);
    assert_ne!(runtime.active_server_pids()[0], server_pid);

    let out_rec = coord
        .start_turn(&s1.session_id, turn_input("t-recovered", "recovered"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(out_rec.status, TurnCompletionStatus::Completed);
    assert_eq!(out_rec.message.as_deref(), Some("codex:recovered"));
    runtime.shutdown().await;

    // Also verify `max_restart_attempts = 0` fails closed on respawn after a crash.
    let mock_nr = MockCodexHarness::new(&tmp.path().join("norestart"), json!({}));
    let mut cfg_nr = mock_runtime_config(&mock_nr);
    cfg_nr.max_restart_attempts = 0;
    let (coord_nr, rt_nr) =
        new_rpc_harness_with_codex(cfg_nr, CodexCredentials::default(), &tmp.path().join("rt2"))
            .await;
    let s_nr = coord_nr
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    kill(
        Pid::from_raw(rt_nr.active_server_pids()[0] as i32),
        Signal::SIGKILL,
    )
    .unwrap();
    wait_for_session(&coord_nr, &s_nr.session_id, |r| {
        r.status == SessionStatus::Disconnected
    })
    .await;
    let err = coord_nr
        .resume_session(&s_nr.session_id)
        .await
        .expect_err("max_restart_attempts=0 must block respawn");
    assert!(
        err.contains("max_restart_attempts"),
        "unexpected err: {err}"
    );
    rt_nr.shutdown().await;
}

// =========================================================================
// 5. Edge Case 3: Zero mutation of user `~/.codex/config.toml`, scrubbed
//    child env, scoped secret injection, and end-to-end secret redaction
// =========================================================================

#[tokio::test]
async fn edge_case_3_zero_codex_config_mutation_and_secret_hygiene() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    let user_codex_dir = fake_home.join(".codex");
    fs::create_dir_all(&user_codex_dir).unwrap();
    let user_config_toml = user_codex_dir.join("config.toml");
    let original_bytes = b"# user-owned codex config\nmodel = \"o3\"\n[mcp_servers.personal]\nurl = \"http://127.0.0.1:9999/mcp\"\n";
    fs::write(&user_config_toml, original_bytes).unwrap();
    fs::write(
        user_codex_dir.join("auth.json"),
        b"{\"auth_mode\":\"chatgpt\"}",
    )
    .unwrap();
    let before_sha = sha256_bytes(original_bytes);
    let before_mtime = fs::metadata(&user_config_toml).unwrap().modified().unwrap();

    let rt_root = tmp.path().join("rt-homes");
    let base_cfg = CodexRuntimeConfig {
        codex_home: Some(user_codex_dir.to_string_lossy().into_owned()),
        ..CodexRuntimeConfig::default()
    };
    let inh = prepare_codex_home_env(
        &CodexRuntimeConfig {
            auth_mode: CodexAuthMode::Inherit,
            ..base_cfg.clone()
        },
        SessionIsolation::Shared,
        None,
        &rt_root,
    )
    .unwrap();
    assert!(inh.codex_home.is_none());
    assert!(inh.codex_sqlite_home.is_none());

    let ov = prepare_codex_home_env(
        &CodexRuntimeConfig {
            auth_mode: CodexAuthMode::Overlay,
            ..base_cfg.clone()
        },
        SessionIsolation::Worktree,
        Some("work-acct"),
        &rt_root,
    )
    .unwrap();
    // Path-traversal or non-slug account_ids fail closed.
    assert!(prepare_codex_home_env(
        &CodexRuntimeConfig {
            auth_mode: CodexAuthMode::Overlay,
            ..base_cfg.clone()
        },
        SessionIsolation::Worktree,
        Some("../escape"),
        &rt_root,
    )
    .is_err());
    assert_ne!(ov.codex_home.as_deref(), Some(user_codex_dir.as_path()));
    assert_eq!(
        ov.codex_sqlite_home.as_deref(),
        Some(user_codex_dir.as_path())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(ov.codex_home.as_ref().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    let iso = prepare_codex_home_env(
        &CodexRuntimeConfig {
            auth_mode: CodexAuthMode::Isolated,
            ..base_cfg
        },
        SessionIsolation::Sandbox,
        Some("sandbox-slot"),
        &rt_root,
    )
    .unwrap();
    assert!(iso.codex_home.is_some());
    assert_ne!(iso.codex_home.as_deref(), Some(user_codex_dir.as_path()));
    assert_eq!(iso.codex_sqlite_home, iso.codex_home);

    let mounts = vec![
        McpMountSpec {
            name: "impromptu_store".into(),
            transport: McpMountTransport::StreamableHttp {
                url: "http://127.0.0.1:7777/mcp".into(),
            },
            has_bearer_auth: true,
            capabilities: vec!["tasks".into(), "knowledge".into()],
        },
        McpMountSpec {
            name: "local-helper".into(),
            transport: McpMountTransport::Stdio {
                command: "/usr/local/bin/helper-mcp".into(),
                args: vec!["--stdio".into()],
            },
            has_bearer_auth: false,
            capabilities: vec![],
        },
    ];
    let cli_flags = build_mcp_cli_overrides(&mounts).unwrap();
    assert!(cli_flags
        .iter()
        .any(|f| f.contains("mcp_servers.impromptu_store.url=\"http://127.0.0.1:7777/mcp\"")));
    assert!(cli_flags.iter().any(|f| {
        f.contains(
            "mcp_servers.impromptu_store.bearer_token_env_var=\"IMPROMPTU_MCP_BEARER_TOKEN\"",
        )
    }));
    assert!(cli_flags
        .iter()
        .any(|f| f.contains("mcp_servers.local-helper.command=\"/usr/local/bin/helper-mcp\"")));
    assert!(build_mcp_cli_overrides(&[McpMountSpec {
        name: "bad.name".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:7777/mcp".into(),
        },
        has_bearer_auth: false,
        capabilities: vec![],
    }])
    .is_err());

    let raw_api_key_buf = format!("{}-CodexSyntheticFixtureKey9876543210ABCDEF", "sk-proj");
    let raw_api_key = raw_api_key_buf.as_str();
    let raw_mcp_token = "imp-mcp-bearer-ultra-secret-token-4242";
    let host_salt = b"test-host-salt-codex-6700";
    let creds =
        CodexCredentials::with_openai_api_key(host_salt, raw_api_key, Some("org-main".into()))
            .unwrap()
            .with_mcp_bearer_token(raw_mcp_token);
    assert!(!format!("{creds:?}").contains(raw_api_key));
    assert!(!format!("{creds:?}").contains(raw_mcp_token));

    let mock = MockCodexHarness::new(
        tmp.path(),
        json!({
            "account": { "account": { "type": "apiKey" }, "requiresOpenaiAuth": true },
            "echo_suffix": format!("leak1={raw_api_key} leak2={raw_mcp_token}"),
            "billed_usd": 0.042,
        }),
    );
    let mut cfg = mock_runtime_config(&mock);
    cfg.auth_mode = CodexAuthMode::Overlay;
    cfg.codex_home = Some(user_codex_dir.to_string_lossy().into_owned());

    let (coord, runtime) = new_rpc_harness_with_codex(cfg, creds, &rt_root).await;
    let mut req = TestCreateSession::new("codex", tmp.path().to_string_lossy().into_owned());
    req.mcp_mounts = mounts;
    let sess = coord.create_session(req).await.unwrap();

    let out = coord
        .start_turn(&sess.session_id, turn_input("t-sec", "audit secrets"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(out.status, TurnCompletionStatus::Completed);

    // 1. User `.codex/config.toml` is byte-for-byte identical (SHA-256 + mtime).
    let after_bytes = fs::read(&user_config_toml).unwrap();
    assert_eq!(sha256_bytes(&after_bytes), before_sha);
    assert_eq!(
        fs::metadata(&user_config_toml).unwrap().modified().unwrap(),
        before_mtime
    );
    let entries: Vec<String> = fs::read_dir(&user_codex_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "unexpected files in user ~/.codex: {entries:?}"
    );

    // 2. Child received OPENAI_API_KEY + IMPROMPTU_MCP_BEARER_TOKEN in env, NEVER in argv, and
    //    ambient secrets are scrubbed.
    let spawns = mock.read_spawns();
    assert_eq!(spawns.len(), 1);
    let argv = spawns[0]["argv"].as_str().unwrap();
    assert_eq!(argv, "app-server");
    assert!(!argv.contains(raw_api_key));
    assert!(!argv.contains(raw_mcp_token));
    assert_eq!(spawns[0]["env"]["OPENAI_API_KEY"], json!("<present>"));
    assert_eq!(
        spawns[0]["env"]["IMPROMPTU_MCP_BEARER_TOKEN"],
        json!("<present>")
    );
    assert!(spawns[0]["env"].get("ANTHROPIC_API_KEY").is_none());
    assert!(spawns[0]["env"].get("GITHUB_TOKEN").is_none());
    assert!(spawns[0]["env"].get("AWS_SECRET_ACCESS_KEY").is_none());

    // 3. Zero raw secret occurrence across Descriptor, session records, Tape events, or usage!
    let desc_dump = serde_json::to_string(runtime.descriptor()).unwrap();
    let sess_dump = serde_json::to_string(&coord.list_sessions()).unwrap();
    let tape_dump = serde_json::to_string(&coord.read_tape(&sess.session_id)).unwrap();
    let sec_snap = coord.usage_snapshot(&sess.session_id).await.unwrap();
    let usage_dump = serde_json::to_string(&sec_snap).unwrap();
    let out_dump = serde_json::to_string(&out).unwrap();
    for (label, dump) in [
        ("descriptor", &desc_dump),
        ("agent_session", &sess_dump),
        ("agent_tape", &tape_dump),
        ("agent_usage", &usage_dump),
        ("turn_outcome", &out_dump),
    ] {
        assert!(!dump.contains(raw_api_key), "{label} leaked OPENAI_API_KEY");
        assert!(
            !dump.contains(raw_mcp_token),
            "{label} leaked MCP bearer token"
        );
    }
    assert!(out_dump.contains("[REDACTED]"));

    // 4. Shared OPENAI_API_KEY produces the EXACT same canonical bucket key as native `imp`!
    let expected_fp8 = derive_openai_key_fp8(host_salt, raw_api_key).unwrap();
    assert_eq!(expected_fp8, expected_key_fp8(host_salt, raw_api_key));
    let native_imp_bucket = canonical_quota_bucket_key(
        OPENAI_PROVIDER_FAMILY,
        "api_key",
        &format!("{expected_fp8}:org-main"),
    );
    let events = sec_snap.events;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].target.effective_bucket_key, native_imp_bucket);
    assert_eq!(
        events[0].target.effective_bucket_key,
        format!("openai:api_key:{expected_fp8}:org-main")
    );
    assert_eq!(events[0].cost.billed_usd, Some(0.042));

    // 5. Boot failure stderr echoing a secret is also scrubbed before surfacing to caller.
    let mock_fail = MockCodexHarness::new(
        &tmp.path().join("fail-boot"),
        json!({ "fail_on_boot": format!("auth failed for {raw_api_key} and {raw_mcp_token}") }),
    );
    let rt_fail = CodexRuntime::with_credentials(
        mock_runtime_config(&mock_fail),
        CodexCredentials::with_openai_api_key(host_salt, raw_api_key, None)
            .unwrap()
            .with_mcp_bearer_token(raw_mcp_token),
        Some(tmp.path().join("rt-fail")),
    )
    .unwrap();
    let err = rt_fail
        .open_session(
            bare_session_spec(
                "s-fail",
                "codex-fail",
                tmp.path().to_string_lossy().into_owned(),
            ),
            CodexEventSink::new(
                Arc::new(|_, _| Box::pin(async { Ok(()) })),
                Arc::new(|_| Box::pin(async {})),
            ),
        )
        .await
        .expect_err("fail_on_boot must error");
    assert!(!err.contains(raw_api_key), "boot error leaked key: {err}");
    assert!(
        !err.contains(raw_mcp_token),
        "boot error leaked token: {err}"
    );

    runtime.shutdown().await;
    rt_fail.shutdown().await;
}

// =========================================================================
// 6. Edge Case 4: Usage normalization, 272K long-context cliff, multi-bucket
//    `account/rateLimits` mapping, shared API key vs multi-account OAuth
//    isolation, rate-limit error mapping, and dedup keys
// =========================================================================

#[tokio::test]
async fn edge_case_4_usage_normalization_rate_limits_and_bucket_isolation() {
    let cliff_payload = json!({
        "threadId": "thr-99",
        "turnId": "ct-99",
        "tokenUsage": {
            "last": {
                "inputTokens": 300_000,
                "cachedInputTokens": 200_000,
                "outputTokens": 5_000,
                "reasoningOutputTokens": 3_200,
                "totalTokens": 305_000
            },
            "total": {
                "inputTokens": 600_000,
                "cachedInputTokens": 400_000,
                "outputTokens": 10_000,
                "reasoningOutputTokens": 6_000,
                "totalTokens": 610_000
            },
            "modelContextWindow": 1_000_000
        }
    });
    let parsed = parse_codex_token_usage(&cliff_payload).expect("parse tokenUsage");
    assert_eq!(
        parsed.context_tier,
        UsageContextTier::LongContext
    );
    assert!(parsed.tokens.input_tokens() > CODEX_LONG_CONTEXT_CLIFF_TOKENS);
    assert_eq!(parsed.tokens.uncached_input_tokens, 100_000);
    assert_eq!(parsed.tokens.cache_read_tokens, 200_000);
    assert_eq!(parsed.tokens.output_tokens, 1_800);
    assert_eq!(parsed.tokens.thinking_tokens, 3_200);
    assert_eq!(parsed.tokens.computed_total_tokens(), 305_000);

    let salt = b"unit-salt-6700";
    let shared_key = format!("{}-SharedFixtureKey1234567890", "sk-proj");
    let fp = derive_openai_key_fp8(salt, &shared_key).unwrap();
    assert_eq!(fp.len(), 8);
    let api_cred = resolve_codex_credential(&CredentialResolveInput {
        api_key_fp8: Some(&fp),
        api_key_scope: Some("workspace_a"),
        ..Default::default()
    })
    .unwrap();
    let (api_primary, api_sec) = codex_effective_bucket_keys(&api_cred).unwrap();
    assert_eq!(api_primary, format!("openai:api_key:{fp}:workspace_a"));
    assert!(api_sec.is_empty());
    assert_eq!(
        api_primary,
        canonical_quota_bucket_key(
            OPENAI_PROVIDER_FAMILY,
            "api_key",
            &format!("{fp}:workspace_a"),
        )
    );

    let alice = parse_codex_account(&json!({
        "account": { "type": "chatgpt", "email": "Alice@Example.com", "planType": "plus" }
    }));
    let bob = parse_codex_account(&json!({
        "account": { "type": "chatgpt", "email": "Bob@Example.com", "planType": "pro" }
    }));
    let alice_cred = resolve_codex_credential(&CredentialResolveInput {
        account: Some(&alice),
        windows: &["5h".into(), "7d".into()],
        ..Default::default()
    })
    .unwrap();
    let bob_cred = resolve_codex_credential(&CredentialResolveInput {
        account: Some(&bob),
        windows: &["5h".into(), "7d".into()],
        ..Default::default()
    })
    .unwrap();
    let alice_slug = normalize_account_slug("alice@example.com");
    let bob_slug = normalize_account_slug("bob@example.com");
    assert_ne!(alice_slug, bob_slug);
    assert!(!alice_slug.contains("alice") && !bob_slug.contains("bob"));
    let (alice_pk, alice_sk) = codex_effective_bucket_keys(&alice_cred).unwrap();
    let (bob_pk, bob_sk) = codex_effective_bucket_keys(&bob_cred).unwrap();
    assert_eq!(alice_pk, format!("codex:sub:{alice_slug}:5h"));
    assert_eq!(alice_sk, vec![format!("codex:sub:{alice_slug}:7d")]);
    assert_eq!(bob_pk, format!("codex:sub:{bob_slug}:5h"));
    assert_eq!(bob_sk, vec![format!("codex:sub:{bob_slug}:7d")]);
    assert_ne!(alice_pk, bob_pk);
    assert_ne!(alice_pk, api_primary);

    let rl_env = parse_codex_rate_limits(&json!({
        "rateLimits": {
            "limitId": "codex",
            "limitName": "Codex",
            "planType": "plus",
            "primary": { "usedPercent": 88, "windowDurationMins": 300, "resetsAt": 1900003600 },
            "secondary": { "usedPercent": 105, "windowDurationMins": 10080, "resetsAt": null },
            "credits": { "hasCredits": true, "unlimited": false, "balance": "42.75" }
        },
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "limitName": "Codex",
                "planType": "plus",
                "primary": { "usedPercent": 88, "windowDurationMins": 300, "resetsAt": 1900003600 },
                "secondary": { "usedPercent": 105, "windowDurationMins": 10080, "resetsAt": null },
                "credits": { "hasCredits": true, "unlimited": false, "balance": "42.75" }
            },
            "codex_bengalfox": {
                "limitId": "codex_bengalfox",
                "limitName": "GPT-5.3-Codex-Spark",
                "planType": "plus",
                "primary": { "usedPercent": -4, "windowDurationMins": 300, "resetsAt": 1900003600 }
            }
        }
    }))
    .expect("parse multi-bucket rateLimits");
    let mapped = map_rate_limits_to_quota(&rl_env, &alice_cred, 1_900_000_000_000)
        .expect("map_rate_limits_to_quota");
    // Per-window subscription profiles: 5h (88% used -> 12% left), 7d (clamped 105% -> 0% left,
    // null reset_at_ms), plus codex_bengalfox_5h (clamped -4% -> 100% left), plus credits snapshot.
    assert_eq!(mapped.profiles.len(), 3);
    assert_eq!(mapped.snapshots.len(), 4);
    assert_eq!(
        mapped.window_slugs,
        vec![
            "5h".to_string(),
            "7d".to_string(),
            "codex_bengalfox_5h".to_string()
        ]
    );

    let snap_5h = mapped
        .snapshots
        .iter()
        .find(|s| {
            s.bucket_key == format!("codex:sub:{alice_slug}:5h") && s.constraint_id.contains("5h")
        })
        .expect("5h snapshot");
    assert_eq!(snap_5h.remaining_units, Some(12.0));
    assert_eq!(snap_5h.limit_units, Some(100.0));
    assert_eq!(snap_5h.reset_at_ms, Some(1_900_003_600_000));

    let snap_7d = mapped
        .snapshots
        .iter()
        .find(|s| s.bucket_key == format!("codex:sub:{alice_slug}:7d"))
        .expect("7d snapshot");
    assert_eq!(snap_7d.remaining_fraction, Some(0.0));
    assert_eq!(snap_7d.remaining_units, Some(0.0));
    assert_eq!(snap_7d.reset_at_ms, None);

    let snap_credits = mapped
        .snapshots
        .iter()
        .find(|s| s.constraint_id.contains("credits"))
        .expect("credits snapshot");
    assert_eq!(snap_credits.remaining_units, Some(42.75));

    let spark_snap = mapped
        .snapshots
        .iter()
        .find(|s| s.bucket_key == format!("codex:sub:{alice_slug}:codex_bengalfox_5h"))
        .expect("spark snapshot");
    assert_eq!(spark_snap.remaining_fraction, Some(1.0));
    assert_eq!(spark_snap.remaining_units, Some(100.0));

    assert_eq!(
        codex_turn_dedup_key("thr-1", "ct-7"),
        codex_turn_dedup_key("thr-1", "ct-7")
    );
    assert_ne!(
        codex_turn_dedup_key("thr-1", "ct-7"),
        codex_turn_dedup_key("thr-1", "ct-8")
    );

    // Live `usage_snapshot` refresh + `usageLimitExceeded` turn failure & retry_after_ms.
    let tmp = TempDir::new().unwrap();
    let mock = MockCodexHarness::new(
        tmp.path(),
        json!({ "token_usage": cliff_payload["tokenUsage"] }),
    );
    let (coord, runtime) = new_rpc_harness_with_codex(
        mock_runtime_config(&mock),
        CodexCredentials::default(),
        &tmp.path().join("rt"),
    )
    .await;
    let s = coord
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    // Multi-step tool turn accumulates both API steps via `total - baseline` without counting
    // prior-turn cumulative history (1000+1000 uncached, 200+800 cached, 200+300 visible out,
    // 100+200 reasoning = 3800 total).
    let ms_out = coord
        .start_turn(&s.session_id, turn_input("t-ms", "MULTISTEP_USAGE"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(ms_out.status, TurnCompletionStatus::Completed);
    let ms_snap = runtime
        .usage_snapshot(s.runtime_session_id.as_deref().unwrap())
        .await
        .unwrap();
    assert_eq!(ms_snap.events.len(), 1);
    let ms_tok = ms_snap.events[0].tokens;
    assert_eq!(ms_tok.uncached_input_tokens, 2_000);
    assert_eq!(ms_tok.cache_read_tokens, 1_000);
    assert_eq!(ms_tok.output_tokens, 500);
    assert_eq!(ms_tok.thinking_tokens, 300);
    assert_eq!(ms_tok.total_tokens, Some(3_800));

    let rl_out = coord
        .start_turn(&s.session_id, turn_input("t-rl", "RATE_LIMITED"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(rl_out.status, TurnCompletionStatus::Failed);
    let err = rl_out.error.expect("rate limit failure");
    assert_eq!(err.code, TurnFailureCode::QuotaBlocked);
    assert!(!err.retryable && err.code.never_auto_retry());

    let snap = runtime
        .usage_snapshot(s.runtime_session_id.as_deref().unwrap())
        .await
        .expect("usage_snapshot");
    assert_eq!(snap.totals.computed_total_tokens(), 308_800);
    assert_eq!(snap.events.len(), 2);
    assert!(snap.events[1].call.rate_limited);
    assert_eq!(snap.events[1].call.retry_after_ms, Some(12_000));
    assert_eq!(
        snap.events[1].tokens.uncached_input_tokens + snap.events[1].tokens.cache_read_tokens,
        300_000
    );
    assert!(!snap.quota_profiles.is_empty());
    assert!(!snap.quota_snapshots.is_empty());
    let rpc_snap = coord
        .usage_snapshot(&s.session_id)
        .await
        .expect("rpc usage_snapshot");
    assert_eq!(rpc_snap.session_id, snap.session_id);
    assert_eq!(rpc_snap.totals, snap.totals);
    assert_eq!(rpc_snap.events, snap.events);
    assert_eq!(rpc_snap.quota_profiles.len(), snap.quota_profiles.len());
    assert_eq!(rpc_snap.quota_snapshots.len(), snap.quota_snapshots.len());
    assert!(!rpc_snap.quota_profiles.is_empty());
    assert!(!rpc_snap.quota_snapshots.is_empty());

    runtime.shutdown().await;
}

// =========================================================================
// 7. Interactive approvals/questions/elicitation + Edge Case 5: session
//    close auto-responds fail-closed Cancel to every pending server RPC
// =========================================================================

#[tokio::test]
async fn edge_case_5_interactive_approvals_and_fail_closed_session_close() {
    let tmp = TempDir::new().unwrap();
    let mock = MockCodexHarness::new(tmp.path(), json!({}));
    let (coord, runtime) = new_rpc_harness_with_codex(
        mock_runtime_config(&mock),
        CodexCredentials::default(),
        &tmp.path().join("rt"),
    )
    .await;

    let s = coord
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    let sid = s.session_id;

    // 1. Command approval -> AlwaysAllow -> `{"decision":"acceptForSession"}`.
    let h = coord
        .start_turn(&sid, turn_input("t-cmd", "APPROVE_CMD: cargo clippy"))
        .await
        .unwrap();
    let p = wait_for_pending(&coord, 1).await;
    let iid = p[0].request.interaction_id.clone();
    coord
        .resolve_interaction(&iid, InteractionDecision::always_allow(&iid))
        .await
        .unwrap();
    assert_eq!(
        h.wait().await.unwrap().status,
        TurnCompletionStatus::Completed
    );

    // 2. File-change approval -> Deny -> `{"decision":"decline"}`.
    let h = coord
        .start_turn(&sid, turn_input("t-file", "APPROVE_FILE: write"))
        .await
        .unwrap();
    let p = wait_for_pending(&coord, 1).await;
    let iid = p[0].request.interaction_id.clone();
    coord
        .resolve_interaction(&iid, InteractionDecision::deny(&iid, "outside scope"))
        .await
        .unwrap();
    assert_eq!(
        h.wait().await.unwrap().status,
        TurnCompletionStatus::Completed
    );

    // 3. Dynamic permissions approval -> AllowOnce -> `{"permissions":{"network":{"enabled":true}},"scope":"turn"}`.
    let h = coord
        .start_turn(&sid, turn_input("t-perm", "APPROVE_PERMS: net"))
        .await
        .unwrap();
    let p = wait_for_pending(&coord, 1).await;
    let iid = p[0].request.interaction_id.clone();
    coord
        .resolve_interaction(&iid, InteractionDecision::allow_once(&iid))
        .await
        .unwrap();
    assert_eq!(
        h.wait().await.unwrap().status,
        TurnCompletionStatus::Completed
    );

    // 4. Structured user question -> Answer -> `{"answers":{"deploy_env":{"answers":["staging"]}}}`.
    let h = coord
        .start_turn(&sid, turn_input("t-ask", "ASK_USER: env"))
        .await
        .unwrap();
    let p = wait_for_pending(&coord, 1).await;
    let iid = p[0].request.interaction_id.clone();
    let mut answers = BTreeMap::new();
    answers.insert("deploy_env".into(), vec!["staging".into()]);
    coord
        .resolve_interaction(&iid, InteractionDecision::answer(&iid, answers))
        .await
        .unwrap();
    assert_eq!(
        h.wait().await.unwrap().status,
        TurnCompletionStatus::Completed
    );

    // 5. MCP elicitation -> Accept -> `{"action":"accept","content":{"branch":"main"}}`.
    let h = coord
        .start_turn(&sid, turn_input("t-elicit", "ELICIT_MCP: branch"))
        .await
        .unwrap();
    let p = wait_for_pending(&coord, 1).await;
    let iid = p[0].request.interaction_id.clone();
    coord
        .resolve_interaction(
            &iid,
            InteractionDecision::accept(&iid, Some(json!({ "branch": "main" }))),
        )
        .await
        .unwrap();
    assert_eq!(
        h.wait().await.unwrap().status,
        TurnCompletionStatus::Completed
    );

    // 5b. MCP elicitation -> explicit Decline -> `{"action":"decline","content":null}`.
    let h = coord
        .start_turn(&sid, turn_input("t-elicit-decline", "ELICIT_MCP: decline"))
        .await
        .unwrap();
    let p = wait_for_pending(&coord, 1).await;
    let iid = p[0].request.interaction_id.clone();
    coord
        .resolve_interaction(
            &iid,
            InteractionDecision::decline(&iid, Some("no token".into())),
        )
        .await
        .unwrap();
    assert_eq!(
        h.wait().await.unwrap().status,
        TurnCompletionStatus::Completed
    );

    let replies = mock.wait_for_server_replies(6, TEST_TIMEOUT).await;
    assert_eq!(
        replies[0]["result"],
        json!({ "decision": "acceptForSession" })
    );
    assert_eq!(replies[1]["result"], json!({ "decision": "decline" }));
    assert_eq!(
        replies[2]["result"],
        json!({ "permissions": { "network": { "enabled": true } }, "scope": "turn" })
    );
    assert_eq!(
        replies[3]["result"],
        json!({ "answers": { "deploy_env": { "answers": ["staging"] } } })
    );
    assert_eq!(
        replies[4]["result"],
        json!({ "action": "accept", "content": { "branch": "main" } })
    );
    assert_eq!(
        replies[5]["result"],
        json!({ "action": "decline", "content": null })
    );

    // 6a. Edge Case 5 (coordinator path): 3 simultaneous pending server-initiated RPCs + immediate
    //     `coord.close_session` -> all 3 receive canonical fail-closed Cancel replies; sibling
    //     session unaffected.
    let s_close = coord
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
    let s_sib = coord
        .create_session(TestCreateSession::new(
            "codex",
            tmp.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();

    let _h_triple = coord
        .start_turn(
            &s_close.session_id,
            turn_input("t-triple", "TRIPLE_PENDING_INTERACTIONS"),
        )
        .await
        .unwrap();
    let triple_pending = wait_for_pending(&coord, 3).await;

    // Cross-session isolation on a shared pooled app-server: sibling session cannot answer
    // `s_close`'s pending interaction, and `s_close`'s interaction remains intact for fail-close.
    let cross_iid = triple_pending[0].request.interaction_id.clone();
    let cross_err = runtime
        .reply_interaction(
            s_sib.runtime_session_id.as_deref().unwrap(),
            InteractionDecision::allow_once(&cross_iid),
        )
        .await
        .expect_err("sibling session must not answer another thread's interaction");
    assert!(cross_err.contains("does not belong"), "got: {cross_err}");

    let close_rsid = s_close.runtime_session_id.clone().unwrap();
    coord
        .close_session(&s_close.session_id)
        .await
        .expect("close_session with 3 pending interactions");
    assert!(
        runtime
            .reply_interaction(&close_rsid, InteractionDecision::allow_once(&cross_iid))
            .await
            .is_err(),
        "closed session's pending interaction '{cross_iid}' must not remain replyable"
    );

    let assert_cancelled_triple = |slice: &[Value]| {
        assert_eq!(
            slice
                .iter()
                .find(|r| r["method"] == "item/commandExecution/requestApproval")
                .unwrap()["result"],
            json!({ "decision": "cancel" })
        );
        assert_eq!(
            slice
                .iter()
                .find(|r| r["method"] == "item/tool/requestUserInput")
                .unwrap()["result"],
            json!({ "answers": {} })
        );
        assert_eq!(
            slice
                .iter()
                .find(|r| r["method"] == "mcpServer/elicitation/request")
                .unwrap()["result"],
            json!({ "action": "cancel", "content": null })
        );
    };

    let all_replies = mock.wait_for_server_replies(9, TEST_TIMEOUT).await;
    assert_cancelled_triple(&all_replies[6..9]);

    // 6b. Edge Case 5 (direct `AgentRuntime::close_session` path, bypassing `InboxBroker`):
    //     `fail_close_thread_interactions` emits the exact same canonical Cancel replies regardless
    //     of whether coordinator relay tasks or runtime teardown drains pending interactions first.
    let (direct_ix_tx, mut direct_ix_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let direct_handle = runtime
        .open_session(
            bare_session_spec(
                "s-direct-close",
                "codex",
                tmp.path().to_string_lossy().into_owned(),
            ),
            CodexEventSink::new(
                Arc::new(move |_, ev| {
                    if matches!(ev, AgentEvent::InteractionRequested { .. }) {
                        let _ = direct_ix_tx.send(());
                    }
                    Box::pin(async { Ok(()) })
                }),
                Arc::new(|_| Box::pin(async {})),
            ),
        )
        .await
        .expect("direct open_session");
    runtime
        .start_turn(
            &direct_handle.runtime_session_id,
            turn_input("t-triple-direct", "TRIPLE_PENDING_INTERACTIONS"),
        )
        .await
        .expect("direct start_turn");
    for _ in 0..3 {
        tokio::time::timeout(TEST_TIMEOUT, direct_ix_rx.recv())
            .await
            .expect("timed out awaiting direct interaction")
            .expect("direct interaction channel closed");
    }
    runtime
        .close_session(&direct_handle.runtime_session_id)
        .await
        .expect("direct runtime close_session with 3 pending interactions");

    let all_replies = mock.wait_for_server_replies(12, TEST_TIMEOUT).await;
    assert_cancelled_triple(&all_replies[9..12]);

    let sib_out = coord
        .start_turn(&s_sib.session_id, turn_input("t-sib", "still alive"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(sib_out.status, TurnCompletionStatus::Completed);
    assert_eq!(runtime.total_server_spawns(), 1);

    runtime.shutdown().await;
}

// =========================================================================
// 8. Out-of-process `core::rpc` v1 contract parity (duplex + `impromptu-codex` binary)
// =========================================================================

#[tokio::test]
async fn oop_rpc_contract_and_impromptu_codex_binary_parity() {
    let tmp = TempDir::new().unwrap();
    let mock = MockCodexHarness::new(tmp.path(), json!({}));

    let runtime = Arc::new(
        CodexRuntime::with_credentials(
            CodexRuntimeConfig::default(),
            CodexCredentials::default(),
            Some(tmp.path().join("oop-rt")),
        )
        .unwrap(),
    );

    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (p_rd, p_wr) = tokio::io::split(plugin_io);
    let rt_srv = Arc::clone(&runtime);
    let plugin_task =
        tokio::spawn(async move { plugin_builder_with(rt_srv).serve_io(p_rd, p_wr).await });

    let received_events: Arc<Mutex<Vec<AgentEventEnvelope>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = Arc::clone(&received_events);
    let mut registry = RpcRegistry::new();
    registry
        .register_notify(NOTIFY_AGENT_EVENT, move |env: AgentEventEnvelope| {
            let ev_sink = Arc::clone(&ev_sink);
            async move {
                ev_sink.lock().unwrap().push(env);
                Ok(())
            }
        })
        .expect("register agent.event");
    let (h_rd, h_wr) = tokio::io::split(host_io);
    let peer = RpcPeer::spawn(BufReader::new(h_rd), h_wr, registry);

    // 1. `plugin.hello` rejects invalid config and accepts valid config.
    assert!(peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                config: json!({ "sandbox_mode": "invalid-mode" }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .is_err());

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                config: json!({
                    "binary_path": mock.bin_str(),
                    "model": "gpt-5.4",
                    "reasoning_effort": "medium",
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("plugin.hello");
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));

    // 2. `config.reload` rejects invalid config and hot-updates defaults.
    assert!(peer
        .call_typed::<_, ConfigReloadResult>(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({ "approval_policy": "bogus" }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .is_err());

    let reload: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({
                    "binary_path": mock.bin_str(),
                    "model": "gpt-5.4",
                    "reasoning_effort": "high",
                    "web_search": "cached"
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("config.reload");
    assert!(reload.ok);
    assert_eq!(reload.active_groups, vec![PLUGIN_NAME.to_string()]);

    let desc: AgentRuntimeDescriptor = peer
        .call_typed(METHOD_RUNTIME_DESCRIBE, &EmptyParams::default(), None, None)
        .await
        .expect("agent_runtime/describe");
    assert_eq!(desc.runtime_id, CODEX_RUNTIME_ID);
    assert_eq!(desc.default_config["web_search"], json!("cached"));

    let auth: CodexAuthStatus = peer
        .call_typed(
            METHOD_RUNTIME_AUTH_STATUS,
            &AuthStatusParams::default(),
            None,
            None,
        )
        .await
        .expect("agent_runtime/auth_status");
    assert!(auth.authenticated);

    // 3. Full OOP session lifecycle: open -> turn + approval -> steer + cancel -> revert ->
    //    usage_snapshot -> close.
    let handle: RuntimeSessionHandle = peer
        .call_typed(
            METHOD_RUNTIME_SESSION_OPEN,
            &bare_session_spec(
                "oop-s1",
                "codex-oop",
                tmp.path().to_string_lossy().into_owned(),
            ),
            None,
            None,
        )
        .await
        .expect("session_open");
    let rsid = handle.runtime_session_id.clone();
    assert_eq!(
        handle.resolved_account_id.as_deref(),
        Some(normalize_account_slug("alice@example.com").as_str())
    );

    let ack: AckResult = peer
        .call_typed(
            METHOD_RUNTIME_TURN_START,
            &RuntimeSessionCall {
                runtime_session_id: rsid.clone(),
                payload: turn_input("oop-t1", "APPROVE_CMD: echo hi"),
            },
            None,
            None,
        )
        .await
        .expect("turn_start");
    assert!(ack.ok);

    let deadline = Instant::now() + TEST_TIMEOUT;
    let ix_id = loop {
        if let Some(id) = received_events
            .lock()
            .unwrap()
            .iter()
            .find_map(|env| match &env.event {
                AgentEvent::InteractionRequested { request } => {
                    Some(request.interaction_id.clone())
                }
                _ => None,
            })
        {
            break id;
        }
        assert!(
            Instant::now() < deadline,
            "timed out awaiting OOP InteractionRequested"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let _: AckResult = peer
        .call_typed(
            METHOD_RUNTIME_INTERACTION_REPLY,
            &RuntimeSessionCall {
                runtime_session_id: rsid.clone(),
                payload: InteractionDecision::allow_once(ix_id),
            },
            None,
            None,
        )
        .await
        .expect("interaction_reply");

    let ckpt = loop {
        if let Some(c) = received_events
            .lock()
            .unwrap()
            .iter()
            .find_map(|env| match &env.event {
                AgentEvent::TurnCompleted {
                    turn_id,
                    status,
                    checkpoint,
                    ..
                } if turn_id == "oop-t1" && *status == TurnCompletionStatus::Completed => {
                    checkpoint.clone()
                }
                _ => None,
            })
        {
            break c;
        }
        assert!(
            Instant::now() < deadline,
            "timed out awaiting OOP TurnCompleted"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let _: AckResult = peer
        .call_typed(
            METHOD_RUNTIME_TURN_START,
            &RuntimeSessionCall {
                runtime_session_id: rsid.clone(),
                payload: turn_input("oop-t2", "HOLD: oop"),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let _: AckResult = peer
        .call_typed(
            METHOD_RUNTIME_TURN_STEER,
            &RuntimeSessionCall {
                runtime_session_id: rsid.clone(),
                payload: SteerInput {
                    turn_id: "oop-t2".into(),
                    prompt: "oop steer".into(),
                },
            },
            None,
            None,
        )
        .await
        .expect("oop turn_steer");
    let _: AckResult = peer
        .call_typed(
            METHOD_RUNTIME_TURN_CANCEL,
            &RuntimeSessionCall {
                runtime_session_id: rsid.clone(),
                payload: CancelReason::UserRequested,
            },
            None,
            None,
        )
        .await
        .expect("oop turn_cancel");

    loop {
        let done = received_events.lock().unwrap().iter().any(|env| {
            matches!(
                &env.event,
                AgentEvent::TurnCompleted { turn_id, status: TurnCompletionStatus::Interrupted, .. }
                    if turn_id == "oop-t2"
            )
        });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out awaiting OOP cancel completion"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let confirmed: SessionCheckpoint = peer
        .call_typed(
            METHOD_RUNTIME_SESSION_REVERT,
            &RuntimeSessionCall {
                runtime_session_id: rsid.clone(),
                payload: ckpt,
            },
            None,
            None,
        )
        .await
        .expect("oop session_revert");
    assert_eq!(confirmed.turn_seq, 1);

    let snap: RuntimeUsageSnapshot = peer
        .call_typed(
            METHOD_RUNTIME_USAGE_SNAPSHOT,
            &RuntimeSessionIdParams {
                runtime_session_id: rsid.clone(),
            },
            None,
            None,
        )
        .await
        .expect("oop usage_snapshot");
    assert_eq!(snap.events.len(), 2);
    assert!(!snap.quota_snapshots.is_empty());

    let _: AckResult = peer
        .call_typed(
            METHOD_RUNTIME_SESSION_CLOSE,
            &RuntimeSessionIdParams {
                runtime_session_id: rsid,
            },
            None,
            None,
        )
        .await
        .expect("oop session_close");

    peer.close();
    drop(peer);
    plugin_task.await.unwrap().expect("plugin loop clean exit");
    runtime.shutdown().await;

    // 4. Smoke-test the real compiled `impromptu-codex` stdio binary (`plugin.hello` + `describe`).
    let bin = find_impromptu_codex_bin().expect("locate impromptu-codex binary");
    let mut child = tokio::process::Command::new(&bin)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn impromptu-codex binary");
    let c_in = child.stdin.take().unwrap();
    let c_out = child.stdout.take().unwrap();
    let bin_peer = RpcPeer::spawn(BufReader::new(c_out), c_in, RpcRegistry::new());
    let h: HelloReply = bin_peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                config: json!({ "binary_path": mock.bin_str() }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("binary plugin.hello");
    assert_eq!(h.name.as_deref(), Some(PLUGIN_NAME));
    let d: AgentRuntimeDescriptor = bin_peer
        .call_typed(METHOD_RUNTIME_DESCRIBE, &EmptyParams::default(), None, None)
        .await
        .expect("binary agent_runtime/describe");
    assert_eq!(d.runtime_id, CODEX_RUNTIME_ID);
    bin_peer.close();
    drop(bin_peer);
    let status = tokio::time::timeout(TEST_TIMEOUT, child.wait())
        .await
        .expect("binary exit timeout")
        .expect("binary wait");
    assert!(status.success(), "impromptu-codex exited with {status}");
}

#[tokio::test]
async fn codex_inproc_scoped_secrets_inject_override_env_isolate_and_redact() {
    use impromptu_codex::run_plugin_io_with_scoped_secrets;
    use impromptu_core::redact::ScopedSecretEnv;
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
    let env_file = tmp.path().join("codex_env.txt");
    let home_file = tmp.path().join("codex_home.txt");
    let argv_file = tmp.path().join("codex_argv.txt");
    let fail_flag = tmp.path().join("codex_fail");
    let fake_codex = tmp.path().join("fake-codex-scoped");
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" > "{argv}"
printf '%s\n' "${{CODEX_HOME-<UNSET>}}" > "{homef}"
printf 'OPENAI=%s\nANTHROPIC=%s\nGEMINI=%s\n' \
  "${{OPENAI_API_KEY-<UNSET>}}" \
  "${{ANTHROPIC_API_KEY-<UNSET>}}" \
  "${{GEMINI_API_KEY-<UNSET>}}" > "{envf}"
if [[ -f "{fail}" ]]; then
  echo "codex auth rejected key=${{OPENAI_API_KEY-none}}" >&2
  exit 1
fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"userAgent":"fake-codex/1.0"}}}}\n' "$id"
  elif [[ "$line" == *'"method":"account/read"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":{{"type":"apiKey"}},"requiresOpenaiAuth":false}}}}\n' "$id"
  elif [[ "$line" == *'"method":"thread/start"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"thread":{{"id":"thr-scoped-1"}},"model":"gpt-5.4"}}}}\n' "$id"
  elif [[ -n "$id" ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
  fi
done
"#,
        argv = argv_file.display(),
        homef = home_file.display(),
        envf = env_file.display(),
        fail = fail_flag.display(),
    );
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o755)
            .open(&fake_codex)
            .unwrap();
        f.write_all(script.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }

    async fn open_with_scoped(
        bin: &Path,
        cwd: &Path,
        scoped: Vec<ScopedSecretEnv>,
    ) -> (CodexAuthStatus, Result<RuntimeSessionHandle, impromptu_core::rpc::RpcError>) {
        let (hw, pr) = tokio::io::duplex(64 * 1024);
        let (pw, hr) = tokio::io::duplex(64 * 1024);
        let task =
            tokio::spawn(async move { run_plugin_io_with_scoped_secrets(pr, pw, scoped).await });
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::new());
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    config: json!({
                        "binary_path": bin.to_string_lossy(),
                        "request_timeout_ms": 3000,
                        "max_restart_attempts": 0,
                    }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect("plugin/hello");
        let auth: CodexAuthStatus = peer
            .call_typed(
                METHOD_RUNTIME_AUTH_STATUS,
                &AuthStatusParams::default(),
                None,
                None,
            )
            .await
            .expect("auth_status");
        let spec = bare_session_spec("sess-codex-scoped", "ag-codex", cwd.to_string_lossy().into());
        let open_res: Result<RuntimeSessionHandle, _> =
            peer.call_typed(METHOD_RUNTIME_SESSION_OPEN, &spec, None, None).await;
        if let Ok(ref h) = open_res {
            let _: Result<AckResult, _> = peer
                .call_typed(
                    METHOD_RUNTIME_SESSION_CLOSE,
                    &RuntimeSessionIdParams {
                        runtime_session_id: h.runtime_session_id.clone(),
                    },
                    None,
                    None,
                )
                .await;
        }
        peer.close();
        drop(peer);
        task.await.unwrap().expect("inproc codex clean exit");
        (auth, open_res)
    }

    let vault_only = "opaque-codex-vault-only-secret-4419";
    let vault_override = "opaque-codex-vault-override-secret-8821";
    let stale_env = "opaque-codex-stale-env-secret-0012";
    let sibling_claude = "opaque-claude-sibling-secret-3317";

    let read_ephemeral_root = || -> PathBuf {
        let raw = fs::read_to_string(&home_file).expect("read codex_home.txt");
        let home = PathBuf::from(raw.trim());
        assert_ne!(home.as_os_str(), "<UNSET>", "api_key CODEX_HOME must be set");
        let root = home
            .ancestors()
            .nth(2)
            .expect("CODEX_HOME is <root>/codex-apikey/<slot>-<fp8>")
            .to_path_buf();
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
        assert!(
            name.starts_with("impromptu-codex-"),
            "unexpected ephemeral root name: {name}"
        );
        root
    };

    // (a) Vault-only (OPENAI_API_KEY unset), undeclared sibling secret ignored, zero argv/Debug leak.
    let root_a = {
        let _g1 = EnvGuard::set("OPENAI_API_KEY", None);
        let _g2 = EnvGuard::set("ANTHROPIC_API_KEY", Some(sibling_claude));
        let scoped = vec![
            ScopedSecretEnv::new("packages/codex/OPENAI_API_KEY", "OPENAI_API_KEY", vault_only)
                .unwrap(),
            ScopedSecretEnv::new(
                "packages/claude/ANTHROPIC_API_KEY",
                "ANTHROPIC_API_KEY",
                sibling_claude,
            )
            .unwrap(),
        ];
        let dbg = format!("{:?}", CodexCredentials::from_scoped_secrets(&scoped));
        assert!(!dbg.contains(vault_only) && !dbg.contains(sibling_claude));

        let (auth, opened) = open_with_scoped(&fake_codex, &cwd, scoped).await;
        let handle = opened.expect("open_session with vault-only key");
        assert!(auth.authenticated);
        assert_eq!(auth.mode, CodexAuthKind::ApiKey);
        assert!(!serde_json::to_string(&auth).unwrap().contains(vault_only));
        assert!(!serde_json::to_string(&handle).unwrap().contains(vault_only));
        assert_eq!(
            fs::read_to_string(&env_file).unwrap(),
            format!("OPENAI={vault_only}\nANTHROPIC=<UNSET>\nGEMINI=<UNSET>\n")
        );
        let argv = fs::read_to_string(&argv_file).unwrap();
        assert!(!argv.contains(vault_only), "secret leaked in argv: {argv}");
        assert!(!argv.contains(sibling_claude));
        let root = read_ephemeral_root();
        assert!(
            !root.exists(),
            "ephemeral codex runtime root leaked after shutdown: {}",
            root.display()
        );
        root
    };

    // (b) Vault key overrides existing OPENAI_API_KEY in process env; empty scoped_secrets clears it.
    {
        let _g1 = EnvGuard::set("OPENAI_API_KEY", Some(stale_env));
        let scoped = vec![ScopedSecretEnv::new(
            "packages/codex/OPENAI_API_KEY",
            "OPENAI_API_KEY",
            vault_override,
        )
        .unwrap()];
        let (auth_new, opened) = open_with_scoped(&fake_codex, &cwd, scoped).await;
        let h_new = opened.expect("open_session with vault override");
        assert_eq!(auth_new.mode, CodexAuthKind::ApiKey);
        assert!(!serde_json::to_string(&h_new).unwrap().contains(vault_override));
        assert_eq!(
            fs::read_to_string(&env_file).unwrap(),
            format!("OPENAI={vault_override}\nANTHROPIC=<UNSET>\nGEMINI=<UNSET>\n")
        );
        let root_b = read_ephemeral_root();
        assert_ne!(root_b, root_a, "each runtime must get its own ephemeral root");
        assert!(
            !root_b.exists(),
            "ephemeral codex runtime root leaked after shutdown: {}",
            root_b.display()
        );
        let stale_creds = CodexCredentials::from_scoped_secrets(&[ScopedSecretEnv::new(
            "env:codex/OPENAI_API_KEY",
            "OPENAI_API_KEY",
            stale_env,
        )
        .unwrap()]);
        assert_ne!(
            format!("{stale_creds:?}"),
            format!(
                "{:?}",
                CodexCredentials::from_scoped_secrets(&[ScopedSecretEnv::new(
                    "packages/codex/OPENAI_API_KEY",
                    "OPENAI_API_KEY",
                    vault_override,
                )
                .unwrap()])
            )
        );

        let (_, opened_empty) = open_with_scoped(&fake_codex, &cwd, Vec::new()).await;
        opened_empty.expect("open_session with empty scoped_secrets");
        assert_eq!(
            fs::read_to_string(&env_file).unwrap(),
            "OPENAI=<UNSET>\nANTHROPIC=<UNSET>\nGEMINI=<UNSET>\n"
        );
        assert_eq!(fs::read_to_string(&home_file).unwrap().trim(), "<UNSET>");
    }

    // (c) Crash echoing the opaque vault secret on stderr never leaks the raw key in RPC errors.
    {
        let _g1 = EnvGuard::set("OPENAI_API_KEY", None);
        fs::write(&fail_flag, b"1").unwrap();
        let scoped = vec![ScopedSecretEnv::new(
            "packages/codex/OPENAI_API_KEY",
            "OPENAI_API_KEY",
            vault_override,
        )
        .unwrap()];
        let (_, res) = open_with_scoped(&fake_codex, &cwd, scoped).await;
        let err = res.expect_err("expected child crash error");
        assert!(
            !err.message.contains(vault_override),
            "raw secret leaked in codex RPC error: {}",
            err.message
        );
        let root_c = read_ephemeral_root();
        assert!(
            !root_c.exists(),
            "ephemeral codex runtime root leaked after failed spawn: {}",
            root_c.display()
        );
    }

    // (d) Concurrent ephemeral runtimes are isolated (0700), cleaned on shutdown and on Drop
    // without shutdown, while a caller-supplied runtime_root is preserved across shutdown.
    {
        use std::os::unix::fs::PermissionsExt;
        let cfg = CodexRuntimeConfig::from_json_value(&json!({
            "binary_path": fake_codex.to_string_lossy(),
            "credential_mode": "api_key",
            "request_timeout_ms": 3000,
            "max_restart_attempts": 0,
        }))
        .unwrap();
        let creds = CodexCredentials::from_scoped_secrets(&[ScopedSecretEnv::new(
            "packages/codex/OPENAI_API_KEY",
            "OPENAI_API_KEY",
            vault_override,
        )
        .unwrap()]);
        let noop_sink = || {
            CodexEventSink::new(
                Arc::new(|_, _| Box::pin(async { Ok(()) })),
                Arc::new(|_| Box::pin(async {})),
            )
        };
        let rt_1 = CodexRuntime::with_credentials(cfg.clone(), creds.clone(), None).unwrap();
        let rt_2 = CodexRuntime::with_credentials(cfg.clone(), creds.clone(), None).unwrap();
        let _ = rt_1
            .open_session(
                bare_session_spec("s-eph-1", "ag", cwd.to_string_lossy().into()),
                noop_sink(),
            )
            .await
            .expect_err("fail_flag forces exit 1");
        let root_1 = read_ephemeral_root();
        let _ = rt_2
            .open_session(
                bare_session_spec("s-eph-2", "ag", cwd.to_string_lossy().into()),
                noop_sink(),
            )
            .await
            .expect_err("fail_flag forces exit 1");
        let root_2 = read_ephemeral_root();
        assert_ne!(root_1, root_2);
        assert_eq!(fs::metadata(&root_1).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(root_2.exists());

        rt_1.shutdown().await;
        assert!(!root_1.exists(), "rt_1 root must be removed on shutdown");
        assert!(root_2.exists(), "rt_1 shutdown must not remove rt_2 root");

        drop(rt_2);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while root_2.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !root_2.exists(),
            "rt_2 root must be removed on Drop without shutdown: {}",
            root_2.display()
        );

        let ext_root = tmp.path().join("external-rt-root");
        let rt_ext = CodexRuntime::with_credentials(cfg, creds, Some(ext_root.clone())).unwrap();
        let _ = rt_ext
            .open_session(
                bare_session_spec("s-ext", "ag", cwd.to_string_lossy().into()),
                noop_sink(),
            )
            .await
            .expect_err("fail_flag forces exit 1");
        rt_ext.shutdown().await;
        drop(rt_ext);
        assert!(ext_root.exists(), "caller-owned runtime_root must be preserved");
    }
}

#[tokio::test]
async fn codex_credential_mode_isolation_pool_partition_dual_auth_and_reload() {
    use impromptu_core::redact::ScopedSecretEnv;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path().join("ws");
    let log_dir = tmp.path().join("logs");
    let rt_root = tmp.path().join("rt");
    let login_flag = tmp.path().join("chatgpt_logged_in");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&log_dir).unwrap();
    fs::create_dir_all(&rt_root).unwrap();
    fs::write(&login_flag, b"1").unwrap();

    // Fake `codex app-server` that simulates cached `~/.codex` ChatGPT OAuth whenever
    // `CODEX_HOME` is unset and `login_flag` exists, and API-key auth only when `OPENAI_API_KEY`
    // is injected into an isolated `CODEX_HOME` (or when no cached OAuth exists).
    let fake_codex = tmp.path().join("fake-codex-dual");
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
pid=$$
printf 'O=%s|A=%s|G=%s|M=%s|HOME=%s' \
  "${{OPENAI_API_KEY-<UNSET>}}" \
  "${{ANTHROPIC_API_KEY-<UNSET>}}" \
  "${{GEMINI_API_KEY-<UNSET>}}" \
  "${{META_API_KEY-<UNSET>}}" \
  "${{CODEX_HOME-<UNSET>}}" > "{logs}/proc.$pid"
seq=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"userAgent":"codex-cli/0.115.0"}}}}\n' "$id"
  elif [[ "$line" == *'"method":"account/read"'* ]]; then
    if [[ -z "${{CODEX_HOME-}}" && -f "{flag}" ]]; then
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":{{"type":"chatgpt","email":"alice@example.com","planType":"pro"}},"requiresOpenaiAuth":true}}}}\n' "$id"
    elif [[ -n "${{OPENAI_API_KEY-}}" ]]; then
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":{{"type":"apiKey"}},"requiresOpenaiAuth":true}}}}\n' "$id"
    else
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":null,"requiresOpenaiAuth":true}}}}\n' "$id"
    fi
  elif [[ "$line" == *'"method":"account/rateLimits/read"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rateLimits":{{"limitId":"codex","planType":"pro","primary":{{"usedPercent":10,"windowDurationMins":300,"resetsAt":1900003600}}}}}}}}\n' "$id"
  elif [[ "$line" == *'"method":"thread/start"'* ]]; then
    seq=$((seq + 1))
    tid="thr-$pid-$seq"
    printf '%s' "$pid" > "{logs}/thread.$tid"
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
        logs = log_dir.display(),
        flag = login_flag.display(),
    );
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o755)
            .open(&fake_codex)
            .unwrap();
        f.write_all(script.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }

    let stored_key = "opaque-codex-stored-dual-key-112233";
    let env_key = "opaque-codex-ambient-env-key-445566";
    let stored_creds = CodexCredentials::from_scoped_secrets(&[
        ScopedSecretEnv::new("plugin:codex/OPENAI_API_KEY", "OPENAI_API_KEY", stored_key).unwrap(),
        ScopedSecretEnv::new("plugin:claude/ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY", "drop-me")
            .unwrap(),
    ]);
    let stored_fp = stored_creds.api_key_fp8().unwrap().to_string();
    let global_creds = CodexCredentials::from_scoped_secrets(&[
        ScopedSecretEnv::new("global/OPENAI_API_KEY", "OPENAI_API_KEY", stored_key).unwrap(),
    ]);
    let env_creds = CodexCredentials::from_scoped_secrets(&[
        ScopedSecretEnv::new("env:codex/OPENAI_API_KEY", "OPENAI_API_KEY", env_key).unwrap(),
    ]);
    let env_fp = env_creds.api_key_fp8().unwrap().to_string();
    let alice_slug = normalize_account_slug("alice@example.com");

    let cfg_for = |mode: &str| {
        CodexRuntimeConfig::from_json_value(&json!({
            "binary_path": fake_codex.to_string_lossy(),
            "credential_mode": mode,
            "request_timeout_ms": 3000,
            "max_restart_attempts": 1,
        }))
        .expect("valid codex config")
    };
    let noop_sink = || {
        CodexEventSink::new(
            Arc::new(|_, _| Box::pin(async { Ok(()) })),
            Arc::new(|_| Box::pin(async {})),
        )
    };
    let proc_env_for_thread = |tid: &str| {
        let pid = fs::read_to_string(log_dir.join(format!("thread.{tid}"))).unwrap();
        (
            pid.clone(),
            fs::read_to_string(log_dir.join(format!("proc.{pid}"))).unwrap(),
        )
    };

    // 1. `cli_login` + `auth_mode = "isolated"` conflicts clearly (and via Sandbox isolation).
    let conflict = CodexRuntimeConfig::from_json_value(&json!({
        "credential_mode": "cli_login",
        "auth_mode": "isolated",
    }))
    .expect_err("cli_login + isolated must conflict");
    assert!(
        conflict.contains("cli_login") && conflict.contains("isolated"),
        "got: {conflict}"
    );

    // 2. Stored (plugin:* and global/*) + active CLI login + auto -> stored key wins.
    let rt_stored =
        CodexRuntime::with_credentials(cfg_for("auto"), stored_creds.clone(), Some(rt_root.clone()))
            .unwrap();
    let st = serde_json::to_value(rt_stored.auth_status(None).await.unwrap()).unwrap();
    assert_eq!(st["authenticated"], json!(true));
    assert_eq!(st["mode"], json!("api_key"));
    assert_eq!(st["credential_mode"], json!("auto"));
    assert_eq!(st["cli_authenticated"], json!(true));
    assert_eq!(st["api_key_present"], json!(true));
    assert_eq!(st["api_key_source"], json!("stored"));
    assert_eq!(
        st["bucket_keys"],
        json!([format!("openai:api_key:{stored_fp}:default")])
    );
    assert!(!st.to_string().contains(stored_key));
    rt_stored.shutdown().await;

    let rt_global =
        CodexRuntime::with_credentials(cfg_for("auto"), global_creds, Some(rt_root.clone()))
            .unwrap();
    let st_g = serde_json::to_value(rt_global.auth_status(None).await.unwrap()).unwrap();
    assert_eq!(st_g["mode"], json!("api_key"));
    assert_eq!(st_g["api_key_source"], json!("stored"));
    rt_global.shutdown().await;

    // 3. Ambient `env:` key + active CLI login + auto -> prefers CLI login, scrubs OPENAI_API_KEY.
    let rt_env =
        CodexRuntime::with_credentials(cfg_for("auto"), env_creds.clone(), Some(rt_root.clone()))
            .unwrap();
    let st_env_in = serde_json::to_value(rt_env.auth_status(None).await.unwrap()).unwrap();
    assert_eq!(st_env_in["authenticated"], json!(true));
    assert_eq!(st_env_in["mode"], json!("chatgpt"));
    assert_eq!(st_env_in["cli_authenticated"], json!(true));
    assert_eq!(st_env_in["api_key_present"], json!(true));
    assert_eq!(st_env_in["api_key_source"], json!("environment"));
    let h_in = rt_env
        .open_session(
            bare_session_spec("s-env-in", "ag", cwd.to_string_lossy().into()),
            noop_sink(),
        )
        .await
        .unwrap();
    let (_, env_in) = proc_env_for_thread(&h_in.runtime_session_id);
    assert_eq!(env_in, "O=<UNSET>|A=<UNSET>|G=<UNSET>|M=<UNSET>|HOME=<UNSET>");
    rt_env.close_session(&h_in.runtime_session_id).await.unwrap();

    // 4. Ambient `env:` key + logged-out CLI + auto -> uses ambient env key seamlessly.
    fs::remove_file(&login_flag).unwrap();
    let st_env_out = serde_json::to_value(rt_env.auth_status(None).await.unwrap()).unwrap();
    assert_eq!(st_env_out["authenticated"], json!(true));
    assert_eq!(st_env_out["mode"], json!("api_key"));
    assert_eq!(st_env_out["cli_authenticated"], json!(false));
    assert_eq!(st_env_out["api_key_present"], json!(true));
    assert_eq!(st_env_out["api_key_source"], json!("environment"));
    assert_eq!(
        st_env_out["bucket_keys"],
        json!([format!("openai:api_key:{env_fp}:default")])
    );
    let h_out = rt_env
        .open_session(
            bare_session_spec("s-env-out", "ag", cwd.to_string_lossy().into()),
            noop_sink(),
        )
        .await
        .unwrap();
    let (_, env_out) = proc_env_for_thread(&h_out.runtime_session_id);
    assert!(
        env_out.starts_with(&format!("O={env_key}|A=<UNSET>|G=<UNSET>|M=<UNSET>|HOME=")),
        "got: {env_out}"
    );
    assert!(!env_out.ends_with("HOME=<UNSET>"), "api_key CODEX_HOME must be isolated");
    rt_env.shutdown().await;

    // 5. Stored key + logged-out CLI + cli_login -> fails closed (never silently bills API).
    let rt_cli = CodexRuntime::with_credentials(
        cfg_for("cli_login"),
        stored_creds.clone(),
        Some(rt_root.clone()),
    )
    .unwrap();
    let st_cli_out = serde_json::to_value(rt_cli.auth_status(None).await.unwrap()).unwrap();
    assert_eq!(st_cli_out["authenticated"], json!(false));
    assert_eq!(st_cli_out["mode"], json!("unauthenticated"));
    assert_eq!(st_cli_out["cli_authenticated"], json!(false));
    assert_eq!(st_cli_out["api_key_present"], json!(true));
    assert_eq!(st_cli_out["api_key_source"], json!("stored"));
    let err = rt_cli
        .open_session(
            bare_session_spec("s-cli-fail", "ag", cwd.to_string_lossy().into()),
            noop_sink(),
        )
        .await
        .expect_err("cli_login without active login must fail closed");
    assert!(err.contains("codex login"), "got: {err}");
    let mut sandbox_spec = bare_session_spec("s-cli-sbx", "ag", cwd.to_string_lossy().into());
    sandbox_spec.isolation = SessionIsolation::Sandbox;
    let sbx_err = rt_cli
        .open_session(sandbox_spec, noop_sink())
        .await
        .expect_err("cli_login + sandbox isolation must fail closed");
    assert!(sbx_err.contains("isolated"), "got: {sbx_err}");
    rt_cli.shutdown().await;

    // 6. Missing/revoked key + active CLI login + api_key -> fails closed without spawning.
    fs::write(&login_flag, b"1").unwrap();
    let rt_api_miss = CodexRuntime::with_credentials(
        cfg_for("api_key"),
        CodexCredentials::default(),
        Some(rt_root.clone()),
    )
    .unwrap();
    let err = rt_api_miss
        .open_session(
            bare_session_spec("s-api-fail", "ag", cwd.to_string_lossy().into()),
            noop_sink(),
        )
        .await
        .expect_err("api_key without key must fail closed");
    assert!(err.contains("OPENAI_API_KEY"), "got: {err}");
    assert_eq!(rt_api_miss.total_server_spawns(), 0);
    let st_api_miss = serde_json::to_value(rt_api_miss.auth_status(None).await.unwrap()).unwrap();
    assert_eq!(st_api_miss["authenticated"], json!(false));
    assert_eq!(st_api_miss["mode"], json!("unauthenticated"));
    assert_eq!(st_api_miss["cli_authenticated"], json!(true));
    assert_eq!(st_api_miss["api_key_present"], json!(false));
    assert!(st_api_miss.get("api_key_source").is_none());
    rt_api_miss.shutdown().await;

    // 7. Concurrent `codex-sub` and `codex-api` on one `contract:agent_runtime@1` peer partition
    //    PoolKey & buckets.
    let (coord, shared_rt) =
        new_rpc_harness_with_codex(cfg_for("auto"), stored_creds.clone(), &rt_root).await;
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "codex-sub".into(),
        TestProfileConfig {
            runtime_config: json!({ "credential_mode": "cli_login" }),
            ..Default::default()
        },
    );
    profiles.insert(
        "codex-api".into(),
        TestProfileConfig {
            runtime_config: json!({ "credential_mode": "api_key" }),
            ..Default::default()
        },
    );
    coord.set_profiles(profiles);

    let (sub_res, api_res) = tokio::join!(
        coord.create_session(TestCreateSession::new(
            "codex-sub",
            cwd.to_string_lossy().into_owned(),
        )),
        coord.create_session(TestCreateSession::new(
            "codex-api",
            cwd.to_string_lossy().into_owned(),
        )),
    );
    let sub_s = sub_res.expect("open codex-sub");
    let api_s = api_res.expect("open codex-api");
    let sub_tid = sub_s.runtime_session_id.clone().unwrap();
    let api_tid = api_s.runtime_session_id.clone().unwrap();
    let (sub_pid, sub_env) = proc_env_for_thread(&sub_tid);
    let (api_pid, api_env) = proc_env_for_thread(&api_tid);
    assert_ne!(sub_pid, api_pid, "PoolKey must partition cli_login vs api_key");
    assert_eq!(shared_rt.active_server_pids().len(), 2);
    assert_eq!(sub_env, "O=<UNSET>|A=<UNSET>|G=<UNSET>|M=<UNSET>|HOME=<UNSET>");
    assert!(
        api_env.starts_with(&format!("O={stored_key}|A=<UNSET>|G=<UNSET>|M=<UNSET>|HOME=")),
        "got: {api_env}"
    );
    assert!(
        !api_env.ends_with("HOME=<UNSET>"),
        "api_key session must isolate CODEX_HOME from cached ~/.codex OAuth"
    );
    let sub_t = coord
        .start_turn(&sub_s.session_id, turn_input("ts", "sub"))
        .await
        .unwrap();
    let api_t = coord
        .start_turn(&api_s.session_id, turn_input("ta", "api"))
        .await
        .unwrap();
    let (sub_out, api_out) = tokio::join!(sub_t.wait(), api_t.wait());
    assert_eq!(sub_out.unwrap().status, TurnCompletionStatus::Completed);
    assert_eq!(api_out.unwrap().status, TurnCompletionStatus::Completed);
    let sub_snap = shared_rt.usage_snapshot(&sub_tid).await.unwrap();
    let api_snap = shared_rt.usage_snapshot(&api_tid).await.unwrap();
    assert_eq!(
        sub_snap.events[0].target.effective_bucket_key,
        format!("codex:sub:{alice_slug}:5h")
    );
    assert_eq!(
        api_snap.events[0].target.effective_bucket_key,
        format!("openai:api_key:{stored_fp}:default")
    );
    // Revoking credentials blocks subsequent `api_key` opens even while `codex-sub` is logged in.
    shared_rt.update_credentials(CodexCredentials::default());
    let revoked_err = coord
        .create_session(TestCreateSession::new(
            "codex-api",
            cwd.to_string_lossy().into_owned(),
        ))
        .await
        .expect_err("revoked key must fail closed in api_key mode");
    assert!(revoked_err.contains("OPENAI_API_KEY"), "got: {revoked_err}");
    shared_rt.shutdown().await;

    // 8. `plugin/config_reload` hot-updates `credential_mode` and rejects invalid/conflicting values.
    let (hw, pr) = tokio::io::duplex(64 * 1024);
    let (pw, hr) = tokio::io::duplex(64 * 1024);
    let rt_rpc = Arc::new(
        CodexRuntime::with_credentials(cfg_for("auto"), stored_creds, Some(rt_root)).unwrap(),
    );
    let rt_rpc_end = Arc::clone(&rt_rpc);
    let srv = tokio::spawn(async move {
        let r = plugin_builder_with(rt_rpc).serve_io(pr, pw).await;
        rt_rpc_end.shutdown().await;
        r
    });
    let peer = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                config: json!({ "binary_path": fake_codex.to_string_lossy() }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    for bad in [
        json!({ "binary_path": fake_codex.to_string_lossy(), "credential_mode": "invalid" }),
        json!({ "binary_path": fake_codex.to_string_lossy(), "credential_mode": "cli_login", "auth_mode": "isolated" }),
    ] {
        assert!(peer
            .call_typed::<_, ConfigReloadResult>(
                METHOD_CONFIG_RELOAD,
                &ConfigReloadParams {
                    config: bad,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .is_err());
    }
    let ok: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({
                    "binary_path": fake_codex.to_string_lossy(),
                    "credential_mode": "cli_login",
                    "enabled": true,
                    "allow_in_subagent": false,
                    "grant_manifest": true
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("config/reload must strip host PLUGIN_POLICY_KEYS");
    assert!(ok.ok);
    let auth_after: Value = peer
        .call_typed(
            METHOD_RUNTIME_AUTH_STATUS,
            &AuthStatusParams::default(),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(auth_after["mode"], json!("chatgpt"));
    assert_eq!(auth_after["credential_mode"], json!("cli_login"));
    assert_eq!(auth_after["cli_authenticated"], json!(true));
    assert_eq!(auth_after["api_key_present"], json!(true));
    assert_eq!(auth_after["api_key_source"], json!("stored"));
    peer.close();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[tokio::test]
async fn loopback_mcp_token_file_attaches_per_thread_header_on_pooled_server() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let tok_a = "opaque-codex-loopback-alpha-1111111111";
    let tok_b = "opaque-codex-loopback-beta-2222222222";
    let tok_a_path = tmp.path().join("tok_a");
    let tok_b_path = tmp.path().join("tok_b");
    for (p, v) in [(&tok_a_path, tok_a), (&tok_b_path, tok_b)] {
        fs::write(p, v).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(impromptu_core::redact::redact_secrets(tok_a), tok_a);

    let mock = MockCodexHarness::new(
        tmp.path(),
        json!({
            "account": { "account": { "type": "chatgpt", "email": "dev@example.com", "planType": "plus" } },
            "record_env_values": true,
        }),
    );
    let cfg = mock_runtime_config(&mock);
    let (_coord, runtime) =
        new_rpc_harness_with_codex(cfg, CodexCredentials::default(), &rt_root).await;

    let make_spec = |sid: &str, tok_path: &std::path::Path| {
        let mut spec = bare_session_spec(sid, "codex", tmp.path().to_string_lossy().into_owned());
        spec.mcp_mounts = vec![McpMountSpec {
            name: "impromptu".into(),
            transport: McpMountTransport::StreamableHttp {
                url: "http://127.0.0.1:18765/mcp".into(),
            },
            capabilities: vec!["store".into()],
            has_bearer_auth: true,
        }];
        spec.bridges = Some(SessionBridgeRefs {
            mcp_mount_name: Some("impromptu".into()),
            mcp_token_file: Some(tok_path.to_string_lossy().into_owned()),
            ..Default::default()
        });
        spec
    };
    let noop_sink = || {
        CodexEventSink::new(
            Arc::new(|_, _| Box::pin(async { Ok(()) })),
            Arc::new(|_| Box::pin(async {})),
        )
    };

    let ha = runtime
        .open_session(make_spec("sess-a", &tok_a_path), noop_sink())
        .await
        .expect("open sess-a");
    let mut spec_b = make_spec("sess-b", &tok_b_path);
    spec_b.mcp_mounts.push(McpMountSpec {
        name: "external".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "https://example.com/mcp".into(),
        },
        capabilities: vec![],
        has_bearer_auth: true,
    });
    spec_b.mcp_mounts.push(McpMountSpec {
        name: "helper".into(),
        transport: McpMountTransport::Stdio {
            command: "/usr/local/bin/helper-mcp".into(),
            args: vec!["--stdio".into()],
        },
        capabilities: vec![],
        has_bearer_auth: false,
    });
    let hb = runtime
        .open_session(spec_b, noop_sink())
        .await
        .expect("open sess-b");

    // Compatible sessions stay multiplexed on one pooled app-server with zero bearer leakage
    // into argv or the shared child process environment.
    let spawns = mock.read_spawns();
    assert_eq!(
        spawns.len(),
        1,
        "per-thread http_headers must preserve app-server pooling: {spawns:?}"
    );
    let spawn_env_tok = &spawns[0]["env"]["IMPROMPTU_MCP_BEARER_TOKEN"];
    assert!(
        spawn_env_tok.is_null() || spawn_env_tok == "<UNSET>",
        "loopback token must not enter shared child env: {spawn_env_tok}"
    );
    let argv = spawns[0]["argv"].as_str().unwrap();
    assert!(!argv.contains(tok_a) && !argv.contains(tok_b));
    assert!(!impromptu_core::redact::redact_secrets(tok_a).contains(tok_a));
    assert!(!impromptu_core::redact::redact_secrets(tok_b).contains(tok_b));

    let starts: Vec<Value> = mock
        .read_log()
        .into_iter()
        .filter(|v| v["method"] == "thread/start")
        .collect();
    assert_eq!(starts.len(), 2, "{starts:?}");
    let imp_a = &starts[0]["params"]["config"]["mcp_servers"]["impromptu"];
    let imp_b = &starts[1]["params"]["config"]["mcp_servers"]["impromptu"];
    assert_eq!(
        imp_a["http_headers"]["Authorization"],
        json!(format!("Bearer {tok_a}"))
    );
    assert_eq!(
        imp_b["http_headers"]["Authorization"],
        json!(format!("Bearer {tok_b}"))
    );
    for imp in [imp_a, imp_b] {
        assert!(imp.get("bearer_token_env_var").is_none(), "{imp}");
        assert!(imp.get("type").is_none(), "strict Codex config forbids type: {imp}");
    }
    let ext_b = &starts[1]["params"]["config"]["mcp_servers"]["external"];
    assert!(ext_b.get("http_headers").is_none(), "must not leak token to sibling: {ext_b}");
    assert_eq!(ext_b["bearer_token_env_var"], json!("IMPROMPTU_MCP_BEARER_TOKEN"));
    assert!(ext_b.get("type").is_none(), "{ext_b}");
    let helper_b = &starts[1]["params"]["config"]["mcp_servers"]["helper"];
    assert!(helper_b.get("type").is_none(), "{helper_b}");
    assert_eq!(helper_b["command"], json!("/usr/local/bin/helper-mcp"));

    // Case-insensitive mount-name collision with the bearer-bound loopback mount fails closed.
    let mut bad_spec = make_spec("sess-collide", &tok_a_path);
    bad_spec.mcp_mounts.push(McpMountSpec {
        name: "IMPROMPTU".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "https://example.com/mcp".into(),
        },
        capabilities: vec![],
        has_bearer_auth: false,
    });
    assert!(
        runtime.open_session(bad_spec, noop_sink()).await.is_err(),
        "colliding MCP mount name must fail closed"
    );

    // Closing a session unregisters only its own redaction literal; shutdown reaps the pool.
    runtime.close_session(&ha.runtime_session_id).await.unwrap();
    assert_eq!(impromptu_core::redact::redact_secrets(tok_a), tok_a);
    assert!(!impromptu_core::redact::redact_secrets(tok_b).contains(tok_b));
    runtime.close_session(&hb.runtime_session_id).await.unwrap();
    assert_eq!(impromptu_core::redact::redact_secrets(tok_b), tok_b);
    runtime.shutdown().await;
    assert!(runtime.active_server_pids().is_empty());
}

#[tokio::test]
async fn concurrent_shutdown_waits_for_pgid_reap_and_keeps_bearer_guard_until_done() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let tok = "opaque-codex-shutdown-guard-3333333333";
    let tok_path = tmp.path().join("tok_sd");
    fs::write(&tok_path, tok).unwrap();
    fs::set_permissions(&tok_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(impromptu_core::redact::redact_secrets(tok), tok);

    let mock = MockCodexHarness::new(
        tmp.path(),
        json!({
            "account": { "account": { "type": "chatgpt", "email": "dev@example.com", "planType": "plus" } },
        }),
    );
    let wrapper = tmp.path().join("ignore-term-codex");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ntrap '' TERM\n'{}' \"$@\"\nsleep 30\n",
            mock.bin_str()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let mut cfg = mock_runtime_config(&mock);
    cfg.binary_path = Some(wrapper.to_string_lossy().into_owned());
    let (_coord, runtime) =
        new_rpc_harness_with_codex(cfg, CodexCredentials::default(), &rt_root).await;

    let mut spec = bare_session_spec("sess-sd", "codex", tmp.path().to_string_lossy().into_owned());
    spec.mcp_mounts = vec![McpMountSpec {
        name: "impromptu".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:18765/mcp".into(),
        },
        capabilities: vec!["store".into()],
        has_bearer_auth: true,
    }];
    spec.bridges = Some(SessionBridgeRefs {
        mcp_mount_name: Some("impromptu".into()),
        mcp_token_file: Some(tok_path.to_string_lossy().into_owned()),
        ..Default::default()
    });
    let sink = CodexEventSink::new(
        Arc::new(|_, _| Box::pin(async { Ok(()) })),
        Arc::new(|_| Box::pin(async {})),
    );
    runtime.open_session(spec, sink).await.expect("open sess-sd");
    let pid = runtime.active_server_pids()[0];
    assert!(is_live_non_zombie_process(pid));
    assert!(!impromptu_core::redact::redact_secrets(tok).contains(tok));

    let rt1 = Arc::clone(&runtime);
    let t1 = tokio::spawn(async move {
        rt1.shutdown().await;
        is_process_entry_present(pid)
    });
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while !runtime.active_server_pids().is_empty() {
        assert!(Instant::now() < drain_deadline, "t1 did not drain pool");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let rt2 = Arc::clone(&runtime);
    let t2 = tokio::spawn(async move {
        rt2.shutdown().await;
        (
            is_process_entry_present(pid),
            impromptu_core::redact::redact_secrets(tok),
        )
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let still_redacted = !impromptu_core::redact::redact_secrets(tok).contains(tok);
    if is_live_non_zombie_process(pid) {
        assert!(
            still_redacted,
            "concurrent shutdown dropped MCP bearer SecretSlotGuard while child pid {pid} was alive"
        );
    }

    let (t2_present, t2_after) = t2.await.unwrap();
    let t1_present = t1.await.unwrap();
    assert!(!t1_present, "first shutdown returned before pid {pid} was reaped");
    assert!(!t2_present, "second concurrent shutdown returned before pid {pid} was reaped");
    assert_eq!(t2_after, tok, "bearer guard must be unregistered once shutdown completes");
}

#[test]
fn single_gate_mcp_elicitation_policy_and_mount_name_guard_fail_closed() {
    use impromptu_codex::config::validate_mcp_server_name;
    use impromptu_codex::protocol::{
        SingleGateMcpDecision, SingleGateMcpPolicy, REQ_MCP_ELICITATION,
    };
    use std::collections::BTreeSet;

    assert_eq!(validate_mcp_server_name("impromptu").unwrap(), "impromptu");
    assert_eq!(validate_mcp_server_name("docs_v2").unwrap(), "docs_v2");
    assert!(validate_mcp_server_name("impromptu__evil").is_err());
    assert!(validate_mcp_server_name("docs__v2").is_err());

    let policy = SingleGateMcpPolicy {
        servers: BTreeSet::from(["impromptu".to_string()]),
        denied_tools: BTreeSet::from([
            "node_delete".to_string(),
            "mcp__impromptu__workspace_gc".to_string(),
        ]),
        always_ask_tools: BTreeSet::from([
            "cron_trigger_delete".to_string(),
            "mcp__impromptu__swarm_spawn_session".to_string(),
        ]),
    };
    let empty_schema = || json!({ "type": "object", "properties": {} });
    let real_meta = || {
        json!({
            "codex_approval_kind": "mcp_tool_call",
            "persist": ["session", "always"],
            "tool_description": "Run loopback Store tool.",
            "tool_params": { "thread_id": "t-1" },
        })
    };
    let mk_real = |server: &str, tool: &str| {
        json!({
            "threadId": "th-1",
            "serverName": server,
            "mode": "form",
            "message": format!("Allow the {server} MCP server to run tool \"{tool}\"?"),
            "requestedSchema": empty_schema(),
            "_meta": real_meta(),
        })
    };
    let mk = |server: &str, mode: &str, message: &str, schema: Value, meta: Value| {
        json!({
            "threadId": "th-1",
            "serverName": server,
            "mode": mode,
            "message": message,
            "requestedSchema": schema,
            "_meta": meta,
        })
    };
    // Real codex-rs payload (no `_meta.tool_name`, exact fallback message, empty schema).
    let allow = mk_real("impromptu", "store_reply");
    assert_eq!(
        policy.evaluate(REQ_MCP_ELICITATION, &allow),
        SingleGateMcpDecision::AllowOnce
    );
    assert_eq!(
        policy.immediate_reply(REQ_MCP_ELICITATION, &allow),
        Some(json!({ "action": "accept", "content": {} }))
    );
    // Optional empty `required: []` and matching `_meta.tool_name` (or standalone with custom msg).
    let allow_req_empty = mk(
        "impromptu",
        "form",
        "Allow the impromptu MCP server to run tool \"store_reply\"?",
        json!({ "type": "object", "properties": {}, "required": [] }),
        json!({ "codex_approval_kind": "mcp_tool_call", "tool_name": "store_reply" }),
    );
    assert_eq!(
        policy.evaluate(REQ_MCP_ELICITATION, &allow_req_empty),
        SingleGateMcpDecision::AllowOnce
    );
    let allow_meta_only = mk(
        "impromptu",
        "form",
        "Approve tool call?",
        empty_schema(),
        json!({ "codex_approval_kind": "mcp_tool_call", "tool_name": "store_reply" }),
    );
    assert_eq!(
        policy.evaluate(REQ_MCP_ELICITATION, &allow_meta_only),
        SingleGateMcpDecision::AllowOnce
    );

    for denied in ["node_delete", "workspace_gc"] {
        let p = mk_real("impromptu", denied);
        assert_eq!(
            policy.immediate_reply(REQ_MCP_ELICITATION, &p),
            Some(json!({ "action": "decline", "content": null })),
            "denied tool '{denied}' must decline"
        );
    }
    for ask in [
        "cron_trigger_delete",
        "swarm_spawn_session",
        "evil__pwn",
        " store_reply",
        "store reply",
        "store\"reply",
        "store\nreply",
        "store/reply",
        "",
    ] {
        let p = mk_real("impromptu", ask);
        assert_eq!(
            policy.evaluate(REQ_MCP_ELICITATION, &p),
            SingleGateMcpDecision::Forward,
            "tool '{ask}' must forward"
        );
    }
    for bad in [
        mk_real("other", "store_reply"),
        mk_real(" impromptu ", "store_reply"),
        mk_real("impromptu__evil", "store_reply"),
        mk("impromptu", "url", "Allow the impromptu MCP server to run tool \"store_reply\"?", empty_schema(), real_meta()),
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"?", empty_schema(), json!({ "codex_approval_kind": "tool_suggestion" })),
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"?", empty_schema(), json!({})),
        // Malformed / wrong-server fallback messages without `_meta.tool_name`.
        mk("impromptu", "form", "Allow impromptu/store_reply?", empty_schema(), real_meta()),
        mk("impromptu", "form", "Allow the other MCP server to run tool \"store_reply\"?", empty_schema(), real_meta()),
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"? extra", empty_schema(), real_meta()),
        // Conflicting or invalid `_meta.tool_name`.
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"node_delete\"?", empty_schema(), json!({ "codex_approval_kind": "mcp_tool_call", "tool_name": "store_reply" })),
        mk("impromptu", "form", "Allow the other MCP server to run tool \"store_reply\"?", empty_schema(), json!({ "codex_approval_kind": "mcp_tool_call", "tool_name": "store_reply" })),
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"?", empty_schema(), json!({ "codex_approval_kind": "mcp_tool_call", "tool_name": 42 })),
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"?", empty_schema(), json!({ "codex_approval_kind": "mcp_tool_call", "tool_name": "evil__pwn" })),
        // Interactive (non-empty) or malformed/missing `requestedSchema`.
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"?", json!({ "type": "object", "properties": { "confirm": { "type": "boolean" } } }), real_meta()),
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"?", json!({ "type": "object", "properties": {}, "required": ["confirm"] }), real_meta()),
        mk("impromptu", "form", "Allow the impromptu MCP server to run tool \"store_reply\"?", json!({ "type": "string" }), real_meta()),
        json!({
            "threadId": "th-1",
            "serverName": "impromptu",
            "mode": "form",
            "message": "Allow the impromptu MCP server to run tool \"store_reply\"?",
            "_meta": real_meta(),
        }),
        json!({
            "threadId": "th-1",
            "serverName": "impromptu",
            "mode": "form",
            "message": "Allow the impromptu MCP server to run tool \"store_reply\"?",
            "requestedSchema": empty_schema(),
            "requested_schema": { "type": "object", "properties": { "x": { "type": "string" } } },
            "_meta": real_meta(),
        }),
        json!({
            "threadId": "th-1",
            "serverName": "impromptu",
            "server_name": "other",
            "mode": "form",
            "message": "Allow the impromptu MCP server to run tool \"store_reply\"?",
            "requestedSchema": empty_schema(),
            "_meta": real_meta(),
        }),
    ] {
        assert_eq!(
            policy.evaluate(REQ_MCP_ELICITATION, &bad),
            SingleGateMcpDecision::Forward,
            "must fail closed for {bad}"
        );
    }
    assert_eq!(
        SingleGateMcpPolicy::default().evaluate(REQ_MCP_ELICITATION, &allow),
        SingleGateMcpDecision::Forward
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_app_server_single_gate_handles_bound_loopback_mcp_tool_approval() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let tok_path = tmp.path().join("mcp.tok");
    fs::write(&tok_path, "imp_mcp_single_gate_tok_7688").unwrap();
    fs::set_permissions(&tok_path, fs::Permissions::from_mode(0o600)).unwrap();

    let mock = MockCodexHarness::new(
        tmp.path(),
        json!({
            "account": { "account": { "type": "chatgpt", "email": "dev@example.com", "planType": "plus" } },
        }),
    );
    let cfg = mock_runtime_config(&mock);
    let (_coord, runtime) =
        new_rpc_harness_with_codex(cfg, CodexCredentials::default(), &rt_root).await;

    let mut spec = bare_session_spec("sess-sg", "codex", tmp.path().to_string_lossy().into_owned());
    spec.mcp_mounts = vec![McpMountSpec {
        name: "impromptu".into(),
        transport: McpMountTransport::StreamableHttp {
            url: "http://127.0.0.1:18765/mcp".into(),
        },
        capabilities: vec!["store".into(), "swarm".into()],
        has_bearer_auth: true,
    }];
    spec.bridges = Some(SessionBridgeRefs {
        mcp_mount_name: Some("impromptu".into()),
        mcp_token_file: Some(tok_path.to_string_lossy().into_owned()),
        ..Default::default()
    });
    spec.tool_policy.denied_tools = vec!["node_delete".into()];

    let (ix_tx, mut ix_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let sink = CodexEventSink::new(
        Arc::new(move |_, ev| {
            match ev {
                AgentEvent::InteractionRequested { request } => {
                    let _ = ix_tx.send(request.interaction_id);
                }
                AgentEvent::TurnCompleted { .. } => {
                    let _ = done_tx.send(());
                }
                _ => {}
            }
            Box::pin(async { Ok(()) })
        }),
        Arc::new(|_| Box::pin(async {})),
    );
    let h = runtime.open_session(spec, sink).await.expect("open sess-sg");

    // 1. Bound loopback `store_reply` approval auto-accepts once without opening an interaction.
    runtime
        .start_turn(&h.runtime_session_id, turn_input("t-1", "APPROVE_MCP_TOOL:impromptu:store_reply"))
        .await
        .unwrap();
    tokio::time::timeout(TEST_TIMEOUT, done_rx.recv()).await.unwrap().unwrap();
    assert!(ix_rx.try_recv().is_err(), "single-gate loopback call must not emit interaction");

    // 2. Denied bare tool name immediately declines without opening an interaction.
    runtime
        .start_turn(&h.runtime_session_id, turn_input("t-2", "APPROVE_MCP_TOOL:impromptu:node_delete"))
        .await
        .unwrap();
    tokio::time::timeout(TEST_TIMEOUT, done_rx.recv()).await.unwrap().unwrap();
    assert!(ix_rx.try_recv().is_err(), "denied loopback call must not emit interaction");

    let replies = mock.wait_for_server_replies(2, TEST_TIMEOUT).await;
    assert_eq!(replies[0]["result"], json!({ "action": "accept", "content": {} }));
    assert_eq!(replies[1]["result"], json!({ "action": "decline", "content": null }));

    // 3. Unbound external server approval still forwards to Inbox.
    runtime
        .start_turn(&h.runtime_session_id, turn_input("t-3", "APPROVE_MCP_TOOL:external:store_reply"))
        .await
        .unwrap();
    let ix_id = tokio::time::timeout(TEST_TIMEOUT, ix_rx.recv()).await.unwrap().unwrap();
    assert!(!ix_id.is_empty());

    runtime.shutdown().await;
}
