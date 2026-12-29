use super::types::{
    HookInspectEntry, InspectSummary, MethodInspectEntry, PluginInspectEntry, PluginInspectInput,
    RuntimeInspection, TableInspectEntry, ToolInspectEntry,
};
use crate::auto_update::build_version;
use crate::contracts::check_plugin_contracts_with_producers;
use impromptu_core::{matches_event_pattern, Func};
use crate::local_io::plugin_fs::is_store_backend_plugin;
use impromptu_core::plugin::is_reserved_core_table;
use impromptu_core::rpc::{MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use crate::plugin_host::PluginRunState;
use impromptu_core::plugin::{
    resolve_tool_ui_renderer,
    CallbackMode,
    Capability,
    ModelDecl,
    PluginSpec,
    TableAccess,
    CORE_PLUGIN_RPC_VERSION,
    DEFAULT_CALLBACK_TIMEOUT_MS,
    METHOD_AGENT_PING,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::agent::model::{host_methods, plugin_methods, METHOD_MODEL_COMPLETE};
use impromptu_core::tool::{tool_decl_from_func, DoorClass, FuncToolExt};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const METHOD_STORE_OPEN: &str = "store/open";
const METHOD_STORE_CLOSE: &str = "store/close";
const METHOD_STORE_ENSURE_TABLE: &str = "store/ensure_table";
const METHOD_STORE_READ: &str = "store/read";
const METHOD_STORE_TRY_READ_TABLE: &str = "store/try_read_table";
const METHOD_STORE_COMMIT: &str = "store/commit";
const METHOD_STORE_WATCH: &str = "store/watch";

fn store_backend_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_OPEN),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_CLOSE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_ENSURE_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_READ),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_TRY_READ_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_COMMIT),
        MethodSpec::stream::<Value, Value, Value>(METHOD_STORE_WATCH),
    ]
}

/// Converts a registered kernel or host [`Func`] into a [`ToolInspectEntry`], if it is a tool.
pub fn tool_inspect_from_func(
    func: &Func,
    source: impl Into<String>,
    source_kind: impl Into<String>,
) -> Option<ToolInspectEntry> {
    FuncToolExt::tool_schema(func)?;
    let decl = tool_decl_from_func(func, None);
    let door = DoorClass::from_slug(decl.effective_door_slug()).unwrap_or_default();
    let ui_renderer = resolve_tool_ui_renderer(&decl.name, decl.effective_ui_renderer(), |_| None);
    Some(ToolInspectEntry {
        name: decl.name,
        source: source.into(),
        source_kind: source_kind.into(),
        description: decl.description,
        door,
        timeout_ms: decl.timeout_ms,
        enabled: true,
        permitted: true,
        live_verified: true,
        parameters: decl.parameters,
        ui_renderer,
    })
}

/// Builds a [`MethodInspectEntry`] from a [`MethodSpec`].
pub fn method_inspect_from_spec(
    spec: &MethodSpec,
    category: impl Into<String>,
) -> MethodInspectEntry {
    let mode = if spec.output_schema.is_none() {
        "notify"
    } else if spec.chunk_schema.is_some() {
        "stream"
    } else {
        "rpc"
    };
    MethodInspectEntry {
        method: spec.method.clone(),
        mode: mode.into(),
        category: category.into(),
        providers: Vec::new(),
        live_verified: false,
        input_schema: spec.input_schema.clone(),
        output_schema: spec.output_schema.clone(),
        chunk_schema: spec.chunk_schema.clone(),
    }
}

fn mode_rank(mode: CallbackMode) -> u8 {
    match mode {
        CallbackMode::Blocking => 0,
        CallbackMode::Async => 1,
        CallbackMode::Observe => 2,
    }
}

fn cap_ok(spec: &PluginSpec, has_cfg: bool, cap: Capability) -> bool {
    !has_cfg || spec.allowed.allows(cap)
}

fn static_plugin_methods(spec: &PluginSpec, models: &[ModelDecl]) -> Vec<&'static str> {
    if spec.cmd.is_empty() {
        return Vec::new();
    }
    let mut out = vec![
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    ];
    if !spec.tools.is_empty() {
        out.extend([METHOD_TOOLS_LIST, METHOD_TOOLS_CALL]);
    }
    if spec.callbacks.iter().any(|c| matches!(c.mode, CallbackMode::Blocking | CallbackMode::Async))
    {
        out.push(METHOD_EVENT_HANDLE);
    }
    if spec.callbacks.iter().any(|c| c.mode == CallbackMode::Observe) {
        out.push(METHOD_EVENT_OBSERVE);
    }
    if !models.is_empty() {
        out.push(METHOD_MODEL_COMPLETE);
    }
    if !spec.widgets.is_empty() {
        out.push("widget/action");
    }
    if spec.skills.iter().any(|s| s.lazy) {
        out.push("skill/read");
    }
    if spec.name == "compaction" {
        out.push("context/compact");
    }
    if spec.name == "net" {
        out.push(METHOD_AGENT_PING);
    }
    if is_store_backend_plugin(&spec.name) {
        out.extend([
            METHOD_STORE_OPEN,
            METHOD_STORE_CLOSE,
            METHOD_STORE_ENSURE_TABLE,
            METHOD_STORE_READ,
            METHOD_STORE_TRY_READ_TABLE,
            METHOD_STORE_COMMIT,
            METHOD_STORE_WATCH,
        ]);
    }
    if spec.name == "tape" {
        out.extend([
            "tape/load",
            "tape/latest_seq",
            "tape/since_seq",
            "tape/skill_usage",
        ]);
    }
    out
}


