use super::super::discovery::{
    resolve_layout_descriptor, resolve_widget_descriptor,
};
use super::super::manifest;
use super::super::rpc;
use super::super::supervisor::{EmitInbox, HostBridges, PluginChildHandle};
use super::super::{
    is_reserved_core_table, resolve_command_descriptor, resolve_object_descriptor,
    validate_callback_decl, validate_command_decl, validate_hello_methods,
    validate_hello_surface_methods, validate_object_decl, CallbackMode, Capability, HelloReply,
    LayoutDescriptor, ModelDecl, ObjectDescriptor, PluginSpec, PluginStoreBridge, TableAccess,
    WidgetDescriptor,
};
use super::reload::LiveGroupConfigs;
use super::{matches_rerun_target, PreparedPlugin};
use crate::config::fold_lex_path;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// Attaches typed [`HostContext`] (`rpc::HostContext`), merged per-plugin config (`[<plugin>]` +
/// `[plugins.<plugin>]` for Agent scope, `[plugins.<plugin>]` + `[stores.<alias>.plugins.<plugin>]`
/// for Store scope, overlaid with trusted `plugin_configs`), and operator-resolved multi-group
/// `[[groups]]` `{ enabled, config }` maps onto discovered specs.
pub fn apply_host_and_config(
    specs: &mut [PluginSpec],
    host: &rpc::HostContext,
    plugin_configs: &std::collections::BTreeMap<String, Value>,
) {
    apply_host_config_and_groups(specs, host, plugin_configs, &BTreeMap::new());
}

