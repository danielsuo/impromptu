//! Collision-free `(session, branch)` tape lineage metadata ([`TapeBranchScope`],
//! [`TapeBranchMeta`]) and `(session, branch)`-keyed [`StateFn`] / [`StatePutFn`] persistence
//! adapters surviving in-tape branching, cross-tape `--fork` / `/fork`, `Context::fork`, and
//! `--resume` over both in-memory state and shared durable `Store` backends.

use crate::branch_ops::extract_branch_indices;
use crate::replay::reconstruct_branch_from_path;
use crate::stdio_plugin::{
    EVENT_APP_SHUTDOWN, EVENT_APP_START, EVENT_TRACE_PREFIX, EVENT_TURN_DONE, EVENT_TURN_START,
};
#[cfg(feature = "sqlite")]
use crate::stdio_plugin::TAPE_TRAJECTORY_EVENTS;
#[cfg(feature = "sqlite")]
use crate::trace_db::{TraceDb, TrajectoryRecorder};
use crate::{
    non_empty, read_tape_meta_log, sess_id, BranchResume, CompactTapeLog, RecordOutcome,
    Subscription, TapeBranchSummary, TapeRecorder, TapeTargetSpec,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
pub use impromptu_core::state::{
    decode_scope_segment as decode_branch_segment, encode_scope_segment as encode_branch_segment,
};
use impromptu_core::{state_get, Context, StateFn, StatePutFn};
use impromptu_core::agent::{
    StatePatch, TurnEventHandleResult as EventHandleResult, TurnState as State,
};
use impromptu_core::tool::TrustedConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "sqlite")]
use tokio_util::sync::CancellationToken;

/// Default session identifier when none is explicitly assigned.
pub const DEFAULT_TAPE_SESSION_ID: &str = "default";
/// Default root branch identifier within a tape session.
pub const DEFAULT_TAPE_BRANCH_ID: &str = "main";
/// Plugin-state key written by [`crate::Tape`] and [`crate::TapePluginRuntime`] on `app.start`.
pub const TAPE_STATE_KEY: &str = "tape";

/// Canonical `(session_id, branch_id)` identity of a tape branch.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
pub struct TapeBranchScope {
    pub session_id: String,
    pub branch_id: String,
}

impl Default for TapeBranchScope {
    fn default() -> Self {
        Self {
            session_id: DEFAULT_TAPE_SESSION_ID.to_string(),
            branch_id: DEFAULT_TAPE_BRANCH_ID.to_string(),
        }
    }
}

impl TapeBranchScope {
    pub fn new(session_id: impl Into<String>, branch_id: impl Into<String>) -> Self {
        let s = session_id.into();
        let b = branch_id.into();
        Self {
            session_id: non_empty(&s).unwrap_or(DEFAULT_TAPE_SESSION_ID).to_string(),
            branch_id: non_empty(&b).unwrap_or(DEFAULT_TAPE_BRANCH_ID).to_string(),
        }
    }

    pub fn root(session_id: impl Into<String>) -> Self {
        Self::new(session_id, DEFAULT_TAPE_BRANCH_ID)
    }

    /// Formats `<namespace>.<encode(session_id)>.<encode(branch_id)>` using the shared
    /// collision-free `(session, branch)` state-key convention consumed by `packages/models/`
    /// (for example `models.virtual.<session>.<branch>`).
    pub fn scoped_key(&self, namespace: &str) -> String {
        let ns = namespace.trim().trim_end_matches('.');
        let suffix = self.encoded_suffix();
        if ns.is_empty() {
            suffix
        } else {
            format!("{ns}.{suffix}")
        }
    }

    /// Parses a `<namespace>.<encode(session_id)>.<encode(branch_id)>` key back into its
    /// [`TapeBranchScope`].
    pub fn parse_scoped_key(namespace: &str, full_key: &str) -> Option<Self> {
        let ns = namespace.trim().trim_end_matches('.');
        let rest = if ns.is_empty() {
            full_key
        } else {
            full_key.strip_prefix(ns)?.strip_prefix('.')?
        };
        let (enc_s, enc_b) = rest.split_once('.')?;
        if enc_b.contains('.') {
            return None;
        }
        let session_id = decode_branch_segment(enc_s)?;
        let branch_id = decode_branch_segment(enc_b)?;
        Some(Self { session_id, branch_id })
    }

    pub(crate) fn encoded_suffix(&self) -> String {
        format!(
            "{}.{}",
            encode_branch_segment(&self.session_id),
            encode_branch_segment(&self.branch_id)
        )
    }
}

/// Branch lineage metadata published at `state["tape"]` so branch-aware plugins (such as
/// `ModelRouter` virtual-model state in `packages/models/`) isolate and inherit `(session, branch)`
/// state across `--fork`, in-tape branching, `tape/rewind`, and `--resume` with zero sibling
/// plugin coupling.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeBranchMeta {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    pub session_id: String,
    pub branch_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_summary: Option<TapeBranchSummary>,
    /// Exact branch-scoped `<namespace>.<parent_session>.<parent_branch>` entries captured at
    /// the fork point (`parent_node_id`) so mid-history forks never inherit later mutations made
    /// on the parent branch in a shared `Store`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fork_state: BTreeMap<String, Value>,
}

impl TapeBranchMeta {
    pub fn scope(&self) -> TapeBranchScope {
        TapeBranchScope::new(&self.session_id, &self.branch_id)
    }

    pub fn parent_scope(&self) -> Option<TapeBranchScope> {
        match (
            self.parent_session_id.as_deref().and_then(non_empty),
            self.parent_branch_id.as_deref().and_then(non_empty),
        ) {
            (Some(s), Some(b)) => Some(TapeBranchScope::new(s, b)),
            _ => None,
        }
    }
}

/// Wraps a base [`StateFn`] (in-memory or `Store::scoped_state_fn`) so every lookup `key` reads
/// `<key>.<encode(session_id)>.<encode(branch_id)>`.
pub fn branch_state_fn(base: StateFn, scope: &TapeBranchScope) -> StateFn {
    let scope = scope.clone();
    Arc::new(move |key: String| {
        let scoped = scope.scoped_key(&key);
        base(scoped)
    })
}

/// Wraps a base [`StatePutFn`] (in-memory or `Store::scoped_state_put_fn`) so every mutation
/// `key` writes `<key>.<encode(session_id)>.<encode(branch_id)>`.
pub fn branch_state_put_fn(base: StatePutFn, scope: &TapeBranchScope) -> StatePutFn {
    let scope = scope.clone();
    Arc::new(move |patch: BTreeMap<String, Option<Value>>| {
        let mapped: BTreeMap<String, Option<Value>> =
            patch.into_iter().map(|(k, v)| (scope.scoped_key(&k), v)).collect();
        base(mapped)
    })
}

