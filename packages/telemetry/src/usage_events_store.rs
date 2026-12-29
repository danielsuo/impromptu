//! Store-backed persistence for canonical [`UsageEvent`], [`QuotaProfile`], and
//! [`QuotaSnapshot`] tables in sibling `telemetry.db` (`usage_events`, `quota_profiles`,
//! `quota_snapshots`) with deterministic per-attempt `event_id` idempotency and
//! precedence-ordered cross-source `dedup_key` reconciliation.

use crate::events::{
    AttributedUsageEvent, BillingScope, CallOutcome, ContextTier, CostAccounting, ModelTargetRef,
    ObservationProvenance, PoolHealthSignals, QuotaConstraint, QuotaProfile, QuotaSnapshot,
    SourceKind, TokenUsage, UsageAttribution, UsageEvent, WeightedUnits,
};
use crate::observatory_visibility::ObservatoryVisibility;
use crate::usage::CostSource;
use crate::TELEMETRY_DB_FILENAME;
use impromptu_core::agent::TokenJob;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::state::{
    Caller, CommitOp, Filter, OrderBy, Precondition, RowData, SqlVal, StoreBackend,
    StoreBackendExt, StoreRecord, TableQuery,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::Arc;

pub use impromptu_core::agent::models_wire::MAX_USAGE_QUERY_LIMIT;
pub const USAGE_EVENT_RETENTION_MS: i64 = 14 * 86_400_000;
const STORE_QUERY_PAGE_LIMIT: usize = 5000;
const PREFETCH_IN_CHUNK: usize = 400;
const BATCH_COMMIT_CHUNK: usize = 250;
const LEGACY_MIGRATION_DEDUP_TOLERANCE_MS: i64 = 5_000;

/// Resolved `telemetry.db` [`StoreBackend`] handle borrowing `store` directly (on distributed,
/// no-sibling, or already-`telemetry.db` backends) or owning the opened sibling backend.
#[derive(Clone)]
pub enum TelemetryStore<'a> {
    Borrowed(&'a dyn StoreBackend),
    Sibling(Arc<dyn StoreBackend>),
}

impl<'a> TelemetryStore<'a> {
    pub fn as_backend(&self) -> &(dyn StoreBackend + 'a) {
        match self {
            Self::Borrowed(store) => *store,
            Self::Sibling(store) => store.as_ref(),
        }
    }

    pub(crate) fn is_distinct_from(&self, primary: &dyn StoreBackend) -> bool {
        match self {
            Self::Borrowed(_) => false,
            Self::Sibling(sib) => is_distinct_sibling_backend(primary, sib.as_ref()),
        }
    }
}

impl<'a> Deref for TelemetryStore<'a> {
    type Target = dyn StoreBackend + 'a;

    fn deref(&self) -> &Self::Target {
        self.as_backend()
    }
}

impl<'a> AsRef<dyn StoreBackend + 'a> for TelemetryStore<'a> {
    fn as_ref(&self) -> &(dyn StoreBackend + 'a) {
        self.as_backend()
    }
}

/// Returns `true` iff `sibling` is provably a distinct Store backend from `primary`.
///
/// Fails closed to `false` on identical data pointers, matching paths, mismatched `Some`/`None`
/// paths, `sync_meta()` errors, blank `store_uid`s, or equal `store_uid`s (e.g. a
/// `BridgeStoreBackend` already scoped to `telemetry.db` or bridging a distributed no-sibling
/// backend, or any backend whose `open_sibling` returns itself).
pub(crate) fn is_distinct_sibling_backend(
    primary: &dyn StoreBackend,
    sibling: &dyn StoreBackend,
) -> bool {
    if std::ptr::eq(
        (primary as *const dyn StoreBackend).cast::<()>(),
        (sibling as *const dyn StoreBackend).cast::<()>(),
    ) {
        return false;
    }
    let distinct_uids = || {
        let u1 = primary.sync_meta().ok().and_then(|m| opt_trimmed(Some(&m.store_uid)));
        let u2 = sibling.sync_meta().ok().and_then(|m| opt_trimmed(Some(&m.store_uid)));
        matches!((u1, u2), (Some(a), Some(b)) if a != b)
    };
    match (primary.path(), sibling.path()) {
        (Some(p1), Some(p2)) => {
            if p1 == p2 {
                return false;
            }
            if let (Ok(c1), Ok(c2)) = (std::fs::canonicalize(p1), std::fs::canonicalize(p2)) {
                return c1 != c2;
            }
            distinct_uids()
        }
        (None, None) => distinct_uids(),
        _ => false,
    }
}

