//! Event-validated, abort-resilient single-flight read cache for `GET /api/tasks` and
//! `GET /api/tasks/summary`, owned by [`crate::services::UiReadCache`].

use crate::api_settings::resolve_settings_paths;
use crate::flywheel_index::{EncodedPayload, BINDING_TAG, HEALTH_SNAPSHOT_TAG};
use crate::plugins::{hash_plugin_table_rows, read_plugins_table_stamp, DisabledPluginsStamp};
use crate::server::ApiErr;
use crate::services::{
    config_content_stamp, db_file_stamp, hash_plugin_registry_paths, rw_read, rw_write,
    ConfigFileStamp, DbFileStamp,
};
use crate::ServerConfig;
use axum::body::Bytes;
use axum::http::StatusCode;
use impromptu_core::lock_or_recover;
use impromptu_models::QUOTA_UPDATED_EVENT;
use impromptu_services::inbox::INBOX_NODE_KIND;
use impromptu_services::plugin_bridge::{PluginRecord, PLUGIN_STATUS_EVENT_KIND};
use impromptu_store::backend::{StoreEventKind, StoreRead, StoreReadResult, StoreSyncMeta};
use impromptu_store::{Store, StoreEvent, StoreRecord, TableQuery};
use impromptu_swarm::{EVENT_WAKE_DELIVER, TAG_GOAL, WAITING_TAG_PREFIX};
use impromptu_tasks::{
    now_unix_ms, TaskStatus, TAG_REVIEW, TAG_TASK, TAG_TASK_PROPOSAL, TASKS_DAG_EPOCH_NODE_ID,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(crate) const TASKS_CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_TASKS_CACHE_ENTRIES: usize = 64;
const MAX_STORE_EPOCHS: usize = 256;
const MAX_VALIDATION_EVENTS: usize = 512;
const MAX_SINGLEFLIGHT_ATTEMPTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TasksEndpoint {
    List,
    Summary,
    ChromeSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TasksCacheKey {
    pub(crate) store_path: PathBuf,
    pub(crate) store_id: String,
    pub(crate) endpoint: TasksEndpoint,
    pub(crate) viewer: (Vec<String>, Option<String>),
    pub(crate) query: Vec<(String, String)>,
}

pub(crate) fn canonical_query_pairs<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = pairs
        .into_iter()
        .filter(|(k, _)| *k != "store" && *k != "store_id")
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    out.sort();
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TasksConfigStamp {
    cfg: ConfigFileStamp,
    bundle_path: Option<PathBuf>,
    bundle: Option<ConfigFileStamp>,
    user_path: Option<PathBuf>,
    user: Option<ConfigFileStamp>,
}

impl TasksConfigStamp {
    pub(crate) fn capture(cfg: &ServerConfig) -> Self {
        let cfg_path = cfg.config_path.as_deref();
        let cfg_stamp = config_content_stamp(cfg_path);
        let paths = resolve_settings_paths(cfg);
        let bundle = paths
            .bundle_path
            .as_deref()
            .filter(|p| Some(*p) != cfg_path)
            .map(|p| config_content_stamp(Some(p)));
        let user = paths
            .user_path
            .as_deref()
            .filter(|p| Some(*p) != cfg_path && Some(*p) != paths.bundle_path.as_deref())
            .map(|p| config_content_stamp(Some(p)));
        Self {
            cfg: cfg_stamp,
            bundle_path: paths.bundle_path,
            bundle,
            user_path: paths.user_path,
            user,
        }
    }
}

/// Captured strictly before reading config, plugins, or Store nodes so any concurrent mutation
/// leaves `db_stamp` / `sync_meta.head_seq` / `cfg_stamp` behind and triggers re-validation.
#[derive(Debug, Clone)]
pub(crate) struct TasksPreBuildStamp {
    pub(crate) db_stamp: DbFileStamp,
    pub(crate) cfg_stamp: TasksConfigStamp,
    pub(crate) sync_meta: StoreSyncMeta,
    pub(crate) now_ms: i64,
}

impl TasksPreBuildStamp {
    pub(crate) fn capture(
        cfg: &ServerConfig,
        store: &Store,
        store_path: &Path,
    ) -> Result<Self, ApiErr> {
        let cfg_stamp = TasksConfigStamp::capture(cfg);
        let db_stamp = db_file_stamp(store_path);
        let sync_meta =
            store.sync_meta().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok(Self {
            db_stamp,
            cfg_stamp,
            sync_meta,
            now_ms: now_unix_ms(),
        })
    }
}

pub(crate) struct TasksCacheMeta {
    pub(crate) pre: TasksPreBuildStamp,
    /// `None` only when the response did not consult the `plugins` table (e.g. disabled summary).
    pub(crate) plugins_stamp: Option<DisabledPluginsStamp>,
    pub(crate) watched_node_ids: BTreeSet<String>,
    pub(crate) next_expiry_ms: Option<i64>,
    pub(crate) invalidate_when_flywheel_running: bool,
}

pub(crate) struct TasksBuildResult {
    pub(crate) payload: EncodedPayload,
    /// `None` suppresses caching (e.g. transient Store or triage RPC failure).
    pub(crate) meta: Option<TasksCacheMeta>,
}

pub(crate) struct TasksValidateInput {
    pub(crate) cfg: ServerConfig,
    pub(crate) store: Store,
    pub(crate) store_path: PathBuf,
    pub(crate) flywheel_running: bool,
}

pub(crate) fn encode_json_payload(val: &impl Serialize) -> Result<EncodedPayload, ApiErr> {
    let raw = Bytes::from(
        serde_json::to_vec(val)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );
    let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast());
    Ok(EncodedPayload { raw, gzip })
}

/// Records `id` in `watched` when it lives under a normally-ignorable node-ID prefix so later
/// updates, tag removals, or deletions of an actually-observed node always invalidate the slot.
pub(crate) fn record_watched_if_prefixed(watched: &mut BTreeSet<String>, id: &str) {
    if id.starts_with("agent:")
        || id.starts_with("blob:")
        || id.starts_with("lock-")
        || id.starts_with("state:")
    {
        watched.insert(id.to_string());
    }
}

fn is_task_relevant_tag(tag: &str) -> bool {
    let t = tag.trim().to_ascii_lowercase();
    t == TAG_TASK
        || t == TAG_GOAL
        || t == TAG_TASK_PROPOSAL
        || t == TAG_REVIEW
        || t == INBOX_NODE_KIND
        || t == BINDING_TAG
        || t == HEALTH_SNAPSHOT_TAG
        || t == TaskStatus::Done.tag()
        || t.starts_with(WAITING_TAG_PREFIX)
        || t.starts_with("triage:")
}

fn payload_tags_are_safe(payload: &Value, key: &str) -> bool {
    payload
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().all(|v| v.as_str().is_some_and(|t| !is_task_relevant_tag(t))))
}

