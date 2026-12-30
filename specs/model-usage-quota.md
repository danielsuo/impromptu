---
title: Capability-Based Model Usage, Quota Regimes & Rollup Architecture
status: active
summary: Canonical capability-based usage events, compositional quota constraints, and materialized rollups.
updated: 2026-12-30
---

# Capability-Based Model Usage, Quota Regimes & Rollup Architecture

Living specification for Impromptu's OSS-first model usage, quota-constraint,
and materialized rollup pipeline across `packages/telemetry`, `packages/models`,
`packages/turn`, external provider plugins, and `clients/web/`.

## 1. Architecture Goals & Boundary Invariants

1. **Zero lossy null-to-zero coercion:** Missing or unmeasured telemetry
   (e.g., transcripts that omit retried 429s, dynamic shared pools without a
   static unit ceiling, or unrecorded timings) is represented explicitly via
   `CapabilityValue<T>` (`Reported | Derived | Unavailable`) rather than `0` or
   `false`.
2. **Strictly disjoint additive token leaves:** Provider wire and transcript
   adapters normalize token counts into non-overlapping leaves at ingest so
   `total_input()`, `uncached_input()`, `total_output()`, and `total_tokens()`
   never double-count reasoning tokens or drop cache-write / tool-use tokens.
3. **Structural source partitioning & deterministic identity:** Every HTTP
   attempt carries a deterministic `event_id` PK (`sha256` over source locator
   or attempt tuple), while logical cross-source deduplication uses a separate
   optional `dedup_key` set only on completed turns with a unique correlation ID
   (never on zero-token/429 retries or ID-less same-ms calls).
4. **Compositional quota governance:** A single `QuotaProfile` holds
   `constraints: Vec<QuotaConstraint>` rather than one mutually exclusive
   regime enum, and a `ModelCatalogEntry` binds to
   `effective_bucket_keys: Vec<String>` so multi-window and multi-axis limits
   co-exist cleanly.
5. **Bounded-latency materialized rollups & split APIs:** All usage, rollup,
   cursor, and quota tables live in sibling `telemetry.db` (and matching
   distributed store tables), keeping `store.db` small and backing sub-50ms
   split HTTP endpoints.
6. **Strict OSS boundary:** OSS crates (`packages/telemetry`, `packages/models`,
   `packages/turn`, `clients/web/`) remain free of internal-only provider names or
   transport policy; external/internal provider plugins feed standard OSS
   contracts through `telemetry.ingest_usage` and `telemetry.ingest_quota`.