/// Resolves the sibling `telemetry.db` [`StoreBackend`] handle when supported by `store`
/// (falling back to borrowing `store` on distributed multi-writer backends or when `store` itself
/// already points to `telemetry.db`).
pub fn telemetry_store<'a>(store: &'a dyn StoreBackend) -> Result<TelemetryStore<'a>, String> {
    if store.path().and_then(|p| p.file_name()).and_then(|n| n.to_str())
        == Some(TELEMETRY_DB_FILENAME)
    {
        return Ok(TelemetryStore::Borrowed(store));
    }
    match store.open_sibling(TELEMETRY_DB_FILENAME)? {
        Some(opened) => {
            if let (Some(p1), Some(p2)) = (store.path(), opened.path()) {
                if p1 == p2 {
                    return Ok(TelemetryStore::Borrowed(store));
                }
            }
            Ok(TelemetryStore::Sibling(opened))
        }
        None => Ok(TelemetryStore::Borrowed(store)),
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    pub struct UsageEventRecord {
        table: "usage_events",
        pk: event_id,
        versioned: true,
        columns: {
            event_id: Text,
            dedup_key: Option<Text>,
            ts_ms: Int,
            source_kind: Text,
            source_id: Text,
            precedence: Int,
            host: Text,
            agent_id: Text,
            session_id: Option<Text>,
            task_id: Option<Text>,
            provider: Text,
            endpoint: Text,
            bucket_key: Text,
            rollup_group: Option<Text>,
            model: Text,
            context_tier: Text,
            http_attempts: Int,
            completed_turns: Int,
            errors_429: Int,
            errors_other: Int,
            requests_429_tracked: Int,
            input_uncached: Option<Int>,
            cache_read: Option<Int>,
            cache_write_total: Option<Int>,
            input_tool_use: Option<Int>,
            output_visible: Option<Int>,
            output_thought: Option<Int>,
            billed_usd: Option<Real>,
            shadow_usd: Option<Real>,
            latency_ms: Option<Int>,
            ttft_ms: Option<Int>,
            token_job: Option<Text>,
            store_uid: Option<Text>,
            initiating_principal: Option<Text>,
            controller_principal: Option<Text>,
            billing_scope: Option<Text>,
            payload: Json,
        },
        indexes: [
            unique idx_usage_events_dedup(dedup_key),
            idx_usage_events_ts(ts_ms, event_id),
            idx_usage_events_task(task_id, ts_ms, event_id),
            idx_usage_events_endpoint_ts(endpoint, ts_ms, event_id),
            idx_usage_events_bucket_ts(bucket_key, ts_ms, event_id),
            idx_usage_events_agent_ts(agent_id, ts_ms, event_id),
            idx_usage_events_provider_ts(provider, ts_ms, event_id),
            idx_usage_events_store_uid_ts(store_uid, ts_ms, event_id),
            idx_usage_events_billing_ts(billing_scope, ts_ms, event_id)
        ],
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    pub struct QuotaProfileRecord {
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
    pub struct QuotaSnapshotRecord {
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

impl UsageEventRecord {
    pub fn from_event(ev: &UsageEvent) -> Result<Self, String> {
        Self::from_event_with_attribution(ev, &UsageAttribution::default())
    }

    pub fn from_attributed_event(ev: &AttributedUsageEvent) -> Result<Self, String> {
        Self::from_event_with_attribution(&ev.event, &ev.attribution)
    }

    pub fn from_event_with_attribution(
        ev: &UsageEvent,
        attr: &UsageAttribution,
    ) -> Result<Self, String> {
        let clean = crate::events::normalize_usage_event(ev.clone())?;
        let clean_attr = attr.clone().normalized();
        let payload = serde_json::to_value(&clean).map_err(|e| e.to_string())?;
        let tokens = clean.tokens.as_ref();
        Ok(Self {
            event_id: clean.event_id,
            dedup_key: clean.dedup_key,
            ts_ms: clean.ts_ms,
            source_kind: clean.provenance.source_kind.as_str().into(),
            source_id: clean.provenance.source_id,
            precedence: i64::from(clean.provenance.precedence),
            host: clean.provenance.host,
            agent_id: clean.provenance.agent_id,
            session_id: clean.provenance.session_id,
            task_id: clean.provenance.task_id,
            provider: clean.target.provider,
            endpoint: clean.target.endpoint,
            bucket_key: clean.target.bucket_key,
            rollup_group: clean.target.rollup_group,
            model: clean.target.model,
            context_tier: clean.target.context_tier.as_str().into(),
            http_attempts: u64_to_i64_sat(clean.outcome.http_attempts),
            completed_turns: u64_to_i64_sat(clean.outcome.completed_turns),
            errors_429: u64_to_i64_sat(clean.outcome.errors_429),
            errors_other: u64_to_i64_sat(clean.outcome.errors_other),
            requests_429_tracked: u64_to_i64_sat(clean.outcome.requests_429_tracked),
            input_uncached: tokens.and_then(|t| t.input_uncached).map(u64_to_i64_sat),
            cache_read: tokens.and_then(|t| t.cache_read).map(u64_to_i64_sat),
            cache_write_total: tokens.and_then(|t| t.cache_write_total()).map(u64_to_i64_sat),
            input_tool_use: tokens.and_then(|t| t.input_tool_use).map(u64_to_i64_sat),
            output_visible: tokens.and_then(|t| t.output_visible).map(u64_to_i64_sat),
            output_thought: tokens.and_then(|t| t.output_thought).map(u64_to_i64_sat),
            billed_usd: clean.cost.as_ref().and_then(|c| c.billed_usd),
            shadow_usd: clean.cost.as_ref().and_then(|c| c.shadow_usd),
            latency_ms: clean.outcome.latency_ms.map(u64_to_i64_sat),
            ttft_ms: clean.outcome.ttft_ms.map(u64_to_i64_sat),
            token_job: clean.provenance.token_job.map(|j| j.as_str().to_string()),
            store_uid: clean_attr.store_uid,
            initiating_principal: clean_attr.initiating_principal,
            controller_principal: clean_attr.controller_principal,
            billing_scope: clean_attr.billing_scope.map(|b| b.as_str().to_string()),
            payload,
        })
    }

    pub fn attribution(&self) -> UsageAttribution {
        UsageAttribution {
            store_uid: self.store_uid.clone(),
            initiating_principal: self.initiating_principal.clone(),
            controller_principal: self.controller_principal.clone(),
            billing_scope: self
                .billing_scope
                .as_deref()
                .and_then(|s| BillingScope::parse(s).ok()),
        }
        .normalized()
    }

    pub fn into_event(self) -> Result<UsageEvent, String> {
        serde_json::from_value(self.payload).map_err(|e| format!("decode usage_event payload: {e}"))
    }

    pub fn into_attributed_event(self) -> Result<AttributedUsageEvent, String> {
        let attribution = self.attribution();
        let event = self.into_event()?;
        Ok(AttributedUsageEvent { event, attribution })
    }
}

impl QuotaProfileRecord {
    pub fn from_profile(profile: &QuotaProfile) -> Result<Self, String> {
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

    pub fn into_profile(self) -> Result<QuotaProfile, String> {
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

impl QuotaSnapshotRecord {
    pub fn from_snapshot(snap: &QuotaSnapshot) -> Result<Self, String> {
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

    pub fn into_snapshot(self) -> Result<QuotaSnapshot, String> {
        serde_json::from_value(self.payload)
            .map_err(|e| format!("decode quota_snapshot payload: {e}"))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestUsageStats {
    pub inserted: usize,
    pub upgraded: usize,
    pub deduped: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestQuotaStats {
    pub profiles_upserted: usize,
    pub snapshots_upserted: usize,
}

/// Drops orphaned pre-M4 quota tables (`quota_buckets`, `quota_samples`, plus any primary-`store.db`
/// copy of `quota_profiles`/`quota_snapshots` on local file-backed stores) without reading or
/// migrating legacy rows, leaving sibling `telemetry.db` and single-namespace remote/distributed
/// stores' live `quota_profiles` and `quota_snapshots` intact.
pub fn drop_legacy_quota_tables(store: &dyn StoreBackend) -> Result<(), String> {
    let _ = store.drop_table("quota_buckets")?;
    let _ = store.drop_table("quota_samples")?;
    if let Some(tpath) = crate::local_telemetry_sibling_path(store) {
        let _ = store.drop_table("quota_profiles")?;
        let _ = store.drop_table("quota_snapshots")?;
        if tpath.exists() {
            let target = telemetry_store(store)?;
            let _ = target.drop_table("quota_buckets")?;
            let _ = target.drop_table("quota_samples")?;
        }
    }
    Ok(())
}

pub fn ensure_usage_events_tables(store: &dyn StoreBackend) -> Result<(), String> {
    drop_legacy_quota_tables(store)?;
    let target = telemetry_store(store)?;
    if target.is_distinct_from(store) {
        let _ = target.drop_table("quota_buckets")?;
        let _ = target.drop_table("quota_samples")?;
    }
    target.ensure_record_table::<UsageEventRecord>()?;
    target.ensure_record_table::<QuotaProfileRecord>()?;
    target.ensure_record_table::<QuotaSnapshotRecord>()?;
    target.ensure_record_table::<crate::UsageSourceCursor>()?;
    crate::rollups_store::ensure_usage_rollup_tables(target.as_backend())?;
    Ok(())
}

pub(crate) fn record_token_sum(rec: &UsageEventRecord) -> i64 {
    rec.input_uncached
        .unwrap_or(0)
        .saturating_add(rec.cache_read.unwrap_or(0))
        .saturating_add(rec.cache_write_total.unwrap_or(0))
        .saturating_add(rec.input_tool_use.unwrap_or(0))
        .saturating_add(rec.output_visible.unwrap_or(0))
        .saturating_add(rec.output_thought.unwrap_or(0))
}

pub(crate) fn should_replace_record(
    existing: &UsageEventRecord,
    candidate: &UsageEventRecord,
) -> bool {
    candidate.precedence > existing.precedence
        || (candidate.precedence == existing.precedence
            && candidate.source_id == existing.source_id
            && record_token_sum(candidate) > record_token_sum(existing))
}

pub(crate) fn is_conflict_err_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("unique constraint failed")
        || lower.contains("already_exists")
        || lower.contains("already exists")
        || lower.contains("sqlite_busy")
        || lower.contains("database is locked")
        || lower.contains("aborted")
        || lower.contains("cas conflict")
        || lower.contains("precondition")
        || lower.contains("version mismatch")
}

/// Validates and ingests canonical [`UsageEvent`] rows into sibling `telemetry.db` (`usage_events`)
/// with deterministic `event_id` idempotency and precedence-ordered cross-source `dedup_key`
/// replacement (`LiveTurn(3) > HarnessTranscript(2) > ProviderSyncApi(1) > LegacyBackfill(0)`).
pub fn ingest_usage(
    store: &dyn StoreBackend,
    caller: &Caller,
    events: &[UsageEvent],
) -> Result<IngestUsageStats, String> {
    let wrapped: Vec<AttributedUsageEvent> =
        events.iter().cloned().map(AttributedUsageEvent::from_event).collect();
    ingest_usage_attributed(store, caller, &wrapped)
}

/// Validates and ingests attributed [`AttributedUsageEvent`] rows into sibling `telemetry.db`
/// (`usage_events`), persisting `(store_uid, initiating_principal, controller_principal,
/// billing_scope)` into both `usage_events` and transactional `usage_rollup_{1m,1h,1d}` rows.
pub fn ingest_usage_attributed(
    store: &dyn StoreBackend,
    caller: &Caller,
    events: &[AttributedUsageEvent],
) -> Result<IngestUsageStats, String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let target = telemetry_store(store)?;
    target.ensure_record_table::<UsageEventRecord>()?;
    crate::rollups_store::ensure_usage_rollup_tables(target.as_backend())?;
    if events.is_empty() {
        return Ok(IngestUsageStats::default());
    }
    crate::rollups_store::mark_or_seed_rollup_backfill_on_ingest(target.as_backend(), caller)?;

    // 1. Normalize every incoming event, stripping `dedup_key` on retry/zero-token/429 attempts.
    let mut normalized: Vec<(AttributedUsageEvent, UsageEventRecord)> =
        Vec::with_capacity(events.len());
    for ev in events {
        let clean = ev.clone().normalized()?;
        let rec = UsageEventRecord::from_attributed_event(&clean)?;
        normalized.push((clean, rec));
    }

    // 2. Deduplicate within the incoming batch by `event_id`, keeping highest precedence (or same-source token growth).
    let mut by_event_id: Vec<(AttributedUsageEvent, UsageEventRecord)> =
        Vec::with_capacity(normalized.len());
    let mut eid_pos: HashMap<String, usize> = HashMap::with_capacity(normalized.len());
    let mut stats = IngestUsageStats::default();
    for pair in normalized {
        if let Some(&idx) = eid_pos.get(&pair.1.event_id) {
            stats.deduped += 1;
            if should_replace_record(&by_event_id[idx].1, &pair.1) {
                by_event_id[idx] = pair;
            }
        } else {
            eid_pos.insert(pair.1.event_id.clone(), by_event_id.len());
            by_event_id.push(pair);
        }
    }

    // 3. Deduplicate within the incoming batch by non-null `dedup_key`, keeping highest precedence (or same-source token growth).
    let mut winners: Vec<(AttributedUsageEvent, UsageEventRecord)> =
        Vec::with_capacity(by_event_id.len());
    let mut dk_pos: HashMap<String, usize> = HashMap::new();
    for pair in by_event_id {
        if let Some(ref dk) = pair.1.dedup_key {
            if let Some(&idx) = dk_pos.get(dk) {
                stats.deduped += 1;
                if should_replace_record(&winners[idx].1, &pair.1) {
                    winners[idx] = pair;
                }
                continue;
            }
            dk_pos.insert(dk.clone(), winners.len());
        }
        winners.push(pair);
    }

    // 4. Reconcile against existing Store rows; keep delete+put pairs together in one transaction
    // alongside incremental `(1m, 1h, 1d)` rollup mutations, retrying individual records on
    // concurrent unique-key/PK TOCTOU races so concurrent callers converge deterministically.
    struct ReconcileResult {
        pres: Vec<Precondition>,
        ops: Vec<CommitOp>,
        superseded: Vec<AttributedUsageEvent>,
        inserted: bool,
        upgraded: bool,
    }

    fn reconcile_winner(
        existing_by_eid: Option<(UsageEventRecord, u64)>,
        existing_by_dk: Option<(UsageEventRecord, u64)>,
        actor: &str,
        rec: &UsageEventRecord,
    ) -> Result<ReconcileResult, String> {
        let mut pres = Vec::with_capacity(2);
        let mut ops = Vec::with_capacity(3);
        let mut superseded = Vec::with_capacity(2);
        let mut upgraded = false;
        let mut inserted = false;
        match (existing_by_eid, existing_by_dk) {
            (Some((eid_row, eid_ver)), Some((dk_row, dk_ver)))
                if eid_row.event_id != dk_row.event_id =>
            {
                let dominant = if dk_row.precedence >= eid_row.precedence {
                    &dk_row
                } else {
                    &eid_row
                };
                if should_replace_record(dominant, rec) {
                    let eid_pk = eid_row.event_id.clone();
                    let dk_pk = dk_row.event_id.clone();
                    pres.push(Precondition::TableVersion {
                        table: UsageEventRecord::SCHEMA.name.into(),
                        pk: SqlVal::Text(eid_pk),
                        expected: eid_ver,
                    });
                    pres.push(Precondition::TableVersion {
                        table: UsageEventRecord::SCHEMA.name.into(),
                        pk: SqlVal::Text(dk_pk.clone()),
                        expected: dk_ver,
                    });
                    superseded.push(dk_row.into_attributed_event()?);
                    superseded.push(eid_row.into_attributed_event()?);
                    ops.push(CommitOp::table_delete::<UsageEventRecord>(
                        actor, dk_pk, true,
                    ));
                    ops.push(CommitOp::table_put::<UsageEventRecord>(actor, rec, true)?);
                    upgraded = true;
                }
            }
            (Some((existing, ver)), _) | (None, Some((existing, ver))) => {
                if should_replace_record(&existing, rec) {
                    let existing_eid = existing.event_id.clone();
                    pres.push(Precondition::TableVersion {
                        table: UsageEventRecord::SCHEMA.name.into(),
                        pk: SqlVal::Text(existing_eid.clone()),
                        expected: ver,
                    });
                    superseded.push(existing.into_attributed_event()?);
                    if existing_eid != rec.event_id {
                        pres.push(Precondition::TableVersion {
                            table: UsageEventRecord::SCHEMA.name.into(),
                            pk: SqlVal::Text(rec.event_id.clone()),
                            expected: 0,
                        });
                        ops.push(CommitOp::table_delete::<UsageEventRecord>(
                            actor,
                            existing_eid,
                            true,
                        ));
                    }
                    ops.push(CommitOp::table_put::<UsageEventRecord>(actor, rec, true)?);
                    upgraded = true;
                }
            }
            (None, None) => {
                pres.push(Precondition::TableVersion {
                    table: UsageEventRecord::SCHEMA.name.into(),
                    pk: SqlVal::Text(rec.event_id.clone()),
                    expected: 0,
                });
                ops.push(CommitOp::table_put::<UsageEventRecord>(actor, rec, true)?);
                inserted = true;
            }
        }
        Ok(ReconcileResult {
            pres,
            ops,
            superseded,
            inserted,
            upgraded,
        })
    }

    fn build_ops_for_winner(
        target: &dyn StoreBackend,
        actor: &str,
        ev: &AttributedUsageEvent,
        rec: &UsageEventRecord,
    ) -> Result<(Vec<Precondition>, Vec<CommitOp>, bool, bool), String> {
        let existing_by_eid = target
            .try_table_get_versioned::<UsageEventRecord>(rec.event_id.as_str())?
            .map(|v| (v.record, v.version));
        let existing_by_dk = match rec.dedup_key.as_deref() {
            Some(dk) => target
                .table_query_versioned::<UsageEventRecord>(
                    TableQuery::new()
                        .filter(Filter::eq("dedup_key", dk))
                        .limit(1),
                )?
                .into_iter()
                .next()
                .map(|v| (v.record, v.version)),
            None => None,
        };
        let mut res = reconcile_winner(existing_by_eid, existing_by_dk, actor, rec)?;
        if res.ops.is_empty() {
            return Ok((res.pres, res.ops, false, false));
        }
        let mut transitions: Vec<(Option<&AttributedUsageEvent>, Option<&AttributedUsageEvent>)> =
            Vec::with_capacity(res.superseded.len() + 1);
        for old in &res.superseded {
            transitions.push((Some(old), None));
        }
        transitions.push((None, Some(ev)));
        let (rollup_pres, rollup_ops) =
            crate::rollups_store::build_attributed_rollup_commit_ops(target, actor, &transitions)?;
        res.pres.extend(rollup_pres);
        res.ops.extend(rollup_ops);
        Ok((res.pres, res.ops, res.inserted, res.upgraded))
    }

    fn commit_single_with_retry(
        target: &dyn StoreBackend,
        caller: &Caller,
        actor: &str,
        ev: &AttributedUsageEvent,
        rec: &UsageEventRecord,
    ) -> Result<(bool, bool, bool), String> {
        for attempt in 0..16 {
            let (pres, ops, inserted, upgraded) =
                build_ops_for_winner(target, actor, ev, rec)?;
            if ops.is_empty() {
                return Ok((false, false, true));
            }
            match target.commit_as(caller, &pres, &ops) {
                Ok(_) => return Ok((inserted, upgraded, false)),
                Err(e) => {
                    let msg = e.to_string();
                    if attempt < 15 && is_conflict_err_msg(&msg) {
                        std::thread::sleep(std::time::Duration::from_millis(
                            ((attempt as u64) + 1).min(5),
                        ));
                        continue;
                    }
                    return Err(msg);
                }
            }
        }
        Ok((false, false, true))
    }

    // Prefetch existing rows in bounded IN-clauses so large batches (e.g., 5k+ backfill events)
    // run ~25 queries instead of 10k+ per-row round-trips.
    let mut prefetched_by_eid: HashMap<String, (UsageEventRecord, u64)> =
        HashMap::with_capacity(winners.len());
    for chunk_recs in winners.chunks(PREFETCH_IN_CHUNK) {
        let eids: Vec<String> = chunk_recs.iter().map(|(_, r)| r.event_id.clone()).collect();
        let rows = target.table_query_versioned::<UsageEventRecord>(
            TableQuery::new()
                .filter(Filter::is_in("event_id", eids))
                .limit(PREFETCH_IN_CHUNK),
        )?;
        for row in rows {
            prefetched_by_eid.insert(row.record.event_id.clone(), (row.record, row.version));
        }
    }
    let dks: Vec<String> = winners
        .iter()
        .filter_map(|(_, r)| r.dedup_key.clone())
        .collect();
    let mut prefetched_by_dk: HashMap<String, (UsageEventRecord, u64)> =
        HashMap::with_capacity(dks.len());
    for chunk_dks in dks.chunks(PREFETCH_IN_CHUNK) {
        let rows = target.table_query_versioned::<UsageEventRecord>(
            TableQuery::new()
                .filter(Filter::is_in("dedup_key", chunk_dks.iter().cloned()))
                .limit(PREFETCH_IN_CHUNK),
        )?;
        for row in rows {
            if let Some(dk) = row.record.dedup_key.clone() {
                prefetched_by_dk.insert(dk, (row.record, row.version));
            }
        }
    }

    struct PendingWinner<'a> {
        ev: &'a AttributedUsageEvent,
        rec: &'a UsageEventRecord,
        pres: Vec<Precondition>,
        ops: Vec<CommitOp>,
        superseded: Vec<AttributedUsageEvent>,
        inserted: bool,
        upgraded: bool,
    }

    let mut pending: Vec<PendingWinner<'_>> = Vec::with_capacity(winners.len());
    for (ev, rec) in &winners {
        let eid_row = prefetched_by_eid.get(&rec.event_id).cloned();
        let dk_row = rec
            .dedup_key
            .as_deref()
            .and_then(|dk| prefetched_by_dk.get(dk))
            .cloned();
        let r = reconcile_winner(eid_row, dk_row, actor, rec)?;
        if r.ops.is_empty() {
            stats.deduped += 1;
        } else {
            pending.push(PendingWinner {
                ev,
                rec,
                pres: r.pres,
                ops: r.ops,
                superseded: r.superseded,
                inserted: r.inserted,
                upgraded: r.upgraded,
            });
        }
    }

    // Sort disjoint winners by `(minute_bucket, bucket_key, agent_id, model)` so batch chunks
    // coalesce shared `(1m, 1h, 1d)` rollup keys before calling `build_attributed_rollup_commit_ops`.
    pending.sort_by(|a, b| {
        (
            a.ev.event.ts_ms.div_euclid(60_000),
            a.ev.event.target.bucket_key.as_str(),
            a.ev.event.provenance.agent_id.as_str(),
            a.ev.event.target.model.as_str(),
        )
            .cmp(&(
                b.ev.event.ts_ms.div_euclid(60_000),
                b.ev.event.target.bucket_key.as_str(),
                b.ev.event.provenance.agent_id.as_str(),
                b.ev.event.target.model.as_str(),
            ))
    });

    let mut chunk: Vec<PendingWinner<'_>> = Vec::new();
    let mut chunk_ops_len = 0usize;
    let flush_chunk = |chunk: &mut Vec<PendingWinner<'_>>,
                       chunk_ops_len: &mut usize,
                       stats: &mut IngestUsageStats|
     -> Result<(), String> {
        if chunk.is_empty() {
            return Ok(());
        }
        let mut flat_pres: Vec<Precondition> = chunk.iter().flat_map(|p| p.pres.clone()).collect();
        let mut flat_ops: Vec<CommitOp> = chunk.iter().flat_map(|p| p.ops.clone()).collect();
        let mut transitions: Vec<(Option<&AttributedUsageEvent>, Option<&AttributedUsageEvent>)> =
            Vec::with_capacity(chunk.len() * 2);
        for p in chunk.iter() {
            for old in &p.superseded {
                transitions.push((Some(old), None));
            }
            transitions.push((None, Some(p.ev)));
        }
        let (rollup_pres, rollup_ops) =
            crate::rollups_store::build_attributed_rollup_commit_ops(target.as_backend(), actor, &transitions)?;
        flat_pres.extend(rollup_pres);
        flat_ops.extend(rollup_ops);
        match target.commit_as(caller, &flat_pres, &flat_ops) {
            Ok(_) => {
                for p in chunk.drain(..) {
                    if p.inserted {
                        stats.inserted += 1;
                    } else if p.upgraded {
                        stats.upgraded += 1;
                    }
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if !is_conflict_err_msg(&msg) {
                    return Err(msg);
                }
                for p in chunk.drain(..) {
                    let (ins, upg, ded) =
                        commit_single_with_retry(target.as_backend(), caller, actor, p.ev, p.rec)?;
                    if ins {
                        stats.inserted += 1;
                    } else if upg {
                        stats.upgraded += 1;
                    } else if ded {
                        stats.deduped += 1;
                    }
                }
            }
        }
        *chunk_ops_len = 0;
        Ok(())
    };

    const ROLLUP_CHUNK_LIMIT: usize = 250;
    for item in pending {
        let n = item.ops.len();
        if !chunk.is_empty() && (chunk_ops_len + n > ROLLUP_CHUNK_LIMIT || chunk.len() >= 250) {
            flush_chunk(&mut chunk, &mut chunk_ops_len, &mut stats)?;
        }
        chunk_ops_len += n;
        chunk.push(item);
    }
    flush_chunk(&mut chunk, &mut chunk_ops_len, &mut stats)?;

    Ok(stats)
}

/// Validates and upserts [`QuotaProfile`] and [`QuotaSnapshot`] rows into sibling `telemetry.db`.
pub fn ingest_quota(
    store: &dyn StoreBackend,
    caller: &Caller,
    profiles: &[QuotaProfile],
    snapshots: &[QuotaSnapshot],
) -> Result<IngestQuotaStats, String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let target = telemetry_store(store)?;
    target.ensure_record_table::<QuotaProfileRecord>()?;
    target.ensure_record_table::<QuotaSnapshotRecord>()?;

    let mut stats = IngestQuotaStats::default();
    let mut ops: Vec<CommitOp> = Vec::with_capacity(profiles.len() + snapshots.len());

    // Keep latest updated_ms per bucket_key inside the batch.
    let mut dedup_profiles: HashMap<String, QuotaProfileRecord> = HashMap::new();
    for p in profiles {
        let rec = QuotaProfileRecord::from_profile(p)?;
        match dedup_profiles.get(&rec.bucket_key) {
            Some(prev) if prev.updated_ms > rec.updated_ms => {}
            _ => {
                dedup_profiles.insert(rec.bucket_key.clone(), rec);
            }
        }
    }
    for (_, rec) in dedup_profiles {
        let skip = target
            .try_table_get::<QuotaProfileRecord>(rec.bucket_key.as_str())?
            .is_some_and(|existing| existing.updated_ms > rec.updated_ms);
        if !skip {
            ops.push(CommitOp::table_put::<QuotaProfileRecord>(actor, &rec, true)?);
            stats.profiles_upserted += 1;
        }
    }

    let mut dedup_snaps: HashMap<String, QuotaSnapshotRecord> = HashMap::new();
    let mut touched_constraints: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    let mut max_snap_ts: Option<i64> = None;
    for s in snapshots {
        let rec = QuotaSnapshotRecord::from_snapshot(s)?;
        touched_constraints.insert((rec.bucket_key.clone(), rec.constraint_id.clone()));
        max_snap_ts = Some(max_snap_ts.map_or(rec.ts_ms, |prev| prev.max(rec.ts_ms)));
        dedup_snaps.insert(rec.id.clone(), rec);
    }
    for (_, rec) in dedup_snaps {
        ops.push(CommitOp::table_put::<QuotaSnapshotRecord>(actor, &rec, true)?);
        stats.snapshots_upserted += 1;
    }

    for chunk in ops.chunks(BATCH_COMMIT_CHUNK) {
        target.commit_as(caller, &[], chunk).map_err(|e| e.to_string())?;
    }

    if let Some(latest_ts) = max_snap_ts {
        crate::quota_burn::enforce_quota_snapshot_retention(
            target.as_backend(),
            caller,
            actor,
            &touched_constraints,
            latest_ts,
        )?;
    }

    Ok(stats)
}

/// Filter parameters for paginated [`query_usage_events_filtered`] queries over `usage_events`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageEventQuery {
    pub since_ms: i64,
    pub until_ms: Option<i64>,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub endpoint: Option<String>,
    pub bucket_key: Option<String>,
    pub agent_id: Option<String>,
    pub model: Option<String>,
    pub limit: Option<usize>,
}

fn push_eq_opt(mut q: TableQuery, col: &str, raw: Option<&str>) -> TableQuery {
    if let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        q = q.filter(Filter::eq(col, v));
    }
    q
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanOrder {
    Asc,
    Desc,
}

#[derive(Clone, Copy)]
struct UsageScanSpec<'a> {
    q: &'a UsageEventQuery,
    order: ScanOrder,
    max_rows: Option<usize>,
}

impl UsageScanSpec<'_> {
    fn reached_limit(self, emitted: usize) -> bool {
        self.max_rows.is_some_and(|m| emitted >= m)
    }

    fn remaining_page_limit(self, emitted: usize) -> usize {
        self.max_rows
            .map_or(STORE_QUERY_PAGE_LIMIT, |m| m.saturating_sub(emitted))
            .clamp(1, STORE_QUERY_PAGE_LIMIT)
    }

    fn already_seen(self, prev: &(i64, String), row: &UsageEventRecord) -> bool {
        let cur = (row.ts_ms, row.event_id.as_str());
        let bound = (prev.0, prev.1.as_str());
        match self.order {
            ScanOrder::Asc => cur <= bound,
            ScanOrder::Desc => cur >= bound,
        }
    }
}

fn build_usage_event_page_query(
    spec: UsageScanSpec<'_>,
    cursor_ts: i64,
    eq_ts_bound_id: Option<&str>,
    page_limit: usize,
) -> TableQuery {
    let q = spec.q;
    let mut tq = TableQuery::new();
    if let Some(id) = eq_ts_bound_id {
        tq = tq.filter(Filter::eq("ts_ms", cursor_ts));
        tq = match spec.order {
            ScanOrder::Asc => tq.filter(Filter::gt("event_id", id)).order_by(OrderBy::asc("event_id")),
            ScanOrder::Desc => {
                tq.filter(Filter::lt("event_id", id)).order_by(OrderBy::desc("event_id"))
            }
        };
    } else {
        match spec.order {
            ScanOrder::Asc => {
                tq = tq
                    .filter(Filter::gte("ts_ms", cursor_ts))
                    .order_by(OrderBy::asc("ts_ms"))
                    .order_by(OrderBy::asc("event_id"));
                if let Some(until) = q.until_ms {
                    tq = tq.filter(Filter::lte("ts_ms", until));
                }
            }
            ScanOrder::Desc => {
                tq = tq
                    .filter(Filter::gte("ts_ms", q.since_ms.max(0)))
                    .order_by(OrderBy::desc("ts_ms"))
                    .order_by(OrderBy::desc("event_id"));
                if cursor_ts < i64::MAX {
                    tq = tq.filter(Filter::lte("ts_ms", cursor_ts));
                }
            }
        }
    }
    tq = tq.limit(page_limit.clamp(1, STORE_QUERY_PAGE_LIMIT));
    tq = push_eq_opt(tq, "task_id", q.task_id.as_deref());
    tq = push_eq_opt(tq, "session_id", q.session_id.as_deref());
    tq = push_eq_opt(tq, "endpoint", q.endpoint.as_deref());
    tq = push_eq_opt(tq, "bucket_key", q.bucket_key.as_deref());
    tq = push_eq_opt(tq, "agent_id", q.agent_id.as_deref());
    push_eq_opt(tq, "model", q.model.as_deref())
}

fn drain_same_ts_events<F>(
    store: &dyn StoreBackend,
    spec: UsageScanSpec<'_>,
    bound: (i64, String),
    visibility: Option<&ObservatoryVisibility>,
    emitted: &mut usize,
    on_event: &mut F,
) -> Result<(), String>
where
    F: FnMut(AttributedUsageEvent) -> Result<(), String>,
{
    let (ts, mut cursor_id) = bound;
    while !spec.reached_limit(*emitted) {
        let page_limit = spec.remaining_page_limit(*emitted);
        let page = store.table_query::<UsageEventRecord>(build_usage_event_page_query(
            spec,
            ts,
            Some(&cursor_id),
            page_limit,
        ))?;
        let plen = page.len();
        if plen == 0 {
            break;
        }
        if let Some(last) = page.last() {
            cursor_id = last.event_id.clone();
        }
        for row in page {
            if visibility.is_some_and(|v| !v.allows_usage_record(&row)) {
                continue;
            }
            on_event(row.into_attributed_event()?)?;
            *emitted += 1;
            if spec.reached_limit(*emitted) {
                break;
            }
        }
        if plen < page_limit {
            break;
        }
    }
    Ok(())
}

pub(crate) fn scan_usage_events_on_target_attributed<F>(
    target: &dyn StoreBackend,
    q: &UsageEventQuery,
    order: ScanOrder,
    max_rows: Option<usize>,
    visibility: Option<&ObservatoryVisibility>,
    mut on_event: F,
) -> Result<(), String>
where
    F: FnMut(AttributedUsageEvent) -> Result<(), String>,
{
    let since_ms = q.since_ms.max(0);
    let until_ms = q.until_ms.unwrap_or(i64::MAX);
    if since_ms > until_ms || max_rows == Some(0) {
        return Ok(());
    }
    let spec = UsageScanSpec { q, order, max_rows };
    let mut emitted = 0usize;
    let mut cursor_ts = match order {
        ScanOrder::Asc => since_ms,
        ScanOrder::Desc => until_ms,
    };
    let mut prev_key: Option<(i64, String)> = None;

    while !spec.reached_limit(emitted) && cursor_ts >= since_ms && cursor_ts <= until_ms {
        let page_limit = if prev_key.is_none() && visibility.is_none_or(|v| !v.is_shared) {
            spec.remaining_page_limit(emitted)
        } else {
            STORE_QUERY_PAGE_LIMIT
        };
        let batch = target.table_query::<UsageEventRecord>(build_usage_event_page_query(
            spec, cursor_ts, None, page_limit,
        ))?;
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch.last().map(|r| (r.ts_ms, r.event_id.clone()));
        let mut appended = 0usize;
        for row in batch {
            if prev_key.as_ref().is_some_and(|prev| spec.already_seen(prev, &row)) {
                continue;
            }
            appended += 1;
            if visibility.is_some_and(|v| !v.allows_usage_record(&row)) {
                continue;
            }
            on_event(row.into_attributed_event()?)?;
            emitted += 1;
            if spec.reached_limit(emitted) {
                break;
            }
        }
        if raw_len < page_limit || spec.reached_limit(emitted) {
            break;
        }
        let Some((last_ts, last_id)) = last_key else {
            break;
        };
        if appended == 0 {
            // Resume from `prev_key` (not `last_id`) so concurrent inserts before the cursor
            // at the same `ts_ms` can never shift the boundary and re-emit seen rows.
            let drain_bound = prev_key.take().unwrap_or((last_ts, last_id));
            let drained_ts = drain_bound.0;
            drain_same_ts_events(target, spec, drain_bound, visibility, &mut emitted, &mut on_event)?;
            let next_ts = match order {
                ScanOrder::Asc => drained_ts.checked_add(1),
                ScanOrder::Desc => drained_ts.checked_sub(1),
            };
            let Some(next) = next_ts else {
                break;
            };
            cursor_ts = next;
        } else {
            cursor_ts = last_ts;
            prev_key = Some((last_ts, last_id));
        }
    }
    Ok(())
}

/// Streams matching [`UsageEvent`] rows from sibling `telemetry.db` in ascending
/// `(ts_ms, event_id)` order via uncapped keyset pagination (never clamped to
/// [`MAX_USAGE_QUERY_LIMIT`]; honors `q.limit` only when explicitly `Some`).
pub fn scan_usage_events_filtered<F>(
    store: &dyn StoreBackend,
    q: &UsageEventQuery,
    mut on_event: F,
) -> Result<(), String>
where
    F: FnMut(UsageEvent) -> Result<(), String>,
{
    let target = telemetry_store(store)?;
    target.ensure_record_table::<UsageEventRecord>()?;
    let vis = ObservatoryVisibility::from_store(store);
    scan_usage_events_on_target_attributed(target.as_backend(), q, ScanOrder::Asc, q.limit, Some(&vis), |a| {
        on_event(a.event)
    })
}

/// Queries [`UsageEvent`] rows from sibling `telemetry.db` with keyset pagination past 5,000 rows,
/// returning the most-recent `limit` (default/max [`MAX_USAGE_QUERY_LIMIT`]) matching rows in
/// ascending `(ts_ms, event_id)` order.
///
/// Enforces Shared-Store Observatory visibility (`billing_scope = "team"` & matching `store_uid`).
pub fn query_usage_events_filtered(
    store: &dyn StoreBackend,
    q: &UsageEventQuery,
) -> Result<Vec<UsageEvent>, String> {
    let rows = query_usage_events_filtered_attributed(store, q)?;
    Ok(rows.into_iter().map(|a| a.event).collect())
}

/// Queries [`AttributedUsageEvent`] rows from sibling `telemetry.db` with Shared-Store Observatory
/// visibility filtering enforced before `limit` counting.
pub fn query_usage_events_filtered_attributed(
    store: &dyn StoreBackend,
    q: &UsageEventQuery,
) -> Result<Vec<AttributedUsageEvent>, String> {
    let target = telemetry_store(store)?;
    target.ensure_record_table::<UsageEventRecord>()?;
    let vis = ObservatoryVisibility::from_store(store);
    let target_limit = q.limit.unwrap_or(MAX_USAGE_QUERY_LIMIT).clamp(1, MAX_USAGE_QUERY_LIMIT);
    let mut out = Vec::new();
    scan_usage_events_on_target_attributed(
        target.as_backend(),
        q,
        ScanOrder::Desc,
        Some(target_limit),
        Some(&vis),
        |ev| {
            out.push(ev);
            Ok(())
        },
    )?;
    out.reverse();
    Ok(out)
}

/// Returns the subset of `candidate_keys` already persisted as [`SourceKind::LiveTurn`] rows in
/// sibling `telemetry.db`, using bounded `IN` lookups over `idx_usage_events_dedup` (zero Store
/// queries when `candidate_keys` is empty, and never capped at [`MAX_USAGE_QUERY_LIMIT`]).
pub fn query_live_turn_dedup_keys<I, S>(
    store: &dyn StoreBackend,
    candidate_keys: I,
) -> Result<HashSet<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut unique: Vec<String> = candidate_keys
        .into_iter()
        .map(|s| s.as_ref().trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if unique.is_empty() {
        return Ok(HashSet::new());
    }
    unique.sort_unstable();
    let target = telemetry_store(store)?;
    let mut matched = HashSet::new();
    for chunk in unique.chunks(PREFETCH_IN_CHUNK) {
        let rows = target.try_table_query::<UsageEventRecord>(
            TableQuery::new()
                .filter(Filter::is_in("dedup_key", chunk.iter().cloned()))
                .filter(Filter::eq("source_kind", SourceKind::LiveTurn.as_str()))
                .limit(PREFETCH_IN_CHUNK),
        )?;
        for row in rows {
            if let Some(dk) = row.dedup_key {
                matched.insert(dk);
            }
        }
    }
    Ok(matched)
}

/// Queries the most-recent `limit` [`UsageEvent`] rows from sibling `telemetry.db` in ascending
/// `(ts_ms, event_id)` order.
pub fn query_usage_events(
    store: &dyn StoreBackend,
    since_ms: i64,
    until_ms: Option<i64>,
    bucket_key: Option<&str>,
    limit: usize,
) -> Result<Vec<UsageEvent>, String> {
    query_usage_events_filtered(
        store,
        &UsageEventQuery {
            since_ms,
            until_ms,
            bucket_key: bucket_key.map(str::to_string),
            limit: Some(limit.clamp(1, MAX_USAGE_QUERY_LIMIT)),
            ..Default::default()
        },
    )
}

/// Deletes `quota_snapshots` rows strictly older than `before_ms`, returning deleted row count.
pub fn prune_quota_snapshots(
    store: &dyn StoreBackend,
    caller: &Caller,
    before_ms: i64,
) -> Result<usize, String> {
    let target = telemetry_store(store)?;
    target.ensure_record_table::<QuotaSnapshotRecord>()?;
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let mut deleted = 0usize;
    loop {
        let expired = target.table_query::<QuotaSnapshotRecord>(
            TableQuery::new()
                .filter(Filter::lt("ts_ms", before_ms))
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("id"))
                .limit(STORE_QUERY_PAGE_LIMIT),
        )?;
        if expired.is_empty() {
            break;
        }
        let batch_len = expired.len();
        let ops: Vec<CommitOp> = expired
            .into_iter()
            .map(|r| CommitOp::table_delete::<QuotaSnapshotRecord>(actor, r.id, true))
            .collect();
        target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
        deleted = deleted.saturating_add(batch_len);
        if batch_len < STORE_QUERY_PAGE_LIMIT {
            break;
        }
    }
    Ok(deleted)
}

/// Prunes [`UsageEventRecord`] rows older than `before_ms` from sibling `telemetry.db` in bounded
/// keyset pages.
pub fn prune_usage_events(store: &dyn StoreBackend, caller: &Caller, before_ms: i64) -> Result<usize, String> {
    let target = telemetry_store(store)?;
    prune_usage_events_on_target(target.as_backend(), caller, before_ms)
}

pub(crate) fn prune_usage_events_on_target(
    target: &dyn StoreBackend,
    caller: &Caller,
    before_ms: i64,
) -> Result<usize, String> {
    target.ensure_record_table::<UsageEventRecord>()?;
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let mut deleted = 0usize;
    loop {
        let expired = target.table_query::<UsageEventRecord>(
            TableQuery::new()
                .filter(Filter::lt("ts_ms", before_ms))
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("event_id"))
                .limit(STORE_QUERY_PAGE_LIMIT),
        )?;
        if expired.is_empty() {
            break;
        }
        let batch_len = expired.len();
        let ops: Vec<CommitOp> = expired
            .into_iter()
            .map(|r| CommitOp::table_delete::<UsageEventRecord>(actor, r.event_id, true))
            .collect();
        target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
        deleted += batch_len;
        if batch_len < STORE_QUERY_PAGE_LIMIT {
            break;
        }
    }
    Ok(deleted)
}

/// Fetches a single [`QuotaProfile`] row by `bucket_key` from sibling `telemetry.db`.
pub fn get_quota_profile(store: &dyn StoreBackend, bucket_key: &str) -> Result<Option<QuotaProfile>, String> {
    let bk = bucket_key.trim();
    if bk.is_empty() {
        return Ok(None);
    }
    let target = telemetry_store(store)?;
    target.ensure_record_table::<QuotaProfileRecord>()?;
    target.try_table_get::<QuotaProfileRecord>(bk)?.map(QuotaProfileRecord::into_profile).transpose()
}

/// Deletes a [`QuotaProfile`] row (if present) from sibling `telemetry.db`.
pub fn delete_quota_profile(
    store: &dyn StoreBackend,
    caller: &Caller,
    bucket_key: &str,
) -> Result<bool, String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let bk = bucket_key.trim();
    if bk.is_empty() {
        return Ok(false);
    }
    let target = telemetry_store(store)?;
    target.ensure_record_table::<QuotaProfileRecord>()?;
    if target.try_table_get::<QuotaProfileRecord>(bk)?.is_none() {
        return Ok(false);
    }
    let op = CommitOp::table_delete::<QuotaProfileRecord>(actor, bk.to_string(), true);
    target.commit_as(caller, &[], &[op]).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Queries all [`QuotaProfile`] rows from sibling `telemetry.db`.
pub fn query_quota_profiles(store: &dyn StoreBackend) -> Result<Vec<QuotaProfile>, String> {
    let target = telemetry_store(store)?;
    let rows = target.try_table_query::<QuotaProfileRecord>(
        TableQuery::new().order_by(OrderBy::asc("bucket_key")).limit(5000),
    )?;
    rows.into_iter().map(QuotaProfileRecord::into_profile).collect()
}

/// Queries all [`QuotaProfile`] rows and hydrates reset-epoch burn rate and `eta_to_exhaust_ms`
/// on every `RollingBudget` constraint from recent `quota_snapshots`.
pub fn query_quota_profiles_with_burn(
    store: &dyn StoreBackend,
    now_ms: i64,
) -> Result<Vec<QuotaProfile>, String> {
    let vis = ObservatoryVisibility::from_store(store);
    let target = telemetry_store(store)?;
    let rows = target.try_table_query::<QuotaProfileRecord>(
        TableQuery::new().order_by(OrderBy::asc("bucket_key")).limit(5000),
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut profile = row.into_profile()?;
        crate::quota_burn::hydrate_profile_burn_from_store(target.as_backend(), &mut profile, now_ms)?;
        out.push(profile);
    }
    crate::quota_burn::overlay_local_mine_from_rollups_with_visibility(
        target.as_backend(),
        &mut out,
        now_ms,
        Some(&vis),
    )?;
    Ok(out)
}

/// Queries [`QuotaSnapshot`] rows for `bucket_key` (or all buckets if `None`) ordered by `ts_ms`.
pub fn query_quota_snapshots(
    store: &dyn StoreBackend,
    bucket_key: Option<&str>,
    since_ms: i64,
    limit: usize,
) -> Result<Vec<QuotaSnapshot>, String> {
    query_quota_snapshots_filtered(store, bucket_key, None, since_ms, None, limit)
}

/// Queries [`QuotaSnapshot`] rows with optional `bucket_key`, `constraint_id`, and `until_ms`
/// filters, returning the most-recent `limit` samples in ascending `(ts_ms, id)` order.
pub fn query_quota_snapshots_filtered(
    store: &dyn StoreBackend,
    bucket_key: Option<&str>,
    constraint_id: Option<&str>,
    since_ms: i64,
    until_ms: Option<i64>,
    limit: usize,
) -> Result<Vec<QuotaSnapshot>, String> {
    let target = telemetry_store(store)?;
    query_quota_snapshots_on_target(target.as_backend(), bucket_key, constraint_id, since_ms, until_ms, limit)
}

pub(crate) fn query_quota_snapshots_on_target(
    target: &dyn StoreBackend,
    bucket_key: Option<&str>,
    constraint_id: Option<&str>,
    since_ms: i64,
    until_ms: Option<i64>,
    limit: usize,
) -> Result<Vec<QuotaSnapshot>, String> {
    let cap = limit.clamp(1, 5000);
    let mut q = TableQuery::new()
        .filter(Filter::gte("ts_ms", since_ms))
        .order_by(OrderBy::desc("ts_ms"))
        .order_by(OrderBy::desc("id"))
        .limit(cap);
    if let Some(until) = until_ms {
        q = q.filter(Filter::lte("ts_ms", until));
    }
    if let Some(bk) = bucket_key.map(str::trim).filter(|s| !s.is_empty()) {
        q = q.filter(Filter::eq("bucket_key", bk));
    }
    if let Some(cid) = constraint_id.map(str::trim).filter(|s| !s.is_empty()) {
        q = q.filter(Filter::eq("constraint_id", cid));
    }
    let mut rows = target.try_table_query::<QuotaSnapshotRecord>(q)?;
    rows.reverse();
    rows.into_iter().map(QuotaSnapshotRecord::into_snapshot).collect()
}

// ── Live turn event construction ──────────────────────────────────────────────────────────────

fn read_opt_u64_step(payload: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| {
        payload
            .get(*k)
            .or_else(|| payload.get("meta").and_then(|m| m.get(*k)))
            .or_else(|| payload.get("usage").and_then(|u| u.get(*k)))
            .or_else(|| payload.get("reply").and_then(|r| r.get(*k)))
            .or_else(|| payload.pointer("/reply/meta").and_then(|m| m.get(*k)))
            .and_then(Value::as_u64)
    })
}

pub fn read_str_step(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        payload
            .get(*k)
            .or_else(|| payload.get("meta").and_then(|m| m.get(*k)))
            .or_else(|| payload.get("usage").and_then(|u| u.get(*k)))
            .or_else(|| payload.get("reply").and_then(|r| r.get(*k)))
            .or_else(|| payload.pointer("/reply/meta").and_then(|m| m.get(*k)))
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
    })
}

