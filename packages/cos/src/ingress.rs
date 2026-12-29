//! Deterministic five-stage zero-LLM ingress pipeline for `packages/cos`:
//!
//! 1. Scope, binding, and causation match
//! 2. Flat deterministic pre-filter ([`CosPreFilter`])
//! 3. Bounded idempotent dedupe (`cos_dedupe`, TTL + LRU, one-time buffered
//!    `digest -> urgent` escalation)
//! 4. Windowed coalescing (`cos_coalesce`, bounded items/bytes, monotonic
//!    `IfcLabel::try_join` and minimum `CommitProvenance`)
//! 5. Two-tier `AttentionCap` (durable agent-wake window in `cos_watermarks`
//!    plus human-flag budget and `cos_reactions` dismissal suppression)

use crate::event::{
    derive_client_op_id, derive_coalesce_pk, derive_dedupe_hash, derive_reaction_pk,
    derive_watermark_pk, lookup_json_path, validate_key, CosTriggerEnvelope, TriggerTier,
};
use crate::tables::{
    ensure_cos_tables, map_commit_err, plan_lru_evictions, req_i64, req_text, silent_delete_op,
    table_get, table_query, table_version_pre, CoalesceBucket, CoalescedItem, CosWatermark,
    DedupeRow, ReactionRow,
};
use crate::{
    CosError, CosErrorCode, DEFAULT_ATTENTION_WINDOW_MS, DEFAULT_CAS_RETRIES,
    DEFAULT_COALESCE_WINDOW_MS, DEFAULT_DEDUPE_TTL_MS, DEFAULT_MAX_COALESCE_BUCKETS,
    DEFAULT_MAX_COALESCE_BYTES, DEFAULT_MAX_COALESCE_ITEMS, DEFAULT_MAX_DEDUPE_ROWS,
    DEFAULT_MAX_EVENT_HOPS, DEFAULT_MAX_FLAGS_PER_RUN, DEFAULT_MAX_OPEN_FLAGS_PER_SCOPE,
    DEFAULT_MAX_REACTION_ROWS, DEFAULT_MAX_WAKES_PER_WINDOW, DEFAULT_MAX_WATERMARK_ROWS,
    EVENT_TRACE_COALESCED, EVENT_TRIGGER_FIRED, MAX_COALESCE_BYTES_CAP, MAX_COALESCE_ITEMS_CAP,
    MAX_COALESCE_WINDOW_MS, MAX_DEDUPE_ROWS_CAP, MAX_EVENT_HOPS_CAP, MIN_DEDUPE_OVERLAP_MS,
    MIN_MAX_COALESCE_BYTES, TABLE_COS_COALESCE, TABLE_COS_DEDUPE, TABLE_COS_REACTIONS,
    TABLE_COS_WATERMARKS, TRACE_TARGET_PREFIX,
};
use impromptu_core::pkg::TrustRing;
use impromptu_core::state::{
    CommitError, CommitMeta, CommitOp, CommitProvenance, Filter, OrderBy, Precondition,
    StoreBackend, TableQuery, OP_DEDUPE_PRUNE_BATCH,
};
use impromptu_core::types::{IfcLabel, TrustClass};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Flat, regex-free, script-free deterministic pre-filter evaluated before
/// dedupe, buffering, or waking.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CosPreFilter {
    /// When `Some(true)`, requires non-empty trimmed text or a non-empty JSON
    /// object payload. Defaults to `false` so shell-free empty `cron.tick`
    /// events pass unless explicitly rejected.
    pub non_empty: Option<bool>,
    pub equals: Option<String>,
    /// Any-of substring match against `text`.
    pub contains: Vec<String>,
    /// All-of substring match against `text`.
    pub all_contains: Vec<String>,
    /// None-of substring match against `text`.
    pub not_contains: Vec<String>,
    /// Exact equality predicates keyed by `/json/pointer` or dotted path.
    pub json_fields: BTreeMap<String, Value>,
    /// Tags that must all be present (case-insensitive).
    pub required_tags: Vec<String>,
    /// Tags of which none may be present (case-insensitive).
    pub excluded_tags: Vec<String>,
}

/// Evaluates [`CosPreFilter`] deterministically with zero regex or scripting.
pub fn evaluate_pre_filter(
    filter: Option<&CosPreFilter>,
    text: &str,
    payload: &Value,
    tags: &[String],
) -> bool {
    let Some(f) = filter else {
        return true;
    };
    let trimmed = text.trim();
    if f.non_empty == Some(true) {
        let payload_non_empty = payload.as_object().is_some_and(|m| !m.is_empty());
        if trimmed.is_empty() && !payload_non_empty {
            return false;
        }
    }
    if let Some(eq) = f.equals.as_deref() {
        if trimmed != eq.trim() {
            return false;
        }
    }
    if !f.contains.is_empty() && !f.contains.iter().any(|n| text.contains(n.as_str())) {
        return false;
    }
    if !f.all_contains.is_empty() && !f.all_contains.iter().all(|n| text.contains(n.as_str())) {
        return false;
    }
    if f.not_contains
        .iter()
        .any(|n| !n.is_empty() && text.contains(n.as_str()))
    {
        return false;
    }
    for (path, expected) in &f.json_fields {
        if lookup_json_path(payload, path) != Some(expected) {
            return false;
        }
    }
    if !f.required_tags.is_empty() || !f.excluded_tags.is_empty() {
        let norm: BTreeSet<String> = tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        for req in &f.required_tags {
            if !norm.contains(&req.trim().to_ascii_lowercase()) {
                return false;
            }
        }
        for exc in &f.excluded_tags {
            let clean = exc.trim().to_ascii_lowercase();
            if !clean.is_empty() && norm.contains(&clean) {
                return false;
            }
        }
    }
    true
}

/// Configuration for the two-tier `AttentionCap` gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionCapConfig {
    pub enabled: bool,
    pub window_ms: i64,
    pub max_wakes_per_window: u32,
    pub max_flags_per_run: u32,
    pub max_open_flags_per_scope: u32,
}

impl Default for AttentionCapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            window_ms: DEFAULT_ATTENTION_WINDOW_MS,
            max_wakes_per_window: DEFAULT_MAX_WAKES_PER_WINDOW,
            max_flags_per_run: DEFAULT_MAX_FLAGS_PER_RUN,
            max_open_flags_per_scope: DEFAULT_MAX_OPEN_FLAGS_PER_SCOPE,
        }
    }
}