fn is_ignorable_node_id(id: &str, watched_node_ids: &BTreeSet<String>) -> bool {
    if id.is_empty() || id == TASKS_DAG_EPOCH_NODE_ID || watched_node_ids.contains(id) {
        return false;
    }
    if id.starts_with("agent:") || id.starts_with("blob:") || id.starts_with("lock-") {
        return true;
    }
    if let Some(rest) = id.strip_prefix("state:") {
        let key = rest.rsplit(':').next().unwrap_or(rest);
        return !rest.starts_with("flywheel")
            && !rest.starts_with("tasks")
            && !rest.contains(":flywheel")
            && !rest.contains(":tasks")
            && !key.starts_with("flywheel.")
            && !key.starts_with("tasks.")
            && !key.contains("flywheel")
            && !key.contains("merge_train")
            && !key.contains("promote_train");
    }
    false
}

fn event_node_id_ignorable(ev: &StoreEvent, watched_node_ids: &BTreeSet<String>) -> bool {
    if !is_ignorable_node_id(&ev.target, watched_node_ids) {
        return false;
    }
    match ev.payload.get("id") {
        None => true,
        Some(Value::String(id)) => is_ignorable_node_id(id, watched_node_ids),
        Some(_) => false,
    }
}

/// Fail-closed allowlist of Store events that cannot alter `/api/tasks` or `/api/tasks/summary`.
pub(crate) fn is_tasks_cache_ignorable_event(
    ev: &StoreEvent,
    watched_node_ids: &BTreeSet<String>,
) -> bool {
    let kind = ev.kind.as_str();
    if kind == StoreEventKind::NodePut.as_str() {
        return event_node_id_ignorable(ev, watched_node_ids)
            && payload_tags_are_safe(&ev.payload, "tags");
    }
    if kind == StoreEventKind::NodeTagsAdded.as_str()
        || kind == StoreEventKind::NodeTagsRemoved.as_str()
    {
        return event_node_id_ignorable(ev, watched_node_ids)
            && payload_tags_are_safe(&ev.payload, "tags")
            && payload_tags_are_safe(&ev.payload, "delta");
    }
    if kind == StoreEventKind::NodeDeleted.as_str() {
        return event_node_id_ignorable(ev, watched_node_ids);
    }
    if kind == StoreEventKind::TablePut.as_str()
        || kind == StoreEventKind::TablePatch.as_str()
        || kind == StoreEventKind::TableDeleted.as_str()
    {
        return ev
            .payload
            .get("table")
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty() && t != PluginRecord::SCHEMA.name);
    }
    kind == EVENT_WAKE_DELIVER || kind == QUOTA_UPDATED_EVENT || kind == PLUGIN_STATUS_EVENT_KIND
}

