//! Pure-data token usage, cost attribution, per-attempt [`UsageEvent`] provenance/outcome wire
//! types, [`TokenJob`] classification, and incremental [`UsageSourceCursor`] watermarks.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn finite_nonneg(v: Option<f64>) -> Option<f64> {
    v.filter(|c| c.is_finite() && *c >= 0.0)
}

// ── Semantic token-purpose classification ───────────────────────────────────────────────────────

pub use impromptu_turn::TokenJob;

fn trim_non_empty(s: Option<String>) -> Option<String> {
    s.map(|x| x.trim().to_string()).filter(|x| !x.is_empty())
}

// ── Per-reply `Usage`, `CostSource`, `CostSnapshot`, `UsageAccumulator` & meta map codec ────────

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    ProviderReported,
    Estimated,
    CorpInternal,
    Subscription,
    #[default]
    Unknown,
}

fn parse_cost_source(s: &str) -> CostSource {
    serde_json::from_value(Value::String(s.trim().to_ascii_lowercase()))
        .unwrap_or(CostSource::Unknown)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Usage {
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tokens_thought: u64,
    pub tokens_cached: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tokens_cache_write_5m: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tokens_cache_write_1h: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tokens_cache_write_other: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_source: Option<CostSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl Usage {
    pub fn has_tokens(&self) -> bool {
        self.tokens_in > 0
            || self.tokens_out > 0
            || self.tokens_thought > 0
            || self.tokens_cached > 0
            || self.tokens_cache_write_5m > 0
            || self.tokens_cache_write_1h > 0
            || self.tokens_cache_write_other > 0
    }

    pub fn add(&mut self, rhs: &Usage) {
        self.tokens_in = self.tokens_in.saturating_add(rhs.tokens_in);
        self.tokens_out = self.tokens_out.saturating_add(rhs.tokens_out);
        self.tokens_thought = self.tokens_thought.saturating_add(rhs.tokens_thought);
        self.tokens_cached = self.tokens_cached.saturating_add(rhs.tokens_cached);
        self.tokens_cache_write_5m =
            self.tokens_cache_write_5m.saturating_add(rhs.tokens_cache_write_5m);
        self.tokens_cache_write_1h =
            self.tokens_cache_write_1h.saturating_add(rhs.tokens_cache_write_1h);
        self.tokens_cache_write_other =
            self.tokens_cache_write_other.saturating_add(rhs.tokens_cache_write_other);
        if let Some(c) = finite_nonneg(rhs.cost_usd) {
            self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + c);
        }
        if self.cost_source.is_none() {
            self.cost_source = rhs.cost_source;
        }
        if self.model.is_none() {
            self.model = rhs.model.clone();
        }
        if self.provider.is_none() {
            self.provider = rhs.provider.clone();
        }
        if self.endpoint.is_none() {
            self.endpoint = rhs.endpoint.clone();
        }
    }
}

pub fn write_usage_meta(meta: &mut Map<String, Value>, u: &Usage) {
    meta.insert("tokens_in".into(), json!(u.tokens_in));
    meta.insert("tokens_out".into(), json!(u.tokens_out));
    meta.insert("tokens_thought".into(), json!(u.tokens_thought));
    meta.insert("tokens_cached".into(), json!(u.tokens_cached));
    for (k, n) in [
        ("tokens_cache_write_5m", u.tokens_cache_write_5m),
        ("tokens_cache_write_1h", u.tokens_cache_write_1h),
        ("tokens_cache_write_other", u.tokens_cache_write_other),
    ] {
        if n > 0 {
            meta.insert(k.into(), json!(n));
        } else {
            meta.remove(k);
        }
    }
    if let Some(c) = finite_nonneg(u.cost_usd) {
        meta.insert("cost_usd".into(), json!(c));
    } else {
        meta.remove("cost_usd");
    }
    if let Some(v) = u.cost_source.and_then(|s| serde_json::to_value(s).ok()) {
        meta.insert("cost_source".into(), v);
    } else {
        meta.remove("cost_source");
    }
    for (k, v) in [
        ("model", u.model.as_deref()),
        ("provider", u.provider.as_deref()),
        ("endpoint", u.endpoint.as_deref()),
    ] {
        if let Some(s) = v.filter(|s| !s.is_empty()) {
            meta.insert(k.into(), json!(s));
        } else {
            meta.remove(k);
        }
    }
}

pub fn usage_from_map(meta: &Map<String, Value>) -> Usage {
    let get_u = |k: &str| meta.get(k).and_then(Value::as_u64).unwrap_or(0);
    let get_s = |k: &str| meta.get(k).and_then(Value::as_str).map(str::to_string);
    Usage {
        tokens_in: get_u("tokens_in"),
        tokens_out: get_u("tokens_out"),
        tokens_thought: get_u("tokens_thought"),
        tokens_cached: get_u("tokens_cached"),
        tokens_cache_write_5m: get_u("tokens_cache_write_5m"),
        tokens_cache_write_1h: get_u("tokens_cache_write_1h"),
        tokens_cache_write_other: get_u("tokens_cache_write_other"),
        cost_usd: finite_nonneg(meta.get("cost_usd").and_then(Value::as_f64)),
        cost_source: meta.get("cost_source").and_then(Value::as_str).map(parse_cost_source),
        model: get_s("model"),
        provider: get_s("provider"),
        endpoint: get_s("endpoint"),
    }
}

pub fn usage_from_value(v: &Value) -> Usage {
    v.as_object().map(usage_from_map).unwrap_or_default()
}

pub fn set_reply_usage(reply: &mut impromptu_turn::ModelReply, u: &Usage) {
    write_usage_meta(&mut reply.meta, u);
}

pub fn reply_usage(reply: &impromptu_turn::ModelReply) -> Usage {
    usage_from_map(&reply.meta)
}

// ── Observation provenance, target, disjoint `TokenUsage`, `CostAccounting` & `UsageEvent` ──────

/// Origin class of a telemetry observation, ordered by source-of-truth precedence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[default]
    LiveTurn,
    HarnessTranscript,
    ProviderSyncApi,
    LegacyBackfill,
}