impl AttentionCapConfig {
    pub fn validate(&self) -> Result<(), CosError> {
        if self.window_ms <= 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "attention_cap.window_ms",
                format!("window_ms must be > 0 (got {})", self.window_ms),
            ));
        }
        if self.max_wakes_per_window == 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "attention_cap.max_wakes_per_window",
                "max_wakes_per_window must be >= 1",
            ));
        }
        if self.max_flags_per_run == 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "attention_cap.max_flags_per_run",
                "max_flags_per_run must be >= 1",
            ));
        }
        if self.max_open_flags_per_scope == 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "attention_cap.max_open_flags_per_scope",
                "max_open_flags_per_scope must be >= 1",
            ));
        }
        Ok(())
    }
}

/// Bounded table-cap and timing configuration for [`CosIngress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CosIngressConfig {
    pub dedupe_ttl_ms: i64,
    pub max_dedupe_rows: usize,
    pub max_coalesce_buckets: usize,
    pub max_watermark_rows: usize,
    pub max_reaction_rows: usize,
    pub max_cas_retries: usize,
    pub attention_cap: AttentionCapConfig,
}

impl Default for CosIngressConfig {
    fn default() -> Self {
        Self {
            dedupe_ttl_ms: DEFAULT_DEDUPE_TTL_MS,
            max_dedupe_rows: DEFAULT_MAX_DEDUPE_ROWS,
            max_coalesce_buckets: DEFAULT_MAX_COALESCE_BUCKETS,
            max_watermark_rows: DEFAULT_MAX_WATERMARK_ROWS,
            max_reaction_rows: DEFAULT_MAX_REACTION_ROWS,
            max_cas_retries: DEFAULT_CAS_RETRIES,
            attention_cap: AttentionCapConfig::default(),
        }
    }
}

impl CosIngressConfig {
    pub fn validate(&self) -> Result<(), CosError> {
        if self.dedupe_ttl_ms <= 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "dedupe_ttl_ms",
                format!("dedupe_ttl_ms must be > 0 (got {})", self.dedupe_ttl_ms),
            ));
        }
        if !(1..=MAX_DEDUPE_ROWS_CAP).contains(&self.max_dedupe_rows) {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "max_dedupe_rows",
                format!(
                    "max_dedupe_rows must be in 1..={MAX_DEDUPE_ROWS_CAP} (got {})",
                    self.max_dedupe_rows
                ),
            ));
        }
        for (name, val) in [
            ("max_coalesce_buckets", self.max_coalesce_buckets),
            ("max_watermark_rows", self.max_watermark_rows),
            ("max_reaction_rows", self.max_reaction_rows),
            ("max_cas_retries", self.max_cas_retries),
        ] {
            if val == 0 {
                return Err(CosError::at(
                    CosErrorCode::OutOfBounds,
                    name,
                    format!("{name} must be >= 1"),
                ));
            }
        }
        self.attention_cap.validate()
    }
}

/// Resolved binding/route context for a single [`CosIngress::ingest`] call.
#[derive(Debug, Clone)]
pub struct IngressRoute<'a> {
    pub loop_id: &'a str,
    pub provider_pkg: &'a str,
    pub provider_ring: TrustRing,
    pub binding_scope_id: &'a str,
    pub binding_enabled: bool,
    pub scope_paused: bool,
    pub active_run_id: Option<&'a str>,
    pub max_event_hops: u8,
    pub coalesce_window_ms: u64,
    pub max_coalesce_items: u32,
    pub max_coalesce_bytes: usize,
    pub min_cooldown_ms: u64,
    pub filter: Option<&'a CosPreFilter>,
    pub text: &'a str,
    pub tags: &'a [String],
    /// Server-declared critical safety/outage flag. Ignored unless
    /// `provider_ring == Ring1a`, `tier == Urgent`, provenance is not
    /// `UntrustedData`, and `ifc_label.trust_class` is not tainted.
    pub safety: bool,
    /// When `true`, emits `cos.trigger.fired` on wake and `cos.trace.coalesced`
    /// (targeting `trace:cos:...`) when deferred by `AttentionCap`.
    pub emit_events: bool,
}

impl<'a> IngressRoute<'a> {
    pub fn new(loop_id: &'a str, provider_pkg: &'a str, binding_scope_id: &'a str) -> Self {
        Self {
            loop_id,
            provider_pkg,
            provider_ring: TrustRing::Ring2,
            binding_scope_id,
            binding_enabled: true,
            scope_paused: false,
            active_run_id: None,
            max_event_hops: DEFAULT_MAX_EVENT_HOPS,
            coalesce_window_ms: DEFAULT_COALESCE_WINDOW_MS,
            max_coalesce_items: DEFAULT_MAX_COALESCE_ITEMS,
            max_coalesce_bytes: DEFAULT_MAX_COALESCE_BYTES,
            min_cooldown_ms: 0,
            filter: None,
            text: "",
            tags: &[],
            safety: false,
            emit_events: false,
        }
    }
}

/// Deterministic reason an event was dropped before buffering or waking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    ScopeMismatch,
    BindingDisabled,
    SelfLoop,
    MaxHopsExceeded,
    CausalCycle,
    FilteredOut,
    Duplicate,
}

/// Reason an accepted event was held in `cos_coalesce` instead of waking now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BufferReason {
    Coalescing,
    ScopePaused,
    AttentionCapped,
}

/// Single wake batch produced when an ingress event or `cos_coalesce` bucket
/// passes all five zero-LLM gates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoalescedWake {
    pub bucket_pk: String,
    pub scope_id: String,
    pub loop_id: String,
    pub provider_pkg: String,
    pub subject_key: Option<String>,
    pub tier: TriggerTier,
    pub provenance: CommitProvenance,
    pub ifc_label: IfcLabel,
    /// Deterministic 52-byte `client_op_id` for the downstream transition commit.
    pub client_op_id: String,
    pub max_store_seq: u64,
    pub dropped_count: u64,
    pub bytes_used: usize,
    pub escalated: bool,
    pub items: Vec<CoalescedItem>,
}

impl CoalescedWake {
    /// Total distinct events represented by this wake (retained + overflowed).
    pub fn total_count(&self) -> u64 {
        (self.items.len() as u64).saturating_add(self.dropped_count)
    }

    /// Builds [`CommitMeta`] preserving `client_op_id` and minimum `provenance`
    /// for the downstream loop-transition commit.
    pub fn to_commit_meta(&self) -> CommitMeta {
        CommitMeta {
            client_op_id: Some(self.client_op_id.clone()),
            provenance: Some(self.provenance),
            ..CommitMeta::default()
        }
    }
}

/// Outcome of running one [`CosTriggerEnvelope`] through [`CosIngress::ingest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum IngressOutcome {
    Dropped {
        reason: DropReason,
    },
    Silent {
        client_op_id: String,
        watermark_seq: u64,
    },
    Buffered {
        reason: BufferReason,
        bucket_pk: String,
        client_op_id: String,
        flush_at_ms: i64,
        item_count: usize,
        dropped_count: u64,
        escalated: bool,
        watermark_seq: u64,
    },
    Wake(Box<CoalescedWake>),
}

