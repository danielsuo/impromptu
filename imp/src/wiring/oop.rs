//! OOP plugin bootstrap, config resolution, process spawn, and model router registration.

use super::store_swarm::OopWireState;
use crate::{AgentCli, EngineCommand, OutputFormat};
use impromptu_core::{Context, Input};
use crate::runtime::plugin_fs::{collect_disabled_group_names, plugin_spec_from_manifest_toml};
use crate::runtime::{default_state_dir, is_child_agent_process};
use impromptu_core::pkg::runtime::{opt_trimmed, trace_id as trusted_trace_id};
use impromptu_core::plugin::{apply_host_and_config, is_store_backend_plugin, resolve_bare_plugin_exe, Capability, EventParams, HostContext, ModelDecl, PluginPolicyConfig, PluginSpec, METHOD_EVENT_HANDLE};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_models::{exec_models, OopModelRouter, PluginModel};
use impromptu_turn::{ContextTurnExt, FuncToolExt};
use impromptu_services::plugin_bridge::StorePluginBridge;
use impromptu_services::services::AgentServices;
use impromptu_swarm::{depth_from_env, StoreWireResult};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

pub type ModelWiringHook = Box<
    dyn FnOnce(
            &mut Context,
            &[(String, ModelDecl, PluginModel)],
            &Value,
            Option<&str>,
            Option<&impromptu_store::Store>,
            bool,
        ) + Send,
>;

pub(crate) struct PluginHelloOpts<'a> {
    pub(crate) bin_name: &'a str,
    pub(crate) cfg_path: Option<&'a Path>,
    pub(crate) store_path: Option<&'a Path>,
    pub(crate) scope_bound: bool,
    pub(crate) store_socket: Option<&'a Path>,
    pub(crate) state_dir_path: &'a Path,
    pub(crate) session: &'a str,
    pub(crate) headless: bool,
    pub(crate) record_tape: bool,
    pub(crate) verbose: bool,
    pub(crate) output_format: OutputFormat,
    pub(crate) cmd_timeout: u64,
}

pub(crate) struct PluginBootstrapBundle {
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) host: HostContext,
    pub(crate) plugin_configs: BTreeMap<String, Value>,
}

