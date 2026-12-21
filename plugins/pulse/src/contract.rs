//! Typed wire and domain contract for `plugins/pulse`.
//!
//! Optional contributors compose with [`crate::Pulse`] purely through existing
//! `impromptu_core` `Func` and `Event` naming conventions—neither side depends
//! on the other at compile time or load order.

use impromptu_core::err_if;
use impromptu_store::validate_id;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

pub const PLUGIN_NAME: &str = "pulse";

/// Canonical prefix for dynamically discovered pull contributor `Func`s.
///
/// Matches either `Func.name == "pulse.collect.<source>"` (in-process `Func`s
/// and OOP `[[tools]]` with `door = "read"`) or an exact `Func.on` entry
/// `"pulse.collect.<source>"` (in-process hooks and OOP blocking
/// `[[callbacks]]`).
pub const COLLECT_PREFIX: &str = "pulse.collect.";

/// Passive push event emitted by any contributor plugin. Safe no-op when
/// `Pulse` is not installed.
pub const EVENT_PULSE_SIGNAL: &str = "pulse.signal";

/// Reply event emitted inside `Output.emit` by OOP blocking `[[callbacks]]`
/// responding to `pulse.collect.<source>` (since `EventHandleResult` carries
/// no `value` field). Captured directly by `Pulse` and never pushed to the
/// global event queue.
pub const EVENT_PULSE_COLLECTED: &str = "pulse.collected";

/// Emitted after a committing pulse run only when one or more `digest` items
/// clear filtering, deduplication, and suppression.
pub const EVENT_PULSE_DIGEST: &str = "pulse.digest";

/// Emitted immediately on an urgent `pulse.signal` or after a committing pulse
/// run only when one or more `urgent` items clear filtering, deduplication,
/// and suppression.
pub const EVENT_PULSE_URGENT: &str = "pulse.urgent";

/// Internal periodic trigger pushed by the opt-in background `Source` when
/// `PulseConfig::enabled` is `true`.
pub const EVENT_PULSE_TICK: &str = "pulse.tick";

/// Queue priority for `pulse.urgent` so urgent batches dequeue ahead of
/// default-priority (`0`) `pulse.digest` events.
pub const URGENT_EVENT_PRIORITY: i32 = 1;

pub const TOOL_PULSE_SOURCES: &str = "pulse_sources";
pub const TOOL_PULSE_CHECK: &str = "pulse_check";
pub const TOOL_PULSE_RUN: &str = "pulse_run";
pub const TOOL_PULSE_DISMISS: &str = "pulse_dismiss";

pub const DEFAULT_STATE_NODE_ID: &str = "pulse:state";
pub const STATE_NODE_TAG: &str = "pulse_state";
pub const STATE_SCHEMA_VERSION: u32 = 1;

pub const DEFAULT_INTERVAL_MS: u64 = 15 * 60 * 1_000;
pub const MAX_INTERVAL_MS: u64 = 365 * 24 * 60 * 60 * 1_000;
pub const DEFAULT_SOURCE_TIMEOUT_MS: u64 = 5_000;
pub const MAX_SOURCE_TIMEOUT_MS: u64 = 60 * 60 * 1_000;
pub const MAX_PENDING_ITEMS: usize = 256;
pub const MAX_SEEN_ITEMS: usize = 2_048;
pub const MAX_ITEMS_PER_SOURCE: usize = 256;
pub const MAX_SOURCE_ID_LEN: usize = 64;
pub const MAX_DEDUP_KEY_LEN: usize = 256;
pub const MAX_TITLE_CHARS: usize = 512;
pub const MAX_SUMMARY_CHARS: usize = 4_096;
pub const MAX_REASON_CHARS: usize = 512;
pub const MAX_CURSOR_LEN: usize = 4_096;
pub const MAX_URL_LEN: usize = 2_048;

/// Validated contributor source identifier (`[a-z0-9][a-z0-9_-]{0,63}`).
///
/// Excludes `.`, `:`, `*`, whitespace, and control bytes so source IDs never
/// collide with event-pattern wildcards or `<source>:<dedup_key>` storage keys.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
#[serde(transparent)]
#[schemars(transparent)]
pub struct SourceId(String);

