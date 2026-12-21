//! Side-effect-free runtime, config, tool, and policy collection for `imp inspect`.

use super::super::AgentCli;
use impromptu_core::Context;
use impromptu_core::config::{default_config_path, match_role_entry, opt_trimmed, state_dir, try_load_config};
use impromptu_core::plugin::{is_store_backend_plugin, Capability, PluginSpec, ToolDecl};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_core::rpc::MethodSpec;
use impromptu_services::plugin_bridge::table_decl_to_spec;
use impromptu_services::services::{AgentServices, AgentServicesInitOpts};
use impromptu_services::{
    build_config_provenance, build_runtime_inspection, check_tool_policy, collect_imp_env_layer,
    door_class_label, event_matches_pattern, load_manifest_models, tool_inspect_from_func,
    ConfigInspection, ConfigLayerInput, GetInput, PluginInspectInput, RuntimeInspection,
    ToolInspectEntry, ToolPolicy,
};
use impromptu_store::backend::Caller;
use impromptu_store::orm::TableSpec;
use impromptu_store::{
    store_methods, RpcStoreOpener, Store, StoreConfig, StoreOpener, StoreRouter, StoreTarget,
    STORE_SOCKET_ENV,
};
use impromptu_swarm::register_agent_tools;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Config keys that only take effect on process/plugin restart rather than hot reload.
pub const RESTART_REQUIRED_KEYS: &[&str] = &[
    "store.path",
    "store.target",
    "stores",
    "ui.port",
    "ui.host",
    "net.listen",
    "plugins.paths",
];

fn collect_env_layer() -> Value {
    collect_imp_env_layer(&[
        ("IMP_UI_BIN", "ui_bin"),
        ("IMP_DIE_WITH_PARENT", "die_with_parent"),
        ("IMP_CONFIG_PATH", "config_path"),
    ])
}

fn collect_cli_layer(cli: &AgentCli) -> Value {
    let o = &cli.opts;
    let mut root = Map::new();
    if let Some(ref m) = cli.model {
        root.insert("model".into(), json!(m));
    }
    if let Some(ct) = cli.context_tokens {
        root.insert("context_tokens".into(), json!(ct));
    }
    if let Some(ref r) = cli.role {
        root.insert("role".into(), json!(r));
    }
    if let Some(ref p) = o.principal {
        root.insert("principal".into(), json!(p));
    }
    if let Some(t) = o.timeout {
        root.insert("timeout".into(), json!(t));
    }
    if let Some(ref s) = o.skills {
        root.insert("skills".into(), json!(s.display().to_string()));
    }
    if let Some(ref b) = o.bashrc {
        root.insert("bashrc".into(), json!(b.display().to_string()));
    }
    if let Some(ref sp) = o.store {
        let mut st = Map::new();
        st.insert("path".into(), json!(sp.display().to_string()));
        root.insert("store".into(), Value::Object(st));
    }
    if !o.stores.is_empty() {
        root.insert("stores".into(), json!(o.stores));
    }
    if o.ui || o.ui_port.is_some() {
        let mut ui = Map::new();
        if o.ui {
            ui.insert("enabled".into(), json!(true));
        }
        if let Some(port) = o.ui_port {
            ui.insert("port".into(), json!(port));
        }
        root.insert("ui".into(), Value::Object(ui));
    }
    if o.store_listen {
        root.insert("store_listen".into(), json!(true));
    }
    if o.verbose {
        root.insert("verbose".into(), json!(true));
    }
    Value::Object(root)
}

fn role_config_layer(cli: &AgentCli, cfg_json: &Value, target: &Path) -> Option<ConfigLayerInput> {
    let roles_obj = cfg_json.get("roles").and_then(Value::as_object)?;
    let roles_map: BTreeMap<String, Value> =
        roles_obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let active_role = cli
        .role
        .as_deref()
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| cfg_json["store"]["role"].as_str().and_then(|s| opt_trimmed(Some(s))))
        .or_else(|| cli.opts.principal.as_deref().and_then(|s| opt_trimmed(Some(s))))?;
    let role_val = match_role_entry(&roles_map, Some(active_role.as_str())).cloned()?;
    role_val.is_object().then(|| ConfigLayerInput {
        id: format!("role:{active_role}"),
        kind: "role".into(),
        label: format!("[roles.{active_role}]"),
        path: Some(target.display().to_string()),
        loaded: true,
        values: role_val,
    })
}

