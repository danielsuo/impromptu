//! Pure `cos.toml` sidecar schema, parser, trust-ring gate, and boundary validator.

use crate::graph::{validate_loop_graph, ValidatedLoopGraph};
use crate::{
    CosError, CosErrorCode, COS_MANIFEST_FILE, COS_MANIFEST_SCHEMA_VERSION,
    DEFAULT_COALESCE_WINDOW_MS, DEFAULT_INACTIVITY_PAUSE_DAYS, DEFAULT_MAX_ACTIVE_RUNS_PER_SCOPE,
    DEFAULT_MAX_COALESCE_ITEMS, DEFAULT_MAX_EVENT_HOPS, DEFAULT_MAX_STEPS_PER_ITER,
    DEFAULT_MIN_COOLDOWN_MS, DEFAULT_QUIET_STREAK_PAUSE_AFTER, DENIED_AGENT_STEP_TOOLS,
    MAX_ACTIVE_RUNS_PER_SCOPE_CAP, MAX_ALLOWED_TOOLS_PER_STEP, MAX_BUDGET_DEPTH, MAX_BUDGET_TTL_MS,
    MAX_COALESCE_ITEMS_CAP, MAX_COALESCE_WINDOW_MS, MAX_COS_MANIFEST_BYTES, MAX_DESCRIPTION_BYTES,
    MAX_DURATION_MS, MAX_EVENT_HOPS_CAP, MAX_EVENT_KINDS_PER_TRIGGER, MAX_ID_LEN,
    MAX_INACTIVITY_PAUSE_DAYS, MAX_ITERATIONS_CAP, MAX_ITERATIONS_PER_24H_CAP,
    MAX_ITERATIONS_PER_BURST_CAP, MAX_LOOPS_PER_MANIFEST, MAX_QUIET_STREAK_PAUSE_AFTER,
    MAX_SCHEDULE_BYTES, MAX_START_TRIGGERS_PER_LOOP, MAX_STEPS_PER_ITER_CAP, MAX_TEXT_BYTES,
    MAX_TRIGGERS_PER_MANIFEST, MAX_URGENT_PREDICATES, MIN_COOLDOWN_FLOOR_MS,
};
use impromptu_core::pkg::{is_proto_segment, sha256_hex_bytes, validate_package_name, TrustRing};
use impromptu_core::protocol::ScopeBudget;
use impromptu_core::state::CommitProvenance;
use impromptu_core::tool::DoorClass;
use impromptu_core::types::TrustClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_FIELD_PATH_BYTES: usize = 128;
const MAX_TOOL_NAME_BYTES: usize = 128;
const MAX_EVENT_KIND_BYTES: usize = 128;

/// Initial catalog status assigned to a contributor's definitions from its
/// server-derived [`TrustRing`] (never self-asserted by `cos.toml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryStatus {
    /// First-party (`Ring1a` / `Ring1b`): visible in catalog, still opt-in per Scope.
    Available,
    /// User / third-party (`Ring2` / `Ring3a`): requires explicit Owner/Admin review.
    PendingApproval,
}

impl DiscoveryStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::PendingApproval => "pending_approval",
        }
    }
}

/// Maps a server-assigned [`TrustRing`] to its initial [`DiscoveryStatus`],
/// rejecting `Ring3b` with `E_TAINT_BLOCKED` and `Ring0` as non-contributing.
pub fn discovery_status_for_ring(ring: TrustRing) -> Result<DiscoveryStatus, CosError> {
    match ring {
        TrustRing::Ring1a | TrustRing::Ring1b => Ok(DiscoveryStatus::Available),
        TrustRing::Ring2 | TrustRing::Ring3a => Ok(DiscoveryStatus::PendingApproval),
        TrustRing::Ring3b => Err(CosError::at(
            CosErrorCode::TaintBlocked,
            "provider_ring",
            "Ring3b (tainted/untrusted) contributors cannot register cos.toml loops or triggers",
        )),
        TrustRing::Ring0 => Err(CosError::at(
            CosErrorCode::InvalidTrustRing,
            "provider_ring",
            "Ring0 kernel cannot be declared as a cos.toml contributor",
        )),
    }
}

/// Top-level `cos.toml` sidecar (`schema_version = 1`).
///
/// Self-asserted trust/ring fields are intentionally absent and rejected by
/// `deny_unknown_fields`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosManifest {
    pub schema_version: u32,
    pub provider: String,
    #[serde(default)]
    pub triggers: Vec<TriggerDef>,
    #[serde(default)]
    pub loops: Vec<LoopDef>,
}

/// Trigger transport/source category mirroring `packages/automations`'s listener kinds
/// without taking a crate dependency on `impromptu_automations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListenerKind {
    Schedule,
    Webhook,
    Queue,
    Websocket,
    Mail,
    Cdc,
    Signal,
}

/// Flat scalar literal allowed in `TriggerDef.urgent_when_json` (no nested
/// objects, arrays, regexes, or embedded expressions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PredicateScalar {
    Bool(bool),
    Integer(i64),
    String(String),
}

