//! Typed Store ORM table (`models`) for model catalog, quota, and cooldown state.

use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_store::{store_table, Caller, CommitOp, Filter, Store, TableQuery, VersionedRow};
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

pub fn ensure_model_tables(store: &Store) -> Result<(), String> {
    store.ensure_record_table::<Model>()
}

fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn opt_i64(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
}

fn strip_model_prefix(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("model:").unwrap_or(t)
}

fn infer_provider(id: &str, v: &Value) -> String {
    opt_str(&v["provider"])
        .or_else(|| opt_str(&v["backend"]))
        .or_else(|| {
            id.split_once(':')
                .or_else(|| id.split_once('/'))
                .map(|(p, _)| p.trim())
                .filter(|p| !p.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "default".into())
}

fn infer_tier(v: &Value, no_limit: bool, metering: Option<&str>, scope: Option<&str>) -> String {
    opt_str(&v["tier"])
        .or_else(|| {
            (no_limit || metering.is_some_and(|m| m.eq_ignore_ascii_case("NO_LIMIT")))
                .then(|| "unlimited".into())
        })
        .or_else(|| scope.map(str::to_string))
        .unwrap_or_else(|| "standard".into())
}

pub fn status_means_unavailable(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "exhausted"
            | "429_exhausted"
            | "dead"
            | "error"
            | "unavailable"
            | "no_access"
            | "non_agent"
            | "excluded"
            | "deprecated"
            | "unsupported"
    )
}

/// Derived effective health of a persisted `Model` row at `now_ms`, resolving both active
/// cooldowns (`cooldown_until > now_ms`) and expired `429_exhausted` cooldowns
/// (`cooldown_until <= now_ms`) consistently across Store queries, UI projections, and
/// switch-plan evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveModelHealth {
    pub status: String,
    pub available: bool,
    pub in_cooldown: bool,
    pub cooldown_expired: bool,
}

impl EffectiveModelHealth {
    pub fn is_healthy(&self) -> bool {
        self.available && !self.in_cooldown && !status_means_unavailable(&self.status)
    }
}

pub fn effective_model_health(
    status: &str,
    available: bool,
    cooldown_until: Option<i64>,
    now_ms: i64,
) -> EffectiveModelHealth {
    let in_cooldown = cooldown_until.is_some_and(|ts| ts > now_ms);
    let is_429 = status.trim().eq_ignore_ascii_case("429_exhausted");
    let cooldown_expired = is_429 && cooldown_until.is_some_and(|ts| ts <= now_ms);
    let (eff_status, eff_available) = if in_cooldown {
        let s = if status_means_unavailable(status) {
            status.to_string()
        } else {
            "429_exhausted".to_string()
        };
        (s, false)
    } else if cooldown_expired {
        ("live".to_string(), true)
    } else if !available && !status_means_unavailable(status) {
        ("error".to_string(), false)
    } else {
        (status.to_string(), available && !status_means_unavailable(status))
    };
    EffectiveModelHealth {
        status: eff_status,
        available: eff_available,
        in_cooldown,
        cooldown_expired,
    }
}

