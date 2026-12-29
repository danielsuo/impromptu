//! Pure `state/events` contracts: durable `agent_command` wire types, [`CommandHandler`],
//! [`CommandHandlerRegistry`], [`CommandLeaseBackend`], and [`AfterCommitHandler`] /
//! [`AfterCommitRegistry`] (zero I/O, zero `async-trait`, zero `agent`/`protocol`/`pkg` imports).

use super::backend::StoreBackend;
use super::wire::{
    validate_id, CommitError, CommitMeta, CommitOp, CommitResult, Edge, Handle, Node,
    Precondition, StoreEvent, OMITTED_ACTOR,
};
use crate::tool::DoorClass;
use crate::types::AgentId;
use crate::{lock_or_recover, RefFut};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Canonical node kind tag for `agent_command` nodes (`cmd:<uuid>`).
pub const AGENT_COMMAND_KIND: &str = "agent_command";
/// Required node ID prefix for `agent_command` nodes.
pub const AGENT_COMMAND_ID_PREFIX: &str = "cmd:";
/// Fenced lease namespace for `agent_command` execution (`lease:cmd:<uuid>`).
pub const AGENT_COMMAND_LEASE_NAMESPACE: &str = "cmd";
/// Canonical assignee edge kind (`cmd:<uuid> --assigned_to--> agent:<id> | role:<r>`).
pub const EDGE_COMMAND_ASSIGNED_TO: &str = "assigned_to";
/// Canonical lock node tag swept for TTL expiry.
pub const LOCK_NODE_KIND: &str = "lock";

pub const DEFAULT_COMMAND_LEASE_TTL_MS: i64 = 30_000;
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 60_000;
pub const MAX_COMMAND_TIMEOUT_MS: u64 = 600_000;
pub const DEFAULT_MAX_COMMAND_RESULT_BYTES: usize = 256 * 1024;
pub const MAX_COMMAND_ERROR_BYTES: usize = 16 * 1024;
pub const MAX_COMMAND_SCAN_LIMIT: usize = 200;

pub const E_UNKNOWN_OP: &str = "E_UNKNOWN_OP";
pub const E_APPROVAL_REQUIRED: &str = "E_APPROVAL_REQUIRED";
pub const E_EXPIRED: &str = "E_EXPIRED";
pub const E_INVALID_COMMAND: &str = "E_INVALID_COMMAND";
pub const E_TIMEOUT: &str = "E_TIMEOUT";
pub const E_PAYLOAD_TOO_LARGE: &str = "E_PAYLOAD_TOO_LARGE";
pub const E_HANDLER_FAILED: &str = "E_HANDLER_FAILED";
pub const E_LEASE_LOST: &str = "E_LEASE_LOST";
pub const E_EXECUTION_UNKNOWN: &str = "E_EXECUTION_UNKNOWN";
pub const E_CANCELLED: &str = "E_CANCELLED";

/// Lifecycle states of an `agent_command` node, persisted canonically as `status:<s>` tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentCommandStatus {
    Queued,
    Claimed,
    Running,
    Succeeded,
    Failed,
    Expired,
    Cancelled,
}

