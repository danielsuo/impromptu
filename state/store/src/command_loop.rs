//! L1 `agent_command` runtime executor ([`CommandExecutor`]), in-process
//! [`StoreCommandLeaseBackend`], [`TtlSweepAfterCommitHandler`], and
//! [`store_for_command_backend`] binding over canonical [`impromptu_core::state`]
//! (`state/events`) contracts.
//!
//! Remains `reqwest`-free, `async-trait`-free, and `impromptu_turn`-free so both
//! `imp agent` (over `HttpStoreBackend`) and embedded unit harnesses share the exact
//! same lease-fenced CAS + 2-phase `client_op_id` state machine with zero L2 imports.

pub use crate::command_approval::verify_one_way_approval;
use crate::{
    register_known_node_kinds, sha256_hex_json, ActorHandleKind, CommitError, CommitMeta,
    CommitOp, CommitResult, EdgeKind, EdgeSchema, FieldType, GraphSchemaRegistry, NodeKind,
    NodeQuery, NodeSchema, OpCompletion, OpReserveResult, OpStatusKind, Precondition, Store,
    StoreBackend, StoreEvent, LEASE_NODE_TAG, OMITTED_ACTOR,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::types::AgentId;
use impromptu_core::{lock_or_recover, RefFut};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub use impromptu_core::state::{
    command_lease_key, extract_candidate_command_id, format_agent_command_id,
    register_builtin_agent_command_handlers, validate_command_id, AfterCommitContext,
    AfterCommitHandler, AfterCommitRegistry, AgentCommandBody, AgentCommandError,
    AgentCommandNode, AgentCommandResult, AgentCommandSpec, AgentCommandStatus, AgentPingHandler,
    CommandContext, CommandHandler, CommandHandlerRegistry, CommandLeaseBackend, CommandLeaseInfo,
    CommandLeaseOutcome, DefaultCommandHandlerRegistry, OneWayApproval, AGENT_COMMAND_ID_PREFIX,
    AGENT_COMMAND_KIND, AGENT_COMMAND_LEASE_NAMESPACE, DEFAULT_COMMAND_LEASE_TTL_MS,
    DEFAULT_COMMAND_TIMEOUT_MS, DEFAULT_MAX_COMMAND_RESULT_BYTES, EDGE_COMMAND_ASSIGNED_TO,
    E_APPROVAL_REQUIRED, E_CANCELLED, E_EXECUTION_UNKNOWN, E_EXPIRED, E_HANDLER_FAILED,
    E_INVALID_COMMAND, E_LEASE_LOST, E_PAYLOAD_TOO_LARGE, E_TIMEOUT, E_UNKNOWN_OP,
    LOCK_NODE_KIND, MAX_COMMAND_ERROR_BYTES, MAX_COMMAND_SCAN_LIMIT, MAX_COMMAND_TIMEOUT_MS,
};

const MAX_TRANSITION_ATTEMPTS: u32 = 6;
pub(crate) const SYSTEM_MAINTENANCE_NODE_ID: &str = "system:maintenance";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MaintenanceModeWire {
    #[default]
    Live,
    Draining,
}

/// Wire-compatible mirror of `system:maintenance` (`specs/self-update-and-hot-reload.md` §6.3)
/// kept local so `impromptu_store` stays 100% `impromptu_turn`-free while failing closed on the
/// exact same malformed bodies.
#[derive(Debug, Deserialize)]
struct MaintenanceStateWire {
    #[serde(default)]
    mode: MaintenanceModeWire,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    target_slot: Option<String>,
    #[serde(default)]
    started_at_ms: Option<i64>,
    #[serde(default)]
    drain_timeout_secs: Option<u64>,
    #[serde(default)]
    unsafe_tool_grace_secs: Option<u64>,
    #[serde(default)]
    updated_at_ms: i64,
}

/// Returns `true` if `system:maintenance` is currently `draining` (fails closed on read or
/// parse error; returns `false` when the node is missing or deleted).
pub fn is_store_maintenance_draining(store: &Store) -> bool {
    let node = match store.node_get(SYSTEM_MAINTENANCE_NODE_ID) {
        Ok(Some(n)) if !n.deleted => n,
        Ok(_) => return false,
        Err(_) => return true,
    };
    match serde_json::from_value::<MaintenanceStateWire>(node.body) {
        Ok(st) => {
            let _ = (
                &st.run_id,
                &st.target_slot,
                st.started_at_ms,
                st.drain_timeout_secs,
                st.unsafe_tool_grace_secs,
                st.updated_at_ms,
            );
            matches!(st.mode, MaintenanceModeWire::Draining)
        }
        Err(_) => true,
    }
}

/// Registers the neutral `agent_command` node schema and canonical `assigned_to` edge schema on
/// `reg` (preserving any existing schemas).
pub fn register_agent_command_graph_schema(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_known_node_kinds([AGENT_COMMAND_KIND]);
    if reg.node_schema(AGENT_COMMAND_KIND).is_none() {
        let schema = NodeSchema::new(NodeKind::new(AGENT_COMMAND_KIND)?)
            .with_required_fields(["op", "door"])
            .with_field_type("op", FieldType::NonEmptyString)
            .with_field_type("door", FieldType::NonEmptyString)
            .with_allowed_status_tags(AgentCommandStatus::ALL_STATUS_TAGS.iter().copied())
            .with_require_status_tag(true);
        reg.register_node(schema)?;
    }
    if reg.edge_schema(EDGE_COMMAND_ASSIGNED_TO).is_none() {
        reg.register_edge(
            EdgeSchema::any(EdgeKind::new(EDGE_COMMAND_ASSIGNED_TO)?).with_to_actors([
                ActorHandleKind::Human,
                ActorHandleKind::Agent,
                ActorHandleKind::Role,
            ]),
        )?;
    }
    Ok(())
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

struct BoundCommandStore {
    id: u64,
    store: Store,
}

static NEXT_COMMAND_STORE_BINDING_ID: AtomicU64 = AtomicU64::new(1);

fn command_store_bindings() -> &'static Mutex<BTreeMap<usize, Vec<BoundCommandStore>>> {
    static BINDINGS: OnceLock<Mutex<BTreeMap<usize, Vec<BoundCommandStore>>>> = OnceLock::new();
    BINDINGS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub use impromptu_core::state::{
    bind_command_backend, resolve_command_backend, CommandBackendBindingGuard,
};

/// RAII guard associating an `Arc<dyn StoreBackend>` allocation with its configured [`Store`]
/// (preserving hooks, registered graph schemas, `ProtectedWrites`, and `default_caller`) while a
/// [`CommandLeaseBackend`] is alive.
pub struct CommandStoreBindingGuard {
    key: usize,
    id: u64,
    _backend_guard: Option<CommandBackendBindingGuard>,
}

impl Drop for CommandStoreBindingGuard {
    fn drop(&mut self) {
        let backend_guard = self._backend_guard.take();
        // Drop the removed `Store` and hooked backend outside the mutex so shutting down the last
        // hook runtime never blocks concurrent lookups or drops.
        let removed = {
            let mut guard = lock_or_recover(command_store_bindings());
            let mut removed = None;
            if let Some(entries) = guard.get_mut(&self.key) {
                if let Some(pos) = entries.iter().position(|entry| entry.id == self.id) {
                    removed = Some(entries.remove(pos));
                }
                if entries.is_empty() {
                    guard.remove(&self.key);
                }
            }
            removed
        };
        drop(backend_guard);
        drop(removed);
    }
}

/// Binds `store` for lookup via [`store_for_command_backend`] and [`resolve_command_backend`]
/// until the returned guard is dropped.
///
/// Multiple guards may bind the same underlying backend concurrently (for example, two
/// [`StoreCommandLeaseBackend`]s sharing one embedded `Store`); the binding remains active until
/// the last guard drops.
pub fn bind_command_store(store: &Store) -> CommandStoreBindingGuard {
    let backend_guard = bind_command_backend(store.backend(), store.as_hooked_backend());
    let key = Arc::as_ptr(store.backend()).addr();
    let id = NEXT_COMMAND_STORE_BINDING_ID.fetch_add(1, Ordering::Relaxed);
    let mut guard = lock_or_recover(command_store_bindings());
    guard.entry(key).or_default().push(BoundCommandStore {
        id,
        store: store.clone(),
    });
    CommandStoreBindingGuard { key, id, _backend_guard: Some(backend_guard) }
}

/// Resolves the configured [`Store`] for a [`CommandContext::store`] or
/// [`AfterCommitContext::store_backend`] handle without spawning a fresh hook runtime when a
/// [`CommandStoreBindingGuard`] is active, falling back to [`Store::from_backend`].
pub fn store_for_command_backend(backend: &Arc<dyn StoreBackend>) -> Store {
    let key = Arc::as_ptr(backend).addr();
    {
        let guard = lock_or_recover(command_store_bindings());
        if let Some(entries) = guard.get(&key) {
            if let Some(entry) = entries
                .iter()
                .rev()
                .find(|e| std::ptr::addr_eq(Arc::as_ptr(e.store.backend()), Arc::as_ptr(backend)))
            {
                return entry.store.clone();
            }
        }
    }
    Store::from_backend(Arc::clone(backend))
}

/// In-process [`CommandLeaseBackend`] operating directly against a [`Store`] via `NodeVersion`
/// CAS on `lease:cmd:<uuid>` nodes (used for unit tests and embedded single-process runs).
pub struct StoreCommandLeaseBackend {
    store: Store,
    caller_principal: String,
    _store_binding: CommandStoreBindingGuard,
}

impl StoreCommandLeaseBackend {
    pub fn new(store: Store, caller_principal: impl Into<String>) -> Self {
        let store_binding = bind_command_store(&store);
        Self {
            store,
            caller_principal: caller_principal.into(),
            _store_binding: store_binding,
        }
    }

    fn lease_node_id(cmd_key: &str) -> String {
        format!("lease:{AGENT_COMMAND_LEASE_NAMESPACE}:{cmd_key}")
    }
}

impl CommandLeaseBackend for StoreCommandLeaseBackend {
    fn backend(&self) -> &Arc<dyn StoreBackend> {
        self.store.backend()
    }

    fn caller_principal(&self) -> &str {
        &self.caller_principal
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn acquire_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        ttl_ms: i64,
    ) -> RefFut<'a, Result<CommandLeaseOutcome, String>> {
        Box::pin(async move {
            let id = Self::lease_node_id(cmd_key);
            let now_ms = self.store.backend().now_ms();
            let ttl = ttl_ms.clamp(5_000, 300_000);
            let expires_at_ms = now_ms.saturating_add(ttl);
            let existing = self.store.node_get(&id)?;
            let (expected, op, record) = match existing.filter(|n| !n.deleted) {
                None => {
                    let rec = CommandLeaseInfo {
                        holder_principal: self.caller_principal.clone(),
                        holder_boot_id: boot_id.to_string(),
                        fencing_token: 1,
                        acquired_at_ms: now_ms,
                        expires_at_ms,
                        ttl_ms: ttl,
                        completed_at_ms: None,
                    };
                    let body = serde_json::to_value(&rec).map_err(|e| e.to_string())?;
                    (
                        0,
                        CommitOp::PutNode {
                            id: Some(id.clone()),
                            tags: vec![LEASE_NODE_TAG.to_string()],
                            owner: OMITTED_ACTOR.to_string(),
                            body,
                        },
                        rec,
                    )
                }
                Some(node) => {
                    if node.has_tag("status:completed") {
                        return Ok(CommandLeaseOutcome::Contended(
                            "lease is already completed".into(),
                        ));
                    }
                    let prev: CommandLeaseInfo = serde_json::from_value(node.body.clone())
                        .map_err(|e| format!("invalid lease record on '{id}': {e}"))?;
                    let same_holder = prev.holder_principal == self.caller_principal
                        && prev.holder_boot_id == boot_id;
                    if !same_holder && now_ms < prev.expires_at_ms {
                        return Ok(CommandLeaseOutcome::Contended(
                            "lease is currently held".into(),
                        ));
                    }
                    let next_token = prev
                        .fencing_token
                        .checked_add(1)
                        .ok_or_else(|| "fencing_token overflow".to_string())?;
                    let rec = CommandLeaseInfo {
                        holder_principal: self.caller_principal.clone(),
                        holder_boot_id: boot_id.to_string(),
                        fencing_token: next_token,
                        acquired_at_ms: now_ms,
                        expires_at_ms,
                        ttl_ms: ttl,
                        completed_at_ms: None,
                    };
                    let patch = serde_json::to_value(&rec).map_err(|e| e.to_string())?;
                    (
                        node.version,
                        CommitOp::PatchNode {
                            id: id.clone(),
                            patch,
                            actor: OMITTED_ACTOR.to_string(),
                        },
                        rec,
                    )
                }
            };
            match self.store.backend().commit_with_meta(
                &self.caller_principal,
                &[Precondition::NodeVersion { id, expected }],
                &[op],
                &CommitMeta::default(),
            ) {
                Ok(_) => Ok(CommandLeaseOutcome::Acquired(record)),
                Err(CommitError::PreconditionFailed(msg)) => Ok(CommandLeaseOutcome::Contended(msg)),
                Err(err) => Err(err.to_string()),
            }
        })
    }

    fn renew_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        fencing_token: u64,
        ttl_ms: i64,
    ) -> RefFut<'a, Result<CommandLeaseOutcome, String>> {
        Box::pin(async move {
            let id = Self::lease_node_id(cmd_key);
            let Some(node) = self.store.node_get(&id)?.filter(|n| !n.deleted) else {
                return Ok(CommandLeaseOutcome::Contended("lease not found".into()));
            };
            if node.has_tag("status:completed") {
                return Ok(CommandLeaseOutcome::Contended(
                    "lease already completed".into(),
                ));
            }
            let mut rec: CommandLeaseInfo = serde_json::from_value(node.body.clone())
                .map_err(|e| format!("invalid lease record on '{id}': {e}"))?;
            if rec.holder_principal != self.caller_principal
                || rec.holder_boot_id != boot_id
                || rec.fencing_token != fencing_token
            {
                return Ok(CommandLeaseOutcome::Contended("lease fence mismatch".into()));
            }
            let now_ms = self.store.backend().now_ms();
            if now_ms >= rec.expires_at_ms {
                return Ok(CommandLeaseOutcome::Contended("lease expired".into()));
            }
            let ttl = ttl_ms.clamp(5_000, 300_000);
            rec.ttl_ms = ttl;
            rec.expires_at_ms = now_ms.saturating_add(ttl);
            let patch = serde_json::to_value(&rec).map_err(|e| e.to_string())?;
            match self.store.backend().commit_with_meta(
                &self.caller_principal,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: node.version,
                }],
                &[CommitOp::PatchNode {
                    id,
                    patch,
                    actor: OMITTED_ACTOR.to_string(),
                }],
                &CommitMeta::default(),
            ) {
                Ok(_) => Ok(CommandLeaseOutcome::Acquired(rec)),
                Err(CommitError::PreconditionFailed(msg)) => Ok(CommandLeaseOutcome::Contended(msg)),
                Err(err) => Err(err.to_string()),
            }
        })
    }

    fn release_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        fencing_token: u64,
        complete: bool,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            let id = Self::lease_node_id(cmd_key);
            let Some(node) = self.store.node_get(&id)?.filter(|n| !n.deleted) else {
                return Ok(());
            };
            let mut rec: CommandLeaseInfo = serde_json::from_value(node.body.clone())
                .map_err(|e| format!("invalid lease record on '{id}': {e}"))?;
            if rec.holder_principal != self.caller_principal
                || rec.holder_boot_id != boot_id
                || rec.fencing_token != fencing_token
            {
                return Ok(());
            }
            let now_ms = self.store.backend().now_ms();
            rec.expires_at_ms = 0;
            let mut ops = vec![CommitOp::PatchNode {
                id: id.clone(),
                patch: json!({
                    "expires_at_ms": 0,
                    "completed_at_ms": complete.then_some(now_ms),
                }),
                actor: OMITTED_ACTOR.to_string(),
            }];
            if complete {
                ops.push(CommitOp::AddTags {
                    id: id.clone(),
                    tags: vec!["status:completed".to_string()],
                    actor: OMITTED_ACTOR.to_string(),
                });
            }
            let _ = self.store.backend().commit_with_meta(
                &self.caller_principal,
                &[Precondition::NodeVersion {
                    id,
                    expected: node.version,
                }],
                &ops,
                &CommitMeta::default(),
            );
            Ok(())
        })
    }

    fn commit_with_retry<'a>(
        &'a self,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        meta: &'a CommitMeta,
    ) -> RefFut<'a, Result<CommitResult, CommitError>> {
        Box::pin(async move {
            self.store
                .backend()
                .commit_with_meta(&self.caller_principal, preconditions, ops, meta)
        })
    }
}

