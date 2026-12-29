//! `SpareQuota` (Store scope): drains queued low-priority / `spare-quota` backlog tasks onto idle
//! worker agents when a tracked `quota_profiles` window approaches reset with unspent headroom, and
//! publishes smooth, hysteresis- and cooldown-guarded per-bucket concurrency scale-down state
//! (`swarm.spare_quota.scale`) when normalized headroom tightens toward `QuotaGuard` hard-stop.

mod scale;

use crate::actors::{TAG_ACTOR, TAG_AGENT, TAG_OFFLINE};
use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::edges::{STATUS_DONE, STATUS_TODO};
use crate::local_io::try_load_config;
use crate::path_locks::EVENT_CRON_TICK;
use crate::process::now_epoch_ms;
use crate::review_gate::{EDGE_ASSIGNED_TO, EDGE_WORKING_ON};
use crate::store_util::{has_tag, read_edges, read_nodes, read_state_typed};
use crate::task_dispatch::{split_state_node_key, TaskDispatchConfig};
use impromptu_core::agent::models_wire::{GuardrailAxis, QuotaConstraint, TAG_QUOTA_STATE};
use impromptu_core::state::{
    format_agent_command_id, AgentCommandBody, AgentCommandSpec, AgentCommandStatus, CommitOp,
    Handle, Node, Precondition, AGENT_COMMAND_KIND, STORE_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::{StoreAfterCommit};
use impromptu_core::agent::sha256_hex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use scale::{eq_ci, fraction_to_bps};
pub use scale::{
    classify_admission_class, classify_admission_class_with_state, classify_scope_node_admission,
    evaluate_bucket_scale, is_interactive_role_name, is_quota_scale_enabled_in_config_root,
    load_quota_scale_state, parse_virtual_model_aliases_from_root, quota_scale_query_for_node,
    quota_scale_state_from_nodes, read_quota_scale_state, BucketScaleEntry, BucketScaleInput,
    BucketScaleTransition, EffectiveQuotaCap, QuotaAdmissionClass, QuotaHeadroomSignal,
    QuotaScaleConfig, QuotaScalePhase, QuotaScaleQuery, QuotaScaleState, ScaleHold,
    DEFAULT_QUOTA_SCALE_COOLDOWN_MS, DEFAULT_QUOTA_SCALE_FLOOR_PCT,
    DEFAULT_QUOTA_SCALE_HYSTERESIS_PCT, DEFAULT_QUOTA_SCALE_MIN_CONCURRENT,
    DEFAULT_QUOTA_SCALE_START_PCT, DEFAULT_QUOTA_SCALE_STEPS, EVENT_TRACE_QUOTA_SCALE_CHANGED,
    FULL_SCALE_BPS, QUOTA_SCALE_P0_RESERVE_SLOTS, STATE_SPARE_QUOTA_SCALE,
    STATE_SPARE_QUOTA_SCALE_NODE_ID,
};

pub const SPARE_QUOTA_NAME: &str = "spare_quota";
pub const EVENT_TRACE_SPARE_QUOTA_DISPATCH: &str = "trace.spare_quota_dispatch";
pub const EVENT_TRACE_SPARE_QUOTA_DREAM: &str = "trace.spare_quota_dream";
pub const STATE_SPARE_QUOTA_DISPATCHED: &str = "swarm.spare_quota.dispatched";
pub const STATE_SPARE_QUOTA_DREAM: &str = "swarm.spare_quota.dream";
/// In-flight Dreaming command tracker owned exclusively by `SpareQuota` (`state:store:*`) so
/// `state:store:swarm.spare_quota.dream` and [`EVENT_TRACE_SPARE_QUOTA_DREAM`] are settled in
/// Store scope once `packages/knowledge` finishes [`OP_KNOWLEDGE_DREAM_CONSOLIDATE`].
pub const STATE_SPARE_QUOTA_DREAM_PENDING: &str = "swarm.spare_quota.dream_pending";
/// Canonical `agent_command` operation handled by `packages/knowledge` to consolidate distilled
/// offline Dream observations into `kb:*` artifacts and `kn-kb-index` (`specs/packages.md` §6.4).
pub const OP_KNOWLEDGE_DREAM_CONSOLIDATE: &str = "knowledge.dream_consolidate";

const KB_INDEX_MAX_BYTES: usize = 2048;
const MIN_LESSON_EVIDENCE_SESSIONS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingDreamCommand {
    cmd_id: String,
    runs_count: u64,
    digest: String,
    enqueued_at_ms: i64,
    bucket_key: String,
    provider: String,
    observations_count: usize,
    #[serde(default)]
    attempt: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct PendingDreamState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<PendingDreamCommand>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct DreamConsolidateReportWire {
    candidates_created: usize,
    candidates_updated: usize,
    lessons_promoted: usize,
    suppressed_dismissed: usize,
    index_id: Option<String>,
    index_bytes: usize,
    affected_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DreamObservationKind {
    TapeFriction,
    ResolvedDefect,
    DismissedProposal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct DreamObservation {
    kind: Option<DreamObservationKind>,
    session_id: String,
    fingerprint: String,
    title: String,
    summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    applies_when: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ref_id: Option<String>,
}

fn normalize_dream_fingerprint(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn sanitize_dream_tag_value(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_slash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
            prev_slash = false;
        } else if ch == '/' && !out.is_empty() && !prev_slash {
            out.push('/');
            prev_slash = true;
        } else if (ch.is_whitespace() || ch == ':') && !out.ends_with('_') {
            out.push('_');
            prev_slash = false;
        }
    }
    out.trim_matches(|c| matches!(c, '_' | '-' | '.' | '/')).to_string()
}

/// Computes the canonical SHA-256 digest matching `packages/knowledge::dream_observations_digest`
/// so repeated idle ticks with identical observations are suppressed without Store writes.
fn dream_observations_digest(
    observations: &[DreamObservation],
    min_evidence_sessions: Option<usize>,
    max_index_bytes: Option<usize>,
    rebuild_index: Option<bool>,
) -> String {
    let mut lines: BTreeSet<String> = BTreeSet::new();
    for obs in observations {
        let kind = match obs.kind.unwrap_or(DreamObservationKind::TapeFriction) {
            DreamObservationKind::TapeFriction => "tape",
            DreamObservationKind::ResolvedDefect => "defect",
            DreamObservationKind::DismissedProposal => "dismissed",
        };
        let fp = normalize_dream_fingerprint(&obs.fingerprint);
        let sess = normalize_dream_fingerprint(&obs.session_id);
        let aw = obs.applies_when.as_deref().map(sanitize_dream_tag_value).unwrap_or_default();
        let ref_id = obs.ref_id.as_deref().unwrap_or("").trim();
        let mut tags: Vec<String> = obs
            .tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        tags.sort();
        tags.dedup();
        lines.insert(format!(
            "{kind}|{fp}|{sess}|{}|{}|{aw}|{ref_id}|{}",
            obs.title.trim(),
            obs.summary.trim(),
            tags.join(",")
        ));
    }
    let mut buf = format!(
        "min={};max={};rebuild={};",
        min_evidence_sessions.unwrap_or(MIN_LESSON_EVIDENCE_SESSIONS),
        max_index_bytes.unwrap_or(KB_INDEX_MAX_BYTES),
        rebuild_index.unwrap_or(true)
    );
    for line in lines {
        buf.push_str(&line);
        buf.push('\n');
    }
    sha256_hex(buf.as_bytes())
}

async fn resolve_dream_command_target(sf: &StateFn) -> Result<Handle, String> {
    let actors = read_nodes(sf, &format!("nodes?tags={TAG_ACTOR}")).await?;
    let mut first_online_agent: Option<String> = None;
    for actor in &actors {
        if actor.deleted
            || !has_tag(&actor.tags, TAG_AGENT)
            || has_tag(&actor.tags, TAG_OFFLINE)
        {
            continue;
        }
        if has_tag(&actor.tags, "role:lead") {
            return Ok(Handle::Role("lead".to_string()));
        }
        if actor.id.starts_with("agent:")
            && first_online_agent.as_ref().is_none_or(|cur| actor.id < *cur)
        {
            first_online_agent = Some(actor.id.clone());
        }
    }
    if let Some(agent_id) = first_online_agent {
        if let Ok(h) = Handle::parse(&agent_id) {
            return Ok(h);
        }
    }
    Ok(Handle::Role("lead".to_string()))
}

pub const DEFAULT_SPARE_RESET_HORIZON_MS: i64 = 30 * 60 * 1_000;
pub const DEFAULT_SPARE_MIN_REMAINING_PCT: u8 = 25;
pub const DEFAULT_SPARE_MAX_DISPATCH_PER_TICK: usize = 2;
pub const DEFAULT_SPARE_HIGH_PRIORITY_MAX: u8 = 1;
pub const DEFAULT_SPARE_MIN_BACKLOG_PRIORITY: u8 = 3;
pub const DEFAULT_SPARE_WAKE_ROLE_TAG: &str = "role:worker";
pub const DEFAULT_DREAM_COOLDOWN_MS: i64 = 24 * 60 * 60 * 1_000;
pub const DEFAULT_DREAM_MAX_OBSERVATIONS: usize = 64;
pub const DEFAULT_DREAM_MIN_EVIDENCE_SESSIONS: usize = MIN_LESSON_EVIDENCE_SESSIONS;
pub const DEFAULT_DREAM_MAX_INDEX_BYTES: usize = KB_INDEX_MAX_BYTES;

pub const DEFAULT_QUOTA_BUCKET_STALE_AFTER_MS: i64 = 900_000;

const TABLE_QUOTA_PROFILES_KEY: &str = "table:quota_profiles?file=telemetry.db";
const TABLE_MODELS_KEY: &str = "table:models?limit=10000";
const STATE_QUOTA_MARK_PREFIX: &str = "quota.mark.";
const STATE_QUOTA_CLEARED_PREFIX: &str = "quota.cleared.";
const MAX_TRACKED_DISPATCH_RECORDS: usize = 512;

fn default_true() -> bool {
    true
}
fn default_reset_horizon_ms() -> i64 {
    DEFAULT_SPARE_RESET_HORIZON_MS
}
fn default_min_remaining_pct() -> u8 {
    DEFAULT_SPARE_MIN_REMAINING_PCT
}
fn default_max_dispatch_per_tick() -> usize {
    DEFAULT_SPARE_MAX_DISPATCH_PER_TICK
}
fn default_high_priority_max() -> u8 {
    DEFAULT_SPARE_HIGH_PRIORITY_MAX
}
fn default_min_backlog_priority() -> u8 {
    DEFAULT_SPARE_MIN_BACKLOG_PRIORITY
}
fn default_backlog_tags() -> Vec<String> {
    vec!["spare-quota".into(), "backlog".into()]
}
fn default_wake_role_tag() -> String {
    DEFAULT_SPARE_WAKE_ROLE_TAG.into()
}
fn default_dream_cooldown_ms() -> i64 {
    DEFAULT_DREAM_COOLDOWN_MS
}
fn default_dream_max_observations() -> usize {
    DEFAULT_DREAM_MAX_OBSERVATIONS
}
fn default_dream_min_evidence_sessions() -> usize {
    DEFAULT_DREAM_MIN_EVIDENCE_SESSIONS
}
fn default_dream_max_index_bytes() -> usize {
    DEFAULT_DREAM_MAX_INDEX_BYTES
}

/// Persisted watermark & idempotency digest for offline Dreaming under [`STATE_SPARE_QUOTA_DREAM`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DreamWatermarkState {
    pub last_dream_ms: i64,
    pub last_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_bucket_key: Option<String>,
    pub runs_count: u64,
    pub last_observations_count: usize,
    pub last_lessons_promoted: usize,
    pub last_candidates_created: usize,
    pub last_suppressed_dismissed: usize,
    pub last_index_bytes: usize,
}

/// One persisted per-window dispatch dedup entry under [`STATE_SPARE_QUOTA_DISPATCHED`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpareDispatchRecord {
    pub bucket_key: String,
    pub reset_time_ms: i64,
    pub task_id: String,
    pub target: String,
    pub dispatched_at_ms: i64,
}

/// Persisted dedup state for [`SpareQuota`], automatically pruned once `reset_time_ms <= now_ms`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpareQuotaState {
    pub records: Vec<SpareDispatchRecord>,
}

