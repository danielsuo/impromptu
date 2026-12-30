//! External-agent MCP server (`packages/agents/src/mcp_external/`) enabling external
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
    hash_bearer_token, is_origin_allowed, is_origin_header_allowed, load_token_registry,
    mint_agent_token, mint_and_save_agent_entry, normalize_origin, parse_token_sha256_hex,
    render_http_client_config, render_stdio_client_config, validate_bearer_token,
    validate_display_name, validate_external_agent_name, McpAgentTokenEntry, McpTokenRegistryFile,
    MintAgentEntryRequest, MintedAgentEntry, DEFAULT_MCP_TOKENS_FILENAME, MAX_DISPLAY_NAME_BYTES,
    MAX_MCP_REGISTERED_AGENTS, MAX_MCP_TOKEN_REGISTRY_BYTES, MCP_AGENT_TOKEN_PREFIX,
    MCP_TOKEN_REGISTRY_SCHEMA_VERSION, MIN_MCP_BEARER_TOKEN_BYTES,
};
pub use tools::{
    mcp_cursor_state_node_id, McpCursorState, DEFAULT_AGENT_STALE_SECS, DEFAULT_WAIT_TIMEOUT_SECS,
    EXTERNAL_CAP_MESSAGING, EXTERNAL_CAP_TASKS, MAX_MESSAGE_CONTENT_BYTES, MAX_WAIT_TIMEOUT_SECS,
    MCP_CURSOR_STATE_KEY, MCP_RUNTIME_ID, MIN_WAIT_TIMEOUT_SECS,
};

use crate::generate_random_uid;
use crate::hook_bridge::{
    constant_time_token_eq, normalize_secret_literals, scrub_json_with_literals,
    scrub_text_with_literals,
};
use crate::mcp_bridge::{
    is_forbidden_mcp_tool, json_response, jsonrpc_err, jsonrpc_ok, unauthorized_response,
    McpCallContext, McpToolRegistry, SecretSlotGuard, IMPROMPTU_MCP_MOUNT_NAME,
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, MAX_MCP_BODY_BYTES, MCP_HTTP_PATH,
    MCP_PROTOCOL_VERSION_2024, MCP_PROTOCOL_VERSION_2025, MCP_SESSION_ID_HEADER,
};
use crate::standing::{
    mark_standing_actor_offline, touch_heartbeat, DEFAULT_STANDING_CLOSE_TIMEOUT,
    DEFAULT_STANDING_HEARTBEAT_INTERVAL, DEFAULT_STANDING_POLL_INTERVAL,
};
use crate::wire::{DoorClass, SessionIsolation};
use auth::{extract_single_bearer, match_bearer_digest};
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
use std::collections::{BTreeMap, BTreeSet};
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
use tools::{build_external_tool_registry, init_mcp_agent_presence, scan_messages, ClientMeta, ScanRequest};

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
/// Maximum concurrent HTTP MCP sessions across the entire server.
pub const MAX_TOTAL_SESSIONS: usize = 256;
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
    caller: Caller,
    store: Arc<dyn StoreBackend>,
    /// Serializes presence transitions (online/offline) for this agent.
    presence_lock: tokio::sync::Mutex<()>,
}

struct ActiveSession {
    id: String,
    agent_idx: usize,
    last_active: Instant,
    sse_streams: usize,
    cancel: CancellationToken,
}

#[derive(Default)]
struct SessionTable {
    sessions: BTreeMap<String, ActiveSession>,
    /// Tracks agents currently marked online by stateless `POST /mcp` calls (no `Mcp-Session-Id`).
    stateless_last_active: BTreeMap<usize, Instant>,
}

impl SessionTable {
    fn agent_has_presence(&self, agent_idx: usize) -> bool {
        self.stateless_last_active.contains_key(&agent_idx)
            || self.sessions.values().any(|s| s.agent_idx == agent_idx)
    }

    fn active_agent_indices(&self) -> BTreeSet<usize> {
        let mut out: BTreeSet<usize> = self.stateless_last_active.keys().copied().collect();
        for s in self.sessions.values() {
            out.insert(s.agent_idx);
        }
        out
    }

