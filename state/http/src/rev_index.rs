//! Domain-free, bounded, fail-closed revision index and atomic `0600`
//! checkpoint store for scoped 6-part weak `ETag`s.

use crate::device_auth::enforce_mode_0600;
use crate::handlers::QueryRequest;
use impromptu_core::state::{
    node_visibility_markers, normalize_filter_tags, normalize_tag, validate_edge_kind,
    IncomingTreeQuery, StoreBackend, StoreEvent, StoreEventKind, StoreRead, StoreReadResult,
    StoreSyncMeta, TagExclusion, TaggedPageQuery, MAX_SNAPSHOT_READS,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Schema version for on-disk `rev_state_*.json` checkpoints.
pub(crate) const REV_CHECKPOINT_SCHEMA_VERSION: u32 = 1;
/// Hard size ceiling enforced when reading or writing a checkpoint file.
pub(crate) const MAX_REV_CHECKPOINT_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of member node IDs tracked for a single observed tree.
pub(crate) const DEFAULT_MAX_TREE_MEMBERS: usize = 2_048;

const DEFAULT_MAX_NODE_REVS: usize = 16_384;
const DEFAULT_MAX_NODE_TAGS: usize = 16_384;
const DEFAULT_MAX_TAG_REVS: usize = 4_096;
const DEFAULT_MAX_EDGE_ENDPOINT_REVS: usize = 16_384;
const DEFAULT_MAX_EDGE_KIND_REVS: usize = 1_024;
const DEFAULT_MAX_TRACKED_TREES: usize = 1_024;
const DEFAULT_MAX_BODY_VIS_NODES: usize = 1_024;
const STARTUP_REPLAY_BATCH_CAP: usize = 256;

/// Capacity bounds for [`RevIndex`] LRU tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RevIndexLimits {
    pub(crate) max_node_revs: usize,
    pub(crate) max_node_tags: usize,
    pub(crate) max_tag_revs: usize,
    pub(crate) max_edge_endpoint_revs: usize,
    pub(crate) max_edge_kind_revs: usize,
    pub(crate) max_tracked_trees: usize,
    pub(crate) max_tree_members: usize,
}

impl Default for RevIndexLimits {
    fn default() -> Self {
        Self {
            max_node_revs: DEFAULT_MAX_NODE_REVS,
            max_node_tags: DEFAULT_MAX_NODE_TAGS,
            max_tag_revs: DEFAULT_MAX_TAG_REVS,
            max_edge_endpoint_revs: DEFAULT_MAX_EDGE_ENDPOINT_REVS,
            max_edge_kind_revs: DEFAULT_MAX_EDGE_KIND_REVS,
            max_tracked_trees: DEFAULT_MAX_TRACKED_TREES,
            max_tree_members: DEFAULT_MAX_TREE_MEMBERS,
        }
    }
}

/// Discriminates the revision domain used to build an ETag so numeric revisions
/// from distinct spaces (per-table counters, scoped event sequences, and global
/// `head_seq` fallback) never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevSource {
    Table,
    Scoped,
    TreeFallback,
    HeadFallback,
}

impl RevSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Scoped => "scoped",
            Self::TreeFallback => "tree_fallback",
            Self::HeadFallback => "head",
        }
    }
}

/// Resolved revision scope for a single `read` or `query` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RevScope {
    pub(crate) domain_rev: u64,
    pub(crate) source: RevSource,
    pub(crate) uses_events_floor: bool,
}

#[derive(Debug, Clone)]
struct BoundedLruMap<V> {
    cap: usize,
    next_tick: u64,
    entries: HashMap<String, (V, u64)>,
    order: BTreeMap<u64, String>,
}

impl<V> BoundedLruMap<V> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            next_tick: 1,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn get(&self, key: &str) -> Option<&V> {
        self.entries.get(key).map(|(v, _)| v)
    }

    fn insert(&mut self, key: String, val: V) -> Option<(String, V)> {
        let tick = self.next_tick;
        self.next_tick = self.next_tick.saturating_add(1);
        if let Some((_, old_tick)) = self.entries.insert(key.clone(), (val, tick)) {
            self.order.remove(&old_tick);
        }
        self.order.insert(tick, key);
        if self.entries.len() > self.cap {
            if let Some((_, evicted_key)) = self.order.pop_first() {
                if let Some((evicted_val, _)) = self.entries.remove(&evicted_key) {
                    return Some((evicted_key, evicted_val));
                }
            }
        }
        None
    }

    fn remove(&mut self, key: &str) -> Option<V> {
        let (val, tick) = self.entries.remove(key)?;
        self.order.remove(&tick);
        Some(val)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.next_tick = 1;
    }

    fn to_ordered_vec(&self) -> Vec<(String, V)>
    where
        V: Clone,
    {
        self.order
            .values()
            .filter_map(|k| self.entries.get(k).map(|(v, _)| (k.clone(), v.clone())))
            .collect()
    }

    fn from_ordered_vec_with_evict<F>(cap: usize, items: Vec<(String, V)>, mut on_evict: F) -> Self
    where
        F: FnMut(String, V),
    {
        let mut map = Self::new(cap);
        for (k, v) in items {
            if let Some((ek, ev)) = map.insert(k, v) {
                on_evict(ek, ev);
            }
        }
        map
    }
}

/// Ordered bounded LRU map for tag revisions so prefix range scans run in
/// `O(log N + K)`.
#[derive(Debug, Clone)]
struct BoundedTagMap {
    cap: usize,
    next_tick: u64,
    entries: BTreeMap<String, (u64, u64)>,
    order: BTreeMap<u64, String>,
}

impl BoundedTagMap {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            next_tick: 1,
            entries: BTreeMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn get(&self, key: &str) -> Option<u64> {
        self.entries.get(key).map(|(v, _)| *v)
    }

    fn insert(&mut self, key: String, val: u64) -> Option<(String, u64)> {
        let tick = self.next_tick;
        self.next_tick = self.next_tick.saturating_add(1);
        let merged = self
            .entries
            .get(&key)
            .map_or(val, |(prev, _)| (*prev).max(val));
        if let Some((_, old_tick)) = self.entries.insert(key.clone(), (merged, tick)) {
            self.order.remove(&old_tick);
        }
        self.order.insert(tick, key);
        if self.entries.len() > self.cap {
            if let Some((_, evicted_key)) = self.order.pop_first() {
                if let Some((evicted_val, _)) = self.entries.remove(&evicted_key) {
                    return Some((evicted_key, evicted_val));
                }
            }
        }
        None
    }

    fn max_for_prefix(&self, prefix: &str) -> u64 {
        let mut best = 0u64;
        for (k, (rev, _)) in self.entries.range(prefix.to_string()..) {
            if !k.starts_with(prefix) {
                break;
            }
            best = best.max(*rev);
        }
        best
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.next_tick = 1;
    }

    fn to_ordered_vec(&self) -> Vec<(String, u64)> {
        self.order
            .values()
            .filter_map(|k| self.entries.get(k).map(|(v, _)| (k.clone(), *v)))
            .collect()
    }

    fn from_ordered_vec_with_evict<F>(cap: usize, items: Vec<(String, u64)>, mut on_evict: F) -> Self
    where
        F: FnMut(String, u64),
    {
        let mut map = Self::new(cap);
        for (k, v) in items {
            if let Some((ek, ev)) = map.insert(k, v) {
                on_evict(ek, ev);
            }
        }
        map
    }
}

/// Serializable snapshot of [`RevIndex`] stored inside [`RevCheckpoint`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct RevIndexSnapshot {
    pub(crate) store_uid: String,
    pub(crate) schema_version: u64,
    pub(crate) as_of_seq: u64,
    pub(crate) nodes_rev: u64,
    pub(crate) edges_rev: u64,
    pub(crate) node_lifecycle_rev: u64,
    pub(crate) visibility_rev: u64,
    pub(crate) node_evict_floor_seq: u64,
    pub(crate) node_global_floor_seq: u64,
    pub(crate) tag_floor_seq: u64,
    pub(crate) edge_src_evict_floor_seq: u64,
    pub(crate) edge_src_global_floor_seq: u64,
    pub(crate) edge_dst_evict_floor_seq: u64,
    pub(crate) edge_dst_global_floor_seq: u64,
    pub(crate) edge_kind_evict_floor_seq: u64,
    pub(crate) edge_kind_global_floor_seq: u64,
    pub(crate) node_revs: Vec<(String, u64)>,
    pub(crate) node_tags: Vec<(String, Vec<String>)>,
    pub(crate) tag_revs: Vec<(String, u64)>,
    pub(crate) edge_src_revs: Vec<(String, u64)>,
    pub(crate) edge_dst_revs: Vec<(String, u64)>,
    pub(crate) edge_kind_revs: Vec<(String, u64)>,
    #[serde(default)]
    pub(crate) body_vis_nodes: Vec<String>,
    #[serde(default)]
    pub(crate) tree_members: Vec<(String, Vec<String>)>,
}

/// On-disk durable revision checkpoint keyed by `store_uid`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RevCheckpoint {
    pub(crate) checkpoint_version: u32,
    pub(crate) store_uid: String,
    pub(crate) schema_version: u64,
    pub(crate) rev_epoch: String,
    pub(crate) acl_epoch: u64,
    pub(crate) as_of_seq: u64,
    pub(crate) rev_index: RevIndexSnapshot,
}

/// Outcome of loading and replaying a durable checkpoint at startup.
#[derive(Debug)]
pub(crate) struct RestoredRevState {
    pub(crate) rev_epoch: String,
    pub(crate) acl_epoch: u64,
    pub(crate) seen_acl_seqs: Vec<u64>,
    pub(crate) acl_floor_seq: u64,
    pub(crate) rev_index: RevIndex,
    pub(crate) needs_flush: bool,
    #[cfg(test)]
    pub(crate) rotated: bool,
}

/// Bounded, domain-free, `StoreEventKind`-driven revision index.
#[derive(Debug, Clone)]
pub(crate) struct RevIndex {
    limits: RevIndexLimits,
    initialized: bool,
    store_uid: String,
    schema_version: u64,
    as_of_seq: u64,
    nodes_rev: u64,
    edges_rev: u64,
    node_lifecycle_rev: u64,
    visibility_rev: u64,
    node_evict_floor_seq: u64,
    node_global_floor_seq: u64,
    tag_floor_seq: u64,
    edge_src_evict_floor_seq: u64,
    edge_src_global_floor_seq: u64,
    edge_dst_evict_floor_seq: u64,
    edge_dst_global_floor_seq: u64,
    edge_kind_evict_floor_seq: u64,
    edge_kind_global_floor_seq: u64,
    node_revs: BoundedLruMap<u64>,
    node_tags: BoundedLruMap<Vec<String>>,
    tag_revs: BoundedTagMap,
    edge_src_revs: BoundedLruMap<u64>,
    edge_dst_revs: BoundedLruMap<u64>,
    edge_kind_revs: BoundedLruMap<u64>,
    body_vis_nodes: BoundedLruMap<()>,
    tree_members: BoundedLruMap<Vec<String>>,
}