/// Options for [`CosIngress::flush_due`].
#[derive(Debug, Clone)]
pub struct FlushOpts<'a> {
    pub limit: usize,
    pub min_cooldown_ms: u64,
    pub paused_scopes: &'a BTreeSet<String>,
    pub disabled_providers: &'a BTreeSet<String>,
    pub emit_events: bool,
}

/// Bucket deferred during [`CosIngress::flush_due`] by `AttentionCap` or cooldown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredBucket {
    pub bucket_pk: String,
    pub scope_id: String,
    pub loop_id: String,
    pub next_flush_at_ms: i64,
}

/// Result of [`CosIngress::flush_due`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlushReport {
    pub wakes: Vec<CoalescedWake>,
    pub deferred: Vec<DeferredBucket>,
    pub skipped_paused: usize,
}

/// Input to the human-attention tier of `AttentionCap`.
#[derive(Debug, Clone)]
pub struct FlagRequest<'a> {
    pub scope_id: &'a str,
    pub category: &'a str,
    pub fingerprint: &'a str,
    pub severity: i64,
    pub revision: i64,
    pub tier: TriggerTier,
    pub safety: bool,
    pub provider_ring: TrustRing,
    pub provenance: CommitProvenance,
    pub trust_class: TrustClass,
    pub flags_emitted_in_run: u32,
    pub open_flags_in_scope: u32,
}

/// Decision returned by [`CosIngress::evaluate_human_flag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum FlagDecision {
    Allow { tier: TriggerTier },
    Quieted { offer_mute: bool },
    SuppressedDismissed,
    CappedRunLimit,
    CappedScopeLimit,
}

/// Returns `true` only for verified, non-tainted `Ring1a` urgent safety alerts.
/// `UntrustedData` and `TrustClass::UntrustedExternal` can never satisfy this.
fn is_trusted_safety_alert(
    tier: TriggerTier,
    safety: bool,
    provider_ring: TrustRing,
    provenance: CommitProvenance,
    trust_class: TrustClass,
) -> bool {
    tier == TriggerTier::Urgent
        && safety
        && provider_ring == TrustRing::Ring1a
        && provenance != CommitProvenance::UntrustedData
        && !trust_class.is_tainted()
}

fn next_allowed_wake_ms(
    wm: &CosWatermark,
    cfg: &AttentionCapConfig,
    min_cooldown_ms: u64,
    now_ms: i64,
    bypass_window: bool,
) -> Option<i64> {
    let mut blocked_until: Option<i64> = None;
    if wm.last_wake_ms >= 0 && min_cooldown_ms > 0 {
        let cd = i64::try_from(min_cooldown_ms).unwrap_or(i64::MAX);
        let until = wm.last_wake_ms.saturating_add(cd);
        if now_ms < until {
            blocked_until = Some(until);
        }
    }
    if cfg.enabled && !bypass_window && wm.window_start_ms >= 0 {
        let win_end = wm.window_start_ms.saturating_add(cfg.window_ms);
        if now_ms < win_end && wm.window_wake_count >= cfg.max_wakes_per_window {
            blocked_until = Some(blocked_until.map_or(win_end, |cur| cur.max(win_end)));
        }
    }
    blocked_until
}

fn record_wake_on_watermark(wm: &mut CosWatermark, cfg: &AttentionCapConfig, now_ms: i64) {
    if wm.window_start_ms < 0 || now_ms >= wm.window_start_ms.saturating_add(cfg.window_ms) {
        wm.window_start_ms = now_ms;
        wm.window_wake_count = 1;
    } else {
        wm.window_wake_count = wm.window_wake_count.saturating_add(1);
    }
    wm.last_wake_ms = now_ms;
    wm.updated_at_ms = wm.updated_at_ms.max(now_ms);
}

fn advance_watermark_cursor(wm: &mut CosWatermark, seq: u64, event_ms: i64, now_ms: i64) -> bool {
    let mut changed = false;
    if seq > wm.last_seq {
        wm.last_seq = seq;
        changed = true;
    }
    if event_ms > wm.last_event_ms {
        wm.last_event_ms = event_ms;
        wm.overlap_floor_ms = event_ms.saturating_sub(MIN_DEDUPE_OVERLAP_MS).max(0);
        changed = true;
    }
    if changed || wm.version == 0 {
        wm.updated_at_ms = wm.updated_at_ms.max(now_ms);
        return true;
    }
    false
}

fn build_coalesced_item(env: &CosTriggerEnvelope, dedupe_pk: &str) -> CoalescedItem {
    CoalescedItem {
        dedupe_pk: dedupe_pk.to_string(),
        store_seq: env.store_seq,
        event_kind: env.event_kind.clone(),
        trigger_id: env.trigger_id.clone(),
        dedupe_key: env.dedupe_key.clone(),
        tier: env.tier,
        provenance: env.provenance,
        trust_class: env.ifc_label.trust_class,
        actor: env.actor.clone(),
        payload_ref: env.payload_ref.clone(),
        payload: env.payload.clone(),
        occurred_at_ms: env.occurred_at_ms,
    }
}

fn append_item_bounded(
    bucket: &mut CoalesceBucket,
    env: &CosTriggerEnvelope,
    dedupe_pk: &str,
    max_items: usize,
    max_bytes: usize,
) -> Result<(), CosError> {
    if bucket.items.len() >= max_items {
        bucket.dropped_count = bucket.dropped_count.saturating_add(1);
        return Ok(());
    }
    let mut item = build_coalesced_item(env, dedupe_pk);
    let raw_len = serde_json::to_vec(&item)
        .map_err(|err| CosError::at(CosErrorCode::ParseError, "cos_coalesce.item", err.to_string()))?
        .len();
    if bucket.bytes_used.saturating_add(raw_len) <= max_bytes {
        bucket.bytes_used += raw_len;
        bucket.items.push(item);
        return Ok(());
    }
    // If the very first item exceeds `max_bytes`, keep a compact metadata-only
    // summary when it fits so the wake retains its identity and `payload_ref`.
    if bucket.items.is_empty() {
        item.payload = json!({ "truncated": true, "original_bytes": raw_len });
        let compact_len = serde_json::to_vec(&item)
            .map_err(|err| {
                CosError::at(CosErrorCode::ParseError, "cos_coalesce.item", err.to_string())
            })?
            .len();
        if compact_len <= max_bytes {
            bucket.bytes_used = compact_len;
            bucket.items.push(item);
            return Ok(());
        }
    }
    bucket.dropped_count = bucket.dropped_count.saturating_add(1);
    Ok(())
}

