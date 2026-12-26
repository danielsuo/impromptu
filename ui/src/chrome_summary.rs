//! Surgical, event-gated rail-badge extras for SSE `event: chrome_summary` (`M0.2`).
//!
//! Keeps `flywheel_needs_you`, `quota_top` (`{pct, window, health}`), `agents_counts`
//! (`{working, idle, online}`), and `diff_attention` warm on `/api/events` so inactive Ring 1
//! plugins never need to load JS or issue cold-boot/idle badge GETs, while routine `agent:*`
//! heartbeats and unrelated Store writes neither touch SQLite nor invalidate `TasksCache`.

use crate::api_flywheel_hot::{project_dashboard_json_with_tz, FlywheelWindow};
use crate::api_observatory::list_quota_profiles_readonly;
use crate::api_settings::resolve_settings_paths;
use crate::api_tasks_view::ViewerIdentity;
use crate::flywheel_index::{
    refresh_flywheel_snapshot_sync, seed_dashboard_snapshot_bounded, spawn_flywheel_bg_refresh,
};
use crate::plugins::disabled_plugin_names_or_warn_with_stamp;
use crate::rev_table::{CoreDomain, DomainRevHub, DomainRevTable};
use crate::server::{blocking, ApiErr};
use crate::services::{telemetry_db_stamp, DbFileStamp};
use crate::trace_rpc::TraceEntry;
use crate::ServerConfig;
use impromptu_models::{QuotaConstraint, QuotaProfile, QUOTA_UPDATED_EVENT};
use impromptu_services::plugin_bridge::{PluginRecord, PLUGIN_STATUS_EVENT_KIND};
use impromptu_services::plugin_setup::load_merged_config_root;
use impromptu_store::{
    validate_identifier, NodeQuery, Store, StoreEvent, StoreEventKind, StoreRecord,
};
use impromptu_swarm::{
    activity::META_ACTIVE_TURN, agent_list, classify_actor_lifecycle, eval_actor_liveness,
    ActorLifecycle, TAG_AGENT, TAG_HUMAN, TAG_OFFLINE,
};
use impromptu_telemetry::{QuotaDialSignal, QUOTA_DIAL_DEFAULT_MODE};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

const QUOTA_WARN_PCT: u8 = 75;
const QUOTA_DANGER_PCT: u8 = 90;
const QUOTA_DIAL_SKEW_MS: i64 = 60_000;
const DIFF_REVIEW_TAG: &str = "diff_review";
const DIFF_REVIEW_SCAN_LIMIT: usize = 5_000;

/// Compact worst-case quota headline (`{pct, window, health}`) for cold-boot rail badges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ChromeQuotaTop {
    pub(crate) pct: Option<u8>,
    pub(crate) window: String,
    pub(crate) health: &'static str,
}

/// Compact live agent roster counts (`{working, idle, online}`) for cold-boot rail badges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ChromeAgentsCounts {
    pub(crate) working: usize,
    pub(crate) idle: usize,
    pub(crate) online: usize,
}

/// Extended rail-badge fields spliced into SSE `event: chrome_summary`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ChromeRailExtras {
    pub(crate) flywheel_needs_you: usize,
    pub(crate) quota_top: Option<ChromeQuotaTop>,
    pub(crate) agents_counts: ChromeAgentsCounts,
    pub(crate) diff_attention: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ChromeExtrasDirty {
    pub(crate) flywheel: bool,
    pub(crate) quota: bool,
    pub(crate) agents: bool,
    pub(crate) diff: bool,
}

impl ChromeExtrasDirty {
    pub(crate) const ALL: Self =
        Self { flywheel: true, quota: true, agents: true, diff: true };

    pub(crate) const fn any(self) -> bool {
        self.flywheel || self.quota || self.agents || self.diff
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.flywheel |= other.flywheel;
        self.quota |= other.quota;
        self.agents |= other.agents;
        self.diff |= other.diff;
    }
}

/// Lightweight immutable snapshot of watched sets used inside `drain_store_cursor` to classify
/// incoming Store events without recomputing on routine `agent:*` heartbeats.
#[derive(Debug, Clone, Default)]
pub(crate) struct ChromeExtrasWatch {
    pub(crate) online_agents: BTreeSet<String>,
    pub(crate) working_agents: BTreeSet<String>,
    pub(crate) diff_review_ids: BTreeSet<String>,
}

/// Per-store-cursor rail-extras state with independent dirty flags and next-expiry horizons.
#[derive(Debug, Clone)]
pub(crate) struct ChromeExtrasState {
    pub(crate) dirty: ChromeExtrasDirty,
    pub(crate) value: ChromeRailExtras,
    pub(crate) watch: ChromeExtrasWatch,
    next_flywheel_expiry_ms: Option<i64>,
    next_quota_expiry_ms: Option<i64>,
    next_agents_expiry_ms: Option<i64>,
    last_telemetry_stamp: Option<DbFileStamp>,
}

impl ChromeExtrasState {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            dirty: if enabled { ChromeExtrasDirty::ALL } else { ChromeExtrasDirty::default() },
            value: ChromeRailExtras::default(),
            watch: ChromeExtrasWatch::default(),
            next_flywheel_expiry_ms: None,
            next_quota_expiry_ms: None,
            next_agents_expiry_ms: None,
            last_telemetry_stamp: None,
        }
    }

    pub(crate) fn reset(&mut self, enabled: bool) {
        *self = Self::new(enabled);
    }

    /// Marks time-bounded slices dirty when a defer, quota reset/stale/block, agent liveness
    /// horizon, or silent sibling `telemetry.db` write crosses `now_ms`.
    pub(crate) fn poll_expiries(&mut self, store_path: &Path, now_ms: i64) {
        if self.next_flywheel_expiry_ms.is_some_and(|ts| now_ms >= ts) {
            self.dirty.flywheel = true;
        }
        if self.next_quota_expiry_ms.is_some_and(|ts| now_ms >= ts) {
            self.dirty.quota = true;
        }
        if self.next_agents_expiry_ms.is_some_and(|ts| now_ms >= ts) {
            self.dirty.agents = true;
        }
        if !self.dirty.quota {
            if let Some(prev) = self.last_telemetry_stamp {
                let cur = telemetry_db_stamp(store_path);
                if cur != prev {
                    self.last_telemetry_stamp = Some(cur);
                    self.dirty.quota = true;
                }
            }
        }
    }

    /// Refreshes only the slices marked in `self.dirty` inside one blocking call, isolating
    /// multi-user `diff_attention` counts by `viewer`.
    pub(crate) fn refresh_dirty_sync_for_viewer(
        &mut self,
        cfg: &ServerConfig,
        store: &Store,
        store_path: &Path,
        viewer: Option<&crate::api_tasks_view::ViewerIdentity>,
        now_ms: i64,
    ) {
        let todo = self.dirty;
        if !todo.any() {
            return;
        }
        self.dirty = ChromeExtrasDirty::default();
        let (disabled, _) =
            disabled_plugin_names_or_warn_with_stamp(store, cfg.config_path.as_deref());
        if todo.flywheel {
            let (count, exp) =
                compute_flywheel_needs_you(cfg, store, store_path, &disabled, now_ms);
            self.value.flywheel_needs_you = count;
            self.next_flywheel_expiry_ms = exp;
        }
        if todo.quota {
            self.last_telemetry_stamp = Some(telemetry_db_stamp(store_path));
            let (top, exp) = compute_quota_top(cfg, store, &disabled, now_ms);
            self.value.quota_top = top;
            self.next_quota_expiry_ms = exp;
        }
        if todo.agents {
            let (counts, online, working, exp) =
                compute_agents_counts(cfg, store, &disabled, now_ms);
            self.value.agents_counts = counts;
            self.watch.online_agents = online;
            self.watch.working_agents = working;
            self.next_agents_expiry_ms = exp;
        }
        if todo.diff {
            let (count, ids) = compute_diff_attention_for(store, &disabled, viewer);
            self.value.diff_attention = count;
            self.watch.diff_review_ids = ids;
        }
    }
}

