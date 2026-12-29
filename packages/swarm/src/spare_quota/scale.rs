//! Smooth, hysteresis- and cooldown-guarded quota-headroom concurrency scale-down types,
//! state-machine evaluation, Store snapshot readers, and admission-priority classification for
//! [`SpareQuota`].

use super::{default_true, SpareQuota, SPARE_QUOTA_NAME};
use crate::actors::{
    is_standing_lifecycle_tag, TAG_ACTOR, TAG_AGENT, TAG_HUMAN, TAG_USER_CREATED,
};
use crate::store_util::{has_tag, read_node, read_nodes};
use crate::task_dispatch::models_config_table;
use impromptu_core::StateFn;
use impromptu_core::state::Node;
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const EVENT_TRACE_QUOTA_SCALE_CHANGED: &str = "trace.quota_scale_changed";
pub const STATE_SPARE_QUOTA_SCALE: &str = "swarm.spare_quota.scale";
pub const STATE_SPARE_QUOTA_SCALE_NODE_ID: &str = "state:store:swarm.spare_quota.scale";

pub const DEFAULT_QUOTA_SCALE_START_PCT: u8 = 25;
pub const DEFAULT_QUOTA_SCALE_FLOOR_PCT: u8 = 5;
pub const DEFAULT_QUOTA_SCALE_HYSTERESIS_PCT: u8 = 5;
pub const DEFAULT_QUOTA_SCALE_COOLDOWN_MS: i64 = 60_000;
pub const DEFAULT_QUOTA_SCALE_MIN_CONCURRENT: usize = 1;
pub const DEFAULT_QUOTA_SCALE_STEPS: u8 = 5;
pub const FULL_SCALE_BPS: u16 = 10_000;
pub const QUOTA_SCALE_P0_RESERVE_SLOTS: usize = 1;

const MAX_QUOTA_SCALE_STEPS: u8 = 20;
const MAX_ALIAS_DEPTH: usize = 8;

fn default_scale_start_pct() -> u8 {
    DEFAULT_QUOTA_SCALE_START_PCT
}
fn default_scale_floor_pct() -> u8 {
    DEFAULT_QUOTA_SCALE_FLOOR_PCT
}
fn default_scale_hysteresis_pct() -> u8 {
    DEFAULT_QUOTA_SCALE_HYSTERESIS_PCT
}
fn default_scale_cooldown_ms() -> i64 {
    DEFAULT_QUOTA_SCALE_COOLDOWN_MS
}
fn default_scale_min_concurrent() -> usize {
    DEFAULT_QUOTA_SCALE_MIN_CONCURRENT
}
fn default_scale_steps() -> u8 {
    DEFAULT_QUOTA_SCALE_STEPS
}

/// Smooth, hysteresis-guarded concurrency scale-down policy under
/// `[plugins.spare_quota.scale_down]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaScaleConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Headroom percentage (`1..=100`, `<= min_remaining_pct`) below which concurrency scales down.
    #[serde(default = "default_scale_start_pct")]
    pub start_pct: u8,
    /// Headroom percentage (`0..start_pct`) at or below which background concurrency hits `min_concurrent`.
    #[serde(default = "default_scale_floor_pct")]
    pub floor_pct: u8,
    /// Extra headroom percentage (`0..=100`) above a step threshold required before scaling back up.
    #[serde(default = "default_scale_hysteresis_pct")]
    pub hysteresis_pct: u8,
    /// Minimum dwell time in ms after a scale transition before scaling back up (0 disables).
    #[serde(default = "default_scale_cooldown_ms")]
    pub cooldown_ms: i64,
    /// Minimum concurrent background workers preserved during `ScaledDown` before `HardStop` (`>= 1`).
    #[serde(default = "default_scale_min_concurrent")]
    pub min_concurrent: usize,
    /// Discrete step count from `0` (floor) to `steps` (full), in `1..=20`.
    #[serde(default = "default_scale_steps")]
    pub steps: u8,
    /// Optional virtual-model alias -> ordered failover candidate model identifiers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_aliases: BTreeMap<String, Vec<String>>,
}

impl Default for QuotaScaleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            start_pct: default_scale_start_pct(),
            floor_pct: default_scale_floor_pct(),
            hysteresis_pct: default_scale_hysteresis_pct(),
            cooldown_ms: default_scale_cooldown_ms(),
            min_concurrent: default_scale_min_concurrent(),
            steps: default_scale_steps(),
            model_aliases: BTreeMap::new(),
        }
    }
}

impl QuotaScaleConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=100).contains(&self.start_pct) {
            return Err("spare_quota.scale_down.start_pct must be within 1..=100".into());
        }
        if self.floor_pct >= self.start_pct {
            return Err(format!(
                "spare_quota.scale_down.floor_pct ({}) must be < start_pct ({})",
                self.floor_pct, self.start_pct
            ));
        }
        if self.hysteresis_pct > 100 {
            return Err("spare_quota.scale_down.hysteresis_pct must be within 0..=100".into());
        }
        if self.cooldown_ms < 0 {
            return Err("spare_quota.scale_down.cooldown_ms must be >= 0".into());
        }
        if self.min_concurrent == 0 {
            return Err("spare_quota.scale_down.min_concurrent must be >= 1".into());
        }
        if !(1..=MAX_QUOTA_SCALE_STEPS).contains(&self.steps) {
            return Err(format!(
                "spare_quota.scale_down.steps must be within 1..={MAX_QUOTA_SCALE_STEPS}"
            ));
        }
        for (alias, targets) in &self.model_aliases {
            let clean_alias = alias.trim();
            if clean_alias.is_empty() {
                return Err("spare_quota.scale_down.model_aliases keys must be non-empty".into());
            }
            if targets.is_empty() || targets.iter().any(|t| t.trim().is_empty()) {
                return Err(format!(
                    "spare_quota.scale_down.model_aliases['{clean_alias}'] must contain only non-empty candidate strings"
                ));
            }
        }
        Ok(())
    }

    /// Maps normalized headroom in basis points (`0..=10_000`) to a discrete step in `0..=steps`.
    pub fn step_for_headroom_bps(&self, headroom_bps: u16) -> u8 {
        let start_bps = u16::from(self.start_pct) * 100;
        let floor_bps = u16::from(self.floor_pct) * 100;
        if headroom_bps >= start_bps {
            return self.steps;
        }
        if self.steps <= 1 || headroom_bps <= floor_bps {
            return 0;
        }
        let bands = u32::from(self.steps - 1);
        let span = u32::from(start_bps - floor_bps);
        let offset = u32::from(headroom_bps - floor_bps);
        let band = (offset * bands) / span;
        1 + u8::try_from(band.min(bands - 1)).unwrap_or(0)
    }

    /// Maps a discrete step in `0..=steps` to integer scale basis points (`0..=10_000`).
    pub fn scale_bps_for_step(&self, step: u8) -> u16 {
        let steps = self.steps.max(1);
        let clamped = step.min(steps);
        if clamped == steps {
            return FULL_SCALE_BPS;
        }
        ((u32::from(clamped) * u32::from(FULL_SCALE_BPS)) / u32::from(steps)) as u16
    }

    pub(super) fn normalized_aliases(&self) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        for (k, vs) in &self.model_aliases {
            let key = k.trim().to_ascii_lowercase();
            let cands = normalize_candidate_list(vs);
            if !key.is_empty() && !cands.is_empty() {
                out.insert(key, cands);
            }
        }
        out
    }
}

