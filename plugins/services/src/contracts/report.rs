use super::{
    default_true, extend_unique, normalize_scheme, push_unique, ContractSource, EntityScope,
    FuncContract, WidgetContract,
};
use impromptu_host::plugin::manifest::PluginGroupKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Unified per-plugin-group contract node spanning in-proc `Context` funcs and
/// OOP `plugin.toml` manifests.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginGroupContract {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub binary: String,
    pub scope: EntityScope,
    pub enabled: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub kind: PluginGroupKind,
    #[serde(default)]
    pub source: ContractSource,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit_schemes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub funcs: Vec<FuncContract>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emits: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_emits: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub event_schemas: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_writes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_tables: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_tables: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_tables: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capability_tables: Vec<String>,
    #[serde(default = "default_true", skip_serializing)]
    pub has_tables_capability: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<WidgetContract>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layouts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

impl PluginGroupContract {
    pub fn all_on(&self) -> Vec<String> {
        let mut out = Vec::new();
        extend_unique(&mut out, self.on.iter().cloned());
        for f in &self.funcs {
            extend_unique(&mut out, f.on.iter().cloned());
        }
        out
    }

    pub fn all_emits(&self) -> Vec<String> {
        let mut out = Vec::new();
        extend_unique(&mut out, self.emits.iter().cloned());
        for f in &self.funcs {
            extend_unique(&mut out, f.emits.iter().cloned());
        }
        out
    }

    pub fn all_lifecycle_emits(&self) -> Vec<String> {
        let mut out = Vec::new();
        extend_unique(&mut out, self.lifecycle_emits.iter().cloned());
        for f in &self.funcs {
            extend_unique(&mut out, f.lifecycle_emits.iter().cloned());
        }
        out
    }

    pub fn all_produced_events(&self) -> Vec<String> {
        let mut out = self.all_emits();
        extend_unique(&mut out, self.all_lifecycle_emits());
        out
    }

    pub fn all_state_reads(&self) -> Vec<String> {
        let mut out = Vec::new();
        extend_unique(&mut out, self.state_reads.iter().cloned());
        for f in &self.funcs {
            extend_unique(&mut out, f.state_reads.iter().cloned());
        }
        out
    }

    pub fn all_state_writes(&self) -> Vec<String> {
        let mut out = Vec::new();
        extend_unique(&mut out, self.state_writes.iter().cloned());
        for f in &self.funcs {
            extend_unique(&mut out, f.state_writes.iter().cloned());
        }
        out
    }

    pub fn all_requires(&self) -> Vec<String> {
        let mut out = Vec::new();
        extend_unique(&mut out, self.requires.iter().cloned());
        for f in &self.funcs {
            extend_unique(&mut out, f.requires.iter().cloned());
        }
        out
    }

    pub fn all_emit_schemes(&self) -> Vec<String> {
        let mut out = Vec::new();
        for s in &self.emit_schemes {
            let norm = normalize_scheme(s);
            if !norm.is_empty() {
                push_unique(&mut out, norm);
            }
        }
        for f in &self.funcs {
            for s in &f.emit_schemes {
                let norm = normalize_scheme(s);
                if !norm.is_empty() {
                    push_unique(&mut out, norm);
                }
            }
        }
        out
    }

    pub fn all_tools(&self) -> Vec<String> {
        let mut out = Vec::new();
        extend_unique(&mut out, self.tools.iter().cloned());
        for f in &self.funcs {
            if f.is_tool {
                push_unique(&mut out, f.name.clone());
            }
        }
        out
    }

    pub fn infer_kind(&self) -> PluginGroupKind {
        let tools = self.all_tools();
        if !tools.is_empty()
            || !self.owned_tables.is_empty()
            || !self.all_emit_schemes().is_empty()
            || !self.models.is_empty()
            || !self.widgets.is_empty()
            || !self.layouts.is_empty()
            || !self.skills.is_empty()
        {
            return PluginGroupKind::Capability;
        }
        let writes = self.all_state_writes();
        let reads = self.all_state_reads();
        let emits = self.all_produced_events();
        if writes.is_empty() && reads.is_empty() && emits.is_empty() {
            PluginGroupKind::Observer
        } else {
            PluginGroupKind::Policy
        }
    }
}