/// Constructs a matched `(StateFn, StatePutFn)` pair namespaced to `scope`.
pub fn branch_state_io(
    get: StateFn,
    put: StatePutFn,
    scope: &TapeBranchScope,
) -> (StateFn, StatePutFn) {
    (branch_state_fn(get, scope), branch_state_put_fn(put, scope))
}

fn parse_scope_obj(val: &Value) -> Option<TapeBranchScope> {
    let sid = val.get("session_id").and_then(Value::as_str).and_then(non_empty)?;
    let bid = val.get("branch_id").and_then(Value::as_str).and_then(non_empty)?;
    Some(TapeBranchScope::new(sid, bid))
}

fn overlay_scope_for_base(val: &Value, base: &TapeBranchScope) -> Option<TapeBranchScope> {
    let ts = val.get("tape_scope").and_then(parse_scope_obj)?;
    let active = val.get("scope").and_then(parse_scope_obj)?;
    (&ts == base && &active != base).then_some(active)
}

fn ns_matches_root(prefix: &str, root: &str) -> bool {
    prefix == root
        || prefix.strip_prefix(root).is_some_and(|rest| rest.starts_with('.'))
}

/// Atomically clones persisted `(session, branch)` entries for each namespace in `namespaces`
/// from `parent` (or an active `<root>.branch` overlay anchored on `parent`) into `child` via
/// `put` without modifying `parent`'s stored keys.
pub async fn fork_branch_state(
    state: &Option<StateFn>,
    put: &StatePutFn,
    parent: &TapeBranchScope,
    child: &TapeBranchScope,
    namespaces: &[&str],
) -> Result<BTreeMap<String, Value>, String> {
    if parent == child || namespaces.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut patch: BTreeMap<String, Option<Value>> = BTreeMap::new();
    let mut copied: BTreeMap<String, Value> = BTreeMap::new();
    for &ns in namespaces {
        let trimmed = ns.trim().trim_end_matches('.');
        if trimmed.is_empty() {
            continue;
        }
        let root = trimmed.split('.').next().unwrap_or(trimmed);
        let overlay = state_get(state, &format!("{root}.branch"))
            .await?
            .and_then(|v| overlay_scope_for_base(&v, parent));
        let source_val = match overlay {
            Some(ref ov) if ov != child => match state_get(state, &ov.scoped_key(trimmed)).await? {
                Some(v) => Some(v),
                None => state_get(state, &parent.scoped_key(trimmed)).await?,
            },
            _ => state_get(state, &parent.scoped_key(trimmed)).await?,
        };
        if let Some(val) = source_val {
            let child_key = child.scoped_key(trimmed);
            patch.insert(child_key.clone(), Some(val.clone()));
            copied.insert(child_key, val);
        }
    }
    if !patch.is_empty() {
        put(patch).await?;
    }
    Ok(copied)
}

