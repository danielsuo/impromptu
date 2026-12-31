//! Pooled native `codex app-server` JSON-RPC 2.0 transport over stdio with `ChildProcessGroup`
//! supervision, scrubbed environment + scoped secret injection, exponential restart backoff,
//! non-blocking request-ID and `(thread_id, turn_id)` correlation, and `[contracts] agent_runtime = 1` driver.

use crate::auth::{
    attach_session_mcp_bearer, bucket_key_list, build_codex_auth_status, missing_api_key_error,
    missing_cli_login_error, AttachedMcpBearer, CodexCliProbe, PoolKey, AUTH_PROBE_TIMEOUT_MS,
    DECLARED_CHILD_SECRET_ENVS,
};
pub use crate::auth::{CodexAuthStatus, CodexCredentials};
use crate::bridge::{
    default_key_fp8_host_salt, AgentEventSink, ApiKeySource, EffectiveCredentialMode,
};
use crate::config::{
    build_app_server_args, cli_login_isolated_conflict_error, codex_config_schema,
    default_codex_preset, effective_auth_mode, prepare_api_key_codex_home_env,
    prepare_codex_home_env, CodexAuthMode, CodexCredentialMode, CodexHomeEnv, CodexReasoningEffort,
    CodexRuntimeConfig, MCP_BEARER_TOKEN_ENV, OPENAI_API_KEY_ENV,
};
use crate::epoch_now_ms;
use crate::protocol::{
    build_initialize_params, build_thread_fork_params, build_thread_resume_params,
    build_thread_rollback_params, build_thread_start_params, build_turn_interrupt_params,
    build_turn_start_params, build_turn_steer_params, classify_codex_error, encode_jsonrpc_error,
    encode_jsonrpc_notification, encode_jsonrpc_request, encode_jsonrpc_result, extract_thread_id,
    extract_turn_id, format_server_interaction_reply, map_streaming_notification,
    parse_inbound_jsonrpc, parse_server_interaction, parse_thread_open_response,
    parse_turn_completion, parse_turn_start_response, CodexServerInteractionKind, InboundJsonRpc,
    ThreadParamsInput, METHOD_CODEX_ACCOUNT_READ, METHOD_CODEX_INITIALIZE,
    METHOD_CODEX_RATE_LIMITS_READ, METHOD_CODEX_THREAD_FORK, METHOD_CODEX_THREAD_RESUME,
    METHOD_CODEX_THREAD_ROLLBACK, METHOD_CODEX_THREAD_START, METHOD_CODEX_THREAD_UNSUBSCRIBE,
    METHOD_CODEX_TURN_INTERRUPT, METHOD_CODEX_TURN_START, METHOD_CODEX_TURN_STEER,
    NOTIFY_ACCOUNT_UPDATED, NOTIFY_CODEX_ERROR, NOTIFY_CODEX_INITIALIZED,
    NOTIFY_RATE_LIMITS_UPDATED, NOTIFY_SERVER_REQUEST_RESOLVED, NOTIFY_THREAD_STARTED,
    NOTIFY_TOKEN_USAGE_UPDATED, NOTIFY_TURN_COMPLETED, NOTIFY_TURN_STARTED,
};
use crate::usage::{
    build_session_usage_event, build_turn_usage_report, diff_cumulative_token_usage,
    map_rate_limits_to_quota, parse_codex_account, parse_codex_rate_limits,
    parse_codex_token_usage, resolve_codex_credential, CodexAccountInfo, CodexAuthKind,
    CodexRateLimitsEnvelope, CredentialResolveInput, ParsedCodexTokenUsage, TurnUsageInput,
    CODEX_RUNTIME_ID, OPENAI_PROVIDER_FAMILY,
};
use impromptu_core::agent::wire::{
    AgentCapabilities, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, AgentUsageEvent,
    CancelReason, CredentialBinding, DisjointTokenUsage, InteractionDecision, QuotaProfile,
    QuotaSnapshot, RuntimeSessionHandle, RuntimeUsageSnapshot, SessionCheckpoint, SessionIsolation,
    SessionOpenMode, SteerInput, TurnFailure, TurnInput, UsageContextTier,
};
use crate::child::{inject_scoped_std_child_env, scrub_std_child_env, ChildProcessGroup};
use impromptu_core::tool::ChildStdio;
use impromptu_core::lock_or_recover;
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcId};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};

const OUTBOUND_CHANNEL_CAP: usize = 512;
const MAX_STDOUT_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;
const MAX_STDERR_TAIL_BYTES: usize = 16 * 1024;
const MAX_INTERRUPT_TIMEOUT_MS: u64 = 5_000;
const MAX_CLOSE_RPC_TIMEOUT_MS: u64 = 1_500;
const SHUTDOWN_GRACE_MS: u64 = 250;

/// Reads a single newline-delimited line capping retained bytes at `max_bytes`.
///
/// When `truncate_overflow` is `false` (JSON-RPC stdout), exceeding `max_bytes` fails closed with
/// an I/O error instead of growing memory unboundedly. When `true` (diagnostic stderr), overflow
/// bytes are discarded up to the next `\n`.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    truncate_overflow: bool,
) -> std::io::Result<Option<String>> {
    buf.clear();
    let mut saw_any = false;
    let mut overflowing = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if !saw_any {
                return Ok(None);
            }
            break;
        }
        saw_any = true;
        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
            if !overflowing {
                let remaining = max_bytes.saturating_sub(buf.len());
                if pos > remaining {
                    if !truncate_overflow {
                        reader.consume(pos + 1);
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("codex app-server frame exceeded {max_bytes} bytes"),
                        ));
                    }
                    buf.extend_from_slice(&chunk[..remaining]);
                } else {
                    buf.extend_from_slice(&chunk[..pos]);
                }
            }
            reader.consume(pos + 1);
            break;
        }
        let n = chunk.len();
        if !overflowing {
            let remaining = max_bytes.saturating_sub(buf.len());
            if n > remaining {
                if !truncate_overflow {
                    reader.consume(n);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("codex app-server frame exceeded {max_bytes} bytes"),
                    ));
                }
                buf.extend_from_slice(&chunk[..remaining]);
                overflowing = true;
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        reader.consume(n);
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(buf).into_owned()))
}

#[derive(Debug, Default)]
struct BackoffState {
    consecutive_failures: u32,
    last_failure_at: Option<Instant>,
}

impl BackoffState {
    fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_failure_at = Some(Instant::now());
    }

    fn reset(&mut self) {
        self.consecutive_failures = 0;
        self.last_failure_at = None;
    }

    fn check_and_remaining_delay(
        &self,
        cfg: &CodexRuntimeConfig,
    ) -> Result<Option<Duration>, String> {
        if self.consecutive_failures == 0 {
            return Ok(None);
        }
        if self.consecutive_failures > cfg.max_restart_attempts {
            return Err(format!(
                "codex app-server exceeded max_restart_attempts ({}) after {} consecutive failures",
                cfg.max_restart_attempts, self.consecutive_failures
            ));
        }
        let target = Duration::from_millis(cfg.backoff_for_attempt_ms(self.consecutive_failures));
        let elapsed = self.last_failure_at.map(|t| t.elapsed()).unwrap_or(target);
        Ok(target.checked_sub(elapsed).filter(|d| !d.is_zero()))
    }
}

#[derive(Debug, Default, Clone)]
struct ServerAccountState {
    account: Option<CodexAccountInfo>,
    rate_limits: Option<CodexRateLimitsEnvelope>,
    rate_limits_ts_ms: i64,
}

struct PendingInteraction {
    rpc_id: RpcId,
    thread_id: String,
    kind: CodexServerInteractionKind,
}

enum DispatchItem {
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: RpcId,
        method: String,
        params: Value,
    },
    ConnectionClosed {
        conn_id: u64,
        reason: String,
    },
}

type PendingCallMap = Mutex<HashMap<RpcId, oneshot::Sender<Result<Value, RpcError>>>>;

/// One supervised `codex app-server` subprocess and its full-duplex JSON-RPC 2.0 stdio transport.
struct AppServerConn {
    conn_id: u64,
    key: PoolKey,
    api_key_scope: Option<String>,
    pid: u32,
    alive: AtomicBool,
    next_rpc_id: AtomicU64,
    tx_out: mpsc::Sender<String>,
    pending_calls: PendingCallMap,
    pending_interactions: Mutex<HashMap<String, PendingInteraction>>,
    rpc_to_interaction: Mutex<HashMap<RpcId, String>>,
    attached_threads: Mutex<BTreeSet<String>>,
    account_state: Mutex<ServerAccountState>,
    stderr_tail: Mutex<String>,
    child: Mutex<Option<ChildProcessGroup>>,
}