impl AgentCommandStatus {
    pub const ALL_STATUS_TAGS: &'static [&'static str] = &[
        "status:queued",
        "status:claimed",
        "status:running",
        "status:succeeded",
        "status:failed",
        "status:expired",
        "status:cancelled",
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }

    pub const fn status_tag(self) -> &'static str {
        match self {
            Self::Queued => "status:queued",
            Self::Claimed => "status:claimed",
            Self::Running => "status:running",
            Self::Succeeded => "status:succeeded",
            Self::Failed => "status:failed",
            Self::Expired => "status:expired",
            Self::Cancelled => "status:cancelled",
        }
    }

    pub fn from_status_tag(tag: &str) -> Option<Self> {
        match tag.trim().to_ascii_lowercase().as_str() {
            "status:queued" => Some(Self::Queued),
            "status:claimed" => Some(Self::Claimed),
            "status:running" => Some(Self::Running),
            "status:succeeded" => Some(Self::Succeeded),
            "status:failed" => Some(Self::Failed),
            "status:expired" => Some(Self::Expired),
            "status:cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn from_tags(tags: &[String]) -> Result<Self, String> {
        let mut found: Option<Self> = None;
        for tag in tags {
            if let Some(rest) = tag.strip_prefix("status:") {
                let parsed = Self::from_status_tag(tag).ok_or_else(|| {
                    format!("unknown agent_command status tag 'status:{rest}'")
                })?;
                if let Some(prev) = found {
                    if prev != parsed {
                        return Err(format!(
                            "conflicting agent_command status tags '{}' and '{}'",
                            prev.status_tag(),
                            parsed.status_tag()
                        ));
                    }
                }
                found = Some(parsed);
            }
        }
        found.ok_or_else(|| "agent_command node missing required 'status:*' tag".to_string())
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Expired | Self::Cancelled
        )
    }
}

/// Validates a canonical `cmd:<id>` node ID.
pub fn validate_command_id(raw: &str) -> Result<String, String> {
    let id = validate_id("agent_command id", raw)?;
    let suffix = id.strip_prefix(AGENT_COMMAND_ID_PREFIX).ok_or_else(|| {
        format!("agent_command id '{id}' must start with '{AGENT_COMMAND_ID_PREFIX}'")
    })?;
    if suffix.is_empty()
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "agent_command suffix '{suffix}' must be non-empty [A-Za-z0-9._-]"
        ));
    }
    Ok(id.to_string())
}

/// Formats and validates a canonical `cmd:<suffix>` `agent_command` node ID.
pub fn format_agent_command_id(suffix: &str) -> Result<String, String> {
    let clean = suffix.trim();
    let full = if clean.starts_with(AGENT_COMMAND_ID_PREFIX) {
        clean.to_string()
    } else {
        format!("{AGENT_COMMAND_ID_PREFIX}{clean}")
    };
    validate_command_id(&full)
}

pub fn command_lease_key(cmd_id: &str) -> Result<String, String> {
    let valid = validate_command_id(cmd_id)?;
    Ok(valid[AGENT_COMMAND_ID_PREFIX.len()..].to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentCommandError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Box<Value>>,
}

impl AgentCommandError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
            details: None,
        }
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(Box::new(details));
        self
    }

    pub fn bounded(mut self) -> Self {
        if serde_json::to_vec(&self).map_or(usize::MAX, |v| v.len()) <= MAX_COMMAND_ERROR_BYTES {
            return self;
        }
        self.details = Some(Box::new(json!({ "truncated": true })));
        if serde_json::to_vec(&self).map_or(usize::MAX, |v| v.len()) <= MAX_COMMAND_ERROR_BYTES {
            return self;
        }
        let max_msg = 1024;
        if self.message.len() > max_msg {
            let mut end = max_msg;
            while end > 0 && !self.message.is_char_boundary(end) {
                end -= 1;
            }
            self.message.truncate(end);
            self.message.push_str("...[truncated]");
        }
        self
    }
}