const MAX_CHROME_EXTRAS_CACHE: usize = 64;
const FLYWHEEL_WARMING_RECHECK_MS: i64 = 2_000;

/// Per-store, viewer-isolated key matching `compute_chrome_summary_cached` so multi-user
/// `diff_attention` counts never leak across viewers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ChromeExtrasKey {
    store_path: PathBuf,
    store_id: String,
    viewer: (Vec<String>, Option<String>),
}

impl ChromeExtrasKey {
    pub(crate) fn new(store_path: &Path, store_id: &str, viewer: &ViewerIdentity) -> Self {
        Self {
            store_path: store_path.to_path_buf(),
            store_id: store_id.to_string(),
            viewer: viewer.cache_key(),
        }
    }
}

/// Lock-free [`DomainRevTable`] revision snapshot fencing each [`ChromeRailExtras`] slice
/// independently so `/api/boot` and SSE reuse unchanged slices without recomputing them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChromeExtrasRevs {
    table_id: usize,
    ddl_gen: u64,
    plugins_gate: u64,
    settings: u64,
    flywheel: u64,
    tasks: u64,
    quota: u64,
    agents: u64,
    diff: u64,
}

impl ChromeExtrasRevs {
    pub(crate) fn capture(table: &DomainRevTable) -> Self {
        Self {
            table_id: std::ptr::from_ref(table) as usize,
            ddl_gen: table.ddl_reset_gen(),
            plugins_gate: table.plugins_gate_rev(),
            settings: table.core_rev(CoreDomain::Settings),
            flywheel: table.core_rev(CoreDomain::Flywheel),
            tasks: table.core_rev(CoreDomain::Tasks),
            quota: table.core_rev(CoreDomain::Quota),
            agents: table.core_rev(CoreDomain::Agents),
            diff: table.core_rev(CoreDomain::Diff),
        }
    }

    fn dirty_since(&self, prev: &Self) -> ChromeExtrasDirty {
        if self.table_id != prev.table_id
            || self.ddl_gen != prev.ddl_gen
            || self.plugins_gate > prev.plugins_gate
        {
            return ChromeExtrasDirty::ALL;
        }
        let cfg_changed = self.settings > prev.settings;
        ChromeExtrasDirty {
            flywheel: cfg_changed || self.flywheel > prev.flywheel || self.tasks > prev.tasks,
            quota: cfg_changed || self.quota > prev.quota,
            agents: cfg_changed || self.agents > prev.agents,
            diff: self.diff > prev.diff,
        }
    }

    fn at_least(&self, prev: &Self) -> bool {
        self.table_id != prev.table_id
            || self.ddl_gen > prev.ddl_gen
            || (self.ddl_gen == prev.ddl_gen
                && self.plugins_gate >= prev.plugins_gate
                && self.settings >= prev.settings
                && self.flywheel >= prev.flywheel
                && self.tasks >= prev.tasks
                && self.quota >= prev.quota
                && self.agents >= prev.agents
                && self.diff >= prev.diff)
    }
}

#[derive(Clone)]
struct ChromeExtrasEntry {
    state: ChromeExtrasState,
    revs: ChromeExtrasRevs,
    updated_at: Instant,
}

/// Borrowed inputs for a shared [`ChromeExtrasCache`] lookup or incremental refresh.
pub(crate) struct ChromeExtrasReq<'a> {
    pub(crate) cfg: &'a ServerConfig,
    pub(crate) store: &'a Store,
    pub(crate) store_path: &'a Path,
    pub(crate) store_id: &'a str,
    pub(crate) viewer: &'a ViewerIdentity,
    pub(crate) now_ms: i64,
}

/// Shared, bounded, single-flight [`ChromeExtrasState`] cache maintained by SSE
/// `event: chrome_summary` and reused by `GET /api/boot` (with lazy per-slice fallback).
#[derive(Default)]
pub(crate) struct ChromeExtrasCache {
    entries: RwLock<HashMap<ChromeExtrasKey, ChromeExtrasEntry>>,
    flights: Mutex<HashMap<ChromeExtrasKey, Arc<Mutex<()>>>>,
    #[cfg(test)]
    pub(crate) hits: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    pub(crate) refreshes: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    pub(crate) flywheel_refreshes: std::sync::atomic::AtomicU64,
}

