//! UI read-through cache and re-exported headless [`AgentServices`] / [`StartupDiagnostic`].

pub use impromptu_services::services::{
    validate_models_config_from_path, AgentConfigState, AgentModelsState, AgentOopPluginsState,
    AgentServices, AgentServicesInitOpts, AgentToolsState, DiagnosticSeverity, StartupDiagnostic,
};

use impromptu_turn::plugin::ExecPlugins;
use impromptu_store::Store;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(crate) const CATALOG_CACHE_TTL: Duration = Duration::from_secs(30);
pub(crate) const OBSERVATORY_CACHE_TTL: Duration = Duration::from_secs(10);
pub(crate) const USAGE_SUMMARY_CACHE_TTL: Duration = Duration::from_secs(60);
pub(crate) const STATE_CACHE_TTL: Duration = Duration::from_secs(10);
pub(crate) const MAX_QUOTA_HISTORY_CACHE_ENTRIES: usize = 64;
pub(crate) const MAX_STATE_CACHE_ENTRIES: usize = 16;

pub(crate) const OBSERVATORY_TABLES: &[&str] =
    &["models", "quota_profiles", "quota_snapshots", "usage_events", "agents"];
pub(crate) const OBSERVATORY_EVENTS: &[&str] = &[
    "quota.updated",
    "usage.synced",
    "models.refresh",
    "agent.start",
    "agent.stop",
    "agent.delete",
];

pub(crate) fn rw_read<T>(lock: &StdRwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn rw_write<T>(lock: &StdRwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

/// File-level freshness stamp for a local SQLite database and its `-wal`/`-shm` sidecars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SqliteFileStamp {
    pub db_len: u64,
    pub db_mtime_ns: u128,
    pub wal_len: u64,
    pub wal_mtime_ns: u128,
    /// Hash of the 48-byte SQLite `-shm` WAL-index header (`iChange`, `mxFrame`, `nPage`,
    /// `aCksum`), or the SQLite header file-change counter (bytes `24..28`) when `-shm` is
    /// absent, so commits stay distinguishable even after a WAL reset on coarse-mtime filesystems.
    pub change_sig: u64,
}

pub(crate) type DbFileStamp = Option<SqliteFileStamp>;

pub(crate) fn file_len_mtime(path: &Path) -> Option<(u64, u128)> {
    let m = std::fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some((m.len(), t))
}

pub(crate) fn resolved_config_stamp(
    cfg_path: Option<&Path>,
) -> (Option<PathBuf>, Option<(u64, u128)>) {
    let resolved = impromptu_core::config::resolve_config_path(cfg_path);
    let stamp = resolved.as_deref().and_then(file_len_mtime);
    (resolved, stamp)
}

/// Symlink-aware filesystem metadata stamp used to invalidate cached plugin registry and manifest
/// checks immediately on edits, replacements, deletions, or symlink swaps without re-reading TOML.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PathMetaStamp {
    kind: u8,
    len: u64,
    mtime_ns: u128,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
}

impl PathMetaStamp {
    pub(crate) fn from_metadata(m: &std::fs::Metadata) -> Self {
        let ft = m.file_type();
        let kind = if ft.is_symlink() {
            2
        } else if ft.is_dir() {
            1
        } else if ft.is_file() {
            0
        } else {
            3
        };
        let mtime_ns = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        #[cfg(unix)]
        let (ino, ctime) = {
            use std::os::unix::fs::MetadataExt as _;
            (m.ino(), (m.ctime(), m.ctime_nsec()))
        };
        Self {
            kind,
            len: m.len(),
            mtime_ns,
            #[cfg(unix)]
            ino,
            #[cfg(unix)]
            ctime,
        }
    }

    pub(crate) fn is_symlink(self) -> bool {
        self.kind == 2
    }
}

pub(crate) fn path_lstat_stamp(path: &Path) -> Option<PathMetaStamp> {
    std::fs::symlink_metadata(path).ok().map(|m| PathMetaStamp::from_metadata(&m))
}

const MAX_CONFIG_HASH_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ConfigFileStamp {
    explicit: Option<(PathMetaStamp, Option<u64>)>,
    resolved_path: Option<PathBuf>,
    resolved: Option<(PathMetaStamp, Option<u64>)>,
}

fn single_config_stamp(path: &Path) -> Option<(PathMetaStamp, Option<u64>)> {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(path).ok()?;
    let stamp = PathMetaStamp::from_metadata(&meta);
    let content_hash = if meta.is_file() && meta.len() <= MAX_CONFIG_HASH_BYTES {
        std::fs::read(path).ok().map(|bytes| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut h);
            h.finish()
        })
    } else {
        None
    };
    Some((stamp, content_hash))
}

/// Stamps both the explicit `cfg_path` and `resolve_config_path(cfg_path)` (including a content
/// hash for small configs) so same-tick same-length `config.toml` rewrites always invalidate.
pub(crate) fn config_content_stamp(cfg_path: Option<&Path>) -> ConfigFileStamp {
    let explicit = cfg_path.and_then(single_config_stamp);
    let resolved_path = impromptu_core::config::resolve_config_path(cfg_path);
    let resolved = match resolved_path.as_deref() {
        Some(rp) if Some(rp) == cfg_path => explicit,
        Some(rp) => single_config_stamp(rp),
        None => None,
    };
    ConfigFileStamp { explicit, resolved_path, resolved }
}

fn sqlite_change_sig(store_path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let shm = PathBuf::from(format!("{}-shm", store_path.display()));
    let mut hdr = [0u8; 48];
    if let Ok(mut f) = std::fs::File::open(&shm) {
        if f.read_exact(&mut hdr).is_ok() {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            1u8.hash(&mut h);
            hdr.hash(&mut h);
            return h.finish();
        }
    }
    let mut db_hdr = [0u8; 28];
    if let Ok(mut f) = std::fs::File::open(store_path) {
        if f.read_exact(&mut db_hdr).is_ok() {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            2u8.hash(&mut h);
            db_hdr[24..28].hash(&mut h);
            return h.finish();
        }
    }
    0
}

pub(crate) fn db_file_stamp(store_path: &Path) -> DbFileStamp {
    let raw = store_path.to_string_lossy();
    if impromptu_store::is_remote_store_target(&raw) || impromptu_store::is_memory_target(&raw) {
        return None;
    }
    let (db_len, db_mtime_ns) = file_len_mtime(store_path)?;
    let wal = PathBuf::from(format!("{}-wal", store_path.display()));
    let (wal_len, wal_mtime_ns) = file_len_mtime(&wal).unwrap_or((0, 0));
    let change_sig = sqlite_change_sig(store_path);
    Some(SqliteFileStamp { db_len, db_mtime_ns, wal_len, wal_mtime_ns, change_sig })
}

pub(crate) fn telemetry_db_stamp(store_path: &Path) -> DbFileStamp {
    let raw = store_path.to_string_lossy();
    if impromptu_store::is_remote_store_target(&raw) || impromptu_store::is_memory_target(&raw) {
        return None;
    }
    let sib = impromptu_telemetry::telemetry_db_path_for_store(store_path);
    db_file_stamp(&sib)
}

pub(crate) struct CatalogSnapshot {
    pub config_path: Option<PathBuf>,
    pub frontend_gen: u64,
    pub cached_at: Instant,
    pub available_stores: Vec<String>,
    pub ui_version: String,
    pub ui_build_id: String,
    pub shortcuts: Value,
    pub commands: Value,
    pub feedback: Value,
    pub skills: Value,
    pub role_skills: Value,
    pub agent_skills: Value,
    pub skill_paths: Value,
    pub plugins: Value,
    pub disabled_plugins: BTreeSet<String>,
    pub exec_plugins: Arc<ExecPlugins>,
    pub ui_commands: BTreeMap<String, crate::settings::UiCommandTomlConfig>,
    pub construction_mode: Option<bool>,
    pub skills_marker: SilentCatalogMarker,
    pub diagnostics: Vec<StartupDiagnostic>,
    pub plugin_widgets: Value,
    pub plugin_layouts: Value,
    pub plugin_objects: Value,
}

impl std::fmt::Debug for CatalogSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogSnapshot")
            .field("config_path", &self.config_path)
            .field("frontend_gen", &self.frontend_gen)
            .field("ui_version", &self.ui_version)
            .field("skills_marker", &self.skills_marker)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct CatalogCacheSlot {
    snap: Arc<CatalogSnapshot>,
    head_seq: u64,
    db_stamp: DbFileStamp,
    cfg_stamp: Option<(u64, u128)>,
    manifest_paths: Vec<PathBuf>,
    manifest_stamp: u64,
    skills_marker: SilentCatalogMarker,
    prewarmed: bool,
}

use impromptu_services::plugin_bridge::PluginRecord;
use impromptu_store::VersionedRow;
use impromptu_telemetry::{
    apply_reset_epoch_burn, QuotaConstraint, QuotaProfile, QuotaProfileRecord, QuotaSnapshot,
    QuotaSnapshotRecord, MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT, QUOTA_BURN_WINDOW_MS,
};

/// Bounded rolling 1h snapshot window per `(bucket_key, constraint_id)` backing reset-epoch burn
/// and ETA hydration across `/api/quota/summary`, `/api/usage/series`, and `/api/state`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConstraintSnapshotWindow {
    pub last_ts_ms: i64,
    snapshots: Vec<QuotaSnapshot>,
}

impl ConstraintSnapshotWindow {
    pub(crate) fn ingest(&mut self, snap: QuotaSnapshot, now_ms: i64) {
        let floor = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS).max(0);
        if snap.ts_ms < floor {
            return;
        }
        self.last_ts_ms = self.last_ts_ms.max(snap.ts_ms);
        if let Some(existing) = self.snapshots.iter_mut().find(|s| s.id == snap.id) {
            *existing = snap;
        } else {
            self.snapshots.push(snap);
        }
        self.snapshots.retain(|s| s.ts_ms >= floor);
        self.snapshots.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.id.cmp(&b.id)));
        if self.snapshots.len() > MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT {
            let excess = self.snapshots.len() - MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT;
            self.snapshots.drain(0..excess);
        }
    }

    pub(crate) fn apply_to(&self, constraint: &mut QuotaConstraint, now_ms: i64) {
        let _ = apply_reset_epoch_burn(constraint, &self.snapshots, now_ms);
    }
}

pub(crate) const PLUGIN_REGISTRY_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PluginRegistryKey {
    store_path: PathBuf,
    cfg_path: Option<PathBuf>,
    plugin_roots: Vec<PathBuf>,
    builtin_roots: Vec<PathBuf>,
    embedded_key: Vec<(String, usize, usize)>,
    stack_env: Option<String>,
}

/// Cached, stamp-validated output of `seed_and_list_plugins_with_builtins` + disabled-set and
/// attachment-source resolution shared across `GET /`, `/api/mvp/plugins`, and `/plugin-assets/*`.
#[derive(Debug)]
pub(crate) struct PluginRegistrySnapshot {
    pub records: Vec<VersionedRow<PluginRecord>>,
    pub disabled: BTreeSet<String>,
    pub attachment_sources: Vec<crate::attachments::AttachmentSourceDescriptor>,
}

#[derive(Clone)]
struct PluginRegistrySlot {
    snap: Arc<PluginRegistrySnapshot>,
    cached_at: Instant,
    head_seq: u64,
    db_stamp: DbFileStamp,
    cfg_stamp: ConfigFileStamp,
    watched_paths: Vec<PathBuf>,
    manifest_stamp: u64,
}

#[derive(Debug)]
pub(crate) struct ObservatoryCacheEntry {
    pub cached_at: Instant,
    pub models: Vec<Value>,
    pub slim_models: Vec<Value>,
    pub default_model: Option<String>,
    pub quota_profiles: Vec<Value>,
    pub slim_quota_profiles: Vec<Value>,
    pub profile_rows: Vec<VersionedRow<QuotaProfile>>,
    pub switch_plan: Vec<Value>,
    pub usage_summary: Value,
    pub usage_stale: bool,
    pub slot_rollups: Vec<Value>,
    pub slim_slot_rollups: Vec<Value>,
    pub endpoint_rollups: Vec<Value>,
    pub mine_usage_summary: Value,
}

impl ObservatoryCacheEntry {
    fn state_fields_eq(&self, other: &Self) -> bool {
        self.default_model == other.default_model
            && self.usage_summary == other.usage_summary
            && self.mine_usage_summary == other.mine_usage_summary
            && self.slim_quota_profiles == other.slim_quota_profiles
            && self.quota_profiles == other.quota_profiles
            && self.switch_plan == other.switch_plan
            && self.slim_slot_rollups == other.slim_slot_rollups
            && self.endpoint_rollups == other.endpoint_rollups
            && self.slim_models == other.slim_models
            && self.models == other.models
            && self.profile_rows.len() == other.profile_rows.len()
            && self.profile_rows.iter().zip(other.profile_rows.iter()).all(|(a, b)| {
                a.record.bucket_key == b.record.bucket_key
                    && a.version == b.version
                    && a.updated_at == b.updated_at
            })
    }
}

#[derive(Clone)]
struct UsageSummarySlot {
    summary: Value,
    telemetry_stamp: DbFileStamp,
    meta_digest: u64,
    now_ms: i64,
    cached_at: Instant,
}

#[derive(Clone)]
struct ObservatorySlot {
    snap: Arc<ObservatoryCacheEntry>,
    head_seq: u64,
    db_stamp: DbFileStamp,
    telemetry_stamp: DbFileStamp,
    quota_profiles_marker: u64,
    prewarmed: bool,
}

#[derive(Clone)]
pub(crate) struct ModelsSummaryProjection {
    pub models: Vec<Value>,
    pub default_model: Option<String>,
    pub models_marker: u64,
    pub head_seq: u64,
    pub db_stamp: DbFileStamp,
    pub cfg_stamp: ConfigFileStamp,
    pub cached_at: Instant,
}

#[derive(Clone)]
pub(crate) struct AgentsSummaryProjection {
    pub agents: Vec<Value>,
    pub head_seq: u64,
    pub db_stamp: DbFileStamp,
    pub stale_after_secs: u64,
    pub cached_at: Instant,
}

#[derive(Default)]
pub(crate) struct ObservatoryStoreCache {
    snapshot: Option<ObservatorySlot>,
    usage_summary: Option<UsageSummarySlot>,
    models_projection: Option<ModelsSummaryProjection>,
    agents_projection: Option<AgentsSummaryProjection>,
    pub burn_by_constraint: HashMap<(String, String), ConstraintSnapshotWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct QuotaSummaryCacheKey {
    pub store_path: PathBuf,
    pub store_id: String,
    pub window: String,
    pub provider: Option<String>,
    pub surface: Option<String>,
    pub bucket_key: Option<String>,
}

#[derive(Clone)]
struct QuotaSummarySlot {
    body: axum::body::Bytes,
    gzip_body: Option<axum::body::Bytes>,
    cached_at: Instant,
    head_seq: u64,
    db_stamp: DbFileStamp,
    telemetry_stamp: DbFileStamp,
    quota_profiles_marker: u64,
    silent_marker: SilentTableMarker,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct UsageQueryCacheKey {
    pub store_path: PathBuf,
    pub store_id: String,
    pub include_series: bool,
    pub slots_only: bool,
    pub window: String,
    pub endpoint: Option<String>,
    pub bucket: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub slot: Option<String>,
    pub query: Option<String>,
    pub group_by: Option<String>,
    pub focus: Option<String>,
    pub rank_by: Option<String>,
    pub since_override: Option<i64>,
    pub until_override: Option<i64>,
}

pub(crate) type SilentTableMarker = (Option<(i64, String, u64)>, Option<(i64, String, u64)>);

pub(crate) type SilentCatalogMarker = u64;

pub(crate) const CATALOG_TABLES: &[&str] = &[
    "skills",
    "role_skills",
    "skill_paths",
    "agent_skills",
    "plugins",
    "oop_widgets",
    "oop_layouts",
];

fn sorted_raw_table_values(store: &Store, table: &str) -> Vec<Value> {
    let mut rows: Vec<Value> = store
        .raw_table_query(table, impromptu_store::TableQuery::new())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| serde_json::to_value(r).ok())
        .collect();
    rows.sort_by(|a, b| {
        let ka = a.get("id").and_then(Value::as_str).unwrap_or_default();
        let kb = b.get("id").and_then(Value::as_str).unwrap_or_default();
        ka.cmp(kb)
    });
    rows
}

fn try_query_versioned_pk_markers<R: impromptu_store::StoreRecord>(
    store: &Store,
    pk_of: fn(&R) -> &str,
) -> Result<Vec<(String, u64, i64)>, String> {
    use impromptu_store::{
        ColSpec, ColType, SqlVal, StoreRead, StoreReadResult, TableQuery, TableSpec,
    };
    // Project only `(pk, version, updated_at)` on file-backed stores so large columns such as
    // `skills.content` or `quota_profiles.meta` are never serialized over the store RPC pipe just
    // to fingerprint rows. Non-file/remote backends may cache the supplied `TableSpec`, so keep
    // the full schema there.
    let mut rows: Vec<(String, u64, i64)> = if store.path().is_some_and(Path::is_file) {
        let schema = &R::SCHEMA;
        let spec = TableSpec {
            name: schema.name.to_string(),
            primary_key: schema.primary_key.to_string(),
            columns: vec![ColSpec::new(schema.primary_key, ColType::Text)],
            indexes: Vec::new(),
            versioned: schema.versioned,
        };
        let req = StoreRead::TableQuery { table: schema.name.to_string(), query: TableQuery::new() };
        match store.try_read_table_spec(&spec, req)? {
            Some(StoreReadResult::TableRows(raw)) => raw
                .into_iter()
                .filter_map(|r| match r.columns.get(schema.primary_key) {
                    Some(SqlVal::Text(pk)) => {
                        Some((pk.clone(), r.version.unwrap_or(0), r.updated_at.unwrap_or(0)))
                    }
                    _ => None,
                })
                .collect(),
            None => Vec::new(),
            Some(_) => return Err(format!("unexpected read result for table '{}'", schema.name)),
        }
    } else {
        store
            .table_query_versioned::<R>(TableQuery::new())?
            .into_iter()
            .map(|r| (pk_of(&r.record).to_string(), r.version, r.updated_at))
            .collect()
    };
    rows.sort();
    Ok(rows)
}

fn query_versioned_pk_markers<R: impromptu_store::StoreRecord>(
    store: &Store,
    pk_of: fn(&R) -> &str,
) -> Vec<(String, u64, i64)> {
    try_query_versioned_pk_markers(store, pk_of).unwrap_or_default()
}

fn hash_pk_markers(rows: &[(String, u64, i64)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    rows.hash(&mut h);
    h.finish()
}

pub(crate) fn quota_profiles_marker_from_rows(rows: &[VersionedRow<QuotaProfile>]) -> u64 {
    let mut markers: Vec<(String, u64, i64)> =
        rows.iter().map(|r| (r.record.bucket_key.clone(), r.version, r.updated_at)).collect();
    markers.sort();
    hash_pk_markers(&markers)
}

fn try_query_quota_profiles_marker(store: &Store) -> Option<u64> {
    let target = impromptu_telemetry::telemetry_store(store).ok()?;
    let rows =
        try_query_versioned_pk_markers::<QuotaProfileRecord>(&target, |r| &r.bucket_key).ok()?;
    Some(hash_pk_markers(&rows))
}

pub(crate) fn try_query_models_marker(store: &Store) -> Option<u64> {
    let rows = try_query_versioned_pk_markers::<impromptu_models::Model>(store, |r| &r.id).ok()?;
    Some(hash_pk_markers(&rows))
}

fn payload_has_actor_or_agent_tag(payload: &Value) -> bool {
    let has_tag = |arr: Option<&Value>| {
        arr.and_then(Value::as_array)
            .is_some_and(|ts| ts.iter().any(|t| matches!(t.as_str(), Some("actor" | "agent"))))
    };
    has_tag(payload.get("tags"))
        || has_tag(payload.get("added"))
        || has_tag(payload.get("removed"))
}

fn is_quota_summary_invalidating_event(ev: &impromptu_store::StoreEvent) -> bool {
    if matches!(
        ev.kind.as_str(),
        "quota.updated"
            | "models.refresh"
            | "config.updated"
            | "settings.changed"
            | "agent.start"
            | "agent.stop"
            | "agent.delete"
            | "agent.spawn"
            | "agent.retired"
            | "agent.paged_out"
            | "agent.paged_in"
    ) {
        return true;
    }
    if ev.kind.starts_with("agent.") {
        return true;
    }
    if matches!(
        ev.kind.as_str(),
        "node.put" | "node.deleted" | "node.tags_added" | "node.tags_removed"
    ) {
        let target_is_agent = ev.target.starts_with("agent:")
            || ev
                .payload
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with("agent:"));
        if target_is_agent || payload_has_actor_or_agent_tag(&ev.payload) {
            return true;
        }
        // `node.deleted` does not carry `tags` in its payload; invalidate unless it targets a
        // non-agent entity prefix (`msg-`, `task-`, `post-`, `kn-`, `goal-`, `blob-`).
        if ev.kind == "node.deleted"
            && !ev.target.starts_with("msg-")
            && !ev.target.starts_with("task-")
            && !ev.target.starts_with("post-")
            && !ev.target.starts_with("kn-")
            && !ev.target.starts_with("goal-")
            && !ev.target.starts_with("blob-")
        {
            return true;
        }
    }
    if ev.kind.starts_with("table.") {
        return matches!(
            ev.payload.get("table").and_then(Value::as_str),
            None
            | Some("models")
            | Some("quota_profiles")
            | Some("quota_snapshots")
            | Some("agents")
        );
    }
    false
}

pub(crate) fn query_silent_catalog_marker(store: &Store) -> SilentCatalogMarker {
    use impromptu_skills::store::{AgentSkill, RoleSkill, Skill};
    let skills = query_versioned_pk_markers::<Skill>(store, |r| &r.name);
    let role_skills = query_versioned_pk_markers::<RoleSkill>(store, |r| &r.id);
    let agent_skills = query_versioned_pk_markers::<AgentSkill>(store, |r| &r.id);
    let oop_w = sorted_raw_table_values(store, "oop_widgets");
    let oop_l = sorted_raw_table_values(store, "oop_layouts");
    crate::multistore::hash_json_value(&serde_json::json!([
        skills.len(),
        skills,
        role_skills.len(),
        role_skills,
        agent_skills.len(),
        agent_skills,
        oop_w.len(),
        oop_w,
        oop_l.len(),
        oop_l,
    ]))
}

pub(crate) fn quota_snapshot_marker_from_row(r: &QuotaSnapshotRecord) -> (i64, String, u64) {
    use std::hash::{Hash, Hasher};

    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        r.constraint_id.as_str(),
        r.remaining_fraction.map(f64::to_bits),
        r.remaining_units.map(f64::to_bits),
        r.limit_units.map(f64::to_bits),
        r.local_mine.map(f64::to_bits),
        r.account_mine.map(f64::to_bits),
        r.pool_total.map(f64::to_bits),
        r.reset_at_ms,
        r.errors_429,
    )
        .hash(&mut h);
    (r.ts_ms, r.id.clone(), h.finish())
}