pub type AgentCommandResult = Result<Value, AgentCommandError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OneWayApproval {
    pub approval_ref: String,
    pub approved_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentCommandBody {
    pub op: String,
    pub door: DoorClass,
    #[serde(default = "default_empty_params")]
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<OneWayApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fencing_token: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AgentCommandError>,
}

fn default_empty_params() -> Value {
    Value::Object(Default::default())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentCommandNode {
    pub id: String,
    pub owner: String,
    pub version: u64,
    pub status: AgentCommandStatus,
    pub assigned_to: Vec<String>,
    pub op: String,
    pub door: DoorClass,
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<OneWayApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fencing_token: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AgentCommandError>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentCommandSpec {
    pub id: String,
    pub assigned_to: Handle,
    pub op: String,
    pub door: DoorClass,
    pub params: Value,
    pub client_op_id: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub timeout_ms: Option<u64>,
    pub approval: Option<OneWayApproval>,
}

impl AgentCommandSpec {
    pub fn new(
        id: impl Into<String>,
        assigned_to: Handle,
        op: impl Into<String>,
        door: DoorClass,
    ) -> Self {
        Self {
            id: id.into(),
            assigned_to,
            op: op.into(),
            door,
            params: default_empty_params(),
            client_op_id: None,
            expires_at_ms: None,
            timeout_ms: None,
            approval: None,
        }
    }

    pub fn to_commit_ops(&self, actor: &str) -> Result<Vec<CommitOp>, String> {
        let cmd_id = validate_command_id(&self.id)?;
        let op = self.op.trim();
        if op.is_empty() {
            return Err("agent_command op must not be empty".into());
        }
        match &self.assigned_to {
            Handle::Agent(_) | Handle::Role(_) | Handle::Human(_) => {}
            Handle::Node(inner)
                if inner.starts_with("agent:")
                    || inner.starts_with("role:")
                    || inner.starts_with("human:") => {}
            other => {
                return Err(format!(
                    "agent_command assigned_to must target agent:*, role:*, or human:*, got '{}'",
                    other.as_str()
                ));
            }
        }
        let body = AgentCommandBody {
            op: op.to_string(),
            door: self.door,
            params: self.params.clone(),
            client_op_id: self
                .client_op_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            expires_at_ms: self.expires_at_ms,
            timeout_ms: self.timeout_ms,
            approval: self.approval.clone(),
            claimed_by: None,
            fencing_token: None,
            started_at_ms: None,
            finished_at_ms: None,
            result: None,
            error: None,
        };
        let body_val = serde_json::to_value(body)
            .map_err(|e| format!("serialize agent_command body: {e}"))?;
        let put_actor = if actor.trim().is_empty() {
            OMITTED_ACTOR.to_string()
        } else {
            actor.trim().to_string()
        };
        Ok(vec![
            CommitOp::PutNode {
                id: Some(cmd_id.clone()),
                tags: vec![
                    AGENT_COMMAND_KIND.to_string(),
                    AgentCommandStatus::Queued.status_tag().to_string(),
                ],
                owner: put_actor.clone(),
                body: body_val,
            },
            CommitOp::PutEdge {
                actor: put_actor,
                src: cmd_id,
                dst: self.assigned_to.clone(),
                kind: Some(EDGE_COMMAND_ASSIGNED_TO.to_string()),
            },
        ])
    }
}

const fn max_door(a: DoorClass, b: DoorClass) -> DoorClass {
    match (a, b) {
        (DoorClass::OneWay, _) | (_, DoorClass::OneWay) => DoorClass::OneWay,
        (DoorClass::TwoWay, _) | (_, DoorClass::TwoWay) => DoorClass::TwoWay,
        (DoorClass::Read, DoorClass::Read) => DoorClass::Read,
    }
}

fn normalize_assigned_target(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed.strip_prefix("node:").unwrap_or(trimmed).to_string()
}

fn door_from_tags(tags: &[String]) -> Option<DoorClass> {
    let mut strongest: Option<DoorClass> = None;
    for tag in tags {
        if let Some(slug) = tag.strip_prefix("door:") {
            if let Ok(d) = DoorClass::from_slug(slug) {
                strongest = Some(match strongest {
                    Some(prev) => max_door(prev, d),
                    None => d,
                });
            }
        }
    }
    strongest
}

impl AgentCommandNode {
    pub fn from_node_and_edges(node: &Node, edges: &[Edge]) -> Result<Self, String> {
        let id = validate_command_id(&node.id)?;
        if !node.has_tag(AGENT_COMMAND_KIND) {
            return Err(format!(
                "node '{id}' missing required '{AGENT_COMMAND_KIND}' tag"
            ));
        }
        let status = AgentCommandStatus::from_tags(&node.tags)?;
        let body: AgentCommandBody = serde_json::from_value(node.body.clone())
            .map_err(|e| format!("invalid agent_command body on '{id}': {e}"))?;
        let op = body.op.trim().to_string();
        if op.is_empty() {
            return Err(format!("agent_command '{id}' has empty 'op'"));
        }
        let door = match door_from_tags(&node.tags) {
            Some(tag_door) => max_door(body.door, tag_door),
            None => body.door,
        };
        let mut assigned_to = Vec::new();
        for edge in edges {
            if edge.src == id && edge.kind == EDGE_COMMAND_ASSIGNED_TO {
                let target = normalize_assigned_target(&edge.dst);
                if !target.is_empty() && !assigned_to.contains(&target) {
                    assigned_to.push(target);
                }
            }
        }
        Ok(Self {
            id,
            owner: node.owner.clone(),
            version: node.version,
            status,
            assigned_to,
            op,
            door,
            params: body.params,
            client_op_id: body.client_op_id,
            expires_at_ms: body.expires_at_ms,
            timeout_ms: body.timeout_ms,
            approval: body.approval,
            claimed_by: body.claimed_by,
            fencing_token: body.fencing_token,
            started_at_ms: body.started_at_ms,
            finished_at_ms: body.finished_at_ms,
            result: body.result,
            error: body.error,
        })
    }

    pub fn matches_agent(&self, agent_principal: &str, role: Option<&str>) -> bool {
        let role_handle = role
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(|r| format!("role:{r}"));
        self.assigned_to.iter().any(|target| {
            target == agent_principal || role_handle.as_deref().is_some_and(|rh| target == rh)
        })
    }

    pub fn matches_agent_id(&self, agent_id: &AgentId, role: Option<&str>) -> bool {
        let principal = format!("agent:{}", agent_id.as_str());
        self.matches_agent(&principal, role)
    }
}

/// Runtime context supplied to [`CommandHandler::execute`].
#[derive(Clone)]
pub struct CommandContext {
    pub store_id: String,
    pub store: Arc<dyn StoreBackend>,
    pub agent_id: Option<AgentId>,
    pub agent_name: String,
    pub agent_principal: String,
    pub role: Option<String>,
    pub boot_id: String,
    pub command_id: String,
    pub op: String,
    pub door: DoorClass,
    pub fencing_token: u64,
    pub client_op_id: Option<String>,
    pub cancellation: CancellationToken,
    pub now_ms: i64,
}

/// Pluggable `agent_command` handler for a single `op` name (zero `async-trait`).
pub trait CommandHandler: Send + Sync {
    fn op(&self) -> &str;

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(DEFAULT_COMMAND_TIMEOUT_MS)
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult>;
}

pub trait CommandHandlerRegistry: Send + Sync {
    fn register(&mut self, handler: Arc<dyn CommandHandler>) -> Result<(), String>;
    fn resolve(&self, op: &str) -> Option<Arc<dyn CommandHandler>>;
    fn registered_ops(&self) -> Vec<String>;
}

#[derive(Default)]
pub struct DefaultCommandHandlerRegistry {
    handlers: Mutex<BTreeMap<String, Arc<dyn CommandHandler>>>,
}

impl DefaultCommandHandlerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, handler: Arc<dyn CommandHandler>) -> Result<(), String> {
        let op = handler.op().trim();
        if op.is_empty() {
            return Err("command handler op must not be empty".into());
        }
        let mut guard = lock_or_recover(&self.handlers);
        if guard.contains_key(op) {
            return Err(format!("duplicate command handler for op '{op}'"));
        }
        guard.insert(op.to_string(), handler);
        Ok(())
    }

    pub fn with_handler(self, handler: Arc<dyn CommandHandler>) -> Result<Self, String> {
        self.insert(handler)?;
        Ok(self)
    }
}

impl CommandHandlerRegistry for DefaultCommandHandlerRegistry {
    fn register(&mut self, handler: Arc<dyn CommandHandler>) -> Result<(), String> {
        self.insert(handler)
    }

    fn resolve(&self, op: &str) -> Option<Arc<dyn CommandHandler>> {
        let key = op.trim();
        if key.is_empty() {
            return None;
        }
        lock_or_recover(&self.handlers).get(key).cloned()
    }

    fn registered_ops(&self) -> Vec<String> {
        lock_or_recover(&self.handlers).keys().cloned().collect()
    }
}

pub struct AgentPingHandler;

impl CommandHandler for AgentPingHandler {
    fn op(&self) -> &str {
        "agent.ping"
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            Ok(json!({
                "ok": true,
                "agent": ctx.agent_name,
                "principal": ctx.agent_principal,
                "role": ctx.role,
                "boot_id": ctx.boot_id,
                "command_id": ctx.command_id,
                "fencing_token": ctx.fencing_token,
                "echo": params,
            }))
        })
    }
}

