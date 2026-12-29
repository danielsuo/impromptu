//! Typed Store ORM table (`models`) for model catalog, quota, and cooldown state.

use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::state::{
    Caller, CommitOp, Filter, StoreBackend, StoreBackendExt, TableQuery, VersionedRow,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    pub struct Model {
        table: "models",
        pk: id,
        versioned: true,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] provider: Text,
            #[serde(default)] tier: Text,
            #[serde(default)] display_name: Text,
            #[serde(default)] status: Text,
            #[serde(default)] available: Bool,
            #[serde(default, skip_serializing_if = "Option::is_none")] cooldown_until: Option<Int>,
            #[serde(default, skip_serializing_if = "Option::is_none")] last_error: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] quota_pct: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] bucket_id: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] bucket_display_name: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] surface: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] sharing_scope: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] reset_time: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] capacity: Option<Int>,
            #[serde(default, skip_serializing_if = "Option::is_none")] capacity_unit: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] window: Option<Text>,
            #[serde(default)] no_limit: Bool,
            #[serde(default, skip_serializing_if = "Option::is_none")] remaining_units_est: Option<Int>,
            #[serde(default, skip_serializing_if = "Option::is_none")] max_tokens: Option<Int>,
            #[serde(default, skip_serializing_if = "Option::is_none")] max_output_tokens: Option<Int>,
            #[serde(default, skip_serializing_if = "Option::is_none")] metering: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] probe_detail: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] ttl_ms: Option<Int>,
            #[serde(default)] meta: Json,
        },
        indexes: [
            idx_models_provider(provider, available),
            idx_models_available_tier(available, tier),
            idx_models_bucket(bucket_id),
        ],
    }
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effective_bucket_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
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
    "effective_bucket_keys",
    "slot_id",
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
        let mut deduped = Vec::new();
        for bk in self.effective_bucket_keys {
            let clean = redact_secrets(bk.trim());
            if !clean.is_empty() && !deduped.contains(&clean) {
                deduped.push(clean);
            }
        }
        self.effective_bucket_keys = deduped;
        self.slot_id = self
            .slot_id
            .map(|s| redact_secrets(s.trim()))
            .filter(|s| !s.is_empty());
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

pub fn ensure_model_tables(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_record_table::<Model>()
}

use crate::wire::{
    infer_model_provider, infer_model_tier, is_model_row_active, is_unthrottled_quota,
    model_id_matches_target, model_record_from_json, model_view_to_registered_option,
    parse_legacy_models_value, pick_default_model_view, project_model_ui_json, strip_model_prefix,
    ModelRecord, ModelRowView, MODEL_QUERY_PAGE_SIZE,
};
pub use crate::wire::{
    effective_model_health, extract_context_tiers, extract_effective_bucket_keys,
    model_option_from_json, status_means_unavailable, validate_model_id_syntax, CatalogSourceLink,
    EffectiveModelHealth, ModelContextTier, RegisteredModelOption, MODEL_OBJECT_KIND,
};

impl From<ModelRecord> for Model {
    fn from(r: ModelRecord) -> Self {
        Self {
            id: r.id,
            provider: r.provider,
            tier: r.tier,
            display_name: r.display_name,
            status: r.status,
            available: r.available,
            cooldown_until: r.cooldown_until,
            last_error: r.last_error,
            quota_pct: r.quota_pct,
            bucket_id: r.bucket_id,
            bucket_display_name: r.bucket_display_name,
            surface: r.surface,
            sharing_scope: r.sharing_scope,
            reset_time: r.reset_time,
            capacity: r.capacity,
            capacity_unit: r.capacity_unit,
            window: r.window,
            no_limit: r.no_limit,
            remaining_units_est: r.remaining_units_est,
            max_tokens: r.max_tokens,
            max_output_tokens: r.max_output_tokens,
            metering: r.metering,
            probe_detail: r.probe_detail,
            ttl_ms: r.ttl_ms,
            meta: r.meta,
        }
    }
}

