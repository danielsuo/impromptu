//! Automatic, idempotent, zero-LLM-token DAG unlock & recovery reconciler
//! for [`crate::task_dispatch::TaskDispatcher`].
//!
//! Runs immediately on dispatcher boot (after persisted-child and role-slot
//! reconciliation), immediately when a pause, circuit breaker, quota, pool, or
//! host-resource block clears, and on a bounded periodic cadence.

use crate::actors::{actor_get, canonical_actor_id, is_peer_runtime_actor, strip_agent_prefix};
use crate::checkpoint::extract_submitted_change_id;
use crate::dedup::TAG_SUPERSEDED;
use crate::edges::{
    dependency_pair, is_task_prereq_resolved, is_task_prereq_verified_submitted,
    requires_promoted_prereqs, EDGE_KIND_RELATES_TO, EDGE_KIND_STEP_OF, EDGE_KIND_SUBTASK_OF,
    EVENT_TASK_UNBLOCKED,
};
use crate::host_placement::HOST_PLACEMENT_NAME;
use crate::path_locks::patterns_overlap;
use crate::review_gate::EVENT_REVIEW_CHANGES_REQUESTED;
use crate::role_pool::{
    role_pool_control_from_nodes, PoolBinding, ResolvedRolePool, RolePoolControlState,
    EVENT_ROLE_POOL_RESUMED, EVENT_ROLE_POOL_STOPPED, STATE_ROLE_POOL_STOPPED_NODE_ID,
};
use crate::spare_quota::{QuotaScaleState, EVENT_TRACE_QUOTA_SCALE_CHANGED};
use crate::spawn::SpawnHandle;
use crate::store_util::{has_tag, status_of};
use crate::task_dispatch::{
    active_model_cooldowns, extract_task_file_scopes, is_quota_state_node, is_task_hard_terminal,
    is_task_user_stopped, lock_node_id_for_task, pool_effective_quota_cap, preserve_node_owner,
    replace_status_tag, select_claim_pool, task_amend_reviewed_task_id, task_is_diff_amend_fix,
    task_is_dispatch_eligible, task_is_p0, task_is_parked, task_is_terminal_done_resolved,
    DispatchLedger, DispatchSweepReport, TaskDispatchConfig, EVENT_QUOTA_CLEARED,
    EVENT_TASK_DISPATCH_PAUSE, EVENT_TASK_DISPATCH_RESUME, MAX_TASK_DEPTH,
    STATE_TASK_DISPATCH_PAUSE, STATE_TASK_DISPATCH_STATE, TAG_CIRCUIT_OPEN, TAG_PARKED, TAG_TASK,
};
use crate::task_shepherd::is_same_actor;
use crate::tool_access_wait::{task_has_pending_tool_access, EVENT_TOOL_ACCESS_RESOLVED};
use crate::waiting::is_human_wait_tag;
use impromptu_core::Event;
use impromptu_store::{
    opt_trimmed_str, watcher::truncate_preview_chars, Caller, CommitError, CommitOp, Edge, Node,
    Precondition, Store, StoreEvent, STORE_PRINCIPAL,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// Store event emitted to `escalation_target` (default `role:lead`) when idle
/// dispatch capacity remains alongside residual non-automatic DAG bottlenecks.
pub const EVENT_DAG_RECONCILE: &str = "task_dispatch.dag_reconcile";
/// `payload.source` attached to [`EVENT_DAG_RECONCILE`] and local fallback wakes.
pub const DAG_RECONCILE_SOURCE: &str = "task_dispatch:dag_reconcile";
/// Prefix placed on consolidated DAG reconciliation digest prompts.
pub const DAG_RECONCILE_PREFIX: &str = "[dag_reconcile]";

pub const DEFAULT_DAG_RECONCILE_INTERVAL_SECS: u64 = 300;
pub const MAX_DAG_RECONCILE_INTERVAL_SECS: u64 = 86_400;
pub const DEFAULT_DAG_RECONCILE_WAKE_COOLDOWN_SECS: u64 = 3_600;
pub const MAX_DAG_RECONCILE_WAKE_COOLDOWN_SECS: u64 = 604_800;
pub const DEFAULT_MIN_FREE_DISK_MIB: u64 = 256;
pub const DEFAULT_MIN_FREE_MEM_MIB: u64 = 256;
pub const MAX_RESOURCE_FLOOR_MIB: u64 = 1_048_576;

const MIB: u64 = 1_024 * 1_024;
const DEFAULT_PEEL_THRESHOLD: u32 = 2;
const DEFAULT_OVERSIZED_SCOPE_COUNT: usize = 20;
const MAX_DIGEST_ITEMS: usize = 16;
const MAX_DIGEST_TASK_IDS: usize = 64;
const MAX_DETAIL_CHARS: usize = 120;
const MAX_TITLE_CHARS: usize = 96;
const PEEL_EVENT_TAIL: u64 = 2_048;
const TAG_TASK_CONTAINER: &str = "task:container";
const TAG_SIZE_XL: &str = "size:xl";
const BATCH_PEELED_SUFFIX: &str = ".batch.peeled";
const AUTO_PARKED_STAGES: &[&str] = &["dispatch", "submit", "canary", "promote", "review"];
const ERROR_BODY_KEYS: &[&str] = &[
    "last_promote_error",
    "last_canary_error",
    "last_submit_error",
    "last_dispatch_error",
];

fn default_true() -> bool {
    true
}
fn default_interval_secs() -> u64 {
    DEFAULT_DAG_RECONCILE_INTERVAL_SECS
}
fn default_wake_cooldown_secs() -> u64 {
    DEFAULT_DAG_RECONCILE_WAKE_COOLDOWN_SECS
}
fn default_min_free_disk_mib() -> u64 {
    DEFAULT_MIN_FREE_DISK_MIB
}
fn default_min_free_mem_mib() -> u64 {
    DEFAULT_MIN_FREE_MEM_MIB
}

/// Configuration under `[swarm.task_dispatch.dag_reconcile]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DagReconcileConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
    #[serde(default = "default_wake_cooldown_secs")]
    pub wake_cooldown_secs: u64,
    /// Minimum free disk space (MiB) required to admit new dispatches (`0` disables).
    #[serde(default = "default_min_free_disk_mib")]
    pub min_free_disk_mib: u64,
    /// Minimum available memory (MiB) required to admit new dispatches (`0` disables).
    #[serde(default = "default_min_free_mem_mib")]
    pub min_free_mem_mib: u64,
}

impl Default for DagReconcileConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: DEFAULT_DAG_RECONCILE_INTERVAL_SECS,
            wake_cooldown_secs: DEFAULT_DAG_RECONCILE_WAKE_COOLDOWN_SECS,
            min_free_disk_mib: DEFAULT_MIN_FREE_DISK_MIB,
            min_free_mem_mib: DEFAULT_MIN_FREE_MEM_MIB,
        }
    }
}

impl DagReconcileConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_DAG_RECONCILE_INTERVAL_SECS).contains(&self.interval_secs) {
            return Err(format!(
                "task_dispatch.dag_reconcile.interval_secs must be in 1..={MAX_DAG_RECONCILE_INTERVAL_SECS}"
            ));
        }
        if !(1..=MAX_DAG_RECONCILE_WAKE_COOLDOWN_SECS).contains(&self.wake_cooldown_secs) {
            return Err(format!(
                "task_dispatch.dag_reconcile.wake_cooldown_secs must be in 1..={MAX_DAG_RECONCILE_WAKE_COOLDOWN_SECS}"
            ));
        }
        if self.min_free_disk_mib > MAX_RESOURCE_FLOOR_MIB {
            return Err(format!(
                "task_dispatch.dag_reconcile.min_free_disk_mib must be <= {MAX_RESOURCE_FLOOR_MIB}"
            ));
        }
        if self.min_free_mem_mib > MAX_RESOURCE_FLOOR_MIB {
            return Err(format!(
                "task_dispatch.dag_reconcile.min_free_mem_mib must be <= {MAX_RESOURCE_FLOOR_MIB}"
            ));
        }
        Ok(())
    }

    fn interval_ms(&self) -> i64 {
        i64::try_from(self.interval_secs.saturating_mul(1_000)).unwrap_or(i64::MAX)
    }

    fn wake_cooldown_ms(&self) -> i64 {
        i64::try_from(self.wake_cooldown_secs.saturating_mul(1_000)).unwrap_or(i64::MAX)
    }
}

/// Host disk/memory headroom reading used to gate automatic worker admission.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub free_disk_bytes: Option<u64>,
    pub free_mem_bytes: Option<u64>,
    pub probe_error: Option<String>,
}

/// Pluggable host resource probe (defaults to [`SystemResourceProbe`]).
pub trait ResourceProbe: Send + Sync {
    fn sample(&self, state_dir: Option<&Path>) -> ResourceSnapshot;
}

/// Default zero-subprocess OS probe (`statvfs` on Unix, `/proc/meminfo` on Linux).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemResourceProbe;

impl ResourceProbe for SystemResourceProbe {
    fn sample(&self, state_dir: Option<&Path>) -> ResourceSnapshot {
        let mut free_disk_bytes: Option<u64> = None;
        let mut probe_error: Option<String> = None;
        let tmp = std::env::temp_dir();
        for candidate in state_dir.into_iter().chain(std::iter::once(tmp.as_path())) {
            match sample_free_disk_bytes(candidate) {
                Ok(Some(bytes)) => {
                    free_disk_bytes = Some(free_disk_bytes.map_or(bytes, |cur| cur.min(bytes)));
                }
                Ok(None) => {}
                Err(err) => {
                    if probe_error.is_none() {
                        probe_error = Some(err);
                    }
                }
            }
        }
        ResourceSnapshot {
            free_disk_bytes,
            free_mem_bytes: sample_free_mem_bytes(),
            probe_error,
        }
    }
}