impl AppServerConn {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    async fn send_line(&self, line: String) -> Result<(), String> {
        if !self.is_alive() {
            return Err("codex app-server is disconnected".into());
        }
        self.tx_out
            .send(line)
            .await
            .map_err(|_| "codex app-server stdin closed".to_string())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let line = encode_jsonrpc_notification(method, params)?;
        self.send_line(line).await
    }

    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if !self.is_alive() {
            return Err(format!(
                "codex app-server call '{method}' failed: server is disconnected"
            ));
        }
        let id = RpcId::Int(self.next_rpc_id.fetch_add(1, Ordering::Relaxed));
        let line = encode_jsonrpc_request(&id, method, params)?;
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = lock_or_recover(&self.pending_calls);
            // Re-check `alive` under `pending_calls` lock so a call can never insert after crash
            // teardown drained `pending_calls`.
            if !self.is_alive() {
                return Err(format!(
                    "codex app-server call '{method}' failed: server exited"
                ));
            }
            pending.insert(id.clone(), tx);
        }
        if let Err(err) = self.tx_out.send(line).await {
            lock_or_recover(&self.pending_calls).remove(&id);
            let _ = err;
            return Err(format!(
                "codex app-server call '{method}' failed: stdin writer closed"
            ));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(rpc_err))) => Err(format!(
                "codex app-server '{method}' error ({:?}): {}",
                rpc_err.code,
                impromptu_core::redact::redact_secrets(&rpc_err.message)
            )),
            Ok(Err(_)) => Err(format!(
                "codex app-server '{method}' failed: server disconnected before replying"
            )),
            Err(_) => {
                lock_or_recover(&self.pending_calls).remove(&id);
                Err(format!(
                    "codex app-server '{method}' timed out after {}ms",
                    timeout.as_millis()
                ))
            }
        }
    }

    async fn reply_interaction(
        &self,
        expected_thread_id: &str,
        interaction_id: &str,
        decision: &InteractionDecision,
    ) -> Result<(), String> {
        let pending = {
            let mut map = lock_or_recover(&self.pending_interactions);
            match map.get(interaction_id) {
                None => {
                    return Err(format!("unknown or expired interaction '{interaction_id}'"));
                }
                Some(entry) if entry.thread_id != expected_thread_id => {
                    return Err(format!(
                        "interaction '{interaction_id}' does not belong to Codex session '{expected_thread_id}'"
                    ));
                }
                Some(_) => {}
            }
            let entry = map
                .remove(interaction_id)
                .ok_or_else(|| format!("unknown or expired interaction '{interaction_id}'"))?;
            lock_or_recover(&self.rpc_to_interaction).remove(&entry.rpc_id);
            entry
        };
        let payload = format_server_interaction_reply(&pending.kind, decision);
        let line = encode_jsonrpc_result(&pending.rpc_id, payload)?;
        self.send_line(line).await
    }

    /// Auto-responds to all pending server-initiated interactive RPCs on `thread_id` with a
    /// fail-closed [`InteractionDecision::cancelled`] reply (matching `InboxBroker::cancel_session`
    /// and Codex `app-server` v2 `"cancel"` teardown semantics) so interrupting, closing, or
    /// shutting down a session never leaves the pooled server blocked or diverges on task ordering.
    async fn fail_close_thread_interactions(&self, thread_id: &str, reason: &str) {
        let drained: Vec<(String, PendingInteraction)> = {
            let mut map = lock_or_recover(&self.pending_interactions);
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, p)| p.thread_id == thread_id)
                .map(|(id, _)| id.clone())
                .collect();
            let mut rpc_idx = lock_or_recover(&self.rpc_to_interaction);
            ids.into_iter()
                .filter_map(|id| {
                    let p = map.remove(&id)?;
                    rpc_idx.remove(&p.rpc_id);
                    Some((id, p))
                })
                .collect()
        };
        for (id, pending) in drained {
            let decision = InteractionDecision::cancelled(id, reason);
            let payload = format_server_interaction_reply(&pending.kind, &decision);
            if let Ok(line) = encode_jsonrpc_result(&pending.rpc_id, payload) {
                let _ = self.tx_out.send(line).await;
            }
        }
    }

    fn resolve_server_request_by_rpc_id(&self, rpc_id: &RpcId) {
        let maybe_iid = lock_or_recover(&self.rpc_to_interaction).remove(rpc_id);
        if let Some(iid) = maybe_iid {
            lock_or_recover(&self.pending_interactions).remove(&iid);
        }
    }

    fn append_stderr(&self, line: &str, creds: &CodexCredentials) {
        let scrubbed = creds.scrub_str(line);
        let mut tail = lock_or_recover(&self.stderr_tail);
        if !tail.is_empty() {
            tail.push('\n');
        }
        tail.push_str(&scrubbed);
        if tail.len() > MAX_STDERR_TAIL_BYTES {
            let excess = tail.len() - MAX_STDERR_TAIL_BYTES;
            let cut = tail
                .char_indices()
                .map(|(i, _)| i)
                .find(|&i| i >= excess)
                .unwrap_or(tail.len());
            tail.drain(..cut);
        }
    }

    fn stderr_summary(&self) -> Option<String> {
        let tail = lock_or_recover(&self.stderr_tail);
        let trimmed = tail.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    /// Marks the connection dead, drains all pending callers fail-closed, and kills + reaps the
    /// entire `ChildProcessGroup`. Returns `true` if this call performed the transition.
    fn terminate_and_reap(&self, reason: &str) -> bool {
        let was_alive = self.alive.swap(false, Ordering::AcqRel);
        let drained: Vec<oneshot::Sender<Result<Value, RpcError>>> = {
            let mut pending = lock_or_recover(&self.pending_calls);
            pending.drain().map(|(_, tx)| tx).collect()
        };
        for tx in drained {
            let _ = tx.send(Err(RpcError::new(RpcErrorCode::Upstream, reason)));
        }
        lock_or_recover(&self.pending_interactions).clear();
        lock_or_recover(&self.rpc_to_interaction).clear();

        if let Some(mut group) = lock_or_recover(&self.child).take() {
            group.kill_group();
            reap_child_group(group);
        }
        was_alive
    }

    async fn graceful_shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        let drained: Vec<oneshot::Sender<Result<Value, RpcError>>> = {
            let mut pending = lock_or_recover(&self.pending_calls);
            pending.drain().map(|(_, tx)| tx).collect()
        };
        for tx in drained {
            let _ = tx.send(Err(RpcError::new(
                RpcErrorCode::Upstream,
                "codex app-server shutting down",
            )));
        }
        lock_or_recover(&self.pending_interactions).clear();
        lock_or_recover(&self.rpc_to_interaction).clear();

        let maybe_group = lock_or_recover(&self.child).take();
        if let Some(mut group) = maybe_group {
            group.signal_term();
            let deadline = Instant::now() + Duration::from_millis(SHUTDOWN_GRACE_MS);
            loop {
                match group.try_wait() {
                    Ok(Some(_)) => {
                        group.disarm();
                        return;
                    }
                    Ok(None) if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    _ => {
                        group.kill_group();
                        let reap = tokio::task::spawn_blocking(move || group.wait());
                        let _ = tokio::time::timeout(Duration::from_secs(2), reap).await;
                        return;
                    }
                }
            }
        }
    }
}

impl Drop for AppServerConn {
    fn drop(&mut self) {
        if let Some(mut group) = lock_or_recover(&self.child).take() {
            group.kill_group();
            reap_child_group(group);
        }
    }
}

fn reap_child_group(mut group: ChildProcessGroup) {
    if let Ok(Some(_)) = group.try_wait() {
        group.disarm();
        return;
    }
    let _ = std::thread::Builder::new()
        .name("imp-codex-reap".into())
        .spawn(move || {
            let _ = group.wait();
            group.disarm();
        });
}

struct ActiveTurnState {
    impromptu_turn_id: String,
    codex_turn_id: Option<String>,
    turn_seq: u64,
    model: String,
    checkpoint_id: String,
    started_at: Instant,
    turn_id_tx: watch::Sender<Option<String>>,
    streamed_msg_items: BTreeSet<String>,
    streamed_thought_items: BTreeSet<String>,
    assistant_text: String,
    latest_usage: Option<ParsedCodexTokenUsage>,
    turn_baseline_total: Option<DisjointTokenUsage>,
    saw_long_context: bool,
    billed_usd: Option<f64>,
    shadow_usd: Option<f64>,
    last_error: Option<TurnFailure>,
}

#[derive(Default, Clone)]
struct SessionUsageLedger {
    session_id: String,
    totals: DisjointTokenUsage,
    billed_usd: f64,
    shadow_usd: f64,
    events: Vec<AgentUsageEvent>,
    quota_profiles: Vec<QuotaProfile>,
    quota_snapshots: Vec<QuotaSnapshot>,
}

impl SessionUsageLedger {
    fn to_snapshot(&self) -> RuntimeUsageSnapshot {
        RuntimeUsageSnapshot {
            session_id: (!self.session_id.is_empty()).then(|| self.session_id.clone()),
            totals: self.totals,
            billed_usd: self.billed_usd,
            shadow_usd: self.shadow_usd,
            events: self.events.clone(),
            quota_profiles: self.quota_profiles.clone(),
            quota_snapshots: self.quota_snapshots.clone(),
        }
    }
}

struct LiveSession {
    session_id: String,
    agent_id: String,
    thread_id: String,
    cwd: String,
    model: String,
    effort: CodexReasoningEffort,
    account_id: Option<String>,
    task_id: Option<String>,
    cfg: CodexRuntimeConfig,
    conn: Arc<AppServerConn>,
    sink: AgentEventSink,
    completed_turns: u64,
    turn_history: Vec<String>,
    active_turn: Option<ActiveTurnState>,
    mcp_bearer: AttachedMcpBearer,
}

enum RuntimeRoot {
    External(PathBuf),
    Ephemeral(Mutex<Option<tempfile::TempDir>>),
}

impl RuntimeRoot {
    /// Runs `f` against the runtime root, lazily creating a private (`0700`) per-instance
    /// `TempDir` for ephemeral runtimes while holding the slot lock so `shutdown()` cannot
    /// race and leave a recreated directory behind.
    fn with_dir<T>(
        &self,
        shutting_down: &AtomicBool,
        f: impl FnOnce(&Path) -> Result<T, String>,
    ) -> Result<T, String> {
        match self {
            Self::External(path) => f(path),
            Self::Ephemeral(slot) => {
                let mut guard = lock_or_recover(slot);
                if shutting_down.load(Ordering::Acquire) {
                    return Err("codex runtime is shutting down".into());
                }
                let dir = match guard.as_mut() {
                    Some(dir) => dir,
                    None => {
                        let mut builder = tempfile::Builder::new();
                        builder.prefix("impromptu-codex-");
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            builder.permissions(std::fs::Permissions::from_mode(0o700));
                        }
                        guard.insert(
                            builder
                                .tempdir()
                                .map_err(|e| format!("create ephemeral codex runtime dir: {e}"))?,
                        )
                    }
                };
                f(dir.path())
            }
        }
    }

    fn cleanup_ephemeral(&self) {
        if let Self::Ephemeral(slot) = self {
            let dir = lock_or_recover(slot).take();
            drop(dir);
        }
    }
}

struct RuntimeShared {
    default_cfg: Mutex<CodexRuntimeConfig>,
    credentials: Mutex<CodexCredentials>,
    runtime_root: RuntimeRoot,
    spawn_gate: AsyncMutex<()>,
    shutdown_gate: AsyncMutex<()>,
    pool: Mutex<BTreeMap<PoolKey, Arc<AppServerConn>>>,
    backoff: Mutex<BTreeMap<PoolKey, BackoffState>>,
    sessions: Mutex<BTreeMap<String, LiveSession>>,
    usage_ledgers: Mutex<BTreeMap<String, SessionUsageLedger>>,
    next_conn_id: AtomicU64,
    next_interaction_seq: AtomicU64,
    total_spawns: AtomicU64,
    shutting_down: AtomicBool,
}

impl Drop for RuntimeShared {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        lock_or_recover(&self.sessions).clear();
        lock_or_recover(&self.pool).clear();
        self.runtime_root.cleanup_ephemeral();
    }
}

