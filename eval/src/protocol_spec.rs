//! Recursive `ProtocolSpec`, typed actuator-bound `AblationKnob`s, deterministic two-part
//! identity (`spec_hash` + `resolved_digest`), and fail-closed `toml_edit` materialization.
//!
//! A **harness** is a single-actor protocol coordinating across time (`TopologySpec::Solo`).
//! An **orchestration** is a `1..N`-actor protocol coordinating across space and time, composing
//! an inner `ProtocolSpec` per [`RoleBinding`] (either inline or by reference).

use crate::runner::is_runner_only_eval_env_key;
use crate::types::{
    is_valid_env_key, sha256_file_no_symlink, sha256_hex, to_canonical_json_ascii,
    DeliverableContract, TaskDimension,
};
use impromptu_core::protocol::ScopeBudget;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, Value as EditValue};

pub const PROTOCOL_SPEC_SCHEMA_VERSION: u32 = 1;
pub const MAX_PROTOCOL_DEPTH: usize = 8;
pub const DEFAULT_STORE_TOPOLOGY_GRACE_SECS: u64 = 5;

/// Broad architectural family for Level-3 cross-class comparison.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolClass {
    SoloReact,
    SoloPlanVerify,
    SoloExternalHarness,
    WorkerReviewer,
    LeadWorkerReviewer,
    ParallelSwarm,
    DebateEnsemble,
    LoopSupervisor,
    ExternalOrchestrator,
    Custom(String),
}

impl ProtocolClass {
    pub fn as_label(&self) -> String {
        match self {
            Self::SoloReact => "solo_react".into(),
            Self::SoloPlanVerify => "solo_plan_verify".into(),
            Self::SoloExternalHarness => "solo_external_harness".into(),
            Self::WorkerReviewer => "worker_reviewer".into(),
            Self::LeadWorkerReviewer => "lead_worker_reviewer".into(),
            Self::ParallelSwarm => "parallel_swarm".into(),
            Self::DebateEnsemble => "debate_ensemble".into(),
            Self::LoopSupervisor => "loop_supervisor".into(),
            Self::ExternalOrchestrator => "external_orchestrator".into(),
            Self::Custom(name) => format!("custom:{name}"),
        }
    }
}

/// Immutable version and provenance pin for a [`ProtocolSpec`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub protocol_id: String,
    pub semver_or_tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcs_rev: Option<String>,
    #[serde(default)]
    pub vcs_dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_ref: Option<String>,
    /// SHA-256 of the canonical declared [`ProtocolSpec`] (populated on `resolve()`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub spec_hash: String,
    /// SHA-256 binding `spec_hash`, resolved models, binaries, configs, packages, stack layers,
    /// skills, overlays, and inner-protocol `resolved_digest`s (populated on `resolve()`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub resolved_digest: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub artifact_digests: BTreeMap<String, String>,
}

/// Scope affected by an [`AblationKnob`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnobScope {
    Harness,
    Orchestration,
    Role(String),
}

/// Typed value carried by an [`AblationKnob`] default or override (rejects tables/nulls/NaN).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum KnobValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    StringList(Vec<String>),
}

impl KnobValue {
    pub fn as_cli_string(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => f.to_string(),
            Self::String(s) => s.clone(),
            Self::StringList(xs) => xs.join(","),
        }
    }

    pub fn to_toml_edit_value(&self) -> Result<EditValue, String> {
        match self {
            Self::Bool(b) => Ok(EditValue::from(*b)),
            Self::Int(i) => Ok(EditValue::from(*i)),
            Self::Float(f) => {
                if !f.is_finite() {
                    return Err(format!("non-finite float knob value: {f}"));
                }
                Ok(EditValue::from(*f))
            }
            Self::String(s) => Ok(EditValue::from(s.as_str())),
            Self::StringList(xs) => {
                let mut arr = Array::new();
                for x in xs {
                    arr.push(x.as_str());
                }
                Ok(EditValue::Array(arr))
            }
        }
    }

    pub fn to_json_value(&self) -> Result<serde_json::Value, String> {
        match self {
            Self::Bool(b) => Ok(serde_json::Value::Bool(*b)),
            Self::Int(i) => Ok(serde_json::Value::Number((*i).into())),
            Self::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .ok_or_else(|| format!("non-finite float knob value: {f}")),
            Self::String(s) => Ok(serde_json::Value::String(s.clone())),
            Self::StringList(xs) => Ok(serde_json::Value::Array(
                xs.iter().cloned().map(serde_json::Value::String).collect(),
            )),
        }
    }
}

/// Typed schema domain for an [`AblationKnob`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnobDomain {
    Bool,
    Int { min: i64, max: i64 },
    Float { min: f64, max: f64 },
    Enum { values: Vec<String> },
    StringList,
    OverlayPath,
}

impl KnobDomain {
    pub fn validate_schema(&self, key: &str) -> Result<(), String> {
        match self {
            Self::Bool | Self::StringList | Self::OverlayPath => Ok(()),
            Self::Int { min, max } => {
                if min > max {
                    Err(format!("knob '{key}': int domain min ({min}) > max ({max})"))
                } else {
                    Ok(())
                }
            }
            Self::Float { min, max } => {
                if !min.is_finite() || !max.is_finite() || min > max {
                    Err(format!("knob '{key}': invalid float domain [{min}, {max}]"))
                } else {
                    Ok(())
                }
            }
            Self::Enum { values } => {
                if values.is_empty() {
                    return Err(format!("knob '{key}': enum domain must not be empty"));
                }
                let mut seen = BTreeSet::new();
                for v in values {
                    if v.trim().is_empty() {
                        return Err(format!("knob '{key}': enum domain contains empty value"));
                    }
                    if !seen.insert(v.as_str()) {
                        return Err(format!("knob '{key}': duplicate enum value '{v}'"));
                    }
                }
                Ok(())
            }
        }
    }

    pub fn validate_value(&self, key: &str, val: &KnobValue) -> Result<(), String> {
        match (self, val) {
            (Self::Bool, KnobValue::Bool(_)) => Ok(()),
            (Self::Int { min, max }, KnobValue::Int(v)) => {
                if v < min || v > max {
                    Err(format!("knob '{key}': int value {v} outside [{min}, {max}]"))
                } else {
                    Ok(())
                }
            }
            (Self::Float { min, max }, KnobValue::Float(v)) => {
                if !v.is_finite() || v < min || v > max {
                    Err(format!("knob '{key}': float value {v} outside [{min}, {max}]"))
                } else {
                    Ok(())
                }
            }
            (Self::Enum { values }, KnobValue::String(s)) => {
                if values.iter().any(|v| v == s) {
                    Ok(())
                } else {
                    Err(format!(
                        "knob '{key}': value '{s}' not in allowed enum [{}]",
                        values.join(", ")
                    ))
                }
            }
            (Self::StringList, KnobValue::StringList(_)) => Ok(()),
            (Self::OverlayPath, KnobValue::String(s)) => {
                if s.contains('\0') {
                    Err(format!("knob '{key}': overlay path must not contain NUL"))
                } else {
                    Ok(())
                }
            }
            _ => Err(format!("knob '{key}': value {val:?} does not match domain {self:?}")),
        }
    }