impl Model {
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
        self.no_limit
            || self.metering.as_deref().is_some_and(|m| m.eq_ignore_ascii_case("NO_LIMIT"))
            || self.bucket_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case("internal"))
            || self.tier.eq_ignore_ascii_case("unlimited")
    }

    pub fn normalized(mut self) -> Self {
        self.id = strip_model_prefix(&self.id).to_string();
        if self.provider.trim().is_empty() {
            self.provider = infer_provider(&self.id, &Value::Null);
        }
        if self.display_name.trim().is_empty() {
            self.display_name = self.id.clone();
        }
        if self.status.trim().is_empty() {
            self.status = "unknown".into();
        }
        if self.tier.trim().is_empty() {
            self.tier = infer_tier(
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
    let raw_id = opt_str(&v["slug"])
        .or_else(|| opt_str(&v["id"]))
        .ok_or_else(|| "model entry missing 'id'/'slug'".to_string())?;
    let id = strip_model_prefix(&raw_id).to_string();
    if id.is_empty() {
        return Err("model id must not be empty".into());
    }
    let provider = infer_provider(&id, v);
    let bucket_id = opt_str(&v["bucket_id"]);
    let metering = opt_str(&v["metering"]);
    let sharing_scope = opt_str(&v["sharing_scope"]);
    let no_limit = v["no_limit"].as_bool().unwrap_or_else(|| {
        metering.as_deref().is_some_and(|m| m.eq_ignore_ascii_case("NO_LIMIT"))
            || bucket_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case("internal"))
    });
    let status = opt_str(&v["status"]).unwrap_or_else(|| "unknown".into());
    let available = v["available"].as_bool().unwrap_or_else(|| !status_means_unavailable(&status));
    let quota_pct = v["quota_pct"].as_f64();
    let capacity = opt_i64(&v["capacity"]);
    let remaining_units_est = opt_i64(&v["remaining_units_est"]).or_else(|| {
        (!no_limit)
            .then(|| {
                capacity
                    .zip(quota_pct)
                    .map(|(c, p)| ((c as f64) * (p / 100.0).clamp(0.0, 1.0)).round() as i64)
            })
            .flatten()
    });
    let mut meta = match v.get("meta") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    for k in ["cost_weights", "cost_summary", "quota_formula"] {
        if let Some(val) = v.get(k).filter(|x| !x.is_null()) {
            meta.insert(k.to_string(), val.clone());
        }
    }
    Ok(Model {
        tier: infer_tier(v, no_limit, metering.as_deref(), sharing_scope.as_deref()),
        display_name: opt_str(&v["display_name"]).unwrap_or_else(|| id.clone()),
        id,
        provider,
        status,
        available,
        cooldown_until: opt_i64(&v["cooldown_until"]),
        last_error: opt_str(&v["last_error"]).map(|s| redact_secrets(&s)),
        quota_pct,
        bucket_id,
        bucket_display_name: opt_str(&v["bucket_display_name"]),
        surface: opt_str(&v["surface"]),
        sharing_scope,
        reset_time: opt_str(&v["reset_time"]),
        capacity,
        capacity_unit: opt_str(&v["capacity_unit"]),
        window: opt_str(&v["window"]),
        no_limit,
        remaining_units_est,
        max_tokens: opt_i64(&v["max_tokens"]),
        max_output_tokens: opt_i64(&v["max_output_tokens"]),
        metering,
        probe_detail: opt_str(&v["probe_detail"]).map(|s| redact_secrets(&s)),
        ttl_ms: opt_i64(&v["ttl_ms"]),
        meta: redact_json(&Value::Object(meta)),
    })
}

pub fn model_to_ui_json(row: &VersionedRow<Model>, now_ms: i64) -> Value {
    let r = &row.record;
    let health = effective_model_health(&r.status, r.available, r.cooldown_until, now_ms);
    let mut obj = match serde_json::to_value(row) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let meta = obj.remove("meta");
    obj.insert("slug".into(), json!(r.id));
    obj.insert("backend".into(), json!(r.provider));
    obj.insert("status".into(), json!(health.status));
    obj.insert("available".into(), json!(health.available));
    if health.cooldown_expired {
        obj.remove("cooldown_until");
        obj.remove("last_error");
    }
    if let Some(Value::Object(m)) = meta {
        for (k, v) in m {
            obj.entry(k).or_insert(v);
        }
    }
    Value::Object(obj)
}

fn import_legacy_models_json_if_needed(store: &Store, now_ms: i64) -> Result<(), String> {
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
    let items = parsed
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| parsed.as_array())
        .cloned()
        .unwrap_or_default();
    let mut ops = Vec::new();
    for item in &items {
        let rec = model_from_json(item)?;
        let stale = rec.ttl_ms.is_some_and(|t| {
            opt_i64(&item["updated_at"]).unwrap_or(now_ms).saturating_add(t.max(0)) <= now_ms
        });
        if !stale {
            let mig = Caller::new("migration");
            ops.push(CommitOp::table_put(&mig.principal, &rec, true)?);
        }
    }
    if !ops.is_empty() {
        store.commit_as(&Caller::new("migration"), &[], &ops).map_err(|e| e.to_string())?;
    }
    let _ = std::fs::rename(&legacy, dir.join("models.json.migrated"));
    Ok(())
}

const MODEL_QUERY_PAGE_SIZE: usize = 2000;

fn query_all_models(
    store: &Store,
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
    store: &Store,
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
        if page.iter().any(|row| {
            row.record.ttl_ms.is_none_or(|t| row.updated_at.saturating_add(t.max(0)) > now_ms)
        }) {
            return Ok(true);
        }
        if page.len() < PAGE {
            return Ok(false);
        }
        after_id = page.last().map(|r| r.record.id.clone());
    }
}