impl SourceId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        err_if(s.is_empty(), "pulse source id must not be empty")?;
        err_if(
            s.len() > MAX_SOURCE_ID_LEN,
            format!("pulse source id '{s}' exceeds {MAX_SOURCE_ID_LEN} bytes"),
        )?;
        let mut bytes = s.bytes();
        let first = bytes.next().expect("non-empty checked");
        err_if(
            !(first.is_ascii_lowercase() || first.is_ascii_digit()),
            format!("pulse source id '{s}' must start with [a-z0-9]"),
        )?;
        err_if(
            !bytes
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')),
            format!("pulse source id '{s}' may only contain [a-z0-9_-]"),
        )?;
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn collect_topic(&self) -> String {
        format!("{COLLECT_PREFIX}{}", self.0)
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SourceId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SourceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated per-source deduplication key (trimmed, `1..=256` bytes, no ASCII
/// control characters).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
#[serde(transparent)]
#[schemars(transparent)]
pub struct DedupKey(String);

impl DedupKey {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        err_if(s.is_empty(), "pulse dedup_key must not be empty")?;
        err_if(
            s.len() > MAX_DEDUP_KEY_LEN,
            format!("pulse dedup_key exceeds {MAX_DEDUP_KEY_LEN} bytes"),
        )?;
        err_if(
            s.bytes().any(|b| b < 0x20 || b == 0x7f),
            "pulse dedup_key must not contain control characters",
        )?;
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DedupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for DedupKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for DedupKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Canonical, collision-free JSON map key for `(source, dedup_key)`.
/// Safe because [`SourceId`] forbids `:`.
pub fn storage_key(source: &SourceId, dedup_key: &DedupKey) -> String {
    format!("{}:{}", source.as_str(), dedup_key.as_str())
}

/// Severity/delivery tier for pulse items, ordered from quietest to loudest.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PulseTier {
    /// Recorded/counted quietly; never triggers `pulse.digest` or `pulse.urgent`.
    Silent,
    /// Batched for the next committing pulse run and emitted via `pulse.digest`.
    #[default]
    Digest,
    /// Emitted immediately on push (or via `pulse.urgent` on pull).
    Urgent,
}

/// Configuration for [`crate::Pulse`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PulseConfig {
    /// Enable the opt-in periodic background `pulse.tick` source (default `false`).
    pub enabled: bool,
    /// Background tick interval in milliseconds when `enabled` is `true` (`>= 1`).
    pub interval_ms: u64,
    /// Per-source pull invocation timeout in milliseconds (`>= 1`).
    pub source_timeout_ms: u64,
    /// Minimum tier required to surface items (default `digest`).
    pub min_tier: PulseTier,
    /// Optional source allowlist; empty accepts all discovered and pushed sources.
    pub sources: Vec<SourceId>,
    /// Optional opaque per-source JSON config forwarded in [`CollectRequest::config`].
    pub source_config: BTreeMap<SourceId, Value>,
    /// Store node ID used when a `Store` is attached (default `"pulse:state"`).
    pub state_node_id: String,
}

impl Default for PulseConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_ms: DEFAULT_INTERVAL_MS,
            source_timeout_ms: DEFAULT_SOURCE_TIMEOUT_MS,
            min_tier: PulseTier::Digest,
            sources: Vec::new(),
            source_config: BTreeMap::new(),
            state_node_id: DEFAULT_STATE_NODE_ID.to_string(),
        }
    }
}

