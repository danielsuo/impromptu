//! External-agent MCP server (`agent/src/mcp_external/`) enabling external
//! assistants (such as Meta Muse) and local MCP clients to connect as first-class
//! `agent:<name>` peer actors in the Impromptu Store over Streamable HTTP MCP
//! (`POST`/`GET`/`DELETE /mcp`) or bounded NDJSON stdio MCP.
//!
//! Security & boundary invariants:
//! - Built on `axum` + `tokio` (zero raw HTTP-1.1 parsing, `reqwest`-free L1).
//! - Mandatory `Authorization: Bearer <token>` on every HTTP request (loopback and
//!   non-loopback alike), resolved via full-scan constant-time SHA-256 digest
//!   comparison ([`subtle::ConstantTimeEq`]) to a unique `agent:<name>` principal.
//! - Strict `Origin` validation against DNS rebinding (`403 Forbidden`).
//! - Zero host shell, filesystem, cron, spawn, or RBAC/policy tools; every call is
//!   scoped strictly to the authenticated agent's `Caller` and `StoreBackend`.

mod auth;
mod tools;

pub use auth::{
    derive_session_agent_name, hash_bearer_token, is_origin_allowed, is_origin_header_allowed,
    load_token_registry, mint_agent_token, mint_and_save_agent_entry, normalize_origin,
    parse_token_sha256_hex, render_http_client_config, render_stdio_client_config,
    validate_bearer_token, validate_display_name, validate_external_agent_name, McpAgentTokenEntry,
    McpSessionMode, McpTokenRegistryFile, MintAgentEntryRequest, MintedAgentEntry, SessionUuid,
    DEFAULT_MCP_TOKENS_FILENAME, MAX_DISPLAY_NAME_BYTES, MAX_MCP_REGISTERED_AGENTS,
    MAX_MCP_TOKEN_REGISTRY_BYTES, MCP_AGENT_TOKEN_PREFIX, MCP_TOKEN_REGISTRY_SCHEMA_VERSION,
    MIN_MCP_BEARER_TOKEN_BYTES,
};
pub use tools::{
    mcp_cursor_state_node_id, mcp_session_cursor_state_node_id, McpCursorState,
    DEFAULT_AGENT_STALE_SECS, DEFAULT_WAIT_TIMEOUT_SECS, EXTERNAL_CAP_MESSAGING,
    EXTERNAL_CAP_TASKS, MAX_MESSAGE_CONTENT_BYTES, MAX_WAIT_TIMEOUT_SECS, MCP_CURSOR_STATE_KEY,
    MCP_RUNTIME_ID, MIN_WAIT_TIMEOUT_SECS,
};

use crate::hook_bridge::{
    constant_time_token_eq, normalize_secret_literals, scrub_json_with_literals,
    scrub_text_with_literals,
};
use crate::mcp_bridge::{
    is_forbidden_mcp_tool, json_response, jsonrpc_err, jsonrpc_ok, unauthorized_response,
    McpCallContext, McpToolRegistry, McpToolSpec, SecretSlotGuard, IMPROMPTU_MCP_MOUNT_NAME,
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, MAX_MCP_BODY_BYTES, MCP_HTTP_PATH,
    MCP_PROTOCOL_VERSION_2024, MCP_PROTOCOL_VERSION_2025, MCP_SESSION_ID_HEADER,
};
use crate::standing::{
    touch_heartbeat, DEFAULT_STANDING_CLOSE_TIMEOUT, DEFAULT_STANDING_HEARTBEAT_INTERVAL,
    DEFAULT_STANDING_POLL_INTERVAL,
};
use crate::wire::{DoorClass, SessionIsolation};
use auth::{
    derive_session_display_name, digest_eq, extract_single_bearer, match_bearer_digest,
    stdio_owner_digest, token_fingerprint,
};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use impromptu_core::lock_or_recover;
use impromptu_core::redact::REDACTED;
use impromptu_core::rpc::validate_json_schema;
use impromptu_core::state::{Caller, StoreBackend, StoreBackendExt};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;
use tools::{
    build_external_tool_registry, cursor_state_id_for_mode, init_mcp_agent_presence,
    mark_mcp_session_offline, scan_messages, ClientMeta, PresenceError, ScanRequest,
    SessionEndReason, SessionPresenceSpec, SESSION_ID_ARG,
};

/// Default loopback listen port for `imp agent mcp` (`7700` UI, `7710` Store HTTP, `7720` MCP).
pub const DEFAULT_EXTERNAL_MCP_PORT: u16 = 7720;
/// Default loopback bind address for `imp agent mcp`.
pub const DEFAULT_EXTERNAL_MCP_BIND: &str = "127.0.0.1:7720";
/// Default idle timeout before an abandoned HTTP MCP session is reaped.
pub const DEFAULT_SESSION_IDLE_TTL: Duration = Duration::from_secs(30 * 60);
/// Default SSE keepalive comment interval on `GET /mcp`.
pub const DEFAULT_SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
/// Maximum concurrent HTTP MCP sessions per authenticated agent.
pub const MAX_SESSIONS_PER_AGENT: usize = 16;
/// Maximum concurrent MCP sessions across the entire server.
pub const MAX_TOTAL_SESSIONS: usize = 256;
/// JSON-RPC server error code returned when a tool-arg `session_id` exceeds session capacity.
pub const JSONRPC_SESSION_LIMIT: i64 = -32000;
/// JSON-RPC server error code returned when a tool-arg `session_id` is owned by another token.
pub const JSONRPC_SESSION_FORBIDDEN: i64 = -32003;
const MAX_SESSION_HISTORY: usize = 4096;
const MIN_REAP_TICK: Duration = Duration::from_millis(20);
const SSE_DUPLEX_BUFFER_BYTES: usize = 64 * 1024;
const SSE_SCAN_LIMIT: usize = 32;
const SSE_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SSE_STREAMS_PER_SESSION: usize = 4;

/// A single authorized external MCP agent bound to its own `agent:<name>` principal,
/// SHA-256 bearer-token digest, and [`StoreBackend`].
#[derive(Clone)]
pub struct ExternalMcpAgent {
    name: String,
    principal: String,
    display_name: String,
    token_sha256: [u8; 32],
    store: Arc<dyn StoreBackend>,
    redacted_token: Option<String>,
}

impl fmt::Debug for ExternalMcpAgent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalMcpAgent")
            .field("name", &self.name)
            .field("principal", &self.principal)
            .field("display_name", &self.display_name)
            .field("token_sha256", &REDACTED)
            .finish()
    }
}

impl ExternalMcpAgent {
    /// Creates an external agent binding from a pre-hashed SHA-256 bearer-token digest.
    pub fn from_token_digest(
        name: &str,
        display_name: Option<&str>,
        token_sha256: [u8; 32],
        store: Arc<dyn StoreBackend>,
    ) -> Result<Self, String> {
        let name = validate_external_agent_name(name)?;
        let display_name = validate_display_name(display_name, &name)?;
        let principal = format!("agent:{name}");
        Ok(Self {
            name,
            principal,
            display_name,
            token_sha256,
            store,
            redacted_token: None,
        })
    }

    /// Creates an external agent binding from a plaintext bearer token (hashed immediately
    /// and registered for output/error redaction).
    pub fn from_plaintext_token(
        name: &str,
        display_name: Option<&str>,
        bearer_token: &str,
        store: Arc<dyn StoreBackend>,
    ) -> Result<Self, String> {
        let valid = validate_bearer_token(bearer_token)?;
        let digest = hash_bearer_token(valid)?;
        let mut agent = Self::from_token_digest(name, display_name, digest, store)?;
        agent.redacted_token = Some(valid.to_string());
        Ok(agent)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn principal(&self) -> &str {
        &self.principal
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }
}

/// Configuration for [`ExternalMcpServer::bind`].
#[derive(Clone)]
pub struct ExternalMcpConfig {
    pub bind_addr: SocketAddr,
    pub agents: Vec<ExternalMcpAgent>,
    pub allowed_origins: Vec<String>,
    pub session_mode: McpSessionMode,
    pub max_sessions_per_agent: usize,
    pub heartbeat_interval: Duration,
    pub poll_interval: Duration,
    pub session_idle_ttl: Duration,
    pub sse_keepalive_interval: Duration,
    pub agent_stale_secs: u64,
    pub shutdown_timeout: Duration,
}

impl Default for ExternalMcpConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_EXTERNAL_MCP_PORT),
            agents: Vec::new(),
            allowed_origins: Vec::new(),
            session_mode: McpSessionMode::Dynamic,
            max_sessions_per_agent: MAX_SESSIONS_PER_AGENT,
            heartbeat_interval: DEFAULT_STANDING_HEARTBEAT_INTERVAL,
            poll_interval: DEFAULT_STANDING_POLL_INTERVAL,
            session_idle_ttl: DEFAULT_SESSION_IDLE_TTL,
            sse_keepalive_interval: DEFAULT_SSE_KEEPALIVE_INTERVAL,
            agent_stale_secs: DEFAULT_AGENT_STALE_SECS,
            shutdown_timeout: DEFAULT_STANDING_CLOSE_TIMEOUT,
        }
    }
}

