//! Idempotent, cursor-paged (`> 500` nodes), dry-run-first Store graph audit and legacy
//! edge/node hygiene migration (`store_migrate` tool and `impromptu-swarm migrate` CLI).
//!
//! Coordinates cleanly with `packages/tasks`'s `task_migrate` (which remains sole owner of legacy
//! `goal` conversion, `step_of`/`blocks` DAG edge normalization, and `pending_cl`/`submitted_cl`
//! canonicalization) while keeping `packages/store` domain-free and zero-SQLite.

use crate::activity::normalize_node_ref;
use crate::conversation::{
    is_chat_message_node, is_valid_thread_parent, parent_thread_ref, EDGE_KIND_FORKED_FROM,
    MESSAGE_TAG, REPLY_PARENT_BODY_KEYS,
};
use crate::edges::{
    is_actor_subject_edge_kind, EDGE_KIND_ABOUT, EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO,
    EDGE_KIND_BLOCKS, EDGE_KIND_CHILD_OF, EDGE_KIND_CLAIMS, EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_DERIVED_FROM,
    EDGE_KIND_DISMISSES, EDGE_KIND_LEADS, EDGE_KIND_PROPOSES, EDGE_KIND_RELATES_TO,
    EDGE_KIND_REPLIES_TO, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY, EDGE_KIND_STEP_OF,
    EDGE_KIND_SUBSCRIBES, EDGE_KIND_SUBTASK_OF, EDGE_KIND_SUPERSEDED_BY, EDGE_KIND_WORKING_ON,
    NOTE_TAG, TAG_GOAL,
};
use crate::schema::{register_swarm_graph_schemas, GoalGraphNode, RETIRED_REPLY_EDGE_KIND};
use crate::task_dispatch::{TAG_CIRCUIT_OPEN, TAG_PARKED};
use crate::waiting::{
    is_attention_tag, is_human_wait_tag, is_inbox_or_digest, is_waiting_tag,
    register_waiting_graph_schemas, validate_strict_attention_tag, AttentionReason, WaitTarget,
    EDGE_KIND_AWAITS,
};
use impromptu_core::state::{
    canonical_caller_principal, epoch_now_ms, is_actor_principal, is_human_principal,
    is_store_principal, normalize_tag, validate_multi_user_principal, Caller, CommitError,
    CommitMeta, CommitOp, Edge, Handle, Node, NodeQuery, Precondition, StoreEvent, StoreRead,
    StoreReadResult, DEFAULT_HUMAN_PRINCIPAL, MAX_SNAPSHOT_READS,
};
use impromptu_core::state::is_effective_multi_user_backend;
use impromptu_core::state::{parse_actor_state_node_id, redact_uri_passwords_in_text, GraphSchemaRegistry, PluginStoreHost, StoreBackend, StoreBackendExt, StoreTarget};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// `CommitMeta::client_op_id` prefix stamped on every `store_migrate` commit so `WakeRouter` and
/// `ActorBridge`'s `StoreWatcher` wrapper suppress spurious backfill notifications without altering
/// `packages/store` or `isolated_edge_kinds`.
pub const MIGRATION_CLIENT_OP_PREFIX: &str = "swarm.migrate:";

const TAG_TASK: &str = "task";
const STATUS_PREFIX: &str = "status:";
const STATUS_DONE_TAG: &str = "status:done";
const STATUS_ARCHIVED_TAG: &str = "status:archived";
const ALIAS_REPLY: &str = "reply";
const ALIAS_PARENT: &str = "parent";
const TAG_PAGE_LIMIT: usize = 5_000;
const CHUNK_EDGES: usize = 64;
const MAX_CAS_RETRIES: usize = 8;
const DEFAULT_MAX_VIOLATIONS: usize = 200;
const MAX_VIOLATIONS_CAP: usize = 5_000;
const MAX_SAFE_F64_INT: f64 = 9_007_199_254_740_992.0;

const CANONICAL_EDGE_KINDS: &[&str] = &[
    EDGE_KIND_ABOUT,
    EDGE_KIND_REPLIES_TO,
    EDGE_KIND_FORKED_FROM,
    EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_SUBTASK_OF,
    EDGE_KIND_ASSIGNED_TO,
    EDGE_KIND_REVIEW_BY,
    EDGE_KIND_WORKING_ON,
    EDGE_KIND_APPROVES,
    EDGE_KIND_REQUESTS_CHANGES,
    EDGE_KIND_CLAIMS,
    EDGE_KIND_DERIVED_FROM,
    EDGE_KIND_RELATES_TO,
    EDGE_KIND_SUPERSEDED_BY,
    EDGE_KIND_SUBSCRIBES,
    EDGE_KIND_LEADS,
    EDGE_KIND_PROPOSES,
    EDGE_KIND_AWAITS,
    "mentions",
    "cites",
    "produces",
    "flywheel_binding",
    "inbox_for",
];

const DEPRECATED_REGISTERED_EDGE_KINDS: &[&str] =
    &[EDGE_KIND_STEP_OF, EDGE_KIND_BLOCKS, EDGE_KIND_CHILD_OF, EDGE_KIND_DISMISSES];

static RUN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Returns `true` when `client_op_id` carries [`MIGRATION_CLIENT_OP_PREFIX`].
pub fn is_migration_client_op_id(client_op_id: Option<&str>) -> bool {
    client_op_id.is_some_and(|id| id.starts_with(MIGRATION_CLIENT_OP_PREFIX))
}

/// Returns `true` when `ev` is a backfill `edge.put` / `edge.deleted` event emitted by
/// `store_migrate` that should be acknowledged silently by `ActorBridge`'s watcher instead of
/// waking standing agents on historical handle edges.
///
/// Fail-closed: never suppresses `assigned_to` or `review_by` `edge.put` events from
/// non-privileged callers, and never suppresses non-edge events (such as `message` or `shutdown`).
pub fn is_quiet_migration_edge_event(ev: &StoreEvent) -> bool {
    if !is_migration_client_op_id(ev.client_op_id.as_deref()) {
        return false;
    }
    let edge_kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
    let privileged = is_store_principal(&ev.actor) || is_human_principal(&ev.actor);
    match ev.kind.as_str() {
        "edge.put" => matches!(edge_kind, EDGE_KIND_ABOUT | EDGE_KIND_REPLIES_TO),
        "edge.deleted" => {
            privileged
                || edge_kind.is_empty()
                || edge_kind == RETIRED_REPLY_EDGE_KIND
                || matches!(
                    edge_kind,
                    ALIAS_REPLY
                        | ALIAS_PARENT
                        | EDGE_KIND_ABOUT
                        | EDGE_KIND_REPLIES_TO
                        | EDGE_KIND_WORKING_ON
                        | EDGE_KIND_SUBSCRIBES
                )
        }
        _ => false,
    }
}

/// Arguments for [`migrate_store_graph`] and the `store_migrate` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StoreMigrateReq {
    /// Optional Store attachment alias.
    pub store: Option<String>,
    /// When `true` (the default when omitted), audit only and mutate zero rows or events.
    pub dry_run: Option<bool>,
    /// Optional snapshot backup file path. Verified to exist as a non-empty regular file; on
    /// `dry_run = false`, a missing or empty path fails closed before any write.
    pub backup_path: Option<String>,
    /// When `true`, legacy `pending_cl`/`submitted_cl` keys that already have a populated canonical
    /// `pending_change`/`submitted_change` counterpart are not treated as violations (for rolling
    /// upgrades).
    pub preserve_legacy_change_fields: Option<bool>,
    /// Maximum number of detailed `violations` entries returned (default `200`, max `5000`).
    /// `remaining_violations` always reports the exact untruncated count.
    pub max_violations: Option<usize>,
}

/// Original `created_at` timestamp captured for each newly inserted canonical edge so operators
/// can optionally restore historical SQLite `edges.created_at` values offline (since
/// `CommitOp::PutEdge` stamps commit time).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RewrittenEdgeTimestamp {
    pub src: String,
    pub dst: String,
    pub old_kind: String,
    pub new_kind: String,
    pub original_created_at: i64,
}

/// Per-class counts of node hygiene anomalies observed in a Store snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeAnomalyCounts {
    pub stale_terminal_parked: usize,
    pub stale_terminal_circuit_open: usize,
    pub multi_status: usize,
    pub task_status_mismatch: usize,
    pub bad_attention_without_human_wait: usize,
    pub malformed_waiting_tags: usize,
    pub malformed_attention_tags: usize,
    pub colliding_task_kind_tags: usize,
    pub float_message_created_at: usize,
    pub schema_violations: usize,
    pub legacy_goal_nodes: usize,
    pub legacy_pending_cl: usize,
    pub legacy_submitted_cl: usize,
}

/// Point-in-time Store graph audit snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreAuditSnapshot {
    pub head_seq: u64,
    pub scanned_nodes: usize,
    pub scanned_edges: usize,
    pub edge_kinds: BTreeMap<String, usize>,
    pub empty_kind_edges: usize,
    pub empty_reply_candidates: usize,
    pub empty_about_node_candidates: usize,
    pub empty_about_handle_candidates: usize,
    pub reply_to_edges: usize,
    pub non_canonical_edge_kinds: BTreeMap<String, usize>,
    pub orphan_src_edges: usize,
    pub orphan_dst_edges: usize,
    pub orphan_edges_total: usize,
    /// `approves`/`requests_changes` edges targeting a live node whose actor `src` node was
    /// soft-deleted or reaped. Preserved intact so review quorum and audit history survive.
    pub preserved_retired_actor_verdict_edges: usize,
    pub invalid_edge_handles: usize,
    pub edge_schema_violations: usize,
    pub node_anomalies: NodeAnomalyCounts,
}

