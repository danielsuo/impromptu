use super::{
    ContractSource, EntityScope, FuncContract, PluginGroupContract, WidgetContract,
    normalize_scheme, push_unique,
};
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::plugin::manifest::{resolve_named_plugin_group, PluginGroupDecl};
use impromptu_core::plugin::{Capability, PluginSpec, TableAccess};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn lookup_single_group_config(
    root: Option<&Map<String, Value>>,
    scope: EntityScope,
    name: &str,
    default_enabled: bool,
) -> (bool, Option<Value>) {
    match resolve_named_plugin_group(
        root,
        scope.as_str(),
        name,
        default_enabled,
        None,
        None,
    ) {
        Ok(entry) => (
            entry.enabled,
            (!entry.config.is_null()).then_some(entry.config),
        ),
        Err(_) => (default_enabled, None),
    }
}

fn collect_spec_tables(
    spec: &PluginSpec,
) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>, bool) {
    let owned: Vec<String> = spec.tables.iter().map(|t| t.name.clone()).collect();
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for ta in &spec.table_access {
        match ta.access {
            TableAccess::Read => push_unique(&mut reads, ta.name.clone()),
            TableAccess::ReadWrite | TableAccess::Owner => push_unique(&mut writes, ta.name.clone()),
        }
    }
    let mut cap_tables = Vec::new();
    for name in spec
        .tables_allow
        .iter()
        .chain(spec.read_tables.iter())
        .chain(spec.write_tables.iter())
    {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            push_unique(&mut cap_tables, trimmed.to_string());
        }
    }
    let has_cap = spec.allowed.allows(Capability::Tables);
    (owned, reads, writes, cap_tables, has_cap)
}

fn widgets_from_spec(spec: &PluginSpec) -> Vec<WidgetContract> {
    spec.widgets
        .iter()
        .map(|w| WidgetContract {
            id: w.kind.clone(),
            kind: w.kind.clone(),
            title: w.title.clone(),
            subscribes: w.subscribes.clone(),
            tables: w.tables.clone(),
        })
        .collect()
}

fn layouts_from_spec(spec: &PluginSpec) -> Vec<String> {
    spec.layouts.iter().map(|l| l.name.clone()).collect()
}

fn skills_from_spec(spec: &PluginSpec) -> Vec<String> {
    spec.skills.iter().map(|s| s.name.clone()).collect()
}

fn models_from_spec(spec: &PluginSpec) -> Vec<String> {
    spec.models.iter().map(|m| m.name.clone()).collect()
}

fn binary_name_from_spec(spec: &PluginSpec) -> String {
    spec.cmd
        .first()
        .and_then(|c| Path::new(c).file_name().and_then(|n| n.to_str()))
        .map(ToString::to_string)
        .unwrap_or_else(|| spec.name.clone())
}

pub(super) fn group_from_unsplit_spec(
    spec: &PluginSpec,
    scope: EntityScope,
    enabled: bool,
) -> PluginGroupContract {
    let mut on = Vec::new();
    for c in &spec.consumes {
        push_unique(&mut on, c.clone());
    }
    for cb in &spec.callbacks {
        if !cb.pattern.trim().is_empty() {
            push_unique(&mut on, cb.pattern.clone());
        }
    }

    let mut emits = Vec::new();
    for e in &spec.emits {
        push_unique(&mut emits, e.clone());
    }
    let mut lifecycle_emits = Vec::new();
    for e in &spec.lifecycle_emits {
        push_unique(&mut lifecycle_emits, e.clone());
    }
    if spec.root_dir.as_os_str().is_empty() && emits.is_empty() && lifecycle_emits.is_empty() {
        for e in &spec.emit_allow {
            if !e.trim().is_empty() {
                push_unique(&mut lifecycle_emits, e.trim().to_string());
            }
        }
    }

    let tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    let (owned_tables, read_tables, write_tables, capability_tables, has_tables_capability) =
        collect_spec_tables(spec);

    let mut funcs = Vec::new();
    for t in &spec.tools {
        funcs.push(FuncContract {
            name: t.name.clone(),
            plugin: spec.name.clone(),
            scope,
            description: t.description.clone(),
            is_tool: true,
            ..FuncContract::default()
        });
    }
    for (idx, cb) in spec.callbacks.iter().enumerate() {
        if cb.pattern.trim().is_empty() {
            continue;
        }
        funcs.push(FuncContract {
            name: format!("{}.on[{idx}]", spec.name),
            plugin: spec.name.clone(),
            scope,
            on: vec![cb.pattern.clone()],
            priority: cb.priority,
            ..FuncContract::default()
        });
    }

    let mut node = PluginGroupContract {
        name: spec.name.clone(),
        binary: binary_name_from_spec(spec),
        scope,
        enabled,
        pinned: spec.pinned,
        kind: spec.kind.unwrap_or(PluginGroupKind::Capability),
        source: ContractSource::Manifest,
        description: spec.description.clone().unwrap_or_default(),
        requires: spec.requires.clone(),
        emit_schemes: spec
            .emit_schemes
            .iter()
            .map(|s| normalize_scheme(s))
            .filter(|s| !s.is_empty())
            .collect(),
        config_schema: spec.config_schema.clone(),
        config: None,
        funcs,
        on,
        emits,
        lifecycle_emits,
        event_schemas: spec.event_schemas.clone(),
        state_reads: spec.state_keys.read.clone(),
        state_writes: spec.state_keys.write.clone(),
        tools,
        owned_tables,
        read_tables,
        write_tables,
        capability_tables,
        has_tables_capability,
        widgets: widgets_from_spec(spec),
        layouts: layouts_from_spec(spec),
        skills: skills_from_spec(spec),
        models: models_from_spec(spec),
    };
    if spec.kind.is_none() {
        node.kind = node.infer_kind();
    }
    node
}