impl RevIndex {
    pub(crate) fn with_limits(limits: RevIndexLimits) -> Self {
        Self {
            limits,
            initialized: false,
            store_uid: String::new(),
            schema_version: 0,
            as_of_seq: 0,
            nodes_rev: 0,
            edges_rev: 0,
            node_lifecycle_rev: 0,
            visibility_rev: 0,
            node_evict_floor_seq: 0,
            node_global_floor_seq: 0,
            tag_floor_seq: 0,
            edge_src_evict_floor_seq: 0,
            edge_src_global_floor_seq: 0,
            edge_dst_evict_floor_seq: 0,
            edge_dst_global_floor_seq: 0,
            edge_kind_evict_floor_seq: 0,
            edge_kind_global_floor_seq: 0,
            node_revs: BoundedLruMap::new(limits.max_node_revs),
            node_tags: BoundedLruMap::new(limits.max_node_tags),
            tag_revs: BoundedTagMap::new(limits.max_tag_revs),
            edge_src_revs: BoundedLruMap::new(limits.max_edge_endpoint_revs),
            edge_dst_revs: BoundedLruMap::new(limits.max_edge_endpoint_revs),
            edge_kind_revs: BoundedLruMap::new(limits.max_edge_kind_revs),
            body_vis_nodes: BoundedLruMap::new(DEFAULT_MAX_BODY_VIS_NODES),
            tree_members: BoundedLruMap::new(limits.max_tracked_trees),
        }
    }

    /// Initializes a fresh index aligned to `meta` (used on cold start or
    /// fail-closed `rev_epoch` rotation).
    pub(crate) fn fresh_at(meta: &StoreSyncMeta, limits: RevIndexLimits) -> Self {
        let mut idx = Self::with_limits(limits);
        idx.initialized = true;
        idx.store_uid = meta.store_uid.clone();
        idx.schema_version = meta.schema_version;
        idx.as_of_seq = meta.head_seq;
        idx
    }

    pub(crate) fn from_snapshot(snap: RevIndexSnapshot, limits: RevIndexLimits) -> Self {
        let mut node_evict_floor_seq = snap.node_evict_floor_seq;
        let mut tag_floor_seq = snap.tag_floor_seq;
        let mut visibility_rev = snap.visibility_rev;
        let mut edge_src_evict_floor_seq = snap.edge_src_evict_floor_seq;
        let mut edge_dst_evict_floor_seq = snap.edge_dst_evict_floor_seq;
        let mut edge_kind_evict_floor_seq = snap.edge_kind_evict_floor_seq;
        let as_of = snap.as_of_seq;

        let node_revs = BoundedLruMap::from_ordered_vec_with_evict(
            limits.max_node_revs,
            snap.node_revs,
            |_, rev| node_evict_floor_seq = node_evict_floor_seq.max(rev),
        );
        let node_tags = BoundedLruMap::from_ordered_vec_with_evict(
            limits.max_node_tags,
            snap.node_tags,
            |_, _| {
                tag_floor_seq = tag_floor_seq.max(as_of);
                visibility_rev = visibility_rev.max(as_of);
            },
        );
        let tag_revs = BoundedTagMap::from_ordered_vec_with_evict(
            limits.max_tag_revs,
            snap.tag_revs,
            |k, rev| {
                tag_floor_seq = tag_floor_seq.max(rev);
                if is_visibility_tag(&k) {
                    visibility_rev = visibility_rev.max(rev);
                }
            },
        );
        let edge_src_revs = BoundedLruMap::from_ordered_vec_with_evict(
            limits.max_edge_endpoint_revs,
            snap.edge_src_revs,
            |_, rev| edge_src_evict_floor_seq = edge_src_evict_floor_seq.max(rev),
        );
        let edge_dst_revs = BoundedLruMap::from_ordered_vec_with_evict(
            limits.max_edge_endpoint_revs,
            snap.edge_dst_revs,
            |_, rev| edge_dst_evict_floor_seq = edge_dst_evict_floor_seq.max(rev),
        );
        let edge_kind_revs = BoundedLruMap::from_ordered_vec_with_evict(
            limits.max_edge_kind_revs,
            snap.edge_kind_revs,
            |_, rev| edge_kind_evict_floor_seq = edge_kind_evict_floor_seq.max(rev),
        );
        let body_vis_nodes = BoundedLruMap::from_ordered_vec_with_evict(
            DEFAULT_MAX_BODY_VIS_NODES,
            snap.body_vis_nodes.into_iter().map(|id| (id, ())).collect(),
            |_, ()| visibility_rev = visibility_rev.max(as_of),
        );
        let tree_members = BoundedLruMap::from_ordered_vec_with_evict(
            limits.max_tracked_trees,
            snap.tree_members,
            |_, _| {},
        );

        Self {
            limits,
            initialized: !snap.store_uid.is_empty(),
            store_uid: snap.store_uid,
            schema_version: snap.schema_version,
            as_of_seq: snap.as_of_seq,
            nodes_rev: snap.nodes_rev,
            edges_rev: snap.edges_rev,
            node_lifecycle_rev: snap.node_lifecycle_rev,
            visibility_rev,
            node_evict_floor_seq,
            node_global_floor_seq: snap.node_global_floor_seq,
            tag_floor_seq,
            edge_src_evict_floor_seq,
            edge_src_global_floor_seq: snap.edge_src_global_floor_seq,
            edge_dst_evict_floor_seq,
            edge_dst_global_floor_seq: snap.edge_dst_global_floor_seq,
            edge_kind_evict_floor_seq,
            edge_kind_global_floor_seq: snap.edge_kind_global_floor_seq,
            node_revs,
            node_tags,
            tag_revs,
            edge_src_revs,
            edge_dst_revs,
            edge_kind_revs,
            body_vis_nodes,
            tree_members,
        }
    }

    pub(crate) fn snapshot(&self, include_trees: bool) -> RevIndexSnapshot {
        RevIndexSnapshot {
            store_uid: self.store_uid.clone(),
            schema_version: self.schema_version,
            as_of_seq: self.as_of_seq,
            nodes_rev: self.nodes_rev,
            edges_rev: self.edges_rev,
            node_lifecycle_rev: self.node_lifecycle_rev,
            visibility_rev: self.visibility_rev,
            node_evict_floor_seq: self.node_evict_floor_seq,
            node_global_floor_seq: self.node_global_floor_seq,
            tag_floor_seq: self.tag_floor_seq,
            edge_src_evict_floor_seq: self.edge_src_evict_floor_seq,
            edge_src_global_floor_seq: self.edge_src_global_floor_seq,
            edge_dst_evict_floor_seq: self.edge_dst_evict_floor_seq,
            edge_dst_global_floor_seq: self.edge_dst_global_floor_seq,
            edge_kind_evict_floor_seq: self.edge_kind_evict_floor_seq,
            edge_kind_global_floor_seq: self.edge_kind_global_floor_seq,
            node_revs: self.node_revs.to_ordered_vec(),
            node_tags: self.node_tags.to_ordered_vec(),
            tag_revs: self.tag_revs.to_ordered_vec(),
            edge_src_revs: self.edge_src_revs.to_ordered_vec(),
            edge_dst_revs: self.edge_dst_revs.to_ordered_vec(),
            edge_kind_revs: self.edge_kind_revs.to_ordered_vec(),
            body_vis_nodes: self
                .body_vis_nodes
                .to_ordered_vec()
                .into_iter()
                .map(|(id, ())| id)
                .collect(),
            tree_members: if include_trees {
                self.tree_members.to_ordered_vec()
            } else {
                Vec::new()
            },
        }
    }

    pub(crate) fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub(crate) fn store_uid(&self) -> &str {
        &self.store_uid
    }

    pub(crate) fn schema_version(&self) -> u64 {
        self.schema_version
    }

    pub(crate) fn as_of_seq(&self) -> u64 {
        self.as_of_seq
    }

    pub(crate) fn max_tree_members(&self) -> usize {
        self.limits.max_tree_members
    }

    /// Returns `true` iff this index matches `meta`'s store/schema and has
    /// observed every event through `meta.head_seq` without falling behind
    /// `meta.events_floor_seq`.
    pub(crate) fn is_caught_up(&self, meta: &StoreSyncMeta) -> bool {
        self.initialized
            && self.store_uid == meta.store_uid
            && self.schema_version == meta.schema_version
            && self.as_of_seq == meta.head_seq
            && self.as_of_seq >= meta.events_floor_seq
    }