/// Declarative `[[triggers]]` entry in `cos.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TriggerDef {
    pub id: String,
    pub title: String,
    pub listener_kind: ListenerKind,
    pub event_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_key_field: Option<String>,
    pub dedupe_key_template: String,
    #[serde(default = "default_coalesce_window_ms")]
    pub coalesce_window_ms: u64,
    #[serde(default = "default_max_coalesce_items")]
    pub max_coalesce_items: u32,
    #[serde(default)]
    pub default_trust_class: TrustClass,
    #[serde(default = "default_untrusted_provenance")]
    pub default_provenance: CommitProvenance,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub urgent_when_json: BTreeMap<String, PredicateScalar>,
}

/// Loop instance cardinality within a single Scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoopCardinality {
    /// Episodic: one `cos.loop_run` per `(scope_id, loop_id, subject_key)`.
    PerSubjectKey,
    /// Standing: one `cos.loop_run` per `(scope_id, loop_id)`.
    SingletonPerScope,
}

/// Identity mode allowed for unattended `cos.toml` loops (`agent_self` only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActingMode {
    #[default]
    AgentSelf,
}

/// Context mode allowed for bounded `agent` steps (`clear` only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentContextMode {
    #[default]
    Clear,
}

/// Outbound draft review policy (`always_review` default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StagePolicy {
    #[default]
    AlwaysReview,
    AutoSchemaBounded,
}

/// Relative per-run budget converted into [`ScopeBudget`] at run start via
/// `deadline_ms = started_at_ms + ttl_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopBudget {
    pub tokens: i64,
    pub cost_micros: i64,
    pub steps: i64,
    pub agents: i64,
    pub global_repairs: i64,
    pub ttl_ms: i64,
    pub max_depth: i64,
}

impl LoopBudget {
    /// Converts this relative budget into a validated [`ScopeBudget`] anchored
    /// at `started_at_ms` (UTC epoch milliseconds).
    pub fn to_scope_budget(&self, started_at_ms: i64) -> Result<ScopeBudget, CosError> {
        if started_at_ms < 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "started_at_ms",
                format!("started_at_ms must be non-negative (got {started_at_ms})"),
            ));
        }
        self.validate_at("budget")?;
        let deadline_ms = started_at_ms.checked_add(self.ttl_ms).ok_or_else(|| {
            CosError::at(
                CosErrorCode::OutOfBounds,
                "budget.ttl_ms",
                "started_at_ms + ttl_ms overflows i64",
            )
        })?;
        let budget = ScopeBudget {
            tokens: self.tokens,
            cost_micros: self.cost_micros,
            steps: self.steps,
            agents: self.agents,
            global_repairs: self.global_repairs,
            deadline_ms,
            max_depth: self.max_depth,
        };
        budget
            .validate()
            .map_err(|msg| CosError::at(CosErrorCode::OutOfBounds, "budget", msg))?;
        Ok(budget)
    }

    fn validate_at(&self, prefix: &str) -> Result<(), CosError> {
        let probe = ScopeBudget {
            tokens: self.tokens,
            cost_micros: self.cost_micros,
            steps: self.steps,
            agents: self.agents,
            global_repairs: self.global_repairs,
            deadline_ms: self.ttl_ms,
            max_depth: self.max_depth,
        };
        probe
            .validate()
            .map_err(|msg| CosError::at(CosErrorCode::OutOfBounds, prefix, msg))?;
        if self.steps < 1 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                format!("{prefix}.steps"),
                format!("budget.steps must be >= 1 (got {})", self.steps),
            ));
        }
        if !(1..=MAX_BUDGET_TTL_MS).contains(&self.ttl_ms) {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                format!("{prefix}.ttl_ms"),
                format!(
                    "budget.ttl_ms must be in 1..={MAX_BUDGET_TTL_MS} (got {})",
                    self.ttl_ms
                ),
            ));
        }
        if !(0..=MAX_BUDGET_DEPTH).contains(&self.max_depth) {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                format!("{prefix}.max_depth"),
                format!(
                    "budget.max_depth must be in 0..={MAX_BUDGET_DEPTH} (got {})",
                    self.max_depth
                ),
            ));
        }
        Ok(())
    }
}

/// Declarative `[[loops]]` entry in `cos.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopDef {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub cardinality: LoopCardinality,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_runs_per_scope: Option<u32>,
    #[serde(default)]
    pub default_enabled: bool,
    pub entry: String,
    pub start_triggers: Vec<String>,
    #[serde(default)]
    pub acting_mode: ActingMode,
    pub max_iterations: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations_per_burst: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations_per_24h: Option<u32>,
    #[serde(default = "default_max_steps_per_iter")]
    pub max_steps_per_iter: u32,
    #[serde(default = "default_min_cooldown_ms")]
    pub min_cooldown_ms: u64,
    #[serde(default = "default_max_event_hops")]
    pub max_event_hops: u8,
    #[serde(default = "default_quiet_streak_pause_after")]
    pub quiet_streak_pause_after: u32,
    #[serde(default = "default_inactivity_pause_days")]
    pub inactivity_pause_days: u32,
    pub budget: LoopBudget,
    pub steps: Vec<LoopStep>,
}

