//! Canonical OSS usage & quota event types, capability-preserving wrappers,
//! deterministic per-attempt `event_id` derivation, and compositional quota schemas.
//!
//! Designed against `specs/model-usage-quota.md` so every adapter (`live_turn`,
//! `harness_transcript`, `provider_sync_api`, `legacy_backfill`) emits identical
//! capability-annotated observations with zero Google-internal coupling.

use crate::usage::CostSource;
use impromptu_turn::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

fn is_false(v: &bool) -> bool {
    !*v
}

fn finite_nonneg(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
}

fn trim_non_empty(s: Option<String>) -> Option<String> {
    s.map(|x| x.trim().to_string()).filter(|x| !x.is_empty())
}

pub use impromptu_turn::quota_contract::*;

// ── Observation provenance & target identity ───────────────────────────────────────────────────

/// Origin class of a telemetry observation, ordered by source-of-truth precedence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Highest precedence (`3`): in-process model turn / HTTP attempt telemetry.
    #[default]
    LiveTurn,
    /// Precedence `2`: parsed local harness session transcript / log.
    HarnessTranscript,
    /// Precedence `1`: provider usage/billing sync API report.
    ProviderSyncApi,
    /// Precedence `0`: legacy `usage` / `collector_1m` backfill.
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
    /// Adapter or emitter identifier (e.g. `"live"`, `"harness_x"`, `"provider_usage_api"`).
    pub source_id: String,
    /// Source-of-truth precedence (`3` LiveTurn > `2` HarnessTranscript > `1` ProviderSyncApi > `0` LegacyBackfill).
    pub precedence: u8,
    pub host: String,
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_job: Option<impromptu_turn::TokenJob>,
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

// ── Disjoint token taxonomy & provider normalizers ─────────────────────────────────────────────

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

/// Disjoint token accounting across all providers with zero double-counting and zero null-to-`0`
/// flattening.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TokenUsage {
    /// Non-cached input tokens (excluding `cache_read`, `cache_write_*`, and `input_tool_use`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_uncached: Option<u64>,
    /// Prompt tokens satisfied from provider cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    /// Ephemeral 5-minute cache creation tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_5m: Option<u64>,
    /// Extended 1-hour cache creation tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<u64>,
    /// Cache write remainder when total write exceeds known 5m + 1h buckets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_other: Option<u64>,
    /// Disjoint tool-use / function-call input tokens when reported separately.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tool_use: Option<u64>,
    /// Visible output tokens (`raw_output - reasoning` when provider bundles reasoning).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_visible: Option<u64>,
    /// Reasoning / thinking tokens (disjoint from `output_visible`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_thought: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modalities: Option<ModalityTokens>,
}

impl TokenUsage {
    /// Total cache-creation tokens across 5m, 1h, and remainder buckets (`None` if none reported).
    pub fn cache_write_total(&self) -> Option<u64> {
        sum_opts([self.cache_write_5m, self.cache_write_1h, self.cache_write_other])
    }

    /// Disjoint uncached input (`total_input().saturating_sub(cache_read)`, i.e. `input_uncached +
    /// cache_write_5m + cache_write_1h + cache_write_other + input_tool_use`). Preserves `None` when
    /// no uncached input leaf was reported.
    pub fn uncached_input(&self) -> Option<u64> {
        sum_opts([
            self.input_uncached,
            self.cache_write_5m,
            self.cache_write_1h,
            self.cache_write_other,
            self.input_tool_use,
        ])
    }

    /// Total input tokens across uncached, cache read, cache write, and tool-use input.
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

    /// Prompt size entering long-context tier threshold checks (`total_input`).
    pub fn context_tier_input(&self) -> Option<u64> {
        self.total_input()
    }

    /// Total output tokens across visible and reasoning/thought buckets.
    pub fn total_output(&self) -> Option<u64> {
        sum_opts([self.output_visible, self.output_thought])
    }

    /// Grand total tokens (`total_input + total_output`).
    pub fn total_tokens(&self) -> Option<u64> {
        sum_opts([self.total_input(), self.total_output()])
    }

    /// Returns `true` when at least one non-zero token field is present.
    pub fn has_any_tokens(&self) -> bool {
        self.total_tokens().is_some_and(|n| n > 0)
    }

