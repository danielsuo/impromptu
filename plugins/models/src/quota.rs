//! Typed `Model.meta` helpers, `quota_buckets`, and `quota_samples` ORM tables (`plugins/models`).

use impromptu_host::config::{redact_json, redact_secrets};

const TELEMETRY_DB_FILENAME: &str = "telemetry.db";
use impromptu_store::{
    store_table, Caller, CommitOp, Filter, OrderBy, Store, StoreRecord, TableQuery, VersionedRow,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const QUOTA_SAMPLE_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const MAX_QUOTA_SAMPLES_PER_BUCKET: usize = 1500;
pub const MAX_QUOTA_QUERY_LIMIT: usize = 100_000;
const PRUNE_BATCH_LIMIT: usize = 5000;
const STORE_QUERY_PAGE_LIMIT: usize = 5000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProbe {
    pub target: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probed_at_ms: Option<i64>,
}

impl ModelProbe {
    pub fn redacted(mut self) -> Self {
        self.detail = self.detail.map(|d| redact_secrets(&d));
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelEndpoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backing_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serving_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ModelEndpoint {
    pub fn redacted(mut self) -> Self {
        self.url = self.url.map(|s| redact_secrets(&s));
        self.project = self.project.map(|s| redact_secrets(&s));
        self.target_id = self.target_id.map(|s| redact_secrets(&s));
        self.backing_model = self.backing_model.map(|s| redact_secrets(&s));
        self.serving_path = self.serving_path.map(|s| redact_secrets(&s));
        self.config_path = self.config_path.map(|s| redact_secrets(&s));
        self.config_url = self.config_url.map(|s| redact_secrets(&s));
        self.detail = self.detail.map(|s| redact_secrets(&s));
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rewrites: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dropped_from: Vec<String>,
    pub in_config: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_shorthand: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_weights: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub probes: Vec<ModelProbe>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<ModelEndpoint>,
}

const MODEL_META_KEYS: &[&str] = &[
    "bucket_key",
    "surface",
    "aliases",
    "rewrites",
    "dropped_from",
    "in_config",
    "cost_summary",
    "cost_shorthand",
    "cost_weights",
    "probes",
    "endpoints",
];

impl ModelMeta {
    pub fn from_value(v: &Value) -> Self {
        serde_json::from_value::<Self>(v.clone()).unwrap_or_default()
    }

    pub fn redacted(mut self) -> Self {
        self.cost_summary = self.cost_summary.map(|s| redact_secrets(&s));
        self.cost_shorthand = self.cost_shorthand.map(|s| redact_secrets(&s));
        self.cost_weights = self.cost_weights.map(|v| redact_json(&v));
        self.probes = self.probes.into_iter().map(ModelProbe::redacted).collect();
        self.endpoints = self.endpoints.into_iter().map(ModelEndpoint::redacted).collect();
        self
    }

    pub fn merge_into(&self, target: &mut Value) {
        if !target.is_object() {
            *target = json!({});
        }
        let clean = self.clone().redacted();
        let serialized = serde_json::to_value(&clean).unwrap_or_else(|_| json!({}));
        let Some(dst) = target.as_object_mut() else {
            return;
        };
        for key in MODEL_META_KEYS {
            dst.remove(*key);
        }
        if let Value::Object(src) = serialized {
            for (k, v) in src {
                dst.insert(k, v);
            }
        }
        *target = redact_json(&Value::Object(std::mem::take(dst)));
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    pub struct QuotaBucket {
        table: "quota_buckets",
        pk: bucket_key,
        versioned: true,
        columns: {
            #[serde(default)] bucket_key: Text,
            #[serde(default)] provider: Text,
            #[serde(default)] surface: Text,
            #[serde(default, skip_serializing_if = "Option::is_none")] rollup_group: Option<Text>,
            #[serde(default)] bucket_id: Text,
            #[serde(default)] display_name: Text,
            #[serde(default)] sharing_scope: Text,
            #[serde(default, skip_serializing_if = "Option::is_none")] capacity: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] capacity_unit: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] window: Option<Text>,
            #[serde(default)] no_limit: Bool,
            #[serde(default, skip_serializing_if = "Option::is_none")] remaining_fraction: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] remaining_units_est: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] reset_time_ms: Option<Int>,
            #[serde(default, skip_serializing_if = "Option::is_none")] burn_pct_per_hr: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] delta_pct: Option<Real>,
            #[serde(default)] meta: Json,
            #[serde(default)] updated_ms: Int,
        },
        indexes: [
            idx_quota_buckets_provider(provider, surface),
        ],
    }
}

impl QuotaBucket {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.bucket_key = self.bucket_key.trim().to_string();
        if self.bucket_key.is_empty() {
            return Err("quota bucket_key must not be empty".into());
        }
        self.provider = self.provider.trim().to_string();
        if self.provider.is_empty() {
            self.provider = "default".into();
        }
        self.surface = self.surface.trim().to_string();
        self.rollup_group = self
            .rollup_group
            .take()
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty());
        self.bucket_id = self.bucket_id.trim().to_string();
        if self.bucket_id.is_empty() {
            self.bucket_id = self.bucket_key.clone();
        }
        self.display_name = self.display_name.trim().to_string();
        if self.display_name.is_empty() {
            self.display_name = self.bucket_id.clone();
        }
        self.sharing_scope = self.sharing_scope.trim().to_ascii_lowercase();
        if self.sharing_scope.is_empty() {
            self.sharing_scope = if self.no_limit {
                "unthrottled".into()
            } else {
                "isolated".into()
            };
        }
        for (name, val) in [
            ("capacity", self.capacity),
            ("remaining_fraction", self.remaining_fraction),
            ("remaining_units_est", self.remaining_units_est),
            ("burn_pct_per_hr", self.burn_pct_per_hr),
            ("delta_pct", self.delta_pct),
        ] {
            if val.is_some_and(|v| !v.is_finite()) {
                return Err(format!("quota_bucket '{name}' must be finite"));
            }
        }
        if self.capacity.is_some_and(|c| c < 0.0) {
            return Err("quota_bucket 'capacity' must be non-negative".into());
        }
        if self.remaining_units_est.is_some_and(|r| r < 0.0) {
            return Err("quota_bucket 'remaining_units_est' must be non-negative".into());
        }
        self.remaining_fraction = self.remaining_fraction.map(|f| f.clamp(0.0, 1.0));
        if self.remaining_units_est.is_none() && !self.no_limit {
            self.remaining_units_est = self
                .capacity
                .zip(self.remaining_fraction)
                .map(|(c, f)| (c * f).round());
        }
        self.meta = if self.meta.is_object() {
            redact_json(&self.meta)
        } else {
            Value::Object(Map::new())
        };
        Ok(self)
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    pub struct QuotaSample {
        table: "quota_samples",
        pk: id,
        versioned: false,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] bucket_key: Text,
            #[serde(default)] ts_ms: Int,
            #[serde(default, skip_serializing_if = "Option::is_none")] remaining_fraction: Option<Real>,
            #[serde(default)] tokens_in: Int,
            #[serde(default)] tokens_cached: Int,
            #[serde(default)] tokens_out: Int,
            #[serde(default)] tokens_thought: Int,
            #[serde(default)] requests: Int,
            #[serde(default)] errors_429: Int,
            #[serde(default, skip_serializing_if = "Option::is_none")] latency_p50_ms: Option<Real>,
        },
        indexes: [
            idx_quota_samples_bucket_ts(bucket_key, ts_ms),
            idx_quota_samples_ts(ts_ms),
        ],
    }
}

impl QuotaSample {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.bucket_key = self.bucket_key.trim().to_string();
        if self.bucket_key.is_empty() {
            return Err("quota_sample bucket_key must not be empty".into());
        }
        if self.remaining_fraction.is_some_and(|f| !f.is_finite()) {
            return Err("quota_sample remaining_fraction must be finite".into());
        }
        if self
            .latency_p50_ms
            .is_some_and(|l| !l.is_finite() || l < 0.0)
        {
            return Err("quota_sample latency_p50_ms must be finite and non-negative".into());
        }
        self.remaining_fraction = self.remaining_fraction.map(|f| f.clamp(0.0, 1.0));
        self.tokens_in = self.tokens_in.max(0);
        self.tokens_cached = self.tokens_cached.max(0);
        self.tokens_out = self.tokens_out.max(0);
        self.tokens_thought = self.tokens_thought.max(0);
        self.requests = self.requests.max(0);
        self.errors_429 = self.errors_429.max(0);
        self.id = self.id.trim().to_string();
        if self.id.is_empty() {
            self.id = format!("{}:{}", self.bucket_key, self.ts_ms);
        }
        Ok(self)
    }
}

/// Resolves the sibling `telemetry.db` [`Store`] handle when supported by `store`'s backend
/// (falling back to `store.clone()` on distributed multi-writer backends or when `store` itself
/// already points to `telemetry.db`).
pub fn telemetry_store(store: &Store) -> Result<Store, String> {
    if store
        .path()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some(TELEMETRY_DB_FILENAME)
    {
        return Ok(store.clone());
    }
    Ok(store.open_sibling(TELEMETRY_DB_FILENAME)?.unwrap_or_else(|| store.clone()))
}

fn ensure_quota_tables_on(target: &Store) -> Result<(), String> {
    target.ensure_record_table::<QuotaBucket>()?;
    target.ensure_record_table::<QuotaSample>()
}

pub fn ensure_quota_tables(store: &Store) -> Result<(), String> {
    ensure_quota_tables_on(&telemetry_store(store)?)
}

pub fn upsert_quota_bucket(
    store: &Store,
    caller: &Caller,
    bucket: QuotaBucket,
) -> Result<VersionedRow<QuotaBucket>, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let clean = bucket.normalized()?;
    let pk = clean.bucket_key.clone();
    target.table_upsert_cas::<QuotaBucket>(caller, pk, None, false, |_| Ok(clean))
}