    /// Applies a drained catch-up batch from `SseHub`. Returns `true` if a
    /// non-contiguous reset/skip occurred (so the caller can fail-closed on
    /// ACL state if an authorizer is active).
    pub(crate) fn apply_catchup(
        &mut self,
        meta: &StoreSyncMeta,
        reset_start_after: Option<u64>,
        events: &[StoreEvent],
    ) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.store_uid = meta.store_uid.clone();
            self.schema_version = meta.schema_version;
            if let Some(start_after) = reset_start_after {
                self.as_of_seq = start_after;
                if start_after > 0 {
                    self.raise_all_floors(start_after);
                }
            } else {
                self.as_of_seq = 0;
            }
            for ev in events {
                if ev.seq > self.as_of_seq {
                    self.apply_event(ev);
                }
            }
            let last_ev_seq = events.last().map_or(self.as_of_seq, |e| e.seq);
            if meta.head_seq <= last_ev_seq {
                self.as_of_seq = meta.head_seq;
            }
            return false;
        }

        let store_changed = self.store_uid != meta.store_uid
            || self.schema_version != meta.schema_version
            || meta.head_seq < self.as_of_seq;
        if store_changed {
            self.reset_fail_closed(meta);
            return true;
        }

        if self.as_of_seq < meta.events_floor_seq {
            self.reset_fail_closed(meta);
            return true;
        }

        let mut skipped = false;
        if let Some(start_after) = reset_start_after {
            if start_after > self.as_of_seq {
                self.raise_all_floors(start_after);
                self.node_tags.clear();
                self.tree_members.clear();
                self.as_of_seq = start_after;
                skipped = true;
            }
        }

        for ev in events {
            if ev.seq > self.as_of_seq {
                self.apply_event(ev);
            }
        }
        let last_ev_seq = events.last().map_or(self.as_of_seq, |e| e.seq);
        if meta.head_seq <= last_ev_seq {
            self.as_of_seq = meta.head_seq;
        }
        skipped
    }

    fn reset_fail_closed(&mut self, meta: &StoreSyncMeta) {
        self.initialized = true;
        self.store_uid = meta.store_uid.clone();
        self.schema_version = meta.schema_version;
        self.as_of_seq = meta.head_seq;
        self.node_revs.clear();
        self.node_tags.clear();
        self.tag_revs.clear();
        self.edge_src_revs.clear();
        self.edge_dst_revs.clear();
        self.edge_kind_revs.clear();
        self.body_vis_nodes.clear();
        self.tree_members.clear();
        self.raise_all_floors(meta.head_seq);
    }

    fn raise_all_floors(&mut self, seq: u64) {
        self.nodes_rev = self.nodes_rev.max(seq);
        self.edges_rev = self.edges_rev.max(seq);
        self.node_lifecycle_rev = self.node_lifecycle_rev.max(seq);
        self.visibility_rev = self.visibility_rev.max(seq);
        self.node_evict_floor_seq = self.node_evict_floor_seq.max(seq);
        self.node_global_floor_seq = self.node_global_floor_seq.max(seq);
        self.tag_floor_seq = self.tag_floor_seq.max(seq);
        self.edge_src_evict_floor_seq = self.edge_src_evict_floor_seq.max(seq);
        self.edge_src_global_floor_seq = self.edge_src_global_floor_seq.max(seq);
        self.edge_dst_evict_floor_seq = self.edge_dst_evict_floor_seq.max(seq);
        self.edge_dst_global_floor_seq = self.edge_dst_global_floor_seq.max(seq);
        self.edge_kind_evict_floor_seq = self.edge_kind_evict_floor_seq.max(seq);
        self.edge_kind_global_floor_seq = self.edge_kind_global_floor_seq.max(seq);
    }

    /// Applies one committed [`StoreEvent`] in ascending `seq` order.
    pub(crate) fn apply_event(&mut self, ev: &StoreEvent) {
        let seq = ev.seq;
        if seq > self.as_of_seq {
            self.as_of_seq = seq;
        }
        let Some(kind) = StoreEventKind::parse(&ev.kind) else {
            // Custom EmitEvent: does not mutate nodes, tags, edges, or tables.
            return;
        };
        match kind {
            StoreEventKind::TablePut
            | StoreEventKind::TablePatch
            | StoreEventKind::TableDeleted => {
                // Dynamic table writes are fenced directly via execute_table_revs.
            }
            StoreEventKind::NodePut => self.apply_node_put(ev, seq),
            StoreEventKind::NodeDeleted => self.apply_node_deleted(ev, seq),
            StoreEventKind::NodeTagsAdded => self.apply_node_tags_delta(ev, seq, true),
            StoreEventKind::NodeTagsRemoved => self.apply_node_tags_delta(ev, seq, false),
            StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted => self.apply_edge_event(ev, seq),
        }
    }

    fn bump_node_rev(&mut self, node_id: &str, seq: u64) {
        let merged = self
            .node_revs
            .get(node_id)
            .copied()
            .unwrap_or(0)
            .max(seq);
        if let Some((_, evicted_rev)) = self.node_revs.insert(node_id.to_string(), merged) {
            self.node_evict_floor_seq = self.node_evict_floor_seq.max(evicted_rev);
        }
    }

    fn bump_tag_rev(&mut self, tag: &str, seq: u64) {
        if let Some((_, evicted_rev)) = self.tag_revs.insert(tag.to_string(), seq) {
            self.tag_floor_seq = self.tag_floor_seq.max(evicted_rev);
        }
        if is_visibility_tag(tag) {
            self.visibility_rev = self.visibility_rev.max(seq);
        }
    }

    fn bump_edge_src_rev(&mut self, src: &str, seq: u64) {
        let merged = self
            .edge_src_revs
            .get(src)
            .copied()
            .unwrap_or(0)
            .max(seq);
        if let Some((_, evicted_rev)) = self.edge_src_revs.insert(src.to_string(), merged) {
            self.edge_src_evict_floor_seq = self.edge_src_evict_floor_seq.max(evicted_rev);
        }
    }

    fn bump_edge_dst_rev(&mut self, dst: &str, seq: u64) {
        let merged = self
            .edge_dst_revs
            .get(dst)
            .copied()
            .unwrap_or(0)
            .max(seq);
        if let Some((_, evicted_rev)) = self.edge_dst_revs.insert(dst.to_string(), merged) {
            self.edge_dst_evict_floor_seq = self.edge_dst_evict_floor_seq.max(evicted_rev);
        }
    }

    fn bump_edge_kind_rev(&mut self, kind: &str, seq: u64) {
        let merged = self
            .edge_kind_revs
            .get(kind)
            .copied()
            .unwrap_or(0)
            .max(seq);
        if let Some((_, evicted_rev)) = self.edge_kind_revs.insert(kind.to_string(), merged) {
            self.edge_kind_evict_floor_seq = self.edge_kind_evict_floor_seq.max(evicted_rev);
        }
    }

    fn apply_node_put(&mut self, ev: &StoreEvent, seq: u64) {
        self.nodes_rev = self.nodes_rev.max(seq);
        let has_vis = payload_has_visibility_field(&ev.payload);
        if has_vis {
            self.visibility_rev = self.visibility_rev.max(seq);
        }
        let Some(node_id) = extract_node_id(ev) else {
            self.node_global_floor_seq = self.node_global_floor_seq.max(seq);
            self.tag_floor_seq = self.tag_floor_seq.max(seq);
            self.visibility_rev = self.visibility_rev.max(seq);
            return;
        };
        if has_vis {
            if self.body_vis_nodes.insert(node_id.clone(), ()).is_some() {
                self.visibility_rev = self.visibility_rev.max(seq);
            }
        } else if self.body_vis_nodes.remove(&node_id).is_some() {
            self.visibility_rev = self.visibility_rev.max(seq);
        }
        self.bump_node_rev(&node_id, seq);

        let version = ev.payload.get("version").and_then(Value::as_u64);
        if version.is_none_or(|v| v == 1) {
            self.node_lifecycle_rev = self.node_lifecycle_rev.max(seq);
        } else {
            let dst_handle = format!("node:{node_id}");
            if self.edge_dst_revs.get(&dst_handle).is_some() {
                self.node_lifecycle_rev = self.node_lifecycle_rev.max(seq);
            }
        }
        let parsed_tags = extract_tag_array(&ev.payload, "tags");
        let prev_tags = self.node_tags.get(&node_id).cloned();

        match parsed_tags {
            TagArrayField::Present(new_tags) => {
                for t in &new_tags {
                    self.bump_tag_rev(t, seq);
                }
                match prev_tags {
                    Some(old_tags) => {
                        for t in &old_tags {
                            self.bump_tag_rev(t, seq);
                        }
                    }
                    None => {
                        if version.is_none_or(|v| v > 1) {
                            self.tag_floor_seq = self.tag_floor_seq.max(seq);
                            self.visibility_rev = self.visibility_rev.max(seq);
                        }
                    }
                }
                if self.node_tags.insert(node_id, new_tags).is_some() {
                    self.tag_floor_seq = self.tag_floor_seq.max(seq);
                }
            }
            TagArrayField::Missing | TagArrayField::Malformed => {
                if let Some(old_tags) = prev_tags {
                    for t in &old_tags {
                        self.bump_tag_rev(t, seq);
                    }
                }
                self.node_tags.remove(&node_id);
                self.tag_floor_seq = self.tag_floor_seq.max(seq);
                self.visibility_rev = self.visibility_rev.max(seq);
            }
        }
    }

    fn apply_node_deleted(&mut self, ev: &StoreEvent, seq: u64) {
        self.nodes_rev = self.nodes_rev.max(seq);
        self.node_lifecycle_rev = self.node_lifecycle_rev.max(seq);
        if payload_has_visibility_field(&ev.payload) {
            self.visibility_rev = self.visibility_rev.max(seq);
        }
        let Some(node_id) = extract_node_id(ev) else {
            self.node_global_floor_seq = self.node_global_floor_seq.max(seq);
            self.tag_floor_seq = self.tag_floor_seq.max(seq);
            self.visibility_rev = self.visibility_rev.max(seq);
            return;
        };
        self.bump_node_rev(&node_id, seq);
        if self.body_vis_nodes.remove(&node_id).is_some() {
            self.visibility_rev = self.visibility_rev.max(seq);
        }

        let prev_tags = self.node_tags.remove(&node_id);
        if let Some(old_tags) = &prev_tags {
            for t in old_tags {
                self.bump_tag_rev(t, seq);
            }
        }
        match extract_tag_array(&ev.payload, "tags") {
            TagArrayField::Present(del_tags) => {
                for t in &del_tags {
                    self.bump_tag_rev(t, seq);
                }
            }
            TagArrayField::Missing | TagArrayField::Malformed => {
                self.tag_floor_seq = self.tag_floor_seq.max(seq);
                self.visibility_rev = self.visibility_rev.max(seq);
            }
        }
    }

    fn apply_node_tags_delta(&mut self, ev: &StoreEvent, seq: u64, added: bool) {
        self.nodes_rev = self.nodes_rev.max(seq);
        let Some(node_id) = extract_node_id(ev) else {
            self.node_global_floor_seq = self.node_global_floor_seq.max(seq);
            self.tag_floor_seq = self.tag_floor_seq.max(seq);
            self.visibility_rev = self.visibility_rev.max(seq);
            return;
        };
        self.bump_node_rev(&node_id, seq);

        let delta_key = if ev.payload.get("delta").is_some() {
            "delta"
        } else if added {
            "added"
        } else {
            "removed"
        };
        let delta_field = extract_tag_array(&ev.payload, delta_key);
        let full_field = extract_tag_array(&ev.payload, "tags");
        let prev_tags = self.node_tags.get(&node_id).cloned();

        if let Some(old_tags) = &prev_tags {
            for t in old_tags {
                self.bump_tag_rev(t, seq);
            }
        }
        if let TagArrayField::Present(ref delta) = delta_field {
            for t in delta {
                self.bump_tag_rev(t, seq);
            }
        }
        if let TagArrayField::Present(ref full) = full_field {
            for t in full {
                self.bump_tag_rev(t, seq);
            }
        }

        match (full_field, delta_field) {
            (TagArrayField::Present(full), TagArrayField::Present(_)) => {
                if self.node_tags.insert(node_id, full).is_some() {
                    self.tag_floor_seq = self.tag_floor_seq.max(seq);
                }
            }
            (TagArrayField::Present(full), TagArrayField::Missing | TagArrayField::Malformed) => {
                if !added && prev_tags.is_none() {
                    // Removed tag delta omitted on an untracked node: fail closed.
                    self.tag_floor_seq = self.tag_floor_seq.max(seq);
                    self.visibility_rev = self.visibility_rev.max(seq);
                }
                if self.node_tags.insert(node_id, full).is_some() {
                    self.tag_floor_seq = self.tag_floor_seq.max(seq);
                }
            }
            (TagArrayField::Missing, TagArrayField::Present(delta)) => match prev_tags {
                Some(old_tags) => {
                    let mut set: BTreeSet<String> = old_tags.into_iter().collect();
                    if added {
                        for t in delta {
                            set.insert(t);
                        }
                    } else {
                        for t in &delta {
                            set.remove(t);
                        }
                    }
                    let updated: Vec<String> = set.into_iter().collect();
                    if self.node_tags.insert(node_id, updated).is_some() {
                        self.tag_floor_seq = self.tag_floor_seq.max(seq);
                    }
                }
                None => {
                    // Delta-only tag event for an untracked node: other existing
                    // tags on this node are unknown, so bump tag_floor_seq.
                    self.tag_floor_seq = self.tag_floor_seq.max(seq);
                    self.visibility_rev = self.visibility_rev.max(seq);
                }
            },
            _ => {
                self.node_tags.remove(&node_id);
                self.tag_floor_seq = self.tag_floor_seq.max(seq);
                self.visibility_rev = self.visibility_rev.max(seq);
            }
        }
    }

    fn apply_edge_event(&mut self, ev: &StoreEvent, seq: u64) {
        self.edges_rev = self.edges_rev.max(seq);
        match ev
            .payload
            .get("src")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(src) => self.bump_edge_src_rev(src, seq),
            None => self.edge_src_global_floor_seq = self.edge_src_global_floor_seq.max(seq),
        }
        let dst = ev
            .payload
            .get("dst")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let t = ev.target.trim();
                (!t.is_empty()).then_some(t)
            });
        match dst {
            Some(d) => self.bump_edge_dst_rev(d, seq),
            None => self.edge_dst_global_floor_seq = self.edge_dst_global_floor_seq.max(seq),
        }
        match ev.payload.get("kind") {
            Some(Value::String(raw)) => match validate_edge_kind(Some(raw.trim())) {
                Ok(k) => self.bump_edge_kind_rev(&k, seq),
                Err(_) => self.edge_kind_global_floor_seq = self.edge_kind_global_floor_seq.max(seq),
            },
            None | Some(Value::Null) => self.bump_edge_kind_rev("", seq),
            _ => self.edge_kind_global_floor_seq = self.edge_kind_global_floor_seq.max(seq),
        }
    }

    pub(crate) fn node_rev(&self, id: &str) -> u64 {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return self.nodes_rev;
        }
        self.node_revs
            .get(trimmed)
            .copied()
            .unwrap_or(self.node_evict_floor_seq)
            .max(self.node_global_floor_seq)
    }

    pub(crate) fn tag_rev(&self, tag: &str) -> u64 {
        self.tag_revs
            .get(tag)
            .unwrap_or(0)
            .max(self.tag_floor_seq)
    }

    pub(crate) fn edge_src_rev(&self, src: &str) -> u64 {
        self.edge_src_revs
            .get(src)
            .copied()
            .unwrap_or(self.edge_src_evict_floor_seq)
            .max(self.edge_src_global_floor_seq)
    }

    pub(crate) fn edge_dst_rev(&self, dst: &str) -> u64 {
        self.edge_dst_revs
            .get(dst)
            .copied()
            .unwrap_or(self.edge_dst_evict_floor_seq)
            .max(self.edge_dst_global_floor_seq)
    }

    pub(crate) fn edge_kind_rev(&self, kind: &str) -> u64 {
        self.edge_kind_revs
            .get(kind)
            .copied()
            .unwrap_or(self.edge_kind_evict_floor_seq)
            .max(self.edge_kind_global_floor_seq)
    }

    /// Records the complete observed member node IDs for a tree/summary query
    /// key so subsequent edits or deletes of any member invalidate the ETag
    /// while disjoint node writes remain `304`.
    pub(crate) fn record_tree_members(
        &mut self,
        tree_key: &str,
        members: Vec<String>,
        complete: bool,
        meta: &StoreSyncMeta,
    ) {
        if !self.is_caught_up(meta) || !complete || members.len() > self.limits.max_tree_members {
            self.tree_members.remove(tree_key);
            return;
        }
        let unique: Vec<String> = members
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let _ = self.tree_members.insert(tree_key.to_string(), unique);
    }

    pub(crate) fn forget_tree_members(&mut self, tree_key: &str) {
        self.tree_members.remove(tree_key);
    }

    /// Computes the fail-closed [`RevScope`] for a [`StoreRead`].
    pub(crate) fn read_scope(
        &self,
        read: &StoreRead,
        table_revs: &BTreeMap<String, u64>,
        meta: &StoreSyncMeta,
    ) -> RevScope {
        if !self.is_caught_up(meta) {
            return RevScope {
                domain_rev: meta.head_seq,
                source: RevSource::HeadFallback,
                uses_events_floor: true,
            };
        }
        match self.read_scope_inner(read, table_revs) {
            ReadInner::PureTable(max_rev) => RevScope {
                domain_rev: max_rev,
                source: RevSource::Table,
                uses_events_floor: false,
            },
            ReadInner::Scoped(rev) => RevScope {
                domain_rev: rev,
                source: RevSource::Scoped,
                uses_events_floor: false,
            },
            ReadInner::HeadFallback => RevScope {
                domain_rev: meta.head_seq,
                source: RevSource::HeadFallback,
                uses_events_floor: true,
            },
        }
    }

    fn read_scope_inner(
        &self,
        read: &StoreRead,
        table_revs: &BTreeMap<String, u64>,
    ) -> ReadInner {
        match read {
            StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
                ReadInner::PureTable(table_revs.get(table).copied().unwrap_or(0))
            }
            StoreRead::Node { id } => ReadInner::Scoped(self.node_rev(id)),
            StoreRead::Nodes {
                tags,
                any_tags,
                exclude_tags,
                ..
            } => {
                let (Ok(req_t), Ok(any_t), Ok(excl_t)) = (
                    normalize_filter_tags(tags),
                    normalize_filter_tags(any_tags),
                    normalize_filter_tags(exclude_tags),
                ) else {
                    return ReadInner::Scoped(self.nodes_rev);
                };
                if req_t.is_empty() && any_t.is_empty() {
                    return ReadInner::Scoped(self.nodes_rev);
                }
                let mut rev = self.tag_floor_seq;
                for t in req_t.iter().chain(any_t.iter()).chain(excl_t.iter()) {
                    rev = rev.max(self.tag_rev(t));
                }
                ReadInner::Scoped(rev)
            }
            StoreRead::NodeTagEntries { id, tag, .. } => {
                let id_clean = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let tag_clean = tag.as_deref().map(str::trim).filter(|s| !s.is_empty());
                if let Some(nid) = id_clean {
                    return ReadInner::Scoped(self.node_rev(nid));
                }
                if let Some(raw_tag) = tag_clean {
                    return match normalize_tag(raw_tag) {
                        Ok(nt) => ReadInner::Scoped(self.tag_rev(&nt)),
                        Err(_) => ReadInner::Scoped(self.nodes_rev),
                    };
                }
                ReadInner::Scoped(self.nodes_rev)
            }
            StoreRead::TagCounts { prefix } => {
                let pfx = prefix
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase);
                match pfx {
                    Some(p) => {
                        let rev = self
                            .tag_revs
                            .max_for_prefix(&p)
                            .max(self.tag_floor_seq)
                            .max(self.visibility_rev);
                        ReadInner::Scoped(rev)
                    }
                    None => ReadInner::Scoped(self.nodes_rev),
                }
            }
            StoreRead::Edges { src, dst, kind } => {
                let mut revs = Vec::with_capacity(3);
                let mut endpoint_node_rev = 0u64;
                if let Some(s) = src.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    revs.push(self.edge_src_rev(s));
                    endpoint_node_rev = endpoint_node_rev.max(self.node_rev(s));
                }
                if let Some(d) = dst.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    revs.push(self.edge_dst_rev(d));
                    let nid = d.strip_prefix("node:").unwrap_or(d);
                    endpoint_node_rev = endpoint_node_rev.max(self.node_rev(nid));
                }
                if let Some(k_raw) = kind.as_deref() {
                    match validate_edge_kind(Some(k_raw)) {
                        Ok(k) => revs.push(self.edge_kind_rev(&k)),
                        Err(_) => {
                            return ReadInner::Scoped(
                                self.edges_rev.max(self.visibility_rev).max(endpoint_node_rev),
                            );
                        }
                    }
                }
                let edge_rev = revs.into_iter().min().unwrap_or(self.edges_rev);
                ReadInner::Scoped(edge_rev.max(self.visibility_rev).max(endpoint_node_rev))
            }
            StoreRead::EventsSince { .. }
            | StoreRead::EventsQuery { .. }
            | StoreRead::HeadSeq
            | StoreRead::SyncMeta
            | StoreRead::AfterCursor => ReadInner::HeadFallback,
            StoreRead::Snapshot { reads } => {
                if reads.is_empty() {
                    return ReadInner::Scoped(0);
                }
                let mut saw_table = false;
                let mut max_table_rev = 0u64;
                let mut saw_graph = false;
                let mut max_graph_rev = 0u64;
                for sub in reads {
                    match self.read_scope_inner(sub, table_revs) {
                        ReadInner::HeadFallback => return ReadInner::HeadFallback,
                        ReadInner::PureTable(tr) => {
                            saw_table = true;
                            max_table_rev = max_table_rev.max(tr);
                        }
                        ReadInner::Scoped(gr) => {
                            saw_graph = true;
                            max_graph_rev = max_graph_rev.max(gr);
                        }
                    }
                }
                if saw_graph {
                    // Table revs are hashed verbatim in qhash via encode_table_revs;
                    // keep domain_rev strictly in event-seq space so a high table
                    // counter can never mask a lower-numbered graph mutation.
                    ReadInner::Scoped(max_graph_rev)
                } else if saw_table {
                    ReadInner::PureTable(max_table_rev)
                } else {
                    ReadInner::Scoped(0)
                }
            }
        }
    }

    /// Computes the fail-closed [`RevScope`] for a [`QueryRequest`].
    pub(crate) fn query_scope(
        &self,
        req: &QueryRequest,
        tree_key: Option<&str>,
        meta: &StoreSyncMeta,
    ) -> RevScope {
        if !self.is_caught_up(meta) {
            return RevScope {
                domain_rev: meta.head_seq,
                source: RevSource::HeadFallback,
                uses_events_floor: true,
            };
        }
        match req {
            QueryRequest::ActiveNodesPage { .. } => RevScope {
                domain_rev: self.nodes_rev,
                source: RevSource::Scoped,
                uses_events_floor: false,
            },
            QueryRequest::IncomingTree { query, .. } => {
                self.incoming_tree_scope(query, tree_key)
            }
            QueryRequest::TaggedPage { query, .. } => self.tagged_page_scope(query, tree_key),
            QueryRequest::EventsPage { .. } => RevScope {
                domain_rev: meta.head_seq,
                source: RevSource::HeadFallback,
                uses_events_floor: true,
            },
            QueryRequest::IncomingTrees { query, .. } => {
                let mut rev = self
                    .edge_kinds_rev(&query.edge_kinds)
                    .max(self.visibility_rev)
                    .max(self.nodes_rev);
                if let Ok(Some(ex_rev)) = self.exclusion_rev(&query.exclusion) {
                    rev = rev.max(ex_rev);
                }
                RevScope {
                    domain_rev: rev,
                    source: RevSource::TreeFallback,
                    uses_events_floor: false,
                }
            }
        }
    }

    fn exclusion_rev(&self, excl: &TagExclusion) -> Result<Option<u64>, ()> {
        let norm = excl.normalized().map_err(|_| ())?;
        if norm.exclude_tags.is_empty()
            && norm.conditional_exclude_tags.is_empty()
            && norm.unless_tag.is_none()
        {
            return Ok(None);
        }
        let mut rev = self.tag_floor_seq;
        for t in norm
            .exclude_tags
            .iter()
            .chain(norm.conditional_exclude_tags.iter())
            .chain(norm.unless_tag.iter())
        {
            rev = rev.max(self.tag_rev(t));
        }
        Ok(Some(rev))
    }

    fn edge_kinds_rev(&self, raw_kinds: &[String]) -> u64 {
        let Ok(kinds) = normalize_edge_kind_list(raw_kinds) else {
            return self.edges_rev;
        };
        if kinds.is_empty() {
            return self.edges_rev;
        }
        let mut rev = 0u64;
        for k in &kinds {
            rev = rev.max(self.edge_kind_rev(k));
        }
        rev
    }

    fn incoming_tree_scope(
        &self,
        query: &IncomingTreeQuery,
        tree_key: Option<&str>,
    ) -> RevScope {
        let mut rev = self
            .edge_kinds_rev(&query.edge_kinds)
            .max(self.node_rev(&query.root_id))
            .max(self.visibility_rev);

        match self.exclusion_rev(&query.exclusion) {
            Ok(Some(ex_rev)) => rev = rev.max(ex_rev),
            Ok(None) => {}
            Err(()) => {
                return RevScope {
                    domain_rev: rev.max(self.nodes_rev),
                    source: RevSource::TreeFallback,
                    uses_events_floor: false,
                };
            }
        }

        let Some(members) = tree_key.and_then(|k| self.tree_members.get(k)) else {
            return RevScope {
                domain_rev: rev.max(self.nodes_rev),
                source: RevSource::TreeFallback,
                uses_events_floor: false,
            };
        };
        for m in members {
            rev = rev.max(self.node_rev(m));
        }
        RevScope {
            domain_rev: rev,
            source: RevSource::Scoped,
            uses_events_floor: false,
        }
    }

    fn tagged_page_scope(&self, query: &TaggedPageQuery, tree_key: Option<&str>) -> RevScope {
        let Ok(primary_tag) = normalize_tag(&query.tag) else {
            return RevScope {
                domain_rev: self.nodes_rev.max(self.edges_rev),
                source: RevSource::TreeFallback,
                uses_events_floor: false,
            };
        };
        let Ok(req_tags) = normalize_filter_tags(&query.require_tags) else {
            return RevScope {
                domain_rev: self.nodes_rev.max(self.edges_rev),
                source: RevSource::TreeFallback,
                uses_events_floor: false,
            };
        };
        let mut rev = self.tag_rev(&primary_tag).max(self.tag_floor_seq);
        for t in &req_tags {
            rev = rev.max(self.tag_rev(t));
        }
        match self.exclusion_rev(&query.exclusion) {
            Ok(Some(ex_rev)) => rev = rev.max(ex_rev),
            Ok(None) => {}
            Err(()) => {
                return RevScope {
                    domain_rev: rev.max(self.nodes_rev).max(self.edges_rev),
                    source: RevSource::TreeFallback,
                    uses_events_floor: false,
                };
            }
        }
        if query.include_out_edges {
            rev = rev.max(self.edges_rev).max(self.visibility_rev);
        }
        if !query.exclude_out_edge_kinds.is_empty() {
            rev = rev
                .max(self.edge_kinds_rev(&query.exclude_out_edge_kinds))
                .max(self.node_lifecycle_rev);
        }
        for f in &query.exclude_out_edge_to_tagged {
            match f.normalized() {
                Ok(norm) => {
                    rev = rev.max(self.edge_kinds_rev(&norm.kinds));
                    for t in norm
                        .target_any_tags
                        .iter()
                        .chain(norm.target_exclude_tags.iter())
                    {
                        rev = rev.max(self.tag_rev(t));
                    }
                    rev = rev.max(self.node_lifecycle_rev);
                }
                Err(_) => {
                    return RevScope {
                        domain_rev: rev.max(self.nodes_rev).max(self.edges_rev),
                        source: RevSource::TreeFallback,
                        uses_events_floor: false,
                    };
                }
            }
        }

        if let Some(ref spec) = query.incoming_summary {
            rev = rev
                .max(self.edge_kinds_rev(&spec.edge_kinds))
                .max(self.visibility_rev);
            match self.exclusion_rev(&spec.exclusion) {
                Ok(Some(ex_rev)) => rev = rev.max(ex_rev),
                Ok(None) => {}
                Err(()) => {
                    return RevScope {
                        domain_rev: rev.max(self.nodes_rev),
                        source: RevSource::TreeFallback,
                        uses_events_floor: false,
                    };
                }
            }
            let Some(members) = tree_key.and_then(|k| self.tree_members.get(k)) else {
                return RevScope {
                    domain_rev: rev.max(self.nodes_rev),
                    source: RevSource::TreeFallback,
                    uses_events_floor: false,
                };
            };
            for m in members {
                rev = rev.max(self.node_rev(m));
            }
        }

        RevScope {
            domain_rev: rev,
            source: RevSource::Scoped,
            uses_events_floor: false,
        }
    }
}