    fn find_for_agent(&self, agent_idx: usize, presented_sid: &str) -> Option<String> {
        let mut matched: Option<String> = None;
        for s in self.sessions.values() {
            if s.agent_idx == agent_idx && constant_time_token_eq(&s.id, presented_sid) {
                matched = Some(s.id.clone());
            }
        }
        matched
    }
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
    poll_interval: Duration,
    heartbeat_interval: Duration,
    session_idle_ttl: Duration,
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

    async fn mark_offline_if_idle(&self, agent_idx: usize) {
        let agent = &self.agents[agent_idx];
        let _guard = agent.presence_lock.lock().await;
        if lock_or_recover(&self.sessions).agent_has_presence(agent_idx) {
            return;
        }
        let st = Arc::clone(&agent.store);
        let caller = agent.caller.clone();
        let _ = tokio::time::timeout(
            self.shutdown_timeout,
            crate::run_store_blocking(move || mark_standing_actor_offline(st.as_ref(), &caller)),
        )
        .await;
    }

    async fn open_session(
        &self,
        agent_idx: usize,
        existing_sid: Option<&str>,
        client: &ClientMeta,
    ) -> Result<(String, CancellationToken), OpenSessionError> {
        let agent = &self.agents[agent_idx];
        let _guard = agent.presence_lock.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err(OpenSessionError::Internal("MCP server is shutting down".into()));
        }
        let reuse = {
            let table = lock_or_recover(&self.sessions);
            if let Some(raw) = existing_sid {
                let Some(key) = table.find_for_agent(agent_idx, raw) else {
                    return Err(OpenSessionError::UnknownSession);
                };
                Some(key)
            } else {
                let agent_count = table
                    .sessions
                    .values()
                    .filter(|s| s.agent_idx == agent_idx)
                    .count();
                if table.sessions.len() >= MAX_TOTAL_SESSIONS
                    || agent_count >= MAX_SESSIONS_PER_AGENT
                {
                    return Err(OpenSessionError::LimitReached);
                }
                None
            }
        };
        let sid = match reuse.clone() {
            Some(k) => k,
            None => generate_random_uid()
                .map(|uid| format!("mcp-{uid}"))
                .map_err(|e| {
                    OpenSessionError::Internal(format!("failed to allocate MCP session: {e}"))
                })?,
        };
        let st = Arc::clone(&agent.store);
        let caller = agent.caller.clone();
        let name = agent.name.clone();
        let display = agent.display_name.clone();
        let meta = client.clone();
        crate::run_store_blocking(move || {
            init_mcp_agent_presence(st.as_ref(), &caller, &name, &display, &meta).map(|_| ())
        })
        .await
        .map_err(OpenSessionError::Internal)?;