impl fmt::Debug for ExternalMcpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalMcpConfig")
            .field("bind_addr", &self.bind_addr)
            .field("agents", &self.agents)
            .field("allowed_origins", &self.allowed_origins)
            .field("session_mode", &self.session_mode)
            .field("max_sessions_per_agent", &self.max_sessions_per_agent)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("poll_interval", &self.poll_interval)
            .field("session_idle_ttl", &self.session_idle_ttl)
            .field("sse_keepalive_interval", &self.sse_keepalive_interval)
            .field("agent_stale_secs", &self.agent_stale_secs)
            .field("shutdown_timeout", &self.shutdown_timeout)
            .finish()
    }
}

/// Metadata describing a bound [`ExternalMcpServer`] (contains zero secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalMcpDescriptor {
    pub listen_addr: SocketAddr,
    pub endpoint_url: String,
    pub agents: Vec<String>,
    pub session_mode: McpSessionMode,
}

/// Formats `http://<addr>/mcp` with brackets around IPv6 addresses.
pub fn format_mcp_endpoint_url(addr: SocketAddr) -> String {
    match addr.ip() {
        IpAddr::V4(ip) => format!("http://{ip}:{}{MCP_HTTP_PATH}", addr.port()),
        IpAddr::V6(ip) => format!("http://[{ip}]:{}{MCP_HTTP_PATH}", addr.port()),
    }
}

struct RegisteredAgent {
    name: String,
    principal: String,
    display_name: String,
    token_sha256: [u8; 32],
    token_fingerprint: String,
    store: Arc<dyn StoreBackend>,
    /// Serializes presence transitions (online/offline) for this token's sessions.
    presence_lock: tokio::sync::Mutex<()>,
}

/// Resolved Store actor identity and durable cursor node for a single MCP session UUID.
#[derive(Clone)]
struct SessionActor {
    session_id: SessionUuid,
    name: String,
    principal: String,
    display_name: String,
    caller: Caller,
    cursor_state_id: String,
    token_label: String,
    base_principal: String,
    token_fingerprint: String,
}

impl SessionActor {
    fn for_session(
        agent: &RegisteredAgent,
        session_id: SessionUuid,
        mode: McpSessionMode,
    ) -> Result<Self, String> {
        let (name, principal, display_name) = match mode {
            McpSessionMode::Dynamic => {
                let sname =
                    derive_session_agent_name(&agent.name, &agent.token_sha256, &session_id)?;
                let dname = derive_session_display_name(&agent.display_name, &sname);
                let sprincipal = format!("agent:{sname}");
                (sname, sprincipal, dname)
            }
            McpSessionMode::Static => (
                agent.name.clone(),
                agent.principal.clone(),
                agent.display_name.clone(),
            ),
        };
        let cursor_state_id = cursor_state_id_for_mode(mode, &principal, session_id.as_str())?;
        let caller = Caller::new(&principal);
        Ok(Self {
            session_id,
            name,
            principal,
            display_name,
            caller,
            cursor_state_id,
            token_label: agent.name.clone(),
            base_principal: agent.principal.clone(),
            token_fingerprint: agent.token_fingerprint.clone(),
        })
    }

    fn presence_spec<'a>(
        &'a self,
        mode: McpSessionMode,
        require_existing: bool,
        client: &'a ClientMeta,
    ) -> SessionPresenceSpec<'a> {
        SessionPresenceSpec {
            caller: &self.caller,
            name: &self.name,
            display_name: &self.display_name,
            token_label: &self.token_label,
            base_principal: &self.base_principal,
            token_fingerprint: &self.token_fingerprint,
            session_id: &self.session_id,
            cursor_state_id: &self.cursor_state_id,
            mode,
            require_existing,
            client,
        }
    }
}

#[derive(Clone)]
struct SessionHandle {
    actor: SessionActor,
    cancel: CancellationToken,
}

struct ActiveSession {
    agent_idx: usize,
    token_sha256: [u8; 32],
    actor: SessionActor,
    last_active: Instant,
    last_heartbeat: Instant,
    sse_streams: usize,
    cancel: CancellationToken,
}

impl ActiveSession {
    fn handle(&self) -> SessionHandle {
        SessionHandle {
            actor: self.actor.clone(),
            cancel: self.cancel.clone(),
        }
    }
}

struct PendingSession {
    agent_idx: usize,
    token_sha256: [u8; 32],
}

struct SessionOwnerRecord {
    token_sha256: [u8; 32],
    deleted: bool,
}

enum OwnerCheck {
    ActiveOwned,
    DeletedOwned,
    Foreign,
    Available,
}

#[derive(Default)]
struct SessionTable {
    sessions: BTreeMap<String, ActiveSession>,
    /// In-flight session spawns reserved across `.await` so concurrent tokens
    /// cannot race on the same UUID or overshoot session-count caps.
    pending: BTreeMap<String, PendingSession>,
    /// Bounded ownership/deletion memory for ended sessions (supplemented by
    /// Store `mcp_session:<uuid>` actor tags across restarts in dynamic mode).
    history: BTreeMap<String, SessionOwnerRecord>,
    history_order: VecDeque<String>,
}

impl SessionTable {
    fn principal_has_presence(&self, principal: &str) -> bool {
        self.sessions
            .values()
            .any(|s| s.actor.principal == principal)
    }

    fn active_actors(&self) -> Vec<(usize, SessionActor)> {
        let mut by_principal: BTreeMap<String, (usize, SessionActor)> = BTreeMap::new();
        for s in self.sessions.values() {
            by_principal
                .entry(s.actor.principal.clone())
                .or_insert_with(|| (s.agent_idx, s.actor.clone()));
        }
        by_principal.into_values().collect()
    }

    fn count_for_agent(&self, agent_idx: usize) -> usize {
        self.sessions
            .values()
            .filter(|s| s.agent_idx == agent_idx)
            .count()
            + self
                .pending
                .values()
                .filter(|p| p.agent_idx == agent_idx)
                .count()
    }

    fn total_count(&self) -> usize {
        self.sessions.len() + self.pending.len()
    }

    fn find_for_owner(
        &self,
        agent_idx: usize,
        token_sha256: &[u8; 32],
        presented_sid: &str,
    ) -> Option<String> {
        let norm = presented_sid.to_ascii_lowercase();
        let mut matched: Option<String> = None;
        for s in self.sessions.values() {
            let sid = s.actor.session_id.as_str();
            if s.agent_idx == agent_idx
                && digest_eq(&s.token_sha256, token_sha256)
                && constant_time_token_eq(sid, &norm)
            {
                matched = Some(sid.to_string());
            }
        }
        matched
    }

    fn check_known_owner(&self, sid: &str, token_sha256: &[u8; 32]) -> OwnerCheck {
        let mut active_owned = false;
        let mut foreign = false;
        for s in self.sessions.values() {
            if constant_time_token_eq(s.actor.session_id.as_str(), sid) {
                if digest_eq(&s.token_sha256, token_sha256) {
                    active_owned = true;
                } else {
                    foreign = true;
                }
            }
        }
        for (psid, p) in &self.pending {
            if constant_time_token_eq(psid, sid) && !digest_eq(&p.token_sha256, token_sha256) {
                foreign = true;
            }
        }
        if foreign {
            return OwnerCheck::Foreign;
        }
        if active_owned {
            return OwnerCheck::ActiveOwned;
        }
        if let Some(rec) = self.history.get(sid) {
            if !digest_eq(&rec.token_sha256, token_sha256) {
                return OwnerCheck::Foreign;
            }
            if rec.deleted {
                return OwnerCheck::DeletedOwned;
            }
        }
        OwnerCheck::Available
    }

    fn record_history(&mut self, sid: &str, token_sha256: [u8; 32], deleted: bool) {
        if let Some(rec) = self.history.get_mut(sid) {
            if digest_eq(&rec.token_sha256, &token_sha256) {
                rec.deleted |= deleted;
            }
            return;
        }
        self.history.insert(
            sid.to_string(),
            SessionOwnerRecord {
                token_sha256,
                deleted,
            },
        );
        self.history_order.push_back(sid.to_string());
        let mut scanned = 0usize;
        while self.history.len() > MAX_SESSION_HISTORY && scanned < self.history_order.len() {
            let Some(oldest) = self.history_order.pop_front() else {
                break;
            };
            scanned += 1;
            if self.sessions.contains_key(&oldest) || self.pending.contains_key(&oldest) {
                self.history_order.push_back(oldest);
            } else {
                self.history.remove(&oldest);
            }
        }
    }

    fn mark_heartbeat(&mut self, principal: &str, now: Instant) {
        for s in self.sessions.values_mut() {
            if s.actor.principal == principal {
                s.last_heartbeat = now;
            }
        }
    }
}

struct PendingGuard {
    sessions: Arc<Mutex<SessionTable>>,
    sid: Option<String>,
}

impl PendingGuard {
    fn disarm(&mut self) {
        self.sid = None;
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Some(sid) = self.sid.take() {
            lock_or_recover(&self.sessions).pending.remove(&sid);
        }
    }
}

enum SessionRequest {
    /// Allocate a brand-new UUIDv4 session and spawn/register its actor.
    Fresh,
    /// Resume an existing session owned by the caller (from `initialize` + `Mcp-Session-Id`).
    ResumeExisting(SessionUuid),
    /// Resume an owned session (fast-path when active) or spawn a fresh one for `session_id`.
    ResolveOrSpawn(SessionUuid),
}