enum ReadInner {
    PureTable(u64),
    Scoped(u64),
    HeadFallback,
}

enum TagArrayField {
    Present(Vec<String>),
    Missing,
    Malformed,
}

fn extract_node_id(ev: &StoreEvent) -> Option<String> {
    let raw = ev
        .payload
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let t = ev.target.trim();
            (!t.is_empty()).then_some(t)
        })?;
    Some(raw.to_string())
}

fn extract_tag_array(payload: &Value, key: &str) -> TagArrayField {
    let Some(val) = payload.get(key) else {
        return TagArrayField::Missing;
    };
    let Some(arr) = val.as_array() else {
        return TagArrayField::Malformed;
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(raw) = item.as_str() else {
            return TagArrayField::Malformed;
        };
        match normalize_tag(raw) {
            Ok(norm) => out.push(norm),
            Err(_) => return TagArrayField::Malformed,
        }
    }
    out.sort();
    out.dedup();
    TagArrayField::Present(out)
}

fn is_visibility_tag(tag: &str) -> bool {
    tag.starts_with("visibility:")
}

fn payload_has_visibility_field(payload: &Value) -> bool {
    if payload
        .get("body_omitted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    if !node_visibility_markers(&[], payload).is_empty() {
        return true;
    }
    if let Some(body) = payload.get("body") {
        if !node_visibility_markers(&[], body).is_empty() {
            return true;
        }
    }
    false
}