pub fn list_quota_buckets(store: &Store) -> Result<Vec<VersionedRow<QuotaBucket>>, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let mut rows = target.table_query_versioned::<QuotaBucket>(TableQuery::new().limit(2000))?;
    rows.sort_by(|a, b| {
        (
            a.record.provider.to_ascii_lowercase(),
            a.record.surface.to_ascii_lowercase(),
            a.record.bucket_key.to_ascii_lowercase(),
        )
            .cmp(&(
                b.record.provider.to_ascii_lowercase(),
                b.record.surface.to_ascii_lowercase(),
                b.record.bucket_key.to_ascii_lowercase(),
            ))
    });
    Ok(rows)
}

pub fn append_quota_sample(
    store: &Store,
    caller: &Caller,
    sample: QuotaSample,
    now_ms: i64,
) -> Result<usize, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let clean = sample.normalized()?;
    target.table_put(caller, &clean, None, true)?;
    prune_quota_samples_on(&target, caller, now_ms)
}

pub fn query_quota_history(
    store: &Store,
    bucket_key: Option<&str>,
    since_ms: i64,
    limit: Option<usize>,
) -> Result<Vec<QuotaSample>, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let target_limit = limit
        .unwrap_or(MAX_QUOTA_QUERY_LIMIT)
        .clamp(1, MAX_QUOTA_QUERY_LIMIT);
    let clean_bk = bucket_key.map(str::trim).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    let mut cursor_ts = since_ms;
    let mut prev_key: Option<(i64, String)> = None;

    while out.len() < target_limit {
        let mut q = TableQuery::new()
            .filter(Filter::gte("ts_ms", cursor_ts))
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(STORE_QUERY_PAGE_LIMIT);
        if let Some(bk) = clean_bk {
            q = q.filter(Filter::eq("bucket_key", bk));
        }
        let batch = target.table_query::<QuotaSample>(q)?;
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch
            .last()
            .map(|r| (r.ts_ms, r.id.clone()));
        let mut appended = 0usize;
        for row in batch {
            if prev_key
                .as_ref()
                .is_some_and(|(pt, pid)| (row.ts_ms, row.id.as_str()) <= (*pt, pid.as_str()))
            {
                continue;
            }
            out.push(row);
            appended += 1;
            if out.len() >= target_limit {
                break;
            }
        }
        if raw_len < STORE_QUERY_PAGE_LIMIT || out.len() >= target_limit {
            break;
        }
        let Some((last_ts, last_id)) = last_key else {
            break;
        };
        if appended == 0 {
            // Degenerate case: >= 5000 rows share the exact same ts_ms; advance past last_ts.
            cursor_ts = last_ts.saturating_add(1);
            prev_key = None;
        } else {
            cursor_ts = last_ts;
            prev_key = Some((last_ts, last_id));
        }
    }
    Ok(out)
}