/// Counts of mutations applied (or planned when `dry_run = true`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreMigrateActions {
    pub orphan_edges_pruned: usize,
    pub empty_to_replies_to: usize,
    pub empty_to_about_node: usize,
    pub empty_to_about_handle: usize,
    pub reply_to_migrated: usize,
    pub reply_alias_migrated: usize,
    pub edges_deduplicated: usize,
    pub stale_terminal_parked_removed: usize,
    pub stale_terminal_circuit_open_removed: usize,
    pub attention_tags_removed: usize,
    pub malformed_waiting_tags_removed: usize,
    pub malformed_attention_tags_removed: usize,
    pub multi_status_fixed: usize,
    pub task_status_mismatch_fixed: usize,
    pub colliding_kind_tags_normalized: usize,
    pub float_timestamps_normalized: usize,
    pub skipped_permission_denied: usize,
    pub skipped_hook_blocked: usize,
}

/// Backup, caller-privilege, and sequencing metadata included in every receipt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreMigratePreconditions {
    pub store_uid: String,
    pub schema_version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    pub caller: String,
    pub caller_privileged: bool,
    pub backup_recommended: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    pub backup_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_backup_cmd: Option<String>,
    pub preserve_legacy_change_fields: bool,
    pub task_migrate_required: bool,
    pub edge_timestamps_preserved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_timestamps_out: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Single remaining graph hygiene or schema violation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreViolation {
    pub category: String,
    pub subject: String,
    pub detail: String,
}

/// Structured JSON receipt returned by [`migrate_store_graph`] and `store_migrate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreMigrateResp {
    pub dry_run: bool,
    pub already_converged: bool,
    /// Number of Store commits executed (`0` on `dry_run` and on converged re-runs).
    pub writes: usize,
    /// Number of edge/node repair items identified in the `before` snapshot.
    pub planned_ops: usize,
    pub remaining_violations: usize,
    pub violations_truncated: bool,
    pub preconditions: StoreMigratePreconditions,
    pub before: StoreAuditSnapshot,
    pub after: StoreAuditSnapshot,
    pub actions: StoreMigrateActions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<StoreViolation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RewriteBucket {
    EmptyToRepliesTo,
    EmptyToAboutNode,
    EmptyToAboutHandle,
    RetiredReplyTo,
    ReplyAlias,
}

#[derive(Debug, Clone)]
struct PlannedEdgeAction {
    src: String,
    dst: Handle,
    old_kind: String,
    new_kind: Option<&'static str>,
    bucket: Option<RewriteBucket>,
    deduplicated: bool,
    original_created_at: i64,
}

#[derive(Debug, Clone, Default)]
struct PlannedNodeFix {
    id: String,
    remove_parked: bool,
    remove_circuit_open: bool,
    remove_attention: Vec<String>,
    remove_malformed_waiting: Vec<String>,
    remove_malformed_attention: Vec<String>,
    remove_extra_status: Vec<String>,
    add_status: Option<String>,
    patch_body_status: Option<String>,
    colliding_kind_tags: Vec<String>,
    normalize_created_at: Option<i64>,
}

impl PlannedNodeFix {
    fn is_empty(&self) -> bool {
        !self.remove_parked
            && !self.remove_circuit_open
            && self.remove_attention.is_empty()
            && self.remove_malformed_waiting.is_empty()
            && self.remove_malformed_attention.is_empty()
            && self.remove_extra_status.is_empty()
            && self.add_status.is_none()
            && self.patch_body_status.is_none()
            && self.colliding_kind_tags.is_empty()
            && self.normalize_created_at.is_none()
    }
}

struct AuditPlan {
    snapshot: StoreAuditSnapshot,
    edge_actions: Vec<PlannedEdgeAction>,
    node_fixes: Vec<PlannedNodeFix>,
    planned_actions: StoreMigrateActions,
    violations: Vec<StoreViolation>,
    total_violations: usize,
    task_migrate_required: bool,
}

struct OpIdGen {
    run_id: String,
    next: u64,
}

impl OpIdGen {
    fn new() -> Self {
        let run_id = format!(
            "{}-{}-{}",
            epoch_now_ms(),
            std::process::id(),
            RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        Self { run_id, next: 0 }
    }

    fn next_meta(&mut self) -> CommitMeta {
        self.next += 1;
        CommitMeta::with_client_op_id(format!(
            "{MIGRATION_CLIENT_OP_PREFIX}{}:{}",
            self.run_id, self.next
        ))
    }
}

/// Builds the default audit-only [`GraphSchemaRegistry`] from `store`'s active registry plus
/// Swarm's conversation, waiting, and legacy `goal` schemas (without mutating `store`).
pub fn default_audit_registry(_store: &dyn StoreBackend) -> GraphSchemaRegistry {
    let mut reg = GraphSchemaRegistry::default();
    let _ = register_swarm_graph_schemas(&mut reg);
    let _ = register_waiting_graph_schemas(&mut reg);
    if reg.node_schema(TAG_GOAL).is_none() {
        let _ = reg.register_typed_node::<GoalGraphNode>();
    }
    reg
}

/// Audits (default `dry_run = true`) or idempotently repairs legacy Store edges and node hygiene
/// anomalies using [`default_audit_registry`].
pub fn migrate_store_graph(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: StoreMigrateReq,
) -> Result<StoreMigrateResp, String> {
    let reg = default_audit_registry(store);
    migrate_store_graph_with_registry(store, caller, req, &reg).map(|(resp, _)| resp)
}

/// Like [`migrate_store_graph`], validating against a caller-supplied [`GraphSchemaRegistry`]
/// (e.g. co-registered with `packages/tasks` or `packages/services` schemas) and returning the
/// original `created_at` timestamps of every newly written canonical edge.
pub fn migrate_store_graph_with_registry(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: StoreMigrateReq,
    registry: &GraphSchemaRegistry,
) -> Result<(StoreMigrateResp, Vec<RewrittenEdgeTimestamp>), String> {
    let dry_run = req.dry_run.unwrap_or(true);
    let preserve_legacy = req.preserve_legacy_change_fields.unwrap_or(false);
    let max_violations =
        req.max_violations.unwrap_or(DEFAULT_MAX_VIOLATIONS).clamp(1, MAX_VIOLATIONS_CAP);
    let caller_principal = match validate_multi_user_principal("caller", &caller.principal) {
        Ok(canon) => canon,
        Err(err) if is_effective_multi_user_backend(store)? => return Err(err.to_string()),
        Err(_) => canonical_caller_principal(&caller.principal)?,
    };
    let caller_norm = Caller::raw(caller_principal.clone());
    let mut preconditions =
        build_preconditions(store, &caller_principal, dry_run, preserve_legacy, &req.backup_path)?;

    let plan = scan_and_plan(store, registry, preserve_legacy, max_violations)?;
    let planned_ops = plan.edge_actions.len() + plan.node_fixes.len();

    if dry_run {
        preconditions.task_migrate_required = plan.task_migrate_required;
        let remaining = plan.total_violations;
        let resp = StoreMigrateResp {
            dry_run: true,
            already_converged: planned_ops == 0 && remaining == 0,
            writes: 0,
            planned_ops,
            remaining_violations: remaining,
            violations_truncated: remaining > plan.violations.len(),
            preconditions,
            after: plan.snapshot.clone(),
            before: plan.snapshot,
            actions: plan.planned_actions,
            violations: plan.violations,
            warnings: Vec::new(),
        };
        return Ok((resp, Vec::new()));
    }

    let mut ctx = ApplyCtx {
        store,
        caller: &caller_norm,
        caller_principal: &caller_principal,
        is_store: is_store_principal(&caller_principal),
        is_human: is_human_principal(&caller_principal),
        op_ids: OpIdGen::new(),
        writes: 0,
        actions: StoreMigrateActions::default(),
        timestamps: Vec::new(),
        warnings: Vec::new(),
    };

    apply_edge_actions(&mut ctx, plan.edge_actions)?;
    for fix in plan.node_fixes {
        apply_node_fix(&mut ctx, &fix)?;
    }

    let after_plan = if ctx.writes == 0 {
        (
            plan.snapshot.clone(),
            plan.violations,
            plan.total_violations,
            plan.task_migrate_required,
        )
    } else {
        let p = scan_and_plan(store, registry, preserve_legacy, max_violations)?;
        (p.snapshot, p.violations, p.total_violations, p.task_migrate_required)
    };
    let (after_snapshot, violations, remaining, task_migrate_required) = after_plan;
    preconditions.task_migrate_required = task_migrate_required;
    if !ctx.timestamps.is_empty() {
        preconditions.notes.push(
            "CommitOp::PutEdge stamps commit-time created_at on rewritten edges; original \
             timestamps are captured in RewrittenEdgeTimestamp (--edge-timestamps-out) for \
             optional offline restoration of historical thread reply-summary timestamps."
                .to_string(),
        );
    }

    let resp = StoreMigrateResp {
        dry_run: false,
        already_converged: ctx.writes == 0 && remaining == 0,
        writes: ctx.writes,
        planned_ops,
        remaining_violations: remaining,
        violations_truncated: remaining > violations.len(),
        preconditions,
        before: plan.snapshot,
        after: after_snapshot,
        actions: ctx.actions,
        violations,
        warnings: ctx.warnings,
    };
    Ok((resp, ctx.timestamps))
}

fn build_preconditions(
    store: &dyn StoreBackend,
    caller_principal: &str,
    dry_run: bool,
    preserve_legacy: bool,
    raw_backup: &Option<String>,
) -> Result<StoreMigratePreconditions, String> {
    let meta = store.sync_meta()?;
    let store_path = store.path().map(|p| p.to_string_lossy().into_owned());
    let backup_recommended = store_path.as_deref().is_some_and(|p| !p.is_empty() && p != ":memory:");
    let recommended_backup_cmd = if backup_recommended {
        store_path.as_deref().map(|p| {
            let esc = p.replace('\'', "'\\''");
            format!("sqlite3 '{esc}' \".backup '{esc}.bak'\"")
        })
    } else {
        None
    };

    let mut notes = Vec::new();
    let backup_path = raw_backup.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (backup_verified, backup_bytes) = match backup_path.as_deref() {
        None => {
            if backup_recommended {
                notes.push(
                    "Take a snapshot backup before applying to a persistent Store and pass \
                     backup_path to verify it fail-closed."
                        .to_string(),
                );
            }
            (false, None)
        }
        Some(bp) => match std::fs::metadata(bp) {
            Ok(m) if m.is_file() && m.len() > 0 => {
                let same_as_store = store_path.as_deref().is_some_and(|sp| {
                    std::fs::canonicalize(sp)
                        .ok()
                        .zip(std::fs::canonicalize(bp).ok())
                        .is_some_and(|(a, b)| a == b)
                });
                if same_as_store {
                    let msg = format!("backup_path '{bp}' must not point to the live store file itself");
                    if !dry_run {
                        return Err(msg);
                    }
                    notes.push(msg);
                    (false, Some(m.len()))
                } else {
                    (true, Some(m.len()))
                }
            }
            Ok(m) => {
                let msg = format!(
                    "backup_path '{bp}' must be a non-empty regular file (is_file={}, len={})",
                    m.is_file(),
                    m.len()
                );
                if !dry_run {
                    return Err(msg);
                }
                notes.push(msg);
                (false, Some(m.len()))
            }
            Err(e) => {
                let msg = format!("backup_path '{bp}' could not be verified: {e}");
                if !dry_run {
                    return Err(msg);
                }
                notes.push(msg);
                (false, None)
            }
        },
    };

    let caller_privileged =
        is_store_principal(caller_principal) || is_human_principal(caller_principal);
    if !caller_privileged {
        notes.push(
            "Caller is non-privileged; run as a human owner (--principal human:<id> with admin \
             socket auth) to prune actor-subject orphan edges, remove store-owned goal tags via \
             task_migrate, and patch message timestamps without triggering wakes."
                .to_string(),
        );
    }

    Ok(StoreMigratePreconditions {
        store_uid: meta.store_uid,
        schema_version: meta.schema_version,
        store_path,
        caller: caller_principal.to_string(),
        caller_privileged,
        backup_recommended,
        backup_path,
        backup_verified,
        backup_bytes,
        recommended_backup_cmd,
        preserve_legacy_change_fields: preserve_legacy,
        task_migrate_required: false,
        edge_timestamps_preserved: false,
        edge_timestamps_out: None,
        notes,
    })
}

fn load_all_live_nodes(store: &dyn StoreBackend, edges: &[Edge]) -> Result<BTreeMap<String, Node>, String> {
    let mut ids = BTreeSet::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    loop {
        let rows = match store.read(StoreRead::NodeTagEntries {
            id: None,
            tag: None,
            before_ts,
            before_id: before_id.clone(),
            limit: Some(TAG_PAGE_LIMIT),
        })? {
            StoreReadResult::NodeTagEntries(rows) => rows,
            other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
        };
        let count = rows.len();
        let Some(last) = rows.last().map(|r| (r.created_at, r.node_id.clone())) else {
            break;
        };
        for r in rows {
            ids.insert(r.node_id);
        }
        if count < TAG_PAGE_LIMIT {
            break;
        }
        if before_ts == Some(last.0) && before_id.as_deref() == Some(last.1.as_str()) {
            break;
        }
        before_ts = Some(last.0);
        before_id = Some(last.1);
    }

    // Also include every edge endpoint (catches untagged live nodes referenced by edges).
    for e in edges {
        ids.insert(e.src.clone());
        if let Some(nid) = e.dst.strip_prefix("node:") {
            if !nid.is_empty() {
                ids.insert(nid.to_string());
            }
        }
    }

    let mut nodes = BTreeMap::new();
    // Fast-seed up to 500 recent nodes (also catches isolated untagged nodes on small stores).
    for n in store.node_query(NodeQuery { limit: Some(500), ..Default::default() })? {
        if !n.deleted {
            ids.remove(&n.id);
            nodes.insert(n.id.clone(), n);
        }
    }

    let remaining: Vec<String> = ids.into_iter().collect();
    for chunk in remaining.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let snap = store.read_snapshot(reads)?;
        for res in snap.results {
            if let StoreReadResult::Node(Some(n)) = res {
                if !n.deleted {
                    nodes.insert(n.id.clone(), n);
                }
            }
        }
    }
    Ok(nodes)
}