#[cfg(unix)]
fn sample_free_disk_bytes(path: &Path) -> Result<Option<u64>, String> {
    let Some(existing) = path.ancestors().find(|a| !a.as_os_str().is_empty() && a.exists()) else {
        return Ok(None);
    };
    match nix::sys::statvfs::statvfs(existing) {
        Ok(stat) => {
            let unit = if stat.fragment_size() > 0 {
                u128::from(stat.fragment_size())
            } else {
                u128::from(stat.block_size())
            };
            if u128::from(stat.blocks()) == 0 || unit == 0 {
                return Ok(None);
            }
            let avail = u128::from(stat.blocks_available()).saturating_mul(unit);
            Ok(Some(u64::try_from(avail).unwrap_or(u64::MAX)))
        }
        Err(nix::errno::Errno::ENOSPC) => {
            Err("ENOSPC: no space left on device".to_string())
        }
        Err(nix::errno::Errno::ENOMEM) => Err("ENOMEM: cannot allocate memory".to_string()),
        Err(_) => Ok(None),
    }
}

#[cfg(not(unix))]
fn sample_free_disk_bytes(_path: &Path) -> Result<Option<u64>, String> {
    Ok(None)
}

#[cfg(target_os = "linux")]
fn sample_free_mem_bytes() -> Option<u64> {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|raw| parse_mem_available_bytes(&raw))
}

#[cfg(not(target_os = "linux"))]
fn sample_free_mem_bytes() -> Option<u64> {
    None
}

/// Parses `MemAvailable:` (KiB) from Linux `/proc/meminfo` contents into bytes.
pub fn parse_mem_available_bytes(raw: &str) -> Option<u64> {
    for line in raw.lines() {
        let Some(rest) = line.trim_start().strip_prefix("MemAvailable:") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let val = parts.next()?.parse::<u64>().ok()?;
        return match parts.next() {
            None | Some("kB") | Some("KiB") => Some(val.saturating_mul(1_024)),
            Some("B") => Some(val),
            _ => None,
        };
    }
    None
}

/// Evaluated host-resource admission verdict for one dispatch sweep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResourceAdmission {
    pub allowed: bool,
    pub reason: Option<String>,
    pub free_disk_mib: Option<u64>,
    pub free_mem_mib: Option<u64>,
}

impl ResourceAdmission {
    pub(crate) fn open() -> Self {
        Self { allowed: true, reason: None, free_disk_mib: None, free_mem_mib: None }
    }

    pub(crate) fn evaluate(snapshot: &ResourceSnapshot, cfg: &DagReconcileConfig) -> Self {
        if !cfg.enabled {
            return Self::open();
        }
        let free_disk_mib = snapshot.free_disk_bytes.map(|b| b / MIB);
        let free_mem_mib = snapshot.free_mem_bytes.map(|b| b / MIB);
        let mut reasons = Vec::new();
        if let Some(err) = opt_trimmed_str(snapshot.probe_error.as_deref()) {
            reasons.push(clean_single_line(err, MAX_DETAIL_CHARS));
        }
        if cfg.min_free_disk_mib > 0 {
            if let Some(avail) = snapshot.free_disk_bytes {
                if avail < cfg.min_free_disk_mib.saturating_mul(MIB) {
                    reasons.push(format!(
                        "low free disk ({} MiB < {} MiB)",
                        avail / MIB,
                        cfg.min_free_disk_mib
                    ));
                }
            }
        }
        if cfg.min_free_mem_mib > 0 {
            if let Some(avail) = snapshot.free_mem_bytes {
                if avail < cfg.min_free_mem_mib.saturating_mul(MIB) {
                    reasons.push(format!(
                        "low available memory ({} MiB < {} MiB)",
                        avail / MIB,
                        cfg.min_free_mem_mib
                    ));
                }
            }
        }
        let reason = (!reasons.is_empty()).then(|| reasons.join("; "));
        Self { allowed: reason.is_none(), reason, free_disk_mib, free_mem_mib }
    }
}

fn contains_os_error(low: &str, code: &str) -> bool {
    let needle = format!("os error {code}");
    low.match_indices(&needle).any(|(idx, _)| {
        !low.as_bytes()
            .get(idx + needle.len())
            .is_some_and(u8::is_ascii_digit)
    })
}

/// Returns `true` when `err` indicates host disk/memory exhaustion (`ENOSPC`/`ENOMEM`).
pub fn is_resource_exhaustion_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    contains_os_error(&low, "28")
        || contains_os_error(&low, "12")
        || [
            "enospc",
            "no space left on device",
            "disk full",
            "storage full",
            "enomem",
            "cannot allocate memory",
            "out of memory",
        ]
        .iter()
        .any(|needle| low.contains(needle))
}

fn is_transient_outage_text(raw: &str) -> bool {
    if is_resource_exhaustion_error(raw) {
        return true;
    }
    let low = raw.to_ascii_lowercase();
    [
        "http 429",
        "status 429",
        "rate_limit",
        "quota_cooldown",
        "quota cooldown",
        "resource_exhausted",
        "timed out",
        "timeout",
        "connection reset",
        "temporarily unavailable",
        "supervisor restart",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchDeferral {
    PoolCap,
    Cooldown,
    Resource,
}

pub(crate) fn classify_transient_veto(err: &str) -> Option<DispatchDeferral> {
    if is_resource_exhaustion_error(err) {
        return Some(DispatchDeferral::Resource);
    }
    let low = err.to_ascii_lowercase();
    if low.contains("pool cap exceeded")
        || low.contains("model_pool_caps exceeded")
        || low.contains("model_pool_caps global limit exceeded")
        || (low.contains(HOST_PLACEMENT_NAME) && low.contains("at capacity"))
        || (low.contains("max child agents (") && low.contains(") reached"))
        || low.contains("supervisor is shutting down")
    {
        return Some(DispatchDeferral::PoolCap);
    }
    if low.contains("http 429")
        || low.contains("status 429")
        || low.contains("rate_limit")
        || low.contains("quota_cooldown")
        || low.contains("quota cooldown")
        || low.contains("resource_exhausted")
    {
        return Some(DispatchDeferral::Cooldown);
    }
    None
}

// --- Shared pure DAG & dispatch-event helpers (moved out of task_dispatch.rs) ---

pub(crate) fn task_has_human_wait(node: &Node) -> bool {
    node.tags.iter().any(|t| is_human_wait_tag(t))
}

fn has_open_decision(body: &Value) -> bool {
    body.get("decision").is_some_and(|v| !v.is_null())
}

fn is_container_node(node: &Node, container_ids: &HashSet<&str>) -> bool {
    container_ids.contains(node.id.as_str())
        || has_tag(&node.tags, TAG_TASK_CONTAINER)
        || node.body.get("rollup").is_some_and(|v| !v.is_null())
}

fn blocked_kind_str(node: &Node) -> Option<String> {
    opt_trimmed_str(node.body.get("blocked_kind").and_then(Value::as_str))
        .map(str::to_ascii_lowercase)
}

pub(crate) fn container_task_ids<'a>(
    edges: &'a [Edge],
    node_map: &HashMap<&str, &Node>,
) -> HashSet<&'a str> {
    let mut parents = HashSet::new();
    for e in edges {
        let kind = e.kind.trim();
        if kind != EDGE_KIND_SUBTASK_OF && kind != EDGE_KIND_STEP_OF {
            continue;
        }
        let Some(dst_id) = e.dst.trim().strip_prefix("node:").map(str::trim) else {
            continue;
        };
        if dst_id.is_empty() {
            continue;
        }
        let src_id = e.src.trim();
        if node_map
            .get(src_id)
            .is_some_and(|child| !child.deleted && !has_tag(&child.tags, TAG_SUPERSEDED))
        {
            parents.insert(dst_id);
        }
    }
    parents
}

/// Returns `true` when prerequisite `node` satisfies dispatch for a dependent
/// whose effective `requires:promoted` flag is `requires_promoted`.
pub(crate) fn is_prereq_resolved_for_dispatch(node: &Node, requires_promoted: bool) -> bool {
    is_task_prereq_resolved(node, requires_promoted)
}

pub(crate) fn tasks_paused_by_active_amend(nodes: &[Node], edges: &[Edge]) -> HashSet<String> {
    let mut paused = HashSet::new();
    let mut active_amend_without_target: HashSet<&str> = HashSet::new();
    for n in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
        if !task_is_diff_amend_fix(&n.tags, &n.body) {
            continue;
        }
        let st = status_of(&n.tags, &n.body).unwrap_or_else(|| "todo".into());
        if is_task_hard_terminal(&st) {
            continue;
        }
        if let Some(rt) = task_amend_reviewed_task_id(&n.body) {
            if rt != n.id {
                paused.insert(rt.to_string());
            }
        } else {
            active_amend_without_target.insert(n.id.as_str());
        }
    }
    if !active_amend_without_target.is_empty() {
        for e in edges {
            if e.kind.trim() != EDGE_KIND_RELATES_TO {
                continue;
            }
            let src = e.src.trim();
            if !active_amend_without_target.contains(src) {
                continue;
            }
            if let Some(dst) = e.dst.trim().strip_prefix("node:").map(str::trim) {
                if !dst.is_empty() && dst != src {
                    paused.insert(dst.to_string());
                }
            }
        }
    }
    paused
}