fn build_group_funcs(
    spec: &PluginSpec,
    decl: &PluginGroupDecl,
    scope: EntityScope,
    on: &mut Vec<String>,
) -> Vec<FuncContract> {
    let tool_desc: BTreeMap<&str, &str> = spec
        .tools
        .iter()
        .map(|t| (t.name.as_str(), t.description.as_str()))
        .collect();
    let mut funcs = Vec::new();
    for t in &decl.tools {
        funcs.push(FuncContract {
            name: t.clone(),
            plugin: decl.name.clone(),
            scope,
            description: tool_desc.get(t.as_str()).copied().unwrap_or("").to_string(),
            is_tool: true,
            ..FuncContract::default()
        });
    }
    for (idx, cb) in decl.callbacks.iter().enumerate() {
        if cb.pattern.trim().is_empty() {
            continue;
        }
        push_unique(on, cb.pattern.clone());
        funcs.push(FuncContract {
            name: format!("{}.on[{idx}]", decl.name),
            plugin: decl.name.clone(),
            scope,
            on: vec![cb.pattern.clone()],
            priority: cb.priority,
            ..FuncContract::default()
        });
    }
    if funcs.is_empty()
        && (!on.is_empty()
            || !decl.emits.is_empty()
            || !decl.lifecycle_emits.is_empty()
            || !decl.state_reads.is_empty()
            || !decl.state_writes.is_empty())
    {
        funcs.push(FuncContract {
            name: decl.name.clone(),
            plugin: decl.name.clone(),
            scope,
            description: decl.description.clone().unwrap_or_default(),
            on: on.clone(),
            emits: decl.emits.clone(),
            lifecycle_emits: decl.lifecycle_emits.clone(),
            state_reads: decl.state_reads.clone(),
            state_writes: decl.state_writes.clone(),
            requires: decl.requires.clone(),
            ..FuncContract::default()
        });
    }
    funcs
}

pub(super) fn group_from_decl(
    spec: &PluginSpec,
    decl: &PluginGroupDecl,
    scope: EntityScope,
    enabled: bool,
    attach_bundle_assets: bool,
) -> PluginGroupContract {
    let mut on = decl.on.clone();
    let funcs = build_group_funcs(spec, decl, scope, &mut on);
    let (owned_tables, read_tables, write_tables, capability_tables, has_tables_capability) =
        if attach_bundle_assets {
            collect_spec_tables(spec)
        } else {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), true)
        };

    let mut emit_schemes: Vec<String> = decl
        .emit_schemes
        .iter()
        .map(|s| normalize_scheme(s))
        .filter(|s| !s.is_empty())
        .collect();
    if attach_bundle_assets {
        for s in &spec.emit_schemes {
            let norm = normalize_scheme(s);
            if !norm.is_empty() {
                push_unique(&mut emit_schemes, norm);
            }
        }
    }

    let mut node = PluginGroupContract {
        name: decl.name.clone(),
        binary: binary_name_from_spec(spec),
        scope,
        enabled,
        pinned: decl.pinned || (attach_bundle_assets && spec.pinned),
        kind: decl.kind.unwrap_or(PluginGroupKind::Capability),
        source: ContractSource::Manifest,
        description: decl.description.clone().unwrap_or_default(),
        requires: decl.requires.clone(),
        emit_schemes,
        config_schema: decl
            .config_schema
            .clone()
            .or_else(|| attach_bundle_assets.then(|| spec.config_schema.clone()).flatten()),
        config: None,
        funcs,
        on,
        emits: decl.emits.clone(),
        lifecycle_emits: decl.lifecycle_emits.clone(),
        event_schemas: if decl.event_schemas.is_empty() {
            spec.event_schemas
                .iter()
                .filter(|(topic, _)| {
                    decl.emits
                        .iter()
                        .chain(decl.lifecycle_emits.iter())
                        .chain(decl.on.iter())
                        .any(|pat| super::event_patterns_overlap(pat, topic))
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        } else {
            decl.event_schemas.clone()
        },
        state_reads: decl.state_reads.clone(),
        state_writes: decl.state_writes.clone(),
        tools: decl.tools.clone(),
        owned_tables,
        read_tables,
        write_tables,
        capability_tables,
        has_tables_capability,
        widgets: if attach_bundle_assets {
            widgets_from_spec(spec)
        } else {
            Vec::new()
        },
        layouts: if attach_bundle_assets {
            layouts_from_spec(spec)
        } else {
            Vec::new()
        },
        skills: if attach_bundle_assets {
            skills_from_spec(spec)
        } else {
            Vec::new()
        },
        models: if attach_bundle_assets {
            models_from_spec(spec)
        } else {
            Vec::new()
        },
    };
    if decl.kind.is_none() {
        node.kind = node.infer_kind();
    }
    node
}