/// Collects all `<namespace>.<encode(scope.session_id)>.<encode(scope.branch_id)>` entries from a
/// reconstructed `plugin_state` map (preserving exact fork-point snapshots for mid-history forks),
/// including entries belonging to any model-agnostic `<root>.branch` in-session overlay whose
/// `tape_scope` matches `scope` at that fork node.
pub fn extract_branch_scoped_entries(
    plugin_state: &BTreeMap<String, Value>,
    scope: &TapeBranchScope,
) -> BTreeMap<String, Value> {
    let suffix = format!(".{}", scope.encoded_suffix());
    let mut out: BTreeMap<String, Value> = plugin_state
        .iter()
        .filter(|(k, _)| {
            k.as_str() != TAPE_STATE_KEY
                && k.ends_with(&suffix)
                && !k[..k.len() - suffix.len()].is_empty()
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    for (bk, bv) in plugin_state {
        if bk == TAPE_STATE_KEY {
            continue;
        }
        let Some(root) = bk.strip_suffix(".branch").filter(|r| !r.is_empty()) else {
            continue;
        };
        let Some(active) = overlay_scope_for_base(bv, scope) else {
            continue;
        };
        out.insert(bk.clone(), bv.clone());
        let ov_suffix = format!(".{}", active.encoded_suffix());
        for (k, v) in plugin_state {
            if k == TAPE_STATE_KEY || !k.ends_with(&ov_suffix) {
                continue;
            }
            let prefix = &k[..k.len() - ov_suffix.len()];
            if !prefix.is_empty() && ns_matches_root(prefix, root) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

fn recorded_branch_id(ps: &BTreeMap<String, Value>) -> Option<String> {
    ps.get(TAPE_STATE_KEY)
        .and_then(|v| v.get("branch_id"))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(String::from)
}

fn known_branch_ids_compact(compact: &CompactTapeLog, path: &std::path::Path) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(b) = compact.log.header.branch_id.as_deref().and_then(non_empty) {
        out.insert(b.to_string());
    }
    if let Some(init) = compact.log.header.init_state.as_ref() {
        if let Some(b) = recorded_branch_id(&init.plugin_state) {
            out.insert(b);
        }
    }
    let mut seen_ptrs = HashSet::new();
    let mut blob_cache = HashMap::new();
    for (idx, ps) in compact.plugin_states.iter().enumerate() {
        if !seen_ptrs.insert(Arc::as_ptr(ps)) {
            continue;
        }
        if let Some(b) = compact.branch_id_at(path, idx, &mut blob_cache) {
            out.insert(b);
        }
    }
    out
}

fn alloc_unique_branch_id(known: &HashSet<String>, base: &str) -> String {
    if !known.contains(base) {
        return base.to_string();
    }
    let mut idx = 2u64;
    loop {
        let cand = format!("{base}.b{idx}");
        if !known.contains(&cand) {
            return cand;
        }
        idx = idx.saturating_add(1);
    }
}

/// Resolves the `(session_id, branch_id)` along `branch` (ending at `target_node_id`, or tail).
pub(crate) fn branch_scope_from_compact(
    compact: &CompactTapeLog,
    path: &std::path::Path,
    branch: &[usize],
) -> TapeBranchScope {
    let session_id = sess_id(compact.log.header.session_id.as_deref(), path);
    let mut seen_ptrs = HashSet::new();
    let mut blob_cache = HashMap::new();
    let from_nodes = branch.iter().rev().find_map(|&idx| {
        if !seen_ptrs.insert(Arc::as_ptr(&compact.plugin_states[idx])) {
            return None;
        }
        compact.branch_id_at(path, idx, &mut blob_cache)
    });
    let from_hdr = compact
        .log
        .header
        .branch_id
        .as_deref()
        .and_then(non_empty)
        .map(String::from)
        .or_else(|| {
            compact
                .log
                .header
                .init_state
                .as_ref()
                .and_then(|s| recorded_branch_id(&s.plugin_state))
        });
    let branch_id = from_nodes
        .or(from_hdr)
        .unwrap_or_else(|| DEFAULT_TAPE_BRANCH_ID.to_string());
    TapeBranchScope::new(session_id, branch_id)
}

pub(crate) fn resolve_append_branch_meta_from_compact(
    spec: &TapeTargetSpec,
    compact: &CompactTapeLog,
) -> TapeBranchMeta {
    let path_str = spec.path.display().to_string();
    let session_id = sess_id(compact.log.header.session_id.as_deref(), &spec.path);
    let target_id = spec
        .parent_node_id
        .as_deref()
        .and_then(non_empty)
        .map(String::from)
        .or_else(|| {
            compact
                .log
                .nodes
                .iter()
                .rev()
                .find_map(|n| n.id.as_deref().and_then(non_empty).map(String::from))
        });
    let branch = extract_branch_indices(&compact.log, target_id.as_deref()).unwrap_or_default();
    let base_scope = branch_scope_from_compact(compact, &spec.path, &branch);
    let is_non_tip_fork = match target_id.as_deref() {
        Some(tid) => compact.log.nodes.iter().any(|n| n.parent_id.as_deref() == Some(tid)),
        None => false,
    };
    if is_non_tip_fork {
        let tid = target_id.as_deref().unwrap_or("root");
        let known = known_branch_ids_compact(compact, &spec.path);
        let branch_id = alloc_unique_branch_id(&known, &format!("branch@{tid}"));
        let fork_ps = compact
            .last_non_empty_plugin_state(&spec.path, &branch)
            .ok()
            .filter(|ps| !ps.is_empty())
            .or_else(|| compact.log.header.init_state.as_ref().map(|s| s.plugin_state.clone()))
            .unwrap_or_default();
        let fork_state = extract_branch_scoped_entries(&fork_ps, &base_scope);
        return TapeBranchMeta {
            path: path_str,
            session_id,
            branch_id,
            parent_session_id: Some(base_scope.session_id),
            parent_branch_id: Some(base_scope.branch_id),
            parent_node_id: target_id,
            branch_summary: spec.branch_summary.clone(),
            fork_state,
        };
    }
    TapeBranchMeta {
        path: path_str,
        session_id: base_scope.session_id,
        branch_id: base_scope.branch_id,
        parent_session_id: None,
        parent_branch_id: None,
        parent_node_id: spec.parent_node_id.clone(),
        branch_summary: spec.branch_summary.clone(),
        fork_state: BTreeMap::new(),
    }
}

pub(crate) fn resolve_fork_branch_meta_from_resume(
    spec: &TapeTargetSpec,
    explicit_session: Option<&str>,
    parent: &BranchResume,
) -> TapeBranchMeta {
    let session_id = sess_id(explicit_session, &spec.path);
    let parent_scope = TapeBranchScope::new(&parent.session_id, &parent.branch_id);
    let parent_node_id = spec.parent_node_id.clone().or_else(|| parent.node_id.clone());
    let branch_id = if session_id != parent_scope.session_id {
        DEFAULT_TAPE_BRANCH_ID.to_string()
    } else {
        let anchor = parent_node_id.as_deref().unwrap_or("root");
        let mut known = HashSet::new();
        known.insert(parent_scope.branch_id.clone());
        alloc_unique_branch_id(&known, &format!("fork@{anchor}"))
    };
    let fork_state = extract_branch_scoped_entries(&parent.state.plugin_state, &parent_scope);
    TapeBranchMeta {
        path: spec.path.display().to_string(),
        session_id,
        branch_id,
        parent_session_id: Some(parent_scope.session_id),
        parent_branch_id: Some(parent_scope.branch_id),
        parent_node_id,
        branch_summary: spec.branch_summary.clone(),
        fork_state,
    }
}

/// Resolves [`TapeBranchMeta`] when opening a [`TapeTargetSpec`] (fresh session, linear `--resume`,
/// in-tape non-tip branch fork, or cross-tape `--fork`).
pub fn resolve_tape_branch_meta(
    spec: &TapeTargetSpec,
    explicit_session: Option<&str>,
) -> TapeBranchMeta {
    if spec.is_append {
        if let Ok(compact) = read_tape_meta_log(&spec.path) {
            return resolve_append_branch_meta_from_compact(spec, &compact);
        }
    }

    if let Some(parent_tape) = spec.parent_tape.as_deref() {
        if let Ok(parent) =
            reconstruct_branch_from_path(parent_tape, spec.parent_node_id.as_deref())
        {
            return resolve_fork_branch_meta_from_resume(spec, explicit_session, &parent);
        }
    }

    TapeBranchMeta {
        path: spec.path.display().to_string(),
        session_id: sess_id(explicit_session, &spec.path),
        branch_id: DEFAULT_TAPE_BRANCH_ID.to_string(),
        parent_session_id: None,
        parent_branch_id: None,
        parent_node_id: spec.parent_node_id.clone(),
        branch_summary: spec.branch_summary.clone(),
        fork_state: BTreeMap::new(),
    }
}

/// Computes the updated [`TapeBranchMeta`] when an active tape rewinds its head via `tape/rewind`
/// (creating a fresh isolated branch ID anchored at `new_head` so subsequent turns diverge cleanly
/// from the rewound branch).
pub(crate) fn rewound_tape_branch_meta(
    path: &std::path::Path,
    new_head: Option<&str>,
) -> Option<TapeBranchMeta> {
    let compact = read_tape_meta_log(path).ok()?;
    let session_id = sess_id(compact.log.header.session_id.as_deref(), path);
    let (base_scope, fork_ps) = match new_head.and_then(non_empty) {
        Some(tid) => {
            let branch = extract_branch_indices(&compact.log, Some(tid)).ok()?;
            let scope = branch_scope_from_compact(&compact, path, &branch);
            let ps = compact
                .last_non_empty_plugin_state(path, &branch)
                .ok()
                .filter(|ps| !ps.is_empty())
                .or_else(|| compact.log.header.init_state.as_ref().map(|s| s.plugin_state.clone()))
                .unwrap_or_default();
            (scope, ps)
        }
        None => {
            let hdr_bid = compact
                .log
                .header
                .branch_id
                .as_deref()
                .and_then(non_empty)
                .unwrap_or(DEFAULT_TAPE_BRANCH_ID);
            let scope = TapeBranchScope::new(&session_id, hdr_bid);
            let ps = compact
                .log
                .header
                .init_state
                .as_ref()
                .map(|s| s.plugin_state.clone())
                .unwrap_or_default();
            (scope, ps)
        }
    };
    let anchor = new_head.and_then(non_empty).unwrap_or("root");
    let known = known_branch_ids_compact(&compact, path);
    let branch_id = alloc_unique_branch_id(&known, &format!("branch@{anchor}"));
    let fork_state = extract_branch_scoped_entries(&fork_ps, &base_scope);
    Some(TapeBranchMeta {
        path: path.display().to_string(),
        session_id,
        branch_id,
        parent_session_id: Some(base_scope.session_id),
        parent_branch_id: Some(base_scope.branch_id),
        parent_node_id: new_head.and_then(non_empty).map(String::from),
        branch_summary: None,
        fork_state,
    })
}

pub(crate) const MAX_ACTIVE_TAPE_PARTITIONS: usize = 64;
pub(crate) const MAX_TRACKED_TURN_PARTITIONS: usize = 256;

/// Validated `(store_alias, trust_tier, acl_hash)` Tape partition identity mapped under
/// `<state_dir>/partitions/<store_alias>/<trust_tier>/<acl_hash>/`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
pub struct TapePartition {
    pub store_alias: String,
    pub trust_tier: String,
    pub acl_hash: String,
}

impl TapePartition {
    /// Validates and constructs a [`TapePartition`] fail-closed (rejecting `/`, `\`, `.`, `..`,
    /// NUL, and non-`[A-Za-z0-9_-]`; defaulting empty `acl_hash` to `"default"`).
    pub fn new(store_alias: &str, trust_tier: &str, acl_hash: &str) -> Result<Self, String> {
        TrustedConfig::validate_partition(store_alias, trust_tier, acl_hash).map(Self::from_tuple)
    }

    fn from_tuple((store_alias, trust_tier, acl_hash): (String, &'static str, String)) -> Self {
        Self { store_alias, trust_tier: trust_tier.to_string(), acl_hash }
    }

    /// Resolves a non-default partition from `trusted["turn_store"]` (returning `Ok(None)` for
    /// unscoped and primary `personal` default-ACL turns).
    pub fn from_trusted_non_default(
        trusted: &BTreeMap<String, Value>,
    ) -> Result<Option<Self>, String> {
        Ok(TrustedConfig::non_default_turn_partition(trusted)?.map(Self::from_tuple))
    }

    /// Resolves a non-default partition for an in-process [`Context`], including the host-only
    /// pre-start trace scope before `turn.start`.
    pub fn from_ctx_non_default(ctx: &Context) -> Result<Option<Self>, String> {
        Ok(TrustedConfig::non_default_trace_partition(ctx)?.map(Self::from_tuple))
    }

    /// Parses optional RPC query partition fields (`trust_tier` defaults to `"shared"`,
    /// `acl_hash` defaults to `"default"`). Rejects `trust_tier`/`acl_hash` without `store_alias`.
    pub fn from_optional_fields(
        store_alias: Option<&str>,
        trust_tier: Option<&str>,
        acl_hash: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let Some(alias) = store_alias else {
            if trust_tier.is_some() || acl_hash.is_some() {
                return Err(
                    "permission denied: trust_tier and acl_hash require store_alias".into(),
                );
            }
            return Ok(None);
        };
        let tier = trust_tier.unwrap_or(TrustedConfig::TRUST_TIER_SHARED);
        let acl = acl_hash.unwrap_or("");
        Self::new(alias, tier, acl).map(Some)
    }

    /// Returns the canonical `<store_alias>/<trust_tier>/<acl_hash>` partition key.
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.store_alias, self.trust_tier, self.acl_hash)
    }

    /// Returns `<state_dir>/partitions/<store_alias>/<trust_tier>/<acl_hash>` after re-validating
    /// every segment.
    pub fn dir(&self, state_dir: &Path) -> Result<PathBuf, String> {
        TrustedConfig::partition_dir(state_dir, &self.store_alias, &self.trust_tier, &self.acl_hash)
    }

    /// Returns `<state_dir>/partitions/<store_alias>/<trust_tier>/<acl_hash>/tape.jsonl`.
    pub fn tape_path(&self, state_dir: &Path) -> Result<PathBuf, String> {
        Ok(self.dir(state_dir)?.join("tape.jsonl"))
    }

    /// Returns `<state_dir>/partitions/<store_alias>/<trust_tier>/<acl_hash>/traces.db`.
    pub fn traces_db_path(&self, state_dir: &Path) -> Result<PathBuf, String> {
        Ok(self.dir(state_dir)?.join("traces.db"))
    }

    /// Returns the partition-relative tape path (never an absolute host filesystem path).
    pub fn relative_tape_path(&self) -> String {
        format!("partitions/{}/tape.jsonl", self.key())
    }

    fn scoped_session_id(&self, session_id: &str) -> String {
        let prefix = format!("part:{}:", self.key());
        if session_id.starts_with(&prefix) {
            session_id.to_string()
        } else {
            format!("{prefix}{session_id}")
        }
    }

    /// Namespaces a [`TapeBranchScope`] to this partition so branch-scoped state keys never
    /// collide across Stores, trust tiers, or `acl_hash` values.
    pub fn scope_branch(&self, scope: &TapeBranchScope) -> TapeBranchScope {
        TapeBranchScope::new(self.scoped_session_id(&scope.session_id), &scope.branch_id)
    }

    /// Scopes [`TapeBranchMeta`] to this partition and replaces `path` with the
    /// partition-relative key so raw absolute host paths are not exposed in shared `state["tape"]`.
    pub fn scope_branch_meta(&self, mut meta: TapeBranchMeta) -> TapeBranchMeta {
        meta.path = self.relative_tape_path();
        meta.session_id = self.scoped_session_id(&meta.session_id);
        meta.parent_session_id = meta.parent_session_id.map(|s| self.scoped_session_id(&s));
        meta.fork_state.clear();
        meta
    }
}

/// Constructs a matched `(StateFn, StatePutFn)` pair namespaced to `scope` and (when present)
/// `partition`, keeping primary `personal` (`None`) unchanged.
pub fn partition_branch_state_io(
    get: StateFn,
    put: StatePutFn,
    scope: &TapeBranchScope,
    partition: Option<&TapePartition>,
) -> (StateFn, StatePutFn) {
    match partition {
        Some(part) => branch_state_io(get, put, &part.scope_branch(scope)),
        None => branch_state_io(get, put, scope),
    }
}

pub(crate) fn infer_partition_root(
    explicit_state_dir: Option<&Path>,
    tape_path: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = explicit_state_dir.filter(|d| !d.as_os_str().is_empty()) {
        return Some(dir.to_path_buf());
    }
    let path = tape_path?;
    let par = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Some(
        par.parent()
            .filter(|gd| gd.ends_with("trajectories"))
            .and_then(Path::parent)
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(par)
            .to_path_buf(),
    )
}

#[derive(Clone, Default)]
pub(crate) struct PartitionAppStart {
    pub rid: u64,
    pub subscriptions: Vec<Subscription>,
    pub trace_id: Option<String>,
    pub model: Option<String>,
}

fn open_partition_recorder(
    root: &Path,
    part: &TapePartition,
    start: &PartitionAppStart,
    app_st: &State,
) -> Result<(TapeRecorder, Option<TapeBranchMeta>), String> {
    let path = part.tape_path(root)?;
    let is_append = std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 0);
    let spec = TapeTargetSpec {
        path,
        is_append,
        parent_tape: None,
        parent_node_id: None,
        restore_on_turn_start: false,
        branch_summary: None,
    };
    let mut rec = TapeRecorder::new(
        spec,
        start.subscriptions.clone(),
        start.trace_id.clone(),
        start.model.clone(),
    );
    let meta = rec
        .on_app_start(start.rid, app_st, app_st.tool_specs.clone(), Vec::new(), None, None)
        .map(|m| part.scope_branch_meta(m));
    if let Some(ref m) = meta {
        rec.set_branch_meta(Some(m.clone()));
    }
    Ok((rec, meta))
}

pub(crate) struct InProcPartitionMap {
    root: Option<PathBuf>,
    app_start: Option<PartitionAppStart>,
    recorders: BTreeMap<TapePartition, TapeRecorder>,
    order: VecDeque<TapePartition>,
}

impl InProcPartitionMap {
    pub(crate) fn new(root: Option<PathBuf>) -> Self {
        Self { root, app_start: None, recorders: BTreeMap::new(), order: VecDeque::new() }
    }

    pub(crate) fn set_app_start(&mut self, start: PartitionAppStart) {
        self.app_start = Some(start);
    }

    pub(crate) fn on_app_shutdown(&mut self, rid: u64) {
        self.recorders.retain(|_, rec| {
            rec.on_app_shutdown(rid);
            rec.is_active()
        });
        self.order.retain(|k| self.recorders.contains_key(k));
    }

    pub(crate) fn record_event(
        &mut self,
        part: &TapePartition,
        kind: &str,
        pl: Value,
        app_st: &State,
    ) -> (Option<TapeBranchMeta>, Option<String>) {
        let (Some(ref root), Some(ref start)) = (&self.root, &self.app_start) else {
            return (None, None);
        };
        self.order.retain(|k| k != part);
        self.order.push_back(part.clone());
        let mut new_meta = None;
        if !self.recorders.contains_key(part) {
            while self.recorders.len() >= MAX_ACTIVE_TAPE_PARTITIONS {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if &oldest != part {
                    if let Some(mut evicted) = self.recorders.remove(&oldest) {
                        let _ = evicted.flush();
                    }
                }
            }
            match open_partition_recorder(root, part, start, app_st) {
                Ok((rec, meta)) => {
                    new_meta = meta;
                    self.recorders.insert(part.clone(), rec);
                }
                Err(e) => return (None, Some(e)),
            }
        }
        let rec = self.recorders.get_mut(part).expect("inserted partition recorder");
        let had_meta = rec.branch_meta().is_some();
        rec.on_event(kind, pl, app_st);
        if !had_meta {
            if let Some(raw_meta) = rec.branch_meta().cloned() {
                let scoped = part.scope_branch_meta(raw_meta);
                rec.set_branch_meta(Some(scoped.clone()));
                new_meta = Some(scoped);
            }
        }
        (new_meta, rec.error().map(str::to_owned))
    }
}

#[derive(Clone)]
enum TurnBinding {
    Primary,
    Partition(TapePartition),
    Invalid,
}

pub(crate) enum TurnPartitionRoute {
    Primary,
    Partition(TapePartition),
    SkipInvalid,
}

#[derive(Default)]
struct TurnPartitionIndex {
    active: BTreeMap<u64, TurnBinding>,
    active_order: VecDeque<u64>,
    completed: BTreeMap<u64, TurnBinding>,
    completed_order: VecDeque<u64>,
    max_evicted_turn: u64,
}

impl TurnPartitionIndex {
    fn note_evicted(&mut self, turn: u64, binding: Option<TurnBinding>) {
        if matches!(binding, Some(TurnBinding::Partition(_) | TurnBinding::Invalid)) {
            self.max_evicted_turn = self.max_evicted_turn.max(turn);
        }
    }

    fn remove(&mut self, turn: u64) {
        self.active.remove(&turn);
        self.active_order.retain(|&t| t != turn);
        self.completed.remove(&turn);
        self.completed_order.retain(|&t| t != turn);
    }

    fn bind_primary_start(&mut self, turn: u64) {
        if turn == 0 {
            return;
        }
        if turn <= self.max_evicted_turn {
            self.bind_active(turn, TurnBinding::Primary);
        } else {
            self.remove(turn);
        }
    }

    fn bind_active(&mut self, turn: u64, binding: TurnBinding) {
        if turn == 0 {
            return;
        }
        self.completed.remove(&turn);
        self.completed_order.retain(|&t| t != turn);
        self.active_order.retain(|&t| t != turn);
        self.active_order.push_back(turn);
        self.active.insert(turn, binding);
        while self.active.len() > MAX_TRACKED_TURN_PARTITIONS {
            let Some(oldest) = self.active_order.pop_front() else {
                break;
            };
            let evicted = self.active.remove(&oldest);
            self.note_evicted(oldest, evicted);
        }
    }

    fn mark_completed(&mut self, turn: u64, binding: TurnBinding) {
        if turn == 0 {
            return;
        }
        self.active.remove(&turn);
        self.active_order.retain(|&t| t != turn);
        self.completed_order.retain(|&t| t != turn);
        self.completed_order.push_back(turn);
        self.completed.insert(turn, binding);
        while self.completed.len() > MAX_TRACKED_TURN_PARTITIONS {
            let Some(oldest) = self.completed_order.pop_front() else {
                break;
            };
            let evicted = self.completed.remove(&oldest);
            self.note_evicted(oldest, evicted);
        }
    }

    fn resolve(
        &mut self,
        kind: &str,
        turn: u64,
        payload: &Value,
        trusted: &BTreeMap<String, Value>,
    ) -> Result<TurnPartitionRoute, String> {
        if matches!(kind, EVENT_APP_START | EVENT_APP_SHUTDOWN) {
            return Ok(TurnPartitionRoute::Primary);
        }
        let is_denied_pre_start = |pl: &Value| {
            pl.get("status").and_then(Value::as_str) == Some("denied")
                && !pl.get("event").is_some_and(Value::is_object)
        };
        let is_pre_start_denial = kind == EVENT_TURN_DONE && is_denied_pre_start(payload);
        let is_pre_start_denial_cb = kind == "trace.callback"
            && payload.pointer("/input/kind").and_then(Value::as_str) == Some(EVENT_TURN_DONE)
            && payload.pointer("/input/payload").is_some_and(is_denied_pre_start);
        if trusted.get("turn_store").is_some_and(|v| !v.is_null()) {
            return match TapePartition::from_trusted_non_default(trusted) {
                Ok(None) => {
                    if matches!(kind, EVENT_TURN_START | "trace.config") {
                        self.bind_primary_start(turn);
                    }
                    Ok(TurnPartitionRoute::Primary)
                }
                Ok(Some(part)) => {
                    if turn > 0 {
                        let b = TurnBinding::Partition(part.clone());
                        if matches!(kind, EVENT_TURN_START | "trace.config") {
                            self.bind_active(turn, b);
                        } else if kind == EVENT_TURN_DONE {
                            if !is_pre_start_denial {
                                self.mark_completed(turn, b);
                            }
                        } else if !is_pre_start_denial_cb && !self.completed.contains_key(&turn) {
                            self.bind_active(turn, b);
                        }
                    }
                    Ok(TurnPartitionRoute::Partition(part))
                }
                Err(err) => {
                    if turn > 0 {
                        if kind == EVENT_TURN_DONE {
                            if !is_pre_start_denial {
                                self.mark_completed(turn, TurnBinding::Invalid);
                            }
                        } else if !is_pre_start_denial_cb {
                            self.bind_active(turn, TurnBinding::Invalid);
                        }
                    }
                    if matches!(kind, EVENT_TURN_DONE | "turn.error")
                        || kind.starts_with(EVENT_TRACE_PREFIX)
                    {
                        Ok(TurnPartitionRoute::SkipInvalid)
                    } else {
                        Err(err)
                    }
                }
            };
        }
        if kind == EVENT_TURN_START
            || (kind == "trace.config" && self.completed.contains_key(&turn))
        {
            self.bind_primary_start(turn);
            return Ok(TurnPartitionRoute::Primary);
        }
        let is_lifecycle_cb = kind == "trace.callback"
            && matches!(
                payload.pointer("/input/kind").and_then(Value::as_str),
                Some(EVENT_APP_START | EVENT_APP_SHUTDOWN)
            );
        if turn == 0 || is_lifecycle_cb {
            return Ok(TurnPartitionRoute::Primary);
        }
        let bound = self.active.get(&turn).or_else(|| self.completed.get(&turn)).cloned();
        match bound {
            Some(binding) => {
                if kind == EVENT_TURN_DONE && !is_pre_start_denial {
                    self.mark_completed(turn, binding.clone());
                }
                match binding {
                    TurnBinding::Primary => Ok(TurnPartitionRoute::Primary),
                    TurnBinding::Partition(p) => Ok(TurnPartitionRoute::Partition(p)),
                    TurnBinding::Invalid => Ok(TurnPartitionRoute::SkipInvalid),
                }
            }
            None if turn <= self.max_evicted_turn => Ok(TurnPartitionRoute::SkipInvalid),
            None => Ok(TurnPartitionRoute::Primary),
        }
    }
}

pub(crate) fn parse_event_state_into(
    state_cache: &mut Arc<State>,
    kind: &str,
    raw_state: Option<Value>,
    replace_ps_on_reset: bool,
) -> Result<Arc<State>, RpcError> {
    let Some(v) = raw_state.filter(|v| !v.is_null()) else {
        return Ok(Arc::new(State::default()));
    };
    let delta_reset = v
        .get("__delta")
        .map(|d| d.get("reset").and_then(Value::as_bool) == Some(true));
    let has_sys = v.get("system_prompt").is_some();
    let parsed = serde_json::from_value::<State>(v).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("invalid state payload on '{kind}': {e}"),
        )
    })?;
    let Some(reset) = delta_reset else {
        return Ok(Arc::new(parsed));
    };
    let cache = Arc::make_mut(state_cache);
    if reset {
        cache.messages = parsed.messages;
    } else if !parsed.messages.is_empty() {
        let dst = Arc::make_mut(&mut cache.messages);
        match Arc::try_unwrap(parsed.messages) {
            Ok(mut msgs) => dst.append(&mut msgs),
            Err(shared) => dst.extend(shared.iter().cloned()),
        }
    }
    if has_sys {
        cache.system_prompt = parsed.system_prompt;
    }
    cache.turns = parsed.turns;
    cache.shutting_down = parsed.shutting_down;
    if replace_ps_on_reset && reset {
        cache.plugin_state = parsed.plugin_state;
    } else {
        cache.plugin_state.extend(parsed.plugin_state);
    }
    Ok(Arc::clone(state_cache))
}

