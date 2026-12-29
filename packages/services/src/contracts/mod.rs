//! Unified static + live contract graph, check, toggle impact, and reporting across Agent & Store plugins.

mod arch;
pub mod arch_pages;
mod check;
mod ingest;
mod ingest_spec;
mod report;
mod report_ops;
mod toggle;

pub use arch::*;

pub use impromptu_core::contracts::{
    default_true,
    event_pattern_matches,
    extend_unique,
    normalize_scheme,
    push_unique,
    ContextContractExt,
    DisabledPluginGroups,
    EntityScope,
    FuncContract,
    FuncContractExt,
    PluginContractMeta,
    KERNEL_EVENT_TOPICS,
    TRACE_CONTRACT_UNDECLARED_EMIT,
};
pub use report::*;
pub use report_ops::*;

pub use crate::local_io::plugin_fs::{PluginDiscoveryIssue, PluginDiscoveryReport};
use crate::local_io::plugin_fs::{
    discover_config_and_root_plugins_tolerant, discover_config_root_and_builtin_plugins_tolerant,
};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::manifest::{PluginManifest, PluginSpec};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Host-injected event topics bridged around `core::run` (`host_tools` + UI SSE / `ui.open`).
pub const HOST_BRIDGE_EVENT_TOPICS: &[&str] =
    &["tool.call", "tool.done", "ui.open", "input.responded"];

/// Widget subscription surface attached to a plugin group contract.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetContract {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<String>,
}

/// How a plugin group was loaded into the `ContractGraph`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractSource {
    #[default]
    Manifest,
    InProc,
    Merged,
}

impl ContractSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::InProc => "in_proc",
            Self::Merged => "merged",
        }
    }
}

/// Explicit cross-scope bridge between `EntityScope::Store` and `EntityScope::Agent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossScopeRelay {
    pub id: String,
    pub src_scope: EntityScope,
    pub src_topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_group: Option<String>,
    pub dst_scope: EntityScope,
    pub dst_topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_group: Option<String>,
    pub description: String,
}

/// Canonical Store <-> Agent cross-scope bridges in Impromptu.
pub fn default_cross_scope_relays() -> Vec<CrossScopeRelay> {
    vec![
        CrossScopeRelay {
            id: "store_commit_to_agent_store_event".to_string(),
            src_scope: EntityScope::Store,
            src_topic: "store.commit.after".to_string(),
            src_group: Some("store".to_string()),
            dst_scope: EntityScope::Agent,
            dst_topic: "store.event".to_string(),
            via_group: Some("store_client".to_string()),
            description: "Store committed events tailed into Agent store.event source".to_string(),
        },
        CrossScopeRelay {
            id: "store_wake_to_agent_store_event".to_string(),
            src_scope: EntityScope::Store,
            src_topic: "wake.deliver".to_string(),
            src_group: Some("attention_cap".to_string()),
            dst_scope: EntityScope::Agent,
            dst_topic: "store.event".to_string(),
            via_group: Some("store_client".to_string()),
            description: "Store wake delivery bridged into Agent store.event source".to_string(),
        },
        CrossScopeRelay {
            id: "agent_actor_bridge_to_store_commit".to_string(),
            src_scope: EntityScope::Agent,
            src_topic: "spawn.before".to_string(),
            src_group: Some("actor_bridge".to_string()),
            dst_scope: EntityScope::Store,
            dst_topic: "store.commit.before".to_string(),
            via_group: Some("store".to_string()),
            description: "Agent store:// commits evaluated by Store commit rules".to_string(),
        },
    ]
}

/// Returns true iff there exists at least one concrete event topic matched by both `a` and `b`.
pub fn event_patterns_overlap(a: &str, b: &str) -> bool {
    if event_pattern_matches(a, b) || event_pattern_matches(b, a) {
        return true;
    }
    let (a, b) = (a.trim(), b.trim());
    let cross = |x: &str, y: &str| {
        x.strip_suffix(".*")
            .zip(y.strip_prefix("*."))
            .is_some_and(|(p, s)| !p.is_empty() && !s.is_empty())
    };
    cross(a, b) || cross(b, a)
}

/// Returns true iff `pattern_or_topic` overlaps a kernel-native event topic.
pub fn is_kernel_event(pattern_or_topic: &str) -> bool {
    KERNEL_EVENT_TOPICS
        .iter()
        .any(|k| event_patterns_overlap(k, pattern_or_topic))
}

/// Returns true iff two `ctx.state` key patterns (`exact` or trailing `*`) overlap.
pub fn state_key_patterns_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b
        || match (a.strip_suffix('*'), b.strip_suffix('*')) {
            (Some(pa), Some(pb)) => pa.starts_with(pb) || pb.starts_with(pa),
            (Some(pa), None) => b.starts_with(pa),
            (None, Some(pb)) => a.starts_with(pb),
            (None, None) => false,
        }
}

