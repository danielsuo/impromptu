//! Background, singleflight, incremental Flywheel snapshot indexer & SWR cache.
//!
//! Owns all disk-config loading, bounded Store pagination, and `EventsSince`
//! timeline indexing off the HTTP request path. Latency-critical handlers in
//! [`crate::api_flywheel_hot`] and [`crate::api_flywheel_health_hot`] read
//! immutable `Arc` snapshots from this cache, trigger at most one background
//! refresh per store, and only invoke bounded cold-seed reads on an empty or
//! explicitly invalidated cache entry.

use crate::services::{db_file_stamp, file_len_mtime, DbFileStamp};
use crate::ServerConfig;
use axum::body::Bytes;
use impromptu_core::config::load_config_json;
use impromptu_store::backend::MAX_SNAPSHOT_READS;
use impromptu_store::{epoch_now_ms, Node, NodeQuery, Store, StoreEvent, StoreRead, StoreReadResult};
use impromptu_swarm::{status_of, task_dispatch::is_task_hard_terminal};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[path = "flywheel_snapshot.rs"]
mod snapshot;
pub(crate) use snapshot::{project_merge_train_metrics, prune_merge_train_events, MergeTrainEvent};
#[cfg(test)]
pub(crate) use snapshot::{MergeTrainEventKind, MAX_MERGE_TRAIN_EVENTS};
use snapshot::{
    assemble_base_snapshot, assemble_base_snapshot_scoped, assemble_health_json,
    record_merge_train_event,
};

pub(crate) const STALE_SNAPSHOT_AFTER_MS: i64 = 5 * 60 * 1000;
pub(crate) const SNAPSHOT_TAG: &str = "flywheel_executor_snapshot";
pub(crate) const BINDING_TAG: &str = "flywheel_binding";
pub(crate) const HEALTH_SNAPSHOT_TAG: &str = "flywheel_health_snapshot";

const SNAPSHOT_NODE_PREFIX: &str = "state:flywheel:executor:";
const SNAPSHOT_NODE_SUFFIX: &str = ":snapshot";
const PROMOTE_TRAIN_STATE_KEY: &str = "flywheel.promote_train.state";
const MERGE_TRAIN_STATE_KEY: &str = "flywheel.merge_train.state";
const DISPATCH_STATE_KEY: &str = "swarm.task_dispatch.state";
const DEFAULT_LOCAL_EXECUTOR_ID: &str = "impromptu";
const DEFAULT_LOCAL_EXECUTOR_LABEL: &str = "Impromptu";
const DEFAULT_HEALTH_WARN_PCT: u64 = 80;

const EVENT_SCAN_PAGE: usize = 2_000;
const COLD_INLINE_EVENT_CAP: u64 = 256;
const EVENT_BINARY_SEEK_BACKOFF: u64 = 256;
const MAX_HISTORY_WINDOW_MS: i64 = 14 * 24 * 3_600_000;
const MAX_BG_EVENT_SCAN: usize = 250_000;
const FAST_NODES_CLAMP: usize = 500;
const MAX_BG_TASK_NODES: usize = 2_000;
const MAX_BG_BINDING_NODES: usize = 10_000;
const MAX_SNAPSHOT_NODES: usize = 64;
const MAX_HEALTH_SNAPSHOT_NODES: usize = 64;
const MAX_STATE_TAG_ENTRIES: usize = 5_000;
const MAX_DIRTY_POINT_FETCH: usize = 64;
pub(crate) const MAX_HEALTH_VIOLATIONS_PREVIEW: usize = 10;
pub(crate) const MAX_HEALTH_HISTORY_POINTS: usize = 24;

const DASHBOARD_FRESH_TTL: Duration = Duration::from_millis(1_500);
const RESPONSE_REUSE_TTL: Duration = Duration::from_secs(15);
const HEALTH_FRESH_TTL: Duration = Duration::from_secs(2);
const FULL_RESYNC_INTERVAL: Duration = Duration::from_secs(60);
const MAX_CACHED_STORES: usize = 32;
const MAX_CACHED_RESPONSES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PipelineStage {
    Queued,
    Working,
    InReview,
    Approved,
    Submitted,
    Landed,
    Cancelled,
}