fn json_obj_or_str_field(row: &Value, field: &str) -> Option<Value> {
    match row.get(field)? {
        Value::Object(m) => Some(Value::Object(m.clone())),
        Value::String(s) => serde_json::from_str::<Value>(s).ok(),
        _ => None,
    }
}

pub fn agent_model_from_row(agent_row: &Value) -> Option<String> {
    let meta = json_obj_or_str_field(agent_row, "meta");
    let spec = json_obj_or_str_field(agent_row, "spec");
    meta.as_ref()
        .and_then(|m| m["runtime_model"].as_str())
        .or_else(|| spec.as_ref().and_then(|s| s["model"].as_str()))
        .or_else(|| meta.as_ref().and_then(|m| m["model"].as_str()))
        .and_then(|s| opt_trimmed(Some(s)))
}

struct ResolvedStepMeta {
    clean_agent: String,
    model: String,
    provider: String,
    endpoint: String,
    bucket_key: String,
    http_status: Option<i64>,
    is_429: bool,
    billed_usd: Option<f64>,
    shadow_usd: Option<f64>,
    cost_source: Option<CostSource>,
    latency_ms: Option<u64>,
    ttft_ms: Option<u64>,
}

fn parse_cost_source_str(raw: &str) -> Option<CostSource> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "provider_reported" => Some(CostSource::ProviderReported),
        "estimated" => Some(CostSource::Estimated),
        "corp_internal" => Some(CostSource::CorpInternal),
        "subscription" => Some(CostSource::Subscription),
        _ => None,
    }
}