/// Lifecycle phase of a tracked quota bucket's concurrency scale-down state.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuotaScalePhase {
    #[default]
    Full,
    ScaledDown,
    HardStop,
}

impl QuotaScalePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::ScaledDown => "scaled_down",
            Self::HardStop => "hard_stop",
        }
    }

    const fn severity_rank(self) -> u8 {
        match self {
            Self::Full => 0,
            Self::ScaledDown => 1,
            Self::HardStop => 2,
        }
    }
}

/// Anti-flap reason holding a bucket below its instantaneous headroom step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScaleHold {
    Hysteresis,
    Cooldown,
}

impl ScaleHold {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hysteresis => "hysteresis",
            Self::Cooldown => "cooldown",
        }
    }
}

/// Priority tier evaluated when admitting a task, thread wake, or actor under tight quota headroom.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuotaAdmissionClass {
    /// Human-facing/interactive turns; retain full configured concurrency cap.
    Interactive,
    /// P0 work; sorted ahead of background work and granted `+1` reserved slot during `ScaledDown`.
    PriorityZero,
    /// Standard background/pool workers and P1–P4 tasks.
    #[default]
    Background,
}

impl QuotaAdmissionClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::PriorityZero => "priority_zero",
            Self::Background => "background",
        }
    }
}

/// Tightest fresh normalized headroom reading extracted from a `quota_profiles` row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaHeadroomSignal {
    pub fraction: f64,
    pub bps: u16,
    pub source: String,
}

/// Persisted scale-down entry for one non-`Full` quota bucket.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct BucketScaleEntry {
    pub bucket_key: String,
    pub provider: String,
    pub surface: String,
    pub bucket_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollup_group: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    pub phase: QuotaScalePhase,
    pub step: u8,
    pub steps: u8,
    pub scale_bps: u16,
    pub min_concurrent: usize,
    pub headroom_bps: u16,
    pub signal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold: Option<ScaleHold>,
    pub last_transition_ms: i64,
    pub reason: String,
}

impl BucketScaleEntry {
    fn severity_tuple(&self) -> (u8, Reverse<u16>, Reverse<usize>, Reverse<u16>) {
        (
            self.phase.severity_rank(),
            Reverse(self.scale_bps),
            Reverse(self.min_concurrent.max(1)),
            Reverse(self.headroom_bps),
        )
    }

    pub fn is_tighter_than(&self, other: &Self) -> bool {
        self.severity_tuple()
            .cmp(&other.severity_tuple())
            .then_with(|| other.bucket_key.cmp(&self.bucket_key))
            .is_gt()
    }

    pub fn is_healthier_than(&self, other: &Self) -> bool {
        self.severity_tuple()
            .cmp(&other.severity_tuple())
            .then_with(|| self.bucket_key.cmp(&other.bucket_key))
            .is_lt()
    }