/// Configuration for [`CommandExecutor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandExecutorConfig {
    pub store_id: String,
    pub agent_name: String,
    pub agent_principal: String,
    pub role: Option<String>,
    pub boot_id: String,
    pub lease_ttl_ms: i64,
    pub max_command_timeout: Duration,
    pub max_result_bytes: usize,
}

impl CommandExecutorConfig {
    pub fn new(
        store_id: impl Into<String>,
        agent_name: impl Into<String>,
        agent_principal: impl Into<String>,
        role: Option<String>,
        boot_id: impl Into<String>,
    ) -> Self {
        Self {
            store_id: store_id.into(),
            agent_name: agent_name.into(),
            agent_principal: agent_principal.into(),
            role,
            boot_id: boot_id.into(),
            lease_ttl_ms: DEFAULT_COMMAND_LEASE_TTL_MS,
            max_command_timeout: Duration::from_millis(MAX_COMMAND_TIMEOUT_MS),
            max_result_bytes: DEFAULT_MAX_COMMAND_RESULT_BYTES,
        }
    }
}

/// Outcome of processing a candidate `cmd:<uuid>` node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandProcessOutcome {
    Executed {
        command_id: String,
        op: String,
        fencing_token: u64,
        deduped: bool,
    },
    Failed {
        command_id: String,
        code: String,
        fencing_token: u64,
    },
    Expired {
        command_id: String,
        fencing_token: u64,
    },
    Contended {
        command_id: String,
    },
    Skipped {
        command_id: String,
        reason: &'static str,
    },
}