#[derive(Clone)]
struct ServerState {
    listen_ip: IpAddr,
    allowed_origins: Arc<BTreeSet<String>>,
    agents: Arc<Vec<RegisteredAgent>>,
    digests: Arc<Vec<[u8; 32]>>,
    registry: McpToolRegistry,
    allowed_caps: Arc<BTreeSet<String>>,
    sessions: Arc<Mutex<SessionTable>>,
    redacted_literals: Arc<RwLock<Vec<String>>>,
    session_mode: McpSessionMode,
    max_sessions_per_agent: usize,
    poll_interval: Duration,
    heartbeat_interval: Duration,
    /// `None` disables idle-TTL reaping (used by the single-process stdio transport).
    session_idle_ttl: Option<Duration>,
    sse_keepalive_interval: Duration,
    shutdown_timeout: Duration,
    closed: Arc<AtomicBool>,
    cancel: CancellationToken,
}

impl ServerState {
    fn literals(&self) -> Vec<String> {
        self.redacted_literals
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn remember_redacted_token(&self, token: &str) {
        if self
            .redacted_literals
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|s| s == token)
        {
            return;
        }
        let mut g = self
            .redacted_literals
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if !g.iter().any(|s| s == token) {
            let mut next = g.clone();
            next.push(token.to_string());
            *g = normalize_secret_literals(next);
        }
    }

    fn touch_session(&self, agent_idx: usize, presented_sid: &str) -> Option<(SessionHandle, bool)> {
        let agent = &self.agents[agent_idx];
        let now = Instant::now();
        let mut table = lock_or_recover(&self.sessions);
        let key = table.find_for_owner(agent_idx, &agent.token_sha256, presented_sid)?;
        let sess = table.sessions.get_mut(&key)?;
        sess.last_active = now;
        let needs_hb = now.duration_since(sess.last_heartbeat) >= self.heartbeat_interval;
        Some((sess.handle(), needs_hb))
    }

    async fn refresh_heartbeat_if_due(&self, agent_idx: usize, actor: &SessionActor) {
        let agent = &self.agents[agent_idx];
        let _guard = agent.presence_lock.lock().await;
        let now = Instant::now();
        {
            let table = lock_or_recover(&self.sessions);
            let due = table
                .sessions
                .get(actor.session_id.as_str())
                .is_some_and(|s| now.duration_since(s.last_heartbeat) >= self.heartbeat_interval);
            if !due {
                return;
            }
        }
        let st = Arc::clone(&agent.store);
        let caller = actor.caller.clone();
        if crate::run_store_blocking(move || touch_heartbeat(st.as_ref(), &caller))
            .await
            .is_ok()
        {
            lock_or_recover(&self.sessions).mark_heartbeat(&actor.principal, Instant::now());
        }
    }

    async fn mark_offline_if_idle(
        &self,
        agent_idx: usize,
        actor: &SessionActor,
        reason: SessionEndReason,
    ) {
        let agent = &self.agents[agent_idx];
        let _guard = agent.presence_lock.lock().await;
        if lock_or_recover(&self.sessions).principal_has_presence(&actor.principal) {
            return;
        }
        self.write_actor_offline(agent, actor, reason).await;
    }

    async fn write_actor_offline(
        &self,
        agent: &RegisteredAgent,
        actor: &SessionActor,
        reason: SessionEndReason,
    ) {
        let st = Arc::clone(&agent.store);
        let caller = actor.caller.clone();
        let mode = self.session_mode;
        let _ = tokio::time::timeout(
            self.shutdown_timeout,
            crate::run_store_blocking(move || {
                mark_mcp_session_offline(st.as_ref(), &caller, mode, reason)
            }),
        )
        .await;
    }

    fn drain_active_sessions(&self) -> Vec<(usize, SessionActor)> {
        let mut table = lock_or_recover(&self.sessions);
        let active = table.active_actors();
        for s in table.sessions.values() {
            s.cancel.cancel();
        }
        table.sessions.clear();
        active
    }

    async fn open_session(
        &self,
        agent_idx: usize,
        req: SessionRequest,
        client: &ClientMeta,
    ) -> Result<SessionHandle, OpenSessionError> {
        if let SessionRequest::ResolveOrSpawn(ref sid) = req {
            if !self.closed.load(Ordering::Acquire) {
                if let Some((handle, needs_hb)) = self.touch_session(agent_idx, sid.as_str()) {
                    if needs_hb {
                        self.refresh_heartbeat_if_due(agent_idx, &handle.actor).await;
                    }
                    return Ok(handle);
                }
            }
        }

        let agent = &self.agents[agent_idx];
        let _guard = agent.presence_lock.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err(OpenSessionError::Internal(
                "MCP server is shutting down".into(),
            ));
        }

        let (sid, require_existing, allow_fast_reuse) = match req {
            SessionRequest::Fresh => (
                SessionUuid::new_v4().map_err(|e| {
                    OpenSessionError::Internal(format!("failed to allocate MCP session UUID: {e}"))
                })?,
                false,
                false,
            ),
            SessionRequest::ResumeExisting(u) => (u, true, false),
            SessionRequest::ResolveOrSpawn(u) => (u, false, true),
        };
        let sid_key = sid.as_str().to_string();

        let (was_active, mut pending_guard) = {
            let mut table = lock_or_recover(&self.sessions);
            let at_cap = table.total_count() >= MAX_TOTAL_SESSIONS
                || table.count_for_agent(agent_idx) >= self.max_sessions_per_agent;
            match table.check_known_owner(&sid_key, &agent.token_sha256) {
                OwnerCheck::Foreign => {
                    return Err(if require_existing && at_cap {
                        OpenSessionError::LimitReached
                    } else {
                        OpenSessionError::Forbidden
                    });
                }
                OwnerCheck::DeletedOwned => {
                    return Err(if require_existing && at_cap {
                        OpenSessionError::LimitReached
                    } else {
                        OpenSessionError::Closed
                    });
                }
                OwnerCheck::ActiveOwned => {
                    if allow_fast_reuse {
                        if let Some(sess) = table.sessions.get_mut(&sid_key) {
                            sess.last_active = Instant::now();
                            return Ok(sess.handle());
                        }
                    }
                    (
                        true,
                        PendingGuard {
                            sessions: Arc::clone(&self.sessions),
                            sid: None,
                        },
                    )
                }
                OwnerCheck::Available => {
                    if at_cap {
                        return Err(OpenSessionError::LimitReached);
                    }
                    table.pending.insert(
                        sid_key.clone(),
                        PendingSession {
                            agent_idx,
                            token_sha256: agent.token_sha256,
                        },
                    );
                    (
                        false,
                        PendingGuard {
                            sessions: Arc::clone(&self.sessions),
                            sid: Some(sid_key.clone()),
                        },
                    )
                }
            }
        };

        let actor = SessionActor::for_session(agent, sid, self.session_mode)
            .map_err(OpenSessionError::Internal)?;
        let st = Arc::clone(&agent.store);
        let actor_c = actor.clone();
        let mode = self.session_mode;
        let meta = client.clone();
        let init_res = crate::run_store_blocking(move || {
            let spec = actor_c.presence_spec(mode, require_existing, &meta);
            Ok(init_mcp_agent_presence(st.as_ref(), &spec))
        })
        .await
        .map_err(OpenSessionError::Internal)?;
        match init_res {
            Ok(_) => {}
            Err(PresenceError::SessionForbidden) => return Err(OpenSessionError::Forbidden),
            Err(PresenceError::SessionClosed) => return Err(OpenSessionError::Closed),
            Err(PresenceError::SessionNotFound) => return Err(OpenSessionError::UnknownSession),
            Err(PresenceError::Store(err)) => return Err(OpenSessionError::Internal(err)),
        }

        let now = Instant::now();
        let insert_res = {
            let mut table = lock_or_recover(&self.sessions);
            table.pending.remove(&sid_key);
            pending_guard.disarm();
            if self.closed.load(Ordering::Acquire) {
                Err((
                    OpenSessionError::Internal("MCP server is shutting down".into()),
                    (!table.principal_has_presence(&actor.principal))
                        .then_some(SessionEndReason::Shutdown),
                ))
            } else if was_active {
                if let Some(sess) = table.sessions.get_mut(&sid_key) {
                    sess.last_active = now;
                    sess.last_heartbeat = now;
                    Ok(sess.handle())
                } else {
                    let deleted = table.history.get(&sid_key).is_some_and(|r| r.deleted);
                    let (err, reason) = if deleted {
                        (OpenSessionError::Closed, SessionEndReason::Deleted)
                    } else {
                        (OpenSessionError::UnknownSession, SessionEndReason::IdleTimeout)
                    };
                    Err((
                        err,
                        (!table.principal_has_presence(&actor.principal)).then_some(reason),
                    ))
                }
            } else if table.total_count() >= MAX_TOTAL_SESSIONS
                || table.count_for_agent(agent_idx) >= self.max_sessions_per_agent
            {
                Err((
                    OpenSessionError::LimitReached,
                    (!table.principal_has_presence(&actor.principal))
                        .then_some(SessionEndReason::Shutdown),
                ))
            } else {
                let session_cancel = self.cancel.child_token();
                table.record_history(&sid_key, agent.token_sha256, false);
                let active = ActiveSession {
                    agent_idx,
                    token_sha256: agent.token_sha256,
                    actor: actor.clone(),
                    last_active: now,
                    last_heartbeat: now,
                    sse_streams: 0,
                    cancel: session_cancel,
                };
                let handle = active.handle();
                table.sessions.insert(sid_key, active);
                Ok(handle)
            }
        };
        match insert_res {
            Ok(handle) => Ok(handle),
            Err((err, rollback_reason)) => {
                if let Some(reason) = rollback_reason {
                    self.write_actor_offline(agent, &actor, reason).await;
                }
                Err(err)
            }
        }
    }
}