/// Returns true for Store graph and table query paths.
pub fn is_graph_state_key(key: &str) -> bool {
    let k = key.trim();
    matches!(k, "nodes" | "edges" | "events" | "head_seq")
        || [
            "node:", "node?", "nodes?", "edge:", "edge?", "edges?", "event:", "event?", "events?",
            "tag_entries:", "table:",
        ]
        .iter()
        .any(|p| k.starts_with(p))
}

/// Full static + live contract graph across Agent and Store scopes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContractGraph {
    pub groups: Vec<PluginGroupContract>,
    pub relays: Vec<CrossScopeRelay>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_producers: BTreeMap<EntityScope, Vec<String>>,
}

pub fn check_plugin_contracts(specs: &[PluginSpec]) -> ContractCheckReport {
    ContractGraph::from_specs(specs).with_host_bridge_producers().check()
}

/// Static plugin contract check over `specs` plus caller-supplied `extra_producers`
/// (registered in both `Agent` and `Store` scopes when non-empty).
pub fn check_plugin_contracts_with_producers(
    specs: &[PluginSpec],
    extra_producers: &[String],
) -> Result<ContractCheckReport, String> {
    let mut hydrated: Option<Vec<PluginSpec>> = None;
    for (idx, s) in specs.iter().enumerate() {
        let needs_manifest = s.groups.is_empty()
            && s.consumes.is_empty()
            && s.emits.is_empty()
            && s.lifecycle_emits.is_empty()
            && s.models.is_empty()
            && !s.root_dir.as_os_str().is_empty()
            && s.root_dir.join("plugin.toml").is_file();
        if needs_manifest {
            let path = s.root_dir.join("plugin.toml");
            let raw = std::fs::read_to_string(&path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            let manifest: PluginManifest =
                parse_toml_str(&raw).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
            let buf = hydrated.get_or_insert_with(|| specs.to_vec());
            buf[idx].consumes = manifest.consumes;
            buf[idx].emits = manifest.emits;
            buf[idx].lifecycle_emits = manifest.lifecycle_emits;
            buf[idx].models = manifest.models;
        }
    }
    let effective = hydrated.as_deref().unwrap_or(specs);
    let extras: Vec<String> =
        extra_producers.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let mut graph = ContractGraph::from_specs(effective).with_host_bridge_producers();
    if !extras.is_empty() {
        graph = graph
            .with_extra_producers(EntityScope::Agent, extras.iter().cloned())
            .with_extra_producers(EntityScope::Store, extras);
    }
    Ok(graph.check())
}

/// Strict CI/test contract validation failing on both hard errors and warnings.
pub fn validate_plugin_contracts(specs: &[PluginSpec]) -> Result<(), String> {
    validate_plugin_contracts_with_producers(specs, &[])
}

/// Strict CI/test contract validation permitting host-registered `extra_producers`.
pub fn validate_plugin_contracts_with_producers(
    specs: &[PluginSpec],
    extra_producers: &[String],
) -> Result<(), String> {
    let report = check_plugin_contracts_with_producers(specs, extra_producers)?;
    if let Some(first) = report.errors.into_iter().chain(report.warnings).next() {
        return Err(first);
    }
    Ok(())
}

/// Appends [`ContractGraph`] warnings and `plugin_contract_invalid` errors for enabled plugins onto
/// a [`PluginDiscoveryReport`].
pub fn append_discovery_contract_checks(report: &mut PluginDiscoveryReport) {
    for (spec, _, _) in &report.plugins {
        if let Some(ref setup) = spec.setup {
            if let Err(err) = crate::plugin_setup::validate_setup_onboarding(&spec.name, setup) {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugin_manifest_invalid".into(),
                    path: (!spec.root_dir.as_os_str().is_empty())
                        .then(|| spec.root_dir.join("plugin.toml")),
                    message: err,
                });
            }
        }
    }
    let enabled_specs: Vec<PluginSpec> =
        report.plugins.iter().filter(|(_, en, _)| *en).map(|(s, _, _)| s.clone()).collect();
    match check_plugin_contracts_with_producers(&enabled_specs, &[]) {
        Ok(chk) => {
            let chk = chk.filtered_by_scope(EntityScope::Agent);
            report.warnings.extend(chk.warnings);
            for err in chk.errors {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugin_contract_invalid".into(),
                    path: None,
                    message: err,
                });
            }
        }
        Err(err) => {
            report.issues.push(PluginDiscoveryIssue {
                code: "plugin_contract_invalid".into(),
                path: None,
                message: err,
            });
        }
    }
}

pub fn discover_config_and_root_plugins_with_contracts(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
) -> PluginDiscoveryReport {
    let mut report = discover_config_and_root_plugins_tolerant(cfg_path, roots);
    append_discovery_contract_checks(&mut report);
    report
}

pub fn discover_config_root_and_builtin_plugins_with_contracts(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
    builtin_roots: &[PathBuf],
) -> PluginDiscoveryReport {
    let mut report = discover_config_root_and_builtin_plugins_tolerant(cfg_path, roots, builtin_roots);
    append_discovery_contract_checks(&mut report);
    report
}