/// Collects `(lineage_ids, requires_promoted)` for `task_id` and its ancestors
/// up to `MAX_TASK_DEPTH` hops so an ancestor's `requires:promoted` tag gates
/// direct and inherited prerequisites alike.
fn collect_lineage<'a>(
    task_id: &'a str,
    edges: &'a [Edge],
    node_map: &HashMap<&str, &Node>,
) -> (HashSet<&'a str>, bool) {
    let mut visited: HashSet<&'a str> = HashSet::new();
    let mut frontier: Vec<(&'a str, usize)> = vec![(task_id, 0)];
    let mut requires_promoted = false;
    while let Some((cur_id, depth)) = frontier.pop() {
        if !visited.insert(cur_id) {
            continue;
        }
        if !requires_promoted {
            if let Some(n) = node_map.get(cur_id).copied() {
                if !n.deleted && has_tag(&n.tags, TAG_TASK) {
                    requires_promoted = requires_promoted_prereqs(&n.tags);
                }
            }
        }
        if depth < MAX_TASK_DEPTH {
            for e in edges {
                let kind = e.kind.trim();
                if (kind == EDGE_KIND_SUBTASK_OF || kind == EDGE_KIND_STEP_OF)
                    && e.src.trim() == cur_id
                {
                    if let Some(parent) = e.dst.trim().strip_prefix("node:").map(str::trim) {
                        if !parent.is_empty() && node_map.contains_key(parent) {
                            frontier.push((parent, depth + 1));
                        }
                    }
                }
            }
        }
    }
    (visited, requires_promoted)
}

fn unresolved_prereqs_for(
    task_id: &str,
    edges: &[Edge],
    node_map: &HashMap<&str, &Node>,
) -> (BTreeSet<String>, bool) {
    let (lineage, requires_promoted) = collect_lineage(task_id, edges, node_map);
    let mut unresolved = BTreeSet::new();
    for e in edges {
        let Some((dep, prereq)) = dependency_pair(&e.src, &e.dst, &e.kind) else {
            continue;
        };
        if !lineage.contains(dep.as_str()) {
            continue;
        }
        let resolved = node_map
            .get(prereq.as_str())
            .copied()
            .is_some_and(|n| is_prereq_resolved_for_dispatch(n, requires_promoted));
        if !resolved {
            unresolved.insert(prereq);
        }
    }
    (unresolved, requires_promoted)
}

pub(crate) fn has_incomplete_deps(
    task_id: &str,
    edges: &[Edge],
    node_map: &HashMap<&str, &Node>,
) -> bool {
    let (lineage, requires_promoted) = collect_lineage(task_id, edges, node_map);
    edges.iter().any(|e| {
        let Some((dep, prereq)) = dependency_pair(&e.src, &e.dst, &e.kind) else {
            return false;
        };
        lineage.contains(dep.as_str())
            && !node_map
                .get(prereq.as_str())
                .copied()
                .is_some_and(|n| is_prereq_resolved_for_dispatch(n, requires_promoted))
    })
}

pub(crate) fn is_relevant_dispatch_event(ev: &StoreEvent) -> bool {
    if ev.kind == EVENT_DAG_RECONCILE {
        return false;
    }
    let bare_target = ev.target.strip_prefix("node:").unwrap_or(&ev.target);
    if ev.kind == EVENT_TASK_DISPATCH_PAUSE
        || ev.kind == EVENT_TASK_DISPATCH_RESUME
        || ev.kind == EVENT_TRACE_QUOTA_SCALE_CHANGED
        || ev.kind == EVENT_QUOTA_CLEARED
        || ev.kind == EVENT_ROLE_POOL_STOPPED
        || ev.kind == EVENT_ROLE_POOL_RESUMED
        || ev.kind == "config.updated"
        || ev.target.ends_with(STATE_TASK_DISPATCH_PAUSE)
        || is_quota_state_node(bare_target)
        || bare_target == STATE_ROLE_POOL_STOPPED_NODE_ID
    {
        return true;
    }
    if ev.target.starts_with("state:")
        || ev.target.starts_with("node:state:")
        || ev.target.ends_with(STATE_TASK_DISPATCH_STATE)
        || matches!(bare_target, "tasks:seq" | "tasks:dag_epoch")
    {
        return false;
    }
    // Routine actor heartbeats (`node.put` / tag updates on `agent:*` / `human:*` without
    // `offline`) do not create tasks or release locks; only wake when an actor goes `offline`.
    if matches!(ev.kind.as_str(), "node.put" | "node.tags_added" | "node.tags_removed")
        && (ev.target.starts_with("agent:") || ev.target.starts_with("human:"))
    {
        return ev
            .payload
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some("offline")));
    }
    if ev.target.starts_with("role:") && !ev.kind.starts_with("role_pool.") {
        return true;
    }
    matches!(
        ev.kind.as_str(),
        "node.put"
            | "node.tags_added"
            | "node.tags_removed"
            | "node.deleted"
            | "edge.put"
            | "edge.deleted"
            | "task.approved"
            | "task.unblocked"
            | EVENT_REVIEW_CHANGES_REQUESTED
            | "agent.exit"
            | "spawn.exited"
            | EVENT_TOOL_ACCESS_RESOLVED
    )
}

pub(crate) fn is_deferred_rollback_event(
    ev: &StoreEvent,
    self_principal: &str,
    deferred_ids: &HashSet<String>,
    deferred_workers: &HashSet<String>,
) -> bool {
    if deferred_ids.is_empty() && deferred_workers.is_empty() {
        return false;
    }
    if !matches!(
        ev.kind.as_str(),
        "node.put"
            | "node.tags_added"
            | "node.tags_removed"
            | "node.deleted"
            | "edge.put"
            | "edge.deleted"
    ) {
        return false;
    }
    let bare_target = ev.target.strip_prefix("node:").unwrap_or(&ev.target);
    if deferred_workers.contains(bare_target)
        && (ev.actor == self_principal
            || ev.actor == STORE_PRINCIPAL
            || ev.actor == bare_target
            || ev.actor == strip_agent_prefix(bare_target))
    {
        return true;
    }
    if ev.actor != self_principal {
        return false;
    }
    let matches_id = |raw: &str| {
        let bare = raw.strip_prefix("node:").unwrap_or(raw);
        deferred_ids.contains(bare)
            || deferred_ids.iter().any(|tid| bare == lock_node_id_for_task(tid))
    };
    matches_id(&ev.target)
        || ev.payload.get("dst").and_then(Value::as_str).is_some_and(matches_id)
        || ev.payload.get("id").and_then(Value::as_str).is_some_and(matches_id)
}

// --- Trigger, gate state, capacity & summary types ---

/// Reason a full DAG unlock & recovery reconciliation sweep fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DagReconcileReason {
    Boot,
    PauseRecovery,
    CircuitRecovery,
    ResourceRecovery,
    QuotaRecovery,
    PoolRecovery,
    Periodic,
}

impl DagReconcileReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::PauseRecovery => "pause_recovery",
            Self::CircuitRecovery => "circuit_recovery",
            Self::ResourceRecovery => "resource_recovery",
            Self::QuotaRecovery => "quota_recovery",
            Self::PoolRecovery => "pool_recovery",
            Self::Periodic => "periodic",
        }
    }

    pub const fn is_boot_or_recovery(self) -> bool {
        !matches!(self, Self::Periodic)
    }
}

/// Closed taxonomy of residual non-automatic DAG bottlenecks surfaced to `role:lead`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BottleneckKind {
    BlockedSubmitted,
    ErrorHold,
    ConflictOrOversized,
    DisjointSerialDep,
}

impl BottleneckKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BlockedSubmitted => "blocked_submitted",
            Self::ErrorHold => "error_hold",
            Self::ConflictOrOversized => "conflict_or_oversized",
            Self::DisjointSerialDep => "disjoint_serial_dep",
        }
    }
}

/// One deterministic, sanitized residual bottleneck entry in a `dag_reconcile` digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagBottleneck {
    pub kind: BottleneckKind,
    pub task_id: String,
    pub title: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prereq_ids: Vec<String>,
    #[serde(skip)]
    fingerprint_key: String,
}

/// Structured summary of one executed DAG reconciliation sweep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagReconcileSummary {
    pub trigger: DagReconcileReason,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unblocked: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered_in_progress: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered_in_review: Vec<String>,
    pub dispatched_count: usize,
    pub idle_claim_slots: usize,
    pub effective_claim_cap: usize,
    pub bottleneck_count: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bottlenecks_by_kind: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    pub wake_emitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_suppressed_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_block_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_disk_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_mem_mib: Option<u64>,
}