## 2. Provider Capability & Quota Matrix

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Category | Quota / Capacity Regime(s) | Rate / Budget Units & Signals | Raw Wire -> Disjoint Partition | Context-Length Tiering & Special Semantics |
|---|---|---|---|---|
| **OpenAI API** (Responses, Chat, Realtime, Batch) | `RateLimit` (RPM/TPM/RPD; Batch queue cap) + optional `CreditBalance` | `x-ratelimit-{limit,remaining,reset}-{requests,tokens}`, `x-request-id`, Org Usage/Costs | `input_uncached = prompt_tokens.saturating_sub(cached_tokens)`; `output_visible = completion_tokens.saturating_sub(reasoning_tokens)` | Long-context tiers on flagship models (model-specific cutoff, e.g. `>272k`); `service_tier` (`auto`, `default`, `flex`, `priority`). |
| **Codex CLI** (OAuth subscription vs API key) | `RollingBudget` (5h + 7d) + `CreditBalance` (OAuth) or `RateLimit` (API key) | JSONL `turn.completed.usage` / `token_count` + `rate_limits` (`primary`, `secondary`, `credits`) | `input_uncached = input_tokens.saturating_sub(cached_input_tokens)`; `output_visible = output_tokens.saturating_sub(reasoning_output_tokens)` | Context spikes near compaction; transcript omits retried 429s (`requests_429_tracked = 0`). |
| **Anthropic API** (Messages, Batches, Prompt Caching) | `RateLimit` (RPM + ITPM excluding `cache_read` + OTPM) + spend cap / `RollingBudget` | `anthropic-ratelimit-{requests,tokens,input-tokens,output-tokens}-{limit,remaining,reset}`, `request-id`, `retry-after` | `input_uncached = input_tokens`; `cache_read = cache_read_input_tokens`; `cache_write_5m` (`1.25x`), `cache_write_1h` (`2.0x`), `cache_write_other = cache_creation_input_tokens.saturating_sub(w5m + w1h)`; `output_visible = output_tokens` (or minus `thinking_tokens` if reported) | Strict `>200k` total input tier (`2x` input / `1.5x` output), triggered by `context_tier_input() > 200_000` (including cached tokens). |
| **Claude Code** (subscription vs API/cloud) | `RollingBudget` (5h + 7d all + 7d family) + `CreditBalance` (extra usage) | `~/.claude/projects/**/*.jsonl` (`assistant.message.usage` + `requestId`); OAuth usage API | Same disjoint partition as Anthropic API (`cache_write_5m`, `cache_write_1h`, `cache_write_other`, `output_visible`, optional `output_thought`) | Subscription returns `%` utilization + `resets_at` (`limit_units = Unavailable`); transcript omits retried 429s (`requests_429_tracked = 0`). |
| **Gemini Developer API** | `RateLimit` (RPM + TPM + RPD; Batch & Live separate) | `usageMetadata` (`promptTokenCount`, `cachedContentTokenCount`, `toolUsePromptTokenCount`, `candidatesTokenCount`, `thoughtsTokenCount`) | `input_uncached = promptTokenCount.saturating_sub(cachedContentTokenCount)`; `input_tool_use = toolUsePromptTokenCount`; `output_visible = candidatesTokenCount`; `output_thought = thoughtsTokenCount` | `<=200k` vs `>200k` tier (`context_tier_input()` includes `input_tool_use`). Per-modality token breakdown supported. |
| **Managed Cloud AI** (e.g. Vertex / Bedrock) | `Unmetered(DynamicSharedQuota)` OR `RateLimit` OR `ProvisionedCapacity` (PTU/GSU/MU) | Response `usageMetadata` / headers, burndown multipliers (e.g. `5x` output), regional vs `global` endpoint | Same disjoint Gemini/Anthropic/OpenAI rules; burndown represented via `CostAccounting.weighted_units` | Dynamic shared quota has no static ceiling (`limit_units = Unavailable`; pressure signaled via 429s & latency). |
| **Aggregators & Open-Weight APIs** (OpenRouter, Fireworks, DeepSeek, etc.) | `CreditBalance` (prepaid / spend cap) + `RateLimit` | Key/generation endpoints, `x-ratelimit-*`, inline `usage.cost` | OpenAI-compatible adapters subtract `reasoning_tokens` from `completion_tokens`; cache-hit/miss split mapped to `cache_read` / `input_uncached` | Per-call `total_input()` drives context-pricing tiers and provider routing. |
| **Local Engines** (vLLM, SGLang, Ollama, llama.cpp) | `LocalCapacity` + `Unmetered(LocalHardware)` | `/metrics` (`vllm:*`, `sglang:*`), `/api/ps`, `/slots` | Prompt + generation tokens; KV-cache %, prefix cache hit %, queue depth, TTFT, ITL, `decode_tok_per_s`, VRAM residency | Context length (`n_ctx`) governs KV-cache pressure and concurrency ceiling; zero dollar cost. |
| **Quota-Weighted / Shared-Pool Plugins** | `RollingBudget` + `RateLimit` + `SharedPoolGuardrail` OR `Unmetered(InternalUnlimited)` | Plugin-supplied `QuotaProfile` & `QuotaSnapshot` (headers, metrics, RPCs) | Plugin normalizes into `TokenUsage` + `CostAccounting.weighted_units` (`Shadow` vs `Billed`) + `ContextTier` slices (`-sc`/`-lc` etc.) | Long-context slices often share smaller physical pools; `account_mine` (lagged upstream) kept distinct from `local_mine`. |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

## 3. Capability Provenance (`CapabilityValue<T>`)

