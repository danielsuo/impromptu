//! Loopback-only capability-attenuated Impromptu MCP server ([`McpBridge`]) built on `axum`
//! (`127.0.0.1:0`, zero raw HTTP-1.1 hand-rolling), authenticated via per-session 256-bit CSPRNG
//! bearer tokens checked in constant time ([`subtle::ConstantTimeEq`]), with fail-closed
//! `allowed_mcp_capabilities` gating, structural zero-`fs`/`shell` exclusion, single-gate
//! [`DoorClass`] + [`InboxBroker`] enforcement, durable `cron_trigger_*` persistence, and
//! [`impromptu_core::redact`] scrubbing on every tool result and error.

use crate::checkpoints::NODE_KIND_AGENT_CHECKPOINT;
use crate::config::normalize_channel_slug;
use crate::coordinator::{
    EDGE_ABOUT, EDGE_ASSIGNED_TO, EDGE_DEPENDS_ON, EDGE_DERIVED_FROM, EDGE_RELATES_TO,
    EDGE_SUBTASK_OF, EDGE_WORKING_ON, NODE_KIND_AGENT_SESSION, NODE_KIND_AGENT_TAPE,
};
use crate::hook_bridge::{
    constant_time_token_eq, default_bridge_runtime_root, generate_session_token,
    normalize_secret_literals, scrub_and_remove_file, scrub_json_with_literals,
    scrub_text_with_literals, write_ephemeral_file_0600, EphemeralSessionDir,
    MCP_IMPROMPTU_TOOL_PREFIX,
};
use crate::inbox_broker::{
    permission_timeout_denial_decision, InboxBroker, InteractionContext, PendingWaitOutcome,
    PolicyEvaluation, INBOX_NODE_KIND,
};
use crate::wire::{
    validate_identifier_slug, AgentEvent, AgentToolPolicy, DoorClass, InteractionDecision,
    InteractionPayload, InteractionRequest, InteractionVerdict, McpMountSpec, McpMountTransport,
    SessionBridgeRefs, SessionIsolation, ToolCallPhase,
};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use impromptu_core::redact::{
    register_secret_literal, unregister_secret_literal, ZeroizingSecret, REDACTED,
};
use impromptu_core::rpc::validate_json_schema;
use impromptu_core::{BoxFut, Context, Event, Func, Input};
use crate::{generate_random_uid as generate_store_uid, mint_delegated_tag_token};
use impromptu_core::state::{
    epoch_now_ms, register_known_node_kinds, validate_id, Caller, CommitError, CommitOp, Handle,
    Node, NodePutReq, NodeQuery, Precondition, StoreBackend, StoreBackendExt,
    DEFAULT_HUMAN_PRINCIPAL, STORE_PRINCIPAL,
};
use impromptu_core::tool::{tool_decl_from_func, FuncToolExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const IMPROMPTU_MCP_MOUNT_NAME: &str = "impromptu";
pub const MCP_HTTP_PATH: &str = "/mcp";
pub const MCP_PROTOCOL_VERSION_2024: &str = "2024-11-05";
pub const MCP_PROTOCOL_VERSION_2025: &str = "2025-03-26";
pub const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";
pub const MAX_MCP_BODY_BYTES: usize = 1024 * 1024;

pub const JSONRPC_PARSE_ERROR: i64 = -32700;
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;
pub const JSONRPC_PERMISSION_DENIED: i64 = -32003;

pub const NODE_KIND_CRON_TRIGGER: &str = "cron_trigger";
pub const CRON_TRIGGER_ID_PREFIX: &str = "cron_trigger:";
pub const DEFAULT_CRON_TENANT_ID: &str = "default";
pub const NODE_KIND_TASK: &str = "task";
pub const NODE_KIND_KNOWLEDGE: &str = "knowledge";
pub const NODE_KIND_DIFF_SNAPSHOT: &str = "diff_snapshot";
pub const NODE_KIND_DIFF_REVIEW: &str = "diff_review";
pub const NODE_KIND_WORKSPACE: &str = "workspace";
pub const NODE_KIND_MESSAGE: &str = "message";
pub const EDGE_REPLIES_TO: &str = "replies_to";

const MCP_TOKEN_FILE: &str = "mcp.token";
const MCP_CONFIG_FILE: &str = "mcp.json";
pub(crate) const MAX_LIST_LIMIT: usize = 200;
pub(crate) const DEFAULT_LIST_LIMIT: usize = 50;

/// Native coding capabilities that MUST NEVER be exposed or duplicated over the loopback MCP bridge.
pub const FORBIDDEN_MCP_CAPABILITIES: &[&str] =
    &["fs", "safe_fs", "shell", "safe_shell", "bash", "exec"];

/// Native filesystem/shell tool names that MUST NEVER be exposed or duplicated over MCP.
pub const FORBIDDEN_MCP_TOOLS: &[&str] = &[
    "read_file",
    "edit_file",
    "write_file",
    "glob",
    "grep",
    "fs_watch",
    "fs_unwatch",
    "fs_list_watches",
    "run_shell_command",
    "shell_dry_run",
    "bash",
    "sh",
    "exec",
];

const RESERVED_SYSTEM_NODE_KINDS: &[&str] = &[
    NODE_KIND_AGENT_SESSION,
    NODE_KIND_AGENT_TAPE,
    NODE_KIND_AGENT_CHECKPOINT,
    INBOX_NODE_KIND,
    NODE_KIND_CRON_TRIGGER,
    crate::permission_policy::PERMISSION_RULES_TAG,
];

const ALLOWED_TASK_STATUSES: &[&str] = &[
    "todo",
    "in_progress",
    "in_review",
    "approved",
    "needs_decision",
    "blocked",
    "done",
    "archived",
];

fn is_banned_edge_alias(k: &str) -> bool {
    matches!(
        k.split_once('_'),
        Some(("reply", "to") | ("step", "of") | ("parent", "of"))
    ) || matches!(k.strip_suffix('s'), Some("promote" | "dismisse"))
}

/// Returns `true` when `capability` duplicates native CLI `fs`/`shell` capabilities.
pub fn is_forbidden_mcp_capability(capability: &str) -> bool {
    let norm = capability.trim().to_ascii_lowercase();
    FORBIDDEN_MCP_CAPABILITIES.contains(&norm.as_str())
        || norm.starts_with("fs.")
        || norm.starts_with("fs_")
        || norm.starts_with("shell.")
        || norm.starts_with("shell_")
}

/// Returns `true` when `tool_name` duplicates native CLI `fs`/`shell` tools.
pub fn is_forbidden_mcp_tool(tool_name: &str) -> bool {
    let raw = tool_name.trim().to_ascii_lowercase();
    let stripped = raw
        .strip_prefix(MCP_IMPROMPTU_TOOL_PREFIX)
        .unwrap_or(raw.as_str());
    FORBIDDEN_MCP_TOOLS.contains(&stripped)
        || stripped.starts_with("fs_")
        || stripped.starts_with("shell_")
}

/// Validates a bearer token in constant time using [`subtle::ConstantTimeEq`].
fn verify_bearer_header(headers: &HeaderMap, expected_token: &str, revoked: &AtomicBool) -> bool {
    let was_revoked = u8::from(revoked.load(Ordering::Acquire));
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_bearer_token)
        .unwrap_or("");
    let tok_ok = u8::from(constant_time_token_eq(expected_token, presented));
    let still_active = u8::from(!revoked.load(Ordering::Acquire));
    let pass = tok_ok.ct_eq(&1u8) & was_revoked.ct_eq(&0u8) & still_active.ct_eq(&1u8);
    bool::from(pass)
}

pub(crate) fn extract_bearer_token(auth: &str) -> Option<&str> {
    let (scheme, rest) = auth.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    let tok = rest.trim();
    (!tok.is_empty()).then_some(tok)
}

pub const MAX_MCP_BEARER_TOKEN_BYTES: usize = 256;

pub(crate) fn parse_http_host_port(rest: &str) -> Option<(&str, Option<u16>)> {
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host_port.is_empty() || host_port.contains('@') {
        return None;
    }
    let (host, port_opt) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (h, tail) = bracketed.split_once(']')?;
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':')?)
        };
        (h, port)
    } else if let Some((h, p)) = host_port.split_once(':') {
        (h, Some(p))
    } else {
        (host_port, None)
    };
    let port = match port_opt {
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            Some(p.parse::<u16>().ok()?)
        }
        Some(_) => return None,
        None => None,
    };
    Some((host, port))
}

pub(crate) fn is_loopback_origin(origin: &str) -> bool {
    let s = origin.trim().to_ascii_lowercase();
    let Some(rest) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
    else {
        return false;
    };
    parse_http_host_port(rest)
        .is_some_and(|(host, _)| matches!(host, "127.0.0.1" | "localhost" | "::1"))
}

fn is_strict_loopback_http_url(url: &str) -> bool {
    let s = url.trim().to_ascii_lowercase();
    let Some(rest) = s.strip_prefix("http://") else {
        return false;
    };
    parse_http_host_port(rest).is_some_and(|(host, port)| {
        matches!(host, "127.0.0.1" | "::1") && port.is_some_and(|p| p > 0)
    })
}

