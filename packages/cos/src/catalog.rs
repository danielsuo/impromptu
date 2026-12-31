//! Idempotent `cos.toml` Catalog Reconciler and atomic zero-dangling-trigger
//! disable/startup pause sweep over [`StoreBackend`].

use crate::contributor::{ContributorDiscoveryReport, DiscoveredContributor};
use crate::event::validate_key;
use crate::graph::{validate_loop_graph, ValidatedLoopGraph};
use crate::manifest::{
    read_and_validate_cos_manifest, CosManifest, DiscoveryStatus, LoopBudget, LoopCardinality,
    LoopDef, LoopStep, StagePolicy, TriggerDef, ValidatedCosManifest,
};
use crate::tables::{
    cos_timers_spec, map_commit_err, table_version_pre, try_read_armed_timers, TimerStatus,
};
use crate::{
    CosError, CosErrorCode, COS_MANAGED_CONFIG_KEY, COS_MANIFEST_FILE, COS_NAMESPACE,
    DEFAULT_CAS_RETRIES, DEFAULT_MAX_CONSECUTIVE_ERRORS, EDGE_KIND_USES_TRIGGER,
    ID_PREFIX_LOOP_DEF, ID_PREFIX_TRIGGER_DEF, MAX_ACTIVE_RUNS_PER_SCOPE_CAP, MAX_DURATION_MS,
    MAX_ITERATIONS_PER_24H_CAP, MAX_TEXT_BYTES, MIN_COOLDOWN_FLOOR_MS, NODE_KIND_LOOP_BINDING,
    NODE_KIND_LOOP_DEF, NODE_KIND_LOOP_RUN, NODE_KIND_TRIGGER_DEF, SCOPE_POLICY_PREFIX,
    STATUS_PAUSED, TABLE_COS_TIMERS, TAG_COS_MANAGED, TAG_PREFIX_COS_CARDINALITY,
    TAG_PREFIX_COS_PKG, TAG_PREFIX_COS_RING, TAG_PREFIX_STATUS, TAG_STATUS_PAUSED,
};
use impromptu_core::pkg::{has_proto_key, is_lower_sha256_hex, TrustRing};
use impromptu_core::state::{
    is_human_principal, CommitError, CommitMeta, CommitOp, CommitProvenance, Edge, Handle, Node,
    Precondition, StoreBackend, StoreRead, StoreReadResult,
};
use impromptu_core::types::TrustClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

const HUMAN_ONLY_DEF_FIELDS: &[&str] = &["approved_by", "approved_sha256"];
pub(crate) const FIELD_PENDING_UPGRADE_DIFF: &str = "pending_upgrade_diff";
const STATUS_ACTIVE: &str = "active";
const ACTIVE_RUN_STATUSES: &[&str] = &[
    "ready",
    "running",
    "sleeping",
    "waiting_event",
    "paused_human",
];

/// Lifecycle `status:` tag values on `cos.loop_def` and `cos.trigger_def`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogStatus {
    Available,
    PendingApproval,
    ProviderDisabled,
    Retired,
}

impl CatalogStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::PendingApproval => "pending_approval",
            Self::ProviderDisabled => "provider_disabled",
            Self::Retired => "retired",
        }
    }

    pub fn tag(self) -> String {
        format!("{TAG_PREFIX_STATUS}{}", self.as_str())
    }
}

/// Deterministic `sleep_reason` stamped on paused `cos:managed` triggers and
/// `cos_timers` rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerSleepReason {
    CosDisabled,
    ProviderDisabled,
    ProviderInvalid,
    PendingApproval,
    Retired,
}

impl TriggerSleepReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CosDisabled => "cos_disabled",
            Self::ProviderDisabled => "provider_disabled",
            Self::ProviderInvalid => "provider_invalid",
            Self::PendingApproval => "pending_approval",
            Self::Retired => "retired",
        }
    }
}

/// Metadata stored at `body.spec.source_config.cos_managed` on every
/// `cos:managed` `cron_trigger` node (zero dependency on `impromptu_automations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CosManagedTriggerMeta {
    pub owner: String,
    pub provider_pkg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep_reason: Option<TriggerSleepReason>,
    pub require_consumer: String,
}

impl CosManagedTriggerMeta {
    pub fn new(provider_pkg: impl Into<String>) -> Self {
        Self {
            owner: COS_NAMESPACE.to_string(),
            provider_pkg: provider_pkg.into(),
            binding_id: None,
            trigger_id: None,
            sleep_reason: None,
            require_consumer: COS_NAMESPACE.to_string(),
        }
    }
}

/// Host-supplied description of one installed or compiled-in package inspected
/// by [`reconcile_catalog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributorSource {
    pub name: String,
    pub version: String,
    pub ring: TrustRing,
    /// On-disk package root containing an optional `cos.toml` sidecar. When
    /// `None` (e.g. a compiled-in builtin without a local directory), an
    /// enabled contributor stays active for the pause sweep without retiring
    /// existing catalog entries.
    pub pkg_dir: Option<PathBuf>,
    pub enabled: bool,
    /// Optional host-verified lowercase SHA-256 seal for `cos.toml`.
    pub expected_cos_sha256: Option<String>,
    /// Optional host-level package seal/verification failure; isolates this
    /// contributor fail-closed without blocking healthy contributors.
    pub verification_error: Option<String>,
}

/// Structured per-contributor failure emitted by [`reconcile_catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileDiagnostic {
    pub provider_pkg: String,
    pub error: CosError,
}

/// Input policy for [`sweep_managed_triggers`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CosSweepState {
    pub cos_enabled: bool,
    pub enabled_providers: BTreeSet<String>,
    pub invalid_providers: BTreeSet<String>,
    pub paused_bindings: BTreeMap<String, TriggerSleepReason>,
    /// Run IDs belonging to drifted (`pending_approval`) or retired loops whose
    /// armed one-shot `cos_timers` must pause even while the provider stays enabled.
    pub paused_runs: BTreeMap<String, TriggerSleepReason>,
    pub retired_triggers: BTreeSet<String>,
}

impl CosSweepState {
    pub fn cos_disabled() -> Self {
        Self::default()
    }
}

/// Summary of one [`sweep_managed_triggers`] execution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepReport {
    pub paused_triggers: Vec<String>,
    pub already_paused_triggers: usize,
    pub active_triggers_kept: usize,
    pub paused_timers: usize,
    pub writes_performed: usize,
}

/// Deterministic classification explaining why a manifest upgrade requires (or
/// does not require) explicit owner re-approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeBlockReason {
    None,
    InitialApproval,
    RingShaChanged,
    ToolWidening,
    ManifestWidening,
}

impl UpgradeBlockReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::InitialApproval => "initial_approval",
            Self::RingShaChanged => "ring_sha_changed",
            Self::ToolWidening => "tool_widening",
            Self::ManifestWidening => "manifest_widening",
        }
    }
}

/// Deterministic, sorted structural diff between a contributor's prior
/// (last-approved or previously reconciled) manifest and a candidate manifest.
///
/// Persisted at `body.pending_upgrade_diff` on `status:pending_approval`
/// `cos.loop_def` / `cos.trigger_def` nodes and surfaced to the CoS cockpit
/// until an owner approves `candidate_sha256`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosManifestUpgradeDiff {
    pub provider_pkg: String,
    pub provider_ring: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_sha256: Option<String>,
    pub candidate_sha256: String,
    pub added_loops: Vec<String>,
    pub removed_loops: Vec<String>,
    pub added_triggers: Vec<String>,
    pub removed_triggers: Vec<String>,
    pub added_tools: Vec<String>,
    pub removed_tools: Vec<String>,
    pub widened_event_kinds: Vec<String>,
    pub budget_raised: bool,
    pub tool_widened: bool,
    pub requires_approval: bool,
    pub reason: UpgradeBlockReason,
}

/// Request for owner/human `Directive` approval of a contributor's exact
/// `provider_sha256` digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveManifestUpgradeReq {
    pub caller_principal: String,
    pub provenance: CommitProvenance,
    pub provider_pkg: String,
    pub expected_sha256: String,
    #[serde(default)]
    pub approve_bindings: bool,
}

/// Summary returned by [`approve_manifest_upgrade`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApproveManifestUpgradeReport {
    pub approved_loops: usize,
    pub approved_triggers: usize,
    pub approved_bindings: usize,
    pub store_seq: u64,
}

/// Summary of one [`reconcile_catalog`] execution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub upserted_loops: usize,
    pub upserted_triggers: usize,
    pub retired_loops: usize,
    pub retired_triggers: usize,
    pub disabled_loops: usize,
    pub disabled_triggers: usize,
    pub drifted_bindings: usize,
    pub paused_runs: usize,
    pub upserted_edges: usize,
    pub deleted_edges: usize,
    pub unchanged_nodes: usize,
    pub writes_performed: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upgrade_diffs: Vec<CosManifestUpgradeDiff>,
    pub diagnostics: Vec<ReconcileDiagnostic>,
    pub sweep: SweepReport,
}

/// Owner-protected per-Scope CoS policy slice stored at
/// `policy:scope:<scope_id>:cos`.
///
/// Parsed strictly (`deny_unknown_fields`, fail-closed on malformed JSON or
/// out-of-bounds values) and intersected monotonically with loop/host limits so
/// a Scope can tighten cadence/caps but never widen past host defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosScopePolicy {
    #[serde(default)]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    /// Optional per-Scope cooldown floor (ms); intersected via `max`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cooldown_ms: Option<u64>,
    /// Optional per-Scope cap on active runs per loop; intersected via `min`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_runs_per_loop: Option<u32>,
    /// Optional per-Scope cap on rolling 24h iterations; intersected via `min`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations_per_24h: Option<u32>,
    /// Optional per-Scope cap on consecutive step errors before `circuit_open`;
    /// intersected via `min` with [`DEFAULT_MAX_CONSECUTIVE_ERRORS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_consecutive_errors: Option<u32>,
    /// Optional `scope_id` echo; when present it must match the node's Scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
}