/// Typed category for every finding emitted by `ContractGraph::check`.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ContractFindingKind {
    DuplicateOwner,
    MissingRequires,
    DanglingOn,
    OrphanEmit,
    DanglingStateKey,
    OrphanStateKey,
    IncompleteStatePair,
    SchemaMismatch,
    UnownedTable,
    InvalidContract,
}

/// Finding severity: `Error` is a hard violation; `Warning` fails in strict
/// mode (`imp plugin check --strict` and preflight confirmation gates).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ContractSeverity {
    Warning,
    Error,
}

/// Structured contract diagnostic referencing exact `(scope, plugin, func)` and
/// the affected topic / state key / tool / table / `requires` target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractFinding {
    pub kind: ContractFindingKind,
    pub severity: ContractSeverity,
    pub scope: EntityScope,
    pub plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub func: Option<String>,
    pub subject: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_plugins: Vec<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct FindingKey {
    kind: ContractFindingKind,
    scope: EntityScope,
    plugin: String,
    func: Option<String>,
    subject: String,
}

impl ContractFinding {
    pub(super) fn key(&self) -> FindingKey {
        FindingKey {
            kind: self.kind,
            scope: self.scope,
            plugin: self.plugin.clone(),
            func: self.func.clone(),
            subject: self.subject.clone(),
        }
    }
}

/// Aggregate result of static plugin contract verification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractCheckReport {
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ContractFinding>,
}

impl ContractCheckReport {
    pub fn push(&mut self, finding: ContractFinding) {
        match finding.severity {
            ContractSeverity::Warning => self.warnings.push(finding.message.clone()),
            ContractSeverity::Error => self.errors.push(finding.message.clone()),
        }
        self.findings.push(finding);
    }

    pub fn is_clean(&self) -> bool {
        self.warnings.is_empty() && self.errors.is_empty()
    }

    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    pub fn filtered_by_scope(&self, scope: EntityScope) -> Self {
        let mut out = Self::default();
        for f in &self.findings {
            if f.scope == scope {
                out.push(f.clone());
            }
        }
        out
    }

    pub fn into_strict_result(self) -> Result<(), Vec<String>> {
        let mut all = self.errors;
        all.extend(self.warnings);
        if all.is_empty() { Ok(()) } else { Err(all) }
    }
}

/// Surfaces removed from the active workspace when disabling a plugin group.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedSurfaces {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layouts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_tables: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emitted_events: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit_schemes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub downstream_plugins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub downstream_widgets: Vec<String>,
}

/// Preflight impact report for toggling `(scope, plugin)` to `enabled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToggleImpact {
    pub scope: EntityScope,
    pub plugin: String,
    pub enabled: bool,
    pub already_in_state: bool,
    pub blocking_requires: Vec<ContractFinding>,
    pub unowned_tables: Vec<ContractFinding>,
    pub duplicate_owners: Vec<ContractFinding>,
    pub dangling_on: Vec<ContractFinding>,
    pub orphan_emits: Vec<ContractFinding>,
    pub incomplete_state_pairs: Vec<ContractFinding>,
    pub dropped_surfaces: DroppedSurfaces,
    pub connected_group: Vec<String>,
}

impl ToggleImpact {
    pub fn has_blocking(&self) -> bool {
        !self.blocking_requires.is_empty()
            || !self.unowned_tables.is_empty()
            || !self.duplicate_owners.is_empty()
    }

    pub fn has_warnings(&self) -> bool {
        !self.dangling_on.is_empty()
            || !self.orphan_emits.is_empty()
            || !self.incomplete_state_pairs.is_empty()
    }

    pub fn requires_confirmation(&self) -> bool {
        self.has_blocking() || self.has_warnings() || self.connected_group.len() > 1
    }
}

/// Error returned when a requested group toggle cannot be simulated or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToggleCheckError {
    NotFound { scope: EntityScope, plugin: String },
    Pinned { scope: EntityScope, plugin: String },
}

impl std::fmt::Display for ToggleCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { scope, plugin } => {
                write!(f, "unknown plugin group '{plugin}' in scope '{scope}'")
            }
            Self::Pinned { scope, plugin } => {
                write!(
                    f,
                    "plugin group '{plugin}' in scope '{scope}' is pinned and cannot be disabled"
                )
            }
        }
    }
}

impl std::error::Error for ToggleCheckError {}