impl DagReconcileSummary {
    pub(crate) fn format_log_line(&self) -> String {
        let wake = if self.wake_emitted {
            format!("emitted({})", self.wake_target.as_deref().unwrap_or("unknown"))
        } else {
            format!("none({})", self.wake_suppressed_reason.as_deref().unwrap_or("clean"))
        };
        let fp = self.fingerprint.as_deref().unwrap_or("-");
        let res = self
            .resource_block_reason
            .as_deref()
            .map_or_else(String::new, |r| format!(" resource_block=\"{r}\""));
        format!(
            "[task_dispatch] dag_reconcile: trigger={} unblocked={} recovered(ip={},ir={}) \
             dispatched={} idle={}/{} bottlenecks={} fp={fp} wake={wake}{res}",
            self.trigger.as_str(),
            self.unblocked.len(),
            self.recovered_in_progress.len(),
            self.recovered_in_review.len(),
            self.dispatched_count,
            self.idle_claim_slots,
            self.effective_claim_cap,
            self.bottleneck_count,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ClaimCapacity {
    idle_slots: usize,
    effective_cap: usize,
    quota_reduced: bool,
    pools_blocked: bool,
}

fn compute_claim_capacity(
    cfg: &TaskDispatchConfig,
    pools: &BTreeMap<String, ResolvedRolePool>,
    nodes: &[Node],
    edges: &[Edge],
    now_ms: i64,
    pool_ctrl: &RolePoolControlState,
) -> (ClaimCapacity, bool) {
    let default_role = opt_trimmed_str(Some(&cfg.default_worker_role))
        .unwrap_or("worker")
        .to_ascii_lowercase();
    let claim_pools: Vec<&ResolvedRolePool> = pools
        .values()
        .filter(|p| p.lifecycle.is_ephemeral() && p.binding == PoolBinding::TaskClaim)
        .collect();
    let cooled = active_model_cooldowns(nodes, now_ms);
    let has_cooldown = !cooled.is_empty();
    let quota_scale = QuotaScaleState::from_nodes_filtered(
        nodes,
        !cfg.quota_scale_disabled,
        &cfg.disabled_quota_overlays,
    );
    let node_map: HashMap<&str, &Node> =
        nodes.iter().filter(|n| !n.deleted).map(|n| (n.id.as_str(), n)).collect();
    let container_ids = container_task_ids(edges, &node_map);
    let mut active_total = 0usize;
    let mut active_by_role: BTreeMap<String, usize> = BTreeMap::new();
    for n in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
        let st = status_of(&n.tags, &n.body).unwrap_or_else(|| "todo".into());
        if !matches!(st.as_str(), "in_progress" | "in_review") {
            continue;
        }
        if !task_is_dispatch_eligible(n, cfg, &container_ids, &st) {
            continue;
        }
        active_total += 1;
        if let Some(cp) = select_claim_pool(n, pools, &default_role) {
            *active_by_role.entry(cp.role.clone()).or_insert(0) += 1;
        }
    }

    let mut out = ClaimCapacity::default();
    let single = claim_pools.len() <= 1;
    for pool in claim_pools {
        if pool_ctrl.blocks_pool(pool) {
            out.pools_blocked = true;
            continue;
        }
        let model = pool.effective_model(cfg);
        let eff = pool_effective_quota_cap(quota_scale.as_ref(), pool, model.as_deref(), None);
        if eff.is_reduced() {
            out.quota_reduced = true;
        }
        if !pool.is_custom_cmd()
            && model.as_deref().is_some_and(|m| cooled.contains(&m.to_ascii_lowercase()))
        {
            continue;
        }
        let occupied = if single {
            active_total
        } else {
            active_by_role.get(&pool.role).copied().unwrap_or(0)
        };
        out.effective_cap = out.effective_cap.saturating_add(eff.effective_cap);
        out.idle_slots = out.idle_slots.saturating_add(eff.effective_cap.saturating_sub(occupied));
    }
    (out, has_cooldown)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GateSnapshot {
    externally_paused: bool,
    canary_circuit_open: bool,
    resource_blocked: bool,
    probe_blocked: bool,
    quota_blocked: bool,
    quota_cooldown: bool,
    quota_saturated: bool,
    effective_cap: usize,
    pools_blocked: bool,
}

impl GateSnapshot {
    fn from_parts(
        ledger: &DispatchLedger,
        cap: ClaimCapacity,
        has_cooldown: bool,
        probe_blocked: bool,
        resource_deferred: bool,
        cooldown_deferred: bool,
    ) -> Self {
        let quota_cooldown = has_cooldown || cooldown_deferred;
        let quota_blocked = quota_cooldown || cap.quota_reduced;
        Self {
            externally_paused: ledger.is_externally_paused(),
            canary_circuit_open: ledger.is_canary_circuit_open(),
            resource_blocked: probe_blocked || resource_deferred,
            probe_blocked,
            quota_blocked,
            quota_cooldown,
            quota_saturated: quota_blocked && (cap.idle_slots == 0 || cooldown_deferred),
            effective_cap: cap.effective_cap,
            pools_blocked: cap.pools_blocked,
        }
    }

    fn recovery_from(prev: Self, cur: Self) -> Option<DagReconcileReason> {
        if prev.externally_paused && !cur.externally_paused {
            Some(DagReconcileReason::PauseRecovery)
        } else if prev.canary_circuit_open && !cur.canary_circuit_open {
            Some(DagReconcileReason::CircuitRecovery)
        } else if prev.resource_blocked && !cur.resource_blocked {
            Some(DagReconcileReason::ResourceRecovery)
        } else if (prev.quota_blocked && !cur.quota_blocked)
            || (prev.quota_cooldown && !cur.quota_cooldown)
            || (prev.quota_saturated
                && !cur.quota_saturated
                && cur.effective_cap > prev.effective_cap)
        {
            Some(DagReconcileReason::QuotaRecovery)
        } else if prev.pools_blocked && !cur.pools_blocked {
            Some(DagReconcileReason::PoolRecovery)
        } else {
            None
        }
    }
}

/// In-memory per-dispatcher reconciler state (zero Store writes when idle/unchanged).
#[derive(Clone, Debug, Default)]
pub(crate) struct DagReconcileState {
    boot_completed: bool,
    last_sweep_at_ms: Option<i64>,
    prev_gates: Option<GateSnapshot>,
    last_wake_fingerprint: Option<String>,
    last_wake_at_ms: Option<i64>,
    last_logged_key: Option<(Option<String>, Option<String>, Option<String>)>,
    last_summary: Option<DagReconcileSummary>,
}

/// Active per-sweep bookkeeping passed from sweep start to sweep completion.
pub(crate) struct DagSweepSession {
    pub trigger: Option<DagReconcileReason>,
    pub admission: ResourceAdmission,
    pub pre_circuit_open: bool,
    pub unblocked: Vec<String>,
    pub recovered_in_progress: Vec<String>,
    pub recovered_in_review: Vec<String>,
    pub resource_error: Option<String>,
}

impl DagSweepSession {
    pub(crate) fn record_recovered_ip(&mut self, task_id: &str) {
        if !self.recovered_in_progress.iter().any(|id| id == task_id) {
            self.recovered_in_progress.push(task_id.to_string());
        }
    }

    pub(crate) fn record_recovered_ir(&mut self, task_id: &str) {
        if !self.recovered_in_review.iter().any(|id| id == task_id) {
            self.recovered_in_review.push(task_id.to_string());
        }
    }

    pub(crate) fn record_resource_error(&mut self, err: &str) {
        if self.resource_error.is_none() {
            self.resource_error = Some(clean_single_line(err, MAX_DETAIL_CHARS));
        }
    }

    pub(crate) fn can_admit_workers(&self) -> bool {
        self.admission.allowed && self.resource_error.is_none()
    }
}

pub(crate) struct BeginReconcileInput<'a> {
    pub cfg: &'a TaskDispatchConfig,
    pub pools: &'a BTreeMap<String, ResolvedRolePool>,
    pub nodes: &'a [Node],
    pub edges: &'a [Edge],
    pub ledger: &'a DispatchLedger,
    pub pre_paused: bool,
    pub pre_circuit_open: bool,
    pub state_dir: Option<&'a Path>,
    pub probe: &'a Arc<dyn ResourceProbe>,
    pub now_ms: i64,
}

impl DagReconcileState {
    pub(crate) fn last_summary(&self) -> Option<DagReconcileSummary> {
        self.last_summary.clone()
    }

    pub(crate) fn is_probe_blocked(&self) -> bool {
        self.prev_gates.is_some_and(|g| g.probe_blocked)
    }

    pub(crate) fn note_sweep_error(&mut self, err: &str) {
        if is_resource_exhaustion_error(err) {
            let mut g = self.prev_gates.unwrap_or_default();
            g.resource_blocked = true;
            self.prev_gates = Some(g);
        }
    }

    pub(crate) fn begin_sweep(&mut self, inp: BeginReconcileInput<'_>) -> DagSweepSession {
        let rcfg = &inp.cfg.dag_reconcile;
        if !rcfg.enabled {
            return DagSweepSession {
                trigger: None,
                admission: ResourceAdmission::open(),
                pre_circuit_open: inp.ledger.is_canary_circuit_open(),
                unblocked: Vec::new(),
                recovered_in_progress: Vec::new(),
                recovered_in_review: Vec::new(),
                resource_error: None,
            };
        }
        let snap = inp.probe.sample(inp.state_dir);
        let admission = ResourceAdmission::evaluate(&snap, rcfg);
        let pool_ctrl = role_pool_control_from_nodes(inp.nodes);
        let (cap, has_cooldown) = compute_claim_capacity(
            inp.cfg,
            inp.pools,
            inp.nodes,
            inp.edges,
            inp.now_ms,
            &pool_ctrl,
        );
        let cur = GateSnapshot::from_parts(
            inp.ledger,
            cap,
            has_cooldown,
            !admission.allowed,
            false,
            false,
        );
        let trigger = if !self.boot_completed {
            Some(DagReconcileReason::Boot)
        } else {
            let mut prev = self.prev_gates.unwrap_or_default();
            prev.externally_paused |= inp.pre_paused;
            prev.canary_circuit_open |= inp.pre_circuit_open;
            GateSnapshot::recovery_from(prev, cur).or_else(|| {
                let due = self
                    .last_sweep_at_ms
                    .is_none_or(|last| inp.now_ms.saturating_sub(last) >= rcfg.interval_ms());
                due.then_some(DagReconcileReason::Periodic)
            })
        };
        DagSweepSession {
            trigger,
            admission,
            pre_circuit_open: inp.ledger.is_canary_circuit_open(),
            unblocked: Vec::new(),
            recovered_in_progress: Vec::new(),
            recovered_in_review: Vec::new(),
            resource_error: None,
        }
    }

    pub(crate) fn finish_sweep(
        &mut self,
        inp: FinishReconcileInput<'_>,
        mut session: DagSweepSession,
    ) -> Option<DagReconcileSummary> {
        let rcfg = &inp.cfg.dag_reconcile;
        if !rcfg.enabled {
            return None;
        }
        let pool_ctrl = role_pool_control_from_nodes(inp.nodes);
        let (cap, has_cooldown) = compute_claim_capacity(
            inp.cfg,
            inp.pools,
            inp.nodes,
            inp.edges,
            inp.now_ms,
            &pool_ctrl,
        );
        let resource_deferred =
            !inp.report.deferred_resource.is_empty() || session.resource_error.is_some();
        let cooldown_deferred = !inp.report.deferred_cooldown.is_empty();
        let end_gates = GateSnapshot::from_parts(
            inp.ledger,
            cap,
            has_cooldown,
            !session.admission.allowed,
            resource_deferred,
            cooldown_deferred,
        );
        if session.trigger.is_none()
            && session.pre_circuit_open
            && !inp.ledger.is_canary_circuit_open()
        {
            session.trigger = Some(DagReconcileReason::CircuitRecovery);
        }
        self.prev_gates = Some(end_gates);
        let trigger = session.trigger?;
        self.boot_completed = true;
        self.last_sweep_at_ms = Some(inp.now_ms);

        let resource_block_reason =
            session.admission.reason.clone().or_else(|| session.resource_error.clone());
        let gate_reason = if inp.dispatch_disabled {
            Some("dispatch_disabled")
        } else if inp.ledger.is_externally_paused() {
            Some("paused")
        } else if inp.ledger.is_canary_circuit_open() {
            Some("circuit_open")
        } else if !session.admission.allowed || resource_deferred {
            Some("resource_blocked")
        } else if cooldown_deferred {
            Some("quota_cooldown")
        } else if !inp.report.deferred_wip_cap.is_empty()
            || !inp.report.deferred_pool_cap.is_empty()
            || cap.idle_slots == 0
        {
            Some("saturated")
        } else {
            None
        };

        let (bottlenecks, fingerprint, by_kind) = if gate_reason.is_some() {
            (Vec::new(), None, BTreeMap::new())
        } else {
            let peel_counts = scan_recent_peel_counts(inp.store);
            let items = collect_residual_bottlenecks(
                inp.cfg,
                inp.nodes,
                inp.edges,
                inp.ledger,
                inp.running_workers,
                &peel_counts,
            );
            let mut counts = BTreeMap::new();
            for b in &items {
                *counts.entry(b.kind.as_str().to_string()).or_insert(0usize) += 1;
            }
            let fp = (!items.is_empty()).then(|| compute_bottleneck_fingerprint(&items));
            (items, fp, counts)
        };

        let mut wake_emitted = false;
        let mut wake_target = None;
        let wake_suppressed_reason = if let Some(reason) = gate_reason {
            Some(reason.to_string())
        } else if let Some(ref fp) = fingerprint {
            let same_fp = self.last_wake_fingerprint.as_deref() == Some(fp.as_str());
            let in_cooldown = self
                .last_wake_at_ms
                .is_some_and(|ts| inp.now_ms.saturating_sub(ts) < rcfg.wake_cooldown_ms());
            if !trigger.is_boot_or_recovery() && same_fp && in_cooldown {
                Some("unchanged_cooldown".to_string())
            } else {
                let target = opt_trimmed_str(Some(&inp.cfg.escalation_target))
                    .unwrap_or("role:lead")
                    .to_string();
                let summary_ctx = DigestEmitCtx {
                    store: inp.store,
                    spawn: inp.spawn,
                    caller: inp.caller,
                    target: &target,
                    trigger,
                    fingerprint: fp,
                    bottlenecks: &bottlenecks,
                    by_kind: &by_kind,
                    idle_slots: cap.idle_slots,
                    effective_cap: cap.effective_cap,
                    unblocked: &session.unblocked,
                    recovered_ip: &session.recovered_in_progress,
                    recovered_ir: &session.recovered_in_review,
                    now_ms: inp.now_ms,
                };
                match emit_dag_reconcile_wake(summary_ctx) {
                    Ok(()) => {
                        self.last_wake_fingerprint = Some(fp.clone());
                        self.last_wake_at_ms = Some(inp.now_ms);
                        wake_emitted = true;
                        wake_target = Some(target);
                        None
                    }
                    Err(err) => {
                        self.note_sweep_error(&err);
                        eprintln!("[task_dispatch] dag_reconcile wake emit failed: {err}");
                        Some("emit_failed".to_string())
                    }
                }
            }
        } else {
            self.last_wake_fingerprint = None;
            Some("clean".to_string())
        };

        session.unblocked.sort();
        session.unblocked.dedup();
        session.recovered_in_progress.sort();
        session.recovered_in_review.sort();
        let summary = DagReconcileSummary {
            trigger,
            unblocked: session.unblocked,
            recovered_in_progress: session.recovered_in_progress,
            recovered_in_review: session.recovered_in_review,
            dispatched_count: inp.report.dispatched.len(),
            idle_claim_slots: cap.idle_slots,
            effective_claim_cap: cap.effective_cap,
            bottleneck_count: bottlenecks.len(),
            bottlenecks_by_kind: by_kind,
            fingerprint,
            wake_emitted,
            wake_target,
            wake_suppressed_reason,
            resource_block_reason,
            free_disk_mib: session.admission.free_disk_mib,
            free_mem_mib: session.admission.free_mem_mib,
        };
        let log_key = (
            summary.fingerprint.clone(),
            summary.wake_suppressed_reason.clone(),
            summary.resource_block_reason.clone(),
        );
        if trigger.is_boot_or_recovery()
            || !summary.unblocked.is_empty()
            || !summary.recovered_in_progress.is_empty()
            || !summary.recovered_in_review.is_empty()
            || summary.wake_emitted
            || self.last_logged_key.as_ref() != Some(&log_key)
        {
            eprintln!("{}", summary.format_log_line());
            self.last_logged_key = Some(log_key);
        }
        self.last_summary = Some(summary.clone());
        Some(summary)
    }
}

pub(crate) struct FinishReconcileInput<'a> {
    pub store: &'a Store,
    pub spawn: &'a SpawnHandle,
    pub caller: &'a Caller,
    pub cfg: &'a TaskDispatchConfig,
    pub pools: &'a BTreeMap<String, ResolvedRolePool>,
    pub nodes: &'a [Node],
    pub edges: &'a [Edge],
    pub ledger: &'a DispatchLedger,
    pub running_workers: &'a HashSet<String>,
    pub report: &'a DispatchSweepReport,
    pub dispatch_disabled: bool,
    pub now_ms: i64,
}

// --- Step (1): CAS-unblock dependency-blocked leaves & workerless orphan recovery ---

pub(crate) struct UnlockPassInput<'a> {
    pub store: &'a Store,
    pub caller: &'a Caller,
    pub cfg: &'a TaskDispatchConfig,
    pub nodes: &'a [Node],
    pub edges: &'a [Edge],
    pub ledger: &'a DispatchLedger,
    pub running_workers: &'a HashSet<String>,
    pub trigger: DagReconcileReason,
    pub recover_workerless_in_progress: bool,
}