/// Validates that a coordinator-minted ephemeral bridge file path is absolute, a non-symlink
/// regular file, and owner-only (`mode & 0o077 == 0` on Unix).
pub fn validate_private_bridge_file(path: &Path, label: &str) -> Result<std::fs::Metadata, String> {
    if !path.is_absolute() {
        return Err(format!("{label} must be an absolute path"));
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("{label} '{}' is unreadable: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "{label} '{}' must be a regular non-symlink file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{label} '{}' must not be group- or world-accessible (mode {mode:04o})",
                path.display()
            ));
        }
    }
    Ok(meta)
}

/// Reads the coordinator-minted loopback MCP bearer token for `mount` from the `0600` file
/// referenced by `bridges`, returning `Ok(None)` when `mount` is not bound to `bridges`.
///
/// Fails closed if the bound mount URL is not a strict `http://127.0.0.1:<port>` /
/// `http://[::1]:<port>` loopback endpoint, if the file is a symlink, swapped, or not owner-only,
/// or if the token is empty, oversized, or contains non-RFC-6750 `b64token` characters.
pub fn read_loopback_mcp_bearer_token(
    mount: &McpMountSpec,
    bridges: Option<&SessionBridgeRefs>,
) -> Result<Option<ZeroizingSecret>, String> {
    use std::io::Read as _;

    let Some(refs) = bridges else {
        return Ok(None);
    };
    let Some(raw_path) = refs
        .mcp_token_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let expected_name = refs
        .mcp_mount_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(IMPROMPTU_MCP_MOUNT_NAME);
    if mount.name.trim() != expected_name || !mount.has_bearer_auth {
        return Ok(None);
    }
    let McpMountTransport::StreamableHttp { url } = &mount.transport else {
        return Err(format!(
            "MCP mount '{expected_name}' has mcp_token_file but is not Streamable HTTP"
        ));
    };
    if !is_strict_loopback_http_url(url) {
        return Err(format!(
            "refusing to attach mcp_token_file to non-loopback MCP mount '{expected_name}'"
        ));
    }

    let path = Path::new(raw_path);
    let meta = validate_private_bridge_file(path, "mcp_token_file")?;
    if meta.len() > MAX_MCP_BEARER_TOKEN_BYTES as u64 {
        return Err(format!(
            "mcp_token_file '{}' exceeds {MAX_MCP_BEARER_TOKEN_BYTES} bytes",
            path.display()
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| format!("open mcp_token_file '{}': {e}", path.display()))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("stat mcp_token_file '{}': {e}", path.display()))?;
    if !fmeta.file_type().is_file() {
        return Err(format!(
            "mcp_token_file '{}' is no longer a regular file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if fmeta.dev() != meta.dev()
            || fmeta.ino() != meta.ino()
            || (fmeta.permissions().mode() & 0o077) != 0
        {
            return Err(format!(
                "mcp_token_file '{}' changed identity or permissions while opening",
                path.display()
            ));
        }
    }
    let mut buf = Vec::with_capacity(MAX_MCP_BEARER_TOKEN_BYTES + 1);
    if let Err(e) = file
        .take((MAX_MCP_BEARER_TOKEN_BYTES + 1) as u64)
        .read_to_end(&mut buf)
    {
        zero_bytes(&mut buf);
        return Err(format!("read mcp_token_file '{}': {e}", path.display()));
    }
    if buf.len() > MAX_MCP_BEARER_TOKEN_BYTES {
        zero_bytes(&mut buf);
        return Err(format!(
            "mcp_token_file '{}' exceeds {MAX_MCP_BEARER_TOKEN_BYTES} bytes",
            path.display()
        ));
    }
    let res = match std::str::from_utf8(&buf) {
        Ok(text) => {
            let trimmed = text.trim_end_matches(['\r', '\n']);
            let valid = !trimmed.is_empty()
                && trimmed.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
                });
            if valid {
                Ok(Some(ZeroizingSecret::new(trimmed)))
            } else {
                Err(format!(
                    "mcp_token_file '{}' must contain a non-empty ASCII bearer token",
                    path.display()
                ))
            }
        }
        Err(_) => Err(format!(
            "mcp_token_file '{}' is not valid UTF-8",
            path.display()
        )),
    };
    zero_bytes(&mut buf);
    res
}

static MCP_BEARER_SLOT_NONCE: AtomicU64 = AtomicU64::new(1);

/// RAII guard unregistering a per-open, nonce-scoped loopback MCP bearer literal from
/// `core::redact` on drop (close, shutdown, disconnect, or failed open).
pub struct SecretSlotGuard(String);

impl SecretSlotGuard {
    /// Registers `secret` under `plugins.<runtime_id>.session.<session_id>.mcp_bearer.<nonce>` so
    /// concurrent opens, failed opens, and post-crash resumes sharing a `session_id` never clobber
    /// or leak one another's redaction literal.
    pub fn register_mcp_bearer(runtime_id: &str, session_id: &str, secret: &str) -> Self {
        let nonce = MCP_BEARER_SLOT_NONCE.fetch_add(1, Ordering::Relaxed);
        let slot = format!(
            "plugins.{}.session.{}.mcp_bearer.{nonce}",
            runtime_id.trim(),
            session_id.trim()
        );
        let _ = register_secret_literal(&slot, secret);
        Self(slot)
    }
}

impl Drop for SecretSlotGuard {
    fn drop(&mut self) {
        unregister_secret_literal(&self.0);
    }
}

/// Resolves the unique MCP mount bound to `bridges.mcp_token_file`, returning
/// `(mount_index, trimmed_name, token)` and failing closed on duplicate matches or
/// case-insensitive mount-name collisions.
pub fn resolve_loopback_mcp_bearer_mount(
    mounts: &[McpMountSpec],
    bridges: Option<&SessionBridgeRefs>,
) -> Result<Option<(usize, String, ZeroizingSecret)>, String> {
    let mut found: Option<(usize, String, ZeroizingSecret)> = None;
    for (idx, mount) in mounts.iter().enumerate() {
        if let Some(token) = read_loopback_mcp_bearer_token(mount, bridges)? {
            let name = mount.name.trim().to_string();
            if found.is_some() {
                return Err(format!(
                    "duplicate MCP mount '{name}' matches loopback mcp_token_file"
                ));
            }
            found = Some((idx, name, token));
        }
    }
    if let Some((bound_idx, ref bound_name, _)) = found {
        for (idx, mount) in mounts.iter().enumerate() {
            if idx != bound_idx && mount.name.trim().eq_ignore_ascii_case(bound_name) {
                return Err(format!(
                    "MCP mount '{}' collides with bearer-bound loopback mount '{bound_name}'",
                    mount.name.trim()
                ));
            }
        }
    }
    Ok(found)
}

fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *std::hint::black_box(b) = std::hint::black_box(0);
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

/// Callback invoked by `swarm_spawn_session` to spawn a bounded child session on `AgentCoordinator`
/// without creating a strong `Arc` cycle.
pub type SwarmSpawnFn =
    Arc<dyn Fn(SwarmSpawnRequest) -> BoxFut<Result<Value, String>> + Send + Sync>;

#[derive(Debug, Clone)]
pub struct SwarmSpawnRequest {
    pub parent_session_id: String,
    pub parent_spawn_depth: u32,
    pub agent_id: String,
    pub cwd: String,
    pub task_id: Option<String>,
    pub thread_id: Option<String>,
}

/// Canonical wait tags and paired [`CommitOp`]s returned by an injected
/// [`McpWaitingHandler`] for atomic inclusion in a new `store_reply` commit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedWaitOps {
    pub tags: Vec<String>,
    pub ops: Vec<CommitOp>,
}

/// Host/L2 delegate owning wait-target validation, tag semantics, and CAS
/// `set_waiting_on` mutations so L1 `impromptu_agents` carries zero wait-tag
/// policy or `packages/swarm` dependency.
#[async_trait::async_trait]
pub trait McpWaitingHandler: Send + Sync {
    async fn plan_initial_waits(
        &self,
        caller: &Caller,
        node_id: &str,
        targets: &[String],
    ) -> Result<PlannedWaitOps, String>;

    async fn set_waiting_on(
        &self,
        store: &Arc<dyn StoreBackend>,
        caller: &Caller,
        request: Value,
    ) -> Result<Value, String>;
}

/// Scoped per-call execution context supplied to registered MCP tool handlers.
#[derive(Clone)]
pub struct McpCallContext {
    pub store: Arc<dyn StoreBackend>,
    pub caller: Caller,
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub cwd: String,
    pub isolation: SessionIsolation,
    pub spawn_depth: u32,
    pub max_spawn_depth: u32,
    pub delegated_tag_tokens: Arc<BTreeMap<String, String>>,
    pub swarm_spawn: Option<SwarmSpawnFn>,
    pub waiting_handler: Option<Arc<dyn McpWaitingHandler>>,
    pub cancel: CancellationToken,
}

type McpToolHandlerFn =
    Arc<dyn Fn(McpCallContext, Value) -> BoxFut<Result<Value, String>> + Send + Sync>;