fn insert_method_catalog(
    map: &mut BTreeMap<String, MethodInspectEntry>,
    specs: Vec<MethodSpec>,
    cat: &str,
    prov: Option<&str>,
) {
    for spec in specs {
        let entry = map
            .entry(spec.method.clone())
            .or_insert_with(|| method_inspect_from_spec(&spec, cat));
        if let Some(p) = prov {
            if !entry.providers.iter().any(|x| x == p) {
                entry.providers.push(p.to_string());
            }
        }
    }
}

fn collect_initial_methods(extra_methods: &[(MethodSpec, &str, &str)]) -> BTreeMap<String, MethodInspectEntry> {
    let mut methods: BTreeMap<String, MethodInspectEntry> = BTreeMap::new();
    insert_method_catalog(
        &mut methods,
        vec![
            MethodSpec::rpc::<(), Vec<MethodSpec>>(RPC_METHODS_METHOD),
            MethodSpec::notify::<Value>(RPC_CANCEL_METHOD),
        ],
        "builtin",
        Some("core::rpc"),
    );
    insert_method_catalog(&mut methods, plugin_methods(), "plugin", None);
    insert_method_catalog(&mut methods, host_methods(), "host", Some("host"));
    insert_method_catalog(&mut methods, store_backend_methods(), "store_backend", None);
    for (spec, cat, prov) in extra_methods {
        let entry = methods
            .entry(spec.method.clone())
            .or_insert_with(|| method_inspect_from_spec(spec, *cat));
        if !prov.is_empty() && !entry.providers.iter().any(|x| x == prov) {
            entry.providers.push((*prov).to_string());
        }
    }
    methods
}

fn collect_plugin_surfaces(
    input: &PluginInspectInput,
    has_cfg: bool,
    contract_warnings: &[String],
    tools: &mut Vec<ToolInspectEntry>,
    hooks: &mut Vec<HookInspectEntry>,
    tables: &mut BTreeMap<String, TableInspectEntry>,
    methods: &mut BTreeMap<String, MethodInspectEntry>,
) -> PluginInspectEntry {
    let spec = &input.spec;
    let plugin_warnings: Vec<String> = contract_warnings
        .iter()
        .filter(|w| w.contains(&format!("'{}'", spec.name)))
        .cloned()
        .collect();

    let tools_cap = cap_ok(spec, has_cfg, Capability::Tools);
    let effective_tools = input.live_tools.as_deref().unwrap_or(&spec.tools);
    let tools_live = input.live_tools.is_some();
    for t in effective_tools {
        tools.push(ToolInspectEntry {
            name: t.name.clone(),
            source: spec.name.clone(),
            source_kind: "plugin".into(),
            description: t.description.clone(),
            door: DoorClass::from_slug(t.effective_door_slug()).unwrap_or_default(),
            timeout_ms: t.timeout_ms,
            enabled: input.enabled,
            permitted: input.enabled && tools_cap,
            live_verified: tools_live,
            parameters: t.parameters.clone(),
            ui_renderer: t.effective_ui_renderer().map(str::to_string),
        });
    }

    for cb in &spec.callbacks {
        let permitted = input.enabled && cap_ok(spec, has_cfg, cb.mode.required_capability());
        hooks.push(HookInspectEntry {
            order: 0,
            plugin: spec.name.clone(),
            pattern: cb.pattern.clone(),
            mode: cb.mode,
            priority: cb.priority,
            state: cb.effective_state_view(),
            delivery: cb.delivery,
            on_timeout: cb.on_timeout,
            timeout_ms: cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS),
            one_shot: cb.command.is_some(),
            enabled: input.enabled,
            permitted,
        });
    }

    let tables_cap = cap_ok(spec, has_cfg, Capability::Tables);
    collect_plugin_tables(spec, input.enabled, has_cfg, tables_cap, tables);
    collect_plugin_methods(spec, input, has_cfg, methods);
    let skill_count = count_plugin_skills(spec);

    PluginInspectEntry {
        name: spec.name.clone(),
        version: spec.version.clone(),
        rpc_version: spec.rpc_version,
        enabled: input.enabled,
        source: input.source.clone(),
        path: spec.root_dir.display().to_string(),
        cmd: spec.cmd.clone(),
        allowed_capabilities: spec.allowed.as_strings(),
        allow_in_subagent: spec.allow_in_subagent,
        emit_allow: spec.emit_allow.clone(),
        has_background_source: spec.has_background_source,
        live_probed: input.live_tools.is_some() || input.live_methods.is_some(),
        runtime: input.runtime.clone(),
        tools_count: effective_tools.len(),
        hooks_count: spec.callbacks.len(),
        tables_count: spec.tables.len() + spec.table_access.len(),
        widgets_count: spec.widgets.len(),
        layouts_count: spec.layouts.len(),
        skills_count: skill_count,
        models_count: input.models.len(),
        warnings: plugin_warnings,
        error: input.parse_error.clone(),
    }
}