type TasksEpoch = (u64, u64);

#[derive(Clone)]
struct TasksCacheSlot {
    slot_id: u64,
    epoch: TasksEpoch,
    store_uid: String,
    schema_version: u64,
    head_seq: u64,
    events_floor_seq: u64,
    db_stamp: DbFileStamp,
    cfg_stamp: TasksConfigStamp,
    plugins_stamp: Option<DisabledPluginsStamp>,
    watched_node_ids: BTreeSet<String>,
    invalidate_when_flywheel_running: bool,
    cached_at: Instant,
    expires_at_ms: i64,
    payload: EncodedPayload,
}

#[derive(Clone)]
struct FlightOutcome {
    payload: EncodedPayload,
    store_uid: String,
    inserted: bool,
    epoch_changed: bool,
}

type FlightVal = Option<Result<FlightOutcome, (StatusCode, String)>>;

struct InflightEntry {
    flight_id: u64,
    rx: watch::Receiver<FlightVal>,
}

enum FlightJoin {
    RetryValidate,
    Joined {
        is_leader: bool,
        rx: watch::Receiver<FlightVal>,
    },
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TasksCacheStats {
    pub(crate) builds: u64,
    pub(crate) fast_hits: u64,
    pub(crate) event_hits: u64,
}

#[cfg(test)]
pub(crate) fn record_prequery_fast_hit(store_path: &Path) {
    bump_store_stat(store_path, |s| s.fast_hits += 1);
}

#[cfg(test)]
static STORE_STATS: std::sync::OnceLock<Mutex<HashMap<PathBuf, TasksCacheStats>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
fn stats_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
fn bump_store_stat(path: &Path, f: impl FnOnce(&mut TasksCacheStats)) {
    let map = STORE_STATS.get_or_init(|| Mutex::new(HashMap::new()));
    f(lock_or_recover(map).entry(stats_key(path)).or_default());
}

#[cfg(test)]
pub(crate) fn stats_for_store(path: &Path) -> TasksCacheStats {
    let map = STORE_STATS.get_or_init(|| Mutex::new(HashMap::new()));
    lock_or_recover(map).get(&stats_key(path)).copied().unwrap_or_default()
}

/// Lock order (strictly acyclic): `inflight` -> `entries` -> `store_epochs`.
pub(crate) struct TasksReadCache {
    inflight: Mutex<HashMap<TasksCacheKey, InflightEntry>>,
    entries: RwLock<HashMap<TasksCacheKey, TasksCacheSlot>>,
    store_epochs: Mutex<HashMap<PathBuf, u64>>,
    deadlines: Mutex<HashMap<PathBuf, BTreeSet<i64>>>,
    min_deadline_ms: std::sync::atomic::AtomicI64,
    global_epoch: AtomicU64,
    next_id: AtomicU64,
    ttl: Duration,
}

struct FlightGuard {
    cache: Arc<TasksReadCache>,
    key: TasksCacheKey,
    flight_id: u64,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        let mut g = lock_or_recover(&self.cache.inflight);
        if g.get(&self.key).is_some_and(|e| e.flight_id == self.flight_id) {
            g.remove(&self.key);
        }
    }
}