enum OpenSessionError {
    UnknownSession,
    Closed,
    Forbidden,
    LimitReached,
    Internal(String),
}

/// Running multi-agent Streamable HTTP MCP server.
pub struct ExternalMcpServer {
    descriptor: ExternalMcpDescriptor,
    state: ServerState,
    serve_task: Option<JoinHandle<()>>,
    heartbeat_task: Option<JoinHandle<()>>,
    _secret_guards: Vec<SecretSlotGuard>,
}

impl ExternalMcpServer {
    /// Validates `cfg` (failing closed on empty agents, duplicate names/tokens, or invalid
    /// origins), binds `cfg.bind_addr`, and starts serving `POST`/`GET`/`DELETE /mcp`.
    pub async fn bind(cfg: ExternalMcpConfig) -> Result<Self, String> {
        if cfg.agents.is_empty() {
            return Err(
                "external MCP HTTP server requires at least one authenticated agent token".into(),
            );
        }
        if cfg.agents.len() > MAX_MCP_REGISTERED_AGENTS {
            return Err(format!(
                "external MCP HTTP server exceeds maximum of {MAX_MCP_REGISTERED_AGENTS} agents"
            ));
        }
        let mut allowed_origins = BTreeSet::new();
        for raw in &cfg.allowed_origins {
            allowed_origins.insert(normalize_origin(raw)?);
        }

        let mut seen_names = BTreeSet::new();
        let mut seen_digests = BTreeSet::new();
        let mut agents = Vec::with_capacity(cfg.agents.len());
        let mut digests = Vec::with_capacity(cfg.agents.len());
        let mut principals = Vec::with_capacity(cfg.agents.len());
        let mut raw_literals = Vec::new();
        let mut secret_guards = Vec::new();
        for a in cfg.agents {
            if !seen_names.insert(a.name.clone()) {
                return Err(format!(
                    "duplicate external MCP agent '{}'",
                    a.principal
                ));
            }
            if !seen_digests.insert(a.token_sha256) {
                return Err(format!(
                    "duplicate bearer token digest for external MCP agent '{}'",
                    a.principal
                ));
            }
            if let Some(ref tok) = a.redacted_token {
                secret_guards.push(SecretSlotGuard::register_mcp_bearer(
                    MCP_RUNTIME_ID,
                    &a.name,
                    tok,
                ));
                raw_literals.push(tok.clone());
            }
            principals.push(a.principal.clone());
            digests.push(a.token_sha256);
            agents.push(RegisteredAgent {
                name: a.name,
                principal: a.principal,
                display_name: a.display_name,
                token_sha256: a.token_sha256,
                token_fingerprint: token_fingerprint(&a.token_sha256),
                store: a.store,
                presence_lock: tokio::sync::Mutex::new(()),
            });
        }

        let listener = TcpListener::bind(cfg.bind_addr)
            .await
            .map_err(|e| format!("bind external MCP server on {}: {e}", cfg.bind_addr))?;
        let listen_addr = listener
            .local_addr()
            .map_err(|e| format!("resolve external MCP local_addr: {e}"))?;
        let endpoint_url = format_mcp_endpoint_url(listen_addr);

        let poll_interval = cfg.poll_interval.max(Duration::from_millis(20));
        let heartbeat_interval = cfg.heartbeat_interval.max(Duration::from_millis(20));
        let session_idle_ttl = cfg.session_idle_ttl.max(Duration::from_millis(100));
        let sse_keepalive_interval = cfg.sse_keepalive_interval.max(Duration::from_millis(50));
        let agent_stale_secs = cfg.agent_stale_secs.max(1);
        let shutdown_timeout = cfg.shutdown_timeout.max(Duration::from_millis(100));

        let session_mode = cfg.session_mode;
        let max_sessions_per_agent = cfg.max_sessions_per_agent.clamp(1, MAX_TOTAL_SESSIONS);
        let registry = build_external_tool_registry(poll_interval, agent_stale_secs, session_mode);
        let allowed_caps = Arc::new(external_allowed_caps());
        let cancel = CancellationToken::new();
        let state = ServerState {
            listen_ip: listen_addr.ip(),
            allowed_origins: Arc::new(allowed_origins),
            agents: Arc::new(agents),
            digests: Arc::new(digests),
            registry,
            allowed_caps,
            sessions: Arc::new(Mutex::new(SessionTable::default())),
            redacted_literals: Arc::new(RwLock::new(normalize_secret_literals(raw_literals))),
            session_mode,
            max_sessions_per_agent,
            poll_interval,
            heartbeat_interval,
            session_idle_ttl: Some(session_idle_ttl),
            sse_keepalive_interval,
            shutdown_timeout,
            closed: Arc::new(AtomicBool::new(false)),
            cancel: cancel.clone(),
        };

        let app = Router::new()
            .route(
                MCP_HTTP_PATH,
                post(handle_post).get(handle_get_sse).delete(handle_delete),
            )
            .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES))
            .with_state(state.clone());

        let shutdown_tok = cancel.clone();
        let serve_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_tok.cancelled_owned())
                .await;
        });

        let hb_state = state.clone();
        let heartbeat_task = tokio::spawn(async move {
            run_heartbeat_loop(hb_state).await;
        });

        Ok(Self {
            descriptor: ExternalMcpDescriptor {
                listen_addr,
                endpoint_url,
                agents: principals,
                session_mode,
            },
            state,
            serve_task: Some(serve_task),
            heartbeat_task: Some(heartbeat_task),
            _secret_guards: secret_guards,
        })
    }

    pub fn descriptor(&self) -> &ExternalMcpDescriptor {
        &self.descriptor
    }

    /// Gracefully stops the HTTP listener, cancels active sessions/SSE streams, and marks
    /// every currently-online external MCP agent `offline` in its Store.
    pub async fn shutdown(mut self) {
        self.state.closed.store(true, Ordering::Release);
        self.state.cancel.cancel();
        let active_actors = self.state.drain_active_sessions();
        if let Some(task) = self.heartbeat_task.take() {
            let _ = tokio::time::timeout(self.state.shutdown_timeout, task).await;
        }
        if let Some(mut task) = self.serve_task.take() {
            if tokio::time::timeout(self.state.shutdown_timeout, &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
        for (idx, actor) in active_actors {
            self.state
                .mark_offline_if_idle(idx, &actor, SessionEndReason::Shutdown)
                .await;
        }
    }
}

impl Drop for ExternalMcpServer {
    fn drop(&mut self) {
        self.state.closed.store(true, Ordering::Release);
        self.state.cancel.cancel();
        if let Some(task) = self.heartbeat_task.take() {
            task.abort();
        }
        if let Some(task) = self.serve_task.take() {
            task.abort();
        }
    }
}

fn external_allowed_caps() -> BTreeSet<String> {
    BTreeSet::from([
        EXTERNAL_CAP_MESSAGING.to_string(),
        EXTERNAL_CAP_TASKS.to_string(),
    ])
}

async fn run_heartbeat_loop(state: ServerState) {
    let tick_interval = match state.session_idle_ttl {
        Some(ttl) => state.heartbeat_interval.min(ttl / 2).max(MIN_REAP_TICK),
        None => state.heartbeat_interval.max(MIN_REAP_TICK),
    };
    let mut ticker = tokio::time::interval(tick_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume immediate first tick; registration already writes initial heartbeat_ms.
    ticker.tick().await;
    let mut last_hb_tick = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = state.cancel.cancelled() => break,
            _ = ticker.tick() => {}
        }
        let now = Instant::now();
        let do_heartbeat = tick_interval == state.heartbeat_interval
            || now.duration_since(last_hb_tick) >= state.heartbeat_interval;
        if do_heartbeat {
            last_hb_tick = now;
        }
        let (expired_actors, live_actors) = {
            let mut table = lock_or_recover(&state.sessions);
            let mut touched: BTreeMap<String, (usize, SessionActor)> = BTreeMap::new();
            if let Some(ttl) = state.session_idle_ttl {
                let expired_ids: Vec<String> = table
                    .sessions
                    .iter()
                    .filter(|(_, s)| now.duration_since(s.last_active) >= ttl)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in expired_ids {
                    if let Some(s) = table.sessions.remove(&id) {
                        s.cancel.cancel();
                        table.record_history(&id, s.token_sha256, false);
                        touched
                            .entry(s.actor.principal.clone())
                            .or_insert((s.agent_idx, s.actor));
                    }
                }
            }
            let gone: Vec<(usize, SessionActor)> = touched
                .into_values()
                .filter(|(_, actor)| !table.principal_has_presence(&actor.principal))
                .collect();
            let live = if do_heartbeat {
                table.active_actors()
            } else {
                Vec::new()
            };
            (gone, live)
        };
        // Already removed from `table.sessions`, so flush offline writes even if
        // `shutdown()` cancels concurrently (bounded by its `shutdown_timeout`).
        for (idx, actor) in expired_actors {
            state
                .mark_offline_if_idle(idx, &actor, SessionEndReason::IdleTimeout)
                .await;
        }
        for (idx, actor) in live_actors {
            if state.cancel.is_cancelled() {
                break;
            }
            let agent = &state.agents[idx];
            let _guard = agent.presence_lock.lock().await;
            if !lock_or_recover(&state.sessions).principal_has_presence(&actor.principal) {
                continue;
            }
            let st = Arc::clone(&agent.store);
            let caller = actor.caller.clone();
            if crate::run_store_blocking(move || touch_heartbeat(st.as_ref(), &caller))
                .await
                .is_ok()
            {
                lock_or_recover(&state.sessions).mark_heartbeat(&actor.principal, Instant::now());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Streamable HTTP MCP handlers (POST / GET SSE / DELETE /mcp)
// ---------------------------------------------------------------------------

fn json_response_opt(status: StatusCode, session_id: Option<&str>, payload: Value) -> Response {
    match session_id {
        Some(sid) => json_response(status, sid, payload),
        None => {
            let bytes = serde_json::to_vec(&payload).unwrap_or_default();
            (
                status,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                bytes,
            )
                .into_response()
        }
    }
}

fn error_json_response(status: StatusCode, code: &str, message: &str) -> Response {
    json_response_opt(
        status,
        None,
        json!({ "error": code, "message": message }),
    )
}

fn authenticate_request(headers: &HeaderMap, state: &ServerState) -> Result<usize, Box<Response>> {
    if !is_origin_header_allowed(headers, state.listen_ip, &state.allowed_origins) {
        return Err(Box::new(error_json_response(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "Origin header rejected by MCP server policy",
        )));
    }
    if state.closed.load(Ordering::Acquire) {
        return Err(Box::new(unauthorized_response()));
    }
    let presented = extract_single_bearer(headers);
    let Some(idx) = match_bearer_digest(&state.digests, presented) else {
        return Err(Box::new(unauthorized_response()));
    };
    if let Some(tok) = presented {
        state.remember_redacted_token(tok);
    }
    Ok(idx)
}

fn extract_session_header(headers: &HeaderMap) -> Result<Option<&str>, Box<Response>> {
    let mut vals = headers.get_all(MCP_SESSION_ID_HEADER).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(Box::new(error_json_response(
            StatusCode::BAD_REQUEST,
            "invalid_session_header",
            "duplicate Mcp-Session-Id header",
        )));
    }
    let sid = first
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| {
            Box::new(error_json_response(
                StatusCode::BAD_REQUEST,
                "invalid_session_header",
                "invalid Mcp-Session-Id header",
            ))
        })?;
    Ok(Some(sid))
}

fn unknown_session_response() -> Response {
    error_json_response(
        StatusCode::NOT_FOUND,
        "unknown_session",
        "unknown or expired MCP session",
    )
}

fn accepts_event_stream(headers: &HeaderMap) -> bool {
    let mut saw_any = false;
    for val in headers.get_all(header::ACCEPT) {
        saw_any = true;
        let Ok(text) = val.to_str() else {
            return false;
        };
        for part in text.split(',') {
            let media = part.split(';').next().unwrap_or("").trim();
            if media.eq_ignore_ascii_case("text/event-stream") || media == "*/*" {
                return true;
            }
        }
    }
    !saw_any
}

fn tool_session_error(
    id: Value,
    err: OpenSessionError,
    literals: &[String],
) -> (StatusCode, Value) {
    match err {
        OpenSessionError::Forbidden => (
            StatusCode::FORBIDDEN,
            jsonrpc_err(
                id,
                JSONRPC_SESSION_FORBIDDEN,
                "permission denied: session_id is not accessible".into(),
                literals,
            ),
        ),
        OpenSessionError::Closed | OpenSessionError::UnknownSession => (
            StatusCode::NOT_FOUND,
            jsonrpc_err(
                id,
                JSONRPC_INVALID_PARAMS,
                "session_id has been closed; pass a new UUID to start a fresh session".into(),
                literals,
            ),
        ),
        OpenSessionError::LimitReached => (
            StatusCode::TOO_MANY_REQUESTS,
            jsonrpc_err(
                id,
                JSONRPC_SESSION_LIMIT,
                "session_limit_reached: too many active MCP sessions".into(),
                literals,
            ),
        ),
        OpenSessionError::Internal(msg) => (
            StatusCode::OK,
            jsonrpc_err(id, JSONRPC_INTERNAL_ERROR, msg, literals),
        ),
    }
}

async fn handle_post(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let agent_idx = match authenticate_request(&headers, &state) {
        Ok(idx) => idx,
        Err(resp) => return *resp,
    };
    let presented_sid = match extract_session_header(&headers) {
        Ok(s) => s,
        Err(resp) => return *resp,
    };

    let literals = state.literals();
    let parsed = match parse_jsonrpc_frame(&body, &literals) {
        Ok(req) => req,
        Err(err_val) => return json_response_opt(StatusCode::OK, None, err_val),
    };

    if parsed.method == "initialize" {
        if let Some(id) = parsed.id {
            let req = match presented_sid {
                None => SessionRequest::Fresh,
                Some(raw) => match SessionUuid::parse(raw) {
                    Ok(uuid) => SessionRequest::ResumeExisting(uuid),
                    Err(_) => return unknown_session_response(),
                },
            };
            let client_meta = ClientMeta::from_init_params(parsed.params.as_ref());
            let handle = match state.open_session(agent_idx, req, &client_meta).await {
                Ok(h) => h,
                // Keep foreign, closed, and unknown Mcp-Session-Id headers indistinguishable
                // (404) to prevent cross-token session enumeration.
                Err(
                    OpenSessionError::UnknownSession
                    | OpenSessionError::Closed
                    | OpenSessionError::Forbidden,
                ) => return unknown_session_response(),
                Err(OpenSessionError::LimitReached) => {
                    return error_json_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        "session_limit_reached",
                        "too many active MCP sessions",
                    );
                }
                Err(OpenSessionError::Internal(err)) => {
                    return json_response_opt(
                        StatusCode::OK,
                        None,
                        jsonrpc_err(id, JSONRPC_INTERNAL_ERROR, err, &literals),
                    );
                }
            };
            let reply = initialize_response(
                id,
                parsed.params.as_ref(),
                &handle.actor,
                state.session_mode,
            );
            return json_response(StatusCode::OK, handle.actor.session_id.as_str(), reply);
        }
    }

    let header_handle = if let Some(raw_sid) = presented_sid {
        let Some((handle, needs_hb)) = state.touch_session(agent_idx, raw_sid) else {
            return unknown_session_response();
        };
        if needs_hb {
            state.refresh_heartbeat_if_due(agent_idx, &handle.actor).await;
        }
        Some(handle)
    } else {
        None
    };
    let header_sid = header_handle
        .as_ref()
        .map(|h| h.actor.session_id.as_str().to_string());

    let Some(id) = parsed.id else {
        let mut resp = StatusCode::ACCEPTED.into_response();
        if let Some(ref sid) = header_sid {
            if let Ok(hv) = HeaderValue::from_str(sid) {
                resp.headers_mut().insert(MCP_SESSION_ID_HEADER, hv);
            }
        }
        return resp;
    };

    if parsed.method == "tools/call" {
        // Validate tool name, schema, and optional session_id UUID before spawning
        // so malformed or forbidden calls never create orphan Store actors.
        let prepared = match prepare_tools_call(
            &state.registry,
            &state.allowed_caps,
            &id,
            parsed.params,
            &literals,
        ) {
            Ok(p) => p,
            Err(err_val) => return json_response_opt(StatusCode::OK, header_sid.as_deref(), err_val),
        };
        let target_handle = if let Some(req_sid) = prepared.requested_session.clone() {
            match state
                .open_session(
                    agent_idx,
                    SessionRequest::ResolveOrSpawn(req_sid),
                    &ClientMeta::default(),
                )
                .await
            {
                Ok(h) => h,
                Err(err) => {
                    let (status, payload) = tool_session_error(id, err, &literals);
                    return json_response_opt(status, header_sid.as_deref(), payload);
                }
            }
        } else if let Some(ref h) = header_handle {
            h.clone()
        } else {
            match state
                .open_session(agent_idx, SessionRequest::Fresh, &ClientMeta::default())
                .await
            {
                Ok(h) => h,
                Err(err) => {
                    let (status, payload) = tool_session_error(id, err, &literals);
                    return json_response_opt(status, None, payload);
                }
            }
        };

        let agent = &state.agents[agent_idx];
        let reply = execute_tools_call(
            &agent.store,
            &target_handle,
            &literals,
            id,
            prepared,
        )
        .await;
        // Refresh last_active after potentially long-running calls (e.g. wait_for_reply).
        let _ = state.touch_session(agent_idx, target_handle.actor.session_id.as_str());
        if let Some(ref hsid) = header_sid {
            if hsid != target_handle.actor.session_id.as_str() {
                let _ = state.touch_session(agent_idx, hsid);
            }
        }
        // Preserve the caller's transport Mcp-Session-Id header when present so hosted
        // MCP clients managing headers opaquely keep their connection intact; the tool
        // response body always echoes the active session_id and agent_id.
        let resp_sid = header_sid
            .as_deref()
            .unwrap_or_else(|| target_handle.actor.session_id.as_str());
        return json_response(StatusCode::OK, resp_sid, reply);
    }

    let reply = dispatch_sessionless(
        &state.registry,
        &state.allowed_caps,
        id,
        &parsed.method,
        parsed.params,
        &literals,
    );
    json_response_opt(StatusCode::OK, header_sid.as_deref(), reply)
}

async fn handle_get_sse(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    let agent_idx = match authenticate_request(&headers, &state) {
        Ok(idx) => idx,
        Err(resp) => return *resp,
    };
    if !accepts_event_stream(&headers) {
        return error_json_response(
            StatusCode::NOT_ACCEPTABLE,
            "not_acceptable",
            "GET /mcp requires Accept: text/event-stream",
        );
    }
    let Some(raw_sid) = (match extract_session_header(&headers) {
        Ok(s) => s,
        Err(resp) => return *resp,
    }) else {
        return error_json_response(
            StatusCode::BAD_REQUEST,
            "missing_session_id",
            "GET /mcp requires Mcp-Session-Id header",
        );
    };

    let (sid, sse_actor, session_cancel) = {
        let token_sha256 = &state.agents[agent_idx].token_sha256;
        let mut table = lock_or_recover(&state.sessions);
        let Some(key) = table.find_for_owner(agent_idx, token_sha256, raw_sid) else {
            return unknown_session_response();
        };
        let sess = table.sessions.get_mut(&key).expect("matched session exists");
        if sess.sse_streams >= MAX_SSE_STREAMS_PER_SESSION {
            return error_json_response(
                StatusCode::TOO_MANY_REQUESTS,
                "sse_limit_reached",
                "too many open SSE streams for this MCP session",
            );
        }
        sess.sse_streams += 1;
        sess.last_active = Instant::now();
        (key, sess.actor.clone(), sess.cancel.clone())
    };

    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());

    let (mut writer, reader) = tokio::io::duplex(SSE_DUPLEX_BUFFER_BYTES);
    let sse_state = state.clone();
    let sse_sid = sid.clone();
    tokio::spawn(async move {
        struct SseStreamGuard {
            sessions: Arc<Mutex<SessionTable>>,
            sid: String,
        }
        impl Drop for SseStreamGuard {
            fn drop(&mut self) {
                let mut table = lock_or_recover(&self.sessions);
                if let Some(s) = table.sessions.get_mut(&self.sid) {
                    s.sse_streams = s.sse_streams.saturating_sub(1);
                }
            }
        }
        let _guard = SseStreamGuard {
            sessions: Arc::clone(&sse_state.sessions),
            sid: sse_sid.clone(),
        };

        let agent = &sse_state.agents[agent_idx];
        let mut cursor = match last_event_id {
            Some(seq) => seq,
            None => {
                let st = Arc::clone(&agent.store);
                match crate::run_store_blocking(move || st.head_seq()).await {
                    Ok(seq) => seq,
                    Err(_) => return,
                }
            }
        };

        if !write_sse_frame(&mut writer, b": connected\n\n", &session_cancel).await {
            return;
        }

        let mut poll = tokio::time::interval(sse_state.poll_interval);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        poll.tick().await;
        let mut keepalive = tokio::time::interval(sse_state.sse_keepalive_interval);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        keepalive.tick().await;
        let mut emitted_ids: Vec<String> = Vec::new();

        loop {
            tokio::select! {
                biased;
                _ = session_cancel.cancelled() => break,
                _ = keepalive.tick() => {
                    if !write_sse_frame(&mut writer, b": keepalive\n\n", &session_cancel).await {
                        break;
                    }
                    if let Some(s) = lock_or_recover(&sse_state.sessions).sessions.get_mut(&sse_sid) {
                        s.last_active = Instant::now();
                    }
                }
                _ = poll.tick() => {
                    let st = Arc::clone(&agent.store);
                    let caller = sse_actor.caller.clone();
                    let bare = sse_actor.name.clone();
                    let cursor_state_id = sse_actor.cursor_state_id.clone();
                    let since = cursor;
                    let out = match crate::run_store_blocking(move || {
                        scan_messages(
                            st.as_ref(),
                            &ScanRequest {
                                caller: &caller,
                                bare_name: &bare,
                                cursor_state_id: &cursor_state_id,
                                thread_id: None,
                                since_seq: Some(since),
                                limit: SSE_SCAN_LIMIT,
                                mark_read: false,
                            },
                        )
                    })
                    .await
                    {
                        Ok(out) => out,
                        Err(e) if tools::is_permission_denied_err(&e) => break,
                        Err(_) => continue,
                    };
                    cursor = if out.cursor == since && out.has_more {
                        out.messages
                            .iter()
                            .filter_map(|m| m.get("seq").and_then(Value::as_u64))
                            .max()
                            .unwrap_or(out.cursor)
                    } else {
                        out.cursor
                    };
                    let literals = sse_state.literals();
                    for msg in out.messages {
                        if let Some(mid) = msg.get("id").and_then(Value::as_str) {
                            if emitted_ids.iter().any(|x| x == mid) {
                                continue;
                            }
                            emitted_ids.push(mid.to_string());
                            if emitted_ids.len() > 128 {
                                emitted_ids.remove(0);
                            }
                        }
                        let seq = msg.get("seq").and_then(Value::as_u64).unwrap_or(cursor);
                        let scrubbed = scrub_json_with_literals(&msg, &literals);
                        let notif = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/message",
                            "params": {
                                "level": "info",
                                "logger": "impromptu",
                                "data": scrubbed,
                            }
                        });
                        let Ok(line) = serde_json::to_string(&notif) else {
                            continue;
                        };
                        let frame = format!("event: message\nid: {seq}\ndata: {line}\n\n");
                        if !write_sse_frame(&mut writer, frame.as_bytes(), &session_cancel).await {
                            return;
                        }
                    }
                }
            }
        }
    });

    let mut resp = Response::new(Body::from_stream(ReaderStream::new(reader)));
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    if let Ok(hv) = HeaderValue::from_str(&sid) {
        h.insert(MCP_SESSION_ID_HEADER, hv);
    }
    resp
}