fn resolve_step_meta(
    agent_id: &str,
    model_hint: Option<&str>,
    model_row: Option<&Value>,
    agent_row: Option<&Value>,
    payload: &Value,
) -> ResolvedStepMeta {
    let clean_agent = agent_id.trim().to_string();
    let model = read_str_step(payload, &["model"])
        .or_else(|| model_hint.and_then(|s| opt_trimmed(Some(s))))
        .or_else(|| agent_row.and_then(agent_model_from_row))
        .unwrap_or_else(|| "unknown".into());

    let m_meta = model_row.and_then(|m| json_obj_or_str_field(m, "meta"));
    let m_provider = model_row
        .and_then(|m| m.get("provider").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));
    let m_surface = m_meta
        .as_ref()
        .and_then(|m| m.get("surface").and_then(Value::as_str))
        .or_else(|| model_row.and_then(|m| m.get("surface").and_then(Value::as_str)))
        .and_then(|s| opt_trimmed(Some(s)));
    let m_bucket_key = m_meta
        .as_ref()
        .and_then(|m| m.get("bucket_key").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));
    let m_bucket_id = model_row
        .and_then(|m| m.get("bucket_id").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));

    let provider = read_str_step(payload, &["provider"])
        .or(m_provider)
        .or_else(|| model.split_once(':').map(|(p, _)| p.to_string()))
        .unwrap_or_default();
    let endpoint = read_str_step(payload, &["endpoint", "surface"])
        .or(m_surface)
        .unwrap_or_else(|| provider.clone());
    let bucket_key = read_str_step(payload, &["bucket_key"])
        .or(m_bucket_key)
        .or_else(|| {
            m_bucket_id.map(|b| {
                let p = if !endpoint.is_empty() { endpoint.as_str() } else { provider.as_str() };
                if p.is_empty() {
                    b
                } else {
                    format!("{p}:{b}")
                }
            })
        })
        .unwrap_or_default();
    let err_str = payload
        .get("error")
        .filter(|v| !v.is_null())
        .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
        .unwrap_or_default();
    let err_low = err_str.to_ascii_lowercase();
    let err_kind = read_str_step(payload, &["error_kind", "throttle_reason"])
        .unwrap_or_default()
        .to_ascii_lowercase();
    let http_status = payload
        .get("http_status")
        .or_else(|| payload.get("status"))
        .or_else(|| payload.get("code"))
        .and_then(Value::as_i64);
    let is_429 = payload.get("is_429").and_then(Value::as_bool) == Some(true)
        || http_status == Some(429)
        || err_kind.contains("rate_limit")
        || err_kind.contains("quota")
        || (!err_low.is_empty()
            && ["429", "rate limit", "quota", "exhausted"].iter().any(|k| err_low.contains(k)));
    let cost_usd =
        payload.get("cost_usd").and_then(Value::as_f64).filter(|c| c.is_finite() && *c >= 0.0);
    let cost_src = payload.get("cost_source").and_then(Value::as_str).unwrap_or("");
    let cost_source = parse_cost_source_str(cost_src);
    let (billed_usd, shadow_usd) = match cost_usd {
        Some(c) if matches!(cost_src, "corp_internal" | "subscription") => (None, Some(c)),
        Some(c) => (Some(c), None),
        None => (None, None),
    };
    let latency_ms = ["ms", "latency_ms", "model_ms"].iter().find_map(|k| {
        payload
            .get(*k)
            .or_else(|| payload.get("reply").and_then(|r| r.get(*k)))
            .and_then(Value::as_u64)
    });
    let ttft_ms = read_opt_u64_step(payload, &["ttft_ms"]);
    ResolvedStepMeta {
        clean_agent,
        model,
        provider,
        endpoint,
        bucket_key,
        http_status,
        is_429,
        billed_usd,
        shadow_usd,
        cost_source,
        latency_ms,
        ttft_ms,
    }
}