    pub fn matches_model(&self, raw_model: &str) -> bool {
        let m = raw_model.trim().to_ascii_lowercase();
        if m.is_empty() {
            return false;
        }
        if eq_ci(&m, &self.bucket_key)
            || eq_ci(&m, &self.bucket_id)
            || self.rollup_group.as_deref().is_some_and(|rg| eq_ci(&m, rg))
            || self.models.iter().any(|bm| eq_ci(&m, bm))
        {
            return true;
        }
        if let Some((prov, bare)) = m.split_once(':').or_else(|| m.split_once('/')) {
            let prov = prov.trim();
            let bare = bare.trim();
            let prov_ok = self.provider.trim().is_empty() || eq_ci(prov, &self.provider);
            if !bare.is_empty() && prov_ok {
                if self.models.iter().any(|bm| eq_ci(bare, bm)) {
                    return true;
                }
                if m.contains(':') {
                    if let Some((env, slug)) = bare.split_once('/') {
                        let env = env.trim();
                        let slug = slug.trim();
                        if !env.is_empty()
                            && !slug.is_empty()
                            && surface_matches_env(&self.surface, prov, env)
                            && (eq_ci(slug, &self.bucket_id)
                                || self.models.iter().any(|bm| eq_ci(slug, bm)))
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    pub fn matches_pool(&self, raw_pool: &str) -> bool {
        let p = raw_pool.trim();
        !p.is_empty()
            && (eq_ci(p, &self.bucket_key)
                || eq_ci(p, &self.bucket_id)
                || self.rollup_group.as_deref().is_some_and(|rg| eq_ci(p, rg)))
    }

    pub fn matches_provider(&self, raw_provider: &str) -> bool {
        let p = raw_provider.trim();
        !p.is_empty() && (eq_ci(p, &self.provider) || eq_ci(p, &self.surface))
    }

    pub fn background_cap_for(&self, configured_cap: usize) -> usize {
        if configured_cap == 0 {
            return 0;
        }
        match self.phase {
            QuotaScalePhase::Full => configured_cap,
            QuotaScalePhase::HardStop => 0,
            QuotaScalePhase::ScaledDown => {
                let floor = self.min_concurrent.max(1).min(configured_cap);
                let span = (configured_cap - floor) as u128;
                let bps = u128::from(self.scale_bps.min(FULL_SCALE_BPS));
                let scaled = (span * bps) / u128::from(FULL_SCALE_BPS);
                floor + usize::try_from(scaled).unwrap_or(configured_cap - floor)
            }
        }
    }
}

/// Resolved concurrency cap and diagnostic trace for one pool/selector and admission tier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EffectiveQuotaCap {
    pub configured_cap: usize,
    pub effective_cap: usize,
    pub background_cap: usize,
    pub phase: QuotaScalePhase,
    pub admission: QuotaAdmissionClass,
    pub scale_bps: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_bps: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<ScaleHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl EffectiveQuotaCap {
    pub fn unscaled(configured_cap: usize, admission: QuotaAdmissionClass) -> Self {
        Self {
            configured_cap,
            effective_cap: configured_cap,
            background_cap: configured_cap,
            phase: QuotaScalePhase::Full,
            admission,
            scale_bps: FULL_SCALE_BPS,
            bucket_key: None,
            headroom_bps: None,
            hold: None,
            reason: None,
        }
    }

    pub fn from_entry(
        configured_cap: usize,
        entry: Option<&BucketScaleEntry>,
        admission: QuotaAdmissionClass,
    ) -> Self {
        let Some(e) = entry.filter(|e| e.phase != QuotaScalePhase::Full) else {
            return Self::unscaled(configured_cap, admission);
        };
        let background_cap = e.background_cap_for(configured_cap);
        let effective_cap = if configured_cap == 0 {
            0
        } else {
            match (e.phase, admission) {
                (QuotaScalePhase::Full, _) => configured_cap,
                (_, QuotaAdmissionClass::Interactive) => configured_cap,
                (QuotaScalePhase::ScaledDown, QuotaAdmissionClass::PriorityZero) => background_cap
                    .saturating_add(QUOTA_SCALE_P0_RESERVE_SLOTS)
                    .min(configured_cap),
                (QuotaScalePhase::ScaledDown, QuotaAdmissionClass::Background) => background_cap,
                (QuotaScalePhase::HardStop, QuotaAdmissionClass::PriorityZero)
                | (QuotaScalePhase::HardStop, QuotaAdmissionClass::Background) => 0,
            }
        };
        let reason = match admission {
            QuotaAdmissionClass::Interactive if configured_cap > 0 => {
                format!("{}; interactive retains configured cap", e.reason)
            }
            QuotaAdmissionClass::PriorityZero if effective_cap > background_cap => {
                format!(
                    "{}; P0 +{} reserve slot",
                    e.reason,
                    effective_cap - background_cap
                )
            }
            _ => e.reason.clone(),
        };
        Self {
            configured_cap,
            effective_cap,
            background_cap,
            phase: e.phase,
            admission,
            scale_bps: e.scale_bps,
            bucket_key: Some(e.bucket_key.clone()),
            headroom_bps: Some(e.headroom_bps),
            hold: e.hold,
            reason: Some(reason),
        }
    }

    pub fn is_scaled(&self) -> bool {
        self.phase != QuotaScalePhase::Full
    }

    pub fn is_reduced(&self) -> bool {
        self.effective_cap < self.configured_cap
    }

    /// Appends structured quota-scale diagnostic fields onto a trace event JSON object when scaled.
    pub fn enrich_trace_payload(&self, payload: &mut Value) {
        if !self.is_scaled() {
            return;
        }
        let Some(obj) = payload.as_object_mut() else {
            return;
        };
        obj.insert("configured_cap".into(), json!(self.configured_cap));
        obj.insert("effective_cap".into(), json!(self.effective_cap));
        obj.insert("background_cap".into(), json!(self.background_cap));
        obj.insert("quota_scale_phase".into(), json!(self.phase.as_str()));
        obj.insert("quota_scale_bps".into(), json!(self.scale_bps));
        obj.insert("admission_class".into(), json!(self.admission.as_str()));
        if let Some(ref bk) = self.bucket_key {
            obj.insert("quota_scale_bucket".into(), json!(bk));
        }
        if let Some(hold) = self.hold {
            obj.insert("quota_scale_hold".into(), json!(hold.as_str()));
        }
        if let Some(ref reason) = self.reason {
            obj.insert("quota_scale_reason".into(), json!(reason));
        }
    }
}

/// Lookup keys used to match a pool, selector, task, or actor against [`QuotaScaleState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuotaScaleQuery {
    pub models: Vec<String>,
    pub pools: Vec<String>,
    pub providers: Vec<String>,
}

impl QuotaScaleQuery {
    pub fn for_model(model: Option<&str>) -> Self {
        let mut q = Self::default();
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            q.models.push(m.to_string());
        }
        q
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty() && self.pools.is_empty() && self.providers.is_empty()
    }
}

/// Builds a [`QuotaScaleQuery`] for a resolved dispatch `model` and optional task/scope `node`.
pub fn quota_scale_query_for_node(model: Option<&str>, node: Option<&Node>) -> QuotaScaleQuery {
    let mut query = QuotaScaleQuery::for_model(model);
    let Some(n) = node else {
        return query;
    };
    let has_resolved_model = !query.models.is_empty();
    let push_unique = |dst: &mut Vec<String>, raw: &str| {
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() && !dst.iter().any(|x| eq_ci(x, &norm)) {
            dst.push(norm);
        }
    };
    for tag in &n.tags {
        let low = tag.trim().to_ascii_lowercase();
        if let Some(m) = low.strip_prefix("model:") {
            if !has_resolved_model {
                push_unique(&mut query.models, m);
            }
        } else if let Some(p) = low.strip_prefix("pool:") {
            push_unique(&mut query.pools, p);
        } else if let Some(prov) = low.strip_prefix("provider:") {
            push_unique(&mut query.providers, prov);
        }
    }
    if let Some(p) = n.body.get("pool").and_then(Value::as_str) {
        push_unique(&mut query.pools, p);
    }
    if let Some(prov) = n.body.get("provider").and_then(Value::as_str) {
        push_unique(&mut query.providers, prov);
    }
    query
}

/// Persisted snapshot under [`STATE_SPARE_QUOTA_SCALE`], present only while at least one bucket is
/// non-`Full`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QuotaScaleState {
    pub updated_at_ms: i64,
    pub buckets: BTreeMap<String, BucketScaleEntry>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub model_aliases: BTreeMap<String, Vec<String>>,
}

impl QuotaScaleState {
    /// Store KV key prefix for single-writer external quota-scale overlay snapshots
    /// (`swarm.quota_scale.overlay.<plugin>`).
    pub const OVERLAY_KEY_PREFIX: &'static str = "swarm.quota_scale.overlay.";
    /// Store node ID prefix for single-writer external quota-scale overlay snapshots.
    pub const OVERLAY_NODE_ID_PREFIX: &'static str = "state:store:swarm.quota_scale.overlay.";

    pub fn overlay_plugin_name(id: &str) -> Option<&str> {
        id.strip_prefix(Self::OVERLAY_NODE_ID_PREFIX).filter(|s| !s.is_empty())
    }

    pub fn is_scale_node_id(id: &str) -> bool {
        id == STATE_SPARE_QUOTA_SCALE_NODE_ID || Self::overlay_plugin_name(id).is_some()
    }

    /// Merges an external overlay snapshot into `self`, keeping the strictest cap per bucket.
    pub fn merge_overlay(&mut self, other: Self) {
        if other.is_empty() {
            return;
        }
        self.updated_at_ms = self.updated_at_ms.max(other.updated_at_ms);
        for (key, mut entry) in other.buckets {
            if entry.phase == QuotaScalePhase::Full {
                continue;
            }
            match self.buckets.get_mut(&key) {
                Some(prev) => {
                    if entry.is_tighter_than(prev) {
                        std::mem::swap(prev, &mut entry);
                    }
                    for m in entry.models {
                        if !prev.models.iter().any(|x| eq_ci(x, &m)) {
                            prev.models.push(m);
                        }
                    }
                }
                None => {
                    self.buckets.insert(key, entry);
                }
            }
        }
        for (alias, cands) in other.model_aliases {
            if !cands.is_empty() {
                self.model_aliases.insert(alias, cands);
            }
        }
    }

    /// Loads active base (when `include_base`) and overlay nodes via keyset prefix scan so
    /// stores exceeding the `StoreRead::Nodes` limit never drop an active scale snapshot.
    pub(crate) fn load_scale_nodes(store: &dyn StoreBackend, include_base: bool) -> Result<Vec<Node>, String> {
        let mut nodes = Vec::new();
        if include_base {
            nodes.extend(store.node_get(STATE_SPARE_QUOTA_SCALE_NODE_ID)?);
        }
        let mut cursor = Self::OVERLAY_NODE_ID_PREFIX.to_string();
        loop {
            let page = store.active_nodes_page(Some(&cursor), 32)?;
            let full = page.len() == 32;
            let mut past = false;
            for node in page {
                if Self::overlay_plugin_name(&node.id).is_none() {
                    past = true;
                    break;
                }
                cursor = node.id.clone();
                nodes.push(node);
            }
            if past || !full {
                break;
            }
        }
        Ok(nodes)
    }

    /// Loads the base snapshot (when `include_base`) merged with active, non-disabled overlays.
    pub fn load_filtered(
        store: &dyn StoreBackend,
        include_base: bool,
        disabled_overlays: &BTreeSet<String>,
    ) -> Result<Option<Self>, String> {
        let nodes = Self::load_scale_nodes(store, include_base)?;
        merge_scale_nodes(&nodes, include_base, disabled_overlays, true)
    }

    /// Extracts the base snapshot (when `include_base`) merged with active, non-disabled overlays.
    pub fn from_nodes_filtered(
        nodes: &[Node],
        include_base: bool,
        disabled_overlays: &BTreeSet<String>,
    ) -> Option<Self> {
        merge_scale_nodes(nodes, include_base, disabled_overlays, false).ok().flatten()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    pub fn resolve_model_entry(&self, model: &str) -> Option<&BucketScaleEntry> {
        let mut visited = BTreeSet::new();
        self.resolve_model_inner(model, 0, &mut visited)
    }

    fn resolve_model_inner(
        &self,
        raw_model: &str,
        depth: usize,
        visited: &mut BTreeSet<String>,
    ) -> Option<&BucketScaleEntry> {
        let m = raw_model.trim().to_ascii_lowercase();
        if m.is_empty() || self.buckets.is_empty() {
            return None;
        }
        let mut direct: Option<&BucketScaleEntry> = None;
        for entry in self.buckets.values() {
            if entry.phase != QuotaScalePhase::Full && entry.matches_model(&m) {
                direct = pick_tighter(direct, Some(entry));
            }
        }
        if depth >= MAX_ALIAS_DEPTH || !visited.insert(m.clone()) {
            return direct;
        }
        let aliased = self
            .model_aliases
            .get(&m)
            .filter(|cands| !cands.is_empty())
            .and_then(|cands| self.resolve_group_inner(cands, depth + 1, visited));
        visited.remove(&m);
        pick_tighter(direct, aliased)
    }

    fn resolve_group_inner(
        &self,
        candidates: &[String],
        depth: usize,
        visited: &mut BTreeSet<String>,
    ) -> Option<&BucketScaleEntry> {
        let mut healthiest: Option<&BucketScaleEntry> = None;
        let mut saw_any = false;
        for cand in candidates {
            let clean = cand.trim().to_ascii_lowercase();
            if clean.is_empty() || visited.contains(&clean) {
                continue;
            }
            saw_any = true;
            let entry = self.resolve_model_inner(&clean, depth, visited)?;
            healthiest = match healthiest {
                Some(prev) if !entry.is_healthier_than(prev) => Some(prev),
                _ => Some(entry),
            };
        }
        if saw_any { healthiest } else { None }
    }

    pub fn resolve_entry(&self, query: &QuotaScaleQuery) -> Option<&BucketScaleEntry> {
        if self.buckets.is_empty() || query.is_empty() {
            return None;
        }
        let mut tightest: Option<&BucketScaleEntry> = None;
        let has_model = query.models.iter().any(|m| !m.trim().is_empty());
        for m in &query.models {
            tightest = pick_tighter(tightest, self.resolve_model_entry(m));
        }
        for p in &query.pools {
            for entry in self.buckets.values() {
                if entry.phase != QuotaScalePhase::Full && entry.matches_pool(p) {
                    tightest = pick_tighter(tightest, Some(entry));
                }
            }
        }
        if !has_model && tightest.is_none() {
            for prov in &query.providers {
                for entry in self.buckets.values() {
                    if entry.phase != QuotaScalePhase::Full && entry.matches_provider(prov) {
                        tightest = pick_tighter(tightest, Some(entry));
                    }
                }
            }
        }
        tightest
    }

    pub fn effective_cap(
        &self,
        configured_cap: usize,
        query: &QuotaScaleQuery,
        admission: QuotaAdmissionClass,
    ) -> EffectiveQuotaCap {
        EffectiveQuotaCap::from_entry(configured_cap, self.resolve_entry(query), admission)
    }
}

fn pick_tighter<'a>(
    a: Option<&'a BucketScaleEntry>,
    b: Option<&'a BucketScaleEntry>,
) -> Option<&'a BucketScaleEntry> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if y.is_tighter_than(x) { y } else { x }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Inputs for one deterministic [`evaluate_bucket_scale`] step.
#[derive(Clone, Debug)]
pub struct BucketScaleInput<'a> {
    pub bucket_key: &'a str,
    pub provider: &'a str,
    pub surface: &'a str,
    pub bucket_id: &'a str,
    pub rollup_group: Option<&'a str>,
    pub models: Vec<String>,
    pub now_ms: i64,
    pub headroom: Option<QuotaHeadroomSignal>,
    pub hard_stop_reason: Option<String>,
    pub cleared_at_ms: Option<i64>,
}

/// Observed cap-affecting transition emitted as [`EVENT_TRACE_QUOTA_SCALE_CHANGED`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketScaleTransition {
    pub bucket_key: String,
    pub provider: String,
    pub prev_phase: QuotaScalePhase,
    pub phase: QuotaScalePhase,
    pub prev_step: u8,
    pub step: u8,
    pub steps: u8,
    pub prev_scale_bps: u16,
    pub scale_bps: u16,
    pub min_concurrent: usize,
    pub headroom_bps: Option<u16>,
    pub signal: String,
    pub hold: Option<ScaleHold>,
    pub reason: String,
}