impl LoopDef {
    /// Returns the configured `max_active_runs_per_scope`, or the cardinality
    /// default (`1` for `singleton_per_scope`, `32` for `per_subject_key`).
    pub fn effective_max_active_runs_per_scope(&self) -> u32 {
        self.max_active_runs_per_scope
            .unwrap_or(match self.cardinality {
                LoopCardinality::PerSubjectKey => DEFAULT_MAX_ACTIVE_RUNS_PER_SCOPE,
                LoopCardinality::SingletonPerScope => 1,
            })
    }
}

/// Zero-LLM read-only probe step (`kind = "probe"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbeStep {
    pub id: String,
    #[serde(default)]
    pub loop_header: bool,
    pub tool: String,
    pub door: DoorClass,
    pub timeout_ms: u64,
    #[serde(default)]
    pub allowed_next: Vec<String>,
    #[serde(default)]
    pub allow_done: bool,
}

/// Durable deferred-choice wait step (`kind = "wait"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitStep {
    pub id: String,
    #[serde(default)]
    pub loop_header: bool,
    pub matcher_trigger: String,
    pub timeout_ms: u64,
    pub on_event: String,
    pub on_timeout: String,
    #[serde(default)]
    pub allowed_next: Vec<String>,
    #[serde(default)]
    pub allow_done: bool,
}

/// Bounded read-only agent turn step (`kind = "agent"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentStep {
    pub id: String,
    #[serde(default)]
    pub loop_header: bool,
    #[serde(default)]
    pub context_mode: AgentContextMode,
    pub max_door: DoorClass,
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_target_tool: Option<String>,
    #[serde(default)]
    pub stage_policy: StagePolicy,
    pub timeout_ms: u64,
    #[serde(default)]
    pub allowed_next: Vec<String>,
    #[serde(default)]
    pub allow_done: bool,
}

/// Human-approved staged-draft execution step (`kind = "actuate_draft"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActuateDraftStep {
    pub id: String,
    #[serde(default)]
    pub loop_header: bool,
    pub requires_human_approval: bool,
    pub target_tool: String,
    pub execution_door: DoorClass,
    pub timeout_ms: u64,
    #[serde(default)]
    pub allowed_next: Vec<String>,
    #[serde(default)]
    pub allow_done: bool,
}

/// Tagged `[[loops.steps]]` entry. Common fields live on each variant struct
/// (rather than `#[serde(flatten)]`) so `deny_unknown_fields` stays strict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LoopStep {
    Probe(ProbeStep),
    Wait(WaitStep),
    Agent(AgentStep),
    ActuateDraft(ActuateDraftStep),
}

impl LoopStep {
    pub fn id(&self) -> &str {
        match self {
            Self::Probe(s) => &s.id,
            Self::Wait(s) => &s.id,
            Self::Agent(s) => &s.id,
            Self::ActuateDraft(s) => &s.id,
        }
    }

    pub fn loop_header(&self) -> bool {
        match self {
            Self::Probe(s) => s.loop_header,
            Self::Wait(s) => s.loop_header,
            Self::Agent(s) => s.loop_header,
            Self::ActuateDraft(s) => s.loop_header,
        }
    }

    pub fn timeout_ms(&self) -> u64 {
        match self {
            Self::Probe(s) => s.timeout_ms,
            Self::Wait(s) => s.timeout_ms,
            Self::Agent(s) => s.timeout_ms,
            Self::ActuateDraft(s) => s.timeout_ms,
        }
    }

    pub fn allowed_next(&self) -> &[String] {
        match self {
            Self::Probe(s) => &s.allowed_next,
            Self::Wait(s) => &s.allowed_next,
            Self::Agent(s) => &s.allowed_next,
            Self::ActuateDraft(s) => &s.allowed_next,
        }
    }

    pub fn allow_done(&self) -> bool {
        match self {
            Self::Probe(s) => s.allow_done,
            Self::Wait(s) => s.allow_done,
            Self::Agent(s) => s.allow_done,
            Self::ActuateDraft(s) => s.allow_done,
        }
    }

    pub const fn is_wait(&self) -> bool {
        matches!(self, Self::Wait(_))
    }

    pub const fn is_actuate_draft(&self) -> bool {
        matches!(self, Self::ActuateDraft(_))
    }
}

/// Validated `cos.toml` sidecar paired with server-derived trust metadata and
/// pre-computed reducible step graphs keyed by loop ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedCosManifest {
    pub manifest: CosManifest,
    pub provider_ring: TrustRing,
    pub discovery_status: DiscoveryStatus,
    pub provider_sha256: Option<String>,
    pub graphs: BTreeMap<String, ValidatedLoopGraph>,
}

const fn default_coalesce_window_ms() -> u64 {
    DEFAULT_COALESCE_WINDOW_MS
}
const fn default_max_coalesce_items() -> u32 {
    DEFAULT_MAX_COALESCE_ITEMS
}
const fn default_untrusted_provenance() -> CommitProvenance {
    CommitProvenance::UntrustedData
}
const fn default_max_steps_per_iter() -> u32 {
    DEFAULT_MAX_STEPS_PER_ITER
}
const fn default_min_cooldown_ms() -> u64 {
    DEFAULT_MIN_COOLDOWN_MS
}
const fn default_max_event_hops() -> u8 {
    DEFAULT_MAX_EVENT_HOPS
}
const fn default_quiet_streak_pause_after() -> u32 {
    DEFAULT_QUIET_STREAK_PAUSE_AFTER
}
const fn default_inactivity_pause_days() -> u32 {
    DEFAULT_INACTIVITY_PAUSE_DAYS
}