pub(crate) fn normalize_edge_kind_list(raw: &[String]) -> Result<Vec<String>, String> {
    let mut set = BTreeSet::new();
    for k in raw {
        set.insert(validate_edge_kind(Some(k.trim()))?);
    }
    Ok(set.into_iter().collect())
}

/// Deterministic, path-traversal-safe checkpoint filename keyed by `store_uid`.
pub(crate) fn rev_checkpoint_path(dir: &Path, store_uid: &str) -> PathBuf {
    let mut slug: String = store_uid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_'))
        .take(24)
        .collect();
    if slug.is_empty() {
        slug.push_str("store");
    }
    let mut h = Sha256::new();
    h.update(b"imp-store-http-rev-checkpoint-v1\0");
    h.update(store_uid.as_bytes());
    let suffix = hex::encode(&h.finalize()[..8]);
    dir.join(format!("rev_state_{slug}_{suffix}.json"))
}

fn ensure_real_state_dir(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "rev_state_dir '{}' must be a real directory (not a symlink or file)",
                    dir.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)
                .map_err(|err| format!("create rev_state_dir '{}': {err}", dir.display()))?;
            let meta = fs::symlink_metadata(dir)
                .map_err(|err| format!("inspect rev_state_dir '{}': {err}", dir.display()))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "rev_state_dir '{}' must be a real directory",
                    dir.display()
                ));
            }
        }
        Err(e) => return Err(format!("inspect rev_state_dir '{}': {e}", dir.display())),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(dir)
            .map_err(|e| format!("stat rev_state_dir '{}': {e}", dir.display()))?;
        if meta.permissions().mode() & 0o777 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("chmod 0700 rev_state_dir '{}': {e}", dir.display()))?;
        }
    }
    Ok(())
}

fn inspect_checkpoint_meta(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(format!(
                    "refusing non-regular or symlinked rev checkpoint '{}'",
                    path.display()
                ));
            }
            if meta.len() > MAX_REV_CHECKPOINT_BYTES {
                return Err(format!(
                    "rev checkpoint '{}' exceeds maximum size",
                    path.display()
                ));
            }
            enforce_mode_0600(path, &meta)?;
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("inspect rev checkpoint '{}': {e}", path.display())),
    }
}

fn read_checkpoint_file(path: &Path) -> Result<RevCheckpoint, String> {
    let Some(_) = inspect_checkpoint_meta(path)? else {
        return Err("rev checkpoint missing".into());
    };
    let raw = fs::read(path).map_err(|e| format!("read rev checkpoint: {e}"))?;
    if raw.len() as u64 > MAX_REV_CHECKPOINT_BYTES {
        return Err("rev checkpoint exceeds maximum size".into());
    }
    let cp: RevCheckpoint =
        serde_json::from_slice(&raw).map_err(|_| "corrupt rev checkpoint".to_string())?;
    if cp.checkpoint_version != REV_CHECKPOINT_SCHEMA_VERSION {
        return Err("unsupported rev checkpoint schema version".into());
    }
    Ok(cp)
}