Missing telemetry never collapses to `0` or `false`. Use compact typed enums
instead of ad-hoc strings:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivationKind {
    UncachedFromTotalMinusCacheRead,
    AccountFallbackToLocalMine,
    QuotaSlopeWithinResetEpoch,
    CacheWriteRemainder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    ProviderDoesNotReport,
    TranscriptOmits429Retries,
    DynamicSharedQuotaNoStaticCap,
    TimingNotRecorded,
    StaleOrUnreachable,
    NoSamplesInEpoch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum CapabilityValue<T> {
    Reported { value: T, as_of_ms: i64 },
    Derived { value: T, formula: DerivationKind, as_of_ms: i64 },
    Unavailable { reason: UnavailableReason },
}
```

## 4. Canonical `UsageEvent`, Disjoint Tokens & Source Partitioning

### 4.1 Disjoint Token Partition Invariant

```rust
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_uncached: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write_5m: Option<u64>,
    pub cache_write_1h: Option<u64>,
    pub cache_write_other: Option<u64>,
    pub input_tool_use: Option<u64>,
    pub output_visible: Option<u64>, // excludes reasoning/thinking tokens
    pub output_thought: Option<u64>, // None when unsplit by provider
    pub modalities: Option<ModalityTokens>,
}
```

Canonical additive helpers on `TokenUsage`:

- `cache_write_total() = cache_write_5m + cache_write_1h + cache_write_other`
- `total_input() = input_uncached + cache_read + cache_write_total() +`
  `input_tool_use`
- `context_tier_input() = total_input()` (includes `input_tool_use` for `>200k`
  tiering)
- `uncached_input() = total_input().saturating_sub(cache_read)`
- `total_output() = output_visible + output_thought`
- `total_tokens() = total_input() + total_output()`

Adapter normalization rules:

1. **OpenAI / Codex / OpenAI-compatible:**
   `input_uncached = raw_input.saturating_sub(cached)`,
   `output_visible = raw_output.saturating_sub(reasoning)`.
2. **Anthropic / Claude:** `cache_write_5m = w5m`, `cache_write_1h = w1h`,
   `cache_write_other = cache_creation_total.saturating_sub(w5m + w1h)`;
   `output_visible = raw_output.saturating_sub(thinking)` when thinking is
   reported inside `output_tokens`, or `output_visible = Some(raw_output)` +
   `output_thought = None` otherwise.
3. **Gemini:** `input_uncached = promptTokenCount.saturating_sub(cached)`,
   `input_tool_use = toolUsePromptTokenCount`,
   `output_visible = candidatesTokenCount`,
   `output_thought = thoughtsTokenCount`.

### 4.2 `UsageEvent` and Supporting Structs

- `ObservationProvenance`:
  `{ source_kind: LiveTurn | HarnessTranscript | ProviderSyncApi |`
  `LegacyBackfill, source_id, precedence: u8 (3 > 2 > 1 > 0), host, agent_id,`
  `harness, role, session_id, task_id, turn_seq, attempt_seq }`.
- `ModelTargetRef`:
  `{ provider, endpoint, bucket_key, rollup_group, model,`
  `context_tier: Standard | Long | Unknown, tier_cutoff_tokens: Option<u64>,`
  `service_tier: Option<String> }`.
- `CostAccounting`:
  `{ billed_usd: Option<f64>, shadow_usd: Option<f64>,`
  `weighted_units: Option<WeightedUnits>, cost_source: Option<CostSource> }`.
- `CallOutcome`:
  `{ http_attempts: u64, completed_turns: u64, errors_429: u64,`
  `errors_other: u64, requests_429_tracked: u64, latency_ms: Option<u64>,`
  `ttft_ms: Option<u64>, http_status: Option<u16>,`
  `throttle_reason: Option<String>, retry_after_ms: Option<u64>,`
  `attempt_idx: u32, is_retry: bool }`.

### 4.3 Atomic Identity & Structural Source Partitioning

- **`event_id` (PRIMARY KEY):**
  - `LiveTurn`: `sha256("live|" | host | session_id | turn_seq | attempt_seq)`
  - `HarnessTranscript`:
    `sha256("scan|" | source_id | host | file_path_or_id | line_or_offset)`
  - `ProviderSyncApi`: `sha256("api|" | provider_request_id | attempt_seq)`
  Two same-ms `429` retries differ in `attempt_seq` and never collide.
- **`dedup_key` (optional UNIQUE NULL-filtered index):**
  Set **only** on completed turns with a unique `provider_request_id` or shared
  `turn_call_id` — **never** on zero-token/429 retry attempts or ID-less
  same-ms calls. Higher `precedence`
  (`LiveTurn = 3 > HarnessTranscript = 2 > ProviderSyncApi = 1 >`
  `LegacyBackfill = 0`) atomically replaces lower `precedence` on `dedup_key`
  collision.
- **Per-attempt 429/5xx emission:** `packages/turn` emits structured
  `model.error` metadata (`attempt`, `attempt_idx`, `is_retry`, `http_status`,
  `retry_after_ms`, `throttle_reason`, `error_kind`, `ms`, `model`, `ts_ms`) on
  every failed HTTP attempt (including retried 429/5xx attempts), and
  `packages/telemetry` records a per-attempt `UsageEvent` with `tokens = None`,
  `http_attempts = 1`, `completed_turns = 0`, `requests_429_tracked = 1`.
  Historical JSONL/tapes remain readable via backward-compatible parsing.
- **Lifted `UsageSourceCursor`:** Canonical file watermark ORM table
  (`usage_source_cursors`) lives in OSS `packages/telemetry` so all passive
  scanners share one store-persisted watermark contract.

## 5. Compositional `QuotaProfile` & `QuotaConstraint`s

```rust
pub struct QuotaProfile {
    pub bucket_key: String,
    pub rollup_group: Option<String>,
    pub display_name: String,
    pub pool_kind: QuotaPoolKind,    // Model | Slot | Account | Cluster
    pub sharing_scope: SharingScope, // Isolated | SharedUser | SharedPool | Org
    pub stale_after_ms: i64,
    pub updated_ms: i64,
    pub errors_429_tracked: bool,
    pub constraints: Vec<QuotaConstraint>,
    pub health_signals: Option<PoolHealthSignals>,
}
```

Seven orthogonal `QuotaConstraint` variants:

1. `RollingBudget { id, window_ms, unit, remaining_fraction, remaining_units,`
   `limit_units, reset_at_ms, burn_pct_per_hr, eta_to_exhaust_ms }` — burn slope
   and ETA compute strictly within one `reset_at_ms` cycle (discarding samples
   across resets or positive fraction jumps `delta > +0.05`).
2. `RateLimit { id, window_ms, source, axes }` — RPM/ITPM/OTPM/TPM/RPD/QPS
   (`window_ms` = `1_000 | 60_000 | 86_400_000`) plus optional burndown
   multipliers.
3. `CreditBalance { id, unit, remaining, limit, spend_window_ms, reset_at_ms }`.
4. `SharedPoolGuardrail { id, window_ms, require_overload, endpoint_overloaded,`
   `overload_error_rate, volume_floor_met, would_trigger, completeness,`
   `upstream_lag_ms, axes: Vec<GuardrailAxis> }` — cleanly separates
   `local_mine`, `account_mine`, and `pool_total` on each `GuardrailAxis`
   (`Qps | InputTps | UncachedInputTps | OutputTps | WeightedTps`) and exposes
   `UncachedInputTps` whenever `cache_read` is known.
5. `ProvisionedCapacity { id, unit_name, allocated_units, utilization_pct,`
   `overflow_policy }`.
6. `LocalCapacity { id, running_requests, concurrency_limit, queue_depth,`
   `kv_cache_util_pct, prefix_cache_hit_pct, decode_tok_per_s }`.
7. `Unmetered { id, reason }`.

**Multi-bucket binding & `QuotaSnapshot` PK:**

- Each `ModelCatalogEntry` declares `effective_bucket_keys: Vec<String>`, with
  `headline_pressure = max` proximity across active non-stale constraints.
- `QuotaSnapshot` uses composite PK `(bucket_key, constraint_id, ts_ms)`
  (`pk = "{bucket_key}:{constraint_id}:{ts_ms}"`).

## 6. Materialized Rollups, Histograms & Agent Counts

- **3-tier tables:** `usage_rollup_1m` (7d), `usage_rollup_1h` (90d),
  `usage_rollup_1d` (indefinite), plus raw `usage_events` (14d) with an indexed
  `(task_id, ts_ms)` lookup.
- **Transactional delta & precedence-replace:** Inserts and higher-`precedence`
  `dedup_key` replacements update `(1m, 1h, 1d)` counters and 24-bin log2
  histograms (`latency_hist`, `ttft_hist`, `context_in_hist` keeping `200_000`
  as an exact bin edge) in the same store transaction.
- **Untracked invariants:** `errors_429` reports
  `Unavailable(TranscriptOmits429Retries)` when
  `requests_429_tracked == 0 && errors_429 == 0`; latency/TTFT percentiles
  report `Unavailable(TimingNotRecorded)` when
  `latency_count == 0` / `ttft_count == 0`.
- **Canonical `QuotaWindow`:** `5m | 15m | 1h | 6h | 24h | 7d | 30d | all` (plus
  `peak_hour` = max 60m rolling sum over 24h from `1m` rollups).
- **Agent counts:** `assigned_agents` (distinct agents mapped to `bucket_key`
  via `effective_bucket_keys`), `active_agents` (`online == true`),
  `working_agents` (`active_agents` with `status == working`).

## 7. Plugin-to-Telemetry Seam & Split HTTP Endpoints

- **Telemetry RPC & Rust API seam:** `telemetry.ingest_usage`
  (`Vec<UsageEvent>`) and `telemetry.ingest_quota` (`Vec<QuotaProfile>`,
  `Vec<QuotaSnapshot>`), plus `telemetry.query_usage` / `telemetry.query_quota`.
- **Split HTTP endpoints (replacing monolithic `/api/models`):**
  - `GET /api/models/catalog`: ETag-cached deduplicated model registry
    (`<100 KB`, zero usage blobs).
  - `GET /api/quota/summary`: Active `QuotaProfile`s with
    `Vec<QuotaConstraint>`, `GuardrailAxis` series, agent counts, and switch
    plan (`<15ms`).
  - `GET /api/usage/summary?window=&group_by=`: Totals, `p50/p90/p99/max`
    latency/TTFT/context distributions, `% in long tier`, `billed` vs `shadow`
    USD, `requests_429_tracked`, `errors_other` (`<15ms`).
  - `GET /api/usage/series?window=&bucket=` & `GET /api/usage/events?task_id=`:
    On-demand time-series buckets and indexed task/session drilldowns
    (`<30ms`). Passing `slots_only=1` on `/api/usage/series` skips the
    `usage_events` / rollup scan and returns only shared-slot
    `quota_profiles`, per-slot indexed `quota_snapshots`, and `slot_rollups`
    under a distinct SWR cache key.

## 8. Ordered Migration Plan

1. **M1a — Immediate Count, Partition & Slot Accuracy:** Discover per-agent
   local transcripts, unify agent counting via `effective_bucket_keys`, expose
   `UncachedInputTps` on shared-slot guardrails, and fix wire/harness disjoint
   token partitioning.
2. **M1b — Split Catalog & Quota Endpoints:** Carve ETag-cached
   `/api/models/catalog` + `/api/quota/summary` out of `/api/models`.
3. **M2a — Canonical Types, `telemetry.ingest_*`, 429 Attempt Hooks & Schema
   Alignment:** Land `UsageEvent`, `CapabilityValue<T>`,
   `QuotaProfile`/`QuotaConstraint`/`QuotaSnapshot`, `telemetry.ingest_usage` +
   `telemetry.ingest_quota`, lifted `UsageSourceCursor`, per-attempt 429/5xx
   capture in `packages/turn` + `packages/telemetry`, and additive SQLite +
   distributed store schemas.
4. **M2b — Structural Source Partitioning & Legacy Dedup Deletion:** Route all
   live/scanner writers through `telemetry.ingest_usage`; delete `UsageRecord`,
   `collector_1m`, fuzzy dedup, and `CatalogSampleEntry`/`CatalogUsageEvent`.
5. **M3 — Materialized Rollups + Histograms + Usage API Cutover:** Add
   transactional `usage_rollup_{1m,1h,1d}` +
   `/api/usage/{summary,series,events}` and delete `250k`-row raw scans.
6. **M4 — Compositional `QuotaProfile` Cutover & Full Provider Parity:** Switch
   UI/quota consumers to `QuotaProfile` + `Vec<QuotaConstraint>` and wire
   remaining provider rate-header & local-engine collectors.