/// Returns `true` iff `id` matches `^[a-z][a-z0-9_]{0,31}$` and is not a
/// prototype-pollution segment.
pub fn is_valid_cos_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_ID_LEN
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
        && !is_proto_segment(id)
}

fn is_valid_dotted_ident(raw: &str, max_bytes: usize) -> bool {
    let b = raw.as_bytes();
    !b.is_empty()
        && b.len() <= max_bytes
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-' | b'.')
        })
        && !raw
            .split('.')
            .any(|seg| seg.is_empty() || is_proto_segment(seg))
}

fn is_valid_tool_name(name: &str) -> bool {
    is_valid_dotted_ident(name, MAX_TOOL_NAME_BYTES)
}

fn is_valid_event_kind(kind: &str) -> bool {
    is_valid_dotted_ident(kind, MAX_EVENT_KIND_BYTES)
}

fn validate_field_path(raw: &str, field: String) -> Result<(), CosError> {
    if raw.is_empty()
        || raw.len() > MAX_FIELD_PATH_BYTES
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || raw
            .split('.')
            .any(|seg| seg.is_empty() || is_proto_segment(seg))
    {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            format!("invalid dotted field path '{raw}'"),
        ));
    }
    Ok(())
}

fn validate_non_empty_text(raw: &str, max_bytes: usize, field: String) -> Result<(), CosError> {
    if raw.trim().is_empty() {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            "value must not be empty",
        ));
    }
    if raw.len() > max_bytes {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            field,
            format!(
                "value length {} exceeds maximum {max_bytes} bytes",
                raw.len()
            ),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            "value must not contain control characters",
        ));
    }
    Ok(())
}

fn validate_trigger_ref(
    raw: &str,
    provider: &str,
    local_triggers: &BTreeSet<&str>,
    field: String,
) -> Result<(), CosError> {
    let Some((pkg, trig_id)) = raw.split_once('.') else {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            format!("trigger reference '{raw}' must match '<provider>.<trigger_id>'"),
        ));
    };
    let pb = pkg.as_bytes();
    let pkg_ok = !pb.is_empty()
        && pb.len() <= 64
        && pb[0].is_ascii_lowercase()
        && pb
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        && !is_proto_segment(pkg);
    if !pkg_ok || !is_valid_cos_id(trig_id) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            format!("trigger reference '{raw}' must match '<provider>.<trigger_id>'"),
        ));
    }
    if pkg == provider && !local_triggers.contains(trig_id) {
        return Err(CosError::at(
            CosErrorCode::DanglingRef,
            field,
            format!("trigger '{raw}' is not declared in this manifest's [[triggers]]"),
        ));
    }
    Ok(())
}

/// Parses raw `cos.toml` text (`<= 64 KiB`) with strict `deny_unknown_fields`.
///
/// Call [`validate_cos_manifest`] (or [`parse_and_validate_cos_manifest`]) to
/// enforce trust-ring, bounds, policy, and reducible-graph invariants.
pub fn parse_cos_manifest_str(raw: &str) -> Result<CosManifest, CosError> {
    if raw.len() > MAX_COS_MANIFEST_BYTES {
        return Err(CosError::at(
            CosErrorCode::ManifestTooLarge,
            COS_MANIFEST_FILE,
            format!(
                "cos.toml ({} bytes) exceeds maximum {MAX_COS_MANIFEST_BYTES} bytes",
                raw.len()
            ),
        ));
    }
    toml::from_str::<CosManifest>(raw)
        .map_err(|err| CosError::at(CosErrorCode::ParseError, COS_MANIFEST_FILE, err.to_string()))
}

/// Parses and validates raw `cos.toml` text for a contributor at
/// server-assigned `provider_ring`, recording its lowercase SHA-256 digest.
pub fn parse_and_validate_cos_manifest(
    raw: &str,
    provider_ring: TrustRing,
    expected_provider: Option<&str>,
) -> Result<ValidatedCosManifest, CosError> {
    // Reject tainted/invalid rings before touching the TOML payload.
    let _ = discovery_status_for_ring(provider_ring)?;
    let manifest = parse_cos_manifest_str(raw)?;
    let mut validated = validate_cos_manifest(manifest, provider_ring, expected_provider)?;
    validated.provider_sha256 = Some(sha256_hex_bytes(raw.as_bytes()));
    Ok(validated)
}

