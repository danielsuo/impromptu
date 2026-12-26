//! Per-store atomic domain revision table (`DomainRevTable`), bounded viewer-scoped overlay
//! revisions (`viewer:<principal_hash>:<domain>`), synchronous Store commit hook + out-of-process
//! SQLite tailer reconciliation, viewer-filtered SSE `domain_rev` deltas, and `O(1)` pre-query
//! `If-None-Match` `304 Not Modified` short-circuit (`specs/instant-local-ui.md` §5.2 `M1.1`).

use crate::api_feed::{normalize_requested_channel, ALL_REPLY_EDGE_KINDS};
use crate::api_settings::resolve_settings_paths;
use crate::auth::{extract_request_human_user, resolve_http_caller, AuthContext};
use crate::multistore::{resolve_target_store, MountedStore};
use crate::server::etag_cache::SERVER_NOW_MS_HEADER;
use crate::server::{
    blocking, build_private_weak_etag_response, compute_viewer_etag_scope, if_none_match_weak,
    json_ok, ApiErr, AppState, PRIVATE_API_CACHE_CONTROL, PRIVATE_API_VARY,
};
use crate::services::{
    config_content_stamp, db_file_stamp, rw_read, rw_write, telemetry_db_stamp, ConfigFileStamp,
    DbFileStamp,
};
use crate::ServerConfig;
use axum::body::Body;
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use impromptu_core::lock_or_recover;
use impromptu_models::QUOTA_UPDATED_EVENT;
use impromptu_services::inbox::INBOX_NODE_KIND;
use impromptu_services::plugin_bridge::{PluginRecord, PLUGIN_STATUS_EVENT_KIND};
use impromptu_store::backend::{
    CommitError, CommitMeta, CommitOp, CommitResult, Handle, IncomingTreeQuery, IncomingTreeResult,
    Node, OpCompletion, OpReserveResult, OpStatusRecord, Precondition, StoreBackend, StoreEvent,
    StoreEventKind, StoreFileAction, StoreFileResult, StoreRead, StoreReadResult,
    StoreSubscription, StoreSyncMeta, TaggedPageQuery, TaggedPageResult,
};
use impromptu_store::orm::{ColSpec, ColType, StoreRecord, TableQuery, TableSchema, TableSpec};
use impromptu_store::scratch::{ScratchCommitRequest, ScratchCommitResponse};
use impromptu_store::{
    epoch_now_ms, is_actor_principal, is_human_principal, is_memory_target, is_remote_store_target,
    NodeQuery, SqlVal, Store,
};
use impromptu_swarm::{
    list_registered_plugin_channels, list_registered_user_channels, parse_reaction_row_pk,
    parse_read_marker_row_pk, EDGE_KIND_WORKING_ON, EVENT_WAKE_DELIVER, MAIN_CHANNEL, MESSAGE_TAG,
    META_ACTIVE_NODE, META_ACTIVE_NODES, META_ACTIVE_THREAD, META_FORK_ORIGIN_THREAD,
    META_ORIGIN_THREAD_ID, NON_POST_NODE_TAGS, STATE_TASK_DISPATCH_PAUSE,
    STATE_TASK_DISPATCH_STATE, TABLE_MESSAGE_REACTIONS, TABLE_TASK_DISPATCH_ENTRIES,
    TABLE_UI_READ_MARKERS, TAG_ACTOR, TAG_AGENT, TAG_GOAL, TAG_OFFLINE, TAG_PLUGIN_CHANNEL,
    TAG_SWARM_WAKE, TAG_USER_CHANNEL, WAITING_TAG_PREFIX,
};
use impromptu_tasks::{TAG_REVIEW, TAG_TASK, TAG_TASK_PROPOSAL, TASKS_DAG_EPOCH_NODE_ID};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

/// Hard LRU cardinality bounds for dynamic and per-viewer revision maps.
pub(crate) const MAX_FEED_SCOPES: usize = 512;
pub(crate) const MAX_THREAD_SCOPES: usize = 1_024;
pub(crate) const MAX_PLUGIN_SCOPES: usize = 512;
pub(crate) const MAX_VIEWER_PRINCIPALS: usize = 256;
pub(crate) const MAX_DOMAINS_PER_VIEWER: usize = 128;

const MAX_TRACKED_MESSAGES: usize = 8_192;
const MAX_TRACKED_TASKS: usize = 4_096;
const MAX_TRACKED_AGENTS: usize = 1_024;
const MAX_RECONCILE_EVENTS: usize = 512;
const MAX_RECONCILE_PAGES: usize = 4;
const REV_BROADCAST_CAP: usize = 512;

const FORK_EDGE_KINDS: &[&str] = &["forked_from", "branch_of", "thread_fork"];
const TASK_EDGE_KINDS: &[&str] = &[
    "subtask_of",
    "parent_of",
    "depends_on",
    "blocks",
    "blocked_by",
    "relates_to",
    "derived_from",
    "supersedes",
    "superseded_by",
    "inbox_for",
    "reviews",
    "assigned_to",
];

/// Volatile agent heartbeat/telemetry keys stripped when hashing an actor's semantic status so
/// timestamp-only heartbeats bump zero UI read domains while real lifecycle transitions bump
/// `agents`.
const AGENT_HEARTBEAT_ONLY_KEYS: &[&str] = &[
    "heartbeat",
    "heartbeat_at",
    "heartbeat_at_ms",
    "heartbeat_ms",
    "heartbeat_seq",
    "last_heartbeat",
    "last_heartbeat_at",
    "last_heartbeat_ms",
    "last_seen",
    "last_seen_age_secs",
    "last_seen_at",
    "last_seen_at_ms",
    "last_seen_ms",
    "last_ping_ms",
    "now_ms",
    "updated_at",
    "updated_at_ms",
    "seen_at",
    "seen_at_ms",
    "ts",
    "ts_ms",
    "timestamp",
    "timestamp_ms",
    "tick",
    "seq",
    "uptime_ms",
    "uptime_secs",
    "rss_kb",
    "rss_bytes",
    "cpu_pct",
    "lease_expires_at",
    "lease_expires_at_ms",
];

const PURE_NOISE_TAGS: &[&str] = &[
    "agent_heartbeat",
    "heartbeat",
    "trace",
    "trace_span",
    "trace_delta",
    "dispatch_meta",
    "dispatch_ledger",
    "telemetry",
    "lock",
    "presence",
];

/// Fixed store-wide UI read domains backed by lock-free [`AtomicU64`] slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(usize)]
pub(crate) enum CoreDomain {
    Shell = 0,
    Plugins = 1,
    Settings = 2,
    Channels = 3,
    Tasks = 4,
    Inbox = 5,
    Waiting = 6,
    Agents = 7,
    Quota = 8,
    Models = 9,
    Flywheel = 10,
    Diff = 11,
    Views = 12,
    Attachments = 13,
    Tags = 14,
    Threads = 15,
}

impl CoreDomain {
    pub(crate) const COUNT: usize = 16;

    pub(crate) const ALL: [Self; Self::COUNT] = [
        Self::Shell,
        Self::Plugins,
        Self::Settings,
        Self::Channels,
        Self::Tasks,
        Self::Inbox,
        Self::Waiting,
        Self::Agents,
        Self::Quota,
        Self::Models,
        Self::Flywheel,
        Self::Diff,
        Self::Views,
        Self::Attachments,
        Self::Tags,
        Self::Threads,
    ];

    /// Primary UI read domains exposed in `GET /api/boot` `domain_revs`.
    pub(crate) const BOOT_DOMAINS: &'static [Self] = &[
        Self::Shell,
        Self::Plugins,
        Self::Settings,
        Self::Channels,
        Self::Tasks,
        Self::Inbox,
        Self::Waiting,
        Self::Agents,
        Self::Quota,
        Self::Models,
        Self::Flywheel,
        Self::Diff,
        Self::Views,
        Self::Attachments,
        Self::Tags,
        Self::Threads,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Plugins => "plugins",
            Self::Settings => "settings",
            Self::Channels => "channels",
            Self::Tasks => "tasks",
            Self::Inbox => "inbox",
            Self::Waiting => "waiting",
            Self::Agents => "agents",
            Self::Quota => "quota",
            Self::Models => "models",
            Self::Flywheel => "flywheel",
            Self::Diff => "diff",
            Self::Views => "views",
            Self::Attachments => "attachments",
            Self::Tags => "tags",
            Self::Threads => "threads",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "shell" => Some(Self::Shell),
            "plugins" => Some(Self::Plugins),
            "settings" => Some(Self::Settings),
            "channels" => Some(Self::Channels),
            "tasks" => Some(Self::Tasks),
            "inbox" => Some(Self::Inbox),
            "waiting" => Some(Self::Waiting),
            "agents" => Some(Self::Agents),
            "quota" => Some(Self::Quota),
            "models" => Some(Self::Models),
            "flywheel" => Some(Self::Flywheel),
            "diff" => Some(Self::Diff),
            "views" => Some(Self::Views),
            "attachments" => Some(Self::Attachments),
            "tags" => Some(Self::Tags),
            "threads" => Some(Self::Threads),
            _ => None,
        }
    }
}

/// Canonical `feed:<channel>` domain key.
pub(crate) fn feed_domain(channel: &str) -> String {
    let norm = normalize_requested_channel(channel);
    let ch = if norm.is_empty() { MAIN_CHANNEL } else { norm.as_str() };
    format!("feed:{ch}")
}

/// Canonical `thread:<root_id>` domain key.
pub(crate) fn thread_domain(root_id: &str) -> String {
    let clean = strip_node_prefix(root_id.trim());
    format!("thread:{clean}")
}

/// Canonical `plugin:<name>:<scope>` domain key for third-party / OOP plugin isolation.
#[cfg(test)]
pub(crate) fn plugin_domain(name: &str, scope: &str) -> String {
    format!("plugin:{}:{}", name.trim(), scope.trim())
}

/// Canonical `viewer:<principal_hash>:<domain>` overlay revision key.
#[cfg(test)]
pub(crate) fn viewer_overlay_key(principal_hash: &str, domain: &str) -> String {
    format!("viewer:{principal_hash}:{domain}")
}

/// Deterministic 16-hex digest of a canonical viewer principal (e.g. `"human:alice"`).
pub(crate) fn viewer_principal_hash(principal: &str) -> String {
    let norm = principal.trim();
    let mut h = Sha256::new();
    h.update(b"imp-viewer-principal-v1\0");
    h.update((norm.len() as u32).to_le_bytes());
    h.update(norm.as_bytes());
    hex::encode(&h.finalize()[..8])
}

/// Resolves the canonical viewer principal used to index `viewer:<principal_hash>:<domain>` and
/// filter SSE `domain_rev` overlay events.
pub(crate) fn resolve_viewer_principal(
    _cfg: &ServerConfig,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
) -> String {
    if let Some(AuthContext::Device(dev)) = auth {
        let p = dev.principal.trim();
        if !p.is_empty() {
            return p.to_string();
        }
    }
    let has_explicit_principal = headers
        .get("x-impromptu-principal")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| !s.trim().is_empty());
    if has_explicit_principal {
        if let Ok(caller) = resolve_http_caller(headers) {
            return caller.principal;
        }
    }
    if let Some(user) = extract_request_human_user(headers) {
        return format!("human:{user}");
    }
    if let Ok(caller) = resolve_http_caller(headers) {
        return caller.principal;
    }
    impromptu_store::human_caller().principal
}