impl Model {
    pub fn as_view(&self) -> ModelRowView<'_> {
        ModelRowView {
            id: &self.id,
            provider: &self.provider,
            tier: &self.tier,
            display_name: &self.display_name,
            status: &self.status,
            available: self.available,
            cooldown_until: self.cooldown_until,
            last_error: self.last_error.as_deref(),
            bucket_id: self.bucket_id.as_deref(),
            surface: self.surface.as_deref(),
            no_limit: self.no_limit,
            max_tokens: self.max_tokens,
            max_output_tokens: self.max_output_tokens,
            metering: self.metering.as_deref(),
            meta: &self.meta,
        }
    }

    pub fn typed_meta(&self) -> ModelMeta {
        ModelMeta::from_value(&self.meta)
    }

    pub fn set_typed_meta(&mut self, typed: &ModelMeta) {
        typed.merge_into(&mut self.meta);
    }

    pub fn with_typed_meta(mut self, typed: &ModelMeta) -> Self {
        self.set_typed_meta(typed);
        self
    }

    pub fn is_unthrottled(&self) -> bool {
        is_unthrottled_quota(
            self.no_limit,
            self.metering.as_deref(),
            self.bucket_id.as_deref(),
            &self.tier,
        )
    }

    pub fn normalized(mut self) -> Self {
        self.id = strip_model_prefix(&self.id).to_string();
        if self.provider.trim().is_empty() {
            self.provider = infer_model_provider(&self.id, &Value::Null);
        }
        if self.display_name.trim().is_empty() {
            self.display_name = self.id.clone();
        }
        if self.status.trim().is_empty() {
            self.status = "unknown".into();
        }
        if self.tier.trim().is_empty() {
            self.tier = infer_model_tier(
                &Value::Null,
                self.no_limit,
                self.metering.as_deref(),
                self.sharing_scope.as_deref(),
            );
        }
        if self.remaining_units_est.is_none() && !self.no_limit {
            self.remaining_units_est = self
                .capacity
                .zip(self.quota_pct)
                .map(|(c, p)| ((c as f64) * (p / 100.0).clamp(0.0, 1.0)).round() as i64);
        }
        if !self.meta.is_object() {
            self.meta = json!({});
        } else {
            self.meta = redact_json(&self.meta);
        }
        self.last_error = self.last_error.take().map(|s| redact_secrets(&s));
        self.probe_detail = self.probe_detail.take().map(|s| redact_secrets(&s));
        self
    }
}

pub fn model_from_json(v: &Value) -> Result<Model, String> {
    model_record_from_json(v).map(Model::from)
}

pub fn model_to_ui_json(row: &VersionedRow<Model>, now_ms: i64) -> Value {
    let obj = match serde_json::to_value(row) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    project_model_ui_json(obj, &row.record.as_view(), now_ms)
}

fn import_legacy_models_json_if_needed(store: &dyn StoreBackend, now_ms: i64) -> Result<(), String> {
    let Some(db_path) = store.path() else { return Ok(()) };
    let dir = db_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let legacy = dir.join("models.json");
    if !legacy.is_file() {
        return Ok(());
    }
    if !store.table_query_versioned::<Model>(TableQuery::new().limit(1))?.is_empty() {
        return Ok(());
    }
    let raw = match std::fs::read_to_string(&legacy) {
        Ok(t) if !t.trim().is_empty() => t,
        _ => return Ok(()),
    };
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", legacy.display()))?;
    let mig = Caller::new("migration");
    let mut ops = Vec::new();
    for rec in parse_legacy_models_value(&parsed, now_ms)? {
        ops.push(CommitOp::table_put(&mig.principal, &Model::from(rec), true)?);
    }
    if !ops.is_empty() {
        store.commit_as(&mig, &[], &ops).map_err(|e| e.to_string())?;
    }
    let _ = std::fs::rename(&legacy, dir.join("models.json.migrated"));
    Ok(())
}