fn bounded_client_op_id(prefix: &str, key: &str, fence: u64) -> String {
    let raw = format!("{prefix}:{key}:{fence}");
    if raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return raw;
    }
    let digest = hex::encode(Sha256::digest(raw.as_bytes()));
    format!("{prefix}_{}", &digest[..32])
}

struct TerminalTransition<'a> {
    cmd_id: &'a str,
    lease_key: &'a str,
    fence: u64,
    expected_version: u64,
    from: AgentCommandStatus,
    to: AgentCommandStatus,
    result: Option<&'a Value>,
    error: Option<&'a AgentCommandError>,
    finished_at_ms: i64,
}

/// Lease-fenced, CAS-guarded, 2-phase `client_op_id`-deduplicated `agent_command` executor.
pub struct CommandExecutor {
    config: CommandExecutorConfig,
    backend: Arc<dyn CommandLeaseBackend>,
    registry: Arc<dyn CommandHandlerRegistry>,
}

impl CommandExecutor {
    pub fn new(
        config: CommandExecutorConfig,
        backend: Arc<dyn CommandLeaseBackend>,
        registry: Arc<dyn CommandHandlerRegistry>,
    ) -> Self {
        Self {
            config,
            backend,
            registry,
        }
    }

    pub fn config(&self) -> &CommandExecutorConfig {
        &self.config
    }

    fn read_store(&self) -> Store {
        Store::from_backend_unhooked(Arc::clone(self.backend.backend()))
    }

    /// Lists up to [`MAX_COMMAND_SCAN_LIMIT`] active `status:queued` `agent_command` node IDs.
    pub fn list_queued_command_ids(&self) -> Result<Vec<String>, String> {
        if self.backend.is_read_only() {
            return Ok(Vec::new());
        }
        let nodes = self.read_store().node_query(NodeQuery {
            tags: vec![
                AGENT_COMMAND_KIND.to_string(),
                AgentCommandStatus::Queued.status_tag().to_string(),
            ],
            limit: Some(MAX_COMMAND_SCAN_LIMIT),
            ..Default::default()
        })?;
        Ok(nodes.into_iter().map(|n| n.id).collect())
    }

    /// Scans up to [`MAX_COMMAND_SCAN_LIMIT`] active `status:queued` `agent_command` nodes
    /// addressed to this agent (or its role) and executes them sequentially.
    pub async fn catch_up_queued(
        &self,
        shutdown: &CancellationToken,
    ) -> Result<Vec<CommandProcessOutcome>, String> {
        if is_store_maintenance_draining(&self.read_store()) {
            return Ok(Vec::new());
        }
        let ids = self.list_queued_command_ids()?;
        let mut outcomes = Vec::new();
        for id in ids {
            if shutdown.is_cancelled() {
                break;
            }
            outcomes.push(self.process_command(&id, shutdown).await?);
        }
        Ok(outcomes)
    }