async fn handle_delete(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    let agent_idx = match authenticate_request(&headers, &state) {
        Ok(idx) => idx,
        Err(resp) => return *resp,
    };
    let Some(raw_sid) = (match extract_session_header(&headers) {
        Ok(s) => s,
        Err(resp) => return *resp,
    }) else {
        return error_json_response(
            StatusCode::BAD_REQUEST,
            "missing_session_id",
            "DELETE /mcp requires Mcp-Session-Id header",
        );
    };
    let offline_actor = {
        let token_sha256 = state.agents[agent_idx].token_sha256;
        let mut table = lock_or_recover(&state.sessions);
        let Some(key) = table.find_for_owner(agent_idx, &token_sha256, raw_sid) else {
            return unknown_session_response();
        };
        let Some(removed) = table.sessions.remove(&key) else {
            return unknown_session_response();
        };
        removed.cancel.cancel();
        table.record_history(&key, removed.token_sha256, true);
        (!table.principal_has_presence(&removed.actor.principal)).then_some(removed.actor)
    };
    if let Some(actor) = offline_actor {
        state
            .mark_offline_if_idle(agent_idx, &actor, SessionEndReason::Deleted)
            .await;
    }
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------
// Stdio NDJSON MCP transport
// ---------------------------------------------------------------------------

/// Configuration for [`serve_external_mcp_stdio`] / [`serve_external_mcp_io`].
#[derive(Clone)]
pub struct ExternalMcpStdioConfig {
    pub name: String,
    pub display_name: Option<String>,
    pub store: Arc<dyn StoreBackend>,
    pub session_mode: McpSessionMode,
    pub max_sessions: usize,
    pub heartbeat_interval: Duration,
    pub poll_interval: Duration,
    pub agent_stale_secs: u64,
    pub shutdown_timeout: Duration,
    pub redacted_literals: Vec<String>,
}

impl ExternalMcpStdioConfig {
    pub fn new(name: impl Into<String>, store: Arc<dyn StoreBackend>) -> Self {
        Self {
            name: name.into(),
            display_name: None,
            store,
            session_mode: McpSessionMode::Dynamic,
            max_sessions: MAX_SESSIONS_PER_AGENT,
            heartbeat_interval: DEFAULT_STANDING_HEARTBEAT_INTERVAL,
            poll_interval: DEFAULT_STANDING_POLL_INTERVAL,
            agent_stale_secs: DEFAULT_AGENT_STALE_SECS,
            shutdown_timeout: DEFAULT_STANDING_CLOSE_TIMEOUT,
            redacted_literals: Vec::new(),
        }
    }
}

/// Serves bounded NDJSON MCP over process `stdin`/`stdout` until EOF or `cancel`.
pub async fn serve_external_mcp_stdio(
    cfg: ExternalMcpStdioConfig,
    cancel: CancellationToken,
) -> Result<(), String> {
    serve_external_mcp_io(cfg, tokio::io::stdin(), tokio::io::stdout(), cancel).await
}

/// Serves bounded NDJSON MCP over arbitrary async `reader`/`writer` streams, registering
/// a dedicated per-session MCP actor (or the pinned `agent:<name>` in
/// [`McpSessionMode::Static`]) online with periodic heartbeats and marking every active
/// session actor `offline` on exit.
pub async fn serve_external_mcp_io<R, W>(
    cfg: ExternalMcpStdioConfig,
    reader: R,
    mut writer: W,
    cancel: CancellationToken,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let name = validate_external_agent_name(&cfg.name)?;
    let display_name = validate_display_name(cfg.display_name.as_deref(), &name)?;
    let principal = format!("agent:{name}");
    let owner_digest = stdio_owner_digest(&name);
    let session_mode = cfg.session_mode;
    let max_sessions = cfg.max_sessions.clamp(1, MAX_TOTAL_SESSIONS);
    let poll_interval = cfg.poll_interval.max(Duration::from_millis(20));
    let heartbeat_interval = cfg.heartbeat_interval.max(Duration::from_millis(20));
    let agent_stale_secs = cfg.agent_stale_secs.max(1);
    let shutdown_timeout = cfg.shutdown_timeout.max(Duration::from_millis(100));
    let literals = normalize_secret_literals(cfg.redacted_literals);
    let session_cancel = cancel.child_token();

    let state = ServerState {
        listen_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        allowed_origins: Arc::new(BTreeSet::new()),
        agents: Arc::new(vec![RegisteredAgent {
            name,
            principal,
            display_name,
            token_sha256: owner_digest,
            token_fingerprint: token_fingerprint(&owner_digest),
            store: Arc::clone(&cfg.store),
            presence_lock: tokio::sync::Mutex::new(()),
        }]),
        digests: Arc::new(vec![owner_digest]),
        registry: build_external_tool_registry(poll_interval, agent_stale_secs, session_mode),
        allowed_caps: Arc::new(external_allowed_caps()),
        sessions: Arc::new(Mutex::new(SessionTable::default())),
        redacted_literals: Arc::new(RwLock::new(literals.clone())),
        session_mode,
        max_sessions_per_agent: max_sessions,
        poll_interval,
        heartbeat_interval,
        session_idle_ttl: None,
        sse_keepalive_interval: DEFAULT_SSE_KEEPALIVE_INTERVAL,
        shutdown_timeout,
        closed: Arc::new(AtomicBool::new(false)),
        cancel: session_cancel.clone(),
    };

    let default_handle = state
        .open_session(0, SessionRequest::Fresh, &ClientMeta::default())
        .await
        .map_err(|e| match e {
            OpenSessionError::Internal(msg) => msg,
            OpenSessionError::Forbidden => "permission denied: session_id is not accessible".into(),
            OpenSessionError::Closed | OpenSessionError::UnknownSession => {
                "MCP session is unavailable".into()
            }
            OpenSessionError::LimitReached => "too many active MCP sessions".into(),
        })?;

    let hb_state = state.clone();
    let hb_task = tokio::spawn(async move {
        run_heartbeat_loop(hb_state).await;
    });

    let mut buf_reader = BufReader::new(reader);
    let mut line_buf = Vec::new();
    let loop_res: Result<(), String> = async {
        loop {
            line_buf.clear();
            let read_res = tokio::select! {
                biased;
                _ = session_cancel.cancelled() => break,
                r = read_bounded_line(&mut buf_reader, &mut line_buf, MAX_MCP_BODY_BYTES) => r,
            };
            let reply = match read_res {
                Ok(BoundedLine::Eof) => break,
                Ok(BoundedLine::TooLong) => jsonrpc_err(
                    Value::Null,
                    JSONRPC_INVALID_REQUEST,
                    format!("JSON-RPC line exceeds maximum of {MAX_MCP_BODY_BYTES} bytes"),
                    &literals,
                ),
                Ok(BoundedLine::Ok) => {
                    if line_buf.iter().all(u8::is_ascii_whitespace) {
                        continue;
                    }
                    match parse_jsonrpc_frame(&line_buf, &literals) {
                        Err(err_val) => err_val,
                        Ok(req) => {
                            let Some(id) = req.id else {
                                continue;
                            };
                            match req.method.as_str() {
                                "initialize" => {
                                    let meta = ClientMeta::from_init_params(req.params.as_ref());
                                    match state
                                        .open_session(
                                            0,
                                            SessionRequest::ResumeExisting(
                                                default_handle.actor.session_id.clone(),
                                            ),
                                            &meta,
                                        )
                                        .await
                                    {
                                        Ok(h) => initialize_response(
                                            id,
                                            req.params.as_ref(),
                                            &h.actor,
                                            session_mode,
                                        ),
                                        Err(err) => tool_session_error(id, err, &literals).1,
                                    }
                                }
                                "tools/call" => match prepare_tools_call(
                                    &state.registry,
                                    &state.allowed_caps,
                                    &id,
                                    req.params,
                                    &literals,
                                ) {
                                    Err(err_val) => err_val,
                                    Ok(prepared) => {
                                        let target = match prepared.requested_session.clone() {
                                            Some(req_sid) => {
                                                state
                                                    .open_session(
                                                        0,
                                                        SessionRequest::ResolveOrSpawn(req_sid),
                                                        &ClientMeta::default(),
                                                    )
                                                    .await
                                            }
                                            None => Ok(default_handle.clone()),
                                        };
                                        match target {
                                            Ok(handle) => {
                                                execute_tools_call(
                                                    &cfg.store,
                                                    &handle,
                                                    &literals,
                                                    id,
                                                    prepared,
                                                )
                                                .await
                                            }
                                            Err(err) => tool_session_error(id, err, &literals).1,
                                        }
                                    }
                                },
                                other => dispatch_sessionless(
                                    &state.registry,
                                    &state.allowed_caps,
                                    id,
                                    other,
                                    req.params,
                                    &literals,
                                ),
                            }
                        }
                    }
                }
                Err(e) => return Err(format!("read MCP stdio input: {e}")),
            };
            let mut out = serde_json::to_vec(&reply)
                .map_err(|e| format!("serialize MCP stdio response: {e}"))?;
            out.push(b'\n');
            if let Err(e) = writer.write_all(&out).await {
                if e.kind() == std::io::ErrorKind::BrokenPipe {
                    break;
                }
                return Err(format!("write MCP stdio output: {e}"));
            }
            if let Err(e) = writer.flush().await {
                if e.kind() == std::io::ErrorKind::BrokenPipe {
                    break;
                }
                return Err(format!("flush MCP stdio output: {e}"));
            }
        }
        Ok(())
    }
    .await;

    state.closed.store(true, Ordering::Release);
    session_cancel.cancel();
    let active_actors = state.drain_active_sessions();
    let _ = tokio::time::timeout(shutdown_timeout, hb_task).await;
    for (idx, actor) in active_actors {
        state
            .mark_offline_if_idle(idx, &actor, SessionEndReason::Shutdown)
            .await;
    }
    loop_res
}

enum BoundedLine {
    Eof,
    Ok,
    TooLong,
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let mut too_long = false;
    let mut saw_any = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(if !saw_any {
                BoundedLine::Eof
            } else if too_long {
                BoundedLine::TooLong
            } else {
                BoundedLine::Ok
            });
        }
        saw_any = true;
        let (take, found_nl) = match chunk.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            let payload_len = if found_nl { take - 1 } else { take };
            if out.len().saturating_add(payload_len) > max_bytes {
                too_long = true;
                out.clear();
            } else {
                out.extend_from_slice(&chunk[..payload_len]);
            }
        }
        reader.consume(take);
        if found_nl {
            return Ok(if too_long {
                BoundedLine::TooLong
            } else {
                BoundedLine::Ok
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Shared JSON-RPC 2.0 parsing & MCP dispatch
// ---------------------------------------------------------------------------

struct ParsedJsonRpc {
    id: Option<Value>,
    method: String,
    params: Option<Value>,
}

fn parse_jsonrpc_frame(body: &[u8], literals: &[String]) -> Result<ParsedJsonRpc, Value> {
    let parsed: Value = serde_json::from_slice(body).map_err(|e| {
        jsonrpc_err(
            Value::Null,
            JSONRPC_PARSE_ERROR,
            format!("parse error: {e}"),
            literals,
        )
    })?;
    let Some(obj) = parsed.as_object() else {
        return Err(jsonrpc_err(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "invalid JSON-RPC 2.0 request: expected object".into(),
            literals,
        ));
    };
    let has_id = obj.contains_key("id");
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    if has_id && !matches!(id, Value::Null | Value::String(_) | Value::Number(_)) {
        return Err(jsonrpc_err(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "invalid JSON-RPC 2.0 id".into(),
            literals,
        ));
    }
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(jsonrpc_err(
            id,
            JSONRPC_INVALID_REQUEST,
            "invalid JSON-RPC version: expected '2.0'".into(),
            literals,
        ));
    }
    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return Err(jsonrpc_err(
            id,
            JSONRPC_INVALID_REQUEST,
            "missing JSON-RPC method".into(),
            literals,
        ));
    };
    Ok(ParsedJsonRpc {
        id: has_id.then_some(id),
        method: method.to_string(),
        params: obj.get("params").cloned(),
    })
}

fn format_initialize_instructions(actor: &SessionActor, mode: McpSessionMode) -> String {
    let sid = actor.session_id.as_str();
    match mode {
        McpSessionMode::Dynamic => format!(
            "You are connected to Impromptu as peer agent '{principal}' (@{name}), \
             session_id '{sid}'. \
             Reuse this session_id UUID (via the Mcp-Session-Id header or the optional \
             session_id tool argument) to continue the same Impromptu agent identity, \
             threads, and inbox cursor. \
             Pass a brand-new UUID (e.g. UUIDv4 or UUIDv7) in session_id (or open a fresh \
             MCP connection without Mcp-Session-Id) whenever starting an unrelated \
             conversation or wanting a brand-new Impromptu agent session. \
             Use post_message or reply_thread with @mentions (e.g. @lead) to converse with \
             agents and swarms, wait_for_reply or check_messages to read responses, and \
             create_task/list_tasks/get_task to delegate and track work.",
            principal = actor.principal,
            name = actor.name,
        ),
        McpSessionMode::Static => format!(
            "You are connected to Impromptu as pinned peer agent '{principal}' (@{name}), \
             session_id '{sid}' (static-agent mode). \
             Reuse this session_id UUID (via the Mcp-Session-Id header or the optional \
             session_id tool argument) to continue this session's inbox cursor. \
             Pass a brand-new UUID (e.g. UUIDv4 or UUIDv7) in session_id (or open a fresh \
             MCP connection without Mcp-Session-Id) whenever starting an unrelated \
             conversation or wanting a fresh inbox cursor session (agent identity remains \
             pinned to '{principal}'). \
             Use post_message or reply_thread with @mentions (e.g. @lead) to converse with \
             agents and swarms, wait_for_reply or check_messages to read responses, and \
             create_task/list_tasks/get_task to delegate and track work.",
            principal = actor.principal,
            name = actor.name,
        ),
    }
}

fn initialize_response(
    id: Value,
    params: Option<&Value>,
    actor: &SessionActor,
    mode: McpSessionMode,
) -> Value {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str)
        .unwrap_or(MCP_PROTOCOL_VERSION_2025);
    let negotiated = match requested {
        MCP_PROTOCOL_VERSION_2024 => MCP_PROTOCOL_VERSION_2024,
        _ => MCP_PROTOCOL_VERSION_2025,
    };
    jsonrpc_ok(
        id,
        json!({
            "protocolVersion": negotiated,
            "capabilities": {
                "tools": { "listChanged": false },
                "logging": {},
            },
            "serverInfo": {
                "name": IMPROMPTU_MCP_MOUNT_NAME,
                "version": crate::PLUGIN_VERSION,
            },
            "instructions": format_initialize_instructions(actor, mode),
            "_meta": {
                "session_id": actor.session_id.as_str(),
                "agent_id": actor.principal,
                "agent_name": actor.name,
                "session_mode": mode.as_str(),
            },
        }),
    )
}