impl SourceKind {
    pub const fn default_precedence(self) -> u8 {
        match self {
            Self::LiveTurn => 3,
            Self::HarnessTranscript => 2,
            Self::ProviderSyncApi => 1,
            Self::LegacyBackfill => 0,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LiveTurn => "live_turn",
            Self::HarnessTranscript => "harness_transcript",
            Self::ProviderSyncApi => "provider_sync_api",
            Self::LegacyBackfill => "legacy_backfill",
        }
    }
}

/// Complete provenance metadata for a single [`UsageEvent`] attempt or turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ObservationProvenance {
    pub source_kind: SourceKind,
    pub source_id: String,
    pub precedence: u8,
    pub host: String,
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_job: Option<TokenJob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_seq: Option<u64>,
    pub attempt_seq: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path_or_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_or_offset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_request_id: Option<String>,
}

/// Prompt context-tier classification for long-context pricing attribution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextTier {
    Standard,
    Long,
    #[default]
    Unknown,
}

impl ContextTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Long => "long",
            Self::Unknown => "unknown",
        }
    }
}

/// Normalized target endpoint, quota bucket, and model/tier identity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelTargetRef {
    pub provider: String,
    pub endpoint: String,
    pub bucket_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollup_group: Option<String>,
    pub model: String,
    pub context_tier: ContextTier,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier_cutoff_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
}

/// Optional per-modality token breakdown when reported by multimodal endpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModalityTokens {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<u64>,
}

fn sum_opts<const N: usize>(vals: [Option<u64>; N]) -> Option<u64> {
    let mut any = false;
    let mut acc = 0u64;
    for v in vals.into_iter().flatten() {
        any = true;
        acc = acc.saturating_add(v);
    }
    any.then_some(acc)
}

/// Disjoint token accounting across all providers with zero double-counting and zero null-to-`0`
/// flattening.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TokenUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_uncached: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_5m: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_other: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tool_use: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_visible: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_thought: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modalities: Option<ModalityTokens>,
}

impl TokenUsage {
    pub fn cache_write_total(&self) -> Option<u64> {
        sum_opts([self.cache_write_5m, self.cache_write_1h, self.cache_write_other])
    }