pub fn list_active_models(store: &Store, now_ms: i64) -> Result<Vec<VersionedRow<Model>>, String> {
    ensure_model_tables(store)?;
    import_legacy_models_json_if_needed(store, now_ms)?;
    let mut rows: Vec<_> = query_all_models(store, None)?
        .into_iter()
        .filter(|row| {
            row.record.ttl_ms.is_none_or(|t| row.updated_at.saturating_add(t.max(0)) > now_ms)
        })
        .collect();
    rows.sort_by(|a, b| {
        (a.record.provider.to_ascii_lowercase(), a.record.id.to_ascii_lowercase())
            .cmp(&(b.record.provider.to_ascii_lowercase(), b.record.id.to_ascii_lowercase()))
    });
    Ok(rows)
}

pub fn active_models_snapshot(
    store: &Store,
    now_ms: i64,
) -> Result<(Vec<Value>, Option<String>), String> {
    let rows = list_active_models(store, now_ms)?;
    let default_model = pick_default_model(&rows, "", now_ms);
    let models = rows.iter().map(|r| model_to_ui_json(r, now_ms)).collect();
    Ok((models, default_model))
}

pub fn model_row_matches_target(row: &Model, target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let id = row.id.trim();
    if id == target {
        return true;
    }
    let prov = row.provider.trim();
    if prov.is_empty() {
        return false;
    }
    target
        .split_once('/')
        .or_else(|| target.split_once(':'))
        .is_some_and(|(p, rest)| p.trim() == prov && rest.trim() == id)
}

pub fn pick_default_model(
    rows: &[VersionedRow<Model>],
    preferred: &str,
    now_ms: i64,
) -> Option<String> {
    let preferred = preferred.trim();
    rows.iter()
        .enumerate()
        .filter_map(|(i, row)| {
            let r = &row.record;
            let id = r.id.trim();
            if id.is_empty() {
                return None;
            }
            let is_preferred = !preferred.is_empty() && model_row_matches_target(r, preferred);
            if !is_preferred && !r.is_unthrottled() {
                return None;
            }
            let health = effective_model_health(&r.status, r.available, r.cooldown_until, now_ms);
            health.is_healthy().then_some((i, row, health, is_preferred))
        })
        .min_by_key(|(i, _, health, is_preferred)| {
            (!*is_preferred, !health.status.eq_ignore_ascii_case("live"), *i)
        })
        .map(|(_, row, _, _)| row.record.id.clone())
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
    store: &Store,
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
    store: &Store,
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
            provider: infer_provider(clean_id, &Value::Null),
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

/// Canonical `[[objects]]` `kind` value used by any plugin that registers selectable models.
pub const MODEL_OBJECT_KIND: &str = "model";

fn default_option_available() -> bool {
    true
}

/// Context pricing/window tier entry exposed on [`RegisteredModelOption`] (`GET /api/models/catalog`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelContextTier {
    pub tier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_tokens: Option<u64>,
}

/// Safe HTTP(S) provenance link exposed on [`RegisteredModelOption`] (`GET /api/models/catalog`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSourceLink {
    pub label: String,
    pub url: String,
}

/// Vendor-neutral model option contributed by any enabled plugin (e.g. `plugins/models` via the
/// `models` Store table, or any plugin declaring `[[objects]] kind = "model"` or `[[models]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredModelOption {
    pub id: String,
    pub label: String,
    pub source_plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default = "default_option_available")]
    pub available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effective_bucket_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_tiers: Vec<ModelContextTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_limit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_shorthand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_config: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_links: Vec<CatalogSourceLink>,
}

fn non_empty_trimmed(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn push_unique_str(out: &mut Vec<String>, raw: &str) {
    let s = raw.trim();
    if !s.is_empty() && !out.iter().any(|existing| existing == s) {
        out.push(s.to_string());
    }
}

fn collect_str_array(out: &mut Vec<String>, val: Option<&Value>) {
    if let Some(arr) = val.and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_unique_str(out, s);
            }
        }
    }
}