/// Latest-row `quota_snapshots` query with an explicit `id DESC` tie-breaker so the SQLite ORM
/// does not append `id ASC` and defeat the backward `idx_quota_snapshots_ts(ts_ms, id)` scan.
pub(crate) fn latest_quota_snapshot_query() -> impromptu_store::TableQuery {
    use impromptu_store::{OrderBy, TableQuery};
    TableQuery::new()
        .order_by(OrderBy::desc("ts_ms"))
        .order_by(OrderBy::desc("id"))
        .limit(1)
}

/// Latest-row `usage_events` query with an explicit `event_id DESC` tie-breaker so the SQLite ORM
/// does not append `event_id ASC` and defeat the backward `idx_usage_events_ts(ts_ms, event_id)`
/// scan.
pub(crate) fn latest_usage_event_query() -> impromptu_store::TableQuery {
    use impromptu_store::{OrderBy, TableQuery};
    TableQuery::new()
        .order_by(OrderBy::desc("ts_ms"))
        .order_by(OrderBy::desc("event_id"))
        .limit(1)
}

pub(crate) fn query_quota_snapshots_marker(store: &Store) -> Option<(i64, String, u64)> {
    let sample_target =
        impromptu_telemetry::telemetry_store(store).unwrap_or_else(|_| store.clone());
    sample_target
        .try_table_query::<QuotaSnapshotRecord>(latest_quota_snapshot_query())
        .ok()
        .and_then(|rows| rows.first().map(quota_snapshot_marker_from_row))
}

pub(crate) fn query_silent_usage_marker(store: &Store) -> SilentTableMarker {
    use impromptu_telemetry::UsageEventRecord;
    use std::hash::{Hash, Hasher};

    // Both `usage_events` and `quota_snapshots` set `versioned: false` and live in sibling
    // `telemetry.db` (when file-backed), so fingerprint their mutable counters to catch silent
    // in-place upserts sharing the same `(ts_ms, event_id)`.
    let usage_target = impromptu_telemetry::telemetry_store(store).unwrap_or_else(|_| store.clone());
    let latest_usage = usage_target
        .try_table_query::<UsageEventRecord>(latest_usage_event_query())
        .ok()
        .and_then(|rows| {
            rows.into_iter().next().map(|r| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (
                    (
                        r.http_attempts,
                        r.completed_turns,
                        r.input_uncached,
                        r.cache_read,
                        r.cache_write_total,
                        r.input_tool_use,
                        r.output_visible,
                        r.output_thought,
                    ),
                    (
                        r.errors_429,
                        r.errors_other,
                        r.billed_usd.map(f64::to_bits),
                        r.shadow_usd.map(f64::to_bits),
                        r.latency_ms,
                        r.ttft_ms,
                    ),
                )
                    .hash(&mut h);
                (r.ts_ms, r.event_id, h.finish())
            })
        });
    let latest_sample = query_quota_snapshots_marker(store);
    (latest_usage, latest_sample)
}

const VIRTUAL_POOL_USAGE_LOOKBACK_MS: i64 = 86_400_000;
const MAX_VIRTUAL_MODEL_CACHE_ENTRIES: usize = 32;

type VirtualModelMap = BTreeMap<String, impromptu_models::DeclarativeVirtualModel>;

#[derive(Default)]
struct CachedVirtualModels {
    models: VirtualModelMap,
    /// Configured `[models].default` / `[swarm].model` when it names a `[[models.virtual]]` pool
    /// (since `pick_default_model` only matches physical rows in the `models` table).
    virtual_default: Option<String>,
}

type VirtualModelCacheEntry = (Option<(u64, u128)>, Arc<CachedVirtualModels>);

fn load_cached_virtual_models(
    cfg: &crate::ServerConfig,
    path: &Path,
) -> Result<Arc<CachedVirtualModels>, String> {
    static CACHE: std::sync::OnceLock<StdMutex<HashMap<PathBuf, VirtualModelCacheEntry>>> =
        std::sync::OnceLock::new();
    let stamp = match std::fs::metadata(path) {
        Ok(m) => m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (m.len(), d.as_nanos())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Arc::new(CachedVirtualModels::default()));
        }
        Err(e) => return Err(format!("failed to stat {}: {e}", path.display())),
    };
    let cache = CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    if stamp.is_some() {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_stamp, entry)) = guard.get(path) {
            if *cached_stamp == stamp {
                return Ok(Arc::clone(entry));
            }
        }
    }
    let models = impromptu_models::load_declarative_virtual_models(path)?;
    let virtual_default = if models.is_empty() {
        None
    } else {
        crate::resolve_ui_preferred_default_model(cfg)?
            .filter(|d| models.contains_key(d.trim()))
    };
    let loaded = Arc::new(CachedVirtualModels { models, virtual_default });
    if stamp.is_some() {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_VIRTUAL_MODEL_CACHE_ENTRIES && !guard.contains_key(path) {
            guard.clear();
        }
        guard.insert(path.to_path_buf(), (stamp, Arc::clone(&loaded)));
    }
    Ok(loaded)
}

fn trimmed_val_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn first_agent_model_spec<'a>(agent: &'a Value, default_model: Option<&'a str>) -> Option<&'a str> {
    let meta = agent.get("meta");
    let spec = agent.get("spec");
    let tag_model = agent
        .get("tags")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().filter_map(Value::as_str).find_map(|t| t.strip_prefix("model:")))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw = [
        trimmed_val_str(meta.and_then(|m| m.get("resolved_model"))),
        trimmed_val_str(agent.get("resolved_model")),
        trimmed_val_str(meta.and_then(|m| m.get("runtime_model"))),
        trimmed_val_str(agent.get("runtime_model")),
        trimmed_val_str(meta.and_then(|m| m.get("active_model"))),
        trimmed_val_str(agent.get("active_model")),
        trimmed_val_str(agent.get("model")),
        trimmed_val_str(meta.and_then(|m| m.get("model"))),
        trimmed_val_str(spec.and_then(|s| s.get("model"))),
        tag_model,
        trimmed_val_str(meta.and_then(|m| m.get("last_model"))),
    ]
    .into_iter()
    .flatten()
    .next()?;
    if raw.eq_ignore_ascii_case("default") {
        default_model.map(str::trim).filter(|s| !s.is_empty()).or(Some(raw))
    } else {
        Some(raw)
    }
}

fn latest_store_local_agent_model(
    tel_store: &Store,
    agent_id: &str,
    since_ms: i64,
    virtual_models: &VirtualModelMap,
) -> Option<String> {
    use impromptu_store::{Filter, OrderBy, TableQuery};
    use impromptu_telemetry::UsageRollup1mRecord;
    let query = TableQuery::new()
        .filter(Filter::eq("agent_id", agent_id))
        .filter(Filter::gte("bucket_ts_ms", since_ms))
        .filter(Filter::gt("store_local_requests", 0i64))
        .order_by(OrderBy::desc("bucket_ts_ms"))
        .order_by(OrderBy::desc("row_key"))
        .limit(16);
    let rows = tel_store.try_table_query::<UsageRollup1mRecord>(query).ok()?;
    rows.into_iter()
        .filter(|r| {
            let m = r.model.trim();
            r.store_local_requests > 0 && !m.is_empty() && !virtual_models.contains_key(m)
        })
        .max_by_key(|r| (r.last_ts_ms.max(r.bucket_ts_ms), r.bucket_ts_ms, r.row_key.clone()))
        .map(|r| r.model.trim().to_string())
}

fn fallback_virtual_candidate(
    vm_id: &str,
    agent_id: &str,
    virtual_models: &VirtualModelMap,
    unavailable_models: &HashSet<&str>,
) -> Option<String> {
    let scope = impromptu_models::BranchScope::root(agent_id);
    let mut cur_id = vm_id.to_string();
    let mut visited = HashSet::new();
    for _ in 0..4 {
        if !visited.insert(cur_id.clone()) {
            break;
        }
        let vm = virtual_models.get(&cur_id)?;
        let ordered = vm.ordered_candidates_for_scope(&scope);
        let mut first_concrete: Option<String> = None;
        let mut next_virtual: Option<String> = None;
        for cand in ordered {
            let c = cand.trim();
            if c.is_empty() {
                continue;
            }
            if virtual_models.contains_key(c) {
                if next_virtual.is_none() && !visited.contains(c) {
                    next_virtual = Some(c.to_string());
                }
                continue;
            }
            if !unavailable_models.contains(c) {
                return Some(c.to_string());
            }
            if first_concrete.is_none() {
                first_concrete = Some(c.to_string());
            }
        }
        if let Some(nv) = next_virtual {
            cur_id = nv;
            continue;
        }
        return first_concrete;
    }
    None
}

/// Resolves agents configured on a declarative `[[models.virtual]]` pool to a concrete physical
/// model for quota-bucket `assigned_agents` / `active_agents` / `working_agents` attribution.
///
/// Prefers the agent's latest same-store (`store_local_requests > 0`) concrete model in
/// `usage_rollup_1m` over the trailing 24h (using `idx_usage_rollup_1m_agent_ts`), falling back to
/// `DeclarativeVirtualModel::ordered_candidates_for_scope` before the agent's first turn.
/// Returns `Cow::Borrowed` with zero queries when no `[[models.virtual]]` pool is referenced.
pub(crate) fn resolve_virtual_pool_agents<'a>(
    cfg: &crate::ServerConfig,
    store: &Store,
    agents: &'a [Value],
    models: &[Value],
    default_model: Option<&str>,
    now_ms: i64,
) -> Result<std::borrow::Cow<'a, [Value]>, String> {
    use std::borrow::Cow;
    if agents.is_empty() {
        return Ok(Cow::Borrowed(agents));
    }
    let Some(cfg_path) = cfg.config_path.as_deref() else {
        return Ok(Cow::Borrowed(agents));
    };
    let cached_vm = load_cached_virtual_models(cfg, cfg_path)?;
    let virtual_models = &cached_vm.models;
    if virtual_models.is_empty() {
        return Ok(Cow::Borrowed(agents));
    }
    let effective_default = cached_vm.virtual_default.as_deref().or(default_model);
    let mut targets: Vec<(usize, String, String)> = Vec::new();
    for (idx, agent) in agents.iter().enumerate() {
        let is_retired = agent
            .get("meta")
            .and_then(|m| m.get("retired"))
            .and_then(Value::as_bool)
            == Some(true)
            || agent
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some("retired")));
        if is_retired {
            continue;
        }
        let Some(spec) = first_agent_model_spec(agent, effective_default) else {
            continue;
        };
        if !virtual_models.contains_key(spec) {
            continue;
        }
        let clean_id = trimmed_val_str(agent.get("id"))
            .or_else(|| trimmed_val_str(agent.get("name")))
            .map(|s| s.strip_prefix("agent:").unwrap_or(s))
            .unwrap_or(impromptu_models::DEFAULT_SESSION_ID);
        targets.push((idx, clean_id.to_string(), spec.to_string()));
    }
    if targets.is_empty() {
        return Ok(Cow::Borrowed(agents));
    }
    let unavailable_models: HashSet<&str> = models
        .iter()
        .filter(|m| m.get("available").and_then(Value::as_bool) == Some(false))
        .filter_map(|m| trimmed_val_str(m.get("id")))
        .collect();
    let tel_store = impromptu_telemetry::telemetry_store(store).unwrap_or_else(|_| store.clone());
    let since_ms = now_ms.saturating_sub(VIRTUAL_POOL_USAGE_LOOKBACK_MS).max(0);
    let mut resolved_by_agent: HashMap<(String, String), Option<String>> = HashMap::new();
    let mut owned: Option<Vec<Value>> = None;
    for (idx, clean_id, vm_id) in targets {
        let key = (clean_id.clone(), vm_id.clone());
        let concrete = resolved_by_agent
            .entry(key)
            .or_insert_with(|| {
                latest_store_local_agent_model(&tel_store, &clean_id, since_ms, virtual_models)
                    .or_else(|| {
                        fallback_virtual_candidate(
                            &vm_id,
                            &clean_id,
                            virtual_models,
                            &unavailable_models,
                        )
                    })
            })
            .clone();
        let Some(concrete) = concrete else {
            continue;
        };
        let buf = owned.get_or_insert_with(|| agents.to_vec());
        if let Some(obj) = buf[idx].as_object_mut() {
            if let Some(meta_obj) = obj.get_mut("meta").and_then(Value::as_object_mut) {
                if trimmed_val_str(meta_obj.get("resolved_model"))
                    .is_some_and(|s| s.eq_ignore_ascii_case("default") || virtual_models.contains_key(s))
                {
                    meta_obj.insert("resolved_model".into(), Value::String(concrete.clone()));
                }
            }
            obj.insert("resolved_model".into(), Value::String(concrete));
        }
    }
    Ok(owned.map_or(Cow::Borrowed(agents), Cow::Owned))
}

#[derive(Clone)]
struct QuotaHistorySlot {
    body: axum::body::Bytes,
    cached_at: Instant,
    head_seq: u64,
    db_stamp: DbFileStamp,
    telemetry_stamp: DbFileStamp,
    silent_marker: SilentTableMarker,
    has_usage: bool,
    prewarmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct StateCacheKey {
    pub store_path: PathBuf,
    pub active_store_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StateCacheStamp {
    pub head_seq: u64,
    pub db_stamp: DbFileStamp,
    pub cfg_stamp: Option<(u64, u128)>,
    pub active_generation: u64,
    pub mounted_ids: Vec<String>,
    pub frontend_gen: u64,
    pub plugin_digest: u64,
    pub update_digest: u64,
    pub construction_mode: bool,
}

#[derive(Clone)]
struct StateCacheSlot {
    body: axum::body::Bytes,
    stamp: StateCacheStamp,
    telemetry_stamp: DbFileStamp,
    silent_marker: SilentTableMarker,
    silent_skills: SilentCatalogMarker,
    cached_at: Instant,
}

#[derive(Clone)]
struct TagsCacheSlot {
    snap: Arc<impromptu_store::TagsSnapshot>,
    head_seq: u64,
    db_stamp: DbFileStamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct StateInflightKey {
    pub store_path: PathBuf,
    pub active_store_id: String,
    pub active_generation: u64,
    pub construction_mode: bool,
    pub head_seq: u64,
    pub db_stamp: DbFileStamp,
    pub telemetry_stamp: DbFileStamp,
}

pub(crate) enum StateFastLookup {
    Fresh(axum::body::Bytes),
    Stale { body: axum::body::Bytes, head_seq: u64 },
    Miss,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FederatedStateCacheKey {
    pub active_store_path: PathBuf,
    pub active_store_id: String,
    pub selected_store_ids: Vec<String>,
}

#[derive(Clone)]
struct FederatedStateCacheSlot {
    body: axum::body::Bytes,
    stamp: StateCacheStamp,
    active_telemetry_stamp: DbFileStamp,
    selected_stamps: Vec<(PathBuf, DbFileStamp)>,
    cached_at: Instant,
}

type ConstructionModeSlot = (Option<PathBuf>, Option<(u64, u128)>, Option<bool>);

type StateInflightVal = Option<Result<axum::body::Bytes, String>>;

pub(crate) enum StateInflight {
    Leader(Box<StateInflightGuard>, watch::Receiver<StateInflightVal>),
    Waiter(watch::Receiver<StateInflightVal>),
}

pub(crate) struct StateInflightGuard {
    cache: Arc<UiReadCache>,
    key: StateInflightKey,
    tx: Option<watch::Sender<StateInflightVal>>,
}

impl StateInflightGuard {
    pub(crate) fn finish(mut self, res: Result<axum::body::Bytes, String>) {
        self.cache.state_inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(res));
        }
    }
}

impl Drop for StateInflightGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            self.cache.state_inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
            let _ = tx.send(Some(Err("state refresh cancelled".into())));
        }
    }
}

fn put_bounded_slot<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut HashMap<K, V>,
    cap: usize,
    key: K,
    val: V,
    cached_at: impl Fn(&V) -> Instant,
) {
    if map.len() >= cap && !map.contains_key(&key) {
        if let Some(oldest) = map.iter().min_by_key(|(_, v)| cached_at(v)).map(|(k, _)| k.clone()) {
            map.remove(&oldest);
        }
    }
    map.insert(key, val);
}

pub(crate) fn payload_sha256_hex(raw: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(raw))
}

fn revalidate_plugins_db_stamp(
    store: &Store,
    store_path: &Path,
    slot_db: &StdMutex<DbFileStamp>,
    want_uid: Option<&str>,
    want_tbl: Option<(bool, u64)>,
) -> bool {
    revalidate_plugins_db_stamp_with(store, store_path, slot_db, want_uid, want_tbl, || {
        crate::plugins::read_plugins_table_stamp(store).ok()
    })
}

fn revalidate_plugins_db_stamp_with(
    store: &Store,
    store_path: &Path,
    slot_db: &StdMutex<DbFileStamp>,
    want_uid: Option<&str>,
    want_tbl: Option<(bool, u64)>,
    read_tbl: impl FnOnce() -> Option<(bool, u64)>,
) -> bool {
    let cur_db = db_file_stamp(store_path);
    let prev_db = *slot_db.lock().unwrap_or_else(|e| e.into_inner());
    if cur_db.is_some() && cur_db == prev_db {
        return true;
    }
    let (Some(uid), Some(tbl)) = (want_uid, want_tbl) else {
        return false;
    };
    if store.sync_meta().ok().as_ref().map(|m| m.store_uid.as_str()) != Some(uid)
        || read_tbl() != Some(tbl)
    {
        return false;
    }
    if cur_db.is_some() {
        let mut g = slot_db.lock().unwrap_or_else(|e| e.into_inner());
        if *g == prev_db {
            *g = cur_db;
        }
    }
    true
}

#[derive(Clone)]
pub(crate) struct CachedProjectionHit {
    pub payload: crate::flywheel_index::EncodedPayload,
    pub store_uid: String,
    pub body_digest: String,
}