struct NextEntrySpec {
    phase: QuotaScalePhase,
    step: u8,
    scale_bps: u16,
    hold: Option<ScaleHold>,
    last_transition_ms: i64,
    headroom_bps: u16,
    signal: String,
    reason: String,
}

/// Pure, deterministic per-bucket hysteresis and cooldown state transition.
///
/// Returns `(next_entry, transition)` where `next_entry` is `None` when the bucket is `Full` and
/// `transition` is `Some` only when `(phase, step, scale_bps, min_concurrent)` changed.
pub fn evaluate_bucket_scale(
    cfg: &QuotaScaleConfig,
    prev: Option<&BucketScaleEntry>,
    input: BucketScaleInput<'_>,
) -> (Option<BucketScaleEntry>, Option<BucketScaleTransition>) {
    let steps = cfg.steps.max(1);
    let min_concurrent = cfg.min_concurrent.max(1);
    let prev_phase = prev.map_or(QuotaScalePhase::Full, |p| p.phase);
    let prev_step_norm = match prev {
        None => steps,
        Some(p) if p.phase == QuotaScalePhase::Full => steps,
        Some(p) if p.phase == QuotaScalePhase::HardStop => 0,
        Some(p) if p.steps == steps => p.step.min(steps),
        Some(p) => ((u32::from(p.scale_bps.min(FULL_SCALE_BPS)) * u32::from(steps))
            / u32::from(FULL_SCALE_BPS)) as u8,
    };
    let prev_raw_step = prev.map_or(steps, |p| p.step);
    let prev_scale_bps = prev.map_or(FULL_SCALE_BPS, |p| p.scale_bps);
    let prev_min_concurrent = prev.map_or(min_concurrent, |p| p.min_concurrent);

    let build_entry = |spec: NextEntrySpec| {
        let mut entry = BucketScaleEntry {
            bucket_key: input.bucket_key.to_string(),
            provider: input.provider.to_string(),
            surface: input.surface.to_string(),
            bucket_id: input.bucket_id.to_string(),
            rollup_group: input.rollup_group.map(str::to_string),
            models: input.models.clone(),
            phase: spec.phase,
            step: spec.step,
            steps,
            scale_bps: spec.scale_bps,
            min_concurrent,
            headroom_bps: spec.headroom_bps,
            signal: spec.signal,
            hold: spec.hold,
            last_transition_ms: spec.last_transition_ms,
            reason: spec.reason,
        };
        if let Some(p) = prev {
            let same_state = p.phase == entry.phase
                && p.step == entry.step
                && p.steps == entry.steps
                && p.scale_bps == entry.scale_bps
                && p.min_concurrent == entry.min_concurrent
                && p.hold == entry.hold
                && p.signal == entry.signal
                && p.last_transition_ms == entry.last_transition_ms;
            if same_state {
                entry.headroom_bps = p.headroom_bps;
                entry.reason = p.reason.clone();
            }
        }
        let changed = (prev_phase, prev_raw_step, prev_scale_bps, prev_min_concurrent)
            != (entry.phase, entry.step, entry.scale_bps, entry.min_concurrent);
        let tr = changed.then(|| BucketScaleTransition {
            bucket_key: entry.bucket_key.clone(),
            provider: entry.provider.clone(),
            prev_phase,
            phase: entry.phase,
            prev_step: prev_raw_step,
            step: entry.step,
            steps,
            prev_scale_bps,
            scale_bps: entry.scale_bps,
            min_concurrent,
            headroom_bps: Some(entry.headroom_bps),
            signal: entry.signal.clone(),
            hold: entry.hold,
            reason: entry.reason.clone(),
        });
        (Some(entry), tr)
    };

    let build_full = |headroom_bps: Option<u16>, signal: String, reason: String| {
        let tr = (prev_phase != QuotaScalePhase::Full).then(|| BucketScaleTransition {
            bucket_key: input.bucket_key.to_string(),
            provider: input.provider.to_string(),
            prev_phase,
            phase: QuotaScalePhase::Full,
            prev_step: prev_raw_step,
            step: steps,
            steps,
            prev_scale_bps,
            scale_bps: FULL_SCALE_BPS,
            min_concurrent,
            headroom_bps,
            signal,
            hold: None,
            reason,
        });
        (None, tr)
    };

    if let Some(hs_reason) = input.hard_stop_reason {
        let bps = input.headroom.as_ref().map_or(0, |h| h.bps);
        let last_ms = match prev {
            Some(p) if p.phase == QuotaScalePhase::HardStop => p.last_transition_ms,
            _ => input.now_ms,
        };
        let reason = format!(
            "quota hard-stop on '{}' ({hs_reason}; headroom {:.1}%)",
            input.bucket_key,
            f64::from(bps) / 100.0
        );
        return build_entry(NextEntrySpec {
            phase: QuotaScalePhase::HardStop,
            step: 0,
            scale_bps: 0,
            hold: None,
            last_transition_ms: last_ms,
            headroom_bps: bps,
            signal: hs_reason,
            reason,
        });
    }

    let Some(sig) = input.headroom else {
        return build_full(
            None,
            "none".into(),
            format!(
                "quota scale-down cleared on '{}': no active fresh headroom signal",
                input.bucket_key
            ),
        );
    };

    let raw_step = cfg.step_for_headroom_bps(sig.bps);
    let hyst_bps = u16::from(cfg.hysteresis_pct) * 100;
    let recover_step = if sig.bps >= FULL_SCALE_BPS {
        steps
    } else {
        cfg.step_for_headroom_bps(sig.bps.saturating_sub(hyst_bps))
    };
    let explicitly_cleared = prev.is_some_and(|p| {
        p.phase == QuotaScalePhase::HardStop
            && input.cleared_at_ms.is_some_and(|c| c > p.last_transition_ms)
    });
    let cooldown_elapsed = match prev {
        None => true,
        Some(p) => {
            cfg.cooldown_ms <= 0
                || explicitly_cleared
                || input.now_ms.saturating_sub(p.last_transition_ms) >= cfg.cooldown_ms
        }
    };

    let format_scaled_reason =
        |step: u8, scale_bps: u16, hold: Option<ScaleHold>, last_ms: i64| -> String {
            let hold_suffix = match hold {
                None => String::new(),
                Some(ScaleHold::Hysteresis) => {
                    format!(", held by hysteresis (+{}%)", cfg.hysteresis_pct)
                }
                Some(ScaleHold::Cooldown) => {
                    let until_ms = last_ms.saturating_add(cfg.cooldown_ms.max(0));
                    format!(", held by cooldown until {until_ms}ms")
                }
            };
            format!(
                "quota scale-down on '{}': step {step}/{steps} ({scale_bps} bps, floor {min_concurrent}) at {:.1}% headroom via {}{hold_suffix}",
                input.bucket_key,
                f64::from(sig.bps) / 100.0,
                sig.source
            )
        };

    if prev_phase == QuotaScalePhase::HardStop {
        let prev_last = prev.map_or(input.now_ms, |p| p.last_transition_ms);
        if !cooldown_elapsed {
            let until_ms = prev_last.saturating_add(cfg.cooldown_ms.max(0));
            let reason = format!(
                "quota hard-stop on '{}' held by cooldown until {until_ms}ms (headroom {:.1}% via {})",
                input.bucket_key,
                f64::from(sig.bps) / 100.0,
                sig.source
            );
            return build_entry(NextEntrySpec {
                phase: QuotaScalePhase::HardStop,
                step: 0,
                scale_bps: 0,
                hold: Some(ScaleHold::Cooldown),
                last_transition_ms: prev_last,
                headroom_bps: sig.bps,
                signal: sig.source,
                reason,
            });
        }
        let target = if explicitly_cleared { raw_step } else { recover_step };
        if target >= steps {
            let reason = format!(
                "quota scale-down recovered on '{}' at {:.1}% headroom via {}",
                input.bucket_key,
                f64::from(sig.bps) / 100.0,
                sig.source
            );
            return build_full(Some(sig.bps), sig.source, reason);
        }
        let scale_bps = cfg.scale_bps_for_step(target);
        let hold = (raw_step > target).then_some(ScaleHold::Hysteresis);
        let reason = format_scaled_reason(target, scale_bps, hold, input.now_ms);
        return build_entry(NextEntrySpec {
            phase: QuotaScalePhase::ScaledDown,
            step: target,
            scale_bps,
            hold,
            last_transition_ms: input.now_ms,
            headroom_bps: sig.bps,
            signal: sig.source,
            reason,
        });
    }

    if raw_step < prev_step_norm {
        let scale_bps = cfg.scale_bps_for_step(raw_step);
        let reason = format_scaled_reason(raw_step, scale_bps, None, input.now_ms);
        return build_entry(NextEntrySpec {
            phase: QuotaScalePhase::ScaledDown,
            step: raw_step,
            scale_bps,
            hold: None,
            last_transition_ms: input.now_ms,
            headroom_bps: sig.bps,
            signal: sig.source,
            reason,
        });
    }

    if prev_phase == QuotaScalePhase::Full {
        return (None, None);
    }

    let prev_last = prev.map_or(input.now_ms, |p| p.last_transition_ms);
    if raw_step > prev_step_norm {
        if recover_step <= prev_step_norm {
            let scale_bps = cfg.scale_bps_for_step(prev_step_norm);
            let reason = format_scaled_reason(
                prev_step_norm,
                scale_bps,
                Some(ScaleHold::Hysteresis),
                prev_last,
            );
            return build_entry(NextEntrySpec {
                phase: QuotaScalePhase::ScaledDown,
                step: prev_step_norm,
                scale_bps,
                hold: Some(ScaleHold::Hysteresis),
                last_transition_ms: prev_last,
                headroom_bps: sig.bps,
                signal: sig.source,
                reason,
            });
        }
        if !cooldown_elapsed {
            let scale_bps = cfg.scale_bps_for_step(prev_step_norm);
            let reason = format_scaled_reason(
                prev_step_norm,
                scale_bps,
                Some(ScaleHold::Cooldown),
                prev_last,
            );
            return build_entry(NextEntrySpec {
                phase: QuotaScalePhase::ScaledDown,
                step: prev_step_norm,
                scale_bps,
                hold: Some(ScaleHold::Cooldown),
                last_transition_ms: prev_last,
                headroom_bps: sig.bps,
                signal: sig.source,
                reason,
            });
        }
        if recover_step >= steps {
            let reason = format!(
                "quota scale-down recovered on '{}' at {:.1}% headroom via {}",
                input.bucket_key,
                f64::from(sig.bps) / 100.0,
                sig.source
            );
            return build_full(Some(sig.bps), sig.source, reason);
        }
        let scale_bps = cfg.scale_bps_for_step(recover_step);
        let hold = (raw_step > recover_step).then_some(ScaleHold::Hysteresis);
        let reason = format_scaled_reason(recover_step, scale_bps, hold, input.now_ms);
        return build_entry(NextEntrySpec {
            phase: QuotaScalePhase::ScaledDown,
            step: recover_step,
            scale_bps,
            hold,
            last_transition_ms: input.now_ms,
            headroom_bps: sig.bps,
            signal: sig.source,
            reason,
        });
    }

    if prev_step_norm >= steps {
        let reason = format!(
            "quota scale-down recovered on '{}' at {:.1}% headroom via {}",
            input.bucket_key,
            f64::from(sig.bps) / 100.0,
            sig.source
        );
        return build_full(Some(sig.bps), sig.source, reason);
    }
    let scale_bps = cfg.scale_bps_for_step(prev_step_norm);
    let reason = format_scaled_reason(prev_step_norm, scale_bps, None, prev_last);
    build_entry(NextEntrySpec {
        phase: QuotaScalePhase::ScaledDown,
        step: prev_step_norm,
        scale_bps,
        hold: None,
        last_transition_ms: prev_last,
        headroom_bps: sig.bps,
        signal: sig.source,
        reason,
    })
}