    /// Returns a canonical disabled/off value for `leave_one_out` expansion when unambiguous.
    pub fn default_off_value(&self) -> Option<KnobValue> {
        match self {
            Self::Bool => Some(KnobValue::Bool(false)),
            Self::Int { min, .. } => Some(KnobValue::Int(*min)),
            Self::Float { min, .. } => Some(KnobValue::Float(*min)),
            Self::StringList => Some(KnobValue::StringList(Vec::new())),
            Self::OverlayPath => Some(KnobValue::String(String::new())),
            Self::Enum { values } => values
                .iter()
                .find(|v| matches!(v.as_str(), "none" | "off" | "disabled"))
                .cloned()
                .map(KnobValue::String),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayMode {
    Add,
    Replace,
    Remove,
}

/// Typed mutable field on a [`RoleBinding`] targeted by [`KnobBinding::RoleField`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleFieldKind {
    Count,
    Model,
    Effort,
    WorkspaceMode,
    Harness,
}

/// Concrete runtime actuator for an [`AblationKnob`]. Unbound documentation-only knobs are
/// unrepresentable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnobBinding {
    /// Sets a dotted TOML path in the materialized `config.toml` via `toml_edit`.
    ConfigPath { path: String },
    /// Writes into `policy:scope:<scope_id>:<pkg>` before actors boot.
    ScopePolicy { pkg: String, json_pointer: String },
    /// Toggles a labeled `[[stack]]` directory layer when the boolean knob is `true`.
    StackLayer { label: String, path: String },
    /// Stages or removes an instruction overlay (`SKILL.md`, `AGENT.md`, `PROTOCOL.md`).
    InstructionOverlay { mode: OverlayMode },
    /// Toggles `[plugins.<plugin>].enabled` in the materialized `config.toml`.
    PluginToggle { plugin: String },
    /// Mutates a typed field on a named [`RoleBinding`].
    RoleField { role: String, field: RoleFieldKind },
    /// Appends a `--flag` (or `--flag <value>`) to the driver invocation.
    CliFlag { flag: String },
    /// Sets a validated, non-runner-only environment variable on the candidate process.
    EnvVar { name: String },
}

/// Typed, schema-checked ablation knob bound to a real actuator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AblationKnob {
    /// Optional in TOML when keyed inside `[knobs."<key>"]`; must match the map key if provided.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    pub scope: KnobScope,
    pub domain: KnobDomain,
    pub default: KnobValue,
    pub binding: KnobBinding,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exercises: Vec<TaskDimension>,
}

/// Returns grounded, typed [`AblationKnob`] definitions for standard Impromptu runtime seams.
pub fn standard_knobs() -> BTreeMap<String, AblationKnob> {
    let entries = [
        AblationKnob {
            key: "review.quorum".into(),
            scope: KnobScope::Orchestration,
            domain: KnobDomain::Int { min: 0, max: 4 },
            default: KnobValue::Int(1),
            binding: KnobBinding::ConfigPath {
                path: "plugins.review_gate.default_required_approvals".into(),
            },
            exercises: vec![TaskDimension::ReviewRejectionLoops, TaskDimension::VerificationRigor],
        },
        AblationKnob {
            key: "compaction.background_threshold_ratio".into(),
            scope: KnobScope::Harness,
            domain: KnobDomain::Float { min: 0.10, max: 0.95 },
            default: KnobValue::Float(0.70),
            binding: KnobBinding::ConfigPath {
                path: "plugins.compaction.background_threshold_ratio".into(),
            },
            exercises: vec![TaskDimension::ContextPressure],
        },
        AblationKnob {
            key: "advisor.enabled".into(),
            scope: KnobScope::Harness,
            domain: KnobDomain::Bool,
            default: KnobValue::Bool(false),
            binding: KnobBinding::ConfigPath { path: "models.advisor.enabled".into() },
            exercises: vec![TaskDimension::VerificationRigor, TaskDimension::AmbiguityEscalation],
        },
        AblationKnob {
            key: "fast_track.enabled".into(),
            scope: KnobScope::Orchestration,
            domain: KnobDomain::Bool,
            default: KnobValue::Bool(false),
            binding: KnobBinding::ConfigPath { path: "swarm.review_fast_track.enabled".into() },
            exercises: vec![TaskDimension::ReviewRejectionLoops],
        },
        AblationKnob {
            key: "topology.reviewer_count".into(),
            scope: KnobScope::Orchestration,
            domain: KnobDomain::Int { min: 0, max: 8 },
            default: KnobValue::Int(1),
            binding: KnobBinding::RoleField {
                role: "reviewer".into(),
                field: RoleFieldKind::Count,
            },
            exercises: vec![
                TaskDimension::ReviewRejectionLoops,
                TaskDimension::DisjointDecomposition,
            ],
        },
        AblationKnob {
            key: "context.budget_tokens".into(),
            scope: KnobScope::Harness,
            domain: KnobDomain::Int { min: 1024, max: 4_000_000 },
            default: KnobValue::Int(256_000),
            binding: KnobBinding::CliFlag { flag: "--context-tokens".into() },
            exercises: vec![TaskDimension::ContextPressure],
        },
    ];
    entries.into_iter().map(|k| (k.key.clone(), k)).collect()
}

/// How a [`RoleBinding`] selects its concrete model identifier.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelBinding {
    Explicit {
        id: String,
    },
    #[default]
    InheritExperiment,
    Tier {
        name: String,
    },
}

/// Experiment-level model bindings (`default` plus optional named tiers).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelMap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tiers: BTreeMap<String, String>,
}

impl ModelMap {
    pub fn with_default(model: impl Into<String>) -> Self {
        Self { default: Some(model.into()), tiers: BTreeMap::new() }
    }

