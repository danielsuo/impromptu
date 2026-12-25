//! Enriched plugin manifest inspection, dependency graph construction, and disable-impact analysis.

use impromptu_core::config::{load_config_json, parse_toml_str, try_load_config};
use impromptu_core::contracts::{EntityScope, FuncContract};
use impromptu_core::plugin::{is_reserved_core_table, Capability, ModelDecl, PluginManifest, PluginSpec, TableAccess};
use impromptu_services::plugin_host::PluginRuntimeStatus;
use impromptu_services::plugin_bridge::PluginRecord;
use impromptu_services::{
    event_patterns_overlap, extend_unique, is_graph_state_key, is_kernel_event,
    state_key_patterns_overlap, ContractCheckReport, ContractCheckSummary, ContractFinding,
    ContractFindingKind, ContractGraph, ContractSource, CrossScopeRelay, PluginGroupContract,
    ToggleCheckError, ToggleImpact, HOST_BRIDGE_EVENT_TOPICS,
};
use impromptu_store::{Store, VersionedRow};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct SourceDetail {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ManifestExtras {
    description: Option<String>,
    sources: Vec<SourceDetail>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginToolDetail {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    pub permitted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginCallbackDetail {
    pub pattern: String,
    pub mode: String,
    pub delivery: String,
    pub priority: i32,
    pub include_state: bool,
    pub permitted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginTableDetail {
    pub name: String,
    pub access: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_key: Option<String>,
    pub versioned: bool,
    pub columns: Vec<Value>,
    pub indexes: Vec<Value>,
    pub core_table: bool,
    pub permitted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginWidgetDetail {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub mode: String,
    pub subscribes: Vec<String>,
    pub tables: Vec<String>,
    pub permitted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginLayoutDetail {
    pub id: String,
    pub name: String,
    pub path: String,
    pub permitted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginSkillDetail {
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub tags: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub lazy: bool,
    pub permitted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginModelDetail {
    pub name: String,
    pub schemes: Vec<String>,
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    pub permitted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginGroupDetail {
    pub name: String,
    pub binary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_plugin: Option<String>,
    pub scope: String,
    pub kind: String,
    pub source: String,
    pub enabled: bool,
    pub pinned: bool,
    pub config_disabled: bool,
    pub description: String,
    pub requires: Vec<String>,
    pub emit_schemes: Vec<String>,
    pub on: Vec<String>,
    pub emits: Vec<String>,
    pub lifecycle_emits: Vec<String>,
    pub state_reads: Vec<String>,
    pub state_writes: Vec<String>,
    pub tools: Vec<String>,
    pub funcs: Vec<FuncContract>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub config: serde_json::Map<String, Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub event_schemas: BTreeMap<String, Value>,
    pub findings: Vec<ContractFinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_impact: Option<ToggleImpact>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct PluginDetails {
    pub description: String,
    pub scope: String,
    pub kind: String,
    pub pinned: bool,
    pub cmd: Vec<String>,
    pub rpc_version: u32,
    pub allowed_capabilities: Vec<String>,
    pub allow_in_subagent: bool,
    pub emit_allow: Vec<String>,
    pub requires: Vec<String>,
    pub emit_schemes: Vec<String>,
    pub consumes: Vec<String>,
    pub emits: Vec<String>,
    pub lifecycle_emits: Vec<String>,
    pub state_reads: Vec<String>,
    pub state_writes: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub event_schemas: BTreeMap<String, Value>,
    pub groups: Vec<PluginGroupDetail>,
    pub tools: Vec<PluginToolDetail>,
    pub callbacks: Vec<PluginCallbackDetail>,
    pub tables: Vec<PluginTableDetail>,
    pub widgets: Vec<PluginWidgetDetail>,
    pub layouts: Vec<PluginLayoutDetail>,
    pub skills: Vec<PluginSkillDetail>,
    pub models: Vec<PluginModelDetail>,
    pub sources: Vec<SourceDetail>,
    pub contract_warnings: Vec<String>,
    pub contract_findings: Vec<ContractFinding>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct PluginImpact {
    pub tools: Vec<String>,
    pub widgets: Vec<String>,
    pub layouts: Vec<String>,
    pub skills: Vec<String>,
    pub models: Vec<String>,
    pub owned_tables: Vec<String>,
    pub emitted_events: Vec<String>,
    pub downstream_plugins: Vec<String>,
    pub downstream_widgets: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub broken_requires: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dangling_listeners: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub orphan_emitters: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub incomplete_state_keys: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub co_toggle_group: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct GraphNode {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub sublabel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub meta: Value,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct GraphEdge {
    pub id: String,
    pub src: String,
    pub dst: String,
    pub kind: String,
    pub label: String,
    pub meta: Value,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct GraphStats {
    pub plugins: usize,
    pub running_plugins: usize,
    pub groups: usize,
    pub disabled_groups: usize,
    pub agent_groups: usize,
    pub store_groups: usize,
    pub funcs: usize,
    pub state_keys: usize,
    pub events: usize,
    pub tools: usize,
    pub tables: usize,
    pub widgets: usize,
    pub layouts: usize,
    pub skills: usize,
    pub models: usize,
    pub edges: usize,
    pub errors: usize,
    pub warnings: usize,
    pub issues: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct PluginGraphPayload {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub stats: GraphStats,
    pub groups: Vec<PluginGroupDetail>,
    pub checks: Vec<ContractCheckSummary>,
    pub report: ContractCheckReport,
    pub relays: Vec<CrossScopeRelay>,
}

struct LoadedPluginMeta {
    rec: VersionedRow<PluginRecord>,
    config_disabled: bool,
    details: PluginDetails,
    runtime_state: String,
    parse_error: Option<String>,
    group_names: Vec<(EntityScope, String)>,
}

fn manifest_file_for(raw_path: &str) -> PathBuf {
    let p = Path::new(raw_path);
    if p.is_dir() { p.join("plugin.toml") } else { p.to_path_buf() }
}

fn patterns_overlap(a: &str, b: &str) -> bool {
    event_patterns_overlap(a, b)
}

fn is_core_event(topic: &str) -> bool {
    is_kernel_event(topic)
        || HOST_BRIDGE_EVENT_TOPICS
            .iter()
            .any(|p| event_patterns_overlap(p, topic))
}

fn effective_cap_allowed(spec: &PluginSpec, has_cfg: bool, cap: Capability) -> bool {
    if !has_cfg {
        return true;
    }
    spec.allowed.allows(cap)
}

fn collect_skill_details(spec: &PluginSpec, permitted: bool) -> Vec<PluginSkillDetail> {
    let mut out = Vec::new();
    let mut seen_paths = BTreeSet::new();
    for s in &spec.skills {
        if let Some(ref p) = s.path {
            seen_paths.insert(p.clone());
        }
        out.push(PluginSkillDetail {
            name: s.name.clone(),
            description: s.description.clone(),
            path: s.path.clone(),
            tags: s.tags.clone(),
            allowed_tools: s.allowed_tools.clone(),
            lazy: s.lazy,
            permitted,
        });
    }
    for p in &spec.skill_paths {
        let p_str = p.display().to_string();
        if seen_paths.contains(&p_str) {
            continue;
        }
        let name = p
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .filter(|_| p.file_name().and_then(|s| s.to_str()) == Some("SKILL.md"))
            .or_else(|| p.file_name().and_then(|s| s.to_str()))
            .unwrap_or("skill")
            .to_string();
        out.push(PluginSkillDetail {
            name,
            description: String::new(),
            path: Some(p_str),
            tags: Vec::new(),
            allowed_tools: Vec::new(),
            lazy: false,
            permitted,
        });
    }
    out
}

fn collect_table_details(spec: &PluginSpec, has_cfg: bool) -> Vec<PluginTableDetail> {
    let tables_cap = effective_cap_allowed(spec, has_cfg, Capability::Tables);
    let mut tables: Vec<PluginTableDetail> = spec
        .tables
        .iter()
        .map(|t| PluginTableDetail {
            name: t.name.clone(),
            access: "owner".into(),
            primary_key: Some(t.primary_key.clone()),
            versioned: t.versioned,
            columns: t
                .columns
                .iter()
                .map(|c| json!({ "name": c.name, "type": c.ty, "nullable": c.nullable }))
                .collect(),
            indexes: t
                .indexes
                .iter()
                .map(|i| json!({ "name": i.name, "columns": i.columns, "unique": i.unique }))
                .collect(),
            core_table: is_reserved_core_table(&t.name),
            permitted: tables_cap && (!has_cfg || spec.check_table_access(&t.name, false).is_ok()),
        })
        .collect();

    for ta in &spec.table_access {
        let access = match ta.access {
            TableAccess::Owner => "owner",
            TableAccess::Read => "read",
            TableAccess::ReadWrite => "read_write",
        };
        let need_write = matches!(ta.access, TableAccess::ReadWrite | TableAccess::Owner);
        let permitted =
            tables_cap && (!has_cfg || spec.check_table_access(&ta.name, need_write).is_ok());
        tables.push(PluginTableDetail {
            name: ta.name.clone(),
            access: access.into(),
            primary_key: None,
            versioned: false,
            columns: Vec::new(),
            indexes: Vec::new(),
            core_table: is_reserved_core_table(&ta.name),
            permitted,
        });
    }
    tables
}

fn build_plugin_details(
    rec: &PluginRecord,
    spec: &PluginSpec,
    manifest: &PluginManifest,
    extras: &ManifestExtras,
    has_cfg: bool,
) -> PluginDetails {
    let tools = spec
        .tools
        .iter()
        .map(|t| PluginToolDetail {
            name: t.name.clone(),
            description: t.description.clone(),
            parameters: t.parameters.clone(),
            timeout_ms: t.timeout_ms,
            permitted: effective_cap_allowed(spec, has_cfg, Capability::Tools),
        })
        .collect();

    let callbacks = spec
        .callbacks
        .iter()
        .map(|cb| {
            let mode_str = match cb.mode {
                impromptu_core::plugin::CallbackMode::Blocking => "blocking",
                impromptu_core::plugin::CallbackMode::Async => "async",
                impromptu_core::plugin::CallbackMode::Observe => "observe",
            };
            let delivery_str = match cb.delivery {
                impromptu_core::plugin::CallbackDelivery::Default => "default",
                impromptu_core::plugin::CallbackDelivery::Reliable => "reliable",
            };
            PluginCallbackDetail {
                pattern: cb.pattern.clone(),
                mode: mode_str.to_string(),
                delivery: delivery_str.to_string(),
                priority: cb.priority,
                include_state: cb.include_state,
                permitted: effective_cap_allowed(spec, has_cfg, cb.mode.required_capability()),
            }
        })
        .collect();

    let tables = collect_table_details(spec, has_cfg);

    let widgets_cap = effective_cap_allowed(spec, has_cfg, Capability::Widgets);
    let widgets = spec
        .widgets
        .iter()
        .map(|w| {
            let mode = match w.mode {
                Some(impromptu_core::plugin::WidgetMode::Iframe) => "iframe",
                Some(impromptu_core::plugin::WidgetMode::Spec) => "spec",
                _ => "module",
            };
            PluginWidgetDetail {
                id: format!("{}:{}", spec.name, w.kind),
                kind: w.kind.clone(),
                title: if w.title.trim().is_empty() { w.kind.clone() } else { w.title.clone() },
                mode: mode.into(),
                subscribes: w.subscribes.clone(),
                tables: w.tables.clone(),
                permitted: widgets_cap,
            }
        })
        .collect();

    let layouts_cap = effective_cap_allowed(spec, has_cfg, Capability::Layouts);
    let layouts = spec
        .layouts
        .iter()
        .map(|l| PluginLayoutDetail {
            id: format!("{}:{}", spec.name, l.name),
            name: l.name.clone(),
            path: l.path.clone(),
            permitted: layouts_cap,
        })
        .collect();

    let models_cap = effective_cap_allowed(spec, has_cfg, Capability::Models);
    let models = manifest
        .models
        .iter()
        .map(|m: &ModelDecl| PluginModelDetail {
            name: m.name.clone(),
            schemes: m.schemes.clone(),
            models: m.models.clone(),
            timeout_ms: m.timeout_ms,
            permitted: models_cap,
        })
        .collect();

    let mut consumes = manifest.consumes.clone();
    for cb in &spec.callbacks {
        if !consumes.iter().any(|c| c == &cb.pattern) {
            consumes.push(cb.pattern.clone());
        }
    }

    let mut emits = manifest.emits.clone();
    for ea in &spec.emit_allow {
        if ea != "*" && ea != "io.stdout" && !emits.iter().any(|e| e == ea) {
            emits.push(ea.clone());
        }
    }
    let scope = EntityScope::parse_lossy(spec.scope.as_deref()).as_str().to_string();
    let kind = spec
        .kind
        .map(|k| k.as_str().to_string())
        .unwrap_or_else(|| "capability".into());
    let mut state_reads = spec.state_keys.read.clone();
    let mut state_writes = spec.state_keys.write.clone();
    let mut requires = spec.requires.clone();
    let mut emit_schemes = spec.emit_schemes.clone();
    let mut lifecycle_emits = spec.lifecycle_emits.clone();
    for g in &spec.groups {
        extend_unique(&mut consumes, &g.on);
        extend_unique(&mut emits, &g.emits);
        extend_unique(&mut lifecycle_emits, &g.lifecycle_emits);
        extend_unique(&mut state_reads, &g.state_reads);
        extend_unique(&mut state_writes, &g.state_writes);
        extend_unique(&mut requires, &g.requires);
        extend_unique(&mut emit_schemes, &g.emit_schemes);
    }

    let description = extras
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(rec.description.as_str())
        .to_string();

    PluginDetails {
        description,
        scope,
        kind,
        pinned: spec.pinned,
        cmd: spec.cmd.clone(),
        rpc_version: spec.rpc_version,
        allowed_capabilities: spec.allowed.as_strings(),
        allow_in_subagent: spec.allow_in_subagent,
        emit_allow: spec.emit_allow.clone(),
        requires,
        emit_schemes,
        consumes,
        emits,
        lifecycle_emits,
        state_reads,
        state_writes,
        event_schemas: spec.event_schemas.clone(),
        groups: Vec::new(),
        tools,
        callbacks,
        tables,
        widgets,
        layouts,
        skills: collect_skill_details(spec, effective_cap_allowed(spec, has_cfg, Capability::Skills)),
        models,
        sources: extras.sources.clone(),
        contract_warnings: Vec::new(),
        contract_findings: Vec::new(),
    }
}

fn load_root_config_map(cfg_path: Option<&Path>) -> Option<serde_json::Map<String, Value>> {
    cfg_path
        .and_then(|p| load_config_json(p).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
}

fn is_group_config_disabled(
    root_cfg: Option<&serde_json::Map<String, Value>>,
    scope: EntityScope,
    group: &str,
) -> bool {
    !impromptu_core::plugin::is_plugin_name_enabled_in_config(
        root_cfg,
        scope.as_str(),
        group,
        true,
        None,
        None,
    )
}

fn build_group_detail(
    cg: &ContractGraph,
    g: &PluginGroupContract,
    report: &ContractCheckReport,
    root_cfg: Option<&serde_json::Map<String, Value>>,
    parent_plugin: Option<String>,
) -> PluginGroupDetail {
    let findings: Vec<ContractFinding> = report
        .findings
        .iter()
        .filter(|f| f.scope == g.scope && f.plugin == g.name)
        .cloned()
        .collect();
    let disable_impact = if g.enabled && !g.pinned {
        cg.simulate_group_toggle(g.scope, &g.name, false).ok()
    } else if !g.enabled {
        cg.simulate_group_toggle(g.scope, &g.name, true).ok()
    } else {
        None
    };
    PluginGroupDetail {
        name: g.name.clone(),
        binary: g.binary.clone(),
        parent_plugin,
        scope: g.scope.as_str().to_string(),
        kind: g.kind.as_str().to_string(),
        source: g.source.as_str().to_string(),
        enabled: g.enabled,
        pinned: g.pinned,
        config_disabled: is_group_config_disabled(root_cfg, g.scope, &g.name),
        description: g.description.clone(),
        requires: g.all_requires(),
        emit_schemes: g.all_emit_schemes(),
        on: g.all_on(),
        emits: g.all_emits(),
        lifecycle_emits: g.all_lifecycle_emits(),
        state_reads: g.all_state_reads(),
        state_writes: g.all_state_writes(),
        tools: g.all_tools(),
        funcs: g.funcs.clone(),
        config_schema: g.config_schema.clone(),
        config: extract_group_config(root_cfg, g.scope, &g.name),
        event_schemas: g.event_schemas.clone(),
        findings,
        disable_impact,
    }
}

fn extract_group_config(
    root_cfg: Option<&serde_json::Map<String, Value>>,
    scope: EntityScope,
    group: &str,
) -> serde_json::Map<String, Value> {
    let Some(root) = root_cfg else {
        return serde_json::Map::new();
    };
    let tbl = match scope {
        EntityScope::Agent => root.get("plugins").and_then(Value::as_object),
        EntityScope::Store => root
            .get("store")
            .and_then(Value::as_object)
            .and_then(|s| s.get("plugins"))
            .and_then(Value::as_object),
    };
    let mut map = tbl
        .and_then(|t| t.get(group))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    map.remove("enabled");
    map
}

fn load_plugin_meta(
    store: Option<&Store>,
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    include_all_store_inproc: bool,
) -> (Vec<LoadedPluginMeta>, ContractGraph, ContractCheckReport, Vec<PluginGroupDetail>) {
    let has_cfg = cfg_path.is_some();
    let cfg_disabled = crate::plugins::config_disabled_plugin_names(cfg_path).unwrap_or_default();
    let root_cfg = load_root_config_map(cfg_path);
    let mut items = Vec::with_capacity(records.len());
    let mut cg = ContractGraph::new().with_host_bridge_producers();
    let mut group_to_plugin: BTreeMap<(EntityScope, String), String> = BTreeMap::new();
    let mut has_store_manifest = false;

    for rec in records {
        let is_cfg_disabled = crate::plugins::is_plugin_record_config_disabled(
            &rec.record,
            cfg_path,
            root_cfg.as_ref(),
            &cfg_disabled,
        );
        let mut effective_rec = rec.clone();
        if is_cfg_disabled {
            effective_rec.record.enabled = false;
        }
        let rt_state = if !effective_rec.enabled {
            "disabled".into()
        } else if let Some(st) = statuses.get(&rec.name) {
            format!("{:?}", st.state).to_ascii_lowercase()
        } else if effective_rec.source == "builtin" {
            "running".into()
        } else {
            "stopped".into()
        };
        let manifest_path = manifest_file_for(&rec.path);
        let mut parse_error = rec.manifest_error.clone();
        let mut details = PluginDetails {
            description: rec.description.clone(),
            scope: "agent".into(),
            kind: "capability".into(),
            ..PluginDetails::default()
        };
        let mut group_names: Vec<(EntityScope, String)> = Vec::new();

        let embedded_toml = if rec.path.trim().is_empty() && effective_rec.source == "builtin" {
            crate::plugins::builtin_manifest_toml(&rec.name)
        } else {
            None
        };
        if manifest_path.is_file() || embedded_toml.is_some() {
            match crate::plugins::load_spec_for_entry(
                &rec.name,
                &rec.path,
                &effective_rec.source,
                cfg_path,
            ) {
                Ok(spec) => {
                    let parsed = match embedded_toml {
                        Some(raw) => (
                            parse_toml_str::<PluginManifest>(raw),
                            parse_toml_str::<ManifestExtras>(raw),
                        ),
                        None => (
                            try_load_config::<PluginManifest>(&manifest_path),
                            try_load_config::<ManifestExtras>(&manifest_path),
                        ),
                    };
                    match parsed {
                        (Ok(manifest), Ok(extras)) => {
                            details = build_plugin_details(
                                &effective_rec.record,
                                &spec,
                                &manifest,
                                &extras,
                                has_cfg,
                            );
                        }
                        (Err(e), _) | (_, Err(e)) => {
                            parse_error = Some(e);
                        }
                    }
                    let def_scope = EntityScope::parse_lossy(spec.scope.as_deref());
                    if def_scope == EntityScope::Store {
                        has_store_manifest = true;
                    }
                    if spec.groups.is_empty() {
                        group_names.push((def_scope, spec.name.clone()));
                        group_to_plugin.insert((def_scope, spec.name.clone()), rec.name.clone());
                    } else {
                        for g in &spec.groups {
                            let gs = g
                                .scope
                                .as_deref()
                                .and_then(EntityScope::parse)
                                .unwrap_or(def_scope);
                            if gs == EntityScope::Store {
                                has_store_manifest = true;
                            }
                            group_names.push((gs, g.name.clone()));
                            group_to_plugin.insert((gs, g.name.clone()), rec.name.clone());
                        }
                    }
                    if effective_rec.enabled
                        && spec.groups.is_empty()
                        && spec.default_enabled == Some(false)
                    {
                        let mut store_enabled_spec = spec.clone();
                        store_enabled_spec.default_enabled = Some(true);
                        store_enabled_spec.group_configs.remove(&spec.name);
                        cg.ingest_spec(&store_enabled_spec, true, root_cfg.as_ref());
                    } else {
                        cg.ingest_spec(&spec, effective_rec.enabled, root_cfg.as_ref());
                    }
                }
                Err(e) => {
                    parse_error = Some(e);
                }
            }
        }
        items.push(LoadedPluginMeta {
            rec: effective_rec,
            config_disabled: is_cfg_disabled,
            details,
            runtime_state: rt_state,
            parse_error,
            group_names,
        });
    }

    // Merge live in-process Store `core::Plugin`s and `core::Func`s when installed.
    if let Some(hooks) = store.and_then(Store::hooks) {
        let snap = hooks.context_snapshot();
        let probe = ContractGraph::from_context(&snap, EntityScope::Store);
        let has_custom_store_plugins = probe
            .groups
            .iter()
            .any(|g| !matches!(g.name.as_str(), "store" | impromptu_store::PROTECTED_WRITES_PLUGIN));
        if include_all_store_inproc || has_store_manifest || has_custom_store_plugins {
            cg.ingest_context(&snap, EntityScope::Store);
        }
    }

    // In minimal user-only manifests without the built-in `turn` bundle seeded, keep core
    // turn/step/model lifecycle topics available so partial OOP-only views don't emit false
    // dangling warnings on `turn.start` while full OSS/Google profiles rely on real `turn`.
    let has_turn = cg
        .groups
        .iter()
        .any(|g| g.scope == EntityScope::Agent && g.name == "turn");
    if !has_turn {
        cg = cg.with_extra_producers(
            EntityScope::Agent,
            ["turn.*", "step.*", "model.*"],
        );
    }

    let report = cg.check();
    let mut all_groups = Vec::with_capacity(cg.groups.len());
    for g in &cg.groups {
        let parent = group_to_plugin.get(&(g.scope, g.name.clone())).cloned();
        all_groups.push(build_group_detail(&cg, g, &report, root_cfg.as_ref(), parent));
    }

    for item in &mut items {
        let matched_groups: Vec<PluginGroupDetail> = all_groups
            .iter()
            .filter(|gd| {
                item.group_names
                    .iter()
                    .any(|(sc, nm)| sc.as_str() == gd.scope && nm == &gd.name)
            })
            .cloned()
            .collect();
        for gd in &matched_groups {
            for f in &gd.findings {
                if !item.details.contract_warnings.contains(&f.message) {
                    item.details.contract_warnings.push(f.message.clone());
                }
                if !item.details.contract_findings.contains(f) {
                    item.details.contract_findings.push(f.clone());
                }
            }
        }
        item.details.groups = matched_groups;
    }

    (items, cg, report, all_groups)
}

fn compute_plugin_impacts(items: &[LoadedPluginMeta]) -> BTreeMap<String, PluginImpact> {
    let mut out = BTreeMap::new();
    for src in items {
        let p_name = &src.rec.name;
        let owned_tables: Vec<String> = src
            .details
            .tables
            .iter()
            .filter(|t| t.access == "owner" && !t.core_table)
            .map(|t| t.name.clone())
            .collect();
        let emitted: Vec<String> = src.details.emits.clone();
        let mut down_plugins = BTreeSet::new();
        let mut down_widgets = BTreeSet::new();

        for other in items {
            if &other.rec.name == p_name {
                continue;
            }
            let event_match = emitted.iter().any(|em| {
                other.details.consumes.iter().any(|co| co != "*" && patterns_overlap(em, co))
            });
            let table_match = owned_tables.iter().any(|ot| {
                other.details.tables.iter().any(|t| &t.name == ot)
            });
            let req_match = other.details.requires.iter().any(|r| {
                r == p_name
                    || src.details.groups.iter().any(|g| &g.name == r)
                    || r.strip_suffix("://").is_some_and(|s| {
                        src.details
                            .emit_schemes
                            .iter()
                            .any(|es| es.trim_end_matches("://").eq_ignore_ascii_case(s))
                    })
            });
            let state_match = src.details.state_writes.iter().any(|wk| {
                !is_graph_state_key(wk)
                    && other
                        .details
                        .state_reads
                        .iter()
                        .any(|rk| !is_graph_state_key(rk) && state_key_patterns_overlap(wk, rk))
            });
            if event_match || table_match || req_match || state_match {
                down_plugins.insert(other.rec.name.clone());
            }
            for w in &other.details.widgets {
                let w_ev = emitted.iter().any(|em| {
                    w.subscribes.iter().any(|sub| sub != "*" && patterns_overlap(em, sub))
                });
                let w_tbl = owned_tables.iter().any(|ot| w.tables.iter().any(|t| t == ot));
                if w_ev || w_tbl {
                    down_widgets.insert(w.id.clone());
                }
            }
        }

        let mut broken_requires = Vec::new();
        let mut dangling_listeners = Vec::new();
        let mut orphan_emitters = Vec::new();
        let mut incomplete_state_keys = Vec::new();
        let mut co_toggle_group = Vec::new();
        for gd in &src.details.groups {
            if let Some(ref ti) = gd.disable_impact {
                let push_msgs = |dst: &mut Vec<String>, src: &[ContractFinding]| {
                    for f in src {
                        if !dst.contains(&f.message) {
                            dst.push(f.message.clone());
                        }
                    }
                };
                push_msgs(&mut broken_requires, &ti.blocking_requires);
                push_msgs(&mut dangling_listeners, &ti.dangling_on);
                push_msgs(&mut orphan_emitters, &ti.orphan_emits);
                push_msgs(&mut incomplete_state_keys, &ti.incomplete_state_pairs);
                extend_unique(&mut co_toggle_group, &ti.connected_group);
            }
        }

        out.insert(
            p_name.clone(),
            PluginImpact {
                tools: src.details.tools.iter().map(|t| t.name.clone()).collect(),
                widgets: src.details.widgets.iter().map(|w| w.id.clone()).collect(),
                layouts: src.details.layouts.iter().map(|l| l.id.clone()).collect(),
                skills: src.details.skills.iter().map(|s| s.name.clone()).collect(),
                models: src.details.models.iter().map(|m| m.name.clone()).collect(),
                owned_tables,
                emitted_events: emitted,
                downstream_plugins: down_plugins.into_iter().collect(),
                downstream_widgets: down_widgets.into_iter().collect(),
                broken_requires,
                dangling_listeners,
                orphan_emitters,
                incomplete_state_keys,
                co_toggle_group,
            },
        );
    }
    out
}

struct GraphAccumulator {
    nodes: BTreeMap<String, GraphNode>,
    edges: Vec<GraphEdge>,
    seen_edges: BTreeSet<String>,
}

impl GraphAccumulator {
    fn new() -> Self {
        Self { nodes: BTreeMap::new(), edges: Vec::new(), seen_edges: BTreeSet::new() }
    }

    fn ensure_node(&mut self, node: GraphNode) {
        self.nodes.entry(node.id.clone()).or_insert(node);
    }

    fn push_edge(&mut self, src: &str, dst: &str, kind: &str, label: &str, meta: Value) {
        let id = format!("{src}->{kind}->{dst}:{label}");
        if self.seen_edges.insert(id.clone()) {
            self.edges.push(GraphEdge {
                id,
                src: src.to_string(),
                dst: dst.to_string(),
                kind: kind.to_string(),
                label: label.to_string(),
                meta,
            });
        }
    }
}

fn add_plugin_to_graph(
    acc: &mut GraphAccumulator,
    item: &LoadedPluginMeta,
    impact: &PluginImpact,
) {
    let p_name = &item.rec.name;
    let p_id = format!("plugin:{p_name}");
    acc.ensure_node(GraphNode {
        id: p_id.clone(),
        kind: "plugin".into(),
        label: p_name.clone(),
        sublabel: item
            .rec
            .plugin_version
            .as_deref()
            .map(|v| format!("v{v} · {}", item.rec.source))
            .unwrap_or_else(|| item.rec.source.clone()),
        plugin: Some(p_name.clone()),
        status: Some(if item.rec.enabled { item.runtime_state.clone() } else { "disabled".into() }),
        meta: json!({
            "enabled": item.rec.enabled,
            "config_disabled": item.config_disabled,
            "scope": item.details.scope,
            "group_kind": item.details.kind,
            "pinned": item.details.pinned,
            "binary": item.details.cmd.first().cloned().unwrap_or_default(),
            "path": item.rec.path,
            "source": item.rec.source,
            "version": item.rec.plugin_version,
            "description": item.details.description,
            "capabilities": item.details.allowed_capabilities,
            "requires": item.details.requires,
            "emit_schemes": item.details.emit_schemes,
            "lifecycle_emits": item.details.lifecycle_emits,
            "state_reads": item.details.state_reads,
            "state_writes": item.details.state_writes,
            "groups": item.details.groups,
            "warnings": item.details.contract_warnings,
            "findings": item.details.contract_findings,
            "is_issue": !item.details.contract_findings.is_empty() || item.parse_error.is_some(),
            "impact": impact,
            "error": item.parse_error,
        }),
    });

    add_plugin_runtime_edges(acc, p_name, &p_id, item.rec.enabled, &item.details);
    add_plugin_asset_edges(acc, p_name, &p_id, item.rec.enabled, &item.details);
}

fn node_status_for(permitted: bool, plugin_enabled: bool) -> String {
    if !permitted {
        "denied".into()
    } else if !plugin_enabled {
        "disabled".into()
    } else {
        "active".into()
    }
}

fn ensure_core_bus_edge(acc: &mut GraphAccumulator, eid: &str, topic: &str) {
    if is_core_event(topic) {
        acc.ensure_node(GraphNode {
            id: "core:bus".into(),
            kind: "core".into(),
            label: "core::bus".into(),
            sublabel: "Kernel event loop".into(),
            plugin: None,
            status: Some("active".into()),
            meta: json!({ "description": "Core Impromptu turn/step/tool/model event bus" }),
        });
        acc.push_edge("core:bus", eid, "emits", "emits", json!({ "core": true }));
    }
}

fn ensure_core_store_edge(acc: &mut GraphAccumulator, tid: &str, table: &str) {
    if is_reserved_core_table(table) {
        acc.ensure_node(GraphNode {
            id: "core:store".into(),
            kind: "core".into(),
            label: "core::store".into(),
            sublabel: "SQLite/Store tables".into(),
            plugin: None,
            status: Some("active".into()),
            meta: json!({ "description": "Core Store coordination plane" }),
        });
        acc.push_edge("core:store", tid, "owns_table", "owns", json!({ "core": true }));
    }
}

impl GraphAccumulator {
    fn ensure_event_node(&mut self, topic: &str, non_core_sublabel: &str) -> (String, bool) {
        let eid = format!("event:{topic}");
        let is_core = is_core_event(topic);
        self.ensure_node(GraphNode {
            id: eid.clone(),
            kind: "event".into(),
            label: topic.to_string(),
            sublabel: if is_core { "core::bus event".into() } else { non_core_sublabel.to_string() },
            plugin: None,
            status: Some("active".into()),
            meta: json!({ "topic": topic, "core": is_core }),
        });
        ensure_core_bus_edge(self, &eid, topic);
        (eid, is_core)
    }

    fn add_provided_asset(&mut self, asset: ProvidedAsset<'_>) {
        self.ensure_node(GraphNode {
            id: asset.id.clone(),
            kind: asset.kind.into(),
            label: asset.label,
            sublabel: asset.sublabel,
            plugin: Some(asset.p_name.to_string()),
            status: Some(node_status_for(asset.permitted, asset.plugin_enabled)),
            meta: asset.meta,
        });
        self.push_edge(
            asset.p_id,
            &asset.id,
            asset.edge_kind,
            asset.edge_label,
            json!({ "permitted": asset.permitted, "enabled": asset.plugin_enabled }),
        );
    }
}

struct ProvidedAsset<'a> {
    p_id: &'a str,
    p_name: &'a str,
    id: String,
    kind: &'a str,
    label: String,
    sublabel: String,
    edge_kind: &'a str,
    edge_label: &'a str,
    permitted: bool,
    plugin_enabled: bool,
    meta: Value,
}

fn add_plugin_runtime_edges(
    acc: &mut GraphAccumulator,
    p_name: &str,
    p_id: &str,
    plugin_enabled: bool,
    details: &PluginDetails,
) {
    for t in &details.tools {
        acc.add_provided_asset(ProvidedAsset {
            p_id,
            p_name,
            id: format!("tool:{}", t.name),
            kind: "tool",
            label: t.name.clone(),
            sublabel: format!("tool · {p_name}"),
            edge_kind: "provides_tool",
            edge_label: "provides",
            permitted: t.permitted,
            plugin_enabled,
            meta: json!(t),
        });
    }

    for tbl in &details.tables {
        let tid = format!("table:{}", tbl.name);
        let owner_plugin = if tbl.access == "owner" { Some(p_name.to_string()) } else { None };
        let tbl_status = if tbl.core_table {
            if tbl.permitted { "active".into() } else { "denied".into() }
        } else {
            node_status_for(tbl.permitted, plugin_enabled || tbl.access != "owner")
        };
        acc.ensure_node(GraphNode {
            id: tid.clone(),
            kind: "table".into(),
            label: tbl.name.clone(),
            sublabel: if tbl.core_table { "core::store table".into() } else { "plugin table".into() },
            plugin: owner_plugin,
            status: Some(tbl_status),
            meta: json!(tbl),
        });
        if tbl.core_table {
            ensure_core_store_edge(acc, &tid, &tbl.name);
        }
        let (ekind, elabel) = match tbl.access.as_str() {
            "owner" => ("owns_table", "owns"),
            "read_write" => ("writes_table", "read/write"),
            _ => ("reads_table", "reads"),
        };
        acc.push_edge(
            p_id,
            &tid,
            ekind,
            elabel,
            json!({ "permitted": tbl.permitted, "enabled": plugin_enabled }),
        );
    }

    for ev in &details.emits {
        let eid = format!("event:{ev}");
        let is_core = is_core_event(ev);
        acc.ensure_node(GraphNode {
            id: eid.clone(),
            kind: "event".into(),
            label: ev.clone(),
            sublabel: if is_core { "core::bus topic".into() } else { format!("emitted by {p_name}") },
            plugin: Some(p_name.to_string()),
            status: Some(if is_core || plugin_enabled { "active".into() } else { "disabled".into() }),
            meta: json!({ "topic": ev, "core": is_core, "producer": p_name }),
        });
        ensure_core_bus_edge(acc, &eid, ev);
        acc.push_edge(p_id, &eid, "emits", "emits", json!({ "enabled": plugin_enabled }));
    }

    for cb in &details.callbacks {
        let (eid, _) = acc.ensure_event_node(&cb.pattern, "event pattern");
        acc.push_edge(
            &eid,
            p_id,
            "consumes",
            &cb.mode,
            json!({
                "mode": cb.mode,
                "delivery": cb.delivery,
                "priority": cb.priority,
                "include_state": cb.include_state,
                "permitted": cb.permitted,
                "enabled": plugin_enabled,
            }),
        );
    }

    let observe_permitted = details
        .allowed_capabilities
        .iter()
        .any(|c| c == "events.observe" || c == "events.async" || c == "events.blocking");
    for co in &details.consumes {
        if details.callbacks.iter().any(|cb| cb.pattern == *co) {
            continue;
        }
        let (eid, is_core) = acc.ensure_event_node(co, "event pattern");
        acc.push_edge(
            &eid,
            p_id,
            "consumes",
            "consumes",
            json!({
                "mode": "declared",
                "permitted": observe_permitted || is_core,
                "enabled": plugin_enabled,
            }),
        );
    }
}

fn add_plugin_asset_edges(
    acc: &mut GraphAccumulator,
    p_name: &str,
    p_id: &str,
    plugin_enabled: bool,
    details: &PluginDetails,
) {
    for w in &details.widgets {
        let wid = format!("widget:{}", w.id);
        acc.add_provided_asset(ProvidedAsset {
            p_id,
            p_name,
            id: wid.clone(),
            kind: "widget",
            label: w.title.clone(),
            sublabel: format!("{} · {}", w.mode, w.kind),
            edge_kind: "provides_widget",
            edge_label: "widget",
            permitted: w.permitted,
            plugin_enabled,
            meta: json!(w),
        });
        for sub in &w.subscribes {
            let (eid, _) = acc.ensure_event_node(sub, "widget subscription");
            acc.push_edge(&eid, &wid, "widget_subscribes", "subscribes", json!({ "enabled": plugin_enabled }));
        }
        for tbl in &w.tables {
            let tid = format!("table:{tbl}");
            let is_core = is_reserved_core_table(tbl);
            acc.ensure_node(GraphNode {
                id: tid.clone(),
                kind: "table".into(),
                label: tbl.clone(),
                sublabel: if is_core { "core::store table".into() } else { "widget table".into() },
                plugin: None,
                status: Some("active".into()),
                meta: json!({ "name": tbl, "core_table": is_core }),
            });
            ensure_core_store_edge(acc, &tid, tbl);
            acc.push_edge(&wid, &tid, "widget_table", "queries", json!({ "enabled": plugin_enabled }));
        }
    }

    for l in &details.layouts {
        acc.add_provided_asset(ProvidedAsset {
            p_id,
            p_name,
            id: format!("layout:{}", l.id),
            kind: "layout",
            label: l.name.clone(),
            sublabel: format!("layout · {p_name}"),
            edge_kind: "provides_layout",
            edge_label: "layout",
            permitted: l.permitted,
            plugin_enabled,
            meta: json!(l),
        });
    }

    for s in &details.skills {
        acc.add_provided_asset(ProvidedAsset {
            p_id,
            p_name,
            id: format!("skill:{p_name}:{}", s.name),
            kind: "skill",
            label: s.name.clone(),
            sublabel: format!("skill · {p_name}"),
            edge_kind: "provides_skill",
            edge_label: "skill",
            permitted: s.permitted,
            plugin_enabled,
            meta: json!(s),
        });
    }

    for m in &details.models {
        acc.add_provided_asset(ProvidedAsset {
            p_id,
            p_name,
            id: format!("model:{}", m.name),
            kind: "model",
            label: m.name.clone(),
            sublabel: m.schemes.join(", "),
            edge_kind: "provides_model",
            edge_label: "model",
            permitted: m.permitted,
            plugin_enabled,
            meta: json!(m),
        });
    }

    for src in &details.sources {
        let sid = format!("source:{p_name}:{}", src.name);
        acc.ensure_node(GraphNode {
            id: sid.clone(),
            kind: "source".into(),
            label: src.name.clone(),
            sublabel: format!("source · {p_name}"),
            plugin: Some(p_name.to_string()),
            status: Some(if plugin_enabled { "active".into() } else { "disabled".into() }),
            meta: json!(src),
        });
        acc.push_edge(&sid, p_id, "provides_source", "feeds", json!({ "enabled": plugin_enabled }));
    }
}

fn link_plugin_dependencies(acc: &mut GraphAccumulator, items: &[LoadedPluginMeta]) {
    for producer in items {
        for consumer in items {
            if producer.rec.name == consumer.rec.name {
                continue;
            }
            for em in &producer.details.emits {
                for co in &consumer.details.consumes {
                    if co != "*" && patterns_overlap(em, co) {
                        acc.push_edge(
                            &format!("plugin:{}", producer.rec.name),
                            &format!("plugin:{}", consumer.rec.name),
                            "plugin_dep",
                            em,
                            json!({ "via": "event", "topic": em, "pattern": co }),
                        );
                    }
                }
            }
            for ot in producer.details.tables.iter().filter(|t| t.access == "owner" && !t.core_table) {
                for ct in &consumer.details.tables {
                    if ct.name == ot.name {
                        acc.push_edge(
                            &format!("plugin:{}", producer.rec.name),
                            &format!("plugin:{}", consumer.rec.name),
                            "plugin_dep",
                            &ot.name,
                            json!({ "via": "table", "table": ot.name, "access": ct.access }),
                        );
                    }
                }
            }
        }
    }
}

fn group_graph_node_id(gd: &PluginGroupDetail, plugin_names: &BTreeSet<String>) -> String {
    if gd.parent_plugin.as_deref() == Some(gd.name.as_str()) && plugin_names.contains(&gd.name) {
        format!("plugin:{}", gd.name)
    } else {
        format!("group:{}:{}", gd.scope, gd.name)
    }
}

fn add_contract_groups_and_wires(
    acc: &mut GraphAccumulator,
    items: &[LoadedPluginMeta],
    groups: &[PluginGroupDetail],
    relays: &[CrossScopeRelay],
    report: &ContractCheckReport,
) {
    let plugin_names: BTreeSet<String> = items.iter().map(|i| i.rec.name.clone()).collect();
    let mut scheme_to_node: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut group_to_node: BTreeMap<(String, String), String> = BTreeMap::new();

    for gd in groups {
        let nid = group_graph_node_id(gd, &plugin_names);
        group_to_node.insert((gd.scope.clone(), gd.name.clone()), nid.clone());
        for s in &gd.emit_schemes {
            let norm = s.trim().trim_end_matches("://").to_ascii_lowercase();
            if !norm.is_empty() {
                scheme_to_node.insert((gd.scope.clone(), norm), nid.clone());
            }
        }
        if nid.starts_with("group:") {
            let src_tag = if gd.source == ContractSource::InProc.as_str() {
                format!("{} · {} · in-proc", gd.scope, gd.kind)
            } else {
                format!("{} · {}", gd.scope, gd.kind)
            };
            acc.ensure_node(GraphNode {
                id: nid.clone(),
                kind: "group".into(),
                label: gd.name.clone(),
                sublabel: src_tag,
                plugin: gd.parent_plugin.clone(),
                status: Some(if gd.enabled { "active".into() } else { "disabled".into() }),
                meta: json!({
                    "enabled": gd.enabled,
                    "pinned": gd.pinned,
                    "config_disabled": gd.config_disabled,
                    "scope": gd.scope,
                    "group_kind": gd.kind,
                    "source": gd.source,
                    "binary": gd.binary,
                    "parent_plugin": gd.parent_plugin,
                    "description": gd.description,
                    "requires": gd.requires,
                    "emit_schemes": gd.emit_schemes,
                    "on": gd.on,
                    "emits": gd.emits,
                    "lifecycle_emits": gd.lifecycle_emits,
                    "state_reads": gd.state_reads,
                    "state_writes": gd.state_writes,
                    "tools": gd.tools,
                    "funcs": gd.funcs,
                    "event_schemas": gd.event_schemas,
                    "findings": gd.findings,
                    "is_issue": !gd.findings.is_empty(),
                    "disable_impact": gd.disable_impact,
                }),
            });
            if let Some(ref parent) = gd.parent_plugin {
                let pid = format!("plugin:{parent}");
                if acc.nodes.contains_key(&pid) {
                    acc.push_edge(
                        &pid,
                        &nid,
                        "provides_group",
                        "group",
                        json!({ "scope": gd.scope, "group_kind": gd.kind, "enabled": gd.enabled }),
                    );
                }
            }
            for ev in gd.emits.iter().chain(gd.lifecycle_emits.iter()) {
                let eid = format!("event:{ev}");
                let has_schema = gd.event_schemas.get(ev).cloned();
                acc.ensure_node(GraphNode {
                    id: eid.clone(),
                    kind: "event".into(),
                    label: ev.clone(),
                    sublabel: format!("{} · {}", gd.scope, gd.name),
                    plugin: gd.parent_plugin.clone(),
                    status: Some(if gd.enabled { "active".into() } else { "disabled".into() }),
                    meta: json!({
                        "topic": ev,
                        "scope": gd.scope,
                        "producer": gd.name,
                        "schema": has_schema,
                    }),
                });
                acc.push_edge(
                    &nid,
                    &eid,
                    "emits",
                    "emits",
                    json!({ "scope": gd.scope, "enabled": gd.enabled }),
                );
            }
            for pat in &gd.on {
                if pat == "*" {
                    continue;
                }
                let eid = format!("event:{pat}");
                acc.ensure_node(GraphNode {
                    id: eid.clone(),
                    kind: "event".into(),
                    label: pat.clone(),
                    sublabel: format!("{} event", gd.scope),
                    plugin: None,
                    status: Some("active".into()),
                    meta: json!({ "topic": pat, "scope": gd.scope }),
                });
                acc.push_edge(
                    &eid,
                    &nid,
                    "consumes",
                    "on",
                    json!({ "scope": gd.scope, "enabled": gd.enabled }),
                );
            }
        }

        // State-key wires (plugin-owned scratchpad keys, excluding graph query paths).
        for wk in gd.state_writes.iter().filter(|k| !is_graph_state_key(k)) {
            let sid = format!("state:{}:{wk}", gd.scope);
            acc.ensure_node(GraphNode {
                id: sid.clone(),
                kind: "state_key".into(),
                label: wk.clone(),
                sublabel: format!("state · {}", gd.scope),
                plugin: gd.parent_plugin.clone(),
                status: Some(if gd.enabled { "active".into() } else { "disabled".into() }),
                meta: json!({ "key": wk, "scope": gd.scope, "writer": gd.name }),
            });
            acc.push_edge(
                &nid,
                &sid,
                "writes_state",
                "writes",
                json!({ "scope": gd.scope, "key": wk, "enabled": gd.enabled }),
            );
        }
        for rk in gd.state_reads.iter().filter(|k| !is_graph_state_key(k)) {
            let sid = format!("state:{}:{rk}", gd.scope);
            acc.ensure_node(GraphNode {
                id: sid.clone(),
                kind: "state_key".into(),
                label: rk.clone(),
                sublabel: format!("state · {}", gd.scope),
                plugin: None,
                status: Some("active".into()),
                meta: json!({ "key": rk, "scope": gd.scope }),
            });
            acc.push_edge(
                &sid,
                &nid,
                "reads_state",
                "reads",
                json!({ "scope": gd.scope, "key": rk, "enabled": gd.enabled }),
            );
        }
    }

    // Explicit `requires` (group & `<scheme>://`) edges.
    for gd in groups {
        let Some(src_id) = group_to_node.get(&(gd.scope.clone(), gd.name.clone())) else {
            continue;
        };
        for req in &gd.requires {
            let dst = if let Some(scheme) = req.strip_suffix("://") {
                scheme_to_node.get(&(gd.scope.clone(), scheme.to_ascii_lowercase()))
            } else {
                group_to_node.get(&(gd.scope.clone(), req.clone()))
            };
            if let Some(dst_id) = dst {
                if dst_id != src_id {
                    acc.push_edge(
                        src_id,
                        dst_id,
                        "requires",
                        req,
                        json!({ "scope": gd.scope, "requires": req, "enabled": gd.enabled }),
                    );
                }
            }
        }
    }

    // Cross-scope relay wires (e.g. Store `wake.deliver` => Agent `store.event`).
    for relay in relays {
        let src_ev = format!("event:{}", relay.src_topic);
        let dst_ev = format!("event:{}", relay.dst_topic);
        if acc.nodes.contains_key(&src_ev) && acc.nodes.contains_key(&dst_ev) {
            acc.push_edge(
                &src_ev,
                &dst_ev,
                "cross_scope_relay",
                &format!("{}→{}", relay.src_scope.as_str(), relay.dst_scope.as_str()),
                json!({
                    "scope": "bridge",
                    "src_scope": relay.src_scope.as_str(),
                    "src_topic": relay.src_topic,
                    "dst_scope": relay.dst_scope.as_str(),
                    "dst_topic": relay.dst_topic,
                    "via_group": relay.via_group,
                }),
            );
        }
    }

    // Stamp `meta.scope`, `meta.schema`, and `meta.is_issue` / `meta.issue_kinds` onto nodes & edges.
    for gd in groups {
        for (topic, schema) in &gd.event_schemas {
            if let Some(node) = acc.nodes.get_mut(&format!("event:{topic}")) {
                if let Some(m) = node.meta.as_object_mut() {
                    m.entry("schema".to_string()).or_insert_with(|| schema.clone());
                }
            }
        }
    }
    for f in &report.findings {
        let sc = f.scope.as_str().to_string();
        let owner_nid = group_to_node.get(&(sc.clone(), f.plugin.clone())).cloned();
        let subject_nid = match f.kind {
            ContractFindingKind::DanglingOn
            | ContractFindingKind::OrphanEmit
            | ContractFindingKind::SchemaMismatch => Some(format!("event:{}", f.subject)),
            ContractFindingKind::DanglingStateKey
            | ContractFindingKind::OrphanStateKey
            | ContractFindingKind::IncompleteStatePair => {
                Some(format!("state:{sc}:{}", f.subject))
            }
            ContractFindingKind::UnownedTable => Some(format!("table:{}", f.subject)),
            ContractFindingKind::DuplicateOwner => Some(f.subject.clone()),
            ContractFindingKind::MissingRequires | ContractFindingKind::InvalidContract => None,
        };
        let kind_str = serde_json::to_value(f.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "issue".into());
        for nid in [owner_nid.as_deref(), subject_nid.as_deref()].into_iter().flatten() {
            if let Some(n) = acc.nodes.get_mut(nid) {
                if let Some(m) = n.meta.as_object_mut() {
                    m.insert("is_issue".into(), json!(true));
                    let arr = m
                        .entry("issue_kinds".to_string())
                        .or_insert_with(|| json!([]))
                        .as_array_mut();
                    if let Some(a) = arr {
                        let kv = json!(kind_str);
                        if !a.contains(&kv) {
                            a.push(kv);
                        }
                    }
                }
            }
        }
        if let (Some(onid), Some(snid)) = (owner_nid.as_deref(), subject_nid.as_deref()) {
            for e in &mut acc.edges {
                if (e.src == onid && e.dst == snid) || (e.src == snid && e.dst == onid) {
                    if let Some(m) = e.meta.as_object_mut() {
                        m.insert("is_issue".into(), json!(true));
                        m.insert("issue_kind".into(), json!(kind_str));
                        m.insert("issue_message".into(), json!(f.message));
                    }
                }
            }
        }
    }
}

pub(crate) fn build_enriched_plugins_and_graph_with_store(
    store: Option<&Store>,
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    lock_held: bool,
    merge_runtime: bool,
    include_all_store_inproc: bool,
) -> (Value, PluginGraphPayload) {
    let (items, cg, report, all_groups) =
        load_plugin_meta(store, records, cfg_path, statuses, include_all_store_inproc);
    let impacts = compute_plugin_impacts(&items);
    let mut acc = GraphAccumulator::new();
    if !items.is_empty() {
        acc.ensure_node(GraphNode {
            id: "core:bus".into(),
            kind: "core".into(),
            label: "core::bus".into(),
            sublabel: "Kernel event loop".into(),
            plugin: None,
            status: Some("active".into()),
            meta: json!({ "description": "Core Impromptu kernel event bus" }),
        });
    }
    let mut enriched_list = Vec::with_capacity(items.len());
    let mut running_plugins = 0usize;

    for item in &items {
        let name = &item.rec.name;
        let impact = impacts.get(name).cloned().unwrap_or_default();
        add_plugin_to_graph(&mut acc, item, &impact);

        let mut val = serde_json::to_value(&item.rec).unwrap_or(Value::Null);
        if let Some(obj) = val.as_object_mut() {
            obj.insert("config_disabled".into(), json!(item.config_disabled));
            obj.insert("scope".into(), json!(item.details.scope));
            obj.insert("kind".into(), json!(item.details.kind));
            if !item.details.description.is_empty() {
                obj.insert("description".into(), json!(item.details.description));
            }
            if let Some(ref err) = item.parse_error {
                obj.insert("manifest_error".into(), json!(err));
            }
            obj.insert("details".into(), json!(item.details));
            obj.insert("impact".into(), json!(impact));
            if merge_runtime {
                let (rt, running) = crate::plugins::runtime_status_json(
                    name,
                    &item.rec.source,
                    item.rec.enabled,
                    statuses,
                    lock_held,
                );
                if running {
                    running_plugins += 1;
                }
                obj.insert("runtime".into(), rt);
            }
        }
        enriched_list.push(val);
    }

    add_contract_groups_and_wires(&mut acc, &items, &all_groups, &cg.relays, &report);
    link_plugin_dependencies(&mut acc, &items);

    let nodes: Vec<GraphNode> = acc.nodes.into_values().collect();
    let count_kind = |k: &str| nodes.iter().filter(|n| n.kind == k).count();
    let disabled_groups = all_groups.iter().filter(|g| !g.enabled).count();
    let agent_groups = all_groups.iter().filter(|g| g.scope == "agent").count();
    let store_groups = all_groups.iter().filter(|g| g.scope == "store").count();
    let funcs: usize = all_groups.iter().map(|g| g.funcs.len()).sum();
    let checks = report.check_summaries();
    let stats = GraphStats {
        plugins: items.len(),
        running_plugins,
        groups: all_groups.len(),
        disabled_groups,
        agent_groups,
        store_groups,
        funcs,
        state_keys: count_kind("state_key"),
        events: count_kind("event"),
        tools: count_kind("tool"),
        tables: count_kind("table"),
        widgets: count_kind("widget"),
        layouts: count_kind("layout"),
        skills: count_kind("skill"),
        models: count_kind("model"),
        edges: acc.edges.len(),
        errors: report.errors.len(),
        warnings: report.warnings.len(),
        issues: report.findings.len(),
    };

    (
        Value::Array(enriched_list),
        PluginGraphPayload {
            nodes,
            edges: acc.edges,
            stats,
            groups: all_groups,
            checks,
            report,
            relays: cg.relays,
        },
    )
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct GroupToggleSpec {
    pub group: String,
    pub scope: Option<String>,
    pub enabled: bool,
}

pub(crate) fn evaluate_plugin_graph_check(
    store: Option<&Store>,
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    strict: bool,
    toggles: &[GroupToggleSpec],
) -> Result<Value, String> {
    let (_items, mut cg, _base_report, _groups) =
        load_plugin_meta(store, records, cfg_path, statuses, true);
    let mut toggle_impacts = Vec::with_capacity(toggles.len());
    for t in toggles {
        let scope = resolve_group_scope(&cg, t.group.trim(), t.scope.as_deref())?;
        let impact = cg
            .simulate_group_toggle(scope, t.group.trim(), t.enabled)
            .map_err(|e| e.to_string())?;
        if let Some(g) = cg.group_mut(scope, t.group.trim()) {
            g.enabled = t.enabled;
        }
        toggle_impacts.push(impact);
    }
    let report = cg.check();
    let checks = report.check_summaries();
    let passed = if strict { report.is_clean() } else { !report.has_errors() };
    Ok(json!({
        "ok": true,
        "passed": passed,
        "strict": strict,
        "groups_checked": cg.groups.len(),
        "checks": checks,
        "report": report,
        "toggle_impacts": toggle_impacts,
        "relays": cg.relays,
    }))
}

pub(crate) fn preflight_group_toggle(
    store: Option<&Store>,
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    group: &str,
    scope_hint: Option<&str>,
    enabled: bool,
) -> Result<(EntityScope, ToggleImpact, bool), ToggleCheckError> {
    let (_items, cg, _rep, _groups) =
        load_plugin_meta(store, records, cfg_path, statuses, true);
    let scope = match scope_hint.and_then(EntityScope::parse) {
        Some(sc) => sc,
        None => {
            if cg.group(EntityScope::Store, group).is_some()
                && cg.group(EntityScope::Agent, group).is_none()
            {
                EntityScope::Store
            } else {
                EntityScope::Agent
            }
        }
    };
    let is_inproc = cg
        .group(scope, group)
        .is_some_and(|g| matches!(g.source, ContractSource::InProc | ContractSource::Merged));
    let impact = cg.simulate_group_toggle(scope, group, enabled)?;
    Ok((scope, impact, is_inproc))
}

/// Validates that applying `groups -> enabled` in `scope` does not introduce any new
/// blocking contract errors above the pre-toggle baseline (used to guard cascade toggles).
pub(crate) fn check_cascade_toggle_errors(
    store: Option<&Store>,
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    scope: EntityScope,
    groups: &[String],
    enabled: bool,
) -> Option<String> {
    let (_items, mut cg, base_report, _groups) =
        load_plugin_meta(store, records, cfg_path, statuses, true);
    let baseline: BTreeSet<String> = base_report.errors.into_iter().collect();
    for gname in groups {
        if let Some(node) = cg.group_mut(scope, gname) {
            node.enabled = enabled;
        }
    }
    cg.check()
        .errors
        .into_iter()
        .find(|e| !baseline.contains(e))
}

/// Resolves the target [`EntityScope`] and optional JSON `config_schema` for a group
/// before applying a `PATCH /api/plugins/.../config` mutation.
pub(crate) fn resolve_group_config_schema(
    store: Option<&Store>,
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    group: &str,
    scope_hint: Option<&str>,
) -> Result<(EntityScope, Option<Value>), String> {
    let (_items, cg, _report, _groups) =
        load_plugin_meta(store, records, cfg_path, statuses, true);
    let scope = resolve_group_scope(&cg, group, scope_hint)?;
    let schema = cg.group(scope, group).and_then(|g| g.config_schema.clone());
    Ok((scope, schema))
}

fn resolve_group_scope(
    cg: &ContractGraph,
    group: &str,
    hint: Option<&str>,
) -> Result<EntityScope, String> {
    if let Some(raw) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        return EntityScope::parse(raw)
            .ok_or_else(|| format!("invalid scope '{raw}' (expected 'agent' or 'store')"));
    }
    let in_agent = cg.group(EntityScope::Agent, group).is_some();
    let in_store = cg.group(EntityScope::Store, group).is_some();
    match (in_agent, in_store) {
        (true, false) => Ok(EntityScope::Agent),
        (false, true) => Ok(EntityScope::Store),
        (true, true) => Err(format!(
            "group '{group}' exists in both 'agent' and 'store' scopes; pass explicit `scope`"
        )),
        (false, false) => Err(format!("plugin group '{group}' not found")),
    }
}

const MAX_MANIFEST_VERSIONING_CACHE: usize = 256;

type ManifestVersionStamp = (
    crate::services::PathMetaStamp,
    Option<crate::services::PathMetaStamp>,
);
type ManifestVersionCache = BTreeMap<
    PathBuf,
    (
        ManifestVersionStamp,
        Option<impromptu_services::auto_update::PluginVersionRegistration>,
    ),
>;

fn cached_manifest_versioning(
    plugin: &str,
    manifest_path: &Path,
) -> Option<impromptu_services::auto_update::PluginVersionRegistration> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<ManifestVersionCache>> = OnceLock::new();

    let ls = crate::services::path_lstat_stamp(manifest_path)?;
    let target = if ls.is_symlink() {
        std::fs::metadata(manifest_path)
            .ok()
            .map(|m| crate::services::PathMetaStamp::from_metadata(&m))
    } else {
        None
    };
    let stamp = (ls, target);
    let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some((prev_stamp, prev_val)) = impromptu_core::lock_or_recover(cache).get(manifest_path)
    {
        if *prev_stamp == stamp {
            return prev_val.clone();
        }
    }
    let parsed = match impromptu_services::auto_update::read_manifest_versioning_file(
        plugin,
        manifest_path,
    ) {
        Ok(reg) => reg,
        Err(err) => {
            eprintln!(
                "[ui/version] ignoring invalid [versioning] for plugin '{plugin}': {}",
                impromptu_core::redact::redact_secrets(&err)
            );
            None
        }
    };
    let mut guard = impromptu_core::lock_or_recover(cache);
    if !guard.contains_key(manifest_path) && guard.len() >= MAX_MANIFEST_VERSIONING_CACHE {
        guard.clear();
    }
    guard.insert(manifest_path.to_path_buf(), (stamp, parsed.clone()));
    parsed
}

/// Collects bounded, scrubbed, deterministic plugin version & update reports for `GET /api/version`
/// using strictly read-only local Store/manifest reads and zero outbound network probes.
pub(crate) fn collect_plugin_version_reports(
    store: &Store,
    cfg: &crate::ServerConfig,
    registered: &BTreeMap<String, impromptu_services::auto_update::PluginVersionRegistration>,
) -> Vec<impromptu_services::auto_update::PluginVersionReport> {
    use impromptu_core::plugin::validate_plugin_name;
    use impromptu_services::auto_update::{
        build_plugin_version_report, parse_manifest_versioning, MAX_REGISTERED_PLUGIN_VERSIONS,
    };

    let records = match crate::plugins::try_read_plugin_records(store) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!(
                "[ui/version] warning: failed to read plugins table: {}",
                impromptu_core::redact::redact_secrets(&err)
            );
            Vec::new()
        }
    };
    let user_overlay = crate::api_settings::resolve_settings_paths(cfg)
        .user_path
        .filter(|up| cfg.config_path.as_ref() != Some(up));
    let disabled = match crate::plugins::disabled_plugin_names_from_records_with_overlay(
        &records,
        cfg.config_path.as_deref(),
        user_overlay.as_deref(),
    ) {
        Ok(set) => set,
        Err(err) => {
            eprintln!(
                "[ui/version] warning: failed to resolve disabled plugins: {}",
                impromptu_core::redact::redact_secrets(&err)
            );
            records
                .iter()
                .filter(|r| !r.enabled || r.removed)
                .map(|r| r.name.clone())
                .collect()
        }
    };

    let mut removed = BTreeSet::new();
    let mut by_name = BTreeMap::new();
    for rec in &records {
        let Ok(name) = validate_plugin_name(&rec.name) else {
            continue;
        };
        if rec.removed {
            removed.insert(name);
            continue;
        }
        let enabled = rec.enabled && !disabled.contains(&name);
        let manifest_reg = if enabled && !registered.contains_key(&name) {
            crate::plugins::manifest_path_for_entry(&rec.path)
                .and_then(|(_, mp)| cached_manifest_versioning(&name, &mp))
        } else {
            None
        };
        let reg = registered.get(&name).or(manifest_reg.as_ref());
        by_name.insert(
            name.clone(),
            build_plugin_version_report(
                &name,
                enabled,
                &rec.source,
                rec.plugin_version.as_deref(),
                reg,
            ),
        );
    }

    if records.is_empty()
        && (!cfg.plugin_roots.is_empty()
            || !cfg.builtin_plugin_roots.is_empty()
            || cfg.config_path.is_some())
    {
        use impromptu_core::plugin::{
            discover_config_and_root_plugins_tolerant,
            discover_config_root_and_builtin_plugins_tolerant, is_spec_enabled_in_config,
        };
        let report = if cfg.builtin_plugin_roots.is_empty() {
            discover_config_and_root_plugins_tolerant(cfg.config_path.as_deref(), &cfg.plugin_roots)
        } else {
            discover_config_root_and_builtin_plugins_tolerant(
                cfg.config_path.as_deref(),
                &cfg.plugin_roots,
                &cfg.builtin_plugin_roots,
            )
        };
        for (spec, cfg_enabled, source) in report.plugins {
            let Ok(name) = validate_plugin_name(&spec.name) else {
                continue;
            };
            if by_name.contains_key(&name) || removed.contains(&name) {
                continue;
            }
            let enabled = cfg_enabled
                && !disabled.contains(&name)
                && (cfg.config_path.is_some()
                    || is_spec_enabled_in_config(&spec, None, None, None));
            let manifest_reg = if enabled
                && !registered.contains_key(&name)
                && !spec.root_dir.as_os_str().is_empty()
            {
                cached_manifest_versioning(&name, &spec.root_dir.join("plugin.toml"))
            } else {
                None
            };
            let reg = registered.get(&name).or(manifest_reg.as_ref());
            by_name.insert(
                name.clone(),
                build_plugin_version_report(
                    &name,
                    enabled,
                    &source,
                    spec.version.as_deref(),
                    reg,
                ),
            );
        }
    }

    for pack in &cfg.embedded_plugin_assets {
        let Ok(name) = validate_plugin_name(pack.plugin) else {
            continue;
        };
        if by_name.contains_key(&name) || removed.contains(&name) {
            continue;
        }
        let manifest_text = pack
            .assets
            .iter()
            .find(|(k, _)| *k == "plugin.toml")
            .and_then(|(_, b)| std::str::from_utf8(b).ok());
        let manifest_doc: Option<Value> = manifest_text.and_then(|raw| parse_toml_str(raw).ok());
        let manifest_ver = manifest_doc
            .as_ref()
            .and_then(|doc| doc.get("version").and_then(Value::as_str).map(str::to_string));
        let default_enabled = manifest_doc
            .as_ref()
            .and_then(|doc| doc.get("default_enabled").and_then(Value::as_bool))
            .unwrap_or(true);
        let enabled = default_enabled && !disabled.contains(&name);
        let manifest_reg = if enabled && !registered.contains_key(&name) {
            manifest_text.and_then(|raw| parse_manifest_versioning(&name, raw).ok().flatten())
        } else {
            None
        };
        let reg = registered.get(&name).or(manifest_reg.as_ref());
        by_name.insert(
            name.clone(),
            build_plugin_version_report(&name, enabled, "builtin", manifest_ver.as_deref(), reg),
        );
    }

    for (raw_name, reg) in registered {
        let Ok(name) = validate_plugin_name(raw_name) else {
            continue;
        };
        if by_name.contains_key(&name) || removed.contains(&name) {
            continue;
        }
        let enabled = !disabled.contains(&name);
        by_name.insert(
            name.clone(),
            build_plugin_version_report(&name, enabled, "builtin", None, Some(reg)),
        );
    }

    by_name
        .into_values()
        .take(MAX_REGISTERED_PLUGIN_VERSIONS)
        .collect()
}