/// Builds the frozen minimal process bootstrap environment (`IMP_CONFIG_PATH`, `IMP_STATE_DIR`,
/// `IMP_STORE_SOCKET`) plus typed [`HostContext`] and per-plugin config payloads delivered via
/// `HelloParams.{host, config}` (replacing the legacy `IMP_*` env-var switchboard).
pub(crate) fn build_plugin_bootstrap_and_hello(
    ctx: &Context,
    cli: &AgentCli,
    opts: PluginHelloOpts<'_>,
) -> PluginBootstrapBundle {
    let mut env = BTreeMap::new();
    if let Some(p) = opts.cfg_path {
        env.insert("IMP_CONFIG_PATH".into(), p.to_string_lossy().into_owned());
    }
    env.insert("IMP_STATE_DIR".into(), opts.state_dir_path.to_string_lossy().into_owned());
    if opts.scope_bound {
        // The shared Store socket serves the whole Store, so a scope-bound turn's plugins reach
        // it only through the host's scope-checked Store RPC.
        env.insert(crate::scope_binding::SCOPE_BOUND_TURN_ENV.into(), "1".into());
    } else if let Some(sock) = opts.store_socket {
        env.insert(impromptu_store::STORE_SOCKET_ENV.into(), sock.to_string_lossy().into_owned());
    }

    let cur_tr = ctx.trusted();
    let principal = cli
        .opts
        .principal
        .as_deref()
        .or_else(|| cur_tr.get("principal").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));
    let role = cli
        .role
        .as_deref()
        .or_else(|| cur_tr.get("role").and_then(Value::as_str))
        .and_then(|s| opt_trimmed(Some(s)));
    let model = ctx
        .trusted()
        .get("model")
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)));
    let trace_id = trusted_trace_id(&ctx.trusted()).map(str::to_string);
    let is_subagent = is_child_agent_process(&ctx.trusted());

    let host = HostContext {
        cwd: std::env::current_dir().ok(),
        state_dir: Some(opts.state_dir_path.to_path_buf()),
        config_path: opts.cfg_path.map(Path::to_path_buf),
        store_target: opts.store_path.map(|p| p.to_string_lossy().into_owned()),
        principal,
        role,
        model,
        trace_id,
        is_subagent,
        spawn_depth: depth_from_env() as usize,
    };

    let mut plugin_configs: BTreeMap<String, Value> = BTreeMap::new();

    let mut shell_cfg = serde_json::Map::new();
    shell_cfg.insert("timeout_secs".into(), serde_json::json!(opts.cmd_timeout));
    if let Some(rc) = &cli.opts.bashrc {
        shell_cfg.insert("bashrc".into(), serde_json::json!(rc.to_string_lossy()));
    }
    plugin_configs.insert("shell".into(), Value::Object(shell_cfg));

    let mut tape_cfg = serde_json::Map::new();
    tape_cfg.insert("session".into(), serde_json::json!(opts.session));
    if let Some(r) = &cli.resume {
        tape_cfg.insert("resume".into(), serde_json::json!(r));
    }
    if let Some(f) = &cli.opts.fork {
        tape_cfg.insert("fork".into(), serde_json::json!(f));
    }
    tape_cfg.insert("prune".into(), serde_json::json!(opts.record_tape));
    tape_cfg.insert("disabled".into(), serde_json::json!(!opts.record_tape));
    plugin_configs.insert("tape".into(), Value::Object(tape_cfg));

    let is_serve = matches!(cli.command, Some(EngineCommand::Serve { .. }));
    let console_on = !opts.headless;
    let jsonl_on = opts.output_format == OutputFormat::Jsonl && !is_serve;
    let mut tel_cfg = serde_json::Map::new();
    tel_cfg.insert(
        "default_path".into(),
        serde_json::json!(opts.state_dir_path.join("telemetry.jsonl").to_string_lossy()),
    );
    tel_cfg.insert("default_console".into(), serde_json::json!(console_on));
    tel_cfg.insert("default_prefix".into(), serde_json::json!(opts.bin_name));
    if opts.verbose {
        tel_cfg.insert("verbose".into(), serde_json::json!(true));
    }
    if jsonl_on {
        tel_cfg.insert("jsonl".into(), serde_json::json!(true));
    }
    plugin_configs.insert("telemetry".into(), Value::Object(tel_cfg));

    if let Some(sk) = &cli.opts.skills {
        plugin_configs.insert(
            "skills".into(),
            serde_json::json!({ "skills_cli": sk.to_string_lossy() }),
        );
    }

    PluginBootstrapBundle { env, host, plugin_configs }
}

pub(crate) fn apply_per_plugin_env(
    specs: &mut [PluginSpec],
    plugin_env: &BTreeMap<String, BTreeMap<String, String>>,
) {
    for spec in specs {
        if let Some(extra) = plugin_env.get(&spec.name) {
            for (k, v) in extra {
                spec.env.insert(k.clone(), v.clone());
            }
        }
    }
}

fn spec_needs_scoped_secrets(spec: &PluginSpec, is_subagent: bool) -> bool {
    spec.scoped_secrets.is_empty()
        && !spec.cmd.is_empty()
        && spec.has_any_enabled_group()
        && (!is_subagent || spec.allow_in_subagent)
        && spec.setup.as_ref().is_some_and(|setup| !setup.secrets.is_empty())
}

/// Resolves declared & granted `[setup.secrets]` from `secret_store` into each spawnable plugin's
/// zeroizing [`PluginSpec::scoped_secrets`] (matching `PluginHost` precedence: plugin secret >
/// granted global secret > process env fallback; zero `std::env::set_var`, zero cross-plugin
/// leakage, fail-closed with redacted error on corrupt vault/metadata).
fn apply_scoped_secrets_from_store(
    specs: &mut [PluginSpec],
    secret_store: &impromptu_services::secrets::SecretStore,
    is_subagent: bool,
) -> Result<(), String> {
    for spec in specs {
        if !spec_needs_scoped_secrets(spec, is_subagent) {
            continue;
        }
        let Some(ref setup) = spec.setup else {
            continue;
        };
        spec.scoped_secrets = secret_store
            .resolve_scoped_env_for_plugin(&spec.name, setup)
            .map_err(|err| {
                format!(
                    "plugin '{}' secret resolution failed: {}",
                    spec.name,
                    impromptu_core::redact::redact_secrets(&err)
                )
            })?;
    }
    Ok(())
}