struct ScopedEntry {
    rev: AtomicU64,
    last_touch: AtomicU64,
}

/// Bounded LRU map of `scope -> AtomicU64` with an eviction-monotonic `floor` so evicted scopes
/// never collide with or regress below any previously observed revision.
struct ScopedRevMap {
    cap: usize,
    floor: AtomicU64,
    clock: AtomicU64,
    entries: RwLock<HashMap<String, ScopedEntry>>,
}

impl ScopedRevMap {
    fn new(cap: usize) -> Self {
        Self::with_floor(cap, 0)
    }

    fn with_floor(cap: usize, initial_floor: u64) -> Self {
        Self {
            cap: cap.max(1),
            floor: AtomicU64::new(initial_floor),
            clock: AtomicU64::new(1),
            entries: RwLock::new(HashMap::new()),
        }
    }

    fn get(&self, key: &str) -> u64 {
        let g = rw_read(&self.entries);
        if let Some(entry) = g.get(key) {
            let tick = self.clock.fetch_add(1, Ordering::Relaxed);
            entry.last_touch.store(tick, Ordering::Relaxed);
            entry.rev.load(Ordering::Acquire)
        } else {
            self.floor.load(Ordering::Acquire)
        }
    }

    fn bump(&self, key: &str) -> u64 {
        {
            let g = rw_read(&self.entries);
            if let Some(entry) = g.get(key) {
                let tick = self.clock.fetch_add(1, Ordering::Relaxed);
                entry.last_touch.store(tick, Ordering::Relaxed);
                return entry.rev.fetch_add(1, Ordering::AcqRel).saturating_add(1);
            }
        }
        let mut g = rw_write(&self.entries);
        let tick = self.clock.fetch_add(1, Ordering::Relaxed);
        if let Some(entry) = g.get(key) {
            entry.last_touch.store(tick, Ordering::Relaxed);
            return entry.rev.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        }
        if g.len() >= self.cap {
            if let Some(victim) = g
                .iter()
                .min_by_key(|(_, e)| e.last_touch.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone())
            {
                if let Some(removed) = g.remove(&victim) {
                    self.floor
                        .fetch_max(removed.rev.load(Ordering::Acquire), Ordering::AcqRel);
                }
            }
        }
        let next = self.floor.load(Ordering::Acquire).saturating_add(1);
        g.insert(
            key.to_string(),
            ScopedEntry {
                rev: AtomicU64::new(next),
                last_touch: AtomicU64::new(tick),
            },
        );
        next
    }

    fn bump_all(&self) -> u64 {
        let mut g = rw_write(&self.entries);
        let mut hi = self.floor.load(Ordering::Acquire);
        for entry in g.values() {
            hi = hi.max(entry.rev.load(Ordering::Acquire));
        }
        let next = hi.saturating_add(1);
        self.floor.store(next, Ordering::Release);
        g.clear();
        next
    }

    fn snapshot(&self) -> BTreeMap<String, u64> {
        let g = rw_read(&self.entries);
        g.iter()
            .map(|(k, e)| (k.clone(), e.rev.load(Ordering::Acquire)))
            .collect()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        rw_read(&self.entries).len()
    }

    fn floor(&self) -> u64 {
        self.floor.load(Ordering::Acquire)
    }
}

struct ViewerSlot {
    domains: ScopedRevMap,
    max_rev: AtomicU64,
    last_touch: AtomicU64,
}

/// Bounded per-viewer overlay revision table (`viewer:<principal_hash>:<domain>`, default `0`).
///
/// Evicting the least-recently-touched viewer advances `evicted_floor` monotonically so an evicted
/// principal can never receive a stale `304`, while churning anonymous/ephemeral principals stay
/// strictly bounded to `<= principal_cap * domain_cap` entries.
struct ViewerRevMap {
    principal_cap: usize,
    domain_cap: usize,
    evicted_floor: AtomicU64,
    clock: AtomicU64,
    viewers: RwLock<HashMap<String, Arc<ViewerSlot>>>,
}

impl ViewerRevMap {
    fn with_caps(principal_cap: usize, domain_cap: usize) -> Self {
        Self {
            principal_cap: principal_cap.max(1),
            domain_cap: domain_cap.max(1),
            evicted_floor: AtomicU64::new(0),
            clock: AtomicU64::new(1),
            viewers: RwLock::new(HashMap::new()),
        }
    }

    fn get(&self, principal_hash: &str, domain: &str) -> u64 {
        let g = rw_read(&self.viewers);
        if let Some(slot) = g.get(principal_hash) {
            let tick = self.clock.fetch_add(1, Ordering::Relaxed);
            slot.last_touch.store(tick, Ordering::Relaxed);
            slot.domains.get(domain)
        } else {
            self.evicted_floor.load(Ordering::Acquire)
        }
    }

    fn bump(&self, principal_hash: &str, domain: &str) -> u64 {
        let slot = {
            let g = rw_read(&self.viewers);
            g.get(principal_hash).cloned()
        };
        if let Some(slot) = slot {
            let tick = self.clock.fetch_add(1, Ordering::Relaxed);
            slot.last_touch.store(tick, Ordering::Relaxed);
            let next = slot.domains.bump(domain);
            slot.max_rev.fetch_max(next, Ordering::AcqRel);
            return next;
        }
        let mut g = rw_write(&self.viewers);
        let tick = self.clock.fetch_add(1, Ordering::Relaxed);
        if let Some(existing) = g.get(principal_hash) {
            existing.last_touch.store(tick, Ordering::Relaxed);
            let next = existing.domains.bump(domain);
            existing.max_rev.fetch_max(next, Ordering::AcqRel);
            return next;
        }
        if g.len() >= self.principal_cap {
            if let Some(victim) = g
                .iter()
                .min_by_key(|(_, s)| s.last_touch.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone())
            {
                if let Some(removed) = g.remove(&victim) {
                    let hi = removed
                        .max_rev
                        .load(Ordering::Acquire)
                        .max(removed.domains.floor());
                    self.evicted_floor.fetch_max(hi, Ordering::AcqRel);
                }
            }
        }
        let base = self.evicted_floor.load(Ordering::Acquire);
        let slot = Arc::new(ViewerSlot {
            domains: ScopedRevMap::with_floor(self.domain_cap, base),
            max_rev: AtomicU64::new(base),
            last_touch: AtomicU64::new(tick),
        });
        let next = slot.domains.bump(domain);
        slot.max_rev.fetch_max(next, Ordering::AcqRel);
        g.insert(principal_hash.to_string(), slot);
        next
    }

    fn snapshot(&self, principal_hash: &str) -> BTreeMap<String, u64> {
        let g = rw_read(&self.viewers);
        g.get(principal_hash)
            .map(|s| s.domains.snapshot())
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn principal_count(&self) -> usize {
        rw_read(&self.viewers).len()
    }

    #[cfg(test)]
    fn domain_count_for(&self, principal_hash: &str) -> usize {
        rw_read(&self.viewers)
            .get(principal_hash)
            .map_or(0, |s| s.domains.len())
    }
}

/// Visibility audience for a domain-scoped SSE `domain_rev` frame (`Public` > `OwnerOnly` > `Private`).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum DeltaVisibility {
    #[default]
    Public,
    OwnerOnly,
    Private(String),
}

impl DeltaVisibility {
    fn allows(&self, viewer_principal: &str) -> bool {
        match self {
            Self::Public => true,
            Self::OwnerOnly => is_human_principal(viewer_principal),
            Self::Private(owner) => owner == viewer_principal,
        }
    }
}

/// Bounded in-memory sorted set of upcoming expiry deadlines (`ms` since UNIX epoch) with a single
/// lock-free `AtomicI64` fast path (`0` = empty) so pre-query `304` checks execute zero locks and
/// zero SQLite reads while `now_ms < earliest`, then trigger a single revision bump on crossing.
/// Bitmask of silent-write Store tables touched by an in-process commit so `DomainRevBackend` can
/// refresh only the touched silent-table digests (0 overhead on the 99.99% non-silent commits).
pub(super) const SILENT_MASK_READ_MARKERS: u8 = 1 << 0;
pub(super) const SILENT_MASK_PLUGINS: u8 = 1 << 1;
pub(super) const SILENT_MASK_MODELS: u8 = 1 << 2;
pub(super) const SILENT_MASK_QUOTA: u8 = 1 << 3;
pub(super) const SILENT_MASK_SKILLS: u8 = 1 << 4;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SilentTableDigests {
    pub(super) plugins: Option<(bool, u64)>,
    pub(super) models: u64,
    pub(super) quota: u64,
    pub(super) skills: u64,
}

/// Coalesced revision bump frame emitted over SSE `event: domain_rev`.
#[derive(Debug, Clone)]
pub(crate) struct DomainRevDelta {
    pub(crate) store_id: String,
    pub(crate) store_uid: String,
    pub(crate) seq: u64,
    pub(crate) revs: BTreeMap<String, u64>,
    /// When `Some((principal_hash, domain_revs))`, frame is viewer-scoped and MUST only be emitted
    /// to SSE subscribers whose viewer principal hashes to `principal_hash`.
    pub(crate) viewer: Option<(String, BTreeMap<String, u64>)>,
    pub(crate) resync: bool,
    pub(crate) owner_only: bool,
    pub(crate) private_owner: Option<String>,
}

impl DomainRevDelta {
    fn from_visibility(
        store_id: String,
        store_uid: String,
        seq: u64,
        revs: BTreeMap<String, u64>,
        vis: DeltaVisibility,
    ) -> Self {
        let (owner_only, private_owner) = match vis {
            DeltaVisibility::Public => (false, None),
            DeltaVisibility::OwnerOnly => (true, None),
            DeltaVisibility::Private(owner) => (false, Some(owner)),
        };
        Self {
            store_id,
            store_uid,
            seq,
            revs,
            viewer: None,
            resync: false,
            owner_only,
            private_owner,
        }
    }

    fn visibility(&self) -> DeltaVisibility {
        if let Some(ref owner) = self.private_owner {
            DeltaVisibility::Private(owner.clone())
        } else if self.owner_only {
            DeltaVisibility::OwnerOnly
        } else {
            DeltaVisibility::Public
        }
    }