/// Decoded projection of a `models` row read via `table:models` to map models onto quota buckets.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SpareQuotaModelRow {
    pub id: String,
    pub provider: String,
    pub bucket_id: Option<String>,
    pub meta: Value,
}

impl SpareQuotaModelRow {
    fn candidate_bucket_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        let mut push = |raw: String| {
            let t = raw.trim();
            if !t.is_empty() && !keys.iter().any(|k: &String| eq_ci(k, t)) {
                keys.push(t.to_ascii_lowercase());
            }
        };
        if let Some(bk) = self.meta.get("bucket_key").and_then(Value::as_str) {
            push(bk.to_string());
        }
        if let Some(bid) = self.bucket_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let prov = self.provider.trim();
            if !prov.is_empty() {
                push(format!("{prov}:{bid}"));
            }
            push(bid.to_string());
        }
        if let Some(slot) = self
            .meta
            .get("slot_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if slot.starts_with("slot:") {
                push(slot.to_string());
            } else {
                push(format!("slot:{slot}"));
            }
        }
        keys
    }

    fn model_names(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        let id = self.id.trim().to_ascii_lowercase();
        if !id.is_empty() {
            let prov = self.provider.trim().to_ascii_lowercase();
            if !prov.is_empty() && !id.contains(':') && !id.contains('/') {
                names.insert(format!("{prov}:{id}"));
                names.insert(format!("{prov}/{id}"));
            }
            names.insert(id);
        }
        for alias in self
            .meta
            .get("aliases")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            names.insert(alias);
        }
        names.into_iter().collect()
    }
}

fn parse_typed_constraints(v: &Value) -> Vec<QuotaConstraint> {
    let items: Vec<Value> = match v {
        Value::Array(arr) => arr.clone(),
        Value::String(s) => serde_json::from_str::<Vec<Value>>(s).unwrap_or_default(),
        _ => return Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|item| serde_json::from_value::<QuotaConstraint>(item).ok())
        .collect()
}

fn parse_json_obj_or_str(v: &Value) -> Option<serde_json::Map<String, Value>> {
    match v {
        Value::Object(m) => Some(m.clone()),
        Value::String(s) => serde_json::from_str::<serde_json::Map<String, Value>>(s).ok(),
        _ => None,
    }
}

/// Decoded projection of a compositional `quota_profiles` row read via `table:quota_profiles`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SpareQuotaProfileRow {
    pub bucket_key: String,
    pub provider: String,
    pub surface: String,
    pub rollup_group: Option<String>,
    pub bucket_id: String,
    pub pool_kind: String,
    pub sharing_scope: String,
    pub stale_after_ms: i64,
    pub updated_ms: i64,
    pub errors_429_tracked: bool,
    pub circuit_open_until_ms: Option<i64>,
    pub constraints: Value,
    pub health_signals: Value,
    pub meta: Value,
}

impl SpareQuotaProfileRow {
    fn meta_obj(&self) -> Option<serde_json::Map<String, Value>> {
        parse_json_obj_or_str(&self.meta)
    }

    fn typed_constraints(&self) -> Vec<QuotaConstraint> {
        parse_typed_constraints(&self.constraints)
    }