    pub fn resolve(&self, role: &str, binding: &ModelBinding) -> Result<String, String> {
        match binding {
            ModelBinding::Explicit { id } => {
                let t = id.trim();
                (!t.is_empty())
                    .then(|| t.to_string())
                    .ok_or_else(|| format!("role '{role}': explicit model id must not be empty"))
            }
            ModelBinding::InheritExperiment => self
                .default
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    format!("role '{role}': inherits experiment model, but models.default is unset")
                }),
            ModelBinding::Tier { name } => self
                .tiers
                .get(name)
                .or(self.default.as_ref())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    format!(
                        "role '{role}': model tier '{name}' is unset and models.default is unset"
                    )
                }),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalWorkspaceMode {
    #[default]
    Shared,
    IsolatedWorktree,
    ReadOnly,
}

impl EvalWorkspaceMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "shared" => Ok(Self::Shared),
            "isolated_worktree" => Ok(Self::IsolatedWorktree),
            "read_only" => Ok(Self::ReadOnly),
            other => Err(format!(
                "invalid workspace_mode '{other}': expected shared, isolated_worktree, or read_only"
            )),
        }
    }
}

/// One role slot in a [`TopologySpec`], optionally composing an inner [`ProtocolSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleBinding {
    pub role: String,
    pub count: u32,
    /// Reference (registry key or relative `.toml` path) to an inner [`ProtocolSpec`].
    /// Mutually exclusive with `inner_protocol`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Inline recursive inner [`ProtocolSpec`]. Mutually exclusive with `harness`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_protocol: Option<Box<ProtocolSpec>>,
    #[serde(default)]
    pub model: ModelBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub workspace_mode: EvalWorkspaceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ScopeBudget>,
}

/// Single-actor (harness) or multi-actor (orchestration) topology.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TopologySpec {
    Solo { role: Box<RoleBinding> },
    StaticGraph { roles: Vec<RoleBinding>, entry_role: String },
    DynamicPool { coordinators: Vec<RoleBinding>, pools: Vec<RoleBinding>, entry_role: String },
    External { declared_roles: Vec<String> },
}

impl TopologySpec {
    pub fn roles(&self) -> Vec<&RoleBinding> {
        match self {
            Self::Solo { role } => vec![role.as_ref()],
            Self::StaticGraph { roles, .. } => roles.iter().collect(),
            Self::DynamicPool { coordinators, pools, .. } => {
                coordinators.iter().chain(pools.iter()).collect()
            }
            Self::External { .. } => Vec::new(),
        }
    }

    pub fn roles_mut(&mut self) -> Vec<&mut RoleBinding> {
        match self {
            Self::Solo { role } => vec![role.as_mut()],
            Self::StaticGraph { roles, .. } => roles.iter_mut().collect(),
            Self::DynamicPool { coordinators, pools, .. } => {
                coordinators.iter_mut().chain(pools.iter_mut()).collect()
            }
            Self::External { .. } => Vec::new(),
        }
    }