fn apply_default_host_scoped_secrets(
    specs: &mut [PluginSpec],
    bootstrap_env: &BTreeMap<String, String>,
    is_subagent: bool,
) -> Result<(), String> {
    if !specs.iter().any(|s| spec_needs_scoped_secrets(s, is_subagent)) {
        return Ok(());
    }
    let state_dir = bootstrap_env
        .get("IMP_STATE_DIR")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_state_dir);
    let secret_store = impromptu_services::secrets::SecretStore::default_host_in(state_dir);
    apply_scoped_secrets_from_store(specs, &secret_store, is_subagent)
}

pub(crate) struct OopPluginWireOpts<'a> {
    pub(crate) bin: &'a str,
    pub(crate) plugin_env: &'a BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) extra_plugins: Vec<PluginSpec>,
    pub(crate) has_custom_model_wiring: bool,
}

fn disabled_oop_plugin_names(services: &AgentServices) -> BTreeSet<String> {
    let mut disabled = collect_disabled_group_names(
        services.config.root.as_object(),
        "agent",
    );
    for (spec, en, _) in &services.oop_plugins.discovered {
        if !*en {
            disabled.insert(spec.name.clone());
        } else {
            disabled.remove(&spec.name);
        }
    }
    disabled
}

fn is_effective_spec_disabled(
    spec: &PluginSpec,
    services: &AgentServices,
    disabled_names: &BTreeSet<String>,
) -> bool {
    if !spec.groups.is_empty() {
        let discovered_disabled = services
            .oop_plugins
            .discovered
            .iter()
            .any(|(s, en, _)| s.name == spec.name && !*en);
        return discovered_disabled
            || !impromptu_core::plugin::is_spec_enabled_in_config(
                spec,
                services.config.root.as_object(),
                None,
                None,
            );
    }
    disabled_names.contains(&spec.name)
}

fn is_gemini_model_selector(m: &str) -> bool {
    let low = m.trim().to_ascii_lowercase();
    low == "gemini" || low.starts_with("gemini/") || low.starts_with("gemini:")
}

fn is_grok_model_selector(m: &str) -> bool {
    let low = m.trim().to_ascii_lowercase();
    low == "grok" || low.starts_with("grok/") || low.starts_with("grok:")
}