fn merge_scale_nodes(
    nodes: &[Node],
    include_base: bool,
    disabled_overlays: &BTreeSet<String>,
    strict: bool,
) -> Result<Option<QuotaScaleState>, String> {
    let decode = |n: &Node| -> Result<Option<QuotaScaleState>, String> {
        match serde_json::from_value(n.body.clone()) {
            Ok(st) => Ok(Some(st)),
            Err(e) if strict => Err(format!("invalid {}: {e}", n.id)),
            Err(_) => Ok(None),
        }
    };
    let mut merged = match include_base
        .then(|| nodes.iter().find(|n| !n.deleted && n.id == STATE_SPARE_QUOTA_SCALE_NODE_ID))
        .flatten()
    {
        Some(node) => decode(node)?.unwrap_or_default(),
        None => QuotaScaleState::default(),
    };
    let mut overlays: Vec<&Node> = nodes
        .iter()
        .filter(|n| {
            !n.deleted
                && QuotaScaleState::overlay_plugin_name(&n.id)
                    .is_some_and(|p| !disabled_overlays.contains(p))
        })
        .collect();
    overlays.sort_by(|a, b| a.id.cmp(&b.id));
    for node in overlays {
        if let Some(ov) = decode(node)? {
            merged.merge_overlay(ov);
        }
    }
    Ok((!merged.is_empty()).then_some(merged))
}