fn collect_plugin_tables(
    spec: &PluginSpec,
    enabled: bool,
    has_cfg: bool,
    tables_cap: bool,
    tables: &mut BTreeMap<String, TableInspectEntry>,
) {
    for t in &spec.tables {
        let entry = tables.entry(t.name.clone()).or_insert_with(|| TableInspectEntry {
            name: t.name.clone(),
            core_table: is_reserved_core_table(&t.name),
            owner: None,
            primary_key: None,
            versioned: false,
            columns: Vec::new(),
            readers: Vec::new(),
            writers: Vec::new(),
        });
        entry.owner = Some(spec.name.clone());
        entry.primary_key = Some(t.primary_key.clone());
        entry.versioned = t.versioned;
        entry.columns = t
            .columns
            .iter()
            .map(|c| json!({ "name": c.name, "type": c.ty, "nullable": c.nullable }))
            .collect();
        if enabled && tables_cap && (!has_cfg || spec.check_table_access(&t.name, false).is_ok()) {
            push_unique(&mut entry.readers, &spec.name);
        }
        if enabled && tables_cap && (!has_cfg || spec.check_table_access(&t.name, true).is_ok()) {
            push_unique(&mut entry.writers, &spec.name);
        }
    }
    for ta in &spec.table_access {
        let entry = tables.entry(ta.name.clone()).or_insert_with(|| TableInspectEntry {
            name: ta.name.clone(),
            core_table: is_reserved_core_table(&ta.name),
            owner: None,
            primary_key: None,
            versioned: false,
            columns: Vec::new(),
            readers: Vec::new(),
            writers: Vec::new(),
        });
        if enabled && tables_cap {
            if !has_cfg || spec.check_table_access(&ta.name, false).is_ok() {
                push_unique(&mut entry.readers, &spec.name);
            }
            if matches!(ta.access, TableAccess::Owner | TableAccess::ReadWrite)
                && (!has_cfg || spec.check_table_access(&ta.name, true).is_ok())
            {
                push_unique(&mut entry.writers, &spec.name);
            }
        }
    }
}

fn collect_plugin_methods(
    spec: &PluginSpec,
    input: &PluginInspectInput,
    has_cfg: bool,
    methods: &mut BTreeMap<String, MethodInspectEntry>,
) {
    if !input.enabled {
        return;
    }
    if let Some(live_ms) = &input.live_methods {
        for ms in live_ms {
            let entry = methods
                .entry(ms.method.clone())
                .or_insert_with(|| method_inspect_from_spec(ms, "extension"));
            push_unique(&mut entry.providers, &spec.name);
            entry.live_verified = true;
        }
    } else {
        for mname in static_plugin_methods(spec, &input.models) {
            if let Some(entry) = methods.get_mut(mname) {
                push_unique(&mut entry.providers, &spec.name);
            }
        }
    }
    if !spec.emit_allow.is_empty() && cap_ok(spec, has_cfg, Capability::EventsEmit) {
        if let Some(entry) = methods.get_mut(METHOD_EVENT_EMIT) {
            push_unique(&mut entry.providers, &format!("host<-{}", spec.name));
        }
    }
}

fn count_plugin_skills(spec: &PluginSpec) -> usize {
    let mut skill_set = BTreeSet::new();
    for s in &spec.skills {
        if let Some(ref p) = s.path {
            skill_set.insert(p.clone());
        } else {
            skill_set.insert(format!("inline:{}", s.name));
        }
    }
    for p in &spec.skill_paths {
        skill_set.insert(p.display().to_string());
    }
    skill_set.len()
}