/// Resolves the final active OOP [`PluginSpec`] list for a runtime turn, honoring operator
/// plugin/group enable rules across `active_specs`, the `models` fallback, and `extra_plugins`.
pub fn resolve_effective_oop_specs(
    services: &AgentServices,
    extra_plugins: Vec<PluginSpec>,
    has_custom_model_wiring: bool,
    has_resolved_model: bool,
) -> Vec<PluginSpec> {
    let disabled_names = disabled_oop_plugin_names(services);
    let mut specs: Vec<PluginSpec> = services
        .oop_plugins
        .active_specs
        .iter()
        .filter(|s| s.is_agent_oop_eligible() && !is_effective_spec_disabled(s, services, &disabled_names))
        .cloned()
        .collect();
    let extra_plugins: Vec<PluginSpec> = extra_plugins
        .into_iter()
        .filter(|s| !is_effective_spec_disabled(s, services, &disabled_names))
        .collect();
    let has_models_cfg = services
        .config
        .root
        .get("models")
        .and_then(Value::as_object)
        .is_some_and(|t| !t.is_empty());
    let has_gemini_cfg = services
        .config
        .root
        .get("gemini")
        .and_then(Value::as_object)
        .is_some_and(|t| !t.is_empty())
        || services
            .config
            .root
            .pointer("/plugins/gemini")
            .and_then(Value::as_object)
            .is_some_and(|t| !t.is_empty())
        || services
            .config
            .root
            .pointer("/models/gemini")
            .and_then(Value::as_object)
            .is_some_and(|t| !t.is_empty());
    let cfg_model = services
        .config
        .root
        .get("model")
        .or_else(|| services.config.root.pointer("/agent/model"))
        .and_then(Value::as_str);
    let cfg_model_is_gemini = cfg_model.is_some_and(is_gemini_model_selector);
    if !has_custom_model_wiring
        && !specs.iter().any(|s| s.name == "gemini")
        && !extra_plugins.iter().any(|s| s.name == "gemini")
        && (has_gemini_cfg || cfg_model_is_gemini)
    {
        if let Some(gspec) = resolve_gemini_plugin_spec() {
            if !is_effective_spec_disabled(&gspec, services, &disabled_names)
                && !disabled_names.contains(&gspec.name)
            {
                specs.push(gspec);
            }
        }
    }
    let has_grok_cfg = services
        .config
        .root
        .get("grok")
        .and_then(Value::as_object)
        .is_some_and(|t| !t.is_empty())
        || services
            .config
            .root
            .pointer("/plugins/grok")
            .and_then(Value::as_object)
            .is_some_and(|t| !t.is_empty());
    let cfg_model_is_grok = cfg_model.is_some_and(is_grok_model_selector);
    if !has_custom_model_wiring
        && !specs.iter().any(|s| s.name == "grok")
        && !extra_plugins.iter().any(|s| s.name == "grok")
        && (has_grok_cfg || cfg_model_is_grok)
    {
        if let Some(gspec) = resolve_grok_plugin_spec() {
            if !is_effective_spec_disabled(&gspec, services, &disabled_names)
                && !disabled_names.contains(&gspec.name)
            {
                specs.push(gspec);
            }
        }
    }
    let has_model_plugins = specs.iter().any(|s| s.allowed.0.contains(&Capability::Models))
        || extra_plugins.iter().any(|s| s.allowed.0.contains(&Capability::Models));
    if !has_custom_model_wiring
        && !specs.iter().any(|s| s.name == "models")
        && !extra_plugins.iter().any(|s| s.name == "models")
        && (has_models_cfg || has_resolved_model || has_model_plugins)
    {
        if let Some(mspec) = resolve_models_plugin_spec() {
            let sibling_explicitly_enabled = mspec.groups.iter().any(|g| {
                g.name != mspec.name
                    && impromptu_core::plugin::has_explicit_group_enable(
                        services.config.root.as_object(),
                        mspec.effective_scope(),
                        &g.name,
                        None,
                        None,
                    )
            });
            if !is_effective_spec_disabled(&mspec, services, &disabled_names)
                && (!disabled_names.contains(&mspec.name) || sibling_explicitly_enabled)
            {
                specs.push(mspec);
            }
        }
    }
    let builtin_names: std::collections::HashSet<String> = services
        .oop_plugins
        .discovered
        .iter()
        .filter(|(_, en, src)| *en && src == "builtin")
        .map(|(s, _, _)| s.name.clone())
        .collect();
    for spec in extra_plugins {
        if let Some(pos) = specs.iter().position(|s| s.name == spec.name) {
            if builtin_names.contains(&spec.name) {
                specs[pos] = spec;
            }
        } else {
            specs.push(spec);
        }
    }
    specs
}