fn bucket_into_wake(bucket: CoalesceBucket, escalated: bool) -> CoalescedWake {
    let client_op_id = match bucket.items.first() {
        Some(first) => derive_client_op_id(&bucket.scope_id, &first.trigger_id, &first.dedupe_key),
        None => derive_client_op_id(
            &bucket.scope_id,
            &bucket.loop_id,
            &format!("batch:{}:{}", bucket.opened_at_ms, bucket.max_store_seq),
        ),
    };
    CoalescedWake {
        bucket_pk: bucket.pk,
        scope_id: bucket.scope_id,
        loop_id: bucket.loop_id,
        provider_pkg: bucket.provider_pkg,
        subject_key: bucket.subject_key,
        tier: bucket.tier,
        provenance: bucket.provenance,
        ifc_label: bucket.ifc_label,
        client_op_id,
        max_store_seq: bucket.max_store_seq,
        dropped_count: bucket.dropped_count,
        bytes_used: bucket.bytes_used,
        escalated,
        items: bucket.items,
    }
}

fn wake_event_op(actor: &str, wake: &CoalescedWake) -> CommitOp {
    // Store commit hooks stamp top-level `payload.provenance` with the
    // coordinator commit's `Request` provenance. Carry compact `items[*]`
    // summaries (plus an overflow sentinel when items were dropped) and
    // `trigger_provenance` so `core::state::build_wake_origin` and
    // `normalize_store_event` always clamp downward to `wake.provenance`.
    let mut items: Vec<Value> = wake
        .items
        .iter()
        .map(|it| {
            json!({
                "dedupe_pk": it.dedupe_pk,
                "store_seq": it.store_seq,
                "event_kind": it.event_kind,
                "provenance": it.provenance,
                "trust_class": it.trust_class,
            })
        })
        .collect();
    if wake.dropped_count > 0 || items.is_empty() {
        items.push(json!({
            "overflow": true,
            "dropped_count": wake.dropped_count,
            "provenance": wake.provenance,
            "trust_class": wake.ifc_label.trust_class,
        }));
    }
    CommitOp::EmitEvent {
        kind: EVENT_TRIGGER_FIRED.into(),
        actor: actor.into(),
        target: format!("cos.loop.{}", wake.loop_id),
        payload: json!({
            "scope_id": wake.scope_id,
            "loop_id": wake.loop_id,
            "provider_pkg": wake.provider_pkg,
            "subject_key": wake.subject_key,
            "tier": wake.tier,
            "provenance": wake.provenance,
            "trigger_provenance": wake.provenance,
            "ifc_label": wake.ifc_label,
            "client_op_id": wake.client_op_id,
            "item_count": wake.items.len(),
            "dropped_count": wake.dropped_count,
            "items": items,
            "max_store_seq": wake.max_store_seq,
            "escalated": wake.escalated,
        }),
    }
}

fn trace_coalesced_op(
    actor: &str,
    scope_id: &str,
    loop_id: &str,
    flush_at_ms: i64,
    item_count: usize,
) -> CommitOp {
    CommitOp::EmitEvent {
        kind: EVENT_TRACE_COALESCED.into(),
        actor: actor.into(),
        target: format!("{TRACE_TARGET_PREFIX}cos:{scope_id}:{loop_id}"),
        payload: json!({
            "scope_id": scope_id,
            "loop_id": loop_id,
            "flush_at_ms": flush_at_ms,
            "item_count": item_count,
        }),
    }
}

/// Plans CAS-guarded `cos_dedupe` deletions: purges expired rows first, then
/// evicts oldest live rows by `(last_seen_ms, pk)` so inserting `exclude_pk`
/// keeps total rows strictly `<= max_rows`.
fn plan_dedupe_evictions(
    store: &dyn StoreBackend,
    exclude_pk: &str,
    now_ms: i64,
    max_rows: usize,
    actor: &str,
) -> Result<Vec<(Precondition, CommitOp)>, CosError> {
    let rows = table_query(
        store,
        TABLE_COS_DEDUPE,
        TableQuery::new().order_by(OrderBy::asc("last_seen_ms")),
    )?;
    let mut expired: Vec<(i64, String, u64)> = Vec::new();
    let mut live: Vec<(i64, String, u64)> = Vec::new();
    for row in &rows {
        let pk = req_text(row, TABLE_COS_DEDUPE, "pk")?;
        if pk == exclude_pk {
            continue;
        }
        let ver = row.version.unwrap_or(0);
        let exp = req_i64(row, TABLE_COS_DEDUPE, "expires_at_ms")?;
        if exp <= now_ms {
            expired.push((exp, pk, ver));
        } else {
            let last_seen = req_i64(row, TABLE_COS_DEDUPE, "last_seen_ms")?;
            live.push((last_seen, pk, ver));
        }
    }
    let total_other = expired.len() + live.len();
    let min_needed = if total_other >= max_rows {
        total_other + 1 - max_rows
    } else {
        0
    };
    if expired.is_empty() && min_needed == 0 {
        return Ok(Vec::new());
    }
    expired.sort();
    let take_expired = expired.len().min(OP_DEDUPE_PRUNE_BATCH.max(min_needed));
    let mut victims: Vec<(Precondition, CommitOp)> = Vec::new();
    for (_, pk, ver) in expired.into_iter().take(take_expired) {
        victims.push((
            table_version_pre(TABLE_COS_DEDUPE, &pk, ver),
            silent_delete_op(TABLE_COS_DEDUPE, &pk, actor),
        ));
    }
    if victims.len() < min_needed {
        live.sort();
        let still_needed = min_needed - victims.len();
        for (_, pk, ver) in live.into_iter().take(still_needed) {
            victims.push((
                table_version_pre(TABLE_COS_DEDUPE, &pk, ver),
                silent_delete_op(TABLE_COS_DEDUPE, &pk, actor),
            ));
        }
    }
    Ok(victims)
}

/// Store-backed five-stage zero-LLM CoS ingress pipeline.
#[derive(Clone)]
pub struct CosIngress {
    store: Arc<dyn StoreBackend>,
    actor: String,
    config: CosIngressConfig,
}

impl CosIngress {
    pub fn new(
        store: Arc<dyn StoreBackend>,
        actor: impl Into<String>,
        config: CosIngressConfig,
    ) -> Result<Self, CosError> {
        config.validate()?;
        let actor = actor.into();
        validate_key(&actor, "actor")?;
        Ok(Self {
            store,
            actor,
            config,
        })
    }

    pub fn config(&self) -> &CosIngressConfig {
        &self.config
    }

    pub fn ensure_tables(&self) -> Result<(), CosError> {
        ensure_cos_tables(self.store.as_ref())
    }