/// Reads the published [`QuotaScaleState`] merged with active external overlays via CAS-recorded
/// graph lookups so consuming policies stay independently toggleable in `ContractGraph`.
pub async fn read_quota_scale_state(sf: &StateFn) -> Result<Option<QuotaScaleState>, String> {
    let mut nodes = read_nodes(sf, "nodes?tags=state&owner=store&limit=500").await?;
    if let Some(base) = read_node(sf, STATE_SPARE_QUOTA_SCALE_NODE_ID).await? {
        nodes.retain(|n| n.id != STATE_SPARE_QUOTA_SCALE_NODE_ID);
        nodes.push(base);
    }
    merge_scale_nodes(&nodes, true, &BTreeSet::new(), true)
}

/// Reads the published [`QuotaScaleState`] merged with active overlays directly from a [`Store`].
pub fn load_quota_scale_state(store: &dyn StoreBackend) -> Result<Option<QuotaScaleState>, String> {
    QuotaScaleState::load_filtered(store, true, &BTreeSet::new())
}

/// Extracts the published [`QuotaScaleState`] merged with active overlays from a node slice.
pub fn quota_scale_state_from_nodes(nodes: &[Node]) -> Option<QuotaScaleState> {
    QuotaScaleState::from_nodes_filtered(nodes, true, &BTreeSet::new())
}