impl PulseConfig {
    pub fn from_value(value: &Value) -> Result<Self, String> {
        let cfg: Self = if value.is_null() {
            Self::default()
        } else {
            serde_json::from_value(value.clone())
                .map_err(|e| format!("invalid pulse config: {e}"))?
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        err_if(
            self.interval_ms == 0 || self.interval_ms > MAX_INTERVAL_MS,
            format!("pulse config interval_ms must be in 1..={MAX_INTERVAL_MS}"),
        )?;
        err_if(
            self.source_timeout_ms == 0 || self.source_timeout_ms > MAX_SOURCE_TIMEOUT_MS,
            format!("pulse config source_timeout_ms must be in 1..={MAX_SOURCE_TIMEOUT_MS}"),
        )?;
        let validated = validate_id("pulse state_node_id", &self.state_node_id)?;
        err_if(
            validated != self.state_node_id,
            "pulse state_node_id must not have leading or trailing whitespace",
        )?;
        Ok(())
    }

    pub fn allows_source(&self, source: &SourceId) -> bool {
        self.sources.is_empty() || self.sources.iter().any(|s| s == source)
    }

    pub fn config_for(&self, source: &SourceId) -> Value {
        self.source_config
            .get(source)
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
    }
}

/// Normalized, validated pulse item stored and emitted by [`crate::Pulse`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PulseItem {
    pub source: SourceId,
    pub dedup_key: DedupKey,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub tier: PulseTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

impl PulseItem {
    pub fn key(&self) -> String {
        storage_key(&self.source, &self.dedup_key)
    }
}

/// Raw push payload accepted on `pulse.signal` events.
///
/// Unknown fields are ignored so contributors can evolve forward-compatibly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PulseSignal {
    pub source: SourceId,
    pub dedup_key: DedupKey,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub tier: PulseTier,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub timestamp_ms: Option<u64>,
    #[serde(default)]
    pub meta: Value,
}

impl PulseSignal {
    pub fn into_item(self, now_ms: u64) -> Result<PulseItem, String> {
        let title = self.title.trim();
        err_if(title.is_empty(), "pulse item title must not be empty")?;
        err_if(
            title.chars().count() > MAX_TITLE_CHARS,
            format!("pulse item title exceeds {MAX_TITLE_CHARS} chars"),
        )?;
        let summary = validate_optional_text("item summary", self.summary, MAX_SUMMARY_CHARS)?;
        let url = match self.url {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    err_if(
                        trimmed.len() > MAX_URL_LEN,
                        format!("pulse item url exceeds {MAX_URL_LEN} bytes"),
                    )?;
                    err_if(
                        trimmed.bytes().any(|b| b < 0x20 || b == 0x7f),
                        "pulse item url must not contain control characters",
                    )?;
                    Some(trimmed.to_string())
                }
            }
        };
        Ok(PulseItem {
            source: self.source,
            dedup_key: self.dedup_key,
            title: title.to_string(),
            summary,
            tier: self.tier,
            url,
            timestamp_ms: self.timestamp_ms.unwrap_or(now_ms),
            meta: self.meta,
        })
    }
}

/// Raw item returned inside [`CollectResponse::items`].
///
/// `source` may be omitted (stamped from `pulse.collect.<source>`); when
/// present it must match the discovered source to prevent cross-source spoofing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CollectedItem {
    #[serde(default)]
    pub source: Option<SourceId>,
    pub dedup_key: DedupKey,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub tier: PulseTier,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub timestamp_ms: Option<u64>,
    #[serde(default)]
    pub meta: Value,
}

impl CollectedItem {
    pub fn into_item(self, expected_source: &SourceId, now_ms: u64) -> Result<PulseItem, String> {
        if let Some(ref claimed) = self.source {
            err_if(
                claimed != expected_source,
                format!(
                    "contributor '{expected_source}' returned item claiming source '{claimed}'"
                ),
            )?;
        }
        PulseSignal {
            source: expected_source.clone(),
            dedup_key: self.dedup_key,
            title: self.title,
            summary: self.summary,
            tier: self.tier,
            url: self.url,
            timestamp_ms: self.timestamp_ms,
            meta: self.meta,
        }
        .into_item(now_ms)
    }
}

fn validate_optional_text(
    label: &str,
    raw: Option<String>,
    max_chars: usize,
) -> Result<Option<String>, String> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    err_if(
        trimmed.chars().count() > max_chars,
        format!("pulse {label} exceeds {max_chars} chars"),
    )?;
    Ok(Some(trimmed.to_string()))
}

/// Request payload passed to every `pulse.collect.<source>` contributor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CollectRequest {
    #[serde(default)]
    pub since_ms: Option<u64>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub config: Value,
}

impl Default for CollectRequest {
    fn default() -> Self {
        Self {
            since_ms: None,
            cursor: None,
            config: Value::Object(serde_json::Map::new()),
        }
    }
}