    /// Coordinator-owned `CommitMeta` for internal `cos_*` table bookkeeping
    /// and `cos.*` ingress events.
    ///
    /// Under `DeclarativePolicyEngine` (`rbac.reject_untrusted_writes = true`),
    /// `CommitProvenance::UntrustedData` commits are restricted to guest-writable
    /// tables and cannot emit events. The coordinator therefore writes its own
    /// tables under `Request` while preserving the trigger's exact
    /// downward-clamped `provenance` and `ifc_label` in stored rows,
    /// `cos.trigger.fired` payloads (`trigger_provenance` and
    /// `items[*].provenance`, which survive Store's top-level `provenance`
    /// stamp for `WakeOrigin` clamping), and [`CoalescedWake::to_commit_meta`].
    fn coordinator_meta() -> CommitMeta {
        CommitMeta {
            provenance: Some(CommitProvenance::Request),
            ..CommitMeta::default()
        }
    }

    /// Reads the persisted [`CosWatermark`] for `(scope_id, stream_key)`.
    pub fn watermark(
        &self,
        scope_id: &str,
        stream_key: &str,
    ) -> Result<Option<CosWatermark>, CosError> {
        let pk = derive_watermark_pk(scope_id, stream_key);
        table_get(self.store.as_ref(), TABLE_COS_WATERMARKS, &pk)?
            .map(|r| CosWatermark::from_row(&r))
            .transpose()
    }

