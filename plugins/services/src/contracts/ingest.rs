use super::ingest_spec::{group_from_decl, group_from_unsplit_spec, lookup_single_group_config};
use super::{
    default_cross_scope_relays, extend_unique, push_unique, ContractGraph, ContractSource,
    PluginGroupContract, HOST_BRIDGE_EVENT_TOPICS,
};
use impromptu_core::Context;
use impromptu_core::config::{load_config_json, resolve_config_path};
use impromptu_core::contracts::{
    ContextContractExt,
    DisabledPluginGroups,
    EntityScope,
    FuncContractExt,
};
use impromptu_core::plugin::discovery::{
    discover_config_and_root_plugins_tolerant,
    load_store_plugins_with_disabled,
};
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::plugin::manifest::{
    resolve_named_plugin_group,
    resolve_spec_group_configs,
    PluginSpec,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

impl ContractGraph {
    pub fn new() -> Self {
        Self {
            groups: Vec::new(),
            relays: default_cross_scope_relays(),
            extra_producers: BTreeMap::new(),
        }
    }

    pub fn with_extra_producers<I, S>(mut self, scope: EntityScope, topics: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let entry = self.extra_producers.entry(scope).or_default();
        extend_unique(entry, topics);
        self
    }

    pub fn with_host_bridge_producers(self) -> Self {
        self.with_extra_producers(
            EntityScope::Agent,
            HOST_BRIDGE_EVENT_TOPICS.iter().copied(),
        )
    }

    /// Extracts a `ContractGraph` from a live in-process `core::Context`.
    pub fn from_context(ctx: &Context, default_scope: EntityScope) -> Self {
        let mut graph = Self::new();
        graph.ingest_context(ctx, default_scope);
        graph
    }

    /// Extracts a combined `ContractGraph` from optional Agent and Store `Context`s.
    pub fn from_contexts(agent: Option<&Context>, store: Option<&Context>) -> Self {
        let mut graph = Self::new();
        if let Some(ctx) = agent {
            graph.ingest_context(ctx, EntityScope::Agent);
        }
        if let Some(ctx) = store {
            graph.ingest_context(ctx, EntityScope::Store);
        }
        graph
    }

    /// Extracts a `ContractGraph` from discovered `PluginSpec` manifests
    /// (preserving duplicate entries so `duplicate_owner` fires).
    pub fn from_specs(specs: &[PluginSpec]) -> Self {
        let mut graph = Self::new();
        for spec in specs {
            graph.ingest_spec_inner(spec, true, None, false);
        }
        graph
    }

    /// Builds a config-aware `ContractGraph` across both Agent and Store scopes from the unified
    /// `[plugins]` table in `config_path` and extra `plugin_dirs`, preserving disabled plugin
    /// groups so toggle simulation covers re-enable flows.
    pub fn from_config_and_dirs(
        config_path: Option<&Path>,
        plugin_dirs: &[PathBuf],
    ) -> Result<Self, String> {
        let resolved_cfg = resolve_config_path(config_path);
        let root_map: Option<Map<String, Value>> = match resolved_cfg.as_deref() {
            Some(p) if p.exists() => load_config_json(p)?.as_object().cloned(),
            _ => None,
        };
        let report = discover_config_and_root_plugins_tolerant(config_path, plugin_dirs);
        if let Some(issue) = report
            .issues
            .iter()
            .find(|i| i.code != "plugin_contract_invalid")
        {
            return Err(issue.message.clone());
        }
        let mut graph = Self::new().with_host_bridge_producers();
        for (spec, plugin_enabled, _src) in &report.plugins {
            graph.ingest_spec(spec, *plugin_enabled, root_map.as_ref());
        }
        if let Some(cfg) = resolved_cfg.as_deref().filter(|p| p.exists()) {
            if let Ok((store_specs, store_disabled)) = load_store_plugins_with_disabled(Some(cfg)) {
                for spec in &store_specs {
                    let plugin_enabled = !store_disabled.contains(&spec.name)
                        || spec
                            .groups_in_scope("store")
                            .any(|g| !store_disabled.contains(&g.name));
                    graph.ingest_spec(spec, plugin_enabled, root_map.as_ref());
                }
            }
        }
        Ok(graph)
    }

    /// Ingests all `Func`s and `PluginContractMeta` records from `ctx`, merging
    /// cleanly with any existing manifest group of the same `(scope, name)`.
    pub fn ingest_context(&mut self, ctx: &Context, default_scope: EntityScope) {
        let mut by_key: BTreeMap<(EntityScope, String), usize> = self
            .groups
            .iter()
            .enumerate()
            .map(|(i, g)| ((g.scope, g.name.clone()), i))
            .collect();

        let mut touched_indices = BTreeSet::new();
        for meta in ctx.declared_plugin_contracts() {
            // `ExecPlugins::register` invokes `install_host_hooks` on Store contexts too; keep the
            // Agent-scoped `host_tools` runtime contract confined to Agent contexts.
            if meta.scope != default_scope && meta.name == "host_tools" {
                continue;
            }
            let key = (meta.scope, meta.name.clone());
            let idx = *by_key.entry(key).or_insert_with(|| {
                let i = self.groups.len();
                self.groups.push(PluginGroupContract {
                    name: meta.name.clone(),
                    binary: meta.binary.clone(),
                    scope: meta.scope,
                    enabled: true,
                    pinned: meta.pinned,
                    kind: meta.kind.unwrap_or(PluginGroupKind::Capability),
                    source: ContractSource::InProc,
                    description: meta.description.clone(),
                    has_tables_capability: true,
                    ..PluginGroupContract::default()
                });
                i
            });
            touched_indices.insert(idx);
            let g = &mut self.groups[idx];
            if g.source == ContractSource::Manifest {
                g.source = ContractSource::Merged;
            }
            if let Some(kind) = meta.kind {
                g.kind = kind;
            }
            g.pinned |= meta.pinned;
            if g.description.is_empty() && !meta.description.is_empty() {
                g.description = meta.description;
            }
            if g.binary.is_empty() && !meta.binary.is_empty() {
                g.binary = meta.binary;
            }
            extend_unique(&mut g.requires, meta.requires);
            extend_unique(&mut g.emit_schemes, meta.emit_schemes);
            extend_unique(&mut g.on, meta.on);
            extend_unique(&mut g.emits, meta.emits);
            extend_unique(&mut g.lifecycle_emits, meta.lifecycle_emits);
            extend_unique(&mut g.state_reads, meta.state_reads);
            extend_unique(&mut g.state_writes, meta.state_writes);
            extend_unique(&mut g.owned_tables, meta.owned_tables);
            extend_unique(&mut g.read_tables, meta.read_tables);
            extend_unique(&mut g.write_tables, meta.write_tables);
            if g.config_schema.is_none() {
                g.config_schema = meta.config_schema;
            }
            for (k, v) in meta.event_schemas {
                g.event_schemas.entry(k).or_insert(v);
            }
        }

        let disabled_groups = ctx.extensions.get::<DisabledPluginGroups>();
        let is_disabled = |name: &str| {
            disabled_groups
                .as_ref()
                .is_some_and(|d| d.parked.contains_key(name))
        };
        let parked_iter = disabled_groups
            .iter()
            .flat_map(|d| d.parked.values().flat_map(|v| v.iter()))
            .map(|f| (f, false));
        let active_iter = ctx.funcs.iter().map(|f| (f, true));

        let mut inferred_kind_indices = BTreeSet::new();
        for (func, func_enabled) in active_iter.chain(parked_iter) {
            let fc = func.func_contract(default_scope);
            // Internal host OOP proxy callbacks (`oop.<plugin>`, `oop.reap`) are transport
            // dispatchers; the OOP plugins' own contracts come from their `PluginSpec` manifests.
            if fc.plugin == "exec_plugins" {
                continue;
            }
            let key = (fc.scope, fc.plugin.clone());
            let idx = *by_key.entry(key).or_insert_with(|| {
                let i = self.groups.len();
                inferred_kind_indices.insert(i);
                self.groups.push(PluginGroupContract {
                    name: fc.plugin.clone(),
                    scope: fc.scope,
                    enabled: func_enabled,
                    source: ContractSource::InProc,
                    has_tables_capability: true,
                    ..PluginGroupContract::default()
                });
                i
            });
            touched_indices.insert(idx);
            let g = &mut self.groups[idx];
            if !func_enabled {
                g.enabled = false;
            }
            if g.source == ContractSource::Manifest {
                g.source = ContractSource::Merged;
            }
            if fc.is_tool {
                push_unique(&mut g.tools, fc.name.clone());
            }
            for s in &fc.emit_schemes {
                push_unique(&mut g.emit_schemes, s.clone());
            }
            if let Some(existing) = g.funcs.iter_mut().find(|x| x.name == fc.name) {
                *existing = fc;
            } else {
                g.funcs.push(fc);
            }
        }
        for idx in touched_indices {
            let g = &mut self.groups[idx];
            if is_disabled(&g.name) {
                g.enabled = false;
            }
        }
        for idx in inferred_kind_indices {
            let kind = self.groups[idx].infer_kind();
            self.groups[idx].kind = kind;
        }
    }

    /// Ingests a single `PluginSpec` (expanding `[[groups]]` into first-class
    /// `PluginGroupContract` nodes, or a single node when `groups` is empty).
    pub fn ingest_spec(
        &mut self,
        spec: &PluginSpec,
        plugin_enabled: bool,
        root_config: Option<&Map<String, Value>>,
    ) {
        self.ingest_spec_inner(spec, plugin_enabled, root_config, true);
    }

    fn ingest_spec_inner(
        &mut self,
        spec: &PluginSpec,
        plugin_enabled: bool,
        root_config: Option<&Map<String, Value>>,
        dedup_same_binary: bool,
    ) {
        if spec.groups.is_empty() {
            let scope = EntityScope::parse_lossy(spec.scope.as_deref());
            let def_en = spec.default_enabled.unwrap_or(true);
            let (cfg_enabled, cfg_val) =
                lookup_single_group_config(root_config, scope, &spec.name, def_en);
            let enabled = plugin_enabled && cfg_enabled;
            let mut node = group_from_unsplit_spec(spec, scope, enabled);
            node.config = cfg_val.or_else(|| (!spec.config.is_null()).then(|| spec.config.clone()));
            self.push_manifest_group(node, dedup_same_binary);
            return;
        }

        let resolved_groups = if !spec.group_configs.is_empty() {
            spec.group_configs.clone()
        } else {
            resolve_spec_group_configs(spec, root_config, None, None, &BTreeMap::new())
                .unwrap_or_default()
        };
        let eff_scope = spec.effective_scope();
        let any_eff_scope_group_en = spec.groups_in_scope(eff_scope).any(|g| {
            resolved_groups
                .get(&g.name)
                .map_or_else(|| g.is_default_enabled(), |e| e.enabled)
        });

        let default_scope = EntityScope::parse_lossy(spec.scope.as_deref());
        let primary_name = spec
            .groups
            .iter()
            .find(|g| g.name == spec.name)
            .or_else(|| {
                spec.groups.iter().find(|g| {
                    EntityScope::parse_lossy(Some(g.effective_scope(spec.scope.as_deref())))
                        == default_scope
                })
            })
            .or_else(|| spec.groups.first())
            .map(|g| g.name.as_str());

        for g in &spec.groups {
            let g_scope_str = g.effective_scope(spec.scope.as_deref());
            let scope = EntityScope::parse_lossy(Some(g_scope_str));
            let is_primary = primary_name == Some(g.name.as_str());
            let in_eff_scope = g_scope_str.eq_ignore_ascii_case(eff_scope);
            let cross_scope_entry = (!in_eff_scope).then(|| {
                resolved_groups.get(&g.name).cloned().or_else(|| {
                    resolve_named_plugin_group(
                        root_config,
                        g_scope_str,
                        &g.name,
                        g.is_default_enabled(),
                        None,
                        None,
                    )
                    .ok()
                })
            });
            let entry = if in_eff_scope {
                resolved_groups.get(&g.name)
            } else {
                cross_scope_entry.as_ref().and_then(Option::as_ref)
            };
            let group_en = entry.map_or_else(|| g.is_default_enabled(), |e| e.enabled);
            let enabled = if in_eff_scope {
                plugin_enabled && group_en
            } else {
                // Cross-scope group in a dual-scope manifest: disabled when the whole plugin
                // record/binary is disabled (`!plugin_enabled` while at least one default-scope
                // group stayed enabled in config), otherwise governed by its own scope's toggle.
                let whole_binary_disabled = !plugin_enabled && any_eff_scope_group_en;
                !whole_binary_disabled && group_en
            };
            let mut node = group_from_decl(spec, g, scope, enabled, is_primary);
            node.config = entry.map(|e| e.config.clone()).filter(|v| !v.is_null());
            self.push_manifest_group(node, dedup_same_binary);
        }
    }

    fn push_manifest_group(&mut self, node: PluginGroupContract, dedup_same_binary: bool) {
        if dedup_same_binary {
            if let Some(existing) = self
                .groups
                .iter_mut()
                .find(|g| g.scope == node.scope && g.name == node.name && g.binary == node.binary)
            {
                *existing = node;
                return;
            }
        }
        self.groups.push(node);
    }

    pub fn group(&self, scope: EntityScope, name: &str) -> Option<&PluginGroupContract> {
        self.groups
            .iter()
            .find(|g| g.scope == scope && g.name == name)
    }

    pub fn group_mut(
        &mut self,
        scope: EntityScope,
        name: &str,
    ) -> Option<&mut PluginGroupContract> {
        self.groups
            .iter_mut()
            .find(|g| g.scope == scope && g.name == name)
    }
}