impl ChromeExtrasCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn prepare_candidate(
        &self,
        key: &ChromeExtrasKey,
        revs: ChromeExtrasRevs,
        store_path: &Path,
        now_ms: i64,
        force_dirty: ChromeExtrasDirty,
    ) -> ChromeExtrasState {
        let entry = self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned();
        let Some(entry) = entry else {
            return ChromeExtrasState::new(true);
        };
        let mut state = entry.state;
        state.dirty = revs.dirty_since(&entry.revs);
        state.dirty.merge(force_dirty);
        state.poll_expiries(store_path, now_ms);
        state
    }

    fn flight_lock(&self, key: &ChromeExtrasKey) -> Arc<Mutex<()>> {
        let mut g = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_CHROME_EXTRAS_CACHE && !g.contains_key(key) {
            g.retain(|_, lk| Arc::strong_count(lk) > 1);
        }
        Arc::clone(g.entry(key.clone()).or_insert_with(|| Arc::new(Mutex::new(()))))
    }

    fn store_entry(&self, key: ChromeExtrasKey, state: ChromeExtrasState, revs: ChromeExtrasRevs) {
        let mut g = self.entries.write().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = g.get(&key) {
            if !revs.at_least(&prev.revs) {
                return;
            }
        } else {
            while g.len() >= MAX_CHROME_EXTRAS_CACHE {
                let Some(oldest) = g
                    .iter()
                    .min_by_key(|(_, v)| v.updated_at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                g.remove(&oldest);
            }
        }
        g.insert(key, ChromeExtrasEntry { state, revs, updated_at: Instant::now() });
    }

    /// Returns a fresh [`ChromeExtrasState`] for `revs`, short-circuiting in `O(1)` when all four
    /// slices are clean and otherwise refreshing only dirty/expired slices under a per-key lock.
    pub(crate) async fn get_or_refresh(
        self: &Arc<Self>,
        req: ChromeExtrasReq<'_>,
        revs: ChromeExtrasRevs,
        force_dirty: ChromeExtrasDirty,
    ) -> Result<ChromeExtrasState, ApiErr> {
        let key = ChromeExtrasKey::new(req.store_path, req.store_id, req.viewer);
        let cand = self.prepare_candidate(&key, revs, req.store_path, req.now_ms, force_dirty);
        if !cand.dirty.any() {
            #[cfg(test)]
            self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(cand);
        }
        let cache = Arc::clone(self);
        let (cfg, st, sp, viewer, now_ms) = (
            req.cfg.clone(),
            req.store.clone(),
            req.store_path.to_path_buf(),
            req.viewer.clone(),
            req.now_ms,
        );
        blocking(move || {
            let lock = cache.flight_lock(&key);
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut state = cache.prepare_candidate(&key, revs, &sp, now_ms, force_dirty);
            if !state.dirty.any() {
                #[cfg(test)]
                cache.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Ok(state);
            }
            #[cfg(test)]
            {
                cache.refreshes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if state.dirty.flywheel {
                    cache.flywheel_refreshes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            state.refresh_dirty_sync_for_viewer(&cfg, &st, &sp, Some(&viewer), now_ms);
            cache.store_entry(key, state.clone(), revs);
            Ok(state)
        })
        .await
    }

    /// Refreshes an SSE cursor's [`ChromeExtrasState`], reusing and publishing into the shared
    /// cache whenever `rev_hub`'s table is in-memory fresh so `/api/boot` hits the warm snapshot.
    pub(crate) async fn refresh_for_sse(
        self: &Arc<Self>,
        req: ChromeExtrasReq<'_>,
        rev_hub: &DomainRevHub,
        current: &ChromeExtrasState,
        initial: bool,
    ) -> Result<ChromeExtrasState, ApiErr> {
        let tbl = rev_hub.get_or_register(req.store_id, req.store_path);
        if tbl.is_in_memory_fresh(true, true) || tbl.try_reconcile_telemetry_only(true) {
            let revs = ChromeExtrasRevs::capture(&tbl);
            let force = if initial { ChromeExtrasDirty::default() } else { current.dirty };
            return self.get_or_refresh(req, revs, force).await;
        }
        let mut extras = current.clone();
        let (cfg, st, sp, viewer, now_ms) = (
            req.cfg.clone(),
            req.store.clone(),
            req.store_path.to_path_buf(),
            req.viewer.clone(),
            req.now_ms,
        );
        blocking(move || {
            extras.refresh_dirty_sync_for_viewer(&cfg, &st, &sp, Some(&viewer), now_ms);
            Ok(extras)
        })
        .await
    }
}

fn event_node_id(ev: &StoreEvent) -> &str {
    let raw = ev
        .payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(ev.target.as_str());
    raw.strip_prefix("node:").unwrap_or(raw)
}

fn payload_list_has_tag(payload: &Value, key: &str, needle: &str) -> bool {
    payload
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|tags| tags.iter().filter_map(Value::as_str).any(|t| t == needle))
}

fn payload_has_tag(payload: &Value, needle: &str) -> bool {
    payload_list_has_tag(payload, "tags", needle)
}

fn payload_tag_mut_has(payload: &Value, needle: &str) -> bool {
    payload_list_has_tag(payload, "tags", needle) || payload_list_has_tag(payload, "delta", needle)
}

fn is_flywheel_node_id(id: &str) -> bool {
    id.starts_with("flywheel")
        || id.starts_with("state:flywheel:")
        || id.contains("merge_train")
        || id.contains("promote_train")
        || id.contains("task_dispatch")
}

fn agent_put_changes_counts(ev: &StoreEvent, id: &str, watch: &ChromeExtrasWatch) -> bool {
    if ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let has_tags = ev.payload.get("tags").and_then(Value::as_array).is_some();
    if has_tags && payload_has_tag(&ev.payload, TAG_HUMAN) && !payload_has_tag(&ev.payload, TAG_AGENT)
    {
        return watch.online_agents.contains(id);
    }
    let Some(body) = ev.payload.get("body").and_then(Value::as_object) else {
        return true;
    };
    let meta = body.get("meta").and_then(Value::as_object);
    let retired = payload_has_tag(&ev.payload, "retired")
        || meta.and_then(|m| m.get("retired")).and_then(Value::as_bool) == Some(true)
        || meta
            .and_then(|m| m.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("retired"));
    let offline = retired
        || payload_has_tag(&ev.payload, TAG_OFFLINE)
        || body.get("offline").and_then(Value::as_bool) == Some(true);
    let has_work = body
        .get("working_on")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let active_turn = !offline
        && meta.and_then(|m| m.get(META_ACTIVE_TURN)).and_then(Value::as_bool) == Some(true);
    let now_online = !offline;
    let now_working = now_online && (has_work || active_turn);
    let was_online = watch.online_agents.contains(id);
    let was_working = watch.working_agents.contains(id);
    now_online != was_online || now_working != was_working
}

/// Classifies which rail-extra slices (if any) a Store event can affect.
/// Routine heartbeats from already-online agents whose working state is unchanged return all-false.
pub(crate) fn classify_chrome_extras_event(
    ev: &StoreEvent,
    tasks_hit: bool,
    need: ChromeExtrasDirty,
    watch: &ChromeExtrasWatch,
) -> ChromeExtrasDirty {
    let mut out = ChromeExtrasDirty::default();
    if !need.any() {
        return out;
    }
    if tasks_hit && need.flywheel {
        out.flywheel = true;
    }
    let kind = ev.kind.as_str();
    if kind == StoreEventKind::TablePut.as_str()
        || kind == StoreEventKind::TablePatch.as_str()
        || kind == StoreEventKind::TableDeleted.as_str()
    {
        match ev.payload.get("table").and_then(Value::as_str) {
            None | Some("") => out.merge(need),
            Some(t) if t == PluginRecord::SCHEMA.name => out.merge(need),
            Some("quota_profiles" | "quota_snapshots") if need.quota => out.quota = true,
            Some("task_dispatch_entries") if need.flywheel => out.flywheel = true,
            _ => {}
        }
        return out;
    }
    if matches!(
        kind,
        QUOTA_UPDATED_EVENT | "usage.synced" | "config.updated" | "settings.updated"
    ) {
        out.quota |= need.quota;
        return out;
    }
    if kind == PLUGIN_STATUS_EVENT_KIND {
        out.merge(need);
        return out;
    }
    if kind == StoreEventKind::NodePut.as_str() {
        let id = event_node_id(ev);
        if need.flywheel && is_flywheel_node_id(id) {
            out.flywheel = true;
        }
        if need.agents
            && (id.starts_with("agent:")
                || watch.online_agents.contains(id)
                || payload_has_tag(&ev.payload, TAG_AGENT))
            && agent_put_changes_counts(ev, id, watch)
        {
            out.agents = true;
        }
        if need.diff
            && (id.starts_with("diff:review:")
                || watch.diff_review_ids.contains(id)
                || payload_has_tag(&ev.payload, DIFF_REVIEW_TAG))
        {
            out.diff = true;
        }
        return out;
    }
    if kind == StoreEventKind::NodeTagsAdded.as_str()
        || kind == StoreEventKind::NodeTagsRemoved.as_str()
    {
        let id = event_node_id(ev);
        if need.flywheel && (id.is_empty() || is_flywheel_node_id(id)) {
            out.flywheel = true;
        }
        if need.agents
            && (id.is_empty()
                || id.starts_with("agent:")
                || watch.online_agents.contains(id)
                || payload_tag_mut_has(&ev.payload, TAG_AGENT))
        {
            out.agents = true;
        }
        if need.diff
            && (id.is_empty()
                || id.starts_with("diff:review:")
                || watch.diff_review_ids.contains(id)
                || payload_tag_mut_has(&ev.payload, DIFF_REVIEW_TAG))
        {
            out.diff = true;
        }
        return out;
    }
    if kind == StoreEventKind::NodeDeleted.as_str() {
        let id = event_node_id(ev);
        if need.flywheel && (id.is_empty() || is_flywheel_node_id(id)) {
            out.flywheel = true;
        }
        if need.agents && (watch.online_agents.contains(id) || id.is_empty()) {
            out.agents = true;
        }
        if need.diff
            && (id.starts_with("diff:review:")
                || watch.diff_review_ids.contains(id)
                || id.is_empty())
        {
            out.diff = true;
        }
        return out;
    }
    if need.flywheel && kind.starts_with("flywheel.") {
        out.flywheel = true;
    }
    out
}

fn fold_future_min(slot: &mut Option<i64>, candidate: Option<i64>, now_ms: i64) {
    if let Some(ts) = candidate.filter(|&ts| ts > now_ms) {
        *slot = Some(slot.map_or(ts, |cur| cur.min(ts)));
    }
}

fn compute_flywheel_needs_you(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    disabled: &BTreeSet<String>,
    now_ms: i64,
) -> (usize, Option<i64>) {
    if disabled.contains("flywheel") {
        return (0, None);
    }
    // Use the bounded seed first so a cold store (head_seq > 256) never blocks `/api/boot` or SSE
    // on a synchronous 250k-event backfill; once backfilled, refresh incrementally as before.
    let Ok(seeded) =
        seed_dashboard_snapshot_bounded(cfg.config_path.as_deref(), store, store_path, now_ms)
    else {
        return (0, None);
    };
    let snap = if seeded.warming {
        spawn_flywheel_bg_refresh(cfg, store, store_path);
        seeded
    } else {
        match refresh_flywheel_snapshot_sync(cfg.config_path.as_deref(), store, store_path, now_ms)
        {
            Ok(fresh) => fresh,
            Err(_) => return (0, None),
        }
    };
    let mut next_exp = snap.next_defer_expiry_ms.filter(|&ts| ts > now_ms);
    if snap.warming {
        fold_future_min(&mut next_exp, Some(now_ms.saturating_add(FLYWHEEL_WARMING_RECHECK_MS)), now_ms);
    }
    let dash = project_dashboard_json_with_tz(&snap, FlywheelWindow::H24, None, None, 0, now_ms);
    let count = dash
        .pointer("/verdict/needs_you_count")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(usize::MAX as u64) as usize;
    (count, next_exp)
}

pub(crate) fn format_quota_window_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    if ms < 60_000 {
        return format!("{}s", ((ms as f64) / 1_000.0).round().max(1.0) as i64);
    }
    if ms < 3_600_000 {
        return format!("{}m", ((ms as f64) / 60_000.0).round().max(1.0) as i64);
    }
    if ms < 86_400_000 || ms % 86_400_000 != 0 {
        let hrs = (ms as f64) / 3_600_000.0;
        let rounded = hrs.round();
        if (hrs - rounded).abs() < 1e-9 {
            return format!("{}h", rounded as i64);
        }
        return format!("{hrs:.1}h");
    }
    format!("{}d", ((ms as f64) / 86_400_000.0).round().max(1.0) as i64)
}