    pub fn uncached_input(&self) -> Option<u64> {
        sum_opts([
            self.input_uncached,
            self.cache_write_5m,
            self.cache_write_1h,
            self.cache_write_other,
            self.input_tool_use,
        ])
    }

    pub fn total_input(&self) -> Option<u64> {
        sum_opts([
            self.input_uncached,
            self.cache_read,
            self.cache_write_5m,
            self.cache_write_1h,
            self.cache_write_other,
            self.input_tool_use,
        ])
    }

    pub fn context_tier_input(&self) -> Option<u64> {
        self.total_input()
    }

    pub fn total_output(&self) -> Option<u64> {
        sum_opts([self.output_visible, self.output_thought])
    }

    pub fn total_tokens(&self) -> Option<u64> {
        sum_opts([self.total_input(), self.total_output()])
    }

    pub fn has_any_tokens(&self) -> bool {
        self.total_tokens().is_some_and(|n| n > 0)
    }

    pub fn from_openai(
        prompt_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        completion_tokens: Option<u64>,
        reasoning_tokens: Option<u64>,
    ) -> Self {
        Self {
            input_uncached: prompt_tokens.map(|p| p.saturating_sub(cached_tokens.unwrap_or(0))),
            cache_read: cached_tokens,
            output_visible: completion_tokens
                .map(|c| c.saturating_sub(reasoning_tokens.unwrap_or(0))),
            output_thought: reasoning_tokens,
            ..Self::default()
        }
    }

    pub fn from_anthropic(
        input_tokens: Option<u64>,
        cache_read_input_tokens: Option<u64>,
        cache_creation_5m: Option<u64>,
        cache_creation_1h: Option<u64>,
        cache_creation_total: Option<u64>,
        output_tokens: Option<u64>,
    ) -> Self {
        let known = cache_creation_5m.unwrap_or(0).saturating_add(cache_creation_1h.unwrap_or(0));
        let cache_write_other = match cache_creation_total {
            Some(total) if total > known => Some(total.saturating_sub(known)),
            Some(_) if cache_creation_5m.is_none() && cache_creation_1h.is_none() => Some(0),
            _ => None,
        };
        Self {
            input_uncached: input_tokens,
            cache_read: cache_read_input_tokens,
            cache_write_5m: cache_creation_5m,
            cache_write_1h: cache_creation_1h,
            cache_write_other,
            output_visible: output_tokens,
            ..Self::default()
        }
    }

    pub fn from_gemini(
        prompt_token_count: Option<u64>,
        cached_content_token_count: Option<u64>,
        tool_use_prompt_token_count: Option<u64>,
        candidates_token_count: Option<u64>,
        thoughts_token_count: Option<u64>,
    ) -> Self {
        Self {
            input_uncached: prompt_token_count
                .map(|p| p.saturating_sub(cached_content_token_count.unwrap_or(0))),
            cache_read: cached_content_token_count,
            input_tool_use: tool_use_prompt_token_count,
            output_visible: candidates_token_count,
            output_thought: thoughts_token_count,
            ..Self::default()
        }
    }
}

/// Provider-native weighted unit accounting (e.g. quota credits or compute units).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct WeightedUnits {
    pub unit: String,
    pub value: f64,
}

/// Monetary and weighted-unit cost attribution on a [`UsageEvent`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CostAccounting {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billed_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weighted_units: Option<WeightedUnits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_source: Option<CostSource>,
}

/// Per-attempt outcome, retry, throttle, and latency signals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CallOutcome {
    pub http_attempts: u64,
    pub completed_turns: u64,
    pub errors_429: u64,
    pub errors_other: u64,
    pub requests_429_tracked: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub throttle_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    pub attempt_idx: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_retry: bool,
}

/// Canonical model usage & outcome event emitted by live turns, transcript scanners, provider
/// usage sync APIs, and legacy backfill.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UsageEvent {
    pub event_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    pub ts_ms: i64,
    pub provenance: ObservationProvenance,
    pub target: ModelTargetRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostAccounting>,
    pub outcome: CallOutcome,
}