    /// Serializes the SSE `event: domain_rev` JSON payload if visible to `(viewer_principal, viewer_hash)`.
    pub(crate) fn to_sse_json_for(
        &self,
        viewer_principal: &str,
        viewer_hash: &str,
    ) -> Option<String> {
        if let Some((ref target_hash, ref vrevs)) = self.viewer {
            if target_hash != viewer_hash || vrevs.is_empty() {
                return None;
            }
            let mut obj = serde_json::Map::with_capacity(5);
            obj.insert("store_id".into(), json!(self.store_id));
            obj.insert("store_uid".into(), json!(self.store_uid));
            if self.seq > 0 {
                obj.insert("as_of_seq".into(), json!(self.seq));
            }
            obj.insert("viewer".into(), json!(target_hash));
            obj.insert("viewer_revs".into(), json!(vrevs));
            return serde_json::to_string(&Value::Object(obj)).ok();
        }
        if self.revs.is_empty() && !self.resync {
            return None;
        }
        if !self.visibility().allows(viewer_principal) {
            return None;
        }
        let mut obj = serde_json::Map::with_capacity(5);
        obj.insert("store_id".into(), json!(self.store_id));
        obj.insert("store_uid".into(), json!(self.store_uid));
        obj.insert("as_of_seq".into(), json!(self.seq));
        obj.insert("revs".into(), json!(self.revs));
        if self.resync {
            obj.insert("resync".into(), Value::Bool(true));
        }
        serde_json::to_string(&Value::Object(obj)).ok()
    }
}

#[derive(Debug, Clone)]
struct AgentTrackEntry {
    status_digest: u64,
    active_refs: BTreeSet<String>,
    last_heartbeat_ms: Option<i64>,
    ephemeral: bool,
    marked_stale: bool,
    marked_retired: bool,
    order: u64,
}

/// Exact stale deadline matching `eval_actor_liveness`: `age_secs > stale_secs` iff
/// `(now_ms - last_ms) / 1000 >= stale_secs + 1` iff `now_ms >= last_ms + (stale_secs + 1) * 1000`.
fn agent_stale_at_ms(last_ms: i64, stale_secs: u64) -> Option<i64> {
    if last_ms <= 0 {
        return None;
    }
    let delta_u = stale_secs.checked_add(1)?.checked_mul(1_000)?;
    let delta = i64::try_from(delta_u).ok()?;
    last_ms.checked_add(delta)
}

/// Ephemeral idle-retire deadline matching `classify_actor_lifecycle`:
/// `stale && age_secs >= stale_secs.max(300)`.
fn agent_ephemeral_retire_at_ms(last_ms: i64, stale_secs: u64) -> Option<i64> {
    if last_ms <= 0 {
        return None;
    }
    let ttl_secs = stale_secs.max(300).max(stale_secs.checked_add(1)?);
    let delta = i64::try_from(ttl_secs.checked_mul(1_000)?).ok()?;
    last_ms.checked_add(delta)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskTrackEntry {
    owner_hash: u64,
    review_hash: u64,
    ask_hash: u64,
    has_waiting: bool,
    has_inbox_presence: bool,
    order: u64,
}

#[derive(Debug, Clone)]
struct MsgTrackEntry {
    channels: BTreeSet<String>,
    explicit_channel: bool,
    reply_root: Option<String>,
    has_waiting: bool,
    order: u64,
}

#[derive(Debug, Clone)]
struct ConfigStamps {
    main_path: Option<PathBuf>,
    main: ConfigFileStamp,
    bundle_path: Option<PathBuf>,
    bundle: Option<ConfigFileStamp>,
    user_path: Option<PathBuf>,
    user: Option<ConfigFileStamp>,
}

impl Default for ConfigStamps {
    fn default() -> Self {
        Self {
            main_path: None,
            main: config_content_stamp(None),
            bundle_path: None,
            bundle: None,
            user_path: None,
            user: None,
        }
    }
}

impl PartialEq for ConfigStamps {
    fn eq(&self, other: &Self) -> bool {
        self.main == other.main && self.bundle == other.bundle && self.user == other.user
    }
}
impl Eq for ConfigStamps {}

impl ConfigStamps {
    fn capture(cfg: &ServerConfig) -> Self {
        let main_path = cfg.config_path.clone();
        let main = config_content_stamp(main_path.as_deref());
        let paths = resolve_settings_paths(cfg);
        let bundle_path = paths
            .bundle_path
            .filter(|p| main_path.as_deref() != Some(p.as_path()));
        let bundle = bundle_path
            .as_deref()
            .map(|p| config_content_stamp(Some(p)));
        let user_path = paths.user_path.filter(|p| {
            main_path.as_deref() != Some(p.as_path())
                && bundle_path.as_deref() != Some(p.as_path())
        });
        let user = user_path.as_deref().map(|p| config_content_stamp(Some(p)));
        Self {
            main_path,
            main,
            bundle_path,
            bundle,
            user_path,
            user,
        }
    }
}

/// Cheap metadata-only (`len`, `mtime_ns`) fingerprint of config paths so pre-query `304` never
/// reads or hashes TOML files when untouched on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ConfigMetaStamp {
    main: Option<(u64, u128)>,
    bundle: Option<(u64, u128)>,
    user: Option<(u64, u128)>,
}

fn path_meta_stamp(p: Option<&Path>) -> Option<(u64, u128)> {
    let md = std::fs::metadata(p?).ok()?;
    let ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((md.len(), ns))
}

impl ConfigMetaStamp {
    fn capture(paths: &ConfigStamps) -> Self {
        Self {
            main: path_meta_stamp(paths.main_path.as_deref()),
            bundle: path_meta_stamp(paths.bundle_path.as_deref()),
            user: path_meta_stamp(paths.user_path.as_deref()),
        }
    }
}

#[derive(Default)]
struct ClassifierState {
    store_uid: String,
    schema_version: u64,
    applied_seq: u64,
    events_floor_seq: u64,
    seeded: bool,
    last_db_stamp: DbFileStamp,
    last_telemetry_stamp: DbFileStamp,
    last_cfg_meta: ConfigMetaStamp,
    last_cfg_content: ConfigStamps,
    cfg_initialized: bool,
    last_silent: SilentTableDigests,
    last_read_markers: HashMap<String, (String, String, u64)>,
    stale_after_secs: Option<u64>,
    plugin_runtime_states: HashMap<String, String>,
    registered_plugin_channels: BTreeSet<String>,
    registered_user_channels: BTreeSet<String>,
    channel_nodes: HashMap<String, String>,
    agents: HashMap<String, AgentTrackEntry>,
    watched_stalled_actors: BTreeSet<String>,
    tasks: HashMap<String, TaskTrackEntry>,
    messages: HashMap<String, MsgTrackEntry>,
    track_clock: u64,
}

impl ClassifierState {
    fn next_order(&mut self) -> u64 {
        self.track_clock = self.track_clock.saturating_add(1);
        self.track_clock
    }

    fn is_registered_channel(&self, ch: &str) -> bool {
        self.registered_plugin_channels.contains(ch) || self.registered_user_channels.contains(ch)
    }

    fn clear_entity_maps(&mut self) {
        self.agents.clear();
        self.tasks.clear();
        self.messages.clear();
        self.channel_nodes.clear();
        self.registered_plugin_channels.clear();
        self.registered_user_channels.clear();
        self.plugin_runtime_states.clear();
    }

    /// Recomputes the earliest upcoming agent liveness/retire deadline across tracked agents,
    /// marking any newly-crossed agents in place when `apply_now` is set. Returns `(any_flipped, next_ms)`.
    fn advance_agent_deadlines(&mut self, stale_secs: u64, now_ms: i64, apply_now: bool) -> (bool, i64) {
        self.stale_after_secs = Some(stale_secs);
        if stale_secs == 0 {
            return (false, 0);
        }
        let mut flipped = false;
        let mut earliest: Option<i64> = None;
        let mut note = |cand: i64| {
            earliest = Some(earliest.map_or(cand, |cur| cur.min(cand)));
        };
        for ag in self.agents.values_mut() {
            let Some(last_ms) = ag.last_heartbeat_ms else {
                continue;
            };
            if !ag.marked_stale {
                if let Some(stale_at) = agent_stale_at_ms(last_ms, stale_secs) {
                    if now_ms >= stale_at {
                        ag.marked_stale = true;
                        if apply_now {
                            flipped = true;
                        }
                    } else {
                        note(stale_at);
                        continue;
                    }
                }
            }
            if ag.ephemeral && !ag.marked_retired {
                if let Some(retire_at) = agent_ephemeral_retire_at_ms(last_ms, stale_secs) {
                    if now_ms >= retire_at {
                        ag.marked_retired = true;
                        if apply_now {
                            flipped = true;
                        }
                    } else {
                        note(retire_at);
                    }
                }
            }
        }
        (flipped, earliest.unwrap_or(0))
    }
}

#[derive(Default)]
struct PendingBumps {
    core: BTreeSet<CoreDomain>,
    feeds: BTreeSet<String>,
    threads: BTreeSet<String>,
    plugins: BTreeSet<(String, String)>,
    viewer: BTreeMap<String, BTreeSet<String>>,
    /// Per-domain set of event visibilities that bumped that domain in the current batch so public,
    /// owner-only, and per-owner private events never cross-leak or suppress each other.
    domain_vis: BTreeMap<String, BTreeSet<DeltaVisibility>>,
    cur_vis: DeltaVisibility,
    channel_registry: bool,
    plugins_gate: bool,
    blob_fs_sync: bool,
    stalled_actor: bool,
    agents_touched: bool,
}

impl PendingBumps {
    fn is_empty(&self) -> bool {
        self.core.is_empty()
            && self.feeds.is_empty()
            && self.threads.is_empty()
            && self.plugins.is_empty()
            && self.viewer.is_empty()
            && !self.channel_registry
            && !self.plugins_gate
            && !self.blob_fs_sync
            && !self.stalled_actor
    }

    fn set_event_vis(&mut self, vis: DeltaVisibility) {
        self.cur_vis = vis;
    }

    fn record_vis(&mut self, domain_key: String) {
        let set = self.domain_vis.entry(domain_key).or_default();
        if !set.contains(&DeltaVisibility::Public) {
            if matches!(self.cur_vis, DeltaVisibility::Public) {
                set.clear();
            }
            set.insert(self.cur_vis.clone());
        }
    }

    fn add_core(&mut self, d: CoreDomain) {
        self.core.insert(d);
        self.record_vis(d.as_str().to_string());
    }

    fn add_config_bundle(&mut self) {
        for d in [
            CoreDomain::Settings,
            CoreDomain::Models,
            CoreDomain::Shell,
            CoreDomain::Plugins,
        ] {
            self.add_core(d);
        }
        self.plugins_gate = true;
    }

    fn add_feed(&mut self, ch: &str) {
        let norm = normalize_requested_channel(ch);
        let c = if norm.is_empty() { MAIN_CHANNEL.to_string() } else { norm };
        self.record_vis(format!("feed:{c}"));
        self.feeds.insert(c);
    }

    fn add_thread(&mut self, root: &str) {
        let clean = strip_node_prefix(root.trim());
        if !clean.is_empty() {
            self.record_vis(format!("thread:{clean}"));
            self.threads.insert(clean.to_string());
        }
    }

    fn add_plugin_scope(&mut self, name: &str, scope: &str) {
        let (n, s) = (name.trim(), scope.trim());
        if !n.is_empty() && !s.is_empty() {
            self.record_vis(format!("plugin:{n}:{s}"));
            self.plugins.insert((n.to_string(), s.to_string()));
        }
    }