fn constraint_window_label(c: &QuotaConstraint) -> String {
    if let Some(ms) = c.window_ms().filter(|&ms| ms > 0) {
        return format_quota_window_ms(ms);
    }
    match c {
        QuotaConstraint::CreditBalance { .. } => "balance".to_string(),
        QuotaConstraint::ProvisionedCapacity { .. } | QuotaConstraint::LocalCapacity { .. } => {
            "live".to_string()
        }
        _ => String::new(),
    }
}

fn profile_window_for(profile: &QuotaProfile, constraint_id: &str) -> String {
    profile
        .constraints
        .iter()
        .find(|c| c.constraint_id() == constraint_id)
        .map(constraint_window_label)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            profile
                .primary_rolling_budget()
                .map(constraint_window_label)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            profile
                .constraints
                .iter()
                .map(constraint_window_label)
                .find(|s| !s.is_empty())
        })
        .unwrap_or_default()
}

fn fraction_to_pct(used: f64) -> u8 {
    if !used.is_finite() {
        return 0;
    }
    (used.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// Projects one `QuotaProfile` to `(health_rank, ChromeQuotaTop)` mirroring `HEALTH_RANK` in
/// `plugins/models/ui/quota_schema.ts` (`blocked < exhausted < danger < warn < stale < ok < unmetered`).
pub(crate) fn evaluate_quota_profile(p: &QuotaProfile, now_ms: i64) -> Option<(u8, ChromeQuotaTop)> {
    if p.active_block_until_ms(now_ms).is_some() {
        let win = profile_window_for(p, "");
        return Some((0, ChromeQuotaTop { pct: Some(100), window: win, health: "blocked" }));
    }
    if p.is_purely_unmetered() {
        return Some((
            6,
            ChromeQuotaTop { pct: None, window: String::new(), health: "unmetered" },
        ));
    }
    let pressure = p.headline_pressure_at(now_ms);
    if p.is_stale_at(now_ms) {
        let (pct, window) = match pressure {
            Some(ref pr) => {
                (Some(fraction_to_pct(pr.used_fraction)), profile_window_for(p, &pr.constraint_id))
            }
            None => (None, profile_window_for(p, "")),
        };
        return Some((4, ChromeQuotaTop { pct, window, health: "stale" }));
    }
    if let Some(pr) = pressure {
        let pct = fraction_to_pct(pr.used_fraction);
        let window = profile_window_for(p, &pr.constraint_id);
        let (rank, norm_pct, health) = if pr.blocked || pr.remaining_fraction <= 0.0 || pct >= 100 {
            (1, Some(100), "exhausted")
        } else if pct >= QUOTA_DANGER_PCT {
            (2, Some(pct), "danger")
        } else if pct >= QUOTA_WARN_PCT {
            (3, Some(pct), "warn")
        } else {
            (5, Some(pct), "ok")
        };
        return Some((rank, ChromeQuotaTop { pct: norm_pct, window, health }));
    }
    if p.reported_errors_429().unwrap_or(0) > 0 {
        return Some((
            3,
            ChromeQuotaTop { pct: None, window: profile_window_for(p, ""), health: "warn" },
        ));
    }
    None
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct QuotaDialConfig {
    quota_dial: Option<String>,
    pub(crate) disabled_providers: BTreeSet<String>,
}

fn parse_quota_dial_config(
    root: Option<&serde_json::Map<String, Value>>,
) -> Result<QuotaDialConfig, String> {
    let Some(models) = root.and_then(|r| r.get("models")).and_then(Value::as_object) else {
        return Ok(QuotaDialConfig::default());
    };
    let quota_dial = match models.get("quota_dial") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(_) => return Err("invalid [models].quota_dial: expected string or null".to_string()),
    };
    let raw_disabled = models
        .get("disabled_providers")
        .and_then(Value::as_array)
        .or_else(|| models.get("blocked_providers").and_then(Value::as_array))
        .or_else(|| {
            models
                .get("policy")
                .and_then(Value::as_object)
                .and_then(|p| p.get("blocked_providers"))
                .and_then(Value::as_array)
        });
    let disabled_providers = raw_disabled
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(QuotaDialConfig { quota_dial, disabled_providers })
}

pub(crate) fn resolve_quota_dial_config(cfg: &ServerConfig) -> Result<QuotaDialConfig, String> {
    let paths = resolve_settings_paths(cfg);
    let base = paths.bundle_path.as_deref().or(cfg.config_path.as_deref());
    let overlay = paths.user_path.as_deref().filter(|u| Some(*u) != base);
    let root = load_merged_config_root(base, overlay)?;
    parse_quota_dial_config(root.as_ref())
}

fn effective_provider_lc(p: &QuotaProfile) -> String {
    let trimmed = p.provider.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

pub(crate) fn is_quota_profile_visible(p: &QuotaProfile, disabled_providers: &BTreeSet<String>) -> bool {
    if let Some(meta) = p.meta.as_ref().and_then(Value::as_object) {
        if meta.get("hidden").and_then(Value::as_bool) == Some(true) {
            return false;
        }
        let enabled = meta
            .get("provider_enabled")
            .or_else(|| meta.get("providerEnabled"))
            .and_then(Value::as_bool);
        if enabled == Some(false) {
            return false;
        }
    }
    !disabled_providers.contains(&effective_provider_lc(p))
}

fn parse_profile_dial(p: &QuotaProfile) -> Option<QuotaDialSignal> {
    let raw = p
        .meta
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|m| m.get("dial"))
        .filter(|v| !v.is_null())?;
    serde_json::from_value::<QuotaDialSignal>(raw.clone()).ok()?.normalized().ok()
}

/// Projects matching `meta.dial` profiles, mirroring `projectQuotaDialSignal` and
/// `buildPluginWiredPill` in `plugins/models/ui/quota_schema.ts` (blocked > fresh > stale).
fn select_plugin_dial_top(
    candidates: &[(&QuotaProfile, &QuotaDialSignal)],
    now_ms: i64,
) -> (Option<ChromeQuotaTop>, Option<i64>) {
    let mut next_exp: Option<i64> = None;
    let mut best: Option<(u8, f64, i64, &str, ChromeQuotaTop)> = None;
    for &(p, sig) in candidates {
        let block_until = p.active_block_until_ms(now_ms);
        fold_future_min(&mut next_exp, block_until, now_ms);
        let stale_after_ms = sig.stale_after_ms.unwrap_or_else(|| p.effective_stale_after_ms());
        let ts_ms = sig.ts_ms.or_else(|| (p.updated_ms > 0).then_some(p.updated_ms));
        if let Some(ts) = ts_ms.filter(|&ts| ts > 0) {
            if ts > now_ms.saturating_add(QUOTA_DIAL_SKEW_MS) {
                fold_future_min(&mut next_exp, Some(ts.saturating_sub(QUOTA_DIAL_SKEW_MS)), now_ms);
            } else {
                fold_future_min(
                    &mut next_exp,
                    Some(ts.saturating_add(stale_after_ms).saturating_add(1)),
                    now_ms,
                );
            }
        }
        let is_fresh = ts_ms.is_some_and(|ts| {
            ts > 0
                && ts <= now_ms.saturating_add(QUOTA_DIAL_SKEW_MS)
                && now_ms.saturating_sub(ts) <= stale_after_ms
        });
        let window = sig
            .window
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| profile_window_for(p, ""));
        let zero_cap_blocked = sig.cap == Some(0.0) && sig.ratio.is_none();
        let has_sample = zero_cap_blocked
            || sig.ratio.is_some()
            || matches!((sig.value, sig.cap), (Some(_), Some(c)) if c > 0.0);
        let fresh_guardrail_block = is_fresh
            && p.constraints.iter().any(|c| {
                matches!(c, QuotaConstraint::SharedPoolGuardrail { would_trigger: Some(true), .. })
            });
        let cand = if block_until.is_some()
            || fresh_guardrail_block
            || (is_fresh && zero_cap_blocked)
        {
            Some((3_u8, 100.0, ChromeQuotaTop { pct: Some(100), window, health: "blocked" }))
        } else if !has_sample && ts_ms.is_none() {
            None
        } else if !is_fresh {
            Some((1_u8, -1.0, ChromeQuotaTop { pct: None, window, health: "stale" }))
        } else {
            let raw_ratio = sig
                .ratio
                .filter(|r| r.is_finite() && *r >= 0.0)
                .or(match (sig.value, sig.cap) {
                    (Some(v), Some(c)) if c > 0.0 => Some(v / c),
                    _ => None,
                })
                .filter(|r| r.is_finite() && *r >= 0.0);
            raw_ratio.map(|r| {
                let danger_pct = sig
                    .danger_pct
                    .unwrap_or_else(|| f64::from(QUOTA_DANGER_PCT).max(sig.warn_pct.unwrap_or(0.0)));
                let warn_pct = sig.warn_pct.unwrap_or(f64::from(QUOTA_WARN_PCT)).min(danger_pct);
                let prox = (r * 10_000.0).round() / 100.0;
                let health = if prox >= danger_pct {
                    "danger"
                } else if prox >= warn_pct {
                    "warn"
                } else {
                    "ok"
                };
                (2_u8, prox, ChromeQuotaTop { pct: Some(fraction_to_pct(r)), window, health })
            })
        };
        let Some((rank, prox, top)) = cand else {
            continue;
        };
        let ts_ord = ts_ms.unwrap_or(0);
        let replace = match &best {
            None => true,
            Some((br, bp, bt, bk, _)) => {
                if rank != *br {
                    rank > *br
                } else if (prox - *bp).abs() > 1e-6 {
                    prox > *bp
                } else if ts_ord != *bt {
                    ts_ord > *bt
                } else {
                    p.bucket_key.as_str() < *bk
                }
            }
        };
        if replace {
            best = Some((rank, prox, ts_ord, p.bucket_key.as_str(), top));
        }
    }
    (best.map(|(_, _, _, _, top)| top), next_exp)
}

fn select_default_quota_top(
    profiles: &[&QuotaProfile],
    now_ms: i64,
) -> (Option<ChromeQuotaTop>, Option<i64>) {
    let mut next_exp: Option<i64> = None;
    let mut best: Option<(u8, i16, &str, ChromeQuotaTop)> = None;
    for &p in profiles {
        fold_future_min(&mut next_exp, p.active_block_until_ms(now_ms), now_ms);
        if p.updated_ms > 0 && !p.is_purely_unmetered() {
            let stale_at = p
                .updated_ms
                .saturating_add(p.effective_stale_after_ms())
                .saturating_add(1);
            fold_future_min(&mut next_exp, Some(stale_at), now_ms);
        }
        for c in &p.constraints {
            fold_future_min(&mut next_exp, c.reset_at_ms(), now_ms);
        }
        let Some((rank, top)) = evaluate_quota_profile(p, now_ms) else {
            continue;
        };
        let pct_ord = top.pct.map_or(-1_i16, i16::from);
        let replace = match &best {
            None => true,
            Some((br, bp, bk, _)) => {
                rank < *br
                    || (rank == *br && pct_ord > *bp)
                    || (rank == *br && pct_ord == *bp && p.bucket_key.as_str() < *bk)
            }
        };
        if replace {
            best = Some((rank, pct_ord, p.bucket_key.as_str(), top));
        }
    }
    (best.map(|(_, _, _, top)| top), next_exp)
}

fn select_quota_top(
    profiles: &[&QuotaProfile],
    dial_cfg: &QuotaDialConfig,
    now_ms: i64,
) -> (Option<ChromeQuotaTop>, Option<i64>) {
    let visible: Vec<&QuotaProfile> = profiles
        .iter()
        .copied()
        .filter(|p| is_quota_profile_visible(p, &dial_cfg.disabled_providers))
        .collect();
    if let Some(explicit) = dial_cfg
        .quota_dial
        .as_deref()
        .filter(|s| !s.eq_ignore_ascii_case(QUOTA_DIAL_DEFAULT_MODE))
    {
        let parsed: Vec<(&QuotaProfile, Option<QuotaDialSignal>)> =
            visible.iter().map(|&p| (p, parse_profile_dial(p))).collect();
        let by_source: Vec<(&QuotaProfile, &QuotaDialSignal)> = parsed
            .iter()
            .filter_map(|(p, d)| d.as_ref().filter(|s| s.source.eq_ignore_ascii_case(explicit)).map(|s| (*p, s)))
            .collect();
        if !by_source.is_empty() {
            return select_plugin_dial_top(&by_source, now_ms);
        }
        let target_lc = explicit.to_ascii_lowercase();
        let by_prov: Vec<(&QuotaProfile, Option<&QuotaDialSignal>)> = parsed
            .iter()
            .filter(|(p, _)| effective_provider_lc(p) == target_lc)
            .map(|(p, d)| (*p, d.as_ref()))
            .collect();
        let by_prov_dial: Vec<(&QuotaProfile, &QuotaDialSignal)> =
            by_prov.iter().filter_map(|&(p, d)| d.map(|s| (p, s))).collect();
        if !by_prov_dial.is_empty() {
            return select_plugin_dial_top(&by_prov_dial, now_ms);
        }
        if by_prov.is_empty() {
            return (None, None);
        }
        let prov_profiles: Vec<&QuotaProfile> = by_prov.into_iter().map(|(p, _)| p).collect();
        return select_default_quota_top(&prov_profiles, now_ms);
    }
    select_default_quota_top(&visible, now_ms)
}

fn compute_quota_top(
    cfg: &ServerConfig,
    store: &Store,
    disabled: &BTreeSet<String>,
    now_ms: i64,
) -> (Option<ChromeQuotaTop>, Option<i64>) {
    if disabled.contains("models") {
        return (None, None);
    }
    let dial_cfg = match resolve_quota_dial_config(cfg) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("[ui/chrome_summary] warning: failed to resolve quota_dial config: {err}");
            return (None, None);
        }
    };
    let Ok(rows) = list_quota_profiles_readonly(store) else {
        return (None, None);
    };
    let profiles: Vec<&QuotaProfile> = rows.iter().map(|r| &r.record).collect();
    select_quota_top(&profiles, &dial_cfg, now_ms)
}