    fn models(&self) -> Vec<String> {
        self.meta_obj()
            .and_then(|m| m.get("models").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
            .collect()
    }

    fn mark_keys(&self) -> Vec<String> {
        let mut keys = BTreeSet::new();
        for raw in [
            Some(self.bucket_key.as_str()),
            Some(self.provider.as_str()),
            Some(self.bucket_id.as_str()),
            self.rollup_group.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let t = raw.trim();
            if !t.is_empty() {
                keys.insert(t.to_ascii_lowercase());
            }
        }
        for m in self.models() {
            keys.insert(m.to_ascii_lowercase());
        }
        keys.into_iter().collect()
    }

    fn is_unmetered(&self) -> bool {
        let cs = self.typed_constraints();
        !cs.is_empty() && cs.iter().all(|c| matches!(c, QuotaConstraint::Unmetered { .. }))
    }

    fn effective_stale_after_ms(&self) -> i64 {
        if self.stale_after_ms > 0 {
            self.stale_after_ms
        } else {
            self.meta_obj()
                .and_then(|m| m.get("staleAfterMs").and_then(Value::as_i64))
                .filter(|&ms| ms > 0)
                .unwrap_or(DEFAULT_QUOTA_BUCKET_STALE_AFTER_MS)
        }
    }

    /// Picks the soonest resetting `rolling_budget` / `credit_balance` within `(0, horizon_ms]`
    /// and clamps its available fraction by every sibling binding budget constraint on the same
    /// profile (so e.g. a 70%-free 5h window never drains a 5%-remaining 7d cap). Returns
    /// `(time_to_reset_ms, reset_at_ms, effective_remaining_fraction)`.
    pub fn spare_reset_candidate(
        &self,
        now_ms: i64,
        horizon_ms: i64,
    ) -> Option<(i64, i64, f64)> {
        if self.is_unmetered() {
            return None;
        }
        if self.effective_headroom_and_block(now_ms).1.is_some() {
            return None;
        }
        let stale_after_ms = self.effective_stale_after_ms();
        let profile_fresh =
            self.updated_ms > 0 && now_ms.saturating_sub(self.updated_ms) <= stale_after_ms;
        let cs = self.typed_constraints();
        let mut sibling_floor: f64 = 1.0;
        let mut best: Option<(i64, i64, f64)> = None;
        for c in &cs {
            let reset_opt = match c {
                QuotaConstraint::RollingBudget { reset_at_ms, .. }
                | QuotaConstraint::CreditBalance { reset_at_ms, .. } => *reset_at_ms,
                _ => continue,
            };
            if reset_opt.is_none() && !profile_fresh {
                continue;
            }
            let Some(rem) = c.remaining_fraction_at(now_ms) else {
                continue;
            };
            sibling_floor = sibling_floor.min(rem);
            if let Some(reset_ms) = reset_opt {
                let ttr = reset_ms.saturating_sub(now_ms);
                if ttr > 0 && ttr <= horizon_ms {
                    let replace = best
                        .as_ref()
                        .is_none_or(|(prev_ttr, _, prev_rem)| {
                            ttr < *prev_ttr || (ttr == *prev_ttr && rem > *prev_rem)
                        });
                    if replace {
                        best = Some((ttr, reset_ms, rem));
                    }
                }
            }
        }
        best.map(|(ttr, reset_ms, rem)| (ttr, reset_ms, rem.min(sibling_floor)))
    }

    /// Computes the tightest fresh normalized headroom signal and any active profile-level
    /// hard-stop reason across all compositional `QuotaConstraint` entries, matching
    /// `QuotaProfile::min_remaining_fraction_at` and `QuotaProfile::routing_block_until_ms`.
    pub fn effective_headroom_and_block(
        &self,
        now_ms: i64,
    ) -> (Option<QuotaHeadroomSignal>, Option<String>) {
        if self.is_unmetered() {
            return (None, None);
        }
        if self.circuit_open_until_ms.is_some_and(|u| u > now_ms) {
            return (
                Some(QuotaHeadroomSignal {
                    fraction: 0.0,
                    bps: 0,
                    source: "circuit_open_until_ms".into(),
                }),
                Some("circuit_open_until_ms active".into()),
            );
        }
        let stale_after_ms = self.effective_stale_after_ms();
        let profile_fresh =
            self.updated_ms > 0 && now_ms.saturating_sub(self.updated_ms) <= stale_after_ms;
        let mut tightest: Option<(f64, String)> = None;
        let mut block_reason: Option<String> = None;
        let mut record = |candidate: f64, source: &str| {
            if candidate.is_finite() {
                let clamped = candidate.clamp(0.0, 1.0);
                if tightest.as_ref().is_none_or(|(prev, _)| clamped < *prev) {
                    tightest = Some((clamped, source.to_string()));
                }
            }
        };

        for c in &self.typed_constraints() {
            match c {
                QuotaConstraint::RollingBudget { id, reset_at_ms, .. } => {
                    let valid = match reset_at_ms {
                        Some(rt) => *rt > now_ms,
                        None => profile_fresh,
                    };
                    if valid {
                        if let Some(rem) = c.remaining_fraction_at(now_ms) {
                            let src = format!("rolling_budget.{id}");
                            record(rem, &src);
                            if rem <= 0.0 {
                                block_reason = Some(format!("{src} exhausted"));
                            }
                        }
                    }
                }
                QuotaConstraint::RateLimit { id, retry_after_ms, axes, .. } => {
                    if let Some(ms) = retry_after_ms.filter(|&m| m > 0) {
                        if self.updated_ms.saturating_add(ms) > now_ms {
                            let src = format!("rate_limit.{id}.retry_after_ms");
                            record(0.0, &src);
                            block_reason = Some(format!("{src} active"));
                        }
                    }
                    for ax in axes {
                        let valid = match ax.reset_at_ms {
                            Some(rt) => rt > now_ms,
                            None => profile_fresh,
                        };
                        if !valid {
                            continue;
                        }
                        if let Some(rem) = ax.remaining_fraction_at(now_ms) {
                            let src = format!("rate_limit.{}", ax.unit);
                            record(rem, &src);
                            if rem <= 0.0 && ax.reset_at_ms.is_some_and(|rt| rt > now_ms) {
                                block_reason = Some(format!("{src} exhausted"));
                            }
                        }
                    }
                }
                QuotaConstraint::CreditBalance { id, reset_at_ms, .. } => {
                    let valid = match reset_at_ms {
                        Some(rt) => *rt > now_ms,
                        None => profile_fresh,
                    };
                    if valid {
                        if let Some(rem) = c.remaining_fraction_at(now_ms) {
                            let src = format!("credit_balance.{id}");
                            record(rem, &src);
                            if rem <= 0.0 {
                                block_reason = Some(format!("{src} exhausted"));
                            }
                        }
                    }
                }
                QuotaConstraint::SharedPoolGuardrail {
                    require_overload,
                    endpoint_overloaded,
                    would_trigger,
                    sample_ts_ms,
                    axes,
                    ..
                } => {
                    let guardrail_fresh = match sample_ts_ms {
                        Some(ts) if *ts > 0 => now_ms.saturating_sub(*ts) <= stale_after_ms,
                        _ => profile_fresh,
                    };
                    if guardrail_fresh {
                        if *would_trigger == Some(true) {
                            record(0.0, "guardrail.would_trigger");
                            block_reason = Some("guardrail.would_trigger".into());
                        } else if let Some(rem) = c.remaining_fraction_at(now_ms) {
                            let binding_axis = axes
                                .iter()
                                .filter_map(|ax| {
                                    GuardrailAxis::proximity(ax).map(|p| (ax.axis.as_str(), p))
                                })
                                .fold(None::<(&str, f64)>, |acc, cur| match acc {
                                    Some((prev_name, prev_p)) if prev_p >= cur.1 => {
                                        Some((prev_name, prev_p))
                                    }
                                    _ => Some(cur),
                                })
                                .map(|(name, _)| name)
                                .unwrap_or("axis");
                            let src = format!("guardrail.{binding_axis}");
                            record(rem, &src);
                            if rem <= 0.0
                                && *would_trigger != Some(false)
                                && (!*require_overload || *endpoint_overloaded == Some(true))
                            {
                                block_reason = Some(format!("{src} exhausted"));
                            }
                        }
                    }
                }
                QuotaConstraint::ProvisionedCapacity { id, .. } if profile_fresh => {
                    if let Some(rem) = c.remaining_fraction_at(now_ms) {
                        record(rem, &format!("provisioned_capacity.{id}"));
                    }
                }
                QuotaConstraint::LocalCapacity { id, .. } if profile_fresh => {
                    if let Some(rem) = c.remaining_fraction_at(now_ms) {
                        record(rem, &format!("local_capacity.{id}"));
                    }
                }
                _ => {}
            }
        }

        let meta = self.meta_obj();
        if profile_fresh {
            if let Some(util) = meta
                .as_ref()
                .and_then(|m| m.get("utilizationPct15m"))
                .and_then(Value::as_f64)
                .filter(|u| u.is_finite() && *u >= 0.0)
            {
                record(1.0 - util / 100.0, "utilizationPct15m");
            }
        }

        if let Some(dial) = meta.as_ref().and_then(|m| m.get("dial")).and_then(Value::as_object) {
            let dial_stale = dial
                .get("staleAfterMs")
                .and_then(Value::as_i64)
                .filter(|&ms| ms > 0)
                .unwrap_or(stale_after_ms);
            let dial_fresh = match dial.get("tsMs").and_then(Value::as_i64) {
                Some(ts) if ts > 0 => now_ms.saturating_sub(ts) <= dial_stale,
                Some(_) => false,
                None => profile_fresh,
            };
            if dial_fresh {
                let ratio = dial
                    .get("ratio")
                    .and_then(Value::as_f64)
                    .filter(|r| r.is_finite() && *r >= 0.0);
                let cap = dial.get("cap").and_then(Value::as_f64);
                let val = dial.get("value").and_then(Value::as_f64);
                if let Some(r) = ratio {
                    record(1.0 - r, "dial");
                } else if cap == Some(0.0) {
                    record(0.0, "dial");
                } else if let (Some(v), Some(c)) = (val, cap) {
                    if v.is_finite() && v >= 0.0 && c.is_finite() && c > 0.0 {
                        record(1.0 - v / c, "dial");
                    }
                }
            }
        }

        if let Some(metrics) =
            meta.as_ref().and_then(|m| m.get("metrics5m")).and_then(Value::as_array)
        {
            for m in metrics.iter().filter_map(Value::as_object) {
                let metric_fresh = match m.get("tsMs").and_then(Value::as_i64) {
                    Some(ts) if ts > 0 => now_ms.saturating_sub(ts) <= stale_after_ms,
                    Some(_) => false,
                    None => profile_fresh,
                };
                if !metric_fresh {
                    continue;
                }
                let id = m.get("id").and_then(Value::as_str).map(str::trim).unwrap_or("");
                let label =
                    if id.is_empty() { "metrics5m".to_string() } else { format!("metrics5m.{id}") };
                let usage = m
                    .get("accountMine")
                    .and_then(Value::as_f64)
                    .or_else(|| m.get("localMine").and_then(Value::as_f64));
                let level = m.get("level").and_then(Value::as_f64);
                let share_limit = m.get("shareLimit").and_then(Value::as_f64);
                let share_usage = m.get("shareUsage").and_then(Value::as_f64);
                let floor_pos = m.get("minFloor").and_then(Value::as_f64).is_some_and(|f| f > 0.0);
                let blocked = !floor_pos
                    && match (level, share_limit) {
                        (Some(l), Some(s)) => l == 0.0 && s == 0.0,
                        (Some(l), None) => l == 0.0,
                        (None, Some(s)) => s == 0.0,
                        (None, None) => false,
                    };
                // Mirror `GuardrailAxis::effective_ceiling`: never clamp a share-limited metric
                // with an explicit null or lagging-zero `pool` denominator (while usage > 0)
                // down to `minFloor`/`level`, which makes healthy pools look 0% remaining.
                let has_positive_usage = usage.is_some_and(|u| u.is_finite() && u > 0.0)
                    || share_usage.is_some_and(|su| su.is_finite() && su > 0.0);
                let missing_pool_denom = share_limit.is_some_and(|s| s.is_finite() && s > 0.0)
                    && has_positive_usage
                    && m.get("pool")
                        .is_some_and(|v| v.as_f64().is_none_or(|p| !p.is_finite() || p <= 0.0));
                if blocked {
                    record(0.0, &label);
                } else if !missing_pool_denom {
                    let ratio = match (usage, level, share_usage, share_limit) {
                        (Some(u), Some(l), _, _) if l > 0.0 => Some(u / l),
                        (_, _, Some(su), Some(sl)) if sl > 0.0 => Some(su / sl),
                        (Some(u), _, _, Some(sl)) if sl > 0.0 && u == 0.0 => Some(0.0),
                        _ => None,
                    };
                    if let Some(r) = ratio.filter(|r| r.is_finite() && *r >= 0.0) {
                        record(1.0 - r, &label);
                    }
                }
            }
        }

        let sig = tightest.map(|(fraction, source)| QuotaHeadroomSignal {
            fraction,
            bps: fraction_to_bps(fraction),
            source,
        });
        (sig, block_reason)
    }

    fn matches_task(&self, task: &Node) -> bool {
        let models = self.models();
        let has_constraint = task.tags.iter().any(|t| {
            t.starts_with("model:") || t.starts_with("provider:") || t.starts_with("pool:")
        });
        if !has_constraint {
            return false;
        }
        for tag in &task.tags {
            if let Some(m) = tag.strip_prefix("model:") {
                if eq_ci(m, &self.bucket_key)
                    || eq_ci(m, &self.bucket_id)
                    || models.iter().any(|bm| eq_ci(m, bm))
                {
                    return true;
                }
            } else if let Some(p) = tag.strip_prefix("provider:") {
                if eq_ci(p, &self.provider) || eq_ci(p, &self.surface) {
                    return true;
                }
            } else if let Some(pool) = tag.strip_prefix("pool:") {
                if eq_ci(pool, &self.bucket_key)
                    || eq_ci(pool, &self.bucket_id)
                    || self.rollup_group.as_deref().is_some_and(|rg| eq_ci(pool, rg))
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Store-scoped spare-quota backlog scheduler and smooth quota-headroom concurrency scaler
/// (`name() == "spare_quota"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpareQuota {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Maximum milliseconds before `reset_time_ms` during which spare quota may drain backlog.
    #[serde(default = "default_reset_horizon_ms")]
    pub reset_horizon_ms: i64,
    /// Minimum remaining bucket percentage (`1..=100`) required to treat capacity as spare.
    #[serde(default = "default_min_remaining_pct")]
    pub min_remaining_pct: u8,
    /// Maximum backlog tasks dispatched on a single `cron.tick` (0 disables dispatch).
    #[serde(default = "default_max_dispatch_per_tick")]
    pub max_dispatch_per_tick: usize,
    /// Yield when any unparked `task + status:todo` card with `priority <= high_priority_max` waits.
    #[serde(default = "default_true")]
    pub reserve_for_high_priority: bool,
    #[serde(default = "default_high_priority_max")]
    pub high_priority_max: u8,
    /// Minimum numeric task priority (`0..=4`, default `3` = P3/P4) treated as backlog even without `backlog_tags`.
    #[serde(default = "default_min_backlog_priority")]
    pub min_backlog_priority: u8,
    /// Explicit task tags (e.g. `["spare-quota", "backlog"]`) opting queued tasks into spare-quota draining.
    #[serde(default = "default_backlog_tags")]
    pub backlog_tags: Vec<String>,
    /// Required tag on online idle agent Actor nodes selected for wake delivery (empty allows any online idle agent).
    #[serde(default = "default_wake_role_tag")]
    pub wake_role_tag: String,
    /// Enable opportunistic offline Dreaming memory consolidation when spare quota is available.
    #[serde(default = "default_true")]
    pub dream_enabled: bool,
    /// Minimum milliseconds between offline Dreaming consolidation runs (default 24h).
    #[serde(default = "default_dream_cooldown_ms")]
    pub dream_cooldown_ms: i64,
    /// Maximum distilled observations consolidated per Dreaming cycle.
    #[serde(default = "default_dream_max_observations")]
    pub dream_max_observations: usize,
    /// Minimum independent sessions required before promoting a candidate lesson into global `kb:lessons`.
    #[serde(default = "default_dream_min_evidence_sessions")]
    pub dream_min_evidence_sessions: usize,
    /// Strict byte cap for the rebuilt `kb:index` document (`<= 2048`).
    #[serde(default = "default_dream_max_index_bytes")]
    pub dream_max_index_bytes: usize,
    /// Smooth hysteresis-guarded concurrency scale-down policy (omitted when default for rollback safety).
    #[serde(default, skip_serializing_if = "QuotaScaleConfig::is_default")]
    pub scale_down: QuotaScaleConfig,
    /// Host `config.toml` path supplied via `plugin/hello` (or [`Self::with_config_path`]) to read
    /// `[[models.virtual]]` aliases and optional pool cap summaries for scale transition traces.
    #[serde(skip)]
    pub config_path: Option<PathBuf>,
}

impl Default for SpareQuota {
    fn default() -> Self {
        Self {
            enabled: true,
            reset_horizon_ms: default_reset_horizon_ms(),
            min_remaining_pct: default_min_remaining_pct(),
            max_dispatch_per_tick: default_max_dispatch_per_tick(),
            reserve_for_high_priority: true,
            high_priority_max: default_high_priority_max(),
            min_backlog_priority: default_min_backlog_priority(),
            backlog_tags: default_backlog_tags(),
            wake_role_tag: default_wake_role_tag(),
            dream_enabled: true,
            dream_cooldown_ms: default_dream_cooldown_ms(),
            dream_max_observations: default_dream_max_observations(),
            dream_min_evidence_sessions: default_dream_min_evidence_sessions(),
            dream_max_index_bytes: default_dream_max_index_bytes(),
            scale_down: QuotaScaleConfig::default(),
            config_path: None,
        }
    }
}

impl Plugin for SpareQuota {
    fn name(&self) -> &str {
        SPARE_QUOTA_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.validate()?;
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                SPARE_QUOTA_NAME,
                [EVENT_CRON_TICK],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        cfg.on_tick(&inp.event.payload, &sf).await
                    }
                },
            ),
            "Drain queued low-priority and spare-quota backlog tasks near quota reset and publish hysteresis-guarded concurrency scale-down state when headroom tightens.",
            &[
                EVENT_WAKE_DELIVER,
                EVENT_TRACE_SPARE_QUOTA_DISPATCH,
                EVENT_TRACE_SPARE_QUOTA_DREAM,
                EVENT_TRACE_QUOTA_SCALE_CHANGED,
            ],
            &[
                TABLE_QUOTA_PROFILES_KEY,
                TABLE_MODELS_KEY,
                "node:*",
                "nodes?*",
                "edges?*",
                "swarm.spare_quota.*",
            ],
            &["swarm.spare_quota.*"],
            &["store"],
        ));
        Ok(())
    }
}