/// Reads `<pkg_dir>/cos.toml` as a regular, non-symlink file (`<= 64 KiB`) and
/// validates it under server-assigned `provider_ring`.
///
/// Both `TrustRing::Ring3b` and symlinked `cos.toml` paths fail closed with
/// `E_TAINT_BLOCKED`.
pub fn read_and_validate_cos_manifest(
    pkg_dir: &Path,
    provider_ring: TrustRing,
    expected_provider: Option<&str>,
) -> Result<ValidatedCosManifest, CosError> {
    let _ = discovery_status_for_ring(provider_ring)?;
    let path = pkg_dir.join(COS_MANIFEST_FILE);
    let meta = fs::symlink_metadata(&path).map_err(|err| {
        CosError::at(
            CosErrorCode::Io,
            COS_MANIFEST_FILE,
            format!("failed to stat {}: {err}", path.display()),
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(CosError::at(
            CosErrorCode::TaintBlocked,
            COS_MANIFEST_FILE,
            "symlinked cos.toml sidecar is forbidden",
        ));
    }
    if !meta.file_type().is_file() {
        return Err(CosError::at(
            CosErrorCode::UnsafePath,
            COS_MANIFEST_FILE,
            "cos.toml sidecar must be a regular file",
        ));
    }
    if meta.len() > MAX_COS_MANIFEST_BYTES as u64 {
        return Err(CosError::at(
            CosErrorCode::ManifestTooLarge,
            COS_MANIFEST_FILE,
            format!(
                "cos.toml ({} bytes) exceeds maximum {MAX_COS_MANIFEST_BYTES} bytes",
                meta.len()
            ),
        ));
    }
    let file = File::open(&path).map_err(|err| {
        CosError::at(
            CosErrorCode::Io,
            COS_MANIFEST_FILE,
            format!("failed to open {}: {err}", path.display()),
        )
    })?;
    let fmeta = file.metadata().map_err(|err| {
        CosError::at(
            CosErrorCode::Io,
            COS_MANIFEST_FILE,
            format!("failed to inspect {}: {err}", path.display()),
        )
    })?;
    if !fmeta.file_type().is_file() {
        return Err(CosError::at(
            CosErrorCode::UnsafePath,
            COS_MANIFEST_FILE,
            "cos.toml sidecar must be a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != fmeta.dev() || meta.ino() != fmeta.ino() {
            return Err(CosError::at(
                CosErrorCode::TaintBlocked,
                COS_MANIFEST_FILE,
                "cos.toml changed between symlink check and open",
            ));
        }
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_COS_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|err| {
            CosError::at(
                CosErrorCode::Io,
                COS_MANIFEST_FILE,
                format!("failed to read {}: {err}", path.display()),
            )
        })?;
    if buf.len() > MAX_COS_MANIFEST_BYTES {
        return Err(CosError::at(
            CosErrorCode::ManifestTooLarge,
            COS_MANIFEST_FILE,
            format!("cos.toml exceeds maximum {MAX_COS_MANIFEST_BYTES} bytes"),
        ));
    }
    let raw = String::from_utf8(buf).map_err(|_| {
        CosError::at(
            CosErrorCode::ParseError,
            COS_MANIFEST_FILE,
            "cos.toml must be valid UTF-8",
        )
    })?;
    parse_and_validate_cos_manifest(&raw, provider_ring, expected_provider)
}

/// Validates a parsed [`CosManifest`] against trust-ring, bounds, safety, and
/// reducible-graph dominator rules.
pub fn validate_cos_manifest(
    manifest: CosManifest,
    provider_ring: TrustRing,
    expected_provider: Option<&str>,
) -> Result<ValidatedCosManifest, CosError> {
    let discovery_status = discovery_status_for_ring(provider_ring)?;
    if manifest.schema_version != COS_MANIFEST_SCHEMA_VERSION {
        return Err(CosError::at(
            CosErrorCode::UnsupportedVersion,
            "schema_version",
            format!(
                "unsupported cos.toml schema_version {} (expected {COS_MANIFEST_SCHEMA_VERSION})",
                manifest.schema_version
            ),
        ));
    }
    validate_package_name(
        &manifest.provider,
        provider_ring == TrustRing::Ring1a,
        false,
    )
    .map_err(|err| CosError::at(CosErrorCode::InvalidField, "provider", err.to_string()))?;
    if let Some(expected) = expected_provider {
        if manifest.provider != expected {
            return Err(CosError::at(
                CosErrorCode::ProviderMismatch,
                "provider",
                format!(
                    "manifest provider '{}' does not match owning package '{expected}'",
                    manifest.provider
                ),
            ));
        }
    }
    if manifest.triggers.len() > MAX_TRIGGERS_PER_MANIFEST {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            "triggers",
            format!(
                "too many [[triggers]] entries ({} > {MAX_TRIGGERS_PER_MANIFEST})",
                manifest.triggers.len()
            ),
        ));
    }
    if manifest.loops.len() > MAX_LOOPS_PER_MANIFEST {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            "loops",
            format!(
                "too many [[loops]] entries ({} > {MAX_LOOPS_PER_MANIFEST})",
                manifest.loops.len()
            ),
        ));
    }

    let mut local_triggers = BTreeSet::new();
    for (idx, trig) in manifest.triggers.iter().enumerate() {
        let prefix = format!("triggers[{idx}]");
        validate_trigger(trig, &prefix)?;
        if !local_triggers.insert(trig.id.as_str()) {
            return Err(CosError::at(
                CosErrorCode::DuplicateId,
                format!("{prefix}.id"),
                format!("duplicate trigger id '{}'", trig.id),
            ));
        }
    }

    let mut loop_ids = BTreeSet::new();
    let mut graphs = BTreeMap::new();
    for (idx, lp) in manifest.loops.iter().enumerate() {
        let prefix = format!("loops[{idx}]");
        if !is_valid_cos_id(&lp.id) {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                format!("{prefix}.id"),
                format!(
                    "invalid loop id '{}' (expected ^[a-z][a-z0-9_]{{0,31}}$)",
                    lp.id
                ),
            ));
        }
        if !loop_ids.insert(lp.id.as_str()) {
            return Err(CosError::at(
                CosErrorCode::DuplicateId,
                format!("{prefix}.id"),
                format!("duplicate loop id '{}'", lp.id),
            ));
        }
        let graph = validate_loop(lp, &manifest.provider, &local_triggers, &prefix)?;
        graphs.insert(lp.id.clone(), graph);
    }

    Ok(ValidatedCosManifest {
        manifest,
        provider_ring,
        discovery_status,
        provider_sha256: None,
        graphs,
    })
}