fn push_violation(
    out: &mut Vec<StoreViolation>,
    total: &mut usize,
    cap: usize,
    category: &str,
    subject: impl Into<String>,
    detail: impl Into<String>,
) {
    *total += 1;
    if out.len() < cap {
        out.push(StoreViolation {
            category: category.to_string(),
            subject: subject.into(),
            detail: detail.into(),
        });
    }
}

fn is_canonical_edge_kind(kind: &str, registry: &GraphSchemaRegistry) -> bool {
    if kind.is_empty()
        || kind == RETIRED_REPLY_EDGE_KIND
        || matches!(kind, ALIAS_REPLY | ALIAS_PARENT)
        || DEPRECATED_REGISTERED_EDGE_KINDS.contains(&kind)
    {
        return false;
    }
    CANONICAL_EDGE_KINDS.contains(&kind) || registry.edge_schema(kind).is_some()
}

fn body_norm_ref(node: &Node, key: &str) -> Option<String> {
    node.body.get(key).and_then(Value::as_str).and_then(normalize_node_ref)
}

fn classify_empty_edge(
    src: &Node,
    dst: &Handle,
    dst_node: Option<&Node>,
) -> (&'static str, RewriteBucket) {
    let Handle::Node(did) = dst else {
        return (EDGE_KIND_ABOUT, RewriteBucket::EmptyToAboutHandle);
    };
    if did == &src.id {
        return (EDGE_KIND_ABOUT, RewriteBucket::EmptyToAboutNode);
    }
    let src_is_msg_like = !src.has_tag(TAG_TASK)
        && !src.has_tag(TAG_GOAL)
        && (is_chat_message_node(src) || src.has_tag(NOTE_TAG));
    if !src_is_msg_like {
        return (EDGE_KIND_ABOUT, RewriteBucket::EmptyToAboutNode);
    }
    let dst_is_task_or_goal =
        dst_node.is_some_and(|n| n.has_tag(TAG_TASK) || n.has_tag(TAG_GOAL));
    if dst_is_task_or_goal {
        return (EDGE_KIND_ABOUT, RewriteBucket::EmptyToAboutNode);
    }
    let dst_is_thread_parent = dst_node.is_some_and(is_valid_thread_parent);
    let matches_reply_ref = REPLY_PARENT_BODY_KEYS
        .iter()
        .any(|k| body_norm_ref(src, k).as_deref() == Some(did.as_str()));
    let matches_node_id =
        ["node_id", "nodeId"].iter().any(|k| body_norm_ref(src, k).as_deref() == Some(did.as_str()));
    if matches_reply_ref && (dst_is_thread_parent || !matches_node_id) {
        return (EDGE_KIND_REPLIES_TO, RewriteBucket::EmptyToRepliesTo);
    }
    let matches_to = src.body.get("to").and_then(Value::as_array).is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .filter_map(normalize_node_ref)
            .any(|r| r == *did)
    });
    if matches_node_id || matches_to {
        return (EDGE_KIND_ABOUT, RewriteBucket::EmptyToAboutNode);
    }
    if parent_thread_ref(src).is_none() && dst_is_thread_parent {
        return (EDGE_KIND_REPLIES_TO, RewriteBucket::EmptyToRepliesTo);
    }
    (EDGE_KIND_ABOUT, RewriteBucket::EmptyToAboutNode)
}

fn is_durable_retired_actor_verdict(edge: &Edge, src_missing: bool, dst_missing: bool) -> bool {
    src_missing
        && !dst_missing
        && is_actor_principal(&edge.src)
        && matches!(edge.kind.as_str(), EDGE_KIND_APPROVES | EDGE_KIND_REQUESTS_CHANGES)
}

fn has_non_empty_value(body: &Value, key: &str) -> bool {
    body.get(key)
        .is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(|s| s.trim().is_empty()))
}

fn exact_float_as_i64(val: &Value) -> Option<i64> {
    let n = val.as_number()?;
    if n.is_i64() || n.is_u64() {
        return None;
    }
    let f = n.as_f64()?;
    if f.is_finite() && f.fract() == 0.0 && (-MAX_SAFE_F64_INT..=MAX_SAFE_F64_INT).contains(&f) {
        Some(f as i64)
    } else {
        None
    }
}

fn is_builtin_state_node(node: &Node, registry: &GraphSchemaRegistry) -> bool {
    registry.node_schema("state").is_none()
        && node.tags.len() == 1
        && node.tags[0] == "state"
        && (parse_actor_state_node_id(&node.id).is_some()
            || node.id.strip_prefix("state:store:").is_some_and(|k| !k.is_empty()))
}