fn compute_agents_counts(
    cfg: &ServerConfig,
    store: &Store,
    disabled: &BTreeSet<String>,
    now_ms: i64,
) -> (ChromeAgentsCounts, BTreeSet<String>, BTreeSet<String>, Option<i64>) {
    if disabled.contains("swarm") {
        return (ChromeAgentsCounts::default(), BTreeSet::new(), BTreeSet::new(), None);
    }
    let Ok(rows) = agent_list(store, None, None) else {
        return (ChromeAgentsCounts::default(), BTreeSet::new(), BTreeSet::new(), None);
    };
    let mut counts = ChromeAgentsCounts::default();
    let mut online_ids = BTreeSet::new();
    let mut working_ids = BTreeSet::new();
    let mut next_exp: Option<i64> = None;
    let stale_horizon_ms = cfg
        .stale_after_secs
        .saturating_add(1)
        .saturating_mul(1_000)
        .min(i64::MAX as u64) as i64;
    for actor in &rows {
        if actor.is_human() && !actor.tags.iter().any(|t| t == TAG_AGENT) {
            continue;
        }
        let (online, _, _) = eval_actor_liveness(actor, cfg.stale_after_secs, now_ms);
        let retired = classify_actor_lifecycle(actor, cfg.stale_after_secs, now_ms)
            == ActorLifecycle::EphemeralRetired;
        if !online || retired {
            continue;
        }
        counts.online += 1;
        online_ids.insert(actor.id.clone());
        if actor.working_on.is_some() || actor.is_turn_active() {
            counts.working += 1;
            working_ids.insert(actor.id.clone());
        } else {
            counts.idle += 1;
        }
        let last_ms = actor.heartbeat_ms.unwrap_or(actor.updated_at);
        if last_ms > 0 {
            fold_future_min(&mut next_exp, Some(last_ms.saturating_add(stale_horizon_ms)), now_ms);
        }
    }
    (counts, online_ids, working_ids, next_exp)
}