    /// Runs `env` through all five zero-LLM ingress gates against `route`.
    pub fn ingest(
        &self,
        env: &CosTriggerEnvelope,
        route: &IngressRoute<'_>,
        now_ms: i64,
    ) -> Result<IngressOutcome, CosError> {
        // Stage 1: Scope, binding, and causation match (before any Store I/O).
        if env.scope_id.trim().is_empty() || env.scope_id != route.binding_scope_id {
            return Ok(IngressOutcome::Dropped {
                reason: DropReason::ScopeMismatch,
            });
        }
        if !route.binding_enabled {
            return Ok(IngressOutcome::Dropped {
                reason: DropReason::BindingDisabled,
            });
        }
        env.validate()?;
        validate_key(route.loop_id, "route.loop_id")?;
        validate_key(route.provider_pkg, "route.provider_pkg")?;
        if route.provider_ring == TrustRing::Ring3b {
            return Err(CosError::at(
                CosErrorCode::TaintBlocked,
                "route.provider_ring",
                "Ring3b contributors cannot route CoS triggers",
            ));
        }
        if let (Some(active), Some(origin)) = (
            route.active_run_id,
            env.causation.origin_loop_run_id.as_deref(),
        ) {
            if active == origin {
                return Ok(IngressOutcome::Dropped {
                    reason: DropReason::SelfLoop,
                });
            }
        }
        let max_hops = route.max_event_hops.min(MAX_EVENT_HOPS_CAP);
        if env.causation.hop_count >= max_hops {
            return Ok(IngressOutcome::Dropped {
                reason: DropReason::MaxHopsExceeded,
            });
        }
        if env
            .causation
            .visited_loops
            .iter()
            .any(|l| l == route.loop_id)
        {
            return Ok(IngressOutcome::Dropped {
                reason: DropReason::CausalCycle,
            });
        }

        // Stage 2: Deterministic flat pre-filter.
        if !evaluate_pre_filter(route.filter, route.text, &env.payload, route.tags) {
            return Ok(IngressOutcome::Dropped {
                reason: DropReason::FilteredOut,
            });
        }

        let max_items = route
            .max_coalesce_items
            .clamp(1, MAX_COALESCE_ITEMS_CAP) as usize;
        let max_bytes = route
            .max_coalesce_bytes
            .clamp(MIN_MAX_COALESCE_BYTES, MAX_COALESCE_BYTES_CAP);
        let window_ms = route.coalesce_window_ms.min(MAX_COALESCE_WINDOW_MS);
        let dedupe_pk = env.dedupe_pk();
        let client_op_id = env.client_op_id();
        let bucket_pk =
            derive_coalesce_pk(&env.scope_id, route.loop_id, env.subject_key.as_deref());
        let wm_pk = derive_watermark_pk(&env.scope_id, route.loop_id);

        for _ in 0..self.config.max_cas_retries {
            let mut pre = Vec::new();
            let mut ops = Vec::new();

            // Stage 3: Idempotent dedupe lookup.
            let existing_dedupe = table_get(self.store.as_ref(), TABLE_COS_DEDUPE, &dedupe_pk)?
                .map(|r| DedupeRow::from_row(&r))
                .transpose()?;
            let existing_wm = table_get(self.store.as_ref(), TABLE_COS_WATERMARKS, &wm_pk)?
                .map(|r| CosWatermark::from_row(&r))
                .transpose()?;
            let mut wm = existing_wm
                .clone()
                .unwrap_or_else(|| CosWatermark::fresh(wm_pk.clone(), &env.scope_id, route.loop_id));
            let wm_is_new = existing_wm.is_none();

            let active_dedupe = existing_dedupe
                .as_ref()
                .filter(|d| d.expires_at_ms > now_ms);
            let mut escalating = false;
            let mut existing_bucket: Option<CoalesceBucket> = None;

            if let Some(cur) = active_dedupe {
                let can_escalate = cur.tier == TriggerTier::Digest
                    && env.tier == TriggerTier::Urgent
                    && cur.buffered
                    && !cur.escalated;
                if can_escalate {
                    existing_bucket =
                        table_get(self.store.as_ref(), TABLE_COS_COALESCE, &bucket_pk)?
                            .map(|r| CoalesceBucket::from_row(&r))
                            .transpose()?;
                    if existing_bucket
                        .as_ref()
                        .is_some_and(|b| b.items.iter().any(|it| it.dedupe_pk == dedupe_pk))
                    {
                        escalating = true;
                    }
                }
                if !escalating {
                    // Refresh LRU only when the clock advances; advance watermark
                    // monotonically only if `store_seq` or `occurred_at_ms` grew.
                    if now_ms > cur.last_seen_ms {
                        let mut touched = cur.clone();
                        touched.last_seen_ms = now_ms;
                        pre.push(table_version_pre(TABLE_COS_DEDUPE, &dedupe_pk, cur.version));
                        ops.push(touched.to_put_op(&self.actor)?);
                    }
                    if advance_watermark_cursor(&mut wm, env.store_seq, env.occurred_at_ms, now_ms)
                    {
                        self.append_watermark_write(&wm, wm_is_new, &mut pre, &mut ops)?;
                    }
                    if !ops.is_empty() {
                        let meta = Self::coordinator_meta();
                        match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                            Ok(_) => {}
                            Err(CommitError::PreconditionFailed(_)) => continue,
                            Err(err) => return Err(map_commit_err(TABLE_COS_DEDUPE, err)),
                        }
                    }
                    return Ok(IngressOutcome::Dropped {
                        reason: DropReason::Duplicate,
                    });
                }
            }

            if existing_dedupe.is_none() {
                for (p, o) in plan_dedupe_evictions(
                    self.store.as_ref(),
                    &dedupe_pk,
                    now_ms,
                    self.config.max_dedupe_rows,
                    &self.actor,
                )? {
                    pre.push(p);
                    ops.push(o);
                }
            }

            let dedupe_expected = existing_dedupe.as_ref().map_or(0, |d| d.version);
            let mut dedupe_row = if escalating {
                let mut cur = match existing_dedupe {
                    Some(d) => d,
                    None => continue,
                };
                cur.tier = TriggerTier::Urgent;
                cur.escalated = true;
                cur.last_seen_ms = cur.last_seen_ms.max(now_ms);
                cur.store_seq = cur.store_seq.max(env.store_seq);
                cur
            } else {
                DedupeRow {
                    pk: dedupe_pk.clone(),
                    scope_id: env.scope_id.clone(),
                    trigger_id: env.trigger_id.clone(),
                    provider_pkg: route.provider_pkg.to_string(),
                    dedupe_sha256: derive_dedupe_hash(&env.dedupe_key),
                    tier: env.tier,
                    escalated: false,
                    buffered: false,
                    first_seen_ms: now_ms,
                    last_seen_ms: now_ms,
                    expires_at_ms: now_ms.saturating_add(self.config.dedupe_ttl_ms),
                    store_seq: env.store_seq,
                    version: dedupe_expected,
                }
            };

            let wm_changed =
                advance_watermark_cursor(&mut wm, env.store_seq, env.occurred_at_ms, now_ms);

            // Silent events are recorded and advance the watermark with zero wake.
            if env.tier == TriggerTier::Silent && !escalating {
                pre.push(table_version_pre(
                    TABLE_COS_DEDUPE,
                    &dedupe_pk,
                    dedupe_expected,
                ));
                ops.push(dedupe_row.to_put_op(&self.actor)?);
                if wm_changed {
                    self.append_watermark_write(&wm, wm_is_new, &mut pre, &mut ops)?;
                }
                let meta = Self::coordinator_meta();
                match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                    Ok(_) => {
                        return Ok(IngressOutcome::Silent {
                            client_op_id,
                            watermark_seq: wm.last_seq,
                        });
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(err) => return Err(map_commit_err(TABLE_COS_DEDUPE, err)),
                }
            }

            // Stage 4: Windowed coalescing (`cos_coalesce`).
            if !escalating {
                existing_bucket = table_get(self.store.as_ref(), TABLE_COS_COALESCE, &bucket_pk)?
                    .map(|r| CoalesceBucket::from_row(&r))
                    .transpose()?;
            }
            let bucket_expected = existing_bucket.as_ref().map_or(0, |b| b.version);
            let mut bucket = match existing_bucket {
                Some(mut b) => {
                    b.ifc_label = b
                        .ifc_label
                        .try_join(&env.ifc_label, IfcLabel::MAX_MOVE_COMPARTMENTS, false)
                        .map_err(|msg| {
                            CosError::at(CosErrorCode::IfcViolation, "cos_coalesce.ifc_label", msg)
                        })?;
                    b.provenance = b.provenance.min(env.provenance);
                    b.tier = b.tier.max(env.tier);
                    b.max_store_seq = b.max_store_seq.max(env.store_seq);
                    if escalating {
                        for item in &mut b.items {
                            if item.dedupe_pk == dedupe_pk {
                                item.tier = TriggerTier::Urgent;
                                item.provenance = item.provenance.min(env.provenance);
                                item.trust_class =
                                    item.trust_class.join(env.ifc_label.trust_class);
                            }
                        }
                    } else {
                        append_item_bounded(&mut b, env, &dedupe_pk, max_items, max_bytes)?;
                    }
                    b
                }
                None => {
                    let win_i64 = i64::try_from(window_ms).unwrap_or(i64::MAX);
                    let mut b = CoalesceBucket {
                        pk: bucket_pk.clone(),
                        scope_id: env.scope_id.clone(),
                        loop_id: route.loop_id.to_string(),
                        provider_pkg: route.provider_pkg.to_string(),
                        subject_key: env.subject_key.clone(),
                        tier: env.tier,
                        opened_at_ms: now_ms,
                        flush_at_ms: now_ms.saturating_add(win_i64),
                        dropped_count: 0,
                        bytes_used: 0,
                        max_store_seq: env.store_seq,
                        provenance: env.provenance,
                        ifc_label: env.ifc_label.clone(),
                        items: Vec::new(),
                        version: 0,
                    };
                    append_item_bounded(&mut b, env, &dedupe_pk, max_items, max_bytes)?;
                    b
                }
            };

            // Stage 5: Pause check + `AttentionCap` agent-wake tier.
            let buffer_reason = if route.scope_paused {
                Some(BufferReason::ScopePaused)
            } else if bucket.tier == TriggerTier::Urgent || window_ms == 0 {
                let bypass = is_trusted_safety_alert(
                    bucket.tier,
                    route.safety,
                    route.provider_ring,
                    bucket.provenance,
                    bucket.ifc_label.trust_class,
                );
                if let Some(until) = next_allowed_wake_ms(
                    &wm,
                    &self.config.attention_cap,
                    route.min_cooldown_ms,
                    now_ms,
                    bypass,
                ) {
                    bucket.flush_at_ms = until;
                    Some(BufferReason::AttentionCapped)
                } else {
                    None
                }
            } else {
                Some(BufferReason::Coalescing)
            };

            let meta = Self::coordinator_meta();

            if let Some(reason) = buffer_reason {
                if bucket_expected == 0 {
                    let count = table_query(
                        self.store.as_ref(),
                        TABLE_COS_COALESCE,
                        TableQuery::new().limit(self.config.max_coalesce_buckets),
                    )?
                    .len();
                    if count >= self.config.max_coalesce_buckets {
                        return Err(CosError::at(
                            CosErrorCode::CapacityExceeded,
                            TABLE_COS_COALESCE,
                            format!(
                                "cos_coalesce reached bucket cap {}",
                                self.config.max_coalesce_buckets
                            ),
                        ));
                    }
                }
                dedupe_row.buffered = true;
                pre.push(table_version_pre(
                    TABLE_COS_DEDUPE,
                    &dedupe_pk,
                    dedupe_expected,
                ));
                ops.push(dedupe_row.to_put_op(&self.actor)?);
                pre.push(table_version_pre(
                    TABLE_COS_COALESCE,
                    &bucket_pk,
                    bucket_expected,
                ));
                ops.push(bucket.to_put_op(&self.actor)?);
                if wm_changed {
                    self.append_watermark_write(&wm, wm_is_new, &mut pre, &mut ops)?;
                }
                if reason == BufferReason::AttentionCapped && route.emit_events {
                    ops.push(trace_coalesced_op(
                        &self.actor,
                        &env.scope_id,
                        route.loop_id,
                        bucket.flush_at_ms,
                        bucket.items.len(),
                    ));
                }
                match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                    Ok(_) => {
                        return Ok(IngressOutcome::Buffered {
                            reason,
                            bucket_pk,
                            client_op_id,
                            flush_at_ms: bucket.flush_at_ms,
                            item_count: bucket.items.len(),
                            dropped_count: bucket.dropped_count,
                            escalated: escalating,
                            watermark_seq: wm.last_seq,
                        });
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(err) => return Err(map_commit_err(TABLE_COS_COALESCE, err)),
                }
            }

            // Immediate wake allowed.
            dedupe_row.buffered = false;
            pre.push(table_version_pre(
                TABLE_COS_DEDUPE,
                &dedupe_pk,
                dedupe_expected,
            ));
            ops.push(dedupe_row.to_put_op(&self.actor)?);
            pre.push(table_version_pre(
                TABLE_COS_COALESCE,
                &bucket_pk,
                bucket_expected,
            ));
            if bucket_expected > 0 {
                ops.push(silent_delete_op(
                    TABLE_COS_COALESCE,
                    &bucket_pk,
                    &self.actor,
                ));
            }
            record_wake_on_watermark(&mut wm, &self.config.attention_cap, now_ms);
            self.append_watermark_write(&wm, wm_is_new, &mut pre, &mut ops)?;
            let wake = bucket_into_wake(bucket, escalating);
            if route.emit_events {
                ops.push(wake_event_op(&self.actor, &wake));
            }
            match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                Ok(_) => return Ok(IngressOutcome::Wake(Box::new(wake))),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_COALESCE, err)),
            }
        }

        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_COALESCE,
            format!(
                "exceeded {} CAS retries ingesting '{}'",
                self.config.max_cas_retries, env.trigger_id
            ),
        ))
    }

    /// Flushes up to `opts.limit` due `cos_coalesce` buckets
    /// (`flush_at_ms <= now_ms`), enforcing paused Scopes, disabled providers,
    /// `min_cooldown_ms`, and `AttentionCap` via atomic CAS.
    pub fn flush_due(&self, opts: &FlushOpts<'_>, now_ms: i64) -> Result<FlushReport, CosError> {
        let mut report = FlushReport::default();
        if opts.limit == 0 {
            return Ok(report);
        }
        let query = TableQuery::new()
            .filter(Filter::lte("flush_at_ms", now_ms))
            .order_by(OrderBy::asc("flush_at_ms"))
            .limit(opts.limit);
        let rows = table_query(self.store.as_ref(), TABLE_COS_COALESCE, query)?;
        let mut buckets = Vec::with_capacity(rows.len());
        for row in &rows {
            buckets.push(CoalesceBucket::from_row(row)?);
        }
        buckets.sort_by(|a, b| a.flush_at_ms.cmp(&b.flush_at_ms).then(a.pk.cmp(&b.pk)));

        for candidate in buckets {
            if opts.paused_scopes.contains(&candidate.scope_id)
                || opts.disabled_providers.contains(&candidate.provider_pkg)
            {
                report.skipped_paused += 1;
                continue;
            }
            self.flush_one_bucket(&candidate.pk, opts, now_ms, &mut report)?;
        }
        Ok(report)
    }

    fn flush_one_bucket(
        &self,
        bucket_pk: &str,
        opts: &FlushOpts<'_>,
        now_ms: i64,
        report: &mut FlushReport,
    ) -> Result<(), CosError> {
        for _ in 0..self.config.max_cas_retries {
            let Some(row) = table_get(self.store.as_ref(), TABLE_COS_COALESCE, bucket_pk)? else {
                // Already flushed by a concurrent runner.
                return Ok(());
            };
            let mut bucket = CoalesceBucket::from_row(&row)?;
            if bucket.flush_at_ms > now_ms {
                return Ok(());
            }
            if opts.paused_scopes.contains(&bucket.scope_id)
                || opts.disabled_providers.contains(&bucket.provider_pkg)
            {
                report.skipped_paused += 1;
                return Ok(());
            }
            let wm_pk = derive_watermark_pk(&bucket.scope_id, &bucket.loop_id);
            let existing_wm = table_get(self.store.as_ref(), TABLE_COS_WATERMARKS, &wm_pk)?
                .map(|r| CosWatermark::from_row(&r))
                .transpose()?;
            let wm_is_new = existing_wm.is_none();
            let mut wm = existing_wm.unwrap_or_else(|| {
                CosWatermark::fresh(wm_pk, &bucket.scope_id, &bucket.loop_id)
            });

            let meta = Self::coordinator_meta();
            let mut pre = vec![table_version_pre(
                TABLE_COS_COALESCE,
                bucket_pk,
                bucket.version,
            )];
            let mut ops = Vec::new();

            if let Some(until) = next_allowed_wake_ms(
                &wm,
                &self.config.attention_cap,
                opts.min_cooldown_ms,
                now_ms,
                false,
            ) {
                bucket.flush_at_ms = until;
                ops.push(bucket.to_put_op(&self.actor)?);
                if opts.emit_events {
                    ops.push(trace_coalesced_op(
                        &self.actor,
                        &bucket.scope_id,
                        &bucket.loop_id,
                        until,
                        bucket.items.len(),
                    ));
                }
                match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                    Ok(_) => {
                        report.deferred.push(DeferredBucket {
                            bucket_pk: bucket.pk,
                            scope_id: bucket.scope_id,
                            loop_id: bucket.loop_id,
                            next_flush_at_ms: until,
                        });
                        return Ok(());
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(err) => return Err(map_commit_err(TABLE_COS_COALESCE, err)),
                }
            }

            ops.push(silent_delete_op(
                TABLE_COS_COALESCE,
                bucket_pk,
                &self.actor,
            ));
            let _ = advance_watermark_cursor(&mut wm, bucket.max_store_seq, now_ms, now_ms);
            record_wake_on_watermark(&mut wm, &self.config.attention_cap, now_ms);
            self.append_watermark_write(&wm, wm_is_new, &mut pre, &mut ops)?;
            let wake = bucket_into_wake(bucket, false);
            if opts.emit_events {
                ops.push(wake_event_op(&self.actor, &wake));
            }
            match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                Ok(_) => {
                    report.wakes.push(wake);
                    return Ok(());
                }
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_COALESCE, err)),
            }
        }
        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_COALESCE,
            format!("exceeded CAS retries flushing bucket '{bucket_pk}'"),
        ))
    }

    /// Records a human dismissal in `cos_reactions` via bounded CAS.
    pub fn record_dismissal(
        &self,
        scope_id: &str,
        category: &str,
        fingerprint: &str,
        severity: i64,
        revision: i64,
        now_ms: i64,
    ) -> Result<u64, CosError> {
        validate_key(scope_id, "scope_id")?;
        validate_key(category, "category")?;
        validate_key(fingerprint, "fingerprint")?;
        let pk = derive_reaction_pk(scope_id, fingerprint);
        let meta = CommitMeta {
            provenance: Some(CommitProvenance::Request),
            ..CommitMeta::default()
        };
        for _ in 0..self.config.max_cas_retries {
            let existing = table_get(self.store.as_ref(), TABLE_COS_REACTIONS, &pk)?
                .map(|r| ReactionRow::from_row(&r))
                .transpose()?;
            let mut pre = Vec::new();
            let mut ops = Vec::new();
            if existing.is_none() {
                for (p, o) in plan_lru_evictions(
                    self.store.as_ref(),
                    TABLE_COS_REACTIONS,
                    "updated_at_ms",
                    &pk,
                    self.config.max_reaction_rows,
                    &self.actor,
                )? {
                    pre.push(p);
                    ops.push(o);
                }
            }
            let expected = existing.as_ref().map_or(0, |r| r.version);
            let next = match existing {
                Some(mut cur) => {
                    cur.category = category.to_string();
                    cur.dismiss_count = cur.dismiss_count.saturating_add(1);
                    cur.last_severity = cur.last_severity.max(severity);
                    cur.last_revision = cur.last_revision.max(revision);
                    cur.updated_at_ms = now_ms;
                    cur
                }
                None => ReactionRow {
                    pk: pk.clone(),
                    scope_id: scope_id.to_string(),
                    category: category.to_string(),
                    fingerprint: fingerprint.to_string(),
                    dismiss_count: 1,
                    last_severity: severity,
                    last_revision: revision,
                    mute_offered: false,
                    updated_at_ms: now_ms,
                    version: 0,
                },
            };
            let count = next.dismiss_count;
            pre.push(table_version_pre(TABLE_COS_REACTIONS, &pk, expected));
            ops.push(next.to_put_op(&self.actor)?);
            match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                Ok(_) => return Ok(count),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_REACTIONS, err)),
            }
        }
        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_REACTIONS,
            "exceeded CAS retries recording dismissal",
        ))
    }

    /// Evaluates the human-attention tier of `AttentionCap` (per-run cap,
    /// per-Scope open-flag cap, and `cos_reactions` suppression).
    ///
    /// Verified, non-tainted `Ring1a` urgent safety alerts are never silenced
    /// by inferred `cos_reactions` preferences; `UntrustedData` and tainted
    /// alerts can never bypass either cap or suppression.
    pub fn evaluate_human_flag(
        &self,
        req: &FlagRequest<'_>,
        now_ms: i64,
    ) -> Result<FlagDecision, CosError> {
        validate_key(req.scope_id, "scope_id")?;
        validate_key(req.category, "category")?;
        validate_key(req.fingerprint, "fingerprint")?;
        let trusted_safety = is_trusted_safety_alert(
            req.tier,
            req.safety,
            req.provider_ring,
            req.provenance,
            req.trust_class,
        );
        if self.config.attention_cap.enabled && !trusted_safety {
            if req.flags_emitted_in_run >= self.config.attention_cap.max_flags_per_run {
                return Ok(FlagDecision::CappedRunLimit);
            }
            if req.open_flags_in_scope >= self.config.attention_cap.max_open_flags_per_scope {
                return Ok(FlagDecision::CappedScopeLimit);
            }
        }
        if trusted_safety {
            return Ok(FlagDecision::Allow { tier: req.tier });
        }

        let pk = derive_reaction_pk(req.scope_id, req.fingerprint);
        let meta = Self::coordinator_meta();
        for _ in 0..self.config.max_cas_retries {
            let query = TableQuery::new()
                .filter(Filter::eq("scope_id", req.scope_id))
                .filter(Filter::eq("category", req.category));
            let rows = table_query(self.store.as_ref(), TABLE_COS_REACTIONS, query)?;
            let mut parsed = Vec::with_capacity(rows.len());
            for row in &rows {
                parsed.push(ReactionRow::from_row(row)?);
            }
            let total_cat_dismissals: u64 = parsed
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.dismiss_count));
            let any_mute_offered = parsed.iter().any(|r| r.mute_offered);
            let exact = parsed.iter().find(|r| r.pk == pk).cloned();

            if total_cat_dismissals >= 2 {
                if any_mute_offered {
                    return Ok(FlagDecision::Quieted { offer_mute: false });
                }
                // Persist the one-time mute offer on the matching (or newest) category row.
                let mut target = match exact.or_else(|| {
                    parsed
                        .into_iter()
                        .max_by(|a, b| a.updated_at_ms.cmp(&b.updated_at_ms).then(a.pk.cmp(&b.pk)))
                }) {
                    Some(r) => r,
                    None => return Ok(FlagDecision::Quieted { offer_mute: false }),
                };
                let expected = target.version;
                target.mute_offered = true;
                target.updated_at_ms = target.updated_at_ms.max(now_ms);
                let pre = [table_version_pre(TABLE_COS_REACTIONS, &target.pk, expected)];
                let ops = [target.to_put_op(&self.actor)?];
                match self.store.commit_with_meta(&self.actor, &pre, &ops, &meta) {
                    Ok(_) => return Ok(FlagDecision::Quieted { offer_mute: true }),
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(err) => return Err(map_commit_err(TABLE_COS_REACTIONS, err)),
                }
            }

            if let Some(cur) = exact {
                if cur.dismiss_count >= 1
                    && req.severity <= cur.last_severity
                    && req.revision <= cur.last_revision
                {
                    return Ok(FlagDecision::SuppressedDismissed);
                }
            }
            return Ok(FlagDecision::Allow { tier: req.tier });
        }
        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_REACTIONS,
            "exceeded CAS retries evaluating human flag",
        ))
    }

    fn append_watermark_write(
        &self,
        wm: &CosWatermark,
        is_new: bool,
        pre: &mut Vec<Precondition>,
        ops: &mut Vec<CommitOp>,
    ) -> Result<(), CosError> {
        if is_new {
            for (p, o) in plan_lru_evictions(
                self.store.as_ref(),
                TABLE_COS_WATERMARKS,
                "updated_at_ms",
                &wm.pk,
                self.config.max_watermark_rows,
                &self.actor,
            )? {
                pre.push(p);
                ops.push(o);
            }
        }
        pre.push(table_version_pre(
            TABLE_COS_WATERMARKS,
            &wm.pk,
            if is_new { 0 } else { wm.version },
        ));
        ops.push(wm.to_put_op(&self.actor)?);
        Ok(())
    }
}