/// Host/turn context passed to [`build_live_usage_event`] when persisting canonical `UsageEvent`s
/// from `step.done` or per-attempt `model.error` observations.
#[derive(Debug, Clone, Default)]
pub struct LiveEventContext<'a> {
    pub ts_ms: i64,
    pub host: &'a str,
    pub agent_id: &'a str,
    pub role: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub turn_seq: Option<u64>,
    pub model_hint: Option<&'a str>,
    pub model_row: Option<&'a Value>,
    pub agent_row: Option<&'a Value>,
    pub is_error_event: bool,
}

fn live_tokens_from_payload(payload: &Value) -> Option<TokenUsage> {
    let raw_in = read_opt_u64_step(payload, &["tokens_in", "input_tokens", "in_tok"]);
    let anthropic_uncached = payload.get("tokens_in").is_none()
        && payload.get("in_tok").is_none()
        && payload.get("input_tokens").is_some()
        && (payload.get("cache_creation").is_some()
            || payload.get("cache_creation_input_tokens").is_some()
            || payload.get("cache_read_input_tokens").is_some()
            || payload.get("ephemeral_5m_input_tokens").is_some()
            || payload.get("ephemeral_1h_input_tokens").is_some());
    let cache_creation = payload.get("cache_creation").filter(|v| v.is_object());
    let cache_read = read_opt_u64_step(
        payload,
        &["tokens_cached", "cached_tokens", "cached_tok", "cache_read_input_tokens"],
    );
    let cw_5m =
        read_opt_u64_step(payload, &["tokens_cache_write_5m", "ephemeral_5m_input_tokens"])
            .or_else(|| {
                cache_creation.and_then(|c| c.get("ephemeral_5m_input_tokens")).and_then(Value::as_u64)
            });
    let cw_1h =
        read_opt_u64_step(payload, &["tokens_cache_write_1h", "ephemeral_1h_input_tokens"])
            .or_else(|| {
                cache_creation.and_then(|c| c.get("ephemeral_1h_input_tokens")).and_then(Value::as_u64)
            });
    let cw_other = read_opt_u64_step(payload, &["tokens_cache_write_other"]).or_else(|| {
        read_opt_u64_step(payload, &["tokens_cache_write", "cache_creation_input_tokens"])
            .map(|t| t.saturating_sub(cw_5m.unwrap_or(0).saturating_add(cw_1h.unwrap_or(0))))
    });
    let tool_use = read_opt_u64_step(payload, &["tokens_tool_use", "tool_use_prompt_token_count"]);
    let input_uncached = if anthropic_uncached {
        raw_in
    } else {
        raw_in.map(|tin| {
            tin.saturating_sub(cache_read.unwrap_or(0))
                .saturating_sub(cw_5m.unwrap_or(0))
                .saturating_sub(cw_1h.unwrap_or(0))
                .saturating_sub(cw_other.unwrap_or(0))
                .saturating_sub(tool_use.unwrap_or(0))
        })
    }
    .or_else(|| {
        read_opt_u64_step(payload, &["tokens_uncached_input", "input_uncached", "prompt_eval_count"])
    });
    let output_visible =
        read_opt_u64_step(payload, &["tokens_out", "output_tokens", "out_tok", "eval_count"]);
    let output_thought =
        read_opt_u64_step(payload, &["tokens_thought", "thought_tokens", "think_tok"]);
    let tu = TokenUsage {
        input_uncached,
        cache_read,
        cache_write_5m: cw_5m,
        cache_write_1h: cw_1h,
        cache_write_other: cw_other,
        input_tool_use: tool_use,
        output_visible,
        output_thought,
        modalities: None,
    };
    tu.has_any_tokens().then_some(tu)
}