    fn add_viewer(&mut self, principal: &str, domain: impl Into<String>) {
        let p = principal.trim();
        if p.is_empty() {
            return;
        }
        let ph = viewer_principal_hash(p);
        self.viewer.entry(ph).or_default().insert(domain.into());
    }
}

/// Fast lock-free snapshot of a store's sync coordinates for `O(1)` ETag assembly.
#[derive(Debug, Clone, Default)]
pub(crate) struct RevStoreMeta {
    pub(crate) store_uid: String,
    pub(crate) schema_version: u64,
    pub(crate) head_seq: u64,
}

/// Atomic domain & viewer-overlay revision table for a single mounted [`Store`].
pub(crate) struct DomainRevTable {
    store_id: String,
    store_path: PathBuf,
    is_file_backed: bool,
    core: [AtomicU64; CoreDomain::COUNT],
    feeds: ScopedRevMap,
    threads: ScopedRevMap,
    plugin_scopes: ScopedRevMap,
    viewers: ViewerRevMap,
    channel_registry_rev: AtomicU64,
    plugins_gate_rev: AtomicU64,
    stalled_actor_rev: AtomicU64,
    schema_version: AtomicU64,
    /// Incremented on destructive DDL (`drop_table`) and out-of-process `schema_version` /
    /// compaction / UID resets, but NOT on additive in-process `ensure_table` of unrelated tables.
    ddl_reset_gen: AtomicU64,
    head_seq: AtomicU64,
    fast_uid: RwLock<String>,
    fast_db_stamp: RwLock<DbFileStamp>,
    fast_tel_stamp: RwLock<DbFileStamp>,
    fast_blobs_stamp: RwLock<Option<u128>>,
    fast_cfg_meta: RwLock<Option<ConfigMetaStamp>>,
    fast_channels: RwLock<BTreeSet<String>>,
    state: Mutex<ClassifierState>,
    reconcile_gate: Mutex<()>,
    unwrapped_sub: Mutex<Option<StoreSubscription>>,
    /// Latched high-water `head_seq` observed across `unwrapped_sub` drains so concurrent readers
    /// on non-file-backed (`:memory:` / remote) stores never observe an empty channel and treat an
    /// unreconciled commit as fresh before `reconcile_store_sync` advances `head_seq`.
    unwrapped_max_seq: AtomicU64,
    next_agent_stale_ms: AtomicI64,
    /// `u64::MAX` sentinel until initialized against a `ServerConfig::stale_after_secs`.
    agent_stale_cfg_secs: AtomicU64,
    tx: broadcast::Sender<DomainRevDelta>,
    prequery_304_hits: AtomicU64,
    reconcile_runs: AtomicU64,
}

impl DomainRevTable {
    pub(crate) fn new(
        store_id: impl Into<String>,
        store_path: PathBuf,
        tx: broadcast::Sender<DomainRevDelta>,
    ) -> Self {
        Self::with_viewer_caps(
            store_id,
            store_path,
            tx,
            MAX_VIEWER_PRINCIPALS,
            MAX_DOMAINS_PER_VIEWER,
        )
    }

    pub(crate) fn with_viewer_caps(
        store_id: impl Into<String>,
        store_path: PathBuf,
        tx: broadcast::Sender<DomainRevDelta>,
        viewer_principal_cap: usize,
        viewer_domain_cap: usize,
    ) -> Self {
        let raw = store_path.to_string_lossy();
        let trimmed = raw.trim();
        let is_file_backed =
            !trimmed.is_empty() && !is_memory_target(trimmed) && !is_remote_store_target(trimmed);
        Self {
            store_id: store_id.into(),
            store_path,
            is_file_backed,
            core: std::array::from_fn(|_| AtomicU64::new(0)),
            feeds: ScopedRevMap::new(MAX_FEED_SCOPES),
            threads: ScopedRevMap::new(MAX_THREAD_SCOPES),
            plugin_scopes: ScopedRevMap::new(MAX_PLUGIN_SCOPES),
            viewers: ViewerRevMap::with_caps(viewer_principal_cap, viewer_domain_cap),
            channel_registry_rev: AtomicU64::new(0),
            plugins_gate_rev: AtomicU64::new(0),
            stalled_actor_rev: AtomicU64::new(0),
            schema_version: AtomicU64::new(0),
            ddl_reset_gen: AtomicU64::new(0),
            head_seq: AtomicU64::new(0),
            fast_uid: RwLock::new(String::new()),
            fast_db_stamp: RwLock::new(None),
            fast_tel_stamp: RwLock::new(None),
            fast_blobs_stamp: RwLock::new(None),
            fast_cfg_meta: RwLock::new(None),
            fast_channels: RwLock::new(BTreeSet::new()),
            state: Mutex::new(ClassifierState::default()),
            reconcile_gate: Mutex::new(()),
            unwrapped_sub: Mutex::new(None),
            unwrapped_max_seq: AtomicU64::new(0),
            next_agent_stale_ms: AtomicI64::new(0),
            agent_stale_cfg_secs: AtomicU64::new(u64::MAX),
            tx,
            prequery_304_hits: AtomicU64::new(0),
            reconcile_runs: AtomicU64::new(0),
        }
    }

    /// Creates a standalone table with its own internal broadcast channel (useful for unit tests
    /// and isolated single-store setups).
    #[cfg(test)]
    pub(crate) fn standalone(store_id: impl Into<String>, store_path: PathBuf) -> Arc<Self> {
        let (tx, _) = broadcast::channel(REV_BROADCAST_CAP);
        Arc::new(Self::new(store_id, store_path, tx))
    }

    pub(crate) fn store_id(&self) -> &str {
        &self.store_id
    }

    pub(crate) fn store_path(&self) -> &Path {
        &self.store_path
    }

    /// Lock-free read of a core domain revision.
    pub(crate) fn core_rev(&self, domain: CoreDomain) -> u64 {
        self.core[domain as usize].load(Ordering::Acquire)
    }

    /// Lock-free / shared-read lookup of any canonical domain key (`tasks`, `feed:<c>`,
    /// `thread:<r>`, `plugin:<name>:<scope>`, or `viewer:<principal_hash>:<domain>`).
    pub(crate) fn domain_rev(&self, domain: &str) -> u64 {
        if let Some(cd) = CoreDomain::parse(domain) {
            return self.core_rev(cd);
        }
        if let Some(ch) = domain.strip_prefix("feed:") {
            let norm = normalize_requested_channel(ch);
            let key = if norm.is_empty() { MAIN_CHANNEL } else { norm.as_str() };
            return self.feeds.get(key);
        }
        if let Some(root) = domain.strip_prefix("thread:") {
            return self.threads.get(strip_node_prefix(root.trim()));
        }
        if let Some(rest) = domain.strip_prefix("plugin:") {
            return self.plugin_scopes.get(rest.trim());
        }
        if let Some(rest) = domain.strip_prefix("viewer:") {
            if let Some((ph, dom)) = rest.split_once(':') {
                return self.viewers.get(ph, dom);
            }
        }
        0
    }

    /// Returns the viewer-scoped overlay revision `viewer:<principal_hash>:<domain>` (default `0`).
    pub(crate) fn viewer_rev_by_hash(&self, principal_hash: &str, domain: &str) -> u64 {
        self.viewers.get(principal_hash, domain)
    }

    /// Returns the viewer-scoped overlay revision for `principal` on `domain` (default `0`).
    pub(crate) fn viewer_rev(&self, principal: &str, domain: &str) -> u64 {
        let ph = viewer_principal_hash(principal);
        self.viewers.get(&ph, domain)
    }

    /// Composite viewer overlay revision summed over `domains` (monotonic since every component is
    /// monotonically non-decreasing).
    pub(crate) fn viewer_rev_sum_by_hash(&self, principal_hash: &str, domains: &[&str]) -> u64 {
        domains
            .iter()
            .fold(0u64, |acc, d| acc.saturating_add(self.viewers.get(principal_hash, d)))
    }

    /// Snapshot of non-zero viewer overlay revisions for `principal_hash`.
    pub(crate) fn viewer_revs_snapshot(&self, principal_hash: &str) -> BTreeMap<String, u64> {
        self.viewers.snapshot(principal_hash)
    }