impl CosScopePolicy {
    /// Validates bounds and optional `scope_id` consistency, failing closed with
    /// [`CosErrorCode::PolicyViolation`].
    pub fn validate(&self, expected_scope_id: &str, field: &str) -> Result<(), CosError> {
        if let Some(ref sid) = self.scope_id {
            if sid != expected_scope_id {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    field,
                    format!(
                        "policy scope_id '{sid}' does not match expected '{expected_scope_id}'"
                    ),
                ));
            }
        }
        if let Some(ref reason) = self.pause_reason {
            if reason.len() > MAX_TEXT_BYTES || reason.chars().any(char::is_control) {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    field,
                    format!("pause_reason must be <= {MAX_TEXT_BYTES} bytes without control chars"),
                ));
            }
        }
        if let Some(cd) = self.min_cooldown_ms {
            if !(1..=MAX_DURATION_MS).contains(&cd) {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    field,
                    format!("min_cooldown_ms must be in 1..={MAX_DURATION_MS} (got {cd})"),
                ));
            }
        }
        if let Some(max_runs) = self.max_active_runs_per_loop {
            if max_runs > MAX_ACTIVE_RUNS_PER_SCOPE_CAP {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    field,
                    format!(
                        "max_active_runs_per_loop must be <= {MAX_ACTIVE_RUNS_PER_SCOPE_CAP} (got {max_runs})"
                    ),
                ));
            }
        }
        if let Some(max_24h) = self.max_iterations_per_24h {
            if !(1..=MAX_ITERATIONS_PER_24H_CAP).contains(&max_24h) {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    field,
                    format!(
                        "max_iterations_per_24h must be in 1..={MAX_ITERATIONS_PER_24H_CAP} (got {max_24h})"
                    ),
                ));
            }
        }
        if let Some(max_err) = self.max_consecutive_errors {
            if !(1..=DEFAULT_MAX_CONSECUTIVE_ERRORS).contains(&max_err) {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    field,
                    format!(
                        "max_consecutive_errors must be in 1..={DEFAULT_MAX_CONSECUTIVE_ERRORS} (got {max_err})"
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Tighten-only effective back-edge cooldown floor (ms).
    pub fn effective_min_cooldown_ms(&self, loop_min_ms: u64) -> u64 {
        loop_min_ms
            .max(MIN_COOLDOWN_FLOOR_MS)
            .max(self.min_cooldown_ms.unwrap_or(0))
            .min(MAX_DURATION_MS)
    }

    /// Tighten-only effective active-run cap for a loop in this Scope.
    pub fn effective_max_active_runs(&self, loop_max: u32) -> u32 {
        match self.max_active_runs_per_loop {
            Some(cap) => loop_max.min(cap),
            None => loop_max,
        }
    }

    /// Tighten-only effective rolling 24-hour iteration cap.
    pub fn effective_max_iterations_per_24h(&self, loop_max: Option<u32>) -> Option<u32> {
        match (loop_max, self.max_iterations_per_24h) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Tighten-only effective consecutive-error limit before `circuit_open`.
    pub fn effective_max_consecutive_errors(&self, host_max: u32) -> u32 {
        let base = host_max.clamp(1, DEFAULT_MAX_CONSECUTIVE_ERRORS);
        match self.max_consecutive_errors {
            Some(cap) => base.min(cap.max(1)),
            None => base,
        }
    }
}

/// Version-pinned snapshot of `policy:scope:<scope_id>:cos` for CAS-fenced
/// loop claims and transitions (`version == 0` when absent or deleted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CosScopePolicySnapshot {
    pub node_id: String,
    pub version: u64,
    pub policy: CosScopePolicy,
}

impl CosScopePolicySnapshot {
    /// Returns the `Precondition::NodeVersion` pinning this policy snapshot.
    pub fn precondition(&self) -> Precondition {
        Precondition::NodeVersion {
            id: self.node_id.clone(),
            expected: self.version,
        }
    }
}

/// Formats the canonical owner-protected CoS policy node ID
/// `policy:scope:<scope_id>:cos`.
pub fn cos_scope_policy_node_id(scope_id: &str) -> Result<String, CosError> {
    validate_key(scope_id, "scope_id")?;
    if scope_id.chars().any(char::is_whitespace) || scope_id.contains(':') {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            "scope_id",
            "scope_id must not contain whitespace or ':'",
        ));
    }
    Ok(format!("{SCOPE_POLICY_PREFIX}{scope_id}:{COS_NAMESPACE}"))
}

/// Reads and strictly parses `policy:scope:<scope_id>:cos`.
///
/// Returns the safe default policy (`paused = false`, `version = 0`) when the
/// node is absent or deleted, and fails closed (`Err`) on read errors,
/// prototype keys, unknown fields, wrong types, or out-of-bounds values.
pub fn read_cos_scope_policy(
    store: &dyn StoreBackend,
    scope_id: &str,
) -> Result<CosScopePolicySnapshot, CosError> {
    let node_id = cos_scope_policy_node_id(scope_id)?;
    let Some(node) = read_live_node(store, &node_id)? else {
        return Ok(CosScopePolicySnapshot {
            node_id,
            version: 0,
            policy: CosScopePolicy::default(),
        });
    };
    if !node.body.is_object() || has_proto_key(&node.body, 0) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            node_id,
            "policy node body must be a JSON object without prototype keys",
        ));
    }
    let policy: CosScopePolicy = serde_json::from_value(node.body.clone()).map_err(|err| {
        CosError::at(
            CosErrorCode::PolicyViolation,
            &node_id,
            format!("malformed CoS scope policy: {err}"),
        )
    })?;
    policy.validate(scope_id, &node_id)?;
    Ok(CosScopePolicySnapshot {
        node_id,
        version: node.version,
        policy,
    })
}

/// Reads CoS's own owner-protected per-Scope policy slice
/// (`policy:scope:<scope_id>:cos`) and returns whether `paused` is `true`.
///
/// Returns `Ok(false)` when the node is absent or deleted, and fails closed
/// (`Err`) when the policy node is malformed.
pub fn is_cos_scope_paused(store: &dyn StoreBackend, scope_id: &str) -> Result<bool, CosError> {
    Ok(read_cos_scope_policy(store, scope_id)?.policy.paused)
}

pub(crate) fn read_live_node(store: &dyn StoreBackend, id: &str) -> Result<Option<Node>, CosError> {
    match store
        .read(StoreRead::Node { id: id.to_string() })
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, id, msg))?
    {
        StoreReadResult::Node(n) => Ok(n.filter(|node| !node.deleted)),
        _ => Err(CosError::at(
            CosErrorCode::StoreError,
            id,
            "unexpected StoreReadResult for Node",
        )),
    }
}

fn parse_trust_ring(raw: &str) -> Option<TrustRing> {
    match raw {
        "ring0" => Some(TrustRing::Ring0),
        "ring1a" => Some(TrustRing::Ring1a),
        "ring1b" => Some(TrustRing::Ring1b),
        "ring2" => Some(TrustRing::Ring2),
        "ring3a" => Some(TrustRing::Ring3a),
        "ring3b" => Some(TrustRing::Ring3b),
        _ => None,
    }
}

/// Decoded, graph-validated `cos.loop_def` catalog node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedLoopDef {
    pub node_id: String,
    pub provider_pkg: String,
    pub provider_ring: Option<TrustRing>,
    pub provider_sha256: String,
    pub status: CatalogStatus,
    pub def: LoopDef,
    pub graph: ValidatedLoopGraph,
}

pub(crate) fn decode_loop_def_node(node: &Node) -> Result<LoadedLoopDef, CosError> {
    let Some(mut map) = node.body.as_object().cloned() else {
        return Err(CosError::at(
            CosErrorCode::ParseError,
            &node.id,
            "cos.loop_def body must be a JSON object",
        ));
    };
    let provider_pkg = map
        .remove("provider_pkg")
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| {
            CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                "cos.loop_def missing string provider_pkg",
            )
        })?;
    let provider_sha256 = map
        .remove("provider_sha256")
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| {
            CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                "cos.loop_def missing string provider_sha256",
            )
        })?;
    let provider_ring = map
        .remove("provider_ring")
        .and_then(|v| v.as_str().and_then(parse_trust_ring));
    map.remove("provider_version");
    map.remove(FIELD_PENDING_UPGRADE_DIFF);
    for &field in HUMAN_ONLY_DEF_FIELDS {
        map.remove(field);
    }
    let def: LoopDef = serde_json::from_value(Value::Object(map)).map_err(|err| {
        CosError::at(
            CosErrorCode::ParseError,
            &node.id,
            format!("invalid cos.loop_def body: {err}"),
        )
    })?;
    let graph = validate_loop_graph(&def, &node.id)?;
    let statuses = current_status_values(node);
    let status = match statuses.as_slice() {
        [s] if s == CatalogStatus::Available.as_str() => CatalogStatus::Available,
        [s] if s == CatalogStatus::PendingApproval.as_str() => CatalogStatus::PendingApproval,
        [s] if s == CatalogStatus::ProviderDisabled.as_str() => CatalogStatus::ProviderDisabled,
        [s] if s == CatalogStatus::Retired.as_str() => CatalogStatus::Retired,
        _ => {
            return Err(CosError::at(
                CosErrorCode::InvalidState,
                &node.id,
                format!("cos.loop_def has unexpected status tags: {statuses:?}"),
            ));
        }
    };
    Ok(LoadedLoopDef {
        node_id: node.id.clone(),
        provider_pkg,
        provider_ring,
        provider_sha256,
        status,
        def,
        graph,
    })
}

pub(crate) fn request_meta() -> CommitMeta {
    CommitMeta {
        provenance: Some(CommitProvenance::Request),
        ..CommitMeta::default()
    }
}

pub(crate) fn read_nodes_by_tag(store: &dyn StoreBackend, tag: &str) -> Result<Vec<Node>, CosError> {
    let mut nodes = match store
        .read(StoreRead::Nodes {
            owner: None,
            tags: vec![tag.to_string()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: None,
        })
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, tag, msg))?
    {
        StoreReadResult::Nodes(ns) => ns,
        _ => {
            return Err(CosError::at(
                CosErrorCode::StoreError,
                tag,
                "unexpected StoreReadResult for Nodes",
            ));
        }
    };
    nodes.retain(|n| !n.deleted);
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(nodes)
}

pub(crate) fn read_outgoing_edges(
    store: &dyn StoreBackend,
    src: &str,
    kind: &str,
) -> Result<Vec<Edge>, CosError> {
    match store
        .read(StoreRead::Edges {
            src: Some(src.to_string()),
            dst: None,
            kind: Some(kind.to_string()),
        })
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, src, msg))?
    {
        StoreReadResult::Edges(es) => Ok(es),
        _ => Err(CosError::at(
            CosErrorCode::StoreError,
            src,
            "unexpected StoreReadResult for Edges",
        )),
    }
}