    /// Processes a single `cmd:<uuid>` node end-to-end with lease fencing, CAS state
    /// transitions, TTL & `one_way` gates, 2-phase `op_dedupe`, and bounded result/timeout.
    pub async fn process_command(
        &self,
        raw_cmd_id: &str,
        shutdown: &CancellationToken,
    ) -> Result<CommandProcessOutcome, String> {
        let Ok(cmd_id) = validate_command_id(raw_cmd_id) else {
            return Ok(CommandProcessOutcome::Skipped {
                command_id: raw_cmd_id.to_string(),
                reason: "invalid_command_id",
            });
        };
        if self.backend.is_read_only() {
            return Ok(CommandProcessOutcome::Skipped {
                command_id: cmd_id,
                reason: "read_only_store",
            });
        }
        let store = self.read_store();
        if is_store_maintenance_draining(&store) {
            return Ok(CommandProcessOutcome::Skipped {
                command_id: cmd_id,
                reason: "maintenance_draining",
            });
        }
        let Some(node) = store.node_get(&cmd_id)?.filter(|n| !n.deleted) else {
            return Ok(CommandProcessOutcome::Skipped {
                command_id: cmd_id,
                reason: "missing_or_deleted",
            });
        };
        if !node.has_tag(AGENT_COMMAND_KIND) {
            return Ok(CommandProcessOutcome::Skipped {
                command_id: cmd_id,
                reason: "not_agent_command",
            });
        }
        let edges = store.edge_list_kind(Some(&cmd_id), None, Some(EDGE_COMMAND_ASSIGNED_TO))?;
        let status = match AgentCommandStatus::from_tags(&node.tags) {
            Ok(s) => s,
            Err(_) => {
                return Ok(CommandProcessOutcome::Skipped {
                    command_id: cmd_id,
                    reason: "invalid_status_tag",
                });
            }
        };
        if status != AgentCommandStatus::Queued {
            return Ok(CommandProcessOutcome::Skipped {
                command_id: cmd_id,
                reason: "not_queued",
            });
        }

        // Check addressing before competing on the lease.
        let mut edge_targets = Vec::new();
        for edge in &edges {
            let t = normalize_assigned_target(&edge.dst);
            if !t.is_empty() && !edge_targets.contains(&t) {
                edge_targets.push(t);
            }
        }
        let role_handle = self
            .config
            .role
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(|r| format!("role:{r}"));
        let addressed_to_us = edge_targets.iter().any(|t| {
            t == &self.config.agent_principal
                || role_handle.as_deref().is_some_and(|rh| t == rh)
        });
        if !addressed_to_us {
            return Ok(CommandProcessOutcome::Skipped {
                command_id: cmd_id,
                reason: "not_addressed_to_agent",
            });
        }

        // Acquire fenced lease `lease:cmd:<uuid>`.
        let lease_key = command_lease_key(&cmd_id)?;
        let lease = match self
            .backend
            .acquire_command_lease(&lease_key, &self.config.boot_id, self.config.lease_ttl_ms)
            .await?
        {
            CommandLeaseOutcome::Acquired(info) => info,
            CommandLeaseOutcome::Contended(_) => {
                return Ok(CommandProcessOutcome::Contended { command_id: cmd_id });
            }
        };
        let fence = lease.fencing_token;
        let server_now_ms = lease.acquired_at_ms;

        // Parse full command body AFTER checking status/addressing; if malformed, fail closed
        // under the acquired lease so it doesn't spin forever.
        let parsed = AgentCommandNode::from_node_and_edges(&node, &edges);

        // CAS transition: status:queued -> status:claimed.
        let claimed_ver = match self
            .cas_transition(
                &cmd_id,
                node.version,
                AgentCommandStatus::Queued,
                AgentCommandStatus::Claimed,
                json!({
                    "claimed_by": self.config.agent_principal,
                    "fencing_token": fence,
                }),
                &bounded_client_op_id("cmdclaim", &cmd_id, fence),
            )
            .await
        {
            Ok(v) => v,
            Err(CommitError::PreconditionFailed(_)) => {
                let _ = self
                    .backend
                    .release_command_lease(&lease_key, &self.config.boot_id, fence, false)
                    .await;
                return Ok(CommandProcessOutcome::Contended { command_id: cmd_id });
            }
            Err(err) => {
                let _ = self
                    .backend
                    .release_command_lease(&lease_key, &self.config.boot_id, fence, false)
                    .await;
                return Err(format!("claim commit failed on '{cmd_id}': {err}"));
            }
        };

        let cmd = match parsed {
            Ok(c) => c,
            Err(msg) => {
                let err = AgentCommandError::new(E_INVALID_COMMAND, msg).bounded();
                self.finish_terminal(TerminalTransition {
                    cmd_id: &cmd_id,
                    lease_key: &lease_key,
                    fence,
                    expected_version: claimed_ver,
                    from: AgentCommandStatus::Claimed,
                    to: AgentCommandStatus::Failed,
                    result: None,
                    error: Some(&err),
                    finished_at_ms: server_now_ms,
                })
                .await?;
                return Ok(CommandProcessOutcome::Failed {
                    command_id: cmd_id,
                    code: E_INVALID_COMMAND.into(),
                    fencing_token: fence,
                });
            }
        };

        // 1. Fail-closed TTL check BEFORE one_way or handler execution.
        if cmd.expires_at_ms.is_some_and(|exp| server_now_ms >= exp) {
            let err = AgentCommandError::new(
                E_EXPIRED,
                format!(
                    "command '{}' expired (expires_at_ms={:?} <= now_ms={server_now_ms})",
                    cmd.id, cmd.expires_at_ms
                ),
            )
            .bounded();
            self.finish_terminal(TerminalTransition {
                cmd_id: &cmd_id,
                lease_key: &lease_key,
                fence,
                expected_version: claimed_ver,
                from: AgentCommandStatus::Claimed,
                to: AgentCommandStatus::Expired,
                result: None,
                error: Some(&err),
                finished_at_ms: server_now_ms,
            })
            .await?;
            return Ok(CommandProcessOutcome::Expired {
                command_id: cmd_id,
                fencing_token: fence,
            });
        }

        // 2. Fail-closed handler lookup.
        let Some(handler) = self.registry.resolve(&cmd.op) else {
            let err = AgentCommandError::new(
                E_UNKNOWN_OP,
                format!("unknown agent_command op '{}'", cmd.op),
            )
            .bounded();
            self.finish_terminal(TerminalTransition {
                cmd_id: &cmd_id,
                lease_key: &lease_key,
                fence,
                expected_version: claimed_ver,
                from: AgentCommandStatus::Claimed,
                to: AgentCommandStatus::Failed,
                result: None,
                error: Some(&err),
                finished_at_ms: server_now_ms,
            })
            .await?;
            return Ok(CommandProcessOutcome::Failed {
                command_id: cmd_id,
                code: E_UNKNOWN_OP.into(),
                fencing_token: fence,
            });
        };

        // 3. Fail-closed one_way approval verification.
        let effective_door = max_door(cmd.door, handler.min_door());
        if effective_door == DoorClass::OneWay {
            if let Err(err) = verify_one_way_approval(&store, &cmd, server_now_ms) {
                let bounded = err.bounded();
                self.finish_terminal(TerminalTransition {
                    cmd_id: &cmd_id,
                    lease_key: &lease_key,
                    fence,
                    expected_version: claimed_ver,
                    from: AgentCommandStatus::Claimed,
                    to: AgentCommandStatus::Failed,
                    result: None,
                    error: Some(&bounded),
                    finished_at_ms: server_now_ms,
                })
                .await?;
                return Ok(CommandProcessOutcome::Failed {
                    command_id: cmd_id,
                    code: E_APPROVAL_REQUIRED.into(),
                    fencing_token: fence,
                });
            }
        }

        // 4. 2-phase `client_op_id` dedupe check (`reserve_op` -> execute -> `complete_op`).
        let dedupe_op_id = if let Some(ref cid) = cmd.client_op_id {
            Some(bounded_client_op_id("cmdexec", cid, 0))
        } else if effective_door == DoorClass::OneWay {
            Some(bounded_client_op_id("cmdexec", &cmd.id, fence))
        } else {
            None
        };

        if let Some(ref op_id) = dedupe_op_id {
            let req_hash = sha256_hex_json(&json!({
                "op": cmd.op,
                "door": effective_door.as_str(),
                "params": cmd.params,
                "client_op_id": cmd.client_op_id,
            }));
            match self.reserve_op_with_retry(op_id, &req_hash).await {
                Ok(OpReserveResult::Reserved) => {}
                Ok(OpReserveResult::Existing { record }) => match record.status {
                    OpStatusKind::Committed => {
                        let cached = record.outcome.unwrap_or_else(|| json!({}));
                        self.finish_terminal(TerminalTransition {
                            cmd_id: &cmd_id,
                            lease_key: &lease_key,
                            fence,
                            expected_version: claimed_ver,
                            from: AgentCommandStatus::Claimed,
                            to: AgentCommandStatus::Succeeded,
                            result: Some(&cached),
                            error: None,
                            finished_at_ms: server_now_ms,
                        })
                        .await?;
                        return Ok(CommandProcessOutcome::Executed {
                            command_id: cmd_id,
                            op: cmd.op,
                            fencing_token: fence,
                            deduped: true,
                        });
                    }
                    OpStatusKind::Rejected => {
                        let err = AgentCommandError::new(
                            E_HANDLER_FAILED,
                            record
                                .error
                                .unwrap_or_else(|| "deduped command failed".to_string()),
                        )
                        .with_details(record.outcome.unwrap_or(Value::Null))
                        .bounded();
                        self.finish_terminal(TerminalTransition {
                            cmd_id: &cmd_id,
                            lease_key: &lease_key,
                            fence,
                            expected_version: claimed_ver,
                            from: AgentCommandStatus::Claimed,
                            to: AgentCommandStatus::Failed,
                            result: None,
                            error: Some(&err),
                            finished_at_ms: server_now_ms,
                        })
                        .await?;
                        return Ok(CommandProcessOutcome::Failed {
                            command_id: cmd_id,
                            code: err.code,
                            fencing_token: fence,
                        });
                    }
                    OpStatusKind::Pending => {
                        let _ = self
                            .backend
                            .release_command_lease(&lease_key, &self.config.boot_id, fence, false)
                            .await;
                        return Ok(CommandProcessOutcome::Contended { command_id: cmd_id });
                    }
                    OpStatusKind::Unknown => {
                        let err = AgentCommandError::new(
                            E_EXECUTION_UNKNOWN,
                            "prior execution lease expired without completion; refusing to double-execute",
                        )
                        .bounded();
                        self.finish_terminal(TerminalTransition {
                            cmd_id: &cmd_id,
                            lease_key: &lease_key,
                            fence,
                            expected_version: claimed_ver,
                            from: AgentCommandStatus::Claimed,
                            to: AgentCommandStatus::Failed,
                            result: None,
                            error: Some(&err),
                            finished_at_ms: server_now_ms,
                        })
                        .await?;
                        return Ok(CommandProcessOutcome::Failed {
                            command_id: cmd_id,
                            code: E_EXECUTION_UNKNOWN.into(),
                            fencing_token: fence,
                        });
                    }
                },
                Err(err) => {
                    let cmd_err = AgentCommandError::new(E_INVALID_COMMAND, err.to_string()).bounded();
                    self.finish_terminal(TerminalTransition {
                        cmd_id: &cmd_id,
                        lease_key: &lease_key,
                        fence,
                        expected_version: claimed_ver,
                        from: AgentCommandStatus::Claimed,
                        to: AgentCommandStatus::Failed,
                        result: None,
                        error: Some(&cmd_err),
                        finished_at_ms: server_now_ms,
                    })
                    .await?;
                    return Ok(CommandProcessOutcome::Failed {
                        command_id: cmd_id,
                        code: E_INVALID_COMMAND.into(),
                        fencing_token: fence,
                    });
                }
            }
        }

        // 5. CAS transition: status:claimed -> status:running.
        let running_ver = match self
            .cas_transition(
                &cmd_id,
                claimed_ver,
                AgentCommandStatus::Claimed,
                AgentCommandStatus::Running,
                json!({ "started_at_ms": server_now_ms }),
                &bounded_client_op_id("cmdrun", &cmd_id, fence),
            )
            .await
        {
            Ok(v) => v,
            Err(CommitError::PreconditionFailed(_)) => {
                if let Some(ref op_id) = dedupe_op_id {
                    self.fail_op_unknown_best_effort(op_id).await;
                }
                let _ = self
                    .backend
                    .release_command_lease(&lease_key, &self.config.boot_id, fence, false)
                    .await;
                return Ok(CommandProcessOutcome::Contended { command_id: cmd_id });
            }
            Err(err) => {
                if let Some(ref op_id) = dedupe_op_id {
                    self.fail_op_unknown_best_effort(op_id).await;
                }
                let _ = self
                    .backend
                    .release_command_lease(&lease_key, &self.config.boot_id, fence, false)
                    .await;
                return Err(format!("running transition failed on '{cmd_id}': {err}"));
            }
        };

        // 6. Execute handler with background lease + op_dedupe renewal and bounded timeout.
        let exec_cancel = shutdown.child_token();
        let renew_cancel = exec_cancel.child_token();
        let lease_lost = Arc::new(AtomicBool::new(false));
        let renew_lease_lost = Arc::clone(&lease_lost);
        let renew_exec_cancel = exec_cancel.clone();
        let renew_backend = Arc::clone(&self.backend);
        let renew_key = lease_key.clone();
        let renew_boot = self.config.boot_id.clone();
        let renew_ttl = self.config.lease_ttl_ms;
        let renew_op = dedupe_op_id.clone();
        let renew_caller = self.config.agent_principal.clone();
        let renew_period = Duration::from_millis((renew_ttl as u64 / 3).max(500));
        let renew_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(renew_period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                tokio::select! {
                    biased;
                    () = renew_cancel.cancelled() => break,
                    _ = interval.tick() => {
                        match renew_backend.renew_command_lease(&renew_key, &renew_boot, fence, renew_ttl).await {
                            Ok(CommandLeaseOutcome::Acquired(_)) => {}
                            Ok(CommandLeaseOutcome::Contended(_)) => {
                                renew_lease_lost.store(true, Ordering::Release);
                                renew_exec_cancel.cancel();
                                break;
                            }
                            Err(_) => {}
                        }
                        if let Some(ref op_id) = renew_op {
                            let backend = Arc::clone(renew_backend.backend());
                            let c = renew_caller.clone();
                            let oid = op_id.clone();
                            let b = renew_boot.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                backend.renew_op(&c, &oid, &b)
                            })
                            .await;
                        }
                    }
                }
            }
        });

        let timeout = cmd
            .timeout_ms
            .map(|ms| Duration::from_millis(ms.max(1)))
            .unwrap_or_else(|| handler.timeout())
            .min(self.config.max_command_timeout);
        let ctx = CommandContext {
            store_id: self.config.store_id.clone(),
            store: Arc::clone(self.backend.backend()),
            agent_id: AgentId::new(&self.config.agent_name).ok(),
            agent_name: self.config.agent_name.clone(),
            agent_principal: self.config.agent_principal.clone(),
            role: self.config.role.clone(),
            boot_id: self.config.boot_id.clone(),
            command_id: cmd_id.clone(),
            op: cmd.op.clone(),
            door: effective_door,
            fencing_token: fence,
            client_op_id: cmd.client_op_id.clone(),
            cancellation: exec_cancel.clone(),
            now_ms: server_now_ms,
        };

        let mut exec_res = tokio::select! {
            biased;
            () = exec_cancel.cancelled() => {
                if lease_lost.load(Ordering::Acquire) {
                    Err(AgentCommandError::new(
                        E_LEASE_LOST,
                        format!("command '{}' lost fenced lease during execution", cmd.id),
                    ).with_retryable(true))
                } else {
                    Err(AgentCommandError::new(
                        E_CANCELLED,
                        "command execution cancelled",
                    ))
                }
            }
            timed = tokio::time::timeout(timeout, handler.execute(&ctx, cmd.params.clone())) => {
                match timed {
                    Ok(res) => res,
                    Err(_) => Err(AgentCommandError::new(
                        E_TIMEOUT,
                        format!("command '{}' timed out after {}ms", cmd.id, timeout.as_millis()),
                    ).with_retryable(true)),
                }
            }
        };
        exec_cancel.cancel();
        let _ = renew_task.await;
        if lease_lost.load(Ordering::Acquire) {
            exec_res = Err(AgentCommandError::new(
                E_LEASE_LOST,
                format!("command '{}' lost fenced lease during execution", cmd.id),
            )
            .with_retryable(true));
        }

        let bounded_res = match exec_res {
            Ok(val) => {
                let bytes = serde_json::to_vec(&val).map_or(usize::MAX, |v| v.len());
                if bytes > self.config.max_result_bytes {
                    Err(AgentCommandError::new(
                        E_PAYLOAD_TOO_LARGE,
                        format!(
                            "command '{}' result ({bytes} bytes) exceeds limit ({} bytes)",
                            cmd.id, self.config.max_result_bytes
                        ),
                    ))
                } else {
                    Ok(val)
                }
            }
            Err(err) => Err(err.bounded()),
        };

        let finished_ms = self.backend.backend().now_ms();
        match bounded_res {
            Ok(val) => {
                if let Some(ref op_id) = dedupe_op_id {
                    if let Err(err) = self
                        .complete_op_with_retry(
                            op_id,
                            OpCompletion::Committed {
                                seq: None,
                                outcome: val.clone(),
                            },
                        )
                        .await
                    {
                        eprintln!(
                            "[agent_command] complete_op(Committed) failed on '{}': {err}",
                            cmd_id
                        );
                    }
                }
                self.finish_terminal(TerminalTransition {
                    cmd_id: &cmd_id,
                    lease_key: &lease_key,
                    fence,
                    expected_version: running_ver,
                    from: AgentCommandStatus::Running,
                    to: AgentCommandStatus::Succeeded,
                    result: Some(&val),
                    error: None,
                    finished_at_ms: finished_ms,
                })
                .await?;
                Ok(CommandProcessOutcome::Executed {
                    command_id: cmd_id,
                    op: cmd.op,
                    fencing_token: fence,
                    deduped: false,
                })
            }
            Err(err) => {
                let bounded_err = err.bounded();
                let indeterminate = matches!(
                    bounded_err.code.as_str(),
                    E_TIMEOUT | E_CANCELLED | E_LEASE_LOST
                );
                if let Some(ref op_id) = dedupe_op_id {
                    if indeterminate {
                        self.fail_op_unknown_best_effort(op_id).await;
                    } else if let Err(op_err) = self
                        .complete_op_with_retry(
                            op_id,
                            OpCompletion::Rejected {
                                error: bounded_err.message.clone(),
                                outcome: bounded_err.details.as_deref().cloned(),
                            },
                        )
                        .await
                    {
                        eprintln!(
                            "[agent_command] complete_op(Rejected) failed on '{}': {op_err}",
                            cmd_id
                        );
                    }
                }
                if bounded_err.code == E_LEASE_LOST {
                    if let Err(fin_err) = self
                        .finish_terminal(TerminalTransition {
                            cmd_id: &cmd_id,
                            lease_key: &lease_key,
                            fence,
                            expected_version: running_ver,
                            from: AgentCommandStatus::Running,
                            to: AgentCommandStatus::Failed,
                            result: None,
                            error: Some(&bounded_err),
                            finished_at_ms: finished_ms,
                        })
                        .await
                    {
                        let _ = self
                            .backend
                            .release_command_lease(&lease_key, &self.config.boot_id, fence, false)
                            .await;
                        eprintln!(
                            "[agent_command] finish_terminal after E_LEASE_LOST skipped on '{}': {fin_err}",
                            cmd_id
                        );
                    }
                    return Ok(CommandProcessOutcome::Failed {
                        command_id: cmd_id,
                        code: bounded_err.code,
                        fencing_token: fence,
                    });
                }
                self.finish_terminal(TerminalTransition {
                    cmd_id: &cmd_id,
                    lease_key: &lease_key,
                    fence,
                    expected_version: running_ver,
                    from: AgentCommandStatus::Running,
                    to: AgentCommandStatus::Failed,
                    result: None,
                    error: Some(&bounded_err),
                    finished_at_ms: finished_ms,
                })
                .await?;
                Ok(CommandProcessOutcome::Failed {
                    command_id: cmd_id,
                    code: bounded_err.code,
                    fencing_token: fence,
                })
            }
        }
    }

    /// Commits one status transition, guarded by the command's own version.
    ///
    /// Commit hooks add the nodes they read (such as the agent's own node) to the preconditions,
    /// so an unrelated write can fail the commit. Retries while the command itself is unchanged.
    async fn cas_transition(
        &self,
        cmd_id: &str,
        expected_version: u64,
        from: AgentCommandStatus,
        to: AgentCommandStatus,
        patch: Value,
        client_op_id: &str,
    ) -> Result<u64, CommitError> {
        let actor = self.config.agent_principal.clone();
        let pre = [Precondition::NodeVersion {
            id: cmd_id.to_string(),
            expected: expected_version,
        }];
        let ops = [
            CommitOp::RemoveTags {
                id: cmd_id.to_string(),
                tags: vec![from.status_tag().to_string()],
                actor: actor.clone(),
            },
            CommitOp::AddTags {
                id: cmd_id.to_string(),
                tags: vec![to.status_tag().to_string()],
                actor: actor.clone(),
            },
            CommitOp::PatchNode {
                id: cmd_id.to_string(),
                patch,
                actor,
            },
        ];
        let meta = CommitMeta::with_client_op_id(client_op_id);
        let mut delay = Duration::from_millis(20);
        let mut attempt = 1;
        let res = loop {
            match self.backend.commit_with_retry(&pre, &ops, &meta).await {
                Err(CommitError::PreconditionFailed(_))
                    if attempt < MAX_TRANSITION_ATTEMPTS
                        && self.command_version(cmd_id).await == Some(expected_version) =>
                {
                    attempt += 1;
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
                res => break res?,
            }
        };
        let next_ver = res
            .nodes
            .iter()
            .filter(|n| n.id == cmd_id)
            .map(|n| n.version)
            .max()
            .unwrap_or(expected_version + 1);
        Ok(next_ver)
    }

    async fn command_version(&self, cmd_id: &str) -> Option<u64> {
        let store = self.read_store();
        let id = cmd_id.to_string();
        let node = tokio::task::spawn_blocking(move || store.node_get(&id)).await.ok()?.ok()??;
        (!node.deleted).then_some(node.version)
    }

    async fn finish_terminal(&self, req: TerminalTransition<'_>) -> Result<(), String> {
        let mut patch = serde_json::Map::new();
        patch.insert("finished_at_ms".into(), json!(req.finished_at_ms));
        if let Some(res_val) = req.result {
            patch.insert("result".into(), res_val.clone());
        }
        if let Some(err_val) = req.error {
            patch.insert(
                "error".into(),
                serde_json::to_value(err_val).map_err(|e| e.to_string())?,
            );
        }
        let op_id = bounded_client_op_id("cmdterm", req.cmd_id, req.fence);
        match self
            .cas_transition(
                req.cmd_id,
                req.expected_version,
                req.from,
                req.to,
                Value::Object(patch),
                &op_id,
            )
            .await
        {
            Ok(_) | Err(CommitError::PreconditionFailed(_)) => {}
            Err(err) => return Err(format!("terminal commit failed on '{}': {err}", req.cmd_id)),
        }
        let _ = self
            .backend
            .release_command_lease(req.lease_key, &self.config.boot_id, req.fence, true)
            .await;
        Ok(())
    }

    async fn reserve_op_with_retry(
        &self,
        op_id: &str,
        req_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        let mut delay = Duration::from_millis(50);
        for attempt in 0..12 {
            let backend = Arc::clone(self.backend.backend());
            let caller = self.config.agent_principal.clone();
            let oid = op_id.to_string();
            let boot = self.config.boot_id.clone();
            let hash = req_hash.to_string();
            let res = tokio::task::spawn_blocking(move || {
                backend.reserve_op(&caller, &oid, &boot, &hash)
            })
            .await
            .map_err(|e| CommitError::Backend(format!("reserve_op panicked: {e}")))?;
            match res {
                Ok(ok) => return Ok(ok),
                Err(CommitError::Backend(ref msg))
                    if attempt < 11
                        && (msg.contains("E_UNAVAILABLE")
                            || msg.contains("store_http transport error")) =>
                {
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2).min(Duration::from_millis(500));
                }
                Err(err) => return Err(err),
            }
        }
        Err(CommitError::Backend("reserve_op remained unavailable".into()))
    }

    async fn complete_op_with_retry(
        &self,
        op_id: &str,
        completion: OpCompletion,
    ) -> Result<(), String> {
        let mut delay = Duration::from_millis(50);
        for attempt in 0..12 {
            let backend = Arc::clone(self.backend.backend());
            let caller = self.config.agent_principal.clone();
            let oid = op_id.to_string();
            let boot = self.config.boot_id.clone();
            let comp = completion.clone();
            let res = tokio::task::spawn_blocking(move || {
                backend.complete_op(&caller, &oid, &boot, comp)
            })
            .await
            .map_err(|e| format!("complete_op panicked: {e}"))?;
            match res {
                Ok(_) => return Ok(()),
                Err(CommitError::Backend(ref msg))
                    if attempt < 11
                        && (msg.contains("E_UNAVAILABLE")
                            || msg.contains("store_http transport error")) =>
                {
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2).min(Duration::from_millis(500));
                }
                Err(err) => return Err(format!("complete_op failed: {err}")),
            }
        }
        Err("complete_op remained unavailable".into())
    }

    async fn fail_op_unknown_best_effort(&self, op_id: &str) {
        let mut delay = Duration::from_millis(50);
        for attempt in 0..6 {
            let backend = Arc::clone(self.backend.backend());
            let caller = self.config.agent_principal.clone();
            let oid = op_id.to_string();
            let boot = self.config.boot_id.clone();
            let res = tokio::task::spawn_blocking(move || {
                backend.fail_op_unknown(&caller, &oid, &boot)
            })
            .await;
            match res {
                Ok(Ok(_)) => return,
                Ok(Err(CommitError::Backend(ref msg)))
                    if attempt < 5
                        && (msg.contains("E_UNAVAILABLE")
                            || msg.contains("store_http transport error")) =>
                {
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2).min(Duration::from_millis(300));
                }
                Ok(Err(err)) => {
                    eprintln!("[agent_command] fail_op_unknown('{op_id}') failed: {err}");
                    return;
                }
                Err(err) => {
                    eprintln!("[agent_command] fail_op_unknown('{op_id}') panicked: {err}");
                    return;
                }
            }
        }
    }
}