impl RuntimeShared {
    fn default_config(&self) -> CodexRuntimeConfig {
        lock_or_recover(&self.default_cfg).clone()
    }

    fn credentials(&self) -> CodexCredentials {
        lock_or_recover(&self.credentials).clone()
    }

    fn resolve_session_quota(
        &self,
        conn: &AppServerConn,
        session_account_id: Option<&str>,
    ) -> Result<(CredentialBinding, Vec<QuotaProfile>, Vec<QuotaSnapshot>), String> {
        let acct_state = lock_or_recover(&conn.account_state).clone();
        let plan_hint = acct_state
            .rate_limits
            .as_ref()
            .and_then(|r| r.plan_type.as_deref());

        let host_salt = default_key_fp8_host_salt();
        let (cred_mode, api_key_fp8, api_key_scope) = match conn.key.credential_mode {
            EffectiveCredentialMode::ApiKey => (
                CodexCredentialMode::ApiKey,
                conn.key.api_key_fp8.as_deref(),
                conn.api_key_scope.as_deref(),
            ),
            EffectiveCredentialMode::CliLogin => (CodexCredentialMode::CliLogin, None, None),
        };
        let base_cred = resolve_codex_credential(&CredentialResolveInput {
            credential_mode: cred_mode,
            api_key_fp8,
            api_key_scope,
            managed_key_salt: Some(&host_salt),
            account: acct_state.account.as_ref(),
            session_account_id,
            plan_tier_hint: plan_hint,
            windows: &[],
        })?;

        let Some(env) = acct_state.rate_limits.as_ref() else {
            return Ok((base_cred, Vec::new(), Vec::new()));
        };
        let ts_ms = if acct_state.rate_limits_ts_ms > 0 {
            acct_state.rate_limits_ts_ms
        } else {
            epoch_now_ms()
        };
        let mapped = map_rate_limits_to_quota(env, &base_cred, ts_ms)?;
        let final_cred = match base_cred {
            CredentialBinding::Subscription {
                account_id,
                plan_tier,
                ..
            } if !mapped.window_slugs.is_empty() => CredentialBinding::Subscription {
                account_id,
                plan_tier: plan_tier.or(mapped.plan_type),
                windows: mapped.window_slugs,
            },
            other => other,
        };
        Ok((final_cred, mapped.profiles, mapped.snapshots))
    }

    fn sync_attached_ledgers_quota(&self, conn: &AppServerConn) {
        let sessions_snapshot: Vec<(String, Option<String>)> = {
            let attached = lock_or_recover(&conn.attached_threads);
            let sessions = lock_or_recover(&self.sessions);
            attached
                .iter()
                .filter_map(|tid| {
                    let s = sessions.get(tid)?;
                    Some((tid.clone(), s.account_id.clone()))
                })
                .collect()
        };
        for (tid, acct_id) in sessions_snapshot {
            if let Ok((_, profiles, snapshots)) =
                self.resolve_session_quota(conn, acct_id.as_deref())
            {
                let mut ledgers = lock_or_recover(&self.usage_ledgers);
                if let Some(ledger) = ledgers.get_mut(&tid) {
                    if !profiles.is_empty() {
                        ledger.quota_profiles = profiles;
                    }
                    if !snapshots.is_empty() {
                        ledger.quota_snapshots = snapshots;
                    }
                }
            }
        }
    }

    async fn get_or_spawn_conn(
        self: &Arc<Self>,
        key: PoolKey,
        cfg: &CodexRuntimeConfig,
        isolation: SessionIsolation,
        account_id: Option<&str>,
    ) -> Result<Arc<AppServerConn>, String> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("codex runtime is shutting down".into());
        }
        if let Some(existing) = lock_or_recover(&self.pool).get(&key).cloned() {
            if existing.is_alive() {
                return Ok(existing);
            }
        }

        let _guard = self.spawn_gate.lock().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("codex runtime is shutting down".into());
        }
        if let Some(existing) = lock_or_recover(&self.pool).get(&key).cloned() {
            if existing.is_alive() {
                return Ok(existing);
            }
            lock_or_recover(&self.pool).remove(&key);
        }

        let maybe_delay = lock_or_recover(&self.backoff)
            .get(&key)
            .map(|b| b.check_and_remaining_delay(cfg))
            .transpose()?
            .flatten();
        if let Some(delay) = maybe_delay {
            tokio::time::sleep(delay).await;
        }

        let home_slot = (!key.account_slot.is_empty())
            .then_some(key.account_slot.as_str())
            .or(account_id);
        let home_env = match key.credential_mode {
            EffectiveCredentialMode::ApiKey => {
                let fp = key
                    .api_key_fp8
                    .as_deref()
                    .ok_or_else(missing_api_key_error)?;
                self.runtime_root.with_dir(&self.shutting_down, |root| {
                    prepare_api_key_codex_home_env(
                        cfg,
                        isolation,
                        home_slot.unwrap_or("default"),
                        fp,
                        root,
                    )
                })?
            }
            EffectiveCredentialMode::CliLogin
                if effective_auth_mode(cfg.auth_mode, isolation) == CodexAuthMode::Inherit =>
            {
                CodexHomeEnv::default()
            }
            EffectiveCredentialMode::CliLogin => {
                self.runtime_root.with_dir(&self.shutting_down, |root| {
                    prepare_codex_home_env(cfg, isolation, home_slot, root)
                })?
            }
        };
        match self.spawn_and_initialize(key.clone(), cfg, &home_env).await {
            Ok(conn) => {
                lock_or_recover(&self.backoff)
                    .entry(key.clone())
                    .or_default()
                    .reset();
                lock_or_recover(&self.pool).insert(key, Arc::clone(&conn));
                Ok(conn)
            }
            Err(err) => {
                lock_or_recover(&self.backoff)
                    .entry(key)
                    .or_default()
                    .record_failure();
                Err(err)
            }
        }
    }

    async fn spawn_and_initialize(
        self: &Arc<Self>,
        key: PoolKey,
        cfg: &CodexRuntimeConfig,
        home_env: &CodexHomeEnv,
    ) -> Result<Arc<AppServerConn>, String> {
        let creds = self.credentials();
        if key.credential_mode == EffectiveCredentialMode::ApiKey
            && creds.api_key_fp8() != key.api_key_fp8.as_deref()
        {
            return Err(missing_api_key_error());
        }
        let scoped_secrets = creds.scoped_env_entries_for(key.credential_mode)?;
        let api_key_scope = (key.credential_mode == EffectiveCredentialMode::ApiKey)
            .then(|| creds.api_key_scope().map(str::to_string))
            .flatten();
        let args = build_app_server_args(cfg);
        let mut cmd = Command::new(cfg.effective_binary());
        cmd.args(&args);
        // Scrub all inherited sensitive env vars first, then inject only declared scoped secrets
        // permitted by `key.credential_mode` (never `OPENAI_API_KEY` on `cli_login` servers).
        scrub_std_child_env(&mut cmd);
        cmd.env_remove(OPENAI_API_KEY_ENV)
            .env_remove(MCP_BEARER_TOKEN_ENV);
        if !scoped_secrets.is_empty() {
            inject_scoped_std_child_env(&mut cmd, DECLARED_CHILD_SECRET_ENVS, &scoped_secrets)
                .map_err(|e| creds.scrub_str(&e))?;
        }
        if let Some(codex_home) = &home_env.codex_home {
            cmd.env("CODEX_HOME", codex_home);
        }
        if let Some(sqlite_home) = &home_env.codex_sqlite_home {
            cmd.env("CODEX_SQLITE_HOME", sqlite_home);
        }

        let mut group = ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(ChildStdio::Piped),
            Some(ChildStdio::Piped),
            Some(ChildStdio::Piped),
        )
        .map_err(|e| {
            creds.scrub_str(&format!(
                "failed to spawn '{}' app-server: {e}",
                cfg.effective_binary()
            ))
        })?;
        let pid = group.id();
        let (stdin_opt, stdout_opt, stderr_opt) = group
            .take_tokio_pipes()
            .map_err(|e| format!("failed to attach codex app-server stdio pipes: {e}"))?;
        let (Some(mut stdin), Some(stdout)) = (stdin_opt, stdout_opt) else {
            group.kill_group();
            return Err("codex app-server missing stdin/stdout pipe".into());
        };

        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        self.total_spawns.fetch_add(1, Ordering::Relaxed);
        let (tx_out, mut rx_out) = mpsc::channel::<String>(OUTBOUND_CHANNEL_CAP);
        let (dispatch_tx, dispatch_rx) = mpsc::unbounded_channel::<DispatchItem>();

        let conn = Arc::new(AppServerConn {
            conn_id,
            key,
            api_key_scope,
            pid,
            alive: AtomicBool::new(true),
            next_rpc_id: AtomicU64::new(1),
            tx_out,
            pending_calls: Mutex::new(HashMap::new()),
            pending_interactions: Mutex::new(HashMap::new()),
            rpc_to_interaction: Mutex::new(HashMap::new()),
            attached_threads: Mutex::new(BTreeSet::new()),
            account_state: Mutex::new(ServerAccountState::default()),
            stderr_tail: Mutex::new(String::new()),
            child: Mutex::new(Some(group)),
        });

        // Dedicated stdin writer task (never shares a lock with stdout reading or event dispatch).
        tokio::spawn(async move {
            while let Some(mut line) = rx_out.recv().await {
                if !line.ends_with('\n') {
                    line.push('\n');
                }
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if rx_out.is_empty() && stdin.flush().await.is_err() {
                    break;
                }
            }
            let _ = stdin.flush().await;
        });

        // Dedicated stderr reader task capturing a bounded, secret-scrubbed diagnostic tail.
        let stderr_done = if let Some(stderr) = stderr_opt {
            let conn_err = Arc::clone(&conn);
            let shared_err = Arc::clone(self);
            Some(tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut buf = Vec::new();
                while let Ok(Some(line)) =
                    read_bounded_line(&mut reader, &mut buf, MAX_STDERR_LINE_BYTES, true).await
                {
                    let creds = shared_err.credentials();
                    conn_err.append_stderr(&line, &creds);
                }
            }))
        } else {
            None
        };

        // Dedicated ordered event & server-request dispatcher task.
        tokio::spawn(run_dispatch_loop(
            Arc::clone(self),
            Arc::clone(&conn),
            dispatch_rx,
        ));

        // Leader-exit watchdog: if the `codex app-server` leader dies while a grandchild in its
        // PGID still holds an inherited stdout/stderr descriptor open, kill the entire PGID so
        // stdout reaches EOF immediately after buffered lines drain and no orphan survives.
        let conn_watch = Arc::downgrade(&conn);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(50));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let Some(c) = conn_watch.upgrade() else {
                    break;
                };
                if !c.is_alive() {
                    break;
                }
                let done = {
                    let mut guard = lock_or_recover(&c.child);
                    match guard.as_mut() {
                        Some(group) => match group.try_wait() {
                            Ok(Some(_)) => {
                                group.kill_group();
                                group.disarm();
                                *guard = None;
                                true
                            }
                            Ok(None) => false,
                            Err(_) => true,
                        },
                        None => true,
                    }
                };
                if done {
                    break;
                }
            }
        });

        // Dedicated stdout JSON-RPC 2.0 reader task: resolves call responses in O(1) without ever
        // awaiting on downstream event sinks, preventing mid-turn steer/interrupt/approval deadlocks.
        let conn_rd = Arc::clone(&conn);
        let shared_rd = Arc::clone(self);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            let mut read_err: Option<String> = None;
            loop {
                match read_bounded_line(&mut reader, &mut buf, MAX_STDOUT_LINE_BYTES, false).await {
                    Ok(Some(raw)) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        match parse_inbound_jsonrpc(trimmed) {
                            Ok(InboundJsonRpc::Response { id, result }) => {
                                let waiter = lock_or_recover(&conn_rd.pending_calls).remove(&id);
                                if let Some(tx) = waiter {
                                    let _ = tx.send(result);
                                }
                            }
                            Ok(InboundJsonRpc::Notification { method, params }) => {
                                let _ =
                                    dispatch_tx.send(DispatchItem::Notification { method, params });
                            }
                            Ok(InboundJsonRpc::ServerRequest { id, method, params }) => {
                                let _ = dispatch_tx.send(DispatchItem::ServerRequest {
                                    id,
                                    method,
                                    params,
                                });
                            }
                            Err(_) => {
                                // Ignore non-protocol lines; malformed server requests with an id
                                // fail closed below only when valid JSON-RPC.
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        read_err = Some(shared_rd.credentials().scrub_str(&e.to_string()));
                        break;
                    }
                }
            }

            if let Some(handle) = stderr_done {
                let _ = tokio::time::timeout(Duration::from_millis(25), handle).await;
            }
            let detail = read_err
                .or_else(|| conn_rd.stderr_summary())
                .map(|s| format!(": {s}"))
                .unwrap_or_default();
            let reason = format!(
                "codex app-server (pid {}) exited unexpectedly{detail}",
                conn_rd.pid
            );

            // Evict from pool and record crash backoff only when unexpectedly terminated (not
            // during explicit graceful shutdown).
            let unexpected = conn_rd.terminate_and_reap(&reason);
            let evicted = {
                let mut pool = lock_or_recover(&shared_rd.pool);
                if pool
                    .get(&conn_rd.key)
                    .is_some_and(|c| c.conn_id == conn_rd.conn_id)
                {
                    pool.remove(&conn_rd.key);
                    true
                } else {
                    false
                }
            };
            if unexpected && evicted && !shared_rd.shutting_down.load(Ordering::Acquire) {
                lock_or_recover(&shared_rd.backoff)
                    .entry(conn_rd.key.clone())
                    .or_default()
                    .record_failure();
            }
            let _ = dispatch_tx.send(DispatchItem::ConnectionClosed {
                conn_id: conn_rd.conn_id,
                reason,
            });
        });

        let timeout = Duration::from_millis(cfg.request_timeout_ms);
        if let Err(err) = conn
            .call(
                METHOD_CODEX_INITIALIZE,
                build_initialize_params(crate::PLUGIN_VERSION),
                timeout,
            )
            .await
        {
            conn.terminate_and_reap(&err);
            return Err(creds.scrub_str(&err));
        }
        if let Err(err) = conn.notify(NOTIFY_CODEX_INITIALIZED, json!({})).await {
            conn.terminate_and_reap(&err);
            return Err(creds.scrub_str(&err));
        }

        // Hydrate initial account identity and rate-limit snapshots (non-fatal when unsupported).
        let probe_timeout = timeout.min(Duration::from_millis(5_000));
        if let Ok(acct_val) = conn
            .call(
                METHOD_CODEX_ACCOUNT_READ,
                json!({ "refreshToken": false }),
                probe_timeout,
            )
            .await
        {
            let parsed = parse_codex_account(&acct_val);
            lock_or_recover(&conn.account_state).account = Some(parsed);
        }
        let _ = refresh_conn_rate_limits(&conn, probe_timeout).await;

        Ok(conn)
    }
}