/// Parses `[[models.virtual]]` declarative alias -> candidate lists strictly from a config root.
pub fn parse_virtual_model_aliases_from_root(
    root: &Value,
    cp: &Path,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let Some(models_obj) = models_config_table(root, cp)? else {
        return Ok(BTreeMap::new());
    };
    let Some(raw_virtual) = models_obj.get("virtual").filter(|v| !v.is_null()) else {
        return Ok(BTreeMap::new());
    };
    let entries = raw_virtual.as_array().ok_or_else(|| {
        format!("invalid [[models.virtual]] in {}: expected array of tables", cp.display())
    })?;
    let mut out = BTreeMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        let obj = entry.as_object().ok_or_else(|| {
            format!("invalid [[models.virtual]][{idx}] in {}: expected table", cp.display())
        })?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "invalid [[models.virtual]][{idx}].id in {}: expected non-empty string",
                    cp.display()
                )
            })?;
        let raw_cands = obj.get("candidates").and_then(Value::as_array).ok_or_else(|| {
            format!(
                "invalid [[models.virtual]][{idx}].candidates in {}: expected array of strings",
                cp.display()
            )
        })?;
        let mut cands = Vec::new();
        for c in raw_cands {
            let s = c.as_str().ok_or_else(|| {
                format!(
                    "invalid [[models.virtual]][{idx}].candidates in {}: expected string",
                    cp.display()
                )
            })?;
            let norm = s.trim().to_ascii_lowercase();
            if !norm.is_empty() && !cands.contains(&norm) {
                cands.push(norm);
            }
        }
        if cands.is_empty() {
            return Err(format!(
                "invalid [[models.virtual]][{idx}] ('{id}') in {}: requires at least one candidate",
                cp.display()
            ));
        }
        out.insert(id.to_ascii_lowercase(), cands);
    }
    Ok(out)
}

/// Returns whether `[plugins.spare_quota.scale_down]` is enabled in `root`, failing closed on
/// malformed `[plugins.spare_quota]` configuration.
pub fn is_quota_scale_enabled_in_config_root(root: &Value, cp: &Path) -> Result<bool, String> {
    let Some(plugins) = root.get("plugins").filter(|v| !v.is_null()) else {
        return Ok(true);
    };
    let plugins_obj = plugins
        .as_object()
        .ok_or_else(|| format!("invalid [plugins] in {}: expected table", cp.display()))?;
    let list_disables = |val: Option<&Value>, target: &str| {
        val.and_then(Value::as_array).is_some_and(|arr| {
            arr.iter().filter_map(Value::as_str).any(|s| s.trim().eq_ignore_ascii_case(target))
        })
    };
    if list_disables(plugins_obj.get("disabled"), SPARE_QUOTA_NAME)
        || list_disables(plugins_obj.get("disabled"), crate::SWARM_NAME)
    {
        return Ok(false);
    }
    let mut swarm_sq: Option<&Value> = None;
    if let Some(sw) = plugins_obj.get(crate::SWARM_NAME).filter(|v| !v.is_null()) {
        if sw.as_bool() == Some(false) {
            return Ok(false);
        }
        if let Some(sw_obj) = sw.as_object() {
            if sw_obj.get("enabled").and_then(Value::as_bool) == Some(false)
                || list_disables(sw_obj.get("disabled"), SPARE_QUOTA_NAME)
            {
                return Ok(false);
            }
            swarm_sq = sw_obj.get(SPARE_QUOTA_NAME);
        }
    }
    let Some(raw_sq) = plugins_obj.get(SPARE_QUOTA_NAME).or(swarm_sq).filter(|v| !v.is_null())
    else {
        return Ok(true);
    };
    if let Some(b) = raw_sq.as_bool() {
        return Ok(b);
    }
    let parsed = SpareQuota::from_config_value(raw_sq)
        .map_err(|e| format!("invalid [plugins.spare_quota] in {}: {e}", cp.display()))?;
    Ok(parsed.enabled && parsed.scale_down.enabled)
}