fn distinct_sample_buckets(target: &Store) -> Result<Vec<String>, String> {
    let mut buckets = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut q = TableQuery::new().order_by(OrderBy::asc("bucket_key")).limit(1);
        if let Some(ref prev) = cursor {
            q = q.filter(Filter::gt("bucket_key", prev.clone()));
        }
        let Some(row) = target.table_query::<QuotaSample>(q)?.into_iter().next() else {
            break;
        };
        cursor = Some(row.bucket_key.clone());
        buckets.push(row.bucket_key);
    }
    Ok(buckets)
}

fn prune_quota_samples_on(target: &Store, caller: &Caller, now_ms: i64) -> Result<usize, String> {
    ensure_quota_tables_on(target)?;
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let cutoff_ms = now_ms.saturating_sub(QUOTA_SAMPLE_RETENTION_MS);
    let mut deleted = 0usize;

    loop {
        let expired = target.table_query::<QuotaSample>(
            TableQuery::new()
                .filter(Filter::lt("ts_ms", cutoff_ms))
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("id"))
                .limit(PRUNE_BATCH_LIMIT),
        )?;
        if expired.is_empty() {
            break;
        }
        let batch_len = expired.len();
        let ops: Vec<CommitOp> = expired
            .into_iter()
            .map(|r| CommitOp::table_delete::<QuotaSample>(actor, r.id, true))
            .collect();
        target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
        deleted += batch_len;
        if batch_len < PRUNE_BATCH_LIMIT {
            break;
        }
    }

    for bk in distinct_sample_buckets(target)? {
        loop {
            let newest = target.table_query::<QuotaSample>(
                TableQuery::new()
                    .filter(Filter::eq("bucket_key", bk.clone()))
                    .order_by(OrderBy::desc("ts_ms"))
                    .order_by(OrderBy::desc("id"))
                    .limit(MAX_QUOTA_SAMPLES_PER_BUCKET + 1),
            )?;
            if newest.len() <= MAX_QUOTA_SAMPLES_PER_BUCKET {
                break;
            }
            let boundary = &newest[MAX_QUOTA_SAMPLES_PER_BUCKET - 1];
            let keep_ts = boundary.ts_ms;
            let keep_id = boundary.id.clone();
            let candidates = target.table_query::<QuotaSample>(
                TableQuery::new()
                    .filter(Filter::eq("bucket_key", bk.clone()))
                    .filter(Filter::lte("ts_ms", keep_ts))
                    .order_by(OrderBy::asc("ts_ms"))
                    .order_by(OrderBy::asc("id"))
                    .limit(PRUNE_BATCH_LIMIT),
            )?;
            let ops: Vec<CommitOp> = candidates
                .into_iter()
                .take_while(|r| (r.ts_ms, &r.id) < (keep_ts, &keep_id))
                .map(|r| CommitOp::table_delete::<QuotaSample>(actor, r.id, true))
                .collect();
            if ops.is_empty() {
                break;
            }
            let batch_len = ops.len();
            target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
            deleted += batch_len;
        }
    }

    Ok(deleted)
}