impl PipelineStage {
    pub(crate) const ACTIVE: [Self; 5] = [
        Self::Queued,
        Self::Working,
        Self::InReview,
        Self::Approved,
        Self::Submitted,
    ];
    pub(crate) const FUNNEL: [Self; 6] = [
        Self::Queued,
        Self::Working,
        Self::InReview,
        Self::Approved,
        Self::Submitted,
        Self::Landed,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Working => "working",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::Submitted => "submitted",
            Self::Landed => "landed",
            Self::Cancelled => "cancelled",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Working => "Working",
            Self::InReview => "In Review",
            Self::Approved => "Approved",
            Self::Submitted => "Submitted",
            Self::Landed => "Landed",
            Self::Cancelled => "Cancelled",
        }
    }

    pub(crate) const fn is_active(self) -> bool {
        self.active_index().is_some()
    }

    pub(crate) const fn active_index(self) -> Option<usize> {
        match self {
            Self::Queued => Some(0),
            Self::Working => Some(1),
            Self::InReview => Some(2),
            Self::Approved => Some(3),
            Self::Submitted => Some(4),
            Self::Landed | Self::Cancelled => None,
        }
    }

    pub(crate) const fn funnel_index(self) -> Option<usize> {
        match self {
            Self::Queued => Some(0),
            Self::Working => Some(1),
            Self::InReview => Some(2),
            Self::Approved => Some(3),
            Self::Submitted => Some(4),
            Self::Landed => Some(5),
            Self::Cancelled => None,
        }
    }

    const fn dedup_rank(self) -> u8 {
        match self {
            Self::Cancelled => 0,
            Self::Queued => 1,
            Self::Working => 2,
            Self::InReview => 3,
            Self::Approved => 4,
            Self::Submitted => 5,
            Self::Landed => 6,
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queued" | "todo" | "blocked" | "awaiting_trust" | "pending" => Some(Self::Queued),
            "working" | "in_progress" | "running" | "claiming" => Some(Self::Working),
            "in_review" | "review" => Some(Self::InReview),
            "approved" => Some(Self::Approved),
            "submitted" | "promoting" => Some(Self::Submitted),
            "landed" | "done" | "resolved" | "promoted" => Some(Self::Landed),
            "cancelled" | "canceled" | "superseded" | "wontfix" | "duplicate" | "closed"
            | "archived" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BatchTier {
    Docs,
    Ui,
    Binary,
    Other,
}

impl BatchTier {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Docs => 0,
            Self::Ui => 1,
            Self::Binary => 2,
            Self::Other => 3,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Docs => "docs",
            Self::Ui => "ui",
            Self::Binary => "binary",
            Self::Other => "other",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "docs" | "docs_only" | "doc" => Self::Docs,
            "ui" | "ui_only" | "ui_assets_only" => Self::Ui,
            "binary" | "full_binary" | "rust" | "code" => Self::Binary,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct TransitionPoint {
    pub(crate) at_ms: i64,
    pub(crate) stage: PipelineStage,
}

/// Disjoint 4-way partition of active `PipelineStage::Queued` items (`specs/flywheel.md` §2.2).
/// Guarantees `queued == ready + dag_waiting + attention_blocked + stopped` by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueuedBucket {
    Ready,
    DagWaiting,
    AttentionBlocked,
    Stopped,
}

/// Canonical 4-bucket triage counts shared 1:1 across `/api/flywheel/dashboard`,
/// `/api/flywheel/health` (health subset), and `/api/flywheel/triage` (`specs/flywheel.md` §2.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FlywheelTriageCounts {
    pub(crate) pending: usize,
    pub(crate) fixing: usize,
    pub(crate) snoozed: usize,
    pub(crate) dismissed: usize,
}

impl FlywheelTriageCounts {
    pub(crate) fn record(
        &mut self,
        kind: BindingTriageKind,
        execution_terminal: bool,
        now_ms: i64,
    ) {
        match kind {
            BindingTriageKind::Pending => self.pending += 1,
            BindingTriageKind::DeferredUntil(until) if now_ms >= until => self.pending += 1,
            BindingTriageKind::DeferredUntil(_) | BindingTriageKind::DeferredOpen => {
                self.snoozed += 1;
            }
            BindingTriageKind::Fixing => {
                if !execution_terminal {
                    self.fixing += 1;
                }
            }
            BindingTriageKind::Dismissed => self.dismissed += 1,
            BindingTriageKind::Resolved => {}
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CanonicalItem {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) owner: Option<String>,
    pub(crate) executor_id: String,
    pub(crate) executor_label: String,
    pub(crate) source_id: String,
    pub(crate) source_label: String,
    pub(crate) stage: PipelineStage,
    pub(crate) raw_status: String,
    pub(crate) priority: i64,
    pub(crate) created_ms: i64,
    pub(crate) stage_entered_ms: i64,
    pub(crate) updated_at_ms: i64,
    pub(crate) landed_ms: Option<i64>,
    /// Set when a `done`/`resolved` item closed without landing a change
    /// (`already_shipped`, `duplicate`, `superseded`, `no_code`, `wontfix`).
    pub(crate) closed_no_change_reason: Option<String>,
    pub(crate) closed_no_change_ms: Option<i64>,
    pub(crate) queued_bucket: Option<QueuedBucket>,
    pub(crate) dispatch_parked: bool,
    pub(crate) conflict_peeled: bool,
    pub(crate) blocks_count: usize,
    pub(crate) batch_tier: BatchTier,
    pub(crate) change_ref: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) dedup_key: Option<String>,
    pub(crate) blocker: Option<impromptu_tasks::TaskBlocker>,
    pub(crate) transitions: Vec<TransitionPoint>,
}

#[derive(Clone, Debug)]
pub(crate) struct ExecutorMeta {
    pub(crate) label: String,
    pub(crate) kind: String,
    pub(crate) enabled: bool,
    pub(crate) stack_layer: Option<String>,
    pub(crate) shadowed_layers: Vec<String>,
    pub(crate) available: bool,
    pub(crate) is_local_store: bool,
    pub(crate) updated_at_ms: Option<i64>,
    pub(crate) lane_health: Option<Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct SourceMeta {
    pub(crate) label: String,
    pub(crate) kind: String,
    pub(crate) triage: String,
    pub(crate) executor: String,
    pub(crate) enabled: bool,
    pub(crate) stack_layer: Option<String>,
    pub(crate) shadowed_layers: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SnapshotCapacity {
    #[serde(default)]
    pub(crate) workers_active: Option<usize>,
    #[serde(default)]
    pub(crate) workers_max: Option<usize>,
    #[serde(default)]
    pub(crate) reviewers_active: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DispatchSummary {
    pub(crate) parked_count: usize,
    pub(crate) circuit_open: bool,
    pub(crate) circuit_opened_by_external_pause: bool,
    pub(crate) external_pause_active: bool,
    pub(crate) circuit_reason: Option<String>,
    pub(crate) circuit_opened_at_ms: Option<i64>,
    pub(crate) last_reset_at_ms: Option<i64>,
}

impl DispatchSummary {
    pub(crate) const fn is_externally_paused(&self) -> bool {
        self.external_pause_active || (self.circuit_open && self.circuit_opened_by_external_pause)
    }

    pub(crate) const fn has_open_canary_breaker(&self) -> bool {
        self.circuit_open && !self.circuit_opened_by_external_pause
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BindingTriageKind {
    Pending,
    DeferredUntil(i64),
    DeferredOpen,
    Fixing,
    Dismissed,
    Resolved,
}

impl BindingTriageKind {
    pub(crate) const fn is_pending_at(self, now_ms: i64) -> bool {
        match self {
            Self::Pending => true,
            Self::DeferredUntil(until) => now_ms >= until,
            Self::DeferredOpen | Self::Fixing | Self::Dismissed | Self::Resolved => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BindingSnapshotEntry {
    pub(crate) binding_id: String,
    pub(crate) title: String,
    pub(crate) source_id: Option<String>,
    pub(crate) suite_id: Option<String>,
    pub(crate) executor_id: Option<String>,
    pub(crate) execution_id: Option<String>,
    pub(crate) expected_revision: Option<String>,
    pub(crate) execution_terminal: bool,
    pub(crate) priority: i64,
    pub(crate) created_at_ms: i64,
    pub(crate) updated_at_ms: i64,
    pub(crate) triage: BindingTriageKind,
}

#[derive(Clone, Debug)]
pub(crate) struct HealthSuiteAlert {
    pub(crate) suite_id: String,
    pub(crate) label: String,
    pub(crate) blocking: bool,
    pub(crate) reason: String,
    pub(crate) last_run_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TrainHealthSummary {
    pub(crate) blocked_culprit_rev: Option<u64>,
    pub(crate) promote_last_error: Option<String>,
    pub(crate) promote_updated_at_ms: Option<i64>,
    pub(crate) promote_paused: bool,
    pub(crate) promote_pause_reason: Option<String>,
    pub(crate) promote_paused_by: Option<String>,
    pub(crate) baseline_red: Option<Value>,
    pub(crate) merge_backoff_until_ms: Option<i64>,
    pub(crate) merge_consecutive_errors: u32,
    pub(crate) merge_last_error: Option<String>,
    pub(crate) merge_last_error_at_ms: Option<i64>,
    pub(crate) merge_paused: bool,
    pub(crate) merge_pause_reason: Option<String>,
    pub(crate) merge_paused_by: Option<String>,
}

/// Immutable, pre-aggregated, window-independent Flywheel snapshot served on
/// the HTTP hot path for all `window`/`executor`/`source`/`tz_offset_min` combinations.
#[derive(Clone, Debug)]
pub(crate) struct FlywheelBaseSnapshot {
    pub(crate) generation: u64,
    pub(crate) warming: bool,
    pub(crate) truncated: bool,
    pub(crate) default_store_exec_id: String,
    pub(crate) worker_pool_max: Option<usize>,
    pub(crate) executor_meta: BTreeMap<String, ExecutorMeta>,
    pub(crate) executor_capacity: HashMap<String, SnapshotCapacity>,
    pub(crate) source_meta: BTreeMap<String, SourceMeta>,
    pub(crate) configured_executors: Vec<ConfiguredExecutor>,
    pub(crate) configured_sources: Vec<ConfiguredSource>,
    pub(crate) items: Vec<CanonicalItem>,
    pub(crate) bindings: Vec<BindingSnapshotEntry>,
    pub(crate) triage_floors: FlywheelTriageCounts,
    pub(crate) next_defer_expiry_ms: Option<i64>,
    pub(crate) dispatch: DispatchSummary,
    pub(crate) last_promoted_rev: Option<u64>,
    pub(crate) last_promoted_binary_rev: Option<u64>,
    pub(crate) active_prep: Option<Value>,
    pub(crate) train_health: TrainHealthSummary,
    pub(crate) health_alerts: Vec<HealthSuiteAlert>,
    pub(crate) active_suites_count: usize,
    pub(crate) clean_suites_count: usize,
    pub(crate) recovery_timestamps_ms: Vec<i64>,
    pub(crate) merge_train_events: Vec<MergeTrainEvent>,
}

#[derive(Clone, Debug)]
pub(crate) struct EncodedPayload {
    pub(crate) raw: Bytes,
    pub(crate) gzip: Option<Bytes>,
}

#[derive(Clone, Debug)]
struct CachedResponse {
    generation: u64,
    computed_at: Instant,
    computed_at_ms: i64,
    payload: EncodedPayload,
}

#[derive(Clone, Debug)]
struct CachedHealth {
    checked_at: Instant,
    next_defer_expiry_ms: Option<i64>,
    slim: EncodedPayload,
    full: Option<EncodedPayload>,
}

#[derive(Clone, Debug)]
pub(crate) struct ConfiguredExecutor {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: String,
    pub(crate) enabled: bool,
    pub(crate) stack_layer: Option<String>,
    pub(crate) shadowed_layers: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ConfiguredSource {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: String,
    pub(crate) triage: String,
    pub(crate) executor: String,
    pub(crate) enabled: bool,
    pub(crate) stack_layer: Option<String>,
    pub(crate) shadowed_layers: Vec<String>,
    pub(crate) channel: Option<String>,
}

#[derive(Clone, Debug)]
struct ConfiguredSuite {
    id: String,
    label: String,
    description: Option<String>,
    kind: String,
    gate: String,
    enabled: bool,
    schedule_cron: Option<String>,
    trigger_paths: Vec<String>,
    ratchet_file: Option<String>,
    timeout_secs: Option<u64>,
}

type CfgStamp = Vec<(PathBuf, Option<(u64, u128)>)>;

#[derive(Clone, Debug)]
struct ParsedFlywheelConfig {
    stamp: CfgStamp,
    executors: Vec<ConfiguredExecutor>,
    sources: Vec<ConfiguredSource>,
    feedback_channel: String,
    worker_pool_max: Option<usize>,
    health_enabled: bool,
    health_warn_pct: u64,
    health_suites: Vec<ConfiguredSuite>,
}

impl Default for ParsedFlywheelConfig {
    fn default() -> Self {
        Self {
            stamp: Vec::new(),
            executors: Vec::new(),
            sources: Vec::new(),
            feedback_channel: "imp::flywheel".to_string(),
            worker_pool_max: None,
            health_enabled: true,
            health_warn_pct: DEFAULT_HEALTH_WARN_PCT,
            health_suites: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct TaskEventHistory {
    transitions: Vec<(i64, PipelineStage)>,
    ever_had_submitted: bool,
    created_at_ms: Option<i64>,
    submitted_at_ms: Option<i64>,
    promoted_at_ms: Option<i64>,
    batch_tier: Option<BatchTier>,
}

#[derive(Clone, Debug, Default)]
struct EventTimelineIndex {
    last_seq: u64,
    backfilled: bool,
    truncated: bool,
    tasks: HashMap<String, TaskEventHistory>,
    batch_tiers_by_task: HashMap<String, BatchTier>,
    peeled_task_at_ms: HashMap<String, i64>,
    last_promoted_rev: Option<u64>,
    merge_train_stalled: bool,
    recovery_timestamps_ms: Vec<i64>,
    merge_train_events: Vec<MergeTrainEvent>,
}

#[derive(Clone, Debug)]
struct BindingSummary {
    binding_id: String,
    title: String,
    source_id: Option<String>,
    health_suite: Option<String>,
    rule_id: Option<String>,
    fingerprints: Vec<String>,
    is_ratchet: bool,
    executor_id: Option<String>,
    execution_id: Option<String>,
    dedup_key: Option<String>,
    expected_revision: String,
    reason: Option<String>,
    triaged_by: Option<String>,
    priority: i64,
    created_at_ms: i64,
    updated_at_ms: i64,
    triage: BindingTriageKind,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LinkedTaskSummary {
    pub(crate) status: String,
    pub(crate) owner: Option<String>,
    pub(crate) change_ref: Option<String>,
    pub(crate) terminal: bool,
}

#[derive(Clone, Debug, Default)]
struct StateSlice {
    promote_rev: Option<u64>,
    promote_binary_rev: Option<u64>,
    promote_active_prep: Option<Value>,
    merge_active_prep: Option<Value>,
    train_health: TrainHealthSummary,
    dispatch: DispatchSummary,
    /// Active ledger-parked task IDs mapped to their `consumed_circuit_reset_ms` watermark.
    dispatch_parked_ids: HashMap<String, Option<i64>>,
    promote_id: Option<String>,
    merge_id: Option<String>,
    dispatch_id: Option<String>,
}

#[derive(Clone, Debug)]
struct CachedStoreNodes {
    tasks: BTreeMap<String, Node>,
    tasks_truncated: bool,
    task_deps: BTreeMap<String, Vec<String>>,
    task_children: BTreeMap<String, Vec<String>>,
    bindings: BTreeMap<String, BindingSummary>,
    binding_tasks: HashMap<String, LinkedTaskSummary>,
    bindings_truncated: bool,
    triage_floors: FlywheelTriageCounts,
    snapshots: BTreeMap<String, Node>,
    state: StateSlice,
    health_snapshots: BTreeMap<String, Value>,
    health_node_ids: HashSet<String>,
    last_full_sync: Instant,
    is_full_cap: bool,
}

#[derive(Default)]
struct StoreEntry {
    next_gen: u64,
    binding_gen: u64,
    db_stamp: DbFileStamp,
    checked_at: Option<Instant>,
    last_touched: Option<Instant>,
    snapshot: Option<Arc<FlywheelBaseSnapshot>>,
    health: Option<CachedHealth>,
    index: Arc<EventTimelineIndex>,
    nodes: Option<Arc<CachedStoreNodes>>,
    cfg_stamp: CfgStamp,
    refreshing: bool,
    refresh_queued: bool,
    invalidated_epoch: u64,
    health_invalidated_epoch: u64,
    /// Unconsumed `flywheel_binding` defer deadlines awaiting a `DomainRevTable` `flywheel` bump;
    /// preserved across background `refresh_snapshot_bounded` passes so a 2s warmer refreshing
    /// just after `exp` cannot silently swallow the ETag rotation.
    rev_defer_deadlines: BTreeSet<i64>,
    #[cfg(test)]
    event_pages_read: usize,
    #[cfg(test)]
    full_node_reloads: usize,
}

impl StoreEntry {
    fn mark_checked(&mut self, now: Instant) {
        self.checked_at = Some(now);
        self.last_touched = Some(now);
    }
}

type ResponseKey = (PathBuf, String, String, String, i32);

#[derive(Default)]
struct FlywheelCache {
    stores: HashMap<PathBuf, StoreEntry>,
    responses: HashMap<ResponseKey, CachedResponse>,
    configs: HashMap<PathBuf, Arc<ParsedFlywheelConfig>>,
    #[cfg(test)]
    pinned_stores: HashSet<PathBuf>,
}

static FLYWHEEL_CACHE: OnceLock<Mutex<FlywheelCache>> = OnceLock::new();

fn cache() -> &'static Mutex<FlywheelCache> {
    FLYWHEEL_CACHE.get_or_init(|| Mutex::new(FlywheelCache::default()))
}

fn lock_cache() -> std::sync::MutexGuard<'static, FlywheelCache> {
    cache().lock().unwrap_or_else(|e| e.into_inner())
}

fn evict_stores_if_needed(g: &mut FlywheelCache, keep: &Path) {
    if g.stores.len() < MAX_CACHED_STORES || g.stores.contains_key(keep) {
        return;
    }
    if let Some(oldest) = g
        .stores
        .iter()
        .filter(|(p, e)| {
            #[cfg(test)]
            if g.pinned_stores.contains(p.as_path()) {
                return false;
            }
            p.as_path() != keep && !e.refreshing
        })
        .min_by_key(|(_, e)| e.last_touched.or(e.checked_at))
        .map(|(p, _)| p.clone())
    {
        g.stores.remove(&oldest);
        g.responses.retain(|k, _| k.0 != oldest);
    }
}

fn encode_json(val: &Value) -> Result<EncodedPayload, String> {
    let raw = Bytes::from(serde_json::to_vec(val).map_err(|e| format!("serialize json: {e}"))?);
    let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast());
    Ok(EncodedPayload { raw, gzip })
}

fn title_case_id(id: &str) -> String {
    id.split(['_', '-', '/'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn resolve_worker_pool_max_from_config(root: &Value) -> Option<usize> {
    let candidates = [
        root.get("swarm")
            .and_then(|s| s.get("pools"))
            .and_then(|p| p.get("worker"))
            .and_then(|w| w.get("max_concurrent")),
        root.get("deploy")
            .and_then(|d| d.get("worker"))
            .and_then(|w| w.get("max_concurrent")),
        root.get("roles")
            .and_then(|r| r.get("worker"))
            .and_then(|w| w.get("max_concurrent")),
        root.get("swarm")
            .and_then(|s| s.get("task_dispatch"))
            .and_then(|t| t.get("max_concurrent_tasks")),
        root.get("swarm")
            .and_then(|s| s.get("pool_caps"))
            .and_then(|p| p.get("caps"))
            .and_then(|c| c.get("role:worker")),
    ];
    candidates
        .into_iter()
        .find_map(|c| c.and_then(Value::as_u64).filter(|&v| v > 0))
        .map(|v| v as usize)
}

type UiMergedIdEntry = (String, serde_json::Map<String, Value>, Option<String>, Vec<String>);

fn merge_ui_id_entries(
    acc: &mut Vec<UiMergedIdEntry>,
    index: &mut HashMap<String, usize>,
    label: Option<&str>,
    arr: &[Value],
    allow_alt_id: bool,
) {
    let mut seen_in_layer = HashSet::with_capacity(arr.len());
    for item in arr {
        let Some(obj) = item.as_object() else { continue };
        let id_opt = obj
            .get("id")
            .or_else(|| obj.get("name"))
            .or_else(|| allow_alt_id.then(|| obj.get("repo")).flatten())
            .or_else(|| allow_alt_id.then(|| obj.get("channel")).flatten())
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(raw_id) = id_opt else { continue };
        let key = raw_id.to_ascii_lowercase();
        if !seen_in_layer.insert(key.clone()) {
            eprintln!(
                "[ui/flywheel] ignoring duplicate id '{raw_id}' in stack layer '{}'",
                label.unwrap_or("config")
            );
            continue;
        }
        if let Some(&pos) = index.get(&key) {
            let entry = &mut acc[pos];
            let mut base = Value::Object(std::mem::take(&mut entry.1));
            impromptu_core::stack::merge_config_leaf_keys(&mut base, &Value::Object(obj.clone()));
            if let Value::Object(next) = base {
                entry.1 = next;
            }
            if let Some(lbl) = label.filter(|s| !s.is_empty()) {
                if let Some(prev) = entry.2.as_deref() {
                    if prev != lbl && !entry.3.iter().any(|s| s == prev) {
                        entry.3.push(prev.to_string());
                    }
                }
                entry.2 = Some(lbl.to_string());
            }
        } else {
            let pos = acc.len();
            index.insert(key.clone(), pos);
            acc.push((
                key,
                obj.clone(),
                label.filter(|s| !s.is_empty()).map(str::to_string),
                Vec::new(),
            ));
        }
    }
}

fn try_collect_stack_layer_paths(
    path: &Path,
    root: &Value,
) -> Result<(Vec<(String, PathBuf)>, CfgStamp), String> {
    let stack_env = std::env::var(impromptu_core::stack::STACK_ENV_VAR).ok();
    let decl = impromptu_core::stack::parse_stack_entries(root, path.parent())
        .map_err(|e| format!("failed to parse [[stack]] in '{}': {e}", path.display()))?;
    let entries = if decl.is_empty()
        && stack_env.as_deref().map(str::trim).is_none_or(str::is_empty)
    {
        Vec::new()
    } else {
        impromptu_core::stack::resolve_bootstrap_stack(None, stack_env.as_deref(), None, &decl)
            .map_err(|e| format!("failed to resolve [[stack]] for '{}': {e}", path.display()))?
    };
    let root_canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut layer_files = Vec::new();
    let mut stamp = Vec::with_capacity(entries.len() + 1);
    for entry in entries {
        let Some(dir) = entry.path else { continue };
        let lcfg = dir.join("config.toml");
        if lcfg.is_file() {
            let lc = std::fs::canonicalize(&lcfg).unwrap_or_else(|_| lcfg.clone());
            if lc == root_canon {
                continue;
            }
            stamp.push((lcfg.clone(), file_len_mtime(&lcfg)));
            layer_files.push((entry.label, lcfg));
        } else {
            stamp.push((lcfg, None));
        }
    }
    stamp.push((path.to_path_buf(), file_len_mtime(path)));
    Ok((layer_files, stamp))
}

fn collect_stack_layer_paths(path: &Path, root: &Value) -> (Vec<(String, PathBuf)>, CfgStamp) {
    match try_collect_stack_layer_paths(path, root) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("[ui/flywheel] {e}");
            (Vec::new(), vec![(path.to_path_buf(), file_len_mtime(path))])
        }
    }
}

/// Strictly loads merged Flywheel executor and source routing across `[[stack]]` layers,
/// `cfg_path`, and (when no `[[stack]]` layers apply) `user_overlay`, failing closed on
/// malformed config or stack resolution errors for door-class enforcement.
pub(crate) fn load_flywheel_routing_strict(
    cfg_path: Option<&Path>,
    user_overlay: Option<&Path>,
) -> Result<(Vec<ConfiguredExecutor>, Vec<ConfiguredSource>), String> {
    let mut docs: Vec<(Option<String>, Value)> = Vec::new();
    let mut has_stack_layers = false;
    if let Some(path) = cfg_path.filter(|p| p.exists()) {
        let root = load_config_json(path)
            .map_err(|e| format!("failed to load flywheel config '{}': {e}", path.display()))?;
        let (stack_files, _) = try_collect_stack_layer_paths(path, &root)?;
        has_stack_layers = !stack_files.is_empty();
        for (lbl, lpath) in stack_files {
            let doc = load_config_json(&lpath).map_err(|e| {
                format!("failed to load stack layer '{lbl}' ('{}'): {e}", lpath.display())
            })?;
            docs.push((Some(lbl), doc));
        }
        docs.push((Some("config".to_string()), root));
    }
    if let Some(up) = user_overlay.filter(|p| p.exists() && cfg_path != Some(*p)) {
        let doc = load_config_json(up)
            .map_err(|e| format!("failed to load user config overlay '{}': {e}", up.display()))?;
        if !has_stack_layers {
            docs.push((Some("user".to_string()), doc));
        }
    }
    let (mut exec_acc, mut exec_idx) = (Vec::new(), HashMap::new());
    let (mut src_acc, mut src_idx) = (Vec::new(), HashMap::new());
    for (lbl, doc) in &docs {
        for fw_val in [doc.get("flywheel"), doc.get("plugins").and_then(|p| p.get("flywheel"))]
            .into_iter()
            .flatten()
        {
            let Some(fw) = fw_val.as_object() else { continue };
            if let Some(arr) = fw.get("executors").and_then(Value::as_array) {
                merge_ui_id_entries(&mut exec_acc, &mut exec_idx, lbl.as_deref(), arr, false);
            }
            if let Some(arr) = fw.get("sources").and_then(Value::as_array) {
                merge_ui_id_entries(&mut src_acc, &mut src_idx, lbl.as_deref(), arr, true);
            }
        }
    }
    Ok(build_executors_and_sources(exec_acc, src_acc))
}

fn build_executors_and_sources(
    exec_acc: Vec<UiMergedIdEntry>,
    src_acc: Vec<UiMergedIdEntry>,
) -> (Vec<ConfiguredExecutor>, Vec<ConfiguredSource>) {
    let mut executors = Vec::with_capacity(exec_acc.len());
    for (id_lc, obj, stack_layer, shadowed_layers) in exec_acc {
        let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("impromptu")
            .to_ascii_lowercase();
        let label = obj
            .get("label")
            .or_else(|| obj.get("display_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| title_case_id(&id_lc));
        executors.push(ConfiguredExecutor {
            id: id_lc,
            label,
            kind,
            enabled,
            stack_layer,
            shadowed_layers,
        });
    }
    let default_exec = executors
        .iter()
        .find(|e| e.enabled && (e.kind == DEFAULT_LOCAL_EXECUTOR_ID || e.id == DEFAULT_LOCAL_EXECUTOR_ID))
        .or_else(|| executors.iter().find(|e| e.enabled))
        .map(|e| e.id.clone())
        .unwrap_or_else(|| DEFAULT_LOCAL_EXECUTOR_ID.to_string());
    let mut sources = Vec::with_capacity(src_acc.len());
    for (id_lc, obj, stack_layer, shadowed_layers) in src_acc {
        let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("store_channel")
            .to_ascii_lowercase();
        let triage = obj
            .get("triage")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual")
            .to_ascii_lowercase();
        let executor = obj
            .get("executor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| default_exec.clone());
        let label = obj
            .get("label")
            .or_else(|| obj.get("repo"))
            .or_else(|| obj.get("channel"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| title_case_id(&id_lc));
        let channel = obj
            .get("channel")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        sources.push(ConfiguredSource {
            id: id_lc,
            label,
            kind,
            triage,
            executor,
            enabled,
            stack_layer,
            shadowed_layers,
            channel,
        });
    }
    (executors, sources)
}

fn stamps_fresh(stamp: &CfgStamp) -> bool {
    !stamp.is_empty() && stamp.iter().all(|(p, prev)| file_len_mtime(p) == *prev)
}

fn load_cached_config(cfg_path: Option<&Path>) -> Arc<ParsedFlywheelConfig> {
    let Some(path) = cfg_path else {
        return Arc::new(ParsedFlywheelConfig::default());
    };
    let mtime = file_len_mtime(path);
    if mtime.is_none() {
        return Arc::new(ParsedFlywheelConfig {
            stamp: vec![(path.to_path_buf(), None)],
            ..Default::default()
        });
    }
    let cached = {
        let g = lock_cache();
        g.configs.get(path).map(Arc::clone)
    };
    if let Some(hit) = cached {
        if stamps_fresh(&hit.stamp) {
            return hit;
        }
    }
    let mut parsed = ParsedFlywheelConfig {
        stamp: vec![(path.to_path_buf(), mtime)],
        ..Default::default()
    };
    if let Ok(root) = load_config_json(path) {
        let (stack_files, full_stamp) = collect_stack_layer_paths(path, &root);
        parsed.stamp = full_stamp;
        let mut root_docs: Vec<(Option<String>, Value)> = Vec::with_capacity(stack_files.len() + 1);
        for (lbl, lpath) in stack_files {
            match load_config_json(&lpath) {
                Ok(mut doc) => {
                    if let Some(o) = doc.as_object_mut() {
                        o.remove("stack");
                    }
                    root_docs.push((Some(lbl), doc));
                }
                Err(e) => {
                    eprintln!(
                        "[ui/flywheel] failed to load stack layer '{lbl}' ('{}'): {e}",
                        lpath.display()
                    );
                }
            }
        }
        root_docs.push((Some("config".to_string()), root));

        let mut merged_root = Value::Object(serde_json::Map::new());
        let mut exec_acc = Vec::new();
        let mut exec_idx = HashMap::new();
        let mut src_acc = Vec::new();
        let mut src_idx = HashMap::new();
        let mut fw_layers: Vec<Value> = Vec::new();
        for (lbl, doc) in &root_docs {
            impromptu_core::stack::merge_config_leaf_keys(&mut merged_root, doc);
            for fw_val in [
                doc.get("flywheel"),
                doc.get("plugins").and_then(|p| p.get("flywheel")),
            ]
            .into_iter()
            .flatten()
            {
                let Some(fw) = fw_val.as_object() else { continue };
                if let Some(arr) = fw.get("executors").and_then(Value::as_array) {
                    merge_ui_id_entries(&mut exec_acc, &mut exec_idx, lbl.as_deref(), arr, false);
                }
                if let Some(arr) = fw.get("sources").and_then(Value::as_array) {
                    merge_ui_id_entries(&mut src_acc, &mut src_idx, lbl.as_deref(), arr, true);
                }
                fw_layers.push(fw_val.clone());
            }
        }

        if let Some(ch) = merged_root
            .get("ui")
            .and_then(|u| u.get("feedback"))
            .and_then(|f| f.get("channel"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parsed.feedback_channel = ch.to_string();
        }
        parsed.worker_pool_max = resolve_worker_pool_max_from_config(&merged_root);

        let (executors, sources) = build_executors_and_sources(exec_acc, src_acc);
        parsed.executors = executors;
        parsed.sources = sources;

        let mut fw_enabled = true;
        let mut health_enabled = true;
        let mut suites_by_id: BTreeMap<String, ConfiguredSuite> = BTreeMap::new();
        let mut suite_order: Vec<String> = Vec::new();
        for layer in &fw_layers {
            if let Some(b) = layer.get("enabled").and_then(Value::as_bool) {
                fw_enabled = b;
            }
            let Some(health) = layer.get("health").and_then(Value::as_object) else {
                continue;
            };
            if let Some(b) = health.get("enabled").and_then(Value::as_bool) {
                health_enabled = b;
            }
            if let Some(p) = health.get("ratchet_warn_pct").and_then(Value::as_u64) {
                if (1..=100).contains(&p) {
                    parsed.health_warn_pct = p;
                }
            }
            if let Some(arr) = health.get("suites").and_then(Value::as_array) {
                for item in arr {
                    let Some(id) = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let opt_str = |k: &str| {
                        item.get(k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    };
                    let str_or = |k: &str, def: &str| opt_str(k).unwrap_or_else(|| def.to_string());
                    let trigger_paths = match item.get("trigger_paths").and_then(Value::as_array) {
                        Some(paths) => paths
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect(),
                        None => Vec::new(),
                    };
                    if !suites_by_id.contains_key(id) {
                        suite_order.push(id.to_string());
                    }
                    suites_by_id.insert(
                        id.to_string(),
                        ConfiguredSuite {
                            id: id.to_string(),
                            label: str_or("label", id),
                            description: opt_str("description"),
                            kind: str_or("kind", "static"),
                            gate: str_or("gate", "triage"),
                            enabled: item.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                            schedule_cron: opt_str("schedule_cron"),
                            trigger_paths,
                            ratchet_file: opt_str("ratchet_file"),
                            timeout_secs: item.get("timeout_secs").and_then(Value::as_u64),
                        },
                    );
                }
            }
        }
        parsed.health_enabled = fw_enabled && health_enabled;
        parsed.health_suites = suite_order
            .into_iter()
            .filter_map(|id| suites_by_id.remove(&id))
            .collect();
    }
    let arc = Arc::new(parsed);
    let mut g = lock_cache();
    if g.configs.len() >= MAX_CACHED_STORES {
        g.configs.clear();
    }
    g.configs.insert(path.to_path_buf(), Arc::clone(&arc));
    arc
}

fn normalize_task_target(target: &str, payload: &Value) -> Option<String> {
    if let Some(tid) = payload.get("task_id").and_then(Value::as_str) {
        let t = tid.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    let clean = target.strip_prefix("node:").unwrap_or(target).trim();
    if clean.starts_with("task-")
        || (payload.get("status").is_some()
            && payload
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("task"))))
    {
        Some(clean.to_string())
    } else {
        None
    }
}

fn is_cancelled_str(s: &str) -> bool {
    matches!(s, "cancelled" | "canceled" | "superseded" | "wontfix" | "duplicate")
}

fn extract_resolution(body: &Value, tags: &[&str]) -> Option<String> {
    if let Some(r) = body
        .get("resolution")
        .or_else(|| body.get("close_reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(r.to_ascii_lowercase());
    }
    if let Some(r) = tags
        .iter()
        .find_map(|t| t.strip_prefix("resolution:"))
        .map(|r| r.trim().to_ascii_lowercase())
    {
        return Some(r);
    }
    for tag in tags {
        let tl = tag.trim().to_ascii_lowercase();
        if is_cancelled_str(&tl) {
            return Some(tl);
        }
    }
    None
}

fn tag_value_from_strs<'a>(tags: &[&'a str], prefix: &str) -> Option<&'a str> {
    tags.iter()
        .find_map(|t| t.strip_prefix(prefix))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_rebound_pre_submit_status(status_raw: &str) -> bool {
    matches!(
        status_raw.trim().to_ascii_lowercase().as_str(),
        "todo" | "blocked" | "awaiting_trust" | "pending" | "in_progress" | "working" | "in_review"
    )
}

fn classify_store_stage(
    status_raw: &str,
    has_submitted: bool,
    resolution: Option<&str>,
) -> PipelineStage {
    if resolution.is_some_and(is_cancelled_str) {
        return PipelineStage::Cancelled;
    }
    match status_raw.trim().to_ascii_lowercase().as_str() {
        "todo" | "blocked" | "awaiting_trust" | "pending" | "" => PipelineStage::Queued,
        "in_progress" | "working" => PipelineStage::Working,
        "in_review" => PipelineStage::InReview,
        "approved" if has_submitted => PipelineStage::Submitted,
        "approved" => PipelineStage::Approved,
        "done" | "resolved"
            if resolution
                .is_some_and(|r| matches!(r, "already_shipped" | "no_code" | "no_change")) =>
        {
            PipelineStage::Cancelled
        }
        "done" | "resolved" => PipelineStage::Landed,
        "cancelled" | "canceled" | "superseded" => PipelineStage::Cancelled,
        other => PipelineStage::parse(other).unwrap_or(PipelineStage::Queued),
    }
}

fn infer_batch_tier_from_tags_or_scopes(tags: &[String], body: &Value) -> BatchTier {
    if let Some(raw) = body
        .get("batch_tier")
        .or_else(|| body.get("tier"))
        .and_then(Value::as_str)
    {
        return BatchTier::parse(raw);
    }
    if let Some(scopes) = body.get("file_scopes").and_then(Value::as_array) {
        let paths: Vec<&str> = scopes.iter().filter_map(Value::as_str).collect();
        if !paths.is_empty() {
            if paths
                .iter()
                .all(|p| p.ends_with(".md") || p.starts_with("docs/") || p.starts_with("specs/"))
            {
                return BatchTier::Docs;
            }
            if paths.iter().any(|p| {
                p.contains(".rs")
                    || p.contains("Cargo.toml")
                    || p.contains("BUILD")
                    || p.starts_with("core/")
                    || p.starts_with("imp/")
            }) {
                return BatchTier::Binary;
            }
            if paths.iter().any(|p| p.starts_with("ui/") || p.contains("/ui/")) {
                return BatchTier::Ui;
            }
        }
    }
    if tags.iter().any(|t| t == "docs" || t == "specs")
        && !tags.iter().any(|t| t == "rust" || t == "ui")
    {
        return BatchTier::Docs;
    }
    if tags.iter().any(|t| t == "rust" || t == "core" || t == "store") {
        return BatchTier::Binary;
    }
    if tags.iter().any(|t| t == "ui" || t == "mobile" || t == "css") {
        return BatchTier::Ui;
    }
    BatchTier::Other
}

fn ingest_event_into_index(idx: &mut EventTimelineIndex, ev: &StoreEvent) -> bool {
    if ev.seq <= idx.last_seq {
        return false;
    }
    idx.last_seq = ev.seq;
    let payload = &ev.payload;
    match ev.kind.as_str() {
        "node.put" => {
            let Some(task_id) = normalize_task_target(&ev.target, payload) else {
                return false;
            };
            let tags: Vec<&str> = payload
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let status_raw = tag_value_from_strs(&tags, "status:")
                .or_else(|| payload.get("status").and_then(Value::as_str))
                .unwrap_or("");
            if status_raw.is_empty() {
                return false;
            }
            let res = extract_resolution(payload, &tags);
            let payload_submitted =
                impromptu_swarm::extract_submitted_change_id(payload).is_some();
            let entry = idx.tasks.entry(task_id.clone()).or_default();
            let mut changed = false;
            if payload_submitted {
                changed |= !entry.ever_had_submitted;
                entry.ever_had_submitted = true;
                entry.submitted_at_ms.get_or_insert(ev.created_at);
            } else if is_rebound_pre_submit_status(status_raw) && entry.ever_had_submitted {
                entry.ever_had_submitted = false;
                entry.submitted_at_ms = None;
                changed = true;
            }
            let stage = classify_store_stage(status_raw, entry.ever_had_submitted, res.as_deref());
            if stage == PipelineStage::Landed && entry.promoted_at_ms.is_none() {
                entry.promoted_at_ms = Some(ev.created_at);
                changed = true;
            }
            if entry.transitions.last().is_none_or(|(_, s)| *s != stage) {
                entry.transitions.push((ev.created_at, stage));
                changed = true;
            }
            if is_post_peel_clearing_stage(stage) {
                changed |= idx.peeled_task_at_ms.remove(&task_id).is_some();
            }
            changed
        }
        "node.tags_added" => {
            let Some(task_id) = normalize_task_target(&ev.target, payload) else {
                return false;
            };
            let tags: Vec<&str> = payload
                .get("delta")
                .or_else(|| payload.get("tags"))
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if tags.is_empty() {
                return false;
            }
            let res = extract_resolution(payload, &tags);
            let status_tag = tag_value_from_strs(&tags, "status:");
            if res.is_none() && status_tag.is_none() {
                return false;
            }
            let entry = idx.tasks.entry(task_id.clone()).or_default();
            let status_raw = status_tag.unwrap_or("");
            let mut changed = false;
            if !status_raw.is_empty()
                && is_rebound_pre_submit_status(status_raw)
                && entry.ever_had_submitted
            {
                entry.ever_had_submitted = false;
                entry.submitted_at_ms = None;
                changed = true;
            }
            let stage = classify_store_stage(status_raw, entry.ever_had_submitted, res.as_deref());
            if stage == PipelineStage::Landed && entry.promoted_at_ms.is_none() {
                entry.promoted_at_ms = Some(ev.created_at);
                changed = true;
            }
            if entry.transitions.last().is_none_or(|(_, s)| *s != stage) {
                entry.transitions.push((ev.created_at, stage));
                changed = true;
            }
            if is_post_peel_clearing_stage(stage) {
                changed |= idx.peeled_task_at_ms.remove(&task_id).is_some();
            }
            changed
        }
        "node.deleted" => {
            normalize_task_target(&ev.target, payload)
                .is_some_and(|tid| idx.peeled_task_at_ms.remove(&tid).is_some())
        }
        impromptu_tasks::EVENT_TASK_CREATED => {
            if ev.created_at <= 0 {
                return false;
            }
            let Some(tid) = normalize_task_target(&ev.target, payload) else {
                return false;
            };
            let entry = idx.tasks.entry(tid).or_default();
            if entry.created_at_ms.is_none() {
                entry.created_at_ms = Some(ev.created_at);
                return true;
            }
            false
        }
        "task.dispatched" => {
            let Some(tid) = normalize_task_target(&ev.target, payload) else {
                return false;
            };
            let entry = idx.tasks.entry(tid).or_default();
            if entry.transitions.is_empty()
                || entry.transitions.last().is_some_and(|(_, s)| *s == PipelineStage::Queued)
            {
                entry.transitions.push((ev.created_at, PipelineStage::Working));
                return true;
            }
            false
        }
        "task.approved" => {
            let Some(tid) = normalize_task_target(&ev.target, payload) else {
                return false;
            };
            let cleared = idx.peeled_task_at_ms.remove(&tid).is_some();
            let entry = idx.tasks.entry(tid).or_default();
            if entry.transitions.last().is_none_or(|(_, s)| *s != PipelineStage::Approved) {
                entry.transitions.push((ev.created_at, PipelineStage::Approved));
                return true;
            }
            cleared
        }
        "task.promoted" => {
            let Some(tid) = normalize_task_target(&ev.target, payload) else {
                return false;
            };
            idx.peeled_task_at_ms.remove(&tid);
            let entry = idx.tasks.entry(tid.clone()).or_default();
            entry.ever_had_submitted = true;
            entry.promoted_at_ms.get_or_insert(ev.created_at);
            if let Some(tier_raw) = payload.get("tier").and_then(Value::as_str) {
                let tier = BatchTier::parse(tier_raw);
                entry.batch_tier = Some(tier);
                idx.batch_tiers_by_task.insert(tid, tier);
            }
            if entry.transitions.last().is_none_or(|(_, s)| *s != PipelineStage::Landed) {
                entry.transitions.push((ev.created_at, PipelineStage::Landed));
            }
            true
        }
        impromptu_swarm::task_dispatch::EVENT_TASK_DISPATCH_RESUME => {
            push_recovery_timestamp(&mut idx.recovery_timestamps_ms, ev.created_at);
            true
        }
        kind if kind.starts_with("flywheel.batch.")
            || kind == "trace.flywheel_promote_train"
            || kind == "flywheel.promote_train" =>
        {
            if let Some(rev) = payload
                .get("last_promoted_rev")
                .or_else(|| payload.get("rev"))
                .and_then(Value::as_u64)
            {
                idx.last_promoted_rev =
                    Some(idx.last_promoted_rev.map_or(rev, |prev| prev.max(rev)));
            }
            if kind == EVENT_BATCH_PEELED {
                let peeled_tid = payload
                    .get("task_id")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        let t = ev.target.strip_prefix("node:").unwrap_or(&ev.target).trim();
                        t.starts_with("task-").then_some(t)
                    });
                if let Some(tid) = peeled_tid {
                    record_peeled_task(&mut idx.peeled_task_at_ms, tid, ev.created_at);
                }
            } else if matches!(kind, "flywheel.batch.submitted" | "flywheel.batch.promoted") {
                if let Some(cands) = payload.get("tasks").and_then(Value::as_array) {
                    for tid in cands.iter().filter_map(Value::as_str) {
                        idx.peeled_task_at_ms.remove(tid);
                    }
                }
            }
            let action = payload.get("action").and_then(Value::as_str);
            if matches!(
                action,
                Some("merge_train_baseline_red" | "merge_train_failed" | "culprit_blocked")
            ) {
                idx.merge_train_stalled = true;
            } else if idx.merge_train_stalled
                && matches!(
                    kind,
                    "flywheel.batch.verified"
                        | "flywheel.batch.submitted"
                        | "flywheel.batch.promoted"
                )
            {
                idx.merge_train_stalled = false;
                push_recovery_timestamp(&mut idx.recovery_timestamps_ms, ev.created_at);
            }
            record_merge_train_event(&mut idx.merge_train_events, kind, ev.created_at, payload);
            if let Some(tier_raw) = payload.get("tier").and_then(Value::as_str) {
                let tier = BatchTier::parse(tier_raw);
                if let Some(cands) = payload.get("tasks").and_then(Value::as_array) {
                    for c in cands {
                        if let Some(tid) = c.as_str() {
                            idx.batch_tiers_by_task.insert(tid.to_string(), tier);
                        }
                    }
                }
            }
            true
        }
        _ => false,
    }
}

fn is_state_key_match(id: &str, key: &str) -> bool {
    id.strip_prefix("state:") == Some(key)
        || (id.ends_with(key)
            && id.len() > key.len()
            && id.as_bytes()[id.len() - key.len() - 1] == b':')
}

fn is_snapshot_state_id(id: &str) -> bool {
    (id.starts_with(SNAPSHOT_NODE_PREFIX) && id.ends_with(SNAPSHOT_NODE_SUFFIX))
        || (id.contains(":flywheel.executor.") && id.ends_with(".snapshot"))
}

#[derive(Default)]
struct DirtyFlags {
    events_changed: bool,
    tasks: HashSet<String>,
    deps: bool,
    bindings: HashSet<String>,
    bindings_full: bool,
    snapshots: bool,
    promote_ids: HashSet<String>,
    merge_ids: HashSet<String>,
    dispatch_ids: HashSet<String>,
    health: bool,
}

impl DirtyFlags {
    fn any_dashboard(&self) -> bool {
        self.events_changed
            || !self.tasks.is_empty()
            || self.deps
            || !self.bindings.is_empty()
            || self.bindings_full
            || self.snapshots
            || !self.promote_ids.is_empty()
            || !self.merge_ids.is_empty()
            || !self.dispatch_ids.is_empty()
    }

    fn any_bindings(&self) -> bool {
        !self.bindings.is_empty() || self.bindings_full
    }

    fn record(&mut self, ev: &StoreEvent, known: &CachedStoreNodes) {
        match ev.kind.as_str() {
            "trace.flywheel_triage" => {
                self.bindings_full = true;
            }
            "trace.flywheel_health" => {
                self.health = true;
            }
            "edge.put" | "edge.added" | "edge.removed" | "edge.deleted" => {
                let kind = ev.payload.get("kind").and_then(Value::as_str);
                if matches!(
                    kind,
                    None | Some(
                        impromptu_tasks::EDGE_KIND_DEPENDS_ON
                            | impromptu_tasks::EDGE_KIND_SUBTASK_OF
                            | impromptu_tasks::EDGE_KIND_CHILD_OF
                    )
                ) {
                    self.deps = true;
                }
            }
            "node.put" | "node.tags_added" | "node.tags_removed" | "node.deleted" => {
                let id = ev.target.strip_prefix("node:").unwrap_or(&ev.target).trim();
                if id.is_empty() {
                    return;
                }
                let has_payload_tag = |want: &str| {
                    ["tags", "delta"].into_iter().any(|k| {
                        ev.payload
                            .get(k)
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(want)))
                    })
                };
                if id.starts_with("task-")
                    || known.tasks.contains_key(id)
                    || known.state.dispatch_parked_ids.contains_key(id)
                    || has_payload_tag("task")
                {
                    self.tasks.insert(id.to_string());
                }
                if id.starts_with("flywheel_binding:")
                    || known.bindings.contains_key(id)
                    || has_payload_tag(BINDING_TAG)
                {
                    self.bindings.insert(id.to_string());
                }
                if is_snapshot_state_id(id)
                    || known.snapshots.contains_key(id)
                    || has_payload_tag(SNAPSHOT_TAG)
                {
                    self.snapshots = true;
                }
                if is_state_key_match(id, PROMOTE_TRAIN_STATE_KEY) {
                    self.promote_ids.insert(id.to_string());
                }
                if is_state_key_match(id, MERGE_TRAIN_STATE_KEY) {
                    self.merge_ids.insert(id.to_string());
                }
                if is_state_key_match(id, DISPATCH_STATE_KEY) {
                    self.dispatch_ids.insert(id.to_string());
                }
                if id.starts_with("flywheel_health_snapshot:")
                    || known.health_node_ids.contains(id)
                    || has_payload_tag(HEALTH_SNAPSHOT_TAG)
                {
                    self.health = true;
                }
            }
            _ => {}
        }
    }
}

fn seek_history_start_seq(
    store: &Store,
    head: u64,
    cutoff_ms: i64,
    pages: &mut usize,
) -> Result<(u64, bool), String> {
    if head <= EVENT_SCAN_PAGE as u64 {
        return Ok((0, false));
    }
    *pages += 1;
    let first = store.events_since(0, Some(1))?;
    let Some(first_ev) = first.first() else {
        return Ok((head, false));
    };
    if first_ev.created_at >= cutoff_ms {
        let start = first_ev.seq.saturating_sub(1);
        let floor = head.saturating_sub(MAX_BG_EVENT_SCAN as u64);
        return Ok((start.max(floor), floor > start));
    }
    let mut low = first_ev.seq;
    let mut high = head;
    while low < high {
        let mid = low + (high - low) / 2;
        *pages += 1;
        let probe = store.events_since(mid, Some(1))?;
        let Some(ev) = probe.first() else { break };
        if ev.created_at < cutoff_ms {
            low = ev.seq.max(mid + 1);
        } else {
            high = mid;
        }
    }
    let sought = low.saturating_sub(EVENT_BINARY_SEEK_BACKOFF);
    let floor = head.saturating_sub(MAX_BG_EVENT_SCAN as u64);
    Ok((sought.max(floor), true))
}

fn advance_event_index_streaming(
    store: &Store,
    base: &EventTimelineIndex,
    head: u64,
    now_ms: i64,
    known_nodes: Option<&CachedStoreNodes>,
) -> Result<(EventTimelineIndex, DirtyFlags, usize), String> {
    let mut idx = if base.last_seq > head || !base.backfilled {
        EventTimelineIndex::default()
    } else {
        base.clone()
    };
    let mut dirty = DirtyFlags::default();
    let mut pages = 0usize;
    let mut cursor = if idx.last_seq == 0 && !idx.backfilled {
        let cutoff = now_ms.saturating_sub(MAX_HISTORY_WINDOW_MS);
        let (start, truncated) = seek_history_start_seq(store, head, cutoff, &mut pages)?;
        idx.truncated = truncated;
        start
    } else {
        idx.last_seq
    };

    let mut scanned = 0usize;
    while cursor < head && scanned < MAX_BG_EVENT_SCAN {
        let take = EVENT_SCAN_PAGE.min(MAX_BG_EVENT_SCAN - scanned);
        pages += 1;
        let StoreReadResult::Events(batch) = store.read(StoreRead::EventsSince {
            since_seq: cursor,
            limit: Some(take),
        })?
        else {
            break;
        };
        if batch.is_empty() {
            break;
        }
        let full = batch.len() == take;
        scanned += batch.len();
        let mut next_cursor = cursor;
        for ev in &batch {
            next_cursor = next_cursor.max(ev.seq);
            if ev.seq <= idx.last_seq {
                continue;
            }
            if let Some(known) = known_nodes {
                dirty.record(ev, known);
            }
            if ingest_event_into_index(&mut idx, ev) {
                dirty.events_changed = true;
            }
        }
        if next_cursor <= cursor {
            break;
        }
        cursor = next_cursor;
        if !full {
            break;
        }
    }
    if cursor < head && scanned >= MAX_BG_EVENT_SCAN {
        idx.truncated = true;
    } else {
        idx.last_seq = idx.last_seq.max(head);
    }
    prune_merge_train_events(&mut idx.merge_train_events, now_ms);
    idx.backfilled = true;
    Ok((idx, dirty, pages))
}

fn fetch_nodes_by_ids(store: &Store, ids: &[String]) -> Result<Vec<Node>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        if let StoreReadResult::Snapshot(snap) = store.read(StoreRead::Snapshot { reads })? {
            for res in snap.results {
                if let StoreReadResult::Node(Some(node)) = res {
                    if !node.deleted {
                        out.push(node);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn load_tag_nodes_bounded(
    store: &Store,
    tag: &str,
    max_entries: usize,
) -> Result<(Vec<Node>, bool), String> {
    let first_lim = max_entries.clamp(1, FAST_NODES_CLAMP);
    let fast = store.node_query(NodeQuery {
        tags: vec![tag.to_string()],
        limit: Some(first_lim),
        ..Default::default()
    })?;
    if fast.len() < first_lim {
        return Ok((fast.into_iter().filter(|n| !n.deleted).collect(), false));
    }
    if max_entries <= FAST_NODES_CLAMP {
        return Ok((fast.into_iter().filter(|n| !n.deleted).collect(), true));
    }
    let mut seen: HashSet<String> = fast.iter().map(|n| n.id.clone()).collect();
    let mut nodes: Vec<Node> = fast.into_iter().filter(|n| !n.deleted).collect();
    let mut extra_ids = Vec::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    let mut truncated = false;
    loop {
        let page = store.tag_entries_page(tag, before_ts, before_id.as_deref(), Some(1_000))?;
        let Some(last) = page.last() else { break };
        let next_ts = last.created_at;
        let next_id = last.node_id.clone();
        let len = page.len();
        for ent in page {
            if seen.insert(ent.node_id.clone()) {
                if nodes.len() + extra_ids.len() >= max_entries {
                    truncated = true;
                    break;
                }
                extra_ids.push(ent.node_id);
            }
        }
        if truncated
            || len < 1_000
            || (before_ts == Some(next_ts) && before_id.as_deref() == Some(next_id.as_str()))
        {
            break;
        }
        before_ts = Some(next_ts);
        before_id = Some(next_id);
    }
    if !extra_ids.is_empty() {
        for n in fetch_nodes_by_ids(store, &extra_ids)? {
            if n.tags.iter().any(|t| t == tag) {
                nodes.push(n);
            }
        }
    }
    Ok((nodes, truncated))
}

pub(super) const fn is_post_peel_clearing_stage(stage: PipelineStage) -> bool {
    matches!(
        stage,
        PipelineStage::Approved
            | PipelineStage::Submitted
            | PipelineStage::Landed
            | PipelineStage::Cancelled
    )
}

fn record_peeled_task(map: &mut HashMap<String, i64>, tid: &str, at_ms: i64) {
    map.insert(tid.to_string(), at_ms);
    if map.len() > MAX_BG_TASK_NODES {
        let cutoff = at_ms.saturating_sub(MAX_HISTORY_WINDOW_MS);
        map.retain(|_, ts| *ts >= cutoff);
        while map.len() > MAX_BG_TASK_NODES {
            let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest_key);
        }
    }
}

fn push_recovery_timestamp(out: &mut Vec<i64>, at_ms: i64) {
    const MAX_RECOVERY_TIMESTAMPS: usize = 64;
    if at_ms <= 0 {
        return;
    }
    out.push(at_ms);
    if out.len() > MAX_RECOVERY_TIMESTAMPS {
        out.drain(..out.len() - MAX_RECOVERY_TIMESTAMPS);
    }
}

fn summarize_binding(node_id: &str, node_updated_at: i64, body: &Value) -> BindingSummary {
    let binding_id = body
        .get("binding_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(node_id)
        .to_string();
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&binding_id)
        .to_string();
    let raw_src = body
        .get("source_name")
        .or_else(|| body.get("source"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let source_id = raw_src.map(str::to_ascii_lowercase);
    let phase = body
        .get("execution_phase")
        .and_then(Value::as_str)
        .unwrap_or("awaiting_triage");
    let terminal = matches!(phase, "landed" | "cancelled");
    let ts_obj = body.get("triage_state");
    let ts_state = ts_obj.and_then(|t| t.get("state")).and_then(Value::as_str);
    let triage = match ts_state {
        Some("pending") | None if !terminal => BindingTriageKind::Pending,
        Some("deferred") if !terminal => ts_obj
            .and_then(|t| t.get("until_ms"))
            .and_then(Value::as_i64)
            .map_or(BindingTriageKind::DeferredOpen, BindingTriageKind::DeferredUntil),
        Some("accepted") if !terminal => BindingTriageKind::Fixing,
        Some("rejected") => BindingTriageKind::Dismissed,
        _ => BindingTriageKind::Resolved,
    };
    let health_suite = raw_src
        .and_then(|s| s.strip_prefix("health:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            body.get("metadata")
                .and_then(|m| m.get("health_suite_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);
    let meta = body.get("metadata");
    let rule_id = meta
        .and_then(|m| m.get("rule_id").or_else(|| m.get("gate_id")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut fingerprints = Vec::new();
    if let Some(arr) = meta.and_then(|m| m.get("fingerprints")).and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                fingerprints.push(s.to_string());
            }
        }
    }
    if let Some(fp) = meta
        .and_then(|m| m.get("fingerprint"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !fingerprints.iter().any(|x| x == fp) {
            fingerprints.push(fp.to_string());
        }
    }
    let is_ratchet = rule_id
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("RATCHET"))
        || body
            .get("dedup_key")
            .and_then(Value::as_str)
            .is_some_and(|d| d.ends_with(":ratchet"));
    let expected_revision = body
        .get("revision_fingerprint")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reason = ts_obj
        .and_then(|t| t.get("reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let triaged_by = ts_obj
        .and_then(|t| {
            t.get("accepted_by")
                .or_else(|| t.get("deferred_by"))
                .or_else(|| t.get("rejected_by"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let priority = body
        .get("priority")
        .and_then(Value::as_i64)
        .unwrap_or(2)
        .clamp(0, 4);
    let updated_at_ms = body
        .get("updated_at_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0)
        .unwrap_or(node_updated_at);
    let created_at_ms = body
        .get("created_at_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0)
        .unwrap_or(updated_at_ms);
    let executor_id = body
        .get("executor_name")
        .or_else(|| body.get("executor"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let execution_id = body
        .get("execution_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let dedup_key = body
        .get("source_item_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    BindingSummary {
        binding_id,
        title,
        source_id,
        health_suite,
        rule_id,
        fingerprints,
        is_ratchet,
        executor_id,
        execution_id,
        dedup_key,
        expected_revision,
        reason,
        triaged_by,
        priority,
        created_at_ms,
        updated_at_ms,
        triage,
    }
}

fn summarize_linked_task(node: &Node) -> LinkedTaskSummary {
    if node.deleted {
        return LinkedTaskSummary {
            status: "deleted".to_string(),
            terminal: true,
            ..Default::default()
        };
    }
    let status = node
        .tag_value("status:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| node.body.get("status").and_then(Value::as_str))
        .unwrap_or("todo")
        .to_string();
    let terminal = is_task_hard_terminal(&status)
        || matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "resolved" | "superseded" | "wontfix" | "duplicate"
        );
    let owner = node
        .body
        .get("owner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let change_ref = impromptu_swarm::extract_submitted_change_id(&node.body)
        .or_else(|| impromptu_swarm::extract_pending_change_id(&node.body));
    LinkedTaskSummary {
        status,
        owner,
        change_ref,
        terminal,
    }
}

fn resolve_binding_tasks(
    store: &Store,
    bindings: &BTreeMap<String, BindingSummary>,
    known_tasks: Option<&BTreeMap<String, Node>>,
) -> Result<HashMap<String, LinkedTaskSummary>, String> {
    let mut out = HashMap::new();
    let mut missing = Vec::new();
    let mut seen_missing = HashSet::new();
    for b in bindings.values() {
        if b.triage != BindingTriageKind::Fixing {
            continue;
        }
        let Some(ref tid) = b.execution_id else {
            continue;
        };
        if out.contains_key(tid) {
            continue;
        }
        if let Some(node) = known_tasks.and_then(|m| m.get(tid)) {
            out.insert(tid.clone(), summarize_linked_task(node));
        } else if seen_missing.insert(tid.clone()) {
            missing.push(tid.clone());
        }
    }
    for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Node { id: id.clone() })
            .collect();
        if let StoreReadResult::Snapshot(s) = store.read(StoreRead::Snapshot { reads })? {
            for (id, r) in chunk.iter().zip(s.results) {
                if let StoreReadResult::Node(Some(node)) = r {
                    out.insert(id.clone(), summarize_linked_task(&node));
                }
            }
        }
    }
    Ok(out)
}

fn next_binding_defer_expiry_ms(
    bindings: &BTreeMap<String, BindingSummary>,
    now_ms: i64,
) -> Option<i64> {
    bindings
        .values()
        .filter_map(|b| match b.triage {
            BindingTriageKind::DeferredUntil(until) if until > now_ms => Some(until),
            _ => None,
        })
        .min()
}

static MIN_DEFER_EXPIRY_MS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(i64::MAX);

/// Records `exp` in `entry.rev_defer_deadlines` (bounded to 64 earliest deadlines) and lowers
/// `MIN_DEFER_EXPIRY_MS`. Must be called while holding `lock_cache()`.
fn note_defer_expiry_ms_locked(deadlines: &mut BTreeSet<i64>, exp: Option<i64>) {
    const CAP: usize = 64;
    if let Some(ms) = exp.filter(|&v| v > 0 && v < i64::MAX) {
        if deadlines.len() < CAP || deadlines.last().is_some_and(|&last| ms < last) {
            if deadlines.len() >= CAP {
                deadlines.pop_last();
            }
            deadlines.insert(ms);
            MIN_DEFER_EXPIRY_MS.fetch_min(ms, std::sync::atomic::Ordering::Release);
        }
    }
}

fn next_health_defer_expiry_ms(
    bindings: &BTreeMap<String, BindingSummary>,
    now_ms: i64,
) -> Option<i64> {
    bindings
        .values()
        .filter(|b| {
            b.health_suite.is_some()
                || b.source_id
                    .as_deref()
                    .is_some_and(|s| s == "health" || s.starts_with("health:"))
        })
        .filter_map(|b| match b.triage {
            BindingTriageKind::DeferredUntil(until) if until > now_ms => Some(until),
            _ => None,
        })
        .min()
}

/// Consumes any due in-memory `flywheel_binding` defer deadline for `store_path` in `O(1)`
/// (`0` SQLite reads; single atomic load when no deadline is due).
pub(crate) fn consume_due_defer_expiry(store_path: &Path, now_ms: i64) -> bool {
    use std::sync::atomic::Ordering;
    if now_ms < MIN_DEFER_EXPIRY_MS.load(Ordering::Acquire) {
        return false;
    }
    let mut g = lock_cache();
    let mut fired = false;
    if let Some(entry) = g.stores.get_mut(store_path) {
        if entry
            .rev_defer_deadlines
            .first()
            .is_some_and(|&exp| now_ms >= exp)
        {
            entry.rev_defer_deadlines =
                entry.rev_defer_deadlines.split_off(&now_ms.saturating_add(1));
            fired = true;
        }
        if entry
            .health
            .as_ref()
            .and_then(|h| h.next_defer_expiry_ms)
            .is_some_and(|exp| now_ms >= exp)
        {
            entry.health = None;
            fired = true;
        }
        if entry
            .snapshot
            .as_ref()
            .and_then(|s| s.next_defer_expiry_ms)
            .is_some_and(|exp| now_ms >= exp)
        {
            entry.snapshot = None;
            entry.checked_at = None;
            fired = true;
        }
    }
    let next_min = g
        .stores
        .values()
        .flat_map(|e| {
            [
                e.rev_defer_deadlines.first().copied(),
                e.health.as_ref().and_then(|h| h.next_defer_expiry_ms),
                e.snapshot.as_ref().and_then(|s| s.next_defer_expiry_ms),
            ]
        })
        .flatten()
        .filter(|&exp| exp > 0 && exp < i64::MAX)
        .min()
        .unwrap_or(i64::MAX);
    MIN_DEFER_EXPIRY_MS.store(next_min, Ordering::Release);
    fired
}

/// Canonical operator-stopped task predicate shared between `summary.stopped`,
/// `circuit_breaker.parked_count`, and `circuit_breaker.parked_items`.
///
/// Delegates first to [`impromptu_swarm::task_dispatch::is_task_user_stopped`] so tasks stopped via
/// `TaskDispatcher::stop_task_worker` (`parked_stage == "stopped"` with arbitrary `parked_reason`)
/// always classify as `Stopped` and never trip false `attention_blocked` / `parked_items` alerts.
pub(crate) fn is_task_stopped_node(node: &Node, status_raw: &str) -> bool {
    impromptu_swarm::task_dispatch::is_task_user_stopped(node)
        || status_raw.eq_ignore_ascii_case("stopped")
        || node
            .tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("stopped") || t.eq_ignore_ascii_case("user-stopped"))
        || node
            .body
            .get("stopped")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || node
            .body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("stopped"))
        || node
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|r| {
                let rl = r.trim().to_ascii_lowercase();
                rl == "stopped"
                    || rl.starts_with("stopped by ")
                    || rl.starts_with("operator stopped")
            })
}

/// Returns `true` iff `tags`/`body` carry an explicit dispatch/circuit/operator park marker
/// (excluding `stopped`/`user-stopped` markers and non-parked `blocked_kind` values).
pub(crate) fn has_explicit_park_marker(tags: &[String], body: &Value) -> bool {
    tags.iter()
        .any(|t| t.eq_ignore_ascii_case("parked") || t.eq_ignore_ascii_case("circuit-open"))
        || body.get("parked").and_then(Value::as_bool) == Some(true)
        || body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || body
            .get("parked_stage")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("stopped"))
        || body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("parked"))
}

/// Returns `true` iff `node` is explicitly parked on the node itself and NOT operator-stopped.
pub(super) fn is_task_explicitly_parked(node: &Node, status_raw: &str) -> bool {
    !is_task_stopped_node(node, status_raw) && has_explicit_park_marker(&node.tags, &node.body)
}

/// Returns `true` iff `node` is a canonical container task (`task:container`, non-null `rollup`,
/// or parent of a live non-superseded child via `subtask_of` / `child_of`).
pub(super) fn is_task_container_cached(
    node: &Node,
    task_children: &BTreeMap<String, Vec<String>>,
    tasks: &BTreeMap<String, Node>,
) -> bool {
    impromptu_tasks::is_container_node(node)
        || task_children.get(&node.id).is_some_and(|children| {
            children.iter().any(|cid| {
                tasks.get(cid).is_some_and(|cn| {
                    !cn.deleted
                        && impromptu_tasks::has_tag(&cn.tags, impromptu_tasks::TAG_TASK)
                        && !impromptu_tasks::has_tag(&cn.tags, impromptu_tasks::TAG_SUPERSEDED)
                })
            })
        })
}

/// Loads active `swarm.task_dispatch.state` parked-task watermarks from the latest state node.
pub(crate) fn load_dispatch_parked_map(store: &Store) -> Result<HashMap<String, Option<i64>>, String> {
    let entries = store.tag_entries_page("state", None, None, Some(MAX_STATE_TAG_ENTRIES))?;
    let mut want: Vec<String> = entries
        .into_iter()
        .map(|e| e.node_id)
        .filter(|id| is_state_key_match(id, DISPATCH_STATE_KEY))
        .collect();
    want.sort();
    want.dedup();
    if want.is_empty() {
        return Ok(HashMap::new());
    }
    let fetched = fetch_nodes_by_ids(store, &want)?;
    Ok(pick_latest_state_node(&fetched, DISPATCH_STATE_KEY)
        .map(|d| impromptu_swarm::load_dispatch_parked_tasks(store, d))
        .unwrap_or_default())
}

/// Returns `true` iff `node` is an active (non-terminal, non-handed-off, non-stopped) task parked
/// in `state:swarm.task_dispatch` without a newer unconsumed `body.circuit_reset_at_ms`.
pub(crate) fn is_task_actively_dispatch_parked(
    node: &Node,
    parked_tasks: &HashMap<String, Option<i64>>,
) -> bool {
    if node.deleted || !node.tags.iter().any(|t| t == "task") {
        return false;
    }
    let Some(&consumed_reset_ms) = parked_tasks.get(&node.id) else {
        return false;
    };
    let status = status_of(&node.tags, &node.body).unwrap_or_default();
    if is_task_hard_terminal(&status)
        || matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "landed" | "merged" | "resolved" | "superseded" | "wontfix" | "duplicate"
        )
    {
        return false;
    }
    if is_task_stopped_node(node, &status) {
        return false;
    }
    // Instant read-your-writes after unpark: if `body.circuit_reset_at_ms` already exceeds the
    // ledger's `consumed_circuit_reset_ms` and the task node no longer carries `parked`,
    // `circuit-open`, or `status:blocked`, the ledger's `parked: true` entry is already superseded.
    let has_park_tag = node
        .tags
        .iter()
        .any(|t| t == "parked" || t == "circuit-open");
    let fresh_reset = node
        .body
        .get("circuit_reset_at_ms")
        .and_then(Value::as_i64)
        .filter(|&ts| ts > 0)
        .is_some_and(|reset_ms| consumed_reset_ms.is_none_or(|prev| reset_ms > prev));
    has_park_tag || status.trim().eq_ignore_ascii_case("blocked") || !fresh_reset
}

fn summarize_dispatch(store: &Store, node: &Node) -> (DispatchSummary, HashMap<String, Option<i64>>) {
    let parked_ids = impromptu_swarm::load_dispatch_parked_tasks(store, node);
    let last_reset_at_ms = node
        .body
        .get("last_reset_at_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0)
        .or_else(|| {
            node.body
                .get("consumed_circuit_resets")
                .and_then(Value::as_object)
                .and_then(|m| {
                    m.values()
                        .filter_map(|v| v.as_array().and_then(|a| a.first()).and_then(Value::as_i64))
                        .filter(|&t| t > 0)
                        .max()
                })
        });
    let summary = DispatchSummary {
        parked_count: 0,
        circuit_open: node
            .body
            .get("circuit_open")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        circuit_opened_by_external_pause: node
            .body
            .get("circuit_opened_by_external_pause")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        external_pause_active: node
            .body
            .get("external_pause_active")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        circuit_reason: node
            .body
            .get("circuit_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        circuit_opened_at_ms: node
            .body
            .get("circuit_opened_at_ms")
            .and_then(Value::as_i64)
            .filter(|&t| t > 0),
        last_reset_at_ms,
    };
    (summary, parked_ids)
}

fn apply_promote_state_node(slice: &mut StateSlice, p: &Node) {
    slice.promote_id = Some(p.id.clone());
    slice.promote_rev = p
        .body
        .get("last_promoted_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    slice.promote_binary_rev = p
        .body
        .get("last_promoted_binary_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    slice.promote_active_prep = p.body.get("active_prep").filter(|v| !v.is_null()).cloned();
    slice.train_health.blocked_culprit_rev = p
        .body
        .get("blocked_culprit_cl")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    slice.train_health.promote_last_error = p
        .body
        .get("last_error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    slice.train_health.promote_updated_at_ms = p
        .body
        .get("updated_at_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0)
        .or(Some(p.updated_at));
    slice.train_health.promote_paused =
        p.body.get("paused").and_then(Value::as_bool).unwrap_or(false);
    slice.train_health.promote_pause_reason = p
        .body
        .get("pause_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    slice.train_health.promote_paused_by = p
        .body
        .get("paused_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
}

fn apply_merge_state_node(slice: &mut StateSlice, m: &Node) {
    slice.merge_id = Some(m.id.clone());
    slice.merge_active_prep = m.body.get("active_prep").filter(|v| !v.is_null()).cloned();
    slice.train_health.baseline_red = m
        .body
        .get("baseline_red")
        .filter(|v| !v.is_null() && *v != &Value::Bool(false))
        .cloned();
    slice.train_health.merge_backoff_until_ms = m
        .body
        .get("backoff_until_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0);
    slice.train_health.merge_consecutive_errors = m
        .body
        .get("consecutive_errors")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(u64::from(u32::MAX)) as u32;
    slice.train_health.merge_last_error = m
        .body
        .get("last_error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    slice.train_health.merge_last_error_at_ms = m
        .body
        .get("last_error_at_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0);
    slice.train_health.merge_paused =
        m.body.get("paused").and_then(Value::as_bool).unwrap_or(false);
    slice.train_health.merge_pause_reason = m
        .body
        .get("pause_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    slice.train_health.merge_paused_by = m
        .body
        .get("paused_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
}

fn count_active_parked_tasks(
    store: &Store,
    parked_ids: &HashMap<String, Option<i64>>,
    tasks: &BTreeMap<String, Node>,
    tasks_truncated: bool,
) -> Result<usize, String> {
    if parked_ids.is_empty() {
        return Ok(0);
    }
    let mut active = 0usize;
    let mut missing = Vec::new();
    for id in parked_ids.keys() {
        if let Some(node) = tasks.get(id) {
            if is_task_actively_dispatch_parked(node, parked_ids) {
                active += 1;
            }
        } else if tasks_truncated {
            missing.push(id.clone());
        }
    }
    if !missing.is_empty() {
        missing.sort();
        missing.truncate(FAST_NODES_CLAMP);
        for node in fetch_nodes_by_ids(store, &missing)? {
            if is_task_actively_dispatch_parked(&node, parked_ids) {
                active += 1;
            }
        }
    }
    Ok(active)
}

fn pick_latest_state_node<'a>(nodes: &'a [Node], key: &str) -> Option<&'a Node> {
    nodes
        .iter()
        .filter(|n| !n.deleted && is_state_key_match(&n.id, key))
        .max_by(|a, b| {
            (a.updated_at, a.version, a.id.as_str()).cmp(&(b.updated_at, b.version, b.id.as_str()))
        })
}

fn load_targeted_state_slice(
    store: &Store,
    state_entries: Vec<impromptu_store::NodeTagEntry>,
    snapshots: &mut BTreeMap<String, Node>,
) -> Result<StateSlice, String> {
    let mut want = Vec::new();
    let mut seen = HashSet::new();
    let mut extra_snap_count = 0usize;
    for ent in state_entries {
        let id = ent.node_id;
        if !seen.insert(id.clone()) {
            continue;
        }
        if is_state_key_match(&id, PROMOTE_TRAIN_STATE_KEY)
            || is_state_key_match(&id, MERGE_TRAIN_STATE_KEY)
            || is_state_key_match(&id, DISPATCH_STATE_KEY)
        {
            want.push(id);
        } else if is_snapshot_state_id(&id)
            && !snapshots.contains_key(&id)
            && extra_snap_count < MAX_SNAPSHOT_NODES
        {
            extra_snap_count += 1;
            want.push(id);
        }
    }
    let fetched = fetch_nodes_by_ids(store, &want)?;
    let mut slice = StateSlice::default();
    if let Some(p) = pick_latest_state_node(&fetched, PROMOTE_TRAIN_STATE_KEY) {
        apply_promote_state_node(&mut slice, p);
    }
    if let Some(m) = pick_latest_state_node(&fetched, MERGE_TRAIN_STATE_KEY) {
        apply_merge_state_node(&mut slice, m);
    }
    if let Some(d) = pick_latest_state_node(&fetched, DISPATCH_STATE_KEY) {
        slice.dispatch_id = Some(d.id.clone());
        let (summary, parked_ids) = summarize_dispatch(store, d);
        slice.dispatch = summary;
        slice.dispatch_parked_ids = parked_ids;
    }
    for n in fetched {
        if is_snapshot_state_id(&n.id) {
            snapshots.entry(n.id.clone()).or_insert(n);
        }
    }
    Ok(slice)
}

/// Bounded dispatch, train-health, and parked-ledger snapshot for `/api/brief`.
#[derive(Clone, Debug, Default)]
pub(crate) struct LaneStateSummary {
    pub(crate) dispatch: DispatchSummary,
    pub(crate) train_health: TrainHealthSummary,
    pub(crate) dispatch_parked_ids: HashMap<String, Option<i64>>,
    pub(crate) pause_version: u64,
    pub(crate) promote_paused_at_ms: Option<i64>,
    pub(crate) merge_paused_at_ms: Option<i64>,
}

fn overlay_external_dispatch_pause(store: &Store, dispatch: &mut DispatchSummary) -> u64 {
    let policy_node = store
        .node_get(impromptu_swarm::task_dispatch::POLICY_TASK_DISPATCH_PAUSE)
        .ok()
        .flatten()
        .filter(|n| !n.deleted);
    let pn = match policy_node {
        Some(n) => n,
        None if !store.is_multi_user().unwrap_or(true) => {
            let Ok(legacy_id) = impromptu_store::format_state_node_id(
                impromptu_store::backend::DEFAULT_HUMAN_PRINCIPAL,
                impromptu_swarm::task_dispatch::STATE_TASK_DISPATCH_PAUSE,
            ) else {
                return 0;
            };
            let Ok(Some(ln)) = store.node_get(&legacy_id) else {
                return 0;
            };
            if ln.deleted {
                return 0;
            }
            ln
        }
        None => return 0,
    };
    let pause_at = pn.body.get("updated_at_ms").and_then(Value::as_i64).unwrap_or(pn.updated_at);
    let disp_at = dispatch
        .circuit_opened_at_ms
        .into_iter()
        .chain(dispatch.last_reset_at_ms)
        .max()
        .unwrap_or(0);
    if pause_at >= disp_at {
        let paused = pn.body.get("paused").and_then(Value::as_bool).unwrap_or(false);
        let reset = pn.body.get("reset_circuit").and_then(Value::as_bool).unwrap_or(false);
        dispatch.external_pause_active = paused;
        if paused {
            if !dispatch.circuit_open {
                dispatch.circuit_opened_by_external_pause = true;
            }
            dispatch.circuit_open = true;
            if let Some(r) = pn
                .body
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                dispatch.circuit_reason = Some(r.to_string());
            }
        } else if reset || dispatch.circuit_opened_by_external_pause {
            dispatch.circuit_open = false;
            dispatch.circuit_opened_by_external_pause = false;
            dispatch.circuit_reason = None;
        }
    }
    pn.version
}

/// Reads the latest dispatch, external-pause, and (optionally) merge/promote train state nodes
/// without triggering a full Flywheel event-timeline backfill.
pub(crate) fn read_lane_state_summary(
    store: &Store,
    include_trains: bool,
) -> Result<LaneStateSummary, String> {
    let entries = store.tag_entries_page("state", None, None, Some(MAX_STATE_TAG_ENTRIES))?;
    let mut want = Vec::new();
    let mut seen = HashSet::new();
    for ent in entries {
        let id = ent.node_id;
        let matches = is_state_key_match(&id, DISPATCH_STATE_KEY)
            || (include_trains
                && (is_state_key_match(&id, PROMOTE_TRAIN_STATE_KEY)
                    || is_state_key_match(&id, MERGE_TRAIN_STATE_KEY)));
        if matches && seen.insert(id.clone()) {
            want.push(id);
        }
    }
    let fetched = if want.is_empty() { Vec::new() } else { fetch_nodes_by_ids(store, &want)? };
    let mut slice = StateSlice::default();
    let mut out = LaneStateSummary::default();
    if include_trains {
        if let Some(p) = pick_latest_state_node(&fetched, PROMOTE_TRAIN_STATE_KEY) {
            apply_promote_state_node(&mut slice, p);
            out.promote_paused_at_ms =
                p.body.get("paused_at_ms").and_then(Value::as_i64).filter(|&t| t > 0);
        }
        if let Some(m) = pick_latest_state_node(&fetched, MERGE_TRAIN_STATE_KEY) {
            apply_merge_state_node(&mut slice, m);
            out.merge_paused_at_ms =
                m.body.get("paused_at_ms").and_then(Value::as_i64).filter(|&t| t > 0);
        }
    }
    if let Some(d) = pick_latest_state_node(&fetched, DISPATCH_STATE_KEY) {
        let (summary, parked_ids) = summarize_dispatch(store, d);
        slice.dispatch = summary;
        slice.dispatch_parked_ids = parked_ids;
    }
    out.pause_version = overlay_external_dispatch_pause(store, &mut slice.dispatch);
    out.dispatch = slice.dispatch;
    out.train_health = slice.train_health;
    out.dispatch_parked_ids = slice.dispatch_parked_ids;
    Ok(out)
}

/// Store event kind emitted when a candidate task is conflict-peeled from a merge-train batch.
pub(crate) const EVENT_BATCH_PEELED: &str = "flywheel.batch.peeled";

/// Optional merge/promote train batch summary over durable Store checkpoints for `/api/tasks*`.
/// Returns `None` when no train state node exists in `store`.
pub(crate) fn read_merge_train_summary(
    store: &Store,
    approved_leaf_ids: &BTreeSet<String>,
) -> Result<Option<impromptu_tasks::MergeTrainSummary>, String> {
    let entries = store.tag_entries_page("state", None, None, Some(MAX_STATE_TAG_ENTRIES))?;
    let mut want = Vec::new();
    let mut seen = HashSet::new();
    for ent in entries {
        if (is_state_key_match(&ent.node_id, PROMOTE_TRAIN_STATE_KEY)
            || is_state_key_match(&ent.node_id, MERGE_TRAIN_STATE_KEY))
            && seen.insert(ent.node_id.clone())
        {
            want.push(ent.node_id);
        }
    }
    if want.is_empty() {
        return Ok(None);
    }
    let fetched = fetch_nodes_by_ids(store, &want)?;
    let promote = pick_latest_state_node(&fetched, PROMOTE_TRAIN_STATE_KEY);
    let merge = pick_latest_state_node(&fetched, MERGE_TRAIN_STATE_KEY);
    if promote.is_none() && merge.is_none() {
        return Ok(None);
    }
    let default_tier = promote
        .and_then(|n| n.body.get("last_batch_tier"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut batches = Vec::new();
    let mut seen_batches = HashSet::new();
    let mut in_batch_ids = BTreeSet::new();
    let mut push_batch = |raw: &Value, fallback_phase: &str| {
        let Some(obj) = raw.as_object() else { return };
        let batch_id = match obj.get("batch_id") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            _ => return,
        };
        if !seen_batches.insert(batch_id.clone()) {
            return;
        }
        let phase = obj
            .get("phase")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_phase)
            .to_string();
        let task_ids: Vec<String> = obj
            .get("candidate_task_ids")
            .or_else(|| obj.get("task_ids"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && approved_leaf_ids.contains(*s))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if task_ids.is_empty() {
            return;
        }
        for tid in &task_ids {
            in_batch_ids.insert(tid.clone());
        }
        let rev_str = |k: &str| match obj.get(k) {
            Some(Value::Number(n)) => Some(n.to_string()),
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            _ => None,
        };
        let count = task_ids.len();
        batches.push(impromptu_tasks::MergeTrainBatch {
            batch_id,
            phase,
            tier: obj.get("tier").and_then(Value::as_str).map(str::to_string).or_else(|| default_tier.clone()),
            task_ids,
            count,
            base_rev: rev_str("base_rev"),
            target_rev: rev_str("target_rev"),
            started_at_ms: obj.get("started_at_ms").and_then(Value::as_i64).unwrap_or(0),
        });
    };
    if let Some(m) = merge.and_then(|n| n.body.get("active_prep")) {
        push_batch(m, "assembling/verifying");
    }
    if let Some(p) = promote {
        if let Some(ap) = p.body.get("active_promote") {
            push_batch(ap, "promoting -> main");
        }
        if let Some(ap) = p.body.get("active_prep") {
            push_batch(ap, "assembling/verifying");
        }
    }
    let unbatched_count = approved_leaf_ids.iter().filter(|id| !in_batch_ids.contains(*id)).count();
    let in_train_count = in_batch_ids.len() + unbatched_count;
    Ok(Some(impromptu_tasks::MergeTrainSummary {
        in_train_count,
        unbatched_count,
        batches,
    }))
}

fn read_triage_tag_floors(store: &Store) -> FlywheelTriageCounts {
    let mut floors = FlywheelTriageCounts::default();
    if let Ok(StoreReadResult::TagCounts(rows)) = store.read(StoreRead::TagCounts {
        prefix: Some("triage:".to_string()),
    }) {
        for r in rows {
            match r.tag.as_str() {
                "triage:pending" => floors.pending = r.count,
                "triage:deferred" => floors.snoozed = r.count,
                "triage:rejected" => floors.dismissed = r.count,
                _ => {}
            }
        }
    }
    floors
}

fn collect_health_snapshots(nodes: Vec<Node>) -> (BTreeMap<String, Value>, HashSet<String>) {
    let mut by_suite = BTreeMap::new();
    let mut ids = HashSet::new();
    for n in nodes {
        if n.deleted {
            continue;
        }
        ids.insert(n.id);
        if let Some(sid) = n
            .body
            .get("suite_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            by_suite.insert(sid.to_string(), n.body);
        }
    }
    (by_suite, ids)
}

fn load_store_nodes_bounded(store: &Store, full_cap: bool) -> Result<CachedStoreNodes, String> {
    let reads = vec![
        StoreRead::Nodes {
            owner: None,
            tags: vec!["task".into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(FAST_NODES_CLAMP),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec![BINDING_TAG.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(FAST_NODES_CLAMP),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec![SNAPSHOT_TAG.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(MAX_SNAPSHOT_NODES),
        },
        StoreRead::NodeTagEntries {
            id: None,
            tag: Some("state".into()),
            before_ts: None,
            before_id: None,
            limit: Some(MAX_STATE_TAG_ENTRIES),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec![HEALTH_SNAPSHOT_TAG.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(MAX_HEALTH_SNAPSHOT_NODES),
        },
    ];
    let mut results = match store.read(StoreRead::Snapshot { reads })? {
        StoreReadResult::Snapshot(s) => s.results.into_iter(),
        other => return Err(format!("unexpected Snapshot result: {other:?}")),
    };
    let take_nodes = |r: Option<StoreReadResult>| match r {
        Some(StoreReadResult::Nodes(v)) => v,
        _ => Vec::new(),
    };
    let raw_tasks = take_nodes(results.next());
    let raw_bindings = take_nodes(results.next());
    let raw_snaps = take_nodes(results.next());
    let state_entries = match results.next() {
        Some(StoreReadResult::NodeTagEntries(v)) => v,
        _ => Vec::new(),
    };
    let raw_health = take_nodes(results.next());

    let (task_vec, tasks_truncated) = if full_cap && raw_tasks.len() >= FAST_NODES_CLAMP {
        load_tag_nodes_bounded(store, "task", MAX_BG_TASK_NODES)?
    } else {
        let sat = raw_tasks.len() >= FAST_NODES_CLAMP;
        (raw_tasks, sat)
    };
    let (binding_vec, bindings_truncated) = if raw_bindings.len() >= FAST_NODES_CLAMP {
        load_tag_nodes_bounded(store, BINDING_TAG, MAX_BG_BINDING_NODES)?
    } else {
        (raw_bindings, false)
    };
    let triage_floors = if bindings_truncated {
        read_triage_tag_floors(store)
    } else {
        FlywheelTriageCounts::default()
    };

    let tasks: BTreeMap<String, Node> = task_vec
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| (n.id.clone(), n))
        .collect();
    let bindings: BTreeMap<String, BindingSummary> = binding_vec
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| {
            let summary = summarize_binding(&n.id, n.updated_at, &n.body);
            (n.id, summary)
        })
        .collect();
    let binding_tasks = resolve_binding_tasks(store, &bindings, Some(&tasks))?;
    let mut snapshots: BTreeMap<String, Node> = raw_snaps
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| (n.id.clone(), n))
        .collect();
    let mut state = load_targeted_state_slice(store, state_entries, &mut snapshots)?;
    state.dispatch.parked_count =
        count_active_parked_tasks(store, &state.dispatch_parked_ids, &tasks, tasks_truncated)?;
    let (health_snapshots, health_node_ids) = collect_health_snapshots(raw_health);
    let task_deps = load_task_deps(store)?;
    let task_children = load_task_children(store)?;

    Ok(CachedStoreNodes {
        tasks,
        tasks_truncated,
        task_deps,
        task_children,
        bindings,
        binding_tasks,
        bindings_truncated,
        triage_floors,
        snapshots,
        state,
        health_snapshots,
        health_node_ids,
        last_full_sync: Instant::now(),
        is_full_cap: full_cap || (!tasks_truncated && !bindings_truncated),
    })
}

fn load_task_deps(store: &Store) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for edge in store.edge_list_kind(None, None, Some(impromptu_tasks::EDGE_KIND_DEPENDS_ON))? {
        if let Some(dep_id) = impromptu_tasks::parse_node_handle(&edge.dst) {
            out.entry(edge.src).or_default().push(dep_id.to_string());
        }
    }
    Ok(out)
}

fn load_task_children(store: &Store) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seen = HashSet::new();
    for kind in [
        impromptu_tasks::EDGE_KIND_SUBTASK_OF,
        impromptu_tasks::EDGE_KIND_CHILD_OF,
    ] {
        for edge in store.edge_list_kind(None, None, Some(kind))? {
            if let Some(parent_id) = impromptu_tasks::parse_node_handle(&edge.dst) {
                if !edge.src.is_empty() && edge.src != parent_id && seen.insert(edge.src.clone()) {
                    out.entry(parent_id.to_string()).or_default().push(edge.src);
                }
            }
        }
    }
    Ok(out)
}

fn apply_dirty_nodes(
    store: &Store,
    prev: &CachedStoreNodes,
    dirty: &DirtyFlags,
) -> Result<CachedStoreNodes, String> {
    let mut next = prev.clone();
    if !dirty.tasks.is_empty() {
        if dirty.tasks.len() > MAX_DIRTY_POINT_FETCH {
            let (tv, tr) = load_tag_nodes_bounded(store, "task", MAX_BG_TASK_NODES)?;
            next.tasks = tv.into_iter().map(|n| (n.id.clone(), n)).collect();
            next.tasks_truncated = tr;
        } else {
            let ids: Vec<String> = dirty.tasks.iter().cloned().collect();
            for id in &ids {
                next.tasks.remove(id);
            }
            for n in fetch_nodes_by_ids(store, &ids)? {
                if n.tags.iter().any(|t| t == "task") {
                    next.tasks.insert(n.id.clone(), n);
                }
            }
        }
    }
    if dirty.deps {
        next.task_deps = load_task_deps(store)?;
        next.task_children = load_task_children(store)?;
    }
    if dirty.bindings_full || !dirty.bindings.is_empty() {
        if dirty.bindings_full || dirty.bindings.len() > MAX_DIRTY_POINT_FETCH {
            let (bv, tr) = load_tag_nodes_bounded(store, BINDING_TAG, MAX_BG_BINDING_NODES)?;
            next.bindings = bv
                .into_iter()
                .map(|n| {
                    let s = summarize_binding(&n.id, n.updated_at, &n.body);
                    (n.id, s)
                })
                .collect();
            next.bindings_truncated = tr;
            next.triage_floors = if tr {
                read_triage_tag_floors(store)
            } else {
                FlywheelTriageCounts::default()
            };
        } else {
            let ids: Vec<String> = dirty.bindings.iter().cloned().collect();
            for id in &ids {
                next.bindings.remove(id);
            }
            for n in fetch_nodes_by_ids(store, &ids)? {
                if n.tags.iter().any(|t| t == BINDING_TAG) {
                    let s = summarize_binding(&n.id, n.updated_at, &n.body);
                    next.bindings.insert(n.id, s);
                }
            }
            if next.bindings_truncated {
                next.triage_floors = read_triage_tag_floors(store);
            }
        }
    }
    if dirty.bindings_full || !dirty.bindings.is_empty() || !dirty.tasks.is_empty() {
        next.binding_tasks = resolve_binding_tasks(store, &next.bindings, Some(&next.tasks))?;
    }
    let mut dispatch_changed = false;
    if dirty.snapshots {
        let (sv, _) = load_tag_nodes_bounded(store, SNAPSHOT_TAG, MAX_SNAPSHOT_NODES)?;
        let mut snaps: BTreeMap<String, Node> =
            sv.into_iter().map(|n| (n.id.clone(), n)).collect();
        let entries = store.tag_entries_page("state", None, None, Some(MAX_STATE_TAG_ENTRIES))?;
        next.state = load_targeted_state_slice(store, entries, &mut snaps)?;
        next.snapshots = snaps;
        dispatch_changed = true;
    } else {
        let mut state_ids = Vec::new();
        for (set, cur) in [
            (&dirty.promote_ids, &next.state.promote_id),
            (&dirty.merge_ids, &next.state.merge_id),
            (&dirty.dispatch_ids, &next.state.dispatch_id),
        ] {
            if !set.is_empty() {
                state_ids.extend(set.iter().cloned());
                if let Some(cid) = cur {
                    if !set.contains(cid) {
                        state_ids.push(cid.clone());
                    }
                }
            }
        }
        if !state_ids.is_empty() {
            let fetched = fetch_nodes_by_ids(store, &state_ids)?;
            if !dirty.promote_ids.is_empty() {
                if let Some(p) = pick_latest_state_node(&fetched, PROMOTE_TRAIN_STATE_KEY) {
                    apply_promote_state_node(&mut next.state, p);
                }
            }
            if !dirty.merge_ids.is_empty() {
                if let Some(m) = pick_latest_state_node(&fetched, MERGE_TRAIN_STATE_KEY) {
                    apply_merge_state_node(&mut next.state, m);
                }
            }
            if !dirty.dispatch_ids.is_empty() {
                if let Some(d) = pick_latest_state_node(&fetched, DISPATCH_STATE_KEY) {
                    next.state.dispatch_id = Some(d.id.clone());
                    let (summary, parked_ids) = summarize_dispatch(store, d);
                    next.state.dispatch = summary;
                    next.state.dispatch_parked_ids = parked_ids;
                    dispatch_changed = true;
                }
            }
        }
    }
    let parked_task_dirty = !next.state.dispatch_parked_ids.is_empty()
        && (dirty.tasks.len() > MAX_DIRTY_POINT_FETCH
            || dirty
                .tasks
                .iter()
                .any(|id| next.state.dispatch_parked_ids.contains_key(id)));
    if dispatch_changed || parked_task_dirty {
        next.state.dispatch.parked_count = count_active_parked_tasks(
            store,
            &next.state.dispatch_parked_ids,
            &next.tasks,
            next.tasks_truncated,
        )?;
    }
    if dirty.health {
        let (hv, _) =
            load_tag_nodes_bounded(store, HEALTH_SNAPSHOT_TAG, MAX_HEALTH_SNAPSHOT_NODES)?;
        let (by_suite, ids) = collect_health_snapshots(hv);
        next.health_snapshots = by_suite;
        next.health_node_ids = ids;
    }
    Ok(next)
}

pub(crate) enum DashboardLookup {
    Encoded {
        payload: EncodedPayload,
        needs_refresh: bool,
    },
    Snapshot {
        snapshot: Arc<FlywheelBaseSnapshot>,
        needs_refresh: bool,
    },
    Miss,
}

/// Pure in-memory SWR lookup (zero Store or filesystem I/O).
pub(crate) fn lookup_dashboard_swr(
    store_path: &Path,
    window: &str,
    executor: Option<&str>,
    source: Option<&str>,
    tz_offset_min: i32,
) -> DashboardLookup {
    let g = lock_cache();
    let Some(entry) = g.stores.get(store_path) else {
        return DashboardLookup::Miss;
    };
    let Some(ref snap) = entry.snapshot else {
        return DashboardLookup::Miss;
    };
    let stale = entry
        .checked_at
        .is_none_or(|t| t.elapsed() >= DASHBOARD_FRESH_TTL);
    let needs_refresh = stale || snap.warming;
    let key = (
        store_path.to_path_buf(),
        window.to_string(),
        executor.unwrap_or("all").to_string(),
        source.unwrap_or("all").to_string(),
        tz_offset_min,
    );
    if let Some(hit) = g.responses.get(&key) {
        let now_ms = epoch_now_ms();
        let defer_crossed = snap.bindings.iter().any(|b| {
            matches!(
                b.triage,
                BindingTriageKind::DeferredUntil(exp)
                    if hit.computed_at_ms < exp && now_ms >= exp
            )
        });
        if !defer_crossed
            && hit.generation == snap.generation
            && hit.computed_at.elapsed() < RESPONSE_REUSE_TTL
        {
            return DashboardLookup::Encoded {
                payload: hit.payload.clone(),
                needs_refresh,
            };
        }
    }
    DashboardLookup::Snapshot {
        snapshot: Arc::clone(snap),
        needs_refresh,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DashboardCacheScope<'a> {
    pub(crate) store_path: &'a Path,
    pub(crate) window: &'a str,
    pub(crate) executor: Option<&'a str>,
    pub(crate) source: Option<&'a str>,
    pub(crate) tz_offset_min: i32,
}

pub(crate) fn store_encoded_dashboard(
    scope: DashboardCacheScope<'_>,
    generation: u64,
    computed_at_ms: i64,
    payload: EncodedPayload,
) {
    let mut g = lock_cache();
    let still_current = g
        .stores
        .get(scope.store_path)
        .and_then(|e| e.snapshot.as_ref())
        .is_some_and(|s| s.generation == generation);
    if !still_current {
        return;
    }
    if g.responses.len() >= MAX_CACHED_RESPONSES {
        #[cfg(test)]
        {
            let g = &mut *g;
            g.responses.retain(|k, _| g.pinned_stores.contains(&k.0));
        }
        #[cfg(not(test))]
        g.responses.clear();
    }
    g.responses.insert(
        (
            scope.store_path.to_path_buf(),
            scope.window.to_string(),
            scope.executor.unwrap_or("all").to_string(),
            scope.source.unwrap_or("all").to_string(),
            scope.tz_offset_min,
        ),
        CachedResponse {
            generation,
            computed_at: Instant::now(),
            computed_at_ms,
            payload,
        },
    );
}

/// Pure in-memory SWR lookup for `/api/flywheel/health` (zero Store or disk I/O).
pub(crate) fn lookup_health_swr(
    store_path: &Path,
    detail_full: bool,
) -> Option<(EncodedPayload, bool)> {
    let g = lock_cache();
    let health = g.stores.get(store_path)?.health.as_ref()?;
    if health
        .next_defer_expiry_ms
        .is_some_and(|exp| epoch_now_ms() >= exp)
    {
        return None;
    }
    let payload = if detail_full {
        health.full.clone()?
    } else {
        health.slim.clone()
    };
    Some((payload, health.checked_at.elapsed() >= HEALTH_FRESH_TTL))
}

/// Returns the current monotonic binding generation for `store_path` (if indexed).
pub(crate) fn current_binding_gen(store_path: &Path) -> Option<u64> {
    lock_cache().stores.get(store_path).map(|e| e.binding_gen)
}

/// Returns true when the cached `db_stamp` differs from `cur_stamp` (or no snapshot exists).
pub(crate) fn stamp_differs(store_path: &Path, cur_stamp: DbFileStamp) -> bool {
    let g = lock_cache();
    g.stores
        .get(store_path)
        .is_none_or(|e| e.snapshot.is_none() || e.db_stamp != cur_stamp)
}

fn invalidate_store_in(g: &mut FlywheelCache, store_path: &Path) {
    if let Some(entry) = g.stores.get_mut(store_path) {
        entry.snapshot = None;
        entry.health = None;
        entry.nodes = None;
        entry.checked_at = None;
        // Keep recency fresh so clearing `checked_at` does not make a just-mutated
        // store (and its warmed `EventTimelineIndex`) the first eviction victim.
        entry.last_touched = Some(Instant::now());
        entry.binding_gen = entry.binding_gen.wrapping_add(1);
        entry.invalidated_epoch = entry.invalidated_epoch.wrapping_add(1);
        entry.health_invalidated_epoch = entry.health_invalidated_epoch.wrapping_add(1);
    }
    g.responses.retain(|k, _| k.0 != store_path);
}

/// Invalidates cached dashboard/health projections after a local mutation while
/// retaining the already-warmed `EventTimelineIndex` so the next read stays fast.
pub(crate) fn invalidate_flywheel_store(store_path: &Path) {
    let mut g = lock_cache();
    invalidate_store_in(&mut g, store_path);
}

/// Invalidates cached health scorecard bytes after `POST /api/flywheel/health/run`.
pub(crate) fn invalidate_flywheel_health(store_path: &Path) {
    let mut g = lock_cache();
    if let Some(entry) = g.stores.get_mut(store_path) {
        entry.health = None;
        entry.last_touched = Some(Instant::now());
        entry.health_invalidated_epoch = entry.health_invalidated_epoch.wrapping_add(1);
    }
}

/// Fast, strictly bounded cold seed used only when no snapshot is cached yet.
///
/// Never scans a large event backlog: catches up inline only when the gap is
/// `<= COLD_INLINE_EVENT_CAP` (256 events); otherwise sets `warming = true` so
/// the caller can return immediately and trigger [`spawn_flywheel_bg_refresh`].
pub(crate) fn seed_dashboard_snapshot_bounded(
    cfg_path: Option<&Path>,
    store: &Store,
    store_path: &Path,
    now_ms: i64,
) -> Result<Arc<FlywheelBaseSnapshot>, String> {
    let (prev_idx, inv_epoch, health_inv_epoch) = {
        let g = lock_cache();
        if let Some(e) = g.stores.get(store_path) {
            if let Some(ref snap) = e.snapshot {
                return Ok(Arc::clone(snap));
            }
            (Arc::clone(&e.index), e.invalidated_epoch, e.health_invalidated_epoch)
        } else {
            (Arc::new(EventTimelineIndex::default()), 0, 0)
        }
    };

    let cfg = load_cached_config(cfg_path);
    let head_seq = store.head_seq()?;
    let db_stamp = db_file_stamp(store_path);
    let mut pages_read = 0usize;
    let can_inline = if prev_idx.last_seq > head_seq {
        head_seq <= COLD_INLINE_EVENT_CAP
    } else if prev_idx.backfilled {
        head_seq.saturating_sub(prev_idx.last_seq) <= COLD_INLINE_EVENT_CAP
    } else {
        head_seq <= COLD_INLINE_EVENT_CAP
    };
    let (idx_arc, events_warming) = if can_inline {
        let (next_idx, _, pages) =
            advance_event_index_streaming(store, &prev_idx, head_seq, now_ms, None)?;
        pages_read = pages;
        (Arc::new(next_idx), false)
    } else if prev_idx.last_seq > head_seq {
        (Arc::new(EventTimelineIndex::default()), true)
    } else {
        (prev_idx, true)
    };
    let _ = pages_read;

    let nodes = Arc::new(load_store_nodes_bounded(store, false)?);
    let warming = events_warming || !nodes.is_full_cap;
    let health_next_defer_expiry_ms = next_health_defer_expiry_ms(&nodes.bindings, now_ms);
    let health_slim = encode_json(&assemble_health_json(
        &cfg,
        &nodes.health_snapshots,
        &nodes.bindings,
        &nodes.binding_tasks,
        nodes.state.promote_rev.or(idx_arc.last_promoted_rev),
        now_ms,
        false,
    ))?;

    let mut draft_snap = assemble_base_snapshot(&cfg, &nodes, &idx_arc, 0, warming, now_ms);
    let mut g = lock_cache();
    evict_stores_if_needed(&mut g, store_path);
    let entry = g.stores.entry(store_path.to_path_buf()).or_default();
    if let Some(ref existing) = entry.snapshot {
        if !existing.warming || warming {
            return Ok(Arc::clone(existing));
        }
    }
    entry.next_gen = entry.next_gen.wrapping_add(1);
    draft_snap.generation = entry.next_gen;
    let snap = Arc::new(draft_snap);
    #[cfg(test)]
    {
        entry.event_pages_read += pages_read;
        entry.full_node_reloads += 1;
    }
    if entry.invalidated_epoch == inv_epoch {
        if idx_arc.last_seq >= entry.index.last_seq || entry.index.last_seq > head_seq {
            entry.index = idx_arc;
        }
        entry.nodes = Some(nodes);
        entry.cfg_stamp = cfg.stamp.clone();
        entry.db_stamp = db_stamp;
        entry.mark_checked(Instant::now());
        entry.binding_gen = entry.binding_gen.wrapping_add(1);
        note_defer_expiry_ms_locked(&mut entry.rev_defer_deadlines, snap.next_defer_expiry_ms);
        entry.snapshot = Some(Arc::clone(&snap));
        if entry.health.is_none() && entry.health_invalidated_epoch == health_inv_epoch {
            note_defer_expiry_ms_locked(&mut entry.rev_defer_deadlines, health_next_defer_expiry_ms);
            entry.health = Some(CachedHealth {
                checked_at: Instant::now(),
                next_defer_expiry_ms: health_next_defer_expiry_ms,
                slim: health_slim,
                full: None,
            });
        }
    }
    Ok(snap)
}

/// Builds a Tasks-owned all-tasks pipeline [`FlywheelBaseSnapshot`] sharing the store's cached
/// [`CachedStoreNodes`] and [`EventTimelineIndex`] (including non-flywheel tasks and zero
/// coupling to `plugins/flywheel` enablement).
pub(crate) fn load_tasks_pipeline_snapshot_bounded(
    cfg_path: Option<&Path>,
    store: &Store,
    store_path: &Path,
    now_ms: i64,
    include_flywheel: bool,
) -> Result<(FlywheelBaseSnapshot, bool), String> {
    let mut cfg = (*load_cached_config(cfg_path)).clone();
    let cfg_stamp = cfg.stamp.clone();
    if !include_flywheel {
        cfg.executors.clear();
        cfg.sources.clear();
        cfg.health_enabled = false;
        cfg.health_suites.clear();
    }
    let head_seq = store.head_seq()?;
    let (cached_nodes, idx_arc, generation, needs_refresh, warming, seq_or_cfg_dirty) = {
        let g = lock_cache();
        if let Some(e) = g.stores.get(store_path) {
            let stale = e
                .checked_at
                .is_none_or(|t| t.elapsed() >= DASHBOARD_FRESH_TTL);
            let snap_warm = e.snapshot.as_ref().is_some_and(|s| s.warming);
            let dirty = e.index.last_seq != head_seq || e.cfg_stamp != cfg_stamp;
            (
                e.nodes.clone(),
                Arc::clone(&e.index),
                e.next_gen,
                stale || snap_warm || dirty,
                snap_warm,
                dirty,
            )
        } else {
            (None, Arc::new(EventTimelineIndex::default()), 0, true, false, true)
        }
    };
    let can_inline_refresh = seq_or_cfg_dirty
        && !warming
        && ((idx_arc.backfilled
            && head_seq >= idx_arc.last_seq
            && head_seq.saturating_sub(idx_arc.last_seq) <= COLD_INLINE_EVENT_CAP)
            || head_seq <= COLD_INLINE_EVENT_CAP);
    let (nodes, idx, gen_no, need_bg, is_warm) = match (cached_nodes, can_inline_refresh) {
        (Some(n), false) => (
            n,
            idx_arc,
            generation.max(1),
            needs_refresh,
            warming || seq_or_cfg_dirty,
        ),
        (prev, _) => {
            let seeded = if prev.is_some() {
                refresh_flywheel_snapshot_sync(cfg_path, store, store_path, now_ms)?
            } else {
                seed_dashboard_snapshot_bounded(cfg_path, store, store_path, now_ms)?
            };
            let g = lock_cache();
            let (n_opt, i_arc) = match g.stores.get(store_path) {
                Some(e) => (e.nodes.clone(), Arc::clone(&e.index)),
                None => (None, Arc::new(EventTimelineIndex::default())),
            };
            drop(g);
            let n = match n_opt {
                Some(v) => v,
                None => Arc::new(load_store_nodes_bounded(store, false)?),
            };
            (n, i_arc, seeded.generation, seeded.warming, seeded.warming)
        }
    };
    let mut scoped_nodes;
    let nodes_ref: &CachedStoreNodes = if include_flywheel {
        &nodes
    } else {
        scoped_nodes = (*nodes).clone();
        scoped_nodes.bindings.clear();
        scoped_nodes.binding_tasks.clear();
        scoped_nodes.triage_floors = FlywheelTriageCounts::default();
        scoped_nodes.snapshots.clear();
        scoped_nodes.health_snapshots.clear();
        scoped_nodes.health_node_ids.clear();
        scoped_nodes.state.merge_id = None;
        scoped_nodes.state.merge_active_prep = None;
        scoped_nodes.state.promote_id = None;
        scoped_nodes.state.promote_rev = None;
        scoped_nodes.state.promote_binary_rev = None;
        scoped_nodes.state.promote_active_prep = None;
        scoped_nodes.state.train_health = TrainHealthSummary::default();
        &scoped_nodes
    };
    let mut snap =
        assemble_base_snapshot_scoped(&cfg, nodes_ref, &idx, gen_no, is_warm, now_ms, true);
    if !include_flywheel {
        snap.last_promoted_rev = None;
        snap.last_promoted_binary_rev = None;
        snap.active_prep = None;
        snap.train_health = TrainHealthSummary::default();
        snap.health_alerts.clear();
        snap.active_suites_count = 0;
        snap.clean_suites_count = 0;
        snap.merge_train_events.clear();
    }
    // Overlay direct operator pause state (`policy:swarm.task_dispatch.pause`, with SingleUser
    // legacy `state:human:owner:swarm.task_dispatch.pause` fallback) when the dispatcher loop has
    // not yet folded it into `swarm.task_dispatch.state` (e.g. standalone UI or flywheel-disabled
    // mode), keeping pause/resume/reset read-your-writes immediate.
    let _ = overlay_external_dispatch_pause(store, &mut snap.dispatch);
    // Reconcile `dispatch.parked_count` with the deduplicated union of active ledger-parked and
    // explicitly parked non-container/non-stopped tasks (`is_task_stopped_node` excluded).
    let item_parked = snap
        .items
        .iter()
        .filter(|it| it.stage.is_active() && it.dispatch_parked)
        .count();
    if !nodes_ref.tasks_truncated {
        snap.dispatch.parked_count = item_parked;
    } else {
        let container_ledger_parked = nodes_ref
            .state
            .dispatch_parked_ids
            .keys()
            .filter(|id| {
                nodes_ref.tasks.get(id.as_str()).is_some_and(|n| {
                    (impromptu_tasks::has_tag(&n.tags, impromptu_tasks::TAG_SUPERSEDED)
                        || is_task_container_cached(n, &nodes_ref.task_children, &nodes_ref.tasks))
                        && is_task_actively_dispatch_parked(n, &nodes_ref.state.dispatch_parked_ids)
                })
            })
            .count();
        snap.dispatch.parked_count = snap
            .dispatch
            .parked_count
            .saturating_sub(container_ledger_parked)
            .max(item_parked);
    }
    Ok((snap, need_bg))
}

/// Full bounded, incremental refresh executed on background threads (and tests).
pub(crate) fn refresh_flywheel_snapshot_sync(
    cfg_path: Option<&Path>,
    store: &Store,
    store_path: &Path,
    now_ms: i64,
) -> Result<Arc<FlywheelBaseSnapshot>, String> {
    let (prev_idx, prev_nodes, prev_snap, prev_cfg_stamp, prev_db_stamp, inv_epoch, h_inv_epoch) = {
        let g = lock_cache();
        match g.stores.get(store_path) {
            Some(e) => (
                Arc::clone(&e.index),
                e.nodes.clone(),
                e.snapshot.clone(),
                e.cfg_stamp.clone(),
                e.db_stamp,
                e.invalidated_epoch,
                e.health_invalidated_epoch,
            ),
            None => (Arc::new(EventTimelineIndex::default()), None, None, Vec::new(), None, 0, 0),
        }
    };

    let cfg = load_cached_config(cfg_path);
    let cfg_changed = cfg.stamp != prev_cfg_stamp;
    let head_seq = store.head_seq()?;
    let db_stamp = db_file_stamp(store_path);
    let defer_crossed = prev_snap
        .as_ref()
        .and_then(|s| s.next_defer_expiry_ms)
        .is_some_and(|exp| now_ms >= exp);

    if let Some(ref snap) = prev_snap {
        if !snap.warming
            && !defer_crossed
            && !cfg_changed
            && prev_idx.backfilled
            && prev_idx.last_seq == head_seq
            && prev_db_stamp == db_stamp
            && prev_nodes
                .as_ref()
                .is_some_and(|n| n.is_full_cap && n.last_full_sync.elapsed() < FULL_RESYNC_INTERVAL)
        {
            let mut g = lock_cache();
            if let Some(e) = g.stores.get_mut(store_path) {
                if e.invalidated_epoch == inv_epoch {
                    e.mark_checked(Instant::now());
                    if let Some(ref mut h) = e.health {
                        h.checked_at = Instant::now();
                    }
                }
            }
            return Ok(Arc::clone(snap));
        }
    }

    let can_incremental_nodes = prev_nodes.as_ref().is_some_and(|n| {
        n.is_full_cap
            && prev_idx.backfilled
            && prev_idx.last_seq <= head_seq
            && n.last_full_sync.elapsed() < FULL_RESYNC_INTERVAL
            && prev_snap.as_ref().is_some_and(|s| !s.warming)
    });
    let known_for_dirty = if can_incremental_nodes {
        prev_nodes.as_deref()
    } else {
        None
    };
    let (next_idx, dirty, pages_read) =
        advance_event_index_streaming(store, &prev_idx, head_seq, now_ms, known_for_dirty)?;
    let _ = pages_read;
    let idx_arc = Arc::new(next_idx);
    let delta_complete = idx_arc.last_seq >= head_seq;

    if can_incremental_nodes
        && delta_complete
        && !defer_crossed
        && !cfg_changed
        && !dirty.any_dashboard()
        && !dirty.health
    {
        if let Some(ref snap) = prev_snap {
            let mut g = lock_cache();
            if let Some(e) = g.stores.get_mut(store_path) {
                #[cfg(test)]
                {
                    e.event_pages_read += pages_read;
                }
                if e.invalidated_epoch == inv_epoch {
                    e.index = idx_arc;
                    e.db_stamp = db_stamp;
                    e.mark_checked(Instant::now());
                    if let Some(ref mut h) = e.health {
                        h.checked_at = Instant::now();
                    }
                }
            }
            return Ok(Arc::clone(snap));
        }
    }

    let (nodes_arc, did_full_reload) = if can_incremental_nodes && delta_complete {
        let prev_n = prev_nodes.as_deref().expect("checked above");
        if dirty.any_dashboard() || dirty.health {
            (Arc::new(apply_dirty_nodes(store, prev_n, &dirty)?), false)
        } else {
            (Arc::clone(prev_nodes.as_ref().expect("checked above")), false)
        }
    } else {
        (Arc::new(load_store_nodes_bounded(store, true)?), true)
    };
    let _ = did_full_reload;

    let bound_task_dirty = dirty
        .tasks
        .iter()
        .any(|id| nodes_arc.binding_tasks.contains_key(id));
    let rebuild_health = did_full_reload
        || defer_crossed
        || cfg_changed
        || dirty.health
        || dirty.any_bindings()
        || bound_task_dirty
        || !dirty.promote_ids.is_empty()
        || dirty.snapshots
        || idx_arc.last_promoted_rev != prev_idx.last_promoted_rev;
    let health_next_defer_expiry_ms = next_health_defer_expiry_ms(&nodes_arc.bindings, now_ms);
    let health_slim = if rebuild_health {
        Some(encode_json(&assemble_health_json(
            &cfg,
            &nodes_arc.health_snapshots,
            &nodes_arc.bindings,
            &nodes_arc.binding_tasks,
            nodes_arc.state.promote_rev.or(idx_arc.last_promoted_rev),
            now_ms,
            false,
        ))?)
    } else {
        None
    };

    let rebuild_dash = did_full_reload
        || defer_crossed
        || cfg_changed
        || dirty.any_dashboard()
        || prev_snap.is_none();
    let draft_snap =
        rebuild_dash.then(|| assemble_base_snapshot(&cfg, &nodes_arc, &idx_arc, 0, false, now_ms));
    let mut g = lock_cache();
    evict_stores_if_needed(&mut g, store_path);
    let entry = g.stores.entry(store_path.to_path_buf()).or_default();
    #[cfg(test)]
    {
        entry.event_pages_read += pages_read;
        if did_full_reload {
            entry.full_node_reloads += 1;
        }
    }
    let snap = if let Some(mut draft) = draft_snap {
        entry.next_gen = entry.next_gen.wrapping_add(1);
        draft.generation = entry.next_gen;
        Arc::new(draft)
    } else {
        prev_snap.expect("checked above")
    };
    if entry.invalidated_epoch == inv_epoch {
        entry.index = idx_arc;
        entry.nodes = Some(nodes_arc);
        entry.cfg_stamp = cfg.stamp.clone();
        entry.db_stamp = db_stamp;
        entry.mark_checked(Instant::now());
        if did_full_reload || defer_crossed || dirty.any_bindings() || bound_task_dirty || dirty.health
        {
            entry.binding_gen = entry.binding_gen.wrapping_add(1);
        }
        note_defer_expiry_ms_locked(&mut entry.rev_defer_deadlines, snap.next_defer_expiry_ms);
        entry.snapshot = Some(Arc::clone(&snap));
        if entry.health_invalidated_epoch == h_inv_epoch {
            if let Some(slim) = health_slim {
                note_defer_expiry_ms_locked(&mut entry.rev_defer_deadlines, health_next_defer_expiry_ms);
                entry.health = Some(CachedHealth {
                    checked_at: Instant::now(),
                    next_defer_expiry_ms: health_next_defer_expiry_ms,
                    slim,
                    full: None,
                });
            } else if let Some(ref mut h) = entry.health {
                h.checked_at = Instant::now();
            }
        }
    } else {
        // Retain the freshly warmed event index even if a mutation raced us;
        // queue another pass to pick up the new node state.
        if idx_arc.last_seq >= entry.index.last_seq {
            entry.index = idx_arc;
        }
        entry.refresh_queued = true;
    }
    Ok(snap)
}

struct BuiltHealthScorecard {
    json: Value,
    next_defer_expiry_ms: Option<i64>,
}

fn build_health_scorecard_with_expiry(
    cfg_path: Option<&Path>,
    store: &Store,
    now_ms: i64,
    detail_full: bool,
) -> Result<BuiltHealthScorecard, String> {
    let cfg = load_cached_config(cfg_path);
    let reads = vec![
        StoreRead::Nodes {
            owner: None,
            tags: vec![HEALTH_SNAPSHOT_TAG.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(MAX_HEALTH_SNAPSHOT_NODES),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec![BINDING_TAG.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(FAST_NODES_CLAMP),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec!["state".into(), "flywheel".into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(MAX_SNAPSHOT_NODES),
        },
    ];
    let mut results = match store.read(StoreRead::Snapshot { reads })? {
        StoreReadResult::Snapshot(s) => s.results.into_iter(),
        other => return Err(format!("unexpected Snapshot result: {other:?}")),
    };
    let take_nodes = |r: Option<StoreReadResult>| match r {
        Some(StoreReadResult::Nodes(v)) => v,
        _ => Vec::new(),
    };
    let snap_nodes = take_nodes(results.next());
    let raw_binding_nodes = take_nodes(results.next());
    let state_nodes = take_nodes(results.next());
    let (binding_nodes, _) = if raw_binding_nodes.len() >= FAST_NODES_CLAMP {
        load_tag_nodes_bounded(store, BINDING_TAG, MAX_BG_BINDING_NODES)?
    } else {
        (raw_binding_nodes, false)
    };
    let current_promoted_rev = pick_latest_state_node(&state_nodes, PROMOTE_TRAIN_STATE_KEY)
        .and_then(|n| n.body.get("last_promoted_rev").and_then(Value::as_u64));
    let (snapshots, _) = collect_health_snapshots(snap_nodes);
    let bindings: BTreeMap<String, BindingSummary> = binding_nodes
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| {
            let s = summarize_binding(&n.id, n.updated_at, &n.body);
            (n.id, s)
        })
        .collect();
    let binding_tasks = resolve_binding_tasks(store, &bindings, None)?;
    let next_defer_expiry_ms = next_health_defer_expiry_ms(&bindings, now_ms);
    let json = assemble_health_json(
        &cfg,
        &snapshots,
        &bindings,
        &binding_tasks,
        current_promoted_rev,
        now_ms,
        detail_full,
    );
    Ok(BuiltHealthScorecard {
        json,
        next_defer_expiry_ms,
    })
}

/// Builds a bounded Project Health scorecard JSON (used on cold/invalidated
/// `/api/flywheel/health` misses and in unit tests).
pub(crate) fn build_health_scorecard_json(
    cfg_path: Option<&Path>,
    store: &Store,
    now_ms: i64,
    detail_full: bool,
) -> Result<Value, String> {
    build_health_scorecard_with_expiry(cfg_path, store, now_ms, detail_full).map(|b| b.json)
}

pub(crate) fn refresh_health_snapshot_bounded(
    cfg_path: Option<&Path>,
    store: &Store,
    store_path: &Path,
    now_ms: i64,
    detail_full: bool,
) -> Result<EncodedPayload, String> {
    let h_inv_epoch = lock_cache()
        .stores
        .get(store_path)
        .map_or(0, |e| e.health_invalidated_epoch);
    let slim_built = build_health_scorecard_with_expiry(cfg_path, store, now_ms, false)?;
    let slim = encode_json(&slim_built.json)?;
    let full = if detail_full {
        Some(encode_json(&build_health_scorecard_json(
            cfg_path, store, now_ms, true,
        )?)?)
    } else {
        None
    };
    let out = if detail_full {
        full.clone().unwrap_or_else(|| slim.clone())
    } else {
        slim.clone()
    };
    let mut g = lock_cache();
    evict_stores_if_needed(&mut g, store_path);
    let entry = g.stores.entry(store_path.to_path_buf()).or_default();
    if entry.health_invalidated_epoch == h_inv_epoch {
        let now_inst = Instant::now();
        entry.last_touched = Some(now_inst);
        note_defer_expiry_ms_locked(&mut entry.rev_defer_deadlines, slim_built.next_defer_expiry_ms);
        entry.health = Some(CachedHealth {
            checked_at: now_inst,
            next_defer_expiry_ms: slim_built.next_defer_expiry_ms,
            slim,
            full,
        });
    }
    Ok(out)
}

/// Triggers at most one background refresh for `store_path` (coalescing any
/// concurrent requests into a single queued follow-up pass).
pub(crate) fn spawn_flywheel_bg_refresh(cfg: &ServerConfig, store: &Store, store_path: &Path) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    {
        let mut g = lock_cache();
        evict_stores_if_needed(&mut g, store_path);
        let entry = g.stores.entry(store_path.to_path_buf()).or_default();
        if entry.refreshing {
            entry.refresh_queued = true;
            return;
        }
        entry.refreshing = true;
        entry.refresh_queued = false;
    }
    let cfg_c = cfg.clone();
    let store_c = store.clone();
    let path_c = store_path.to_path_buf();
    handle.spawn_blocking(move || {
        struct ClearGuard(PathBuf);
        impl Drop for ClearGuard {
            fn drop(&mut self) {
                let mut g = lock_cache();
                if let Some(e) = g.stores.get_mut(&self.0) {
                    e.refreshing = false;
                }
            }
        }
        let _guard = ClearGuard(path_c.clone());
        let bg_store = cfg_c
            .caches
            .as_ref()
            .map(|c| c.0.background_store(&cfg_c, &store_c, &path_c))
            .unwrap_or_else(|| store_c.clone());
        for _ in 0..2 {
            let res = refresh_flywheel_snapshot_sync(
                cfg_c.config_path.as_deref(),
                &bg_store,
                &path_c,
                epoch_now_ms(),
            );
            if res.is_err() {
                if let Some(ref c) = cfg_c.caches {
                    c.0.drop_background_store(&path_c);
                }
                break;
            }
            let mut g = lock_cache();
            let Some(e) = g.stores.get_mut(&path_c) else {
                break;
            };
            if !e.refresh_queued {
                break;
            }
            e.refresh_queued = false;
        }
    });
}

/// Seeds the bounded snapshot immediately at startup, then runs the full
/// background event-history backfill on a singleflight background worker.
pub(crate) fn warm_flywheel_index(cfg: &ServerConfig, store: &Store, store_path: &Path) {
    let _ = seed_dashboard_snapshot_bounded(
        cfg.config_path.as_deref(),
        store,
        store_path,
        epoch_now_ms(),
    );
    spawn_flywheel_bg_refresh(cfg, store, store_path);
}

#[cfg(test)]
pub(crate) fn test_cache_stats(store_path: &Path) -> (usize, usize, u64) {
    let g = lock_cache();
    g.stores
        .get(store_path)
        .map_or((0, 0, 0), |e| (e.event_pages_read, e.full_node_reloads, e.next_gen))
}

#[cfg(test)]
pub(crate) fn test_mark_stale(store_path: &Path) {
    let mut g = lock_cache();
    if let Some(e) = g.stores.get_mut(store_path) {
        let past = Instant::now() - Duration::from_secs(5);
        e.checked_at = Some(past);
        if let Some(ref mut h) = e.health {
            h.checked_at = past;
        }
    }
}

#[cfg(test)]
pub(crate) fn test_remove_store(store_path: &Path) {
    let mut g = lock_cache();
    g.stores.remove(store_path);
    g.responses.retain(|k, _| k.0 != store_path);
}

#[cfg(test)]
pub(crate) struct TestStoreGuard(PathBuf);

#[cfg(test)]
impl Drop for TestStoreGuard {
    fn drop(&mut self) {
        let mut g = lock_cache();
        g.pinned_stores.remove(&self.0);
        g.stores.remove(&self.0);
        g.responses.retain(|k, _| k.0 != self.0);
    }
}

/// Pins `store_path` against eviction by parallel unit tests sharing the global
/// `FLYWHEEL_CACHE`, and removes its cached entry and responses on drop.
#[cfg(test)]
pub(crate) fn test_pin_store(store_path: &Path) -> TestStoreGuard {
    let path = store_path.to_path_buf();
    lock_cache().pinned_stores.insert(path.clone());
    TestStoreGuard(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eviction_preserves_freshly_invalidated_and_pinned_stores() {
        let mut c = FlywheelCache::default();
        let base = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        for i in 0..MAX_CACHED_STORES {
            let mut entry = StoreEntry::default();
            entry.mark_checked(base + Duration::from_millis(i as u64));
            c.stores.insert(PathBuf::from(format!("store_{i}.db")), entry);
        }

        // Pin the oldest store and invalidate the second-oldest; neither should
        // be evicted ahead of the genuinely oldest idle unpinned store (`store_2.db`).
        let pinned = PathBuf::from("store_0.db");
        let invalidated = PathBuf::from("store_1.db");
        let oldest_idle = PathBuf::from("store_2.db");
        c.pinned_stores.insert(pinned.clone());
        invalidate_store_in(&mut c, &invalidated);
        assert!(c.stores[&invalidated].checked_at.is_none());

        evict_stores_if_needed(&mut c, Path::new("incoming.db"));
        assert!(c.stores.contains_key(&pinned), "pinned store must survive eviction");
        assert!(
            c.stores.contains_key(&invalidated),
            "freshly invalidated store must keep its warmed index over older idle entries"
        );
        assert!(!c.stores.contains_key(&oldest_idle), "oldest idle store must be evicted");
        assert_eq!(c.stores.len(), MAX_CACHED_STORES - 1);
    }
}