pub(crate) struct SettingsCacheSlot {
    pub payload: crate::flywheel_index::EncodedPayload,
    pub body_digest: String,
    pub cfg_stamp: crate::tasks_cache::TasksConfigStamp,
    pub user_writable: bool,
    pub watched_paths: Vec<PathBuf>,
    pub manifest_stamp: u64,
    pub env_vars: Vec<String>,
    pub env_hash: u64,
    pub store_path: PathBuf,
    pub store_uid: Option<String>,
    pub db_stamp: StdMutex<DbFileStamp>,
    pub plugins_table_stamp: Option<(bool, u64)>,
    pub runtime_gen: u64,
    pub host_hash: u64,
    pub cached_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SettingsCacheView {
    All,
    Values,
    Schema,
    Raw,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SettingsCacheKey {
    pub view: SettingsCacheView,
    pub user_path: Option<PathBuf>,
    pub bundle_path: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub active_role: Option<String>,
    pub allow_restart: bool,
    pub overrides_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PluginSetupCacheKey {
    pub store_path: PathBuf,
    pub store_id: String,
    pub config_path: Option<PathBuf>,
    pub user_path: Option<PathBuf>,
    pub bundle_path: Option<PathBuf>,
    pub secret_state_dir: PathBuf,
    pub roots_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct MvpPluginsCacheKey {
    pub store_path: PathBuf,
    pub store_id: String,
    pub base_path: String,
    pub auth_required: bool,
    pub viewer_user: String,
    pub theme_key: String,
    pub stack_env: Option<String>,
    pub overlay_root: Option<PathBuf>,
}

pub(crate) struct MvpPluginsCacheSlot {
    pub payload: crate::flywheel_index::EncodedPayload,
    pub body_digest: String,
    pub store_uid: Option<String>,
    pub frontend_gen: u64,
    pub cfg_stamp: crate::tasks_cache::TasksConfigStamp,
    pub db_stamp: StdMutex<DbFileStamp>,
    pub plugins_table_stamp: Option<(bool, u64)>,
    pub watched_paths: Vec<PathBuf>,
    pub watched_stamp: u64,
    pub cached_at: Instant,
}

pub(crate) fn hash_env_vars(vars: &[String]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for v in vars {
        v.hash(&mut h);
        std::env::var(v).ok().hash(&mut h);
    }
    h.finish()
}

pub(crate) struct SettingsMetaArgs<'a> {
    pub cfg: &'a crate::ServerConfig,
    pub user_path: Option<&'a Path>,
    pub bundle_path: Option<&'a Path>,
    pub protected_paths: &'a [PathBuf],
    pub host: &'a impromptu_services::plugin_host::PluginHost,
    pub eff: Option<&'a Path>,
    pub view: SettingsCacheView,
}

pub(crate) struct SettingsSlotArgs<'a> {
    pub cfg_stamp: crate::tasks_cache::TasksConfigStamp,
    pub user_writable: bool,
    pub watched_paths: Vec<PathBuf>,
    pub host_hash: u64,
    pub env_vars: Vec<String>,
    pub store: &'a Store,
    pub store_path: &'a Path,
    pub runtime_gen: u64,
    pub payload: crate::flywheel_index::EncodedPayload,
}

pub(crate) fn build_settings_cache_key(a: &SettingsMetaArgs<'_>) -> SettingsCacheKey {
    use std::hash::{Hash, Hasher};
    let mut kh = std::collections::hash_map::DefaultHasher::new();
    for ov in &a.cfg.env_overrides {
        (0u8, &ov.path, &ov.label, ov.value.to_string()).hash(&mut kh);
    }
    for ov in &a.cfg.cli_overrides {
        (1u8, &ov.path, &ov.label, ov.value.to_string()).hash(&mut kh);
    }
    (
        &a.cfg.plugin_roots,
        &a.cfg.builtin_plugin_roots,
        a.protected_paths,
        std::env::var(impromptu_core::stack::STACK_ENV_VAR).ok(),
    )
        .hash(&mut kh);
    SettingsCacheKey {
        view: a.view,
        user_path: a.user_path.map(Path::to_path_buf),
        bundle_path: a.bundle_path.map(Path::to_path_buf),
        config_path: a.cfg.config_path.clone(),
        active_role: a.cfg.active_role.clone(),
        allow_restart: a.cfg.allow_restart,
        overrides_hash: kh.finish(),
    }
}

pub(crate) fn collect_settings_watch_and_host(
    a: SettingsMetaArgs<'_>,
) -> (SettingsCacheKey, Vec<PathBuf>, u64) {
    let key = build_settings_cache_key(&a);
    let mut set: BTreeSet<PathBuf> = BTreeSet::new();
    let mut add_root = |r: &Path| {
        set.insert(r.to_path_buf());
        if r.join("plugin.toml").exists() {
            set.insert(r.join("plugin.toml"));
        }
        if let Ok(rd) = std::fs::read_dir(r) {
            for sub in rd.filter_map(|e| e.ok().map(|d| d.path())) {
                let pm = sub.join("plugin.toml");
                if pm.exists() || sub.is_dir() {
                    set.insert(sub);
                    set.insert(pm);
                }
            }
        }
    };
    for r in a.cfg.builtin_plugin_roots.iter().chain(a.cfg.plugin_roots.iter()) {
        add_root(r);
    }
    if let Ok(extra) = crate::load_plugin_roots(a.eff) {
        for r in &extra {
            add_root(r);
        }
    }
    for p in [a.user_path, a.bundle_path].into_iter().flatten() {
        if let Some(sd) = p.parent().map(|d| d.join("stacks")).filter(|d| d.exists()) {
            add_root(&sd);
        }
    }
    let hh = hash_plugin_host_specs(a.host);
    (key, set.into_iter().collect(), hh)
}

/// Pure in-memory fingerprint of `PluginHost` live status generation and active dynamic
/// `plugin/hello` schemas (zero Store RPCs or disk reads; on-disk/desired plugin changes are
/// covered by `TasksConfigStamp`, `watched_paths`, and `plugins_table_stamp`).
pub(crate) fn hash_plugin_host_specs(host: &impromptu_services::plugin_host::PluginHost) -> u64 {
    use std::hash::{Hash, Hasher};
    fn hash_json(v: &Value, h: &mut impl Hasher) {
        match v {
            Value::Null => 0u8.hash(h),
            Value::Bool(b) => (1u8, b).hash(h),
            Value::Number(n) => (2u8, n).hash(h),
            Value::String(s) => (3u8, s).hash(h),
            Value::Array(a) => {
                (4u8, a.len()).hash(h);
                for it in a {
                    hash_json(it, h);
                }
            }
            Value::Object(m) => {
                (5u8, m.len()).hash(h);
                for (k, val) in m {
                    k.hash(h);
                    hash_json(val, h);
                }
            }
        }
    }
    let mut hh = std::collections::hash_map::DefaultHasher::new();
    (*host.subscribe_status().borrow()).hash(&mut hh);
    for (name, schema) in host.config_schemas() {
        name.hash(&mut hh);
        hash_json(&schema, &mut hh);
    }
    hh.finish()
}

pub(crate) fn build_settings_cache_slot(a: SettingsSlotArgs<'_>) -> SettingsCacheSlot {
    let mut watched_paths = a.watched_paths;
    if let Ok(rows) = a.store.try_table_query::<PluginRecord>(impromptu_store::TableQuery::new()) {
        for r in rows {
            let raw = r.path.trim();
            if raw.is_empty() {
                continue;
            }
            let p = PathBuf::from(raw);
            if p.file_name().and_then(|n| n.to_str()) == Some("plugin.toml") {
                watched_paths.push(p);
            } else {
                watched_paths.push(p.join("plugin.toml"));
                watched_paths.push(p);
            }
        }
        watched_paths.sort();
        watched_paths.dedup();
    }
    let manifest_stamp = hash_plugin_registry_paths(&watched_paths);
    let env_hash = hash_env_vars(&a.env_vars);
    let db_stamp = db_file_stamp(a.store_path);
    let store_uid = a.store.sync_meta().ok().map(|m| m.store_uid);
    let plugins_table_stamp = crate::plugins::read_plugins_table_stamp(a.store).ok();
    let payload = crate::config::redact_encoded_json_payload(a.payload);
    let body_digest = payload_sha256_hex(&payload.raw);
    SettingsCacheSlot {
        payload,
        body_digest,
        cfg_stamp: a.cfg_stamp,
        user_writable: a.user_writable,
        watched_paths,
        manifest_stamp,
        env_vars: a.env_vars,
        env_hash,
        store_path: a.store_path.to_path_buf(),
        store_uid,
        db_stamp: StdMutex::new(db_stamp),
        plugins_table_stamp,
        runtime_gen: a.runtime_gen,
        host_hash: a.host_hash,
        cached_at: Instant::now(),
    }
}

pub(crate) fn settings_private_etag_response(
    cfg: &crate::ServerConfig,
    method: &axum::http::Method,
    headers: &axum::http::HeaderMap,
    auth: Option<&crate::auth::AuthContext>,
    prefix: &str,
    store_id: &str,
    hit: CachedProjectionHit,
) -> axum::response::Response {
    let viewer = crate::server::compute_viewer_etag_scope(cfg, headers, auth);
    let etag = crate::server::weak_content_etag(
        prefix,
        &viewer,
        &[store_id, &hit.store_uid],
        hit.body_digest.as_bytes(),
    );
    let payload = crate::config::redact_encoded_json_payload(hit.payload);
    crate::server::build_private_weak_etag_response(
        method,
        headers,
        etag,
        payload.raw,
        payload.gzip,
    )
}

const SETTINGS_SCHEMA_STRIP_KEYS: &[&str] = &[
    "effectiveValue",
    "userValue",
    "secretState",
    "source",
    "sourceLabel",
    "lockReason",
    "locked",
    "modified",
    "pendingRestart",
];

fn ordered_settings_fields(
    snap: &impromptu_services::settings::SettingsSnapshot,
) -> Vec<&impromptu_services::settings::SettingFieldView> {
    snap.sections
        .iter()
        .flat_map(|s| s.enabled_field.iter().chain(s.fields.iter()))
        .collect()
}

struct Fnv1aWriter(u64);

impl std::io::Write for Fnv1aWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for &b in buf {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn compute_settings_schema_hash(
    stripped_sections: &serde_json::Value,
) -> Result<String, serde_json::Error> {
    let mut w = Fnv1aWriter(0xcbf2_9ce4_8422_2325);
    serde_json::to_writer(&mut w, stripped_sections)?;
    Ok(format!("{:016x}", w.0))
}

fn strip_settings_schema_field(v: &mut serde_json::Value) {
    let Some(obj) = v.as_object_mut() else { return };
    let is_secret = obj.contains_key("secretState");
    for k in SETTINGS_SCHEMA_STRIP_KEYS {
        obj.remove(*k);
    }
    if is_secret {
        obj.insert("secret".into(), serde_json::Value::Bool(true));
    }
}

fn strip_settings_schema_sections(
    snap: &impromptu_services::settings::SettingsSnapshot,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut sections = serde_json::to_value(&snap.sections)?;
    if let Some(arr) = sections.as_array_mut() {
        for sec in arr.iter_mut().filter_map(serde_json::Value::as_object_mut) {
            if let Some(ef) = sec.get_mut("enabledField") {
                strip_settings_schema_field(ef);
            }
            if let Some(fs) = sec.get_mut("fields").and_then(serde_json::Value::as_array_mut) {
                fs.iter_mut().for_each(strip_settings_schema_field);
            }
        }
    }
    Ok(sections)
}

/// Projects `GET /api/settings?view=schema` (static catalog + defaults, zero live values/secrets)
/// so its ETag stays `304` across user value edits.
pub(crate) fn project_settings_schema(
    snap: &impromptu_services::settings::SettingsSnapshot,
) -> Result<serde_json::Value, serde_json::Error> {
    let sections = strip_settings_schema_sections(snap)?;
    let schema_hash = compute_settings_schema_hash(&sections)?;
    Ok(serde_json::json!({
        "view": "schema",
        "schemaHash": schema_hash,
        "sections": sections,
    }))
}

fn overlay_modified_setting_children(
    f: &impromptu_services::settings::SettingFieldView,
    fields: &[&impromptu_services::settings::SettingFieldView],
) -> Option<serde_json::Value> {
    if !matches!(f.effective_value, Some(serde_json::Value::Object(_))) {
        return None;
    }
    let pref = format!("{}.", f.path);
    let mut kids: Vec<_> = fields.iter().copied().filter(|c| c.path.starts_with(&pref)).collect();
    if kids.is_empty() {
        return None;
    }
    kids.sort_by_key(|c| c.path.len());
    let mut base = serde_json::Map::new();
    for c in kids {
        if !c.modified {
            continue;
        }
        let Some(ref val) = c.effective_value else { continue };
        let segs: Vec<String> = c.path[pref.len()..].split('.').map(str::to_string).collect();
        impromptu_services::settings::insert_segments(&mut base, &segs, val.clone());
    }
    Some(serde_json::Value::Object(base))
}

/// Projects `GET /api/settings?view=values`: compact 2-level prefix-grouped non-default values,
/// sparse provenance/lock/configured-secret metadata, and `schemaHash`-keyed `userDefaults`
/// ordinals so merging with `?view=schema` reproduces the full `SettingsSnapshot` losslessly.
pub(crate) fn project_settings_values(
    snap: &impromptu_services::settings::SettingsSnapshot,
) -> Result<serde_json::Value, serde_json::Error> {
    use impromptu_services::settings::{SecretSource, SettingSource};
    use serde_json::{json, Map, Value};
    let schema_hash = compute_settings_schema_hash(&strip_settings_schema_sections(snap)?)?;
    let fields = ordered_settings_fields(snap);
    let mut values: std::collections::BTreeMap<String, Map<String, Value>> =
        std::collections::BTreeMap::new();
    let mut meta = Map::new();
    let mut user_defaults = Vec::new();
    for (idx, f) in fields.iter().enumerate() {
        let is_sec = f.secret_state.is_some();
        let ev = f.effective_value.as_ref();
        let differs = !is_sec && ev.is_some_and(|v| v != &f.default_value);
        let ov = if !is_sec && f.modified {
            overlay_modified_setting_children(f, &fields)
        } else {
            None
        };
        let redundant = ov.as_ref().is_some_and(|o| ev == Some(o));
        let force_boot = !is_sec
            && f.source != SettingSource::Default
            && matches!(
                f.path.as_str(),
                "ui.theme" | "ui.color_scheme" | "ui.contrast" | "ui.density"
            );
        let in_vals = (differs && !redundant)
            || (ov.is_some() && !redundant && ev.is_some())
            || (force_boot && ev.is_some());
        if let (true, Some(v)) = (in_vals, ev) {
            let (pref, leaf) = f.path.rsplit_once('.').unwrap_or(("", f.path.as_str()));
            values.entry(pref.to_string()).or_default().insert(leaf.to_string(), v.clone());
        }
        let in_ud = !in_vals && f.source == SettingSource::User && f.modified;
        if in_ud {
            user_defaults.push(idx);
        }
        let exp_src = if in_vals || in_ud { SettingSource::User } else { SettingSource::Default };
        let exp_mod = in_vals || in_ud;
        let mut m = Map::new();
        if f.source != exp_src {
            m.insert("source".into(), json!(f.source));
        }
        if f.modified != exp_mod {
            m.insert("modified".into(), json!(f.modified));
        }
        if let Some(sl) = &f.source_label {
            m.insert("sourceLabel".into(), json!(sl));
        }
        if f.locked {
            m.insert("locked".into(), Value::Bool(true));
        }
        let exp_lr = f.source_label.as_deref().filter(|_| f.locked).map(|sl| format!("Set by {sl}"));
        if f.lock_reason != exp_lr {
            m.insert("lockReason".into(), json!(f.lock_reason.as_deref().unwrap_or("")));
        }
        if let Some(ss) = f.secret_state.as_ref().filter(|s| {
            s.configured || s.source_label.is_some() || s.source != SecretSource::None
        }) {
            m.insert("secretState".into(), json!(ss));
        }
        if f.pending_restart {
            m.insert("pendingRestart".into(), Value::Bool(true));
        }
        if !is_sec {
            let exp_uv = if f.source == SettingSource::User { ev } else { None };
            if f.user_value.as_ref() != exp_uv {
                m.insert("userValue".into(), f.user_value.clone().unwrap_or(Value::Null));
            }
        }
        if !m.is_empty() {
            meta.insert(f.path.clone(), Value::Object(m));
        }
    }
    let mut out = Map::new();
    out.insert("view".into(), Value::String("values".into()));
    out.insert("schemaHash".into(), Value::String(schema_hash));
    out.insert("file".into(), json!(snap.file));
    out.insert("pendingRestartKeys".into(), json!(snap.pending_restart_keys));
    out.insert("allowRestart".into(), Value::Bool(snap.allow_restart));
    out.insert("values".into(), json!(values));
    if !snap.unmodeled_sections.is_empty() {
        out.insert("unmodeledSections".into(), json!(snap.unmodeled_sections));
    }
    if !snap.warnings.is_empty() {
        out.insert("warnings".into(), json!(snap.warnings));
    }
    if !snap.inactive_shortcut_overrides.is_empty() {
        out.insert(
            "inactiveShortcutOverrides".into(),
            json!(snap.inactive_shortcut_overrides),
        );
    }
    if !meta.is_empty() {
        out.insert("meta".into(), Value::Object(meta));
    }
    if !user_defaults.is_empty() {
        out.insert("userDefaults".into(), json!(user_defaults));
    }
    Ok(Value::Object(out))
}

pub(crate) fn slim_derived_goal_json(
    obj: &mut serde_json::Map<String, Value>,
    blocker: Option<(&str, Value)>,
) {
    if let Some((bsum, bval)) = blocker {
        if obj.get("summary").and_then(Value::as_str) == Some(bsum) {
            obj.remove("summary");
        }
        obj.insert("blocker".into(), bval);
    }
    if matches!(
        obj.get("status").and_then(Value::as_str),
        Some("done" | "archived" | "shipped" | "cancelled" | "abandoned")
    ) {
        obj.remove("active_form");
    }
    prune_empty_json_fields(obj, &["id", "kind", "title", "status", "updated_at"]);
}

pub(crate) fn prune_empty_json_fields(
    obj: &mut serde_json::Map<String, Value>,
    keep: &[&str],
) {
    obj.retain(|k, v| {
        if keep.contains(&k.as_str()) {
            return true;
        }
        match v {
            Value::Null => false,
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(m) => {
                prune_empty_json_fields(m, &[]);
                !m.is_empty()
            }
            _ => true,
        }
    });
}

pub(crate) struct UiReadCache {
    catalog: StdRwLock<HashMap<PathBuf, CatalogCacheSlot>>,
    plugin_registry: StdRwLock<HashMap<PluginRegistryKey, PluginRegistrySlot>>,
    plugin_registry_flight: StdMutex<HashMap<PathBuf, Arc<StdMutex<()>>>>,
    settings_cache: StdRwLock<HashMap<SettingsCacheKey, Arc<SettingsCacheSlot>>>,
    settings_gen: std::sync::atomic::AtomicU64,
    plugin_setup_cache: StdRwLock<HashMap<PluginSetupCacheKey, Arc<SettingsCacheSlot>>>,
    plugin_setup_gen: std::sync::atomic::AtomicU64,
    plugin_setup_flight: StdMutex<HashMap<PathBuf, Arc<StdMutex<()>>>>,
    mvp_plugins_cache: StdRwLock<HashMap<MvpPluginsCacheKey, Arc<MvpPluginsCacheSlot>>>,
    mvp_plugins_gen: std::sync::atomic::AtomicU64,
    pub observatory: StdRwLock<HashMap<PathBuf, ObservatoryStoreCache>>,
    quota_history: StdRwLock<HashMap<UsageQueryCacheKey, QuotaHistorySlot>>,
    quota_summary: StdRwLock<HashMap<QuotaSummaryCacheKey, QuotaSummarySlot>>,
    state_snapshot: StdRwLock<HashMap<StateCacheKey, StateCacheSlot>>,
    federated_snapshot: StdRwLock<HashMap<FederatedStateCacheKey, FederatedStateCacheSlot>>,
    tags_snapshot: StdRwLock<HashMap<PathBuf, TagsCacheSlot>>,
    construction_mode: StdRwLock<Option<ConstructionModeSlot>>,
    bg_stores: StdMutex<HashMap<PathBuf, (PathBuf, Store)>>,
    bg_stores_closing: AtomicBool,
    pub ui_version: StdRwLock<Option<(u64, String)>>,
    frontend_gen: StdMutex<Option<watch::Receiver<u64>>>,
    observatory_refreshing: StdMutex<HashSet<PathBuf>>,
    observatory_flight: StdMutex<HashMap<PathBuf, Arc<StdMutex<()>>>>,
    usage_flight: StdMutex<HashMap<PathBuf, Arc<StdMutex<()>>>>,
    catalog_refreshing: StdMutex<HashSet<PathBuf>>,
    catalog_flight: StdMutex<HashMap<PathBuf, Arc<StdMutex<()>>>>,
    quota_history_refreshing: StdMutex<HashSet<UsageQueryCacheKey>>,
    quota_summary_refreshing: StdMutex<HashSet<QuotaSummaryCacheKey>>,
    state_inflight: StdMutex<HashMap<StateInflightKey, watch::Receiver<StateInflightVal>>>,
    pub(crate) tasks: Arc<crate::tasks_cache::TasksReadCache>,
    pub(crate) chrome_extras: Arc<crate::chrome_summary::ChromeExtrasCache>,
    pub catalog_ttl: Duration,
    pub observatory_ttl: Duration,
    pub state_ttl: Duration,
    #[cfg(test)]
    pub(crate) catalog_builds: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    pub(crate) usage_scans: std::sync::atomic::AtomicU64,
}

impl Default for UiReadCache {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) enum QuotaSummarySwrProbe {
    Hit {
        pair: (axum::body::Bytes, Option<axum::body::Bytes>),
        needs_bg: bool,
    },
    TelemetryOnlyChanged {
        head_seq: u64,
        db_stamp: DbFileStamp,
        prev_qb_marker: u64,
        prev_samples_marker: Option<(i64, String, u64)>,
        pair: (axum::body::Bytes, Option<axum::body::Bytes>),
        ttl_expired: bool,
    },
    Miss,
}

pub(crate) struct QuotaSummaryPut {
    pub key: QuotaSummaryCacheKey,
    pub head_seq: u64,
    pub db_stamp: DbFileStamp,
    pub silent_marker: SilentTableMarker,
    pub quota_profiles_marker: Option<u64>,
    pub body: axum::body::Bytes,
    pub gzip_body: Option<axum::body::Bytes>,
}

impl UiReadCache {
    pub(crate) fn new() -> Self {
        Self {
            catalog: StdRwLock::new(HashMap::new()),
            plugin_registry: StdRwLock::new(HashMap::new()),
            plugin_registry_flight: StdMutex::new(HashMap::new()),
            settings_cache: StdRwLock::new(HashMap::new()),
            settings_gen: std::sync::atomic::AtomicU64::new(0),
            plugin_setup_cache: StdRwLock::new(HashMap::new()),
            plugin_setup_gen: std::sync::atomic::AtomicU64::new(0),
            plugin_setup_flight: StdMutex::new(HashMap::new()),
            mvp_plugins_cache: StdRwLock::new(HashMap::new()),
            mvp_plugins_gen: std::sync::atomic::AtomicU64::new(0),
            observatory: StdRwLock::new(HashMap::new()),
            quota_history: StdRwLock::new(HashMap::new()),
            quota_summary: StdRwLock::new(HashMap::new()),
            state_snapshot: StdRwLock::new(HashMap::new()),
            federated_snapshot: StdRwLock::new(HashMap::new()),
            tags_snapshot: StdRwLock::new(HashMap::new()),
            construction_mode: StdRwLock::new(None),
            bg_stores: StdMutex::new(HashMap::new()),
            bg_stores_closing: AtomicBool::new(false),
            ui_version: StdRwLock::new(None),
            frontend_gen: StdMutex::new(None),
            observatory_refreshing: StdMutex::new(HashSet::new()),
            observatory_flight: StdMutex::new(HashMap::new()),
            usage_flight: StdMutex::new(HashMap::new()),
            catalog_refreshing: StdMutex::new(HashSet::new()),
            catalog_flight: StdMutex::new(HashMap::new()),
            quota_history_refreshing: StdMutex::new(HashSet::new()),
            quota_summary_refreshing: StdMutex::new(HashSet::new()),
            state_inflight: StdMutex::new(HashMap::new()),
            tasks: Arc::new(crate::tasks_cache::TasksReadCache::new()),
            chrome_extras: Arc::new(crate::chrome_summary::ChromeExtrasCache::new()),
            catalog_ttl: CATALOG_CACHE_TTL,
            observatory_ttl: OBSERVATORY_CACHE_TTL,
            state_ttl: STATE_CACHE_TTL,
            #[cfg(test)]
            catalog_builds: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            usage_scans: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub(crate) fn set_frontend_gen(&self, rx: watch::Receiver<u64>) {
        *self.frontend_gen.lock().unwrap_or_else(|e| e.into_inner()) = Some(rx);
    }

    pub(crate) fn current_frontend_gen(&self) -> u64 {
        self.frontend_gen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |rx| *rx.borrow())
    }

    pub(crate) fn invalidate_state(&self) {
        rw_write(&self.state_snapshot).clear();
        rw_write(&self.federated_snapshot).clear();
    }

    pub(crate) fn invalidate_settings(&self) {
        self.settings_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        rw_write(&self.settings_cache).clear();
        self.invalidate_plugin_setup();
    }

    pub(crate) fn invalidate_plugin_setup(&self) {
        self.plugin_setup_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        rw_write(&self.plugin_setup_cache).clear();
    }

    pub(crate) fn invalidate_mvp_plugins(&self) {
        self.mvp_plugins_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        rw_write(&self.mvp_plugins_cache).clear();
    }

    pub(crate) fn settings_epoch(&self) -> u64 {
        self.settings_gen.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn plugin_setup_epoch(&self) -> u64 {
        self.plugin_setup_gen.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn plugin_setup_flight_lock(&self, store_path: &Path) -> Arc<StdMutex<()>> {
        let mut g = self.plugin_setup_flight.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= 16 && !g.contains_key(store_path) {
            g.retain(|_, lk| Arc::strong_count(lk) > 1);
        }
        Arc::clone(g.entry(store_path.to_path_buf()).or_insert_with(|| Arc::new(StdMutex::new(()))))
    }

    pub(crate) fn mvp_plugins_epoch(&self) -> u64 {
        self.mvp_plugins_gen.load(std::sync::atomic::Ordering::Acquire)
    }

    fn validate_settings_slot(
        slot: &SettingsCacheSlot,
        cfg_stamp: &crate::tasks_cache::TasksConfigStamp,
        store: (&Store, &Path),
        user_writable: impl FnOnce() -> bool,
        gens: (u64, u64),
    ) -> Option<CachedProjectionHit> {
        let (store, store_path) = store;
        let (runtime_gen, host_hash) = gens;
        if slot.runtime_gen != runtime_gen
            || slot.host_hash != host_hash
            || slot.store_path != store_path
            || &slot.cfg_stamp != cfg_stamp
            || user_writable() != slot.user_writable
            || hash_env_vars(&slot.env_vars) != slot.env_hash
            || hash_plugin_registry_paths(&slot.watched_paths) != slot.manifest_stamp
        {
            return None;
        }
        if !revalidate_plugins_db_stamp(
            store,
            store_path,
            &slot.db_stamp,
            slot.store_uid.as_deref(),
            slot.plugins_table_stamp,
        ) {
            return None;
        }
        Some(CachedProjectionHit {
            payload: slot.payload.clone(),
            store_uid: slot.store_uid.clone().unwrap_or_default(),
            body_digest: slot.body_digest.clone(),
        })
    }

    pub(crate) fn get_settings_cached(
        &self,
        key: &SettingsCacheKey,
        cfg_stamp: &crate::tasks_cache::TasksConfigStamp,
        store: (&Store, &Path),
        user_writable: impl FnOnce() -> bool,
        gens: (u64, u64),
    ) -> Option<CachedProjectionHit> {
        const TTL: Duration = Duration::from_secs(300);
        let epoch = self.settings_epoch();
        let slot = rw_read(&self.settings_cache)
            .get(key)
            .filter(|s| s.cached_at.elapsed() < TTL)
            .cloned()?;
        let hit = Self::validate_settings_slot(&slot, cfg_stamp, store, user_writable, gens)?;
        (self.settings_epoch() == epoch).then_some(hit)
    }

    pub(crate) fn put_settings_cached(
        &self,
        epoch: u64,
        key: SettingsCacheKey,
        slot: SettingsCacheSlot,
    ) {
        let mut g = rw_write(&self.settings_cache);
        if self.settings_epoch() != epoch {
            return;
        }
        put_bounded_slot(&mut g, 16, key, Arc::new(slot), |s| s.cached_at);
    }

    pub(crate) fn get_plugin_setup_cached(
        &self,
        key: &PluginSetupCacheKey,
        cfg_stamp: &crate::tasks_cache::TasksConfigStamp,
        store: (&Store, &Path),
        gens: (u64, u64),
    ) -> Option<CachedProjectionHit> {
        const TTL: Duration = Duration::from_secs(60);
        let epoch = self.plugin_setup_epoch();
        let slot = rw_read(&self.plugin_setup_cache)
            .get(key)
            .filter(|s| s.cached_at.elapsed() < TTL)
            .cloned()?;
        let hit = Self::validate_settings_slot(&slot, cfg_stamp, store, || false, gens)?;
        (self.plugin_setup_epoch() == epoch).then_some(hit)
    }

    pub(crate) fn put_plugin_setup_cached(
        &self,
        epoch: u64,
        key: PluginSetupCacheKey,
        slot: SettingsCacheSlot,
    ) {
        let mut g = rw_write(&self.plugin_setup_cache);
        if self.plugin_setup_epoch() != epoch {
            return;
        }
        put_bounded_slot(&mut g, 16, key, Arc::new(slot), |s| s.cached_at);
    }

    pub(crate) fn get_mvp_plugins_cached(
        &self,
        key: &MvpPluginsCacheKey,
        store: &Store,
        cfg_stamp: &crate::tasks_cache::TasksConfigStamp,
    ) -> Option<CachedProjectionHit> {
        const TTL: Duration = Duration::from_secs(30);
        let epoch = self.mvp_plugins_epoch();
        let slot = rw_read(&self.mvp_plugins_cache)
            .get(key)
            .filter(|s| s.cached_at.elapsed() < TTL)
            .cloned()?;
        if self.current_frontend_gen() != slot.frontend_gen
            || &slot.cfg_stamp != cfg_stamp
            || hash_plugin_registry_paths(&slot.watched_paths) != slot.watched_stamp
        {
            return None;
        }
        if !revalidate_plugins_db_stamp_with(
            store,
            &key.store_path,
            &slot.db_stamp,
            slot.store_uid.as_deref(),
            slot.plugins_table_stamp,
            || crate::views_rpc::read_mvp_plugins_stamp(store),
        ) || self.mvp_plugins_epoch() != epoch
        {
            return None;
        }
        Some(CachedProjectionHit {
            payload: slot.payload.clone(),
            store_uid: slot.store_uid.clone().unwrap_or_default(),
            body_digest: slot.body_digest.clone(),
        })
    }

    pub(crate) fn put_mvp_plugins_cached(
        &self,
        epoch: u64,
        key: MvpPluginsCacheKey,
        slot: MvpPluginsCacheSlot,
    ) {
        let mut g = rw_write(&self.mvp_plugins_cache);
        if self.mvp_plugins_epoch() != epoch {
            return;
        }
        put_bounded_slot(&mut g, 32, key, Arc::new(slot), |s| s.cached_at);
    }

    pub(crate) fn invalidate_catalog(&self) {
        rw_write(&self.catalog).clear();
        rw_write(&self.plugin_registry).clear();
        self.invalidate_settings();
        self.invalidate_mvp_plugins();
        crate::plugins::clear_manifest_enable_cache();
        self.tasks.invalidate();
        for entry in rw_write(&self.observatory).values_mut() {
            entry.models_projection = None;
        }
        *rw_write(&self.construction_mode) = None;
        self.invalidate_state();
    }

    fn try_get_plugin_registry(
        &self,
        key: &PluginRegistryKey,
        store: &Store,
        store_path: &Path,
        cfg_path: Option<&Path>,
    ) -> Option<Arc<PluginRegistrySnapshot>> {
        let slot = rw_read(&self.plugin_registry)
            .get(key)
            .filter(|s| s.cached_at.elapsed() < PLUGIN_REGISTRY_CACHE_TTL)
            .cloned()?;
        if config_content_stamp(cfg_path) != slot.cfg_stamp {
            return None;
        }
        let cur_db_stamp = db_file_stamp(store_path);
        if cur_db_stamp.is_none() || cur_db_stamp != slot.db_stamp {
            let (cur_seq, changed) =
                store_events_touch_any(store, slot.head_seq, &["plugins"], &[]).ok()?;
            if changed || (cur_seq == slot.head_seq && cur_db_stamp != slot.db_stamp) {
                return None;
            }
            if cur_seq > slot.head_seq || cur_db_stamp != slot.db_stamp {
                if let Some(st) = rw_write(&self.plugin_registry).get_mut(key) {
                    if Arc::ptr_eq(&st.snap, &slot.snap) {
                        st.head_seq = st.head_seq.max(cur_seq);
                        st.db_stamp = cur_db_stamp;
                    }
                }
            }
        }
        if hash_plugin_registry_paths(&slot.watched_paths) != slot.manifest_stamp {
            return None;
        }
        Some(slot.snap)
    }

    /// Returns a stamp-validated, single-flight-deduplicated [`PluginRegistrySnapshot`] so shell
    /// renders and concurrent `/plugin-assets/*` requests avoid repeating full plugin discovery,
    /// TOML parsing, and Store seeding on every file while still failing closed on any config,
    /// manifest, symlink, or `plugins` table change.
    pub(crate) fn get_or_seed_plugin_registry(
        &self,
        store: &Store,
        store_path: &Path,
        cfg_path: Option<&Path>,
        plugin_roots: &[PathBuf],
        builtin_roots: &[PathBuf],
        embedded_packs: &[crate::asset_pack::EmbeddedPluginAssetPack],
    ) -> Result<Arc<PluginRegistrySnapshot>, String> {
        let key = PluginRegistryKey {
            store_path: store_path.to_path_buf(),
            cfg_path: cfg_path.map(Path::to_path_buf),
            plugin_roots: plugin_roots.to_vec(),
            builtin_roots: builtin_roots.to_vec(),
            embedded_key: embedded_packs
                .iter()
                .map(|p| (p.plugin.to_string(), p.assets.as_ptr() as usize, p.assets.len()))
                .collect(),
            stack_env: std::env::var(impromptu_core::stack::STACK_ENV_VAR).ok(),
        };
        if let Some(hit) = self.try_get_plugin_registry(&key, store, store_path, cfg_path) {
            return Ok(hit);
        }
        let flight = {
            let mut g = self.plugin_registry_flight.lock().unwrap_or_else(|e| e.into_inner());
            Arc::clone(
                g.entry(store_path.to_path_buf()).or_insert_with(|| Arc::new(StdMutex::new(()))),
            )
        };
        let _guard = flight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = self.try_get_plugin_registry(&key, store, store_path, cfg_path) {
            return Ok(hit);
        }
        let cfg_stamp = config_content_stamp(cfg_path);
        let (records, issues) = crate::plugins::seed_and_list_plugins_with_builtins_and_issues(
            store,
            cfg_path,
            plugin_roots,
            builtin_roots,
        )?;
        let mut disabled =
            crate::plugins::disabled_plugin_names_from_records(&records, cfg_path)?;
        for rec in &records {
            if !rec.record.enabled || rec.record.removed {
                disabled.insert(rec.record.name.clone());
            }
        }
        let attachment_sources =
            crate::attachments::discover_attachment_sources_from_records(
                &records,
                &disabled,
                cfg_path,
                embedded_packs,
            )?;
        let watched_paths =
            collect_plugin_registry_watch_paths(plugin_roots, builtin_roots, &records);
        let manifest_stamp = hash_plugin_registry_paths(&watched_paths);
        let db_stamp = db_file_stamp(store_path);
        let head_seq = store.head_seq().unwrap_or(0);
        let snap = Arc::new(PluginRegistrySnapshot { records, disabled, attachment_sources });
        // Only cache clean discoveries so a missing/malformed manifest listed in config is
        // immediately re-evaluated once repaired.
        if issues.is_empty() && config_content_stamp(cfg_path) == cfg_stamp {
            let mut g = rw_write(&self.plugin_registry);
            if g.len() >= 16 && !g.contains_key(&key) {
                g.clear();
            }
            g.insert(
                key,
                PluginRegistrySlot {
                    snap: Arc::clone(&snap),
                    cached_at: Instant::now(),
                    head_seq,
                    db_stamp,
                    cfg_stamp,
                    watched_paths,
                    manifest_stamp,
                },
            );
        } else {
            rw_write(&self.plugin_registry).remove(&key);
        }
        Ok(snap)
    }

    pub(crate) fn has_catalog(&self, store_path: &Path) -> bool {
        rw_read(&self.catalog).contains_key(store_path)
    }

    pub(crate) fn cached_construction_mode(&self, cfg: &crate::ServerConfig) -> bool {
        let (resolved, stamp) = resolved_config_stamp(cfg.config_path.as_deref());
        if let Some((ref p, s, val)) = *rw_read(&self.construction_mode) {
            if *p == resolved && s == stamp {
                return val.unwrap_or(cfg.construction_mode);
            }
        }
        let val = crate::settings::load_ui_settings(cfg.config_path.as_deref())
            .ok()
            .and_then(|s| s.core.construction_mode);
        *rw_write(&self.construction_mode) = Some((resolved, stamp, val));
        val.unwrap_or(cfg.construction_mode)
    }

    /// Returns a dedicated RPC connection to an already-running shared store Unix socket for
    /// heavy background refreshes (such as 24h `telemetry.db` usage scans) so they never
    /// head-of-line block foreground `store.db` reads on the primary `store-rpc-driver`.
    /// Never spawns a new subprocess; returns `fallback` when no shared socket exists.
    pub(crate) fn background_store(
        &self,
        cfg: &crate::ServerConfig,
        fallback: &Store,
        store_path: &Path,
    ) -> Store {
        if self.bg_stores_closing.load(Ordering::Acquire)
            || !store_path.is_file()
            || fallback.path().is_none()
        {
            return fallback.clone();
        }
        let cfg_sock = || cfg.store_socket.clone().filter(|p| p.exists());
        let shared_sock = || {
            let p = impromptu_store::resolve_shared_store_socket_path(store_path);
            p.exists().then_some(p)
        };
        let sock = if store_path == cfg.store_path {
            cfg_sock().or_else(shared_sock)
        } else {
            shared_sock().or_else(cfg_sock)
        };
        let Some(sock) = sock else {
            return fallback.clone();
        };
        let mut g = self.bg_stores.lock().unwrap_or_else(|e| e.into_inner());
        if self.bg_stores_closing.load(Ordering::Acquire) {
            return fallback.clone();
        }
        if let Some((cached_sock, st)) = g.get(store_path) {
            if *cached_sock == sock {
                return st.clone();
            }
        }
        let opened = impromptu_store::RpcStoreOpener::from_config_path(cfg.config_path.as_deref())
            .and_then(|opener| {
                use impromptu_store::StoreOpener as _;
                opener
                    .with_store_socket(&sock)
                    .with_isolated_driver()
                    .with_watch_filter(impromptu_store::WatchFilter {
                        exclude_prefixes: vec!["agent:".into(), "node:agent:".into()],
                        exclude_tags: vec!["heartbeat".into()],
                        ..Default::default()
                    })
                    .open(&impromptu_store::StoreTarget::Sqlite(store_path.to_path_buf()))
            });
        match opened {
            Ok(st) => {
                if self.bg_stores_closing.load(Ordering::Acquire) {
                    st.cancel_reconnect();
                    return fallback.clone();
                }
                g.insert(store_path.to_path_buf(), (sock, st.clone()));
                st
            }
            Err(_) => fallback.clone(),
        }
    }

    pub(crate) fn drop_background_store(&self, store_path: &Path) {
        if let Some((_, st)) =
            self.bg_stores.lock().unwrap_or_else(|e| e.into_inner()).remove(store_path)
        {
            st.cancel_reconnect();
        }
    }

    /// Marks background RPC stores as closing and cancels reconnect backoff on every cached
    /// dedicated connection so shutdown never blocks on a stopped Store daemon.
    pub(crate) fn cancel_background_store_reconnects(&self) {
        self.bg_stores_closing.store(true, Ordering::Release);
        let g = self.bg_stores.lock().unwrap_or_else(|e| e.into_inner());
        for (_, st) in g.values() {
            st.cancel_reconnect();
        }
    }

    pub(crate) fn invalidate_observatory(&self, store_path: Option<&Path>) {
        let mut g = rw_write(&self.observatory);
        match store_path {
            Some(p) => {
                if let Some(entry) = g.get_mut(p) {
                    entry.snapshot = None;
                    entry.models_projection = None;
                    entry.agents_projection = None;
                }
            }
            None => {
                for entry in g.values_mut() {
                    entry.snapshot = None;
                    entry.models_projection = None;
                    entry.agents_projection = None;
                }
            }
        }
        drop(g);
        let mut qh = rw_write(&self.quota_history);
        match store_path {
            Some(p) => qh.retain(|k, _| k.store_path != p),
            None => qh.clear(),
        }
        drop(qh);
        let mut qs = rw_write(&self.quota_summary);
        match store_path {
            Some(p) => qs.retain(|k, _| k.store_path != p),
            None => qs.clear(),
        }
        drop(qs);
        self.invalidate_state();
    }

    /// Invalidates cached usage/quota query responses after silent background rollup backfill
    /// commits while preserving any non-zero Observatory snapshot for SWR refresh so foreground
    /// `/api/state` never stalls on a cold 24h rebuild (still hard-invalidating zero-usage or
    /// stamp-less in-memory/remote stores).
    pub(crate) fn invalidate_usage_rollups(&self, store_path: &Path) {
        let has_tel_file = telemetry_db_stamp(store_path).is_some();
        let mut g = rw_write(&self.observatory);
        if let Some(entry) = g.get_mut(store_path) {
            if let Some(ref mut us) = entry.usage_summary {
                us.telemetry_stamp = None;
            }
            let drop_snap = !has_tel_file
                || entry.snapshot.as_ref().is_some_and(|s| {
                    s.snap.usage_summary.get("requests").and_then(Value::as_u64).unwrap_or(0) == 0
                });
            if drop_snap {
                entry.snapshot = None;
            } else if let Some(ref mut s) = entry.snapshot {
                s.telemetry_stamp = None;
            }
            entry.models_projection = None;
            entry.agents_projection = None;
        }
        drop(g);
        rw_write(&self.quota_history).retain(|k, _| k.store_path != store_path);
        rw_write(&self.quota_summary).retain(|k, _| k.store_path != store_path);
        self.invalidate_state();
    }

    pub(crate) fn observatory_flight_lock(&self, store_path: &Path) -> Arc<StdMutex<()>> {
        let mut g = self.observatory_flight.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(g.entry(store_path.to_path_buf()).or_insert_with(|| Arc::new(StdMutex::new(()))))
    }

    pub(crate) fn catalog_flight_lock(&self, store_path: &Path) -> Arc<StdMutex<()>> {
        let mut g = self.catalog_flight.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(g.entry(store_path.to_path_buf()).or_insert_with(|| Arc::new(StdMutex::new(()))))
    }

    pub(crate) fn mark_prewarmed(&self, store_path: &Path) {
        if let Some(c) = rw_write(&self.catalog).get_mut(store_path) {
            c.prewarmed = true;
        }
        if let Some(o) = rw_write(&self.observatory).get_mut(store_path).and_then(|s| s.snapshot.as_mut()) {
            o.prewarmed = true;
        }
        for (k, v) in rw_write(&self.quota_history).iter_mut() {
            if k.store_path == store_path {
                v.prewarmed = true;
            }
        }
    }

    pub(crate) fn join_or_start_state_inflight(
        self: &Arc<Self>,
        key: &StateInflightKey,
    ) -> StateInflight {
        let mut g = self.state_inflight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rx) = g.get(key) {
            return StateInflight::Waiter(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        g.insert(key.clone(), rx.clone());
        StateInflight::Leader(
            Box::new(StateInflightGuard {
                cache: Arc::clone(self),
                key: key.clone(),
                tx: Some(tx),
            }),
            rx,
        )
    }

    #[cfg(test)]
    pub(crate) fn try_get_state_bytes(
        &self,
        key: &StateCacheKey,
        stamp: &StateCacheStamp,
    ) -> Option<axum::body::Bytes> {
        let g = rw_read(&self.state_snapshot);
        let slot = g.get(key)?;
        if slot.stamp == *stamp && slot.cached_at.elapsed() < self.state_ttl {
            return Some(slot.body.clone());
        }
        None
    }

    /// Zero-RPC fast-path lookup for file-backed `/api/state` snapshots.
    /// Deliberately takes no `&Store` so unchanged `store.db` + `telemetry.db` file stamps
    /// (including the SQLite `-shm` WAL-index header) never queue behind the store RPC driver.
    pub(crate) fn try_get_state_bytes_fast(
        &self,
        key: &StateCacheKey,
        stamp: &StateCacheStamp,
        cur_tel_stamp: DbFileStamp,
    ) -> StateFastLookup {
        if stamp.db_stamp.is_none() {
            return StateFastLookup::Miss;
        }
        let g = rw_read(&self.state_snapshot);
        let Some(slot) = g.get(key) else {
            return StateFastLookup::Miss;
        };
        if slot.stamp.db_stamp != stamp.db_stamp
            || slot.telemetry_stamp != cur_tel_stamp
            || !state_stamp_static_eq(&slot.stamp, stamp)
        {
            return StateFastLookup::Miss;
        }
        if slot.cached_at.elapsed() < self.state_ttl {
            StateFastLookup::Fresh(slot.body.clone())
        } else {
            StateFastLookup::Stale { body: slot.body.clone(), head_seq: slot.stamp.head_seq }
        }
    }

    pub(crate) fn try_get_state_bytes_checked(
        &self,
        store: &Store,
        key: &StateCacheKey,
        stamp: &StateCacheStamp,
    ) -> Option<axum::body::Bytes> {
        let slot = {
            let g = rw_read(&self.state_snapshot);
            g.get(key)?.clone()
        };
        if slot.cached_at.elapsed() >= self.state_ttl
            || !state_stamp_static_eq(&slot.stamp, stamp)
            || stamp.head_seq < slot.stamp.head_seq
        {
            return None;
        }
        let cur_tel_stamp = telemetry_db_stamp(&key.store_path);
        if cur_tel_stamp != slot.telemetry_stamp {
            return None;
        }
        // When sibling `telemetry.db` exists and its file stamp matches, `usage` and
        // `quota_snapshots` cannot have changed, so skip the `telemetry.db` marker RPC.
        let silent_changed = || {
            (cur_tel_stamp.is_none() && query_silent_usage_marker(store) != slot.silent_marker)
                || query_silent_catalog_marker(store) != slot.silent_skills
        };
        if stamp.head_seq == slot.stamp.head_seq {
            if stamp.db_stamp == slot.stamp.db_stamp {
                if stamp.db_stamp.is_none() && silent_changed() {
                    return None;
                }
                return Some(slot.body);
            }
            if silent_changed() {
                return None;
            }
            if let Some(entry) = rw_write(&self.state_snapshot).get_mut(key) {
                if entry.stamp == slot.stamp {
                    entry.stamp.db_stamp = stamp.db_stamp;
                }
            }
            return Some(slot.body);
        }
        let Ok(events) = store.events_since(slot.stamp.head_seq, Some(512)) else {
            return None;
        };
        if events.is_empty()
            || events.len() >= 512
            || events.first().is_some_and(|e| e.seq > slot.stamp.head_seq + 1)
            || events.last().is_none_or(|e| e.seq < stamp.head_seq)
            || events.iter().any(|ev| !is_state_cache_ignorable_event(ev))
        {
            return None;
        }
        if (stamp.db_stamp != slot.stamp.db_stamp || stamp.db_stamp.is_none()) && silent_changed() {
            return None;
        }
        if let Some(entry) = rw_write(&self.state_snapshot).get_mut(key) {
            if entry.stamp == slot.stamp {
                entry.stamp.head_seq = stamp.head_seq;
                entry.stamp.db_stamp = stamp.db_stamp;
                entry.telemetry_stamp = cur_tel_stamp;
            }
        }
        Some(slot.body)
    }

    #[cfg(test)]
    pub(crate) fn put_state_bytes(
        &self,
        key: StateCacheKey,
        stamp: StateCacheStamp,
        body: axum::body::Bytes,
    ) {
        self.put_state_bytes_with_marker(key, stamp, (None, None), 0, body);
    }

    #[cfg(test)]
    pub(crate) fn put_state_bytes_with_marker(
        &self,
        key: StateCacheKey,
        stamp: StateCacheStamp,
        silent_marker: SilentTableMarker,
        silent_skills: SilentCatalogMarker,
        body: axum::body::Bytes,
    ) {
        let telemetry_stamp = telemetry_db_stamp(&key.store_path);
        self.put_state_bytes_with_stamps(
            key,
            stamp,
            telemetry_stamp,
            silent_marker,
            silent_skills,
            body,
        );
    }

    pub(crate) fn put_state_bytes_with_stamps(
        &self,
        key: StateCacheKey,
        stamp: StateCacheStamp,
        telemetry_stamp: DbFileStamp,
        silent_marker: SilentTableMarker,
        silent_skills: SilentCatalogMarker,
        body: axum::body::Bytes,
    ) {
        let mut g = rw_write(&self.state_snapshot);
        if let Some(existing) = g.get(&key) {
            if existing.stamp.active_generation == stamp.active_generation
                && existing.stamp.head_seq > stamp.head_seq
            {
                return;
            }
        }
        put_bounded_slot(
            &mut g,
            MAX_STATE_CACHE_ENTRIES,
            key,
            StateCacheSlot {
                body,
                stamp,
                telemetry_stamp,
                silent_marker,
                silent_skills,
                cached_at: Instant::now(),
            },
            |s| s.cached_at,
        );
    }

    pub(crate) fn try_get_federated_state_bytes(
        &self,
        key: &FederatedStateCacheKey,
        stamp: &StateCacheStamp,
        active_telemetry_stamp: DbFileStamp,
        selected_stamps: &[(PathBuf, DbFileStamp)],
    ) -> Option<axum::body::Bytes> {
        if stamp.db_stamp.is_none() || selected_stamps.iter().any(|(_, s)| s.is_none()) {
            return None;
        }
        let g = rw_read(&self.federated_snapshot);
        let slot = g.get(key)?;
        if slot.cached_at.elapsed() < self.state_ttl
            && slot.stamp.db_stamp == stamp.db_stamp
            && slot.active_telemetry_stamp == active_telemetry_stamp
            && slot.selected_stamps == selected_stamps
            && state_stamp_static_eq(&slot.stamp, stamp)
        {
            return Some(slot.body.clone());
        }
        None
    }

    pub(crate) fn put_federated_state_bytes(
        &self,
        key: FederatedStateCacheKey,
        stamp: StateCacheStamp,
        active_telemetry_stamp: DbFileStamp,
        selected_stamps: Vec<(PathBuf, DbFileStamp)>,
        body: axum::body::Bytes,
    ) {
        if stamp.db_stamp.is_none() || selected_stamps.iter().any(|(_, s)| s.is_none()) {
            return;
        }
        let mut g = rw_write(&self.federated_snapshot);
        put_bounded_slot(
            &mut g,
            MAX_STATE_CACHE_ENTRIES,
            key,
            FederatedStateCacheSlot {
                body,
                stamp,
                active_telemetry_stamp,
                selected_stamps,
                cached_at: Instant::now(),
            },
            |s| s.cached_at,
        );
    }

    pub(crate) fn try_get_usage_query_swr(
        &self,
        store: &Store,
        key: &UsageQueryCacheKey,
    ) -> (Option<axum::body::Bytes>, bool) {
        let slot = match rw_read(&self.quota_history).get(key).cloned() {
            Some(s) => s,
            None => return (None, false),
        };
        let Ok(cur_seq) = store.head_seq() else {
            return (None, false);
        };
        if cur_seq < slot.head_seq {
            return (None, false);
        }
        let cur_stamp = db_file_stamp(&key.store_path);
        let cur_tel_stamp = telemetry_db_stamp(&key.store_path);
        if cur_tel_stamp != slot.telemetry_stamp {
            return (None, false);
        }
        if cur_seq == slot.head_seq {
            if cur_stamp != slot.db_stamp {
                return (None, false);
            }
            // Remote / non-file Stores have `db_file_stamp == None`, so WAL mtime/size cannot
            // detect silent `usage` / `quota_snapshots` writes; check the O(1) marker.
            if (cur_stamp.is_none() || cur_tel_stamp.is_none())
                && query_silent_usage_marker(store) != slot.silent_marker
            {
                return (None, false);
            }
            let ttl_expired = slot.cached_at.elapsed() >= self.observatory_ttl;
            if slot.prewarmed {
                if let Some(st) = rw_write(&self.quota_history).get_mut(key) {
                    st.prewarmed = false;
                }
            }
            return (Some(slot.body), ttl_expired);
        }
        let Ok(events) = store.events_since(slot.head_seq, Some(512)) else {
            return (None, false);
        };
        if events.is_empty() || events.first().is_some_and(|e| e.seq > slot.head_seq + 1) {
            return (None, false);
        }
        for ev in &events {
            if matches!(
                ev.kind.as_str(),
                "quota.updated"
                    | "usage.synced"
                    | "models.refresh"
                    | "agent.start"
                    | "agent.stop"
                    | "agent.delete"
            ) {
                return (None, false);
            }
            if ev.kind.starts_with("table.") {
                match ev.payload.get("table").and_then(Value::as_str) {
                    None
                    | Some("models")
                    | Some("usage")
                    | Some("usage_events")
                    | Some("usage_rollup_1m")
                    | Some("usage_rollup_1h")
                    | Some("usage_rollup_1d")
                    | Some("quota_profiles")
                    | Some("quota_snapshots")
                    | Some("agents") => return (None, false),
                    _ => {}
                }
            }
        }
        // Only allow burst SWR after confirming none of the fetched 512 events hard-invalidated.
        if events.len() >= 512 && slot.has_usage {
            return (Some(slot.body), true);
        }
        if events.len() >= 512 || events.last().is_none_or(|e| e.seq < cur_seq) {
            return (None, false);
        }
        // `usage` and `quota_snapshots` write with `silent = true` (no Store event).
        // When any unrelated event advanced `head_seq`, verify the latest silent row markers
        // via two O(1) indexed LIMIT-1 queries so a piggybacked silent append never serves stale.
        if query_silent_usage_marker(store) != slot.silent_marker {
            return (None, false);
        }
        let ttl_expired = slot.cached_at.elapsed() >= self.observatory_ttl;
        if let Some(st) = rw_write(&self.quota_history).get_mut(key) {
            if st.head_seq < cur_seq {
                st.head_seq = cur_seq;
            }
            st.db_stamp = cur_stamp;
            st.telemetry_stamp = cur_tel_stamp;
            st.prewarmed = false;
        }
        (Some(slot.body), ttl_expired)
    }

    pub(crate) fn put_usage_query(
        &self,
        key: UsageQueryCacheKey,
        head_seq: u64,
        stamps: (DbFileStamp, DbFileStamp),
        silent_marker: SilentTableMarker,
        body: axum::body::Bytes,
        has_usage: bool,
    ) {
        let (db_stamp, telemetry_stamp) = stamps;
        if telemetry_db_stamp(&key.store_path) != telemetry_stamp {
            return;
        }
        let mut g = rw_write(&self.quota_history);
        if g.len() >= MAX_QUOTA_HISTORY_CACHE_ENTRIES && !g.contains_key(&key) {
            if let Some(oldest) =
                g.iter().min_by_key(|(_, v)| v.cached_at).map(|(k, _)| k.clone())
            {
                g.remove(&oldest);
            }
        }
        g.insert(
            key,
            QuotaHistorySlot {
                body,
                cached_at: Instant::now(),
                head_seq,
                db_stamp,
                telemetry_stamp,
                silent_marker,
                has_usage,
                prewarmed: false,
            },
        );
    }

    pub(crate) fn begin_usage_query_refresh(
        self: &Arc<Self>,
        key: &UsageQueryCacheKey,
    ) -> Option<UsageQueryRefreshGuard> {
        let mut guard =
            self.quota_history_refreshing.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(key.clone()).then(|| UsageQueryRefreshGuard {
            cache: Arc::clone(self),
            key: key.clone(),
        })
    }

    pub(crate) fn try_get_models_summary_projection(
        &self,
        store: &Store,
        store_path: &Path,
        cfg_path: Option<&Path>,
    ) -> Option<(Vec<Value>, Option<String>)> {
        let slot = rw_read(&self.observatory)
            .get(store_path)
            .and_then(|e| e.models_projection.as_ref())
            .filter(|p| p.cached_at.elapsed() < self.catalog_ttl)
            .cloned()?;
        if config_content_stamp(cfg_path) != slot.cfg_stamp {
            return None;
        }
        let cur_stamp = db_file_stamp(store_path);
        if cur_stamp.is_some() && cur_stamp == slot.db_stamp {
            return Some((slot.models, slot.default_model));
        }
        let (cur_seq, changed) = store_events_touch_any(
            store,
            slot.head_seq,
            &["models"],
            &["models.refresh", "config.updated", "settings.changed"],
        )
        .ok()?;
        if changed {
            return None;
        }
        if cur_seq == slot.head_seq && cur_stamp != slot.db_stamp {
            let cur_marker = try_query_models_marker(store)?;
            if cur_marker != slot.models_marker {
                return None;
            }
        }
        if let Some(p) = rw_write(&self.observatory)
            .get_mut(store_path)
            .and_then(|e| e.models_projection.as_mut())
        {
            p.head_seq = p.head_seq.max(cur_seq);
            p.db_stamp = cur_stamp;
        }
        Some((slot.models, slot.default_model))
    }

    pub(crate) fn put_models_summary_projection(
        &self,
        store: &Store,
        store_path: &Path,
        cfg_path: Option<&Path>,
        models: Vec<Value>,
        default_model: Option<String>,
    ) {
        let models_marker = try_query_models_marker(store).unwrap_or(0);
        let head_seq = store.head_seq().unwrap_or(0);
        let db_stamp = db_file_stamp(store_path);
        let cfg_stamp = config_content_stamp(cfg_path);
        rw_write(&self.observatory).entry(store_path.to_path_buf()).or_default().models_projection =
            Some(ModelsSummaryProjection {
                models,
                default_model,
                models_marker,
                head_seq,
                db_stamp,
                cfg_stamp,
                cached_at: Instant::now(),
            });
    }

    pub(crate) fn try_get_agents_summary_projection(
        &self,
        store: &Store,
        store_path: &Path,
        stale_after_secs: u64,
    ) -> Option<Vec<Value>> {
        let slot = rw_read(&self.observatory)
            .get(store_path)
            .and_then(|e| e.agents_projection.as_ref())
            .filter(|p| {
                p.stale_after_secs == stale_after_secs && p.cached_at.elapsed() < self.observatory_ttl
            })
            .cloned()?;
        let cur_stamp = db_file_stamp(store_path);
        if cur_stamp.is_some() && cur_stamp == slot.db_stamp {
            return Some(slot.agents);
        }
        let cur_seq = store.head_seq().ok()?;
        if cur_seq < slot.head_seq {
            return None;
        }
        if cur_seq == slot.head_seq {
            // `db_stamp` changed with identical `head_seq` -> fail closed.
            return None;
        }
        let events = store.events_since(slot.head_seq, Some(512)).ok()?;
        if events.is_empty()
            || events.first().is_some_and(|e| e.seq > slot.head_seq + 1)
            || events.len() >= 512
            || events.last().is_none_or(|e| e.seq < cur_seq)
        {
            return None;
        }
        for ev in &events {
            if ev.kind.starts_with("agent.")
                || matches!(
                    ev.kind.as_str(),
                    "node.put" | "node.deleted" | "node.tags_added" | "node.tags_removed"
                )
                    && (ev.target.starts_with("agent:")
                        || ev
                            .payload
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| id.starts_with("agent:"))
                        || payload_has_actor_or_agent_tag(&ev.payload)
                        || (ev.kind == "node.deleted"
                            && !ev.target.starts_with("msg-")
                            && !ev.target.starts_with("task-")
                            && !ev.target.starts_with("post-")
                            && !ev.target.starts_with("kn-")
                            && !ev.target.starts_with("goal-")
                            && !ev.target.starts_with("blob-")))
                || (ev.kind.starts_with("table.")
                    && matches!(
                        ev.payload.get("table").and_then(Value::as_str),
                        None | Some("agents")
                    ))
            {
                return None;
            }
        }
        if let Some(p) = rw_write(&self.observatory)
            .get_mut(store_path)
            .and_then(|e| e.agents_projection.as_mut())
        {
            p.head_seq = p.head_seq.max(cur_seq);
            p.db_stamp = cur_stamp;
        }
        Some(slot.agents)
    }

    pub(crate) fn put_agents_summary_projection(
        &self,
        store: &Store,
        store_path: &Path,
        stale_after_secs: u64,
        agents: Vec<Value>,
    ) {
        let head_seq = store.head_seq().unwrap_or(0);
        let db_stamp = db_file_stamp(store_path);
        rw_write(&self.observatory).entry(store_path.to_path_buf()).or_default().agents_projection =
            Some(AgentsSummaryProjection {
                agents,
                head_seq,
                db_stamp,
                stale_after_secs,
                cached_at: Instant::now(),
            });
    }

    pub(crate) fn probe_quota_summary_swr(
        &self,
        store: &Store,
        key: &QuotaSummaryCacheKey,
    ) -> QuotaSummarySwrProbe {
        let slot = match rw_read(&self.quota_summary).get(key).cloned() {
            Some(s) => s,
            None => return QuotaSummarySwrProbe::Miss,
        };
        let cur_stamp = db_file_stamp(&key.store_path);
        let cur_tel_stamp = telemetry_db_stamp(&key.store_path);
        let tel_changed = cur_tel_stamp != slot.telemetry_stamp;
        let ttl_expired = slot.cached_at.elapsed() >= self.observatory_ttl;
        if !tel_changed && cur_stamp.is_some() && cur_stamp == slot.db_stamp {
            return QuotaSummarySwrProbe::Hit {
                pair: (slot.body, slot.gzip_body),
                needs_bg: ttl_expired,
            };
        }
        if tel_changed
            && cur_stamp.is_some()
            && cur_stamp == slot.db_stamp
            && cur_tel_stamp.is_some()
        {
            return QuotaSummarySwrProbe::TelemetryOnlyChanged {
                head_seq: slot.head_seq,
                db_stamp: cur_stamp,
                prev_qb_marker: slot.quota_profiles_marker,
                prev_samples_marker: slot.silent_marker.1,
                pair: (slot.body, slot.gzip_body),
                ttl_expired,
            };
        }
        let Ok(cur_seq) = store.head_seq() else {
            return QuotaSummarySwrProbe::Miss;
        };
        if cur_seq < slot.head_seq {
            return QuotaSummarySwrProbe::Miss;
        }
        if tel_changed
            && ((cur_tel_stamp.is_none() && slot.telemetry_stamp.is_some())
                || try_query_quota_profiles_marker(store) != Some(slot.quota_profiles_marker)
                || query_quota_snapshots_marker(store) != slot.silent_marker.1)
        {
            return QuotaSummarySwrProbe::Miss;
        }
        if cur_seq > slot.head_seq {
            let Ok(events) = store.events_since(slot.head_seq, Some(512)) else {
                return QuotaSummarySwrProbe::Miss;
            };
            if events.is_empty() || events.first().is_some_and(|e| e.seq > slot.head_seq + 1) {
                return QuotaSummarySwrProbe::Miss;
            }
            if events.iter().any(is_quota_summary_invalidating_event) {
                return QuotaSummarySwrProbe::Miss;
            }
            if events.len() >= 512 || events.last().is_none_or(|e| e.seq < cur_seq) {
                return QuotaSummarySwrProbe::Miss;
            }
        } else if cur_stamp != slot.db_stamp {
            return QuotaSummarySwrProbe::Miss;
        }
        if !tel_changed && query_quota_snapshots_marker(store) != slot.silent_marker.1 {
            return QuotaSummarySwrProbe::Miss;
        }
        if let Some(st) = rw_write(&self.quota_summary).get_mut(key) {
            if st.head_seq < cur_seq {
                st.head_seq = cur_seq;
            }
            st.db_stamp = cur_stamp;
            st.telemetry_stamp = cur_tel_stamp;
        }
        QuotaSummarySwrProbe::Hit {
            pair: (slot.body, slot.gzip_body),
            needs_bg: ttl_expired,
        }
    }

    pub(crate) fn touch_quota_summary_telemetry_stamp(&self, key: &QuotaSummaryCacheKey) {
        let cur_tel_stamp = telemetry_db_stamp(&key.store_path);
        if let Some(st) = rw_write(&self.quota_summary).get_mut(key) {
            st.telemetry_stamp = cur_tel_stamp;
        }
    }

    pub(crate) fn put_quota_summary(&self, store: &Store, put: QuotaSummaryPut) {
        let telemetry_stamp = telemetry_db_stamp(&put.key.store_path);
        let quota_profiles_marker = put
            .quota_profiles_marker
            .or_else(|| try_query_quota_profiles_marker(store))
            .unwrap_or(0);
        let mut g = rw_write(&self.quota_summary);
        put_bounded_slot(
            &mut g,
            MAX_QUOTA_HISTORY_CACHE_ENTRIES,
            put.key,
            QuotaSummarySlot {
                body: put.body,
                gzip_body: put.gzip_body,
                cached_at: Instant::now(),
                head_seq: put.head_seq,
                db_stamp: put.db_stamp,
                telemetry_stamp,
                quota_profiles_marker,
                silent_marker: put.silent_marker,
            },
            |s| s.cached_at,
        );
    }

    pub(crate) fn begin_quota_summary_refresh(
        self: &Arc<Self>,
        key: &QuotaSummaryCacheKey,
    ) -> Option<QuotaSummaryRefreshGuard> {
        let mut guard =
            self.quota_summary_refreshing.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(key.clone()).then(|| QuotaSummaryRefreshGuard {
            cache: Arc::clone(self),
            key: key.clone(),
        })
    }

    pub(crate) fn try_get_observatory(
        &self,
        store: &Store,
        store_path: &Path,
    ) -> Option<Arc<ObservatoryCacheEntry>> {
        let slot = rw_read(&self.observatory)
            .get(store_path)
            .and_then(|s| s.snapshot.as_ref())
            .filter(|s| !s.snap.usage_stale && s.snap.cached_at.elapsed() < self.observatory_ttl)
            .cloned()?;
        let cur_stamp = db_file_stamp(store_path);
        let cur_tel_stamp = telemetry_db_stamp(store_path);
        if cur_tel_stamp != slot.telemetry_stamp {
            return None;
        }
        if cur_stamp.is_some() && cur_stamp == slot.db_stamp {
            if slot.prewarmed {
                if let Some(st) = rw_write(&self.observatory)
                    .get_mut(store_path)
                    .and_then(|e| e.snapshot.as_mut())
                {
                    st.prewarmed = false;
                }
            }
            return Some(slot.snap);
        }
        let (cur_seq, changed) = store_events_touch_any(
            store,
            slot.head_seq,
            OBSERVATORY_TABLES,
            OBSERVATORY_EVENTS,
        )
        .ok()?;
        if changed || (cur_seq == slot.head_seq && cur_stamp != slot.db_stamp) {
            return None;
        }
        if cur_seq > slot.head_seq
            || cur_stamp != slot.db_stamp
            || cur_tel_stamp != slot.telemetry_stamp
            || slot.prewarmed
        {
            if let Some(st) = rw_write(&self.observatory).get_mut(store_path).and_then(|e| e.snapshot.as_mut()) {
                if st.head_seq < cur_seq {
                    st.head_seq = cur_seq;
                }
                st.db_stamp = cur_stamp;
                st.telemetry_stamp = cur_tel_stamp;
                st.prewarmed = false;
            }
        }
        Some(slot.snap)
    }

    pub(crate) fn try_get_usage_summary(
        &self,
        store_path: &Path,
        telemetry_stamp: DbFileStamp,
        meta_digest: u64,
        now_ms: i64,
    ) -> Option<Value> {
        telemetry_stamp?;
        let max_drift_ms = USAGE_SUMMARY_CACHE_TTL.as_millis() as i64;
        let g = rw_read(&self.observatory);
        let slot = g.get(store_path)?.usage_summary.as_ref()?;
        if slot.telemetry_stamp == telemetry_stamp
            && slot.meta_digest == meta_digest
            && slot.cached_at.elapsed() < USAGE_SUMMARY_CACHE_TTL
            && (now_ms - slot.now_ms).abs() < max_drift_ms
        {
            return Some(slot.summary.clone());
        }
        None
    }

    pub(crate) fn has_stale_usage_summary(&self, store_path: &Path) -> bool {
        let g = rw_read(&self.observatory);
        g.get(store_path)
            .and_then(|e| e.usage_summary.as_ref())
            .is_some_and(|slot| {
                slot.summary.get("requests").and_then(Value::as_u64).unwrap_or(0) > 0
            })
    }

    /// Returns the most recently cached non-zero `usage_summary` regardless of `telemetry.db`
    /// stamp or `meta_digest` drift so foreground SWR hard-misses on `models` / `quota_profiles`
    /// can rebuild immediately without blocking on a multi-second 24h usage scan.
    pub(crate) fn try_get_stale_usage_summary(&self, store_path: &Path) -> Option<Value> {
        let g = rw_read(&self.observatory);
        let slot = g.get(store_path)?.usage_summary.as_ref()?;
        let reqs = slot.summary.get("requests").and_then(Value::as_u64).unwrap_or(0);
        (reqs > 0).then(|| slot.summary.clone())
    }

    pub(crate) fn usage_flight_lock(&self, store_path: &Path) -> Arc<StdMutex<()>> {
        let mut g = self.usage_flight.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(g.entry(store_path.to_path_buf()).or_insert_with(|| Arc::new(StdMutex::new(()))))
    }

    pub(crate) fn put_usage_summary(
        &self,
        store_path: &Path,
        telemetry_stamp: DbFileStamp,
        meta_digest: u64,
        now_ms: i64,
        summary: Value,
    ) {
        if telemetry_stamp.is_none() {
            return;
        }
        rw_write(&self.observatory).entry(store_path.to_path_buf()).or_default().usage_summary =
            Some(UsageSummarySlot {
                summary,
                telemetry_stamp,
                meta_digest,
                now_ms,
                cached_at: Instant::now(),
            });
    }

    #[cfg(test)]
    pub(crate) fn put_observatory(
        &self,
        store_path: &Path,
        head_seq: u64,
        snap: Arc<ObservatoryCacheEntry>,
    ) {
        self.put_observatory_with_stamps(
            store_path,
            head_seq,
            db_file_stamp(store_path),
            telemetry_db_stamp(store_path),
            snap,
        );
    }

    pub(crate) fn put_observatory_with_stamps(
        &self,
        store_path: &Path,
        head_seq: u64,
        db_stamp: DbFileStamp,
        telemetry_stamp: DbFileStamp,
        snap: Arc<ObservatoryCacheEntry>,
    ) {
        let quota_profiles_marker = quota_profiles_marker_from_rows(&snap.profile_rows);
        let slot = ObservatorySlot {
            snap,
            head_seq,
            db_stamp,
            telemetry_stamp,
            quota_profiles_marker,
            prewarmed: false,
        };
        let changed = {
            let mut g = rw_write(&self.observatory);
            let entry = g.entry(store_path.to_path_buf()).or_default();
            if let Some(prev) = entry.snapshot.as_ref() {
                // Never let a slower background refresh regress `head_seq`, nor let a racing
                // stale-usage fast rebuild overwrite a fresh snapshot at the same `head_seq` and
                // `quota_profiles` marker.
                if slot.head_seq < prev.head_seq
                    || (slot.snap.usage_stale
                        && !prev.snap.usage_stale
                        && slot.head_seq == prev.head_seq
                        && slot.quota_profiles_marker == prev.quota_profiles_marker
                        && slot.db_stamp == prev.db_stamp)
                {
                    return;
                }
            }
            let changed =
                entry.snapshot.as_ref().is_none_or(|prev| !prev.snap.state_fields_eq(&slot.snap));
            entry.snapshot = Some(slot);
            changed
        };
        // Clear cached `/api/state` Bytes whenever observatory fields actually changed (or on
        // first population) so background SWR refreshes become visible immediately without
        // forcing redundant `/api/state` rebuilds on identical TTL-only refreshes.
        if changed {
            self.invalidate_state();
        }
    }

    pub(crate) fn is_observatory_current(
        &self,
        store_path: &Path,
        expected: &Arc<ObservatoryCacheEntry>,
    ) -> bool {
        rw_read(&self.observatory)
            .get(store_path)
            .and_then(|s| s.snapshot.as_ref())
            .is_some_and(|slot| {
                Arc::ptr_eq(&slot.snap, expected) || slot.snap.state_fields_eq(expected)
            })
    }

    /// Re-checks `observatory` after publishing a cached `/api/state` body so a concurrent
    /// background SWR `put_observatory_with_stamps` (which writes `observatory` before calling
    /// `invalidate_state`) cannot leave stale state bytes pinned behind a newer `telemetry_stamp`.
    /// Never nests `observatory` and `state_snapshot` locks.
    pub(crate) fn evict_state_if_observatory_changed(
        &self,
        key: &StateCacheKey,
        published: &axum::body::Bytes,
        expected: &Arc<ObservatoryCacheEntry>,
    ) {
        if self.is_observatory_current(&key.store_path, expected) {
            return;
        }
        let mut g = rw_write(&self.state_snapshot);
        if g.get(key).is_some_and(|slot| std::ptr::eq(slot.body.as_ptr(), published.as_ptr())) {
            g.remove(key);
        }
    }

    pub(crate) fn evict_federated_if_observatory_changed(
        &self,
        key: &FederatedStateCacheKey,
        active_store_path: &Path,
        published: &axum::body::Bytes,
        expected: &Arc<ObservatoryCacheEntry>,
    ) {
        if self.is_observatory_current(active_store_path, expected) {
            return;
        }
        let mut g = rw_write(&self.federated_snapshot);
        if g.get(key).is_some_and(|slot| std::ptr::eq(slot.body.as_ptr(), published.as_ptr())) {
            g.remove(key);
        }
    }

    pub(crate) fn snapshot_burn_map(
        &self,
        store_path: &Path,
    ) -> HashMap<(String, String), ConstraintSnapshotWindow> {
        rw_read(&self.observatory)
            .get(store_path)
            .map(|s| s.burn_by_constraint.clone())
            .unwrap_or_default()
    }

    pub(crate) fn store_burn_map(
        &self,
        store_path: &Path,
        map: HashMap<(String, String), ConstraintSnapshotWindow>,
    ) {
        rw_write(&self.observatory).entry(store_path.to_path_buf()).or_default().burn_by_constraint =
            map;
    }

    pub(crate) fn try_get_observatory_swr_at(
        &self,
        store: &Store,
        store_path: &Path,
        cur_seq: u64,
    ) -> (Option<Arc<ObservatoryCacheEntry>>, bool) {
        let slot = match rw_read(&self.observatory)
            .get(store_path)
            .and_then(|s| s.snapshot.as_ref())
            .cloned()
        {
            Some(s) => s,
            None => return (None, false),
        };
        if cur_seq < slot.head_seq {
            return (None, false);
        }
        let cur_stamp = db_file_stamp(store_path);
        let cur_tel_stamp = telemetry_db_stamp(store_path);
        let has_zero_usage = slot
            .snap
            .usage_summary
            .get("requests")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            == 0;
        let tel_changed = cur_tel_stamp != slot.telemetry_stamp;
        // Once non-zero usage is cached, serve stale-while-revalidate for `telemetry.db`
        // `usage`/`quota_snapshots` ticks (matching the `table.usage` / `table.quota_snapshots` rule
        // below) so a single live usage write never stalls `/api/state` on a multi-second 24h
        // scan. Because `quota_profiles` also lives in sibling `telemetry.db` (and may be written
        // with `silent = true`), fingerprint its projected `(bucket_key, version, updated_at)`
        // rows on `tel_changed` so any `quota_profiles` write or delete still hard-invalidates
        // synchronously (failing closed on read errors or a removed `telemetry.db`).
        if tel_changed
            && (has_zero_usage
                || (cur_tel_stamp.is_none() && slot.telemetry_stamp.is_some())
                || try_query_quota_profiles_marker(store) != Some(slot.quota_profiles_marker))
        {
            return (None, false);
        }
        if cur_seq == slot.head_seq {
            if cur_stamp != slot.db_stamp {
                return (None, false);
            }
            let needs_bg = slot.snap.usage_stale
                || tel_changed
                || slot.snap.cached_at.elapsed() >= self.observatory_ttl;
            if slot.prewarmed && !tel_changed && !slot.snap.usage_stale {
                if let Some(st) =
                    rw_write(&self.observatory).get_mut(store_path).and_then(|e| e.snapshot.as_mut())
                {
                    st.prewarmed = false;
                }
            }
            return (Some(slot.snap), needs_bg);
        }
        let Ok(events) = store.events_since(slot.head_seq, Some(512)) else {
            return (None, false);
        };
        if events.is_empty() || events.first().is_some_and(|e| e.seq > slot.head_seq + 1) {
            return (None, false);
        }
        let mut soft_changed = slot.snap.usage_stale
            || tel_changed
            || slot.snap.cached_at.elapsed() >= self.observatory_ttl;
        for ev in &events {
            if matches!(ev.kind.as_str(), "quota.updated" | "usage.synced" | "models.refresh") {
                return (None, false);
            }
            if matches!(ev.kind.as_str(), "agent.start" | "agent.stop" | "agent.delete") {
                soft_changed = true;
            }
            if ev.kind.starts_with("table.") {
                match ev.payload.get("table").and_then(Value::as_str) {
                    None | Some("models") | Some("quota_profiles") => return (None, false),
                    Some("usage") | Some("usage_events") | Some("quota_snapshots")
                        if has_zero_usage =>
                    {
                        return (None, false);
                    }
                    Some("quota_snapshots") | Some("usage") | Some("usage_events") | Some("agents") => {
                        soft_changed = true;
                    }
                    _ => {}
                }
            }
        }
        // Only serve burst SWR after verifying none of the fetched 512 events hard-invalidated.
        if events.len() >= 512 && !has_zero_usage {
            return (Some(slot.snap), true);
        }
        if events.len() >= 512 || events.last().is_none_or(|e| e.seq < cur_seq) {
            return (None, false);
        }
        if !soft_changed {
            if let Some(st) =
                rw_write(&self.observatory).get_mut(store_path).and_then(|e| e.snapshot.as_mut())
            {
                if st.head_seq < cur_seq {
                    st.head_seq = cur_seq;
                }
                st.db_stamp = cur_stamp;
                st.telemetry_stamp = cur_tel_stamp;
                st.prewarmed = false;
            }
        }
        (Some(slot.snap), soft_changed)
    }

    /// Returns `true` when an explicit `usage.synced` event landed after the cached observatory
    /// snapshot (so callers honoring synchronous post-sync visibility do not reuse stale usage).
    pub(crate) fn observatory_saw_usage_synced(
        &self,
        store: &Store,
        store_path: &Path,
        cur_seq: u64,
    ) -> bool {
        let Some(prev_seq) = rw_read(&self.observatory)
            .get(store_path)
            .and_then(|s| s.snapshot.as_ref())
            .map(|s| s.head_seq)
        else {
            return false;
        };
        if cur_seq <= prev_seq {
            return false;
        }
        let Ok(events) = store.events_since(prev_seq, Some(512)) else {
            return false;
        };
        events.iter().any(|ev| ev.kind == "usage.synced")
    }

    pub(crate) fn observatory_stamp_differs(
        &self,
        store_path: &Path,
        cur_stamp: DbFileStamp,
    ) -> bool {
        rw_read(&self.observatory)
            .get(store_path)
            .and_then(|s| s.snapshot.as_ref())
            .is_some_and(|slot| slot.db_stamp != cur_stamp)
    }

    pub(crate) fn observatory_needs_proactive_refresh(
        &self,
        store: &Store,
        store_path: &Path,
    ) -> bool {
        let Some(prev_seq) = rw_read(&self.observatory)
            .get(store_path)
            .and_then(|s| s.snapshot.as_ref())
            .map(|s| s.head_seq)
        else {
            return false;
        };
        let Ok(cur_seq) = store.head_seq() else {
            return false;
        };
        if cur_seq <= prev_seq {
            return false;
        }
        store_events_touch_any_at(
            store,
            cur_seq,
            prev_seq,
            &["models", "quota_profiles"],
            &["usage.synced", "quota.updated", "models.refresh"],
        )
        .unwrap_or(false)
    }

    pub(crate) fn begin_observatory_refresh(self: &Arc<Self>, store_path: &Path) -> Option<RefreshGuard> {
        let mut guard = self.observatory_refreshing.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(store_path.to_path_buf()).then(|| RefreshGuard {
            cache: Arc::clone(self),
            store_path: store_path.to_path_buf(),
            is_catalog: false,
        })
    }

    pub(crate) fn begin_catalog_refresh(self: &Arc<Self>, store_path: &Path) -> Option<RefreshGuard> {
        let mut guard = self.catalog_refreshing.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(store_path.to_path_buf()).then(|| RefreshGuard {
            cache: Arc::clone(self),
            store_path: store_path.to_path_buf(),
            is_catalog: true,
        })
    }
}

pub(crate) struct RefreshGuard {
    cache: Arc<UiReadCache>,
    store_path: PathBuf,
    is_catalog: bool,
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        let set = if self.is_catalog {
            &self.cache.catalog_refreshing
        } else {
            &self.cache.observatory_refreshing
        };
        set.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.store_path);
    }
}

pub(crate) struct UsageQueryRefreshGuard {
    cache: Arc<UiReadCache>,
    key: UsageQueryCacheKey,
}

impl Drop for UsageQueryRefreshGuard {
    fn drop(&mut self) {
        self.cache
            .quota_history_refreshing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

pub(crate) struct QuotaSummaryRefreshGuard {
    cache: Arc<UiReadCache>,
    key: QuotaSummaryCacheKey,
}

impl Drop for QuotaSummaryRefreshGuard {
    fn drop(&mut self) {
        self.cache
            .quota_summary_refreshing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

#[derive(Clone)]
pub(crate) struct UiCachesHook(pub Arc<UiReadCache>);

impl std::fmt::Debug for UiCachesHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UiCachesHook(..)")
    }
}

impl PartialEq for UiCachesHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for UiCachesHook {}

fn state_stamp_static_eq(a: &StateCacheStamp, b: &StateCacheStamp) -> bool {
    a.active_generation == b.active_generation
        && a.cfg_stamp == b.cfg_stamp
        && a.mounted_ids == b.mounted_ids
        && a.frontend_gen == b.frontend_gen
        && a.plugin_digest == b.plugin_digest
        && a.update_digest == b.update_digest
        && a.construction_mode == b.construction_mode
}

fn is_state_cache_ignorable_event(ev: &impromptu_store::StoreEvent) -> bool {
    ev.kind == "plugin.status"
}

pub(crate) fn store_events_touch_any(
    store: &Store,
    cached_seq: u64,
    tables: &[&str],
    event_kinds: &[&str],
) -> Result<(u64, bool), String> {
    let cur_seq = store.head_seq()?;
    let changed = store_events_touch_any_at(store, cur_seq, cached_seq, tables, event_kinds)?;
    Ok((cur_seq, changed))
}

pub(crate) fn store_events_touch_any_at(
    store: &Store,
    cur_seq: u64,
    cached_seq: u64,
    tables: &[&str],
    event_kinds: &[&str],
) -> Result<bool, String> {
    if cur_seq == cached_seq {
        return Ok(false);
    }
    if cur_seq < cached_seq {
        return Ok(true);
    }
    let mut since = cached_seq;
    for _ in 0..4 {
        let events = store.events_since(since, Some(512))?;
        if events.is_empty() || events.first().is_some_and(|e| e.seq > since + 1) {
            return Ok(true);
        }
        let last_seq = events.last().map(|e| e.seq).unwrap_or(since);
        for ev in &events {
            if event_kinds.contains(&ev.kind.as_str()) {
                return Ok(true);
            }
            if ev.kind.starts_with("table.") {
                let tbl = ev.payload.get("table").and_then(Value::as_str);
                if tbl.is_none_or(|t| tables.contains(&t)) {
                    return Ok(true);
                }
            }
        }
        if last_seq >= cur_seq || events.len() < 512 {
            return Ok(false);
        }
        since = last_seq;
    }
    Ok(true)
}

fn collect_manifest_paths_for_records(
    cfg: &crate::ServerConfig,
    rows: &[impromptu_store::VersionedRow<impromptu_services::plugin_bridge::PluginRecord>],
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for r in rows {
        if !r.removed && !r.path.trim().is_empty() {
            let p = PathBuf::from(&r.path);
            paths.push(if p.is_dir() { p.join("plugin.toml") } else { p });
        }
    }
    for root in &cfg.plugin_roots {
        if root.exists() {
            paths.push(root.clone());
        }
        let direct = root.join("plugin.toml");
        if direct.is_file() {
            paths.push(direct);
        } else if let Ok(rd) = std::fs::read_dir(root) {
            for ent in rd.flatten() {
                let sub = ent.path().join("plugin.toml");
                if sub.is_file() {
                    paths.push(sub);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn collect_plugin_registry_watch_paths(
    plugin_roots: &[PathBuf],
    builtin_roots: &[PathBuf],
    rows: &[VersionedRow<PluginRecord>],
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for r in rows {
        let raw = r.path.trim();
        if !raw.is_empty() {
            let p = PathBuf::from(raw);
            if p.file_name().and_then(|n| n.to_str()) == Some("plugin.toml") {
                if let Some(parent) = p.parent() {
                    paths.push(parent.to_path_buf());
                }
                paths.push(p);
            } else {
                paths.push(p.join("plugin.toml"));
                paths.push(p);
            }
        }
    }
    for root in plugin_roots.iter().chain(builtin_roots.iter()) {
        paths.push(root.clone());
        paths.push(root.join("plugin.toml"));
        if let Ok(rd) = std::fs::read_dir(root) {
            for ent in rd.flatten() {
                let sub = ent.path();
                paths.push(sub.join("plugin.toml"));
                paths.push(sub);
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

pub(crate) fn hash_plugin_registry_paths(paths: &[PathBuf]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in paths {
        p.hash(&mut h);
        let ls = path_lstat_stamp(p);
        ls.hash(&mut h);
        if ls.is_some_and(PathMetaStamp::is_symlink) {
            std::fs::metadata(p).ok().map(|m| PathMetaStamp::from_metadata(&m)).hash(&mut h);
        }
    }
    h.finish()
}

fn hash_manifest_paths(paths: &[PathBuf]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in paths {
        p.hash(&mut h);
        file_len_mtime(p).hash(&mut h);
    }
    h.finish()
}

fn build_catalog_snapshot(
    cfg: &crate::ServerConfig,
    store: &Store,
    store_path: &Path,
    frontend_gen: u64,
) -> Result<CatalogCacheSlot, String> {
    AgentServices::ensure_store_tables(store)?;
    let _ = impromptu_skills::seed_skill_paths_from_config(
        store,
        &impromptu_store::human_caller(),
        cfg.config_path.as_deref(),
    );
    let (records, plugin_issues) = match crate::plugins::seed_and_list_plugins_with_builtins_and_issues(
        store,
        cfg.config_path.as_deref(),
        &cfg.plugin_roots,
        &cfg.builtin_plugin_roots,
    ) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("[ui] seed_and_list_plugins_with_builtins (build_catalog_snapshot): {e}");
            (impromptu_services::plugin_bridge::list_plugins(store).unwrap_or_default(), Vec::new())
        }
    };
    let live_diags = AgentServices::collect_config_and_plugin_diagnostics(
        cfg.config_path.as_deref(),
        plugin_issues,
    );
    let diagnostics = crate::config::redact_diagnostics(AgentServices::merge_diagnostics(
        &cfg.diagnostics,
        live_diags,
    ));
    let exec_plugins = crate::plugins::build_exec_plugins_from_records(&records, cfg.config_path.as_deref())?;
    if let Err(e) = crate::plugins::sync_plugin_skills_for_specs(store, exec_plugins.specs()) {
        eprintln!("[ui] sync_plugin_skills_for_specs (build_catalog_snapshot): {e}");
    }
    let head_seq = store.head_seq().unwrap_or(0);
    let db_stamp = db_file_stamp(store_path);
    let cfg_stamp = resolved_config_stamp(cfg.config_path.as_deref()).1;
    let manifest_paths = collect_manifest_paths_for_records(cfg, &records);
    let manifest_stamp = hash_manifest_paths(&manifest_paths);
    let skills_marker = query_silent_catalog_marker(store);
    let (skills, role_skills, agent_skills) = impromptu_skills::list_skills_snapshot_json(store)?;
    let skill_paths = impromptu_skills::list_skill_paths_json(store)?;
    let plugins = crate::plugins::list_plugins_json_for_config_from_records(&records, cfg.config_path.as_deref())?;
    let hidden = crate::plugins::disabled_plugin_names_from_records(&records, cfg.config_path.as_deref())?;
    let (plugin_widgets, plugin_layouts) = crate::plugins::query_plugin_ui_metadata_with(
        store,
        cfg.config_path.as_deref(),
        &cfg.plugin_roots,
        &exec_plugins,
        &hidden,
    )?;
    let ui_settings = crate::settings::load_ui_settings(cfg.config_path.as_deref())?;
    let merged_commands = crate::plugins::merge_plugin_and_ui_commands_with(
        cfg.config_path.as_deref(),
        &exec_plugins,
        &ui_settings.commands,
    )?;
    let plugin_objects = crate::plugins::query_plugin_omnibox_objects_with(
        store,
        cfg.config_path.as_deref(),
        &exec_plugins,
        &hidden,
        &[],
    )?;
    let feedback = ui_settings.feedback_state(!hidden.contains(impromptu_feedback::PLUGIN_NAME));
    let available_stores = crate::discover_store_paths(store_path);
    let fp = crate::hot_reload::compute_ui_build_fingerprint(cfg);
    let ui_version = fp.ui_build_id.clone();
    let snap = Arc::new(CatalogSnapshot {
        config_path: cfg.config_path.clone(),
        frontend_gen,
        cached_at: Instant::now(),
        available_stores,
        ui_version,
        ui_build_id: fp.ui_build_id,
        shortcuts: serde_json::to_value(&ui_settings.shortcuts).map_err(|e| e.to_string())?,
        commands: serde_json::to_value(&merged_commands).map_err(|e| e.to_string())?,
        feedback: serde_json::to_value(&feedback).map_err(|e| e.to_string())?,
        skills,
        role_skills,
        agent_skills,
        skill_paths,
        plugins,
        disabled_plugins: hidden,
        exec_plugins: Arc::new(exec_plugins),
        ui_commands: ui_settings.commands,
        construction_mode: ui_settings.core.construction_mode,
        skills_marker,
        diagnostics,
        plugin_widgets: serde_json::to_value(&plugin_widgets).map_err(|e| e.to_string())?,
        plugin_layouts: serde_json::to_value(&plugin_layouts).map_err(|e| e.to_string())?,
        plugin_objects: serde_json::to_value(&plugin_objects).map_err(|e| e.to_string())?,
    });
    #[cfg(test)]
    if let Some(ref cache) = cfg.caches {
        cache.0.catalog_builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(CatalogCacheSlot {
        snap,
        head_seq,
        db_stamp,
        cfg_stamp,
        manifest_paths,
        manifest_stamp,
        skills_marker,
        prewarmed: false,
    })
}

fn try_get_fresh_catalog(
    cfg: &crate::ServerConfig,
    store: &Store,
    store_path: &Path,
    cur_gen: u64,
    cur_cfg_stamp: Option<(u64, u128)>,
) -> Option<Arc<CatalogSnapshot>> {
    let cache = cfg.caches.as_ref()?;
    let cached = rw_read(&cache.0.catalog)
        .get(store_path)
        .filter(|slot| {
            slot.snap.config_path == cfg.config_path
                && slot.snap.frontend_gen == cur_gen
                && slot.cfg_stamp == cur_cfg_stamp
                && slot.snap.cached_at.elapsed() < cache.0.catalog_ttl
        })
        .cloned()?;
    let cur_seq = store.head_seq().ok()?;
    let cur_stamp = db_file_stamp(store_path);
    let cur_manifest_stamp = hash_manifest_paths(&cached.manifest_paths);
    let silent_skills_changed = (cur_stamp != cached.db_stamp || cur_stamp.is_none())
        && query_silent_catalog_marker(store) != cached.skills_marker;
    if silent_skills_changed
        || cur_manifest_stamp != cached.manifest_stamp
        || !store_events_touch_any_at(
            store,
            cur_seq,
            cached.head_seq,
            CATALOG_TABLES,
            &["fs.changed", "plugin.reconciled", "plugins.reloaded"],
        )
        .is_ok_and(|changed| !changed)
    {
        return None;
    }
    if cur_seq > cached.head_seq || cur_stamp != cached.db_stamp || cached.prewarmed {
        let mut g = rw_write(&cache.0.catalog);
        if let Some(entry) = g.get_mut(store_path) {
            if entry.head_seq == cached.head_seq && entry.db_stamp == cached.db_stamp {
                entry.head_seq = cur_seq;
                entry.db_stamp = cur_stamp;
                entry.prewarmed = false;
            }
        }
    }
    Some(cached.snap)
}

pub(crate) fn get_or_refresh_catalog(
    cfg: &crate::ServerConfig,
    store: &Store,
    store_path: &Path,
) -> Result<Arc<CatalogSnapshot>, String> {
    let cur_gen = cfg.caches.as_ref().map_or(0, |c| c.0.current_frontend_gen());
    let cur_cfg_stamp = resolved_config_stamp(cfg.config_path.as_deref()).1;
    if let Some(snap) = try_get_fresh_catalog(cfg, store, store_path, cur_gen, cur_cfg_stamp) {
        return Ok(snap);
    }
    let flight = cfg.caches.as_ref().map(|c| c.0.catalog_flight_lock(store_path));
    let _flight_guard = flight.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(snap) = try_get_fresh_catalog(cfg, store, store_path, cur_gen, cur_cfg_stamp) {
        return Ok(snap);
    }
    let slot = build_catalog_snapshot(cfg, store, store_path, cur_gen)?;
    let out = Arc::clone(&slot.snap);
    if let Some(ref cache) = cfg.caches {
        rw_write(&cache.0.catalog).insert(store_path.to_path_buf(), slot);
        cache.0.invalidate_state();
    }
    Ok(out)
}

/// Stale-while-revalidate catalog lookup for `/api/state`: serves cached snapshot immediately
/// whenever `skills`/`plugins` tables haven't changed, refreshing in the background when TTL elapses.
pub(crate) fn get_or_refresh_catalog_swr_at(
    cfg: &crate::ServerConfig,
    store: &Store,
    store_path: &Path,
    cur_seq: u64,
) -> Result<Arc<CatalogSnapshot>, String> {
    let cur_gen = cfg.caches.as_ref().map_or(0, |c| c.0.current_frontend_gen());
    let cur_cfg_stamp = resolved_config_stamp(cfg.config_path.as_deref()).1;
    if let Some(ref cache) = cfg.caches {
        let cached = rw_read(&cache.0.catalog)
            .get(store_path)
            .filter(|slot| {
                slot.snap.config_path == cfg.config_path
                    && slot.snap.frontend_gen == cur_gen
                    && slot.cfg_stamp == cur_cfg_stamp
            })
            .cloned();
        if let Some(slot) = cached {
            let cur_stamp = db_file_stamp(store_path);
            let cur_manifest_stamp = hash_manifest_paths(&slot.manifest_paths);
            let silent_skills_changed = (cur_stamp != slot.db_stamp || cur_stamp.is_none())
                && query_silent_catalog_marker(store) != slot.skills_marker;
            if !silent_skills_changed && cur_manifest_stamp == slot.manifest_stamp {
                let hard_changed = store_events_touch_any_at(
                    store,
                    cur_seq,
                    slot.head_seq,
                    CATALOG_TABLES,
                    &["fs.changed", "plugin.reconciled", "plugins.reloaded"],
                )
                .unwrap_or(true);
                let ttl_expired = slot.snap.cached_at.elapsed() >= cache.0.catalog_ttl;
                if !hard_changed && !ttl_expired {
                    if cur_seq > slot.head_seq || cur_stamp != slot.db_stamp || slot.prewarmed {
                        let mut g = rw_write(&cache.0.catalog);
                        if let Some(entry) = g.get_mut(store_path) {
                            if entry.head_seq == slot.head_seq && entry.db_stamp == slot.db_stamp {
                                entry.head_seq = cur_seq;
                                entry.db_stamp = cur_stamp;
                                entry.prewarmed = false;
                            }
                        }
                    }
                    return Ok(slot.snap);
                }
                if ttl_expired && !hard_changed {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        if let Some(_refresh_guard) = cache.0.begin_catalog_refresh(store_path) {
                            let cfg_c = cfg.clone();
                            let store_c = store.clone();
                            let path_c = store_path.to_path_buf();
                            handle.spawn_blocking(move || {
                                let _guard = _refresh_guard;
                                let _ = get_or_refresh_catalog(&cfg_c, &store_c, &path_c);
                            });
                        }
                        return Ok(slot.snap);
                    }
                }
            }
        }
    }
    get_or_refresh_catalog(cfg, store, store_path)
}

fn store_events_touch_tags_at(
    store: &Store,
    snap: &impromptu_store::TagsSnapshot,
    cur_seq: u64,
    cached_seq: u64,
) -> Result<bool, String> {
    if cur_seq == cached_seq {
        return Ok(false);
    }
    if cur_seq < cached_seq {
        return Ok(true);
    }
    let events = store.events_since(cached_seq, Some(512))?;
    if events.is_empty()
        || events.len() >= 512
        || events.first().is_some_and(|e| e.seq > cached_seq + 1)
        || events.last().is_none_or(|e| e.seq < cur_seq)
    {
        return Ok(true);
    }
    for ev in &events {
        match ev.kind.as_str() {
            impromptu_store::EVENT_TAGS_APPLIED
            | impromptu_swarm::EVENT_TAGS_MERGED
            | impromptu_swarm::EVENT_NODES_MERGED
            | "tags.added"
            | "tags.removed"
            | "node.tags_added"
            | "node.tags_removed" => return Ok(true),
            "node.deleted" | "node.delete" => {
                if snap.node_tags.iter().any(|nt| nt.node_id == ev.target) {
                    return Ok(true);
                }
            }
            "node.put" => {
                let has_new_tags = ev
                    .payload
                    .get("tags")
                    .and_then(Value::as_array)
                    .is_none_or(|arr| !arr.is_empty());
                if has_new_tags || snap.node_tags.iter().any(|nt| nt.node_id == ev.target) {
                    return Ok(true);
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

pub(crate) fn get_or_refresh_tags_snapshot_at(
    cfg: &crate::ServerConfig,
    store: &Store,
    store_path: &Path,
    cur_seq: u64,
) -> Result<Arc<impromptu_store::TagsSnapshot>, String> {
    if let Some(ref cache) = cfg.caches {
        let cached = rw_read(&cache.0.tags_snapshot).get(store_path).cloned();
        if let Some(slot) = cached {
            let cur_stamp = db_file_stamp(store_path);
            let unchanged = if cur_seq == slot.head_seq && cur_stamp == slot.db_stamp {
                true
            } else if cur_seq >= slot.head_seq {
                store_events_touch_tags_at(store, &slot.snap, cur_seq, slot.head_seq)
                    .is_ok_and(|changed| !changed)
            } else {
                false
            };
            if unchanged {
                if cur_seq > slot.head_seq || cur_stamp != slot.db_stamp {
                    if let Some(entry) = rw_write(&cache.0.tags_snapshot).get_mut(store_path) {
                        if entry.head_seq <= cur_seq {
                            entry.head_seq = cur_seq;
                            entry.db_stamp = cur_stamp;
                        }
                    }
                }
                return Ok(slot.snap);
            }
        }
    }
    let mut raw_snap = impromptu_store::list_tags_snapshot(store)?;
    // Keep /api/state tags aligned with state_excluded_node_tags() so internal
    // state nodes (`state` and retained `ui_tmux_state` rows) never
    // leak into the tag catalog on a subsequent unrelated node write.
    let excluded = crate::state_excluded_node_tags();
    raw_snap.tags.retain(|t| !excluded.iter().any(|e| e == &t.name));
    raw_snap.node_tags.retain(|nt| !excluded.iter().any(|e| e == &nt.tag));
    let snap = Arc::new(raw_snap);
    if let Some(ref cache) = cfg.caches {
        let head_seq = store.head_seq().unwrap_or(cur_seq);
        rw_write(&cache.0.tags_snapshot).insert(
            store_path.to_path_buf(),
            TagsCacheSlot {
                snap: Arc::clone(&snap),
                head_seq,
                db_stamp: db_file_stamp(store_path),
            },
        );
    }
    Ok(snap)
}

#[cfg(test)]
mod read_cache_tests {
    use super::*;
    use impromptu_models::ensure_model_tables;
    use impromptu_store::{epoch_now_ms, human_caller};
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef,
        ObservationProvenance, SourceKind, TokenUsage, UsageEvent,
    };

    fn test_usage_event(id: &str, ts_ms: i64, tok_in: u64, tok_out: u64, reqs: u64) -> UsageEvent {
        UsageEvent {
            event_id: id.into(),
            dedup_key: None,
            ts_ms,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "live".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                host: "local".into(),
                agent_id: "w0".into(),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: "primary:b0".into(),
                model: "provider-a/m0".into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(tok_in),
                output_visible: Some(tok_out),
                ..Default::default()
            }),
            cost: None,
            outcome: CallOutcome {
                http_attempts: reqs,
                completed_turns: reqs,
                requests_429_tracked: 1,
                ..Default::default()
            },
        }
    }

    #[test]
    fn remote_non_file_store_silent_write_invalidates_quota_history_cache() {
        let store = impromptu_store::in_memory_store();
        ensure_model_tables(&store).unwrap();
        ensure_usage_events_tables(&store).unwrap();
        let caller = human_caller();
        let now = epoch_now_ms();
        let remote_path = PathBuf::from("/nonexistent/remote-rpc-store");
        assert!(db_file_stamp(&remote_path).is_none());

        ingest_usage(&store, &caller, &[test_usage_event("u1", now - 1000, 100, 50, 1)]).unwrap();

        let cache = UiReadCache::new();
        let key = UsageQueryCacheKey {
            store_path: remote_path.clone(),
            store_id: "primary".into(),
            include_series: true,
            slots_only: false,
            window: "24h".into(),
            endpoint: None,
            bucket: None,
            agent: None,
            model: None,
            slot: None,
            query: None,
            group_by: None,
            focus: None,
            rank_by: None,
            since_override: None,
            until_override: None,
        };
        let seq = store.head_seq().unwrap();
        let marker = query_silent_usage_marker(&store);
        cache.put_usage_query(
            key.clone(),
            seq,
            (db_file_stamp(&remote_path), telemetry_db_stamp(&remote_path)),
            marker,
            axum::body::Bytes::from_static(b"{\"requests\":1}"),
            true,
        );
        // Steady-state hit with db_stamp == None.
        let (hit, _) = cache.try_get_usage_query_swr(&store, &key);
        assert!(hit.is_some());

        // Silent write keeps head_seq unchanged AND db_stamp == None: must invalidate immediately!
        ingest_usage(&store, &caller, &[test_usage_event("u2", now, 200, 75, 1)]).unwrap();
        assert_eq!(store.head_seq().unwrap(), seq);
        let (after, _) = cache.try_get_usage_query_swr(&store, &key);
        assert!(after.is_none(), "remote Store (db_stamp==None) must invalidate on silent append");
    }

    #[test]
    fn put_observatory_invalidates_cached_state_snapshot() {
        let cache = UiReadCache::new();
        let store_path = PathBuf::from("/tmp/test-store.db");
        let key = StateCacheKey {
            store_path: store_path.clone(),
            active_store_id: "primary".into(),
        };
        let stamp = StateCacheStamp {
            head_seq: 1,
            db_stamp: None,
            cfg_stamp: None,
            active_generation: 0,
            mounted_ids: vec!["primary".into()],
            frontend_gen: 0,
            plugin_digest: 0,
            update_digest: 0,
            construction_mode: false,
        };
        cache.put_state_bytes(key.clone(), stamp.clone(), axum::body::Bytes::from_static(b"{}"));
        assert!(cache.try_get_state_bytes(&key, &stamp).is_some());

        // Background SWR completing `put_observatory` must clear `state_snapshot` immediately.
        let obs = Arc::new(ObservatoryCacheEntry {
            models: vec![],
            slim_models: vec![],
            default_model: None,
            quota_profiles: vec![],
            slim_quota_profiles: vec![],
            profile_rows: vec![],
            usage_summary: serde_json::json!({}),
            usage_stale: false,
            slot_rollups: vec![],
            slim_slot_rollups: vec![],
            endpoint_rollups: vec![],
            mine_usage_summary: serde_json::json!({}),
            switch_plan: vec![],
            cached_at: Instant::now(),
        });
        cache.put_observatory(&store_path, 1, obs);
        assert!(
            cache.try_get_state_bytes(&key, &stamp).is_none(),
            "put_observatory must invalidate cached /api/state Bytes"
        );
    }

    #[test]
    fn state_cache_ignores_plugin_status_but_invalidates_on_real_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cache_filter.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        let cache = UiReadCache::new();

        let seq0 = store.head_seq().unwrap();
        let state_key = StateCacheKey {
            store_path: db.clone(),
            active_store_id: "default".into(),
        };
        let state_stamp0 = StateCacheStamp {
            head_seq: seq0,
            db_stamp: db_file_stamp(&db),
            cfg_stamp: None,
            active_generation: 0,
            mounted_ids: vec!["default".into()],
            frontend_gen: 0,
            plugin_digest: 0,
            update_digest: 0,
            construction_mode: false,
        };
        cache.put_state_bytes_with_marker(
            state_key.clone(),
            state_stamp0.clone(),
            query_silent_usage_marker(&store),
            query_silent_catalog_marker(&store),
            axum::body::Bytes::from_static(b"{\"ok\":true}"),
        );

        // Emitting plugin.status must NOT invalidate state cache.
        store
            .commit(
                &[],
                &[impromptu_store::CommitOp::EmitEvent {
                    kind: "plugin.status".into(),
                    actor: "agent:ui".into(),
                    target: "*".into(),
                    payload: serde_json::json!({ "plugin": "fs", "state": "running" }),
                }],
            )
            .unwrap();
        let seq1 = store.head_seq().unwrap();
        assert!(seq1 > seq0);
        let mut state_stamp1 = state_stamp0;
        state_stamp1.head_seq = seq1;
        state_stamp1.db_stamp = db_file_stamp(&db);
        assert!(
            cache.try_get_state_bytes_checked(&store, &state_key, &state_stamp1).is_some(),
            "state cache must ignore plugin.status noise"
        );

        // A real task node write must invalidate state cache immediately.
        store
            .commit(
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some("task-cache-inv".into()),
                    tags: vec!["task".into()],
                    owner: "human:owner".into(),
                    body: serde_json::json!({ "title": "real" }),
                }],
            )
            .unwrap();
        let seq2 = store.head_seq().unwrap();
        let mut state_stamp2 = state_stamp1;
        state_stamp2.head_seq = seq2;
        state_stamp2.db_stamp = db_file_stamp(&db);
        assert!(
            cache.try_get_state_bytes_checked(&store, &state_key, &state_stamp2).is_none(),
            "state cache must invalidate immediately on task node.put"
        );
    }

    #[test]
    fn tags_snapshot_cache_advances_on_unrelated_writes_and_invalidates_on_tag_change() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("tags_cache.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        let mut cfg = crate::ServerConfig::new(&db);
        cfg.caches = Some(UiCachesHook(Arc::new(UiReadCache::new())));

        let seq0 = store.head_seq().unwrap();
        let s0 = get_or_refresh_tags_snapshot_at(&cfg, &store, &db, seq0).unwrap();
        assert!(s0.tags.is_empty());

        // Untagged node write must reuse the cached Arc<TagsSnapshot>.
        store
            .commit(
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some("n-unrelated".into()),
                    tags: Vec::new(),
                    owner: "human:owner".into(),
                    body: serde_json::json!({ "text": "hi" }),
                }],
            )
            .unwrap();
        let seq1 = store.head_seq().unwrap();
        let s1 = get_or_refresh_tags_snapshot_at(&cfg, &store, &db, seq1).unwrap();
        assert!(Arc::ptr_eq(&s0, &s1));

        // Tag application must invalidate and return fresh tags.
        impromptu_store::apply_tags(
            &store,
            &human_caller(),
            impromptu_store::ApplyTagsReq {
                node_id: "n-unrelated".into(),
                add: vec!["perf".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let seq2 = store.head_seq().unwrap();
        let s2 = get_or_refresh_tags_snapshot_at(&cfg, &store, &db, seq2).unwrap();
        assert_eq!(s2.tags.len(), 1);
    }

    #[test]
    fn silent_non_latest_agent_skill_delete_invalidates_catalog_and_state() {
        use impromptu_skills::store::{ensure_skill_tables, AgentSkill};
        use impromptu_store::{CommitOp, SqlVal};

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("silent_del.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        ensure_skill_tables(&store).unwrap();
        let mut cfg = crate::ServerConfig::new(&db);
        let cache = Arc::new(UiReadCache::new());
        cfg.caches = Some(UiCachesHook(Arc::clone(&cache)));

        let put_as = |agent: &str, name: &str| {
            let rec = AgentSkill {
                id: format!("{agent}::{name}"),
                agent: agent.into(),
                skill: name.into(),
                enabled: true,
                override_state: None,
            };
            CommitOp::table_put("ui", &rec, true).unwrap()
        };
        store.commit(&[], &[put_as("w1", "sk-old"), put_as("w1", "sk-new")]).unwrap();

        let seq0 = store.head_seq().unwrap();
        let cat0 = get_or_refresh_catalog_swr_at(&cfg, &store, &db, seq0).unwrap();
        assert_eq!(cat0.agent_skills.as_array().unwrap().len(), 2);

        let key = StateCacheKey { store_path: db.clone(), active_store_id: "default".into() };
        let stamp0 = StateCacheStamp {
            head_seq: seq0,
            db_stamp: db_file_stamp(&db),
            cfg_stamp: None,
            active_generation: 0,
            mounted_ids: vec!["default".into()],
            frontend_gen: 0,
            plugin_digest: 0,
            update_digest: 0,
            construction_mode: false,
        };
        cache.put_state_bytes_with_marker(
            key.clone(),
            stamp0.clone(),
            query_silent_usage_marker(&store),
            query_silent_catalog_marker(&store),
            axum::body::Bytes::from_static(b"{\"ok\":true}"),
        );

        // Silently delete the NON-latest AgentSkill row ("w1::sk-old").
        store
            .commit(
                &[],
                &[CommitOp::table_delete::<AgentSkill>(
                    "ui",
                    SqlVal::Text("w1::sk-old".into()),
                    true,
                )],
            )
            .unwrap();

        let cat1 = get_or_refresh_catalog_swr_at(&cfg, &store, &db, seq0).unwrap();
        assert_eq!(
            cat1.agent_skills.as_array().unwrap().len(),
            1,
            "catalog must invalidate immediately on silent delete of non-latest AgentSkill"
        );
        let mut stamp1 = stamp0;
        stamp1.db_stamp = db_file_stamp(&db);
        assert!(
            cache.try_get_state_bytes_checked(&store, &key, &stamp1).is_none(),
            "state cache must invalidate immediately on silent delete of non-latest AgentSkill"
        );
    }

    #[test]
    fn file_backed_silent_telemetry_db_write_invalidates_state_and_quota_caches() {
        use impromptu_telemetry::ingest_quota;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        ensure_model_tables(&store).unwrap();
        ensure_usage_events_tables(&store).unwrap();
        let caller = human_caller();
        let now = epoch_now_ms();
        ingest_usage(&store, &caller, &[test_usage_event("u-init", now - 1000, 100, 50, 1)]).unwrap();

        let seq0 = store.head_seq().unwrap();
        let cache = UiReadCache::new();
        let qkey = UsageQueryCacheKey {
            store_path: db.clone(),
            store_id: "default".into(),
            include_series: true,
            slots_only: false,
            window: "24h".into(),
            endpoint: None,
            bucket: None,
            agent: None,
            model: None,
            slot: None,
            query: None,
            group_by: None,
            focus: None,
            rank_by: None,
            since_override: None,
            until_override: None,
        };
        let qm = query_silent_usage_marker(&store);
        cache.put_usage_query(
            qkey.clone(),
            seq0,
            (db_file_stamp(&db), telemetry_db_stamp(&db)),
            qm,
            axum::body::Bytes::from_static(b"{\"samples\":[]}"),
            true,
        );
        let skey = StateCacheKey { store_path: db.clone(), active_store_id: "default".into() };
        let sstamp = StateCacheStamp {
            head_seq: seq0,
            db_stamp: db_file_stamp(&db),
            cfg_stamp: None,
            active_generation: 0,
            mounted_ids: vec!["default".into()],
            frontend_gen: 0,
            plugin_digest: 0,
            update_digest: 0,
            construction_mode: false,
        };
        cache.put_state_bytes_with_marker(
            skey.clone(),
            sstamp.clone(),
            query_silent_usage_marker(&store),
            query_silent_catalog_marker(&store),
            axum::body::Bytes::from_static(b"{\"ok\":true}"),
        );
        let obs = Arc::new(ObservatoryCacheEntry {
            models: vec![],
            slim_models: vec![],
            default_model: None,
            quota_profiles: vec![],
            slim_quota_profiles: vec![],
            profile_rows: vec![],
            usage_summary: serde_json::json!({}),
            usage_stale: false,
            slot_rollups: vec![],
            slim_slot_rollups: vec![],
            endpoint_rollups: vec![],
            mine_usage_summary: serde_json::json!({}),
            switch_plan: vec![],
            cached_at: Instant::now(),
        });
        cache.put_observatory(&db, seq0, obs);
        // Re-populate state_snapshot & quota_history (put_observatory calls invalidate_state()).
        let qm = query_silent_usage_marker(&store);
        cache.put_usage_query(
            qkey.clone(),
            seq0,
            (db_file_stamp(&db), telemetry_db_stamp(&db)),
            qm,
            axum::body::Bytes::from_static(b"{\"samples\":[]}"),
            true,
        );
        cache.put_state_bytes_with_marker(
            skey.clone(),
            sstamp.clone(),
            query_silent_usage_marker(&store),
            query_silent_catalog_marker(&store),
            axum::body::Bytes::from_static(b"{\"ok\":true}"),
        );

        assert!(cache.try_get_usage_query_swr(&store, &qkey).0.is_some());
        assert!(cache.try_get_observatory(&store, &db).is_some());
        assert!(cache.try_get_state_bytes_checked(&store, &skey, &sstamp).is_some());

        // Silent write to sibling `telemetry.db` must NOT touch `store.db` seq, yet must
        // immediately invalidate `quota_history`, `observatory`, and `state_snapshot` caches.
        ingest_quota(
            &store,
            &caller,
            &[],
            &[QuotaSnapshot {
                id: format!("primary:b0:rolling_default:{now}"),
                bucket_key: "primary:b0".into(),
                constraint_id: "rolling_default".into(),
                ts_ms: now,
                remaining_fraction: Some(0.5),
                ..Default::default()
            }],
        )
        .unwrap();
        assert_eq!(store.head_seq().unwrap(), seq0);
        assert!(
            cache.try_get_usage_query_swr(&store, &qkey).0.is_none(),
            "quota_history cache must invalidate on silent telemetry.db write"
        );
        assert!(
            cache.try_get_observatory(&store, &db).is_none(),
            "observatory cache must invalidate on silent telemetry.db write"
        );
        assert!(
            cache.try_get_state_bytes_checked(&store, &skey, &sstamp).is_none(),
            "state cache must invalidate on silent telemetry.db write"
        );
    }

    #[test]
    fn state_fast_path_ttl_swr_and_no_redundant_catalog_or_usage_scans() {
        use impromptu_skills::store::{ensure_skill_tables, Skill};
        use impromptu_store::CommitOp;
        use impromptu_telemetry::{ingest_quota, SharingScope};
        use std::sync::atomic::Ordering;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        ensure_model_tables(&store).unwrap();
        ensure_usage_events_tables(&store).unwrap();
        ensure_skill_tables(&store).unwrap();
        let caller = human_caller();
        let now = epoch_now_ms();

        // Seed a large skill body and a usage event in sibling `telemetry.db`.
        let big_skill = Skill {
            name: "big-skill".into(),
            description: "large content".into(),
            source: "test".into(),
            path: "/tmp/big-skill/SKILL.md".into(),
            content: Some("x".repeat(256 * 1024)),
            model_invocable: true,
            user_invocable: true,
        };
        store.commit(&[], &[CommitOp::table_put("ui", &big_skill, true).unwrap()]).unwrap();
        ingest_usage(&store, &caller, &[test_usage_event("u-1", now - 5_000, 100, 25, 3)]).unwrap();

        let mut raw_cache = UiReadCache::new();
        raw_cache.state_ttl = Duration::from_millis(150);
        let cache = Arc::new(raw_cache);
        let mut cfg = crate::ServerConfig::new(&db);
        cfg.caches = Some(UiCachesHook(Arc::clone(&cache)));

        // 1. Catalog builds once and stays cached across ordinary node writes and repeated reads.
        let seq0 = store.head_seq().unwrap();
        let cat0 = get_or_refresh_catalog_swr_at(&cfg, &store, &db, seq0).unwrap();
        assert_eq!(cache.catalog_builds.load(Ordering::Relaxed), 1);
        store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("note-1".into()),
                    tags: vec!["note".into()],
                    owner: caller.principal.clone(),
                    body: serde_json::json!({"title": "hello"}),
                }],
            )
            .unwrap();
        let seq1 = store.head_seq().unwrap();
        let cat1 = get_or_refresh_catalog_swr_at(&cfg, &store, &db, seq1).unwrap();
        assert!(Arc::ptr_eq(&cat0, &cat1));
        assert_eq!(cache.catalog_builds.load(Ordering::Relaxed), 1);

        // Projected catalog marker still detects silent updates to `skills`.
        let m_before = query_silent_catalog_marker(&store);
        let mut updated_skill = big_skill;
        updated_skill.description = "updated".into();
        store.commit(&[], &[CommitOp::table_put("ui", &updated_skill, true).unwrap()]).unwrap();
        assert_ne!(query_silent_catalog_marker(&store), m_before);

        // 2. Observatory reuses cached `usage_summary` when `telemetry.db` is unchanged across
        //    `invalidate_observatory` (e.g. TTL expiry or unrelated observatory refresh).
        let obs0 = crate::api_observatory::get_or_refresh_observatory_snapshot(
            &cfg, &store, &db, None, now,
        )
        .unwrap();
        assert_eq!(cache.usage_scans.load(Ordering::Relaxed), 1);
        cache.invalidate_observatory(Some(&db));
        let obs1 = crate::api_observatory::get_or_refresh_observatory_snapshot(
            &cfg,
            &store,
            &db,
            None,
            now + 10_000,
        )
        .unwrap();
        assert_eq!(obs1.usage_summary, obs0.usage_summary);
        assert_eq!(
            cache.usage_scans.load(Ordering::Relaxed),
            1,
            "unchanged telemetry.db must not re-scan 24h usage rows"
        );

        // 3. Zero-RPC `try_get_state_bytes_fast` serves Fresh, then Stale after TTL, and
        //    identical `put_observatory_with_stamps` preserves the cached state bytes while a
        //    changed observatory snapshot invalidates them.
        let key = StateCacheKey { store_path: db.clone(), active_store_id: "default".into() };
        let db_s = db_file_stamp(&db);
        let tel_s = telemetry_db_stamp(&db);
        let stamp = StateCacheStamp {
            head_seq: seq1,
            db_stamp: db_s,
            cfg_stamp: None,
            active_generation: 0,
            mounted_ids: vec!["default".into()],
            frontend_gen: 0,
            plugin_digest: 0,
            update_digest: 0,
            construction_mode: false,
        };
        cache.put_state_bytes_with_stamps(
            key.clone(),
            stamp.clone(),
            tel_s,
            (None, None),
            0,
            axum::body::Bytes::from_static(b"{\"v\":1}"),
        );
        // Identical observatory refresh must not evict `state_snapshot`.
        cache.put_observatory_with_stamps(&db, seq1, db_s, tel_s, Arc::clone(&obs1));
        assert!(matches!(
            cache.try_get_state_bytes_fast(&key, &stamp, tel_s),
            StateFastLookup::Fresh(_)
        ));
        // Older `head_seq` must never overwrite a newer cached `state_snapshot`.
        let mut older = stamp.clone();
        older.head_seq = seq1.saturating_sub(1);
        cache.put_state_bytes_with_stamps(
            key.clone(),
            older,
            tel_s,
            (None, None),
            0,
            axum::body::Bytes::from_static(b"{\"v\":0}"),
        );
        match cache.try_get_state_bytes_fast(&key, &stamp, tel_s) {
            StateFastLookup::Fresh(b) => assert_eq!(&b[..], b"{\"v\":1}"),
            _ => panic!("expected fresh v1 state bytes"),
        }
        std::thread::sleep(Duration::from_millis(200));
        match cache.try_get_state_bytes_fast(&key, &stamp, tel_s) {
            StateFastLookup::Stale { body, head_seq } => {
                assert_eq!(&body[..], b"{\"v\":1}");
                assert_eq!(head_seq, seq1);
            }
            _ => panic!("expected Stale SWR hit after state_ttl elapsed"),
        }
        // Non-file stores (`db_stamp == None`) always miss the zero-RPC fast path.
        let mut remote_stamp = stamp.clone();
        remote_stamp.db_stamp = None;
        assert!(matches!(
            cache.try_get_state_bytes_fast(&key, &remote_stamp, tel_s),
            StateFastLookup::Miss
        ));

        // 4. Silent `telemetry.db` tick with non-zero cached usage returns SWR `(Some, true)`
        //    from `try_get_observatory_swr_at`, while `quota_profiles` upsert still hard-misses.
        ingest_usage(&store, &caller, &[test_usage_event("u-2", now, 50, 10, 2)]).unwrap();
        let (swr_snap, needs_bg) = cache.try_get_observatory_swr_at(&store, &db, seq1);
        assert!(swr_snap.is_some() && needs_bg, "telemetry tick should trigger SWR");
        ingest_quota(
            &store,
            &caller,
            &[QuotaProfile {
                bucket_key: "primary:b0".into(),
                provider: "provider-a".into(),
                surface: "api-v1".into(),
                bucket_id: "b0".into(),
                display_name: "B0".into(),
                sharing_scope: SharingScope::SharedPool,
                constraints: vec![QuotaConstraint::RollingBudget {
                    id: "rolling_default".into(),
                    window_ms: 18_000_000,
                    unit: "percent".into(),
                    remaining_fraction: Some(0.75),
                    remaining_units: None,
                    limit_units: None,
                    reset_at_ms: None,
                    burn_pct_per_hr: None,
                    eta_to_exhaust_ms: None,
                    scopes_sharing_cap: vec![],
                }],
                updated_ms: now,
                ..Default::default()
            }],
            &[],
        )
        .unwrap();
        let seq2 = store.head_seq().unwrap();
        assert!(
            cache.try_get_observatory_swr_at(&store, &db, seq2).0.is_none(),
            "quota_profiles write must hard-invalidate observatory SWR"
        );
        let obs2 = crate::api_observatory::get_or_refresh_observatory_snapshot(
            &cfg, &store, &db, None, now,
        )
        .unwrap();
        assert_eq!(obs2.usage_summary["requests"].as_u64(), Some(5));
        assert_eq!(cache.usage_scans.load(Ordering::Relaxed), 2);
        assert!(
            matches!(cache.try_get_state_bytes_fast(&key, &stamp, tel_s), StateFastLookup::Miss),
            "changed observatory snapshot must evict state_snapshot (not merely expire TTL)"
        );

        // 5. Concurrent SWR publish-race guard: a foreground build rendered from `obs1` that
        //    publishes after `obs2` landed must be evicted without evicting a newer `obs2` body.
        let tel_s2 = telemetry_db_stamp(&db);
        let stale_body = axum::body::Bytes::from_static(b"{\"stale\":1}");
        cache.put_state_bytes_with_stamps(
            key.clone(),
            stamp.clone(),
            tel_s2,
            (None, None),
            0,
            stale_body.clone(),
        );
        cache.evict_state_if_observatory_changed(&key, &stale_body, &obs1);
        assert!(matches!(
            cache.try_get_state_bytes_fast(&key, &stamp, tel_s2),
            StateFastLookup::Miss
        ));
        let fresh_body = axum::body::Bytes::from_static(b"{\"fresh\":2}");
        cache.put_state_bytes_with_stamps(
            key.clone(),
            stamp.clone(),
            tel_s2,
            (None, None),
            0,
            fresh_body.clone(),
        );
        cache.evict_state_if_observatory_changed(&key, &stale_body, &obs1);
        cache.evict_state_if_observatory_changed(&key, &fresh_body, &obs2);
        assert!(matches!(
            cache.try_get_state_bytes_fast(&key, &stamp, tel_s2),
            StateFastLookup::Fresh(_)
        ));

        // 6. Silent (`silent = true`) `quota_profiles` write in sibling `telemetry.db` also
        //    hard-invalidates observatory SWR.
        let tel_store = impromptu_telemetry::telemetry_store(&store).unwrap();
        let silent_rec = QuotaProfileRecord::from_profile(&QuotaProfile {
            bucket_key: "primary:b-silent".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: "b-silent".into(),
            display_name: "Silent".into(),
            sharing_scope: SharingScope::SharedPool,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "rolling_default".into(),
                window_ms: 18_000_000,
                unit: "percent".into(),
                remaining_fraction: Some(0.5),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: None,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            updated_ms: now,
            ..Default::default()
        })
        .unwrap();
        tel_store.table_put(&caller, &silent_rec, None, true).unwrap();
        assert!(
            cache.try_get_observatory_swr_at(&store, &db, seq2).0.is_none(),
            "silent quota_profiles write in telemetry.db must hard-invalidate observatory SWR"
        );
    }

    #[test]
    fn settings_schema_hash_tracks_metadata_and_retains_non_none_secret_source() {
        use impromptu_services::settings::{
            ReloadMode, SecretSource, SecretState, SettingControlKind, SettingDoor,
            SettingFieldView, SettingOwner, SettingOwnerKind, SettingSource, SettingsCategory,
            SettingsFileView, SettingsSectionView, SettingsSnapshot,
        };
        let owner = SettingOwner {
            kind: SettingOwnerKind::Core,
            id: "ui".into(),
            group_kind: None,
            scope: None,
            pinned: None,
        };
        let mut snap = SettingsSnapshot {
            file: SettingsFileView {
                path: "/tmp/config.toml".into(),
                exists: true,
                writable: true,
                base_hash: "h1".into(),
                override_count: 0,
            },
            pending_restart_keys: vec![],
            allow_restart: false,
            warnings: vec![],
            inactive_shortcut_overrides: vec![],
            sections: vec![SettingsSectionView {
                id: "ui".into(),
                category: SettingsCategory::Appearance,
                title: "Appearance".into(),
                description: Some("Theme".into()),
                order: 10,
                plugin: None,
                contract_group: None,
                contract_group_title: None,
                contracts: BTreeMap::new(),
                enabled_field: None,
                fields: vec![
                    SettingFieldView {
                        path: "ui.theme".into(),
                        key: "theme".into(),
                        title: "Theme".into(),
                        description: "Preset".into(),
                        owner: owner.clone(),
                        control: SettingControlKind::Enum,
                        schema: serde_json::json!({"type": "string", "enum": ["default", "terminal"]}),
                        default_value: serde_json::json!("default"),
                        effective_value: Some(serde_json::json!("default")),
                        user_value: None,
                        secret_state: None,
                        source: SettingSource::Default,
                        source_label: None,
                        lock_reason: None,
                        locked: false,
                        modified: false,
                        reload: ReloadMode::Hot,
                        pending_restart: false,
                        door: SettingDoor::TwoWay,
                        advanced: Some(false),
                    },
                    SettingFieldView {
                        path: "ui.token".into(),
                        key: "token".into(),
                        title: "Token".into(),
                        description: "Secret".into(),
                        owner,
                        control: SettingControlKind::Secret,
                        schema: serde_json::json!({"type": "string"}),
                        default_value: serde_json::json!(""),
                        effective_value: None,
                        user_value: None,
                        secret_state: Some(SecretState {
                            configured: false,
                            source: SecretSource::Env,
                            source_label: None,
                        }),
                        source: SettingSource::Default,
                        source_label: None,
                        lock_reason: None,
                        locked: false,
                        modified: false,
                        reload: ReloadMode::Hot,
                        pending_restart: false,
                        door: SettingDoor::TwoWay,
                        advanced: None,
                    },
                ],
            }],
            unmodeled_sections: vec![],
        };
        let s0 = project_settings_schema(&snap).unwrap();
        let v0 = project_settings_values(&snap).unwrap();
        assert_eq!(s0["schemaHash"], v0["schemaHash"]);
        assert_eq!(
            v0["meta"]["ui.token"]["secretState"],
            serde_json::json!({"configured": false, "source": "env"}),
            "non-None secret source must be retained even when configured=false"
        );

        // Live value change keeps schemaHash invariant.
        snap.sections[0].fields[0].effective_value = Some(serde_json::json!("terminal"));
        snap.sections[0].fields[0].source = SettingSource::User;
        snap.sections[0].fields[0].modified = true;
        assert_eq!(project_settings_values(&snap).unwrap()["schemaHash"], s0["schemaHash"]);

        // Metadata-only changes (title, enum schema, section title) MUST bump schemaHash.
        snap.sections[0].fields[0].title = "Theme preset".into();
        let h_title = project_settings_schema(&snap).unwrap()["schemaHash"].clone();
        assert_ne!(h_title, s0["schemaHash"]);
        assert_eq!(project_settings_values(&snap).unwrap()["schemaHash"], h_title);

        snap.sections[0].fields[0].schema =
            serde_json::json!({"type": "string", "enum": ["default", "terminal", "paper"]});
        let h_enum = project_settings_schema(&snap).unwrap()["schemaHash"].clone();
        assert_ne!(h_enum, h_title);

        snap.sections[0].title = "Look & Feel".into();
        let h_sec = project_settings_schema(&snap).unwrap()["schemaHash"].clone();
        assert_ne!(h_sec, h_enum);
    }

    #[test]
    fn silent_usage_and_quota_marker_queries_use_desc_pk_tie_breakers() {
        use impromptu_store::Caller;
        use impromptu_telemetry::{
            ensure_usage_events_tables, ingest_quota, ingest_usage, CallOutcome, ModelTargetRef,
            ObservationProvenance, QuotaSnapshot, SourceKind, TokenUsage, UsageEvent,
        };

        let uq = latest_usage_event_query();
        assert_eq!(uq.limit, Some(1));
        assert_eq!(
            uq.order_by.iter().map(|o| (o.column.as_str(), o.desc)).collect::<Vec<_>>(),
            vec![("ts_ms", true), ("event_id", true)]
        );
        let qq = latest_quota_snapshot_query();
        assert_eq!(qq.limit, Some(1));
        assert_eq!(
            qq.order_by.iter().map(|o| (o.column.as_str(), o.desc)).collect::<Vec<_>>(),
            vec![("ts_ms", true), ("id", true)]
        );

        let store = impromptu_store::in_memory_store();
        // Read-only `try_table_query` returns `(None, None)` before telemetry tables exist.
        assert_eq!(query_silent_usage_marker(&store), (None, None));

        ensure_usage_events_tables(&store).unwrap();
        let caller = Caller::new("tester");
        let ts = 1_800_000_000_000_i64;
        let mk_ev = |event_id: &str| UsageEvent {
            event_id: event_id.into(),
            ts_ms: ts,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                agent_id: "worker-1".into(),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "prov".into(),
                endpoint: "prov:prod".into(),
                bucket_key: "prov:prod:shared".into(),
                model: "pool-a-high".into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage { input_uncached: Some(10), ..Default::default() }),
            outcome: CallOutcome { http_attempts: 1, completed_turns: 1, ..Default::default() },
            ..Default::default()
        };
        ingest_usage(&store, &caller, &[mk_ev("ev-a"), mk_ev("ev-z")]).unwrap();
        let mk_snap = |name: &str| {
            let bucket_key = format!("slot:{name}");
            QuotaSnapshot {
                id: QuotaSnapshot::canonical_id(&bucket_key, "shared_guardrail", ts),
                bucket_key,
                constraint_id: "shared_guardrail".into(),
                ts_ms: ts,
                remaining_fraction: None,
                pool_total: None,
                local_mine: Some(1.0),
                ..Default::default()
            }
            .normalized()
            .unwrap()
        };
        let snap_a = mk_snap("snap-a");
        let snap_z = mk_snap("snap-z");
        let expected_snap_id = snap_z.id.clone();
        ingest_quota(&store, &caller, &[], &[snap_a, snap_z]).unwrap();

        let (u_mark, q_mark) = query_silent_usage_marker(&store);
        // Must pick the lexicographically largest PK (`DESC, DESC`), proving the ORM did not
        // append an index-defeating `ASC` PK tie-breaker.
        assert_eq!(u_mark.unwrap().1, "ev-z");
        assert_eq!(q_mark.unwrap().1, expected_snap_id);
    }

    #[test]
    fn resolve_virtual_pool_agents_borrows_when_unused_and_errors_on_bad_config() {
        let store = impromptu_store::in_memory_store();
        let agents = vec![serde_json::json!({"id": "agent:w1", "model": "pool-a-high"})];
        let cfg = crate::ServerConfig::new("/tmp/nonexistent-store.db");
        let res = resolve_virtual_pool_agents(&cfg, &store, &agents, &[], None, 1_000).unwrap();
        assert!(matches!(res, std::borrow::Cow::Borrowed(_)));

        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.toml");
        std::fs::write(&bad, "[[models.virtual]]\nid = \"pool-worker\"\ncandidates = []\n")
            .unwrap();
        let bad_cfg = crate::ServerConfig::new(dir.path().join("store.db")).with_config_path(&bad);
        assert!(resolve_virtual_pool_agents(&bad_cfg, &store, &agents, &[], None, 1_000).is_err());
    }
}