pub fn register_builtin_agent_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
) -> Result<(), String> {
    registry.register(Arc::new(AgentPingHandler))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandLeaseInfo {
    pub holder_principal: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    pub acquired_at_ms: i64,
    pub expires_at_ms: i64,
    pub ttl_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandLeaseOutcome {
    Acquired(CommandLeaseInfo),
    Contended(String),
}

pub trait CommandLeaseBackend: Send + Sync {
    fn backend(&self) -> &Arc<dyn StoreBackend>;
    fn caller_principal(&self) -> &str;
    fn is_read_only(&self) -> bool;

    fn acquire_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        ttl_ms: i64,
    ) -> RefFut<'a, Result<CommandLeaseOutcome, String>>;

    fn renew_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        fencing_token: u64,
        ttl_ms: i64,
    ) -> RefFut<'a, Result<CommandLeaseOutcome, String>>;

    fn release_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        fencing_token: u64,
        complete: bool,
    ) -> RefFut<'a, Result<(), String>>;

    fn commit_with_retry<'a>(
        &'a self,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        meta: &'a CommitMeta,
    ) -> RefFut<'a, Result<CommitResult, CommitError>>;
}

#[derive(Clone)]
pub struct AfterCommitContext {
    pub store_id: String,
    pub backend: Arc<dyn CommandLeaseBackend>,
    pub agent_principal: String,
    pub boot_id: String,
    pub now_ms: i64,
}