    pub fn entry_role(&self) -> Option<&str> {
        match self {
            Self::Solo { role } => Some(role.role.as_str()),
            Self::StaticGraph { entry_role, .. } | Self::DynamicPool { entry_role, .. } => {
                Some(entry_role.as_str())
            }
            Self::External { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreTopologyBackend {
    #[default]
    Sqlite,
    StoreHttp,
}

fn default_imp_bin() -> String {
    "imp".into()
}

fn default_grace_secs() -> u64 {
    DEFAULT_STORE_TOPOLOGY_GRACE_SECS
}

/// Execution driver declared by a [`ProtocolSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DriverSpec {
    ImpCli {
        #[serde(default = "default_imp_bin")]
        bin: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skills: Option<PathBuf>,
    },
    StoreTopology {
        #[serde(default = "default_imp_bin")]
        bin: String,
        #[serde(default)]
        store_backend: StoreTopologyBackend,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        store_target: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skills: Option<PathBuf>,
        #[serde(default = "default_grace_secs")]
        post_done_grace_secs: u64,
        #[serde(default)]
        keep_alive: bool,
    },
    AgentRuntimeV1 {
        plugin_manifest: PathBuf,
    },
    ExternalCmd {
        cmd: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
}

impl DriverSpec {
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::ImpCli { .. } => "imp_cli",
            Self::StoreTopology { .. } => "store_topology",
            Self::AgentRuntimeV1 { .. } => "agent_runtime_v1",
            Self::ExternalCmd { .. } => "external_cmd",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackLayerRef {
    pub label: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProtocolCapabilities {
    pub multi_turn: bool,
    pub subagents: bool,
    pub store_seed: bool,
    pub human_escalation: bool,
    pub proxy_meterable: bool,
}

/// Declarative, content-addressed evaluation manifest unifying single-agent harnesses and
/// multi-agent orchestrations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolSpec {
    pub schema_version: u32,
    pub class: ProtocolClass,
    pub version: ProtocolVersion,
    pub driver: DriverSpec,
    pub topology: TopologySpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_config: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<StackLayerRef>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub knobs: BTreeMap<String, AblationKnob>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, KnobValue>,
    #[serde(default)]
    pub prompt_contract: DeliverableContract,
    #[serde(default)]
    pub capabilities: ProtocolCapabilities,
}

impl ProtocolSpec {
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let spec: Self = toml::from_str(&raw)
            .map_err(|e| format!("invalid ProtocolSpec TOML {}: {e}", path.display()))?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validate_at_depth(0)
    }

    fn validate_at_depth(&self, depth: usize) -> Result<(), String> {
        if depth > MAX_PROTOCOL_DEPTH {
            return Err(format!(
                "ProtocolSpec recursion depth exceeds maximum ({MAX_PROTOCOL_DEPTH})"
            ));
        }
        if self.schema_version != PROTOCOL_SPEC_SCHEMA_VERSION {
            return Err(format!(
                "unsupported ProtocolSpec schema_version {} (expected {PROTOCOL_SPEC_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.version.protocol_id.trim().is_empty() {
            return Err("ProtocolSpec version.protocol_id must not be empty".into());
        }
        if self.version.semver_or_tag.trim().is_empty() {
            return Err("ProtocolSpec version.semver_or_tag must not be empty".into());
        }
        if let ProtocolClass::Custom(ref name) = self.class {
            if name.trim().is_empty() {
                return Err("ProtocolClass::Custom name must not be empty".into());
            }
        }
        validate_driver(&self.driver)?;
        let role_names = validate_topology(&self.topology, depth)?;
        for layer in &self.stack {
            if layer.label.trim().is_empty() || layer.path.as_os_str().is_empty() {
                return Err("stack layer label and path must not be empty".into());
            }
        }
        for (map_key, knob) in &self.knobs {
            if map_key.trim().is_empty() {
                return Err("knob key must not be empty".into());
            }
            if !knob.key.is_empty() && knob.key != *map_key {
                return Err(format!(
                    "knob map key '{map_key}' mismatches inline knob.key '{}'",
                    knob.key
                ));
            }
            knob.domain.validate_schema(map_key)?;
            knob.domain.validate_value(map_key, &knob.default)?;
            validate_knob_binding(map_key, &knob.domain, &knob.binding, &role_names)?;
        }
        for (k, v) in &self.values {
            let knob = self.knobs.get(k).ok_or_else(|| {
                format!(
                    "protocol '{}': unknown knob override '{k}' (not declared in [knobs])",
                    self.version.protocol_id
                )
            })?;
            knob.domain.validate_value(k, v)?;
        }
        Ok(())
    }

    /// Returns a validated clone with `overrides` merged into `self.values`.
    pub fn with_overrides(&self, overrides: &BTreeMap<String, KnobValue>) -> Result<Self, String> {
        let mut next = self.clone();
        for (k, v) in overrides {
            let knob = next.knobs.get(k).ok_or_else(|| {
                format!(
                    "protocol '{}': unknown knob override '{k}' (not declared in [knobs])",
                    next.version.protocol_id
                )
            })?;
            knob.domain.validate_value(k, v)?;
            next.values.insert(k.clone(), v.clone());
        }
        next.validate()?;
        Ok(next)
    }

    /// Returns effective knob values (every declared knob's default overlaid by `self.values`).
    pub fn effective_knobs(&self) -> Result<BTreeMap<String, KnobValue>, String> {
        self.validate()?;
        let mut out = BTreeMap::new();
        for (k, knob) in &self.knobs {
            out.insert(
                k.clone(),
                self.values.get(k).cloned().unwrap_or_else(|| knob.default.clone()),
            );
        }
        Ok(out)
    }

    fn canonical_for_hash(&self) -> Result<Self, String> {
        let mut c = self.clone();
        c.version.spec_hash.clear();
        c.version.resolved_digest.clear();
        c.version.artifact_digests.clear();
        for (k, knob) in &mut c.knobs {
            knob.key = k.clone();
        }
        let mut eff = BTreeMap::new();
        for (k, knob) in &c.knobs {
            eff.insert(k.clone(), c.values.get(k).cloned().unwrap_or_else(|| knob.default.clone()));
        }
        c.values = eff;
        for role in c.topology.roles_mut() {
            if let Some(ref inner) = role.inner_protocol {
                role.inner_protocol = Some(Box::new(inner.canonical_for_hash()?));
            }
        }
        Ok(c)
    }

    /// Computes the deterministic SHA-256 `spec_hash` of the declarative manifest (excluding
    /// resolved runtime hashes, normalizing inline knob keys and effective default values).
    pub fn compute_spec_hash(&self) -> Result<String, String> {
        self.validate()?;
        let canonical = self.canonical_for_hash()?;
        let json = to_canonical_json_ascii(&canonical)?;
        let mut h = Sha256::new();
        h.update(b"impromptu-protocol-spec-v1\n");
        h.update(json.as_bytes());
        Ok(hex::encode(h.finalize()))
    }
}

fn validate_driver(driver: &DriverSpec) -> Result<(), String> {
    match driver {
        DriverSpec::ImpCli { bin, .. } => {
            if bin.trim().is_empty() {
                return Err("driver.imp_cli.bin must not be empty".into());
            }
        }
        DriverSpec::StoreTopology { bin, store_backend, store_target, .. } => {
            if bin.trim().is_empty() {
                return Err("driver.store_topology.bin must not be empty".into());
            }
            if *store_backend == StoreTopologyBackend::StoreHttp
                && store_target.as_deref().is_none_or(|s| s.trim().is_empty())
            {
                return Err(
                    "driver.store_topology with store_backend='store_http' requires store_target"
                        .into(),
                );
            }
            if let Some(ref target) = store_target {
                let t = target.trim();
                if impromptu_store::redact_store_url_secrets(t) != t {
                    return Err(
                        "driver.store_topology.store_target must not embed credentials".into()
                    );
                }
            }
        }
        DriverSpec::AgentRuntimeV1 { plugin_manifest } => {
            if plugin_manifest.as_os_str().is_empty() {
                return Err("driver.agent_runtime_v1.plugin_manifest must not be empty".into());
            }
        }
        DriverSpec::ExternalCmd { cmd, env } => {
            if cmd.trim().is_empty() {
                return Err("driver.external_cmd.cmd must not be empty".into());
            }
            for k in env.keys() {
                if !is_valid_env_key(k) || is_runner_only_eval_env_key(k) {
                    return Err(format!("driver.external_cmd.env: disallowed key '{k}'"));
                }
            }
        }
    }
    Ok(())
}

fn validate_topology(topology: &TopologySpec, depth: usize) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    match topology {
        TopologySpec::Solo { role } => {
            if role.count != 1 {
                return Err(format!(
                    "solo topology role '{}' must have count == 1, got {}",
                    role.role, role.count
                ));
            }
            validate_role(role, depth, &mut names)?;
        }
        TopologySpec::StaticGraph { roles, entry_role } => {
            if roles.is_empty() {
                return Err("static_graph topology must declare at least one role".into());
            }
            for r in roles {
                validate_role(r, depth, &mut names)?;
            }
            check_entry_role(roles.iter(), entry_role)?;
        }
        TopologySpec::DynamicPool { coordinators, pools, entry_role } => {
            if coordinators.is_empty() && pools.is_empty() {
                return Err("dynamic_pool topology must declare at least one role".into());
            }
            for r in coordinators.iter().chain(pools.iter()) {
                validate_role(r, depth, &mut names)?;
            }
            check_entry_role(coordinators.iter().chain(pools.iter()), entry_role)?;
        }
        TopologySpec::External { declared_roles } => {
            for r in declared_roles {
                if r.trim().is_empty() || !names.insert(r.clone()) {
                    return Err(format!("invalid or duplicate external role '{r}'"));
                }
            }
        }
    }
    Ok(names)
}

fn check_entry_role<'a>(
    mut roles: impl Iterator<Item = &'a RoleBinding>,
    entry_role: &str,
) -> Result<(), String> {
    let Some(entry) = roles.find(|r| r.role == entry_role) else {
        return Err(format!("topology entry_role '{entry_role}' is not declared in roles"));
    };
    if entry.count == 0 {
        return Err(format!("topology entry_role '{entry_role}' must have count >= 1"));
    }
    Ok(())
}

fn validate_role(
    role: &RoleBinding,
    depth: usize,
    names: &mut BTreeSet<String>,
) -> Result<(), String> {
    let r = role.role.trim();
    if r.is_empty()
        || r != role.role
        || r.contains(['/', '\\', '\0'])
        || r.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid role name '{}'", role.role));
    }
    if !names.insert(role.role.clone()) {
        return Err(format!("duplicate role name '{}'", role.role));
    }
    if role.harness.is_some() && role.inner_protocol.is_some() {
        return Err(format!(
            "role '{}': specify either 'harness' or 'inner_protocol', not both",
            role.role
        ));
    }
    if let Some(ref h) = role.harness {
        if h.trim().is_empty() {
            return Err(format!("role '{}': harness reference must not be empty", role.role));
        }
    }
    if let Some(ref budget) = role.budget {
        budget.validate().map_err(|e| format!("role '{}': {e}", role.role))?;
    }
    if let Some(ref inner) = role.inner_protocol {
        inner.validate_at_depth(depth + 1)?;
    }
    Ok(())
}

fn validate_knob_binding(
    key: &str,
    domain: &KnobDomain,
    binding: &KnobBinding,
    role_names: &BTreeSet<String>,
) -> Result<(), String> {
    match binding {
        KnobBinding::ConfigPath { path } => {
            if path.is_empty() || path.split('.').any(|seg| seg.trim().is_empty()) {
                return Err(format!("knob '{key}': invalid config_path '{path}'"));
            }
        }
        KnobBinding::ScopePolicy { pkg, json_pointer } => {
            if pkg.trim().is_empty() {
                return Err(format!("knob '{key}': scope_policy.pkg must not be empty"));
            }
            if !json_pointer.is_empty() && !json_pointer.starts_with('/') {
                return Err(format!(
                    "knob '{key}': scope_policy.json_pointer must be empty or start with '/'"
                ));
            }
        }
        KnobBinding::StackLayer { label, path } => {
            if !matches!(domain, KnobDomain::Bool) {
                return Err(format!("knob '{key}': stack_layer binding requires bool domain"));
            }
            if label.trim().is_empty() || path.trim().is_empty() {
                return Err(format!("knob '{key}': stack_layer label and path must not be empty"));
            }
        }
        KnobBinding::InstructionOverlay { .. } => {
            if !matches!(domain, KnobDomain::OverlayPath | KnobDomain::StringList) {
                return Err(format!(
                    "knob '{key}': instruction_overlay requires overlay_path or string_list domain"
                ));
            }
        }
        KnobBinding::PluginToggle { plugin } => {
            if !matches!(domain, KnobDomain::Bool) {
                return Err(format!("knob '{key}': plugin_toggle binding requires bool domain"));
            }
            if plugin.trim().is_empty() || plugin.contains('.') {
                return Err(format!("knob '{key}': invalid plugin_toggle name '{plugin}'"));
            }
        }
        KnobBinding::RoleField { role, field } => {
            if !role_names.contains(role) {
                return Err(format!("knob '{key}': role_field targets unknown role '{role}'"));
            }
            match field {
                RoleFieldKind::Count if !matches!(domain, KnobDomain::Int { min, .. } if *min >= 0) =>
                {
                    return Err(format!(
                        "knob '{key}': role_field 'count' requires int domain with min >= 0"
                    ));
                }
                RoleFieldKind::Model
                | RoleFieldKind::Effort
                | RoleFieldKind::WorkspaceMode
                | RoleFieldKind::Harness
                    if !matches!(domain, KnobDomain::Enum { .. } | KnobDomain::OverlayPath) =>
                {
                    return Err(format!(
                        "knob '{key}': role_field '{field:?}' requires enum or overlay_path domain"
                    ));
                }
                _ => {}
            }
        }
        KnobBinding::CliFlag { flag } => {
            if !flag.starts_with("--") || flag.len() < 3 || flag.chars().any(char::is_whitespace) {
                return Err(format!(
                    "knob '{key}': invalid cli_flag '{flag}' (must start with --)"
                ));
            }
        }
        KnobBinding::EnvVar { name } => {
            if !is_valid_env_key(name) {
                return Err(format!("knob '{key}': invalid env_var name '{name}'"));
            }
            if is_runner_only_eval_env_key(name) {
                return Err(format!(
                    "knob '{key}': env_var '{name}' is reserved for the eval runner"
                ));
            }
        }
    }
    Ok(())
}

/// Inputs used to resolve a declarative [`ProtocolSpec`] into a content-addressed
/// [`ResolvedProtocol`].
#[derive(Debug, Clone, Default)]
pub struct ResolveContext {
    pub base_dir: PathBuf,
    pub models: ModelMap,
    pub allow_unpinned: bool,
    /// Optional binary path override for `imp_cli` / `store_topology` drivers.
    pub bin_override: Option<PathBuf>,
    /// Optional VCS revision override (e.g. from a versioned arm).
    pub vcs_rev_override: Option<String>,
    /// Optional in-memory registry of named inner [`ProtocolSpec`]s (e.g. `"imp.solo@1.0.0"`).
    pub registry: BTreeMap<String, ProtocolSpec>,
    /// Optional environment lookup map for `${VAR:-default}` expansion in driver `bin`.
    pub env_vars: BTreeMap<String, String>,
    /// When `true`, skips requiring the resolved executable to exist on disk (for synthetic/offline
    /// manifest inspection); hashes the literal unresolved marker instead.
    pub allow_missing_bin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedOverlay {
    pub knob: String,
    pub mode: OverlayMode,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedScopePolicy {
    pub pkg: String,
    pub json_pointer: String,
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnobAppliedReceipt {
    pub protocol_id: String,
    pub spec_hash: String,
    pub resolved_digest: String,
    pub materialized_config_sha256: String,
    pub knob_applied_sha256: String,
    pub effective_knobs: BTreeMap<String, KnobValue>,
}

/// Fully resolved, materialized, and content-addressed protocol ready for execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedProtocol {
    pub spec: ProtocolSpec,
    pub spec_hash: String,
    pub resolved_digest: String,
    pub effective_topology: TopologySpec,
    pub effective_knobs: BTreeMap<String, KnobValue>,
    pub resolved_models: BTreeMap<String, String>,
    pub resolved_bin: Option<PathBuf>,
    pub materialized_config: String,
    pub materialized_config_sha256: String,
    pub active_stack_labels: Vec<String>,
    pub cli_flags: Vec<String>,
    pub env_vars: BTreeMap<String, String>,
    pub scope_policies: Vec<AppliedScopePolicy>,
    pub overlays: Vec<AppliedOverlay>,
    /// Digests of non-knob-controlled inputs (binary, `base_config`, `packages`, static `stack`,
    /// `skills`, and inner-protocol base digests). Used by L1 confound checks.
    pub base_artifact_digests: BTreeMap<String, String>,
    /// Digests of knob-materialized inputs (`materialized_config`, toggled stack layers, overlays).
    pub knob_artifact_digests: BTreeMap<String, String>,
    /// Recursively resolved inner protocols keyed by role name.
    pub inner_protocols: BTreeMap<String, ResolvedProtocol>,
}

impl ResolvedProtocol {
    pub fn primary_model_id(&self) -> Option<&str> {
        self.effective_topology
            .entry_role()
            .and_then(|r| self.resolved_models.get(r))
            .or_else(|| self.resolved_models.values().next())
            .map(String::as_str)
    }

    pub fn knob_applied_receipt(&self) -> Result<KnobAppliedReceipt, String> {
        let payload = serde_json::json!({
            "effective_knobs": self.effective_knobs,
            "materialized_config_sha256": self.materialized_config_sha256,
            "cli_flags": self.cli_flags,
            "env_vars": self.env_vars,
            "active_stack_labels": self.active_stack_labels,
        });
        let knob_applied_sha256 = sha256_hex(to_canonical_json_ascii(&payload)?.as_bytes());
        Ok(KnobAppliedReceipt {
            protocol_id: self.spec.version.protocol_id.clone(),
            spec_hash: self.spec_hash.clone(),
            resolved_digest: self.resolved_digest.clone(),
            materialized_config_sha256: self.materialized_config_sha256.clone(),
            knob_applied_sha256,
            effective_knobs: self.effective_knobs.clone(),
        })
    }
}

/// Resolves a [`ProtocolSpec`] (plus optional knob `overrides`) recursively and computes both
/// `spec_hash` and `resolved_digest`.
pub fn resolve_protocol(
    spec: &ProtocolSpec,
    overrides: &BTreeMap<String, KnobValue>,
    ctx: &ResolveContext,
) -> Result<ResolvedProtocol, String> {
    let mut visiting = BTreeSet::new();
    resolve_inner(spec, overrides, ctx, 0, &mut visiting)
}

struct MaterializedKnobs {
    topology: TopologySpec,
    config_text: String,
    active_stack_labels: Vec<String>,
    cli_flags: Vec<String>,
    env_vars: BTreeMap<String, String>,
    scope_policies: Vec<AppliedScopePolicy>,
    overlays: Vec<AppliedOverlay>,
    knob_digests: BTreeMap<String, String>,
}

fn resolve_inner(
    raw_spec: &ProtocolSpec,
    overrides: &BTreeMap<String, KnobValue>,
    ctx: &ResolveContext,
    depth: usize,
    visiting: &mut BTreeSet<String>,
) -> Result<ResolvedProtocol, String> {
    if depth > MAX_PROTOCOL_DEPTH {
        return Err(format!("ProtocolSpec recursion depth exceeds maximum ({MAX_PROTOCOL_DEPTH})"));
    }
    let mut spec = raw_spec.with_overrides(overrides)?;
    if let Some(ref rev) = ctx.vcs_rev_override {
        spec.version.vcs_rev = Some(rev.clone());
    }
    if !ctx.allow_unpinned && spec.version.vcs_rev.as_deref().is_none_or(|s| s.trim().is_empty()) {
        return Err(format!(
            "protocol '{}' is missing version.vcs_rev (pass --allow-unpinned to override)",
            spec.version.protocol_id
        ));
    }
    let cycle_key = format!("{}@{}", spec.version.protocol_id, spec.version.semver_or_tag);
    if !visiting.insert(cycle_key.clone()) {
        return Err(format!("cyclic ProtocolSpec composition detected at '{cycle_key}'"));
    }
    let res = resolve_inner_body(spec, ctx, depth, visiting);
    visiting.remove(&cycle_key);
    res
}

fn resolve_inner_body(
    mut spec: ProtocolSpec,
    ctx: &ResolveContext,
    depth: usize,
    visiting: &mut BTreeSet<String>,
) -> Result<ResolvedProtocol, String> {
    let spec_hash = spec.compute_spec_hash()?;
    let effective_knobs = spec.effective_knobs()?;
    let mut base_digests = BTreeMap::new();

    let base_cfg_text = match spec.base_config.as_deref() {
        Some(rel) => {
            let p = resolve_rel(&ctx.base_dir, rel);
            let digest = sha256_file_no_symlink(&p)?;
            base_digests.insert("base_config".into(), digest);
            fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?
        }
        None => String::new(),
    };

    for (idx, pkg) in spec.packages.iter().enumerate() {
        let p = resolve_rel(&ctx.base_dir, pkg);
        let d = hash_path_tree(&p, &["protocol/eval_receipt.json", "imp-bundle.toml"])?;
        base_digests.insert(format!("package:{idx}:{}", pkg.display()), d);
    }

    let mut static_stack = Vec::new();
    for layer in &spec.stack {
        let p = resolve_rel(&ctx.base_dir, &layer.path);
        let d = hash_path_tree(&p, &["protocol/eval_receipt.json", "imp-bundle.toml"])?;
        base_digests.insert(format!("stack:{}", layer.label), d);
        static_stack.push((layer.label.clone(), p));
    }

    let resolved_bin = resolve_driver_artifacts(&spec.driver, ctx, &mut base_digests)?;
    let mat =
        materialize_knobs(&spec, &effective_knobs, &base_cfg_text, &static_stack, &ctx.base_dir)?;
    let mat_cfg_sha = sha256_hex(mat.config_text.as_bytes());
    let mut knob_digests = mat.knob_digests;
    knob_digests.insert("materialized_config".into(), mat_cfg_sha.clone());

    let mut resolved_models = BTreeMap::new();
    let mut inner_protocols = BTreeMap::new();
    let mut inner_digests = BTreeMap::new();
    for role in mat.topology.roles() {
        let model_id = ctx.models.resolve(&role.role, &role.model)?;
        resolved_models.insert(role.role.clone(), model_id.clone());
        if let Some(inner_spec) = load_inner_spec(role, ctx)? {
            let mut inner_ctx = ctx.clone();
            inner_ctx.models.default = Some(model_id);
            inner_ctx.vcs_rev_override = None;
            let resolved_inner =
                resolve_inner(&inner_spec, &BTreeMap::new(), &inner_ctx, depth + 1, visiting)?;
            inner_digests.insert(role.role.clone(), resolved_inner.resolved_digest.clone());
            base_digests
                .insert(format!("inner:{}", role.role), resolved_inner.resolved_digest.clone());
            inner_protocols.insert(role.role.clone(), resolved_inner);
        }
    }
    if matches!(mat.topology, TopologySpec::External { .. }) {
        if let Some(ref def) = ctx.models.default {
            resolved_models.insert("external".into(), def.clone());
        }
    }

    let mut all_digests = base_digests.clone();
    for (k, v) in &knob_digests {
        all_digests.insert(k.clone(), v.clone());
    }
    let digest_input = serde_json::json!({
        "spec_hash": spec_hash,
        "vcs_rev": spec.version.vcs_rev,
        "vcs_dirty": spec.version.vcs_dirty,
        "resolved_models": resolved_models,
        "artifact_digests": all_digests,
        "materialized_config_sha256": mat_cfg_sha,
        "effective_knobs": effective_knobs,
        "inner_digests": inner_digests,
    });
    let mut h = Sha256::new();
    h.update(b"impromptu-protocol-resolved-v1\n");
    h.update(to_canonical_json_ascii(&digest_input)?.as_bytes());
    let resolved_digest = hex::encode(h.finalize());

    spec.version.spec_hash = spec_hash.clone();
    spec.version.resolved_digest = resolved_digest.clone();
    spec.version.artifact_digests = all_digests;

    Ok(ResolvedProtocol {
        spec,
        spec_hash,
        resolved_digest,
        effective_topology: mat.topology,
        effective_knobs,
        resolved_models,
        resolved_bin,
        materialized_config: mat.config_text,
        materialized_config_sha256: mat_cfg_sha,
        active_stack_labels: mat.active_stack_labels,
        cli_flags: mat.cli_flags,
        env_vars: mat.env_vars,
        scope_policies: mat.scope_policies,
        overlays: mat.overlays,
        base_artifact_digests: base_digests,
        knob_artifact_digests: knob_digests,
        inner_protocols,
    })
}

fn load_inner_spec(
    role: &RoleBinding,
    ctx: &ResolveContext,
) -> Result<Option<ProtocolSpec>, String> {
    if let Some(ref inline) = role.inner_protocol {
        return Ok(Some((**inline).clone()));
    }
    let Some(ref h_ref) = role.harness else {
        return Ok(None);
    };
    if let Some(found) = ctx.registry.get(h_ref) {
        return Ok(Some(found.clone()));
    }
    let path = resolve_rel(&ctx.base_dir, Path::new(h_ref));
    if path.is_file() {
        return ProtocolSpec::load_from_path(&path).map(Some);
    }
    Err(format!(
        "role '{}': unresolved inner harness '{h_ref}' (not in registry and {} does not exist)",
        role.role,
        path.display()
    ))
}

fn resolve_driver_artifacts(
    driver: &DriverSpec,
    ctx: &ResolveContext,
    base_digests: &mut BTreeMap<String, String>,
) -> Result<Option<PathBuf>, String> {
    match driver {
        DriverSpec::ImpCli { bin, skills, .. } | DriverSpec::StoreTopology { bin, skills, .. } => {
            if let Some(sk) = skills {
                let p = resolve_rel(&ctx.base_dir, sk);
                base_digests.insert("skills".into(), hash_path_tree(&p, &[])?);
            }
            let raw_bin = match ctx.bin_override.as_ref() {
                Some(p) => p.clone(),
                None => PathBuf::from(expand_env_default(bin, &ctx.env_vars)?),
            };
            match locate_binary(&raw_bin, &ctx.base_dir) {
                Some(found) => {
                    let bytes = fs::read(&found)
                        .map_err(|e| format!("read driver binary {}: {e}", found.display()))?;
                    base_digests.insert("bin".into(), sha256_hex(&bytes));
                    Ok(Some(found))
                }
                None if ctx.allow_missing_bin => {
                    base_digests.insert(
                        "bin".into(),
                        format!("unresolved:{}", sha256_hex(raw_bin.to_string_lossy().as_bytes())),
                    );
                    Ok(Some(raw_bin))
                }
                None => Err(format!("driver binary '{}' not found", raw_bin.display())),
            }
        }
        DriverSpec::AgentRuntimeV1 { plugin_manifest } => {
            let p = resolve_rel(&ctx.base_dir, plugin_manifest);
            base_digests.insert("plugin_manifest".into(), sha256_file_no_symlink(&p)?);
            Ok(None)
        }
        DriverSpec::ExternalCmd { cmd, .. } => {
            base_digests.insert("external_cmd".into(), sha256_hex(cmd.as_bytes()));
            Ok(None)
        }
    }
}

/// Expands a single `${VAR:-default}` or `${VAR}` placeholder without invoking a shell.
pub fn expand_env_default(raw: &str, env_map: &BTreeMap<String, String>) -> Result<String, String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        let (var, default) = match inner.split_once(":-") {
            Some((v, d)) => (v, Some(d)),
            None => (inner, None),
        };
        if !is_valid_env_key(var) {
            return Err(format!("invalid env variable placeholder '{raw}'"));
        }
        let val = env_map
            .get(var)
            .cloned()
            .or_else(|| std::env::var(var).ok())
            .filter(|s| !s.trim().is_empty());
        return val
            .or_else(|| default.map(str::to_string))
            .ok_or_else(|| format!("env variable '{var}' in '{raw}' is unset"));
    }
    Ok(trimmed.to_string())
}

fn locate_binary(raw: &Path, base_dir: &Path) -> Option<PathBuf> {
    if raw.is_absolute() {
        return raw.is_file().then(|| raw.to_path_buf());
    }
    if raw.components().count() > 1 {
        let p = resolve_rel(base_dir, raw);
        return p.is_file().then_some(p);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(raw);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn materialize_knobs(
    spec: &ProtocolSpec,
    effective: &BTreeMap<String, KnobValue>,
    base_cfg_text: &str,
    static_stack: &[(String, PathBuf)],
    base_dir: &Path,
) -> Result<MaterializedKnobs, String> {
    let mut doc: DocumentMut =
        base_cfg_text.parse().map_err(|e| format!("parse base_config TOML: {e}"))?;
    let mut topology = spec.topology.clone();
    let mut active_stack_labels = Vec::new();
    for (label, path) in static_stack {
        append_stack_entry(&mut doc, label, path);
        active_stack_labels.push(label.clone());
    }
    let mut cli_flags = Vec::new();
    let mut env_vars = BTreeMap::new();
    let mut scope_policies = Vec::new();
    let mut overlays = Vec::new();
    let mut knob_digests = BTreeMap::new();

    for (key, knob) in &spec.knobs {
        let val = &effective[key];
        match &knob.binding {
            KnobBinding::ConfigPath { path } => {
                set_toml_dotted_path(&mut doc, path, val.to_toml_edit_value()?)?;
            }
            KnobBinding::PluginToggle { plugin } => {
                let path = format!("plugins.{plugin}.enabled");
                set_toml_dotted_path(&mut doc, &path, val.to_toml_edit_value()?)?;
            }
            KnobBinding::ScopePolicy { pkg, json_pointer } => {
                scope_policies.push(AppliedScopePolicy {
                    pkg: pkg.clone(),
                    json_pointer: json_pointer.clone(),
                    value: val.to_json_value()?,
                });
            }
            KnobBinding::StackLayer { label, path } => {
                if matches!(val, KnobValue::Bool(true)) {
                    let p = resolve_rel(base_dir, Path::new(path));
                    let d = hash_path_tree(&p, &["protocol/eval_receipt.json", "imp-bundle.toml"])?;
                    knob_digests.insert(format!("knob_stack:{key}:{label}"), d);
                    append_stack_entry(&mut doc, label, &p);
                    active_stack_labels.push(label.clone());
                }
            }
            KnobBinding::InstructionOverlay { mode } => {
                let paths = match val {
                    KnobValue::String(s) if s.trim().is_empty() => Vec::new(),
                    KnobValue::String(s) => vec![s.clone()],
                    KnobValue::StringList(xs) => xs.clone(),
                    _ => return Err(format!("knob '{key}': invalid overlay value")),
                };
                for rel in &paths {
                    if *mode != OverlayMode::Remove {
                        let p = resolve_rel(base_dir, Path::new(rel));
                        knob_digests
                            .insert(format!("knob_overlay:{key}:{rel}"), hash_path_tree(&p, &[])?);
                    }
                }
                if !paths.is_empty() {
                    overlays.push(AppliedOverlay { knob: key.clone(), mode: *mode, paths });
                }
            }
            KnobBinding::RoleField { role, field } => {
                apply_role_field(&mut topology, key, role, *field, val)?;
            }
            KnobBinding::CliFlag { flag } => match val {
                KnobValue::Bool(true) => cli_flags.push(flag.clone()),
                KnobValue::Bool(false) => {}
                other => {
                    cli_flags.push(flag.clone());
                    cli_flags.push(other.as_cli_string());
                }
            },
            KnobBinding::EnvVar { name } => {
                env_vars.insert(name.clone(), val.as_cli_string());
            }
        }
    }
    validate_topology(&topology, 0)?;
    Ok(MaterializedKnobs {
        topology,
        config_text: doc.to_string(),
        active_stack_labels,
        cli_flags,
        env_vars,
        scope_policies,
        overlays,
        knob_digests,
    })
}

fn apply_role_field(
    topology: &mut TopologySpec,
    key: &str,
    role_name: &str,
    field: RoleFieldKind,
    val: &KnobValue,
) -> Result<(), String> {
    let Some(role) = topology.roles_mut().into_iter().find(|r| r.role == role_name) else {
        return Err(format!("knob '{key}': role '{role_name}' not found"));
    };
    match (field, val) {
        (RoleFieldKind::Count, KnobValue::Int(n)) => {
            role.count = u32::try_from(*n)
                .map_err(|_| format!("knob '{key}': count {n} out of u32 range"))?;
        }
        (RoleFieldKind::Model, KnobValue::String(id)) => {
            role.model = ModelBinding::Explicit { id: id.clone() };
        }
        (RoleFieldKind::Effort, KnobValue::String(e)) => {
            role.effort = Some(e.clone());
        }
        (RoleFieldKind::WorkspaceMode, KnobValue::String(m)) => {
            role.workspace_mode = EvalWorkspaceMode::parse(m)?;
        }
        (RoleFieldKind::Harness, KnobValue::String(h)) => {
            role.inner_protocol = None;
            role.harness = (!h.trim().is_empty()).then(|| h.clone());
        }
        _ => return Err(format!("knob '{key}': incompatible value {val:?} for {field:?}")),
    }
    Ok(())
}

/// Sets a dotted TOML path inside `doc`, creating implicit intermediate tables and failing
/// closed if an intermediate segment is already a non-table value.
pub fn set_toml_dotted_path(
    doc: &mut DocumentMut,
    path: &str,
    val: EditValue,
) -> Result<(), String> {
    let segs: Vec<&str> = path.split('.').collect();
    if segs.is_empty() || segs.iter().any(|s| s.trim().is_empty()) {
        return Err(format!("invalid dotted TOML path '{path}'"));
    }
    let mut cur = doc.as_table_mut();
    for seg in &segs[..segs.len() - 1] {
        if !cur.contains_key(seg) {
            let mut tbl = Table::new();
            tbl.set_implicit(true);
            cur.insert(seg, Item::Table(tbl));
        }
        cur = cur
            .get_mut(seg)
            .and_then(Item::as_table_mut)
            .ok_or_else(|| format!("config path '{path}': segment '{seg}' is not a TOML table"))?;
    }
    cur.insert(segs[segs.len() - 1], Item::Value(val));
    Ok(())
}

fn append_stack_entry(doc: &mut DocumentMut, label: &str, path: &Path) {
    let aot = doc
        .entry("stack")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut();
    if let Some(arr) = aot {
        let mut t = Table::new();
        t.insert("label", Item::Value(EditValue::from(label)));
        t.insert("path", Item::Value(EditValue::from(path.to_string_lossy().as_ref())));
        arr.push(t);
    }
}

fn resolve_rel(base_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() || base_dir.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

fn hash_path_tree(path: &Path, exclude_rel: &[&str]) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink in protocol artifact: {}", path.display()));
    }
    if meta.file_type().is_file() {
        return sha256_file_no_symlink(path);
    }
    if !meta.file_type().is_dir() {
        return Err(format!("unsupported artifact file type: {}", path.display()));
    }
    let mut files = Vec::new();
    collect_tree_files(path, path, exclude_rel, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = Sha256::new();
    h.update(b"impromptu-artifact-tree-v1\n");
    for (rel, full) in files {
        let bytes = fs::read(&full).map_err(|e| format!("read {}: {e}", full.display()))?;
        h.update(format!("file:{rel}:{}\0", bytes.len()).as_bytes());
        h.update(&bytes);
        h.update(b"\n");
    }
    Ok(hex::encode(h.finalize()))
}

fn collect_tree_files(
    root: &Path,
    dir: &Path,
    exclude_rel: &[&str],
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    for entry in entries {
        let p = entry.map_err(|e| e.to_string())?.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| format!("stat {}: {e}", p.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink in protocol artifact: {}", p.display()));
        }
        let rel = p
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if exclude_rel.contains(&rel.as_str()) {
            continue;
        }
        if meta.file_type().is_dir() {
            collect_tree_files(root, &p, exclude_rel, out)?;
        } else if meta.file_type().is_file() {
            out.push((rel, p));
        }
    }
    Ok(())
}