pub fn prune_quota_samples(store: &Store, caller: &Caller, now_ms: i64) -> Result<usize, String> {
    let target = telemetry_store(store)?;
    prune_quota_samples_on(&target, caller, now_ms)
}

/// Idempotently migrates legacy `quota_buckets` and `quota_samples` rows out of primary `store`
/// into sibling `telemetry.db` in bounded batches, deleting only copied keys and dropping empty
/// legacy tables. Returns `(buckets_migrated, samples_migrated)` and executes zero DDL on `store`
/// when legacy tables do not exist.
pub fn migrate_legacy_quota_from_primary(
    store: &Store,
    caller: &Caller,
) -> Result<(usize, usize), String> {
    if store
        .path()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some(TELEMETRY_DB_FILENAME)
    {
        return Ok((0, 0));
    }
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let mut sibling: Option<Store> = None;
    let mut open_ts = || -> Result<Option<Store>, String> {
        if let Some(ref ts) = sibling {
            return Ok(Some(ts.clone()));
        }
        let opened = store.open_sibling(TELEMETRY_DB_FILENAME)?;
        sibling = opened.clone();
        Ok(opened)
    };

    const MIGRATE_CHUNK: usize = 500;
    let mut buckets_migrated = 0usize;
    let mut bucket_cursor: Option<String> = None;
    loop {
        let mut q = TableQuery::new().order_by(OrderBy::asc("bucket_key")).limit(MIGRATE_CHUNK);
        if let Some(ref pk) = bucket_cursor {
            q = q.filter(Filter::gt("bucket_key", pk.as_str()));
        }
        let page = store.try_table_query::<QuotaBucket>(q)?;
        if page.is_empty() {
            break;
        }
        let Some(ts) = open_ts()? else {
            return Ok((0, 0));
        };
        bucket_cursor = page.last().map(|b| b.bucket_key.clone());
        ensure_quota_tables_on(&ts)?;
        let mut put_ops = Vec::with_capacity(page.len());
        let mut del_ops = Vec::with_capacity(page.len());
        for row in page {
            let clean = row.normalized()?;
            let pk = clean.bucket_key.clone();
            let keep_existing = ts
                .try_table_get::<QuotaBucket>(pk.as_str())?
                .is_some_and(|cur| cur.updated_ms >= clean.updated_ms);
            if !keep_existing {
                put_ops.push(CommitOp::table_put::<QuotaBucket>(actor, &clean, true)?);
                buckets_migrated += 1;
            }
            del_ops.push(CommitOp::table_delete::<QuotaBucket>(actor, pk, true));
        }
        if !put_ops.is_empty() {
            ts.commit_as(caller, &[], &put_ops).map_err(|e| e.to_string())?;
        }
        store.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
    }
    if store
        .try_table_query::<QuotaBucket>(TableQuery::new().limit(1))?
        .is_empty()
    {
        let _ = store.drop_table(QuotaBucket::SCHEMA.name)?;
    }

    let mut samples_migrated = 0usize;
    let mut sample_cursor: Option<(i64, String)> = None;
    loop {
        let mut q = TableQuery::new()
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(MIGRATE_CHUNK);
        if let Some((cts, _)) = sample_cursor.as_ref() {
            q = q.filter(Filter::gte("ts_ms", *cts));
        }
        let raw = store.try_table_query::<QuotaSample>(q)?;
        if raw.is_empty() {
            break;
        }
        let Some(ts) = open_ts()? else {
            return Ok((buckets_migrated, samples_migrated));
        };
        let raw_len = raw.len();
        let last_key = raw.last().map(|r| (r.ts_ms, r.id.clone()));
        let mut page: Vec<QuotaSample> = raw
            .into_iter()
            .filter(|r| {
                sample_cursor
                    .as_ref()
                    .is_none_or(|(cts, cid)| (r.ts_ms, r.id.as_str()) > (*cts, cid.as_str()))
            })
            .collect();
        if page.is_empty() {
            let Some((cts, _)) = last_key else { break };
            let cur_cid = sample_cursor
                .as_ref()
                .filter(|(t, _)| *t == cts)
                .map(|(_, id)| id.as_str())
                .unwrap_or("");
            let same_q = TableQuery::new()
                .filter(Filter::eq("ts_ms", cts))
                .filter(Filter::gt("id", cur_cid))
                .order_by(OrderBy::asc("id"))
                .limit(MIGRATE_CHUNK);
            page = store.try_table_query::<QuotaSample>(same_q)?;
            if page.is_empty() {
                sample_cursor = Some((cts.saturating_add(1), String::new()));
                continue;
            }
            let next_id = page.last().map(|r| r.id.clone()).unwrap_or_default();
            sample_cursor = Some((cts, next_id));
        } else {
            sample_cursor = page.last().map(|r| (r.ts_ms, r.id.clone()));
        }
        ensure_quota_tables_on(&ts)?;
        let mut put_ops = Vec::with_capacity(page.len());
        let mut del_ops = Vec::with_capacity(page.len());
        for row in &page {
            let clean = row.clone().normalized()?;
            put_ops.push(CommitOp::table_put::<QuotaSample>(actor, &clean, true)?);
            del_ops.push(CommitOp::table_delete::<QuotaSample>(actor, row.id.as_str(), true));
        }
        ts.commit_as(caller, &[], &put_ops).map_err(|e| e.to_string())?;
        store.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
        samples_migrated += page.len();
        if raw_len < MIGRATE_CHUNK && sample_cursor.as_ref().is_none_or(|(_, id)| id.is_empty()) {
            break;
        }
    }
    if store
        .try_table_query::<QuotaSample>(TableQuery::new().limit(1))?
        .is_empty()
    {
        let _ = store.drop_table(QuotaSample::SCHEMA.name)?;
    }

    Ok((buckets_migrated, samples_migrated))
}