fn normalized_tag_set(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

pub(crate) fn current_status_values(node: &Node) -> Vec<String> {
    let mut out: Vec<String> = node
        .tags
        .iter()
        .filter_map(|t| {
            let low = t.trim().to_ascii_lowercase();
            low.strip_prefix(TAG_PREFIX_STATUS).map(str::to_string)
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

pub(crate) fn has_exact_status(node: &Node, want: &str) -> bool {
    let vals = current_status_values(node);
    vals.len() == 1 && vals[0] == want
}

pub(crate) fn append_status_tag_ops(
    node: &Node,
    want_status: &str,
    actor: &str,
    ops: &mut Vec<CommitOp>,
) {
    let want_tag = format!("{TAG_PREFIX_STATUS}{want_status}");
    let mut remove = Vec::new();
    let mut has_want = false;
    for tag in &node.tags {
        let low = tag.trim().to_ascii_lowercase();
        if low.starts_with(TAG_PREFIX_STATUS) {
            if low == want_tag {
                has_want = true;
            } else if !remove.contains(&low) {
                remove.push(low);
            }
        }
    }
    if !remove.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: remove,
            actor: actor.to_string(),
        });
    }
    if !has_want {
        ops.push(CommitOp::AddTags {
            id: node.id.clone(),
            tags: vec![want_tag],
            actor: actor.to_string(),
        });
    }
}

fn node_pkg_tag(node: &Node) -> Option<String> {
    let mut found: Option<String> = None;
    for tag in &node.tags {
        let low = tag.trim().to_ascii_lowercase();
        if let Some(pkg) = low.strip_prefix(TAG_PREFIX_COS_PKG) {
            if pkg.is_empty() {
                return None;
            }
            if let Some(ref prev) = found {
                if prev != pkg {
                    return None;
                }
            } else {
                found = Some(pkg.to_string());
            }
        }
    }
    found
}

fn def_provider_pkg(node: &Node) -> Option<String> {
    node.body
        .get("provider_pkg")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| node_pkg_tag(node))
}

fn managed_meta_value(node: &Node) -> Option<&Value> {
    node.body
        .get("spec")
        .and_then(|s| s.get("source_config"))
        .and_then(|sc| sc.get(COS_MANAGED_CONFIG_KEY))
}