        let insert_res = {
            let mut table = lock_or_recover(&self.sessions);
            if self.closed.load(Ordering::Acquire) {
                Err((
                    OpenSessionError::Internal("MCP server is shutting down".into()),
                    !table.agent_has_presence(agent_idx),
                ))
            } else if let Some(ref key) = reuse {
                if let Some(sess) = table.sessions.get_mut(key) {
                    sess.last_active = Instant::now();
                    Ok((key.clone(), sess.cancel.clone()))
                } else {
                    Err((
                        OpenSessionError::UnknownSession,
                        !table.agent_has_presence(agent_idx),
                    ))
                }
            } else {
                let agent_count = table
                    .sessions
                    .values()
                    .filter(|s| s.agent_idx == agent_idx)
                    .count();
                if table.sessions.len() >= MAX_TOTAL_SESSIONS
                    || agent_count >= MAX_SESSIONS_PER_AGENT
                {
                    Err((
                        OpenSessionError::LimitReached,
                        !table.agent_has_presence(agent_idx),
                    ))
                } else {
                    let session_cancel = self.cancel.child_token();
                    table.sessions.insert(
                        sid.clone(),
                        ActiveSession {
                            id: sid.clone(),
                            agent_idx,
                            last_active: Instant::now(),
                            sse_streams: 0,
                            cancel: session_cancel.clone(),
                        },
                    );
                    Ok((sid, session_cancel))
                }
            }
        };
        match insert_res {
            Ok(pair) => Ok(pair),
            Err((err, rollback_offline)) => {
                if rollback_offline {
                    let st = Arc::clone(&agent.store);
                    let caller = agent.caller.clone();
                    let _ = tokio::time::timeout(
                        self.shutdown_timeout,
                        crate::run_store_blocking(move || {
                            mark_standing_actor_offline(st.as_ref(), &caller)
                        }),
                    )
                    .await;
                }
                Err(err)
            }
        }
    }

    async fn ensure_stateless_presence(&self, agent_idx: usize) -> Result<(), String> {
        let agent = &self.agents[agent_idx];
        let _guard = agent.presence_lock.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err("MCP server is shutting down".into());
        }
        {
            let mut table = lock_or_recover(&self.sessions);
            if table.agent_has_presence(agent_idx) {
                table
                    .stateless_last_active
                    .insert(agent_idx, Instant::now());
                return Ok(());
            }
        }
        let st = Arc::clone(&agent.store);
        let caller = agent.caller.clone();
        let name = agent.name.clone();
        let display = agent.display_name.clone();
        crate::run_store_blocking(move || {
            init_mcp_agent_presence(st.as_ref(), &caller, &name, &display, &ClientMeta::default())
                .map(|_| ())
        })
        .await?;
        let closed_rollback = {
            let mut table = lock_or_recover(&self.sessions);
            if self.closed.load(Ordering::Acquire) {
                Some(!table.agent_has_presence(agent_idx))
            } else {
                table
                    .stateless_last_active
                    .insert(agent_idx, Instant::now());
                None
            }
        };
        if let Some(rollback_offline) = closed_rollback {
            if rollback_offline {
                let st = Arc::clone(&agent.store);
                let caller = agent.caller.clone();
                let _ = tokio::time::timeout(
                    self.shutdown_timeout,
                    crate::run_store_blocking(move || {
                        mark_standing_actor_offline(st.as_ref(), &caller)
                    }),
                )
                .await;
            }
            return Err("MCP server is shutting down".into());
        }
        Ok(())
    }
}