/// Atomically writes a `0600` non-symlink checkpoint file into `dir`.
pub(crate) fn write_rev_checkpoint_atomic(
    dir: &Path,
    rev_epoch: &str,
    acl_epoch: u64,
    rev_index: &RevIndex,
) -> Result<PathBuf, String> {
    if !rev_index.is_initialized() || rev_index.store_uid().is_empty() {
        return Err("rev index is not initialized".into());
    }
    ensure_real_state_dir(dir)?;
    let path = rev_checkpoint_path(dir, rev_index.store_uid());
    let _ = inspect_checkpoint_meta(&path)?;

    let mut cp = RevCheckpoint {
        checkpoint_version: REV_CHECKPOINT_SCHEMA_VERSION,
        store_uid: rev_index.store_uid().to_string(),
        schema_version: rev_index.schema_version(),
        rev_epoch: rev_epoch.to_string(),
        acl_epoch: acl_epoch.max(1),
        as_of_seq: rev_index.as_of_seq(),
        rev_index: rev_index.snapshot(true),
    };
    let mut encoded =
        serde_json::to_vec(&cp).map_err(|e| format!("serialize rev checkpoint: {e}"))?;
    if encoded.len() as u64 > MAX_REV_CHECKPOINT_BYTES {
        cp.rev_index = rev_index.snapshot(false);
        encoded = serde_json::to_vec(&cp).map_err(|e| format!("serialize rev checkpoint: {e}"))?;
    }
    if encoded.len() as u64 > MAX_REV_CHECKPOINT_BYTES {
        return Err("rev checkpoint payload exceeds maximum size".into());
    }

    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("create temp rev checkpoint: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod temp rev checkpoint: {e}"))?;
    }
    tmp.write_all(&encoded)
        .and_then(|()| tmp.write_all(b"\n"))
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("write temp rev checkpoint: {e}"))?;
    let persisted = tmp
        .persist(&path)
        .map_err(|pe| format!("persist rev checkpoint: {}", pe.error))?;
    let meta = persisted
        .metadata()
        .map_err(|e| format!("stat rev checkpoint: {e}"))?;
    enforce_mode_0600(&path, &meta)?;
    if let Ok(dir_file) = File::open(dir) {
        let _ = dir_file.sync_all();
    }
    Ok(path)
}

fn read_replay_batch(
    backend: &dyn StoreBackend,
    since_seq: u64,
    limit: usize,
) -> Result<(StoreSyncMeta, Vec<StoreEvent>), String> {
    let req = StoreRead::Snapshot {
        reads: vec![
            StoreRead::SyncMeta,
            StoreRead::EventsSince {
                since_seq,
                limit: Some(limit),
            },
        ],
    };
    match backend.read(req)? {
        StoreReadResult::Snapshot(snap) => {
            let mut iter = snap.results.into_iter();
            let meta = match iter.next() {
                Some(StoreReadResult::SyncMeta(m)) => m,
                _ => StoreSyncMeta {
                    store_uid: snap.store_uid,
                    schema_version: snap.schema_version,
                    head_seq: snap.seq,
                    events_floor_seq: snap.events_floor_seq,
                },
            };
            let events = match iter.next() {
                Some(StoreReadResult::Events(evs)) => evs,
                _ => return Err("unexpected Events result in replay snapshot".into()),
            };
            Ok((meta, events))
        }
        _ => Err("unexpected Snapshot result during replay".into()),
    }
}

/// Restores a persisted checkpoint from `dir` (replaying offline commits in
/// `(as_of_seq, head_seq]`) or rotates fail-closed to a fresh `rev_epoch`.
pub(crate) fn restore_or_rotate_rev_state<F, G>(
    backend: &dyn StoreBackend,
    dir: Option<&Path>,
    explicit_rev_epoch: Option<&str>,
    max_gap: u64,
    limits: RevIndexLimits,
    mut on_acl_event: F,
    fresh_epoch_fn: G,
) -> Result<RestoredRevState, String>
where
    F: FnMut(&StoreEvent) -> bool,
    G: FnOnce() -> Result<String, String>,
{
    let initial_meta = match backend.read(StoreRead::SyncMeta) {
        Ok(StoreReadResult::SyncMeta(m)) => m,
        _ => {
            let rev_epoch = match explicit_rev_epoch {
                Some(e) => e.to_string(),
                None => fresh_epoch_fn()?,
            };
            return Ok(RestoredRevState {
                rev_epoch,
                acl_epoch: 1,
                seen_acl_seqs: Vec::new(),
                acl_floor_seq: 0,
                rev_index: RevIndex::with_limits(limits),
                needs_flush: false,
                #[cfg(test)]
                rotated: true,
            });
        }
    };

    let mut existing_checkpoint_conflict = false;
    if let Some(state_dir) = dir {
        match try_restore_checkpoint(
            backend,
            state_dir,
            &initial_meta,
            explicit_rev_epoch,
            max_gap,
            limits,
            &mut on_acl_event,
        ) {
            Ok(restored) => return Ok(restored),
            Err(RestoreFailure::Missing) => {}
            Err(RestoreFailure::ExplicitEpochChanged) => {}
            Err(RestoreFailure::Invalid) => {
                existing_checkpoint_conflict = true;
            }
        }
    }

    let rev_epoch = match explicit_rev_epoch {
        Some(e) if !existing_checkpoint_conflict => e.to_string(),
        _ => fresh_epoch_fn()?,
    };
    let rev_index = RevIndex::fresh_at(&initial_meta, limits);
    let acl_floor_seq = initial_meta.head_seq;
    Ok(RestoredRevState {
        rev_epoch,
        acl_epoch: 1,
        seen_acl_seqs: Vec::new(),
        acl_floor_seq,
        rev_index,
        needs_flush: true,
        #[cfg(test)]
        rotated: true,
    })
}

enum RestoreFailure {
    Missing,
    ExplicitEpochChanged,
    Invalid,
}

fn try_restore_checkpoint<F>(
    backend: &dyn StoreBackend,
    dir: &Path,
    initial_meta: &StoreSyncMeta,
    explicit_rev_epoch: Option<&str>,
    max_gap: u64,
    limits: RevIndexLimits,
    on_acl_event: &mut F,
) -> Result<RestoredRevState, RestoreFailure>
where
    F: FnMut(&StoreEvent) -> bool,
{
    let dir_meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(RestoreFailure::Missing),
        Err(_) => return Err(RestoreFailure::Invalid),
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(RestoreFailure::Invalid);
    }
    let path = rev_checkpoint_path(dir, &initial_meta.store_uid);
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(RestoreFailure::Missing),
        Err(_) => return Err(RestoreFailure::Invalid),
    }
    let cp = read_checkpoint_file(&path).map_err(|_| RestoreFailure::Invalid)?;

    let trimmed_epoch = cp.rev_epoch.trim();
    if trimmed_epoch.is_empty() || trimmed_epoch.chars().any(char::is_control) {
        return Err(RestoreFailure::Invalid);
    }
    if explicit_rev_epoch.is_some_and(|exp| exp != trimmed_epoch) {
        return Err(RestoreFailure::ExplicitEpochChanged);
    }
    if cp.store_uid != initial_meta.store_uid || cp.rev_index.store_uid != initial_meta.store_uid {
        return Err(RestoreFailure::Invalid);
    }
    if cp.schema_version != initial_meta.schema_version
        || cp.rev_index.schema_version != initial_meta.schema_version
    {
        return Err(RestoreFailure::Invalid);
    }
    if cp.acl_epoch == 0 {
        return Err(RestoreFailure::Invalid);
    }
    if cp.rev_index.as_of_seq != cp.as_of_seq {
        return Err(RestoreFailure::Invalid);
    }
    if cp.as_of_seq > initial_meta.head_seq {
        return Err(RestoreFailure::Invalid);
    }
    if cp.as_of_seq < initial_meta.events_floor_seq {
        return Err(RestoreFailure::Invalid);
    }
    if initial_meta.head_seq.saturating_sub(cp.as_of_seq) > max_gap {
        return Err(RestoreFailure::Invalid);
    }

    let mut rev_index = RevIndex::from_snapshot(cp.rev_index, limits);
    let mut cursor = cp.as_of_seq;
    let mut latest_meta = initial_meta.clone();
    let mut acl_epoch = cp.acl_epoch.max(1);
    let mut seen_acl_seqs = Vec::new();
    let mut replayed_any_acl = false;

    while cursor < latest_meta.head_seq {
        let (snap_meta, batch) = read_replay_batch(backend, cursor, STARTUP_REPLAY_BATCH_CAP)
            .map_err(|_| RestoreFailure::Invalid)?;
        if snap_meta.store_uid != initial_meta.store_uid
            || snap_meta.schema_version != initial_meta.schema_version
            || snap_meta.head_seq < cursor
            || cursor < snap_meta.events_floor_seq
            || snap_meta.head_seq.saturating_sub(cp.as_of_seq) > max_gap
        {
            return Err(RestoreFailure::Invalid);
        }
        latest_meta = snap_meta;
        let Some(last) = batch.last() else {
            return Err(RestoreFailure::Invalid);
        };
        let next_cursor = last.seq;
        if next_cursor <= cursor {
            return Err(RestoreFailure::Invalid);
        }
        for ev in &batch {
            rev_index.apply_event(ev);
            if on_acl_event(ev) {
                replayed_any_acl = true;
                seen_acl_seqs.push(ev.seq);
            }
        }
        cursor = next_cursor;
    }

    if rev_index.as_of_seq() < latest_meta.head_seq {
        return Err(RestoreFailure::Invalid);
    }
    if replayed_any_acl {
        acl_epoch = acl_epoch.saturating_add(1);
    }
    let replayed = cursor > cp.as_of_seq;
    let acl_floor_seq = latest_meta.head_seq;
    Ok(RestoredRevState {
        rev_epoch: trimmed_epoch.to_string(),
        acl_epoch,
        seen_acl_seqs,
        acl_floor_seq,
        rev_index,
        needs_flush: replayed || replayed_any_acl,
        #[cfg(test)]
        rotated: false,
    })
}