/// Built-in L1 [`AfterCommitHandler`] sweeping expired `agent_command` (`status:queued`) and
/// expired `lock` nodes via CAS without touching `imp store`.
pub struct TtlSweepAfterCommitHandler;

impl AfterCommitHandler for TtlSweepAfterCommitHandler {
    fn name(&self) -> &str {
        "l1.ttl_sweep"
    }

    fn handles_event(&self, _event: &StoreEvent) -> bool {
        false
    }

    fn on_event<'a>(
        &'a self,
        _ctx: &'a AfterCommitContext,
        _event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn on_tick<'a>(&'a self, ctx: &'a AfterCommitContext) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if ctx.backend.is_read_only() {
                return Ok(());
            }
            let store = Store::from_backend_unhooked(Arc::clone(ctx.store_backend()));
            let now_ms = ctx.now_ms;

            // 1. Sweep expired queued `agent_command` nodes.
            let queued = store.node_query(NodeQuery {
                tags: vec![
                    AGENT_COMMAND_KIND.to_string(),
                    AgentCommandStatus::Queued.status_tag().to_string(),
                ],
                limit: Some(MAX_COMMAND_SCAN_LIMIT),
                ..Default::default()
            })?;
            for node in queued {
                let Some(exp) = node.body.get("expires_at_ms").and_then(Value::as_i64) else {
                    continue;
                };
                if now_ms < exp {
                    continue;
                }
                let err = AgentCommandError::new(
                    E_EXPIRED,
                    format!(
                        "command '{}' expired during TTL sweep (expires_at_ms={exp} <= now_ms={now_ms})",
                        node.id
                    ),
                )
                .bounded();
                let op_id = bounded_client_op_id("ttlexp", &node.id, node.version);
                let _ = ctx
                    .backend
                    .commit_with_retry(
                        &[Precondition::NodeVersion {
                            id: node.id.clone(),
                            expected: node.version,
                        }],
                        &[
                            CommitOp::RemoveTags {
                                id: node.id.clone(),
                                tags: vec![AgentCommandStatus::Queued.status_tag().to_string()],
                                actor: ctx.agent_principal.clone(),
                            },
                            CommitOp::AddTags {
                                id: node.id.clone(),
                                tags: vec![AgentCommandStatus::Expired.status_tag().to_string()],
                                actor: ctx.agent_principal.clone(),
                            },
                            CommitOp::PatchNode {
                                id: node.id.clone(),
                                patch: json!({
                                    "finished_at_ms": now_ms,
                                    "error": err,
                                }),
                                actor: ctx.agent_principal.clone(),
                            },
                        ],
                        &CommitMeta::with_client_op_id(op_id),
                    )
                    .await;
            }

            // 2. Sweep expired `lock` nodes.
            let locks = store.node_query(NodeQuery {
                tags: vec![LOCK_NODE_KIND.to_string()],
                exclude_tags: vec![AgentCommandStatus::Expired.status_tag().to_string()],
                limit: Some(MAX_COMMAND_SCAN_LIMIT),
                ..Default::default()
            })?;
            for lock_node in locks {
                let Some(exp) = lock_node.body.get("expires_at_ms").and_then(Value::as_i64) else {
                    continue;
                };
                if exp <= 0 || now_ms < exp {
                    continue;
                }
                let op_id = bounded_client_op_id("lockexp", &lock_node.id, lock_node.version);
                let ops = if lock_node.owner == ctx.agent_principal {
                    vec![CommitOp::DeleteNode {
                        id: lock_node.id.clone(),
                        actor: ctx.agent_principal.clone(),
                    }]
                } else {
                    vec![
                        CommitOp::AddTags {
                            id: lock_node.id.clone(),
                            tags: vec![AgentCommandStatus::Expired.status_tag().to_string()],
                            actor: ctx.agent_principal.clone(),
                        },
                        CommitOp::PatchNode {
                            id: lock_node.id.clone(),
                            patch: json!({ "expires_at_ms": 0, "expired_at_ms": now_ms }),
                            actor: ctx.agent_principal.clone(),
                        },
                    ]
                };
                let _ = ctx
                    .backend
                    .commit_with_retry(
                        &[Precondition::NodeVersion {
                            id: lock_node.id.clone(),
                            expected: lock_node.version,
                        }],
                        &ops,
                        &CommitMeta::with_client_op_id(op_id),
                    )
                    .await;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{in_memory_store, Caller};

    #[test]
    fn command_store_binding_preserves_hooks_and_cleans_up_on_drop() {
        let store = in_memory_store().with_caller(Caller::new("agent:worker-a"));
        store
            .register_graph_schemas(register_agent_command_graph_schema)
            .expect("register command schema");
        store
            .register_node_schema(NodeSchema::new(NodeKind::new("custom_cmd_item").unwrap()))
            .expect("register custom schema");
        store
            .set_enforce_registered_schemas(true)
            .expect("enforce schemas");
        let orig_hooks = store.hooks().cloned().expect("hooked store");
        let backend_arc = Arc::clone(store.backend());
        let key = Arc::as_ptr(&backend_arc).addr();

        let lease_a = StoreCommandLeaseBackend::new(store.clone(), "agent:worker-a");
        let lease_b = StoreCommandLeaseBackend::new(store.clone(), "agent:worker-b");

        let resolved = store_for_command_backend(&backend_arc);
        assert!(Arc::ptr_eq(&orig_hooks, resolved.hooks().expect("hooks")));
        assert!(resolved
            .graph_schema_registry()
            .node_schema("custom_cmd_item")
            .is_some());
        assert_eq!(resolved.default_caller().principal, "agent:worker-a");
        assert!(!resolved.backend().is_remote_rpc());

        drop(lease_a);
        let still_bound = store_for_command_backend(&backend_arc);
        assert!(Arc::ptr_eq(&orig_hooks, still_bound.hooks().expect("hooks")));
        assert!(still_bound
            .commit_as(
                &Caller::new("agent:worker-a"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("unreg:1".into()),
                    tags: vec!["unregistered_kind".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            )
            .is_err());

        drop(lease_b);
        assert!(!lock_or_recover(command_store_bindings()).contains_key(&key));
        let fallback = store_for_command_backend(&backend_arc);
        assert!(!Arc::ptr_eq(&orig_hooks, fallback.hooks().expect("hooks")));
        assert!(fallback
            .graph_schema_registry()
            .node_schema("custom_cmd_item")
            .is_none());
    }

    #[test]
    fn register_agent_command_graph_schema_is_idempotent_with_assigned_to() {
        let mut reg = GraphSchemaRegistry::new();
        register_agent_command_graph_schema(&mut reg).expect("first register");
        register_agent_command_graph_schema(&mut reg).expect("second register");
        assert!(reg.node_schema(AGENT_COMMAND_KIND).is_some());
        assert!(reg.edge_schema(EDGE_COMMAND_ASSIGNED_TO).is_some());
    }

    #[test]
    fn bind_command_store_wires_hooked_resolve_command_backend_and_attached_backend() {
        use crate::adapter::AttachedStore;
        use crate::policy::host_protected_writes_rules;
        use crate::tools::DefaultPluginStoreHost;
        use impromptu_core::state::{
            AttachedBackend, NodePutReq, PluginStoreHost, ProtectedWritesRules, StoreBackendExt,
        };
        use impromptu_core::Context;

        let store = in_memory_store()
            .with_protected_writes(crate::ProtectedWrites::from(ProtectedWritesRules {
                protected_node_tags: ["locked_kind".to_string()].into_iter().collect(),
                ..host_protected_writes_rules()
            }));
        let raw = Arc::clone(store.backend());
        let guard = bind_command_store(&store);
        let hooked = resolve_command_backend(&raw);
        let denied = hooked.node_put(
            &Caller::new("agent:worker"),
            NodePutReq {
                id: Some("locked:1".into()),
                tags: vec!["locked_kind".into()],
                body: json!({}),
                expected_version: Some(0),
            },
        );
        assert!(denied.is_err(), "resolve_command_backend must preserve hooked write protection");
        drop(guard);
        assert!(std::ptr::addr_eq(Arc::as_ptr(&resolve_command_backend(&raw)), Arc::as_ptr(&raw)));

        let att = AttachedStore {
            alias: "team".into(),
            store,
            principal: Some("agent:worker".into()),
            role: Some("worker".into()),
            primary: false,
            watcher: None,
        };
        let mut ctx = Context::new();
        ctx.extensions.insert::<AttachedBackend>(att.to_attached_backend());
        assert_eq!(DefaultPluginStoreHost.attached_store_alias(&ctx).as_deref(), Some("team"));
    }
}