enum OpenSessionError {
    UnknownSession,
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
            let caller = Caller::new(&a.principal);
            principals.push(a.principal.clone());
            digests.push(a.token_sha256);
            agents.push(RegisteredAgent {
                name: a.name,
                principal: a.principal,
                display_name: a.display_name,
                caller,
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

        let registry = build_external_tool_registry(poll_interval, agent_stale_secs);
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
            poll_interval,
            heartbeat_interval,
            session_idle_ttl,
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
        let active_agents = {
            let mut table = lock_or_recover(&self.state.sessions);
            let active = table.active_agent_indices();
            for s in table.sessions.values() {
                s.cancel.cancel();
            }
            table.sessions.clear();
            table.stateless_last_active.clear();
            active
        };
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
        for idx in active_agents {
            self.state.mark_offline_if_idle(idx).await;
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
    let mut ticker = tokio::time::interval(state.heartbeat_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume immediate first tick; registration already writes initial heartbeat_ms.
    ticker.tick().await;
    loop {
        tokio::select! {
            biased;
            _ = state.cancel.cancelled() => break,
            _ = ticker.tick() => {}
        }
        let now = Instant::now();
        let (expired_agents, live_agents) = {
            let mut table = lock_or_recover(&state.sessions);
            let mut touched = BTreeSet::new();
            let expired_ids: Vec<String> = table
                .sessions
                .iter()
                .filter(|(_, s)| now.duration_since(s.last_active) >= state.session_idle_ttl)
                .map(|(id, _)| id.clone())
                .collect();
            for id in expired_ids {
                if let Some(s) = table.sessions.remove(&id) {
                    s.cancel.cancel();
                    touched.insert(s.agent_idx);
                }
            }
            let expired_stateless: Vec<usize> = table
                .stateless_last_active
                .iter()
                .filter(|(_, ts)| now.duration_since(**ts) >= state.session_idle_ttl)
                .map(|(idx, _)| *idx)
                .collect();
            for idx in expired_stateless {
                table.stateless_last_active.remove(&idx);
                touched.insert(idx);
            }
            let live = table.active_agent_indices();
            let gone: Vec<usize> = touched.into_iter().filter(|i| !live.contains(i)).collect();
            (gone, live)
        };
        for idx in expired_agents {
            if state.cancel.is_cancelled() {
                break;
            }
            state.mark_offline_if_idle(idx).await;
        }
        for idx in live_agents {
            if state.cancel.is_cancelled() {
                break;
            }
            let agent = &state.agents[idx];
            let _guard = agent.presence_lock.lock().await;
            if !lock_or_recover(&state.sessions).agent_has_presence(idx) {
                continue;
            }
            let st = Arc::clone(&agent.store);
            let caller = agent.caller.clone();
            let _ = crate::run_store_blocking(move || touch_heartbeat(st.as_ref(), &caller)).await;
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

    let parsed = match parse_jsonrpc_frame(&body, &state.literals()) {
        Ok(req) => req,
        Err(err_val) => return json_response_opt(StatusCode::OK, None, err_val),
    };

    if parsed.method == "initialize" && parsed.id.is_some() {
        let client_meta = ClientMeta::from_init_params(parsed.params.as_ref());
        let (sid, session_cancel) = match state
            .open_session(agent_idx, presented_sid, &client_meta)
            .await
        {
            Ok(pair) => pair,
            Err(OpenSessionError::UnknownSession) => return unknown_session_response(),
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
                    jsonrpc_err(
                        parsed.id.unwrap_or(Value::Null),
                        JSONRPC_INTERNAL_ERROR,
                        err,
                        &state.literals(),
                    ),
                );
            }
        };
        let agent = &state.agents[agent_idx];
        let dctx = DispatchCtx {
            name: &agent.name,
            principal: &agent.principal,
            caller: &agent.caller,
            store: &agent.store,
            session_id: &sid,
            registry: &state.registry,
            allowed_caps: &state.allowed_caps,
            literals: &state.literals(),
            cancel: &session_cancel,
        };
        let reply = dispatch_request(
            &dctx,
            parsed.id.unwrap_or(Value::Null),
            &parsed.method,
            parsed.params,
        )
        .await;
        return json_response(StatusCode::OK, &sid, reply);
    }

    let (session_id, header_sid, call_cancel) = if let Some(raw_sid) = presented_sid {
        let mut table = lock_or_recover(&state.sessions);
        let Some(key) = table.find_for_agent(agent_idx, raw_sid) else {
            return unknown_session_response();
        };
        let sess = table.sessions.get_mut(&key).expect("matched session exists");
        sess.last_active = Instant::now();
        (key.clone(), Some(key), sess.cancel.clone())
    } else {
        // Stateless Streamable HTTP call: still strictly bound to the authenticated
        // bearer token's `agent:<name>` principal, ensuring actor presence under lock.
        if let Err(err) = state.ensure_stateless_presence(agent_idx).await {
            return json_response_opt(
                StatusCode::OK,
                None,
                jsonrpc_err(
                    parsed.id.unwrap_or(Value::Null),
                    JSONRPC_INTERNAL_ERROR,
                    err,
                    &state.literals(),
                ),
            );
        }
        (
            format!("mcp-stateless-{}", state.agents[agent_idx].name),
            None,
            state.cancel.clone(),
        )
    };

    let Some(id) = parsed.id else {
        let mut resp = StatusCode::ACCEPTED.into_response();
        if let Some(ref sid) = header_sid {
            if let Ok(hv) = HeaderValue::from_str(sid) {
                resp.headers_mut().insert(MCP_SESSION_ID_HEADER, hv);
            }
        }
        return resp;
    };

    let agent = &state.agents[agent_idx];
    let literals = state.literals();
    let dctx = DispatchCtx {
        name: &agent.name,
        principal: &agent.principal,
        caller: &agent.caller,
        store: &agent.store,
        session_id: &session_id,
        registry: &state.registry,
        allowed_caps: &state.allowed_caps,
        literals: &literals,
        cancel: &call_cancel,
    };
    let reply = dispatch_request(&dctx, id, &parsed.method, parsed.params).await;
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

    let (sid, session_cancel) = {
        let mut table = lock_or_recover(&state.sessions);
        let Some(key) = table.find_for_agent(agent_idx, raw_sid) else {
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
        (key, sess.cancel.clone())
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
                    let caller = agent.caller.clone();
                    let bare = agent.name.clone();
                    let since = cursor;
                    let out = match crate::run_store_blocking(move || {
                        scan_messages(
                            st.as_ref(),
                            &ScanRequest {
                                caller: &caller,
                                bare_name: &bare,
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
    let became_idle = {
        let mut table = lock_or_recover(&state.sessions);
        let Some(key) = table.find_for_agent(agent_idx, raw_sid) else {
            return unknown_session_response();
        };
        if let Some(removed) = table.sessions.remove(&key) {
            removed.cancel.cancel();
        }
        !table.agent_has_presence(agent_idx)
    };
    if became_idle {
        state.mark_offline_if_idle(agent_idx).await;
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
/// `agent:<name>` online with periodic heartbeats and marking it `offline` on exit.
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
    let caller = Caller::new(&principal);
    let session_id = format!("mcp-stdio-{}", generate_random_uid()?);
    let poll_interval = cfg.poll_interval.max(Duration::from_millis(20));
    let heartbeat_interval = cfg.heartbeat_interval.max(Duration::from_millis(20));
    let agent_stale_secs = cfg.agent_stale_secs.max(1);
    let shutdown_timeout = cfg.shutdown_timeout.max(Duration::from_millis(100));
    let literals = normalize_secret_literals(cfg.redacted_literals);

    {
        let st = Arc::clone(&cfg.store);
        let c = caller.clone();
        let n = name.clone();
        let d = display_name.clone();
        crate::run_store_blocking(move || {
            init_mcp_agent_presence(st.as_ref(), &c, &n, &d, &ClientMeta::default()).map(|_| ())
        })
        .await?;
    }

    let session_cancel = cancel.child_token();
    let hb_cancel = session_cancel.clone();
    let hb_store = Arc::clone(&cfg.store);
    let hb_caller = caller.clone();
    let hb_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(heartbeat_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                biased;
                _ = hb_cancel.cancelled() => break,
                _ = ticker.tick() => {
                    let st = Arc::clone(&hb_store);
                    let c = hb_caller.clone();
                    let _ = crate::run_store_blocking(move || touch_heartbeat(st.as_ref(), &c)).await;
                }
            }
        }
    });

    let registry = build_external_tool_registry(poll_interval, agent_stale_secs);
    let allowed_caps = external_allowed_caps();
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
                            let init_err = if req.method == "initialize" {
                                let meta = ClientMeta::from_init_params(req.params.as_ref());
                                let st = Arc::clone(&cfg.store);
                                if meta.name.is_some() || meta.version.is_some() {
                                    let c = caller.clone();
                                    let n = name.clone();
                                    let d = display_name.clone();
                                    crate::run_store_blocking(move || {
                                        tools::upsert_mcp_actor(st.as_ref(), &c, &n, &d, &meta)
                                    })
                                    .await
                                    .err()
                                } else {
                                    let p = principal.clone();
                                    crate::run_store_blocking(move || {
                                        tools::ensure_mcp_actor_active(st.as_ref(), &p)
                                    })
                                    .await
                                    .err()
                                }
                            } else {
                                None
                            };
                            if let Some(err) = init_err {
                                jsonrpc_err(id, JSONRPC_INTERNAL_ERROR, err, &literals)
                            } else {
                                let dctx = DispatchCtx {
                                    name: &name,
                                    principal: &principal,
                                    caller: &caller,
                                    store: &cfg.store,
                                    session_id: &session_id,
                                    registry: &registry,
                                    allowed_caps: &allowed_caps,
                                    literals: &literals,
                                    cancel: &session_cancel,
                                };
                                dispatch_request(&dctx, id, &req.method, req.params).await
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

    session_cancel.cancel();
    let _ = tokio::time::timeout(shutdown_timeout, hb_task).await;
    let st = Arc::clone(&cfg.store);
    let c = caller.clone();
    let _ = tokio::time::timeout(
        shutdown_timeout,
        crate::run_store_blocking(move || mark_standing_actor_offline(st.as_ref(), &c)),
    )
    .await;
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

struct DispatchCtx<'a> {
    name: &'a str,
    principal: &'a str,
    caller: &'a Caller,
    store: &'a Arc<dyn StoreBackend>,
    session_id: &'a str,
    registry: &'a McpToolRegistry,
    allowed_caps: &'a BTreeSet<String>,
    literals: &'a [String],
    cancel: &'a CancellationToken,
}

async fn dispatch_request(
    ctx: &DispatchCtx<'_>,
    id: Value,
    method: &str,
    params: Option<Value>,
) -> Value {
    match method {
        "initialize" => {
            let requested = params
                .as_ref()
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
                    "instructions": format!(
                        "You are connected to Impromptu as peer agent '{}' (@{}). \
                         Use post_message or reply_thread with @mentions (e.g. @lead) to converse with agents and swarms, \
                         wait_for_reply or check_messages to read responses, and create_task/list_tasks/get_task to delegate and track work.",
                        ctx.principal, ctx.name
                    ),
                }),
            )
        }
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
                    ctx.literals,
                )
            }
        }
        "tools/list" => {
            let tools: Vec<Value> = ctx
                .registry
                .list_for_capabilities(ctx.allowed_caps)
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
        "tools/call" => dispatch_tools_call(ctx, id, params).await,
        other => jsonrpc_err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("method '{other}' not found"),
            ctx.literals,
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

async fn dispatch_tools_call(ctx: &DispatchCtx<'_>, id: Value, params: Option<Value>) -> Value {
    let Some(pobj) = params.as_ref().and_then(Value::as_object) else {
        return jsonrpc_err(
            id,
            JSONRPC_INVALID_PARAMS,
            "tools/call requires a JSON object params".into(),
            ctx.literals,
        );
    };
    let Some(tool_name) = pobj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return jsonrpc_err(
            id,
            JSONRPC_INVALID_PARAMS,
            "tools/call requires non-empty string 'name'".into(),
            ctx.literals,
        );
    };
    let args = match pobj.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => {
            return jsonrpc_err(
                id,
                JSONRPC_INVALID_PARAMS,
                "tools/call 'arguments' must be a JSON object".into(),
                ctx.literals,
            );
        }
    };

    if is_forbidden_mcp_tool(tool_name) {
        return jsonrpc_err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("tool '{tool_name}' is not exposed on external Impromptu MCP"),
            ctx.literals,
        );
    }
    let Some(tool) = ctx
        .registry
        .get(tool_name)
        .filter(|t| ctx.allowed_caps.contains(&t.capability))
    else {
        return jsonrpc_err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("tool '{tool_name}' is not exposed on external Impromptu MCP"),
            ctx.literals,
        );
    };
    if let Err(schema_err) = validate_json_schema(&tool.input_schema, &args) {
        return jsonrpc_err(
            id,
            JSONRPC_INVALID_PARAMS,
            format!("invalid arguments for '{}': {schema_err}", tool.name),
            ctx.literals,
        );
    }

    let call_ctx = McpCallContext {
        store: Arc::clone(ctx.store),
        caller: ctx.caller.clone(),
        session_id: ctx.session_id.to_string(),
        agent_id: ctx.name.to_string(),
        runtime_id: MCP_RUNTIME_ID.to_string(),
        cwd: String::new(),
        isolation: SessionIsolation::default(),
        spawn_depth: 0,
        max_spawn_depth: 0,
        delegated_tag_tokens: Arc::new(BTreeMap::new()),
        swarm_spawn: None,
        waiting_handler: None,
        cancel: ctx.cancel.child_token(),
    };

    let exec_res = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => {
            return jsonrpc_err(
                id,
                JSONRPC_INTERNAL_ERROR,
                "MCP session closed".into(),
                ctx.literals,
            );
        }
        res = async {
            let st = Arc::clone(ctx.store);
            let principal = ctx.principal.to_string();
            crate::run_store_blocking(move || {
                tools::ensure_mcp_actor_active(st.as_ref(), &principal)
            })
            .await?;
            tool.invoke(call_ctx, args).await
        } => res,
    };

    match exec_res {
        Ok(raw_val) => {
            let scrubbed_val = scrub_json_with_literals(&raw_val, ctx.literals);
            let raw_text =
                serde_json::to_string(&scrubbed_val).unwrap_or_else(|_| "{}".to_string());
            let scrubbed_text = scrub_text_with_literals(&raw_text, ctx.literals);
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
            let scrubbed_err = scrub_text_with_literals(&err, ctx.literals);
            jsonrpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": scrubbed_err }],
                    "isError": true,
                }),
            )
        }
    }
}