/// Typed registration entry for a single capability-scoped Impromptu MCP tool.
#[derive(Clone)]
pub struct McpToolSpec {
    pub name: String,
    pub capability: String,
    pub description: String,
    pub door: DoorClass,
    pub input_schema: Value,
    handler: McpToolHandlerFn,
}

impl McpToolSpec {
    pub fn new<F, Fut>(
        name: impl Into<String>,
        capability: impl Into<String>,
        description: impl Into<String>,
        door: DoorClass,
        input_schema: Value,
        handler: F,
    ) -> Result<Self, String>
    where
        F: Fn(McpCallContext, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, String>> + Send + 'static,
    {
        let name = validate_tool_name(&name.into())?;
        let capability = validate_identifier_slug("mcp_capability", &capability.into())?;
        if is_forbidden_mcp_capability(&capability) {
            return Err(format!(
                "capability '{capability}' is forbidden on impromptu MCP bridge (no fs/shell duplication)"
            ));
        }
        if is_forbidden_mcp_tool(&name) {
            return Err(format!(
                "tool '{name}' is forbidden on impromptu MCP bridge (no fs/shell duplication)"
            ));
        }
        if !input_schema.is_object() {
            return Err(format!("tool '{name}' input_schema must be a JSON object"));
        }
        Ok(Self {
            name,
            capability,
            description: description.into(),
            door,
            input_schema,
            handler: Arc::new(move |ctx, args| Box::pin(handler(ctx, args))),
        })
    }

    pub(crate) fn new_blocking<F>(
        name: impl Into<String>,
        capability: impl Into<String>,
        description: impl Into<String>,
        door: DoorClass,
        input_schema: Value,
        handler: F,
    ) -> Result<Self, String>
    where
        F: Fn(McpCallContext, Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        Self::new(
            name,
            capability,
            description,
            door,
            input_schema,
            move |ctx, args| {
                let h = Arc::clone(&handler);
                async move { crate::run_store_blocking(move || h(ctx, args)).await }
            },
        )
    }
    pub(crate) fn invoke(&self, ctx: McpCallContext, args: Value) -> BoxFut<Result<Value, String>> {
        (self.handler)(ctx, args)
    }
}

fn validate_tool_name(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let ok = !s.is_empty()
        && s.len() <= 64
        && s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then(|| s.to_string())
        .ok_or_else(|| format!("invalid MCP tool name '{raw}'"))
}

/// Thread-safe registry of capability-grouped Impromptu host tools served by [`McpBridge`].
///
/// Pre-populated with Store-backed tools for `cron`, `store`, `knowledge`, `tasks`, `diff`,
/// `workspace`, and `swarm`, and extensible with host [`Context`] tools while structurally
/// rejecting any `fs`/`shell` capability or tool name.
#[derive(Clone)]
pub struct McpToolRegistry {
    tools: Arc<RwLock<BTreeMap<String, McpToolSpec>>>,
}

impl Default for McpToolRegistry {
    fn default() -> Self {
        Self::with_builtin_tools()
    }
}

impl McpToolRegistry {
    pub fn empty() -> Self {
        Self {
            tools: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn with_builtin_tools() -> Self {
        register_bridge_node_kinds();
        let reg = Self::empty();
        for spec in builtin_tool_specs() {
            reg.register(spec).expect("valid builtin MCP tool spec");
        }
        reg
    }

    pub fn register(&self, spec: McpToolSpec) -> Result<(), String> {
        if is_forbidden_mcp_capability(&spec.capability) {
            return Err(format!(
                "capability '{}' is forbidden on impromptu MCP bridge",
                spec.capability
            ));
        }
        if is_forbidden_mcp_tool(&spec.name) {
            return Err(format!(
                "tool '{}' is forbidden on impromptu MCP bridge",
                spec.name
            ));
        }
        let mut g = self.tools.write().unwrap_or_else(|e| e.into_inner());
        g.insert(spec.name.clone(), spec);
        Ok(())
    }

    /// Bridges an allowlisted host [`Func`] tool from [`impromptu_core::Context`] under
    /// `capability`, preserving its declared [`DoorClass`] and JSON Schema while structurally
    /// rejecting any `fs`/`shell` tool or capability.
    pub fn register_context_func(&self, capability: &str, func: Func) -> Result<(), String> {
        if !func.is_tool() {
            return Err(format!("context func '{}' is not a tool", func.name));
        }
        let decl = tool_decl_from_func(&func, None);
        let door = func.door();
        let fname = decl.name.clone();
        let spec = McpToolSpec::new(
            decl.name,
            capability,
            decl.description,
            door,
            decl.parameters,
            move |_call_ctx, args| {
                let f = func.clone();
                let n = fname.clone();
                async move {
                    let inp = Input::new(&n, Event::new("mcp.tool.call", args), 0);
                    let out = f.invoke(inp, None).await?;
                    Ok(normalize_object_output(out.value))
                }
            },
        )?;
        self.register(spec)
    }

    /// Registers every tool in `ctx` referenced by `tool_capabilities` (`tool_name -> capability`).
    pub fn register_context_tools(
        &self,
        ctx: &Context,
        tool_capabilities: &BTreeMap<String, String>,
    ) -> Result<usize, String> {
        let mut count = 0usize;
        for (tool_name, cap) in tool_capabilities {
            let func = ctx
                .funcs
                .iter()
                .find(|f| f.is_tool() && f.name == *tool_name)
                .cloned()
                .ok_or_else(|| format!("unknown context tool '{tool_name}'"))?;
            self.register_context_func(cap, func)?;
            count += 1;
        }
        Ok(count)
    }

    pub fn list_for_capabilities(&self, allowed: &BTreeSet<String>) -> Vec<McpToolSpec> {
        let g = self.tools.read().unwrap_or_else(|e| e.into_inner());
        g.values()
            .filter(|t| {
                !is_forbidden_mcp_capability(&t.capability)
                    && !is_forbidden_mcp_tool(&t.name)
                    && allowed.contains(&t.capability)
            })
            .cloned()
            .collect()
    }

    pub(crate) fn get(&self, name: &str) -> Option<McpToolSpec> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }
}

pub(crate) fn register_bridge_node_kinds() {
    register_known_node_kinds([
        NODE_KIND_CRON_TRIGGER,
        NODE_KIND_TASK,
        NODE_KIND_KNOWLEDGE,
        NODE_KIND_DIFF_SNAPSHOT,
        NODE_KIND_DIFF_REVIEW,
        NODE_KIND_WORKSPACE,
        NODE_KIND_MESSAGE,
    ]);
}

fn normalize_object_output(val: Value) -> Value {
    match val {
        Value::Object(_) => val,
        other => json!({ "result": other }),
    }
}

/// Ephemeral per-session loopback MCP endpoint descriptor delivered to runtime plugins on
/// `Create`/`Resume`.
///
/// Secret credentials (`bearer_token` and optional `delegated_tag_tokens`) live in private fields,
/// format as `[REDACTED]` in [`fmt::Debug`], and materialize on disk solely as the `0600`
/// [`Self::token_file`] inside [`Self::runtime_dir`].
#[derive(Clone, PartialEq, Eq)]
pub struct McpBridgeDescriptor {
    pub session_id: String,
    pub listen_addr: SocketAddr,
    pub endpoint_url: String,
    pub mount: McpMountSpec,
    pub capabilities: Vec<String>,
    pub runtime_dir: PathBuf,
    pub token_file: PathBuf,
    pub mcp_config_path: PathBuf,
    bearer_token: String,
    delegated_tag_tokens: BTreeMap<String, String>,
}

impl McpBridgeDescriptor {
    /// Returns the per-session 256-bit CSPRNG HTTP `Bearer` token (never log or place in `argv`).
    pub fn bearer_token(&self) -> &str {
        &self.bearer_token
    }

    /// Returns any host-minted delegated Store tag tokens (`tag -> token`) scoped to the session's
    /// `agent:<agent_id>` principal via [`mint_delegated_tag_token`].
    pub fn delegated_tag_tokens(&self) -> &BTreeMap<String, String> {
        &self.delegated_tag_tokens
    }
}

impl fmt::Debug for McpBridgeDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpBridgeDescriptor")
            .field("session_id", &self.session_id)
            .field("listen_addr", &self.listen_addr)
            .field("endpoint_url", &self.endpoint_url)
            .field("mount", &self.mount)
            .field("capabilities", &self.capabilities)
            .field("runtime_dir", &self.runtime_dir)
            .field("token_file", &self.token_file)
            .field("mcp_config_path", &self.mcp_config_path)
            .field("bearer_token", &REDACTED)
            .field(
                "delegated_tag_tokens_count",
                &self.delegated_tag_tokens.len(),
            )
            .finish()
    }
}

pub(crate) type LiveAllowedCapsFn = Arc<dyn Fn() -> BTreeSet<String> + Send + Sync>;
pub(crate) type ActiveTurnFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub(crate) type InboxWaitHookFn = Arc<dyn Fn(bool) + Send + Sync>;
pub(crate) type McpAuditEmitFn =
    Arc<dyn Fn(Option<String>, AgentEvent) -> BoxFut<()> + Send + Sync>;