/// Promotes `status:blocked` (`blocked_kind == "dependency"`) leaves whose own
/// and inherited prerequisites are satisfied back to `status:todo` (retaining
/// any open wait tags), and optionally re-queues workerless `auto_dispatched`
/// `status:in_progress` orphans on restart. Returns `true` when the Store changed.
pub(crate) fn run_unlock_pass(
    inp: UnlockPassInput<'_>,
    session: &mut DagSweepSession,
) -> (bool, Vec<String>) {
    if inp.ledger.is_externally_paused() || !session.can_admit_workers() {
        return (false, Vec::new());
    }
    let p0_only = inp.ledger.is_canary_circuit_open();
    let node_map: HashMap<&str, &Node> =
        inp.nodes.iter().filter(|n| !n.deleted).map(|n| (n.id.as_str(), n)).collect();
    let container_ids = container_task_ids(inp.edges, &node_map);
    let mut candidates: Vec<&Node> =
        inp.nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)).collect();
    candidates.sort_by(|a, b| a.id.cmp(&b.id));

    let mut changed = false;
    let mut release_locks = Vec::new();
    for node in candidates {
        if p0_only && !task_is_p0(node) {
            continue;
        }
        let st = status_of(&node.tags, &node.body).unwrap_or_else(|| "todo".into());
        if is_container_node(node, &container_ids)
            || !task_is_dispatch_eligible(node, inp.cfg, &container_ids, &st)
            || task_is_parked(node, inp.ledger)
            || is_task_user_stopped(node)
            || node.body.get("parked").and_then(Value::as_bool) == Some(true)
            || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
            || has_tag(&node.tags, TAG_SUPERSEDED)
            || task_is_terminal_done_resolved(&node.body)
            || has_open_decision(&node.body)
        {
            continue;
        }
        if st == "blocked" {
            if blocked_kind_str(node).as_deref() != Some("dependency")
                || extract_submitted_change_id(&node.body).is_some()
                || has_incomplete_deps(&node.id, inp.edges, &node_map)
            {
                continue;
            }
            match cas_unblock_dependency_leaf(inp.store, inp.caller, node, inp.trigger) {
                Ok(true) => {
                    session.unblocked.push(node.id.clone());
                    changed = true;
                }
                Ok(false) => {}
                Err(err) => {
                    if is_resource_exhaustion_error(&err) {
                        session.record_resource_error(&err);
                        break;
                    }
                    eprintln!("[task_dispatch] dag_reconcile unblock '{}' skipped: {err}", node.id);
                }
            }
        } else if inp.recover_workerless_in_progress
            && st == "in_progress"
            && is_workerless_orphan_in_progress(node, inp.ledger, inp.running_workers)
            && !task_has_pending_tool_access(inp.store, &node.id).unwrap_or(true)
        {
            match cas_requeue_workerless_orphan(inp.store, inp.caller, node) {
                Ok(true) => {
                    session.record_recovered_ip(&node.id);
                    release_locks.push(node.id.clone());
                    changed = true;
                }
                Ok(false) => {}
                Err(err) => {
                    if is_resource_exhaustion_error(&err) {
                        session.record_resource_error(&err);
                        break;
                    }
                    eprintln!("[task_dispatch] dag_reconcile recover '{}' skipped: {err}", node.id);
                }
            }
        }
    }
    (changed, release_locks)
}