async fn refresh_conn_rate_limits(conn: &AppServerConn, timeout: Duration) -> Result<(), String> {
    let val = conn
        .call(METHOD_CODEX_RATE_LIMITS_READ, json!({}), timeout)
        .await?;
    let parsed = parse_codex_rate_limits(&val)?;
    let now = epoch_now_ms();
    let mut st = lock_or_recover(&conn.account_state);
    st.rate_limits = Some(parsed);
    st.rate_limits_ts_ms = now;
    Ok(())
}

async fn run_dispatch_loop(
    shared: Arc<RuntimeShared>,
    conn: Arc<AppServerConn>,
    mut rx: mpsc::UnboundedReceiver<DispatchItem>,
) {
    while let Some(item) = rx.recv().await {
        match item {
            DispatchItem::Notification { method, params } => {
                handle_notification(&shared, &conn, &method, &params).await;
            }
            DispatchItem::ServerRequest { id, method, params } => {
                handle_server_request(&shared, &conn, id, &method, &params).await;
            }
            DispatchItem::ConnectionClosed { conn_id, reason } => {
                let _ = conn_id;
                handle_connection_closed(&shared, &conn, reason).await;
                break;
            }
        }
    }
}

async fn handle_notification(
    shared: &Arc<RuntimeShared>,
    conn: &Arc<AppServerConn>,
    method: &str,
    params: &Value,
) {
    match method {
        NOTIFY_THREAD_STARTED => return,
        NOTIFY_ACCOUNT_UPDATED => {
            let parsed = parse_codex_account(params);
            lock_or_recover(&conn.account_state).account = Some(parsed);
            shared.sync_attached_ledgers_quota(conn);
            return;
        }
        NOTIFY_RATE_LIMITS_UPDATED => {
            if let Ok(parsed) = parse_codex_rate_limits(params) {
                {
                    let mut st = lock_or_recover(&conn.account_state);
                    st.rate_limits = Some(parsed);
                    st.rate_limits_ts_ms = epoch_now_ms();
                }
                shared.sync_attached_ledgers_quota(conn);
            }
            return;
        }
        NOTIFY_SERVER_REQUEST_RESOLVED => {
            if let Some(raw_id) = params.get("requestId").or_else(|| params.get("request_id")) {
                if let Ok(rpc_id) = serde_json::from_value::<RpcId>(raw_id.clone()) {
                    conn.resolve_server_request_by_rpc_id(&rpc_id);
                }
            }
            return;
        }
        NOTIFY_TURN_STARTED => {
            let Some(thread_id) = extract_thread_id(params) else {
                return;
            };
            let Some(codex_tid) = extract_turn_id(params) else {
                return;
            };
            let mut sessions = lock_or_recover(&shared.sessions);
            if let Some(sess) = sessions.get_mut(&thread_id) {
                if !Arc::ptr_eq(&sess.conn, conn) {
                    return;
                }
                if let Some(active) = sess.active_turn.as_mut() {
                    if active.codex_turn_id.is_none() {
                        active.codex_turn_id = Some(codex_tid.clone());
                        let _ = active.turn_id_tx.send_replace(Some(codex_tid));
                    }
                }
            }
            return;
        }
        NOTIFY_TOKEN_USAGE_UPDATED => {
            let Some(thread_id) = extract_thread_id(params) else {
                return;
            };
            let incoming_turn = extract_turn_id(params);
            let Some(parsed) = parse_codex_token_usage(params) else {
                return;
            };
            let mut sessions = lock_or_recover(&shared.sessions);
            if let Some(sess) = sessions.get_mut(&thread_id) {
                if !Arc::ptr_eq(&sess.conn, conn) {
                    return;
                }
                if let Some(active) = sess.active_turn.as_mut() {
                    if is_stale_codex_turn(
                        active.codex_turn_id.as_deref(),
                        incoming_turn.as_deref(),
                    ) {
                        return;
                    }
                    if parsed.context_tier == UsageContextTier::LongContext {
                        active.saw_long_context = true;
                    }
                    let mut effective = parsed;
                    if let Some(total) = parsed.cumulative_total {
                        let base = *active.turn_baseline_total.get_or_insert_with(|| {
                            diff_cumulative_token_usage(total, parsed.tokens).unwrap_or_default()
                        });
                        if let Some(delta) = diff_cumulative_token_usage(total, base) {
                            effective.tokens = delta;
                        }
                    }
                    if active.saw_long_context {
                        effective.context_tier = UsageContextTier::LongContext;
                    }
                    active.latest_usage = Some(effective);
                    if let Some(cost) = params
                        .get("billedUsd")
                        .or_else(|| params.get("billed_usd"))
                        .and_then(Value::as_f64)
                    {
                        active.billed_usd = Some(cost);
                    }
                    if let Some(shadow) = params
                        .get("shadowUsd")
                        .or_else(|| params.get("shadow_usd"))
                        .and_then(Value::as_f64)
                    {
                        active.shadow_usd = Some(shadow);
                    }
                }
            }
            return;
        }
        NOTIFY_CODEX_ERROR => {
            let Some(thread_id) = extract_thread_id(params) else {
                return;
            };
            let incoming_turn = extract_turn_id(params);
            let raw_err = params.get("error").unwrap_or(params);
            let failure = classify_codex_error(raw_err);
            let mut sessions = lock_or_recover(&shared.sessions);
            if let Some(sess) = sessions.get_mut(&thread_id) {
                if !Arc::ptr_eq(&sess.conn, conn) {
                    return;
                }
                if let Some(active) = sess.active_turn.as_mut() {
                    if is_stale_codex_turn(
                        active.codex_turn_id.as_deref(),
                        incoming_turn.as_deref(),
                    ) {
                        return;
                    }
                    active.last_error = Some(failure);
                }
            }
            return;
        }
        NOTIFY_TURN_COMPLETED => {
            handle_turn_completed(shared, conn, params).await;
            return;
        }
        _ => {}
    }

    let Some(thread_id) = extract_thread_id(params) else {
        return;
    };
    let codex_turn = extract_turn_id(params);
    let emission = {
        let mut sessions = lock_or_recover(&shared.sessions);
        let Some(sess) = sessions.get_mut(&thread_id) else {
            return;
        };
        if !Arc::ptr_eq(&sess.conn, conn) {
            return;
        }
        let sink = sess.sink.clone();
        if let Some(active) = sess.active_turn.as_mut() {
            if is_stale_codex_turn(active.codex_turn_id.as_deref(), codex_turn.as_deref()) {
                return;
            }
            if active.codex_turn_id.is_none() {
                if let Some(ct) = codex_turn {
                    active.codex_turn_id = Some(ct.clone());
                    let _ = active.turn_id_tx.send_replace(Some(ct));
                }
            }
            let turn_id = active.impromptu_turn_id.clone();
            let ckpt_id = active.checkpoint_id.clone();
            let events = map_streaming_notification(
                method,
                params,
                &mut active.streamed_msg_items,
                &mut active.streamed_thought_items,
                &mut active.assistant_text,
                Some(&ckpt_id),
            );
            Some((sink, Some(turn_id), events))
        } else {
            let mut msg_ids = BTreeSet::new();
            let mut thought_ids = BTreeSet::new();
            let mut text = String::new();
            let events = map_streaming_notification(
                method,
                params,
                &mut msg_ids,
                &mut thought_ids,
                &mut text,
                None,
            );
            Some((sink, None, events))
        }
    };

    if let Some((sink, turn_id, events)) = emission {
        let creds = shared.credentials();
        for ev in events {
            let scrubbed = creds.scrub_event(ev);
            let _ = sink.emit(turn_id.as_deref(), scrubbed).await;
        }
    }
}