/// Extracts ordered, deduplicated effective quota bucket keys (`bucket_key`, `buckets`, `slot:<id>`,
/// or synthesized `<provider>[:<surface>]:<bucket_id>`) from a model record or JSON object.
pub fn extract_effective_bucket_keys(
    primary: Option<&Map<String, Value>>,
    meta: Option<&Map<String, Value>>,
    provider: Option<&str>,
    surface: Option<&str>,
    bucket_id: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    for src in [primary, meta].into_iter().flatten() {
        collect_str_array(&mut out, src.get("effective_bucket_keys"));
        collect_str_array(&mut out, src.get("effectiveBucketKeys"));
        collect_str_array(&mut out, src.get("buckets"));
        if let Some(bk) = non_empty_trimmed(src.get("bucket_key"))
            .or_else(|| non_empty_trimmed(src.get("bucketKey")))
        {
            push_unique_str(&mut out, &bk);
        }
        if let Some(sid) = non_empty_trimmed(src.get("slot_id"))
            .or_else(|| non_empty_trimmed(src.get("slotId")))
            .or_else(|| non_empty_trimmed(src.get("slot_family")))
            .or_else(|| non_empty_trimmed(src.get("slotFamily")))
        {
            let slot_key = if sid.starts_with("slot:") { sid } else { format!("slot:{sid}") };
            push_unique_str(&mut out, &slot_key);
        }
    }
    let has_non_slot_bucket = out.iter().any(|k| !k.starts_with("slot:"));
    if !has_non_slot_bucket {
        if let Some(bid) = bucket_id.map(str::trim).filter(|s| !s.is_empty()) {
            let key = if bid.contains(':') {
                bid.to_string()
            } else if let Some(prov) = provider.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(surf) = surface.map(str::trim).filter(|s| !s.is_empty()) {
                    format!("{prov}:{surf}:{bid}")
                } else {
                    format!("{prov}:{bid}")
                }
            } else {
                bid.to_string()
            };
            push_unique_str(&mut out, &key);
        }
    }
    out
}

fn opt_u64(v: Option<&Value>) -> Option<u64> {
    v.and_then(|x| x.as_u64().or_else(|| x.as_i64().and_then(|i| u64::try_from(i).ok())))
        .filter(|&n| n > 0)
}