fn colliding_task_topic_tags(node: &Node) -> Vec<String> {
    if !node.has_tag(TAG_TASK) || !has_non_empty_value(&node.body, "title") {
        return Vec::new();
    }
    const CANDIDATES: &[(&str, &[&str])] = &[
        (MESSAGE_TAG, &["body", "text"]),
        ("review", &["verdict", "task_id"]),
        ("inbox", &["request_id", "prompt", "kind"]),
        ("branch", &["parent_id"]),
        (NOTE_TAG, &["message"]),
        ("task_proposal", &["rule", "fingerprint"]),
    ];
    let mut out = Vec::new();
    for (tag, payload_keys) in CANDIDATES {
        if node.has_tag(tag) && !payload_keys.iter().any(|k| node.body.get(*k).is_some()) {
            out.push((*tag).to_string());
        }
    }
    out
}

fn record_bucket(actions: &mut StoreMigrateActions, bucket: RewriteBucket) {
    match bucket {
        RewriteBucket::EmptyToRepliesTo => actions.empty_to_replies_to += 1,
        RewriteBucket::EmptyToAboutNode => actions.empty_to_about_node += 1,
        RewriteBucket::EmptyToAboutHandle => actions.empty_to_about_handle += 1,
        RewriteBucket::RetiredReplyTo => actions.reply_to_migrated += 1,
        RewriteBucket::ReplyAlias => actions.reply_alias_migrated += 1,
    }
}

fn scan_and_plan(
    store: &dyn StoreBackend,
    registry: &GraphSchemaRegistry,
    preserve_legacy: bool,
    max_violations: usize,
) -> Result<AuditPlan, String> {
    let head_seq = store.head_seq()?;
    let mut edges = store.edge_list(None, None)?;
    edges.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.src.cmp(&b.src))
            .then_with(|| a.dst.cmp(&b.dst))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    let nodes = load_all_live_nodes(store, &edges)?;

    let mut snap = StoreAuditSnapshot {
        head_seq,
        scanned_nodes: nodes.len(),
        scanned_edges: edges.len(),
        ..Default::default()
    };
    let mut planned = StoreMigrateActions::default();
    let mut violations = Vec::new();
    let mut total_violations = 0usize;
    let mut task_migrate_required = false;

    let mut existing_targets: BTreeSet<(String, String, String)> =
        edges.iter().map(|e| (e.src.clone(), e.dst.clone(), e.kind.clone())).collect();
    let mut orphan_actions = Vec::new();
    let mut rewrite_actions = Vec::new();

    for e in &edges {
        *snap.edge_kinds.entry(e.kind.clone()).or_insert(0) += 1;
        let subject = || format!("{} --[{}]--> {}", e.src, e.kind, e.dst);
        let dst_handle = match Handle::parse(&e.dst) {
            Ok(h) => h,
            Err(err) => {
                snap.invalid_edge_handles += 1;
                push_violation(
                    &mut violations,
                    &mut total_violations,
                    max_violations,
                    "invalid_edge_handle",
                    subject(),
                    err,
                );
                continue;
            }
        };
        let src_node = nodes.get(&e.src);
        let dst_node = match &dst_handle {
            Handle::Node(nid) => nodes.get(nid),
            Handle::Human(_) | Handle::Agent(_) => nodes.get(&e.dst),
            Handle::Role(_) => None,
        };
        let src_missing = src_node.is_none();
        let dst_missing = matches!(&dst_handle, Handle::Node(_)) && dst_node.is_none();

        if is_durable_retired_actor_verdict(e, src_missing, dst_missing) {
            snap.preserved_retired_actor_verdict_edges += 1;
        } else if src_missing || dst_missing {
            if src_missing {
                snap.orphan_src_edges += 1;
            }
            if dst_missing {
                snap.orphan_dst_edges += 1;
            }
            snap.orphan_edges_total += 1;
            planned.orphan_edges_pruned += 1;
            let why = match (src_missing, dst_missing) {
                (true, true) => "missing or soft-deleted src and node dst",
                (true, false) => "missing or soft-deleted src node",
                (false, true) => "missing or soft-deleted node dst",
                (false, false) => unreachable!(),
            };
            push_violation(
                &mut violations,
                &mut total_violations,
                max_violations,
                "orphan_edge",
                subject(),
                why,
            );
            orphan_actions.push(PlannedEdgeAction {
                src: e.src.clone(),
                dst: dst_handle,
                old_kind: e.kind.clone(),
                new_kind: None,
                bucket: None,
                deduplicated: false,
                original_created_at: e.created_at,
            });
            continue;
        }

        let k = e.kind.as_str();
        let rewrite = if k.is_empty() {
            snap.empty_kind_edges += 1;
            let (target, bucket) = match src_node {
                Some(sn) => classify_empty_edge(sn, &dst_handle, dst_node),
                None => (EDGE_KIND_ABOUT, RewriteBucket::EmptyToAboutNode),
            };
            match bucket {
                RewriteBucket::EmptyToRepliesTo => snap.empty_reply_candidates += 1,
                RewriteBucket::EmptyToAboutNode => snap.empty_about_node_candidates += 1,
                RewriteBucket::EmptyToAboutHandle => snap.empty_about_handle_candidates += 1,
                _ => {}
            }
            Some((target, bucket, "empty_edge_kind"))
        } else if k == RETIRED_REPLY_EDGE_KIND {
            snap.reply_to_edges += 1;
            Some((EDGE_KIND_REPLIES_TO, RewriteBucket::RetiredReplyTo, "retired_reply_edge"))
        } else if matches!(k, ALIAS_REPLY | ALIAS_PARENT) {
            *snap.non_canonical_edge_kinds.entry(e.kind.clone()).or_insert(0) += 1;
            Some((EDGE_KIND_REPLIES_TO, RewriteBucket::ReplyAlias, "non_canonical_edge_kind"))
        } else {
            None
        };

        if let Some((target, bucket, cat)) = rewrite {
            let key = (e.src.clone(), dst_handle.as_str(), target.to_string());
            let deduplicated = !existing_targets.insert(key);
            if deduplicated {
                planned.edges_deduplicated += 1;
            } else {
                record_bucket(&mut planned, bucket);
            }
            push_violation(
                &mut violations,
                &mut total_violations,
                max_violations,
                cat,
                subject(),
                format!("legacy edge kind should be canonical '{target}'"),
            );
            rewrite_actions.push(PlannedEdgeAction {
                src: e.src.clone(),
                dst: dst_handle,
                old_kind: e.kind.clone(),
                new_kind: (!deduplicated).then_some(target),
                bucket: Some(bucket),
                deduplicated,
                original_created_at: e.created_at,
            });
            continue;
        }

        if !is_canonical_edge_kind(k, registry) {
            *snap.non_canonical_edge_kinds.entry(e.kind.clone()).or_insert(0) += 1;
            let detail = if k == EDGE_KIND_STEP_OF || k == EDGE_KIND_BLOCKS {
                task_migrate_required = true;
                format!("legacy task edge kind '{k}'; run task_migrate to normalize")
            } else {
                format!("non-canonical edge kind '{k}' requires manual review or migration")
            };
            push_violation(
                &mut violations,
                &mut total_violations,
                max_violations,
                "non_canonical_edge_kind",
                subject(),
                detail,
            );
            continue;
        }

        if let Some(schema) = registry.edge_schema(k) {
            let src_tags = src_node.map(|n| n.tags.as_slice());
            let dst_tags = dst_node.map(|n| n.tags.as_slice());
            if let Err(err) = schema.validate_endpoints(&e.src, src_tags, &dst_handle, dst_tags) {
                snap.edge_schema_violations += 1;
                push_violation(
                    &mut violations,
                    &mut total_violations,
                    max_violations,
                    "edge_schema_violation",
                    subject(),
                    err,
                );
            }
        }
    }

    let mut edge_actions = orphan_actions;
    edge_actions.extend(rewrite_actions);

    let mut node_fixes = Vec::new();
    let mut nctx = NodeAuditCtx {
        registry,
        preserve_legacy,
        max_violations,
        counts: &mut snap.node_anomalies,
        planned: &mut planned,
        violations: &mut violations,
        total: &mut total_violations,
        task_migrate_required: &mut task_migrate_required,
    };
    for node in nodes.values() {
        if let Some(fix) = audit_node(node, &mut nctx) {
            node_fixes.push(fix);
        }
    }

    Ok(AuditPlan {
        snapshot: snap,
        edge_actions,
        node_fixes,
        planned_actions: planned,
        violations,
        total_violations,
        task_migrate_required,
    })
}

struct NodeAuditCtx<'a> {
    registry: &'a GraphSchemaRegistry,
    preserve_legacy: bool,
    max_violations: usize,
    counts: &'a mut NodeAnomalyCounts,
    planned: &'a mut StoreMigrateActions,
    violations: &'a mut Vec<StoreViolation>,
    total: &'a mut usize,
    task_migrate_required: &'a mut bool,
}