pub(crate) struct McpBridgeParams {
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub cwd: String,
    pub isolation: SessionIsolation,
    pub spawn_depth: u32,
    pub max_spawn_depth: u32,
    pub allowed_capabilities: Vec<String>,
    pub live_coordinator_caps: Option<LiveAllowedCapsFn>,
    pub tool_policy: AgentToolPolicy,
    pub store: Arc<dyn StoreBackend>,
    pub caller: Caller,
    pub inbox: InboxBroker,
    pub registry: McpToolRegistry,
    pub session_dir: EphemeralSessionDir,
    pub store_auth_secret: Option<[u8; 32]>,
    pub store_auth_scope: Option<String>,
    pub delegated_tags: Vec<String>,
    pub extra_redacted_literals: Vec<String>,
    pub swarm_spawn: Option<SwarmSpawnFn>,
    pub waiting_handler: Option<Arc<dyn McpWaitingHandler>>,
    pub active_turn: Option<ActiveTurnFn>,
    pub on_inbox_wait: Option<InboxWaitHookFn>,
    pub on_audit_event: Option<McpAuditEmitFn>,
    pub parent_cancel: CancellationToken,
}

#[derive(Clone)]
struct McpServerState {
    session_id: String,
    agent_id: String,
    runtime_id: String,
    cwd: String,
    isolation: SessionIsolation,
    spawn_depth: u32,
    max_spawn_depth: u32,
    mcp_session_id: String,
    bearer_token: String,
    revoked: Arc<AtomicBool>,
    session_caps: Arc<BTreeSet<String>>,
    live_coordinator_caps: Option<LiveAllowedCapsFn>,
    tool_policy: AgentToolPolicy,
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    inbox: InboxBroker,
    registry: McpToolRegistry,
    delegated_tag_tokens: Arc<BTreeMap<String, String>>,
    redacted_literals: Arc<RwLock<Vec<String>>>,
    swarm_spawn: Option<SwarmSpawnFn>,
    waiting_handler: Option<Arc<dyn McpWaitingHandler>>,
    active_turn: Option<ActiveTurnFn>,
    on_inbox_wait: Option<InboxWaitHookFn>,
    on_audit_event: Option<McpAuditEmitFn>,
    next_call_seq: Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl McpServerState {
    fn effective_allowed_caps(&self) -> BTreeSet<String> {
        let live = self.live_coordinator_caps.as_ref().map(|f| f());
        self.session_caps
            .iter()
            .filter(|c| !is_forbidden_mcp_capability(c))
            .filter(|c| live.as_ref().is_none_or(|lc| lc.contains(c.as_str())))
            .cloned()
            .collect()
    }

    fn is_capability_allowed(&self, cap: &str) -> bool {
        !is_forbidden_mcp_capability(cap)
            && self.session_caps.contains(cap)
            && self
                .live_coordinator_caps
                .as_ref()
                .is_none_or(|f| f().contains(cap))
    }

    fn redacted_literals_snapshot(&self) -> Vec<String> {
        self.redacted_literals
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn current_turn_id(&self) -> Option<String> {
        self.active_turn.as_ref().and_then(|f| f())
    }
}

/// Live per-session loopback `axum` MCP server (`127.0.0.1:<ephemeral>`). Immediately revokes its
/// bearer token, shuts down the listener, and scrubs/unlinks `0600` temp files on
/// [`Self::shutdown`] or [`Drop`].
pub struct McpBridge {
    descriptor: McpBridgeDescriptor,
    revoked: Arc<AtomicBool>,
    redacted_literals: Arc<RwLock<Vec<String>>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
    _session_dir: EphemeralSessionDir,
}

/// Standalone startup configuration for [`McpBridge::start`].
pub struct McpBridgeStartConfig {
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub cwd: String,
    pub allowed_capabilities: Vec<String>,
    pub tool_policy: AgentToolPolicy,
    pub store: Arc<dyn StoreBackend>,
    pub caller: Caller,
    pub inbox: InboxBroker,
    pub registry: McpToolRegistry,
    pub runtime_root: Option<PathBuf>,
    pub extra_redacted_literals: Vec<String>,
}

impl McpBridge {
    pub async fn start(cfg: McpBridgeStartConfig) -> Result<Self, String> {
        let root = cfg.runtime_root.unwrap_or_else(default_bridge_runtime_root);
        let session_dir = EphemeralSessionDir::create(&root, &cfg.session_id)?;
        Self::start_in(McpBridgeParams {
            session_id: cfg.session_id,
            agent_id: cfg.agent_id,
            runtime_id: cfg.runtime_id,
            cwd: cfg.cwd,
            isolation: SessionIsolation::Shared,
            spawn_depth: 0,
            max_spawn_depth: 0,
            allowed_capabilities: cfg.allowed_capabilities,
            live_coordinator_caps: None,
            tool_policy: cfg.tool_policy,
            store: cfg.store,
            caller: cfg.caller,
            inbox: cfg.inbox,
            registry: cfg.registry,
            session_dir,
            store_auth_secret: None,
            store_auth_scope: None,
            delegated_tags: Vec::new(),
            extra_redacted_literals: cfg.extra_redacted_literals,
            swarm_spawn: None,
            waiting_handler: None,
            active_turn: None,
            on_inbox_wait: None,
            on_audit_event: None,
            parent_cancel: CancellationToken::new(),
        })
        .await
    }

    pub(crate) async fn start_in(params: McpBridgeParams) -> Result<Self, String> {
        let caller_principal = params.caller.principal.trim().to_string();
        if caller_principal == STORE_PRINCIPAL {
            return Err("MCP bridge caller must not use reserved 'store' principal".into());
        }
        if caller_principal == format!("agent:{}", crate::PLUGIN_NAME) {
            return Err(
                "MCP bridge caller must not use reserved coordinator principal 'agent:agents'"
                    .into(),
            );
        }
        let mut cap_set = BTreeSet::new();
        let mut ordered_caps = Vec::new();
        for raw_cap in &params.allowed_capabilities {
            let cap = validate_identifier_slug("mcp_capability", raw_cap)?;
            if is_forbidden_mcp_capability(&cap) {
                return Err(format!(
                    "capability '{cap}' is forbidden on impromptu MCP bridge (fs/shell never exposed)"
                ));
            }
            if cap_set.insert(cap.clone()) {
                ordered_caps.push(cap);
            }
        }

        let agent_principal = caller_principal;
        let mut delegated_tag_tokens = BTreeMap::new();
        if let Some(secret) = params.store_auth_secret.as_ref() {
            for tag in &params.delegated_tags {
                let tok = mint_delegated_tag_token(
                    secret,
                    params.store_auth_scope.as_deref(),
                    &agent_principal,
                    tag,
                )?;
                delegated_tag_tokens.insert(tag.clone(), tok);
            }
        }

        let bearer_token = generate_session_token()?;
        let mcp_session_id = format!("imp-mcp-{}", &generate_session_token()?[..24]);

        // Bind strictly to IPv4 loopback `127.0.0.1:0` (never `0.0.0.0` or external interfaces).
        let bind_target = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(bind_target)
            .await
            .map_err(|e| format!("bind loopback MCP server on 127.0.0.1:0: {e}"))?;
        let listen_addr = listener
            .local_addr()
            .map_err(|e| format!("query loopback MCP local_addr: {e}"))?;
        if listen_addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) || listen_addr.port() == 0 {
            return Err(format!(
                "refusing non-loopback MCP bind address '{listen_addr}'"
            ));
        }
        let endpoint_url = format!("http://127.0.0.1:{}{MCP_HTTP_PATH}", listen_addr.port());

        let dir = params.session_dir.path().to_path_buf();
        let token_file = dir.join(MCP_TOKEN_FILE);
        let mcp_config_path = dir.join(MCP_CONFIG_FILE);
        write_ephemeral_file_0600(&token_file, bearer_token.as_bytes())?;
        let cfg_json = serde_json::to_string_pretty(&json!({
            "mcpServers": {
                IMPROMPTU_MCP_MOUNT_NAME: {
                    "type": "http",
                    "url": endpoint_url,
                    "bearer_token_file": token_file.to_string_lossy(),
                    "capabilities": ordered_caps,
                }
            }
        }))
        .map_err(|e| e.to_string())?;
        write_ephemeral_file_0600(&mcp_config_path, cfg_json.as_bytes())?;

        let mut lits = params.extra_redacted_literals;
        lits.push(bearer_token.clone());
        for tok in delegated_tag_tokens.values() {
            lits.push(tok.clone());
        }
        let redacted_literals = Arc::new(RwLock::new(normalize_secret_literals(lits)));

        let revoked = Arc::new(AtomicBool::new(false));
        let cancel = params.parent_cancel.child_token();
        let state = McpServerState {
            session_id: params.session_id.clone(),
            agent_id: params.agent_id,
            runtime_id: params.runtime_id,
            cwd: params.cwd,
            isolation: params.isolation,
            spawn_depth: params.spawn_depth,
            max_spawn_depth: params.max_spawn_depth,
            mcp_session_id,
            bearer_token: bearer_token.clone(),
            revoked: Arc::clone(&revoked),
            session_caps: Arc::new(cap_set),
            live_coordinator_caps: params.live_coordinator_caps,
            tool_policy: params.tool_policy,
            store: params.store,
            caller: params.caller,
            inbox: params.inbox,
            registry: params.registry,
            delegated_tag_tokens: Arc::new(delegated_tag_tokens.clone()),
            redacted_literals: redacted_literals.clone(),
            swarm_spawn: params.swarm_spawn,
            waiting_handler: params.waiting_handler,
            active_turn: params.active_turn,
            on_inbox_wait: params.on_inbox_wait,
            on_audit_event: params.on_audit_event,
            next_call_seq: Arc::new(AtomicU64::new(1)),
            cancel: cancel.clone(),
        };

        let app = Router::new()
            .route(
                MCP_HTTP_PATH,
                post(handle_mcp_post)
                    .delete(handle_mcp_delete)
                    .get(handle_mcp_get),
            )
            .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES))
            .with_state(state);