fn validate_trigger(trig: &TriggerDef, prefix: &str) -> Result<(), CosError> {
    if !is_valid_cos_id(&trig.id) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            format!("{prefix}.id"),
            format!(
                "invalid trigger id '{}' (expected ^[a-z][a-z0-9_]{{0,31}}$)",
                trig.id
            ),
        ));
    }
    validate_non_empty_text(&trig.title, MAX_TEXT_BYTES, format!("{prefix}.title"))?;
    validate_non_empty_text(
        &trig.dedupe_key_template,
        MAX_TEXT_BYTES,
        format!("{prefix}.dedupe_key_template"),
    )?;
    if trig.event_kinds.is_empty() || trig.event_kinds.len() > MAX_EVENT_KINDS_PER_TRIGGER {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.event_kinds"),
            format!(
                "event_kinds count must be in 1..={MAX_EVENT_KINDS_PER_TRIGGER} (got {})",
                trig.event_kinds.len()
            ),
        ));
    }
    let mut seen_kinds = BTreeSet::new();
    for kind in &trig.event_kinds {
        if !is_valid_event_kind(kind) {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                format!("{prefix}.event_kinds"),
                format!("invalid event kind '{kind}'"),
            ));
        }
        if !seen_kinds.insert(kind.as_str()) {
            return Err(CosError::at(
                CosErrorCode::DuplicateId,
                format!("{prefix}.event_kinds"),
                format!("duplicate event kind '{kind}'"),
            ));
        }
    }
    if trig.listener_kind == ListenerKind::Schedule {
        if trig.schedule.is_some() && trig.every_secs.is_some() {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                prefix,
                "schedule and every_secs are mutually exclusive",
            ));
        }
        if let Some(expr) = &trig.schedule {
            // Keep schedule opaque here; 5-field cron syntax is validated by packages/automations.
            validate_non_empty_text(expr, MAX_SCHEDULE_BYTES, format!("{prefix}.schedule"))?;
        }
        if let Some(secs) = trig.every_secs {
            if secs == 0 {
                return Err(CosError::at(
                    CosErrorCode::OutOfBounds,
                    format!("{prefix}.every_secs"),
                    "every_secs must be >= 1",
                ));
            }
        }
    } else if trig.schedule.is_some() || trig.every_secs.is_some() {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            prefix,
            "schedule and every_secs are only valid when listener_kind = \"schedule\"",
        ));
    }
    if let Some(sk) = &trig.subject_key_field {
        validate_field_path(sk, format!("{prefix}.subject_key_field"))?;
    }
    if trig.coalesce_window_ms > MAX_COALESCE_WINDOW_MS {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.coalesce_window_ms"),
            format!(
                "coalesce_window_ms must be <= {MAX_COALESCE_WINDOW_MS} (got {})",
                trig.coalesce_window_ms
            ),
        ));
    }
    if !(1..=MAX_COALESCE_ITEMS_CAP).contains(&trig.max_coalesce_items) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.max_coalesce_items"),
            format!(
                "max_coalesce_items must be in 1..={MAX_COALESCE_ITEMS_CAP} (got {})",
                trig.max_coalesce_items
            ),
        ));
    }
    if trig.default_provenance == CommitProvenance::Directive {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            format!("{prefix}.default_provenance"),
            "cos.toml triggers cannot default to 'directive' provenance (reserved for verified human callers)",
        ));
    }
    if trig.urgent_when_json.len() > MAX_URGENT_PREDICATES {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.urgent_when_json"),
            format!(
                "urgent_when_json has {} entries (max {MAX_URGENT_PREDICATES})",
                trig.urgent_when_json.len()
            ),
        ));
    }
    for (k, v) in &trig.urgent_when_json {
        validate_field_path(k, format!("{prefix}.urgent_when_json"))?;
        if let PredicateScalar::String(s) = v {
            if s.len() > MAX_TEXT_BYTES || s.chars().any(char::is_control) {
                return Err(CosError::at(
                    CosErrorCode::InvalidField,
                    format!("{prefix}.urgent_when_json.{k}"),
                    format!("predicate string must be <= {MAX_TEXT_BYTES} bytes without control characters"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_loop(
    lp: &LoopDef,
    provider: &str,
    local_triggers: &BTreeSet<&str>,
    prefix: &str,
) -> Result<ValidatedLoopGraph, CosError> {
    validate_non_empty_text(&lp.title, MAX_TEXT_BYTES, format!("{prefix}.title"))?;
    if !lp.description.is_empty() {
        validate_non_empty_text(
            &lp.description,
            MAX_DESCRIPTION_BYTES,
            format!("{prefix}.description"),
        )?;
    }
    if lp.default_enabled {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            format!("{prefix}.default_enabled"),
            "contributed cos.toml loops must set default_enabled = false (opt-in per Scope)",
        ));
    }
    let max_active = lp.effective_max_active_runs_per_scope();
    match lp.cardinality {
        LoopCardinality::PerSubjectKey => {
            if !(1..=MAX_ACTIVE_RUNS_PER_SCOPE_CAP).contains(&max_active) {
                return Err(CosError::at(
                    CosErrorCode::OutOfBounds,
                    format!("{prefix}.max_active_runs_per_scope"),
                    format!(
                        "max_active_runs_per_scope must be in 1..={MAX_ACTIVE_RUNS_PER_SCOPE_CAP} (got {max_active})"
                    ),
                ));
            }
            if lp.max_iterations_per_burst.is_some() || lp.max_iterations_per_24h.is_some() {
                return Err(CosError::at(
                    CosErrorCode::InvalidField,
                    prefix,
                    "max_iterations_per_burst and max_iterations_per_24h apply only to singleton_per_scope loops",
                ));
            }
        }
        LoopCardinality::SingletonPerScope => {
            if max_active != 1 {
                return Err(CosError::at(
                    CosErrorCode::OutOfBounds,
                    format!("{prefix}.max_active_runs_per_scope"),
                    format!(
                        "singleton_per_scope loops require max_active_runs_per_scope = 1 (got {max_active})"
                    ),
                ));
            }
            if let Some(burst) = lp.max_iterations_per_burst {
                if !(1..=MAX_ITERATIONS_PER_BURST_CAP).contains(&burst) {
                    return Err(CosError::at(
                        CosErrorCode::OutOfBounds,
                        format!("{prefix}.max_iterations_per_burst"),
                        format!(
                            "max_iterations_per_burst must be in 1..={MAX_ITERATIONS_PER_BURST_CAP} (got {burst})"
                        ),
                    ));
                }
            }
            if let Some(daily) = lp.max_iterations_per_24h {
                if !(1..=MAX_ITERATIONS_PER_24H_CAP).contains(&daily) {
                    return Err(CosError::at(
                        CosErrorCode::OutOfBounds,
                        format!("{prefix}.max_iterations_per_24h"),
                        format!(
                            "max_iterations_per_24h must be in 1..={MAX_ITERATIONS_PER_24H_CAP} (got {daily})"
                        ),
                    ));
                }
            }
        }
    }
    if !(1..=MAX_ITERATIONS_CAP).contains(&lp.max_iterations) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.max_iterations"),
            format!(
                "max_iterations must be in 1..={MAX_ITERATIONS_CAP} (got {})",
                lp.max_iterations
            ),
        ));
    }
    if !(1..=MAX_STEPS_PER_ITER_CAP).contains(&lp.max_steps_per_iter) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.max_steps_per_iter"),
            format!(
                "max_steps_per_iter must be in 1..={MAX_STEPS_PER_ITER_CAP} (got {})",
                lp.max_steps_per_iter
            ),
        ));
    }
    if !(MIN_COOLDOWN_FLOOR_MS..=MAX_DURATION_MS).contains(&lp.min_cooldown_ms) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.min_cooldown_ms"),
            format!(
                "min_cooldown_ms must be in {MIN_COOLDOWN_FLOOR_MS}..={MAX_DURATION_MS} (got {})",
                lp.min_cooldown_ms
            ),
        ));
    }
    if !(1..=MAX_EVENT_HOPS_CAP).contains(&lp.max_event_hops) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.max_event_hops"),
            format!(
                "max_event_hops must be in 1..={MAX_EVENT_HOPS_CAP} (got {})",
                lp.max_event_hops
            ),
        ));
    }
    if !(1..=MAX_QUIET_STREAK_PAUSE_AFTER).contains(&lp.quiet_streak_pause_after) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.quiet_streak_pause_after"),
            format!(
                "quiet_streak_pause_after must be in 1..={MAX_QUIET_STREAK_PAUSE_AFTER} (got {})",
                lp.quiet_streak_pause_after
            ),
        ));
    }
    if !(1..=MAX_INACTIVITY_PAUSE_DAYS).contains(&lp.inactivity_pause_days) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.inactivity_pause_days"),
            format!(
                "inactivity_pause_days must be in 1..={MAX_INACTIVITY_PAUSE_DAYS} (got {})",
                lp.inactivity_pause_days
            ),
        ));
    }
    if lp.start_triggers.is_empty() || lp.start_triggers.len() > MAX_START_TRIGGERS_PER_LOOP {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.start_triggers"),
            format!(
                "start_triggers count must be in 1..={MAX_START_TRIGGERS_PER_LOOP} (got {})",
                lp.start_triggers.len()
            ),
        ));
    }
    let mut seen_start = BTreeSet::new();
    for tref in &lp.start_triggers {
        validate_trigger_ref(
            tref,
            provider,
            local_triggers,
            format!("{prefix}.start_triggers"),
        )?;
        if !seen_start.insert(tref.as_str()) {
            return Err(CosError::at(
                CosErrorCode::DuplicateId,
                format!("{prefix}.start_triggers"),
                format!("duplicate start trigger '{tref}'"),
            ));
        }
    }
    lp.budget.validate_at(&format!("{prefix}.budget"))?;

    let graph = validate_loop_graph(lp, prefix)?;
    for (sidx, step) in lp.steps.iter().enumerate() {
        validate_step_policy(
            step,
            provider,
            local_triggers,
            &format!("{prefix}.steps[{sidx}]"),
        )?;
    }
    Ok(graph)
}