fn is_stale_codex_turn(active: Option<&str>, incoming: Option<&str>) -> bool {
    matches!((active, incoming), (Some(cur), Some(inc)) if cur != inc)
}

async fn handle_turn_completed(
    shared: &Arc<RuntimeShared>,
    conn: &Arc<AppServerConn>,
    params: &Value,
) {
    let Some(thread_id) = extract_thread_id(params) else {
        return;
    };
    let raw_codex_turn_id = extract_turn_id(params);
    let now_ms = epoch_now_ms();

    let taken = {
        let mut sessions = lock_or_recover(&shared.sessions);
        let Some(sess) = sessions.get_mut(&thread_id) else {
            return;
        };
        if !Arc::ptr_eq(&sess.conn, conn) {
            return;
        }
        if sess.active_turn.as_ref().is_some_and(|a| {
            is_stale_codex_turn(a.codex_turn_id.as_deref(), raw_codex_turn_id.as_deref())
        }) {
            return;
        }
        let Some(active) = sess.active_turn.take() else {
            return;
        };
        let codex_turn_id = raw_codex_turn_id
            .or_else(|| active.codex_turn_id.clone())
            .unwrap_or_else(|| active.impromptu_turn_id.clone());
        let _ = active.turn_id_tx.send_replace(Some(codex_turn_id.clone()));
        sess.completed_turns = active.turn_seq;
        sess.turn_history.push(codex_turn_id.clone());
        Some((
            sess.sink.clone(),
            sess.session_id.clone(),
            sess.agent_id.clone(),
            sess.account_id.clone(),
            sess.task_id.clone(),
            codex_turn_id,
            active,
        ))
    };

    let Some((sink, session_id, agent_id, account_id, task_id, codex_turn_id, active)) = taken
    else {
        return;
    };

    let creds = shared.credentials();
    let completion = parse_turn_completion(params, active.last_error.as_ref());
    let inline_usage = active.latest_usage.or_else(|| {
        params
            .get("usage")
            .and_then(parse_codex_token_usage)
            .or_else(|| {
                params
                    .get("turn")
                    .and_then(|t| t.get("usage"))
                    .and_then(parse_codex_token_usage)
            })
            .or_else(|| parse_codex_token_usage(params))
    });
    let billed_usd = active.billed_usd.or_else(|| {
        params
            .get("usage")
            .and_then(|u| u.get("billedUsd").or_else(|| u.get("billed_usd")))
            .and_then(Value::as_f64)
    });
    let shadow_usd = active.shadow_usd.or_else(|| {
        params
            .get("usage")
            .and_then(|u| u.get("shadowUsd").or_else(|| u.get("shadow_usd")))
            .and_then(Value::as_f64)
    });

    let usage_report = shared
        .resolve_session_quota(conn, account_id.as_deref())
        .ok()
        .and_then(|(credential, quota_profiles, quota_snapshots)| {
            let has_usage_or_quota = inline_usage.is_some()
                || !quota_profiles.is_empty()
                || !quota_snapshots.is_empty()
                || completion.rate_limited;
            if !has_usage_or_quota {
                return None;
            }
            let report = build_turn_usage_report(TurnUsageInput {
                thread_id: &thread_id,
                codex_turn_id: &codex_turn_id,
                model: &active.model,
                credential,
                parsed: inline_usage,
                billed_usd,
                shadow_usd,
                duration_ms: active.started_at.elapsed().as_millis() as u64,
                rate_limited: completion.rate_limited,
                retry_after_ms: completion.retry_after_ms,
                quota_profiles: quota_profiles.clone(),
                quota_snapshots: quota_snapshots.clone(),
            });
            let mut ledgers = lock_or_recover(&shared.usage_ledgers);
            let ledger = ledgers
                .entry(thread_id.clone())
                .or_insert_with(|| SessionUsageLedger {
                    session_id: session_id.clone(),
                    ..Default::default()
                });
            ledger.session_id = session_id.clone();
            ledger.totals.accumulate(&report.tokens);
            if let Some(b) = report.cost.billed_usd {
                ledger.billed_usd += b;
            }
            if let Some(s) = report.cost.shadow_usd {
                ledger.shadow_usd += s;
            }
            if !quota_profiles.is_empty() {
                ledger.quota_profiles = quota_profiles;
            }
            if !quota_snapshots.is_empty() {
                ledger.quota_snapshots = quota_snapshots;
            }
            if let Ok(ev) = build_session_usage_event(
                &session_id,
                &agent_id,
                &active.impromptu_turn_id,
                active.turn_seq,
                task_id.as_deref(),
                now_ms,
                &report,
            ) {
                ledger.events.push(ev);
            }
            Some(Box::new(report))
        });

    let checkpoint = SessionCheckpoint {
        checkpoint_id: active.checkpoint_id,
        session_id,
        turn_seq: active.turn_seq,
        turn_id: active.impromptu_turn_id.clone(),
        runtime_ref: Some(codex_turn_id),
        workspace_ref: None,
        tape_seq: 0,
        created_at_ms: now_ms,
        label: None,
    };

    let final_msg = (!active.assistant_text.is_empty())
        .then(|| creds.scrub_str(&active.assistant_text))
        .or_else(|| {
            params
                .get("turn")
                .and_then(|t| t.get("finalText").or_else(|| t.get("text")))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| creds.scrub_str(s))
        });

    let event = creds.scrub_event(AgentEvent::TurnCompleted {
        turn_id: active.impromptu_turn_id.clone(),
        status: completion.status,
        message: final_msg,
        stop_reason: completion.stop_reason,
        error: completion.failure,
        usage: usage_report,
        checkpoint: Some(checkpoint),
    });
    let _ = sink.emit(Some(&active.impromptu_turn_id), event).await;
}

async fn handle_server_request(
    shared: &Arc<RuntimeShared>,
    conn: &Arc<AppServerConn>,
    rpc_id: RpcId,
    method: &str,
    params: &Value,
) {
    let seq = shared.next_interaction_seq.fetch_add(1, Ordering::Relaxed);
    let interaction_id = format!("codex-ix-{}-{seq}", conn.conn_id);

    let parsed = match parse_server_interaction(interaction_id.clone(), method, params) {
        Ok(Some(p)) => p,
        other => {
            let (code, msg) = match other {
                Ok(_) => (-32601, format!("unsupported codex server request '{method}'")),
                Err(err) => (-32602, err),
            };
            if let Ok(line) = encode_jsonrpc_error(&rpc_id, code, &msg) {
                let _ = conn.send_line(line).await;
            }
            return;
        }
    };

    // Look up the live session atomically; answer single-gate loopback MCP approvals directly, and
    // cancel closed/unknown/stale sessions immediately so the pooled server never hangs.
    let target = {
        let mut sessions = lock_or_recover(&shared.sessions);
        match sessions.get_mut(&parsed.thread_id) {
            Some(sess)
                if Arc::ptr_eq(&sess.conn, conn)
                    && !sess.active_turn.as_ref().is_some_and(|a| {
                        is_stale_codex_turn(
                            a.codex_turn_id.as_deref(),
                            parsed.codex_turn_id.as_deref(),
                        )
                    }) =>
            {
                if let (Some(active), Some(ct)) =
                    (sess.active_turn.as_mut(), &parsed.codex_turn_id)
                {
                    if active.codex_turn_id.is_none() {
                        active.codex_turn_id = Some(ct.clone());
                        let _ = active.turn_id_tx.send_replace(Some(ct.clone()));
                    }
                }
                if let Some(reply) = sess.mcp_bearer.single_gate_reply(method, params) {
                    Err(Some(reply))
                } else {
                    let imp_turn = sess.active_turn.as_ref().map(|a| a.impromptu_turn_id.clone());
                    lock_or_recover(&conn.rpc_to_interaction)
                        .insert(rpc_id.clone(), interaction_id.clone());
                    lock_or_recover(&conn.pending_interactions).insert(
                        interaction_id.clone(),
                        PendingInteraction {
                            rpc_id: rpc_id.clone(),
                            thread_id: parsed.thread_id.clone(),
                            kind: parsed.kind.clone(),
                        },
                    );
                    Ok((sess.sink.clone(), imp_turn))
                }
            }
            _ => Err(None),
        }
    };

    let (sink, imp_turn) = match target {
        Ok(pair) => pair,
        Err(direct) => {
            let payload = direct.unwrap_or_else(|| {
                let c = InteractionDecision::cancelled(interaction_id, "session closed or not attached");
                format_server_interaction_reply(&parsed.kind, &c)
            });
            if let Ok(line) = encode_jsonrpc_result(&rpc_id, payload) {
                let _ = conn.send_line(line).await;
            }
            return;
        }
    };

    let owner_thread_id = parsed.thread_id;
    let event = shared
        .credentials()
        .scrub_event(AgentEvent::InteractionRequested {
            request: parsed.request,
        });
    if sink.emit(imp_turn.as_deref(), event).await.is_err() {
        // Event sink rejected or session dropped mid-emit: fail closed immediately.
        let cancel = InteractionDecision::cancelled(&interaction_id, "interaction delivery failed");
        let _ = conn
            .reply_interaction(&owner_thread_id, &interaction_id, &cancel)
            .await;
    }
}