pub(super) fn build_cli_config_inspection(
    cli: &AgentCli,
    cfg: Option<&Path>,
) -> Result<ConfigInspection, String> {
    let default_path = default_config_path();
    let target = cfg.map(Path::to_path_buf).unwrap_or(default_path);
    let exists = target.is_file();
    let cfg_json: Value = if exists {
        try_load_config(&target)?
    } else if cli.opts.config.is_some() {
        return Err(format!("config file not found: {}", target.display()));
    } else {
        json!({})
    };

    let defaults = json!({
        "timeout": crate::DEFAULT_COMMAND_TIMEOUT_SECS,
        "verbose": false,
        "state_dir": state_dir().display().to_string(),
        "ui": { "enabled": false },
        "tool_policy": {
            "allow": [],
            "deny": [],
            "exempt": [],
            "respect_skills": true,
            "confirm_one_way": false,
        },
    });

    let cfg_kind = if cli.opts.config.is_some() { "cli_config" } else { "config" };
    let cfg_label = if cli.opts.config.is_some() {
        format!("--config ({})", target.display())
    } else {
        format!("config.toml ({})", target.display())
    };
    let mut layers = vec![
        ConfigLayerInput {
            id: "defaults".into(),
            kind: "default".into(),
            label: "builtin runtime defaults".into(),
            path: None,
            loaded: true,
            values: defaults,
        },
        ConfigLayerInput {
            id: "config".into(),
            kind: cfg_kind.into(),
            label: cfg_label,
            path: Some(target.display().to_string()),
            loaded: exists,
            values: cfg_json.clone(),
        },
    ];

    if let Some(role_layer) = role_config_layer(cli, &cfg_json, &target) {
        layers.push(role_layer);
    }

    let env_vals = collect_env_layer();
    let env_loaded = env_vals.as_object().is_some_and(|m| !m.is_empty());
    layers.push(ConfigLayerInput {
        id: "env".into(),
        kind: "env".into(),
        label: "environment (IMP_*)".into(),
        path: None,
        loaded: env_loaded,
        values: env_vals,
    });

    let cli_vals = collect_cli_layer(cli);
    let cli_loaded = cli_vals.as_object().is_some_and(|m| !m.is_empty());
    layers.push(ConfigLayerInput {
        id: "cli".into(),
        kind: "cli".into(),
        label: "CLI flags".into(),
        path: None,
        loaded: cli_loaded,
        values: cli_vals,
    });

    Ok(build_config_provenance(
        Some(target.display().to_string()),
        exists,
        layers,
        RESTART_REQUIRED_KEYS,
    ))
}