fn validate_step_policy(
    step: &LoopStep,
    provider: &str,
    local_triggers: &BTreeSet<&str>,
    prefix: &str,
) -> Result<(), CosError> {
    let timeout_ms = step.timeout_ms();
    if !(1..=MAX_DURATION_MS).contains(&timeout_ms) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.timeout_ms"),
            format!("timeout_ms must be in 1..={MAX_DURATION_MS} (got {timeout_ms})"),
        ));
    }
    match step {
        LoopStep::Probe(p) => {
            if !is_valid_tool_name(&p.tool) {
                return Err(CosError::at(
                    CosErrorCode::InvalidField,
                    format!("{prefix}.tool"),
                    format!("invalid probe tool name '{}'", p.tool),
                ));
            }
            if p.door != DoorClass::Read {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    format!("{prefix}.door"),
                    format!(
                        "probe step '{}' must set door = \"read\" (got \"{}\")",
                        p.id,
                        p.door.as_str()
                    ),
                ));
            }
        }
        LoopStep::Wait(w) => {
            validate_trigger_ref(
                &w.matcher_trigger,
                provider,
                local_triggers,
                format!("{prefix}.matcher_trigger"),
            )?;
            for (name, target) in [("on_event", &w.on_event), ("on_timeout", &w.on_timeout)] {
                if !w.allowed_next.iter().any(|next| next == target) {
                    return Err(CosError::at(
                        CosErrorCode::DanglingRef,
                        format!("{prefix}.{name}"),
                        format!(
                            "wait step '{}' {name} target '{target}' must appear in allowed_next",
                            w.id
                        ),
                    ));
                }
            }
        }
        LoopStep::Agent(a) => {
            if a.max_door != DoorClass::Read {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    format!("{prefix}.max_door"),
                    format!(
                        "agent step '{}' must set max_door = \"read\" (got \"{}\")",
                        a.id,
                        a.max_door.as_str()
                    ),
                ));
            }
            if a.allowed_tools.is_empty() || a.allowed_tools.len() > MAX_ALLOWED_TOOLS_PER_STEP {
                return Err(CosError::at(
                    CosErrorCode::OutOfBounds,
                    format!("{prefix}.allowed_tools"),
                    format!(
                        "allowed_tools count must be in 1..={MAX_ALLOWED_TOOLS_PER_STEP} (got {})",
                        a.allowed_tools.len()
                    ),
                ));
            }
            if let Some(target) = &a.stage_target_tool {
                if !is_valid_tool_name(target) {
                    return Err(CosError::at(
                        CosErrorCode::InvalidField,
                        format!("{prefix}.stage_target_tool"),
                        format!("invalid stage_target_tool '{target}'"),
                    ));
                }
            }
            let mut seen_tools = BTreeSet::new();
            for tool in &a.allowed_tools {
                if !is_valid_tool_name(tool) {
                    return Err(CosError::at(
                        CosErrorCode::InvalidField,
                        format!("{prefix}.allowed_tools"),
                        format!("invalid tool name '{tool}'"),
                    ));
                }
                if !seen_tools.insert(tool.as_str()) {
                    return Err(CosError::at(
                        CosErrorCode::DuplicateId,
                        format!("{prefix}.allowed_tools"),
                        format!("duplicate tool '{tool}' in allowed_tools"),
                    ));
                }
                if DENIED_AGENT_STEP_TOOLS.contains(&tool.as_str()) {
                    return Err(CosError::at(
                        CosErrorCode::PolicyViolation,
                        format!("{prefix}.allowed_tools"),
                        format!("agent step '{}' cannot allow denied tool '{tool}'", a.id),
                    ));
                }
                if a.stage_target_tool.as_deref() == Some(tool.as_str()) {
                    return Err(CosError::at(
                        CosErrorCode::PolicyViolation,
                        format!("{prefix}.allowed_tools"),
                        format!(
                            "agent step '{}' cannot expose stage_target_tool '{tool}' directly in allowed_tools",
                            a.id
                        ),
                    ));
                }
            }
        }
        LoopStep::ActuateDraft(d) => {
            if !d.requires_human_approval {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    format!("{prefix}.requires_human_approval"),
                    format!(
                        "actuate_draft step '{}' must set requires_human_approval = true",
                        d.id
                    ),
                ));
            }
            if d.execution_door != DoorClass::OneWay {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    format!("{prefix}.execution_door"),
                    format!(
                        "actuate_draft step '{}' must set execution_door = \"one_way\" (got \"{}\")",
                        d.id,
                        d.execution_door.as_str()
                    ),
                ));
            }
            if !is_valid_tool_name(&d.target_tool) {
                return Err(CosError::at(
                    CosErrorCode::InvalidField,
                    format!("{prefix}.target_tool"),
                    format!("invalid target_tool '{}'", d.target_tool),
                ));
            }
        }
    }
    Ok(())
}