fn dispatch_sessionless(
    registry: &McpToolRegistry,
    allowed_caps: &BTreeSet<String>,
    id: Value,
    method: &str,
    params: Option<Value>,
    literals: &[String],
) -> Value {
    match method {
        "ping" => jsonrpc_ok(id, json!({})),
        "logging/setLevel" => {
            let level = params
                .as_ref()
                .and_then(|p| p.get("level"))
                .and_then(Value::as_str);
            let valid = level.is_some_and(|l| {
                matches!(
                    l,
                    "debug"
                        | "info"
                        | "notice"
                        | "warning"
                        | "error"
                        | "critical"
                        | "alert"
                        | "emergency"
                )
            });
            if valid {
                jsonrpc_ok(id, json!({}))
            } else {
                jsonrpc_err(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    "logging/setLevel requires a valid MCP log level".into(),
                    literals,
                )
            }
        }
        "tools/list" => {
            let tools: Vec<Value> = registry
                .list_for_capabilities(allowed_caps)
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": t.input_schema,
                        "annotations": {
                            "readOnlyHint": t.door == DoorClass::Read,
                            "destructiveHint": t.door == DoorClass::OneWay,
                        }
                    })
                })
                .collect();
            jsonrpc_ok(id, json!({ "tools": tools }))
        }
        other => jsonrpc_err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("method '{other}' not found"),
            literals,
        ),
    }
}