/// Extracts context-window / tier metadata from `context_tiers`, `tier_cutoff_tokens`, and `max_tokens`.
pub fn extract_context_tiers(
    primary: Option<&Map<String, Value>>,
    meta: Option<&Map<String, Value>>,
    max_tokens: Option<i64>,
) -> Vec<ModelContextTier> {
    for src in [primary, meta].into_iter().flatten() {
        if let Some(arr) = src
            .get("context_tiers")
            .or_else(|| src.get("contextTiers"))
            .and_then(Value::as_array)
        {
            let mut parsed = Vec::new();
            for item in arr {
                if let Some(obj) = item.as_object() {
                    if let Some(tier) = non_empty_trimmed(obj.get("tier")) {
                        parsed.push(ModelContextTier {
                            tier,
                            max_input_tokens: opt_u64(
                                obj.get("max_input_tokens").or_else(|| obj.get("maxInputTokens")),
                            ),
                            cutoff_tokens: opt_u64(
                                obj.get("cutoff_tokens").or_else(|| obj.get("cutoffTokens")),
                            ),
                        });
                    }
                }
            }
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    let max_tok = max_tokens.and_then(|n| u64::try_from(n).ok()).filter(|&n| n > 0).or_else(|| {
        [primary, meta]
            .into_iter()
            .flatten()
            .find_map(|src| opt_u64(src.get("max_tokens").or_else(|| src.get("maxTokens"))))
    });
    let cutoff = [primary, meta].into_iter().flatten().find_map(|src| {
        opt_u64(
            src.get("tier_cutoff_tokens")
                .or_else(|| src.get("tierCutoffTokens"))
                .or_else(|| src.get("long_context_cutoff_tokens")),
        )
    });
    match (cutoff, max_tok) {
        (Some(c), Some(m)) if m > c => vec![
            ModelContextTier {
                tier: "standard".to_string(),
                max_input_tokens: Some(c),
                cutoff_tokens: Some(c),
            },
            ModelContextTier {
                tier: "long".to_string(),
                max_input_tokens: Some(m),
                cutoff_tokens: Some(c),
            },
        ],
        (Some(c), _) => vec![ModelContextTier {
            tier: "standard".to_string(),
            max_input_tokens: Some(c),
            cutoff_tokens: Some(c),
        }],
        (None, Some(m)) => vec![ModelContextTier {
            tier: "standard".to_string(),
            max_input_tokens: Some(m),
            cutoff_tokens: None,
        }],
        (None, None) => Vec::new(),
    }
}

/// Validates a model identifier's lexical shape (non-empty, `<= 128` ASCII bytes, no whitespace,
/// control chars, or leading `-` CLI flag ambiguity).
pub fn validate_model_id_syntax(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("model must not be empty".into());
    }
    if trimmed != raw || trimmed.chars().any(char::is_whitespace) {
        return Err(format!("invalid model id '{raw}': whitespace is not allowed"));
    }
    if trimmed.len() > 128 {
        return Err("invalid model id: exceeds 128 characters".into());
    }
    if trimmed.starts_with('-') || trimmed.contains("..") {
        return Err(format!("invalid model id '{trimmed}'"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'+' | b'-'))
    {
        return Err(format!("invalid model id '{trimmed}': contains disallowed characters"));
    }
    Ok(trimmed.to_string())
}

fn extract_catalog_source_links(
    primary: Option<&Map<String, Value>>,
    meta: Option<&Map<String, Value>>,
) -> Vec<CatalogSourceLink> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    let push_link = |label: String, url: String, out: &mut Vec<CatalogSourceLink>, seen: &mut Vec<String>| {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        if !seen.contains(&url) {
            seen.push(url.clone());
            out.push(CatalogSourceLink { label, url });
        }
    };
    for src in [primary, meta].into_iter().flatten() {
        if let Some(arr) = src.get("endpoints").and_then(Value::as_array) {
            for ep in arr {
                let Some(obj) = ep.as_object() else { continue };
                let Some(url) = non_empty_trimmed(obj.get("config_url")) else { continue };
                let label = non_empty_trimmed(obj.get("surface"))
                    .unwrap_or_else(|| "Endpoint config".to_string());
                push_link(label, url, &mut out, &mut seen);
            }
        }
        if let Some(arr) = src.get("source_links").and_then(Value::as_array) {
            for sl in arr {
                let Some(obj) = sl.as_object() else { continue };
                let Some(url) = non_empty_trimmed(obj.get("url")) else { continue };
                let label = non_empty_trimmed(obj.get("label"))
                    .unwrap_or_else(|| "Source".to_string());
                push_link(label, url, &mut out, &mut seen);
            }
        }
    }
    out
}

/// Projects a single active `models` table row into a [`RegisteredModelOption`].
pub fn model_row_to_registered_option(
    row: &VersionedRow<Model>,
    now_ms: i64,
) -> Option<RegisteredModelOption> {
    let r = &row.record;
    let id = r.id.trim();
    if id.is_empty() {
        return None;
    }
    let health = effective_model_health(&r.status, r.available, r.cooldown_until, now_ms);
    let source_plugin = non_empty_trimmed(r.meta.get("source_plugin"))
        .unwrap_or_else(|| crate::PLUGIN_NAME.to_string());
    let label = {
        let d = r.display_name.trim();
        if d.is_empty() { id.to_string() } else { d.to_string() }
    };
    let provider = (!r.provider.trim().is_empty()).then(|| r.provider.trim().to_string());
    let tier = (!r.tier.trim().is_empty()).then(|| r.tier.trim().to_string());
    let status = (!health.status.trim().is_empty()).then(|| health.status.trim().to_string());
    let mut aliases: Vec<String> = r
        .meta
        .get("aliases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| non_empty_trimmed(Some(v)))
        .filter(|a| a != id)
        .collect();
    aliases.sort();
    aliases.dedup();
    let available = health.available && !status_means_unavailable(&health.status);
    let meta_obj = r.meta.as_object();
    let surface = r.surface.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        .or_else(|| meta_obj.and_then(|m| non_empty_trimmed(m.get("surface"))));
    let bucket_id = r.bucket_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let effective_bucket_keys = extract_effective_bucket_keys(
        None,
        meta_obj,
        provider.as_deref(),
        surface.as_deref(),
        bucket_id.as_deref(),
    );
    let context_tiers = extract_context_tiers(None, meta_obj, r.max_tokens);
    let cooldown_until = r.cooldown_until.filter(|&ts| ts > now_ms);
    let last_error = r.last_error.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let cost_shorthand = meta_obj.and_then(|m| {
        non_empty_trimmed(m.get("cost_shorthand")).or_else(|| non_empty_trimmed(m.get("cost_summary")))
    });
    let in_config = meta_obj.and_then(|m| m.get("in_config").and_then(Value::as_bool));
    let source_links = extract_catalog_source_links(None, meta_obj);
    Some(RegisteredModelOption {
        id: id.to_string(),
        label,
        sources: vec![source_plugin.clone()],
        source_plugin,
        provider,
        tier,
        status,
        available,
        aliases,
        effective_bucket_keys,
        context_tiers,
        surface,
        bucket_id,
        no_limit: r.no_limit.then_some(true),
        cooldown_until,
        last_error,
        max_tokens: r.max_tokens,
        max_output_tokens: r.max_output_tokens,
        cost_shorthand,
        in_config,
        source_links,
    })
}

/// Lists all non-expired models registered by `plugins/models` as [`RegisteredModelOption`]s.
pub fn list_registered_model_options(
    store: &Store,
    now_ms: i64,
) -> Result<Vec<RegisteredModelOption>, String> {
    let rows = list_active_models(store, now_ms)?;
    Ok(rows.iter().filter_map(|r| model_row_to_registered_option(r, now_ms)).collect())
}

/// Projects a generic JSON model object (from a plugin table row, node body, static object payload,
/// or `UiModelCatalog` hook) into a [`RegisteredModelOption`].
pub fn model_option_from_json(
    val: &Value,
    default_source_plugin: &str,
) -> Option<RegisteredModelOption> {
    let obj = val.as_object()?;
    let meta_obj = obj.get("meta").and_then(Value::as_object);
    let raw_id = non_empty_trimmed(obj.get("slug"))
        .or_else(|| non_empty_trimmed(obj.get("id")))
        .or_else(|| non_empty_trimmed(obj.get("name")))?;
    let id = strip_model_prefix(&raw_id).trim().to_string();
    if id.is_empty() {
        return None;
    }
    let label = non_empty_trimmed(obj.get("display_name"))
        .or_else(|| non_empty_trimmed(obj.get("label")))
        .or_else(|| non_empty_trimmed(obj.get("title")))
        .or_else(|| non_empty_trimmed(obj.get("name")))
        .unwrap_or_else(|| id.clone());
    let source_plugin = non_empty_trimmed(obj.get("source_plugin"))
        .unwrap_or_else(|| default_source_plugin.to_string());
    let provider =
        non_empty_trimmed(obj.get("provider")).or_else(|| non_empty_trimmed(obj.get("backend")));
    let tier = non_empty_trimmed(obj.get("tier"));
    let status = non_empty_trimmed(obj.get("status"));
    let explicit_avail = obj.get("available").and_then(Value::as_bool).unwrap_or(true);
    let available =
        explicit_avail && !status.as_deref().is_some_and(status_means_unavailable);
    let mut aliases: Vec<String> = obj
        .get("aliases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(
            meta_obj
                .and_then(|m| m.get("aliases"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        )
        .filter_map(|v| non_empty_trimmed(Some(v)))
        .filter(|a| a != &id)
        .collect();
    if let Some(orig_id) = non_empty_trimmed(obj.get("id")) {
        if orig_id != id && !aliases.contains(&orig_id) {
            aliases.push(orig_id);
        }
    }
    aliases.sort();
    aliases.dedup();
    let surface = non_empty_trimmed(obj.get("surface"))
        .or_else(|| meta_obj.and_then(|m| non_empty_trimmed(m.get("surface"))));
    let bucket_id = non_empty_trimmed(obj.get("bucket_id"));
    let effective_bucket_keys = extract_effective_bucket_keys(
        Some(obj),
        meta_obj,
        provider.as_deref(),
        surface.as_deref(),
        bucket_id.as_deref(),
    );
    let max_tokens = obj.get("max_tokens").and_then(opt_i64);
    let max_output_tokens = obj.get("max_output_tokens").and_then(opt_i64);
    let context_tiers = extract_context_tiers(Some(obj), meta_obj, max_tokens);
    let no_limit = obj.get("no_limit").and_then(Value::as_bool).filter(|&b| b);
    let cooldown_until = obj.get("cooldown_until").and_then(opt_i64);
    let last_error = non_empty_trimmed(obj.get("last_error"));
    let cost_shorthand = non_empty_trimmed(obj.get("cost_shorthand")).or_else(|| {
        meta_obj.and_then(|m| {
            non_empty_trimmed(m.get("cost_shorthand"))
                .or_else(|| non_empty_trimmed(m.get("cost_summary")))
        })
    });
    let in_config = obj
        .get("in_config")
        .and_then(Value::as_bool)
        .or_else(|| meta_obj.and_then(|m| m.get("in_config").and_then(Value::as_bool)));
    let source_links = extract_catalog_source_links(Some(obj), meta_obj);
    Some(RegisteredModelOption {
        id,
        label,
        sources: vec![source_plugin.clone()],
        source_plugin,
        provider,
        tier,
        status,
        available,
        aliases,
        effective_bucket_keys,
        context_tiers,
        surface,
        bucket_id,
        no_limit,
        cooldown_until,
        last_error,
        max_tokens,
        max_output_tokens,
        cost_shorthand,
        in_config,
        source_links,
    })
}
