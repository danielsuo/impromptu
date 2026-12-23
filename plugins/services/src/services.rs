//! Unified headless startup services initialization (`AgentServices::init`) and structured
//! non-fatal [`StartupDiagnostic`] collection shared across `imp`, downstream binaries, and `ui/`.

use impromptu_turn::ContextTurnExt;
use crate::plugin_bridge::{prune_retired_builtin_plugins, seed_plugins_into_store};
use impromptu_store::{
    is_memory_target, is_remote_store_target, parse_store_override,
    resolve_shared_store_socket_path, resolve_store_db_path, RpcStoreOpener, Store, StoreConfig,
    StoreOpener, StoreTarget, DEFAULT_STORE_ALIAS, STORE_SOCKET_ENV,
};
use impromptu_core::config::{
    opt_trimmed,
    resolve_config_path,
    resolve_path,
    resolve_role_and_swarm_models,
    try_load_config,
};
use crate::contracts::{
    discover_config_and_root_plugins_with_contracts,
    discover_config_root_and_builtin_plugins_with_contracts,
};
use impromptu_core::plugin::{PluginDiscoveryIssue, PluginSpec};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_core::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Error,
}

impl DiagnosticSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupDiagnostic {
    pub code: String,
    pub source: String,
    pub severity: DiagnosticSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

pub type StoreTableInit = fn(&Store) -> Result<(), String>;

#[derive(Debug, Clone)]
pub struct AgentServicesInitOpts {
    pub cfg_path: Option<PathBuf>,
    pub store_override: Option<PathBuf>,
    pub store_overrides: Vec<String>,
    pub bashrc_path: Option<PathBuf>,
    pub open_store: bool,
    pub open_default_store: bool,
    pub ensure_daemon: bool,
    pub ensure_daemon_required: bool,
    pub table_initializers: Vec<StoreTableInit>,
    pub strict_plugins: bool,
    pub require_config_exists: bool,
    pub role: Option<String>,
    pub principal: Option<String>,
    pub plugin_roots: Vec<PathBuf>,
    pub builtin_plugin_roots: Vec<PathBuf>,
    pub store_socket: Option<PathBuf>,
}

impl Default for AgentServicesInitOpts {
    fn default() -> Self {
        Self {
            cfg_path: None,
            store_override: None,
            store_overrides: Vec::new(),
            bashrc_path: None,
            open_store: true,
            open_default_store: true,
            ensure_daemon: false,
            ensure_daemon_required: false,
            table_initializers: Vec::new(),
            strict_plugins: false,
            require_config_exists: false,
            role: None,
            principal: None,
            plugin_roots: Vec::new(),
            builtin_plugin_roots: Vec::new(),
            store_socket: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentConfigState {
    pub cfg_path: Option<PathBuf>,
    pub root: Value,
    pub store_config: StoreConfig,
    pub role: Option<String>,
    pub principal: Option<String>,
    pub resolved_model_hint: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentModelsState {
    pub models: Vec<Value>,
    pub default_model: Option<String>,
}

#[derive(Clone, Default)]
pub struct AgentToolsState {
    pub store_tools_ready: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AgentOopPluginsState {
    pub discovered: Vec<(PluginSpec, bool, String)>,
    pub active_specs: Vec<PluginSpec>,
    pub plugin_roots: Vec<PathBuf>,
}

pub struct AgentServices {
    pub store: Option<Store>,
    pub store_path: Option<PathBuf>,
    pub store_target: Option<String>,
    pub store_socket: Option<PathBuf>,
    pub store_opener: Option<Arc<RpcStoreOpener>>,
    pub stores: Vec<(String, PathBuf, Store)>,
    pub config: AgentConfigState,
    pub models: AgentModelsState,
    pub tools: AgentToolsState,
    pub oop_plugins: AgentOopPluginsState,
    pub diagnostics: Vec<StartupDiagnostic>,
}

fn push_unique_diag(
    out: &mut Vec<StartupDiagnostic>,
    seen: &mut HashSet<(String, String, String)>,
    d: StartupDiagnostic,
) {
    if seen.insert((d.code.clone(), d.source.clone(), d.message.clone())) {
        out.push(d);
    }
}

fn issue_to_diagnostic(issue: PluginDiscoveryIssue) -> StartupDiagnostic {
    StartupDiagnostic {
        code: issue.code,
        source: "oop_plugins".into(),
        severity: DiagnosticSeverity::Warning,
        message: issue.message,
        detail: issue.path.map(|p| p.display().to_string()),
    }
}

fn collect_skill_path_diagnostics(root: &Value, diagnostics: &mut Vec<StartupDiagnostic>) {
    let Some(arr) = root.get("skills").and_then(|s| s.get("paths")).and_then(Value::as_array)
    else {
        return;
    };
    for raw in arr.iter().filter_map(Value::as_str) {
        let Some(p) = resolve_path(raw) else {
            diagnostics.push(StartupDiagnostic {
                code: "skill_path_invalid".into(),
                source: "skills".into(),
                severity: DiagnosticSeverity::Warning,
                message: format!("Invalid configured skill path '{raw}'"),
                detail: None,
            });
            continue;
        };
        if !p.exists() {
            diagnostics.push(StartupDiagnostic {
                code: "skill_path_missing".into(),
                source: "skills".into(),
                severity: DiagnosticSeverity::Warning,
                message: format!("Configured skill path '{}' does not exist", p.display()),
                detail: Some(raw.to_string()),
            });
        }
    }
}

fn collect_model_config_diagnostics(
    cfg_path: Option<&Path>,
    diagnostics: &mut Vec<StartupDiagnostic>,
) {
    if let Err(err) = validate_models_config_from_path(cfg_path) {
        diagnostics.push(StartupDiagnostic {
            code: "models_config_invalid".into(),
            source: "models".into(),
            severity: DiagnosticSeverity::Warning,
            message: format!("Invalid [models] configuration: {err}"),
            detail: cfg_path.map(|p| p.display().to_string()),
        });
    }
}

fn resolve_store_targets(
    store_cfg: &StoreConfig,
    store_override: Option<&Path>,
    store_overrides: &[String],
    open_default_store: bool,
) -> Result<Vec<(String, PathBuf, bool)>, String> {
    let mut cfg = store_cfg.clone();
    if let Some(p) = store_override {
        let raw = p.to_string_lossy();
        if raw.trim().is_empty() {
            return Err("--store must not be empty".into());
        }
        cfg.path = Some(raw.into_owned());
    }
    for spec in store_overrides {
        let ov = parse_store_override(spec)?;
        if let Some(pos) = cfg.attachments.iter().position(|a| a.alias == ov.alias) {
            let mut merged = cfg.attachments[pos].clone();
            merged.path = ov.path;
            if ov.principal.is_some() {
                merged.principal = ov.principal;
            }
            cfg.attachments[pos] = merged;
        } else {
            cfg.attachments.push(ov);
        }
    }
    let atts = cfg.effective_attachments()?;
    if atts.is_empty() {
        if open_default_store {
            return Ok(vec![(DEFAULT_STORE_ALIAS.to_string(), resolve_store_db_path(None), true)]);
        }
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(atts.len());
    for att in atts {
        let Some(raw) = att.path.as_deref() else { continue };
        let path = if is_remote_store_target(raw) || is_memory_target(raw) {
            PathBuf::from(raw.trim())
        } else {
            resolve_path(raw).unwrap_or_else(|| PathBuf::from(raw))
        };
        out.push((att.alias, path, att.primary));
    }
    Ok(out)
}

impl AgentServices {
    /// Ensures a shared `impromptu-store` daemon is listening for the first local SQLite target
    /// among `paths` (ignoring `:memory:` and remote targets). When `required` is true, errors
    /// (including absence of a SQLite path) are propagated; otherwise daemon startup is best-effort.
    pub fn ensure_daemon_for_local_paths<'a>(
        paths: impl IntoIterator<Item = &'a Path>,
        cfg_path: Option<&Path>,
        required: bool,
    ) -> Result<Option<PathBuf>, String> {
        Self::ensure_daemon_for_local_paths_with_roots(paths, cfg_path, &[], required)
    }

    pub fn ensure_daemon_for_local_paths_with_roots<'a>(
        paths: impl IntoIterator<Item = &'a Path>,
        cfg_path: Option<&Path>,
        store_plugin_roots: &[PathBuf],
        required: bool,
    ) -> Result<Option<PathBuf>, String> {
        let sqlite_path = paths.into_iter().find_map(|p| {
            let raw = p.to_string_lossy();
            let trimmed = raw.trim();
            if trimmed.is_empty() || is_remote_store_target(trimmed) || is_memory_target(trimmed) {
                None
            } else {
                Some(resolve_path(trimmed).unwrap_or_else(|| p.to_path_buf()))
            }
        });
        let Some(db_path) = sqlite_path else {
            if required {
                return Err(
                    "--store-listen requires a SQLite store path (pass --store <PATH> or configure [store].path / [[stores]])"
                        .to_string(),
                );
            }
            return Ok(None);
        };
        let sock = resolve_shared_store_socket_path(&db_path);
        match impromptu_store::ensure_store_daemon_with_roots(None, cfg_path, &sock, store_plugin_roots) {
            Ok(_) => Ok(Some(sock)),
            Err(e) if required => Err(e),
            Err(_) => Ok(None),
        }
    }

    pub fn ensure_store_tables(_store: &Store) -> Result<(), String> {
        Ok(())
    }

    pub fn cleanup_legacy_nodes(store: &Store) -> Result<(), String> {
        if let Err(e) = store.delete_legacy_nodes("model", "model:") {
            if !e.starts_with("permission denied:")
                || std::env::var_os(impromptu_store::STORE_AUTH_TOKEN_ENV).is_none()
            {
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn collect_config_and_plugin_diagnostics(
        cfg_path: Option<&Path>,
        plugin_issues: Vec<impromptu_core::plugin::PluginDiscoveryIssue>,
    ) -> Vec<StartupDiagnostic> {
        let mut diagnostics = Vec::new();
        let resolved_cfg = resolve_config_path(cfg_path);
        if let Some(cp) = resolved_cfg.as_deref().filter(|p| p.exists()) {
            match try_load_config::<Value>(cp) {
                Ok(root) => collect_skill_path_diagnostics(&root, &mut diagnostics),
                Err(e) => diagnostics.push(StartupDiagnostic {
                    code: "config_invalid".into(),
                    source: "config".into(),
                    severity: DiagnosticSeverity::Warning,
                    message: format!("Failed to read config '{}': {e}", cp.display()),
                    detail: None,
                }),
            }
        }
        collect_model_config_diagnostics(resolved_cfg.as_deref(), &mut diagnostics);
        for issue in plugin_issues {
            diagnostics.push(issue_to_diagnostic(issue));
        }
        diagnostics
    }

    pub fn collect_catalog_diagnostics(
        store: Option<&Store>,
        _store_path: Option<&Path>,
        cfg_path: Option<&Path>,
        plugin_roots: &[PathBuf],
    ) -> (Vec<(PluginSpec, bool, String)>, Vec<StartupDiagnostic>) {
        let mut diagnostics = Vec::new();
        let resolved_cfg = resolve_config_path(cfg_path);
        if let Some(cp) = resolved_cfg.as_deref().filter(|p| p.exists()) {
            match try_load_config::<Value>(cp) {
                Ok(root) => collect_skill_path_diagnostics(&root, &mut diagnostics),
                Err(e) => diagnostics.push(StartupDiagnostic {
                    code: "config_invalid".into(),
                    source: "config".into(),
                    severity: DiagnosticSeverity::Warning,
                    message: format!("Failed to read config '{}': {e}", cp.display()),
                    detail: None,
                }),
            }
        }
        collect_model_config_diagnostics(resolved_cfg.as_deref(), &mut diagnostics);
        let report = discover_config_and_root_plugins_with_contracts(resolved_cfg.as_deref(), plugin_roots);
        for issue in report.issues {
            diagnostics.push(issue_to_diagnostic(issue));
        }
        if let Some(st) = store {
            if let Err(e) =
                seed_plugins_into_store(st, &impromptu_store::human_caller(), &report.plugins)
            {
                if !e.starts_with("permission denied:")
                    || std::env::var_os(impromptu_store::STORE_AUTH_TOKEN_ENV).is_none()
                {
                    diagnostics.push(StartupDiagnostic {
                        code: "plugins_seed_failed".into(),
                        source: "oop_plugins".into(),
                        severity: DiagnosticSeverity::Warning,
                        message: e,
                        detail: None,
                    });
                }
            }
        }
        (report.plugins, diagnostics)
    }

    pub fn merge_diagnostics(
        base: &[StartupDiagnostic],
        extra: Vec<StartupDiagnostic>,
    ) -> Vec<StartupDiagnostic> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for d in base.iter().cloned().chain(extra) {
            push_unique_diag(&mut out, &mut seen, d);
        }
        out
    }

    pub fn format_diagnostic_line(d: &StartupDiagnostic) -> String {
        match d.detail.as_deref() {
            Some(det) if !det.is_empty() => {
                format!("[{}] {}: {} ({det})", d.severity.as_str(), d.source, d.message)
            }
            _ => format!("[{}] {}: {}", d.severity.as_str(), d.source, d.message),
        }
    }

    pub fn apply_diagnostics(&self, bin: &str, ctx: &mut Context) {
        for d in self.diagnostics.iter().filter(|d| d.severity != DiagnosticSeverity::Info) {
            eprintln!("[{bin}:diag] {}", Self::format_diagnostic_line(d));
        }
        if !self.diagnostics.is_empty() {
            if let Ok(dv) = serde_json::to_value(&self.diagnostics) {
                ctx.plugin_state_insert("agent.diagnostics", dv);
            }
        }
    }

    pub fn init(opts: AgentServicesInitOpts) -> Result<Self, String> {
        let cfg_p = resolve_config_path(opts.cfg_path.as_deref());
        let load_cfg = cfg_p.as_deref().filter(|p| opts.require_config_exists || p.exists());
        let root: Value = match load_cfg {
            Some(p) => try_load_config(p)?,
            None => Value::Object(Map::new()),
        };
        let store_config = StoreConfig::load_from_path(load_cfg)?;
        let role = opt_trimmed(opts.role.as_deref())
            .or_else(|| opt_trimmed(store_config.role.as_deref()));
        let principal = opt_trimmed(opts.principal.as_deref())
            .or_else(|| opt_trimmed(store_config.principal.as_deref()));
        let resolved_model_hint = match load_cfg {
            Some(p) => {
                let (role_m, swarm_m) =
                    resolve_role_and_swarm_models(&root, p, role.as_deref())?;
                let agent_m =
                    crate::policy::resolve_agent_model_from_root(&root, p, role.as_deref())?;
                agent_m
                    .or(role_m)
                    .or(swarm_m)
                    .or_else(|| opt_trimmed(root["models"]["default"].as_str()))
            }
            None => None,
        };

        let mut diagnostics = Vec::new();
        let effective_override =
            opts.store_override.as_deref().filter(|p| !p.as_os_str().is_empty());
        let targets = resolve_store_targets(
            &store_config,
            effective_override,
            &opts.store_overrides,
            opts.open_default_store,
        )?;
        let env_socket = std::env::var(STORE_SOCKET_ENV)
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .map(PathBuf::from);
        let store_roots: Vec<PathBuf> = opts
            .builtin_plugin_roots
            .iter()
            .filter(|r| {
                let mf = if r.is_dir() {
                    r.join("plugin.toml")
                } else {
                    (*r).clone()
                };
                std::fs::read_to_string(&mf)
                    .ok()
                    .is_some_and(|txt| impromptu_core::config::manifest_declares_store_scope(&txt))
            })
            .cloned()
            .collect();
        let mut store_socket = opts.store_socket.clone().or(env_socket);
        if opts.ensure_daemon && store_socket.is_none() {
            store_socket = Self::ensure_daemon_for_local_paths_with_roots(
                targets
                    .iter()
                    .filter(|t| t.2)
                    .chain(targets.iter().filter(|t| !t.2))
                    .map(|(_, p, _)| p.as_path()),
                load_cfg,
                &store_roots,
                opts.ensure_daemon_required,
            )?;
        }
        let store_opener = Arc::new(
            RpcStoreOpener::from_config_path(load_cfg)?
                .with_store_plugin_roots(store_roots)
                .with_optional_store_socket(store_socket.as_deref()),
        );
        let mut stores = Vec::new();
        let mut primary_store: Option<Store> = None;
        let mut primary_path: Option<PathBuf> = None;
        let mut primary_target: Option<String> = None;
        if opts.open_store {
            let store_rbac = match crate::rbac::Rbac::from_config_path(load_cfg) {
                Ok(r) => r,
                Err(e) => {
                    if opts.strict_plugins {
                        return Err(e);
                    }
                    diagnostics.push(StartupDiagnostic {
                        code: "rbac_config_invalid".into(),
                        severity: DiagnosticSeverity::Warning,
                        source: "plugins.rbac".into(),
                        message: e,
                        detail: None,
                    });
                    crate::rbac::Rbac::default()
                }
            };
            let disable_protected_writes = match load_cfg.filter(|p| p.is_file()) {
                Some(p) => {
                    let resolve_pw = || -> Result<bool, String> {
                        let entry = impromptu_core::plugin::resolve_named_plugin_group(
                            root.as_object(),
                            "store",
                            "protected_writes",
                            true,
                            None,
                            None,
                        )?;
                        if let Some(obj) = entry.config.as_object().filter(|m| !m.is_empty()) {
                            let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
                            return Err(format!(
                                "invalid [plugins.protected_writes] config in {}: unexpected keys {:?}",
                                p.display(),
                                keys
                            ));
                        }
                        Ok(!entry.enabled)
                    };
                    match resolve_pw() {
                        Ok(dis) => dis,
                        Err(msg) => {
                            if opts.strict_plugins {
                                return Err(msg);
                            }
                            diagnostics.push(StartupDiagnostic {
                                code: "protected_writes_config_invalid".into(),
                                severity: DiagnosticSeverity::Warning,
                                source: "plugins.protected_writes".into(),
                                message: msg,
                                detail: None,
                            });
                            false
                        }
                    }
                }
                None => false,
            };
            for (alias, path, is_pri) in targets {
                let raw_t = path.to_string_lossy().into_owned();
                let st_target = StoreTarget::parse(&raw_t)?;
                let mut st = store_opener.open(&st_target)?;
                if disable_protected_writes {
                    st = st.without_protected_writes();
                }
                if st.hooks().is_some() {
                    st.mutate_hook_context(|ctx| {
                        impromptu_core::Plugin::register(&store_rbac, ctx)
                    })?;
                }
                Self::ensure_store_tables(&st)?;
                Self::cleanup_legacy_nodes(&st)?;
                for init in &opts.table_initializers {
                    init(&st)?;
                }
                if is_pri || primary_store.is_none() {
                    primary_store = Some(st.clone());
                    primary_path = Some(path.clone());
                    primary_target = Some(raw_t);
                }
                stores.push((alias, path, st));
            }
        } else if let Some((_, p, _)) = targets.iter().find(|t| t.2).or_else(|| targets.first()) {
            primary_path = Some(p.clone());
            primary_target = Some(p.to_string_lossy().into_owned());
        }

        collect_skill_path_diagnostics(&root, &mut diagnostics);
        collect_model_config_diagnostics(cfg_p.as_deref(), &mut diagnostics);

        if let Some(ref rc) = opts.bashrc_path {
            if !rc.is_file() {
                diagnostics.push(StartupDiagnostic {
                    code: "bashrc_missing".into(),
                    source: "shell".into(),
                    severity: DiagnosticSeverity::Warning,
                    message: format!("Configured bashrc '{}' does not exist", rc.display()),
                    detail: None,
                });
            }
        }

        let report = discover_config_root_and_builtin_plugins_with_contracts(
            cfg_p.as_deref(),
            &opts.plugin_roots,
            &opts.builtin_plugin_roots,
        );
        if opts.strict_plugins {
            if let Some(first) = report.issues.first() {
                return Err(first.message.clone());
            }
        }
        for issue in report.issues {
            diagnostics.push(issue_to_diagnostic(issue));
        }
        if let Some(st) = primary_store.as_ref() {
            let caller = impromptu_store::human_caller();
            let seed_res = seed_plugins_into_store(st, &caller, &report.plugins).and_then(|()| {
                prune_retired_builtin_plugins(
                    st,
                    &caller,
                    &report.plugins,
                    &opts.builtin_plugin_roots,
                )
                .map(|_| ())
            });
            if let Err(e) = seed_res {
                // Spawned child agents with a scoped `agent:<id>` auth token cannot mutate the
                // human-only `plugins` table (already seeded by the trusted host); keep all other
                // Store errors fatal.
                if !e.starts_with("permission denied:")
                    || std::env::var_os(impromptu_store::STORE_AUTH_TOKEN_ENV).is_none()
                {
                    return Err(e);
                }
            }
        }

        let models = AgentModelsState { models: Vec::new(), default_model: resolved_model_hint.clone() };

        let active_specs: Vec<PluginSpec> = report
            .plugins
            .iter()
            .filter(|(spec, enabled, _)| *enabled && spec.is_agent_oop_eligible())
            .map(|(spec, _, _)| spec.clone())
            .collect();
        let discovered_roots = ExecPlugins::from_specs(active_specs.clone()).plugin_roots();

        let tools = AgentToolsState { store_tools_ready: !stores.is_empty() };

        Ok(Self {
            store: primary_store,
            store_path: primary_path,
            store_target: primary_target,
            store_socket,
            store_opener: Some(store_opener),
            stores,
            config: AgentConfigState {
                cfg_path: cfg_p,
                root,
                store_config,
                role,
                principal,
                resolved_model_hint,
            },
            models,
            tools,
            oop_plugins: AgentOopPluginsState {
                discovered: report.plugins,
                active_specs,
                plugin_roots: discovered_roots,
            },
            diagnostics,
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ModelsSectionValidation {
    default: Option<String>,
    cmd: Option<Value>,
    timeout_secs: Option<u64>,
    stream: Option<bool>,
    fallbacks: Vec<String>,
    retry: Option<Value>,
    policy: Option<Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RootModelCfgValidation {
    models: ModelsSectionValidation,
}

pub fn validate_models_config_from_path(cfg: Option<&Path>) -> Result<(), String> {
    if let Some(p) = cfg.filter(|p| p.exists()) {
        let root_val: Value = try_load_config(p)?;
        let parsed: RootModelCfgValidation = serde_json::from_value(root_val)
            .map_err(|e| format!("invalid [models] in {}: {e}", p.display()))?;
        if let Some(r) = parsed.models.retry.as_ref() {
            if !r.is_object() {
                return Err(format!("invalid [models].retry in {}: expected table", p.display()));
            }
        }
    }
    Ok(())
}