fn audit_node(node: &Node, ctx: &mut NodeAuditCtx<'_>) -> Option<PlannedNodeFix> {
    let NodeAuditCtx {
        registry,
        preserve_legacy,
        max_violations,
        counts,
        planned,
        violations,
        total,
        task_migrate_required,
    } = ctx;
    let (registry, preserve_legacy, max_violations) = (*registry, *preserve_legacy, *max_violations);
    let mut fix = PlannedNodeFix { id: node.id.clone(), ..Default::default() };
    let is_task = node.has_tag(TAG_TASK);
    let is_goal = node.has_tag(TAG_GOAL);

    // Status tags & task/goal body.status consistency.
    let mut status_tags: Vec<String> = node
        .tags
        .iter()
        .filter_map(|t| t.strip_prefix(STATUS_PREFIX).filter(|s| !s.is_empty()).map(str::to_string))
        .collect();
    status_tags.sort();
    status_tags.dedup();
    let body_status = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut chosen_status = status_tags.first().cloned();
    if status_tags.len() > 1 {
        counts.multi_status += 1;
        planned.multi_status_fixed += 1;
        let keep = body_status
            .as_ref()
            .filter(|b| status_tags.contains(b))
            .cloned()
            .unwrap_or_else(|| status_tags[0].clone());
        for st in &status_tags {
            if st != &keep {
                fix.remove_extra_status.push(format!("{STATUS_PREFIX}{st}"));
            }
        }
        chosen_status = Some(keep);
        push_violation(
            violations,
            total,
            max_violations,
            "multi_status",
            &node.id,
            format!("multiple status:* tags: {status_tags:?}"),
        );
    }

    let is_terminal = matches!(chosen_status.as_deref(), Some("done" | "archived"));
    if is_terminal && node.has_tag(TAG_PARKED) {
        counts.stale_terminal_parked += 1;
        planned.stale_terminal_parked_removed += 1;
        fix.remove_parked = true;
        push_violation(violations, total, max_violations, "stale_terminal_parked", &node.id, "terminal node retains 'parked' tag");
    }
    if is_terminal && node.has_tag(TAG_CIRCUIT_OPEN) {
        counts.stale_terminal_circuit_open += 1;
        planned.stale_terminal_circuit_open_removed += 1;
        fix.remove_circuit_open = true;
        push_violation(violations, total, max_violations, "stale_terminal_circuit_open", &node.id, "terminal node retains 'circuit-open' tag");
    }
    if (is_task || is_goal) && node.body.is_object() {
        let mismatch = match (&chosen_status, &body_status) {
            (Some(st), Some(bs)) => st != bs,
            (Some(_), None) | (None, Some(_)) => true,
            (None, None) => false,
        };
        if mismatch {
            counts.task_status_mismatch += 1;
            if let Some(ref st) = chosen_status {
                fix.patch_body_status = Some(st.clone());
                planned.task_status_mismatch_fixed += 1;
            } else if let Some(ref bs) = body_status {
                if let Ok(tag) = normalize_tag(&format!("{STATUS_PREFIX}{bs}")) {
                    fix.add_status = Some(tag);
                    planned.task_status_mismatch_fixed += 1;
                }
            }
            push_violation(
                violations,
                total,
                max_violations,
                "task_status_mismatch",
                &node.id,
                format!("status tags {status_tags:?} disagree with body.status {body_status:?}"),
            );
        }
    }

    // waiting:* and attention:* tags.
    let mut valid_attn: Vec<(AttentionReason, String)> = Vec::new();
    let has_human_wait = node.tags.iter().any(|t| is_human_wait_tag(t));
    for tag in &node.tags {
        if is_waiting_tag(tag) {
            if let Err(err) = WaitTarget::from_tag(tag) {
                counts.malformed_waiting_tags += 1;
                planned.malformed_waiting_tags_removed += 1;
                fix.remove_malformed_waiting.push(tag.clone());
                push_violation(violations, total, max_violations, "malformed_waiting_tag", &node.id, format!("{tag}: {err}"));
            }
        } else if is_attention_tag(tag) {
            match validate_strict_attention_tag(tag) {
                Ok(reason) => valid_attn.push((reason, tag.clone())),
                Err(err) => {
                    counts.malformed_attention_tags += 1;
                    planned.malformed_attention_tags_removed += 1;
                    fix.remove_malformed_attention.push(tag.clone());
                    push_violation(violations, total, max_violations, "malformed_attention_tag", &node.id, format!("{tag}: {err}"));
                }
            }
        }
    }
    if !valid_attn.is_empty() {
        valid_attn.sort_by_key(|(r, _)| *r);
        let inbox = is_inbox_or_digest(&node.tags);
        let mut kept_one = false;
        for (reason, tag) in valid_attn {
            let allowed = reason == AttentionReason::Stalled || inbox || has_human_wait;
            if allowed && !kept_one {
                kept_one = true;
            } else {
                fix.remove_attention.push(tag);
            }
        }
        if !fix.remove_attention.is_empty() {
            counts.bad_attention_without_human_wait += 1;
            planned.attention_tags_removed += fix.remove_attention.len();
            push_violation(
                violations,
                total,
                max_violations,
                "bad_attention_without_human_wait",
                &node.id,
                format!("orphan or conflicting attention tags: {:?}", fix.remove_attention),
            );
        }
    }

    // Legacy task/goal fields (owned by `packages/tasks`'s `task_migrate`).
    if is_goal {
        counts.legacy_goal_nodes += 1;
        **task_migrate_required = true;
        push_violation(violations, total, max_violations, "legacy_goal_node", &node.id, "legacy 'goal' node; run task_migrate");
    }
    if (is_task || is_goal) && node.body.is_object() {
        for (legacy, canonical, counter) in [
            ("pending_cl", "pending_change", &mut counts.legacy_pending_cl),
            ("submitted_cl", "submitted_change", &mut counts.legacy_submitted_cl),
        ] {
            if node.body.get(legacy).is_some() {
                *counter += 1;
                let missing_canonical =
                    has_non_empty_value(&node.body, legacy) && !has_non_empty_value(&node.body, canonical);
                if !preserve_legacy || missing_canonical {
                    **task_migrate_required = true;
                    push_violation(
                        violations,
                        total,
                        max_violations,
                        "legacy_change_field",
                        &node.id,
                        format!("carries legacy body.{legacy} (canonical: body.{canonical}); run task_migrate"),
                    );
                }
            }
        }
    }

    // Colliding topic tags on `task` nodes (e.g. `task` + `review`/`message`/`inbox`).
    let colliding = colliding_task_topic_tags(node);
    if !colliding.is_empty() {
        counts.colliding_task_kind_tags += colliding.len();
        planned.colliding_kind_tags_normalized += colliding.len();
        for tag in &colliding {
            push_violation(
                violations,
                total,
                max_violations,
                "colliding_task_kind_tag",
                &node.id,
                format!("task carries colliding node-kind topic tag '{tag}' (rename to 'topic:{tag}')"),
            );
        }
        fix.colliding_kind_tags = colliding;
    }

    // Lossless integer-valued float `created_at` on `message` nodes.
    if node.has_tag(MESSAGE_TAG) && !is_task {
        if let Some(iv) = node.body.get("created_at").and_then(exact_float_as_i64) {
            counts.float_message_created_at += 1;
            planned.float_timestamps_normalized += 1;
            fix.normalize_created_at = Some(iv);
            push_violation(
                violations,
                total,
                max_violations,
                "float_message_created_at",
                &node.id,
                format!("message body.created_at stored as float instead of exact integer {iv}"),
            );
        }
    }

    // Registered GraphSchemaRegistry validation.
    if !is_builtin_state_node(node, registry) {
        if let Err(err) = registry.validate_node(Some(&node.id), None, &node.tags, &node.body) {
            counts.schema_violations += 1;
            let already_explained = !fix.colliding_kind_tags.is_empty()
                || fix.normalize_created_at.is_some()
                || !fix.remove_extra_status.is_empty();
            if !already_explained {
                push_violation(violations, total, max_violations, "node_schema_violation", &node.id, err);
            }
        }
    }

    (!fix.is_empty()).then_some(fix)
}

struct ApplyCtx<'a> {
    store: &'a dyn StoreBackend,
    caller: &'a Caller,
    caller_principal: &'a str,
    is_store: bool,
    is_human: bool,
    op_ids: OpIdGen,
    writes: usize,
    actions: StoreMigrateActions,
    timestamps: Vec<RewrittenEdgeTimestamp>,
    warnings: Vec<String>,
}

impl ApplyCtx<'_> {
    fn is_privileged(&self) -> bool {
        self.is_store || self.is_human
    }

    fn record_edge_applied(&mut self, act: &PlannedEdgeAction) {
        match act.bucket {
            None => self.actions.orphan_edges_pruned += 1,
            Some(bucket) if act.deduplicated => {
                let _ = bucket;
                self.actions.edges_deduplicated += 1;
            }
            Some(bucket) => {
                record_bucket(&mut self.actions, bucket);
                if let Some(nk) = act.new_kind {
                    self.timestamps.push(RewrittenEdgeTimestamp {
                        src: act.src.clone(),
                        dst: act.dst.as_str(),
                        old_kind: act.old_kind.clone(),
                        new_kind: nk.to_string(),
                        original_created_at: act.original_created_at,
                    });
                }
            }
        }
    }

    fn push_warning(&mut self, msg: String) {
        if self.warnings.len() < DEFAULT_MAX_VIOLATIONS {
            self.warnings.push(msg);
        }
    }
}

fn build_edge_ops(actor: &str, act: &PlannedEdgeAction, pre: &mut Vec<Precondition>, ops: &mut Vec<CommitOp>) {
    let old_kind = (!act.old_kind.is_empty()).then(|| act.old_kind.clone());
    pre.push(Precondition::EdgeExists {
        src: act.src.clone(),
        dst: act.dst.clone(),
        kind: old_kind.clone(),
        exists: true,
    });
    ops.push(CommitOp::DeleteEdge {
        actor: actor.to_string(),
        src: act.src.clone(),
        dst: act.dst.clone(),
        kind: old_kind,
    });
    if let Some(nk) = act.new_kind {
        ops.push(CommitOp::PutEdge {
            actor: actor.to_string(),
            src: act.src.clone(),
            dst: act.dst.clone(),
            kind: Some(nk.to_string()),
        });
    }
}