fn diff_review_in_attention_for(
    body: &Value,
    viewer: Option<&crate::api_tasks_view::ViewerIdentity>,
) -> bool {
    let Some(review) = body.get("review").and_then(Value::as_object) else {
        return false;
    };
    if matches!(
        review.get("state").and_then(Value::as_str),
        Some("landed" | "abandoned")
    ) {
        return false;
    }
    let strict_viewer = viewer.filter(|v| v.is_multi_user());
    let participants = review.get("participants").and_then(Value::as_array);
    if let Some(v) = strict_viewer {
        let matches_part = |p: &Value| -> bool {
            if p.get("kind").and_then(Value::as_str).is_some_and(|k| k != "human") {
                return false;
            }
            p.get("principal")
                .and_then(Value::as_str)
                .is_some_and(|s| v.matches_principal(s))
                || p.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| v.matches_principal(s))
        };
        if let Some(att_arr) = review.get("attention_set").and_then(Value::as_array) {
            if att_arr.iter().any(|entry| {
                let Some(pid) = entry.get("participant_id").and_then(Value::as_str) else {
                    return false;
                };
                match participants.and_then(|ps| {
                    ps.iter().find(|p| p.get("id").and_then(Value::as_str) == Some(pid))
                }) {
                    Some(p) => matches_part(p),
                    None => v.matches_principal(pid),
                }
            }) {
                return true;
            }
        }
        return participants.is_some_and(|arr| {
            arr.iter()
                .any(|p| p.get("in_attention").and_then(Value::as_bool) == Some(true) && matches_part(p))
        });
    }
    let has_set = review
        .get("attention_set")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    if has_set {
        return true;
    }
    participants.is_some_and(|arr| {
        arr.iter()
            .any(|p| p.get("in_attention").and_then(Value::as_bool) == Some(true))
    })
}

fn compute_diff_attention_for(
    store: &Store,
    disabled: &BTreeSet<String>,
    viewer: Option<&crate::api_tasks_view::ViewerIdentity>,
) -> (usize, BTreeSet<String>) {
    if disabled.contains("diff") {
        return (0, BTreeSet::new());
    }
    let Ok(nodes) = store.node_query(NodeQuery {
        tags: vec![DIFF_REVIEW_TAG.to_string()],
        limit: Some(DIFF_REVIEW_SCAN_LIMIT),
        ..Default::default()
    }) else {
        return (0, BTreeSet::new());
    };
    let mut change_keys = BTreeSet::new();
    let mut watched_ids = BTreeSet::new();
    for node in nodes {
        if diff_review_in_attention_for(&node.body, viewer) {
            let key = node
                .body
                .get("change_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(node.id.as_str())
                .to_string();
            change_keys.insert(key);
            watched_ids.insert(node.id);
        }
    }
    (change_keys.len(), watched_ids)
}

/// Splices serialized `ChromeRailExtras` fields (and `seq`) onto a cached base `chrome_summary`
/// JSON object without reparsing the cached tasks summary envelope.
pub(crate) fn splice_chrome_summary_frame(
    seq: u64,
    base_json: &[u8],
    extras: &ChromeRailExtras,
) -> Option<(String, String)> {
    let base = std::str::from_utf8(base_json).ok()?;
    let base_inner = base.strip_prefix('{')?.strip_suffix('}')?;
    let extras_json = serde_json::to_string(extras).ok()?;
    let extras_inner = extras_json.strip_prefix('{')?.strip_suffix('}')?;
    let dedup = match (base_inner.is_empty(), extras_inner.is_empty()) {
        (true, true) => String::new(),
        (true, false) => extras_inner.to_string(),
        (false, true) => base_inner.to_string(),
        (false, false) => format!("{base_inner},{extras_inner}"),
    };
    let framed = if dedup.is_empty() {
        format!("{{\"seq\":{seq}}}")
    } else {
        format!("{{\"seq\":{seq},{dedup}}}")
    };
    Some((dedup, framed))
}

const MAX_TRACE_SCOPES: usize = 64;

#[derive(Debug, Clone, Default)]
struct TraceScopeSet {
    wildcard: bool,
    agents: BTreeSet<String>,
    sessions: BTreeSet<String>,
}

/// Demand-gated SSE `trace_scopes=` filter (`*`, `agent:<id>`, `session:<id>`) for `/api/events`.
#[derive(Debug, Clone, Default)]
pub(crate) struct SseTraceFilter {
    agent: Option<String>,
    scopes: Option<TraceScopeSet>,
}

fn trace_entry_session_id(entry: &TraceEntry) -> Option<&str> {
    if let Some(sid) = entry
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(sid);
    }
    entry
        .agent_id
        .strip_prefix("session:")
        .filter(|s| !s.is_empty())
}