/// Builds a canonical [`UsageEvent`] for a live `model.error` attempt or completed `step.done` turn.
pub fn build_live_usage_event(ctx: &LiveEventContext<'_>, payload: &Value) -> UsageEvent {
    let meta =
        resolve_step_meta(ctx.agent_id, ctx.model_hint, ctx.model_row, ctx.agent_row, payload);
    let attempt_seq = payload
        .get("attempt_idx")
        .or_else(|| payload.get("attempt"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let turn_seq = ctx.turn_seq.or_else(|| payload.get("turn").and_then(Value::as_u64));
    let step_seq = payload.get("step").and_then(Value::as_u64);
    let provider_request_id =
        read_str_step(payload, &["provider_request_id", "request_id", "x_request_id"]);

    let tokens = if ctx.is_error_event { None } else { live_tokens_from_payload(payload) };
    let weighted_units = payload
        .get("weighted_units")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|value| WeightedUnits {
            unit: read_str_step(payload, &["quota_unit"]).unwrap_or_else(|| "units".into()),
            value,
        });
    let cost = if !ctx.is_error_event
        && (meta.billed_usd.is_some()
            || meta.shadow_usd.is_some()
            || weighted_units.is_some()
            || meta.cost_source.is_some())
    {
        Some(CostAccounting {
            billed_usd: meta.billed_usd,
            shadow_usd: meta.shadow_usd,
            weighted_units,
            cost_source: meta.cost_source,
        })
    } else {
        None
    };

    let is_retry_attempt =
        payload.get("is_retry").and_then(Value::as_bool) == Some(true) || attempt_seq > 0;
    let http_status_u16 =
        meta.http_status.or_else(|| meta.is_429.then_some(429)).and_then(|s| u16::try_from(s).ok());
    let outcome = if ctx.is_error_event {
        CallOutcome {
            http_attempts: 1,
            completed_turns: 0,
            errors_429: u64::from(meta.is_429),
            errors_other: u64::from(!meta.is_429),
            requests_429_tracked: 1,
            latency_ms: meta.latency_ms,
            ttft_ms: None,
            http_status: http_status_u16,
            throttle_reason: read_str_step(payload, &["throttle_reason", "error_kind"]),
            retry_after_ms: read_opt_u64_step(payload, &["retry_after_ms"]),
            attempt_idx: attempt_seq,
            is_retry: is_retry_attempt,
        }
    } else {
        CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            errors_429: 0,
            errors_other: 0,
            requests_429_tracked: 1,
            latency_ms: meta.latency_ms,
            ttft_ms: meta.ttft_ms,
            http_status: http_status_u16,
            throttle_reason: None,
            retry_after_ms: None,
            attempt_idx: attempt_seq,
            is_retry: is_retry_attempt,
        }
    };

    let dedup_key = if ctx.is_error_event {
        None
    } else {
        read_str_step(payload, &["dedup_key", "turn_call_id"])
            .or_else(|| {
                provider_request_id.as_deref().map(|id| format!("{}:{}", meta.provider, id))
            })
            .or_else(|| {
                ctx.session_id.and_then(|s| opt_trimmed(Some(s))).map(|tid| {
                    format!("turn:{tid}:{}:{}", turn_seq.unwrap_or(0), step_seq.unwrap_or(0))
                })
            })
    };

    let tier_cutoff_tokens = read_opt_u64_step(payload, &["tier_cutoff_tokens"]).or_else(|| {
        ctx.model_row
            .and_then(|r| r.get("meta"))
            .and_then(|m| m.get("tier_cutoff_tokens"))
            .and_then(Value::as_u64)
            .filter(|&v| v > 0)
    });
    let context_tier =
        match (tier_cutoff_tokens, tokens.as_ref().and_then(TokenUsage::context_tier_input)) {
            (Some(cutoff), Some(n)) => {
                if n > cutoff {
                    ContextTier::Long
                } else {
                    ContextTier::Standard
                }
            }
            _ => ContextTier::Unknown,
        };

    let token_job = read_str_step(payload, &["token_job"])
        .and_then(|s| TokenJob::parse(&s).ok())
        .or_else(|| {
            ctx.agent_row
                .and_then(|row| json_obj_or_str_field(row, "spec"))
                .and_then(|spec| spec.get("token_job").and_then(Value::as_str).map(str::to_string))
                .and_then(|s| TokenJob::parse(&s).ok())
        })
        .or_else(|| {
            Some(TokenJob::infer_from_role_or_agent(
                ctx.role,
                Some(&meta.clean_agent),
            ))
        });

    UsageEvent {
        event_id: String::new(),
        dedup_key,
        ts_ms: ctx.ts_ms,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: SourceKind::LiveTurn.default_precedence(),
            host: ctx.host.trim().to_string(),
            agent_id: meta.clean_agent,
            harness: read_str_step(payload, &["harness"]),
            role: ctx.role.and_then(|s| opt_trimmed(Some(s))),
            token_job,
            session_id: ctx
                .session_id
                .and_then(|s| opt_trimmed(Some(s)))
                .or_else(|| read_str_step(payload, &["session_id", "trace_id"])),
            task_id: ctx
                .task_id
                .and_then(|s| opt_trimmed(Some(s)))
                .or_else(|| read_str_step(payload, &["task_id"])),
            turn_seq,
            step_seq,
            attempt_seq,
            file_path_or_id: None,
            line_or_offset: None,
            provider_request_id,
        },
        target: ModelTargetRef {
            provider: meta.provider,
            endpoint: meta.endpoint,
            bucket_key: meta.bucket_key,
            rollup_group: read_str_step(payload, &["rollup_group"]),
            model: meta.model,
            context_tier,
            tier_cutoff_tokens,
            service_tier: read_str_step(payload, &["service_tier"]),
        },
        tokens,
        cost,
        outcome,
    }
}