/// Returns `true` for human-facing coordinator/chat roles that retain full configured concurrency
/// under tight quota headroom.
pub fn is_interactive_role_name(role: &str) -> bool {
    matches!(role.trim().to_ascii_lowercase().as_str(), "lead" | "chat" | "cos")
}

/// Classifies a node's [`QuotaAdmissionClass`] from its own typed tags and body.
pub fn classify_admission_class(tags: &[String], body: &Value) -> QuotaAdmissionClass {
    if body.get("interactive").and_then(Value::as_bool) == Some(true)
        || body.pointer("/meta/interactive").and_then(Value::as_bool) == Some(true)
        || body.pointer("/spec/interactive").and_then(Value::as_bool) == Some(true)
    {
        return QuotaAdmissionClass::Interactive;
    }

    if has_tag(tags, TAG_ACTOR)
        && ((has_tag(tags, TAG_HUMAN) && !has_tag(tags, TAG_AGENT))
            || has_tag(tags, TAG_USER_CREATED)
            || tags.iter().any(|t| is_standing_lifecycle_tag(t))
            || body
                .pointer("/meta/lifecycle")
                .and_then(Value::as_str)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("standing"))
            || body.pointer("/spec/keep_alive").and_then(Value::as_bool) == Some(true)
            || is_interactive_actor_role(tags, body))
    {
        return QuotaAdmissionClass::Interactive;
    }

    let explicit_prio = body
        .get("priority")
        .or_else(|| body.pointer("/meta/priority"))
        .or_else(|| body.pointer("/spec/priority"))
        .and_then(Value::as_i64);
    match explicit_prio {
        Some(p) if p <= 0 => QuotaAdmissionClass::PriorityZero,
        Some(_) => QuotaAdmissionClass::Background,
        None if has_tag(tags, "priority:0") || has_tag(tags, "priority:p0") => {
            QuotaAdmissionClass::PriorityZero
        }
        None => QuotaAdmissionClass::Background,
    }
}

/// Classifies a task or thread scope node, treating human-authored non-task thread/message scopes
/// as [`QuotaAdmissionClass::Interactive`].
pub fn classify_scope_node_admission(node: &Node) -> QuotaAdmissionClass {
    let direct = classify_admission_class(&node.tags, &node.body);
    if direct != QuotaAdmissionClass::Background {
        return direct;
    }
    if !has_tag(&node.tags, "task") {
        let human_owner = node.owner.trim().starts_with("human:");
        let human_author = node
            .body
            .get("author")
            .and_then(Value::as_str)
            .is_some_and(|a| a.trim().starts_with("human:"));
        if human_owner || human_author {
            return QuotaAdmissionClass::Interactive;
        }
    }
    QuotaAdmissionClass::Background
}

/// Classifies an incoming node, resolving an ephemeral actor's bound task/thread scope node via
/// `node:<id>` so spawned P0 workers retain [`QuotaAdmissionClass::PriorityZero`] even when
/// `priority:*` tags are not copied onto the actor node.
pub async fn classify_admission_class_with_state(
    tags: &[String],
    body: &Value,
    sf: &StateFn,
) -> Result<QuotaAdmissionClass, String> {
    let direct = classify_admission_class(tags, body);
    if direct != QuotaAdmissionClass::Background || !has_tag(tags, TAG_ACTOR) {
        return Ok(direct);
    }
    let scope_id = ["/meta/task_id", "/meta/scope_id", "/meta/ephemeral_for"]
        .into_iter()
        .find_map(|ptr| {
            body.pointer(ptr).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        })
        .or_else(|| {
            tags.iter().find_map(|t| {
                t.strip_prefix("ephemeral_for:").map(str::trim).filter(|s| !s.is_empty())
            })
        });
    let Some(sid) = scope_id else {
        return Ok(QuotaAdmissionClass::Background);
    };
    let Some(scope_node) = read_node(sf, sid).await? else {
        return Ok(QuotaAdmissionClass::Background);
    };
    if scope_node.deleted {
        return Ok(QuotaAdmissionClass::Background);
    }
    Ok(classify_scope_node_admission(&scope_node))
}

fn is_interactive_actor_role(tags: &[String], body: &Value) -> bool {
    if tags.iter().any(|t| {
        t.trim()
            .to_ascii_lowercase()
            .strip_prefix("role:")
            .is_some_and(is_interactive_role_name)
    }) {
        return true;
    }
    ["/spec/role", "/meta/role", "/meta/pool_role"].iter().any(|ptr| {
        body.pointer(ptr).and_then(Value::as_str).is_some_and(is_interactive_role_name)
    })
}

fn surface_matches_env(surface: &str, prov: &str, env: &str) -> bool {
    let s = surface.trim();
    if s.is_empty() || eq_ci(s, prov) {
        return true;
    }
    let env_list = match s.split_once(':') {
        Some((sp, rest)) if eq_ci(sp.trim(), prov) => rest,
        Some(_) => return false,
        None => s,
    };
    env_list.split('+').any(|part| eq_ci(part.trim(), env))
}

pub(super) fn eq_ci(a: &str, b: &str) -> bool {
    !a.is_empty() && a.eq_ignore_ascii_case(b)
}

pub(super) fn fraction_to_bps(fraction: f64) -> u16 {
    ((fraction.clamp(0.0, 1.0) * f64::from(FULL_SCALE_BPS)) + 1e-6)
        .floor()
        .clamp(0.0, f64::from(FULL_SCALE_BPS)) as u16
}

fn normalize_candidate_list(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let norm = item.trim().to_ascii_lowercase();
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}