impl TasksReadCache {
    pub(crate) fn new() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
            entries: RwLock::new(HashMap::new()),
            store_epochs: Mutex::new(HashMap::new()),
            deadlines: Mutex::new(HashMap::new()),
            min_deadline_ms: std::sync::atomic::AtomicI64::new(i64::MAX),
            global_epoch: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
            ttl: TASKS_CACHE_TTL,
        }
    }

    fn current_epoch(&self, store_path: &Path) -> TasksEpoch {
        let global = self.global_epoch.load(Ordering::Acquire);
        let local = lock_or_recover(&self.store_epochs).get(store_path).copied().unwrap_or(0);
        (global, local)
    }

    pub(crate) fn arm_deadline(&self, store_path: &Path, exp_ms: i64) {
        if exp_ms <= 0 || exp_ms == i64::MAX {
            return;
        }
        {
            let mut g = lock_or_recover(&self.deadlines);
            let set = g.entry(store_path.to_path_buf()).or_default();
            if set.len() < MAX_TASKS_CACHE_ENTRIES || set.last().is_some_and(|&last| exp_ms < last)
            {
                if set.len() >= MAX_TASKS_CACHE_ENTRIES {
                    set.pop_last();
                }
                set.insert(exp_ms);
                self.min_deadline_ms.fetch_min(exp_ms, Ordering::Release);
            }
        }
    }

    /// Consumes any due in-memory task snooze / deferred-triage / stall-SLA deadline for
    /// `store_path` in `O(1)` (`0` SQLite reads; single atomic load when no deadline is due).
    pub(crate) fn consume_due_expiry(&self, store_path: &Path, now_ms: i64) -> bool {
        if now_ms < self.min_deadline_ms.load(Ordering::Acquire) {
            return false;
        }
        let mut g = lock_or_recover(&self.deadlines);
        let fired = if let Some(set) = g.get_mut(store_path) {
            if set.first().is_some_and(|&d| now_ms >= d) {
                let rest = set.split_off(&(now_ms.saturating_add(1)));
                *set = rest;
                if set.is_empty() {
                    g.remove(store_path);
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        let next_min = g
            .values()
            .filter_map(|s| s.first().copied())
            .min()
            .unwrap_or(i64::MAX);
        self.min_deadline_ms.store(next_min, Ordering::Release);
        fired
    }

    pub(crate) fn invalidate(&self) {
        self.global_epoch.fetch_add(1, Ordering::AcqRel);
        rw_write(&self.entries).clear();
    }

    pub(crate) fn invalidate_store(&self, store_path: &Path) {
        let cleared_all = {
            let mut g = lock_or_recover(&self.store_epochs);
            if !g.contains_key(store_path) && g.len() >= MAX_STORE_EPOCHS {
                self.global_epoch.fetch_add(1, Ordering::AcqRel);
                g.clear();
                true
            } else {
                let ep = g.entry(store_path.to_path_buf()).or_insert(0);
                *ep = ep.wrapping_add(1);
                false
            }
        };
        let mut entries = rw_write(&self.entries);
        if cleared_all {
            entries.clear();
        } else {
            entries.retain(|k, _| k.store_path != store_path);
        }
    }

    fn peek(&self, key: &TasksCacheKey) -> Option<TasksCacheSlot> {
        rw_read(&self.entries).get(key).cloned()
    }

    fn evict_if_slot(&self, key: &TasksCacheKey, slot_id: u64) {
        let mut entries = rw_write(&self.entries);
        if entries.get(key).is_some_and(|s| s.slot_id == slot_id) {
            entries.remove(key);
        }
    }

    fn insert(
        &self,
        key: TasksCacheKey,
        build_epoch: TasksEpoch,
        meta: TasksCacheMeta,
        payload: EncodedPayload,
    ) -> bool {
        let mut entries = rw_write(&self.entries);
        if self.current_epoch(&key.store_path) != build_epoch {
            return false;
        }
        if !entries.contains_key(&key) && entries.len() >= MAX_TASKS_CACHE_ENTRIES {
            if let Some(oldest) =
                entries.iter().min_by_key(|(_, s)| s.cached_at).map(|(k, _)| k.clone())
            {
                entries.remove(&oldest);
            }
        }
        if let Some(exp) = meta.next_expiry_ms.filter(|&e| e > meta.pre.now_ms) {
            self.arm_deadline(&key.store_path, exp);
        }
        let ttl_ms = meta.pre.now_ms.saturating_add(self.ttl.as_millis() as i64);
        let expires_at_ms = meta.next_expiry_ms.map_or(ttl_ms, |e| e.min(ttl_ms));
        let slot = TasksCacheSlot {
            slot_id: self.next_id.fetch_add(1, Ordering::Relaxed),
            epoch: build_epoch,
            store_uid: meta.pre.sync_meta.store_uid,
            schema_version: meta.pre.sync_meta.schema_version,
            head_seq: meta.pre.sync_meta.head_seq,
            events_floor_seq: meta.pre.sync_meta.events_floor_seq,
            db_stamp: meta.pre.db_stamp,
            cfg_stamp: meta.pre.cfg_stamp,
            plugins_stamp: meta.plugins_stamp,
            watched_node_ids: meta.watched_node_ids,
            invalidate_when_flywheel_running: meta.invalidate_when_flywheel_running,
            cached_at: Instant::now(),
            expires_at_ms,
            payload,
        };
        entries.insert(key, slot);
        true
    }

    fn validate_slot(
        &self,
        key: &TasksCacheKey,
        slot: &TasksCacheSlot,
        input: &TasksValidateInput,
    ) -> Option<EncodedPayload> {
        let hit = self.check_slot(key, slot, input);
        if hit.is_none() {
            self.evict_if_slot(key, slot.slot_id);
        }
        hit
    }

    fn check_slot(
        &self,
        key: &TasksCacheKey,
        slot: &TasksCacheSlot,
        input: &TasksValidateInput,
    ) -> Option<EncodedPayload> {
        if slot.epoch != self.current_epoch(&key.store_path)
            || slot.cached_at.elapsed() >= self.ttl
            || now_unix_ms() >= slot.expires_at_ms
            || (slot.invalidate_when_flywheel_running && input.flywheel_running)
        {
            return None;
        }
        if TasksConfigStamp::capture(&input.cfg) != slot.cfg_stamp {
            return None;
        }
        if let Some(ref ps) = slot.plugins_stamp {
            if !ps.manifest_paths.is_empty()
                && hash_plugin_registry_paths(&ps.manifest_paths) != ps.manifest_stamp
            {
                return None;
            }
        }
        // Capture `db_stamp` before the Snapshot RPC so writes landing mid-check stay visible.
        let cur_db_stamp = db_file_stamp(&input.store_path);
        if slot.db_stamp.is_some() && cur_db_stamp == slot.db_stamp {
            if slot.epoch != self.current_epoch(&key.store_path) {
                return None;
            }
            #[cfg(test)]
            bump_store_stat(&key.store_path, |s| s.fast_hits += 1);
            return Some(slot.payload.clone());
        }

        let include_plugins_in_snap =
            slot.plugins_stamp.as_ref().is_some_and(|ps| ps.table_present);
        let mut reads = vec![StoreRead::EventsSince {
            since_seq: slot.head_seq,
            limit: Some(MAX_VALIDATION_EVENTS),
        }];
        if include_plugins_in_snap {
            reads.push(StoreRead::TableQuery {
                table: PluginRecord::SCHEMA.name.to_string(),
                query: TableQuery::new(),
            });
        }
        let snap = input.store.read_snapshot(reads).ok()?;
        let hint_tail_start = slot.head_seq.saturating_sub(MAX_VALIDATION_EVENTS as u64);
        if snap.store_uid != slot.store_uid
            || snap.schema_version != slot.schema_version
            || snap.seq < slot.head_seq
            || snap.events_floor_seq > slot.head_seq
            || (snap.events_floor_seq != slot.events_floor_seq
                && snap.events_floor_seq > hint_tail_start)
        {
            return None;
        }
        let mut results = snap.results.into_iter();
        let Some(StoreReadResult::Events(events)) = results.next() else {
            return None;
        };
        if snap.seq > slot.head_seq {
            let mut expected = slot.head_seq.saturating_add(1);
            for ev in &events {
                if ev.seq != expected
                    || !is_tasks_cache_ignorable_event(ev, &slot.watched_node_ids)
                {
                    return None;
                }
                expected = expected.saturating_add(1);
            }
            if expected.saturating_sub(1) != snap.seq {
                return None;
            }
        }
        if let Some(ref ps) = slot.plugins_stamp {
            if ps.table_present {
                let Some(StoreReadResult::TableRows(rows)) = results.next() else {
                    return None;
                };
                if hash_plugin_table_rows(&rows) != ps.rows_hash {
                    return None;
                }
            } else {
                let (present, hash) = read_plugins_table_stamp(&input.store).ok()?;
                if present || hash != ps.rows_hash {
                    return None;
                }
            }
        }

        let mut entries = rw_write(&self.entries);
        if slot.epoch != self.current_epoch(&key.store_path) {
            return None;
        }
        if let Some(cur) = entries.get_mut(key) {
            if cur.slot_id == slot.slot_id && snap.seq >= cur.head_seq {
                cur.head_seq = snap.seq;
                cur.events_floor_seq = snap.events_floor_seq;
                cur.db_stamp = cur_db_stamp;
            }
        }
        #[cfg(test)]
        bump_store_stat(&key.store_path, |s| s.event_hits += 1);
        Some(slot.payload.clone())
    }

    fn join_or_spawn<F, Fut>(
        self: &Arc<Self>,
        key: &TasksCacheKey,
        seen_slot_id: Option<u64>,
        allow_retry: bool,
        build: &F,
    ) -> FlightJoin
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<TasksBuildResult, ApiErr>> + Send + 'static,
    {
        let mut inflight = lock_or_recover(&self.inflight);
        if let Some(existing) = inflight.get(key) {
            return FlightJoin::Joined {
                is_leader: false,
                rx: existing.rx.clone(),
            };
        }
        if allow_retry {
            let cur_slot_id = rw_read(&self.entries).get(key).map(|s| s.slot_id);
            if cur_slot_id.is_some() && cur_slot_id != seen_slot_id {
                return FlightJoin::RetryValidate;
            }
        }
        let flight_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let build_epoch = self.current_epoch(&key.store_path);
        let (tx, rx) = watch::channel(None);
        inflight.insert(
            key.clone(),
            InflightEntry {
                flight_id,
                rx: rx.clone(),
            },
        );
        drop(inflight);

        #[cfg(test)]
        bump_store_stat(&key.store_path, |s| s.builds += 1);

        let cache = Arc::clone(self);
        let key_s = key.clone();
        let guard = FlightGuard {
            cache: Arc::clone(&cache),
            key: key_s.clone(),
            flight_id,
        };
        let fut = build();
        // Detach so a client-side HTTP abort still completes and populates the cache for retries.
        tokio::spawn(async move {
            let msg = match fut.await {
                Ok(built) => {
                    let (store_uid, inserted, epoch_changed) = match built.meta {
                        Some(meta) => {
                            let uid = meta.pre.sync_meta.store_uid.clone();
                            let ok = cache.insert(key_s, build_epoch, meta, built.payload.clone());
                            (uid, ok, !ok)
                        }
                        None => (
                            String::new(),
                            false,
                            cache.current_epoch(&key_s.store_path) != build_epoch,
                        ),
                    };
                    Ok(FlightOutcome {
                        payload: built.payload,
                        store_uid,
                        inserted,
                        epoch_changed,
                    })
                }
                Err(ApiErr(code, text)) => Err((code, text)),
            };
            drop(guard);
            let _ = tx.send(Some(msg));
        });
        FlightJoin::Joined { is_leader: true, rx }
    }

    pub(crate) fn peek_watched_node_ids(&self, key: &TasksCacheKey) -> BTreeSet<String> {
        self.peek(key).map(|s| s.watched_node_ids).unwrap_or_default()
    }

    pub(crate) async fn get_or_build_scoped<V, F, Fut>(
        self: &Arc<Self>,
        key: TasksCacheKey,
        make_validate: V,
        build: F,
    ) -> Result<(EncodedPayload, String), ApiErr>
    where
        V: Fn() -> TasksValidateInput,
        F: Fn() -> Fut,
        Fut: Future<Output = Result<TasksBuildResult, ApiErr>> + Send + 'static,
    {
        for attempt in 0..MAX_SINGLEFLIGHT_ATTEMPTS {
            let seen_slot_id = if let Some(slot) = self.peek(&key) {
                let id = slot.slot_id;
                let slot_uid = slot.store_uid.clone();
                let input = make_validate();
                let cache = Arc::clone(self);
                let key_v = key.clone();
                let hit = tokio::task::spawn_blocking(move || {
                    cache.validate_slot(&key_v, &slot, &input)
                })
                .await
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("worker: {e}")))?;
                if let Some(payload) = hit {
                    return Ok((payload, slot_uid));
                }
                Some(id)
            } else {
                None
            };

            let allow_retry = attempt + 1 < MAX_SINGLEFLIGHT_ATTEMPTS;
            match self.join_or_spawn(&key, seen_slot_id, allow_retry, &build) {
                FlightJoin::RetryValidate => continue,
                FlightJoin::Joined { is_leader, mut rx } => {
                    let outcome = wait_for_flight(&mut rx).await?;
                    if is_leader || !allow_retry || (!outcome.inserted && !outcome.epoch_changed) {
                        let uid = if outcome.store_uid.is_empty() {
                            let store = make_validate().store;
                            tokio::task::spawn_blocking(move || {
                                store.sync_meta().ok().map(|m| m.store_uid).unwrap_or_default()
                            })
                            .await
                            .unwrap_or_default()
                        } else {
                            outcome.store_uid
                        };
                        return Ok((outcome.payload, uid));
                    }
                }
            }
        }
        Err(ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "tasks cache single-flight exhausted retries".into(),
        ))
    }

    #[cfg(test)]
    pub(crate) async fn get_or_build<V, F, Fut>(
        self: &Arc<Self>,
        key: TasksCacheKey,
        make_validate: V,
        build: F,
    ) -> Result<EncodedPayload, ApiErr>
    where
        V: Fn() -> TasksValidateInput,
        F: Fn() -> Fut,
        Fut: Future<Output = Result<TasksBuildResult, ApiErr>> + Send + 'static,
    {
        self.get_or_build_scoped(key, make_validate, build).await.map(|(p, _)| p)
    }

    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        rw_read(&self.entries).len()
    }
}

async fn wait_for_flight(rx: &mut watch::Receiver<FlightVal>) -> Result<FlightOutcome, ApiErr> {
    loop {
        if let Some(res) = rx.borrow_and_update().clone() {
            return res.map_err(|(code, text)| ApiErr(code, text));
        }
        if rx.changed().await.is_err() {
            return Err(ApiErr(
                StatusCode::INTERNAL_SERVER_ERROR,
                "tasks build task aborted".into(),
            ));
        }
    }
}