        let shutdown_tok = cancel.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_tok.cancelled_owned())
                .await;
        });

        let mount = McpMountSpec {
            name: IMPROMPTU_MCP_MOUNT_NAME.into(),
            transport: McpMountTransport::StreamableHttp {
                url: endpoint_url.clone(),
            },
            capabilities: ordered_caps.clone(),
            has_bearer_auth: true,
        };
        let descriptor = McpBridgeDescriptor {
            session_id: params.session_id,
            listen_addr,
            endpoint_url,
            mount,
            capabilities: ordered_caps,
            runtime_dir: dir,
            token_file,
            mcp_config_path,
            bearer_token,
            delegated_tag_tokens,
        };
        Ok(Self {
            descriptor,
            revoked,
            redacted_literals,
            cancel,
            task: Some(task),
            _session_dir: params.session_dir,
        })
    }

    pub fn descriptor(&self) -> &McpBridgeDescriptor {
        &self.descriptor
    }

    pub(crate) fn add_redacted_literal(&self, secret: impl Into<String>) {
        let mut g = self
            .redacted_literals
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut next = g.clone();
        next.push(secret.into());
        *g = normalize_secret_literals(next);
    }

    /// Synchronously revokes the bearer token, cancels the listener, and scrubs/unlinks `0600` files.
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        self.cancel.cancel();
        scrub_and_remove_file(&self.descriptor.token_file, true);
        scrub_and_remove_file(&self.descriptor.mcp_config_path, false);
    }

    /// Deterministically revokes the token, awaits graceful `axum` shutdown, and unlinks temp files.
    pub async fn shutdown(mut self) {
        self.revoke();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for McpBridge {
    fn drop(&mut self) {
        self.revoke();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

// ---------------------------------------------------------------------------
// Axum Streamable-HTTP MCP handlers (constant-time auth + JSON-RPC 2.0)
// ---------------------------------------------------------------------------

pub(crate) fn unauthorized_response() -> Response {
    let body = serde_json::to_vec(&json!({
        "error": "unauthorized",
        "message": "missing, invalid, or revoked session bearer token",
    }))
    .unwrap_or_default();
    (
        StatusCode::UNAUTHORIZED,
        [
            (
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"impromptu-mcp\""),
            ),
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
        ],
        body,
    )
        .into_response()
}

fn check_http_guards(headers: &HeaderMap, state: &McpServerState) -> Result<(), Box<Response>> {
    if !verify_bearer_header(headers, &state.bearer_token, &state.revoked) {
        return Err(Box::new(unauthorized_response()));
    }
    if let Some(raw_origin) = headers.get(header::ORIGIN) {
        let ok = raw_origin.to_str().is_ok_and(is_loopback_origin);
        if !ok {
            return Err(Box::new(
                (StatusCode::FORBIDDEN, "non-loopback Origin rejected").into_response(),
            ));
        }
    }
    if let Some(raw_sid) = headers.get(MCP_SESSION_ID_HEADER) {
        let ok = raw_sid
            .to_str()
            .is_ok_and(|s| constant_time_token_eq(&state.mcp_session_id, s.trim()));
        if !ok {
            return Err(Box::new(
                (StatusCode::NOT_FOUND, "unknown MCP session").into_response(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn json_response(status: StatusCode, mcp_session_id: &str, payload: Value) -> Response {
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut resp = (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        bytes,
    )
        .into_response();
    if let Ok(hv) = HeaderValue::from_str(mcp_session_id) {
        resp.headers_mut().insert(MCP_SESSION_ID_HEADER, hv);
    }
    resp
}

pub(crate) fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

pub(crate) fn jsonrpc_err(id: Value, code: i64, message: String, literals: &[String]) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": scrub_text_with_literals(&message, literals),
        },
    })
}

async fn handle_mcp_get(State(state): State<McpServerState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_http_guards(&headers, &state) {
        return *resp;
    }
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, HeaderValue::from_static("POST, DELETE"))],
    )
        .into_response()
}

async fn handle_mcp_delete(State(state): State<McpServerState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_http_guards(&headers, &state) {
        return *resp;
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn handle_mcp_post(
    State(state): State<McpServerState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = check_http_guards(&headers, &state) {
        return *resp;
    }
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                StatusCode::OK,
                &state.mcp_session_id,
                jsonrpc_err(
                    Value::Null,
                    JSONRPC_PARSE_ERROR,
                    format!("parse error: {e}"),
                    &state.redacted_literals_snapshot(),
                ),
            );
        }
    };
    let Some(obj) = parsed.as_object() else {
        return json_response(
            StatusCode::OK,
            &state.mcp_session_id,
            jsonrpc_err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "invalid JSON-RPC 2.0 request: expected object".into(),
                &state.redacted_literals_snapshot(),
            ),
        );
    };
    let has_id = obj.contains_key("id");
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    if has_id && !matches!(id, Value::Null | Value::String(_) | Value::Number(_)) {
        return json_response(
            StatusCode::OK,
            &state.mcp_session_id,
            jsonrpc_err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "invalid JSON-RPC 2.0 id".into(),
                &state.redacted_literals_snapshot(),
            ),
        );
    }
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return json_response(
            StatusCode::OK,
            &state.mcp_session_id,
            jsonrpc_err(
                id,
                JSONRPC_INVALID_REQUEST,
                "invalid JSON-RPC version: expected '2.0'".into(),
                &state.redacted_literals_snapshot(),
            ),
        );
    }
    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return json_response(
            StatusCode::OK,
            &state.mcp_session_id,
            jsonrpc_err(
                id,
                JSONRPC_INVALID_REQUEST,
                "missing JSON-RPC method".into(),
                &state.redacted_literals_snapshot(),
            ),
        );
    };
    let params = obj.get("params").cloned();

    // JSON-RPC notifications (no `id` member) receive `202 Accepted` per MCP Streamable HTTP.
    if !has_id {
        let mut resp = StatusCode::ACCEPTED.into_response();
        if let Ok(hv) = HeaderValue::from_str(&state.mcp_session_id) {
            resp.headers_mut().insert(MCP_SESSION_ID_HEADER, hv);
        }
        return resp;
    }

    let reply = dispatch_jsonrpc(&state, id, method, params).await;
    json_response(StatusCode::OK, &state.mcp_session_id, reply)
}

async fn dispatch_jsonrpc(
    state: &McpServerState,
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
                .unwrap_or(MCP_PROTOCOL_VERSION_2024);
            let negotiated = match requested {
                MCP_PROTOCOL_VERSION_2024 => MCP_PROTOCOL_VERSION_2024,
                _ => MCP_PROTOCOL_VERSION_2025,
            };
            jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": IMPROMPTU_MCP_MOUNT_NAME,
                        "version": crate::PLUGIN_VERSION,
                    }
                }),
            )
        }
        "ping" => jsonrpc_ok(id, json!({})),
        "tools/list" => {
            let allowed = state.effective_allowed_caps();
            let tools: Vec<Value> = state
                .registry
                .list_for_capabilities(&allowed)
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": t.input_schema,
                        "annotations": {
                            "readOnlyHint": t.door == DoorClass::Read,
                            "destructiveHint": t.door == DoorClass::OneWay,
                            "openWorldHint": false,
                        }
                    })
                })
                .collect();
            jsonrpc_ok(id, json!({ "tools": tools }))
        }
        "tools/call" => handle_tools_call(state, id, params).await,
        other => jsonrpc_err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("method '{other}' not found"),
            &state.redacted_literals_snapshot(),
        ),
    }
}