fn apply_edge_actions(ctx: &mut ApplyCtx<'_>, actions: Vec<PlannedEdgeAction>) -> Result<(), String> {
    let mut direct = Vec::new();
    let mut delegated: BTreeMap<String, Vec<PlannedEdgeAction>> = BTreeMap::new();

    for act in actions {
        let needs_subject =
            is_actor_principal(&act.src) || is_actor_subject_edge_kind(&act.old_kind);
        if !needs_subject || ctx.is_store || ctx.caller_principal == act.src {
            direct.push(act);
        } else if ctx.is_human && is_actor_principal(&act.src) && !is_store_principal(&act.src) {
            delegated.entry(act.src.clone()).or_default().push(act);
        } else {
            ctx.actions.skipped_permission_denied += 1;
            ctx.push_warning(format!(
                "skipped actor-subject edge {} --[{}]--> {}: requires store or human admin caller",
                act.src, act.old_kind, act.dst
            ));
        }
    }

    let primary = ctx.caller.clone();
    commit_edge_group(ctx, &primary, direct)?;
    for (src, group) in delegated {
        let subject_caller = Caller::raw(src);
        commit_edge_group(ctx, &subject_caller, group)?;
    }
    Ok(())
}

fn commit_edge_group(
    ctx: &mut ApplyCtx<'_>,
    as_caller: &Caller,
    group: Vec<PlannedEdgeAction>,
) -> Result<(), String> {
    for chunk in group.chunks(CHUNK_EDGES) {
        let mut pre = Vec::with_capacity(chunk.len());
        let mut ops = Vec::with_capacity(chunk.len() * 2);
        for act in chunk {
            build_edge_ops(&as_caller.principal, act, &mut pre, &mut ops);
        }
        let meta = ctx.op_ids.next_meta();
        match ctx.store.commit_with_meta(&as_caller.principal, &pre, &ops, &meta) {
            Ok(_) => {
                ctx.writes += 1;
                for act in chunk {
                    ctx.record_edge_applied(act);
                }
            }
            Err(
                CommitError::PreconditionFailed(_)
                | CommitError::PermissionDenied(_)
                | CommitError::Vetoed { .. }
                | CommitError::Validation(_),
            ) => {
                for act in chunk {
                    commit_single_edge(ctx, as_caller, act.clone())?;
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn commit_single_edge(
    ctx: &mut ApplyCtx<'_>,
    as_caller: &Caller,
    mut act: PlannedEdgeAction,
) -> Result<(), String> {
    let dst_str = act.dst.as_str();
    if ctx.store.edge_list_kind(Some(&act.src), Some(&dst_str), Some(&act.old_kind))?.is_empty() {
        return Ok(());
    }
    if let Some(nk) = act.new_kind {
        if !ctx.store.edge_list_kind(Some(&act.src), Some(&dst_str), Some(nk))?.is_empty() {
            act.new_kind = None;
            act.deduplicated = true;
        }
    }
    let mut pre = Vec::with_capacity(1);
    let mut ops = Vec::with_capacity(2);
    build_edge_ops(&as_caller.principal, &act, &mut pre, &mut ops);
    let meta = ctx.op_ids.next_meta();
    match ctx.store.commit_with_meta(&as_caller.principal, &pre, &ops, &meta) {
        Ok(_) => {
            ctx.writes += 1;
            ctx.record_edge_applied(&act);
            Ok(())
        }
        Err(CommitError::PreconditionFailed(_)) => Ok(()),
        Err(CommitError::PermissionDenied(msg)) => {
            ctx.actions.skipped_permission_denied += 1;
            ctx.push_warning(format!(
                "permission denied on edge {} --[{}]--> {}: {msg}",
                act.src, act.old_kind, act.dst
            ));
            Ok(())
        }
        Err(e @ (CommitError::Vetoed { .. } | CommitError::Validation(_))) => {
            ctx.actions.skipped_hook_blocked += 1;
            ctx.push_warning(format!(
                "hook blocked edge {} --[{}]--> {}: {e}",
                act.src, act.old_kind, act.dst
            ));
            Ok(())
        }
        Err(e) => Err(e.to_string()),
    }
}

fn commit_node_cas<F>(ctx: &mut ApplyCtx<'_>, nid: &str, mut build: F) -> Result<bool, String>
where
    F: FnMut(&Node, &str, bool) -> Vec<CommitOp>,
{
    for _ in 0..MAX_CAS_RETRIES {
        let Some(cur) = ctx.store.node_get(nid)?.filter(|n| !n.deleted) else {
            return Ok(false);
        };
        let ops = build(&cur, ctx.caller_principal, ctx.is_privileged());
        if ops.is_empty() {
            return Ok(false);
        }
        let pre = [Precondition::NodeVersion { id: nid.to_string(), expected: cur.version }];
        let meta = ctx.op_ids.next_meta();
        match ctx.store.commit_with_meta(&ctx.caller.principal, &pre, &ops, &meta) {
            Ok(_) => {
                ctx.writes += 1;
                return Ok(true);
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(CommitError::PermissionDenied(msg)) => {
                ctx.actions.skipped_permission_denied += 1;
                ctx.push_warning(format!("permission denied on node '{nid}': {msg}"));
                return Ok(false);
            }
            Err(e @ (CommitError::Vetoed { .. } | CommitError::Validation(_))) => {
                ctx.actions.skipped_hook_blocked += 1;
                ctx.push_warning(format!("hook blocked node '{nid}': {e}"));
                return Ok(false);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("store_migrate node '{nid}' exceeded CAS retry budget"))
}

fn apply_node_fix(ctx: &mut ApplyCtx<'_>, fix: &PlannedNodeFix) -> Result<(), String> {
    // 1. Lossless integer-valued float `message.body.created_at` first (privileged-only so zero
    //    wakes) so subsequent tag ops pass `MessageGraphNode` schema validation.
    if fix.normalize_created_at.is_some() {
        if !ctx.is_privileged() {
            ctx.actions.skipped_permission_denied += 1;
            ctx.push_warning(format!(
                "message '{}' has float created_at; requires human or store caller for wake-free patch",
                fix.id
            ));
        } else if commit_node_cas(ctx, &fix.id, |cur, actor, _| {
            let Some(iv) = cur.body.get("created_at").and_then(exact_float_as_i64) else {
                return Vec::new();
            };
            vec![CommitOp::PatchNode {
                id: cur.id.clone(),
                patch: json!({
                    "created_at": iv,
                    "_consolidated_at_version": cur.version + 1,
                }),
                actor: actor.to_string(),
            }]
        })? {
            ctx.actions.float_timestamps_normalized += 1;
        }
    }

    // 2. Standard tag & status repairs (parked/circuit-open, orphan attention, multi-status, drift).
    let mut rm_parked = false;
    let mut rm_circuit = false;
    let mut rm_attn = 0usize;
    let mut fixed_ms = false;
    let mut fixed_mismatch = false;
    let applied = commit_node_cas(ctx, &fix.id, |cur, actor, privileged| {
        rm_parked = false;
        rm_circuit = false;
        rm_attn = 0;
        fixed_ms = false;
        fixed_mismatch = false;
        let mut to_remove = Vec::new();
        let terminal = cur.has_tag(STATUS_DONE_TAG) || cur.has_tag(STATUS_ARCHIVED_TAG);
        if fix.remove_parked && terminal && cur.has_tag(TAG_PARKED) {
            to_remove.push(TAG_PARKED.to_string());
            rm_parked = true;
        }
        if fix.remove_circuit_open && terminal && cur.has_tag(TAG_CIRCUIT_OPEN) {
            to_remove.push(TAG_CIRCUIT_OPEN.to_string());
            rm_circuit = true;
        }
        if !fix.remove_attention.is_empty() {
            let has_hw = cur.tags.iter().any(|t| is_human_wait_tag(t));
            let inbox = is_inbox_or_digest(&cur.tags);
            let mut valid: Vec<(AttentionReason, String)> = cur
                .tags
                .iter()
                .filter(|t| is_attention_tag(t))
                .filter_map(|t| validate_strict_attention_tag(t).ok().map(|r| (r, t.clone())))
                .collect();
            valid.sort_by_key(|(r, _)| *r);
            let mut kept = false;
            for (reason, tag) in valid {
                if (reason == AttentionReason::Stalled || inbox || has_hw) && !kept {
                    kept = true;
                } else {
                    to_remove.push(tag);
                    rm_attn += 1;
                }
            }
        }
        let keeps_status = cur.tags.iter().any(|t| {
            t.starts_with(STATUS_PREFIX) && !fix.remove_extra_status.contains(t)
        });
        if keeps_status {
            for t in &fix.remove_extra_status {
                if cur.has_tag(t) {
                    to_remove.push(t.clone());
                    fixed_ms = true;
                }
            }
        }
        let mut ops = Vec::new();
        if !to_remove.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: cur.id.clone(),
                tags: to_remove,
                actor: actor.to_string(),
            });
        }
        if let Some(ref st_tag) = fix.add_status {
            if !cur.has_tag(st_tag) {
                ops.push(CommitOp::AddTags {
                    id: cur.id.clone(),
                    tags: vec![st_tag.clone()],
                    actor: actor.to_string(),
                });
                fixed_mismatch = true;
            }
        }
        if let Some(ref want_st) = fix.patch_body_status {
            let want_tag = format!("{STATUS_PREFIX}{want_st}");
            if cur.has_tag(&want_tag)
                && cur.body.get("status").and_then(Value::as_str) != Some(want_st.as_str())
            {
                let mut patch = Map::new();
                patch.insert("status".into(), json!(want_st));
                if privileged {
                    let next_ver = cur.version + ops.len() as u64 + 1;
                    patch.insert("_consolidated_at_version".into(), json!(next_ver));
                }
                ops.push(CommitOp::PatchNode {
                    id: cur.id.clone(),
                    patch: Value::Object(patch),
                    actor: actor.to_string(),
                });
                fixed_mismatch = true;
            }
        }
        ops
    })?;
    if applied {
        ctx.actions.stale_terminal_parked_removed += usize::from(rm_parked);
        ctx.actions.stale_terminal_circuit_open_removed += usize::from(rm_circuit);
        ctx.actions.attention_tags_removed += rm_attn;
        ctx.actions.multi_status_fixed += usize::from(fixed_ms);
        ctx.actions.task_status_mismatch_fixed += usize::from(fixed_mismatch);
    }

    // 3. Malformed waiting:*/attention:* tags (only `store` may RemoveTags them in waiting.rs).
    if !fix.remove_malformed_waiting.is_empty() || !fix.remove_malformed_attention.is_empty() {
        if !ctx.is_store {
            ctx.actions.skipped_permission_denied +=
                fix.remove_malformed_waiting.len() + fix.remove_malformed_attention.len();
            ctx.push_warning(format!(
                "node '{}' carries malformed waiting:*/attention:* tags; requires 'store' caller to remove",
                fix.id
            ));
        } else {
            let mut rm_w = 0usize;
            let mut rm_a = 0usize;
            if commit_node_cas(ctx, &fix.id, |cur, actor, _| {
                rm_w = 0;
                rm_a = 0;
                let mut tags = Vec::new();
                for t in &fix.remove_malformed_waiting {
                    if cur.tags.contains(t) {
                        tags.push(t.clone());
                        rm_w += 1;
                    }
                }
                for t in &fix.remove_malformed_attention {
                    if cur.tags.contains(t) {
                        tags.push(t.clone());
                        rm_a += 1;
                    }
                }
                if tags.is_empty() {
                    Vec::new()
                } else {
                    vec![CommitOp::RemoveTags {
                        id: cur.id.clone(),
                        tags,
                        actor: actor.to_string(),
                    }]
                }
            })? {
                ctx.actions.malformed_waiting_tags_removed += rm_w;
                ctx.actions.malformed_attention_tags_removed += rm_a;
            }
        }
    }

    // 4. Colliding node-kind topic tags on `task` nodes (`<kind>` -> `topic:<kind>`).
    if !fix.colliding_kind_tags.is_empty() {
        let mut renamed = 0usize;
        if commit_node_cas(ctx, &fix.id, |cur, actor, _| {
            let present = colliding_task_topic_tags(cur);
            renamed = present.len();
            if present.is_empty() {
                return Vec::new();
            }
            let adds: Vec<String> = present
                .iter()
                .map(|t| format!("topic:{t}"))
                .filter(|t| !cur.has_tag(t))
                .collect();
            let mut ops = vec![CommitOp::RemoveTags {
                id: cur.id.clone(),
                tags: present,
                actor: actor.to_string(),
            }];
            if !adds.is_empty() {
                ops.push(CommitOp::AddTags {
                    id: cur.id.clone(),
                    tags: adds,
                    actor: actor.to_string(),
                });
            }
            ops
        })? {
            ctx.actions.colliding_kind_tags_normalized += renamed;
        }
    }
    Ok(())
}

fn resolve_migrate_cli_caller(
    store: &dyn StoreBackend,
    is_cfg_multi_user: bool,
    explicit_principal: Option<String>,
) -> Result<Caller, String> {
    let is_shared = is_cfg_multi_user || is_effective_multi_user_backend(store)?;
    let principal = match explicit_principal {
        Some(p) => p,
        None if is_shared => {
            return Err(
                "permission denied: --principal (or [identity].principal in config.toml) is \
                 required for shared/multi-user store migrations"
                    .into(),
            );
        }
        None => DEFAULT_HUMAN_PRINCIPAL.to_string(),
    };
    if is_shared {
        validate_multi_user_principal("principal", &principal).map_err(|e| e.to_string())?;
    }
    Caller::from_external(&principal)
}

/// Runs `impromptu-swarm migrate` against a Store target over `core::rpc` (defaults to
/// `--dry-run`; pass `--apply` to mutate) and returns the pretty-printed JSON receipt.
/// Standalone CLI entry point for `impromptu-swarm migrate <flags...>`. Validates `--help`, all CLI
/// flags, `[store]` / `[identity]` config, and multi-user `--principal` requirements fail-closed,
/// then refuses direct database opening without a host-injected [`PluginStoreHost`] (use
/// [`run_store_migrate_cli_with_host`] or the `store_migrate` tool).
pub fn run_store_migrate_cli(args: &[String]) -> Result<String, String> {
    run_store_migrate_cli_inner(args, None)
}

/// Host-injected CLI entry point for `impromptu-swarm migrate <flags...>` (defaults to `--dry-run`;
/// pass `--apply` to mutate) returning the pretty-printed JSON receipt.
pub fn run_store_migrate_cli_with_host(
    args: &[String],
    host: &dyn PluginStoreHost,
) -> Result<String, String> {
    run_store_migrate_cli_inner(args, Some(host))
}

fn run_store_migrate_cli_inner(
    args: &[String],
    host: Option<&dyn PluginStoreHost>,
) -> Result<String, String> {
    let mut store_target: Option<String> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut principal_arg: Option<String> = None;
    let mut dry_run = true;
    let mut backup_path: Option<String> = None;
    let mut preserve_legacy = false;
    let mut max_violations: Option<usize> = None;
    let mut ts_out: Option<PathBuf> = None;

    let next_val = |args: &[String], idx: &mut usize, flag: &str| -> Result<String, String> {
        *idx += 1;
        args.get(*idx)
            .cloned()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("{flag} requires a non-empty value"))
    };
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_target = Some(next_val(args, &mut i, "--store")?),
            "--config" => config_path = Some(PathBuf::from(next_val(args, &mut i, "--config")?)),
            "--principal" => principal_arg = Some(next_val(args, &mut i, "--principal")?),
            "--apply" => dry_run = false,
            "--dry-run" => dry_run = true,
            "--backup-path" => backup_path = Some(next_val(args, &mut i, "--backup-path")?),
            "--preserve-legacy-change-fields" => preserve_legacy = true,
            "--max-violations" => {
                let raw = next_val(args, &mut i, "--max-violations")?;
                let n = raw
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --max-violations '{raw}': {e}"))?;
                max_violations = Some(n);
            }
            "--edge-timestamps-out" => {
                ts_out = Some(PathBuf::from(next_val(args, &mut i, "--edge-timestamps-out")?));
            }
            "-h" | "--help" => {
                return Ok(
                    "Usage: impromptu-swarm migrate [--store <PATH>] [--config <PATH>] \
                     [--principal <ID>] [--dry-run|--apply] [--backup-path <PATH>] \
                     [--preserve-legacy-change-fields] [--max-violations <N>] \
                     [--edge-timestamps-out <PATH>]"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown migrate flag '{other}' (try --help)")),
        }
        i += 1;
    }

    let cfg_path = crate::local_io::resolve_config_path(config_path.as_deref());
    let target = store_target.unwrap_or_else(|| {
        crate::store_config::resolve_default_store_db_path(None).to_string_lossy().into_owned()
    });
    let identity_principal = crate::store_config::read_identity_principal(cfg_path.as_deref())?;
    let is_cfg_multi_user = crate::waiting::is_multi_user_config_path(cfg_path.as_deref());
    let explicit_principal = principal_arg.or(identity_principal);
    if is_cfg_multi_user {
        let Some(ref raw_p) = explicit_principal else {
            return Err(
                "permission denied: --principal (or [identity].principal in config.toml) is \
                 required for shared/multi-user store migrations"
                    .into(),
            );
        };
        validate_multi_user_principal("principal", raw_p).map_err(|e| e.to_string())?;
        let _ = Caller::from_external(raw_p)?;
    }
    let opened: std::sync::Arc<dyn StoreBackend> =
        if impromptu_core::state::is_noop_target(&target) {
            crate::store_host::noop_store_backend()
        } else {
            let parsed_target =
                StoreTarget::parse(&target).map_err(|e| redact_uri_passwords_in_text(&e))?;
            let Some(host) = host else {
                return Err(
                    "permission denied: standalone impromptu-swarm migrate has no direct database \
                     access; invoke via a host-injected PluginStoreHost \
                     (run_store_migrate_cli_with_host) or the store_migrate RPC tool"
                        .into(),
                );
            };
            host.open_from_config(&parsed_target, cfg_path.as_deref())
                .map_err(|e| redact_uri_passwords_in_text(&e))?
        };
    let caller = resolve_migrate_cli_caller(opened.as_ref(), is_cfg_multi_user, explicit_principal)?;
    let store = opened;
    let reg = default_audit_registry(store.as_ref());
    let (mut resp, timestamps) = migrate_store_graph_with_registry(
        store.as_ref(),
        &caller,
        StoreMigrateReq {
            store: None,
            dry_run: Some(dry_run),
            backup_path,
            preserve_legacy_change_fields: Some(preserve_legacy),
            max_violations,
        },
        &reg,
    )?;
    if let Some(ref out_path) = ts_out {
        if !dry_run {
            if !timestamps.is_empty() || !out_path.exists() {
                let bytes = serde_json::to_vec_pretty(&timestamps).map_err(|e| e.to_string())?;
                crate::local_io::write_file_atomic(out_path, &bytes)?;
                resp.preconditions.edge_timestamps_out =
                    Some(out_path.to_string_lossy().into_owned());
            } else {
                resp.warnings.push(format!(
                    "preserved existing '{}' because zero edges were rewritten on this run",
                    out_path.display()
                ));
            }
        }
    }
    serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use impromptu_store::Store;
    use super::*;
    use crate::channel_consolidate::{consolidate_main_channel, consolidate_main_channel_as};
    use impromptu_core::state::{
        ColSpec, ColType, CommitResult, SqlVal, StoreBackend, StoreSubscription, TableSchema,
        TableSpec,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::MemoryBackend;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub(crate) struct ProbeState {
        pub(crate) store_meta_reads: usize,
        pub(crate) store_members_queries: usize,
        pub(crate) store_members_gets: usize,
        pub(crate) ddl_tables: Vec<String>,
        pub(crate) store_members_err: Option<String>,
    }

    impl ProbeState {
        pub(crate) fn reset_counts(&mut self) {
            self.store_meta_reads = 0;
            self.store_members_queries = 0;
            self.store_members_gets = 0;
            self.ddl_tables.clear();
        }

        pub(crate) fn store_members_reads(&self) -> usize {
            self.store_members_queries + self.store_members_gets
        }
    }

    pub(crate) struct TenancyProbeBackend {
        inner: MemoryBackend,
        pub(crate) state: Mutex<ProbeState>,
    }

    impl TenancyProbeBackend {
        pub(crate) fn new_unhooked() -> (Arc<Self>, Store) {
            let probe = Arc::new(Self {
                inner: MemoryBackend::new(),
                state: Mutex::new(ProbeState::default()),
            });
            let backend: Arc<dyn StoreBackend> = probe.clone();
            (probe, Store::from_backend_unhooked(backend))
        }

        pub(crate) fn ensure_empty_store_members(&self) {
            self.inner
                .ensure_table_spec(&store_members_spec())
                .expect("ensure store_members");
        }

        pub(crate) fn seed_member(&self, principal: &str, role: &str, status: &str) {
            self.ensure_empty_store_members();
            self.inner
                .commit(
                    &[],
                    &[CommitOp::TablePut {
                        actor: "store".into(),
                        table: "store_members".into(),
                        pk: SqlVal::Text(principal.into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text(principal.into())),
                            ("role".into(), SqlVal::Text(role.into())),
                            ("status".into(), SqlVal::Text(status.into())),
                        ]),
                        silent: false,
                    }],
                )
                .expect("seed store_members row");
        }

        pub(crate) fn set_store_members_err(&self, err: Option<&str>) {
            self.state.lock().unwrap().store_members_err = err.map(str::to_string);
        }

        pub(crate) fn reset_counts(&self) {
            self.state.lock().unwrap().reset_counts();
        }

        fn inspect_read(&self, req: &StoreRead) -> Result<(), String> {
            match req {
                StoreRead::Node { id } if id == STORE_META_NODE_ID => {
                    self.state.lock().unwrap().store_meta_reads += 1;
                }
                StoreRead::TableQuery { table, .. } if table == "store_members" => {
                    let mut st = self.state.lock().unwrap();
                    st.store_members_queries += 1;
                    if let Some(ref err) = st.store_members_err {
                        return Err(err.clone());
                    }
                }
                StoreRead::TableGet { table, .. } if table == "store_members" => {
                    let mut st = self.state.lock().unwrap();
                    st.store_members_gets += 1;
                    if let Some(ref err) = st.store_members_err {
                        return Err(err.clone());
                    }
                }
                StoreRead::Snapshot { reads } => {
                    for sub in reads {
                        self.inspect_read(sub)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
    }

    impl StoreBackend for TenancyProbeBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.state.lock().unwrap().ddl_tables.push(schema.name.to_string());
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.state.lock().unwrap().ddl_tables.push(spec.name.clone());
            self.inner.ensure_table_spec(spec)
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }

        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inspect_read(&req)?;
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inspect_read(&req)?;
            self.inner.try_read_table_spec(spec, req)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }

        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    fn store_members_spec() -> TableSpec {
        TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        }
    }

    #[test]
    fn resolve_migrate_cli_caller_uses_effective_tenancy_and_short_circuits() {
        let (probe, store) = TenancyProbeBackend::new_unhooked();

        // SingleUser with absent, then empty, store_members falls back to human:owner with 0 DDL.
        for with_empty_table in [false, true] {
            if with_empty_table {
                probe.ensure_empty_store_members();
            }
            probe.reset_counts();
            let caller = resolve_migrate_cli_caller(&store, false, None).unwrap();
            assert_eq!(caller.principal, DEFAULT_HUMAN_PRINCIPAL);
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_members_reads(), 1);
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // Populated store_members with store:meta unset enforces multi-user caller rules.
        probe.seed_member("human:alice", "owner", "active");
        assert!(!store.is_multi_user().unwrap());
        let err_missing = resolve_migrate_cli_caller(&store, false, None).unwrap_err();
        assert!(
            err_missing.contains("permission denied") && err_missing.contains("--principal"),
            "{err_missing}"
        );
        for bad in [DEFAULT_HUMAN_PRINCIPAL, "human", "Human"] {
            let err =
                resolve_migrate_cli_caller(&store, false, Some(bad.to_string())).unwrap_err();
            assert!(err.contains("permission denied"), "{bad}: {err}");
        }
        let ok = resolve_migrate_cli_caller(&store, false, Some("human:alice".into())).unwrap();
        assert_eq!(ok.principal, "human:alice");

        // Unreadable store_members with store:meta unset fails closed (never defaults to owner).
        for fault in ["permission denied: store_members restricted", "backend read failure"] {
            probe.set_store_members_err(Some(fault));
            for principal in [None, Some(DEFAULT_HUMAN_PRINCIPAL.to_string())] {
                let err = resolve_migrate_cli_caller(&store, false, principal).unwrap_err();
                assert!(err.contains(fault), "{err}");
            }
        }

        // Config-declared multi-user short-circuits with 0 store:meta and 0 store_members reads.
        probe.reset_counts();
        let cfg_missing = resolve_migrate_cli_caller(&store, true, None).unwrap_err();
        assert!(cfg_missing.contains("permission denied"), "{cfg_missing}");
        let cfg_ok = resolve_migrate_cli_caller(&store, true, Some("human:alice".into())).unwrap();
        assert_eq!(cfg_ok.principal, "human:alice");
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_meta_reads, 0);
            assert_eq!(st.store_members_reads(), 0);
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // store:meta multi_user short-circuits with 0 store_members reads even when denied.
        store.set_multi_user(true).unwrap();
        probe.reset_counts();
        let meta_ok =
            resolve_migrate_cli_caller(&store, false, Some("human:alice".into())).unwrap();
        assert_eq!(meta_ok.principal, "human:alice");
        let meta_owner =
            resolve_migrate_cli_caller(&store, false, Some(DEFAULT_HUMAN_PRINCIPAL.into()))
                .unwrap_err();
        assert!(meta_owner.contains("permission denied"), "{meta_owner}");
        let st = probe.state.lock().unwrap();
        assert_eq!(st.store_members_reads(), 0);
        assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
    }

    #[test]
    fn consolidate_main_channel_as_uses_effective_tenancy_and_probes_once() {
        let (probe, store) = TenancyProbeBackend::new_unhooked();
        let alice = Caller::human("alice").unwrap();
        let owner = Caller::raw(DEFAULT_HUMAN_PRINCIPAL);

        // SingleUser absent and empty store_members: each path probes store_members once, 0 DDL.
        for with_empty_table in [false, true] {
            if with_empty_table {
                probe.ensure_empty_store_members();
            }
            for candidate in [
                store.clone(),
                store.clone().with_caller(alice.clone()),
                store.clone().with_caller(Caller::agent("w1").unwrap()),
            ] {
                probe.reset_counts();
                consolidate_main_channel(&candidate).unwrap();
                let st = probe.state.lock().unwrap();
                assert_eq!(st.store_members_reads(), 1);
                assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
            }
            probe.reset_counts();
            consolidate_main_channel_as(&store, &owner).unwrap();
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_members_reads(), 1);
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // Populated store_members with store:meta unset rejects human:owner and bare human.
        probe.seed_member("human:alice", "owner", "active");
        assert!(!store.is_multi_user().unwrap());
        for bad in [DEFAULT_HUMAN_PRINCIPAL, "human", "Human"] {
            probe.reset_counts();
            let err = consolidate_main_channel_as(&store, &Caller::raw(bad)).unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{bad}: {err:?}");
            assert_eq!(probe.state.lock().unwrap().store_members_reads(), 1);
        }
        probe.reset_counts();
        consolidate_main_channel_as(&store, &alice).unwrap();
        assert_eq!(probe.state.lock().unwrap().store_members_reads(), 1);

        probe.reset_counts();
        consolidate_main_channel(&store.clone().with_caller(alice.clone())).unwrap();
        assert_eq!(probe.state.lock().unwrap().store_members_reads(), 1);

        probe.reset_counts();
        consolidate_main_channel(&store.clone().with_caller(Caller::agent("w1").unwrap())).unwrap();
        assert_eq!(probe.state.lock().unwrap().store_members_reads(), 1);

        // Unreadable store_members with store:meta unset fails closed.
        for fault in ["permission denied: store_members restricted", "backend read failure"] {
            probe.set_store_members_err(Some(fault));
            for caller in [&owner, &alice] {
                let err = consolidate_main_channel_as(&store, caller).unwrap_err();
                assert!(
                    matches!(&err, CommitError::Backend(msg) if msg.contains(fault)),
                    "{err:?}"
                );
            }
        }

        // store:meta multi_user short-circuits with 0 store_members reads even when denied.
        store.set_multi_user(true).unwrap();
        probe.reset_counts();
        consolidate_main_channel_as(&store, &alice).unwrap();
        assert_eq!(probe.state.lock().unwrap().store_members_reads(), 0);
        let err = consolidate_main_channel_as(&store, &owner).unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
        assert_eq!(probe.state.lock().unwrap().store_members_reads(), 0);
    }
}