pub fn build_runtime_inspection(
    plugin_inputs: &[PluginInspectInput],
    builtin_tools: Vec<ToolInspectEntry>,
    extra_methods: &[(MethodSpec, &str, &str)],
    config: super::types::ConfigInspection,
    has_cfg: bool,
    live: bool,
) -> RuntimeInspection {
    let active_specs: Vec<PluginSpec> = plugin_inputs
        .iter()
        .filter(|p| p.enabled && p.parse_error.is_none())
        .map(|p| p.spec.clone())
        .collect();
    let contract_warnings = match check_plugin_contracts_with_producers(&active_specs, &[]) {
        Ok(report) => report.warnings,
        Err(err) => vec![err],
    };

    let mut plugins = Vec::with_capacity(plugin_inputs.len());
    let mut hooks = Vec::new();
    let mut tools = builtin_tools;
    let mut tables: BTreeMap<String, TableInspectEntry> = BTreeMap::new();
    let mut methods = collect_initial_methods(extra_methods);

    for input in plugin_inputs {
        plugins.push(collect_plugin_surfaces(
            input,
            has_cfg,
            &contract_warnings,
            &mut tools,
            &mut hooks,
            &mut tables,
            &mut methods,
        ));
    }

    plugins.sort_by(|a, b| a.name.cmp(&b.name));
    hooks.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| mode_rank(a.mode).cmp(&mode_rank(b.mode)))
            .then_with(|| a.plugin.cmp(&b.plugin))
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    for (idx, h) in hooks.iter_mut().enumerate() {
        h.order = idx + 1;
    }
    tools.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.source.cmp(&b.source)));
    let raw_ui: BTreeMap<String, Option<String>> =
        tools.iter().map(|t| (t.name.clone(), t.ui_renderer.clone())).collect();
    for t in &mut tools {
        let declared = raw_ui.get(&t.name).and_then(|v| v.as_deref());
        t.ui_renderer = resolve_tool_ui_renderer(&t.name, declared, |target| {
            raw_ui.get(target).and_then(|v| v.as_deref())
        });
    }

    let methods_vec: Vec<MethodInspectEntry> = methods.into_values().collect();
    let tables_vec: Vec<TableInspectEntry> = tables.into_values().collect();
    let plugins_running = plugins
        .iter()
        .filter(|p| {
            p.runtime
                .as_ref()
                .is_some_and(|r| r.state == PluginRunState::Running)
                || p.live_probed
        })
        .count();

    let summary = InspectSummary {
        plugins_total: plugins.len(),
        plugins_active: plugins.iter().filter(|p| p.enabled && p.error.is_none()).count(),
        plugins_running,
        hooks_total: hooks.len(),
        hooks_active: hooks.iter().filter(|h| h.permitted).count(),
        tools_total: tools.len(),
        tools_active: tools.iter().filter(|t| t.permitted).count(),
        methods_total: methods_vec.len(),
        tables_total: tables_vec.len(),
        config_keys: config.entries.len(),
        config_overrides: config.override_count,
        warnings_count: contract_warnings.len()
            + plugins.iter().filter(|p| p.error.is_some()).count(),
    };

    RuntimeInspection {
        imp_version: build_version().into(),
        rpc_version: CORE_PLUGIN_RPC_VERSION,
        live,
        summary,
        plugins,
        hooks,
        tools,
        methods: methods_vec,
        tables: tables_vec,
        config,
        contract_warnings,
        store: None,
    }
}

fn push_unique(vec: &mut Vec<String>, item: &str) {
    if !vec.iter().any(|x| x == item) {
        vec.push(item.to_string());
    }
}

/// Filters [`HookInspectEntry`] records matching a concrete event topic in kernel dispatch order.
pub fn match_hooks_for_event<'a>(
    hooks: &'a [HookInspectEntry],
    event_kind: &str,
) -> Vec<&'a HookInspectEntry> {
    let topic = event_kind.trim();
    if topic.is_empty() {
        return hooks.iter().collect();
    }
    hooks.iter().filter(|h| matches_event_pattern(&h.pattern, topic)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_backend_method_catalog_matches_impromptu_store_rpc() {
        assert_eq!(METHOD_STORE_OPEN, impromptu_store::rpc::METHOD_STORE_OPEN);
        assert_eq!(METHOD_STORE_CLOSE, impromptu_store::rpc::METHOD_STORE_CLOSE);
        assert_eq!(METHOD_STORE_ENSURE_TABLE, impromptu_store::rpc::METHOD_STORE_ENSURE_TABLE);
        assert_eq!(METHOD_STORE_READ, impromptu_store::rpc::METHOD_STORE_READ);
        assert_eq!(METHOD_STORE_TRY_READ_TABLE, impromptu_store::rpc::METHOD_STORE_TRY_READ_TABLE);
        assert_eq!(METHOD_STORE_COMMIT, impromptu_store::rpc::METHOD_STORE_COMMIT);
        assert_eq!(METHOD_STORE_WATCH, impromptu_store::rpc::METHOD_STORE_WATCH);
        assert_eq!(store_backend_methods(), impromptu_store::rpc::store_backend_methods());
    }
}