async fn handle_tools_call(state: &McpServerState, id: Value, params: Option<Value>) -> Value {
    let Some(pobj) = params.as_ref().and_then(Value::as_object) else {
        return jsonrpc_err(
            id,
            JSONRPC_INVALID_PARAMS,
            "tools/call requires a JSON object params".into(),
            &state.redacted_literals_snapshot(),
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
            &state.redacted_literals_snapshot(),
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
                &state.redacted_literals_snapshot(),
            );
        }
    };

    // Hard zero-`fs`/`shell` wall: fail closed with `-32601` before any catalog/policy lookup.
    if is_forbidden_mcp_tool(tool_name) {
        return jsonrpc_err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!(
                "tool '{tool_name}' is not exposed on impromptu MCP (native fs/shell tools are never duplicated)"
            ),
            &state.redacted_literals_snapshot(),
        );
    }

    // Fail-closed capability allowlist check: un-allowlisted tools fail with `-32601`.
    let Some(tool) = state
        .registry
        .get(tool_name)
        .filter(|t| state.is_capability_allowed(&t.capability))
    else {
        return jsonrpc_err(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!(
                "permission denied: tool '{tool_name}' is not in allowed_mcp_capabilities for session '{}'",
                state.session_id
            ),
            &state.redacted_literals_snapshot(),
        );
    };

    if let Err(schema_err) = validate_json_schema(&tool.input_schema, &args) {
        return jsonrpc_err(
            id,
            JSONRPC_INVALID_PARAMS,
            format!("invalid arguments for '{}': {schema_err}", tool.name),
            &state.redacted_literals_snapshot(),
        );
    }

    let call_seq = state.next_call_seq.fetch_add(1, Ordering::Relaxed);
    let call_id = format!("mcp-{}-{call_seq}", state.session_id);
    let turn_id = state.current_turn_id();
    let effective_args = match authorize_mcp_tool(state, &tool, &call_id, turn_id.clone(), args)
        .await
    {
        Ok(a) => a,
        Err((code, msg)) => return jsonrpc_err(id, code, msg, &state.redacted_literals_snapshot()),
    };

    let qualified_name = format!("{MCP_IMPROMPTU_TOOL_PREFIX}{}", tool.name);
    let scrubbed_input =
        scrub_json_with_literals(&effective_args, &state.redacted_literals_snapshot());
    let call_ctx = McpCallContext {
        store: Arc::clone(&state.store),
        caller: state.caller.clone(),
        session_id: state.session_id.clone(),
        agent_id: state.agent_id.clone(),
        runtime_id: state.runtime_id.clone(),
        cwd: state.cwd.clone(),
        isolation: state.isolation,
        spawn_depth: state.spawn_depth,
        max_spawn_depth: state.max_spawn_depth,
        delegated_tag_tokens: Arc::clone(&state.delegated_tag_tokens),
        swarm_spawn: state.swarm_spawn.clone(),
        waiting_handler: state.waiting_handler.clone(),
        cancel: state.cancel.child_token(),
    };

    let exec_res = tokio::select! {
        biased;
        _ = state.cancel.cancelled() => {
            return jsonrpc_err(
                id,
                JSONRPC_INTERNAL_ERROR,
                "MCP session closed".into(),
                &state.redacted_literals_snapshot(),
            );
        }
        res = (tool.handler)(call_ctx, effective_args) => res,
    };

    match exec_res {
        Ok(raw_val) => {
            let scrubbed_val =
                scrub_json_with_literals(&raw_val, &state.redacted_literals_snapshot());
            let raw_text =
                serde_json::to_string(&scrubbed_val).unwrap_or_else(|_| "{}".to_string());
            let scrubbed_text =
                scrub_text_with_literals(&raw_text, &state.redacted_literals_snapshot());
            if let Some(emit) = &state.on_audit_event {
                emit(
                    turn_id,
                    AgentEvent::ToolCall {
                        call_id,
                        tool_name: qualified_name,
                        phase: ToolCallPhase::Completed,
                        door: Some(tool.door),
                        input: Some(scrubbed_input),
                        output: Some(scrubbed_val.clone()),
                        is_error: false,
                    },
                )
                .await;
            }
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
            let scrubbed_err = scrub_text_with_literals(&err, &state.redacted_literals_snapshot());
            if let Some(emit) = &state.on_audit_event {
                emit(
                    turn_id,
                    AgentEvent::ToolCall {
                        call_id,
                        tool_name: qualified_name,
                        phase: ToolCallPhase::Failed,
                        door: Some(tool.door),
                        input: Some(scrubbed_input),
                        output: Some(json!({ "error": scrubbed_err })),
                        is_error: true,
                    },
                )
                .await;
            }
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

async fn authorize_mcp_tool(
    state: &McpServerState,
    tool: &McpToolSpec,
    call_id: &str,
    turn_id: Option<String>,
    args: Value,
) -> Result<Value, (i64, String)> {
    let qualified = format!("{MCP_IMPROMPTU_TOOL_PREFIX}{}", tool.name);
    if state
        .tool_policy
        .denied_tools
        .iter()
        .any(|t| t == &tool.name || t == &qualified)
    {
        return Err((
            JSONRPC_PERMISSION_DENIED,
            format!("permission denied: tool '{}' denied by policy", tool.name),
        ));
    }

    let req = InteractionRequest {
        interaction_id: call_id.to_string(),
        title: format!(
            "Allow Impromptu MCP tool '{}' ({})?",
            tool.name, tool.capability
        ),
        payload: InteractionPayload::Permission {
            tool_name: tool.name.clone(),
            door: tool.door,
            scope: Some(format!("mcp:{}", tool.capability)),
            input_preview: scrub_json_with_literals(&args, &state.redacted_literals_snapshot()),
            reason: Some(format!(
                "impromptu MCP '{}' call ({:?})",
                tool.capability, tool.door
            )),
        },
        timeout_ms: None,
    };

    let force_ask = state
        .tool_policy
        .always_ask_tools
        .iter()
        .any(|t| t == &qualified);
    let raw_eval = {
        let inbox = state.inbox.clone();
        let sid = state.session_id.clone();
        let pol = state.tool_policy.clone();
        let req_c = req.clone();
        let tid_c = turn_id.clone();
        let cwd_c = state.cwd.clone();
        crate::run_store_blocking(move || {
            let ws = (!cwd_c.trim().is_empty()).then(|| Path::new(cwd_c.as_str()));
            Ok(inbox.evaluate_policy_in_context(
                &sid,
                &pol,
                &req_c,
                crate::inbox_broker::PolicyEvalContext {
                    workspace_root: ws,
                    turn_id: tid_c.as_deref(),
                    fallback_thread_id: None,
                },
            ))
        })
        .await
        .map_err(|e| (JSONRPC_INTERNAL_ERROR, format!("evaluate tool policy: {e}")))?
    };
    let eval = match raw_eval {
        PolicyEvaluation::Immediate(d) if d.verdict == InteractionVerdict::Deny => {
            PolicyEvaluation::Immediate(d)
        }
        _ if force_ask => PolicyEvaluation::RequiresInbox,
        other => other,
    };

    let eval = match eval {
        PolicyEvaluation::RequiresInbox => state
            .inbox
            .consume_one_shot_grant(&state.session_id, turn_id.as_deref(), &state.tool_policy, &req)
            .map_or(PolicyEvaluation::RequiresInbox, |g| {
                PolicyEvaluation::Immediate(Box::new(g))
            }),
        other => other,
    };

    let decision: InteractionDecision = match eval {
        PolicyEvaluation::Immediate(dec) => *dec,
        PolicyEvaluation::RequiresInbox => {
            struct InboxWaitGuard<'a> {
                inbox: &'a InboxBroker,
                interaction_id: &'a str,
                on_wait: Option<&'a InboxWaitHookFn>,
                completed: bool,
            }
            impl Drop for InboxWaitGuard<'_> {
                fn drop(&mut self) {
                    if !self.completed {
                        if self.inbox.is_remote_rpc() {
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                let inbox = self.inbox.clone();
                                let iid = self.interaction_id.to_string();
                                let hook = self.on_wait.cloned();
                                handle.spawn_blocking(move || {
                                    inbox.suspend_or_cancel_interaction(
                                        &iid,
                                        "mcp_request_cancelled",
                                    );
                                    if let Some(hook) = hook {
                                        hook(false);
                                    }
                                });
                                return;
                            }
                        }
                        self.inbox.suspend_or_cancel_interaction(
                            self.interaction_id,
                            "mcp_request_cancelled",
                        );
                    }
                    if let Some(hook) = self.on_wait {
                        hook(false);
                    }
                }
            }
            let pending = {
                let inbox = state.inbox.clone();
                let ix_ctx = InteractionContext {
                    session_id: state.session_id.clone(),
                    agent_id: state.agent_id.clone(),
                    runtime_id: state.runtime_id.clone(),
                    turn_id,
                };
                let cancel = state.cancel.child_token();
                crate::run_store_blocking(move || inbox.open(ix_ctx, req, cancel))
                    .await
                    .map_err(|e| (JSONRPC_INTERNAL_ERROR, format!("open Inbox request: {e}")))?
            };
            if let Some(hook) = &state.on_inbox_wait {
                hook(true);
            }
            let mut wait_guard = InboxWaitGuard {
                inbox: &state.inbox,
                interaction_id: call_id,
                on_wait: state.on_inbox_wait.as_ref(),
                completed: false,
            };
            let inbox_node_id = pending.info().inbox_node_id.clone();
            let timeout_ms = pending.info().timeout_ms;
            let outcome = pending.wait_outcome().await;
            wait_guard.completed = true;
            drop(wait_guard);
            match outcome {
                PendingWaitOutcome::Suspended { reason } => {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(200),
                        state.cancel.cancelled(),
                    )
                    .await;
                    return Err((
                        JSONRPC_PERMISSION_DENIED,
                        format!("approval paused for '{}': {reason}", tool.name),
                    ));
                }
                PendingWaitOutcome::Decision(dec) => {
                    let dec = *dec;
                    if dec.verdict == InteractionVerdict::Timeout {
                        permission_timeout_denial_decision(&dec.interaction_id, timeout_ms)
                    } else {
                        if dec.verdict != InteractionVerdict::Cancel {
                            let inbox = state.inbox.clone();
                            let _ = crate::run_store_blocking(move || {
                                inbox.mark_applied(&inbox_node_id)
                            })
                            .await;
                        }
                        dec
                    }
                }
            }
        }
    };

    match decision.verdict {
        InteractionVerdict::AllowOnce | InteractionVerdict::AlwaysAllow => {
            if let Some(updated) = decision.updated_input {
                if !updated.is_object() {
                    return Err((
                        JSONRPC_INVALID_PARAMS,
                        "approved updated_input must be a JSON object".into(),
                    ));
                }
                validate_json_schema(&tool.input_schema, &updated).map_err(|e| {
                    (
                        JSONRPC_INVALID_PARAMS,
                        format!("approved updated_input invalid for '{}': {e}", tool.name),
                    )
                })?;
                Ok(updated)
            } else {
                Ok(args)
            }
        }
        other => {
            let why = decision
                .reason
                .unwrap_or_else(|| format!("verdict {other:?}"));
            Err((
                JSONRPC_PERMISSION_DENIED,
                format!("permission denied for '{}': {why}", tool.name),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Durable Store-backed `cron_trigger_*` codec & 5-field cron validator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CronTriggerStatus {
    Active,
    Paused,
}

impl CronTriggerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
        }
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            other => Err(format!(
                "invalid cron trigger status '{other}' (expected 'active' or 'paused')"
            )),
        }
    }
}