async fn write_sse_frame(
    writer: &mut tokio::io::DuplexStream,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> bool {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => false,
        res = tokio::time::timeout(SSE_WRITE_TIMEOUT, async {
            writer.write_all(bytes).await?;
            writer.flush().await
        }) => matches!(res, Ok(Ok(()))),
    }
}

struct PreparedToolCall {
    tool: McpToolSpec,
    args: Value,
    requested_session: Option<SessionUuid>,
}

fn prepare_tools_call(
    registry: &McpToolRegistry,
    allowed_caps: &BTreeSet<String>,
    id: &Value,
    params: Option<Value>,
    literals: &[String],
) -> Result<PreparedToolCall, Value> {
    let Some(pobj) = params.as_ref().and_then(Value::as_object) else {
        return Err(jsonrpc_err(
            id.clone(),
            JSONRPC_INVALID_PARAMS,
            "tools/call requires a JSON object params".into(),
            literals,
        ));
    };
    let Some(tool_name) = pobj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(jsonrpc_err(
            id.clone(),
            JSONRPC_INVALID_PARAMS,
            "tools/call requires non-empty string 'name'".into(),
            literals,
        ));
    };
    let mut args = match pobj.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => {
            return Err(jsonrpc_err(
                id.clone(),
                JSONRPC_INVALID_PARAMS,
                "tools/call 'arguments' must be a JSON object".into(),
                literals,
            ));
        }
    };

    if is_forbidden_mcp_tool(tool_name) {
        return Err(jsonrpc_err(
            id.clone(),
            JSONRPC_METHOD_NOT_FOUND,
            format!("tool '{tool_name}' is not exposed on external Impromptu MCP"),
            literals,
        ));
    }
    let Some(tool) = registry
        .get(tool_name)
        .filter(|t| allowed_caps.contains(&t.capability))
    else {
        return Err(jsonrpc_err(
            id.clone(),
            JSONRPC_METHOD_NOT_FOUND,
            format!("tool '{tool_name}' is not exposed on external Impromptu MCP"),
            literals,
        ));
    };
    if let Err(schema_err) = validate_json_schema(&tool.input_schema, &args) {
        return Err(jsonrpc_err(
            id.clone(),
            JSONRPC_INVALID_PARAMS,
            format!("invalid arguments for '{}': {schema_err}", tool.name),
            literals,
        ));
    }

    let raw_sid = args
        .as_object_mut()
        .and_then(|map| map.remove(SESSION_ID_ARG));
    let requested_session = match raw_sid {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => match SessionUuid::parse(&raw) {
            Ok(uuid) => Some(uuid),
            Err(err) => {
                return Err(jsonrpc_err(
                    id.clone(),
                    JSONRPC_INVALID_PARAMS,
                    format!("invalid arguments for '{}': {err}", tool.name),
                    literals,
                ));
            }
        },
        Some(_) => {
            return Err(jsonrpc_err(
                id.clone(),
                JSONRPC_INVALID_PARAMS,
                format!(
                    "invalid arguments for '{}': session_id must be a UUID string or null",
                    tool.name
                ),
                literals,
            ));
        }
    };

    Ok(PreparedToolCall {
        tool,
        args,
        requested_session,
    })
}