/// Collects all edge-linked descendant node IDs reachable from `roots` via
/// incoming edges matching `edge_kinds`, bounded by `max_members`. Returns
/// `(members, complete)`.
pub(crate) fn collect_incoming_descendant_ids(
    backend: &dyn StoreBackend,
    roots: &[String],
    raw_edge_kinds: &[String],
    max_members: usize,
) -> Result<(Vec<String>, bool), String> {
    let kinds = normalize_edge_kind_list(raw_edge_kinds)?;
    let mut visited = BTreeSet::new();
    let mut frontier = Vec::new();
    for r in roots {
        let trimmed = r.trim();
        if trimmed.is_empty() || visited.len() >= max_members {
            return Ok((Vec::new(), false));
        }
        if visited.insert(trimmed.to_string()) {
            frontier.push(trimmed.to_string());
        }
    }
    if kinds.is_empty() || frontier.is_empty() {
        return Ok((visited.into_iter().collect(), true));
    }

    let single_kind = (kinds.len() == 1).then(|| kinds[0].clone());
    while !frontier.is_empty() {
        let mut next_frontier = Vec::new();
        for chunk in frontier.chunks(MAX_SNAPSHOT_READS) {
            let reads: Vec<StoreRead> = chunk
                .iter()
                .map(|id| StoreRead::Edges {
                    src: None,
                    dst: Some(format!("node:{id}")),
                    kind: single_kind.clone(),
                })
                .collect();
            let results = if reads.len() == 1 {
                vec![backend.read(reads.into_iter().next().expect("single read"))?]
            } else {
                match backend.read(StoreRead::Snapshot { reads })? {
                    StoreReadResult::Snapshot(s) => s.results,
                    _ => return Err("unexpected Snapshot result collecting tree members".into()),
                }
            };
            for res in results {
                let StoreReadResult::Edges(edges) = res else {
                    return Err("unexpected Edges result collecting tree members".into());
                };
                for e in edges {
                    let Some(dst_id) = e.dst.strip_prefix("node:") else {
                        continue;
                    };
                    if dst_id.is_empty() || dst_id == e.src {
                        continue;
                    }
                    if !kinds.iter().any(|k| k == e.kind.trim()) {
                        continue;
                    }
                    if !visited.contains(&e.src) {
                        if visited.len() >= max_members {
                            return Ok((Vec::new(), false));
                        }
                        visited.insert(e.src.clone());
                        next_frontier.push(e.src);
                    }
                }
            }
        }
        frontier = next_frontier;
    }

    Ok((visited.into_iter().collect(), true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::state::{CommitOp, Handle, OMITTED_ACTOR};
    use impromptu_store::MemoryBackend;
    use serde_json::json;
    use tempfile::TempDir;

    fn meta(uid: &str, schema: u64, head: u64, floor: u64) -> StoreSyncMeta {
        StoreSyncMeta {
            store_uid: uid.to_string(),
            schema_version: schema,
            head_seq: head,
            events_floor_seq: floor,
        }
    }

    fn ev(seq: u64, kind: &str, target: &str, payload: Value) -> StoreEvent {
        StoreEvent {
            seq,
            kind: kind.to_string(),
            actor: "human:owner".to_string(),
            target: target.to_string(),
            payload,
            created_at: seq as i64 * 1000,
            client_op_id: None,
        }
    }

    #[test]
    fn put_node_tag_drop_and_untracked_v2_and_delta_only_events_invalidate_fail_closed() {
        let limits = RevIndexLimits {
            max_node_tags: 2,
            ..RevIndexLimits::default()
        };
        let mut idx = RevIndex::fresh_at(&meta("u1", 1, 0, 0), limits);

        // Tracked node n1 created with ["doc"] at seq 1.
        idx.apply_event(&ev(
            1,
            "node.put",
            "n1",
            json!({ "id": "n1", "tags": ["doc"], "owner": "human:owner", "version": 1 }),
        ));
        let m1 = meta("u1", 1, 1, 0);
        let doc_read = StoreRead::Nodes {
            owner: None,
            tags: vec!["doc".into()],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        };
        let r1 = idx.read_scope(&doc_read, &BTreeMap::new(), &m1);
        assert_eq!(r1.domain_rev, 1);

        // Unrelated table.put and EmitEvent do not bump doc_read.
        idx.apply_event(&ev(2, "table.put", "t:1", json!({ "table": "t" })));
        idx.apply_event(&ev(3, "custom.ping", "x", json!({})));
        let m3 = meta("u1", 1, 3, 0);
        assert_eq!(idx.read_scope(&doc_read, &BTreeMap::new(), &m3).domain_rev, 1);

        // Overwriting tracked n1 from ["doc"] -> ["other"] bumps BOTH old and new tags.
        idx.apply_event(&ev(
            4,
            "node.put",
            "n1",
            json!({ "id": "n1", "tags": ["other"], "owner": "human:owner", "version": 2 }),
        ));
        let m4 = meta("u1", 1, 4, 0);
        assert_eq!(idx.read_scope(&doc_read, &BTreeMap::new(), &m4).domain_rev, 4);

        // Evict n1 from node_tags (cap = 2) by inserting n2 and n3.
        idx.apply_event(&ev(
            5,
            "node.put",
            "n2",
            json!({ "id": "n2", "tags": ["alpha"], "owner": "human:owner", "version": 1 }),
        ));
        idx.apply_event(&ev(
            6,
            "node.put",
            "n3",
            json!({ "id": "n3", "tags": ["beta"], "owner": "human:owner", "version": 1 }),
        ));
        let m6 = meta("u1", 1, 6, 0);
        let before_untracked = idx.read_scope(&doc_read, &BTreeMap::new(), &m6).domain_rev;

        // Untracked n1 overwritten with version > 1 must bump tag_floor_seq.
        idx.apply_event(&ev(
            7,
            "node.put",
            "n1",
            json!({ "id": "n1", "tags": ["gamma"], "owner": "human:owner", "version": 3 }),
        ));
        let m7 = meta("u1", 1, 7, 0);
        assert_eq!(idx.read_scope(&doc_read, &BTreeMap::new(), &m7).domain_rev, 7);
        assert!(7 > before_untracked);

        // Delta-only node.tags_added on untracked node bumps tag_floor_seq fail-closed.
        idx.apply_event(&ev(
            8,
            "node.tags_added",
            "n_untracked",
            json!({ "id": "n_untracked", "delta": ["flag"] }),
        ));
        let m8 = meta("u1", 1, 8, 0);
        assert_eq!(idx.read_scope(&doc_read, &BTreeMap::new(), &m8).domain_rev, 8);

        // Delta-only node.tags_removed on tracked n3 bumps n3's tracked tags AND delta,
        // without bumping unrelated "doc".
        idx.apply_event(&ev(
            9,
            "node.tags_removed",
            "n3",
            json!({ "id": "n3", "delta": ["beta"] }),
        ));
        let m9 = meta("u1", 1, 9, 0);
        assert_eq!(idx.read_scope(&doc_read, &BTreeMap::new(), &m9).domain_rev, 8);
        let beta_read = StoreRead::Nodes {
            owner: None,
            tags: vec!["beta".into()],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        };
        assert_eq!(idx.read_scope(&beta_read, &BTreeMap::new(), &m9).domain_rev, 9);
    }

    #[test]
    fn lagging_rev_index_falls_back_to_head_seq() {
        let idx = RevIndex::fresh_at(&meta("u1", 1, 2, 0), RevIndexLimits::default());
        let ahead = meta("u1", 1, 5, 0);
        let scope = idx.read_scope(&StoreRead::Node { id: "n1".into() }, &BTreeMap::new(), &ahead);
        assert_eq!(scope.domain_rev, 5);
        assert_eq!(scope.source, RevSource::HeadFallback);
        assert!(scope.uses_events_floor);
    }

    #[test]
    fn checkpoint_roundtrip_replay_and_fail_closed_rotations() {
        let dir = TempDir::new().unwrap();
        let backend = MemoryBackend::new();
        backend
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("n1".into()),
                    tags: vec!["doc".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({"v": 1}),
                }],
            )
            .unwrap();

        let StoreReadResult::SyncMeta(m1) = backend.read(StoreRead::SyncMeta).unwrap() else {
            panic!("sync_meta");
        };
        let mut idx = RevIndex::fresh_at(&m1, RevIndexLimits::default());
        let StoreReadResult::Events(evs) = backend
            .read(StoreRead::EventsSince {
                since_seq: 0,
                limit: Some(10),
            })
            .unwrap()
        else {
            panic!("events");
        };
        for e in &evs {
            idx.apply_event(e);
        }
        let cp_path = write_rev_checkpoint_atomic(dir.path(), "rev_saved", 3, &idx).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&cp_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Offline commit while server is down.
        backend
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("n2".into()),
                    tags: vec!["acl".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({"v": 2}),
                }],
            )
            .unwrap();

        // Clean restore replays seq 2, preserves rev_epoch, and bumps acl_epoch monotonically.
        let restored = restore_or_rotate_rev_state(
            &backend,
            Some(dir.path()),
            None,
            100,
            RevIndexLimits::default(),
            |e| e.target == "n2",
            || Ok("rev_rotated".into()),
        )
        .unwrap();
        assert!(!restored.rotated);
        assert_eq!(restored.rev_epoch, "rev_saved");
        assert_eq!(restored.acl_epoch, 4);
        assert_eq!(restored.rev_index.as_of_seq(), 2);

        // Gap overflow (> max_gap) rotates fail-closed.
        let gap_rot = restore_or_rotate_rev_state(
            &backend,
            Some(dir.path()),
            None,
            0,
            RevIndexLimits::default(),
            |_| false,
            || Ok("rev_gap".into()),
        )
        .unwrap();
        assert!(gap_rot.rotated);
        assert_eq!(gap_rot.rev_epoch, "rev_gap");

        // Compaction (as_of_seq < events_floor_seq) rotates fail-closed.
        backend.prune_events_through(2).unwrap();
        let comp_rot = restore_or_rotate_rev_state(
            &backend,
            Some(dir.path()),
            None,
            100,
            RevIndexLimits::default(),
            |_| false,
            || Ok("rev_compacted".into()),
        )
        .unwrap();
        assert!(comp_rot.rotated);
        assert_eq!(comp_rot.rev_epoch, "rev_compacted");

        // Corrupt JSON rotates fail-closed.
        fs::write(&cp_path, b"{not json").unwrap();
        let corrupt_rot = restore_or_rotate_rev_state(
            &backend,
            Some(dir.path()),
            None,
            100,
            RevIndexLimits::default(),
            |_| false,
            || Ok("rev_corrupt".into()),
        )
        .unwrap();
        assert!(corrupt_rot.rotated);
        assert_eq!(corrupt_rot.rev_epoch, "rev_corrupt");

        // Symlinked checkpoint rotates fail-closed and refuses atomic overwrite.
        #[cfg(unix)]
        {
            let target = dir.path().join("decoy.json");
            fs::write(&target, b"{}").unwrap();
            fs::remove_file(&cp_path).unwrap();
            std::os::unix::fs::symlink(&target, &cp_path).unwrap();
            let sym_rot = restore_or_rotate_rev_state(
                &backend,
                Some(dir.path()),
                None,
                100,
                RevIndexLimits::default(),
                |_| false,
                || Ok("rev_symlink".into()),
            )
            .unwrap();
            assert!(sym_rot.rotated);
            assert_eq!(sym_rot.rev_epoch, "rev_symlink");
            assert!(write_rev_checkpoint_atomic(dir.path(), "rev_symlink", 1, &idx).is_err());
            fs::remove_file(&cp_path).unwrap();
        }

        // store_uid mismatch, schema_version mismatch, and as_of_seq > head_seq all rotate.
        let StoreReadResult::SyncMeta(cur_meta) = backend.read(StoreRead::SyncMeta).unwrap() else {
            panic!("sync_meta");
        };
        let base_cp = RevCheckpoint {
            checkpoint_version: REV_CHECKPOINT_SCHEMA_VERSION,
            store_uid: cur_meta.store_uid.clone(),
            schema_version: cur_meta.schema_version,
            rev_epoch: "rev_base".into(),
            acl_epoch: 5,
            as_of_seq: cur_meta.head_seq,
            rev_index: RevIndex::fresh_at(&cur_meta, RevIndexLimits::default()).snapshot(false),
        };

        let mut bad_uid = base_cp.clone();
        bad_uid.store_uid = "different-uid".into();
        fs::write(&cp_path, serde_json::to_vec(&bad_uid).unwrap()).unwrap();
        let uid_rot = restore_or_rotate_rev_state(
            &backend,
            Some(dir.path()),
            None,
            100,
            RevIndexLimits::default(),
            |_| false,
            || Ok("rev_bad_uid".into()),
        )
        .unwrap();
        assert!(uid_rot.rotated);
        assert_eq!(uid_rot.rev_epoch, "rev_bad_uid");

        let mut bad_schema = base_cp.clone();
        bad_schema.schema_version = cur_meta.schema_version + 99;
        fs::write(&cp_path, serde_json::to_vec(&bad_schema).unwrap()).unwrap();
        let schema_rot = restore_or_rotate_rev_state(
            &backend,
            Some(dir.path()),
            None,
            100,
            RevIndexLimits::default(),
            |_| false,
            || Ok("rev_bad_schema".into()),
        )
        .unwrap();
        assert!(schema_rot.rotated);
        assert_eq!(schema_rot.rev_epoch, "rev_bad_schema");

        let mut ahead = base_cp;
        ahead.as_of_seq = cur_meta.head_seq + 10;
        ahead.rev_index.as_of_seq = cur_meta.head_seq + 10;
        fs::write(&cp_path, serde_json::to_vec(&ahead).unwrap()).unwrap();
        let ahead_rot = restore_or_rotate_rev_state(
            &backend,
            Some(dir.path()),
            None,
            100,
            RevIndexLimits::default(),
            |_| false,
            || Ok("rev_ahead".into()),
        )
        .unwrap();
        assert!(ahead_rot.rotated);
        assert_eq!(ahead_rot.rev_epoch, "rev_ahead");
    }

    #[test]
    fn fail_closed_fallbacks_for_owner_only_malformed_payload_events_and_tree_eviction() {
        let limits = RevIndexLimits {
            max_tracked_trees: 1,
            ..RevIndexLimits::default()
        };
        let mut idx = RevIndex::fresh_at(&meta("u1", 1, 0, 0), limits);
        idx.apply_event(&ev(
            1,
            "node.put",
            "n1",
            json!({ "id": "n1", "tags": ["doc"], "owner": "human:owner", "version": 1 }),
        ));
        idx.apply_event(&ev(2, "table.put", "t:1", json!({ "table": "t" })));
        let m2 = meta("u1", 1, 2, 0);

        // Owner-only Nodes filter with empty tags/any_tags falls back to nodes_rev (1), not head_seq (2).
        let owner_only = StoreRead::Nodes {
            owner: Some("human:owner".into()),
            tags: vec![],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        };
        assert_eq!(
            idx.read_scope(&owner_only, &BTreeMap::new(), &m2).domain_rev,
            1
        );

        // EventsSince and SyncMeta always fall back to meta.head_seq with uses_events_floor = true.
        let ev_scope = idx.read_scope(
            &StoreRead::EventsSince {
                since_seq: 0,
                limit: Some(10),
            },
            &BTreeMap::new(),
            &m2,
        );
        assert_eq!(ev_scope.domain_rev, 2);
        assert_eq!(ev_scope.source, RevSource::HeadFallback);
        assert!(ev_scope.uses_events_floor);
        let sm_scope = idx.read_scope(&StoreRead::SyncMeta, &BTreeMap::new(), &m2);
        assert_eq!(sm_scope.domain_rev, 2);
        assert_eq!(sm_scope.source, RevSource::HeadFallback);

        // Malformed tags payload bumps tag_floor_seq fail-closed.
        idx.apply_event(&ev(
            3,
            "node.put",
            "n_bad",
            json!({ "id": "n_bad", "tags": "not-an-array", "version": 1 }),
        ));
        let m3 = meta("u1", 1, 3, 0);
        let doc_read = StoreRead::Nodes {
            owner: None,
            tags: vec!["doc".into()],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        };
        assert_eq!(
            idx.read_scope(&doc_read, &BTreeMap::new(), &m3).domain_rev,
            3
        );

        // Tree membership eviction falls back fail-closed to TreeFallback (nodes_rev).
        idx.record_tree_members("tree:a", vec!["n1".into()], true, &m3);
        idx.record_tree_members("tree:b", vec!["n2".into()], true, &m3);
        let tree_q = QueryRequest::IncomingTree {
            query: IncomingTreeQuery {
                root_id: "n1".into(),
                edge_kinds: vec!["child".into()],
                ..Default::default()
            },
            opts: Default::default(),
        };
        let evicted_scope = idx.query_scope(&tree_q, Some("tree:a"), &m3);
        assert_eq!(evicted_scope.source, RevSource::TreeFallback);
        assert_eq!(evicted_scope.domain_rev, 3);
    }

    #[test]
    fn collect_incoming_descendants_trims_root_id_and_from_snapshot_folds_evictions() {
        let backend = impromptu_store::MemoryBackend::new();
        backend
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("n:root".into()),
                        tags: vec!["root".into()],
                        owner: "human:owner".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("n:child".into()),
                        tags: vec!["leaf".into()],
                        owner: "human:owner".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:owner".into(),
                        src: "n:child".into(),
                        dst: Handle::Node("n:root".into()),
                        kind: Some("child_of".into()),
                    },
                ],
            )
            .unwrap();

        let (members, complete) = collect_incoming_descendant_ids(
            &backend,
            &["  n:root  ".to_string()],
            &["child_of".to_string()],
            64,
        )
        .unwrap();
        assert!(complete);
        assert_eq!(members, vec!["n:child".to_string(), "n:root".to_string()]);

        let (empty_members, empty_complete) =
            collect_incoming_descendant_ids(&backend, &["   ".to_string()], &["child_of".into()], 64)
                .unwrap();
        assert!(!empty_complete);
        assert!(empty_members.is_empty());

        // body.tags visibility markers are detected via impromptu_store::node_visibility_markers.
        assert!(payload_has_visibility_field(&json!({
            "id": "n:vis",
            "body": { "tags": ["visibility:private"] }
        })));

        // Restoring a snapshot into tighter limits folds evicted entries into floors.
        let mut wide = RevIndex::fresh_at(&meta("u1", 1, 0, 0), RevIndexLimits::default());
        for seq in 1..=3u64 {
            wide.apply_event(&ev(
                seq,
                "node.put",
                &format!("n:{seq}"),
                json!({ "id": format!("n:{seq}"), "tags": [format!("t:{seq}")], "version": 1 }),
            ));
        }
        let snap = wide.snapshot(false);
        let narrow = RevIndex::from_snapshot(
            snap,
            RevIndexLimits {
                max_node_revs: 1,
                max_node_tags: 1,
                max_tag_revs: 1,
                ..RevIndexLimits::default()
            },
        );
        assert_eq!(narrow.node_rev("n:1"), 2);
        assert_eq!(narrow.tag_rev("t:1"), 3);
    }

    #[test]
    fn collect_incoming_descendant_ids_pushes_single_edge_kind_filter() {
        use impromptu_core::state::{
            CommitError, CommitResult, Precondition, StoreSubscription, TableSchema,
        };
        use std::sync::Mutex;

        struct KindSpy {
            inner: MemoryBackend,
            kinds: Mutex<Vec<Option<String>>>,
        }
        impl StoreBackend for KindSpy {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                let mut seen = self.kinds.lock().unwrap();
                match &req {
                    StoreRead::Edges { kind, .. } => seen.push(kind.clone()),
                    StoreRead::Snapshot { reads } => {
                        for r in reads {
                            if let StoreRead::Edges { kind, .. } = r {
                                seen.push(kind.clone());
                            }
                        }
                    }
                    _ => {}
                }
                drop(seen);
                self.inner.read(req)
            }
            fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(handles)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        let spy = KindSpy {
            inner: MemoryBackend::new(),
            kinds: Mutex::new(Vec::new()),
        };
        spy.commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r".into()),
                    tags: vec![],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("c1".into()),
                    tags: vec![],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("c2".into()),
                    tags: vec![],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "c1".into(),
                    dst: Handle::Node("r".into()),
                    kind: Some("replies_to".into()),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "c2".into(),
                    dst: Handle::Node("r".into()),
                    kind: Some("forked_from".into()),
                },
            ],
        )
        .unwrap();

        let (single, ok) =
            collect_incoming_descendant_ids(&spy, &["r".into()], &["replies_to".into()], 64)
                .unwrap();
        assert!(ok);
        assert_eq!(single, vec!["c1", "r"]);
        assert_eq!(
            *spy.kinds.lock().unwrap(),
            vec![Some("replies_to".into()), Some("replies_to".into())]
        );

        spy.kinds.lock().unwrap().clear();
        let (multi, ok) = collect_incoming_descendant_ids(
            &spy,
            &["r".into()],
            &["replies_to".into(), "forked_from".into()],
            64,
        )
        .unwrap();
        assert!(ok);
        assert_eq!(multi, vec!["c1", "c2", "r"]);
        assert!(spy.kinds.lock().unwrap().iter().all(Option::is_none));
    }
}