async fn handle_connection_closed(
    shared: &Arc<RuntimeShared>,
    conn: &Arc<AppServerConn>,
    reason: String,
) {
    let attached: Vec<String> = {
        let mut set = lock_or_recover(&conn.attached_threads);
        let ids: Vec<String> = set.iter().cloned().collect();
        set.clear();
        ids
    };
    // Scrub before removing sessions so per-session MCP bearer redaction guards remain active.
    let clean_reason = shared.credentials().scrub_str(&reason);
    let mut sinks = Vec::with_capacity(attached.len());
    {
        let mut sessions = lock_or_recover(&shared.sessions);
        for tid in attached {
            if let Some(sess) = sessions.get(&tid) {
                if sess.conn.conn_id == conn.conn_id {
                    if let Some(removed) = sessions.remove(&tid) {
                        sinks.push(removed.sink);
                    }
                }
            }
        }
    }
    for sink in sinks {
        sink.notify_disconnected(clean_reason.clone()).await;
    }
}

/// Native OpenAI Codex peer runtime (`[contracts] agent_runtime = 1`) backed by pooled `codex app-server` subprocesses.
#[derive(Clone)]
pub struct CodexRuntime {
    descriptor: AgentRuntimeDescriptor,
    shared: Arc<RuntimeShared>,
}

impl CodexRuntime {
    pub fn new(config: CodexRuntimeConfig) -> Result<Self, String> {
        Self::with_credentials(config, CodexCredentials::from_process_env(), None)
    }

    pub fn with_credentials(
        config: CodexRuntimeConfig,
        credentials: CodexCredentials,
        runtime_root: Option<PathBuf>,
    ) -> Result<Self, String> {
        let config = config.validated()?;
        let descriptor = build_descriptor(&config);
        let root = match runtime_root {
            Some(path) => RuntimeRoot::External(path),
            None => RuntimeRoot::Ephemeral(Mutex::new(None)),
        };
        let shared = Arc::new(RuntimeShared {
            default_cfg: Mutex::new(config),
            credentials: Mutex::new(credentials),
            runtime_root: root,
            spawn_gate: AsyncMutex::new(()),
            shutdown_gate: AsyncMutex::new(()),
            pool: Mutex::new(BTreeMap::new()),
            backoff: Mutex::new(BTreeMap::new()),
            sessions: Mutex::new(BTreeMap::new()),
            usage_ledgers: Mutex::new(BTreeMap::new()),
            next_conn_id: AtomicU64::new(1),
            next_interaction_seq: AtomicU64::new(1),
            total_spawns: AtomicU64::new(0),
            shutting_down: AtomicBool::new(false),
        });
        Ok(Self { descriptor, shared })
    }

    pub fn default_config(&self) -> CodexRuntimeConfig {
        self.shared.default_config()
    }

    /// Hot-reloads the validated base `[plugins.codex]` configuration applied to new sessions.
    pub fn update_default_config(&self, next: CodexRuntimeConfig) -> Result<(), String> {
        let validated = next.validated()?;
        *lock_or_recover(&self.shared.default_cfg) = validated;
        Ok(())
    }

    /// Updates scoped credentials (for secret rotation/revocation) without writing to disk.
    pub fn update_credentials(&self, credentials: CodexCredentials) {
        *lock_or_recover(&self.shared.credentials) = credentials;
    }

    /// Returns a live descriptor reflecting the latest hot-reloaded default configuration.
    pub fn current_descriptor(&self) -> AgentRuntimeDescriptor {
        build_descriptor(&self.shared.default_config())
    }

    /// Returns the OS process IDs of currently alive pooled `codex app-server` subprocesses.
    pub fn active_server_pids(&self) -> Vec<u32> {
        lock_or_recover(&self.shared.pool)
            .values()
            .filter(|c| c.is_alive())
            .map(|c| c.pid)
            .collect()
    }

    /// Returns the cumulative number of `codex app-server` child spawns performed by this runtime.
    pub fn total_server_spawns(&self) -> u64 {
        self.shared.total_spawns.load(Ordering::Relaxed)
    }

    async fn probe_cli_login(
        &self,
        cfg: &CodexRuntimeConfig,
        isolation: SessionIsolation,
        account_id: Option<&str>,
        session_id: &str,
    ) -> (Option<Arc<AppServerConn>>, CodexCliProbe) {
        if effective_auth_mode(cfg.auth_mode, isolation) == CodexAuthMode::Isolated {
            return (
                None,
                CodexCliProbe {
                    detail: Some(cli_login_isolated_conflict_error()),
                    ..Default::default()
                },
            );
        }
        let key = PoolKey::from_session(
            cfg,
            isolation,
            account_id,
            session_id,
            EffectiveCredentialMode::CliLogin,
            None,
        );
        let conn = match self
            .shared
            .get_or_spawn_conn(key, cfg, isolation, account_id)
            .await
        {
            Ok(c) => c,
            Err(err) => {
                return (
                    None,
                    CodexCliProbe {
                        detail: Some(self.shared.credentials().scrub_str(&err)),
                        ..Default::default()
                    },
                );
            }
        };
        let timeout = Duration::from_millis(cfg.request_timeout_ms.min(AUTH_PROBE_TIMEOUT_MS));
        if let Ok(val) = conn
            .call(
                METHOD_CODEX_ACCOUNT_READ,
                json!({ "refreshToken": false }),
                timeout,
            )
            .await
        {
            lock_or_recover(&conn.account_state).account = Some(parse_codex_account(&val));
        }
        let acct = lock_or_recover(&conn.account_state)
            .account
            .clone()
            .unwrap_or_default();
        if acct.kind != CodexAuthKind::Chatgpt {
            let detail = match acct.kind {
                CodexAuthKind::ApiKey => {
                    Some("Codex reported a cached API key rather than a ChatGPT CLI login".into())
                }
                _ => None,
            };
            return (
                Some(conn),
                CodexCliProbe {
                    detail,
                    ..Default::default()
                },
            );
        }
        let (resolved_acct, bucket_keys) = match self
            .shared
            .resolve_session_quota(&conn, account_id)
        {
            Ok((binding, _, _)) => {
                let id = match &binding {
                    CredentialBinding::Subscription { account_id, .. } => Some(account_id.clone()),
                    _ => acct.account_slug,
                };
                (id, bucket_key_list(&binding).unwrap_or_default())
            }
            Err(_) => (acct.account_slug, Vec::new()),
        };
        (
            Some(conn),
            CodexCliProbe {
                authenticated: true,
                account_id: resolved_acct,
                plan_tier: acct.plan_tier,
                bucket_keys,
                detail: None,
            },
        )
    }

    async fn acquire_api_key_conn(
        &self,
        cfg: &CodexRuntimeConfig,
        isolation: SessionIsolation,
        account_id: Option<&str>,
        session_id: &str,
    ) -> Result<Arc<AppServerConn>, String> {
        let creds = self.shared.credentials();
        if !creds.has_openai_api_key() {
            return Err(missing_api_key_error());
        }
        let fp = creds.api_key_fp8().ok_or_else(missing_api_key_error)?;
        let key = PoolKey::from_session(
            cfg,
            isolation,
            account_id,
            session_id,
            EffectiveCredentialMode::ApiKey,
            Some(fp),
        );
        let conn = self
            .shared
            .get_or_spawn_conn(key, cfg, isolation, account_id)
            .await?;
        let is_chatgpt = lock_or_recover(&conn.account_state)
            .account
            .as_ref()
            .is_some_and(|a| a.kind == CodexAuthKind::Chatgpt);
        if is_chatgpt && cfg.credential_mode == CodexCredentialMode::ApiKey {
            return Err(format!(
                "Codex credential_mode = \"api_key\" refused session because app-server reported \
                 cached ChatGPT CLI auth instead of {OPENAI_API_KEY_ENV}"
            ));
        }
        Ok(conn)
    }

    /// Probes Codex CLI-login and API-key authentication status independently without launching
    /// an interactive browser or writing to `~/.codex/config.toml`.
    pub async fn auth_status(&self, account_id: Option<&str>) -> Result<CodexAuthStatus, String> {
        let cfg = self.shared.default_config();
        let creds = self.shared.credentials();
        let (_, cli) = self
            .probe_cli_login(&cfg, SessionIsolation::Shared, account_id, "auth-probe")
            .await;
        build_codex_auth_status(cfg.credential_mode, &creds, cli)
    }

    /// Gracefully shuts down and reaps every pooled `codex app-server` process group, failing
    /// closed all pending sessions and server-initiated interactions.
    pub async fn shutdown(&self) {
        self.shared.shutting_down.store(true, Ordering::Release);
        let _shutdown = self.shared.shutdown_gate.lock().await;
        let conns: Vec<Arc<AppServerConn>> = {
            let mut pool = lock_or_recover(&self.shared.pool);
            std::mem::take(&mut *pool).into_values().collect()
        };
        let thread_ids: Vec<(Arc<AppServerConn>, String)> = {
            let sessions = lock_or_recover(&self.shared.sessions);
            sessions
                .iter()
                .map(|(tid, s)| (Arc::clone(&s.conn), tid.clone()))
                .collect()
        };
        for (conn, tid) in thread_ids {
            conn.fail_close_thread_interactions(&tid, "codex runtime shutdown")
                .await;
        }
        for conn in conns {
            conn.graceful_shutdown().await;
        }
        lock_or_recover(&self.shared.sessions).clear();
        self.shared.runtime_root.cleanup_ephemeral();
    }
}

pub fn codex_capabilities() -> AgentCapabilities {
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
    }
}