#[derive(Default)]
struct TickSink {
    out: Output,
    ops: Vec<CommitOp>,
    emits: Vec<Event>,
}

impl TickSink {
    fn put_state(&mut self, key: &str, val: Value) {
        self.out = std::mem::take(&mut self.out).with_state_put(key, val);
    }

    fn delete_state(&mut self, key: &str) {
        self.out = std::mem::take(&mut self.out).with_state_delete(key);
    }

    fn finish(mut self) -> Output {
        if !self.ops.is_empty() {
            self.out = self.out.with_emit(
                StoreAfterCommit {
                    preconditions: Vec::new(),
                    ops: self.ops,
                    on_ok_emit: self.emits,
                }
                .into_event(),
            );
        }
        self.out
    }
}

struct ScaleReconcileCtx<'a> {
    sf: &'a StateFn,
    raw_buckets: &'a [SpareQuotaProfileRow],
    marks: &'a QuotaMarkSnapshot,
    prev_scale: Option<&'a QuotaScaleState>,
    now_ms: i64,
}

impl SpareQuota {
    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let parsed: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid spare_quota config: {e}"))?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.reset_horizon_ms < 0 {
            return Err("spare_quota.reset_horizon_ms must be >= 0".into());
        }
        if !(1..=100).contains(&self.min_remaining_pct) {
            return Err("spare_quota.min_remaining_pct must be within 1..=100".into());
        }
        if self.high_priority_max > 4 {
            return Err("spare_quota.high_priority_max must be within 0..=4".into());
        }
        if self.min_backlog_priority > 4 {
            return Err("spare_quota.min_backlog_priority must be within 0..=4".into());
        }
        self.scale_down.validate()?;
        if self.scale_down.enabled && self.scale_down.start_pct > self.min_remaining_pct {
            return Err(format!(
                "spare_quota.scale_down.start_pct ({}) must be <= spare_quota.min_remaining_pct ({})",
                self.scale_down.start_pct, self.min_remaining_pct
            ));
        }
        Ok(())
    }

    /// Binds and validates the host `config.toml` path used to load `[[models.virtual]]` aliases.
    pub fn with_config_path(mut self, config_path: Option<PathBuf>) -> Result<Self, String> {
        if let Some(ref cp) = config_path {
            if cp.exists() {
                let root: Value = try_load_config(cp)?;
                let _ = parse_virtual_model_aliases_from_root(&root, cp)?;
            }
        }
        self.config_path = config_path;
        Ok(self)
    }

    pub async fn on_tick(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let can_run_spare =
            (self.max_dispatch_per_tick > 0 || self.dream_enabled) && self.reset_horizon_ms > 0;
        let now_ms = payload.get("now_ms").and_then(Value::as_i64).unwrap_or_else(now_epoch_ms);

        let prev_scale: Option<QuotaScaleState> =
            read_state_typed(sf, STATE_SPARE_QUOTA_SCALE).await?;
        let mut sink = TickSink::default();

        if !self.scale_down.enabled && !can_run_spare {
            if let Some(prev) = prev_scale {
                self.clear_disabled_scale_state(&prev, now_ms, &mut sink);
            }
            return Ok(sink.finish());
        }

        let raw_buckets: Vec<SpareQuotaProfileRow> =
            read_state_typed(sf, TABLE_QUOTA_PROFILES_KEY).await?.unwrap_or_default();
        let has_metered =
            raw_buckets.iter().any(|b| !b.bucket_key.trim().is_empty() && !b.is_unmetered());
        let marks =
            if has_metered { load_quota_marks(sf, now_ms).await? } else { QuotaMarkSnapshot::default() };

        let active_scaled: BTreeSet<String> = if self.scale_down.enabled {
            self.reconcile_scale_state(
                ScaleReconcileCtx {
                    sf,
                    raw_buckets: &raw_buckets,
                    marks: &marks,
                    prev_scale: prev_scale.as_ref(),
                    now_ms,
                },
                &mut sink,
            )
            .await?
        } else {
            if let Some(prev) = prev_scale {
                self.clear_disabled_scale_state(&prev, now_ms, &mut sink);
            }
            BTreeSet::new()
        };

        if !can_run_spare {
            return Ok(sink.finish());
        }

        let eligible =
            self.filter_eligible_buckets(raw_buckets, &marks.cooled, &active_scaled, now_ms);
        let mut st: SpareQuotaState =
            read_state_typed(sf, STATE_SPARE_QUOTA_DISPATCHED).await?.unwrap_or_default();
        let prev_len = st.records.len();
        st.records.retain(|r| r.reset_time_ms > now_ms);
        let pruned = st.records.len() != prev_len;

        let settled_dream = if self.dream_enabled {
            self.try_settle_pending_dream(sf, now_ms).await?
        } else {
            None
        };
        let attach_dream = |mut out: Output, dream: Option<StoreAfterCommit>| {
            if let Some(commit) = dream {
                out = out.with_emit(commit.into_event());
            }
            out
        };

        let finish_early =
            |mut sink: TickSink, pruned: bool, st: &SpareQuotaState, dream: Option<StoreAfterCommit>| {
                if pruned {
                    sink.put_state(STATE_SPARE_QUOTA_DISPATCHED, json!(st));
                }
                attach_dream(sink.finish(), dream)
            };
        if eligible.is_empty() {
            return Ok(finish_early(sink, pruned, &st, settled_dream));
        }

        let todo_tasks = read_nodes(sf, &format!("nodes?tags=task,{STATUS_TODO}")).await?;
        let unparked_todo: Vec<Node> =
            todo_tasks.into_iter().filter(|t| !t.deleted && !is_task_parked(t)).collect();
        if self.reserve_for_high_priority
            && unparked_todo.iter().any(|t| {
                !self.has_explicit_backlog_tag(t) && task_priority(t) <= self.high_priority_max
            })
        {
            return Ok(finish_early(sink, pruned, &st, settled_dream));
        }

        let mut dispatched_any = false;

        if self.max_dispatch_per_tick > 0 {
            let mut backlog: Vec<Node> =
                unparked_todo.into_iter().filter(|t| self.is_backlog_candidate(t)).collect();
            if !backlog.is_empty() {
                let mut idle_workers = self.find_idle_workers(sf).await?;
                if !idle_workers.is_empty() {
                    let assigned_map = load_assigned_map(sf).await?;
                    backlog.sort_by(|a, b| {
                        b_flag(self.has_explicit_backlog_tag(a))
                            .cmp(&b_flag(self.has_explicit_backlog_tag(b)))
                            .then_with(|| task_priority(a).cmp(&task_priority(b)))
                            .then_with(|| a.id.cmp(&b.id))
                    });

                    let (d_ops, d_emits) = self.dispatch_eligible_buckets(
                        &eligible,
                        &backlog,
                        &mut idle_workers,
                        &assigned_map,
                        now_ms,
                        &mut st,
                    );
                    if !d_ops.is_empty() {
                        dispatched_any = true;
                        sink.ops.extend(d_ops);
                        sink.emits.extend(d_emits);
                    }
                }
            }
        }
        if st.records.len() > MAX_TRACKED_DISPATCH_RECORDS {
            let drop_n = st.records.len() - MAX_TRACKED_DISPATCH_RECORDS;
            st.records.drain(0..drop_n);
        }

        if pruned || dispatched_any {
            sink.put_state(STATE_SPARE_QUOTA_DISPATCHED, json!(st));
        }
        let out = sink.finish();

        // Settle a completed `knowledge.dream_consolidate` run or enqueue the next one in its own
        // CAS-guarded `StoreAfterCommit`: `packages/knowledge` stays the sole owner of KB artifacts
        // while `SpareQuota` stays the sole owner of `state:store:swarm.spare_quota.dream*` and
        // `EVENT_TRACE_SPARE_QUOTA_DREAM`, isolated from backlog wake delivery.
        let dream_commit = match settled_dream {
            Some(commit) => Some(commit),
            None => self.maybe_plan_dream(sf, &eligible, now_ms).await?,
        };
        Ok(attach_dream(out, dream_commit))
    }

    /// Settles `state:store:swarm.spare_quota.dream` and emits [`EVENT_TRACE_SPARE_QUOTA_DREAM`]
    /// when a previously enqueued `store`-owned `knowledge.dream_consolidate` command has reached
    /// `AgentCommandStatus::Succeeded`. Uses O(1) point reads (no `nodes?tags=state` scan) and
    /// runs before digest/cooldown/headroom checks so cooldown is still enforced even if new
    /// observations, P0 tasks, or quota changes arrive between completion and the next tick.
    async fn try_settle_pending_dream(
        &self,
        sf: &StateFn,
        now_ms: i64,
    ) -> Result<Option<StoreAfterCommit>, String> {
        let pending_id = format!("state:{STORE_PRINCIPAL}:{STATE_SPARE_QUOTA_DREAM_PENDING}");
        let Some(pending_node) =
            read_state_typed::<Node>(sf, &format!("node:{pending_id}")).await?.filter(|n| !n.deleted)
        else {
            return Ok(None);
        };
        let Some(pending) = serde_json::from_value::<PendingDreamState>(pending_node.body)
            .ok()
            .and_then(|s| s.active)
        else {
            return Ok(None);
        };
        let Some(cmd_node) = read_state_typed::<Node>(sf, &format!("node:{}", pending.cmd_id))
            .await?
            .filter(|n| !n.deleted)
        else {
            return Ok(None);
        };
        if cmd_node.owner != STORE_PRINCIPAL || !cmd_node.has_tag(AGENT_COMMAND_KIND) {
            return Ok(None);
        }
        if AgentCommandStatus::from_tags(&cmd_node.tags) != Ok(AgentCommandStatus::Succeeded) {
            return Ok(None);
        }
        let body = match serde_json::from_value::<AgentCommandBody>(cmd_node.body) {
            Ok(b) if b.op == OP_KNOWLEDGE_DREAM_CONSOLIDATE => b,
            _ => return Ok(None),
        };
        let report: DreamConsolidateReportWire = body
            .result
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        let watermark_id = format!("state:{STORE_PRINCIPAL}:{STATE_SPARE_QUOTA_DREAM}");
        let watermark_node = read_state_typed::<Node>(sf, &format!("node:{watermark_id}"))
            .await?
            .filter(|n| !n.deleted);
        let watermark_ver = watermark_node.as_ref().map_or(0, |n| n.version);
        let prev_st: DreamWatermarkState = watermark_node
            .and_then(|n| serde_json::from_value(n.body).ok())
            .unwrap_or_default();
        let expected_run = prev_st.runs_count.saturating_add(1);
        if pending.runs_count != expected_run {
            return Ok(None);
        }
        let runs_count = expected_run;
        let settled_ms = now_ms.max(pending.enqueued_at_ms);
        let next_st = DreamWatermarkState {
            last_dream_ms: settled_ms,
            last_digest: pending.digest.clone(),
            last_bucket_key: Some(pending.bucket_key.clone()),
            runs_count,
            last_observations_count: pending.observations_count,
            last_lessons_promoted: report.lessons_promoted,
            last_candidates_created: report.candidates_created,
            last_suppressed_dismissed: report.suppressed_dismissed,
            last_index_bytes: report.index_bytes,
        };
        let trace_payload = json!({
            "bucket_key": pending.bucket_key,
            "provider": pending.provider,
            "digest": pending.digest,
            "runs_count": runs_count,
            "observations_count": pending.observations_count,
            "candidates_created": report.candidates_created,
            "candidates_updated": report.candidates_updated,
            "lessons_promoted": report.lessons_promoted,
            "suppressed_dismissed": report.suppressed_dismissed,
            "index_id": report.index_id,
            "index_bytes": report.index_bytes,
            "affected_ids": report.affected_ids,
        });
        let pre = vec![
            Precondition::NodeVersion { id: watermark_id.clone(), expected: watermark_ver },
            Precondition::NodeVersion { id: pending_id.clone(), expected: pending_node.version },
            Precondition::NodeVersion { id: pending.cmd_id, expected: cmd_node.version },
        ];
        let ops = vec![
            CommitOp::PutNode {
                id: Some(watermark_id),
                tags: vec!["state".to_string()],
                owner: STORE_PRINCIPAL.to_string(),
                body: json!(next_st),
            },
            CommitOp::PutNode {
                id: Some(pending_id),
                tags: vec!["state".to_string()],
                owner: STORE_PRINCIPAL.to_string(),
                body: json!(PendingDreamState::default()),
            },
            CommitOp::EmitEvent {
                kind: EVENT_TRACE_SPARE_QUOTA_DREAM.to_string(),
                target: pending.bucket_key,
                payload: trace_payload.clone(),
                actor: STORE_PRINCIPAL.to_string(),
            },
        ];
        Ok(Some(StoreAfterCommit {
            preconditions: pre,
            ops,
            on_ok_emit: vec![Event::new(EVENT_TRACE_SPARE_QUOTA_DREAM, trace_payload)],
        }))
    }

    async fn maybe_plan_dream(
        &self,
        sf: &StateFn,
        eligible: &[(i64, i64, f64, SpareQuotaProfileRow)],
        now_ms: i64,
    ) -> Result<Option<StoreAfterCommit>, String> {
        if !self.dream_enabled || self.dream_cooldown_ms <= 0 || self.dream_max_observations == 0 {
            return Ok(None);
        }
        let Some((_, _, _, lead_bucket)) = eligible.first() else {
            return Ok(None);
        };
        let state_nodes = read_nodes(sf, "nodes?tags=state").await?;
        let watermark_id = format!("state:{STORE_PRINCIPAL}:{STATE_SPARE_QUOTA_DREAM}");
        let watermark_node = read_state_typed::<Node>(sf, &format!("node:{watermark_id}"))
            .await?
            .filter(|n| !n.deleted);
        let watermark_ver = watermark_node.as_ref().map_or(0, |n| n.version);
        let dream_st: DreamWatermarkState = watermark_node
            .and_then(|n| serde_json::from_value(n.body).ok())
            .unwrap_or_default();

        // Check any outstanding in-flight command before computing a new digest so a running
        // command is never duplicated even when new observations arrive mid-run.
        let pending_id = format!("state:{STORE_PRINCIPAL}:{STATE_SPARE_QUOTA_DREAM_PENDING}");
        let pending_node = read_state_typed::<Node>(sf, &format!("node:{pending_id}"))
            .await?
            .filter(|n| !n.deleted);
        let pending_ver = pending_node.as_ref().map_or(0, |n| n.version);
        let active_pending = pending_node
            .and_then(|n| serde_json::from_value::<PendingDreamState>(n.body).ok())
            .and_then(|s| s.active);
        if let Some(pending) = active_pending.as_ref() {
            if let Some(pnode) = read_state_typed::<Node>(sf, &format!("node:{}", pending.cmd_id))
                .await?
                .filter(|n| !n.deleted)
            {
                if pnode.owner == STORE_PRINCIPAL
                    && pnode.has_tag(AGENT_COMMAND_KIND)
                    && matches!(
                        AgentCommandStatus::from_tags(&pnode.tags),
                        Ok(
                            AgentCommandStatus::Queued
                                | AgentCommandStatus::Claimed
                                | AgentCommandStatus::Running
                                | AgentCommandStatus::Succeeded
                        )
                    )
                {
                    return Ok(None);
                }
            }
        }

        if dream_st.last_dream_ms > 0
            && now_ms.saturating_sub(dream_st.last_dream_ms) < self.dream_cooldown_ms
        {
            return Ok(None);
        }
        let observations =
            collect_dream_observations(sf, &state_nodes, self.dream_max_observations).await?;
        if observations.is_empty() {
            return Ok(None);
        }
        let obs_count = observations.len();
        let min_evidence_sessions =
            Some(self.dream_min_evidence_sessions.max(MIN_LESSON_EVIDENCE_SESSIONS));
        let max_index_bytes = (self.dream_max_index_bytes != KB_INDEX_MAX_BYTES)
            .then(|| self.dream_max_index_bytes.clamp(256, KB_INDEX_MAX_BYTES));
        let rebuild_index = Some(true);
        let digest = dream_observations_digest(
            &observations,
            min_evidence_sessions,
            max_index_bytes,
            rebuild_index,
        );
        if digest == dream_st.last_digest {
            return Ok(None);
        }

        let next_runs_count = dream_st.runs_count.saturating_add(1);
        let dream_cmd_suffix = |attempt: u32| -> String {
            if attempt == 0 {
                format!("sq-dream-r{next_runs_count}-{}", &digest[..32])
            } else {
                format!("sq-dream-r{next_runs_count}-{}-a{attempt}", &digest[..20])
            }
        };
        // Every attempt mints a fresh write-once `cmd:*` id (`expected: 0`) so retries after a
        // retryable `Failed`/`Expired`/`Cancelled` run acquire a clean `lease:cmd:*` instead of
        // colliding with the prior attempt's `status:completed` lease, and `SpareQuota` never
        // overwrites any pre-squatted or foreign-owned `cmd:*` node.
        let next_attempt = match active_pending.as_ref().filter(|p| {
            p.runs_count == next_runs_count && p.digest == digest && !p.cmd_id.trim().is_empty()
        }) {
            None => 0,
            Some(prev) => {
                let prev_cmd: Option<Node> = read_state_typed(sf, &format!("node:{}", prev.cmd_id))
                    .await?
                    .filter(|n: &Node| !n.deleted);
                match prev_cmd.as_ref() {
                    None => prev.attempt,
                    Some(node)
                        if node.owner != STORE_PRINCIPAL || !node.has_tag(AGENT_COMMAND_KIND) =>
                    {
                        return Ok(None);
                    }
                    Some(node) => match AgentCommandStatus::from_tags(&node.tags) {
                        Ok(
                            AgentCommandStatus::Queued
                            | AgentCommandStatus::Claimed
                            | AgentCommandStatus::Running
                            | AgentCommandStatus::Succeeded,
                        ) => return Ok(None),
                        Ok(AgentCommandStatus::Expired | AgentCommandStatus::Cancelled) => {
                            match prev.attempt.checked_add(1) {
                                Some(a) => a,
                                None => return Ok(None),
                            }
                        }
                        Ok(AgentCommandStatus::Failed) => {
                            let retryable =
                                serde_json::from_value::<AgentCommandBody>(node.body.clone())
                                    .ok()
                                    .and_then(|b| b.error)
                                    .is_some_and(|e| e.retryable);
                            if !retryable {
                                return Ok(None);
                            }
                            match prev.attempt.checked_add(1) {
                                Some(a) => a,
                                None => return Ok(None),
                            }
                        }
                        Err(_) => return Ok(None),
                    },
                }
            }
        };
        let suffix = dream_cmd_suffix(next_attempt);
        let cmd_id = format_agent_command_id(&suffix)?;
        if read_state_typed::<Node>(sf, &format!("node:{cmd_id}"))
            .await?
            .is_some_and(|n| !n.deleted)
        {
            return Ok(None);
        }
        let cmd_expected_ver = 0;

        let target = resolve_dream_command_target(sf).await?;
        let mut params = serde_json::Map::new();
        params.insert("observations".into(), json!(observations));
        if let Some(min_ev) = min_evidence_sessions {
            params.insert("min_evidence_sessions".into(), json!(min_ev));
        }
        if let Some(max_bytes) = max_index_bytes {
            params.insert("max_index_bytes".into(), json!(max_bytes));
        }
        params.insert("rebuild_index".into(), json!(true));
        let mut spec = AgentCommandSpec::new(
            cmd_id.clone(),
            target,
            OP_KNOWLEDGE_DREAM_CONSOLIDATE,
            DoorClass::TwoWay,
        );
        spec.params = Value::Object(params);
        spec.client_op_id = Some(suffix);
        let mut ops = spec.to_commit_ops(STORE_PRINCIPAL)?;
        ops.push(CommitOp::PutNode {
            id: Some(pending_id.clone()),
            tags: vec!["state".to_string()],
            owner: STORE_PRINCIPAL.to_string(),
            body: json!(PendingDreamState {
                active: Some(PendingDreamCommand {
                    cmd_id: cmd_id.clone(),
                    runs_count: next_runs_count,
                    digest,
                    enqueued_at_ms: now_ms,
                    bucket_key: lead_bucket.bucket_key.clone(),
                    provider: lead_bucket.provider.clone(),
                    observations_count: obs_count,
                    attempt: next_attempt,
                }),
            }),
        });
        let pre = vec![
            Precondition::NodeVersion { id: watermark_id, expected: watermark_ver },
            Precondition::NodeVersion { id: pending_id, expected: pending_ver },
            Precondition::NodeVersion { id: cmd_id, expected: cmd_expected_ver },
        ];
        Ok(Some(StoreAfterCommit { preconditions: pre, ops, on_ok_emit: Vec::new() }))
    }

    fn clear_disabled_scale_state(
        &self,
        prev: &QuotaScaleState,
        now_ms: i64,
        sink: &mut TickSink,
    ) {
        sink.delete_state(STATE_SPARE_QUOTA_SCALE);
        let empty = QuotaScaleState::default();
        let pool_caps = self.snapshot_effective_pool_caps(&empty);
        for entry in prev.buckets.values() {
            let tr = BucketScaleTransition {
                bucket_key: entry.bucket_key.clone(),
                provider: entry.provider.clone(),
                prev_phase: entry.phase,
                phase: QuotaScalePhase::Full,
                prev_step: entry.step,
                step: self.scale_down.steps,
                steps: self.scale_down.steps,
                prev_scale_bps: entry.scale_bps,
                scale_bps: FULL_SCALE_BPS,
                min_concurrent: self.scale_down.min_concurrent,
                headroom_bps: None,
                signal: "disabled".into(),
                hold: None,
                reason: format!(
                    "quota scale-down cleared on '{}': scale_down disabled",
                    entry.bucket_key
                ),
            };
            push_scale_transition_event(&tr, now_ms, pool_caps.as_ref(), sink);
        }
    }

    async fn reconcile_scale_state(
        &self,
        ctx: ScaleReconcileCtx<'_>,
        sink: &mut TickSink,
    ) -> Result<BTreeSet<String>, String> {
        let start_bps = u16::from(self.scale_down.start_pct) * 100;
        let mut observed = Vec::new();
        let mut needs_models =
            ctx.prev_scale.is_some_and(|p| !p.buckets.is_empty()) || !ctx.marks.cooled.is_empty();
        for b in ctx.raw_buckets {
            if b.bucket_key.trim().is_empty() || b.is_unmetered() {
                continue;
            }
            let (sig, blk) = b.effective_headroom_and_block(ctx.now_ms);
            if blk.is_some() || sig.as_ref().is_some_and(|s| s.bps < start_bps) {
                needs_models = true;
            }
            observed.push((b, sig, blk));
        }

        if !needs_models {
            if ctx.prev_scale.is_some() {
                sink.delete_state(STATE_SPARE_QUOTA_SCALE);
            }
            return Ok(BTreeSet::new());
        }

        let linked_by_bucket = load_models_by_bucket(ctx.sf).await?;
        let mut next_buckets = BTreeMap::new();
        let mut transitions = Vec::new();
        let mut seen_keys = BTreeSet::new();

        for (b, sig, mut blk) in observed {
            let key = b.bucket_key.trim();
            seen_keys.insert(key.to_string());
            let mut model_set: BTreeSet<String> =
                b.models().into_iter().map(|m| m.to_ascii_lowercase()).collect();
            let linked = linked_by_bucket.get(&key.to_ascii_lowercase());
            if let Some(lm) = linked {
                model_set.extend(lm.all_names.iter().cloned());
            }
            let mark_keys = b.mark_keys();
            let direct_cooled = mark_keys.iter().any(|k| ctx.marks.cooled.contains(k));
            let all_linked_cooled = linked.is_some_and(|lm| {
                !lm.primary_ids.is_empty()
                    && lm
                        .primary_ids
                        .iter()
                        .all(|names| names.iter().any(|n| ctx.marks.cooled.contains(n)))
            });
            let cleared_at_ms = mark_keys
                .iter()
                .chain(model_set.iter())
                .filter_map(|k| ctx.marks.cleared.get(k).copied())
                .max()
                .and_then(|ts| i64::try_from(ts).ok());

            if cleared_at_ms.is_some_and(|clr| clr > 0 && b.updated_ms > 0 && b.updated_ms <= clr) {
                blk = None;
            }
            let hard_stop_reason = if direct_cooled || all_linked_cooled {
                Some("quota.mark active".to_string())
            } else {
                blk
            };

            let prev_entry = ctx.prev_scale.and_then(|p| p.buckets.get(key));
            let (next_entry, tr) = evaluate_bucket_scale(
                &self.scale_down,
                prev_entry,
                BucketScaleInput {
                    bucket_key: key,
                    provider: b.provider.trim(),
                    surface: b.surface.trim(),
                    bucket_id: b.bucket_id.trim(),
                    rollup_group: b
                        .rollup_group
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    models: model_set.into_iter().collect(),
                    now_ms: ctx.now_ms,
                    headroom: sig,
                    hard_stop_reason,
                    cleared_at_ms,
                },
            );
            if let Some(entry) = next_entry {
                next_buckets.insert(key.to_string(), entry);
            }
            if let Some(t) = tr {
                transitions.push(t);
            }
        }

        if let Some(prev) = ctx.prev_scale {
            for (key, entry) in &prev.buckets {
                if seen_keys.contains(key) {
                    continue;
                }
                transitions.push(BucketScaleTransition {
                    bucket_key: entry.bucket_key.clone(),
                    provider: entry.provider.clone(),
                    prev_phase: entry.phase,
                    phase: QuotaScalePhase::Full,
                    prev_step: entry.step,
                    step: self.scale_down.steps,
                    steps: self.scale_down.steps,
                    prev_scale_bps: entry.scale_bps,
                    scale_bps: FULL_SCALE_BPS,
                    min_concurrent: self.scale_down.min_concurrent,
                    headroom_bps: None,
                    signal: "removed".into(),
                    hold: None,
                    reason: format!(
                        "quota scale-down cleared on '{key}': bucket removed or unmetered"
                    ),
                });
            }
        }

        let active_keys: BTreeSet<String> = next_buckets.keys().cloned().collect();
        let next_state = if next_buckets.is_empty() {
            if ctx.prev_scale.is_some() {
                sink.delete_state(STATE_SPARE_QUOTA_SCALE);
            }
            QuotaScaleState::default()
        } else {
            let model_aliases = self.load_effective_model_aliases()?;
            let unchanged = ctx
                .prev_scale
                .is_some_and(|p| p.buckets == next_buckets && p.model_aliases == model_aliases);
            let st = QuotaScaleState {
                updated_at_ms: ctx.now_ms,
                buckets: next_buckets,
                model_aliases,
            };
            if !unchanged {
                sink.put_state(STATE_SPARE_QUOTA_SCALE, json!(st));
            }
            st
        };

        if !transitions.is_empty() {
            let pool_caps = self.snapshot_effective_pool_caps(&next_state);
            for tr in &transitions {
                push_scale_transition_event(tr, ctx.now_ms, pool_caps.as_ref(), sink);
            }
        }
        Ok(active_keys)
    }

    fn load_effective_model_aliases(&self) -> Result<BTreeMap<String, Vec<String>>, String> {
        let mut aliases = BTreeMap::new();
        if let Some(ref cp) = self.config_path {
            if cp.exists() {
                let root: Value = try_load_config(cp)?;
                aliases = parse_virtual_model_aliases_from_root(&root, cp)?;
            }
        }
        aliases.extend(self.scale_down.normalized_aliases());
        Ok(aliases)
    }

    fn snapshot_effective_pool_caps(&self, scale: &QuotaScaleState) -> Option<Value> {
        let cp = self.config_path.as_deref().filter(|p| p.exists())?;
        let td = TaskDispatchConfig::from_config_path(Some(cp)).ok()?;
        let mut map = serde_json::Map::new();
        for (role, pool) in td.resolved_pools() {
            if !pool.lifecycle.is_ephemeral() || (pool.is_custom_cmd() && !pool.has_explicit_model())
            {
                continue;
            }
            let model = pool.effective_model(&td);
            let query = QuotaScaleQuery::for_model(model.as_deref());
            let base_class = if is_interactive_role_name(&role) {
                QuotaAdmissionClass::Interactive
            } else {
                QuotaAdmissionClass::Background
            };
            let p0_class = base_class.min(QuotaAdmissionClass::PriorityZero);
            let eff = scale.effective_cap(pool.max_concurrent, &query, base_class);
            let p0 = scale.effective_cap(pool.max_concurrent, &query, p0_class);
            map.insert(
                role,
                json!({
                    "configured_cap": eff.configured_cap,
                    "effective_cap": eff.effective_cap,
                    "p0_cap": p0.effective_cap,
                    "phase": eff.phase.as_str(),
                    "reason": eff.reason,
                }),
            );
        }
        (!map.is_empty()).then_some(Value::Object(map))
    }

    fn filter_eligible_buckets(
        &self,
        raw_buckets: Vec<SpareQuotaProfileRow>,
        cooled: &BTreeSet<String>,
        active_scaled: &BTreeSet<String>,
        now_ms: i64,
    ) -> Vec<(i64, i64, f64, SpareQuotaProfileRow)> {
        let min_frac = f64::from(self.min_remaining_pct.clamp(1, 100)) / 100.0;
        let mut eligible: Vec<(i64, i64, f64, SpareQuotaProfileRow)> = Vec::new();
        for b in raw_buckets {
            let key = b.bucket_key.trim();
            if key.is_empty() || active_scaled.contains(key) {
                continue;
            }
            let Some((ttr, reset_ms, rem)) =
                b.spare_reset_candidate(now_ms, self.reset_horizon_ms)
            else {
                continue;
            };
            if !rem.is_finite() || rem + 1e-9 < min_frac {
                continue;
            }
            if b.mark_keys().iter().any(|k| cooled.contains(k)) {
                continue;
            }
            eligible.push((ttr, reset_ms, rem, b));
        }
        eligible.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.2.total_cmp(&a.2))
                .then_with(|| a.3.bucket_key.cmp(&b.3.bucket_key))
        });
        eligible
    }

    fn dispatch_eligible_buckets(
        &self,
        eligible: &[(i64, i64, f64, SpareQuotaProfileRow)],
        backlog: &[Node],
        idle_workers: &mut Vec<Node>,
        assigned_map: &BTreeMap<String, String>,
        now_ms: i64,
        st: &mut SpareQuotaState,
    ) -> (Vec<CommitOp>, Vec<Event>) {
        let mut used_tasks = BTreeSet::new();
        let mut ops = Vec::new();
        let mut emits = Vec::new();

        for (ttr, reset_ms, rem, bucket) in eligible {
            if emits.len() / 2 >= self.max_dispatch_per_tick || idle_workers.is_empty() {
                break;
            }
            let reset_ms = *reset_ms;
            let mut ordered_indices: Vec<usize> = (0..backlog.len())
                .filter(|&i| {
                    let t = &backlog[i];
                    !used_tasks.contains(&t.id)
                        && !st.records.iter().any(|r| r.task_id == t.id)
                        && task_compatible_with_bucket(t, bucket)
                })
                .collect();
            ordered_indices.sort_by_key(|&i| usize::from(!bucket.matches_task(&backlog[i])));

            for idx in ordered_indices {
                if emits.len() / 2 >= self.max_dispatch_per_tick || idle_workers.is_empty() {
                    break;
                }
                let task = &backlog[idx];
                let Some(worker_pos) = select_worker(idle_workers, task, assigned_map) else {
                    continue;
                };
                let worker = idle_workers.remove(worker_pos);
                used_tasks.insert(task.id.clone());

                let prio = task_priority(task);
                let suggested_model = bucket.models().into_iter().next();
                let title = task.body.get("title").and_then(Value::as_str).unwrap_or("");
                let summary = format!(
                    "spare quota on {} ({:.0}% left, resets in {}s): {}",
                    bucket.bucket_key,
                    rem * 100.0,
                    ttr / 1_000,
                    if title.is_empty() { task.id.as_str() } else { title }
                );
                let item = json!({
                    "target": worker.id,
                    "reason": "spare_quota",
                    "urgent": false,
                    "node_id": task.id,
                    "task_id": task.id,
                    "priority": prio,
                    "bucket_key": bucket.bucket_key,
                    "provider": bucket.provider,
                    "model": suggested_model,
                    "remaining_fraction": rem,
                    "reset_time_ms": reset_ms,
                    "time_to_reset_ms": ttr,
                    "summary": summary,
                });
                let wake_payload = json!({
                    "target": worker.id,
                    "reason": "spare_quota",
                    "urgent": false,
                    "node_id": task.id,
                    "task_id": task.id,
                    "actor": STORE_PRINCIPAL,
                    "source_seq": 0,
                    "summary": summary,
                    "bucket_key": bucket.bucket_key,
                    "provider": bucket.provider,
                    "model": suggested_model,
                    "remaining_fraction": rem,
                    "reset_time_ms": reset_ms,
                    "time_to_reset_ms": ttr,
                    "coalesced_count": 1,
                    "items": [item.clone()],
                });
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_WAKE_DELIVER.into(),
                    target: worker.id.clone(),
                    payload: wake_payload.clone(),
                    actor: STORE_PRINCIPAL.into(),
                });
                emits.push(Event::new(EVENT_WAKE_DELIVER, wake_payload));
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TRACE_SPARE_QUOTA_DISPATCH.into(),
                    target: task.id.clone(),
                    payload: item.clone(),
                    actor: STORE_PRINCIPAL.into(),
                });
                emits.push(Event::new(EVENT_TRACE_SPARE_QUOTA_DISPATCH, item));
                st.records.push(SpareDispatchRecord {
                    bucket_key: bucket.bucket_key.clone(),
                    reset_time_ms: reset_ms,
                    task_id: task.id.clone(),
                    target: worker.id,
                    dispatched_at_ms: now_ms,
                });
            }
        }
        (ops, emits)
    }

    fn has_explicit_backlog_tag(&self, task: &Node) -> bool {
        self.backlog_tags.iter().any(|bt| {
            let clean = bt.trim();
            !clean.is_empty() && has_tag(&task.tags, clean)
        })
    }

    fn is_backlog_candidate(&self, task: &Node) -> bool {
        self.has_explicit_backlog_tag(task) || task_priority(task) >= self.min_backlog_priority
    }

    async fn find_idle_workers(&self, sf: &StateFn) -> Result<Vec<Node>, String> {
        let role = self.wake_role_tag.trim();
        let actors = read_nodes(sf, &format!("nodes?tags={TAG_ACTOR},{TAG_AGENT}")).await?;
        let working = read_edges(sf, &format!("edges?kind={EDGE_WORKING_ON}")).await?;
        let busy: BTreeSet<String> = working.into_iter().map(|e| e.src).collect();
        let mut out: Vec<Node> = actors
            .into_iter()
            .filter(|a| {
                !a.deleted
                    && !has_tag(&a.tags, TAG_OFFLINE)
                    && !busy.contains(&a.id)
                    && (role.is_empty() || has_tag(&a.tags, role))
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }
}

fn push_scale_transition_event(
    tr: &BucketScaleTransition,
    now_ms: i64,
    pool_caps: Option<&Value>,
    sink: &mut TickSink,
) {
    let mut payload = json!({
        "bucket_key": tr.bucket_key,
        "provider": tr.provider,
        "prev_phase": tr.prev_phase.as_str(),
        "phase": tr.phase.as_str(),
        "prev_step": tr.prev_step,
        "step": tr.step,
        "steps": tr.steps,
        "prev_scale_bps": tr.prev_scale_bps,
        "scale_bps": tr.scale_bps,
        "min_concurrent": tr.min_concurrent,
        "p0_reserve_slots": QUOTA_SCALE_P0_RESERVE_SLOTS,
        "headroom_bps": tr.headroom_bps,
        "headroom_fraction": tr.headroom_bps.map(|b| f64::from(b) / f64::from(FULL_SCALE_BPS)),
        "signal": tr.signal,
        "hold": tr.hold.map(ScaleHold::as_str),
        "reason": tr.reason,
        "now_ms": now_ms,
    });
    if let Some(caps) = pool_caps {
        payload["effective_pool_caps"] = caps.clone();
    }
    sink.ops.push(CommitOp::EmitEvent {
        kind: EVENT_TRACE_QUOTA_SCALE_CHANGED.into(),
        target: format!("node:{STATE_SPARE_QUOTA_SCALE_NODE_ID}"),
        payload: payload.clone(),
        actor: STORE_PRINCIPAL.into(),
    });
    sink.emits.push(Event::new(EVENT_TRACE_QUOTA_SCALE_CHANGED, payload));
}

#[derive(Default)]
struct LinkedBucketModels {
    all_names: BTreeSet<String>,
    primary_ids: Vec<Vec<String>>,
}

async fn load_models_by_bucket(sf: &StateFn) -> Result<BTreeMap<String, LinkedBucketModels>, String> {
    let rows: Vec<SpareQuotaModelRow> =
        read_state_typed(sf, TABLE_MODELS_KEY).await?.unwrap_or_default();
    let mut map: BTreeMap<String, LinkedBucketModels> = BTreeMap::new();
    for row in rows {
        let names = row.model_names();
        if names.is_empty() {
            continue;
        }
        for key in row.candidate_bucket_keys() {
            let entry = map.entry(key).or_default();
            entry.all_names.extend(names.iter().cloned());
            entry.primary_ids.push(names.clone());
        }
    }
    Ok(map)
}

#[derive(Default)]
struct QuotaMarkSnapshot {
    cooled: BTreeSet<String>,
    cleared: BTreeMap<String, u64>,
}

fn b_flag(yes: bool) -> u8 {
    u8::from(!yes)
}

fn is_task_parked(task: &Node) -> bool {
    has_tag(&task.tags, "parked")
        || task
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn task_priority(task: &Node) -> u8 {
    if let Some(p) = task.body.get("priority").and_then(Value::as_u64) {
        return u8::try_from(p.min(4)).unwrap_or(4);
    }
    for tag in &task.tags {
        if let Some(rest) = tag.strip_prefix("priority:") {
            let digits = rest.trim().trim_start_matches(['p', 'P']);
            if let Ok(p) = digits.parse::<u8>() {
                return p.min(4);
            }
        }
    }
    2
}

fn task_compatible_with_bucket(task: &Node, bucket: &SpareQuotaProfileRow) -> bool {
    let constrained = task.tags.iter().any(|t| {
        t.starts_with("model:") || t.starts_with("provider:") || t.starts_with("pool:")
    });
    !constrained || bucket.matches_task(task)
}

/// Collects lowercased active (unexpired, uncleared) shared `quota.mark.*` targets and
/// `quota.cleared.*` watermarks across `state:{store,swarm,agent:*,human:*}:*` nodes.
async fn load_quota_marks(sf: &StateFn, now_ms: i64) -> Result<QuotaMarkSnapshot, String> {
    let now_u = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let nodes = read_nodes(sf, &format!("nodes?tags={TAG_QUOTA_STATE}&limit=500")).await?;
    let mut marks: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut cleared: BTreeMap<String, u64> = BTreeMap::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let Some(sk) = split_state_node_key(&node.id) else {
            continue;
        };
        if let Some(target) = sk.strip_prefix(STATE_QUOTA_MARK_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            let until = node.body.get("until_ms").and_then(Value::as_u64).unwrap_or(0);
            if until <= now_u {
                continue;
            }
            let stamped = node
                .body
                .get("marked_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| u64::try_from(node.updated_at.max(0)).unwrap_or(0));
            let entry = marks.entry(target.to_ascii_lowercase()).or_insert((0, 0));
            if until > entry.0 {
                entry.0 = until;
            }
            if stamped > entry.1 {
                entry.1 = stamped;
            }
        } else if let Some(target) = sk.strip_prefix(STATE_QUOTA_CLEARED_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            if let Some(ts) = node
                .body
                .get("cleared_at_ms")
                .and_then(Value::as_u64)
                .or_else(|| node.body.as_u64())
            {
                let entry = cleared.entry(target.to_ascii_lowercase()).or_insert(0);
                *entry = (*entry).max(ts);
            }
        }
    }
    let cooled = marks
        .into_iter()
        .filter(|(k, (_, stamped))| {
            cleared.get(k).is_none_or(|&clr| *stamped > 0 && clr < *stamped)
        })
        .map(|(k, _)| k)
        .collect();
    Ok(QuotaMarkSnapshot { cooled, cleared })
}

async fn load_assigned_map(sf: &StateFn) -> Result<BTreeMap<String, String>, String> {
    let edges = read_edges(sf, &format!("edges?kind={EDGE_ASSIGNED_TO}")).await?;
    let mut map = BTreeMap::new();
    for e in edges {
        if !e.src.is_empty() && !e.dst.is_empty() {
            map.entry(e.src).or_insert(e.dst);
        }
    }
    Ok(map)
}

fn select_worker(
    idle_workers: &[Node],
    task: &Node,
    assigned_map: &BTreeMap<String, String>,
) -> Option<usize> {
    let preferred_owner = assigned_map
        .get(&task.id)
        .map(String::as_str)
        .or_else(|| task.body.get("owner").and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty());
    if let Some(owner) = preferred_owner {
        return idle_workers
            .iter()
            .position(|w| w.id == owner || w.id.strip_prefix("agent:") == Some(owner));
    }
    let task_topics: BTreeSet<&str> = task
        .tags
        .iter()
        .map(String::as_str)
        .filter(|t| {
            !matches!(*t, "task" | "spare-quota" | "backlog")
                && !t.starts_with("status:")
                && !t.starts_with("priority:")
        })
        .collect();
    idle_workers
        .iter()
        .enumerate()
        .max_by(|(ia, a), (ib, b)| {
            let oa = a.tags.iter().filter(|t| task_topics.contains(t.as_str())).count();
            let ob = b.tags.iter().filter(|t| task_topics.contains(t.as_str())).count();
            oa.cmp(&ob).then_with(|| ib.cmp(ia))
        })
        .map(|(i, _)| i)
}

async fn collect_dream_observations(
    sf: &StateFn,
    state_nodes: &[Node],
    max_observations: usize,
) -> Result<Vec<DreamObservation>, String> {
    if max_observations == 0 {
        return Ok(Vec::new());
    }
    let mut dismissals: Vec<DreamObservation> = Vec::new();
    let mut candidates: Vec<DreamObservation> = Vec::new();

    // 1. Dismissed Lightbulb / proposal ideas (`idea` + `status:dismissed`) -> suppress matching candidates.
    let dismissed_ideas = read_nodes(sf, "nodes?tags=idea,status:dismissed").await?;
    for node in dismissed_ideas {
        if node.deleted {
            continue;
        }
        let title = node.body.get("title").and_then(Value::as_str).unwrap_or("").trim();
        let fp_raw = node
            .body
            .get("fingerprint")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(title);
        let fp = normalize_dream_fingerprint(fp_raw);
        if fp.is_empty() {
            continue;
        }
        dismissals.push(DreamObservation {
            kind: Some(DreamObservationKind::DismissedProposal),
            session_id: node.owner.clone(),
            fingerprint: fp,
            title: title.to_string(),
            summary: node
                .body
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            applies_when: None,
            tags: Vec::new(),
            ref_id: Some(node.id),
        });
    }

    // 2. Open Lightbulb ideas (`idea` + `status:open`) -> candidate/session friction observations.
    let open_ideas = read_nodes(sf, "nodes?tags=idea,status:open").await?;
    for node in open_ideas {
        if node.deleted {
            continue;
        }
        let title = node.body.get("title").and_then(Value::as_str).unwrap_or("").trim();
        let summary = node.body.get("summary").and_then(Value::as_str).unwrap_or("").trim();
        let fp_raw = node
            .body
            .get("fingerprint")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(title);
        let fp = normalize_dream_fingerprint(fp_raw);
        if fp.is_empty() {
            continue;
        }
        let session = node
            .body
            .get("scope")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&node.owner);
        candidates.push(DreamObservation {
            kind: Some(DreamObservationKind::TapeFriction),
            session_id: session.to_string(),
            fingerprint: fp,
            title: if title.is_empty() { node.id.clone() } else { title.to_string() },
            summary: if summary.is_empty() { title.to_string() } else { summary.to_string() },
            applies_when: node
                .body
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            tags: vec!["lightbulb".into()],
            ref_id: Some(node.id),
        });
    }

    // 3. Resolved review defects (`review` + `changes` on `task` + `status:done`, plus `defect_rollup`).
    let done_tasks = read_nodes(sf, &format!("nodes?tags=task,{STATUS_DONE}")).await?;
    let done_task_ids: BTreeSet<String> =
        done_tasks.into_iter().filter(|t| !t.deleted).map(|t| t.id).collect();
    if !done_task_ids.is_empty() {
        let change_reviews = read_nodes(sf, "nodes?tags=review,changes").await?;
        for rev in change_reviews {
            if rev.deleted {
                continue;
            }
            let Some(tid) = rev
                .body
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| done_task_ids.contains(*id))
            else {
                continue;
            };
            let defect_class = rev
                .body
                .get("defect_class")
                .and_then(Value::as_str)
                .or_else(|| rev.tag_value("defect"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(dc) = defect_class else {
                continue;
            };
            let comment = rev
                .body
                .get("comment")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Resolved review changes finding");
            candidates.push(DreamObservation {
                kind: Some(DreamObservationKind::ResolvedDefect),
                session_id: tid.to_string(),
                fingerprint: format!("defect_{dc}"),
                title: format!("Prevent repeat `{dc}` review defect"),
                summary: comment.to_string(),
                applies_when: Some(dc.to_string()),
                tags: vec![format!("defect:{dc}"), "review-defect".into()],
                ref_id: Some(tid.to_string()),
            });
        }
    }

    // 4. Persisted Tape observations (`tape` + `dream_observation`) and `lightbulb.signals` state.
    let tape_obs_nodes = read_nodes(sf, "nodes?tags=tape,dream_observation").await?;
    for node in tape_obs_nodes {
        if node.deleted {
            continue;
        }
        let fp = node
            .body
            .get("fingerprint")
            .and_then(Value::as_str)
            .map(normalize_dream_fingerprint)
            .unwrap_or_default();
        let sess = node
            .body
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&node.owner);
        let title = node.body.get("title").and_then(Value::as_str).unwrap_or("").trim();
        let summary = node.body.get("summary").and_then(Value::as_str).unwrap_or(title).trim();
        if fp.is_empty() || title.is_empty() {
            continue;
        }
        let tags: Vec<String> = node
            .body
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        candidates.push(DreamObservation {
            kind: Some(DreamObservationKind::TapeFriction),
            session_id: sess.to_string(),
            fingerprint: fp,
            title: title.to_string(),
            summary: summary.to_string(),
            applies_when: node
                .body
                .get("applies_when")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            tags,
            ref_id: node
                .body
                .get("ref_id")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or(Some(node.id)),
        });
    }

    for node in state_nodes {
        if node.deleted {
            continue;
        }
        let Some(rest) = node.id.strip_prefix("state:") else {
            continue;
        };
        let Some(agent_part) = rest.strip_suffix(":lightbulb.signals") else {
            continue;
        };
        let Some(buckets) = node.body.get("buckets").and_then(Value::as_object) else {
            continue;
        };
        for (_k, b) in buckets {
            let sig_kind = b.get("signal_kind").and_then(Value::as_str).unwrap_or("").trim();
            let subj = b.get("subject").and_then(Value::as_str).unwrap_or("").trim();
            let sample = b.get("sample").and_then(Value::as_str).unwrap_or("").trim();
            let count = b.get("count").and_then(Value::as_u64).unwrap_or(0);
            if sig_kind.is_empty() || count == 0 {
                continue;
            }
            let fp = normalize_dream_fingerprint(&format!("tape_{sig_kind}_{subj}"));
            if fp.is_empty() {
                continue;
            }
            candidates.push(DreamObservation {
                kind: Some(DreamObservationKind::TapeFriction),
                session_id: agent_part.to_string(),
                fingerprint: fp,
                title: if subj.is_empty() {
                    format!("Avoid repeated {sig_kind}")
                } else {
                    format!("Avoid repeated {sig_kind} on {subj}")
                },
                summary: if sample.is_empty() {
                    format!("{count}x {sig_kind} observed on {subj}")
                } else {
                    sample.to_string()
                },
                applies_when: (!subj.is_empty()).then(|| subj.to_string()),
                tags: vec!["tape-friction".into(), format!("signal:{sig_kind}")],
                ref_id: Some(node.id.clone()),
            });
        }
    }

    // Never truncate `DismissedProposal` suppressions behind >= `max_observations` candidates.
    dismissals.sort_by(|a, b| {
        a.fingerprint
            .cmp(&b.fingerprint)
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| a.title.cmp(&b.title))
    });
    candidates.sort_by(|a, b| {
        a.fingerprint
            .cmp(&b.fingerprint)
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| a.title.cmp(&b.title))
    });
    candidates.truncate(max_observations);
    dismissals.extend(candidates);
    Ok(dismissals)
}