/// Response payload returned by a `pulse.collect.<source>` contributor.
///
/// Leaving `cursor` as `None` preserves the previously stored cursor; returning
/// `Some("")` clears it; returning a non-empty string advances it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CollectResponse {
    pub items: Vec<CollectedItem>,
    pub cursor: Option<String>,
    pub next_hint_ms: Option<u64>,
}

/// Validated response ready for pure state application.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedCollect {
    pub items: Vec<PulseItem>,
    pub cursor: Option<String>,
    pub next_hint_ms: Option<u64>,
}

impl CollectResponse {
    pub fn validate(self, source: &SourceId, now_ms: u64) -> Result<ValidatedCollect, String> {
        err_if(
            self.items.len() > MAX_ITEMS_PER_SOURCE,
            format!(
                "contributor '{source}' returned {} items (max {MAX_ITEMS_PER_SOURCE})",
                self.items.len()
            ),
        )?;
        if let Some(ref c) = self.cursor {
            err_if(
                c.len() > MAX_CURSOR_LEN,
                format!("contributor '{source}' cursor exceeds {MAX_CURSOR_LEN} bytes"),
            )?;
        }
        let mut items = Vec::with_capacity(self.items.len());
        for raw in self.items {
            items.push(raw.into_item(source, now_ms)?);
        }
        Ok(ValidatedCollect {
            items,
            cursor: self.cursor,
            next_hint_ms: self.next_hint_ms,
        })
    }
}

/// How a pull contributor was discovered in `Context::funcs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceBinding {
    /// Non-tool `Func` named `pulse.collect.<source>`.
    Func,
    /// Read-only tool `Func` named `pulse.collect.<source>` (e.g. OOP `[[tools]]`).
    Tool,
    /// Event-subscribed `Func` with exact `on` entry `pulse.collect.<source>`
    /// (e.g. OOP blocking `[[callbacks]]`).
    Callback,
}

/// Health status of a pulse source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    #[default]
    Idle,
    Ok,
    Error,
    Timeout,
}

/// Persisted watermark, cursor, and health for one source.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SourceState {
    pub status: SourceStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_hint_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ok_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_item_count: Option<usize>,
    pub consecutive_failures: u32,
}

/// Durable dismissal (`until_ms == None`) or snooze (`until_ms == Some(ts)`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Suppression {
    pub source: SourceId,
    pub dedup_key: DedupKey,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Suppression {
    pub fn is_active(&self, now_ms: u64) -> bool {
        self.until_ms.is_none_or(|until| now_ms < until)
    }
}

/// Outcome of ingesting one `pulse.signal` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignalOutcome {
    UrgentEmitted,
    Queued,
    Silent,
    Filtered,
    Suppressed,
    Duplicate,
}

/// Result returned from `pulse.signal` ingestion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignalResult {
    pub source: SourceId,
    pub dedup_key: DedupKey,
    pub outcome: SignalOutcome,
    pub evicted_pending: bool,
}

/// Per-source outcome recorded during a single `pulse_check` / `pulse_run`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceRunOutcome {
    pub source: SourceId,
    pub status: SourceStatus,
    pub duration_ms: u64,
    pub item_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_hint_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Deterministic filtering counters for a pulse run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PulseCounts {
    pub polled_sources: usize,
    pub failed_sources: usize,
    pub pulled: usize,
    pub from_pending: usize,
    pub urgent: usize,
    pub digest: usize,
    pub silent: usize,
    pub filtered: usize,
    pub suppressed: usize,
    pub deduplicated: usize,
}

/// Summary returned by `pulse_check` and `pulse_run`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PulseReport {
    pub ran_at_ms: u64,
    pub dry_run: bool,
    /// `true` when no `pulse.urgent` or `pulse.digest` items surfaced.
    pub quiet: bool,
    pub min_tier: PulseTier,
    pub urgent: Vec<PulseItem>,
    pub digest: Vec<PulseItem>,
    /// Populated only when `min_tier == PulseTier::Silent`; never emitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub silent: Vec<PulseItem>,
    pub sources: Vec<SourceRunOutcome>,
    pub counts: PulseCounts,
    pub emitted_events: Vec<String>,
}