    /// Snapshot of core domain revisions plus optional extra scoped domains (e.g. `feed:<ch>`).
    pub(crate) fn domain_revs_snapshot(&self, extra_scopes: &[&str]) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for cd in CoreDomain::BOOT_DOMAINS {
            out.insert(cd.as_str().to_string(), self.core_rev(*cd));
        }
        for scope in extra_scopes {
            if !scope.is_empty() && !out.contains_key(*scope) {
                out.insert((*scope).to_string(), self.domain_rev(scope));
            }
        }
        out
    }

    pub(crate) fn channel_registry_rev(&self) -> u64 {
        self.channel_registry_rev.load(Ordering::Acquire)
    }

    pub(crate) fn plugins_gate_rev(&self) -> u64 {
        self.plugins_gate_rev.load(Ordering::Acquire)
    }

    fn capture_blobs_stamp(&self) -> Option<u128> {
        if !self.is_file_backed {
            return None;
        }
        let dir = self.store_path.parent()?.join("blobs");
        let meta = std::fs::metadata(&dir).ok()?;
        let ns = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some(ns ^ ((meta.len() as u128) << 64))
    }

    /// Detects unlogged on-disk blob deletions (`store.file_delete("blobs/...")` or external `rm`)
    /// without touching SQLite: normal `POST /api/attachments` blob uploads record the new `blobs/`
    /// dir mtime alongside their owner-scoped `viewer:<owner>:attachments` bump (leaving other
    /// viewers' `304` ETags untouched), whereas an unlogged `blobs/` dir mutation bumps global
    /// `CoreDomain::Attachments` once so deleted blobs never stay hidden behind a stale `304`.
    pub(crate) fn reconcile_blobs_fs(&self) {
        if !self.is_file_backed {
            return;
        }
        let cur = self.capture_blobs_stamp();
        if *rw_read(&self.fast_blobs_stamp) == cur {
            return;
        }
        let deltas = {
            let mut guard = rw_write(&self.fast_blobs_stamp);
            if *guard == cur {
                return;
            }
            *guard = cur;
            drop(guard);
            let mut bumps = PendingBumps::default();
            bumps.add_core(CoreDomain::Attachments);
            let st = lock_or_recover(&self.state);
            self.commit_bumps(bumps, &st.store_uid, st.applied_seq)
        };
        self.publish_deltas(deltas);
    }

    /// Fast inline (`O(1)`, zero SQLite / zero `blocking`) reconciliation when ONLY sibling
    /// `telemetry.db` changed and the primary Store + `config.toml` remain in-memory fresh.
    pub(crate) fn try_reconcile_telemetry_only(&self, check_cfg: bool) -> bool {
        if !self.is_file_backed || !self.is_in_memory_fresh(false, check_cfg) {
            return false;
        }
        let cur_tel = self.capture_tel_stamp();
        if *rw_read(&self.fast_tel_stamp) == cur_tel {
            return true;
        }
        let deltas = {
            let mut st = lock_or_recover(&self.state);
            if !st.seeded {
                return false;
            }
            if st.last_telemetry_stamp == cur_tel {
                *rw_write(&self.fast_tel_stamp) = cur_tel;
                return true;
            }
            st.last_telemetry_stamp = cur_tel;
            let mut bumps = PendingBumps::default();
            bumps.add_core(CoreDomain::Quota);
            let (uid, seq) = (st.store_uid.clone(), st.applied_seq);
            let deltas = self.commit_bumps(bumps, &uid, seq);
            *rw_write(&self.fast_tel_stamp) = cur_tel;
            deltas
        };
        self.publish_deltas(deltas);
        true
    }

    pub(crate) fn stalled_actor_rev(&self) -> u64 {
        self.stalled_actor_rev.load(Ordering::Acquire)
    }

    pub(crate) fn record_prequery_304_hit(&self) {
        self.prequery_304_hits.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn viewer_principal_count(&self) -> usize {
        self.viewers.principal_count()
    }

    #[cfg(test)]
    pub(crate) fn viewer_domain_count(&self, principal: &str) -> usize {
        self.viewers.domain_count_for(&viewer_principal_hash(principal))
    }

    pub(crate) fn ddl_reset_gen(&self) -> u64 {
        self.ddl_reset_gen.load(Ordering::Acquire)
    }

    /// Lock-free snapshot of `(store_uid, schema_version, head_seq)`.
    pub(crate) fn meta_snapshot(&self) -> RevStoreMeta {
        RevStoreMeta {
            store_uid: rw_read(&self.fast_uid).clone(),
            schema_version: self.schema_version.load(Ordering::Acquire),
            head_seq: self.head_seq.load(Ordering::Acquire),
        }
    }

    /// Resolves the effective feed channel using the cached in-memory channel registry (`0` DB
    /// hits), matching `api_feed::resolve_effective_feed_channel`.
    pub(crate) fn resolve_effective_channel(&self, requested: &str) -> String {
        let norm = normalize_requested_channel(requested);
        if norm.is_empty() || norm == MAIN_CHANNEL {
            return MAIN_CHANNEL.to_string();
        }
        if rw_read(&self.fast_channels).contains(&norm) {
            norm
        } else {
            MAIN_CHANNEL.to_string()
        }
    }

    /// Updates watched stalled-task actor IDs from `TasksReadCache` so non-heartbeat tool/turn
    /// updates on stalled actors invalidate `GET /api/tasks` without polluting `tasks` on normal
    /// agent activity or heartbeats.
    /// Merges watched stalled-task actor IDs from `TasksReadCache` (cleared when `tasks` next
    /// rebuilds with `reset = true` and bounded to 256 actors) so filtered sub-queries cannot
    /// erase stalled actors watched by sibling `/api/tasks` or `/api/tasks/summary` entries.
    pub(crate) fn set_watched_stalled_actors(&self, ids: impl IntoIterator<Item = String>) {
        let mut st = lock_or_recover(&self.state);
        for id in ids {
            if id.starts_with("agent:") {
                if st.watched_stalled_actors.len() >= 256
                    && !st.watched_stalled_actors.contains(&id)
                {
                    st.watched_stalled_actors.clear();
                }
                st.watched_stalled_actors.insert(id);
            }
        }
    }

    /// Returns `true` when the `plugins` registry table is already present and non-empty (so
    /// `GET /api/boot` can run one-time plugin seeding before snapshotting pre-read revisions).
    pub(crate) fn plugins_table_seeded(&self) -> bool {
        let st = lock_or_recover(&self.state);
        matches!(st.last_silent.plugins, Some((true, _)))
    }

    /// Lock-free `(table_ptr, plugins_gate_rev, settings_rev, ddl_reset_gen)` tuple fencing cached
    /// plugin relay configs (`views_rpc`, `diff_rpc`) without touching SQLite on unrelated commits.
    pub(crate) fn plugin_cfg_fence(&self) -> (usize, u64, u64, u64) {
        (
            std::ptr::from_ref(self) as usize,
            self.plugins_gate_rev.load(Ordering::Acquire),
            self.core_rev(CoreDomain::Settings),
            self.ddl_reset_gen.load(Ordering::Acquire),
        )
    }

    /// Checks earliest non-stale/non-retired agent deadline in `O(1)` (`0` locks and `0` SQLite
    /// reads while `now_ms < deadline`), advancing `agents` once on crossing.
    pub(crate) fn tick_agent_stale_deadline(&self, stale_secs: u64, now_ms: i64) {
        let prev_cfg = self.agent_stale_cfg_secs.load(Ordering::Acquire);
        let dl = self.next_agent_stale_ms.load(Ordering::Acquire);
        if prev_cfg == stale_secs && (stale_secs == 0 || dl <= 0 || now_ms < dl) {
            return;
        }
        let deltas = {
            let mut st = lock_or_recover(&self.state);
            let apply_now = st.stale_after_secs.is_some();
            let (flipped, next_ms) = st.advance_agent_deadlines(stale_secs, now_ms, apply_now);
            self.next_agent_stale_ms.store(next_ms, Ordering::Release);
            self.agent_stale_cfg_secs
                .store(stale_secs, Ordering::Release);
            if flipped {
                let mut bumps = PendingBumps::default();
                bumps.add_core(CoreDomain::Agents);
                if !st.watched_stalled_actors.is_empty() {
                    bumps.stalled_actor = true;
                }
                let (uid, seq) = (st.store_uid.clone(), st.applied_seq);
                self.commit_bumps(bumps, &uid, seq)
            } else {
                Vec::new()
            }
        };
        self.publish_deltas(deltas);
    }

    fn refresh_agent_deadline_locked(&self, st: &mut ClassifierState, now_ms: i64) -> bool {
        let Some(stale_secs) = st.stale_after_secs else {
            return false;
        };
        let (flipped, next_ms) = st.advance_agent_deadlines(stale_secs, now_ms, true);
        self.next_agent_stale_ms.store(next_ms, Ordering::Release);
        self.agent_stale_cfg_secs
            .store(stale_secs, Ordering::Release);
        flipped
    }

    /// Seeds initial metadata, channel registry, agent status digests, and watched baseline from
    /// `store`, and attaches a live subscription so unwrapped in-memory/RPC commits are detected.
    pub(crate) fn seed_from_store_sync(&self, store: &Store, cfg: Option<&ServerConfig>) {
        if let Ok(sub) = store.subscribe_all() {
            *lock_or_recover(&self.unwrapped_sub) = Some(sub);
        }
        let pre_db = self.capture_db_stamp();
        let pre_tel = self.capture_tel_stamp();
        let Ok(meta) = store.sync_meta() else {
            return;
        };
        let silent = snapshot_silent_digests(store, self.is_file_backed);
        let read_markers = snapshot_read_markers(store);
        let plugin_chs = list_registered_plugin_channels(store).unwrap_or_default();
        let user_chs = list_registered_user_channels(store).unwrap_or_default();
        let agents = store
            .node_query(NodeQuery {
                any_tags: vec![TAG_AGENT.into()],
                limit: Some(MAX_TRACKED_AGENTS),
                ..Default::default()
            })
            .unwrap_or_default();
        let tasks = store
            .node_query(NodeQuery {
                any_tags: vec![TAG_TASK.into(), TAG_GOAL.into()],
                limit: Some(MAX_TRACKED_TASKS),
                ..Default::default()
            })
            .unwrap_or_default();

        let mut st = lock_or_recover(&self.state);
        st.store_uid = meta.store_uid.clone();
        st.schema_version = meta.schema_version;
        st.applied_seq = meta.head_seq;
        st.events_floor_seq = meta.events_floor_seq;
        st.seeded = true;
        st.last_db_stamp = pre_db;
        st.last_telemetry_stamp = pre_tel;
        st.last_silent = silent;
        st.last_read_markers = read_markers;
        if let Some(c) = cfg {
            let cs = ConfigStamps::capture(c);
            let cm = ConfigMetaStamp::capture(&cs);
            st.last_cfg_meta = cm.clone();
            st.last_cfg_content = cs;
            st.cfg_initialized = true;
            *rw_write(&self.fast_cfg_meta) = Some(cm);
        }
        st.registered_plugin_channels.clear();
        st.registered_user_channels.clear();
        st.channel_nodes.clear();
        for rc in plugin_chs {
            st.registered_plugin_channels.insert(rc.id);
        }
        for uc in user_chs {
            st.registered_user_channels.insert(uc.id);
        }
        for node in agents {
            if !node.deleted && st.agents.len() < MAX_TRACKED_AGENTS {
                let order = st.next_order();
                let entry = build_agent_track(
                    &node.id,
                    &node.tags,
                    Some(&node.body),
                    node.updated_at,
                    order,
                );
                st.agents.insert(node.id, entry);
            }
        }
        if let Some(stale_secs) = cfg.map(|c| c.stale_after_secs) {
            let (_, next_ms) = st.advance_agent_deadlines(stale_secs, epoch_now_ms(), false);
            self.next_agent_stale_ms.store(next_ms, Ordering::Release);
            self.agent_stale_cfg_secs
                .store(stale_secs, Ordering::Release);
        }
        for node in tasks {
            if !node.deleted && st.tasks.len() < MAX_TRACKED_TASKS {
                let order = st.next_order();
                let entry = build_task_track(&node.tags, Some(&node.body), order);
                st.tasks.insert(node.id, entry);
            }
        }
        self.sync_fast_mirrors(&st);
        *rw_write(&self.fast_blobs_stamp) = self.capture_blobs_stamp();
    }

    fn sync_fast_mirrors(&self, st: &ClassifierState) {
        self.head_seq.store(st.applied_seq, Ordering::Release);
        self.schema_version.store(st.schema_version, Ordering::Release);
        {
            let mut uid = rw_write(&self.fast_uid);
            if *uid != st.store_uid {
                *uid = st.store_uid.clone();
            }
        }
        *rw_write(&self.fast_db_stamp) = st.last_db_stamp;
        *rw_write(&self.fast_tel_stamp) = st.last_telemetry_stamp;
        let mut union = st.registered_plugin_channels.clone();
        union.extend(st.registered_user_channels.iter().cloned());
        *rw_write(&self.fast_channels) = union;
    }

    fn capture_db_stamp(&self) -> DbFileStamp {
        if self.is_file_backed {
            db_file_stamp(&self.store_path)
        } else {
            None
        }
    }

    fn capture_tel_stamp(&self) -> DbFileStamp {
        if self.is_file_backed {
            telemetry_db_stamp(&self.store_path)
        } else {
            None
        }
    }

    /// Returns `true` when zero out-of-process SQLite changes or unwrapped push notifications are
    /// pending (performing zero SQLite or RPC calls — at most local `stat` metadata checks).
    pub(crate) fn is_in_memory_fresh(&self, check_telemetry: bool, check_cfg: bool) -> bool {
        if rw_read(&self.fast_uid).is_empty() {
            return false;
        }
        if self.is_file_backed {
            let cur_db = db_file_stamp(&self.store_path);
            let known_db = *rw_read(&self.fast_db_stamp);
            if known_db.is_none() || cur_db != known_db {
                return false;
            }
            if check_telemetry && telemetry_db_stamp(&self.store_path) != *rw_read(&self.fast_tel_stamp)
            {
                return false;
            }
        } else {
            // Drain any notifications on `unwrapped_sub` into the latched `unwrapped_max_seq` so
            // concurrent callers never observe an empty channel before `reconcile_store_sync`
            // finishes advancing `head_seq`.
            let applied = self.head_seq.load(Ordering::Acquire);
            {
                let mut sub_g = lock_or_recover(&self.unwrapped_sub);
                if let Some(ref mut sub) = *sub_g {
                    let mut max_seen = 0u64;
                    while let Some(n) = sub.try_recv() {
                        max_seen = max_seen.max(n.head_seq);
                    }
                    if max_seen > 0 {
                        self.unwrapped_max_seq.fetch_max(max_seen, Ordering::AcqRel);
                    }
                }
            }
            if self.unwrapped_max_seq.load(Ordering::Acquire) > applied {
                return false;
            }
        }
        if check_cfg {
            let cfg_ok = {
                let fm = rw_read(&self.fast_cfg_meta).clone();
                fm.as_ref().is_some_and(|prev| {
                    let st = lock_or_recover(&self.state);
                    st.cfg_initialized && ConfigMetaStamp::capture(&st.last_cfg_content) == *prev
                })
            };
            if !cfg_ok {
                return false;
            }
        }
        true
    }

    /// Explicitly bumps `settings` + `models` + `shell` (+ `plugins`) after a config/plugin write
    /// and emits a coalesced `domain_rev` SSE frame.
    pub(crate) fn bump_config_and_plugins(&self, cfg: Option<&ServerConfig>) {
        let mut bumps = PendingBumps::default();
        bumps.add_config_bundle();
        let deltas = {
            let mut st = lock_or_recover(&self.state);
            let captured = cfg.map(|c| {
                let cs = ConfigStamps::capture(c);
                let cm = ConfigMetaStamp::capture(&cs);
                (cs, cm)
            });
            let seq = st.applied_seq;
            let uid = st.store_uid.clone();
            let deltas = self.commit_bumps(bumps, &uid, seq);
            if let Some((cs, cm)) = captured {
                st.last_cfg_meta = cm.clone();
                st.last_cfg_content = cs;
                st.cfg_initialized = true;
                *rw_write(&self.fast_cfg_meta) = Some(cm);
            }
            deltas
        };
        self.publish_deltas(deltas);
    }

    /// Explicitly bumps one or more core domains (e.g. `shell` on hot-reload asset change, `quota`
    /// on observatory update, `models` on catalog refresh) and emits SSE `domain_rev`.
    pub(crate) fn bump_core_domains(&self, domains: &[CoreDomain]) {
        if domains.is_empty() {
            return;
        }
        let mut bumps = PendingBumps::default();
        for d in domains {
            bumps.add_core(*d);
        }
        let deltas = {
            let st = lock_or_recover(&self.state);
            self.commit_bumps(bumps, &st.store_uid, st.applied_seq)
        };
        self.publish_deltas(deltas);
    }

    /// Explicitly bumps a third-party / OOP plugin scope `plugin:<name>:<scope>`.
    #[cfg(test)]
    pub(crate) fn bump_plugin_domain(&self, plugin: &str, scope: &str) -> u64 {
        let mut bumps = PendingBumps::default();
        bumps.add_plugin_scope(plugin, scope);
        let deltas = {
            let st = lock_or_recover(&self.state);
            self.commit_bumps(bumps, &st.store_uid, st.applied_seq)
        };
        self.publish_deltas(deltas);
        self.domain_rev(&plugin_domain(plugin, scope))
    }

    /// Bumps viewer-local overlay revisions `viewer:<principal_hash>:<domain>` for `principal`
    /// without bumping any global domain or any other viewer's overlay, and broadcasts a
    /// viewer-filtered SSE `domain_rev` frame.
    #[cfg(test)]
    pub(crate) fn record_viewer_write<S: AsRef<str>>(
        &self,
        principal: &str,
        domains: impl IntoIterator<Item = S>,
    ) -> BTreeMap<String, u64> {
        let p = principal.trim();
        if p.is_empty() {
            return BTreeMap::new();
        }
        let ph = viewer_principal_hash(p);
        let mut bumped = BTreeMap::new();
        for raw in domains {
            let dom = canonicalize_overlay_domain(raw.as_ref());
            if !dom.is_empty() {
                let next = self.viewers.bump(&ph, &dom);
                bumped.insert(dom, next);
            }
        }
        if !bumped.is_empty() {
            let meta = self.meta_snapshot();
            let _ = self.tx.send(DomainRevDelta {
                store_id: self.store_id.clone(),
                store_uid: meta.store_uid,
                seq: meta.head_seq,
                revs: BTreeMap::new(),
                viewer: Some((ph, bumped.clone())),
                resync: false,
                owner_only: false,
                private_owner: None,
            });
        }
        bumped
    }

    /// Conservatively bumps every UI read domain (and dynamic scope floor) after a `store_uid`
    /// swap, `schema_version` migration, backward cursor jump, or event-log compaction gap.
    pub(crate) fn bump_all_read_domains(&self, new_meta: Option<&StoreSyncMeta>) {
        self.ddl_reset_gen.fetch_add(1, Ordering::AcqRel);
        let delta = {
            let mut st = lock_or_recover(&self.state);
            if let Some(m) = new_meta {
                st.store_uid = m.store_uid.clone();
                st.schema_version = m.schema_version;
                st.applied_seq = m.head_seq;
                st.events_floor_seq = m.events_floor_seq;
                st.seeded = true;
            }
            st.clear_entity_maps();
            let mut revs = BTreeMap::new();
            for cd in CoreDomain::ALL {
                let next = self.core[cd as usize]
                    .fetch_add(1, Ordering::AcqRel)
                    .saturating_add(1);
                revs.insert(cd.as_str().to_string(), next);
            }
            let _ = self.feeds.bump_all();
            let _ = self.threads.bump_all();
            self.plugins_gate_rev.fetch_add(1, Ordering::AcqRel);
            let _ = self.plugin_scopes.bump_all();
            self.channel_registry_rev.fetch_add(1, Ordering::AcqRel);
            self.stalled_actor_rev.fetch_add(1, Ordering::AcqRel);
            crate::flywheel_index::invalidate_flywheel_health(&self.store_path);
            self.sync_fast_mirrors(&st);
            *rw_write(&self.fast_blobs_stamp) = self.capture_blobs_stamp();
            DomainRevDelta {
                store_id: self.store_id.clone(),
                store_uid: st.store_uid.clone(),
                seq: st.applied_seq,
                revs,
                viewer: None,
                resync: true,
                owner_only: false,
                private_owner: None,
            }
        };
        let _ = self.tx.send(delta);
    }

    /// Directly applies a sequence of committed `StoreEvent`s (in-process hook path).
    #[cfg(test)]
    pub(crate) fn apply_events(&self, events: &[StoreEvent]) {
        if events.is_empty() {
            return;
        }
        let deltas = {
            let mut st = lock_or_recover(&self.state);
            let mut bumps = PendingBumps::default();
            for ev in events {
                if ev.seq > 0 && ev.seq <= st.applied_seq {
                    continue;
                }
                classify_event_into(&mut st, ev, &mut bumps);
                if ev.seq > st.applied_seq {
                    st.applied_seq = ev.seq;
                }
            }
            let (uid, seq) = (st.store_uid.clone(), st.applied_seq);
            let deltas = self.commit_bumps(bumps, &uid, seq);
            let mut union = st.registered_plugin_channels.clone();
            union.extend(st.registered_user_channels.iter().cloned());
            *rw_write(&self.fast_channels) = union;
            self.head_seq.store(st.applied_seq, Ordering::Release);
            deltas
        };
        self.publish_deltas(deltas);
    }

    /// Synchronous hook invoked by [`DomainRevBackend`] immediately after an in-process commit.
    fn on_in_process_commit(
        &self,
        inner: &dyn StoreBackend,
        caller: &str,
        ops: &[CommitOp],
        res: &CommitResult,
        stamps: (DbFileStamp, DbFileStamp),
    ) {
        if res.deduped {
            return;
        }
        let (pre_db, post_db) = stamps;
        let mask = silent_tracked_mask(ops);
        let refreshed_markers = (mask & SILENT_MASK_READ_MARKERS != 0)
            .then(|| snapshot_read_markers_backend(inner));
        let refreshed_silent = (mask & !SILENT_MASK_READ_MARKERS != 0)
            .then(|| snapshot_silent_digests_partial(inner, self.is_file_backed, mask));
        let deltas = {
            let mut st = lock_or_recover(&self.state);
            let mut bumps = PendingBumps::default();
            // Detect whether an out-of-process commit landed between `st.applied_seq` and the
            // first non-zero event seq of this commit.
            let first_seq = res.events.iter().map(|e| e.seq).find(|&s| s > 0);
            let gap_before = first_seq.is_some_and(|fs| st.seeded && fs > st.applied_seq.saturating_add(1));
            let stamp_continuous = !self.is_file_backed
                || (st.last_db_stamp.is_some() && pre_db == st.last_db_stamp);

            // Classify silent table ops that never appear in `res.events`.
            classify_silent_ops(&mut st, caller, ops, &mut bumps);
            if stamp_continuous && !gap_before {
                if let Some(m) = refreshed_markers {
                    st.last_read_markers = m;
                }
                if let Some(partial) = refreshed_silent {
                    apply_silent_digests_partial(&mut st.last_silent, partial, mask);
                }
            }

            if !gap_before {
                for ev in &res.events {
                    if ev.seq > 0 && ev.seq <= st.applied_seq {
                        continue;
                    }
                    classify_event_into(&mut st, ev, &mut bumps);
                    if ev.seq > st.applied_seq {
                        st.applied_seq = ev.seq;
                    }
                }
                if bumps.agents_touched && self.refresh_agent_deadline_locked(&mut st, epoch_now_ms()) {
                    bumps.set_event_vis(DeltaVisibility::Public);
                    bumps.add_core(CoreDomain::Agents);
                }
                if res.head_seq > st.applied_seq
                    && (res.events.is_empty() || first_seq.is_some())
                    && stamp_continuous
                {
                    st.applied_seq = res.head_seq;
                }
                if self.is_file_backed && !stamp_continuous {
                    // Force `reconcile_store_sync` on next check to catch external silent writes.
                    st.last_db_stamp = None;
                    *rw_write(&self.fast_db_stamp) = None;
                }
            } else {
                // Leave `applied_seq` and clear `last_db_stamp` so reconciliation drains the gap
                // plus this commit in strict `seq` order without missing the external commit.
                st.last_db_stamp = None;
                *rw_write(&self.fast_db_stamp) = None;
            }
            let ch_reg = bumps.channel_registry;
            let (uid, seq) = (st.store_uid.clone(), st.applied_seq);
            let deltas = self.commit_bumps(bumps, &uid, seq);
            if ch_reg {
                let mut union = st.registered_plugin_channels.clone();
                union.extend(st.registered_user_channels.iter().cloned());
                *rw_write(&self.fast_channels) = union;
            }
            if !gap_before {
                if self.is_file_backed && stamp_continuous {
                    st.last_db_stamp = post_db;
                    *rw_write(&self.fast_db_stamp) = post_db;
                }
                self.head_seq.store(st.applied_seq, Ordering::Release);
            }
            deltas
        };
        self.publish_deltas(deltas);
    }

    fn on_in_process_aux_write(&self, pre_db: DbFileStamp, post_db: DbFileStamp) {
        if !self.is_file_backed {
            return;
        }
        let mut st = lock_or_recover(&self.state);
        if st.last_db_stamp.is_some() && st.last_db_stamp == pre_db {
            st.last_db_stamp = post_db;
            *rw_write(&self.fast_db_stamp) = post_db;
        }
    }

    fn on_in_process_ddl(&self, inner: &dyn StoreBackend) {
        let new_schema = match inner.read(StoreRead::SyncMeta) {
            Ok(StoreReadResult::SyncMeta(m)) => Some(m),
            _ => None,
        };
        let mut st = lock_or_recover(&self.state);
        if let Some(m) = new_schema {
            if st.seeded && m.schema_version > st.schema_version {
                st.schema_version = m.schema_version;
                self.schema_version.fetch_max(m.schema_version, Ordering::AcqRel);
            }
        }
        // Intentionally leave `last_db_stamp` unchanged: no-op `ensure_table` calls preserve the
        // stamp, while advancing it to a post-call stamp would mask an external commit that landed
        // concurrently during the DDL call (causing a stale `304`).
    }

    fn on_in_process_drop_table(
        &self,
        inner: &dyn StoreBackend,
        pre_db: DbFileStamp,
        post_db: DbFileStamp,
    ) {
        let meta = match inner.read(StoreRead::SyncMeta) {
            Ok(StoreReadResult::SyncMeta(m)) => Some(m),
            _ => None,
        };
        self.bump_all_read_domains(meta.as_ref());
        let mut st = lock_or_recover(&self.state);
        if self.is_file_backed && st.last_db_stamp.is_some() && st.last_db_stamp == pre_db {
            st.last_db_stamp = post_db;
            *rw_write(&self.fast_db_stamp) = post_db;
        }
    }

    fn on_in_process_prune(&self, inner: &dyn StoreBackend, pre_db: DbFileStamp, post_db: DbFileStamp) {
        let meta = match inner.read(StoreRead::SyncMeta) {
            Ok(StoreReadResult::SyncMeta(m)) => Some(m),
            _ => None,
        };
        let mut st = lock_or_recover(&self.state);
        if let Some(m) = meta {
            st.events_floor_seq = m.events_floor_seq;
        }
        if self.is_file_backed && st.last_db_stamp.is_some() && st.last_db_stamp == pre_db {
            st.last_db_stamp = post_db;
            *rw_write(&self.fast_db_stamp) = post_db;
        }
    }

    /// Reconciles `DomainRevTable` against `store` (and optional `cfg` + sibling `telemetry.db`),
    /// advancing revisions for any out-of-process SQLite commits or conservatively bumping all read
    /// domains on `store_uid` rotation, `schema_version` change, cursor jump, or compaction gap.
    pub(crate) fn reconcile_store_sync(&self, store: &Store, cfg: Option<&ServerConfig>) {
        // Serialize slow-path reconciles so concurrent HTTP + SSE callers single-flight external
        // WAL deltas and never double-apply `force_bump_all` on the same schema/compaction step.
        let _gate = lock_or_recover(&self.reconcile_gate);
        // Re-check freshness under the gate so concurrent HTTP/SSE callers waiting behind an
        // in-flight reconcile do not repeat the full event + silent-table scan.
        if self.is_file_backed
            && (self.is_in_memory_fresh(true, cfg.is_some())
                || self.try_reconcile_telemetry_only(cfg.is_some()))
        {
            return;
        }
        self.reconcile_runs.fetch_add(1, Ordering::Relaxed);
        // Drain unwrapped push notifications into `unwrapped_max_seq` so we keep the high-water
        // mark latched until `head_seq` advances past it (and never drop notifications landing mid-run).
        {
            let mut sub_g = lock_or_recover(&self.unwrapped_sub);
            if let Some(ref mut sub) = *sub_g {
                let mut max_seen = 0u64;
                while let Some(n) = sub.try_recv() {
                    max_seen = max_seen.max(n.head_seq);
                }
                if max_seen > 0 {
                    self.unwrapped_max_seq.fetch_max(max_seen, Ordering::AcqRel);
                }
            }
        }

        // Seed on first access if not yet seeded.
        let (was_seeded, start_seq, prev_uid, prev_schema, prev_tel, prev_silent) = {
            let st = lock_or_recover(&self.state);
            (
                st.seeded,
                st.applied_seq,
                st.store_uid.clone(),
                st.schema_version,
                st.last_telemetry_stamp,
                st.last_silent,
            )
        };
        if !was_seeded {
            self.seed_from_store_sync(store, cfg);
            return;
        }

        // Reconcile on-disk config edits and sibling telemetry.db changes.
        let mut extra_bumps = PendingBumps::default();
        let cur_tel = self.capture_tel_stamp();
        let tel_changed = self.is_file_backed && cur_tel != prev_tel;
        if tel_changed {
            extra_bumps.add_core(CoreDomain::Quota);
        }
        let next_cfg = cfg.and_then(|c| {
            let (init, prev_meta, prev_content) = {
                let st = lock_or_recover(&self.state);
                (st.cfg_initialized, st.last_cfg_meta.clone(), st.last_cfg_content.clone())
            };
            let cur_meta = if init {
                ConfigMetaStamp::capture(&prev_content)
            } else {
                let cs = ConfigStamps::capture(c);
                let cm = ConfigMetaStamp::capture(&cs);
                return Some((cm, cs, false));
            };
            if cur_meta == prev_meta {
                return None;
            }
            let cs = ConfigStamps::capture(c);
            let cm = ConfigMetaStamp::capture(&cs);
            let changed = cs != prev_content;
            Some((cm, cs, changed))
        });
        if let Some((_, _, true)) = next_cfg {
            extra_bumps.add_config_bundle();
        }

        // Capture `pre_db` strictly before reading `Store` so any concurrent external write landing
        // mid-reconcile leaves `cur_db != pre_db` and triggers reconciliation on the next check.
        let pre_db = self.capture_db_stamp();
        if self.is_file_backed && pre_db.is_some() && pre_db == *rw_read(&self.fast_db_stamp) {
            // Only `config.toml` and/or sibling `telemetry.db` moved; skip SQLite/silent-table scans.
            let deltas = {
                let mut st = lock_or_recover(&self.state);
                st.last_telemetry_stamp = cur_tel;
                let (uid, seq) = (st.store_uid.clone(), st.applied_seq);
                let deltas = self.commit_bumps(extra_bumps, &uid, seq);
                if let Some((cm, cs, _)) = next_cfg {
                    st.last_cfg_meta = cm.clone();
                    st.last_cfg_content = cs;
                    st.cfg_initialized = true;
                    *rw_write(&self.fast_cfg_meta) = Some(cm);
                }
                self.sync_fast_mirrors(&st);
                deltas
            };
            self.publish_deltas(deltas);
            return;
        }
        let mut cursor = start_seq;
        let mut pages = 0usize;
        let mut collected: Vec<StoreEvent> = Vec::new();
        let final_meta: Option<StoreSyncMeta>;
        let mut force_bump_all = false;

        loop {
            let Ok(mut snap) = store.read_snapshot(vec![StoreRead::EventsSince {
                since_seq: cursor,
                limit: Some(MAX_RECONCILE_EVENTS),
            }]) else {
                // Fail closed on snapshot error: bump all domains so we never serve a stale 304.
                self.bump_all_read_domains(None);
                return;
            };
            let sm = StoreSyncMeta {
                store_uid: snap.store_uid,
                schema_version: snap.schema_version,
                head_seq: snap.seq,
                events_floor_seq: snap.events_floor_seq,
            };
            let events = match snap.results.pop() {
                Some(StoreReadResult::Events(evs)) => evs,
                _ => {
                    self.bump_all_read_domains(Some(&sm));
                    return;
                }
            };
            let known_schema = prev_schema.max(self.schema_version.load(Ordering::Acquire));
            if (!prev_uid.is_empty() && sm.store_uid != prev_uid)
                || sm.schema_version != known_schema
                || sm.head_seq < cursor
                || sm.events_floor_seq > cursor
            {
                final_meta = Some(sm);
                force_bump_all = true;
                break;
            }
            if sm.head_seq == cursor {
                final_meta = Some(sm);
                break;
            }
            if events.is_empty() {
                // `head_seq > cursor` yet zero events returned -> compacted/jumped; bump all.
                final_meta = Some(sm);
                force_bump_all = true;
                break;
            }
            let mut contiguous = true;
            for ev in events {
                if ev.seq <= cursor {
                    continue;
                }
                if ev.seq != cursor.saturating_add(1) {
                    // Gap in event log (selective prune or out-of-band delete) -> conservative bump-all.
                    contiguous = false;
                    break;
                }
                cursor = ev.seq;
                collected.push(ev);
            }
            if !contiguous {
                final_meta = Some(sm);
                force_bump_all = true;
                break;
            }
            pages += 1;
            if cursor >= sm.head_seq {
                final_meta = Some(sm);
                break;
            }
            if pages >= MAX_RECONCILE_PAGES {
                // Large external burst (> 2,048 events): conservatively bump all read domains.
                final_meta = Some(sm);
                force_bump_all = true;
                break;
            }
        }

        if force_bump_all {
            let silent = snapshot_silent_digests(store, self.is_file_backed);
            let markers = snapshot_read_markers(store);
            self.bump_all_read_domains(final_meta.as_ref());
            // Re-seed channel registry & existing agents/tasks on the new baseline so follow-up
            // heartbeats stay quiet and channel resolution stays accurate.
            let plugin_chs = list_registered_plugin_channels(store).unwrap_or_default();
            let user_chs = list_registered_user_channels(store).unwrap_or_default();
            let agents = store
                .node_query(NodeQuery {
                    any_tags: vec![TAG_AGENT.into()],
                    limit: Some(MAX_TRACKED_AGENTS),
                    ..Default::default()
                })
                .unwrap_or_default();
            let mut st = lock_or_recover(&self.state);
            st.last_db_stamp = pre_db;
            st.last_telemetry_stamp = cur_tel;
            st.last_silent = silent;
            st.last_read_markers = markers;
            if let Some((cm, cs, _)) = next_cfg {
                st.last_cfg_meta = cm.clone();
                st.last_cfg_content = cs;
                st.cfg_initialized = true;
                *rw_write(&self.fast_cfg_meta) = Some(cm);
            }
            for rc in plugin_chs {
                st.registered_plugin_channels.insert(rc.id);
            }
            for uc in user_chs {
                st.registered_user_channels.insert(uc.id);
            }
            for node in agents {
                if !node.deleted && st.agents.len() < MAX_TRACKED_AGENTS {
                    let order = st.next_order();
                    let entry = build_agent_track(
                        &node.id,
                        &node.tags,
                        Some(&node.body),
                        node.updated_at,
                        order,
                    );
                    st.agents.insert(node.id, entry);
                }
            }
            if let Some(stale_secs) = cfg.map(|c| c.stale_after_secs).or(st.stale_after_secs) {
                let (_, next_ms) = st.advance_agent_deadlines(stale_secs, epoch_now_ms(), false);
                self.next_agent_stale_ms.store(next_ms, Ordering::Release);
                self.agent_stale_cfg_secs
                    .store(stale_secs, Ordering::Release);
            }
            self.sync_fast_mirrors(&st);
            return;
        }

        // Unconditionally reconcile silent out-of-process mutations on `plugins`, `models`,
        // `quota_*`/`usage_*`/`usage_rollup_*`, `skills`/`*_skills`, and `ui_read_markers` — even
        // when `collected` is non-empty (e.g. a silent write mixed with a heartbeat event).
        let new_silent = snapshot_silent_digests(store, self.is_file_backed);
        diff_silent_digests(&prev_silent, &new_silent, &mut extra_bumps);
        let new_markers = snapshot_read_markers(store);

        let deltas = {
            let mut st = lock_or_recover(&self.state);
            // Guard against concurrent bump-all that already moved past `final_meta`.
            if let Some(ref sm) = final_meta {
                if !st.store_uid.is_empty() && sm.store_uid != st.store_uid {
                    return;
                }
                st.store_uid = sm.store_uid.clone();
                st.schema_version = sm.schema_version;
                st.events_floor_seq = sm.events_floor_seq;
            }
            let mut bumps = extra_bumps;
            diff_read_markers(&st.last_read_markers, &new_markers, &mut bumps);
            st.last_read_markers = new_markers;
            for ev in &collected {
                if ev.seq <= st.applied_seq {
                    continue;
                }
                classify_event_into(&mut st, ev, &mut bumps);
                st.applied_seq = ev.seq;
            }
            bumps.set_event_vis(DeltaVisibility::Public);
            if let Some(ref sm) = final_meta {
                if sm.head_seq > st.applied_seq {
                    st.applied_seq = sm.head_seq;
                }
                if let Some(stale_secs) = cfg.map(|c| c.stale_after_secs).or(st.stale_after_secs) {
                    let apply_now = st.stale_after_secs.is_some();
                    let (any_stale, next_ms) =
                        st.advance_agent_deadlines(stale_secs, epoch_now_ms(), apply_now);
                    self.next_agent_stale_ms.store(next_ms, Ordering::Release);
                    self.agent_stale_cfg_secs
                        .store(stale_secs, Ordering::Release);
                    if any_stale {
                        bumps.add_core(CoreDomain::Agents);
                    }
                }
            }
            st.last_db_stamp = pre_db;
            st.last_telemetry_stamp = cur_tel;
            st.last_silent = new_silent;
            // Publish domain revision bumps before advancing freshness mirrors so concurrent
            // readers observing `is_in_memory_fresh() == true` never return a stale `304`.
            let (uid, seq) = (st.store_uid.clone(), st.applied_seq);
            let deltas = self.commit_bumps(bumps, &uid, seq);
            if let Some((cm, cs, _)) = next_cfg {
                st.last_cfg_meta = cm.clone();
                st.last_cfg_content = cs;
                st.cfg_initialized = true;
                *rw_write(&self.fast_cfg_meta) = Some(cm);
            }
            self.sync_fast_mirrors(&st);
            deltas
        };
        self.publish_deltas(deltas);
    }

    fn commit_bumps(
        &self,
        bumps: PendingBumps,
        store_uid: &str,
        seq: u64,
    ) -> Vec<DomainRevDelta> {
        if bumps.is_empty() {
            return Vec::new();
        }
        if bumps.channel_registry {
            self.channel_registry_rev.fetch_add(1, Ordering::AcqRel);
        }
        if bumps.plugins_gate {
            self.plugins_gate_rev.fetch_add(1, Ordering::AcqRel);
        }
        if bumps.blob_fs_sync {
            *rw_write(&self.fast_blobs_stamp) = self.capture_blobs_stamp();
        }
        if bumps.stalled_actor {
            self.stalled_actor_rev.fetch_add(1, Ordering::AcqRel);
        }
        if bumps.core.contains(&CoreDomain::Flywheel) {
            crate::flywheel_index::invalidate_flywheel_health(&self.store_path);
        }
        let mut revs = BTreeMap::new();
        for cd in bumps.core {
            let next = self.core[cd as usize]
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1);
            revs.insert(cd.as_str().to_string(), next);
        }
        for ch in bumps.feeds {
            let next = self.feeds.bump(&ch);
            revs.insert(format!("feed:{ch}"), next);
        }
        for root in bumps.threads {
            let next = self.threads.bump(&root);
            revs.insert(format!("thread:{root}"), next);
        }
        for (plug, scope) in bumps.plugins {
            let key = format!("{plug}:{scope}");
            let next = self.plugin_scopes.bump(&key);
            revs.insert(format!("plugin:{key}"), next);
        }
        // Partition bumped domains by their strongest per-event visibility (`Public` supersedes all;
        // `OwnerOnly` supersedes human `Private` while preserving any non-human `Private(actor)`;
        // distinct `Private(owner)` audiences receive separate isolated frames).
        let mut by_vis: BTreeMap<DeltaVisibility, BTreeMap<String, u64>> = BTreeMap::new();
        for (dom, rev) in revs {
            match bumps.domain_vis.get(&dom) {
                None => {
                    by_vis
                        .entry(DeltaVisibility::Public)
                        .or_default()
                        .insert(dom, rev);
                }
                Some(vset) if vset.is_empty() || vset.contains(&DeltaVisibility::Public) => {
                    by_vis
                        .entry(DeltaVisibility::Public)
                        .or_default()
                        .insert(dom, rev);
                }
                Some(vset) => {
                    let has_owner_only = vset.contains(&DeltaVisibility::OwnerOnly);
                    if has_owner_only {
                        by_vis
                            .entry(DeltaVisibility::OwnerOnly)
                            .or_default()
                            .insert(dom.clone(), rev);
                    }
                    for v in vset {
                        if let DeltaVisibility::Private(owner) = v {
                            if !has_owner_only || !is_human_principal(owner) {
                                by_vis
                                    .entry(DeltaVisibility::Private(owner.clone()))
                                    .or_default()
                                    .insert(dom.clone(), rev);
                            }
                        }
                    }
                }
            }
        }
        let mut out = Vec::new();
        for (vis, vis_revs) in by_vis {
            if !vis_revs.is_empty() {
                out.push(DomainRevDelta::from_visibility(
                    self.store_id.clone(),
                    store_uid.to_string(),
                    seq,
                    vis_revs,
                    vis,
                ));
            }
        }
        for (ph, doms) in bumps.viewer {
            let mut vrevs = BTreeMap::new();
            for dom in doms {
                let canon = canonicalize_overlay_domain(&dom);
                if !canon.is_empty() {
                    let next = self.viewers.bump(&ph, &canon);
                    vrevs.insert(canon, next);
                }
            }
            if !vrevs.is_empty() {
                out.push(DomainRevDelta {
                    store_id: self.store_id.clone(),
                    store_uid: store_uid.to_string(),
                    seq,
                    revs: BTreeMap::new(),
                    viewer: Some((ph, vrevs)),
                    resync: false,
                    owner_only: false,
                    private_owner: None,
                });
            }
        }
        out
    }

    fn publish_deltas(&self, deltas: Vec<DomainRevDelta>) {
        for d in deltas {
            let _ = self.tx.send(d);
        }
    }
}