/// Builds an [`AttributedUsageEvent`] from live turn metadata and host-trusted multi-user
/// attribution context without backfilling missing attribution fields from `payload`.
pub fn build_live_usage_event_attributed(
    ctx: &LiveEventContext<'_>,
    attr: &UsageAttribution,
    payload: &Value,
) -> AttributedUsageEvent {
    let event = build_live_usage_event(ctx, payload);
    AttributedUsageEvent::with_attribution(event, attr.clone())
}

// ── Offline legacy `usage` table migration ────────────────────────────────────────────────────

#[derive(Default)]
struct LegacyUsageRow {
    id: String,
    ts_ms: i64,
    agent_id: String,
    provider: String,
    endpoint: String,
    bucket_key: String,
    model: String,
    requests: i64,
    tokens_in: i64,
    tokens_cached: i64,
    tokens_cache_write: i64,
    tokens_out: i64,
    tokens_thought: i64,
    weighted_units: Option<f64>,
    billed_usd: Option<f64>,
    shadow_usd: Option<f64>,
    latency_ms: Option<i64>,
    http_status: Option<i64>,
    errors_429: i64,
    source: String,
}

impl LegacyUsageRow {
    fn from_row(row: &RowData) -> Self {
        let get_str = |k: &str| match row.columns.get(k) {
            Some(SqlVal::Text(s)) => s.clone(),
            _ => String::new(),
        };
        let get_i64 = |k: &str| match row.columns.get(k) {
            Some(SqlVal::Int(v)) => *v,
            Some(SqlVal::Real(v)) => *v as i64,
            _ => 0,
        };
        let get_opt_i64 = |k: &str| match row.columns.get(k) {
            Some(SqlVal::Int(v)) => Some(*v),
            Some(SqlVal::Real(v)) => Some(*v as i64),
            _ => None,
        };
        let get_opt_f64 = |k: &str| match row.columns.get(k) {
            Some(SqlVal::Real(v)) => Some(*v),
            Some(SqlVal::Int(v)) => Some(*v as f64),
            _ => None,
        };
        Self {
            id: get_str("id"),
            ts_ms: get_i64("ts_ms"),
            agent_id: get_str("agent_id"),
            provider: get_str("provider"),
            endpoint: get_str("endpoint"),
            bucket_key: get_str("bucket_key"),
            model: get_str("model"),
            requests: get_i64("requests"),
            tokens_in: get_i64("tokens_in"),
            tokens_cached: get_i64("tokens_cached"),
            tokens_cache_write: get_i64("tokens_cache_write"),
            tokens_out: get_i64("tokens_out"),
            tokens_thought: get_i64("tokens_thought"),
            weighted_units: get_opt_f64("weighted_units"),
            billed_usd: get_opt_f64("billed_usd"),
            shadow_usd: get_opt_f64("shadow_usd"),
            latency_ms: get_opt_i64("latency_ms"),
            http_status: get_opt_i64("http_status"),
            errors_429: get_i64("errors_429"),
            source: get_str("source"),
        }
    }
}

fn legacy_bare_model(raw: &str) -> &str {
    raw.split_once(':').map_or(raw, |(_, rest)| rest)
}

fn legacy_event_id(legacy_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"legacy_usage_v1|");
    h.update(legacy_id.as_bytes());
    let digest = h.finalize();
    format!("leg-{}", hex::encode(&digest[..16]))
}