fn build_descriptor(cfg: &CodexRuntimeConfig) -> AgentRuntimeDescriptor {
    AgentRuntimeDescriptor {
        runtime_id: CODEX_RUNTIME_ID.into(),
        display_name: "OpenAI Codex".into(),
        provider_family: OPENAI_PROVIDER_FAMILY.into(),
        runtime_version: Some(crate::PLUGIN_VERSION.into()),
        capabilities: codex_capabilities(),
        config_schema: codex_config_schema().clone(),
        default_config: cfg.to_default_json(),
        default_preset: default_codex_preset(cfg),
    }
}

async fn resolve_codex_turn_id(
    mut rx: watch::Receiver<Option<String>>,
    timeout: Duration,
) -> Result<String, String> {
    if let Some(id) = rx.borrow().clone() {
        return Ok(id);
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tokio::time::timeout_at(deadline, rx.changed()).await {
            Ok(Ok(())) => {
                if let Some(id) = rx.borrow().clone() {
                    return Ok(id);
                }
            }
            Ok(Err(_)) => {
                return Err("active Codex turn ended before turn_id was assigned".into());
            }
            Err(_) => {
                return Err(format!(
                    "timed out after {}ms awaiting Codex turn_id",
                    timeout.as_millis()
                ));
            }
        }
    }
}