fn managed_trigger_provider(node: &Node) -> Option<String> {
    let meta_pkg = managed_meta_value(node)
        .and_then(|m| m.get("provider_pkg"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tag_pkg = node_pkg_tag(node);
    match (meta_pkg, tag_pkg) {
        (Some(m), Some(t)) if m == t => Some(m),
        (Some(_), Some(_)) => None,
        (Some(m), None) => Some(m),
        (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

fn managed_trigger_field(node: &Node, key: &str) -> Option<String> {
    managed_meta_value(node)
        .and_then(|m| m.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn pause_reason_for_trigger(node: &Node, state: &CosSweepState) -> Option<TriggerSleepReason> {
    if !state.cos_enabled {
        return Some(TriggerSleepReason::CosDisabled);
    }
    let Some(pkg) = managed_trigger_provider(node) else {
        return Some(TriggerSleepReason::ProviderDisabled);
    };
    if state.invalid_providers.contains(&pkg) {
        return Some(TriggerSleepReason::ProviderInvalid);
    }
    if !state.enabled_providers.contains(&pkg) {
        return Some(TriggerSleepReason::ProviderDisabled);
    }
    if let Some(binding_id) = managed_trigger_field(node, "binding_id") {
        if let Some(reason) = state.paused_bindings.get(&binding_id) {
            return Some(*reason);
        }
    }
    if let Some(trigger_id) = managed_trigger_field(node, "trigger_id") {
        if state.retired_triggers.contains(&trigger_id) {
            return Some(TriggerSleepReason::Retired);
        }
    }
    None
}

fn pause_reason_for_timer(
    provider_pkg: &str,
    run_id: &str,
    state: &CosSweepState,
) -> Option<TriggerSleepReason> {
    if !state.cos_enabled {
        return Some(TriggerSleepReason::CosDisabled);
    }
    if state.invalid_providers.contains(provider_pkg) {
        return Some(TriggerSleepReason::ProviderInvalid);
    }
    if !state.enabled_providers.contains(provider_pkg) {
        return Some(TriggerSleepReason::ProviderDisabled);
    }
    if let Some(reason) = state.paused_runs.get(run_id) {
        return Some(*reason);
    }
    None
}

fn build_trigger_pause_ops(
    node: &Node,
    reason: TriggerSleepReason,
    actor: &str,
) -> Vec<CommitOp> {
    let mut patch = Map::new();
    if node.body.get("status").and_then(Value::as_str) != Some(STATUS_PAUSED)
        && (node.body.get("status").is_some() || node.body.get("spec").is_some())
    {
        patch.insert("status".into(), Value::String(STATUS_PAUSED.into()));
    }
    if node.body.get("enabled") == Some(&Value::Bool(true)) {
        patch.insert("enabled".into(), Value::Bool(false));
    }
    if let Some(arr) = node.body.get("tags").and_then(Value::as_array) {
        let mut next_tags: Vec<Value> = Vec::with_capacity(arr.len() + 1);
        let mut has_paused = false;
        let mut changed = false;
        for item in arr {
            if let Some(s) = item.as_str() {
                let low = s.trim().to_ascii_lowercase();
                if low.starts_with(TAG_PREFIX_STATUS) {
                    if low == TAG_STATUS_PAUSED && !has_paused {
                        has_paused = true;
                        next_tags.push(Value::String(TAG_STATUS_PAUSED.into()));
                    } else {
                        changed = true;
                    }
                    continue;
                }
            }
            next_tags.push(item.clone());
        }
        if !has_paused {
            next_tags.push(Value::String(TAG_STATUS_PAUSED.into()));
            changed = true;
        }
        if changed {
            patch.insert("tags".into(), Value::Array(next_tags));
        }
    }
    if let Some(spec) = node.body.get("spec").and_then(Value::as_object) {
        let mut spec_patch = Map::new();
        if spec.get("status").and_then(Value::as_str) != Some(STATUS_PAUSED) {
            spec_patch.insert("status".into(), Value::String(STATUS_PAUSED.into()));
        }
        let cur_reason = managed_meta_value(node)
            .and_then(|m| m.get("sleep_reason"))
            .and_then(Value::as_str);
        if cur_reason != Some(reason.as_str()) {
            spec_patch.insert(
                "source_config".into(),
                json!({
                    COS_MANAGED_CONFIG_KEY: {
                        "sleep_reason": reason.as_str(),
                    }
                }),
            );
        }
        if !spec_patch.is_empty() {
            patch.insert("spec".into(), Value::Object(spec_patch));
        }
    } else if node.body.get("status").is_none() {
        patch.insert("status".into(), Value::String(STATUS_PAUSED.into()));
    }

    let mut ops = Vec::new();
    if !patch.is_empty() {
        ops.push(CommitOp::PatchNode {
            id: node.id.clone(),
            patch: Value::Object(patch),
            actor: actor.to_string(),
        });
    }
    append_status_tag_ops(node, STATUS_PAUSED, actor, &mut ops);
    ops
}

/// Atomically transitions every `cos:managed` trigger (and any `armed`
/// `cos_timers` row, read without DDL via `try_read_table_spec`) whose owner
/// or `packages/cos` itself is disabled, invalid, drifted, or retired to
/// `status:paused`. Performs `0` Store writes when nothing needs pausing.
pub fn sweep_managed_triggers(
    store: &dyn StoreBackend,
    actor: &str,
    state: &CosSweepState,
    now_ms: i64,
) -> Result<SweepReport, CosError> {
    validate_key(actor, "actor")?;
    for _ in 0..DEFAULT_CAS_RETRIES {
        let triggers = read_nodes_by_tag(store, TAG_COS_MANAGED)?;
        let armed_timers = try_read_armed_timers(store)?;
        let mut pre = Vec::new();
        let mut ops = Vec::new();
        let mut report = SweepReport::default();

        for node in &triggers {
            let Some(reason) = pause_reason_for_trigger(node, state) else {
                report.active_triggers_kept += 1;
                continue;
            };
            let node_ops = build_trigger_pause_ops(node, reason, actor);
            if node_ops.is_empty() {
                report.already_paused_triggers += 1;
            } else {
                pre.push(Precondition::NodeVersion {
                    id: node.id.clone(),
                    expected: node.version,
                });
                ops.extend(node_ops);
                report.paused_triggers.push(node.id.clone());
            }
        }

        for mut timer in armed_timers {
            let Some(reason) = pause_reason_for_timer(&timer.provider_pkg, &timer.run_id, state)
            else {
                continue;
            };
            pre.push(table_version_pre(
                TABLE_COS_TIMERS,
                &timer.timer_id,
                timer.version,
            ));
            timer.status = TimerStatus::Paused;
            timer.pause_reason = Some(reason.as_str().to_string());
            timer.updated_at_ms = now_ms;
            ops.push(timer.to_put_op(actor)?);
            report.paused_timers += 1;
        }

        if ops.is_empty() {
            return Ok(report);
        }

        // `try_read_armed_timers` reads an existing on-disk `cos_timers` table
        // without registering its spec for writes. Register it only when at
        // least one armed row is being paused so restarts can commit `TablePut`
        // while clean or already-paused stores stay zero-DDL.
        if report.paused_timers > 0 {
            let spec = cos_timers_spec();
            store
                .ensure_table_spec(&spec)
                .map_err(|msg| CosError::at(CosErrorCode::StoreError, TABLE_COS_TIMERS, msg))?;
        }

        match store.commit_with_meta(actor, &pre, &ops, &request_meta()) {
            Ok(_) => {
                report.writes_performed = 1;
                return Ok(report);
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(err) => return Err(map_commit_err(TAG_COS_MANAGED, err)),
        }
    }
    Err(CosError::at(
        CosErrorCode::CasConflict,
        TAG_COS_MANAGED,
        "exceeded CAS retries sweeping cos:managed triggers",
    ))
}

fn preserve_human_only_fields(target: &mut Map<String, Value>, existing: Option<&Node>) {
    let Some(prev) = existing else {
        return;
    };
    for &field in HUMAN_ONLY_DEF_FIELDS {
        if let Some(val) = prev.body.get(field) {
            target.insert(field.to_string(), val.clone());
        }
    }
}

fn insert_pending_diff(
    map: &mut Map<String, Value>,
    field: &str,
    pending_diff: Option<&CosManifestUpgradeDiff>,
) -> Result<(), CosError> {
    if let Some(diff) = pending_diff {
        let val = serde_json::to_value(diff)
            .map_err(|err| CosError::at(CosErrorCode::ParseError, field, err.to_string()))?;
        map.insert(FIELD_PENDING_UPGRADE_DIFF.into(), val);
    }
    Ok(())
}

fn build_trigger_def_body(
    def: &TriggerDef,
    src: &ContributorSource,
    sha256: &str,
    existing: Option<&Node>,
    pending_diff: Option<&CosManifestUpgradeDiff>,
) -> Result<Value, CosError> {
    let mut map = match serde_json::to_value(def)
        .map_err(|err| CosError::at(CosErrorCode::ParseError, &def.id, err.to_string()))?
    {
        Value::Object(m) => m,
        _ => {
            return Err(CosError::at(
                CosErrorCode::ParseError,
                &def.id,
                "TriggerDef did not serialize to a JSON object",
            ));
        }
    };
    map.insert("provider_pkg".into(), Value::String(src.name.clone()));
    map.insert("provider_ring".into(), Value::String(src.ring.as_str().into()));
    map.insert("provider_sha256".into(), Value::String(sha256.to_string()));
    map.insert("provider_version".into(), Value::String(src.version.clone()));
    insert_pending_diff(&mut map, &def.id, pending_diff)?;
    preserve_human_only_fields(&mut map, existing);
    Ok(Value::Object(map))
}

fn build_loop_def_body(
    def: &LoopDef,
    src: &ContributorSource,
    sha256: &str,
    existing: Option<&Node>,
    pending_diff: Option<&CosManifestUpgradeDiff>,
) -> Result<Value, CosError> {
    let mut map = match serde_json::to_value(def)
        .map_err(|err| CosError::at(CosErrorCode::ParseError, &def.id, err.to_string()))?
    {
        Value::Object(m) => m,
        _ => {
            return Err(CosError::at(
                CosErrorCode::ParseError,
                &def.id,
                "LoopDef did not serialize to a JSON object",
            ));
        }
    };
    map.insert(
        "max_active_runs_per_scope".into(),
        Value::from(def.effective_max_active_runs_per_scope()),
    );
    map.insert("provider_pkg".into(), Value::String(src.name.clone()));
    map.insert("provider_ring".into(), Value::String(src.ring.as_str().into()));
    map.insert("provider_sha256".into(), Value::String(sha256.to_string()));
    map.insert("provider_version".into(), Value::String(src.version.clone()));
    insert_pending_diff(&mut map, &def.id, pending_diff)?;
    preserve_human_only_fields(&mut map, existing);
    Ok(Value::Object(map))
}

fn trigger_def_tags(pkg: &str, ring: TrustRing, status: CatalogStatus) -> Vec<String> {
    let mut tags = vec![
        NODE_KIND_TRIGGER_DEF.to_string(),
        format!("{TAG_PREFIX_COS_PKG}{pkg}"),
        format!("{TAG_PREFIX_COS_RING}{}", ring.as_str()),
        status.tag(),
    ];
    tags.sort();
    tags
}

fn loop_def_tags(
    pkg: &str,
    ring: TrustRing,
    cardinality: LoopCardinality,
    status: CatalogStatus,
) -> Vec<String> {
    let card = match cardinality {
        LoopCardinality::SingletonPerScope => "singleton",
        LoopCardinality::PerSubjectKey => "subject",
    };
    let mut tags = vec![
        NODE_KIND_LOOP_DEF.to_string(),
        format!("{TAG_PREFIX_COS_PKG}{pkg}"),
        format!("{TAG_PREFIX_COS_RING}{}", ring.as_str()),
        format!("{TAG_PREFIX_COS_CARDINALITY}{card}"),
        status.tag(),
    ];
    tags.sort();
    tags
}

fn is_trigger_widening(prev: &Value, next: &TriggerDef) -> bool {
    let Some(prev_kinds) = prev.get("event_kinds").and_then(Value::as_array) else {
        return true;
    };
    let prev_set: BTreeSet<&str> = prev_kinds.iter().filter_map(Value::as_str).collect();
    if next.event_kinds.iter().any(|k| !prev_set.contains(k.as_str())) {
        return true;
    }
    let Some(prev_prov) = prev
        .get("default_provenance")
        .and_then(Value::as_str)
        .and_then(CommitProvenance::parse)
    else {
        return true;
    };
    if next.default_provenance > prev_prov {
        return true;
    }
    let Some(prev_tc) = prev
        .get("default_trust_class")
        .cloned()
        .and_then(|v| serde_json::from_value::<TrustClass>(v).ok())
    else {
        return true;
    };
    next.default_trust_class < prev_tc
}

struct StepSurface {
    tools: BTreeSet<String>,
    actuate_tools: BTreeSet<String>,
    triggers: BTreeSet<String>,
    has_auto_schema: bool,
}

fn collect_step_surface(steps: &[LoopStep]) -> StepSurface {
    let mut tools = BTreeSet::new();
    let mut actuate_tools = BTreeSet::new();
    let mut triggers = BTreeSet::new();
    let mut has_auto_schema = false;
    for step in steps {
        match step {
            LoopStep::Probe(s) => {
                tools.insert(s.tool.clone());
            }
            LoopStep::Wait(s) => {
                triggers.insert(s.matcher_trigger.clone());
            }
            LoopStep::Agent(s) => {
                for t in &s.allowed_tools {
                    tools.insert(t.clone());
                }
                if let Some(ref st) = s.stage_target_tool {
                    tools.insert(st.clone());
                    actuate_tools.insert(st.clone());
                }
                if s.stage_policy == StagePolicy::AutoSchemaBounded {
                    has_auto_schema = true;
                }
            }
            LoopStep::ActuateDraft(s) => {
                tools.insert(s.target_tool.clone());
                actuate_tools.insert(s.target_tool.clone());
            }
        }
    }
    StepSurface {
        tools,
        actuate_tools,
        triggers,
        has_auto_schema,
    }
}

fn is_budget_raised(prev: &LoopBudget, next: &LoopBudget) -> bool {
    next.tokens > prev.tokens
        || next.cost_micros > prev.cost_micros
        || next.steps > prev.steps
        || next.agents > prev.agents
        || next.global_repairs > prev.global_repairs
        || next.ttl_ms > prev.ttl_ms
        || next.max_depth > prev.max_depth
}

#[derive(Default, Clone, Copy)]
struct LoopWidening {
    any: bool,
    tool_widened: bool,
    budget_raised: bool,
}

fn inspect_loop_widening(
    prev: &Value,
    next: &LoopDef,
    widened_triggers: &BTreeSet<String>,
) -> LoopWidening {
    let fail_closed = LoopWidening {
        any: true,
        tool_widened: true,
        budget_raised: true,
    };
    let Some(prev_steps) = prev
        .get("steps")
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<LoopStep>>(v).ok())
    else {
        return fail_closed;
    };
    let Some(prev_budget) = prev
        .get("budget")
        .cloned()
        .and_then(|v| serde_json::from_value::<LoopBudget>(v).ok())
    else {
        return fail_closed;
    };
    let Some(prev_starts) = prev.get("start_triggers").and_then(Value::as_array) else {
        return fail_closed;
    };
    let budget_raised = is_budget_raised(&prev_budget, &next.budget);
    let mut prev_s = collect_step_surface(&prev_steps);
    for s in prev_starts.iter().filter_map(Value::as_str) {
        prev_s.triggers.insert(s.to_string());
    }
    let mut next_s = collect_step_surface(&next.steps);
    for s in &next.start_triggers {
        next_s.triggers.insert(s.clone());
    }
    let tool_widened = !next_s.tools.is_subset(&prev_s.tools)
        || !next_s.actuate_tools.is_subset(&prev_s.actuate_tools);
    let triggers_widened = !next_s.triggers.is_subset(&prev_s.triggers)
        || next_s.triggers.iter().any(|t| widened_triggers.contains(t));
    let auto_widened = next_s.has_auto_schema && !prev_s.has_auto_schema;
    LoopWidening {
        any: budget_raised || tool_widened || triggers_widened || auto_widened,
        tool_widened,
        budget_raised,
    }
}

#[derive(Default)]
struct ManifestSurface {
    loops: BTreeSet<String>,
    triggers: BTreeSet<String>,
    tools: BTreeSet<String>,
    actuate_tools: BTreeSet<String>,
    event_kinds: BTreeSet<String>,
}

impl ManifestSurface {
    fn from_manifest(manifest: &CosManifest) -> Self {
        let mut out = Self::default();
        for t in &manifest.triggers {
            out.triggers.insert(t.id.clone());
            out.event_kinds.extend(t.event_kinds.iter().cloned());
        }
        for l in &manifest.loops {
            out.loops.insert(l.id.clone());
            let s = collect_step_surface(&l.steps);
            out.tools.extend(s.tools);
            out.actuate_tools.extend(s.actuate_tools);
        }
        out
    }
}

fn unwind_set(current: &BTreeSet<String>, added: &[String], removed: &[String]) -> BTreeSet<String> {
    let mut base = current.clone();
    for a in added {
        base.remove(a);
    }
    for r in removed {
        base.insert(r.clone());
    }
    base
}

fn sorted_diff(lhs: &BTreeSet<String>, rhs: &BTreeSet<String>) -> Vec<String> {
    lhs.difference(rhs).cloned().collect()
}

struct DiffFlags {
    has_prior: bool,
    budget_raised: bool,
    extra_tool_widened: bool,
    other_widened: bool,
    force_requires_approval: bool,
}

fn build_upgrade_diff(
    provider_pkg: &str,
    ring: TrustRing,
    shas: (Option<String>, Option<String>, &str),
    base: &ManifestSurface,
    next: &ManifestSurface,
    flags: DiffFlags,
) -> CosManifestUpgradeDiff {
    let (previous_sha256, approved_sha256, candidate_sha256) = shas;
    let added_loops = sorted_diff(&next.loops, &base.loops);
    let removed_loops = sorted_diff(&base.loops, &next.loops);
    let added_triggers = sorted_diff(&next.triggers, &base.triggers);
    let removed_triggers = sorted_diff(&base.triggers, &next.triggers);
    let added_tools = sorted_diff(&next.tools, &base.tools);
    let removed_tools = sorted_diff(&base.tools, &next.tools);
    let widened_event_kinds = sorted_diff(&next.event_kinds, &base.event_kinds);
    let tool_widened = flags.has_prior
        && (!added_tools.is_empty()
            || !next.actuate_tools.is_subset(&base.actuate_tools)
            || flags.extra_tool_widened);
    let manifest_widened = flags.has_prior
        && (flags.budget_raised || !widened_event_kinds.is_empty() || flags.other_widened);
    let approved_matches = approved_sha256.as_deref() == Some(candidate_sha256);
    let ring_gated = matches!(ring, TrustRing::Ring2 | TrustRing::Ring3a);
    let sha_changed = previous_sha256
        .as_deref()
        .is_some_and(|s| s != candidate_sha256);

    let (requires_approval, reason) = if approved_matches {
        (false, UpgradeBlockReason::None)
    } else if !flags.has_prior {
        if ring_gated || flags.force_requires_approval {
            (true, UpgradeBlockReason::InitialApproval)
        } else {
            (false, UpgradeBlockReason::None)
        }
    } else if tool_widened {
        (true, UpgradeBlockReason::ToolWidening)
    } else if manifest_widened {
        (true, UpgradeBlockReason::ManifestWidening)
    } else if ring_gated && (sha_changed || flags.force_requires_approval) {
        (true, UpgradeBlockReason::RingShaChanged)
    } else if flags.force_requires_approval {
        (true, UpgradeBlockReason::ManifestWidening)
    } else {
        (false, UpgradeBlockReason::None)
    };

    CosManifestUpgradeDiff {
        provider_pkg: provider_pkg.to_string(),
        provider_ring: ring.as_str().to_string(),
        previous_sha256,
        approved_sha256,
        candidate_sha256: candidate_sha256.to_string(),
        added_loops,
        removed_loops,
        added_triggers,
        removed_triggers,
        added_tools,
        removed_tools,
        widened_event_kinds,
        budget_raised: flags.budget_raised,
        tool_widened,
        requires_approval,
        reason,
    }
}

/// Computes a deterministic [`CosManifestUpgradeDiff`] between an optional prior
/// manifest and a validated candidate manifest.
pub fn compute_manifest_upgrade_diff(
    prev: Option<&CosManifest>,
    previous_sha256: Option<&str>,
    approved_sha256: Option<&str>,
    next: &ValidatedCosManifest,
    candidate_sha256: &str,
) -> CosManifestUpgradeDiff {
    let next_surface = ManifestSurface::from_manifest(&next.manifest);
    let mut budget_raised = false;
    let mut extra_tool_widened = false;
    let mut other_widened = false;
    let base_surface = match prev {
        Some(pm) => {
            let mut widened_trigs = BTreeSet::new();
            let prev_trigs: BTreeMap<&str, &TriggerDef> =
                pm.triggers.iter().map(|t| (t.id.as_str(), t)).collect();
            for nt in &next.manifest.triggers {
                if let Some(pt) = prev_trigs.get(nt.id.as_str()) {
                    if let Ok(pv) = serde_json::to_value(pt) {
                        if is_trigger_widening(&pv, nt) {
                            widened_trigs.insert(format!("{}.{}", next.manifest.provider, nt.id));
                            other_widened = true;
                        }
                    } else {
                        other_widened = true;
                    }
                }
            }
            let prev_loops: BTreeMap<&str, &LoopDef> =
                pm.loops.iter().map(|l| (l.id.as_str(), l)).collect();
            for nl in &next.manifest.loops {
                if let Some(pl) = prev_loops.get(nl.id.as_str()) {
                    if let Ok(pv) = serde_json::to_value(pl) {
                        let w = inspect_loop_widening(&pv, nl, &widened_trigs);
                        budget_raised |= w.budget_raised;
                        extra_tool_widened |= w.tool_widened;
                        other_widened |= w.any && !w.tool_widened && !w.budget_raised;
                    } else {
                        budget_raised = true;
                        extra_tool_widened = true;
                    }
                }
            }
            ManifestSurface::from_manifest(pm)
        }
        None => ManifestSurface::default(),
    };
    build_upgrade_diff(
        &next.manifest.provider,
        next.provider_ring,
        (
            previous_sha256.map(str::to_string),
            approved_sha256.map(str::to_string),
            candidate_sha256,
        ),
        &base_surface,
        &next_surface,
        DiffFlags {
            has_prior: prev.is_some(),
            budget_raised,
            extra_tool_widened,
            other_widened,
            force_requires_approval: false,
        },
    )
}

/// Computes `(status, requires_binding_pause)` for a discovered definition.
fn resolve_def_status(
    discovery: DiscoveryStatus,
    new_sha256: &str,
    existing: Option<&Node>,
    widening: bool,
) -> (CatalogStatus, bool) {
    let approved_matches = existing
        .and_then(|n| n.body.get("approved_sha256"))
        .and_then(Value::as_str)
        .is_some_and(|s| s == new_sha256);
    let prev_sha = existing
        .and_then(|n| n.body.get("provider_sha256"))
        .and_then(Value::as_str);
    let sha_changed = prev_sha.is_some_and(|s| s != new_sha256);
    let was_pending = existing.is_some_and(|n| has_exact_status(n, "pending_approval"));

    match discovery {
        DiscoveryStatus::Available => {
            if approved_matches {
                (CatalogStatus::Available, false)
            } else if sha_changed && (widening || was_pending) {
                (CatalogStatus::PendingApproval, true)
            } else if !sha_changed && was_pending {
                (CatalogStatus::PendingApproval, false)
            } else {
                (CatalogStatus::Available, false)
            }
        }
        DiscoveryStatus::PendingApproval => {
            if approved_matches {
                (CatalogStatus::Available, false)
            } else if sha_changed {
                (CatalogStatus::PendingApproval, true)
            } else {
                (CatalogStatus::PendingApproval, false)
            }
        }
    }
}

fn binding_loop_def_id(node: &Node) -> Option<&str> {
    node.body
        .get("loop_def_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn run_provider_pkg(node: &Node) -> Option<String> {
    if let Some(pkg) = node_pkg_tag(node) {
        return Some(pkg);
    }
    let loop_def_id = binding_loop_def_id(node)?;
    let rest = loop_def_id.strip_prefix(ID_PREFIX_LOOP_DEF)?;
    let (pkg, _) = rest.split_once(':')?;
    (!pkg.is_empty()).then(|| pkg.to_string())
}

fn is_active_run(node: &Node) -> bool {
    current_status_values(node)
        .iter()
        .any(|s| ACTIVE_RUN_STATUSES.contains(&s.as_str()))
}

fn append_pause_run_ops(
    node: &Node,
    reason: TriggerSleepReason,
    actor: &str,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> bool {
    if !is_active_run(node) {
        return false;
    }
    pre.push(Precondition::NodeVersion {
        id: node.id.clone(),
        expected: node.version,
    });
    ops.push(CommitOp::PatchNode {
        id: node.id.clone(),
        patch: json!({ "pause_reason": reason.as_str() }),
        actor: actor.to_string(),
    });
    append_status_tag_ops(node, STATUS_PAUSED, actor, ops);
    true
}

fn trigger_ref_to_node_id(trigger_ref: &str) -> Option<String> {
    let (pkg, id) = trigger_ref.split_once('.')?;
    Some(format!("{ID_PREFIX_TRIGGER_DEF}{pkg}:{id}"))
}

enum LoadedContributor<'a> {
    /// Enabled contributor with a validated `cos.toml` sidecar.
    Manifest(&'a ContributorSource, ValidatedCosManifest, String),
    /// Enabled contributor whose on-disk directory has no `cos.toml`.
    EmptyDir(&'a ContributorSource),
}

fn load_contributor<'a>(
    src: &'a ContributorSource,
) -> Result<Option<LoadedContributor<'a>>, CosError> {
    if let Some(ref err_msg) = src.verification_error {
        return Err(CosError::at(
            CosErrorCode::SealMismatch,
            &src.name,
            err_msg.clone(),
        ));
    }
    let Some(ref dir) = src.pkg_dir else {
        return Ok(None);
    };
    let sidecar = dir.join(COS_MANIFEST_FILE);
    match fs::symlink_metadata(&sidecar) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some(LoadedContributor::EmptyDir(src)));
        }
        Err(err) => {
            return Err(CosError::at(
                CosErrorCode::Io,
                sidecar.display().to_string(),
                err.to_string(),
            ));
        }
        Ok(_) => {}
    }
    let validated = read_and_validate_cos_manifest(dir, src.ring, Some(&src.name))?;
    let sha256 = validated.provider_sha256.clone().ok_or_else(|| {
        CosError::at(
            CosErrorCode::SealMismatch,
            COS_MANIFEST_FILE,
            "validated cos.toml did not produce a provider_sha256 digest",
        )
    })?;
    if let Some(ref expected) = src.expected_cos_sha256 {
        if !is_lower_sha256_hex(expected) || expected != &sha256 {
            return Err(CosError::at(
                CosErrorCode::SealMismatch,
                COS_MANIFEST_FILE,
                format!("cos.toml sha256 '{sha256}' does not match sealed '{expected}'"),
            ));
        }
    }
    Ok(Some(LoadedContributor::Manifest(src, validated, sha256)))
}

#[derive(Default)]
struct ContributorDelta {
    upserted_loops: usize,
    upserted_triggers: usize,
    retired_loops: usize,
    retired_triggers: usize,
    drifted_bindings: usize,
    paused_runs: usize,
    upserted_edges: usize,
    deleted_edges: usize,
    unchanged_nodes: usize,
    wrote: bool,
    paused_bindings: BTreeMap<String, TriggerSleepReason>,
    paused_run_reasons: BTreeMap<String, TriggerSleepReason>,
    retired_trigger_refs: BTreeSet<String>,
    upgrade_diff: Option<CosManifestUpgradeDiff>,
}

struct CatalogSnapshot {
    triggers: BTreeMap<String, Node>,
    loops: BTreeMap<String, Node>,
    bindings: Vec<Node>,
    runs: Vec<Node>,
}

impl CatalogSnapshot {
    fn load(store: &dyn StoreBackend) -> Result<Self, CosError> {
        let triggers = read_nodes_by_tag(store, NODE_KIND_TRIGGER_DEF)?
            .into_iter()
            .map(|n| (n.id.clone(), n))
            .collect();
        let loops = read_nodes_by_tag(store, NODE_KIND_LOOP_DEF)?
            .into_iter()
            .map(|n| (n.id.clone(), n))
            .collect();
        let bindings = read_nodes_by_tag(store, NODE_KIND_LOOP_BINDING)?;
        let runs = read_nodes_by_tag(store, NODE_KIND_LOOP_RUN)?;
        Ok(Self {
            triggers,
            loops,
            bindings,
            runs,
        })
    }
}

fn compute_snapshot_upgrade_diff(
    snap: &CatalogSnapshot,
    src: &ContributorSource,
    validated: &ValidatedCosManifest,
    sha256: &str,
    widening: (bool, bool, bool),
) -> Option<CosManifestUpgradeDiff> {
    let pkg = src.name.as_str();
    let (mut budget_raised, mut extra_tool_widened, mut other_widened) = widening;
    let mut cur = ManifestSurface::default();
    let mut has_prior = false;
    let mut prev_sha: Option<String> = None;
    let mut approved_sha: Option<String> = None;
    let mut prior_pending_diff: Option<CosManifestUpgradeDiff> = None;

    let mut inspect_meta = |node: &Node| {
        has_prior = true;
        if prev_sha.is_none() {
            prev_sha = node
                .body
                .get("provider_sha256")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if let Some(a) = node.body.get("approved_sha256").and_then(Value::as_str) {
            if approved_sha.is_none() || prev_sha.as_deref() == Some(a) {
                approved_sha = Some(a.to_string());
            }
        }
        if prior_pending_diff.is_none()
            && has_exact_status(node, CatalogStatus::PendingApproval.as_str())
        {
            if let Some(raw) = node.body.get(FIELD_PENDING_UPGRADE_DIFF) {
                if let Ok(d) = serde_json::from_value::<CosManifestUpgradeDiff>(raw.clone()) {
                    prior_pending_diff = Some(d);
                }
            }
        }
    };

    for node in snap.loops.values() {
        if def_provider_pkg(node).as_deref() != Some(pkg)
            || has_exact_status(node, CatalogStatus::Retired.as_str())
        {
            continue;
        }
        inspect_meta(node);
        if let Some(id) = node.body.get("id").and_then(Value::as_str) {
            cur.loops.insert(id.to_string());
        }
        if let Some(steps) = node
            .body
            .get("steps")
            .cloned()
            .and_then(|v| serde_json::from_value::<Vec<LoopStep>>(v).ok())
        {
            let s = collect_step_surface(&steps);
            cur.tools.extend(s.tools);
            cur.actuate_tools.extend(s.actuate_tools);
        }
    }
    for node in snap.triggers.values() {
        if def_provider_pkg(node).as_deref() != Some(pkg)
            || has_exact_status(node, CatalogStatus::Retired.as_str())
        {
            continue;
        }
        inspect_meta(node);
        if let Some(id) = node.body.get("id").and_then(Value::as_str) {
            cur.triggers.insert(id.to_string());
        }
        if let Some(kinds) = node.body.get("event_kinds").and_then(Value::as_array) {
            cur.event_kinds
                .extend(kinds.iter().filter_map(Value::as_str).map(str::to_string));
        }
    }

    if !has_prior {
        return None;
    }
    // Discard a stale prior diff if the owner already approved that candidate SHA.
    let active_prior = prior_pending_diff
        .filter(|d| approved_sha.as_deref() != Some(d.candidate_sha256.as_str()));

    if prev_sha.as_deref() == Some(sha256) {
        return active_prior.filter(|d| d.candidate_sha256 == sha256);
    }

    let (base, baseline_sha) = match active_prior {
        Some(pd) if prev_sha.as_deref() == Some(pd.candidate_sha256.as_str()) => {
            budget_raised |= pd.budget_raised;
            extra_tool_widened |= pd.tool_widened;
            other_widened |= pd.reason == UpgradeBlockReason::ManifestWidening;
            let unwound = ManifestSurface {
                loops: unwind_set(&cur.loops, &pd.added_loops, &pd.removed_loops),
                triggers: unwind_set(&cur.triggers, &pd.added_triggers, &pd.removed_triggers),
                tools: unwind_set(&cur.tools, &pd.added_tools, &pd.removed_tools),
                actuate_tools: cur.actuate_tools,
                event_kinds: unwind_set(&cur.event_kinds, &pd.widened_event_kinds, &[]),
            };
            (unwound, pd.previous_sha256.or(prev_sha))
        }
        _ => (cur, prev_sha),
    };

    let next_surface = ManifestSurface::from_manifest(&validated.manifest);
    Some(build_upgrade_diff(
        pkg,
        src.ring,
        (baseline_sha, approved_sha, sha256),
        &base,
        &next_surface,
        DiffFlags {
            has_prior: true,
            budget_raised,
            extra_tool_widened,
            other_widened,
            force_requires_approval: true,
        },
    ))
}

fn plan_and_commit_contributor(
    store: &dyn StoreBackend,
    actor: &str,
    loaded: &LoadedContributor<'_>,
) -> Result<ContributorDelta, CosError> {
    let pkg = match loaded {
        LoadedContributor::Manifest(src, _, _) | LoadedContributor::EmptyDir(src) => {
            src.name.as_str()
        }
    };
    for _ in 0..DEFAULT_CAS_RETRIES {
        let snap = CatalogSnapshot::load(store)?;
        let mut delta = ContributorDelta::default();
        let mut pre = Vec::new();
        let mut ops = Vec::new();
        let mut desired_trigger_ids = BTreeSet::new();
        let mut desired_loop_ids = BTreeSet::new();
        let mut widened_triggers = BTreeSet::new();
        let mut drifted_loop_ids = BTreeSet::new();
        let mut pending_loop_shas: BTreeMap<String, String> = BTreeMap::new();
        let mut retired_loop_ids = BTreeSet::new();

        if let LoadedContributor::Manifest(src, validated, sha256) = loaded {
            let mut trig_plans = Vec::with_capacity(validated.manifest.triggers.len());
            let mut any_pending = false;
            let mut any_budget_raised = false;
            let mut any_tool_widened = false;
            let mut any_other_widened = false;
            for tdef in &validated.manifest.triggers {
                let node_id = format!("{ID_PREFIX_TRIGGER_DEF}{pkg}:{}", tdef.id);
                let tref = format!("{pkg}.{}", tdef.id);
                desired_trigger_ids.insert(node_id.clone());
                let existing = snap.triggers.get(&node_id);
                let widening = existing.is_some_and(|n| is_trigger_widening(&n.body, tdef));
                if widening {
                    widened_triggers.insert(tref);
                    any_other_widened = true;
                }
                let (status, _) =
                    resolve_def_status(validated.discovery_status, sha256, existing, widening);
                any_pending |= status == CatalogStatus::PendingApproval;
                trig_plans.push((tdef, node_id, existing, status));
            }

            let mut loop_plans = Vec::with_capacity(validated.manifest.loops.len());
            for ldef in &validated.manifest.loops {
                let node_id = format!("{ID_PREFIX_LOOP_DEF}{pkg}:{}", ldef.id);
                desired_loop_ids.insert(node_id.clone());
                let existing = snap.loops.get(&node_id);
                let w = existing
                    .map(|n| inspect_loop_widening(&n.body, ldef, &widened_triggers))
                    .unwrap_or_default();
                any_budget_raised |= w.budget_raised;
                any_tool_widened |= w.tool_widened;
                any_other_widened |= w.any && !w.tool_widened && !w.budget_raised;
                let (status, pause_bindings) =
                    resolve_def_status(validated.discovery_status, sha256, existing, w.any);
                any_pending |= status == CatalogStatus::PendingApproval;
                loop_plans.push((ldef, node_id, existing, status, pause_bindings));
            }

            let provider_diff = if any_pending {
                compute_snapshot_upgrade_diff(
                    &snap,
                    src,
                    validated,
                    sha256,
                    (any_budget_raised, any_tool_widened, any_other_widened),
                )
            } else {
                None
            };
            delta.upgrade_diff = provider_diff.clone();

            for (tdef, node_id, existing, status) in trig_plans {
                let diff_ref = (status == CatalogStatus::PendingApproval)
                    .then_some(provider_diff.as_ref())
                    .flatten();
                let body = build_trigger_def_body(tdef, src, sha256, existing, diff_ref)?;
                let tags = trigger_def_tags(pkg, src.ring, status);
                if let Some(prev) = existing {
                    if prev.body == body
                        && normalized_tag_set(&prev.tags) == normalized_tag_set(&tags)
                    {
                        delta.unchanged_nodes += 1;
                        continue;
                    }
                    pre.push(Precondition::NodeVersion {
                        id: node_id.clone(),
                        expected: prev.version,
                    });
                    ops.push(CommitOp::PutNode {
                        id: Some(node_id),
                        tags,
                        owner: actor.to_string(),
                        body,
                    });
                } else {
                    pre.push(Precondition::NodeVersion {
                        id: node_id.clone(),
                        expected: 0,
                    });
                    ops.push(CommitOp::PutNode {
                        id: Some(node_id),
                        tags,
                        owner: actor.to_string(),
                        body,
                    });
                }
                delta.upserted_triggers += 1;
            }

            let mut known_triggers: BTreeSet<String> = snap.triggers.keys().cloned().collect();
            known_triggers.extend(desired_trigger_ids.iter().cloned());

            let ring_gated = matches!(src.ring, TrustRing::Ring2 | TrustRing::Ring3a);
            for (ldef, node_id, existing, status, pause_bindings) in loop_plans {
                if pause_bindings {
                    drifted_loop_ids.insert(node_id.clone());
                }
                if status == CatalogStatus::PendingApproval || ring_gated {
                    pending_loop_shas.insert(node_id.clone(), sha256.clone());
                }
                let diff_ref = (status == CatalogStatus::PendingApproval)
                    .then_some(provider_diff.as_ref())
                    .flatten();
                let body = build_loop_def_body(ldef, src, sha256, existing, diff_ref)?;
                let tags = loop_def_tags(pkg, src.ring, ldef.cardinality, status);
                if let Some(prev) = existing {
                    if prev.body == body
                        && normalized_tag_set(&prev.tags) == normalized_tag_set(&tags)
                    {
                        delta.unchanged_nodes += 1;
                    } else {
                        pre.push(Precondition::NodeVersion {
                            id: node_id.clone(),
                            expected: prev.version,
                        });
                        ops.push(CommitOp::PutNode {
                            id: Some(node_id.clone()),
                            tags,
                            owner: actor.to_string(),
                            body,
                        });
                        delta.upserted_loops += 1;
                    }
                } else {
                    pre.push(Precondition::NodeVersion {
                        id: node_id.clone(),
                        expected: 0,
                    });
                    ops.push(CommitOp::PutNode {
                        id: Some(node_id.clone()),
                        tags,
                        owner: actor.to_string(),
                        body,
                    });
                    delta.upserted_loops += 1;
                }

                // Reconcile `cos.uses_trigger` edges for `start_triggers`.
                let mut desired_dsts = BTreeSet::new();
                for tref in &ldef.start_triggers {
                    if let Some(tid) = trigger_ref_to_node_id(tref) {
                        if known_triggers.contains(&tid) {
                            desired_dsts.insert(tid);
                        }
                    }
                }
                let existing_edges =
                    read_outgoing_edges(store, &node_id, EDGE_KIND_USES_TRIGGER)?;
                let mut existing_dsts = BTreeSet::new();
                for edge in existing_edges {
                    let clean = edge.dst.strip_prefix("node:").unwrap_or(&edge.dst);
                    existing_dsts.insert(clean.to_string());
                }
                for dst in desired_dsts.difference(&existing_dsts) {
                    ops.push(CommitOp::PutEdge {
                        actor: actor.to_string(),
                        src: node_id.clone(),
                        dst: Handle::Node(dst.clone()),
                        kind: Some(EDGE_KIND_USES_TRIGGER.to_string()),
                    });
                    delta.upserted_edges += 1;
                }
                for dst in existing_dsts.difference(&desired_dsts) {
                    ops.push(CommitOp::DeleteEdge {
                        actor: actor.to_string(),
                        src: node_id.clone(),
                        dst: Handle::Node(dst.clone()),
                        kind: Some(EDGE_KIND_USES_TRIGGER.to_string()),
                    });
                    delta.deleted_edges += 1;
                }
            }
        }

        // Retire orphaned trigger and loop definitions removed from `cos.toml`.
        for node in snap.triggers.values() {
            if def_provider_pkg(node).as_deref() != Some(pkg)
                || desired_trigger_ids.contains(&node.id)
            {
                continue;
            }
            if let Some(tid) = node.body.get("id").and_then(Value::as_str) {
                delta.retired_trigger_refs.insert(format!("{pkg}.{tid}"));
            }
            if has_exact_status(node, CatalogStatus::Retired.as_str()) {
                delta.unchanged_nodes += 1;
            } else {
                pre.push(Precondition::NodeVersion {
                    id: node.id.clone(),
                    expected: node.version,
                });
                append_status_tag_ops(node, CatalogStatus::Retired.as_str(), actor, &mut ops);
                delta.retired_triggers += 1;
            }
        }
        for node in snap.loops.values() {
            if def_provider_pkg(node).as_deref() != Some(pkg)
                || desired_loop_ids.contains(&node.id)
            {
                continue;
            }
            retired_loop_ids.insert(node.id.clone());
            if has_exact_status(node, CatalogStatus::Retired.as_str()) {
                delta.unchanged_nodes += 1;
            } else {
                pre.push(Precondition::NodeVersion {
                    id: node.id.clone(),
                    expected: node.version,
                });
                append_status_tag_ops(node, CatalogStatus::Retired.as_str(), actor, &mut ops);
                delta.retired_loops += 1;
            }
        }

        // Move bindings of drifted loops to `status:pending_approval` (without
        // mutating human-only body fields) and collect paused bindings for sweep.
        for binding in &snap.bindings {
            let Some(lid) = binding_loop_def_id(binding) else {
                continue;
            };
            let binding_approved_sha = binding
                .body
                .get("approved_sha256")
                .and_then(Value::as_str);
            let unapproved_pending = pending_loop_shas
                .get(lid)
                .is_some_and(|sha| binding_approved_sha != Some(sha.as_str()));
            if drifted_loop_ids.contains(lid) || unapproved_pending {
                delta
                    .paused_bindings
                    .insert(binding.id.clone(), TriggerSleepReason::PendingApproval);
                if !has_exact_status(binding, CatalogStatus::PendingApproval.as_str()) {
                    pre.push(Precondition::NodeVersion {
                        id: binding.id.clone(),
                        expected: binding.version,
                    });
                    append_status_tag_ops(
                        binding,
                        CatalogStatus::PendingApproval.as_str(),
                        actor,
                        &mut ops,
                    );
                    delta.drifted_bindings += 1;
                }
            } else if retired_loop_ids.contains(lid) {
                delta
                    .paused_bindings
                    .insert(binding.id.clone(), TriggerSleepReason::Retired);
            }
        }

        // Pause active runs of drifted, unapproved pending_approval, or retired
        // loops, and record their IDs so armed one-shot `cos_timers` also pause.
        for run in &snap.runs {
            let Some(lid) = binding_loop_def_id(run) else {
                continue;
            };
            let binding_reason = run
                .body
                .get("binding_id")
                .and_then(Value::as_str)
                .and_then(|bid| delta.paused_bindings.get(bid).copied());
            let reason = if drifted_loop_ids.contains(lid) {
                Some(TriggerSleepReason::PendingApproval)
            } else if retired_loop_ids.contains(lid) {
                Some(TriggerSleepReason::Retired)
            } else {
                binding_reason
            };
            if let Some(r) = reason {
                delta.paused_run_reasons.insert(run.id.clone(), r);
                if append_pause_run_ops(run, r, actor, &mut pre, &mut ops) {
                    delta.paused_runs += 1;
                }
            }
        }

        if ops.is_empty() {
            return Ok(delta);
        }
        match store.commit_with_meta(actor, &pre, &ops, &request_meta()) {
            Ok(_) => {
                delta.wrote = true;
                return Ok(delta);
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(err) => return Err(map_commit_err(pkg, err)),
        }
    }
    Err(CosError::at(
        CosErrorCode::CasConflict,
        pkg,
        format!("exceeded CAS retries reconciling contributor '{pkg}'"),
    ))
}

fn disable_inactive_providers(
    store: &dyn StoreBackend,
    actor: &str,
    enabled_providers: &BTreeSet<String>,
    invalid_providers: &BTreeSet<String>,
    report: &mut ReconcileReport,
) -> Result<(), CosError> {
    for _ in 0..DEFAULT_CAS_RETRIES {
        let snap = CatalogSnapshot::load(store)?;
        let mut pre = Vec::new();
        let mut ops = Vec::new();
        let mut disabled_triggers = 0usize;
        let mut disabled_loops = 0usize;
        let mut paused_runs = 0usize;

        let is_disabled = |pkg: &str| {
            !enabled_providers.contains(pkg) && !invalid_providers.contains(pkg)
        };

        for node in snap.triggers.values() {
            let Some(pkg) = def_provider_pkg(node) else {
                continue;
            };
            if !is_disabled(&pkg)
                || has_exact_status(node, CatalogStatus::ProviderDisabled.as_str())
                || has_exact_status(node, CatalogStatus::Retired.as_str())
            {
                continue;
            }
            pre.push(Precondition::NodeVersion {
                id: node.id.clone(),
                expected: node.version,
            });
            append_status_tag_ops(
                node,
                CatalogStatus::ProviderDisabled.as_str(),
                actor,
                &mut ops,
            );
            disabled_triggers += 1;
        }
        for node in snap.loops.values() {
            let Some(pkg) = def_provider_pkg(node) else {
                continue;
            };
            if !is_disabled(&pkg)
                || has_exact_status(node, CatalogStatus::ProviderDisabled.as_str())
                || has_exact_status(node, CatalogStatus::Retired.as_str())
            {
                continue;
            }
            pre.push(Precondition::NodeVersion {
                id: node.id.clone(),
                expected: node.version,
            });
            append_status_tag_ops(
                node,
                CatalogStatus::ProviderDisabled.as_str(),
                actor,
                &mut ops,
            );
            disabled_loops += 1;
        }
        for run in &snap.runs {
            let Some(pkg) = run_provider_pkg(run) else {
                continue;
            };
            let reason = if invalid_providers.contains(&pkg) {
                Some(TriggerSleepReason::ProviderInvalid)
            } else if !enabled_providers.contains(&pkg) {
                Some(TriggerSleepReason::ProviderDisabled)
            } else {
                None
            };
            if let Some(r) = reason {
                if append_pause_run_ops(run, r, actor, &mut pre, &mut ops) {
                    paused_runs += 1;
                }
            }
        }

        if ops.is_empty() {
            return Ok(());
        }
        match store.commit_with_meta(actor, &pre, &ops, &request_meta()) {
            Ok(_) => {
                report.disabled_triggers += disabled_triggers;
                report.disabled_loops += disabled_loops;
                report.paused_runs += paused_runs;
                report.writes_performed += 1;
                return Ok(());
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(err) => return Err(map_commit_err(COS_NAMESPACE, err)),
        }
    }
    Err(CosError::at(
        CosErrorCode::CasConflict,
        COS_NAMESPACE,
        "exceeded CAS retries disabling inactive CoS contributors",
    ))
}

/// Discovers and validates `cos.toml` sidecars from `contributors`,
/// idempotently reconciles `cos.loop_def` / `cos.trigger_def` nodes and
/// `cos.uses_trigger` edges, and atomically sweeps `cos:managed` triggers.
///
/// When `cos_enabled` is `false`, catalog nodes are left inert in the Store and
/// every `cos:managed` trigger (and armed `cos_timers` row) is paused with
/// [`TriggerSleepReason::CosDisabled`].
///
/// Corrupt, symlinked, oversized, irreducible, tampered, or `Ring3b`
/// contributors fail closed individually in [`ReconcileReport::diagnostics`]
/// without breaking healthy contributors.
pub fn reconcile_catalog(
    store: &dyn StoreBackend,
    actor: &str,
    cos_enabled: bool,
    contributors: &[ContributorSource],
    now_ms: i64,
) -> Result<ReconcileReport, CosError> {
    reconcile_catalog_with_discovery(
        store,
        actor,
        cos_enabled,
        contributors,
        &ContributorDiscoveryReport::default(),
        now_ms,
    )
}

enum ContributorEntry<'a> {
    Static(&'a ContributorSource),
    Dynamic(&'a DiscoveredContributor),
}

/// Reconciles static `cos.toml` [`ContributorSource`] entries together with
/// dynamically discovered `contract:cos_contributor@1` manifests from
/// [`ContributorDiscoveryReport`].
///
/// Provider-name collisions between static and dynamic contributors fail closed
/// with [`CosErrorCode::DuplicateId`] without blocking healthy contributors.
pub fn reconcile_catalog_with_discovery(
    store: &dyn StoreBackend,
    actor: &str,
    cos_enabled: bool,
    contributors: &[ContributorSource],
    discovery: &ContributorDiscoveryReport,
    now_ms: i64,
) -> Result<ReconcileReport, CosError> {
    validate_key(actor, "actor")?;
    let mut report = ReconcileReport::default();
    if !cos_enabled {
        report.sweep = sweep_managed_triggers(store, actor, &CosSweepState::cos_disabled(), now_ms)?;
        report.writes_performed = report.sweep.writes_performed;
        return Ok(report);
    }

    let mut by_name: BTreeMap<&str, ContributorEntry<'_>> = BTreeMap::new();
    let mut duplicate_names: BTreeSet<String> = BTreeSet::new();
    for src in contributors {
        if by_name
            .insert(src.name.as_str(), ContributorEntry::Static(src))
            .is_some()
        {
            duplicate_names.insert(src.name.clone());
        }
    }
    for dyn_c in &discovery.contributors {
        if by_name
            .insert(dyn_c.source.name.as_str(), ContributorEntry::Dynamic(dyn_c))
            .is_some()
        {
            duplicate_names.insert(dyn_c.source.name.clone());
        }
    }
    for bad in &discovery.invalid_providers {
        if by_name.contains_key(bad.as_str()) {
            duplicate_names.insert(bad.clone());
        }
    }

    let mut sweep_state = CosSweepState {
        cos_enabled: true,
        invalid_providers: discovery.invalid_providers.clone(),
        ..CosSweepState::default()
    };
    report.diagnostics.extend(discovery.diagnostics.iter().cloned());
    let mut loaded_list = Vec::new();

    for (name, entry) in by_name {
        if duplicate_names.contains(name) {
            sweep_state.invalid_providers.insert(name.to_string());
            report.diagnostics.push(ReconcileDiagnostic {
                provider_pkg: name.to_string(),
                error: CosError::at(
                    CosErrorCode::DuplicateId,
                    "contributors",
                    format!("duplicate contributor entry for '{name}'"),
                ),
            });
            continue;
        }
        let (src, loaded_res) = match entry {
            ContributorEntry::Static(src) => {
                if !src.enabled {
                    continue;
                }
                (src, load_contributor(src))
            }
            ContributorEntry::Dynamic(dyn_c) => {
                if !dyn_c.source.enabled {
                    continue;
                }
                (
                    &dyn_c.source,
                    Ok(Some(LoadedContributor::Manifest(
                        &dyn_c.source,
                        dyn_c.validated.clone(),
                        dyn_c.sha256.clone(),
                    ))),
                )
            }
        };
        match loaded_res {
            Ok(Some(loaded)) => {
                if !matches!(src.ring, TrustRing::Ring3b | TrustRing::Ring0) {
                    sweep_state.enabled_providers.insert(name.to_string());
                }
                loaded_list.push(loaded);
            }
            Ok(None) => {
                if !matches!(src.ring, TrustRing::Ring3b | TrustRing::Ring0) {
                    sweep_state.enabled_providers.insert(name.to_string());
                }
            }
            Err(error) => {
                sweep_state.invalid_providers.insert(name.to_string());
                report.diagnostics.push(ReconcileDiagnostic {
                    provider_pkg: name.to_string(),
                    error,
                });
            }
        }
    }

    for loaded in &loaded_list {
        let pkg = match loaded {
            LoadedContributor::Manifest(src, _, _) | LoadedContributor::EmptyDir(src) => {
                src.name.clone()
            }
        };
        match plan_and_commit_contributor(store, actor, loaded) {
            Ok(delta) => {
                report.upserted_loops += delta.upserted_loops;
                report.upserted_triggers += delta.upserted_triggers;
                report.retired_loops += delta.retired_loops;
                report.retired_triggers += delta.retired_triggers;
                report.drifted_bindings += delta.drifted_bindings;
                report.paused_runs += delta.paused_runs;
                report.upserted_edges += delta.upserted_edges;
                report.deleted_edges += delta.deleted_edges;
                report.unchanged_nodes += delta.unchanged_nodes;
                if delta.wrote {
                    report.writes_performed += 1;
                }
                if let Some(diff) = delta.upgrade_diff {
                    report.upgrade_diffs.push(diff);
                }
                sweep_state.paused_bindings.extend(delta.paused_bindings);
                sweep_state.paused_runs.extend(delta.paused_run_reasons);
                sweep_state
                    .retired_triggers
                    .extend(delta.retired_trigger_refs);
            }
            Err(error) => {
                sweep_state.enabled_providers.remove(&pkg);
                sweep_state.invalid_providers.insert(pkg.clone());
                report.diagnostics.push(ReconcileDiagnostic {
                    provider_pkg: pkg,
                    error,
                });
            }
        }
    }

    disable_inactive_providers(
        store,
        actor,
        &sweep_state.enabled_providers,
        &sweep_state.invalid_providers,
        &mut report,
    )?;

    report.sweep = sweep_managed_triggers(store, actor, &sweep_state, now_ms)?;
    report.writes_performed += report.sweep.writes_performed;
    Ok(report)
}

fn replace_status_tag(tags: &[String], from: &str, to: &str) -> Vec<String> {
    let from_tag = format!("{TAG_PREFIX_STATUS}{from}");
    let to_tag = format!("{TAG_PREFIX_STATUS}{to}");
    let mut set = normalized_tag_set(tags);
    if set.remove(&from_tag) {
        set.insert(to_tag);
    }
    set.into_iter().collect()
}

/// Atomically records a verified human `Directive` approval for a contributor's
/// exact `expected_sha256`, clearing `pending_upgrade_diff` and moving
/// `status:pending_approval` definitions to `status:available` (and optionally
/// matching `cos.loop_binding` nodes to `status:active`).
pub fn approve_manifest_upgrade(
    store: &dyn StoreBackend,
    req: &ApproveManifestUpgradeReq,
) -> Result<ApproveManifestUpgradeReport, CosError> {
    let caller = req.caller_principal.trim();
    if caller != req.caller_principal || !is_human_principal(caller) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "caller_principal",
            format!("'{}' must be a canonical human:* principal", req.caller_principal),
        ));
    }
    if req.provenance != CommitProvenance::Directive {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "provenance",
            "manifest approval requires verified Directive provenance",
        ));
    }
    validate_key(&req.provider_pkg, "provider_pkg")?;
    if !is_lower_sha256_hex(&req.expected_sha256) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            "expected_sha256",
            "expected_sha256 must be 64 lowercase hex characters",
        ));
    }

    let snap = CatalogSnapshot::load(store)?;
    let pkg = req.provider_pkg.as_str();
    let mut pre = Vec::new();
    let mut ops = Vec::new();
    let mut loop_ids = BTreeSet::new();
    let mut matched_defs = 0usize;
    let mut out = ApproveManifestUpgradeReport::default();

    let mut stage_def = |node: &Node| -> Result<bool, CosError> {
        let Some(mut map) = node.body.as_object().cloned() else {
            return Err(CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                "catalog definition body must be a JSON object",
            ));
        };
        let actual_sha = map
            .get("provider_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CosError::at(
                    CosErrorCode::ParseError,
                    &node.id,
                    "catalog definition missing string provider_sha256",
                )
            })?;
        if actual_sha != req.expected_sha256 {
            return Err(CosError::at(
                CosErrorCode::SealMismatch,
                &node.id,
                format!(
                    "provider_sha256 '{actual_sha}' does not match expected '{}'",
                    req.expected_sha256
                ),
            ));
        }
        map.insert("approved_by".into(), Value::String(caller.to_string()));
        map.insert(
            "approved_sha256".into(),
            Value::String(req.expected_sha256.clone()),
        );
        map.remove(FIELD_PENDING_UPGRADE_DIFF);
        let next_body = Value::Object(map);
        let next_tags = replace_status_tag(
            &node.tags,
            CatalogStatus::PendingApproval.as_str(),
            CatalogStatus::Available.as_str(),
        );
        if next_body == node.body && normalized_tag_set(&node.tags) == normalized_tag_set(&next_tags)
        {
            return Ok(false);
        }
        pre.push(Precondition::NodeVersion {
            id: node.id.clone(),
            expected: node.version,
        });
        ops.push(CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: next_body,
        });
        Ok(true)
    };

    for node in snap.triggers.values() {
        if def_provider_pkg(node).as_deref() != Some(pkg)
            || has_exact_status(node, CatalogStatus::Retired.as_str())
        {
            continue;
        }
        matched_defs += 1;
        if stage_def(node)? {
            out.approved_triggers += 1;
        }
    }
    for node in snap.loops.values() {
        if def_provider_pkg(node).as_deref() != Some(pkg)
            || has_exact_status(node, CatalogStatus::Retired.as_str())
        {
            continue;
        }
        matched_defs += 1;
        loop_ids.insert(node.id.clone());
        if stage_def(node)? {
            out.approved_loops += 1;
        }
    }
    if matched_defs == 0 {
        return Err(CosError::at(
            CosErrorCode::NotFound,
            "provider_pkg",
            format!("no active catalog definitions found for provider '{pkg}'"),
        ));
    }

    if req.approve_bindings {
        for binding in &snap.bindings {
            let Some(lid) = binding_loop_def_id(binding) else {
                continue;
            };
            if !loop_ids.contains(lid) {
                continue;
            }
            let already_sha = binding
                .body
                .get("approved_sha256")
                .and_then(Value::as_str)
                == Some(req.expected_sha256.as_str());
            let is_pending = has_exact_status(binding, CatalogStatus::PendingApproval.as_str());
            if already_sha && !is_pending {
                continue;
            }
            pre.push(Precondition::NodeVersion {
                id: binding.id.clone(),
                expected: binding.version,
            });
            ops.push(CommitOp::PatchNode {
                id: binding.id.clone(),
                patch: json!({
                    "approved_by": caller,
                    "approved_sha256": req.expected_sha256,
                }),
                actor: caller.to_string(),
            });
            if is_pending {
                append_status_tag_ops(binding, STATUS_ACTIVE, caller, &mut ops);
            }
            out.approved_bindings += 1;
        }
    }

    if ops.is_empty() {
        return Ok(out);
    }
    let meta = CommitMeta {
        provenance: Some(CommitProvenance::Directive),
        ..CommitMeta::default()
    };
    let receipt = store
        .commit_with_meta(caller, &pre, &ops, &meta)
        .map_err(|err| map_commit_err(pkg, err))?;
    out.store_seq = receipt.head_seq;
    Ok(out)
}
