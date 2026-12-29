//! Sibling `telemetry.db` Store bridge for `quota_profiles` and `quota_snapshots` (owned by
//! `packages/telemetry/plugin.toml`) so `impromptu_models` stays decoupled from `impromptu_telemetry`
//! with zero L2-to-L2 sibling crate dependency.

use impromptu_core::state::{
    Caller, CommitOp, Filter, OrderBy, StoreBackend, StoreBackendExt, TableQuery,
};
use impromptu_core::store_table;
use crate::wire::{
    PoolHealthSignals, QuotaConstraint, QuotaProfile, QuotaSnapshot, QUOTA_SNAPSHOT_RETENTION_MS,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

const TELEMETRY_SIBLING_FILENAME: &str = "telemetry.db";
const BATCH_COMMIT_CHUNK: usize = 500;
const STORE_QUERY_PAGE_LIMIT: usize = 5_000;

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    pub(crate) struct QuotaProfileRow {
        table: "quota_profiles",
        pk: bucket_key,
        versioned: true,
        columns: {
            bucket_key: Text,
            provider: Option<Text>,
            surface: Option<Text>,
            bucket_id: Option<Text>,
            rollup_group: Option<Text>,
            display_name: Text,
            pool_kind: Text,
            sharing_scope: Text,
            stale_after_ms: Int,
            updated_ms: Int,
            errors_429_tracked: Bool,
            circuit_open_until_ms: Option<Int>,
            constraints: Json,
            health_signals: Option<Json>,
            meta: Option<Json>,
        },
        indexes: [
            idx_quota_profiles_pool(pool_kind, bucket_key),
            idx_quota_profiles_provider(provider, surface, bucket_key)
        ],
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct QuotaSnapshotRow {
        table: "quota_snapshots",
        pk: id,
        versioned: false,
        columns: {
            id: Text,
            bucket_key: Text,
            constraint_id: Text,
            ts_ms: Int,
            remaining_fraction: Option<Real>,
            remaining_units: Option<Real>,
            limit_units: Option<Real>,
            reset_at_ms: Option<Int>,
            local_mine: Option<Real>,
            account_mine: Option<Real>,
            pool_total: Option<Real>,
            errors_429: Int,
            latency_p50_ms: Option<Int>,
            payload: Json,
        },
        indexes: [
            idx_quota_snapshots_bucket_ts(bucket_key, ts_ms, id),
            idx_quota_snapshots_bucket_constraint_ts(bucket_key, constraint_id, ts_ms, id),
            idx_quota_snapshots_ts(ts_ms, id)
        ],
    }
}

fn u64_to_i64_sat(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

impl QuotaProfileRow {
    fn from_profile(profile: &QuotaProfile) -> Result<Self, String> {
        let clean = profile.clone().normalized()?;
        let constraints = serde_json::to_value(&clean.constraints).map_err(|e| e.to_string())?;
        let health_signals = clean
            .health_signals
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            bucket_key: clean.bucket_key,
            provider: (!clean.provider.is_empty()).then_some(clean.provider),
            surface: (!clean.surface.is_empty()).then_some(clean.surface),
            bucket_id: (!clean.bucket_id.is_empty()).then_some(clean.bucket_id),
            rollup_group: clean.rollup_group,
            display_name: clean.display_name,
            pool_kind: clean.pool_kind.as_str().into(),
            sharing_scope: clean.sharing_scope.as_str().into(),
            stale_after_ms: clean.stale_after_ms,
            updated_ms: clean.updated_ms,
            errors_429_tracked: clean.errors_429_tracked,
            circuit_open_until_ms: clean.circuit_open_until_ms,
            constraints,
            health_signals,
            meta: clean.meta,
        })
    }

    fn into_profile(self) -> Result<QuotaProfile, String> {
        let constraints: Vec<QuotaConstraint> =
            serde_json::from_value(self.constraints).map_err(|e| e.to_string())?;
        let health_signals: Option<PoolHealthSignals> = self
            .health_signals
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| e.to_string())?;
        let pool_kind = serde_json::from_value(Value::String(self.pool_kind))
            .map_err(|e| format!("decode quota_profile pool_kind: {e}"))?;
        let sharing_scope = serde_json::from_value(Value::String(self.sharing_scope))
            .map_err(|e| format!("decode quota_profile sharing_scope: {e}"))?;
        QuotaProfile {
            bucket_key: self.bucket_key,
            provider: self.provider.unwrap_or_default(),
            surface: self.surface.unwrap_or_default(),
            bucket_id: self.bucket_id.unwrap_or_default(),
            rollup_group: self.rollup_group,
            display_name: self.display_name,
            pool_kind,
            sharing_scope,
            stale_after_ms: self.stale_after_ms,
            updated_ms: self.updated_ms,
            errors_429_tracked: self.errors_429_tracked,
            circuit_open_until_ms: self.circuit_open_until_ms,
            constraints,
            health_signals,
            meta: self.meta,
        }
        .normalized()
    }
}