    /// Normalizes OpenAI-style bundled counts into disjoint [`TokenUsage`] fields:
    /// - `input_uncached = prompt_tokens - cached_tokens`
    /// - `output_visible = completion_tokens - reasoning_tokens`
    pub fn from_openai(
        prompt_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        completion_tokens: Option<u64>,
        reasoning_tokens: Option<u64>,
    ) -> Self {
        let input_uncached = prompt_tokens.map(|p| p.saturating_sub(cached_tokens.unwrap_or(0)));
        let output_visible =
            completion_tokens.map(|c| c.saturating_sub(reasoning_tokens.unwrap_or(0)));
        Self {
            input_uncached,
            cache_read: cached_tokens,
            output_visible,
            output_thought: reasoning_tokens,
            ..Self::default()
        }
    }

    /// Normalizes Anthropic-style disjoint counts (`input_tokens` already excludes cache read/write).
    pub fn from_anthropic(
        input_tokens: Option<u64>,
        cache_read_input_tokens: Option<u64>,
        cache_creation_5m: Option<u64>,
        cache_creation_1h: Option<u64>,
        cache_creation_total: Option<u64>,
        output_tokens: Option<u64>,
    ) -> Self {
        let known_split =
            cache_creation_5m.unwrap_or(0).saturating_add(cache_creation_1h.unwrap_or(0));
        let cache_write_other = match cache_creation_total {
            Some(total) if total > known_split => Some(total.saturating_sub(known_split)),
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

    /// Normalizes Gemini `usageMetadata` counts into disjoint [`TokenUsage`] fields:
    /// - `input_uncached = prompt_token_count - cached_content_token_count`
    /// - `output_visible = candidates_token_count`, `output_thought = thoughts_token_count`
    pub fn from_gemini(
        prompt_token_count: Option<u64>,
        cached_content_token_count: Option<u64>,
        tool_use_prompt_token_count: Option<u64>,
        candidates_token_count: Option<u64>,
        thoughts_token_count: Option<u64>,
    ) -> Self {
        let input_uncached =
            prompt_token_count.map(|p| p.saturating_sub(cached_content_token_count.unwrap_or(0)));
        Self {
            input_uncached,
            cache_read: cached_content_token_count,
            input_tool_use: tool_use_prompt_token_count,
            output_visible: candidates_token_count,
            output_thought: thoughts_token_count,
            ..Self::default()
        }
    }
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

// ── Cost & outcome ─────────────────────────────────────────────────────────────────────────────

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
    /// Deterministic per-attempt ID (`sha256(...)`). Auto-derived from `provenance` if empty.
    pub event_id: String,
    /// Cross-source completed-turn correlation key (unique when present; stripped on zero-token or
    /// `429`/retry attempts so retries are never collapsed into completed turns).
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

fn sha256_hex_parts(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            hasher.update(b"|");
        }
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Deterministic `event_id` for a [`SourceKind::LiveTurn`] attempt:
/// `sha256("live|" + host + "|" + session_id + "|" + turn_seq + "|" + attempt_seq)`.
pub fn live_turn_event_id(host: &str, session_id: &str, turn_seq: u64, attempt_seq: u32) -> String {
    let turn_s = turn_seq.to_string();
    let att_s = attempt_seq.to_string();
    sha256_hex_parts(&["live", host.trim(), session_id.trim(), &turn_s, &att_s])
}

/// Deterministic `event_id` for a [`SourceKind::HarnessTranscript`] line/record:
/// `sha256("scan|" + source_id + "|" + host + "|" + file_path_or_id + "|" + line_or_offset)`.
pub fn harness_transcript_event_id(
    source_id: &str,
    host: &str,
    file_path_or_id: &str,
    line_or_offset: u64,
) -> String {
    let line_s = line_or_offset.to_string();
    sha256_hex_parts(&["scan", source_id.trim(), host.trim(), file_path_or_id.trim(), &line_s])
}

/// Deterministic `event_id` for a [`SourceKind::ProviderSyncApi`] request:
/// `sha256("api|" + provider_request_id + "|" + attempt_seq)`.
pub fn provider_sync_event_id(provider_request_id: &str, attempt_seq: u32) -> String {
    let att_s = attempt_seq.to_string();
    sha256_hex_parts(&["api", provider_request_id.trim(), &att_s])
}

impl UsageEvent {
    /// Effective semantic token-purpose job classification, falling back deterministically from
    /// explicit `provenance.token_job` to role/agent inference when absent on legacy rows.
    pub fn effective_token_job(&self) -> impromptu_turn::TokenJob {
        self.provenance.token_job.unwrap_or_else(|| {
            impromptu_turn::TokenJob::infer_from_role_or_agent(
                self.provenance.role.as_deref(),
                Some(&self.provenance.agent_id),
            )
        })
    }

    /// Returns `true` when this observation represents a completed token-bearing turn eligible for
    /// cross-source `dedup_key` correlation. Zero-token attempts and error/`429` attempts NEVER
    /// receive a `dedup_key`; a completed token-bearing turn that succeeded on a retry (`is_retry`)
    /// DOES retain its `dedup_key` so passive transcript/API scans deduplicate against it cleanly.
    pub fn dedup_eligible(&self) -> bool {
        self.outcome.completed_turns > 0
            && self.outcome.errors_429 == 0
            && self.outcome.errors_other == 0
            && self.tokens.as_ref().is_some_and(TokenUsage::has_any_tokens)
    }

    /// Validates and canonicalizes fields, auto-derives `event_id` if omitted, and strips
    /// `dedup_key` on retry/zero-token/`429` attempts.
    pub fn normalized(mut self) -> Result<Self, String> {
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
            self.event_id = match self.provenance.source_kind {
                SourceKind::LiveTurn => {
                    let sid = self.provenance.session_id.as_deref().unwrap_or("");
                    if !sid.is_empty() {
                        match self.provenance.step_seq {
                            Some(step) => {
                                let turn_s = self.provenance.turn_seq.unwrap_or(0).to_string();
                                let step_s = step.to_string();
                                let att_s = self.provenance.attempt_seq.to_string();
                                sha256_hex_parts(&[
                                    "live",
                                    &self.provenance.host,
                                    sid,
                                    &turn_s,
                                    &step_s,
                                    &att_s,
                                ])
                            }
                            None => live_turn_event_id(
                                &self.provenance.host,
                                sid,
                                self.provenance.turn_seq.unwrap_or(0),
                                self.provenance.attempt_seq,
                            ),
                        }
                    } else {
                        let ts_s = self.ts_ms.to_string();
                        let att_s = self.provenance.attempt_seq.to_string();
                        sha256_hex_parts(&[
                            "live",
                            &self.provenance.host,
                            &self.provenance.agent_id,
                            &self.target.bucket_key,
                            &ts_s,
                            &att_s,
                        ])
                    }
                }
                SourceKind::HarnessTranscript => harness_transcript_event_id(
                    &self.provenance.source_id,
                    &self.provenance.host,
                    self.provenance.file_path_or_id.as_deref().unwrap_or(""),
                    self.provenance.line_or_offset.unwrap_or(0),
                ),
                SourceKind::ProviderSyncApi => {
                    if let Some(req_id) = self.provenance.provider_request_id.as_deref() {
                        provider_sync_event_id(req_id, self.provenance.attempt_seq)
                    } else {
                        let ts_s = self.ts_ms.to_string();
                        let att_s = self.provenance.attempt_seq.to_string();
                        sha256_hex_parts(&[
                            "api",
                            &self.provenance.source_id,
                            &self.target.bucket_key,
                            &ts_s,
                            &att_s,
                        ])
                    }
                }
                SourceKind::LegacyBackfill => {
                    let ts_s = self.ts_ms.to_string();
                    let att_s = self.provenance.attempt_seq.to_string();
                    sha256_hex_parts(&[
                        "legacy",
                        &self.provenance.source_id,
                        &self.provenance.agent_id,
                        &self.target.bucket_key,
                        &ts_s,
                        &att_s,
                    ])
                }
            };
        }

        self.dedup_key = if self.dedup_eligible() { trim_non_empty(self.dedup_key) } else { None };

        Ok(self)
    }
}