fn legacy_row_to_event(row: &LegacyUsageRow) -> UsageEvent {
    let tokens_in_raw = u64::try_from(row.tokens_in.max(0)).unwrap_or(0);
    let cache_read = u64::try_from(row.tokens_cached.max(0)).unwrap_or(0);
    let cache_write_other = u64::try_from(row.tokens_cache_write.max(0)).unwrap_or(0);
    let output_visible = u64::try_from(row.tokens_out.max(0)).unwrap_or(0);
    let output_thought = u64::try_from(row.tokens_thought.max(0)).unwrap_or(0);
    let input_uncached = tokens_in_raw.saturating_sub(cache_read).saturating_sub(cache_write_other);
    let tu = TokenUsage {
        input_uncached: (tokens_in_raw > 0).then_some(input_uncached),
        cache_read: (cache_read > 0).then_some(cache_read),
        cache_write_5m: None,
        cache_write_1h: None,
        cache_write_other: (cache_write_other > 0).then_some(cache_write_other),
        input_tool_use: None,
        output_visible: (output_visible > 0).then_some(output_visible),
        output_thought: (output_thought > 0).then_some(output_thought),
        modalities: None,
    };
    let tokens = tu.has_any_tokens().then_some(tu);

    let weighted_units = row
        .weighted_units
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|value| WeightedUnits { unit: "units".into(), value });
    let billed_usd = row.billed_usd.filter(|v| v.is_finite() && *v >= 0.0);
    let shadow_usd = row.shadow_usd.filter(|v| v.is_finite() && *v >= 0.0);
    let cost = (billed_usd.is_some() || shadow_usd.is_some() || weighted_units.is_some())
        .then_some(CostAccounting { billed_usd, shadow_usd, weighted_units, cost_source: None });

    let reqs = u64::try_from(row.requests.max(0)).unwrap_or(0);
    let err429 = u64::try_from(row.errors_429.max(0)).unwrap_or(0);
    let is_collector = row.source == "collector_1m" || row.id.starts_with("collector_1m:");
    let requests_429_tracked = if is_collector { reqs } else { u64::from(reqs > 0 || err429 > 0) };
    let completed_turns = if err429 > 0 && tokens.is_none() {
        0
    } else {
        reqs.saturating_sub(err429).max(u64::from(tokens.is_some()))
    };

    UsageEvent {
        event_id: legacy_event_id(&row.id),
        dedup_key: None,
        ts_ms: row.ts_ms.max(0),
        provenance: ObservationProvenance {
            source_kind: SourceKind::LegacyBackfill,
            source_id: if row.source.trim().is_empty() {
                "legacy".into()
            } else {
                row.source.trim().to_string()
            },
            precedence: SourceKind::LegacyBackfill.default_precedence(),
            host: String::new(),
            agent_id: row.agent_id.trim().to_string(),
            harness: None,
            role: None,
            token_job: None,
            session_id: None,
            task_id: None,
            turn_seq: None,
            step_seq: None,
            attempt_seq: 0,
            file_path_or_id: Some(row.id.clone()),
            line_or_offset: None,
            provider_request_id: None,
        },
        target: ModelTargetRef {
            provider: row.provider.trim().to_string(),
            endpoint: row.endpoint.trim().to_string(),
            bucket_key: row.bucket_key.trim().to_string(),
            rollup_group: None,
            model: if row.model.trim().is_empty() {
                "unknown".into()
            } else {
                row.model.trim().to_string()
            },
            context_tier: ContextTier::Unknown,
            tier_cutoff_tokens: None,
            service_tier: None,
        },
        tokens: {
            let _ = &tokens;
            tokens.clone()
        },
        cost,
        outcome: CallOutcome {
            http_attempts: reqs.max(err429).max(u64::from(tokens.is_some())),
            completed_turns,
            errors_429: err429,
            errors_other: 0,
            requests_429_tracked,
            latency_ms: row
                .latency_ms
                .and_then(|v| (v >= 0).then(|| u64::try_from(v).unwrap_or(u64::MAX))),
            ttft_ms: None,
            http_status: row.http_status.and_then(|v| u16::try_from(v).ok()),
            throttle_reason: None,
            retry_after_ms: None,
            attempt_idx: 0,
            is_retry: false,
        },
    }
}

fn migrate_legacy_usage_table_on(
    src: &dyn StoreBackend,
    dst: &dyn StoreBackend,
    caller: &Caller,
) -> Result<usize, String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    if src.raw_table_query("usage", TableQuery::new().limit(1))?.is_empty() {
        return Ok(0);
    }

    dst.ensure_record_table::<UsageEventRecord>()?;
    let mut existing_events = Vec::new();
    let mut cursor_ts = 0i64;
    let mut prev_eid: Option<(i64, String)> = None;
    loop {
        let batch = dst.table_query::<UsageEventRecord>(
            TableQuery::new()
                .filter(Filter::gte("ts_ms", cursor_ts))
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("event_id"))
                .limit(STORE_QUERY_PAGE_LIMIT),
        )?;
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch.last().map(|r| (r.ts_ms, r.event_id.clone()));
        for row in batch {
            if prev_eid
                .as_ref()
                .is_some_and(|(pt, pid)| (row.ts_ms, row.event_id.as_str()) <= (*pt, pid.as_str()))
            {
                continue;
            }
            existing_events.push(row);
        }
        if raw_len < STORE_QUERY_PAGE_LIMIT {
            break;
        }
        let Some((lts, lid)) = last_key else { break };
        cursor_ts = lts;
        prev_eid = Some((lts, lid));
    }

    // Track non-legacy token-bearing events for strict offline fuzzy dedup (only `tokens > 0`, never 0-token/429).
    let mut live_token_slots: Vec<(i64, String, String, i64, i64, bool)> = Vec::new();
    let mut live_minute_slots: HashSet<(i64, String, String)> = HashSet::new();
    for ev in &existing_events {
        if ev.source_kind == SourceKind::LegacyBackfill.as_str() {
            continue;
        }
        let bare = legacy_bare_model(&ev.model).to_string();
        live_minute_slots.insert((ev.ts_ms.div_euclid(60_000), ev.agent_id.clone(), bare.clone()));
        let tin = ev
            .input_uncached
            .unwrap_or(0)
            .saturating_add(ev.cache_read.unwrap_or(0))
            .saturating_add(ev.cache_write_total.unwrap_or(0))
            .saturating_add(ev.input_tool_use.unwrap_or(0));
        let tout = ev.output_visible.unwrap_or(0);
        if tin > 0 || tout > 0 {
            live_token_slots.push((ev.ts_ms, ev.agent_id.clone(), bare, tin, tout, false));
        }
    }

    let mut migrated = 0usize;
    let mut cursor: Option<(i64, String)> = None;
    loop {
        let mut q = TableQuery::new()
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(BATCH_COMMIT_CHUNK);
        if let Some((cts, _)) = cursor.as_ref() {
            q = q.filter(Filter::gte("ts_ms", *cts));
        }
        let raw: Vec<LegacyUsageRow> =
            src.raw_table_query("usage", q)?.iter().map(LegacyUsageRow::from_row).collect();
        if raw.is_empty() {
            break;
        }
        let raw_len = raw.len();
        let last_key = raw.last().map(|r| (r.ts_ms, r.id.clone()));
        let mut page: Vec<LegacyUsageRow> = raw
            .into_iter()
            .filter(|r| {
                cursor
                    .as_ref()
                    .is_none_or(|(cts, cid)| (r.ts_ms, r.id.as_str()) > (*cts, cid.as_str()))
            })
            .collect();
        if page.is_empty() {
            let Some((cts, _)) = last_key else { break };
            let cur_cid =
                cursor.as_ref().filter(|(t, _)| *t == cts).map(|(_, id)| id.as_str()).unwrap_or("");
            page = src
                .raw_table_query(
                    "usage",
                    TableQuery::new()
                        .filter(Filter::eq("ts_ms", cts))
                        .filter(Filter::gt("id", cur_cid))
                        .order_by(OrderBy::asc("id"))
                        .limit(BATCH_COMMIT_CHUNK),
                )?
                .iter()
                .map(LegacyUsageRow::from_row)
                .collect();
            if page.is_empty() {
                cursor = Some((cts.saturating_add(1), String::new()));
                continue;
            }
            let next_id = page.last().map(|r| r.id.clone()).unwrap_or_default();
            cursor = Some((cts, next_id));
        } else {
            cursor = page.last().map(|r| (r.ts_ms, r.id.clone()));
        }

        let mut events_to_ingest = Vec::with_capacity(page.len());
        for row in &page {
            let is_collector = row.source == "collector_1m" || row.id.starts_with("collector_1m:");
            let bare = legacy_bare_model(&row.model);
            if is_collector
                && row.errors_429 == 0
                && live_minute_slots.contains(&(
                    row.ts_ms.div_euclid(60_000),
                    row.agent_id.clone(),
                    bare.to_string(),
                ))
            {
                continue;
            }
            // Fuzzy deduplication is strictly bounded to offline migration of historical ID-less
            // rows with `tokens > 0` (never zero-token / 429 rows).
            let has_tokens = row.tokens_in > 0 || row.tokens_out > 0;
            if has_tokens && !is_collector {
                let matched = live_token_slots
                    .iter_mut()
                    .filter(|(ts, ag, m, tin, tout, used)| {
                        !*used
                            && *ag == row.agent_id
                            && m == bare
                            && *tin == row.tokens_in
                            && *tout == row.tokens_out
                            && (*ts - row.ts_ms).abs() <= LEGACY_MIGRATION_DEDUP_TOLERANCE_MS
                    })
                    .min_by_key(|(ts, ..)| (*ts - row.ts_ms).abs());
                if let Some(slot) = matched {
                    slot.5 = true;
                    continue;
                }
            }
            events_to_ingest.push(legacy_row_to_event(row));
        }

        if !events_to_ingest.is_empty() {
            let st = ingest_usage(dst, caller, &events_to_ingest)?;
            migrated += st.inserted + st.upgraded;
        }
        let del_ops: Vec<CommitOp> = page
            .iter()
            .map(|r| CommitOp::TableDelete {
                table: "usage".into(),
                pk: SqlVal::Text(r.id.clone()),
                actor: actor.into(),
                silent: true,
            })
            .collect();
        src.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
        if raw_len < BATCH_COMMIT_CHUNK && cursor.as_ref().is_none_or(|(_, id)| id.is_empty()) {
            break;
        }
    }
    if src.raw_table_query("usage", TableQuery::new().limit(1))?.is_empty() {
        let _ = src.drop_table("usage")?;
    }
    Ok(migrated)
}

/// Idempotently migrates legacy `usage` rows (from primary `store` and/or sibling `telemetry.db`)
/// into canonical `usage_events` (`SourceKind::LegacyBackfill`, `precedence = 0`), deleting copied
/// rows and dropping empty legacy `usage` tables. Zero DDL is executed when no legacy `usage`
/// table exists.
pub fn migrate_legacy_usage_to_events(store: &dyn StoreBackend, caller: &Caller) -> Result<usize, String> {
    let tel_path = crate::local_telemetry_sibling_path(store);
    let has_primary_legacy =
        !store.raw_table_query("usage", TableQuery::new().limit(1))?.is_empty();
    let has_tel_file = tel_path.as_ref().is_some_and(|p| p.exists());
    if !has_primary_legacy && !has_tel_file {
        return Ok(0);
    }
    let target = telemetry_store(store)?;
    let distinct_target = target.is_distinct_from(store);
    let mut migrated = 0usize;
    if has_primary_legacy && distinct_target {
        migrated += migrate_legacy_usage_table_on(store, target.as_backend(), caller)?;
    }
    if has_tel_file || !distinct_target {
        migrated +=
            migrate_legacy_usage_table_on(target.as_backend(), target.as_backend(), caller)?;
    }
    Ok(migrated)
}