pub const QUOTA_BURN_WINDOW_MS: i64 = 3_600_000;
pub const QUOTA_BURN_WINDOW_LABEL: &str = "1h post-reset";
const MIN_BURN_SPAN_MS: i64 = 60_000;

/// Stateful post-reset trailing-1h quota burn rate estimator shared across
/// `store_sync`, `/api/models`, and `/api/quota/history`.
#[derive(Debug, Clone, Default)]
pub struct BucketBurnState {
    pub seg_start: Option<(i64, f64)>,
    pub last_pt: Option<(i64, f64)>,
    pub last_sample_ts_ms: Option<i64>,
    pub checked_at_ms: i64,
    pub burn_pct_per_hr: Option<f64>,
    window_pts: std::collections::VecDeque<(i64, f64)>,
}

impl BucketBurnState {
    pub fn push_sample(&mut self, ts_ms: i64, raw_frac: f64) {
        let frac = raw_frac.clamp(0.0, 1.0);
        if self.last_sample_ts_ms.is_some_and(|prev| {
            ts_ms < prev
                || (ts_ms == prev && self.last_pt.is_some_and(|(_, lf)| (frac - lf).abs() <= 1e-9))
        }) {
            return;
        }
        if let Some((_, lf)) = self.last_pt {
            if frac > lf + 1e-4 {
                self.window_pts.clear();
                self.burn_pct_per_hr = None;
            }
        }
        self.window_pts.push_back((ts_ms, frac));
        let cutoff = ts_ms.saturating_sub(QUOTA_BURN_WINDOW_MS);
        while self.window_pts.len() > 1 && self.window_pts.front().is_some_and(|(t, _)| *t < cutoff) {
            self.window_pts.pop_front();
        }
        self.seg_start = self.window_pts.front().copied();
        self.last_pt = self.window_pts.back().copied();
        self.last_sample_ts_ms = Some(ts_ms);
        self.burn_pct_per_hr = self.burn_pct_per_hr_at(ts_ms);
    }