fn is_workerless_orphan_in_progress(
    node: &Node,
    ledger: &DispatchLedger,
    running_workers: &HashSet<String>,
) -> bool {
    if task_has_human_wait(node)
        || node.body.get("auto_dispatched").and_then(Value::as_bool) != Some(true)
        || node.body.get("needs_redispatch").and_then(Value::as_bool) == Some(true)
        || opt_trimmed_str(node.body.get("dispatched_worker").and_then(Value::as_str)).is_some()
    {
        return false;
    }
    !ledger.tasks.get(&node.id).is_some_and(|rec| {
        rec.role_slots.values().any(|s| {
            s.binding == PoolBinding::TaskClaim
                && (s.active
                    || s.pending_resume
                    || s.awaiting_tool_access
                    || running_workers.contains(&s.principal)
                    || running_workers.contains(strip_agent_prefix(&s.principal)))
        })
    })
}

fn cas_unblock_dependency_leaf(
    store: &Store,
    caller: &Caller,
    node: &Node,
    trigger: DagReconcileReason,
) -> Result<bool, String> {
    let tags = replace_status_tag(&node.tags, "todo");
    let mut body = if node.body.is_object() { node.body.clone() } else { json!({}) };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("status".into(), json!("todo"));
        obj.remove("blocked_kind");
        obj.remove("blocked_reason");
    }
    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags,
            owner: preserve_node_owner(node, caller),
            body,
        },
        CommitOp::EmitEvent {
            kind: EVENT_TASK_UNBLOCKED.into(),
            target: node.id.clone(),
            payload: json!({
                "task_id": node.id,
                "node_id": node.id,
                "status": "todo",
                "source": DAG_RECONCILE_SOURCE,
                "trigger": trigger.as_str(),
            }),
            actor: caller.principal.clone(),
        },
    ];
    match store.commit_as(caller, &pre, &ops) {
        Ok(_) => Ok(true),
        Err(CommitError::PreconditionFailed(_)) => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

fn cas_requeue_workerless_orphan(
    store: &Store,
    caller: &Caller,
    node: &Node,
) -> Result<bool, String> {
    let tags = replace_status_tag(&node.tags, "todo");
    let mut body = if node.body.is_object() { node.body.clone() } else { json!({}) };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("status".into(), json!("todo"));
        obj.remove("dispatched_worker");
        obj.remove("dispatched_model");
        obj.remove("auto_dispatched");
        obj.remove("parked_stage");
        obj.insert(
            "last_dispatch_deferred".into(),
            json!("supervisor restart recovery; re-queued"),
        );
    }
    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [CommitOp::PutNode {
        id: Some(node.id.clone()),
        tags,
        owner: preserve_node_owner(node, caller),
        body,
    }];
    match store.commit_as(caller, &pre, &ops) {
        Ok(_) => Ok(true),
        Err(CommitError::PreconditionFailed(_)) => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

// --- Step (3): Residual bottleneck detection, fingerprinting & wake emission ---

fn scan_recent_peel_counts(store: &Store) -> HashMap<String, u32> {
    let mut counts = HashMap::new();
    let Ok(head) = store.head_seq() else {
        return counts;
    };
    let mut cursor = head.saturating_sub(PEEL_EVENT_TAIL);
    let mut remaining = PEEL_EVENT_TAIL as usize;
    while remaining > 0 && cursor < head {
        let batch_limit = remaining.min(512);
        let Ok(events) = store.events_since(cursor, Some(batch_limit)) else {
            break;
        };
        if events.is_empty() {
            break;
        }
        let mut advanced = false;
        for ev in &events {
            if ev.seq > cursor {
                cursor = ev.seq;
                advanced = true;
            }
            if ev.kind.ends_with(BATCH_PEELED_SUFFIX) {
                if let Some(tid) = opt_trimmed_str(ev.payload.get("task_id").and_then(Value::as_str))
                {
                    let entry = counts.entry(tid.to_string()).or_insert(0);
                    *entry = entry.saturating_add(1);
                }
            }
        }
        remaining = remaining.saturating_sub(events.len());
        if !advanced || events.len() < batch_limit {
            break;
        }
    }
    counts
}

fn has_narrow_scopes(scopes: &[String]) -> bool {
    !scopes.is_empty() && !scopes.iter().any(|s| matches!(s.as_str(), "**" | "*" | "**/*"))
}

fn scopes_are_disjoint(a: &[String], b: &[String]) -> bool {
    has_narrow_scopes(a)
        && has_narrow_scopes(b)
        && !a.iter().any(|pa| b.iter().any(|pb| patterns_overlap(pa, pb)))
}

fn node_has_live_worker(
    node: &Node,
    ledger: &DispatchLedger,
    running_workers: &HashSet<String>,
) -> bool {
    if running_workers.is_empty() {
        return false;
    }
    let live = |raw: &str| {
        running_workers.contains(raw) || running_workers.contains(strip_agent_prefix(raw))
    };
    opt_trimmed_str(node.body.get("dispatched_worker").and_then(Value::as_str)).is_some_and(live)
        || ledger
            .tasks
            .get(&node.id)
            .is_some_and(|r| r.role_slots.values().any(|s| live(&s.principal)))
}

fn first_error_text(body: &Value) -> Option<&str> {
    ERROR_BODY_KEYS
        .iter()
        .find_map(|k| opt_trimmed_str(body.get(*k).and_then(Value::as_str)))
}

fn clean_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_preview_chars(&collapsed, max_chars).0
}

/// Collects deterministic residual non-automatic DAG bottlenecks (never
/// including `manual`, user-stopped, `needs_decision`, `blocked_kind = "owner"`,
/// or active human-wait holds).
pub fn collect_residual_bottlenecks(
    cfg: &TaskDispatchConfig,
    nodes: &[Node],
    edges: &[Edge],
    ledger: &DispatchLedger,
    running_workers: &HashSet<String>,
    recent_peel_counts: &HashMap<String, u32>,
) -> Vec<DagBottleneck> {
    let node_map: HashMap<&str, &Node> =
        nodes.iter().filter(|n| !n.deleted).map(|n| (n.id.as_str(), n)).collect();
    let container_ids = container_task_ids(edges, &node_map);
    let mut out = Vec::new();

    for node in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
        let st = status_of(&node.tags, &node.body).unwrap_or_else(|| "todo".into());
        if is_task_hard_terminal(&st)
            || is_container_node(node, &container_ids)
            || !task_is_dispatch_eligible(node, cfg, &container_ids, &st)
            || is_task_user_stopped(node)
            || task_has_human_wait(node)
            || has_open_decision(&node.body)
            || has_tag(&node.tags, TAG_SUPERSEDED)
        {
            continue;
        }
        let bkind = blocked_kind_str(node);
        if bkind.as_deref() == Some("owner") {
            continue;
        }
        let title = clean_single_line(
            opt_trimmed_str(node.body.get("title").and_then(Value::as_str)).unwrap_or(&node.id),
            MAX_TITLE_CHARS,
        );
        let rec = ledger.tasks.get(&node.id);
        let parked = task_is_parked(node, ledger);
        let scopes = extract_task_file_scopes(node);
        let live = node_has_live_worker(node, ledger, running_workers);

        // 1. Blocked task whose submitted_change already landed.
        if st == "blocked" {
            if let Some(sub) = extract_submitted_change_id(&node.body) {
                let sub_clean = clean_single_line(&sub, 64);
                out.push(DagBottleneck {
                    kind: BottleneckKind::BlockedSubmitted,
                    task_id: node.id.clone(),
                    title,
                    detail: format!("status:blocked with submitted_change={sub_clean}"),
                    prereq_ids: Vec::new(),
                    fingerprint_key: format!("sub:{sub_clean}"),
                });
                continue;
            }
        }

        // Already merged to HEAD and only awaiting promotion: skip stale peel/oversized
        // signals and stale role-slot holds unless the task itself is parked or circuit-open.
        if is_task_prereq_verified_submitted(node)
            && !parked
            && node.body.get("circuit_open").and_then(Value::as_bool) != Some(true)
        {
            continue;
        }

        // 2. Repeatedly conflict-peeled or held oversized card.
        let body_peels = node
            .body
            .get("peel_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u64::from(u32::MAX)) as u32;
        let peels = body_peels.max(recent_peel_counts.get(&node.id).copied().unwrap_or(0));
        let conflicts = node
            .body
            .get("conflict_files")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let submit_fails = node
            .body
            .get("submit_consecutive_failures")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let attempts = rec.map_or(0, |r| r.dispatch_attempts).max(
            node.body
                .get("dispatch_attempts")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(u64::from(u32::MAX)) as u32,
        );
        let oversized =
            scopes.len() >= DEFAULT_OVERSIZED_SCOPE_COUNT || has_tag(&node.tags, TAG_SIZE_XL);
        let peeled_or_oversized = peels >= DEFAULT_PEEL_THRESHOLD
            || (conflicts > 0
                && (oversized || st == "blocked" || parked || submit_fails >= 2))
            || (oversized && (st == "blocked" || parked || (!live && attempts >= 2)));
        if peeled_or_oversized {
            out.push(DagBottleneck {
                kind: BottleneckKind::ConflictOrOversized,
                task_id: node.id.clone(),
                title,
                detail: format!(
                    "status:{st} peels={peels} conflicts={conflicts} scopes={}",
                    scopes.len()
                ),
                prereq_ids: Vec::new(),
                fingerprint_key: format!("{st}:p{peels}:c{conflicts}:s{}:xl{oversized}", scopes.len()),
            });
            continue;
        }

        // 3. Post-restart transient error / escalation hold (circuit-open, parked slot, outage).
        if let Some((detail, fp_key)) = classify_error_hold(node, &st, bkind.as_deref(), rec) {
            out.push(DagBottleneck {
                kind: BottleneckKind::ErrorHold,
                task_id: node.id.clone(),
                title,
                detail,
                prereq_ids: Vec::new(),
                fingerprint_key: fp_key,
            });
            continue;
        }

        // 4. Soft serial depends_on bottleneck with strictly disjoint explicit file_scopes.
        let unstarted =
            st == "todo" || (st == "blocked" && bkind.as_deref() == Some("dependency"));
        if unstarted && !parked && has_narrow_scopes(&scopes) {
            let (unresolved, requires_promoted) =
                unresolved_prereqs_for(&node.id, edges, &node_map);
            if !requires_promoted
                && !unresolved.is_empty()
                && unresolved.iter().all(|pid| {
                    node_map.get(pid.as_str()).copied().is_some_and(|pn| {
                        !pn.deleted
                            && has_tag(&pn.tags, TAG_TASK)
                            && scopes_are_disjoint(&scopes, &extract_task_file_scopes(pn))
                    })
                })
            {
                let prereq_ids: Vec<String> = unresolved.into_iter().collect();
                let joined = prereq_ids.join(",");
                out.push(DagBottleneck {
                    kind: BottleneckKind::DisjointSerialDep,
                    task_id: node.id.clone(),
                    title,
                    detail: format!("disjoint file_scopes waiting on [{joined}]"),
                    prereq_ids,
                    fingerprint_key: format!("deps:{joined}"),
                });
            }
        }
    }

    out.sort_by(|a, b| {
        (a.kind, a.task_id.as_str(), a.fingerprint_key.as_str()).cmp(&(
            b.kind,
            b.task_id.as_str(),
            b.fingerprint_key.as_str(),
        ))
    });
    out
}

fn classify_error_hold(
    node: &Node,
    st: &str,
    bkind: Option<&str>,
    rec: Option<&crate::task_dispatch::TaskDispatchRecord>,
) -> Option<(String, String)> {
    let circuit_open = has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true);
    let rec_parked = rec.is_some_and(|r| r.parked);
    let slot_parked = rec.is_some_and(|r| r.role_slots.values().any(|s| s.parked));
    let stage = opt_trimmed_str(node.body.get("parked_stage").and_then(Value::as_str))
        .map(str::to_ascii_lowercase);
    let auto_stage = stage.as_deref().is_some_and(|s| AUTO_PARKED_STAGES.contains(&s));
    let held = (st == "blocked" && bkind != Some("dependency")) || has_tag(&node.tags, TAG_PARKED);
    let err_text = first_error_text(&node.body).or_else(|| {
        rec.and_then(|r| {
            opt_trimmed_str(r.last_error.as_deref()).or_else(|| {
                r.role_slots
                    .values()
                    .find(|s| s.parked)
                    .and_then(|s| opt_trimmed_str(s.last_error.as_deref()))
            })
        })
    });
    let reason_text = opt_trimmed_str(node.body.get("parked_reason").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(node.body.get("blocked_reason").and_then(Value::as_str)));
    let transient_reason = reason_text.is_some_and(is_transient_outage_text);
    let is_hold = circuit_open
        || rec_parked
        || slot_parked
        || (held && (auto_stage || err_text.is_some() || transient_reason));
    if !is_hold {
        return None;
    }
    let stage_label = stage.as_deref().unwrap_or(if circuit_open {
        "circuit_open"
    } else if slot_parked {
        "slot_parked"
    } else {
        "held"
    });
    let cause = err_text
        .or(reason_text)
        .map(|s| clean_single_line(s, MAX_DETAIL_CHARS))
        .unwrap_or_else(|| "escalation hold".to_string());
    let detail = format!("status:{st} ({stage_label}): {cause}");
    let fp_key = format!("{st}:{stage_label}:co{circuit_open}:sp{slot_parked}:{cause}");
    Some((detail, fp_key))
}