/// Multi-store registry of [`DomainRevTable`] instances held on [`AppState`], sharing a single
/// broadcast channel so SSE connections receive `domain_rev` frames across all mounted stores.
pub(crate) struct DomainRevHub {
    tables: RwLock<HashMap<String, Arc<DomainRevTable>>>,
    tx: broadcast::Sender<DomainRevDelta>,
}

impl Default for DomainRevHub {
    fn default() -> Self {
        Self::new()
    }
}

impl DomainRevHub {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(REV_BROADCAST_CAP);
        Self {
            tables: RwLock::new(HashMap::new()),
            tx,
        }
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<DomainRevDelta> {
        self.tx.subscribe()
    }

    pub(crate) fn get_or_register(&self, store_id: &str, store_path: &Path) -> Arc<DomainRevTable> {
        if let Some(existing) = rw_read(&self.tables).get(store_id) {
            if existing.store_path() == store_path {
                return Arc::clone(existing);
            }
        }
        let mut g = rw_write(&self.tables);
        if let Some(existing) = g.get(store_id) {
            if existing.store_path() == store_path {
                return Arc::clone(existing);
            }
        }
        let table = Arc::new(DomainRevTable::new(
            store_id.to_string(),
            store_path.to_path_buf(),
            self.tx.clone(),
        ));
        g.insert(store_id.to_string(), Arc::clone(&table));
        table
    }

