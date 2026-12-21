//! Collision-free `(session, branch)` tape lineage metadata ([`TapeBranchScope`],
//! [`TapeBranchMeta`]) and `(session, branch)`-keyed [`StateFn`] / [`StatePutFn`] persistence
//! adapters surviving in-tape branching, cross-tape `--fork` / `/fork`, `Context::fork`, and
//! `--resume` over both in-memory state and shared durable `Store` backends.

use crate::branch_ops::extract_branch_indices;
use crate::replay::reconstruct_branch_from_path;
use crate::{
    non_empty, read_compact_tape_log, sess_id, CompactTapeLog, TapeBranchSummary, TapeTargetSpec,
};
use impromptu_core::{state_get, StateFn, StatePutFn};
use impromptu_turn::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

pub use impromptu_store::{
    decode_scope_segment as decode_branch_segment, encode_scope_segment as encode_branch_segment,
};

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
    /// collision-free `(session, branch)` state-key convention consumed by `plugins/models/`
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
/// `ModelRouter` virtual-model state in `plugins/models/`) isolate and inherit `(session, branch)`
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

/// Resolves [`TapeBranchMeta`] when opening a [`TapeTargetSpec`] (fresh session, linear `--resume`,
/// in-tape non-tip branch fork, or cross-tape `--fork`).
pub fn resolve_tape_branch_meta(
    spec: &TapeTargetSpec,
    explicit_session: Option<&str>,
) -> TapeBranchMeta {
    let path_str = spec.path.display().to_string();
    if spec.is_append {
        if let Ok(compact) = read_compact_tape_log(&spec.path) {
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
            let branch =
                extract_branch_indices(&compact.log, target_id.as_deref()).unwrap_or_default();
            let base_scope = branch_scope_from_compact(&compact, &spec.path, &branch);
            let is_non_tip_fork = match target_id.as_deref() {
                Some(tid) => compact.log.nodes.iter().any(|n| n.parent_id.as_deref() == Some(tid)),
                None => false,
            };
            if is_non_tip_fork {
                let tid = target_id.as_deref().unwrap_or("root");
                let known = known_branch_ids_compact(&compact, &spec.path);
                let branch_id = alloc_unique_branch_id(&known, &format!("branch@{tid}"));
                let fork_ps = compact
                    .last_non_empty_plugin_state(&spec.path, &branch)
                    .ok()
                    .filter(|ps| !ps.is_empty())
                    .or_else(|| {
                        compact.log.header.init_state.as_ref().map(|s| s.plugin_state.clone())
                    })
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
            return TapeBranchMeta {
                path: path_str,
                session_id: base_scope.session_id,
                branch_id: base_scope.branch_id,
                parent_session_id: None,
                parent_branch_id: None,
                parent_node_id: spec.parent_node_id.clone(),
                branch_summary: spec.branch_summary.clone(),
                fork_state: BTreeMap::new(),
            };
        }
    }

    let session_id = sess_id(explicit_session, &spec.path);
    if let Some(parent_tape) = spec.parent_tape.as_deref() {
        if let Ok(parent) =
            reconstruct_branch_from_path(parent_tape, spec.parent_node_id.as_deref())
        {
            let parent_scope = TapeBranchScope::new(&parent.session_id, &parent.branch_id);
            let parent_node_id = spec.parent_node_id.clone().or(parent.node_id);
            let branch_id = if session_id != parent_scope.session_id {
                DEFAULT_TAPE_BRANCH_ID.to_string()
            } else {
                let anchor = parent_node_id.as_deref().unwrap_or("root");
                let mut known = HashSet::new();
                known.insert(parent_scope.branch_id.clone());
                alloc_unique_branch_id(&known, &format!("fork@{anchor}"))
            };
            let fork_state =
                extract_branch_scoped_entries(&parent.state.plugin_state, &parent_scope);
            return TapeBranchMeta {
                path: path_str,
                session_id,
                branch_id,
                parent_session_id: Some(parent_scope.session_id),
                parent_branch_id: Some(parent_scope.branch_id),
                parent_node_id,
                branch_summary: spec.branch_summary.clone(),
                fork_state,
            };
        }
    }

    TapeBranchMeta {
        path: path_str,
        session_id,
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
    let compact = read_compact_tape_log(path).ok()?;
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