fn collect_builtin_tools(has_store: bool, policy: &ToolPolicy) -> Vec<ToolInspectEntry> {
    let mut kernel_ctx = Context::default();
    GetInput::reject_headless().register(&mut kernel_ctx);
    let mut out: Vec<ToolInspectEntry> = kernel_ctx
        .funcs
        .iter()
        .filter_map(|f| tool_inspect_from_func(f, "core", "kernel"))
        .collect();

    if has_store {
        let mut store_ctx = Context::default();
        let store_tools = StoreRouter::new(Store::noop(), Caller::default());
        store_tools.clone().register(&mut store_ctx);
        register_agent_tools(&mut store_ctx, &store_tools);
        out.extend(
            store_ctx
                .funcs
                .iter()
                .filter_map(|f| tool_inspect_from_func(f, "store", "host")),
        );
    }

    for entry in &mut out {
        let (allowed, _) = check_tool_policy(policy, &entry.name, entry.door);
        if !allowed {
            entry.permitted = false;
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

async fn probe_plugin_live(spec: &PluginSpec) -> Result<(Vec<ToolDecl>, Vec<MethodSpec>), String> {
    let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let mut probe = spec.clone();
    if probe.groups.is_empty() && probe.default_enabled == Some(false) {
        probe.default_enabled = Some(true);
    }
    probe.host.cwd = Some(tmp.path().to_path_buf());
    probe.env.insert("IMP_STATE_DIR".into(), tmp.path().join("state").display().to_string());
    let mut oop = ExecPlugins::from_specs(vec![probe]).with_agent_id("imp-inspect");
    oop.prepare().await?;
    let res = match oop.plugin_proxy(&spec.name) {
        Some(proxy) => {
            let tools = if spec.allowed.0.contains(&Capability::Tools) || !spec.tools.is_empty() {
                proxy.list_tools().await.unwrap_or_else(|_| spec.tools.clone())
            } else {
                spec.tools.clone()
            };
            let methods = proxy.list_methods().await.unwrap_or_default();
            Ok((tools, methods))
        }
        None => Err(format!("plugin '{}' failed to start during --live probe", spec.name)),
    };
    oop.shutdown().await;
    res
}

pub(super) fn collect_declared_tables(services: &AgentServices) -> Vec<TableSpec> {
    let mut out = Vec::new();
    for (spec, enabled, _) in &services.oop_plugins.discovered {
        if !*enabled {
            continue;
        }
        for decl in &spec.tables {
            if let Ok(ts) = table_decl_to_spec(decl) {
                out.push(ts);
            }
        }
    }
    out
}

pub(super) fn open_existing_store(
    cli: &AgentCli,
    cfg: Option<&Path>,
    services: &AgentServices,
) -> Result<Option<(PathBuf, Store)>, String> {
    let Some(ref path) = services.store_path else {
        return Ok(None);
    };
    if !path.is_file() {
        return Ok(None);
    }
    let cfg_path = cfg.filter(|p| p.is_file());
    let store_cfg = StoreConfig::load_from_path(cfg_path)?;
    let sock = std::env::var(STORE_SOCKET_ENV)
        .ok()
        .and_then(|s| opt_trimmed(Some(&s)))
        .map(PathBuf::from);
    let _ = cli;
    let opener = RpcStoreOpener::from_core_config(store_cfg.to_core_config())
        .with_config_path(cfg_path)
        .with_optional_store_socket(sock.as_deref());
    let store = opener.open(&StoreTarget::Sqlite(path.clone()))?;
    Ok(Some((path.clone(), store)))
}

pub(super) fn load_inspect_tool_policy(
    cfg: Option<&Path>,
    role: Option<&str>,
) -> Result<ToolPolicy, String> {
    let cfg_existing = cfg.filter(|p| p.is_file());
    let role_policy = impromptu_services::load_role_tool_policy_from_path(cfg_existing, role)?;
    let mut policy = ToolPolicy::from_role_and_env(role, role_policy.as_ref(), false)
        .apply_config_path(cfg_existing)?;
    if policy.enabled {
        policy.require_one_way_confirmation = false;
    }
    Ok(policy)
}

pub(super) async fn dispatch_dry_run_tool_call_policies(
    services: &AgentServices,
    policy: &ToolPolicy,
    tool_name: &str,
    args: &Value,
    door: impromptu_turn::DoorClass,
) -> Vec<String> {
    let mut policy_specs = Vec::new();
    for (spec, enabled, _) in &services.oop_plugins.discovered {
        if !*enabled || !spec.is_agent_oop_eligible() || is_store_backend_plugin(&spec.name) {
            continue;
        }
        let handles_tool_call = spec.callbacks.iter().any(|cb| {
            matches!(cb.mode, impromptu_core::plugin::CallbackMode::Blocking)
                && spec.is_callback_enabled_by_groups(&cb.pattern)
                && event_matches_pattern(&cb.pattern, "tool.call")
        });
        if !handles_tool_call {
            continue;
        }
        let mut s = spec.clone();
        if impromptu_core::plugin::lookup_builtin_for_spec(&s).is_none() {
            if let Some(first) = s.cmd.first().cloned() {
                if !first.contains('/') {
                    if let Some(resolved) = impromptu_core::plugin::resolve_bare_plugin_exe(&first)
                    {
                        s.cmd[0] = resolved.display().to_string();
                    } else {
                        continue;
                    }
                } else if !Path::new(&first).is_file() {
                    continue;
                }
            } else {
                continue;
            }
        }
        policy_specs.push(s);
    }

    let mut ctx = impromptu_core::Context::new();
    if policy.enabled {
        let _ = ctx.install(policy);
    }

    let mut live_exec: Option<ExecPlugins> = None;
    if !policy_specs.is_empty() {
        let mut exec = ExecPlugins::from_specs(policy_specs);
        if exec.prepare().await.is_ok() {
            let _ = ctx.install(&exec);
            live_exec = Some(exec);
        } else {
            exec.shutdown().await;
        }
    }

    let ev = impromptu_core::Event::new(
        "tool.call",
        json!({
            "id": "dry_run",
            "name": tool_name,
            "args": args,
            "door": door_class_label(door),
        }),
    )
    .with_meta(json!({ "dry_run": true }));

    let mut matching: Vec<(i32, usize)> = ctx
        .funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.on.iter().any(|t| event_matches_pattern(t, "tool.call")))
        .map(|(i, f)| (f.priority, i))
        .collect();
    matching.sort_by_key(|(p, i)| (*p, *i));

    let scratch_state: impromptu_core::StateFn =
        std::sync::Arc::new(|_key: String| Box::pin(async { Ok(None) }));
    let mut errors = Vec::new();
    for (_, idx) in matching {
        let fname = ctx.funcs[idx].name.clone();
        let inp = impromptu_core::Input::new(fname, ev.clone(), 0);
        if let Err(err) = ctx.funcs[idx].invoke(inp, Some(scratch_state.clone())).await {
            if !errors.contains(&err) {
                errors.push(err);
            }
        }
    }

    ctx.cancel.cancel();
    drop(ctx);
    if let Some(mut exec) = live_exec {
        exec.shutdown().await;
    }
    errors
}

/// Assembles a complete [`RuntimeInspection`] for the given CLI flags without mutating disk/Store.
pub async fn collect_cli_inspection(
    cli: &AgentCli,
    cfg: Option<&Path>,
    builtin_plugin_roots: &[PathBuf],
    live: bool,
) -> Result<(RuntimeInspection, AgentServices), String> {
    let config = build_cli_config_inspection(cli, cfg)?;
    let cfg_existing = cfg.filter(|p| p.is_file());
    let services = AgentServices::init(AgentServicesInitOpts {
        cfg_path: cfg_existing.map(Path::to_path_buf),
        store_override: cli.opts.store.clone(),
        store_overrides: cli.opts.stores.clone(),
        bashrc_path: cli.opts.bashrc.clone(),
        open_store: false,
        open_default_store: false,
        strict_plugins: false,
        require_config_exists: false,
        role: cli.role.clone(),
        principal: cli.opts.principal.clone(),
        plugin_roots: Vec::new(),
        builtin_plugin_roots: builtin_plugin_roots.to_vec(),
        ..Default::default()
    })?;

    let mut inputs = Vec::with_capacity(services.oop_plugins.discovered.len());
    for (spec, enabled, origin) in &services.oop_plugins.discovered {
        let models = load_manifest_models(&spec.root_dir);
        let (live_tools, live_methods, parse_error) =
            if live && *enabled && !is_store_backend_plugin(&spec.name) {
                match probe_plugin_live(spec).await {
                    Ok((ts, ms)) => (Some(ts), Some(ms), None),
                    Err(e) => (None, None, Some(e)),
                }
            } else {
                (None, None, None)
            };
        inputs.push(PluginInspectInput {
            spec: spec.clone(),
            enabled: *enabled,
            source: origin.clone(),
            runtime: None,
            models,
            live_tools,
            live_methods,
            parse_error,
        });
    }

    let policy = load_inspect_tool_policy(cfg_existing, cli.role.as_deref())?;
    let has_store = services.store_path.is_some() || services.store_target.is_some();
    let builtins = collect_builtin_tools(has_store, &policy);
    let extra_methods: Vec<(MethodSpec, &str, &str)> =
        store_methods().into_iter().map(|m| (m, "store_backend", "store")).collect();

    let mut inspection = build_runtime_inspection(
        &inputs,
        builtins,
        &extra_methods,
        config,
        cfg_existing.is_some(),
        live,
    );
    if policy.enabled {
        for tool in &mut inspection.tools {
            if tool.permitted {
                let (allowed, _) = check_tool_policy(&policy, &tool.name, tool.door);
                if !allowed {
                    tool.permitted = false;
                }
            }
        }
    }
    inspection.summary.tools_active =
        inspection.tools.iter().filter(|t| t.enabled && t.permitted).count();
    for diag in &services.diagnostics {
        if !inspection.contract_warnings.contains(&diag.message) {
            inspection.contract_warnings.push(diag.message.clone());
        }
    }
    inspection.summary.warnings_count = inspection.contract_warnings.len()
        + inspection.plugins.iter().map(|p| p.warnings.len()).sum::<usize>();
    if let Some(ref sp) = services.store_path {
        inspection.store = Some(json!({
            "path": sp.display().to_string(),
            "exists": sp.is_file(),
            "target": services.store_target,
        }));
    }
    Ok((inspection, services))
}