/// Validates structural startup invariants for `ExecPlugins` without needing `ContractGraph`:
/// duplicate tool / model scheme / owned table names, unowned `[[tables]]` access, and empty
/// `consumes` / `emits` topic declarations.
pub(super) fn validate_exec_specs(specs: &[PluginSpec], tables_only: bool) -> Result<(), String> {
    let mut tool_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut scheme_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut table_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut owned_tables: BTreeSet<String> = BTreeSet::new();

    for spec in specs {
        if !tables_only {
            for t in &spec.tools {
                let tn = t.name.trim();
                if let Some(prev) = tool_owners.insert(tn.to_string(), spec.name.clone()) {
                    return Err(format!(
                        "duplicate tool '{tn}' owned by both '{}' and '{}'",
                        prev, spec.name
                    ));
                }
            }
            for m in &spec.models {
                for raw in &m.schemes {
                    let norm = raw.trim().trim_end_matches("://").to_ascii_lowercase();
                    if norm.is_empty() {
                        continue;
                    }
                    if let Some(prev) = scheme_owners.insert(norm.clone(), spec.name.clone()) {
                        if prev != spec.name {
                            return Err(format!(
                                "duplicate model scheme '{norm}://' owned by both '{prev}' and '{}'",
                                spec.name
                            ));
                        }
                    }
                }
            }
            for pat in &spec.consumes {
                if pat.trim().is_empty() {
                    return Err(format!("plugin '{}' declares an empty consumes topic", spec.name));
                }
            }
            for cb in &spec.callbacks {
                if cb.pattern.trim().is_empty() {
                    return Err(format!("plugin '{}' declares an empty consumes topic", spec.name));
                }
            }
            for topic in spec.emits.iter().chain(spec.lifecycle_emits.iter()) {
                if topic.trim().is_empty() {
                    return Err(format!("plugin '{}' declares an empty emits topic", spec.name));
                }
            }
            for req in &spec.requires {
                if req.trim().is_empty() {
                    return Err(format!("plugin '{}' declares an empty requires entry", spec.name));
                }
            }
        }
        for tn in spec
            .tables
            .iter()
            .map(|t| t.name.trim().to_string())
            .chain(
                spec.table_access
                    .iter()
                    .filter(|t| t.access == TableAccess::Owner)
                    .map(|t| t.name.trim().to_string()),
            )
        {
            owned_tables.insert(tn.clone());
            if let Some(prev) = table_owners.insert(tn.clone(), spec.name.clone()) {
                if prev != spec.name {
                    return Err(format!(
                        "duplicate [[tables]] owner for '{tn}' (owned by both '{prev}' and '{}')",
                        spec.name
                    ));
                }
            }
        }
    }
    for spec in specs {
        for t in &spec.table_access {
            if t.access != TableAccess::Owner {
                let tn = t.name.trim();
                if !tn.is_empty() && !is_reserved_core_table(tn) && !owned_tables.contains(tn) {
                    return Err(format!(
                        "plugin '{}' declares [[tables]] access for unknown/unowned table '{tn}'",
                        spec.name
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Like [`apply_host_and_config`], additionally overlaying trusted programmatic per-group
/// `group_overrides` (never populated from untrusted turn state).
pub fn apply_host_config_and_groups(
    specs: &mut [PluginSpec],
    host: &rpc::HostContext,
    plugin_configs: &std::collections::BTreeMap<String, Value>,
    group_overrides: &std::collections::BTreeMap<String, rpc::GroupConfigEntry>,
) {
    let loaded_cfg = host
        .config_path
        .as_deref()
        .filter(|p| p.exists())
        .map(crate::config::load_config_json);
    let file_err = loaded_cfg.as_ref().and_then(|r| r.as_ref().err().cloned());
    let file_root: Option<serde_json::Map<String, Value>> = loaded_cfg
        .and_then(Result::ok)
        .and_then(|v| v.as_object().cloned());
    let store_alias = host
        .store_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(':'));
    for spec in specs {
        spec.host = host.clone();
        let scope = spec.effective_scope();
        let mut merged = if scope.eq_ignore_ascii_case("store") {
            Value::Null
        } else {
            file_root
                .as_ref()
                .and_then(|root| root.get(&spec.name))
                .cloned()
                .unwrap_or(Value::Null)
        };
        manifest::merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            file_root.as_ref(),
            scope,
            &spec.name,
            host.role.as_deref(),
            store_alias,
        );
        if let Some(extra) = plugin_configs.get(&spec.name) {
            match (&mut merged, extra) {
                (Value::Object(dst), Value::Object(src)) => {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                (_, v) if !v.is_null() => merged = v.clone(),
                _ => {}
            }
        }
        spec.config = merged;
        if let Some(ref e) = file_err {
            if !spec.groups.is_empty() {
                spec.group_config_error = Some(e.clone());
                continue;
            }
        }
        match manifest::resolve_spec_group_configs(
            spec,
            file_root.as_ref(),
            host.role.as_deref(),
            store_alias,
            group_overrides,
        ) {
            Ok(gc) => {
                spec.group_configs = gc;
                spec.group_config_error = None;
            }
            Err(e) => {
                spec.group_configs.clear();
                spec.group_config_error = Some(e);
            }
        }
    }
}

fn upsert_by<T>(dst: &mut Vec<T>, item: T, mut same: impl FnMut(&T, &T) -> bool) {
    if let Some(existing) = dst.iter_mut().find(|e| same(e, &item)) {
        *existing = item;
    } else {
        dst.push(item);
    }
}

fn apply_register_with_models(
    spec: &mut PluginSpec,
    reg_payload: Option<HelloReply>,
) -> Result<Vec<ModelDecl>, String> {
    let mut reg_models = Vec::new();
    if let Some(HelloReply {
        events,
        tools,
        mut skills,
        widgets,
        commands,
        objects,
        layouts,
        tables,
        models,
        has_background_source,
        config_schema,
        methods,
        ..
    }) = reg_payload
    {
        validate_hello_methods(&spec.name, &methods)?;
        let has_disabled_group = !spec.groups.is_empty()
            && spec.group_configs.values().any(|g| !g.enabled);
        if has_disabled_group {
            // Retain manifest RPC callbacks (`command.is_none()`) belonging strictly to
            // startup-disabled `[[groups]]` so `filter_spec_with_models` keeps startup `callbacks`
            // filtered while populating `reloadable_callbacks` (gated by `live_groups` at dispatch
            // time) for live `enabled = false -> true` hot reloads.
            let pre_cbs = std::mem::take(&mut spec.callbacks);
            spec.callbacks = pre_cbs
                .into_iter()
                .filter(|cb| {
                    cb.command.is_none() && !spec.is_callback_enabled_by_groups(&cb.pattern)
                })
                .collect();
        }
        for cb in events {
            validate_callback_decl(&cb)?;
            if !spec
                .callbacks
                .iter()
                .any(|e| e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command)
            {
                spec.callbacks.push(cb);
            }
        }
        if has_disabled_group {
            spec.tools.clear();
        }
        for t in tools {
            upsert_by(&mut spec.tools, t, |a, b| a.name == b.name);
        }
        for s in &mut skills {
            if let Some(p) = s.path.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
                let abs = fold_lex_path(Path::new(p), Some(&spec.root_dir))
                    .map_err(|e| format!("plugin '{}' dynamic skill path: {e}", spec.name))?;
                s.path = Some(abs.display().to_string());
            }
        }
        for s in skills {
            if !spec.skills.iter().any(|e| e.name == s.name && e.path == s.path) {
                spec.skills.push(s);
            }
        }
        if has_background_source {
            spec.has_background_source = true;
        }
        if config_schema.is_some() {
            spec.config_schema = config_schema;
        }
        spec.widgets.extend(widgets);
        for cmd in commands {
            validate_command_decl(&spec.name, &cmd)?;
            upsert_by(&mut spec.commands, cmd, |a, b| a.id.trim() == b.id.trim());
        }
        for obj in objects {
            validate_object_decl(&spec.name, &obj)?;
            upsert_by(&mut spec.objects, obj, |a, b| a.id.trim() == b.id.trim());
        }
        spec.layouts.extend(layouts);
        for t in tables {
            if is_reserved_core_table(&t.name) {
                return Err(format!(
                    "plugin '{}': reserved Store table '{}' cannot be registered as owned",
                    spec.name, t.name
                ));
            }
            if !spec.tables.iter().any(|e| e.name == t.name) {
                spec.tables.push(t);
            }
        }
        reg_models = models;
        let exposes_tools = spec
            .tools
            .iter()
            .any(|t| t.command.is_none() && spec.is_tool_enabled_by_groups(&t.name));
        let exposes_blocking_or_async_cb = spec.callbacks.iter().any(|c| {
            c.command.is_none()
                && spec.is_callback_enabled_by_groups(&c.pattern)
                && matches!(c.mode, CallbackMode::Blocking | CallbackMode::Async)
        });
        let exposes_observe_cb = spec.callbacks.iter().any(|c| {
            c.command.is_none()
                && spec.is_callback_enabled_by_groups(&c.pattern)
                && matches!(c.mode, CallbackMode::Observe)
        });
        let manifest_declares_models = spec
            .models
            .iter()
            .any(|m| spec.is_model_enabled_by_groups(&m.name));
        let exposes_models = manifest_declares_models
            || reg_models.iter().any(|m| spec.is_model_enabled_by_groups(&m.name));
        validate_hello_surface_methods(
            &spec.name,
            exposes_tools,
            exposes_blocking_or_async_cb,
            exposes_observe_cb,
            exposes_models,
            &methods,
        )?;
    }
    Ok(reg_models)
}

pub fn is_store_backend_plugin(name: &str) -> bool {
    let t = name.trim();
    t == "store" || t.ends_with("_store") || t.ends_with("-store")
}

pub(crate) async fn spawn_register_and_filter(
    mut spec: PluginSpec,
    agent_id: &str,
    inbox: EmitInbox,
    bridges: HostBridges,
    shutdown_timeouts: Option<(std::time::Duration, std::time::Duration)>,
    pre_filter: impl FnOnce(&PluginSpec) -> Result<(), String>,
) -> Result<PreparedPlugin, String> {
    let (handle, reg_payload) =
        PluginChildHandle::spawn(&spec, agent_id, inbox.clone(), bridges.clone()).await?;
    let fail = |why: &'static str, err: String| async {
        match shutdown_timeouts {
            Some((grace, term)) => handle.shutdown_with_timeouts(why, grace, term).await,
            None => handle.shutdown().await,
        }
        Err(err)
    };
    let reg_models = match apply_register_with_models(&mut spec, reg_payload)
        .and_then(|m| pre_filter(&spec).map(|()| m))
    {
        Ok(m) => m,
        Err(err) => return fail("register_failed", err).await,
    };
    match filter_spec_with_models(
        spec,
        Some(handle.clone()),
        inbox,
        bridges.store.as_deref(),
        false,
        &reg_models,
    ) {
        Ok(prep) => Ok(prep),
        Err(err) => fail("prepare_failed", err).await,
    }
}

pub(super) async fn prepare_single_spec(
    spec: PluginSpec,
    agent_id: &str,
    bridges: HostBridges,
    skip_spawn: bool,
    replay_mode: bool,
    replay_rerun: Option<&str>,
) -> Result<PreparedPlugin, String> {
    if let Some(ref err) = spec.group_config_error {
        return Err(err.clone());
    }
    let skip_child = skip_spawn
        || !spec.has_any_enabled_group()
        || is_store_backend_plugin(&spec.name)
        || (replay_mode && !matches_rerun_target(replay_rerun, &spec.name));
    let inbox = EmitInbox::default();
    if !spec.cmd.is_empty() && !skip_child {
        return spawn_register_and_filter(spec, agent_id, inbox, bridges, None, |_| Ok(())).await;
    }
    filter_spec_with_models(spec, None, inbox, bridges.store.as_deref(), false, &[])
}

pub(crate) fn filter_spec(
    spec: PluginSpec,
    handle: Option<Arc<PluginChildHandle>>,
    inbox: EmitInbox,
    store_bridge: Option<&dyn PluginStoreBridge>,
    oneshot_only: bool,
) -> Result<PreparedPlugin, String> {
    filter_spec_with_models(spec, handle, inbox, store_bridge, oneshot_only, &[])
}

fn filter_tools_and_models(
    spec: &PluginSpec,
    oneshot_only: bool,
    extra_models: &[ModelDecl],
    denied: &mut Vec<String>,
) -> (Vec<super::super::ToolDecl>, Vec<ModelDecl>) {
    let tools = if spec.allowed.allows(Capability::Tools) {
        spec.tools
            .iter()
            .filter(|t| {
                (!oneshot_only || t.command.is_some()) && spec.is_tool_enabled_by_groups(&t.name)
            })
            .cloned()
            .collect()
    } else {
        if !spec.tools.is_empty() {
            denied.push("tools".into());
        }
        Vec::new()
    };

    let mut all_models = spec.models.clone();
    for m in extra_models {
        if !all_models.iter().any(|e| e.name == m.name) {
            all_models.push(m.clone());
        }
    }
    let group_models: Vec<ModelDecl> = all_models
        .iter()
        .filter(|m| spec.is_model_enabled_by_groups(&m.name))
        .cloned()
        .collect();
    let models = if spec.allowed.allows(Capability::Models) {
        group_models
    } else {
        if !all_models.is_empty() {
            denied.push("models".into());
        }
        Vec::new()
    };
    (tools, models)
}

struct FilteredSurfaces {
    widgets: Vec<WidgetDescriptor>,
    commands: Vec<super::super::CommandDescriptor>,
    objects: Vec<ObjectDescriptor>,
    layouts: Vec<LayoutDescriptor>,
    tables: Vec<super::super::TableDecl>,
}

fn filter_surfaces_and_tables(
    spec: &PluginSpec,
    store_bridge: Option<&dyn PluginStoreBridge>,
    oneshot_only: bool,
    denied: &mut Vec<String>,
) -> Result<FilteredSurfaces, String> {
    let widgets = if spec.allowed.allows(Capability::Widgets) {
        spec.widgets
            .iter()
            .map(|w| resolve_widget_descriptor(&spec.name, &spec.root_dir, w))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        if !spec.widgets.is_empty() {
            denied.push("widgets".into());
        }
        Vec::new()
    };

    let omnibox_allowed = spec.allows_omnibox();
    let commands = if omnibox_allowed {
        spec.commands
            .iter()
            .map(|c| resolve_command_descriptor(&spec.name, c))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        if !spec.commands.is_empty() {
            denied.push("commands".into());
        }
        Vec::new()
    };
    let objects = if omnibox_allowed {
        spec.objects
            .iter()
            .map(|o| resolve_object_descriptor(&spec.name, o))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        if !spec.objects.is_empty() {
            denied.push("objects".into());
        }
        Vec::new()
    };

    let layouts = if spec.allowed.allows(Capability::Layouts) {
        spec.layouts
            .iter()
            .map(|l| resolve_layout_descriptor(&spec.name, &spec.root_dir, l))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        if !spec.layouts.is_empty() {
            denied.push("layouts".into());
        }
        Vec::new()
    };

    let tables = if spec.allowed.allows(Capability::Tables) {
        if let Some(bridge) = store_bridge {
            if !spec.tables.is_empty() {
                bridge.ensure_tables(&spec.name, &spec.tables)?;
            }
        }
        spec.tables.clone()
    } else {
        if !oneshot_only && !spec.tables.is_empty() {
            denied.push("tables".into());
        }
        Vec::new()
    };

    if !oneshot_only {
        if let Some(bridge) = store_bridge {
            if !widgets.is_empty() || !layouts.is_empty() {
                bridge.publish_descriptors(&spec.name, &widgets, &layouts)?;
            }
        }
    }
    Ok(FilteredSurfaces { widgets, commands, objects, layouts, tables })
}

fn filter_spec_with_models(
    spec: PluginSpec,
    handle: Option<Arc<PluginChildHandle>>,
    inbox: EmitInbox,
    store_bridge: Option<&dyn PluginStoreBridge>,
    oneshot_only: bool,
    extra_models: &[ModelDecl],
) -> Result<PreparedPlugin, String> {
    if let Some(ref err) = spec.group_config_error {
        return Err(err.clone());
    }
    let mut denied = Vec::new();
    let (tools, models) = filter_tools_and_models(&spec, oneshot_only, extra_models, &mut denied);

    let supports_reload = handle.as_ref().is_some_and(|h| h.supports_config_reload())
        && !spec.groups.is_empty();
    let mut callbacks = Vec::new();
    let mut reloadable_callbacks = Vec::new();
    for cb in &spec.callbacks {
        if !spec.allowed.allows(cb.mode.required_capability()) {
            denied.push(format!("{}:{}", cb.mode.required_capability().as_str(), cb.pattern));
        } else if !oneshot_only || cb.command.is_some() {
            if spec.is_callback_enabled_by_groups(&cb.pattern) {
                callbacks.push(cb.clone());
            } else if supports_reload && cb.command.is_none() {
                reloadable_callbacks.push(cb.clone());
            }
        }
    }

    let (skill_paths, skills) = if spec.allowed.allows(Capability::Skills) {
        (spec.skill_paths.clone(), spec.skills.clone())
    } else {
        if !spec.skill_paths.is_empty() || !spec.skills.is_empty() {
            denied.push("skills".into());
        }
        (Vec::new(), Vec::new())
    };

    let FilteredSurfaces { widgets, commands, objects, layouts, tables } =
        filter_surfaces_and_tables(&spec, store_bridge, oneshot_only, &mut denied)?;

    let live_groups: LiveGroupConfigs =
        Arc::new(std::sync::Mutex::new(spec.group_configs.clone()));
    Ok(PreparedPlugin {
        spec,
        handle,
        inbox,
        live_groups,
        tools,
        callbacks,
        reloadable_callbacks,
        skill_paths,
        skills,
        widgets,
        commands,
        objects,
        layouts,
        tables,
        models,
        denied,
    })
}