impl UsageEvent {
    pub fn effective_token_job(&self) -> TokenJob {
        self.provenance.token_job.unwrap_or_else(|| {
            TokenJob::infer_from_role_or_agent(
                self.provenance.role.as_deref(),
                Some(&self.provenance.agent_id),
            )
        })
    }

    pub fn dedup_eligible(&self) -> bool {
        self.outcome.completed_turns > 0
            && self.outcome.errors_429 == 0
            && self.outcome.errors_other == 0
            && self.tokens.as_ref().is_some_and(TokenUsage::has_any_tokens)
    }

    /// Validates and canonicalizes fields, filling an omitted `event_id` with `derive_id(&self)`,
    /// and strips `dedup_key` on zero-token or error/`429` attempts.
    pub fn normalized_with_id(
        mut self,
        derive_id: impl FnOnce(&Self) -> String,
    ) -> Result<Self, String> {
        if self.ts_ms < 0 {
            return Err("usage_event ts_ms must be non-negative".into());
        }
        self.provenance.source_id = self.provenance.source_id.trim().to_string();
        if self.provenance.source_id.is_empty() {
            self.provenance.source_id = self.provenance.source_kind.as_str().into();
        }
        if self.provenance.precedence == 0
            && self.provenance.source_kind != SourceKind::LegacyBackfill
        {
            self.provenance.precedence = self.provenance.source_kind.default_precedence();
        }
        self.provenance.host = self.provenance.host.trim().to_string();
        self.provenance.agent_id = self.provenance.agent_id.trim().to_string();
        self.provenance.harness = trim_non_empty(self.provenance.harness);
        self.provenance.role = trim_non_empty(self.provenance.role);
        self.provenance.session_id = trim_non_empty(self.provenance.session_id);
        self.provenance.task_id = trim_non_empty(self.provenance.task_id);
        self.provenance.file_path_or_id = trim_non_empty(self.provenance.file_path_or_id);
        self.provenance.provider_request_id = trim_non_empty(self.provenance.provider_request_id);

        self.target.provider = self.target.provider.trim().to_string();
        self.target.endpoint = self.target.endpoint.trim().to_string();
        self.target.bucket_key = self.target.bucket_key.trim().to_string();
        self.target.rollup_group = trim_non_empty(self.target.rollup_group);
        self.target.model = self.target.model.trim().to_string();
        self.target.service_tier = trim_non_empty(self.target.service_tier);
        self.outcome.throttle_reason = trim_non_empty(self.outcome.throttle_reason);

        if self.outcome.http_attempts == 0 {
            self.outcome.http_attempts = self
                .outcome
                .completed_turns
                .saturating_add(self.outcome.errors_429)
                .saturating_add(self.outcome.errors_other)
                .max(1);
        }

        if let Some(ref mut cost) = self.cost {
            cost.billed_usd = finite_nonneg(cost.billed_usd);
            cost.shadow_usd = finite_nonneg(cost.shadow_usd);
            cost.weighted_units = cost.weighted_units.take().and_then(|mut wu| {
                wu.unit = wu.unit.trim().to_string();
                (!wu.unit.is_empty() && wu.value.is_finite() && wu.value >= 0.0).then_some(wu)
            });
            if cost.billed_usd.is_none()
                && cost.shadow_usd.is_none()
                && cost.weighted_units.is_none()
                && cost.cost_source.is_none()
            {
                self.cost = None;
            }
        }

        self.event_id = self.event_id.trim().to_string();
        if self.event_id.is_empty() {
            self.event_id = derive_id(&self);
        }
        self.dedup_key = if self.dedup_eligible() { trim_non_empty(self.dedup_key) } else { None };
        Ok(self)
    }
}

// ── Incremental usage-source file watermark contract ────────────────────────────────────────────

/// Per-source incremental watermark wire schema shared by transcript/log adapters and telemetry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UsageSourceCursor {
    pub key: String,
    pub source_id: String,
    pub path: String,
    pub mtime_ms: i64,
    pub size_bytes: i64,
    pub byte_offset: i64,
    pub processed_count: i64,
    pub min_ts_ms: i64,
    pub max_ts_ms: i64,
    pub updated_at_ms: i64,
    pub inode: i64,
}