/// Computes a deterministic 64-bit FNV-1a hex fingerprint over sorted bottlenecks.
pub fn compute_bottleneck_fingerprint(items: &[DagBottleneck]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in (bytes.len() as u64).to_le_bytes().iter().chain(bytes.iter()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for item in items {
        feed(item.kind.as_str().as_bytes());
        feed(item.task_id.as_bytes());
        let key = if item.fingerprint_key.is_empty() { &item.detail } else { &item.fingerprint_key };
        feed(key.as_bytes());
    }
    format!("{h:016x}")
}

struct DigestEmitCtx<'a> {
    store: &'a Store,
    spawn: &'a SpawnHandle,
    caller: &'a Caller,
    target: &'a str,
    trigger: DagReconcileReason,
    fingerprint: &'a str,
    bottlenecks: &'a [DagBottleneck],
    by_kind: &'a BTreeMap<String, usize>,
    idle_slots: usize,
    effective_cap: usize,
    unblocked: &'a [String],
    recovered_ip: &'a [String],
    recovered_ir: &'a [String],
    now_ms: i64,
}

fn format_digest_text(ctx: &DigestEmitCtx<'_>) -> String {
    let shown = ctx.bottlenecks.len().min(MAX_DIGEST_ITEMS);
    let mut lines = Vec::with_capacity(shown + 4);
    lines.push(format!(
        "{DAG_RECONCILE_PREFIX} trigger={} idle_capacity={}/{} unblocked={} \
         recovered(in_progress={},in_review={}) bottlenecks={} fp={}:",
        ctx.trigger.as_str(),
        ctx.idle_slots,
        ctx.effective_cap,
        ctx.unblocked.len(),
        ctx.recovered_ip.len(),
        ctx.recovered_ir.len(),
        ctx.bottlenecks.len(),
        ctx.fingerprint,
    ));
    for b in ctx.bottlenecks.iter().take(shown) {
        lines.push(format!("- [{}] {} ({}) — {}", b.kind.as_str(), b.task_id, b.title, b.detail));
    }
    if ctx.bottlenecks.len() > shown {
        lines.push(format!("- ...and {} additional bottleneck(s)", ctx.bottlenecks.len() - shown));
    }
    lines.push(
        "Inspect listed tasks (task_get) to clear stale holds, close already-landed blocked \
         cards, split oversized/conflicted slices, or review soft disjoint serial edges; \
         keep valid depends_on edges and human holds intact."
            .to_string(),
    );
    lines.join("\n")
}

fn local_actor_matches_target(store: &Store, self_canon: &str, target: &str) -> bool {
    let t = target.trim();
    if is_same_actor(self_canon, t) {
        return true;
    }
    let Some(role) = t.strip_prefix("role:").map(str::trim).filter(|r| !r.is_empty()) else {
        return false;
    };
    let Ok(Some(actor)) = actor_get(store, self_canon) else {
        return false;
    };
    !is_peer_runtime_actor(&actor) && has_tag(&actor.tags, &format!("role:{role}"))
}