impl SseTraceFilter {
    pub(crate) fn matches(&self, entry: &TraceEntry) -> bool {
        let bare = entry
            .agent_id
            .strip_prefix("agent:")
            .unwrap_or(&entry.agent_id);
        if self.agent.as_deref().is_some_and(|a| a != bare) {
            return false;
        }
        let Some(ref sc) = self.scopes else {
            return true;
        };
        if sc.wildcard {
            return true;
        }
        (!entry.agent_id.starts_with("session:") && sc.agents.contains(bare))
            || trace_entry_session_id(entry).is_some_and(|sid| sc.sessions.contains(sid))
    }
}

pub(crate) fn parse_sse_trace_filter(
    q: &HashMap<String, String>,
) -> Result<Option<SseTraceFilter>, ApiErr> {
    let agent = q
        .get("agent")
        .map(|v| {
            let t = v.trim();
            t.strip_prefix("agent:").unwrap_or(t).trim()
        })
        .filter(|v| !v.is_empty())
        .map(|v| validate_identifier("principal", v))
        .transpose()?;
    let scopes = match q.get("trace_scopes") {
        None => None,
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => {
            let mut set = TraceScopeSet::default();
            let mut count = 0usize;
            for part in raw.split(',') {
                count += 1;
                if count > MAX_TRACE_SCOPES {
                    return Err(ApiErr::bad(format!(
                        "trace_scopes exceeds maximum of {MAX_TRACE_SCOPES}"
                    )));
                }
                let tok = part.trim();
                if tok.is_empty() {
                    return Err(ApiErr::bad("invalid empty scope in trace_scopes"));
                }
                if tok == "*" {
                    set.wildcard = true;
                } else if let Some(sid) = tok.strip_prefix("session:") {
                    set.sessions.insert(validate_identifier("session", sid.trim())?);
                } else if let Some(aid) = tok.strip_prefix("agent:") {
                    set.agents.insert(validate_identifier("principal", aid.trim())?);
                } else if tok.contains(':') {
                    return Err(ApiErr::bad(format!("invalid trace scope '{tok}'")));
                } else {
                    set.agents.insert(validate_identifier("principal", tok)?);
                }
            }
            Some(set)
        }
    };
    let emit_traces = match q.get("traces").map(|s| s.trim()) {
        None | Some("") | Some("0" | "false" | "FALSE") => false,
        Some("1" | "true" | "TRUE") => true,
        Some(other) => {
            return Err(ApiErr::bad(format!("invalid traces '{other}'")));
        }
    };
    Ok(emit_traces.then_some(SseTraceFilter { agent, scopes }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_models::{GuardrailCompleteness, QuotaPoolKind, SharingScope};
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    fn dial_profile(key: &str, provider: &str, dial: Value) -> QuotaProfile {
        QuotaProfile {
            bucket_key: key.into(),
            provider: provider.into(),
            display_name: key.into(),
            pool_kind: QuotaPoolKind::Slot,
            sharing_scope: SharingScope::SharedPool,
            updated_ms: NOW,
            stale_after_ms: 900_000,
            meta: Some(json!({ "dial": dial })),
            ..Default::default()
        }
    }

    #[test]
    fn parse_quota_dial_config_validates_type_and_blocked_providers() {
        let bad = json!({ "models": { "quota_dial": 7 } });
        assert!(parse_quota_dial_config(bad.as_object()).is_err());

        let blank = json!({
            "models": {
                "quota_dial": "   ",
                "policy": { "blocked_providers": [" Acme ", "BETA"] }
            }
        });
        let parsed = parse_quota_dial_config(blank.as_object()).unwrap();
        assert_eq!(parsed.quota_dial, None);
        assert_eq!(
            parsed.disabled_providers,
            BTreeSet::from(["acme".to_string(), "beta".to_string()])
        );
    }

    #[test]
    fn select_quota_top_handles_dial_thresholds_skew_blocks_and_disabled_providers() {
        // value/cap fallback + custom warnPct/dangerPct + provider-with-dial fallback + next_exp.
        let p_warn = dial_profile(
            "slot:a",
            "router",
            json!({
                "source": "slot-max",
                "value": 60.0,
                "cap": 100.0,
                "window": "5m",
                "tsMs": NOW - 10_000,
                "staleAfterMs": 300_000,
                "warnPct": 50.0,
                "dangerPct": 80.0
            }),
        );
        let cfg_prov = QuotaDialConfig {
            quota_dial: Some("router".into()),
            disabled_providers: BTreeSet::new(),
        };
        let (top, exp) = select_quota_top(&[&p_warn], &cfg_prov, NOW);
        assert_eq!(
            top,
            Some(ChromeQuotaTop { pct: Some(60), window: "5m".into(), health: "warn" })
        );
        assert_eq!(exp, Some(NOW - 10_000 + 300_000 + 1));

        // Disabled provider suppresses the pool completely.
        let cfg_blocked_prov = QuotaDialConfig {
            quota_dial: Some("slot-max".into()),
            disabled_providers: BTreeSet::from(["router".to_string()]),
        };
        assert_eq!(select_quota_top(&[&p_warn], &cfg_blocked_prov, NOW), (None, None));

        // Future-skewed (> 60s) dial is stale with pct=None and wakes when entering skew window.
        let p_future = dial_profile(
            "slot:f",
            "router",
            json!({
                "source": "slot-max",
                "ratio": 0.4,
                "window": "5m",
                "tsMs": NOW + 120_000,
                "staleAfterMs": 300_000
            }),
        );
        let cfg_src = QuotaDialConfig {
            quota_dial: Some("SLOT-MAX".into()),
            disabled_providers: BTreeSet::new(),
        };
        let (ftop, fexp) = select_quota_top(&[&p_future], &cfg_src, NOW);
        assert_eq!(
            ftop,
            Some(ChromeQuotaTop { pct: None, window: "5m".into(), health: "stale" })
        );
        assert_eq!(fexp, Some(NOW + 120_000 - QUOTA_DIAL_SKEW_MS));

        // Active circuit breaker blocks even on a stale dial sample.
        let mut p_circuit = dial_profile(
            "slot:c",
            "router",
            json!({
                "source": "slot-max",
                "ratio": 0.1,
                "window": "5m",
                "tsMs": NOW - 1_000_000,
                "staleAfterMs": 300_000
            }),
        );
        p_circuit.circuit_open_until_ms = Some(NOW + 45_000);
        let (ctop, cexp) = select_quota_top(&[&p_warn, &p_circuit], &cfg_src, NOW);
        assert_eq!(
            ctop,
            Some(ChromeQuotaTop { pct: Some(100), window: "5m".into(), health: "blocked" })
        );
        assert_eq!(cexp, Some(NOW + 45_000));

        // Fresh SharedPoolGuardrail { would_trigger: Some(true) } blocks over warn.
        let mut p_guard = dial_profile(
            "slot:g",
            "router",
            json!({ "source": "slot-max", "ratio": 0.2, "window": "5m", "tsMs": NOW }),
        );
        p_guard.constraints.push(QuotaConstraint::SharedPoolGuardrail {
            id: "g".into(),
            window_ms: 300_000,
            require_overload: false,
            endpoint_overloaded: None,
            overload_error_rate: None,
            volume_floor_met: None,
            would_trigger: Some(true),
            sample_ts_ms: Some(NOW),
            clamp_hours: None,
            completeness: GuardrailCompleteness::Complete,
            upstream_lag_ms: None,
            axes: vec![],
        });
        let (gtop, _) = select_quota_top(&[&p_warn, &p_guard], &cfg_src, NOW);
        assert_eq!(
            gtop,
            Some(ChromeQuotaTop { pct: Some(100), window: "5m".into(), health: "blocked" })
        );

        // Fresh sample without value/cap/ratio stays unknown (None), never fake 0%.
        let p_empty = dial_profile(
            "slot:e",
            "router",
            json!({ "source": "slot-max", "window": "5m", "tsMs": NOW }),
        );
        assert_eq!(select_quota_top(&[&p_empty], &cfg_src, NOW).0, None);
    }

    #[tokio::test]
    async fn shared_chrome_extras_cache_reuses_sse_snapshot_and_isolates_slices_and_viewers() {
        use axum::http::{HeaderMap, HeaderValue};
        use std::sync::atomic::Ordering;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("chrome_extras_cache.db");
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "[plugins.rbac]\nenabled = true\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:owner\"]\n[plugins.rbac.tenancy.members]\n\"human:alice\" = \"member\"\n\"human:bob\" = \"member\"\n",
        )
        .unwrap();
        let raw_store = impromptu_store::open_store_path(&db).unwrap();
        // Pre-open the sibling telemetry.db so its one-time creation doesn't change the
        // pre-read `last_telemetry_stamp` captured during the initial quota refresh.
        let _ = list_quota_profiles_readonly(&raw_store);
        let hub = DomainRevHub::new();
        let tbl = hub.get_or_register("default", &db);
        let store = crate::rev_table::wrap_store_with_rev_table(&raw_store, Arc::clone(&tbl));
        let cfg = ServerConfig::new(&db).with_config_path(&cfg_path);
        tbl.seed_from_store_sync(&store, Some(&cfg));
        assert!(tbl.is_in_memory_fresh(true, true));

        let mut alice_h = HeaderMap::new();
        alice_h.insert("x-impromptu-principal", HeaderValue::from_static("human:alice"));
        let mut bob_h = HeaderMap::new();
        bob_h.insert("x-impromptu-principal", HeaderValue::from_static("human:bob"));
        let alice = ViewerIdentity::from_request(&cfg, &alice_h);
        let bob = ViewerIdentity::from_request(&cfg, &bob_h);
        assert_ne!(alice.cache_key(), bob.cache_key());

        let cache = Arc::new(ChromeExtrasCache::new());
        let mk_req = |viewer, now_ms| ChromeExtrasReq {
            cfg: &cfg,
            store: &store,
            store_path: &db,
            store_id: "default",
            viewer,
            now_ms,
        };

        // 1. SSE warms the shared cache once.
        let cursor = ChromeExtrasState::new(true);
        let sse_state = cache
            .refresh_for_sse(mk_req(&alice, NOW), &hub, &cursor, true)
            .await
            .ok()
            .expect("initial SSE warm");
        assert_eq!(cache.refreshes.load(Ordering::Relaxed), 1);
        assert_eq!(cache.flywheel_refreshes.load(Ordering::Relaxed), 1);
        assert_eq!(cache.hits.load(Ordering::Relaxed), 0);

        // 2. `/api/boot` (and a second initial SSE cursor) reuse the snapshot with 0 recomputes.
        let revs0 = ChromeExtrasRevs::capture(&tbl);
        let boot_state = cache
            .get_or_refresh(mk_req(&alice, NOW + 100), revs0, ChromeExtrasDirty::default())
            .await
            .ok()
            .expect("boot reuse");
        assert_eq!(boot_state.value, sse_state.value);
        assert_eq!(cache.hits.load(Ordering::Relaxed), 1);
        assert_eq!(cache.refreshes.load(Ordering::Relaxed), 1);
        assert_eq!(cache.flywheel_refreshes.load(Ordering::Relaxed), 1);

        let _ = cache
            .refresh_for_sse(mk_req(&alice, NOW + 200), &hub, &cursor, true)
            .await
            .ok()
            .expect("second SSE cursor reuse");
        assert_eq!(cache.hits.load(Ordering::Relaxed), 2);
        assert_eq!(cache.flywheel_refreshes.load(Ordering::Relaxed), 1);

        // 3. Unrelated `models` / `channels` bumps stay a 0-recompute hit.
        tbl.bump_core_domains(&[CoreDomain::Models, CoreDomain::Channels]);
        let revs_unrel = ChromeExtrasRevs::capture(&tbl);
        let _ = cache
            .get_or_refresh(mk_req(&alice, NOW + 300), revs_unrel, ChromeExtrasDirty::default())
            .await
            .ok()
            .expect("unrelated bump hit");
        assert_eq!(cache.hits.load(Ordering::Relaxed), 3);
        assert_eq!(cache.refreshes.load(Ordering::Relaxed), 1);

        // 4. `quota` bump refreshes ONLY `quota` — never recomputes `flywheel_needs_you`.
        tbl.bump_core_domains(&[CoreDomain::Quota]);
        let revs_quota = ChromeExtrasRevs::capture(&tbl);
        let _ = cache
            .get_or_refresh(mk_req(&alice, NOW + 400), revs_quota, ChromeExtrasDirty::default())
            .await
            .ok()
            .expect("quota-only refresh");
        assert_eq!(cache.refreshes.load(Ordering::Relaxed), 2);
        assert_eq!(cache.flywheel_refreshes.load(Ordering::Relaxed), 1);

        // 5. `flywheel` bump refreshes `flywheel_needs_you`, and stale older `revs0` stays a hit.
        tbl.bump_core_domains(&[CoreDomain::Flywheel]);
        let revs_fly = ChromeExtrasRevs::capture(&tbl);
        let _ = cache
            .get_or_refresh(mk_req(&alice, NOW + 500), revs_fly, ChromeExtrasDirty::default())
            .await
            .ok()
            .expect("flywheel refresh");
        assert_eq!(cache.refreshes.load(Ordering::Relaxed), 3);
        assert_eq!(cache.flywheel_refreshes.load(Ordering::Relaxed), 2);
        let _ = cache
            .get_or_refresh(mk_req(&alice, NOW + 550), revs0, ChromeExtrasDirty::default())
            .await
            .ok()
            .expect("older revs hit");
        assert_eq!(cache.hits.load(Ordering::Relaxed), 4);
        assert_eq!(cache.refreshes.load(Ordering::Relaxed), 3);

        // 6. Expiry crossing triggers a targeted flywheel refresh at unchanged revs.
        let alice_key = ChromeExtrasKey::new(&db, "default", &alice);
        cache
            .entries
            .write()
            .unwrap()
            .get_mut(&alice_key)
            .unwrap()
            .state
            .next_flywheel_expiry_ms = Some(NOW + 1_000);
        let _ = cache
            .get_or_refresh(mk_req(&alice, NOW + 1_000), revs_fly, ChromeExtrasDirty::default())
            .await
            .ok()
            .expect("expiry refresh");
        assert_eq!(cache.flywheel_refreshes.load(Ordering::Relaxed), 3);

        // 7. Distinct multi-user viewer lazily initializes its own isolated entry.
        let _ = cache
            .get_or_refresh(mk_req(&bob, NOW + 1_000), revs_fly, ChromeExtrasDirty::default())
            .await
            .ok()
            .expect("bob isolated entry");
        assert_eq!(cache.flywheel_refreshes.load(Ordering::Relaxed), 4);
        assert_eq!(cache.entries.read().unwrap().len(), 2);
    }
}