    pub(crate) fn get(&self, store_id: &str) -> Option<Arc<DomainRevTable>> {
        rw_read(&self.tables).get(store_id).cloned()
    }

    pub(crate) fn all_tables(&self) -> Vec<Arc<DomainRevTable>> {
        rw_read(&self.tables).values().cloned().collect()
    }

    /// Attaches a [`DomainRevBackend`] commit hook to `store` and seeds its [`DomainRevTable`].
    pub(crate) fn wrap_and_seed_store(
        &self,
        store_id: &str,
        store_path: &Path,
        store: &Store,
        cfg: Option<&ServerConfig>,
    ) -> (Store, Arc<DomainRevTable>) {
        let table = self.get_or_register(store_id, store_path);
        table.seed_from_store_sync(store, cfg);
        let wrapped = wrap_store_with_rev_table(store, Arc::clone(&table));
        (wrapped, table)
    }

    /// Bumps `settings` + `models` + `shell` + `plugins` across every registered store.
    pub(crate) fn bump_config_all(&self, cfg: Option<&ServerConfig>) {
        for table in self.all_tables() {
            table.bump_config_and_plugins(cfg);
        }
    }

    /// Bumps the specified core domains across every registered store.
    pub(crate) fn bump_core_all(&self, domains: &[CoreDomain]) {
        for table in self.all_tables() {
            table.bump_core_domains(domains);
        }
    }
}

#[path = "rev_http.rs"]
mod rev_http;
pub(crate) use rev_http::*;

#[path = "rev_route_hooks.rs"]
mod rev_route_hooks;
pub(crate) use rev_route_hooks::*;

#[path = "rev_classify.rs"]
mod rev_classify;
use rev_classify::*;

#[cfg(test)]
#[path = "rev_table_test.rs"]
mod tests;