    /// Computes burn rate (%/hr) over post-reset samples within `[now_ms - 1h, now_ms]`.
    pub fn burn_pct_per_hr_at(&self, now_ms: i64) -> Option<f64> {
        let cutoff = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS);
        let mut first: Option<(i64, f64)> = None;
        let mut last: Option<(i64, f64)> = None;
        for &(t, f) in &self.window_pts {
            if t < cutoff || t > now_ms {
                continue;
            }
            if first.is_none() {
                first = Some((t, f));
            }
            last = Some((t, f));
        }
        let (Some((t0, f0)), Some((t1, f1))) = (first, last) else {
            return None;
        };
        let dt = t1 - t0;
        if dt < MIN_BURN_SPAN_MS {
            return None;
        }
        let raw = ((f0 - f1).max(0.0) * 100.0) / (dt as f64 / 3_600_000.0);
        Some((raw * 100.0).round() / 100.0)
    }
}

/// Canonical 1h post-reset burn rate (%/hr, 2 decimals) used identically by
/// `store_sync`, `/api/models`, and `/api/quota/history`.
pub fn compute_burn_pct_per_hr_1h(samples: &[QuotaSample], now_ms: i64) -> Option<f64> {
    let cutoff = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS);
    let mut pts: Vec<(i64, f64)> = samples
        .iter()
        .filter_map(|s| {
            let f = s.remaining_fraction?;
            if s.ts_ms < cutoff || s.ts_ms > now_ms {
                return None;
            }
            Some((s.ts_ms, f))
        })
        .collect();
    if pts.len() < 2 {
        return None;
    }
    pts.sort_by_key(|(ts, _)| *ts);
    let mut st = BucketBurnState::default();
    for (ts, f) in pts {
        st.push_sample(ts, f);
    }
    st.burn_pct_per_hr_at(now_ms)
}