/// Payload emitted on `pulse.urgent` and `pulse.digest` events.
///
/// Leaves `turn` unset so `impromptu_turn` does not automatically start an LLM
/// turn; downstream subscribers decide whether and how to wake an agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PulseBatchPayload {
    pub emitted_at_ms: u64,
    pub tier: PulseTier,
    pub count: usize,
    pub items: Vec<PulseItem>,
}

/// Arguments for `pulse_sources`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PulseSourcesReq {
    /// Include inactive sources that only exist in persisted state/pending queue.
    pub include_inactive: bool,
}

/// Descriptor + health snapshot for one source returned by `pulse_sources`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceInfo {
    pub source: SourceId,
    pub discovered: bool,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<SourceBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub func_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovery_error: Option<String>,
    pub pending_count: usize,
    pub suppression_count: usize,
    pub health: SourceState,
}

/// Response returned by `pulse_sources`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PulseSourcesResp {
    pub checked_at_ms: u64,
    pub cadence_enabled: bool,
    pub interval_ms: u64,
    pub min_tier: PulseTier,
    pub persistent: bool,
    pub pending_total: usize,
    pub suppression_total: usize,
    pub sources: Vec<SourceInfo>,
}

/// Arguments for read-only `pulse_check` (always dry-run).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PulseCheckReq {
    /// Optional subset of sources to check; omit to check all enabled sources.
    pub sources: Option<Vec<SourceId>>,
    /// Optional minimum tier override for this check.
    pub min_tier: Option<PulseTier>,
}

/// Arguments for `pulse_run` (commits cursors/state and emits events unless `dry_run`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PulseRunReq {
    /// Optional subset of sources to run; omit to run all enabled sources.
    pub sources: Option<Vec<SourceId>>,
    /// Optional minimum tier override for this run.
    pub min_tier: Option<PulseTier>,
    /// Preview results without advancing cursors, draining pending items, or emitting events.
    pub dry_run: bool,
}

/// Arguments for `pulse_dismiss` (permanent dismiss, bounded snooze, or clear).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PulseDismissReq {
    pub source: SourceId,
    pub dedup_key: DedupKey,
    /// Relative snooze duration in milliseconds (`>= 1`).
    #[serde(default)]
    pub snooze_ms: Option<u64>,
    /// Absolute epoch-millisecond snooze expiry (must be `> now_ms`).
    #[serde(default)]
    pub until_ms: Option<u64>,
    /// Optional reason recorded alongside the suppression.
    #[serde(default)]
    pub reason: Option<String>,
    /// Remove an existing dismissal or snooze (and its seen marker) so it may resurface.
    #[serde(default)]
    pub clear: bool,
}

/// Validated suppression command derived from [`PulseDismissReq`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DismissAction {
    Suppress {
        until_ms: Option<u64>,
        reason: Option<String>,
    },
    Clear,
}

impl PulseDismissReq {
    pub fn into_action(self, now_ms: u64) -> Result<(SourceId, DedupKey, DismissAction), String> {
        if self.clear {
            err_if(
                self.snooze_ms.is_some() || self.until_ms.is_some(),
                "pulse_dismiss: clear cannot be combined with snooze_ms or until_ms",
            )?;
            return Ok((self.source, self.dedup_key, DismissAction::Clear));
        }
        let until_ms = match (self.snooze_ms, self.until_ms) {
            (Some(_), Some(_)) => {
                return Err("pulse_dismiss: specify at most one of snooze_ms or until_ms".into());
            }
            (Some(0), None) => return Err("pulse_dismiss: snooze_ms must be >= 1".into()),
            (Some(delta), None) => Some(now_ms.saturating_add(delta)),
            (None, Some(until)) => {
                err_if(
                    until <= now_ms,
                    format!(
                        "pulse_dismiss: until_ms ({until}) must be greater than now ({now_ms})"
                    ),
                )?;
                Some(until)
            }
            (None, None) => None,
        };
        let reason = validate_optional_text("dismiss reason", self.reason, MAX_REASON_CHARS)?;
        Ok((
            self.source,
            self.dedup_key,
            DismissAction::Suppress { until_ms, reason },
        ))
    }
}

/// Response returned by `pulse_dismiss`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PulseDismissResp {
    pub source: SourceId,
    pub dedup_key: DedupKey,
    pub suppressed: bool,
    pub cleared: bool,
    pub removed_pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
}