pub(crate) async fn prepare_oop_plugins(
    ctx: &mut Context,
    services: &AgentServices,
    cmd: &EngineCommand,
    bootstrap: PluginBootstrapBundle,
    opts: OopPluginWireOpts<'_>,
) -> Result<OopWireState, String> {
    let OopPluginWireOpts { bin, plugin_env, extra_plugins, has_custom_model_wiring } = opts;
    let (has_resolved_model, resolved_is_gemini, resolved_is_grok) = {
        let trusted = ctx.trusted();
        let m = trusted.get("model").and_then(Value::as_str);
        (
            m.is_some_and(|s| !s.trim().is_empty()),
            m.is_some_and(is_gemini_model_selector),
            m.is_some_and(is_grok_model_selector),
        )
    };
    let mut specs = resolve_effective_oop_specs(
        services,
        extra_plugins.clone(),
        has_custom_model_wiring,
        has_resolved_model,
    );
    if !has_custom_model_wiring
        && resolved_is_gemini
        && !specs.iter().any(|s| s.name == "gemini")
        && !extra_plugins.iter().any(|s| s.name == "gemini")
    {
        let disabled_names = disabled_oop_plugin_names(services);
        if let Some(gspec) = resolve_gemini_plugin_spec() {
            if !is_effective_spec_disabled(&gspec, services, &disabled_names)
                && !disabled_names.contains(&gspec.name)
            {
                specs.push(gspec);
            }
        }
    }
    if !has_custom_model_wiring
        && resolved_is_grok
        && !specs.iter().any(|s| s.name == "grok")
        && !extra_plugins.iter().any(|s| s.name == "grok")
    {
        let disabled_names = disabled_oop_plugin_names(services);
        if let Some(gspec) = resolve_grok_plugin_spec() {
            if !is_effective_spec_disabled(&gspec, services, &disabled_names)
                && !disabled_names.contains(&gspec.name)
            {
                specs.push(gspec);
            }
        }
    }
    if matches!(cmd, EngineCommand::Serve { .. }) {
        specs.retain(|s| s.name != "net");
    }
    let mut ambient_specs = Vec::new();
    let ambient_policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    if let Ok(turn_spec) = plugin_spec_from_manifest_toml(
        "turn",
        include_str!("../../../packages/turn/plugin.toml"),
        std::path::PathBuf::new(),
        &ambient_policy,
    ) {
        ambient_specs.push(turn_spec);
    }
    if ctx.funcs.iter().any(|f| f.is_tool() && f.name == "node_get") {
        if let Ok(store_spec) = plugin_spec_from_manifest_toml(
            "store",
            include_str!("../../../state/store/plugin.toml"),
            std::path::PathBuf::new(),
            &ambient_policy,
        ) {
            ambient_specs.push(store_spec);
        }
        specs.retain(|s| {
            !(is_store_backend_plugin(&s.name)
                && s.callbacks.is_empty()
                && s.skills.is_empty()
                && s.widgets.is_empty()
                && s.layouts.is_empty()
                && !s.allowed.0.contains(&Capability::Models)
                && s.tables.is_empty())
        });
        for s in &mut specs {
            if is_store_backend_plugin(&s.name) {
                s.allowed.0.remove(&Capability::Tools);
                s.tools.clear();
            }
        }
    }
    apply_host_and_config(&mut specs, &bootstrap.host, &bootstrap.plugin_configs);
    apply_per_plugin_env(&mut specs, plugin_env);
    let is_subagent = is_child_agent_process(&ctx.trusted());
    apply_default_host_scoped_secrets(&mut specs, &bootstrap.env, is_subagent)?;
    let shared_reload = ctx
        .extensions
        .get::<impromptu_core::plugin::PluginReloadHandle>()
        .map(|h| (*h).clone())
        .unwrap_or_default();
    shared_reload.set_bootstrap_configs(bootstrap.plugin_configs.clone());
    let slot = Arc::new(StorePluginBridge::default());
    let mut oop = ExecPlugins::from_specs(specs)
        .with_ambient_specs(ambient_specs)
        .with_agent_id(bin)
        .with_extra_env(bootstrap.env)
        .with_subagent(is_subagent)
        .with_store_bridge(slot.clone())
        .with_reload_handle(shared_reload);
    oop.prepare().await?;
    let tables = oop.declared_tables_by_plugin();
    let widgets = oop.widget_descriptors();
    let layouts = oop.layout_descriptors();
    let models = exec_models(&oop);
    let has_bg = oop.has_background_sources();
    let reload = oop.reload_handle();
    let net_mounted = oop.plugin_proxy("net").is_some();
    oop.register(ctx);
    if net_mounted {
        crate::builtins::register_net_emit_tool(ctx);
    }
    ctx.extensions.insert(reload);
    Ok(OopWireState { has_bg, slot, tables, widgets, layouts, models })
}

fn resolve_bundled_plugin_spec(
    name: &str,
    exe_name: &str,
    manifest_toml: &str,
) -> Option<PluginSpec> {
    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    if impromptu_core::plugin::has_builtin_plugin(name) {
        return plugin_spec_from_manifest_toml(name, manifest_toml, std::path::PathBuf::new(), &policy)
            .ok();
    }
    let exe = resolve_bare_plugin_exe(exe_name)?;
    let parent = exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let mut spec = plugin_spec_from_manifest_toml(name, manifest_toml, parent, &policy).ok()?;
    spec.cmd = vec![exe.display().to_string()];
    Some(spec)
}

fn resolve_models_plugin_spec() -> Option<PluginSpec> {
    resolve_bundled_plugin_spec(
        "models",
        "impromptu-models",
        include_str!("../../../packages/models/plugin.toml"),
    )
}

fn resolve_gemini_plugin_spec() -> Option<PluginSpec> {
    resolve_bundled_plugin_spec(
        "gemini",
        "impromptu-gemini",
        include_str!("../../../packages/gemini/plugin.toml"),
    )
}

fn resolve_grok_plugin_spec() -> Option<PluginSpec> {
    resolve_bundled_plugin_spec(
        "grok",
        "impromptu-grok",
        include_str!("../../../packages/grok/plugin.toml"),
    )
}