impl AfterCommitContext {
    pub fn store_backend(&self) -> &Arc<dyn StoreBackend> {
        self.backend.backend()
    }
}

/// Pluggable asynchronous Store-driven post-commit reactive hook (zero `async-trait`).
pub trait AfterCommitHandler: Send + Sync {
    fn name(&self) -> &str;

    fn handles_event(&self, _event: &StoreEvent) -> bool {
        true
    }

    fn on_event<'a>(
        &'a self,
        ctx: &'a AfterCommitContext,
        event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>>;

    fn on_tick<'a>(&'a self, _ctx: &'a AfterCommitContext) -> RefFut<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
pub struct AfterCommitRegistry {
    handlers: Mutex<Vec<Arc<dyn AfterCommitHandler>>>,
}

impl AfterCommitRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, handler: Arc<dyn AfterCommitHandler>) -> Result<(), String> {
        let name = handler.name().trim();
        if name.is_empty() {
            return Err("AfterCommitHandler name must not be empty".into());
        }
        let mut guard = lock_or_recover(&self.handlers);
        if guard.iter().any(|h| h.name() == name) {
            return Err(format!("duplicate AfterCommitHandler '{name}'"));
        }
        guard.push(handler);
        Ok(())
    }

    pub fn with_handler(self, handler: Arc<dyn AfterCommitHandler>) -> Result<Self, String> {
        self.register(handler)?;
        Ok(self)
    }

    pub fn handler_names(&self) -> Vec<String> {
        lock_or_recover(&self.handlers)
            .iter()
            .map(|h| h.name().to_string())
            .collect()
    }

    pub async fn dispatch_event(
        &self,
        ctx: &AfterCommitContext,
        event: &StoreEvent,
    ) -> Vec<(String, Result<(), String>)> {
        let snapshot: Vec<Arc<dyn AfterCommitHandler>> = lock_or_recover(&self.handlers).clone();
        let mut out = Vec::new();
        for handler in snapshot {
            if handler.handles_event(event) {
                let res = handler.on_event(ctx, event).await;
                out.push((handler.name().to_string(), res));
            }
        }
        out
    }

    pub async fn dispatch_tick(
        &self,
        ctx: &AfterCommitContext,
    ) -> Vec<(String, Result<(), String>)> {
        let snapshot: Vec<Arc<dyn AfterCommitHandler>> = lock_or_recover(&self.handlers).clone();
        let mut out = Vec::with_capacity(snapshot.len());
        for handler in snapshot {
            let res = handler.on_tick(ctx).await;
            out.push((handler.name().to_string(), res));
        }
        out
    }
}