fn emit_dag_reconcile_wake(ctx: DigestEmitCtx<'_>) -> Result<(), String> {
    let text = format_digest_text(&ctx);
    let shown: Vec<&DagBottleneck> = ctx.bottlenecks.iter().take(MAX_DIGEST_ITEMS).collect();
    let task_ids: Vec<&str> =
        ctx.bottlenecks.iter().take(MAX_DIGEST_TASK_IDS).map(|b| b.task_id.as_str()).collect();
    // Omit singular `task_id` so WakeRouter keeps this DAG-wide digest on `target`
    // instead of redirecting it to a single task's PM shepherd.
    let payload = json!({
        "source": DAG_RECONCILE_SOURCE,
        "reason": EVENT_DAG_RECONCILE,
        "trigger": ctx.trigger.as_str(),
        "fingerprint": ctx.fingerprint,
        "idle_claim_slots": ctx.idle_slots,
        "effective_claim_cap": ctx.effective_cap,
        "unblocked": ctx.unblocked,
        "recovered_in_progress": ctx.recovered_ip,
        "recovered_in_review": ctx.recovered_ir,
        "bottleneck_count": ctx.bottlenecks.len(),
        "bottlenecks_by_kind": ctx.by_kind,
        "bottlenecks": shown,
        "task_ids": task_ids,
        "swept_at_ms": ctx.now_ms,
        "text": text,
    });
    // Prefer internal `Caller::store()` on in-process Stores so WakeRouter and
    // `exclude_self` StoreWatchers deliver the digest to a local `agent:lead`
    // instead of self-suppressing it. On RPC Stores that reject external
    // `"store"` callers, fall back to the authenticated dispatcher caller and
    // nudge the local `parent_sink` once when self-suppression would drop it.
    let ev = match ctx.store.emit_event(
        &Caller::store(),
        EVENT_DAG_RECONCILE,
        ctx.target,
        Some(payload.clone()),
    ) {
        Ok(ev) => ev,
        Err(err) if is_resource_exhaustion_error(&err) => return Err(err),
        Err(_) => ctx.store.emit_event(ctx.caller, EVENT_DAG_RECONCILE, ctx.target, Some(payload))?,
    };
    let scfg = ctx.spawn.config();
    if let (Some(sink), Ok(self_canon)) = (scfg.parent_sink, canonical_actor_id(&scfg.self_principal))
    {
        if is_same_actor(&self_canon, &ev.actor)
            && local_actor_matches_target(ctx.store, &self_canon, ctx.target)
        {
            sink.push(Event::new(
                "external",
                json!({
                    "source": DAG_RECONCILE_SOURCE,
                    "kind": EVENT_DAG_RECONCILE,
                    "trigger": ctx.trigger.as_str(),
                    "fingerprint": ctx.fingerprint,
                    "target": ctx.target,
                    "task_ids": task_ids,
                    "turn": true,
                    "text": text,
                }),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_validation_and_manifest_parity() {
        let def = DagReconcileConfig::default();
        assert!(def.is_default());
        assert!(def.validate().is_ok());
        assert_eq!(def.interval_secs, 300);
        assert_eq!(def.wake_cooldown_secs, 3_600);
        assert_eq!(def.min_free_disk_mib, 256);
        assert_eq!(def.min_free_mem_mib, 256);

        let td_json = serde_json::to_value(TaskDispatchConfig::default()).unwrap();
        assert!(td_json.get("dag_reconcile").is_none(), "default must omit for rollback safety");

        for bad in [
            DagReconcileConfig { interval_secs: 0, ..def.clone() },
            DagReconcileConfig { interval_secs: MAX_DAG_RECONCILE_INTERVAL_SECS + 1, ..def.clone() },
            DagReconcileConfig { wake_cooldown_secs: 0, ..def.clone() },
            DagReconcileConfig {
                wake_cooldown_secs: MAX_DAG_RECONCILE_WAKE_COOLDOWN_SECS + 1,
                ..def.clone()
            },
            DagReconcileConfig { min_free_disk_mib: MAX_RESOURCE_FLOOR_MIB + 1, ..def.clone() },
            DagReconcileConfig { min_free_mem_mib: MAX_RESOURCE_FLOOR_MIB + 1, ..def.clone() },
        ] {
            assert!(bad.validate().is_err(), "expected invalid: {bad:?}");
        }
        assert!(DagReconcileConfig { min_free_disk_mib: 0, min_free_mem_mib: 0, ..def.clone() }
            .validate()
            .is_ok());

        let manifest: Value =
            impromptu_core::config::parse_toml_str(include_str!("../plugin.toml")).unwrap();
        let sections = manifest["config_schema"]["x-sections"].as_array().unwrap();
        let sec = sections
            .iter()
            .find(|s| s["x-section"] == "swarm.task_dispatch.dag_reconcile")
            .expect("swarm.task_dispatch.dag_reconcile x-section");
        let props = sec["properties"].as_object().unwrap();
        let def_val = serde_json::to_value(&def).unwrap();
        let def_obj = def_val.as_object().unwrap();
        assert_eq!(props.len(), def_obj.len());
        for (k, v) in def_obj {
            assert_eq!(&props[k]["default"], v, "default mismatch for {k}");
        }
        let lc = manifest["lifecycle_emits"].as_array().unwrap();
        assert!(lc.iter().any(|v| v == EVENT_DAG_RECONCILE));
        let ea = manifest["capabilities"]["emit_allow"].as_array().unwrap();
        assert!(ea.iter().any(|v| v == EVENT_DAG_RECONCILE));
    }

    #[test]
    fn meminfo_parsing_and_resource_admission() {
        let sample = "MemTotal: 16384000 kB\nMemFree: 1024 kB\nMemAvailable: 524288 kB\n";
        assert_eq!(parse_mem_available_bytes(sample), Some(512 * MIB));
        assert_eq!(parse_mem_available_bytes("MemTotal: 100 kB\n"), None);
        assert_eq!(parse_mem_available_bytes("MemAvailable: 42 MB\n"), None);

        let cfg = DagReconcileConfig::default();
        let ok = ResourceAdmission::evaluate(
            &ResourceSnapshot {
                free_disk_bytes: Some(256 * MIB),
                free_mem_bytes: Some(256 * MIB),
                probe_error: None,
            },
            &cfg,
        );
        assert!(ok.allowed);

        let low = ResourceAdmission::evaluate(
            &ResourceSnapshot {
                free_disk_bytes: Some(100 * MIB),
                free_mem_bytes: Some(128 * MIB),
                probe_error: None,
            },
            &cfg,
        );
        assert!(!low.allowed);
        let reason = low.reason.unwrap();
        assert!(reason.contains("low free disk") && reason.contains("low available memory"));

        let disabled = ResourceAdmission::evaluate(
            &ResourceSnapshot {
                free_disk_bytes: Some(0),
                free_mem_bytes: Some(0),
                probe_error: Some("ENOSPC".into()),
            },
            &DagReconcileConfig { enabled: false, ..cfg },
        );
        assert!(disabled.allowed);

        assert_eq!(
            classify_transient_veto("No space left on device (os error 28)"),
            Some(DispatchDeferral::Resource)
        );
        assert_eq!(
            classify_transient_veto("fork failed: ENOMEM"),
            Some(DispatchDeferral::Resource)
        );
        assert_eq!(classify_transient_veto("Operation canceled (os error 125)"), None);
        assert_eq!(classify_transient_veto("Unknown (os error 280)"), None);
    }

    #[test]
    fn ancestor_requires_promoted_gates_direct_child_prereq() {
        let mk = |id: &str, tags: &[&str], body: Value| Node {
            id: id.into(),
            version: 1,
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: "agent:lead".into(),
            body,
            updated_at: 1,
            deleted: false,
        };
        let prereq = mk(
            "a",
            &["task", "status:approved"],
            json!({ "status": "approved", "submitted_change": 42 }),
        );
        let parent = mk(
            "p",
            &["task", "status:todo", "requires:promoted"],
            json!({ "status": "todo" }),
        );
        let child = mk("c", &["task", "status:todo"], json!({ "status": "todo" }));
        let nodes = [prereq, parent, child];
        let map: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let edges = vec![
            Edge {
                src: "c".into(),
                dst: "node:a".into(),
                kind: "depends_on".into(),
                created_at: 1,
            },
            Edge {
                src: "c".into(),
                dst: "node:p".into(),
                kind: "subtask_of".into(),
                created_at: 1,
            },
        ];
        assert!(has_incomplete_deps("c", &edges, &map));
    }

    #[test]
    fn gate_recovery_transitions_and_self_event_filter() {
        let open = GateSnapshot::default();
        assert_eq!(GateSnapshot::recovery_from(open, open), None);
        assert_eq!(
            GateSnapshot::recovery_from(GateSnapshot { externally_paused: true, ..open }, open),
            Some(DagReconcileReason::PauseRecovery)
        );
        assert_eq!(
            GateSnapshot::recovery_from(GateSnapshot { canary_circuit_open: true, ..open }, open),
            Some(DagReconcileReason::CircuitRecovery)
        );
        assert_eq!(
            GateSnapshot::recovery_from(GateSnapshot { resource_blocked: true, ..open }, open),
            Some(DagReconcileReason::ResourceRecovery)
        );
        assert_eq!(
            GateSnapshot::recovery_from(
                GateSnapshot {
                    quota_blocked: true,
                    quota_saturated: true,
                    effective_cap: 1,
                    ..open
                },
                GateSnapshot {
                    quota_blocked: true,
                    quota_saturated: false,
                    effective_cap: 2,
                    ..open
                },
            ),
            Some(DagReconcileReason::QuotaRecovery)
        );
        // Worker finishing under an unchanged reduced quota cap does not re-fire recovery.
        assert_eq!(
            GateSnapshot::recovery_from(
                GateSnapshot {
                    quota_blocked: true,
                    quota_saturated: true,
                    effective_cap: 1,
                    ..open
                },
                GateSnapshot {
                    quota_blocked: true,
                    quota_saturated: false,
                    effective_cap: 1,
                    ..open
                },
            ),
            None
        );
        // Non-saturated quota scaling change stays quiet while still reduced.
        assert_eq!(
            GateSnapshot::recovery_from(
                GateSnapshot { quota_blocked: true, quota_saturated: false, ..open },
                GateSnapshot { quota_blocked: true, quota_saturated: false, ..open },
            ),
            None
        );
        let self_ev = StoreEvent {
            seq: 1,
            kind: EVENT_DAG_RECONCILE.into(),
            actor: "store".into(),
            target: "role:lead".into(),
            payload: json!({}),
            created_at: 1,
            client_op_id: None,
        };
        assert!(!is_relevant_dispatch_event(&self_ev));
        let quota_ev = StoreEvent {
            seq: 2,
            kind: "node.put".into(),
            actor: "store".into(),
            target: "state:store:quota.cleared.m1".into(),
            payload: json!({}),
            created_at: 2,
            client_op_id: None,
        };
        assert!(is_relevant_dispatch_event(&quota_ev));
    }
}