fn spawn_model_catalog_discovery(
    ctx: &Context,
    oop_state: &OopWireState,
    peer: &impromptu_core::rpc::RpcPeer,
) {
    let mut disc_provs = BTreeSet::new();
    for (prov, decl, _) in &oop_state.models {
        let name = if decl.name.is_empty() { prov.as_str() } else { decl.name.as_str() };
        if name == "models" || !disc_provs.insert(name.to_string()) {
            continue;
        }
        let tool_name = format!("{name}_discover");
        let Some(f) = ctx.funcs.iter().find(|f| f.name == tool_name).cloned() else {
            continue;
        };
        let p_sync = peer.clone();
        let prov_sync = name.to_string();
        tokio::spawn(async move {
            let Ok(out) = f
                .invoke(
                    Input::new(
                        &f.name,
                        impromptu_core::Event::new("tool", json!({ "write_store": false })),
                        0,
                    ),
                    None,
                )
                .await
            else {
                return;
            };
            let Ok(parsed) = serde_json::from_str::<Value>(out.as_text().unwrap_or("")) else {
                return;
            };
            let Ok(ev_v) = serde_json::to_value(EventParams {
                kind: "models.refresh".into(),
                payload: json!({ "provider": prov_sync, "payload": parsed }),
                ..Default::default()
            }) else {
                return;
            };
            let _ = p_sync
                .call(METHOD_EVENT_HANDLE, ev_v, Some(std::time::Duration::from_secs(15)), None)
                .await;
        });
    }
}

pub(crate) async fn register_oop_models(
    ctx: &mut Context,
    oop_state: &OopWireState,
    services: &AgentServices,
    w: &StoreWireResult,
    headless: bool,
) {
    let models_tbl = services.config.root.get("models");
    let models_default = models_tbl
        .and_then(|v| v.get("default"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let has_models_cfg = models_tbl.and_then(Value::as_object).is_some_and(|t| !t.is_empty());
    let has_resolved_model = w.resolved_model.as_deref().is_some_and(|s| !s.trim().is_empty());
    let plugin_default = oop_state.models.iter().find_map(|(pname, decl, _)| {
        let dname = if decl.name.is_empty() { pname.as_str() } else { decl.name.as_str() };
        if dname == "models" {
            return None;
        }
        // Match `load_gemini_config_from_root` field-level precedence (`[plugins.<name>]` >
        // `[<name>]` > `[<bundle>.<name>]`) so a policy-only `[plugins.gemini]` table without
        // `default_model` falls through cleanly to `[gemini]` / `[models.gemini]`.
        let root = &services.config.root;
        let raw = [
            root.get("plugins").and_then(|p| p.get(dname)),
            root.get(dname),
            (dname != pname.as_str()).then(|| root.get(pname).and_then(|p| p.get(dname))).flatten(),
        ]
        .into_iter()
        .flatten()
        .find_map(|p| {
            p.get("default_model")
                .or_else(|| p.get("model"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })?;
        if raw.contains(':') || raw.contains('/') {
            Some(raw.to_string())
        } else if let Some(sc) = decl.schemes.iter().find(|s| *s != "*") {
            Some(format!("{sc}:{raw}"))
        } else {
            Some(raw.to_string())
        }
    });
    let default_model = w.resolved_model.clone().or(models_default).or(plugin_default);

    if oop_state.models.is_empty() && !has_models_cfg && !has_resolved_model {
        return;
    }

    let models_peer = oop_state
        .models
        .iter()
        .find(|(n, decl, _)| n == "models" && (decl.name.is_empty() || decl.name == "models"))
        .map(|(_, _, pm)| pm.handle().peer().clone());

    if let Some(ref peer) = models_peer {
        if !headless {
            spawn_model_catalog_discovery(ctx, oop_state, peer);
        }
    }

    if ctx.model().is_none()
        && !oop_state.models.is_empty()
        && (default_model.is_some()
            || has_models_cfg
            || has_resolved_model
            || models_peer.is_some())
    {
        let fallback_plugin = models_peer.as_ref().map(|_| "models".into());
        let active_slot = impromptu_turn::plugin::ActiveModelSlot::new(default_model.clone());
        ctx.extensions.insert(active_slot.clone());
        ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(OopModelRouter {
            default_model,
            active_model: Some(active_slot),
            entries: oop_state.models.clone(),
            fallback_plugin,
            delta_peer: models_peer,
            delta_event: Some("catalog.delta".into()),
            strip_meta_keys: vec!["_plugin_usage".into(), "catalog_delta".into()],
        }))));
    }
}