impl CodexRuntime {
    pub fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.descriptor
    }

    pub async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let session_id = spec.session_id.trim();
        if session_id.is_empty() {
            return Err("session_id must not be empty".into());
        }
        let cwd = spec.cwd.trim();
        if cwd.is_empty() {
            return Err("cwd must not be empty".into());
        }

        let cfg = self
            .shared
            .default_config()
            .merged_with(&spec.runtime_config)?;
        let effort_override = match spec.effort.as_deref() {
            Some(raw) if !raw.trim().is_empty() => Some(CodexReasoningEffort::parse_str(raw)?),
            _ => None,
        };
        let session_effort = effort_override.unwrap_or(cfg.reasoning_effort);
        let model_override = spec
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Validate and encode session parameters before spawning or calling the pooled server.
        let t_input = ThreadParamsInput {
            cfg: &cfg,
            cwd,
            model_override,
            effort_override,
            developer_instructions: spec.system_prompt_append.as_deref(),
            mcp_mounts: &spec.mcp_mounts,
        };
        let (method, mut params, fork_at_turn) = match &spec.open_mode {
            SessionOpenMode::Create => (
                METHOD_CODEX_THREAD_START,
                build_thread_start_params(&t_input)?,
                None,
            ),
            SessionOpenMode::Resume { runtime_session_id } => {
                let tid = runtime_session_id.trim();
                if tid.is_empty() {
                    return Err("resume runtime_session_id must not be empty".into());
                }
                (
                    METHOD_CODEX_THREAD_RESUME,
                    build_thread_resume_params(tid, &t_input)?,
                    None,
                )
            }
            SessionOpenMode::Fork {
                runtime_session_id,
                at_turn,
                ..
            } => {
                let tid = runtime_session_id.trim();
                if tid.is_empty() {
                    return Err("fork runtime_session_id must not be empty".into());
                }
                (
                    METHOD_CODEX_THREAD_FORK,
                    build_thread_fork_params(tid, &t_input)?,
                    *at_turn,
                )
            }
        };

        let mcp_bearer = attach_session_mcp_bearer(&spec, &mut params)?;
        let acct_ref = spec.account_id.as_deref();
        let conn = match cfg.credential_mode {
            CodexCredentialMode::ApiKey => {
                self.acquire_api_key_conn(&cfg, spec.isolation, acct_ref, session_id)
                    .await?
            }
            CodexCredentialMode::CliLogin => {
                if effective_auth_mode(cfg.auth_mode, spec.isolation) == CodexAuthMode::Isolated {
                    return Err(cli_login_isolated_conflict_error());
                }
                let (maybe_conn, cli) = self
                    .probe_cli_login(&cfg, spec.isolation, acct_ref, session_id)
                    .await;
                match maybe_conn {
                    Some(c) if cli.authenticated => c,
                    _ => return Err(missing_cli_login_error(cli.detail.as_deref())),
                }
            }
            CodexCredentialMode::Auto => match self.shared.credentials().api_key_source() {
                Some(ApiKeySource::Stored) => {
                    self.acquire_api_key_conn(&cfg, spec.isolation, acct_ref, session_id)
                        .await?
                }
                Some(ApiKeySource::Environment) => {
                    let (maybe_conn, cli) = self
                        .probe_cli_login(&cfg, spec.isolation, acct_ref, session_id)
                        .await;
                    match maybe_conn {
                        Some(c) if cli.authenticated => c,
                        _ => {
                            self.acquire_api_key_conn(&cfg, spec.isolation, acct_ref, session_id)
                                .await?
                        }
                    }
                }
                None => {
                    let pool_key = PoolKey::from_session(
                        &cfg,
                        spec.isolation,
                        acct_ref,
                        session_id,
                        EffectiveCredentialMode::CliLogin,
                        None,
                    );
                    self.shared
                        .get_or_spawn_conn(pool_key, &cfg, spec.isolation, acct_ref)
                        .await?
                }
            },
        };

        let timeout = Duration::from_millis(cfg.request_timeout_ms);
        let resp = conn.call(method, params, timeout).await?;
        let opened = parse_thread_open_response(&resp)?;

        // When forking at an earlier turn against a server whose `thread/fork` clones all `n`
        // turns, trim the trailing `n - target` turns via `thread/rollback`.
        let mut initial_turns = opened.existing_turn_count.unwrap_or(0);
        if let Some(target_turn) = fork_at_turn {
            if let Some(existing) = opened.existing_turn_count {
                if existing > target_turn {
                    let rollback_params =
                        build_thread_rollback_params(&opened.thread_id, existing - target_turn);
                    conn.call(METHOD_CODEX_THREAD_ROLLBACK, rollback_params, timeout)
                        .await?;
                }
                initial_turns = existing.min(target_turn);
            } else {
                initial_turns = target_turn;
            }
        }

        let resolved_model = opened
            .model
            .or_else(|| model_override.map(str::to_string))
            .unwrap_or_else(|| cfg.model.clone());

        let (cred, init_profiles, init_snapshots) = self
            .shared
            .resolve_session_quota(&conn, spec.account_id.as_deref())?;
        let resolved_account_id = spec.account_id.clone().or_else(|| match &cred {
            CredentialBinding::Subscription { account_id, .. } => Some(account_id.clone()),
            CredentialBinding::Enterprise { account_id, .. } => account_id.clone(),
            CredentialBinding::ApiKey { .. } => None,
        });

        {
            let mut sessions = lock_or_recover(&self.shared.sessions);
            if sessions.contains_key(&opened.thread_id) {
                return Err(format!(
                    "Codex thread '{}' is already attached to an active session",
                    opened.thread_id
                ));
            }
            lock_or_recover(&conn.attached_threads).insert(opened.thread_id.clone());
            sessions.insert(
                opened.thread_id.clone(),
                LiveSession {
                    session_id: session_id.to_string(),
                    agent_id: spec.agent_id,
                    thread_id: opened.thread_id.clone(),
                    cwd: cwd.to_string(),
                    model: resolved_model.clone(),
                    effort: session_effort,
                    account_id: spec.account_id,
                    task_id: spec.task_id,
                    cfg,
                    conn: Arc::clone(&conn),
                    sink: events,
                    completed_turns: initial_turns,
                    turn_history: Vec::new(),
                    active_turn: None,
                    mcp_bearer,
                },
            );
        }

        {
            let mut ledgers = lock_or_recover(&self.shared.usage_ledgers);
            let ledger =
                ledgers
                    .entry(opened.thread_id.clone())
                    .or_insert_with(|| SessionUsageLedger {
                        session_id: session_id.to_string(),
                        ..Default::default()
                    });
            ledger.session_id = session_id.to_string();
            if !init_profiles.is_empty() {
                ledger.quota_profiles = init_profiles;
            }
            if !init_snapshots.is_empty() {
                ledger.quota_snapshots = init_snapshots;
            }
        }

        let initial_checkpoint =
            (matches!(spec.open_mode, SessionOpenMode::Create)).then(|| SessionCheckpoint {
                checkpoint_id: format!("ckpt-{session_id}-0"),
                session_id: session_id.to_string(),
                turn_seq: 0,
                turn_id: "init".into(),
                runtime_ref: None,
                workspace_ref: None,
                tape_seq: 0,
                created_at_ms: epoch_now_ms(),
                label: Some("initial".into()),
            });

        Ok(RuntimeSessionHandle {
            runtime_session_id: opened.thread_id,
            resolved_model: Some(resolved_model),
            resolved_account_id,
            initial_checkpoint,
        })
    }

    pub async fn start_turn(
        &self,
        runtime_session_id: &str,
        input: TurnInput,
    ) -> Result<(), String> {
        let imp_turn_id = input.turn_id.trim().to_string();
        if imp_turn_id.is_empty() {
            return Err("turn_id must not be empty".into());
        }

        let (conn, params, timeout, turn_id_tx) = {
            let mut sessions = lock_or_recover(&self.shared.sessions);
            let sess = sessions
                .get_mut(runtime_session_id)
                .ok_or_else(|| format!("Codex session '{runtime_session_id}' is not open"))?;
            if !sess.conn.is_alive() {
                return Err(format!(
                    "Codex session '{runtime_session_id}' is disconnected"
                ));
            }
            if sess.active_turn.is_some() {
                return Err(format!(
                    "Codex session '{runtime_session_id}' already has an active turn"
                ));
            }
            let params = build_turn_start_params(
                &sess.thread_id,
                &sess.cwd,
                &sess.cfg,
                &sess.model,
                sess.effort,
                &input,
            )?;
            let eff_model = input
                .model_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&sess.model)
                .to_string();
            let turn_seq = sess.completed_turns.saturating_add(1);
            let checkpoint_id = format!("ckpt-{}-{turn_seq}", sess.session_id);
            let (turn_id_tx, _turn_id_rx) = watch::channel(None);
            sess.active_turn = Some(ActiveTurnState {
                impromptu_turn_id: imp_turn_id.clone(),
                codex_turn_id: None,
                turn_seq,
                model: eff_model,
                checkpoint_id,
                started_at: Instant::now(),
                turn_id_tx: turn_id_tx.clone(),
                streamed_msg_items: BTreeSet::new(),
                streamed_thought_items: BTreeSet::new(),
                assistant_text: String::new(),
                latest_usage: None,
                turn_baseline_total: None,
                saw_long_context: false,
                billed_usd: None,
                shadow_usd: None,
                last_error: None,
            });
            (
                Arc::clone(&sess.conn),
                params,
                Duration::from_millis(sess.cfg.request_timeout_ms),
                turn_id_tx,
            )
        };

        match conn.call(METHOD_CODEX_TURN_START, params, timeout).await {
            Ok(resp) => {
                let codex_turn_id = parse_turn_start_response(&resp)?;
                let mut sessions = lock_or_recover(&self.shared.sessions);
                if let Some(sess) = sessions.get_mut(runtime_session_id) {
                    if let Some(active) = sess.active_turn.as_mut() {
                        if active.impromptu_turn_id == imp_turn_id {
                            active.codex_turn_id = Some(codex_turn_id.clone());
                        }
                    }
                }
                let _ = turn_id_tx.send_replace(Some(codex_turn_id));
                Ok(())
            }
            Err(err) => {
                let mut sessions = lock_or_recover(&self.shared.sessions);
                if let Some(sess) = sessions.get_mut(runtime_session_id) {
                    if sess
                        .active_turn
                        .as_ref()
                        .is_some_and(|a| a.impromptu_turn_id == imp_turn_id)
                    {
                        sess.active_turn = None;
                    }
                }
                Err(self.shared.credentials().scrub_str(&err))
            }
        }
    }

    pub async fn steer_turn(
        &self,
        runtime_session_id: &str,
        input: SteerInput,
    ) -> Result<(), String> {
        if input.prompt.trim().is_empty() {
            return Err("Codex turn/steer prompt must not be empty".into());
        }
        let (conn, thread_id, timeout, turn_id_rx) = {
            let sessions = lock_or_recover(&self.shared.sessions);
            let sess = sessions
                .get(runtime_session_id)
                .ok_or_else(|| format!("Codex session '{runtime_session_id}' is not open"))?;
            let active = sess.active_turn.as_ref().ok_or_else(|| {
                format!("Codex session '{runtime_session_id}' has no active turn to steer")
            })?;
            if active.impromptu_turn_id != input.turn_id.trim() {
                return Err(format!(
                    "steer turn_id '{}' does not match active turn '{}'",
                    input.turn_id, active.impromptu_turn_id
                ));
            }
            (
                Arc::clone(&sess.conn),
                sess.thread_id.clone(),
                Duration::from_millis(sess.cfg.request_timeout_ms),
                active.turn_id_tx.subscribe(),
            )
        };

        let codex_turn_id = resolve_codex_turn_id(turn_id_rx, timeout).await?;
        let params = build_turn_steer_params(&thread_id, &codex_turn_id, &input.prompt);
        conn.call(METHOD_CODEX_TURN_STEER, params, timeout)
            .await
            .map(|_| ())
            .map_err(|e| self.shared.credentials().scrub_str(&e))
    }

    pub async fn cancel_turn(
        &self,
        runtime_session_id: &str,
        reason: CancelReason,
    ) -> Result<(), String> {
        let maybe_active = {
            let sessions = lock_or_recover(&self.shared.sessions);
            let sess = sessions
                .get(runtime_session_id)
                .ok_or_else(|| format!("Codex session '{runtime_session_id}' is not open"))?;
            sess.active_turn.as_ref().map(|active| {
                (
                    Arc::clone(&sess.conn),
                    sess.thread_id.clone(),
                    Duration::from_millis(
                        sess.cfg.request_timeout_ms.min(MAX_INTERRUPT_TIMEOUT_MS),
                    ),
                    active.turn_id_tx.subscribe(),
                )
            })
        };

        let Some((conn, thread_id, timeout, turn_id_rx)) = maybe_active else {
            return Ok(());
        };

        // Unblock any server-initiated approval/question awaiting this turn before sending
        // `turn/interrupt` so the turn unwinds cleanly without deadlocking.
        conn.fail_close_thread_interactions(&thread_id, reason.as_str())
            .await;

        let codex_turn_id = match resolve_codex_turn_id(turn_id_rx, timeout).await {
            Ok(id) => id,
            Err(_) => {
                let still_active = lock_or_recover(&self.shared.sessions)
                    .get(runtime_session_id)
                    .is_some_and(|s| s.active_turn.is_some());
                if !still_active {
                    return Ok(());
                }
                return Err(format!(
                    "Codex session '{runtime_session_id}' interrupt failed: missing active turn_id"
                ));
            }
        };

        let params = build_turn_interrupt_params(&thread_id, &codex_turn_id);
        match conn
            .call(METHOD_CODEX_TURN_INTERRUPT, params, timeout)
            .await
        {
            Ok(_) => Ok(()),
            Err(err) => {
                let sole_session = lock_or_recover(&conn.attached_threads).len() <= 1;
                if sole_session && err.contains("timed out") {
                    conn.terminate_and_reap("codex app-server unresponsive to turn/interrupt");
                }
                Err(self.shared.credentials().scrub_str(&err))
            }
        }
    }

    pub async fn reply_interaction(
        &self,
        runtime_session_id: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        let conn = {
            let sessions = lock_or_recover(&self.shared.sessions);
            let sess = sessions
                .get(runtime_session_id)
                .ok_or_else(|| format!("Codex session '{runtime_session_id}' is not open"))?;
            Arc::clone(&sess.conn)
        };
        conn.reply_interaction(runtime_session_id, &decision.interaction_id, &decision)
            .await
            .map_err(|e| self.shared.credentials().scrub_str(&e))
    }

    pub async fn revert_session(
        &self,
        runtime_session_id: &str,
        checkpoint: &SessionCheckpoint,
    ) -> Result<SessionCheckpoint, String> {
        let (conn, thread_id, current_turns, timeout) = {
            let sessions = lock_or_recover(&self.shared.sessions);
            let sess = sessions
                .get(runtime_session_id)
                .ok_or_else(|| format!("Codex session '{runtime_session_id}' is not open"))?;
            if sess.active_turn.is_some() {
                return Err(format!(
                    "cannot revert Codex session '{runtime_session_id}' while a turn is active"
                ));
            }
            if let Some(expected_ref) = checkpoint
                .runtime_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if checkpoint.turn_seq > 0 && sess.turn_history.len() as u64 == sess.completed_turns
                {
                    if let Some(recorded) =
                        sess.turn_history.get((checkpoint.turn_seq - 1) as usize)
                    {
                        if recorded != expected_ref {
                            return Err(format!(
                                "cannot revert Codex thread '{runtime_session_id}': checkpoint ref '{expected_ref}' does not match recorded turn '{recorded}' at turn_seq {}",
                                checkpoint.turn_seq
                            ));
                        }
                    }
                }
            }
            (
                Arc::clone(&sess.conn),
                sess.thread_id.clone(),
                sess.completed_turns,
                Duration::from_millis(sess.cfg.request_timeout_ms),
            )
        };

        if checkpoint.turn_seq > current_turns {
            return Err(format!(
                "cannot revert Codex thread '{thread_id}' to future turn_seq {} (current {current_turns})",
                checkpoint.turn_seq
            ));
        }

        let num_turns = current_turns - checkpoint.turn_seq;
        if num_turns > 0 {
            let params = build_thread_rollback_params(&thread_id, num_turns);
            conn.call(METHOD_CODEX_THREAD_ROLLBACK, params, timeout)
                .await
                .map_err(|e| self.shared.credentials().scrub_str(&e))?;

            let mut sessions = lock_or_recover(&self.shared.sessions);
            if let Some(sess) = sessions.get_mut(runtime_session_id) {
                sess.completed_turns = checkpoint.turn_seq;
                let drop_n = (num_turns as usize).min(sess.turn_history.len());
                let keep = sess.turn_history.len() - drop_n;
                sess.turn_history.truncate(keep);
            }
        }

        Ok(checkpoint.clone())
    }

    pub async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        let removed = {
            let mut sessions = lock_or_recover(&self.shared.sessions);
            sessions.remove(runtime_session_id)
        };
        let Some(sess) = removed else {
            return Ok(());
        };
        lock_or_recover(&sess.conn.attached_threads).remove(&sess.thread_id);

        // Immediately auto-respond with fail-closed Cancel to any remaining pending
        // server-initiated approval, question, and elicitation RPCs on this session (matching
        // `InboxBroker::cancel_session(&sid, "session_closed")`).
        sess.conn
            .fail_close_thread_interactions(&sess.thread_id, "session_closed")
            .await;

        if sess.conn.is_alive() {
            let close_timeout =
                Duration::from_millis(sess.cfg.request_timeout_ms.min(MAX_CLOSE_RPC_TIMEOUT_MS));
            if let Some(codex_tid) = sess.active_turn.and_then(|a| a.codex_turn_id) {
                let _ = sess
                    .conn
                    .call(
                        METHOD_CODEX_TURN_INTERRUPT,
                        build_turn_interrupt_params(&sess.thread_id, &codex_tid),
                        close_timeout,
                    )
                    .await;
            }
            let _ = sess
                .conn
                .call(
                    METHOD_CODEX_THREAD_UNSUBSCRIBE,
                    json!({ "threadId": sess.thread_id }),
                    close_timeout,
                )
                .await;
        }
        Ok(())
    }

    pub async fn usage_snapshot(
        &self,
        runtime_session_id: &str,
    ) -> Result<RuntimeUsageSnapshot, String> {
        let live = {
            let sessions = lock_or_recover(&self.shared.sessions);
            sessions.get(runtime_session_id).map(|s| {
                (
                    Arc::clone(&s.conn),
                    s.account_id.clone(),
                    Duration::from_millis(s.cfg.request_timeout_ms.min(5_000)),
                )
            })
        };

        if let Some((conn, acct_id, timeout)) = live {
            if conn.is_alive() && refresh_conn_rate_limits(&conn, timeout).await.is_ok() {
                if let Ok((_, profiles, snapshots)) =
                    self.shared.resolve_session_quota(&conn, acct_id.as_deref())
                {
                    let mut ledgers = lock_or_recover(&self.shared.usage_ledgers);
                    if let Some(ledger) = ledgers.get_mut(runtime_session_id) {
                        if !profiles.is_empty() {
                            ledger.quota_profiles = profiles;
                        }
                        if !snapshots.is_empty() {
                            ledger.quota_snapshots = snapshots;
                        }
                    }
                }
            }
        }

        let ledgers = lock_or_recover(&self.shared.usage_ledgers);
        Ok(ledgers
            .get(runtime_session_id)
            .map(SessionUsageLedger::to_snapshot)
            .unwrap_or_default())
    }
}