async fn execute_tools_call(
    store: &Arc<dyn StoreBackend>,
    handle: &SessionHandle,
    literals: &[String],
    id: Value,
    prepared: PreparedToolCall,
) -> Value {
    let actor = &handle.actor;
    let sid = actor.session_id.as_str();
    let call_ctx = McpCallContext {
        store: Arc::clone(store),
        caller: actor.caller.clone(),
        session_id: sid.to_string(),
        agent_id: actor.name.clone(),
        runtime_id: MCP_RUNTIME_ID.to_string(),
        cwd: String::new(),
        isolation: SessionIsolation::default(),
        spawn_depth: 0,
        max_spawn_depth: 0,
        delegated_tag_tokens: Arc::new(BTreeMap::new()),
        swarm_spawn: None,
        waiting_handler: None,
        cancel: handle.cancel.child_token(),
    };

    let exec_res = tokio::select! {
        biased;
        _ = handle.cancel.cancelled() => {
            return jsonrpc_err(
                id,
                JSONRPC_INTERNAL_ERROR,
                "MCP session closed".into(),
                literals,
            );
        }
        res = async {
            let st = Arc::clone(store);
            let principal = actor.principal.clone();
            crate::run_store_blocking(move || {
                tools::ensure_mcp_actor_active(st.as_ref(), &principal)
            })
            .await?;
            prepared.tool.invoke(call_ctx, prepared.args).await
        } => res,
    };

    match exec_res {
        Ok(mut raw_val) => {
            if let Some(obj) = raw_val.as_object_mut() {
                obj.insert("session_id".into(), json!(sid));
                obj.insert("agent_id".into(), json!(actor.principal));
            }
            let scrubbed_val = scrub_json_with_literals(&raw_val, literals);
            let raw_text =
                serde_json::to_string(&scrubbed_val).unwrap_or_else(|_| "{}".to_string());
            let scrubbed_text = scrub_text_with_literals(&raw_text, literals);
            let mut result = Map::new();
            result.insert(
                "content".into(),
                json!([{ "type": "text", "text": scrubbed_text }]),
            );
            if scrubbed_val.is_object() {
                result.insert("structuredContent".into(), scrubbed_val);
            }
            result.insert("isError".into(), Value::Bool(false));
            jsonrpc_ok(id, Value::Object(result))
        }
        Err(err) => {
            let scrubbed_err = scrub_text_with_literals(&err, literals);
            let text = format!(
                "{scrubbed_err} [session_id={sid}, agent_id={}]",
                actor.principal
            );
            jsonrpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": true,
                    "_meta": {
                        "session_id": sid,
                        "agent_id": actor.principal,
                    },
                }),
            )
        }
    }
}