/// Canonical `cron_trigger` `source_kind` aligned with `packages/automations`'s `ListenerKind` wire enum
/// (kept local so `agent` maintains zero sibling crate dependency on `impromptu_automations`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CronTriggerSourceKind {
    #[default]
    Schedule,
    Webhook,
    Queue,
    Websocket,
    Mail,
    Cdc,
    Signal,
    QuotaReset,
}

impl CronTriggerSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Webhook => "webhook",
            Self::Queue => "queue",
            Self::Websocket => "websocket",
            Self::Mail => "mail",
            Self::Cdc => "cdc",
            Self::Signal => "signal",
            Self::QuotaReset => "quota_reset",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "schedule" => Ok(Self::Schedule),
            "webhook" => Ok(Self::Webhook),
            "queue" => Ok(Self::Queue),
            "websocket" => Ok(Self::Websocket),
            "mail" => Ok(Self::Mail),
            "cdc" => Ok(Self::Cdc),
            "signal" => Ok(Self::Signal),
            "quota_reset" => Ok(Self::QuotaReset),
            other => Err(format!(
                "invalid cron trigger source_kind '{other}' (expected one of schedule, webhook, queue, websocket, mail, cdc, signal, quota_reset)"
            )),
        }
    }
}

/// Durable Store-backed cron trigger record compatible with `packages/automations`'s `cron_trigger` nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CronTriggerRecord {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub source_kind: CronTriggerSourceKind,
    pub status: CronTriggerStatus,
    pub every_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ticks: Option<u64>,
    #[serde(default)]
    pub signal_only: bool,
    #[serde(default)]
    pub source_config: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_runtime_id: Option<String>,
    #[serde(default)]
    pub fire_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_wake_error: Option<String>,
    pub version: u64,
    pub updated_at_ms: i64,
}

impl CronTriggerRecord {
    pub(crate) fn to_node_tags(&self) -> Vec<String> {
        let mut tags = vec![
            NODE_KIND_CRON_TRIGGER.into(),
            format!("tenant:{}", self.tenant_id),
            format!("source:{}", self.source_kind.as_str()),
            format!("status:{}", self.status.as_str()),
        ];
        if let Some(sid) = &self.target_session_id {
            tags.push(format!("agent_session:{sid}"));
        }
        tags
    }

    pub(crate) fn to_node_body(&self) -> Value {
        let tags = self.to_node_tags();
        json!({
            "title": format!("{}:{}", self.tenant_id, self.name),
            "tenant_id": self.tenant_id,
            "name": self.name,
            "source_kind": self.source_kind,
            "status": self.status.as_str(),
            "tags": tags,
            "target_session_id": self.target_session_id,
            "target_agent_id": self.target_agent_id,
            "target_runtime_id": self.target_runtime_id,
            "fire_count": self.fire_count,
            "last_fired_at_ms": self.last_fired_at_ms,
            "next_fire_at_ms": self.next_fire_at_ms,
            "last_wake_error": self.last_wake_error,
            "spec": {
                "name": self.name,
                "tenant_id": self.tenant_id,
                "source_kind": self.source_kind,
                "source_config": self.source_config,
                "status": self.status.as_str(),
                "every_secs": self.every_secs,
                "cron": self.cron,
                "prompt": self.prompt,
                "max_ticks": self.max_ticks,
                "signal_only": self.signal_only,
            }
        })
    }

    pub fn from_node(node: &Node) -> Result<Self, String> {
        if !node.has_tag(NODE_KIND_CRON_TRIGGER) {
            return Err(format!("node '{}' is not a cron_trigger", node.id));
        }
        let spec = node.body.get("spec").unwrap_or(&node.body);
        let tenant_id = normalize_cron_tenant(
            node.body
                .get("tenant_id")
                .or_else(|| spec.get("tenant_id"))
                .and_then(Value::as_str),
        )?;
        let name = validate_cron_name(
            node.body
                .get("name")
                .or_else(|| spec.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(""),
        )?;
        let status = CronTriggerStatus::parse(
            node.body
                .get("status")
                .or_else(|| spec.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("active"),
        )?;
        let signal_only = spec
            .get("signal_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let source_kind = match node
            .body
            .get("source_kind")
            .or_else(|| spec.get("source_kind"))
            .and_then(Value::as_str)
        {
            Some(raw) => CronTriggerSourceKind::parse(raw)?,
            None if signal_only => CronTriggerSourceKind::Signal,
            None => CronTriggerSourceKind::Schedule,
        };
        let every_secs = spec.get("every_secs").and_then(Value::as_u64).unwrap_or(0);
        let cron = opt_non_empty_str(spec.get("cron"));
        let prompt = opt_non_empty_str(spec.get("prompt"));
        let max_ticks = spec.get("max_ticks").and_then(Value::as_u64);
        let source_config: BTreeMap<String, Value> = spec
            .get("source_config")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let target_session_id = opt_non_empty_str(node.body.get("target_session_id"))
            .or_else(|| opt_non_empty_str(source_config.get("session_id")));
        Ok(Self {
            id: node.id.clone(),
            tenant_id,
            name,
            source_kind,
            status,
            every_secs,
            cron,
            prompt,
            max_ticks,
            signal_only,
            source_config,
            target_session_id,
            target_agent_id: opt_non_empty_str(node.body.get("target_agent_id")),
            target_runtime_id: opt_non_empty_str(node.body.get("target_runtime_id")),
            fire_count: node
                .body
                .get("fire_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            last_fired_at_ms: node.body.get("last_fired_at_ms").and_then(Value::as_i64),
            next_fire_at_ms: node.body.get("next_fire_at_ms").and_then(Value::as_i64),
            last_wake_error: opt_non_empty_str(node.body.get("last_wake_error")),
            version: node.version,
            updated_at_ms: node.updated_at,
        })
    }
}

pub(crate) fn opt_non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Into::into)
}

fn normalize_cron_tenant(raw: Option<&str>) -> Result<String, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DEFAULT_CRON_TENANT_ID.into());
    };
    if s.len() > 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "invalid tenant_id '{s}': expected [A-Za-z0-9_.-]{{1,64}}"
        ));
    }
    Ok(s.into())
}

fn validate_cron_name(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 128
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return Err(format!(
            "invalid cron trigger name '{raw}': expected [A-Za-z0-9_.:-]{{1,128}}"
        ));
    }
    Ok(s.into())
}

pub fn cron_trigger_node_id(tenant_id: &str, name: &str) -> String {
    format!("{CRON_TRIGGER_ID_PREFIX}{tenant_id}:{name}")
}