pub fn extract_candidate_command_id(event: &StoreEvent) -> Option<String> {
    if event.target.starts_with(AGENT_COMMAND_ID_PREFIX) {
        return Some(event.target.clone());
    }
    if event.kind == "edge.put" {
        if let Some(src) = event.payload.get("src").and_then(Value::as_str) {
            if src.starts_with(AGENT_COMMAND_ID_PREFIX) {
                return Some(src.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_status_and_id_and_door_escalate_fail_closed() {
        assert_eq!(
            format_agent_command_id("0195a8f0").unwrap(),
            "cmd:0195a8f0"
        );
        assert_eq!(
            format_agent_command_id("cmd:abc-1").unwrap(),
            "cmd:abc-1"
        );
        assert!(format_agent_command_id("bad/id").is_err());
        assert_eq!(command_lease_key("cmd:abc-1").unwrap(), "abc-1");

        assert!(AgentCommandStatus::from_tags(&["agent_command".into()]).is_err());
        assert!(AgentCommandStatus::from_tags(&[
            "status:queued".into(),
            "status:running".into(),
        ])
        .is_err());

        let node = Node {
            id: "cmd:c1".into(),
            tags: vec![
                "agent_command".into(),
                "status:queued".into(),
                "door:one_way".into(),
            ],
            owner: "human:owner".into(),
            body: json!({"op": "tasks.nudge", "door": "read", "params": {"id": "t1"}}),
            version: 1,
            updated_at: 100,
            deleted: false,
        };
        let edges = vec![Edge {
            src: "cmd:c1".into(),
            dst: "node:agent:w1".into(),
            kind: EDGE_COMMAND_ASSIGNED_TO.into(),
            created_at: 100,
        }];
        let parsed = AgentCommandNode::from_node_and_edges(&node, &edges).unwrap();
        assert_eq!(parsed.door, DoorClass::OneWay);
        assert_eq!(parsed.assigned_to, vec!["agent:w1".to_string()]);
        let w1 = AgentId::new("w1").unwrap();
        assert!(parsed.matches_agent_id(&w1, None));
        assert!(!parsed.matches_agent("agent:w2", None));
    }

    #[test]
    fn command_spec_to_commit_ops_and_registry_and_extract() {
        let mut spec = AgentCommandSpec::new(
            "cmd:c2",
            Handle::Agent("w1".into()),
            "agent.ping",
            DoorClass::Read,
        );
        spec.params = json!({"x": 1});
        let ops = spec.to_commit_ops("human:owner").unwrap();
        assert_eq!(ops.len(), 2);

        let mut bad = spec.clone();
        bad.assigned_to = Handle::Node("task-1".into());
        assert!(bad.to_commit_ops("human:owner").is_err());

        let mut reg = DefaultCommandHandlerRegistry::new();
        register_builtin_agent_command_handlers(&mut reg).unwrap();
        assert!(reg.resolve("agent.ping").is_some());
        assert!(reg.register(Arc::new(AgentPingHandler)).is_err());

        let ev = StoreEvent {
            seq: 9,
            kind: "edge.put".into(),
            actor: "human:owner".into(),
            target: "agent:w1".into(),
            payload: json!({"src": "cmd:c2", "dst": "agent:w1", "kind": "assigned_to"}),
            created_at: 1,
            client_op_id: None,
        };
        assert_eq!(extract_candidate_command_id(&ev).as_deref(), Some("cmd:c2"));
    }

    #[tokio::test]
    async fn after_commit_registry_duplicate_and_tick_isolation() {
        use super::super::wire::{StoreRead, StoreReadResult, StoreSubscription};
        struct StubLeaseBackend(Arc<dyn StoreBackend>);
        struct DummyBackend;
        impl StoreBackend for DummyBackend {
            fn ensure_table(&self, _: &crate::state::orm::TableSchema) -> Result<(), String> { Ok(()) }
            fn commit(&self, _: &[Precondition], _: &[CommitOp]) -> Result<CommitResult, CommitError> { Ok(CommitResult::default()) }
            fn read(&self, _: StoreRead) -> Result<StoreReadResult, String> { Err("unused".into()) }
            fn subscribe(&self, _: &[Handle]) -> StoreSubscription {
                let (_tx, rx) = tokio::sync::mpsc::channel(1);
                StoreSubscription::from_receiver(rx)
            }
            fn subscribe_all(&self) -> StoreSubscription { self.subscribe(&[]) }
        }
        impl CommandLeaseBackend for StubLeaseBackend {
            fn backend(&self) -> &Arc<dyn StoreBackend> { &self.0 }
            fn caller_principal(&self) -> &str { "agent:w1" }
            fn is_read_only(&self) -> bool { false }
            fn acquire_command_lease<'a>(&'a self, _: &'a str, _: &'a str, _: i64) -> RefFut<'a, Result<CommandLeaseOutcome, String>> { Box::pin(async { Ok(CommandLeaseOutcome::Contended("n/a".into())) }) }
            fn renew_command_lease<'a>(&'a self, _: &'a str, _: &'a str, _: u64, _: i64) -> RefFut<'a, Result<CommandLeaseOutcome, String>> { Box::pin(async { Ok(CommandLeaseOutcome::Contended("n/a".into())) }) }
            fn release_command_lease<'a>(&'a self, _: &'a str, _: &'a str, _: u64, _: bool) -> RefFut<'a, Result<(), String>> { Box::pin(async { Ok(()) }) }
            fn commit_with_retry<'a>(&'a self, _: &'a [Precondition], _: &'a [CommitOp], _: &'a CommitMeta) -> RefFut<'a, Result<CommitResult, CommitError>> { Box::pin(async { Ok(CommitResult::default()) }) }
        }
        struct GoodHook;
        impl AfterCommitHandler for GoodHook {
            fn name(&self) -> &str { "good" }
            fn on_event<'a>(&'a self, _: &'a AfterCommitContext, _: &'a StoreEvent) -> RefFut<'a, Result<(), String>> { Box::pin(async { Ok(()) }) }
            fn on_tick<'a>(&'a self, _: &'a AfterCommitContext) -> RefFut<'a, Result<(), String>> { Box::pin(async { Ok(()) }) }
        }
        struct BadHook;
        impl AfterCommitHandler for BadHook {
            fn name(&self) -> &str { "bad" }
            fn on_event<'a>(&'a self, _: &'a AfterCommitContext, _: &'a StoreEvent) -> RefFut<'a, Result<(), String>> { Box::pin(async { Ok(()) }) }
            fn on_tick<'a>(&'a self, _: &'a AfterCommitContext) -> RefFut<'a, Result<(), String>> { Box::pin(async { Err("boom".into()) }) }
        }
        let reg = AfterCommitRegistry::new();
        assert!(reg.register(Arc::new(GoodHook)).is_ok());
        assert!(reg.register(Arc::new(GoodHook)).is_err());
        assert!(reg.register(Arc::new(BadHook)).is_ok());
        let ctx = AfterCommitContext { store_id: "s1".into(), backend: Arc::new(StubLeaseBackend(Arc::new(DummyBackend))), agent_principal: "agent:w1".into(), boot_id: "b1".into(), now_ms: 100 };
        assert_eq!(reg.dispatch_tick(&ctx).await, vec![("good".into(), Ok(())), ("bad".into(), Err("boom".into()))]);
    }
}