#[derive(Default)]
struct OopPartitionSlot {
    recorder: Option<TapeRecorder>,
    #[cfg(feature = "sqlite")]
    trajectory: Option<TrajectoryRecorder>,
    state_cache: Arc<State>,
    pending_branch_meta: Option<TapeBranchMeta>,
}

pub(crate) struct OopPartitionConfig {
    pub root: Option<PathBuf>,
    pub record_tape: bool,
    #[cfg(feature = "sqlite")]
    pub record_trajectory: bool,
    pub subscriptions: Vec<Subscription>,
    pub model: Option<String>,
}

pub(crate) struct PartitionEventCtx<'a> {
    pub kind: &'a str,
    #[cfg(feature = "sqlite")]
    pub turn: u64,
    pub payload: Value,
    pub raw_state: Option<Value>,
    pub is_rpc: bool,
    pub tape_enabled: bool,
    #[cfg(feature = "sqlite")]
    pub agent_id: &'a str,
    pub trace_id: Option<&'a str>,
    #[cfg(feature = "sqlite")]
    pub stop: &'a CancellationToken,
}

pub(crate) struct OopPartitionManager {
    cfg: OopPartitionConfig,
    app_start: Option<PartitionAppStart>,
    index: TurnPartitionIndex,
    slots: BTreeMap<TapePartition, OopPartitionSlot>,
    order: VecDeque<TapePartition>,
}