pub(crate) fn resolve_cron_trigger_id(
    id: Option<&str>,
    tenant_id: Option<&str>,
    name: Option<&str>,
) -> Result<(String, String, String), String> {
    if let Some(raw_id) = id.map(str::trim).filter(|s| !s.is_empty()) {
        let rest = raw_id
            .strip_prefix(CRON_TRIGGER_ID_PREFIX)
            .ok_or_else(|| {
                format!(
                    "invalid cron trigger id '{raw_id}': expected '{CRON_TRIGGER_ID_PREFIX}<tenant>:<name>'"
                )
            })?;
        let (rt, rn) = rest.split_once(':').ok_or_else(|| {
            format!(
                "invalid cron trigger id '{raw_id}': expected '{CRON_TRIGGER_ID_PREFIX}<tenant>:<name>'"
            )
        })?;
        let tn = normalize_cron_tenant(Some(rt))?;
        let nm = validate_cron_name(rn)?;
        if let Some(req_t) = tenant_id.map(str::trim).filter(|s| !s.is_empty()) {
            if normalize_cron_tenant(Some(req_t))? != tn {
                return Err(format!("trigger id '{raw_id}' tenant mismatch"));
            }
        }
        if let Some(req_n) = name.map(str::trim).filter(|s| !s.is_empty()) {
            if validate_cron_name(req_n)? != nm {
                return Err(format!("trigger id '{raw_id}' name mismatch"));
            }
        }
        return Ok((cron_trigger_node_id(&tn, &nm), tn, nm));
    }
    let tn = normalize_cron_tenant(tenant_id)?;
    let raw_n = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing cron trigger 'id' or 'name'".to_string())?;
    let nm = validate_cron_name(raw_n)?;
    Ok((cron_trigger_node_id(&tn, &nm), tn, nm))
}

struct ParsedCronExpr {
    minutes: [bool; 60],
    hours: [bool; 24],
    dom: [bool; 32],
    months: [bool; 13],
    dow: [bool; 7],
    dom_any: bool,
    dow_any: bool,
}

fn parse_cron_expr(expr: &str) -> Result<ParsedCronExpr, String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "invalid 5-field cron expression '{expr}': expected 5 whitespace-separated fields"
        ));
    }
    let mut minutes = [false; 60];
    let mut hours = [false; 24];
    let mut dom = [false; 32];
    let mut months = [false; 13];
    let mut raw_dow = [false; 8];
    parse_cron_field(fields[0], 0, 59, &mut minutes)?;
    parse_cron_field(fields[1], 0, 23, &mut hours)?;
    parse_cron_field(fields[2], 1, 31, &mut dom)?;
    parse_cron_field(fields[3], 1, 12, &mut months)?;
    parse_cron_field(fields[4], 0, 7, &mut raw_dow)?;
    let mut dow = [false; 7];
    dow.copy_from_slice(&raw_dow[..7]);
    if raw_dow[7] {
        dow[0] = true;
    }
    Ok(ParsedCronExpr {
        minutes,
        hours,
        dom,
        months,
        dow,
        dom_any: fields[2] == "*",
        dow_any: fields[4] == "*",
    })
}

fn parse_cron_field(field: &str, min: usize, max: usize, out: &mut [bool]) -> Result<(), String> {
    for part in field.split(',') {
        if part.is_empty() {
            return Err(format!("empty cron field segment in '{field}'"));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((r, st)) => {
                let s = st
                    .parse::<usize>()
                    .map_err(|_| format!("invalid cron step '{st}' in '{field}'"))?;
                if s == 0 {
                    return Err(format!("cron step must be >= 1 in '{field}'"));
                }
                (r, s)
            }
            None => (part, 1),
        };
        let (lo, hi) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = a
                .parse::<usize>()
                .map_err(|_| format!("invalid cron bound '{a}' in '{field}'"))?;
            let end = b
                .parse::<usize>()
                .map_err(|_| format!("invalid cron bound '{b}' in '{field}'"))?;
            if start < min || end > max || start > end {
                return Err(format!(
                    "cron range '{start}-{end}' out of bounds {min}..={max}"
                ));
            }
            (start, end)
        } else {
            let v = range_part
                .parse::<usize>()
                .map_err(|_| format!("invalid cron value '{range_part}' in '{field}'"))?;
            if v < min || v > max {
                return Err(format!("cron value '{v}' out of bounds {min}..={max}"));
            }
            (v, if part.contains('/') { max } else { v })
        };
        let mut cur = lo;
        while cur <= hi {
            out[cur] = true;
            cur = cur.saturating_add(step);
        }
    }
    Ok(())
}

/// Computes the next UTC firing timestamp (ms) after `now_ms` for an active trigger.
pub(crate) fn compute_next_fire_ms(
    status: CronTriggerStatus,
    every_secs: u64,
    cron: Option<&str>,
    signal_only: bool,
    now_ms: i64,
) -> Option<i64> {
    if status != CronTriggerStatus::Active || signal_only {
        return None;
    }
    if every_secs > 0 {
        let delta_ms = i64::try_from(every_secs.saturating_mul(1_000)).unwrap_or(i64::MAX / 2);
        return Some(now_ms.saturating_add(delta_ms));
    }
    let expr = cron.and_then(|c| parse_cron_expr(c).ok())?;
    next_cron_match_ms(&expr, now_ms)
}

fn next_cron_match_ms(expr: &ParsedCronExpr, now_ms: i64) -> Option<i64> {
    let start_min = now_ms.div_euclid(60_000).saturating_add(1);
    // Bounded scan (up to 4 years of minutes) supporting leap-day schedules cleanly.
    for offset in 0..(366 * 4 * 24 * 60_i64) {
        let total_min = start_min.saturating_add(offset);
        let minute = total_min.rem_euclid(60) as usize;
        if !expr.minutes[minute] {
            continue;
        }
        let total_hours = total_min.div_euclid(60);
        let hour = total_hours.rem_euclid(24) as usize;
        if !expr.hours[hour] {
            continue;
        }
        let days = total_hours.div_euclid(24);
        // 1970-01-01 was Thursday (dow = 4, where 0 = Sunday).
        let dow = (days + 4).rem_euclid(7) as usize;
        let (_, month, day) = civil_from_days(days);
        // Standard Vixie cron semantics: OR day-of-month and day-of-week when both fields are
        // restricted, and AND when either field is unconstrained (`*`).
        let day_match = if !expr.dom_any && !expr.dow_any {
            expr.dom[day] || expr.dow[dow]
        } else {
            expr.dom[day] && expr.dow[dow]
        };
        if expr.months[month] && day_match {
            return total_min.checked_mul(60_000);
        }
    }
    None
}

/// Howard Hinnant's civil-from-days algorithm (UTC proleptic Gregorian calendar).
fn civil_from_days(z_days: i64) -> (i64, usize, usize) {
    let z = z_days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as usize, d as usize)
}

pub fn load_cron_trigger(
    store: &dyn StoreBackend,
    trigger_id: &str,
) -> Result<Option<CronTriggerRecord>, String> {
    store
        .node_get(trigger_id.trim())?
        .filter(|n| !n.deleted && n.has_tag(NODE_KIND_CRON_TRIGGER))
        .map(|n| CronTriggerRecord::from_node(&n))
        .transpose()
}

pub fn list_cron_triggers(
    store: &dyn StoreBackend,
    tenant_id: Option<&str>,
    status: Option<CronTriggerStatus>,
    session_id: Option<&str>,
) -> Result<Vec<CronTriggerRecord>, String> {
    let mut tags = vec![NODE_KIND_CRON_TRIGGER.to_string()];
    if let Some(t) = tenant_id.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(format!("tenant:{}", normalize_cron_tenant(Some(t))?));
    }
    if let Some(st) = status {
        tags.push(format!("status:{}", st.as_str()));
    }
    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(format!("agent_session:{sid}"));
    }
    let mut out = Vec::new();
    for node in store.node_query(NodeQuery {
        tags,
        limit: Some(MAX_LIST_LIMIT),
        ..Default::default()
    })? {
        out.push(CronTriggerRecord::from_node(&node)?);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn ensure_trigger_access(
    ctx: &McpCallContext,
    node: &Node,
    rec: &CronTriggerRecord,
) -> Result<(), String> {
    let same_session = rec.target_session_id.as_deref() == Some(ctx.session_id.as_str());
    let same_owner = node.owner == ctx.caller.principal;
    if same_session || same_owner {
        Ok(())
    } else {
        Err(format!(
            "permission denied: cron trigger '{}' belongs to another session/principal",
            rec.id
        ))
    }
}

pub(crate) fn persist_cron_trigger(
    store: &dyn StoreBackend,
    caller: &Caller,
    rec: &CronTriggerRecord,
    owner: &str,
    expected_version: u64,
    link_session: bool,
) -> Result<CronTriggerRecord, CommitError> {
    let mut ops = vec![CommitOp::PutNode {
        id: Some(rec.id.clone()),
        tags: rec.to_node_tags(),
        owner: owner.to_string(),
        body: rec.to_node_body(),
    }];
    if link_session {
        if let Some(sid) = &rec.target_session_id {
            ops.push(CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: rec.id.clone(),
                dst: Handle::Node(sid.clone()),
                kind: Some(EDGE_RELATES_TO.into()),
            });
        }
    }
    store.commit_as(
        caller,
        &[Precondition::NodeVersion {
            id: rec.id.clone(),
            expected: expected_version,
        }],
        &ops,
    )?;
    let stored = store
        .node_get(&rec.id)
        .map_err(CommitError::Backend)?
        .ok_or_else(|| CommitError::Backend(format!("missing committed trigger '{}'", rec.id)))?;
    CronTriggerRecord::from_node(&stored).map_err(CommitError::Backend)
}

#[path = "mcp_tools.rs"]
pub(crate) mod mcp_tools;
use mcp_tools::builtin_tool_specs;