impl QuotaSnapshotRow {
    fn from_snapshot(snap: &QuotaSnapshot) -> Result<Self, String> {
        let clean = snap.clone().normalized()?;
        let payload = serde_json::to_value(&clean).map_err(|e| e.to_string())?;
        Ok(Self {
            id: clean.id,
            bucket_key: clean.bucket_key,
            constraint_id: clean.constraint_id,
            ts_ms: clean.ts_ms,
            remaining_fraction: clean.remaining_fraction,
            remaining_units: clean.remaining_units,
            limit_units: clean.limit_units,
            reset_at_ms: clean.reset_at_ms,
            local_mine: clean.local_mine,
            account_mine: clean.account_mine,
            pool_total: clean.pool_total,
            errors_429: u64_to_i64_sat(clean.errors_429),
            latency_p50_ms: clean.latency_p50_ms.map(u64_to_i64_sat),
            payload,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CatalogQuotaWriteStats {
    pub profiles_upserted: usize,
    pub snapshots_upserted: usize,
}

/// Opens sibling `telemetry.db` when `store` exposes a separate sibling backend, or returns
/// `Ok(None)` when callers should query `store` directly.
pub(crate) fn open_telemetry_sibling(
    store: &dyn StoreBackend,
) -> Result<Option<Arc<dyn StoreBackend>>, String> {
    store.open_sibling(TELEMETRY_SIBLING_FILENAME)
}

/// Resolves sibling `telemetry.db` when `store` is file-backed, or clones `store`.
pub fn telemetry_store(store: &Arc<dyn StoreBackend>) -> Result<Arc<dyn StoreBackend>, String> {
    Ok(open_telemetry_sibling(store.as_ref())?.unwrap_or_else(|| Arc::clone(store)))
}

/// Reads a `QuotaProfile` row from an already-resolved telemetry [`StoreBackend`] target without
/// running table DDL (returns `Ok(None)` when `quota_profiles` does not exist yet).
pub(crate) fn get_quota_profile_from_target(
    target: &dyn StoreBackend,
    bucket_key: &str,
) -> Result<Option<QuotaProfile>, String> {
    let bk = bucket_key.trim();
    if bk.is_empty() {
        return Ok(None);
    }
    target.try_table_get::<QuotaProfileRow>(bk)?.map(QuotaProfileRow::into_profile).transpose()
}

pub(crate) fn get_quota_profile(
    store: &dyn StoreBackend,
    bucket_key: &str,
) -> Result<Option<QuotaProfile>, String> {
    let bk = bucket_key.trim();
    if bk.is_empty() {
        return Ok(None);
    }
    let sibling = open_telemetry_sibling(store)?;
    let target = sibling.as_deref().unwrap_or(store);
    get_quota_profile_from_target(target, bk)
}

pub(crate) fn ingest_catalog_quota(
    store: &dyn StoreBackend,
    caller: &Caller,
    profiles: &[QuotaProfile],
    snapshots: &[QuotaSnapshot],
) -> Result<CatalogQuotaWriteStats, String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let sibling = open_telemetry_sibling(store)?;
    let target = sibling.as_deref().unwrap_or(store);
    target.ensure_record_table::<QuotaProfileRow>()?;
    target.ensure_record_table::<QuotaSnapshotRow>()?;

    let mut stats = CatalogQuotaWriteStats::default();
    let mut ops: Vec<CommitOp> = Vec::with_capacity(profiles.len() + snapshots.len());

    let mut dedup_profiles: HashMap<String, QuotaProfileRow> = HashMap::new();
    for p in profiles {
        let rec = QuotaProfileRow::from_profile(p)?;
        match dedup_profiles.get(&rec.bucket_key) {
            Some(prev) if prev.updated_ms > rec.updated_ms => {}
            _ => {
                dedup_profiles.insert(rec.bucket_key.clone(), rec);
            }
        }
    }
    for (_, rec) in dedup_profiles {
        let skip = target
            .try_table_get::<QuotaProfileRow>(rec.bucket_key.as_str())?
            .is_some_and(|existing| existing.updated_ms > rec.updated_ms);
        if !skip {
            ops.push(CommitOp::table_put::<QuotaProfileRow>(actor, &rec, true)?);
            stats.profiles_upserted += 1;
        }
    }

    let mut dedup_snaps: HashMap<String, QuotaSnapshotRow> = HashMap::new();
    let mut max_snap_ts: Option<i64> = None;
    for s in snapshots {
        let rec = QuotaSnapshotRow::from_snapshot(s)?;
        max_snap_ts = Some(max_snap_ts.map_or(rec.ts_ms, |prev| prev.max(rec.ts_ms)));
        dedup_snaps.insert(rec.id.clone(), rec);
    }
    for (_, rec) in dedup_snaps {
        ops.push(CommitOp::table_put::<QuotaSnapshotRow>(actor, &rec, true)?);
        stats.snapshots_upserted += 1;
    }

    for chunk in ops.chunks(BATCH_COMMIT_CHUNK) {
        target.commit_as(caller, &[], chunk).map_err(|e| e.to_string())?;
    }

    if let Some(latest_ts) = max_snap_ts {
        let cutoff = latest_ts.saturating_sub(QUOTA_SNAPSHOT_RETENTION_MS);
        if cutoff > 0 {
            loop {
                let expired = target.table_query::<QuotaSnapshotRow>(
                    TableQuery::new()
                        .filter(Filter::lt("ts_ms", cutoff))
                        .order_by(OrderBy::asc("ts_ms"))
                        .order_by(OrderBy::asc("id"))
                        .limit(STORE_QUERY_PAGE_LIMIT),
                )?;
                if expired.is_empty() {
                    break;
                }
                let batch_len = expired.len();
                let del_ops: Vec<CommitOp> = expired
                    .into_iter()
                    .map(|r| CommitOp::table_delete::<QuotaSnapshotRow>(actor, r.id, true))
                    .collect();
                target.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
                if batch_len < STORE_QUERY_PAGE_LIMIT {
                    break;
                }
            }
        }
    }

    Ok(stats)
}

/// Queries normalized `quota_profiles` (and optionally recent `quota_snapshots`) from the sibling
/// telemetry [`StoreBackend`] without running table DDL.
pub fn query_quota_profiles_and_snapshots(
    store: &dyn StoreBackend,
    provider_filter: Option<&str>,
    bucket_key_filter: Option<&str>,
    include_snapshots: bool,
    snapshot_limit: usize,
) -> Result<(Vec<QuotaProfile>, Vec<QuotaSnapshot>), String> {
    let sibling = open_telemetry_sibling(store)?;
    let target = sibling.as_deref().unwrap_or(store);
    let prov_f = provider_filter.map(str::trim).filter(|s| !s.is_empty());
    let bk_f = bucket_key_filter.map(str::trim).filter(|s| !s.is_empty());

    let mut pq = TableQuery::new().order_by(OrderBy::asc("bucket_key"));
    if let Some(bk) = bk_f {
        pq = pq.filter(Filter::eq("bucket_key", bk));
    } else if let Some(prov) = prov_f {
        pq = pq.filter(Filter::eq("provider", prov));
    }
    let raw_profiles = target.try_table_query::<QuotaProfileRow>(pq)?;
    let mut profiles = Vec::with_capacity(raw_profiles.len());
    let mut matched_buckets = std::collections::BTreeSet::new();
    for row in raw_profiles {
        let profile = row.into_profile()?;
        if prov_f.is_some_and(|p| !profile.provider.eq_ignore_ascii_case(p)) {
            continue;
        }
        if bk_f.is_some_and(|bk| profile.bucket_key != bk) {
            continue;
        }
        matched_buckets.insert(profile.bucket_key.clone());
        profiles.push(profile);
    }

    let mut snapshots = Vec::new();
    if include_snapshots && snapshot_limit > 0 {
        let mut sq = TableQuery::new()
            .order_by(OrderBy::desc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(snapshot_limit.min(STORE_QUERY_PAGE_LIMIT));
        if let Some(bk) = bk_f {
            sq = sq.filter(Filter::eq("bucket_key", bk));
        }
        let raw_snaps = target.try_table_query::<QuotaSnapshotRow>(sq)?;
        for row in raw_snaps {
            if let Some(bk) = bk_f {
                if row.bucket_key != bk {
                    continue;
                }
            } else if prov_f.is_some() && !matched_buckets.contains(&row.bucket_key) {
                continue;
            }
            if let Ok(snap) = serde_json::from_value::<QuotaSnapshot>(row.payload) {
                snapshots.push(snap);
            }
            if snapshots.len() >= snapshot_limit {
                break;
            }
        }
    }
    Ok((profiles, snapshots))
}