impl OopPartitionManager {
    pub(crate) fn new(cfg: OopPartitionConfig) -> Self {
        Self {
            cfg,
            app_start: None,
            index: TurnPartitionIndex::default(),
            slots: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }

    pub(crate) fn note_app_start(&mut self, rid: u64, trace_id: Option<&str>) {
        self.index = TurnPartitionIndex::default();
        self.app_start = Some(PartitionAppStart {
            rid,
            subscriptions: self.cfg.subscriptions.clone(),
            trace_id: trace_id.map(str::to_owned),
            model: self.cfg.model.clone(),
        });
    }

    pub(crate) fn resolve_route(
        &mut self,
        kind: &str,
        turn: u64,
        payload: &Value,
        trusted: &BTreeMap<String, Value>,
    ) -> Result<TurnPartitionRoute, String> {
        self.index.resolve(kind, turn, payload, trusted)
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn active_trajectory(&self, part: &TapePartition) -> Option<TrajectoryRecorder> {
        self.slots.get(part)?.trajectory.clone()
    }

    pub(crate) async fn on_app_shutdown(&mut self, rid: u64) {
        for slot in self.slots.values_mut() {
            #[cfg(feature = "sqlite")]
            if let Some(ref traj) = slot.trajectory {
                traj.flush_all().await;
            }
            if let Some(mut rec) = slot.recorder.take() {
                rec.on_app_shutdown(rid);
                let _ = rec.flush();
                if rec.is_active() {
                    slot.recorder = Some(rec);
                }
            }
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        for slot in self.slots.values_mut() {
            #[cfg(feature = "sqlite")]
            if let Some(ref traj) = slot.trajectory {
                traj.flush_all().await;
            }
            if let Some(ref mut rec) = slot.recorder {
                let _ = rec.flush();
            }
        }
    }

    async fn slot_mut(&mut self, part: &TapePartition) -> &mut OopPartitionSlot {
        self.order.retain(|k| k != part);
        self.order.push_back(part.clone());
        if !self.slots.contains_key(part) {
            while self.slots.len() >= MAX_ACTIVE_TAPE_PARTITIONS {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if &oldest != part {
                    if let Some(mut evicted) = self.slots.remove(&oldest) {
                        #[cfg(feature = "sqlite")]
                        if let Some(ref traj) = evicted.trajectory {
                            traj.flush_all().await;
                        }
                        if let Some(ref mut rec) = evicted.recorder {
                            let _ = rec.flush();
                        }
                    }
                }
            }
            self.slots.insert(part.clone(), OopPartitionSlot::default());
        }
        self.slots.get_mut(part).expect("inserted partition slot")
    }

    pub(crate) async fn handle_event(
        &mut self,
        part: &TapePartition,
        mut ev: PartitionEventCtx<'_>,
    ) -> Result<EventHandleResult, RpcError> {
        let root = self.cfg.root.clone();
        let record_tape = ev.tape_enabled && self.cfg.record_tape;
        #[cfg(feature = "sqlite")]
        let record_traj = ev.tape_enabled && self.cfg.record_trajectory;
        let start = self.app_start.clone().unwrap_or_else(|| PartitionAppStart {
            rid: 0,
            subscriptions: self.cfg.subscriptions.clone(),
            trace_id: ev.trace_id.map(str::to_owned),
            model: self.cfg.model.clone(),
        });
        let slot = self.slot_mut(part).await;
        let state =
            parse_event_state_into(&mut slot.state_cache, ev.kind, ev.raw_state.take(), true)?;

        let mut rec_err = None;
        if record_tape {
            if let Some(ref rdir) = root {
                if slot.recorder.is_none() {
                    match open_partition_recorder(rdir, part, &start, &state) {
                        Ok((rec, meta)) => {
                            slot.pending_branch_meta = meta;
                            slot.recorder = Some(rec);
                        }
                        Err(e) => rec_err = Some(e),
                    }
                }
                if let Some(ref mut rec) = slot.recorder {
                    let had_meta = rec.branch_meta().is_some();
                    if ev.kind.starts_with(EVENT_TRACE_PREFIX) {
                        let _ = rec.record_event(ev.kind, ev.payload.clone(), &state);
                    } else if ev.kind == EVENT_TURN_DONE {
                        let outcome = rec.record_event(ev.kind, ev.payload.clone(), &state);
                        if outcome != RecordOutcome::Failed {
                            let _ = rec.flush();
                        }
                    } else if ev.is_rpc {
                        let _ = rec.probe_recovery();
                    }
                    if !had_meta {
                        if let Some(raw_meta) = rec.branch_meta().cloned() {
                            let scoped = part.scope_branch_meta(raw_meta);
                            rec.set_branch_meta(Some(scoped.clone()));
                            slot.pending_branch_meta = Some(scoped);
                        }
                    }
                    rec_err = rec.error().map(str::to_owned);
                }
            }
        }

        #[cfg(feature = "sqlite")]
        if record_traj
            && !ev.kind.starts_with(EVENT_TRACE_PREFIX)
            && TAPE_TRAJECTORY_EVENTS.contains(&ev.kind)
        {
            if let Some(ref rdir) = root {
                if slot.trajectory.is_none() && !ev.stop.is_cancelled() {
                    if let Ok(db_path) = part.traces_db_path(rdir) {
                        let agent = ev.agent_id.to_owned();
                        let stop = ev.stop.child_token();
                        let opened = tokio::task::spawn_blocking(move || {
                            if let Some(par) = db_path.parent() {
                                std::fs::create_dir_all(par).map_err(|e| e.to_string())?;
                            }
                            TraceDb::open(db_path)
                        })
                        .await
                        .ok()
                        .and_then(Result::ok);
                        if let Some(db) = opened {
                            slot.trajectory = Some(TrajectoryRecorder::new(db, agent, stop));
                        }
                    }
                }
                if let Some(ref traj) = slot.trajectory {
                    let mut traj_pl = ev.payload;
                    if let Some(obj) = traj_pl.as_object_mut() {
                        obj.insert(
                            "store_alias".to_string(),
                            Value::String(part.store_alias.clone()),
                        );
                        if !obj.contains_key("trace_id") {
                            if let Some(tid) = ev.trace_id {
                                obj.insert("trace_id".into(), Value::String(tid.to_owned()));
                            }
                        }
                        if !obj.contains_key("session_id") {
                            if let Some(sid) = slot
                                .recorder
                                .as_ref()
                                .and_then(|r| r.branch_meta().map(|bm| bm.session_id.clone()))
                            {
                                obj.insert("session_id".into(), Value::String(sid));
                            }
                        }
                    }
                    traj.handle(ev.kind, ev.turn, traj_pl, &state).await;
                }
            }
        }

        if !ev.is_rpc {
            return Ok(EventHandleResult::default());
        }
        if let Some(err) = rec_err {
            return Err(RpcError::new(RpcErrorCode::InternalError, err));
        }
        let patch = if ev.tape_enabled && ev.kind == EVENT_TURN_START {
            slot.pending_branch_meta.take().and_then(|bm| {
                serde_json::to_value(&bm).ok().map(|mv| {
                    let mut p = StatePatch::default();
                    p.plugin_state_patch.insert(TAPE_STATE_KEY.into(), mv);
                    p
                })
            })
        } else {
            None
        };
        Ok(EventHandleResult { patch, ..Default::default() })
    }
}

#[cfg(test)]
mod partition_tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    #[tokio::test]
    async fn m1_3b_partition_validation_branch_state_and_index_eviction() {
        let too_long = "a".repeat(TrustedConfig::MAX_ACL_HASH_LEN + 1);
        for bad in ["../x", "..", ".", "a/b", "a\\b", "a\0b", "a b", too_long.as_str()] {
            assert!(TapePartition::new("team-a", "shared", bad).is_err(), "acl {bad:?}");
            assert!(TapePartition::new(bad, "shared", "ok").is_err(), "alias {bad:?}");
        }
        assert!(TapePartition::new("", "shared", "ok").is_err());
        assert!(TapePartition::new("team-a", "admin", "ok").is_err());
        assert_eq!(TapePartition::new("team-a", "shared", "").unwrap().acl_hash, "default");
        assert!(TapePartition::from_optional_fields(None, Some("shared"), None).is_err());

        let sec = TapePartition::new("team-a", "shared", "sec").unwrap();
        let gen = TapePartition::new("team-a", "shared", "gen").unwrap();
        let meta = sec.scope_branch_meta(TapeBranchMeta {
            path: "/secret/host/path/tape.jsonl".into(),
            session_id: "s1".into(),
            branch_id: "main".into(),
            fork_state: BTreeMap::from([("k".into(), json!("leak"))]),
            ..Default::default()
        });
        assert_eq!(meta.path, "partitions/team-a/shared/sec/tape.jsonl");
        assert_eq!(meta.session_id, "part:team-a/shared/sec:s1");
        assert!(meta.fork_state.is_empty());

        let kv = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
        let (kr, kw) = (Arc::clone(&kv), Arc::clone(&kv));
        let base_get: StateFn = Arc::new(move |k| {
            let v = kr.lock().unwrap().get(&k).cloned();
            Box::pin(async move { Ok(v) })
        });
        let base_put: StatePutFn = Arc::new(move |patch| {
            let mut g = kw.lock().unwrap();
            for (k, v) in patch {
                match v {
                    Some(val) => drop(g.insert(k, val)),
                    None => drop(g.remove(&k)),
                }
            }
            Box::pin(async { Ok(()) })
        });
        let scope = TapeBranchScope::new("s1", "main");
        let (pg, pp) = partition_branch_state_io(base_get.clone(), base_put.clone(), &scope, None);
        let (sg, sp) =
            partition_branch_state_io(base_get.clone(), base_put.clone(), &scope, Some(&sec));
        let (gg, _) = partition_branch_state_io(base_get, base_put, &scope, Some(&gen));
        pp(BTreeMap::from([("note".into(), Some(json!("PRI")))])).await.unwrap();
        sp(BTreeMap::from([("note".into(), Some(json!("SEC")))])).await.unwrap();
        assert_eq!(pg("note".into()).await.unwrap(), Some(json!("PRI")));
        assert_eq!(sg("note".into()).await.unwrap(), Some(json!("SEC")));
        assert_eq!(gg("note".into()).await.unwrap(), None);

        // Bounded eviction fails closed (SkipInvalid) for evicted shared turns, never Primary.
        let mut idx = TurnPartitionIndex::default();
        let trusted = BTreeMap::from([(
            "turn_store".into(),
            json!({"origin_alias": "team-a", "origin_profile": "shared", "acl_hash": "sec"}),
        )]);
        let empty = BTreeMap::new();
        let total = (MAX_TRACKED_TURN_PARTITIONS + 2) as u64;
        for t in 1..=total {
            assert!(matches!(
                idx.resolve(EVENT_TURN_START, t, &json!({}), &trusted).unwrap(),
                TurnPartitionRoute::Partition(_)
            ));
            assert!(matches!(
                idx.resolve(EVENT_TURN_DONE, t, &json!({"status": "completed"}), &trusted).unwrap(),
                TurnPartitionRoute::Partition(_)
            ));
        }
        assert_eq!(idx.completed.len(), MAX_TRACKED_TURN_PARTITIONS);
        assert!(matches!(
            idx.resolve("trace.event", 1, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::SkipInvalid
        ));
        assert!(matches!(
            idx.resolve("trace.event", total, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::Partition(_)
        ));
        assert!(matches!(
            idx.resolve("trace.callback", 0, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::Primary
        ));
        assert!(matches!(
            idx.resolve("trace.event", total + 1, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::Primary
        ));

        // Preempted partitioned turn reusing `num` rebinds on the next turn's `trace.config`
        // (both unstamped primary and stamped different partition) before `turn.start` arrives.
        let reused = total + 2;
        assert!(matches!(
            idx.resolve(EVENT_TURN_START, reused, &json!({}), &trusted).unwrap(),
            TurnPartitionRoute::Partition(_)
        ));
        assert!(matches!(
            idx.resolve("trace.config", reused, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::Partition(_)
        ));
        assert!(matches!(
            idx.resolve(EVENT_TURN_DONE, reused, &json!({"status": "preempted"}), &trusted).unwrap(),
            TurnPartitionRoute::Partition(_)
        ));
        assert!(matches!(
            idx.resolve("trace.config", reused, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::Primary
        ));
        assert!(matches!(
            idx.resolve("trace.callback", reused, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::Primary
        ));
        let gen_trusted = BTreeMap::from([(
            "turn_store".into(),
            json!({"origin_alias": "team-a", "origin_profile": "shared", "acl_hash": "gen"}),
        )]);
        let _ = idx.resolve(EVENT_TURN_START, reused, &json!({}), &trusted).unwrap();
        let _ = idx
            .resolve(EVENT_TURN_DONE, reused, &json!({"status": "preempted"}), &trusted)
            .unwrap();
        assert!(matches!(
            idx.resolve("trace.config", reused, &json!({}), &gen_trusted).unwrap(),
            TurnPartitionRoute::Partition(ref p) if p == &gen
        ));
        assert!(matches!(
            idx.resolve("trace.callback", reused, &json!({}), &empty).unwrap(),
            TurnPartitionRoute::Partition(ref p) if p == &gen
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn m1_3b_partition_lru_eviction_preserves_root_stop_token() {
        use std::sync::atomic::{AtomicU64, Ordering};

        struct DirGuard(PathBuf);
        impl Drop for DirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "it-part-lru-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = DirGuard(dir.clone());

        let mut mgr = OopPartitionManager::new(OopPartitionConfig {
            root: Some(dir.clone()),
            record_tape: false,
            record_trajectory: true,
            subscriptions: Vec::new(),
            model: None,
        });
        mgr.note_app_start(1, None);
        let stop = CancellationToken::new();

        let count = MAX_ACTIVE_TAPE_PARTITIONS + 1;
        for i in 0..count {
            let part = TapePartition::new("team-a", "shared", &format!("acl_{i}")).unwrap();
            let turn = (i + 1) as u64;
            mgr.handle_event(
                &part,
                PartitionEventCtx {
                    kind: EVENT_TURN_START,
                    turn,
                    payload: json!({"turn": turn, "user_input": format!("msg_{i}")}),
                    raw_state: None,
                    is_rpc: true,
                    tape_enabled: true,
                    agent_id: "agent:lru",
                    trace_id: None,
                    stop: &stop,
                },
            )
            .await
            .unwrap();
        }

        assert!(
            !stop.is_cancelled(),
            "evicting a partition TrajectoryRecorder must not cancel root stop token"
        );
        assert_eq!(mgr.slots.len(), MAX_ACTIVE_TAPE_PARTITIONS);
        let first = TapePartition::new("team-a", "shared", "acl_0").unwrap();
        assert!(mgr.active_trajectory(&first).is_none(), "oldest slot should be evicted");
        let last = TapePartition::new(
            "team-a",
            "shared",
            &format!("acl_{MAX_ACTIVE_TAPE_PARTITIONS}"),
        )
        .unwrap();
        let last_db = last.traces_db_path(&dir).unwrap();
        assert!(last_db.is_file(), "65th partition must still open traces.db");
        let last_traj = mgr.active_trajectory(&last).expect("65th partition trajectory active");
        assert_eq!(last_traj.db().tail_all(10).unwrap().len(), 1);
        mgr.shutdown().await;
    }
}