fn query_all_models(
    store: &dyn StoreBackend,
    provider: Option<&str>,
) -> Result<Vec<VersionedRow<Model>>, String> {
    let mut all = Vec::new();
    let mut after_id: Option<String> = None;
    loop {
        let mut q = TableQuery::new().limit(MODEL_QUERY_PAGE_SIZE);
        if let Some(p) = provider {
            q = q.filter(Filter::eq("provider", p));
        }
        if let Some(last) = after_id.as_deref() {
            q = q.filter(Filter::gt("id", last));
        }
        let page = store.table_query_versioned::<Model>(q)?;
        let count = page.len();
        after_id = page.last().map(|r| r.record.id.clone());
        all.extend(page);
        if count < MODEL_QUERY_PAGE_SIZE {
            break;
        }
    }
    Ok(all)
}

pub fn has_active_models_for_provider(
    store: &dyn StoreBackend,
    provider: &str,
    now_ms: i64,
) -> Result<bool, String> {
    ensure_model_tables(store)?;
    let mut after_id: Option<String> = None;
    const PAGE: usize = 500;
    loop {
        let mut q = TableQuery::where_eq("provider", provider).limit(PAGE);
        if let Some(last) = after_id.as_deref() {
            q = q.filter(Filter::gt("id", last));
        }
        let page = store.table_query_versioned::<Model>(q)?;
        if page.iter().any(|row| is_model_row_active(row.record.ttl_ms, row.updated_at, now_ms)) {
            return Ok(true);
        }
        if page.len() < PAGE {
            return Ok(false);
        }
        after_id = page.last().map(|r| r.record.id.clone());
    }
}

pub fn list_active_models(store: &dyn StoreBackend, now_ms: i64) -> Result<Vec<VersionedRow<Model>>, String> {
    ensure_model_tables(store)?;
    import_legacy_models_json_if_needed(store, now_ms)?;
    let mut rows: Vec<_> = query_all_models(store, None)?
        .into_iter()
        .filter(|row| is_model_row_active(row.record.ttl_ms, row.updated_at, now_ms))
        .collect();
    rows.sort_by(|a, b| {
        (a.record.provider.to_ascii_lowercase(), a.record.id.to_ascii_lowercase())
            .cmp(&(b.record.provider.to_ascii_lowercase(), b.record.id.to_ascii_lowercase()))
    });
    Ok(rows)
}

pub fn active_models_snapshot(
    store: &dyn StoreBackend,
    now_ms: i64,
) -> Result<(Vec<Value>, Option<String>), String> {
    let rows = list_active_models(store, now_ms)?;
    let default_model = pick_default_model(&rows, "", now_ms);
    let models = rows.iter().map(|r| model_to_ui_json(r, now_ms)).collect();
    Ok((models, default_model))
}

pub fn model_row_matches_target(row: &Model, target: &str) -> bool {
    model_id_matches_target(&row.id, &row.provider, target)
}

pub fn pick_default_model(
    rows: &[VersionedRow<Model>],
    preferred: &str,
    now_ms: i64,
) -> Option<String> {
    pick_default_model_view(rows.iter().map(|r| r.record.as_view()), preferred, now_ms)
}

const PRESERVED_ENRICHMENT_META_KEYS: &[&str] = &[
    "slot_id",
    "slot_family",
    "slot_label",
    "slot_tier",
    "serving_path",
    "target_id",
    "target_ids",
    "endpoints",
    "my_usage",
    "est_weighted_units_1h",
    "est_weighted_units_24h",
    "weighted_unit_label",
    "aggregate_reqs_1h",
    "aggregate_rpm",
    "aggregate_throttled_1h",
    "aggregate_throttle_pct",
    "aggregate_error_pct",
    "aggregate_capacity_429_1h",
    "aggregate_capacity_429_pct",
    "aggregate_user_quota_429_1h",
    "aggregate_user_quota_429_pct",
    "aggregate_errors_5xx_1h",
    "aggregate_errors_5xx_pct",
    "aggregate_scope",
    "aggregate_samples",
    "aggregate_updated_ms",
    "aggregate_partial_stale",
    "aggregate_error",
    "source_links",
    "guardrail_bounds",
    "slot_telemetry",
];

fn preserve_enrichment_meta(merged: &mut Value, old: &Value) {
    let Some(old_obj) = old.as_object() else {
        return;
    };
    let mut carry = Vec::new();
    for &k in PRESERVED_ENRICHMENT_META_KEYS {
        if let Some(v) = old_obj.get(k) {
            let missing = match merged {
                Value::Object(dst) => !dst.contains_key(k),
                Value::Null => true,
                _ => false,
            };
            if missing {
                carry.push((k, v.clone()));
            }
        }
    }
    if carry.is_empty() {
        return;
    }
    if merged.is_null() {
        *merged = Value::Object(serde_json::Map::new());
    }
    if let Some(dst) = merged.as_object_mut() {
        for (k, v) in carry {
            dst.insert(k.to_string(), v);
        }
    }
}

pub fn upsert_models_for_provider(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider: &str,
    records: &[Model],
    now_ms: i64,
) -> Result<(usize, usize), String> {
    ensure_model_tables(store)?;
    let prev = query_all_models(store, Some(provider))?;
    let mut prev_by_id: BTreeMap<String, Model> =
        prev.into_iter().map(|r| (r.record.id.clone(), r.record)).collect();
    let normalized: Vec<Model> = records.iter().cloned().map(Model::normalized).collect();
    let seen: HashSet<&str> = normalized.iter().map(|r| r.id.as_str()).collect();
    let mut ops = Vec::new();
    let mut pruned = 0usize;
    for id in prev_by_id.keys() {
        if !seen.contains(id.as_str()) {
            ops.push(CommitOp::table_delete::<Model>(&caller.principal, id.as_str(), true));
            pruned += 1;
        }
    }
    for mut merged in normalized {
        if let Some(old) = prev_by_id.remove(&merged.id) {
            if merged.cooldown_until.is_none() && old.cooldown_until.is_some_and(|c| c > now_ms) {
                merged.cooldown_until = old.cooldown_until;
                merged.available = false;
                if merged.last_error.is_none() {
                    merged.last_error = old.last_error;
                }
            }
            preserve_enrichment_meta(&mut merged.meta, &old.meta);
        }
        ops.push(CommitOp::table_put(&caller.principal, &merged, true)?);
    }
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
    }
    Ok((records.len(), pruned))
}

pub fn record_model_status(
    store: &dyn StoreBackend,
    caller: &Caller,
    model_id: &str,
    available: bool,
    cooldown_until: Option<i64>,
    last_error: Option<&str>,
) -> Result<(), String> {
    ensure_model_tables(store)?;
    let clean_id = strip_model_prefix(model_id);
    if clean_id.is_empty() {
        return Err("model_id must not be empty".into());
    }
    store.table_upsert_cas::<Model>(caller, clean_id, None, false, |existing| {
        let mut rec = existing.unwrap_or_else(|| Model {
            id: clean_id.into(),
            provider: infer_model_provider(clean_id, &Value::Null),
            tier: "standard".into(),
            display_name: clean_id.into(),
            meta: json!({}),
            ..Default::default()
        });
        rec.available = available;
        rec.cooldown_until = cooldown_until;
        rec.last_error = last_error.map(redact_secrets);
        rec.status = if available && cooldown_until.is_none() {
            "live".into()
        } else if cooldown_until.is_some() {
            "429_exhausted".into()
        } else {
            "error".into()
        };
        Ok(rec)
    })?;
    Ok(())
}

/// Projects a single active `models` table row into a [`RegisteredModelOption`].
pub fn model_row_to_registered_option(
    row: &VersionedRow<Model>,
    now_ms: i64,
) -> Option<RegisteredModelOption> {
    model_view_to_registered_option(&row.record.as_view(), now_ms)
}

/// Lists all non-expired models registered by `packages/models` as [`RegisteredModelOption`]s.
pub fn list_registered_model_options(
    store: &dyn StoreBackend,
    now_ms: i64,
) -> Result<Vec<RegisteredModelOption>, String> {
    let rows = list_active_models(store, now_ms)?;
    Ok(rows.iter().filter_map(|r| model_row_to_registered_option(r, now_ms)).collect())
}
