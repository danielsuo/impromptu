//! Unified headless startup services initialization (`AgentServices::init`) and structured
//! non-fatal [`StartupDiagnostic`] collection shared across `imp`, downstream binaries, and `clients/web/`.

use impromptu_core::agent::model::insert_turn_plugin_state;
use impromptu_core::tool::ContextToolExt;
use crate::plugin_bridge::{prune_retired_builtin_plugins, seed_plugins_into_store};
use crate::rbac::StoreMember;
use impromptu_core::state::{
    caller_for_store_ctx, canonical_caller_principal, check_turn_store_access,
    compute_commit_request_hash, human_caller,
    is_memory_target, is_multi_user_backend, is_noop_target, is_remote_origin_target,
    is_remote_store_target, is_valid_store_uid, normalize_store_arg, parse_store_uri_scheme,
    parse_trusted_store_entry, parse_trusted_stores_map as parse_scoped_trusted_stores_map,
    redact_store_uri, redact_uri_passwords_in_text, resolve_shared_store_socket_path_with,
    socket_backend_matches, trusted_entry_opt_str, trusted_store_is_read_only,
    trusted_stores_primary_alias, turn_store_scope_from_trusted, validate_client_op_id,
    validate_non_empty, validate_store_identifier, validate_trusted_caller_fields,
    verify_pinned_store_uid_backend, AttachedBackend, Caller, CommitError, StoreAccessKind,
    StoreAccessMode, StoreBackend, StoreBackendExt, StoreBackendKind, StoreBackendOpener,
    StoreProfile, StoreTarget, TableQuery, TrustedStoreEntry, TurnStoreResolver, TurnStoreScope,
    DEFAULT_STORE_ALIAS, DEFAULT_STORE_DB_NAME, PERMISSION_DENIED_PREFIX, STORE_ADMIN_TOKEN_ENV,
    STORE_AUTH_TOKEN_ENV, STORE_BACKEND_ENV_TARGET, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    TRUSTED_TURN_STORE,
};
use crate::contracts::{
    discover_config_and_root_plugins_with_contracts,
    discover_config_root_and_builtin_plugins_with_contracts, PluginDiscoveryIssue,
};
use crate::local_io::config::{
    resolve_config_path, resolve_path, state_dir, try_load_config,
};
use impromptu_core::pkg::runtime::{
    config_path, manifest_declares_store_scope, opt_trimmed, resolve_role_and_swarm_models,
};
use impromptu_core::plugin::PluginSpec;
use impromptu_core::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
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

pub type StoreTableInit = fn(&dyn StoreBackend) -> Result<(), String>;

/// Pure `[store]` attachment entry loaded during [`AgentServices::init`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceStoreAttachment {
    pub alias: String,
    pub path: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
    pub mode: StoreAccessMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<StoreProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_uid: Option<String>,
    #[serde(default)]
    pub primary: bool,
}

/// Pure `[store]` + `[[stores]]` configuration snapshot stored on [`AgentConfigState`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceStoreConfig {
    pub backend: Option<String>,
    pub path: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<StoreProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_only: Option<bool>,
    #[serde(default)]
    pub attachments: Vec<ServiceStoreAttachment>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Parameters for opening a single configured attachment in [`ServicesStoreHost::open_store`].
pub struct ServiceStoreOpenReq<'a> {
    pub alias: &'a str,
    pub path: &'a Path,
    pub target: &'a StoreTarget,
    pub pinned_store_uid: Option<&'a str>,
    pub primary: bool,
    pub read_only: bool,
    pub sqlite_socket: Option<&'a Path>,
    pub disable_protected_writes: bool,
    pub store_rbac: &'a crate::rbac::Rbac,
}

/// Host-injected concrete Store lifecycle seam for [`AgentServices::init`] (daemon startup,
/// [`StoreBackendOpener`] construction, and hook-preserving attachment opening with local `Rbac`).
pub trait ServicesStoreHost: Send + Sync {
    fn ensure_daemon(
        &self,
        cfg_path: Option<&Path>,
        sock: &Path,
        db_path: &Path,
        store_plugin_roots: &[PathBuf],
    ) -> Result<(), String>;

    fn build_opener(
        &self,
        cfg_path: Option<&Path>,
        store_plugin_roots: &[PathBuf],
        store_socket: Option<&Path>,
    ) -> Result<Arc<dyn StoreBackendOpener>, String>;

    fn open_store(
        &self,
        opener: &dyn StoreBackendOpener,
        req: &ServiceStoreOpenReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String>;
}

/// Resolved slot returned by [`ServicesTurnHost::resolve_router`].
#[derive(Clone)]
pub struct ServicesRouterHit {
    pub resolved: impromptu_core::state::ResolvedTurnStore,
    pub read_only: bool,
}

/// Host-injected per-turn Store adapter registered in [`Context::extensions`] so
/// [`resolve_turn_store`] and `auto_mode` telemetry suppression inspect host-native attached/routed
/// Stores and open dynamic `trusted["stores"]` aliases without depending on `impromptu_store`.
pub trait ServicesTurnHost: Send + Sync {
    fn attached_backend(&self, ctx: &Context) -> Option<AttachedBackend>;

    fn has_router(&self, ctx: &Context) -> bool;

    fn resolve_router(
        &self,
        ctx: &Context,
        store_arg: Option<&str>,
        trusted: Option<&BTreeMap<String, Value>>,
        access: StoreAccessKind,
    ) -> Option<Result<ServicesRouterHit, String>>;

    fn open_trusted_alias(
        &self,
        alias: &str,
        entry: &TrustedStoreEntry,
        open_ro: bool,
        fallback_caller: &Caller,
        cfg_path: Option<&Path>,
    ) -> Result<Arc<dyn StoreBackend>, String>;
}

#[derive(Clone)]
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
    pub store_host: Option<Arc<dyn ServicesStoreHost>>,
}

impl std::fmt::Debug for AgentServicesInitOpts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentServicesInitOpts")
            .field("cfg_path", &self.cfg_path)
            .field(
                "store_override",
                &self
                    .store_override
                    .as_deref()
                    .map(impromptu_core::state::redact_store_path),
            )
            .field(
                "store_overrides",
                &self
                    .store_overrides
                    .iter()
                    .map(|s| impromptu_core::state::redact_uri_passwords_in_text(s))
                    .collect::<Vec<_>>(),
            )
            .field("bashrc_path", &self.bashrc_path)
            .field("open_store", &self.open_store)
            .field("open_default_store", &self.open_default_store)
            .field("ensure_daemon", &self.ensure_daemon)
            .field("ensure_daemon_required", &self.ensure_daemon_required)
            .field("table_initializers_len", &self.table_initializers.len())
            .field("strict_plugins", &self.strict_plugins)
            .field("require_config_exists", &self.require_config_exists)
            .field("role", &self.role)
            .field("principal", &self.principal)
            .field("plugin_roots", &self.plugin_roots)
            .field("builtin_plugin_roots", &self.builtin_plugin_roots)
            .field("store_socket", &self.store_socket)
            .field("has_store_host", &self.store_host.is_some())
            .finish()
    }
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
            store_host: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentConfigState {
    pub cfg_path: Option<PathBuf>,
    pub root: Value,
    pub store_config: ServiceStoreConfig,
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
    pub store: Option<Arc<dyn StoreBackend>>,
    pub store_path: Option<PathBuf>,
    pub store_target: Option<String>,
    pub store_read_only: bool,
    pub store_socket: Option<PathBuf>,
    pub store_opener: Option<Arc<dyn StoreBackendOpener>>,
    pub stores: Vec<(String, PathBuf, Arc<dyn StoreBackend>)>,
    pub read_only_stores: Vec<(String, PathBuf, Arc<dyn StoreBackend>)>,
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

fn has_ambient_store_auth() -> bool {
    [STORE_AUTH_TOKEN_ENV, STORE_ADMIN_TOKEN_ENV]
        .into_iter()
        .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()))
}

fn resolve_default_store_db_path() -> PathBuf {
    state_dir().join(DEFAULT_STORE_DB_NAME)
}

fn resolve_shared_store_socket_path(db_path: &Path) -> PathBuf {
    resolve_shared_store_socket_path_with(
        db_path,
        |dir| std::fs::canonicalize(dir).ok(),
        std::env::temp_dir,
    )
}

fn validate_attachment_store_uid(att: &mut ServiceStoreAttachment) -> Result<(), String> {
    if let Some(uid) = opt_trimmed(att.store_uid.as_deref()) {
        if !is_valid_store_uid(&uid) {
            let scrubbed = redact_uri_passwords_in_text(&uid);
            return Err(format!(
                "store attachment '{}' has invalid store_uid '{scrubbed}' (expected 32 lowercase hex chars)",
                att.alias
            ));
        }
        att.store_uid = Some(uid);
    } else {
        att.store_uid = None;
    }
    Ok(())
}

fn parse_stores_section(raw: Value) -> Result<Vec<ServiceStoreAttachment>, String> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => items
            .into_iter()
            .map(|v| {
                let mut att: ServiceStoreAttachment = serde_json::from_value(v)
                    .map_err(|e| format!("invalid [[stores]] entry: {e}"))?;
                att.alias = validate_store_identifier("store alias", &att.alias)?;
                validate_attachment_store_uid(&mut att)?;
                Ok(att)
            })
            .collect(),
        Value::Object(map) => map
            .into_iter()
            .map(|(k, v)| {
                let alias = validate_store_identifier("store alias", &k)?;
                let mut att: ServiceStoreAttachment = serde_json::from_value(v)
                    .map_err(|e| format!("invalid [stores.{alias}] entry: {e}"))?;
                let inner = att.alias.trim();
                if !inner.is_empty() && inner != alias {
                    return Err(format!(
                        "[stores.{alias}] alias '{inner}' does not match section key '{alias}'"
                    ));
                }
                att.alias = alias;
                validate_attachment_store_uid(&mut att)?;
                Ok(att)
            })
            .collect(),
        _ => Err(
            "[stores] must be an array of tables (`[[stores]]`) or table map (`[stores.<alias>]`)"
                .into(),
        ),
    }
}

#[derive(Default, Deserialize)]
struct ServiceStorePluginSection {
    #[serde(default)]
    database: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    uri: Option<String>,
}

impl ServiceStorePluginSection {
    fn configured_target(&self) -> Option<String> {
        opt_trimmed(self.uri.as_deref())
            .or_else(|| opt_trimmed(self.target.as_deref()))
            .or_else(|| opt_trimmed(self.database.as_deref()))
    }
}

fn parse_plugin_section_val(v: &Value) -> Option<ServiceStorePluginSection> {
    v.is_object()
        .then(|| serde_json::from_value::<ServiceStorePluginSection>(v.clone()).ok())
        .flatten()
}

fn format_store_uri(scheme: &str, target: &str) -> Result<String, String> {
    let s = scheme.trim().to_ascii_lowercase();
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
    {
        return Err(format!("invalid store URI scheme '{scheme}'"));
    }
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(format!("[store.{s}] target/database must not be empty"));
    }
    if parse_store_uri_scheme(trimmed).is_some() {
        return Ok(trimmed.to_string());
    }
    Ok(format!("{s}://{trimmed}"))
}

#[derive(Default, Deserialize)]
struct RootStoreSections {
    #[serde(default)]
    store: ServiceStoreConfig,
    #[serde(default)]
    stores: Value,
}

impl ServiceStoreConfig {
    pub fn from_root(root: &Value, cfg: Option<&Path>) -> Result<Self, String> {
        let Some(p) = cfg else {
            return Ok(Self::default());
        };
        let parsed: RootStoreSections = serde_json::from_value(root.clone()).map_err(|e| {
            redact_uri_passwords_in_text(&format!("invalid store config in {}: {e}", p.display()))
        })?;
        let mut sc = parsed.store;
        if sc.extra.contains_key("plugins") {
            return Err(format!(
                "legacy [store.plugins] section is no longer supported in {}; move entries under [plugins] (routed automatically by plugin.toml scope)",
                p.display()
            ));
        }
        for att in &mut sc.attachments {
            att.alias = validate_store_identifier("store alias", &att.alias)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
            validate_attachment_store_uid(att)?;
        }
        let extra =
            parse_stores_section(parsed.stores).map_err(|e| redact_uri_passwords_in_text(&e))?;
        sc.attachments.extend(extra);
        let mut seen = HashSet::new();
        for att in &sc.attachments {
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
        }
        Ok(sc)
    }

    fn plugin_section(&self, name: &str) -> Option<ServiceStorePluginSection> {
        let low = name.trim().to_ascii_lowercase();
        let short =
            low.strip_suffix("_store").or_else(|| low.strip_suffix("-store")).unwrap_or(&low);
        self.extra
            .get(&low)
            .or_else(|| self.extra.get(short))
            .or_else(|| self.extra.get(&format!("{short}_store")))
            .and_then(parse_plugin_section_val)
    }

    fn resolve_backend(&self) -> Result<StoreBackendKind, String> {
        if self.extra.contains_key("plugins") {
            return Err(
                "legacy [store.plugins] section is no longer supported; move entries under [plugins] (routed automatically by plugin.toml scope)"
                    .to_string(),
            );
        }
        if let Some(raw) = opt_trimmed(self.backend.as_deref()) {
            return StoreBackendKind::parse(&raw);
        }
        if let Some(p) = opt_trimmed(self.path.as_deref()) {
            if is_memory_target(&p) {
                return Ok(StoreBackendKind::Memory);
            }
            if let Some((scheme, _)) = parse_store_uri_scheme(&p) {
                return StoreBackendKind::parse(scheme);
            }
            return Ok(StoreBackendKind::Sqlite);
        }
        if let Some((name, _)) = self
            .extra
            .iter()
            .find(|(_, v)| parse_plugin_section_val(v).and_then(|s| s.configured_target()).is_some())
        {
            return StoreBackendKind::parse(name);
        }
        Ok(StoreBackendKind::Sqlite)
    }

    fn resolve_primary_target(&self) -> Result<Option<String>, String> {
        let env_target = std::env::var(STORE_BACKEND_ENV_TARGET).ok();
        self.resolve_primary_target_with_env_lookup(env_target.as_deref(), |k| {
            std::env::var(k).ok()
        })
    }

    fn resolve_primary_target_with_env_lookup(
        &self,
        env_target: Option<&str>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<String>, String> {
        let kind = self.resolve_backend()?;
        match kind {
            StoreBackendKind::Memory => Ok(Some("memory".into())),
            StoreBackendKind::Sqlite => {
                let raw_p = opt_trimmed(self.path.as_deref());
                if let Some(p) = raw_p.as_deref().filter(|p| is_remote_store_target(p)) {
                    return Err(format!(
                        "[store] backend = 'sqlite' conflicts with remote store URI '{}'",
                        redact_store_uri(p)
                    ));
                }
                Ok(raw_p
                    .and_then(|p| resolve_path(&p))
                    .map(|p| p.to_string_lossy().into_owned()))
            }
            StoreBackendKind::Plugin(ref name) => {
                let scheme = name
                    .strip_suffix("_store")
                    .or_else(|| name.strip_suffix("-store"))
                    .unwrap_or(name);
                let sec = self.plugin_section(name);
                let raw_path = opt_trimmed(self.path.as_deref());
                if raw_path.as_deref().is_some_and(is_memory_target) {
                    return Err(format!(
                        "[store] backend = '{name}' conflicts with memory target in [store].path"
                    ));
                }
                let env_prefix = format!("IMP_{}", scheme.to_ascii_uppercase().replace('-', "_"));
                let plugin_env_target = [
                    format!("{env_prefix}_URL"),
                    format!("{env_prefix}_DATABASE"),
                    format!("{env_prefix}_TARGET"),
                ]
                .into_iter()
                .find_map(|k| lookup(&k).and_then(|v| opt_trimmed(Some(&v))));
                let shared_env_target = opt_trimmed(env_target).filter(|t| {
                    scheme != "postgres"
                        || parse_store_uri_scheme(t).is_some_and(|(s, _)| {
                            s.eq_ignore_ascii_case("postgres")
                                || s.eq_ignore_ascii_case("postgresql")
                        })
                });
                let raw_target = shared_env_target
                    .or(plugin_env_target)
                    .or_else(|| raw_path.filter(|p| parse_store_uri_scheme(p).is_some()))
                    .or_else(|| sec.as_ref().and_then(ServiceStorePluginSection::configured_target))
                    .ok_or_else(|| {
                        format!(
                            "[store] backend = '{name}' requires [store.{scheme}].database/target, {env_prefix}_URL, or [store].path URI"
                        )
                    })?;
                Ok(Some(format_store_uri(scheme, &raw_target)?))
            }
        }
    }

    fn effective_attachments(&self) -> Result<Vec<ServiceStoreAttachment>, String> {
        let default_target = self.resolve_primary_target()?;
        let has_single_path = default_target.is_some();
        let make_default = |primary: bool, target: Option<String>| ServiceStoreAttachment {
            alias: DEFAULT_STORE_ALIAS.into(),
            path: target,
            principal: self.principal.clone(),
            role: self.role.clone(),
            mode: StoreAccessMode::Rw,
            profile: self.profile,
            client_only: self.client_only,
            store_uid: None,
            primary,
        };
        if self.attachments.is_empty() {
            return Ok(if has_single_path {
                vec![make_default(true, default_target)]
            } else {
                Vec::new()
            });
        }
        let mut out = Vec::with_capacity(self.attachments.len() + usize::from(has_single_path));
        let mut seen = HashSet::new();
        if has_single_path {
            seen.insert(DEFAULT_STORE_ALIAS.to_ascii_lowercase());
            out.push(make_default(false, default_target));
        }
        for raw in &self.attachments {
            let mut att = raw.clone();
            att.alias = validate_store_identifier("store alias", &att.alias)?;
            validate_attachment_store_uid(&mut att)?;
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
            let valid_target = opt_trimmed(att.path.as_deref()).is_some_and(|p| {
                is_memory_target(&p) || is_remote_store_target(&p) || resolve_path(&p).is_some()
            });
            if !valid_target {
                return Err(format!("store attachment '{}' requires a valid path", att.alias));
            }
            if !has_single_path {
                if att.principal.is_none() {
                    att.principal = self.principal.clone();
                }
                if att.role.is_none() {
                    att.role = self.role.clone();
                }
            }
            out.push(att);
        }
        let primaries = out.iter().filter(|a| a.primary).count();
        if primaries > 1 {
            return Err("at most one store attachment may set primary = true".into());
        }
        if primaries == 0 {
            if let Some(first) = out.first_mut() {
                first.primary = true;
            }
        }
        if !has_single_path {
            if let Some(pri) = out.iter_mut().find(|a| a.primary) {
                if pri.profile.is_none() {
                    pri.profile = self.profile;
                }
                if pri.client_only.is_none() {
                    pri.client_only = self.client_only;
                }
            }
        }
        for att in &out {
            if !att.primary && att.profile == Some(StoreProfile::Personal) {
                return Err(format!(
                    "non-primary store attachment '{}' cannot set profile = 'personal'",
                    att.alias
                ));
            }
            if att.mode.is_read_only() && att.client_only == Some(false) {
                return Err(format!(
                    "read-only store attachment '{}' cannot set client_only = false",
                    att.alias
                ));
            }
        }
        Ok(out)
    }
}

fn parse_store_override(raw: &str) -> Result<ServiceStoreAttachment, String> {
    let (lhs, rhs) = raw.split_once('=').ok_or_else(|| {
        format!("invalid --stores '{}': expected ALIAS=PATH", redact_uri_passwords_in_text(raw))
    })?;
    let path_raw = rhs.trim();
    if path_raw.is_empty() {
        return Err(format!(
            "invalid --stores '{}': path must not be empty",
            redact_uri_passwords_in_text(raw)
        ));
    }
    let (alias_raw, principal) = match lhs.split_once(':') {
        Some((a, p)) => (
            a,
            Some(validate_non_empty("store principal", p).map_err(|e| e.to_string())?.to_string()),
        ),
        None => (lhs, None),
    };
    let alias = validate_store_identifier("store alias", alias_raw)?;
    let resolved = resolve_path(path_raw).unwrap_or_else(|| PathBuf::from(path_raw));
    Ok(ServiceStoreAttachment {
        alias,
        path: Some(resolved.to_string_lossy().into_owned()),
        principal,
        ..Default::default()
    })
}

struct ResolvedInitStoreTarget {
    alias: String,
    path: PathBuf,
    primary: bool,
    mode: StoreAccessMode,
    store_uid: Option<String>,
}

fn resolve_store_targets(
    store_cfg: &ServiceStoreConfig,
    store_override: Option<&Path>,
    store_overrides: &[String],
    open_default_store: bool,
) -> Result<Vec<ResolvedInitStoreTarget>, String> {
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
            return Ok(vec![ResolvedInitStoreTarget {
                alias: DEFAULT_STORE_ALIAS.to_string(),
                path: resolve_default_store_db_path(),
                primary: true,
                mode: StoreAccessMode::Rw,
                store_uid: None,
            }]);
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
        out.push(ResolvedInitStoreTarget {
            alias: att.alias,
            path,
            primary: att.primary,
            mode: att.mode,
            store_uid: att.store_uid,
        });
    }
    Ok(out)
}

const PLUGINS_SEED_SKIPPED_CODE: &str = "plugins_seed_skipped";
const PLUGINS_SEED_FAILED_CODE: &str = "plugins_seed_failed";
const STORE_CALLER_PROBE_OP_ID: &str = "services.plugin_seed.probe";

fn is_permission_denied(err: &str) -> bool {
    err.starts_with(PERMISSION_DENIED_PREFIX.trim_end())
}

/// Returns `true` when `store` declares `MultiUser` via `store:meta` or holds at least one
/// `store_members` row (DDL-free, `limit(1)`), failing closed with redacted URI credentials.
fn is_effective_multi_user_store(store: &dyn StoreBackend) -> Result<bool, String> {
    if is_multi_user_backend(store).map_err(|e| redact_uri_passwords_in_text(&e.to_string()))? {
        return Ok(true);
    }
    let rows = store
        .try_table_query::<StoreMember>(TableQuery::new().limit(1))
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    Ok(!rows.is_empty())
}

fn plugins_seed_skipped_diag(message: &str) -> StartupDiagnostic {
    StartupDiagnostic {
        code: PLUGINS_SEED_SKIPPED_CODE.into(),
        source: "oop_plugins".into(),
        severity: DiagnosticSeverity::Info,
        message: message.into(),
        detail: None,
    }
}

/// Seeds discovered plugins (and prunes retired builtins when `builtin_roots` is non-empty)
/// with `Caller::store()` on authoritative local `MultiUser` stores and `human_caller()` on
/// `SingleUser` stores. Skips remote RPC and caller-scoped `MultiUser` stores before any DDL or
/// write, and never falls back to `human_caller()` on probe failure.
fn sync_startup_plugins(
    store: &dyn StoreBackend,
    discovered: &[(PluginSpec, bool, String)],
    builtin_roots: &[PathBuf],
    diagnostics: &mut Vec<StartupDiagnostic>,
) -> Result<(), String> {
    let caller = if is_effective_multi_user_store(store)? {
        if store.is_remote_rpc() {
            diagnostics.push(plugins_seed_skipped_diag(
                "Skipped startup plugin seeding on remote RPC multi-user store",
            ));
            return Ok(());
        }
        let store_caller = Caller::store();
        // Principal-bound scoped backends delegate `is_remote_rpc()` to their inner backend and
        // enforce caller authorization on caller-scoped ops (not on un-deduped `commit`).
        let probe_op_id = validate_client_op_id(STORE_CALLER_PROBE_OP_ID)
            .map_err(CommitError::Validation)
            .map_err(|e| redact_uri_passwords_in_text(&e.to_string()))?;
        let empty_hash = compute_commit_request_hash(&[], &[], None);
        match store.lookup_commit_dedupe(&store_caller.principal, &probe_op_id, &empty_hash) {
            Ok(_) => store_caller,
            Err(CommitError::PermissionDenied(_)) => {
                diagnostics.push(plugins_seed_skipped_diag(
                    "Skipped startup plugin seeding on scoped multi-user store",
                ));
                return Ok(());
            }
            Err(e) => return Err(redact_uri_passwords_in_text(&e.to_string())),
        }
    } else {
        human_caller()
    };
    let seed_res = seed_plugins_into_store(store, &caller, discovered).and_then(|()| {
        prune_retired_builtin_plugins(store, &caller, discovered, builtin_roots).map(|_| ())
    });
    match seed_res {
        Ok(()) => Ok(()),
        // Clients with ambient store auth (such as scoped `agent:<id>` child tokens) cannot
        // mutate the protected `plugins` table seeded by the trusted host; keep other errors fatal.
        Err(e) if is_permission_denied(&e) && has_ambient_store_auth() => Ok(()),
        Err(e) => Err(redact_uri_passwords_in_text(&e)),
    }
}

impl AgentServices {
    /// Ensures a shared `impromptu-store` daemon is listening for the first local SQLite target
    /// among `paths` (ignoring `:memory:`, `noop`, and remote targets) via `host`. When `required`
    /// is true, errors (including absence of a SQLite path or missing `host`) are propagated;
    /// otherwise daemon startup is best-effort.
    pub fn ensure_daemon_for_local_paths<'a>(
        paths: impl IntoIterator<Item = &'a Path>,
        cfg_path: Option<&Path>,
        required: bool,
    ) -> Result<Option<PathBuf>, String> {
        Self::ensure_daemon_for_local_paths_with_host(None, paths, cfg_path, &[], required)
    }

    pub fn ensure_daemon_for_local_paths_with_roots<'a>(
        paths: impl IntoIterator<Item = &'a Path>,
        cfg_path: Option<&Path>,
        store_plugin_roots: &[PathBuf],
        required: bool,
    ) -> Result<Option<PathBuf>, String> {
        Self::ensure_daemon_for_local_paths_with_host(
            None,
            paths,
            cfg_path,
            store_plugin_roots,
            required,
        )
    }

    pub fn ensure_daemon_for_local_paths_with_host<'a>(
        host: Option<&dyn ServicesStoreHost>,
        paths: impl IntoIterator<Item = &'a Path>,
        cfg_path: Option<&Path>,
        store_plugin_roots: &[PathBuf],
        required: bool,
    ) -> Result<Option<PathBuf>, String> {
        let sqlite_path = paths.into_iter().find_map(|p| {
            let raw = p.to_string_lossy();
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || is_remote_store_target(trimmed)
                || is_memory_target(trimmed)
                || is_noop_target(trimmed)
            {
                None
            } else {
                Some(resolve_path(trimmed).unwrap_or_else(|| p.to_path_buf()))
            }
        });
        let Some(db_path) = sqlite_path else {
            if required {
                return Err(
                    "--state-listen requires a SQLite store path (pass --state <PATH> or configure [store].path / [[stores]])"
                        .to_string(),
                );
            }
            return Ok(None);
        };
        let Some(host) = host else {
            return Err(
                "ensure_daemon requires a configured ServicesStoreHost (fail closed)".to_string(),
            );
        };
        let sock = resolve_shared_store_socket_path(&db_path);
        match host.ensure_daemon(cfg_path, &sock, &db_path, store_plugin_roots) {
            Ok(()) => Ok(Some(sock)),
            Err(e) if required => Err(e),
            Err(_) => Ok(None),
        }
    }

    pub fn ensure_store_tables(_store: &dyn StoreBackend) -> Result<(), String> {
        Ok(())
    }

    pub fn cleanup_legacy_nodes(store: &dyn StoreBackend) -> Result<(), String> {
        if let Err(e) = store.delete_legacy_nodes("model", "model:") {
            if is_permission_denied(&e)
                && (has_ambient_store_auth()
                    || (store.is_remote_rpc()
                        && matches!(is_effective_multi_user_store(store), Ok(true))))
            {
                return Ok(());
            }
            return Err(redact_uri_passwords_in_text(&e));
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
        // ABI-pinned by `clients/web/src/services.rs` (`seed_and_list_plugins_with_builtins_and_issues`).
        for issue in plugin_issues {
            diagnostics.push(issue_to_diagnostic(PluginDiscoveryIssue {
                code: issue.code,
                path: issue.path,
                message: issue.message,
            }));
        }
        diagnostics
    }

    pub fn collect_catalog_diagnostics(
        store: Option<&dyn StoreBackend>,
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
            if let Err(e) = sync_startup_plugins(st, &report.plugins, &[], &mut diagnostics) {
                diagnostics.push(StartupDiagnostic {
                    code: PLUGINS_SEED_FAILED_CODE.into(),
                    source: "oop_plugins".into(),
                    severity: DiagnosticSeverity::Warning,
                    message: e,
                    detail: None,
                });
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
                insert_turn_plugin_state(ctx, "agent.diagnostics", dv);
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
        let store_config = ServiceStoreConfig::from_root(&root, load_cfg)?;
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
                    .is_some_and(|txt| manifest_declares_store_scope(&txt))
            })
            .cloned()
            .collect();
        let mut store_socket = opts.store_socket.clone().or_else(|| env_socket.clone());
        if opts.ensure_daemon && store_socket.is_none() {
            let has_rw_local = targets.iter().any(|t| {
                if t.mode.is_read_only() {
                    return false;
                }
                let raw = t.path.to_string_lossy();
                let trimmed = raw.trim();
                !trimmed.is_empty()
                    && !is_remote_store_target(trimmed)
                    && !is_memory_target(trimmed)
                    && !is_noop_target(trimmed)
            });
            let has_ro_local = targets.iter().any(|t| {
                t.mode.is_read_only()
                    && StoreTarget::parse(&t.path.to_string_lossy())
                        .is_ok_and(|st| is_local_sqlite_target(&st))
            });
            if !has_rw_local && has_ro_local {
                if opts.ensure_daemon_required {
                    return Err(
                        "cannot start a shared store daemon: all configured local SQLite stores are read-only (mode = \"ro\")"
                            .to_string(),
                    );
                }
            } else {
                let host = opts.store_host.as_deref().ok_or_else(|| {
                    "AgentServices::init requires store_host when ensure_daemon is enabled"
                        .to_string()
                })?;
                store_socket = Self::ensure_daemon_for_local_paths_with_host(
                    Some(host),
                    targets
                        .iter()
                        .filter(|t| t.primary && !t.mode.is_read_only())
                        .chain(targets.iter().filter(|t| !t.primary && !t.mode.is_read_only()))
                        .map(|t| t.path.as_path()),
                    load_cfg,
                    &store_roots,
                    opts.ensure_daemon_required,
                )?;
            }
        }
        let store_opener = match opts.store_host.as_deref() {
            Some(host) => {
                Some(host.build_opener(load_cfg, &store_roots, store_socket.as_deref())?)
            }
            None if opts.open_store => {
                return Err(
                    "AgentServices::init requires store_host when open_store is enabled"
                        .to_string(),
                );
            }
            None => None,
        };
        let mut stores = Vec::new();
        let mut read_only_stores = Vec::new();
        let mut primary_store: Option<Arc<dyn StoreBackend>> = None;
        let mut primary_path: Option<PathBuf> = None;
        let mut primary_target: Option<String> = None;
        let mut primary_read_only = false;
        if opts.open_store {
            let host = opts.store_host.as_deref().ok_or_else(|| {
                "AgentServices::init requires store_host when open_store is enabled".to_string()
            })?;
            let opener = store_opener.as_deref().ok_or_else(|| {
                "AgentServices::init store_opener unavailable while open_store is enabled"
                    .to_string()
            })?;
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
            let env_sock_backend = std::env::var(STORE_SOCKET_BACKEND_ENV)
                .ok()
                .and_then(|v| opt_trimmed(Some(&v)));
            let sqlite_socket = store_socket.as_deref().filter(|sock| {
                let is_env_sock = env_socket.as_deref() == Some(*sock);
                !is_env_sock
                    || socket_backend_matches(&StoreBackendKind::Sqlite, env_sock_backend.as_deref())
            });
            let primary_idx = targets.iter().position(|t| t.primary).unwrap_or(0);
            for (idx, target) in targets.into_iter().enumerate() {
                let is_primary = idx == primary_idx;
                let raw_t = target.path.to_string_lossy().into_owned();
                let st_target = StoreTarget::parse(&raw_t)?;
                let read_only = target.mode.is_read_only();
                let pinned_uid = opt_trimmed(target.store_uid.as_deref());
                let st = host.open_store(
                    opener,
                    &ServiceStoreOpenReq {
                        alias: &target.alias,
                        path: &target.path,
                        target: &st_target,
                        pinned_store_uid: pinned_uid.as_deref(),
                        primary: is_primary,
                        read_only,
                        sqlite_socket,
                        disable_protected_writes,
                        store_rbac: &store_rbac,
                    },
                )?;
                if let Some(ref uid) = pinned_uid {
                    verify_pinned_store_uid_backend(&target.alias, st.as_ref(), uid)
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                }
                if !read_only {
                    Self::ensure_store_tables(st.as_ref())?;
                    Self::cleanup_legacy_nodes(st.as_ref())?;
                    for init in &opts.table_initializers {
                        init(st.as_ref())?;
                    }
                }
                if is_primary {
                    primary_store = Some(Arc::clone(&st));
                    primary_path = Some(target.path.clone());
                    primary_target = Some(raw_t);
                    primary_read_only = read_only;
                }
                if read_only && !is_primary {
                    read_only_stores.push((target.alias, target.path, st));
                } else {
                    stores.push((target.alias, target.path, st));
                }
            }
        } else if let Some(t) = targets.iter().find(|t| t.primary).or_else(|| targets.first()) {
            primary_path = Some(t.path.clone());
            primary_target = Some(t.path.to_string_lossy().into_owned());
            primary_read_only = t.mode.is_read_only();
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
        if let Some(st) = primary_store.as_ref().filter(|_| !primary_read_only) {
            sync_startup_plugins(
                st.as_ref(),
                &report.plugins,
                &opts.builtin_plugin_roots,
                &mut diagnostics,
            )?;
        }

        let models = AgentModelsState { models: Vec::new(), default_model: resolved_model_hint.clone() };

        let active_specs: Vec<PluginSpec> = report
            .plugins
            .iter()
            .filter(|(spec, enabled, _)| *enabled && spec.is_agent_oop_eligible())
            .map(|(spec, _, _)| spec.clone())
            .collect();
        let discovered_roots: Vec<PathBuf> =
            active_specs.iter().map(|s| s.root_dir.clone()).collect();

        let tools = AgentToolsState {
            store_tools_ready: !stores.is_empty() || !read_only_stores.is_empty(),
        };

        Ok(Self {
            store: primary_store,
            store_path: primary_path,
            store_target: primary_target,
            store_read_only: primary_read_only,
            store_socket,
            store_opener,
            stores,
            read_only_stores,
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

pub(crate) const TRUSTED_STORES_KEY: &str = "stores";

/// Turn-scoped Store binding resolved from a host [`Context`] (`AttachedStore`, [`StoreRouter`],
/// or `trusted["stores"]`) after enforcing [`TurnStoreScope`] and `mode = "ro"`.
#[derive(Clone)]
pub struct ResolvedTurnStore {
    pub alias: String,
    pub store: Arc<dyn StoreBackend>,
    pub caller: Caller,
    pub role: Option<String>,
    pub primary: bool,
    pub read_only: bool,
    pub scope: Option<TurnStoreScope>,
}

pub(crate) fn parse_trusted_stores_map(
    trusted: Option<&BTreeMap<String, Value>>,
) -> Result<Option<&Map<String, Value>>, String> {
    parse_scoped_trusted_stores_map(trusted, false)
}

fn preserve_canonical_caller(resolved: Caller, fallback: &Caller) -> Caller {
    let fb = fallback.principal.trim();
    if fb.is_empty() {
        return resolved;
    }
    if let (Ok(rc), Ok(fc)) = (
        canonical_caller_principal(&resolved.principal),
        canonical_caller_principal(fb),
    ) {
        if rc == fc {
            return fallback.clone();
        }
    }
    resolved
}

pub(crate) fn primary_path_matches(existing: Option<&Path>, requested: &str) -> bool {
    let req = requested.trim();
    let Some(cur) = existing else {
        return is_memory_target(req);
    };
    let cur_raw = cur.to_string_lossy();
    let cur_trim = cur_raw.trim();
    if cur_trim == req || redact_store_uri(cur_trim) == redact_store_uri(req) {
        return true;
    }
    !is_remote_store_target(req)
        && !is_memory_target(req)
        && resolve_path(req).is_some_and(|rp| rp == cur)
}

fn fallback_primary_matches(fb: &dyn StoreBackend, requested: &str) -> bool {
    match fb.path() {
        Some(cur) => primary_path_matches(Some(cur), requested),
        None if fb.is_distributed() => is_remote_origin_target(requested),
        None => primary_path_matches(None, requested),
    }
}

pub fn is_local_sqlite_target(target: &StoreTarget) -> bool {
    matches!(
        target,
        StoreTarget::Sqlite(p)
            if !is_noop_target(&p.to_string_lossy()) && !is_memory_target(&p.to_string_lossy())
    )
}

fn open_trusted_store_entry(
    ctx: Option<&Context>,
    alias: &str,
    entry: &TrustedStoreEntry,
    open_ro: bool,
    fallback_store: Option<&Arc<dyn StoreBackend>>,
    fallback_caller: &Caller,
    cfg_path: Option<&Path>,
) -> Result<Arc<dyn StoreBackend>, String> {
    if entry.primary && entry.socket.is_none() && entry.auth_token.is_none() && entry.scope.is_none()
    {
        if let Some(fb) = fallback_store {
            if entry.path.as_deref().is_none_or(|t| fallback_primary_matches(fb.as_ref(), t)) {
                if let Some(ref uid) = entry.store_uid {
                    verify_pinned_store_uid_backend(alias, fb.as_ref(), uid)
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                }
                return Ok(Arc::clone(fb));
            }
        }
    }

    if entry.path.is_none() {
        return Err(format!("permission denied: store '{alias}' has no configured target path"));
    }
    let host = ctx
        .and_then(|c| c.extensions.get::<Arc<dyn ServicesTurnHost>>())
        .ok_or_else(|| {
            format!(
                "permission denied: failed to open store '{alias}': no ServicesTurnHost installed"
            )
        })?;
    let has_socket = entry.socket.is_some();
    host.open_trusted_alias(alias, entry, open_ro, fallback_caller, cfg_path).map_err(|e| {
        let scrubbed = redact_uri_passwords_in_text(&e);
        if has_socket && !scrubbed.starts_with("permission denied:") {
            format!("permission denied: failed to open store '{alias}': {scrubbed}")
        } else {
            scrubbed
        }
    })
}

/// Resolves any scoped attached backend on `ctx`, combining [`AttachedBackend`] with
/// [`ServicesTurnHost::attached_backend`] fail-closed so an inherited parent binding can never
/// mask a forked child's scoped binding (nor vice versa).
fn resolve_context_attached_backend(
    ctx: &Context,
    scope: Option<&TurnStoreScope>,
) -> Result<Option<AttachedBackend>, String> {
    let core_att = ctx.extensions.get::<AttachedBackend>().map(|a| (*a).clone());
    let host_att = ctx
        .extensions
        .get::<Arc<dyn ServicesTurnHost>>()
        .and_then(|h| h.attached_backend(ctx));
    match (core_att, host_att) {
        (None, None) => Ok(None),
        (Some(att), None) | (None, Some(att)) => Ok(Some(att)),
        (Some(ca), Some(ha)) => {
            if ca.alias != ha.alias {
                if let Some(sc) = scope {
                    if sc.origin_alias == ha.alias {
                        return Ok(Some(ha));
                    }
                    if sc.origin_alias == ca.alias {
                        return Ok(Some(ca));
                    }
                    return Err(format!(
                        "permission denied: unknown store '{}'",
                        sc.origin_alias
                    ));
                }
                return Err(
                    "permission denied: conflicting attached store bindings on turn context".into(),
                );
            }
            if ca.primary != ha.primary
                || ca.principal != ha.principal
                || ca.role != ha.role
                || !attached_backends_same_store(ca.backend.as_ref(), ha.backend.as_ref())
            {
                return Err(format!(
                    "permission denied: conflicting attached store metadata for '{}'",
                    ca.alias
                ));
            }
            Ok(Some(ha))
        }
    }
}

fn attached_backends_same_store(a: &dyn StoreBackend, b: &dyn StoreBackend) -> bool {
    if std::ptr::addr_eq(a, b) {
        return true;
    }
    if a.path() != b.path() {
        return false;
    }
    match (a.sync_meta(), b.sync_meta()) {
        (Ok(ma), Ok(mb)) if !ma.store_uid.is_empty() && !mb.store_uid.is_empty() => {
            ma.store_uid == mb.store_uid
        }
        _ => false,
    }
}

pub(crate) fn context_bound_store_is_primary(
    ctx: &Context,
    trusted: &BTreeMap<String, Value>,
) -> Option<bool> {
    let turn_host = ctx.extensions.get::<Arc<dyn ServicesTurnHost>>();
    let core_att = ctx.extensions.get::<AttachedBackend>();
    let host_att = turn_host.as_deref().and_then(|h| h.attached_backend(ctx));
    match (core_att.as_deref(), host_att.as_ref()) {
        (Some(att), None) | (None, Some(att)) => return Some(att.primary),
        (Some(ca), Some(ha)) => {
            let aligned = ca.alias == ha.alias
                && ca.primary == ha.primary
                && ca.principal == ha.principal
                && ca.role == ha.role
                && attached_backends_same_store(ca.backend.as_ref(), ha.backend.as_ref());
            return Some(aligned && ca.primary);
        }
        (None, None) => {}
    }
    if let Some(res) = turn_host
        .as_deref()
        .and_then(|h| h.resolve_router(ctx, None, Some(trusted), StoreAccessKind::Read))
    {
        return Some(res.is_ok_and(|hit| hit.resolved.primary));
    }
    if let Some(router) = ctx.extensions.get::<Arc<dyn TurnStoreResolver>>() {
        return Some(
            router
                .resolve_turn_store(None, Some(trusted), StoreAccessKind::Read)
                .is_ok_and(|slot| slot.primary),
        );
    }
    None
}

pub(crate) fn context_has_store_binding(ctx: &Context) -> bool {
    if ctx.extensions.contains::<AttachedBackend>()
        || ctx.extensions.contains::<Arc<dyn TurnStoreResolver>>()
    {
        return true;
    }
    if let Some(host) = ctx.extensions.get::<Arc<dyn ServicesTurnHost>>() {
        if host.attached_backend(ctx).is_some() || host.has_router(ctx) {
            return true;
        }
    }
    let trusted = ctx.trusted();
    let has_turn_store = trusted.get(TRUSTED_TURN_STORE).is_some_and(|v| !v.is_null());
    matches!(parse_scoped_trusted_stores_map(Some(&trusted), has_turn_store), Ok(Some(_)))
}

/// Resolves the authorized [`StoreBackend`], alias, and per-alias [`Caller`] for a `services` tool
/// or runtime check, routing `store_arg = None` to `turn_store.origin_alias` (or the primary alias
/// when `turn_store` is absent), rejecting raw paths/URIs and unknown/disallowed aliases fail-closed
/// with URI-password redaction, and never leaking ambient auth tokens to non-primary aliases.
pub fn resolve_turn_store(
    ctx: Option<&Context>,
    store_arg: Option<&str>,
    fallback_store: Option<&Arc<dyn StoreBackend>>,
    fallback_caller: &Caller,
    access: StoreAccessKind,
) -> Result<ResolvedTurnStore, String> {
    let trusted = ctx.map(ContextToolExt::trusted);
    let t_ref = trusted.as_deref();
    let scope = match t_ref {
        Some(t) => turn_store_scope_from_trusted(t)?,
        None => None,
    };
    let stores_map = parse_scoped_trusted_stores_map(t_ref, scope.is_some())?;
    let sid = t_ref.and_then(|t| t.get("spawn_id")).and_then(Value::as_str);

    // Forked in-process children bind a scoped `AttachedBackend` (or host `AttachedStore`) without
    // replacing the inherited parent router or `trusted["stores"]` principal, so honor it first.
    let attached = match ctx {
        Some(c) => resolve_context_attached_backend(c, scope.as_ref())?,
        None => None,
    };
    if let Some(att) = attached {
        if let Some(ref sc) = scope {
            if sc.origin_alias != att.alias {
                return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
            }
        }
        let target_alias = match store_arg {
            Some(raw) => normalize_store_arg(raw)?,
            None => scope.as_ref().map_or(att.alias.as_str(), |s| s.origin_alias.as_str()),
        };
        if target_alias != att.alias {
            return Err(format!("permission denied: unknown store '{target_alias}'"));
        }
        let read_only = match t_ref {
            Some(t) => trusted_store_is_read_only(t, &att.alias)
                .map_err(|e| redact_uri_passwords_in_text(&e))?,
            None => false,
        };
        check_turn_store_access(&att.alias, scope.as_ref(), t_ref, read_only, access)?;
        if let Some(t) = t_ref {
            validate_trusted_caller_fields(t, None)?;
        }
        let raw_caller = if let Some(p) = opt_trimmed(att.principal.as_deref()) {
            Caller::from_external(&p).map_err(|e| redact_uri_passwords_in_text(&e))?
        } else {
            let raw_principal = t_ref
                .and_then(|t| opt_trimmed(t.get("principal").and_then(Value::as_str)))
                .or_else(|| opt_trimmed(sid))
                .unwrap_or_else(|| fallback_caller.principal.clone());
            Caller::new(raw_principal)
        };
        let caller = preserve_canonical_caller(raw_caller, fallback_caller);
        return Ok(ResolvedTurnStore {
            alias: att.alias,
            store: att.backend,
            caller,
            role: opt_trimmed(att.role.as_deref()),
            primary: att.primary,
            read_only,
            scope,
        });
    }

    let router_hit = ctx
        .and_then(|c| {
            c.extensions
                .get::<Arc<dyn ServicesTurnHost>>()
                .and_then(|h| h.resolve_router(c, store_arg, t_ref, access))
        })
        .or_else(|| {
            ctx.and_then(|c| c.extensions.get::<Arc<dyn TurnStoreResolver>>()).map(|r| {
                r.resolve_turn_store(store_arg, t_ref, access).map(|resolved| {
                    let read_only = access == StoreAccessKind::Read
                        && r.resolve_turn_store(
                            Some(&resolved.alias),
                            t_ref,
                            StoreAccessKind::Write,
                        )
                        .is_err();
                    ServicesRouterHit { resolved, read_only }
                })
            })
        });
    if let Some(hit_res) = router_hit {
        let hit = hit_res?;
        let slot = hit.resolved;
        let trusted_ro = match t_ref {
            Some(t) => trusted_store_is_read_only(t, &slot.alias)
                .map_err(|e| redact_uri_passwords_in_text(&e))?,
            None => false,
        };
        let read_only = hit.read_only || trusted_ro;
        let def_caller = if slot.primary && !fallback_caller.principal.trim().is_empty() {
            fallback_caller
        } else {
            &slot.default_caller
        };
        let raw_caller = match t_ref {
            None => def_caller.clone(),
            Some(t) => {
                validate_trusted_caller_fields(t, Some(&slot.alias))?;
                caller_for_store_ctx(t, Some(&slot.alias), sid, def_caller)
            }
        };
        let caller = if slot.primary {
            preserve_canonical_caller(raw_caller, fallback_caller)
        } else {
            raw_caller
        };
        let role = stores_map
            .and_then(|m| m.get(&slot.alias))
            .and_then(Value::as_object)
            .map(|e| trusted_entry_opt_str(e, &slot.alias, "role"))
            .transpose()?
            .flatten();
        return Ok(ResolvedTurnStore {
            alias: slot.alias,
            store: slot.backend,
            caller,
            role,
            primary: slot.primary,
            read_only,
            scope,
        });
    }

    if let (Some(t), Some(map)) = (t_ref, stores_map) {
        let primary_alias = trusted_stores_primary_alias(map)?.unwrap_or(DEFAULT_STORE_ALIAS);
        if let Some(ref sc) = scope {
            if !map.contains_key(&sc.origin_alias) {
                return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
            }
        }
        let target_alias = match store_arg {
            Some(raw) => normalize_store_arg(raw)?,
            None => scope.as_ref().map_or(primary_alias, |s| s.origin_alias.as_str()),
        };
        let Some(raw_entry) = map.get(target_alias) else {
            check_turn_store_access(target_alias, scope.as_ref(), None, false, access)?;
            return Err(format!("permission denied: unknown store '{target_alias}'"));
        };
        let entry = parse_trusted_store_entry(t, target_alias, raw_entry)?;
        check_turn_store_access(target_alias, scope.as_ref(), Some(t), entry.read_only, access)?;
        let open_ro = check_turn_store_access(
            target_alias,
            scope.as_ref(),
            Some(t),
            entry.read_only,
            StoreAccessKind::Write,
        )
        .is_err();
        validate_trusted_caller_fields(t, Some(target_alias))?;
        let cfg_p = config_path(t).filter(|p| !p.as_os_str().is_empty());
        let store = open_trusted_store_entry(
            ctx,
            target_alias,
            &entry,
            open_ro,
            fallback_store,
            fallback_caller,
            cfg_p.as_deref(),
        )?;
        let raw_caller = caller_for_store_ctx(t, Some(target_alias), sid, fallback_caller);
        let caller = if entry.primary {
            preserve_canonical_caller(raw_caller, fallback_caller)
        } else {
            raw_caller
        };
        return Ok(ResolvedTurnStore {
            alias: target_alias.to_string(),
            store,
            caller,
            role: entry.role,
            primary: entry.primary,
            read_only: entry.read_only,
            scope,
        });
    }

    if let Some(ref sc) = scope {
        if sc.origin_alias != DEFAULT_STORE_ALIAS {
            return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
        }
    }
    let target_alias = match store_arg {
        Some(raw) => normalize_store_arg(raw)?,
        None => DEFAULT_STORE_ALIAS,
    };
    if target_alias != DEFAULT_STORE_ALIAS {
        return Err(format!("permission denied: unknown store '{target_alias}'"));
    }
    check_turn_store_access(target_alias, scope.as_ref(), t_ref, false, access)?;
    let store = fallback_store
        .cloned()
        .ok_or_else(|| format!("permission denied: no store configured for '{target_alias}'"))?;
    let caller = match t_ref {
        None => fallback_caller.clone(),
        Some(t) => {
            validate_trusted_caller_fields(t, Some(target_alias))?;
            preserve_canonical_caller(
                caller_for_store_ctx(t, Some(target_alias), sid, fallback_caller),
                fallback_caller,
            )
        }
    };
    Ok(ResolvedTurnStore {
        alias: DEFAULT_STORE_ALIAS.to_string(),
        store,
        caller,
        role: None,
        primary: true,
        read_only: false,
        scope,
    })
}

/// Rebinds `base` to `resolved`'s per-alias acting principal and refreshes it against
/// `resolved.store`'s live `store_members` roster.
///
/// Deliberately does NOT clamp off `turn_store.origin_profile` or `turn_store.provenance`, and
/// keeps `base.initiating_principal()` untouched (or `None` when `base` is `None`) when
/// `store_members` is empty so a `SingleUser` primary Store with `origin_remote = true` /
/// `origin_profile = "shared"` retains full access.
pub(crate) fn resolve_turn_trusted_context(
    resolved: &ResolvedTurnStore,
    base: Option<&crate::rbac::TrustedContext>,
) -> Option<crate::rbac::TrustedContext> {
    use crate::rbac::{TenancyMode, TrustedContext};
    let empty_tenancy = || TenancyMode::MultiUser {
        owners: std::collections::BTreeSet::new(),
        members: BTreeMap::new(),
    };
    let fail_closed = |act: &str| TrustedContext::for_turn(act, act, None, true, empty_tenancy());
    let acting = resolved.caller.principal.trim();
    let Some(b) = base else {
        let scope_init = resolved
            .scope
            .as_ref()
            .map(|s| s.initiating_principal.trim())
            .filter(|s| !s.is_empty());
        let Some(init) = scope_init else {
            return crate::rbac::members::refresh_trusted_context_for_store(
                resolved.store.as_ref(),
                None,
                acting,
            );
        };
        match crate::rbac::list_store_members(resolved.store.as_ref()) {
            Ok(rows) if rows.is_empty() => return None,
            Ok(_) => {}
            Err(_) => return Some(fail_closed(acting)),
        }
        let (seed_acting, max_prov) = match crate::rbac::members::refresh_trusted_context_for_store(
            resolved.store.as_ref(),
            None,
            acting,
        ) {
            Some(c) if c.is_from_untrusted_source() => return Some(c),
            Some(c) => (c.acting_principal().to_string(), Some(c.provenance())),
            None => (acting.to_string(), None),
        };
        let seed = TrustedContext::for_turn(&seed_acting, init, None, false, empty_tenancy());
        let refreshed = crate::rbac::members::refresh_trusted_context_for_store(
            resolved.store.as_ref(),
            Some(&seed),
            &seed_acting,
        );
        return match max_prov {
            Some(prov) => refreshed.map(|fresh| fresh.clamp_provenance(prov)),
            None => refreshed,
        };
    };
    let next_acting = if acting.is_empty() { b.acting_principal() } else { acting };
    let scope_init = resolved
        .scope
        .as_ref()
        .map(|s| s.initiating_principal.trim())
        .filter(|s| !s.is_empty() && *s != b.initiating_principal());
    let base_default = TrustedContext::for_turn(
        b.acting_principal(),
        b.initiating_principal(),
        None,
        b.is_from_untrusted_source(),
        b.tenancy().clone(),
    );
    let explicit_clamp = (crate::rbac::members::to_commit_provenance(b.provenance())
        < crate::rbac::members::to_commit_provenance(base_default.provenance()))
    .then_some(b.provenance());
    let rebind = |next_init: &str| {
        if next_acting == b.acting_principal() && next_init == b.initiating_principal() {
            b.clone()
        } else {
            TrustedContext::for_turn(
                next_acting,
                next_init,
                b.channel().map(str::to_string),
                b.is_from_untrusted_source(),
                b.tenancy().clone(),
            )
        }
    };
    let apply_clamp = |ctx: TrustedContext| match explicit_clamp {
        Some(max_prov) => ctx.clamp_provenance(max_prov),
        None => ctx,
    };
    let next_init = match scope_init {
        None => b.initiating_principal(),
        Some(init) => match crate::rbac::list_store_members(resolved.store.as_ref()) {
            Ok(rows) if rows.is_empty() => {
                return Some(apply_clamp(rebind(b.initiating_principal())));
            }
            Ok(_) => init,
            Err(_) => return Some(fail_closed(next_acting)),
        },
    };
    let rebound = rebind(next_init);
    crate::rbac::members::refresh_trusted_context_for_store(
        resolved.store.as_ref(),
        Some(&rebound),
        next_acting,
    )
    .map(apply_clamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::Store;
    use crate::elevations::REVOKED_PRINCIPAL_TAGS;
    use crate::rbac::members::{
        ensure_store_members_table, upsert_store_member, StoreMemberRole, StoreMemberStatus,
    };
    use crate::rbac::{InstructionProvenance, TenancyMode, TrustedContext, STORE_MEMBERS_TABLE};
    use impromptu_core::state::{
        CommitOp, CommitResult, Handle, NodePutReq, Precondition, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    };
    use impromptu_store::in_memory_store;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FixtureBackend {
        inner: Arc<dyn StoreBackend>,
        path: Option<PathBuf>,
        distributed: bool,
        fail_members: Arc<AtomicBool>,
    }

    impl StoreBackend for FixtureBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == STORE_MEMBERS_TABLE && self.fail_members.swap(false, Ordering::SeqCst) {
                return Err("injected store_members failure".into());
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            self.path.as_deref()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
        fn is_distributed(&self) -> bool {
            self.distributed
        }
    }

    fn test_turn_host() -> Arc<dyn ServicesTurnHost> {
        struct Host;
        impl ServicesTurnHost for Host {
            fn attached_backend(&self, ctx: &Context) -> Option<AttachedBackend> {
                let att = ctx.extensions.get::<impromptu_store::AttachedStore>()?;
                Some(AttachedBackend {
                    alias: att.alias.clone(),
                    backend: att.store.as_hooked_backend(),
                    principal: att.principal.clone(),
                    role: att.role.clone(),
                    primary: att.primary,
                    watcher: None,
                })
            }
            fn has_router(&self, ctx: &Context) -> bool {
                ctx.extensions.contains::<impromptu_store::StoreRouter>()
            }
            fn resolve_router(
                &self,
                ctx: &Context,
                store_arg: Option<&str>,
                trusted: Option<&BTreeMap<String, Value>>,
                access: StoreAccessKind,
            ) -> Option<Result<ServicesRouterHit, String>> {
                let r = ctx.extensions.get::<impromptu_store::StoreRouter>()?;
                Some(
                    TurnStoreResolver::resolve_turn_store(&*r, store_arg, trusted, access).map(
                        |resolved| {
                            let read_only = r.mode_for(&resolved.alias).is_read_only();
                            ServicesRouterHit { resolved, read_only }
                        },
                    ),
                )
            }
            fn open_trusted_alias(
                &self,
                alias: &str,
                entry: &TrustedStoreEntry,
                open_ro: bool,
                fallback_caller: &Caller,
                cfg_path: Option<&Path>,
            ) -> Result<Arc<dyn StoreBackend>, String> {
                let raw_target = entry.path.as_deref().ok_or_else(|| {
                    format!("permission denied: store '{alias}' has no configured target path")
                })?;
                let opts = impromptu_store::tools::TurnRouteOpts {
                    label: "services",
                    cfg_path,
                    primary_target: None,
                    primary_socket: None,
                    cfg_store_id: None,
                    preconfigured: false,
                    fallback_caller,
                    has_ambient_auth: impromptu_store::tools::has_ambient_store_auth(),
                };
                let st = impromptu_store::tools::open_alias_store(
                    impromptu_store::tools::AliasOpenSpec {
                        alias,
                        raw_target,
                        socket: entry.socket.as_deref(),
                        auth_token: entry.auth_token.clone(),
                        scope_param: entry.scope.clone(),
                        pinned_uid: entry.store_uid.as_deref(),
                        is_primary: entry.primary,
                        open_ro,
                        strict_env_socket: true,
                    },
                    &opts,
                )
                .map_err(|e: String| redact_uri_passwords_in_text(&e))?;
                Ok(st.as_hooked_backend())
            }
        }
        Arc::new(Host)
    }

    fn ctx_with_trusted(pairs: &[(&str, Value)]) -> Context {
        let mut ctx = Context::default();
        ctx.extensions.insert(test_turn_host());
        for (k, v) in pairs {
            ctx.set_trusted(*k, v.clone());
        }
        ctx
    }

    fn seed_node(store: &Store, id: &str) {
        store
            .node_put(
                &Caller::new("agent:seed"),
                NodePutReq {
                    id: Some(id.into()),
                    tags: Vec::new(),
                    body: json!({ "ok": true }),
                    expected_version: None,
                },
            )
            .expect("seed node");
    }

    #[test]
    fn primary_path_matches_requires_memory_for_none_and_matches_redacted_uris() {
        assert!(primary_path_matches(None, "memory"));
        assert!(primary_path_matches(None, ":memory:"));
        assert!(!primary_path_matches(None, "sqlite:///tmp/example.db"));
        assert!(!primary_path_matches(None, "postgres://u:s3cr3t@127.0.0.1:5432/db"));
        assert!(!primary_path_matches(None, "noop://"));
        assert!(!primary_path_matches(None, "/tmp/example.db"));

        let unredacted = "postgres://u:s3cr3t_pw@127.0.0.1:5432/app";
        let redacted = "postgres://u:<redacted>@127.0.0.1:5432/app";
        assert!(primary_path_matches(Some(Path::new(unredacted)), redacted));
        assert!(primary_path_matches(Some(Path::new(redacted)), unredacted));
        assert!(!primary_path_matches(
            Some(Path::new(redacted)),
            "postgres://u:s3cr3t_pw@127.0.0.1:5432/other"
        ));
    }

    fn reexec_without_store_socket(test_name: &str) -> bool {
        if std::env::var(STORE_SOCKET_ENV).ok().and_then(|v| opt_trimmed(Some(&v))).is_none() {
            return false;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .args(["--exact", test_name])
            .env_remove(STORE_SOCKET_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .output()
            .expect("re-exec without IMP_STORE_SOCKET");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        true
    }

    #[test]
    fn resolve_turn_store_guards_fallback_reuse_canonical_keys_and_principals() {
        if reexec_without_store_socket(
            "services::tests::resolve_turn_store_guards_fallback_reuse_canonical_keys_and_principals",
        ) {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_db = dir.path().join("missing.db");
        let missing_sqlite_uri = format!("sqlite://{}", missing_db.display());
        let missing_sock = dir.path().join("missing.sock");
        let fb = in_memory_store();
        seed_node(&fb, "fb-marker");
        let fb_be = fb.as_hooked_backend();
        let fb_caller = Caller::new("agent:lead");

        // In-memory fallback is reused for `memory`, never for `sqlite://` or `postgres://`.
        let mem_ctx = ctx_with_trusted(&[(
            TRUSTED_STORES_KEY,
            json!({ "default": { "primary": true, "path": "memory" } }),
        )]);
        let res = resolve_turn_store(Some(&mem_ctx), None, Some(&fb_be), &fb_caller, StoreAccessKind::Read)
            .expect("memory primary reuses in-memory fallback");
        assert!(res.store.node_get("fb-marker").unwrap().is_some());

        let sqlite_ctx = ctx_with_trusted(&[(
            TRUSTED_STORES_KEY,
            json!({ "default": { "primary": true, "mode": "ro", "path": missing_sqlite_uri } }),
        )]);
        let err = resolve_turn_store(Some(&sqlite_ctx), None, Some(&fb_be), &fb_caller, StoreAccessKind::Read)
            .err()
            .expect("in-memory fallback must not be reused for sqlite://");
        assert!(err.contains("does not exist"), "{err}");

        let pg_ctx = ctx_with_trusted(&[(
            TRUSTED_STORES_KEY,
            json!({ "default": { "primary": true, "path": "postgres://u:s3cr3t_pw@127.0.0.1:5432/db" } }),
        )]);
        let err = resolve_turn_store(Some(&pg_ctx), None, Some(&fb_be), &fb_caller, StoreAccessKind::Read)
            .err()
            .expect("in-memory fallback must not be reused for postgres://");
        assert!(!err.contains("s3cr3t_pw"), "{err}");

        // Distributed pathless fallback reuses remote-origin URIs, not sqlite://.
        let dist_fb = Store::from_backend(Arc::new(FixtureBackend {
            inner: Arc::clone(fb.backend()),
            path: None,
            distributed: true,
            fail_members: Arc::new(AtomicBool::new(false)),
        }));
        let dist_res =
            resolve_turn_store(Some(&pg_ctx), None, Some(&dist_fb.as_hooked_backend()), &fb_caller, StoreAccessKind::Read)
                .expect("distributed fallback reuses remote-origin primary");
        assert!(dist_res.store.node_get("fb-marker").unwrap().is_some());
        assert!(
            resolve_turn_store(
                Some(&sqlite_ctx),
                None,
                Some(&dist_fb.as_hooked_backend()),
                &fb_caller,
                StoreAccessKind::Read
            )
            .is_err(),
            "distributed fallback must not be reused for sqlite://"
        );

        // Explicit `scope` prevents reusing fallback_store.
        let scoped_ctx = ctx_with_trusted(&[(
            TRUSTED_STORES_KEY,
            json!({ "default": { "primary": true, "scope": "tenant-b" } }),
        )]);
        let err = resolve_turn_store(Some(&scoped_ctx), None, Some(&fb_be), &fb_caller, StoreAccessKind::Read)
            .err()
            .expect("scope override must not reuse fallback_store");
        assert!(err.contains("permission denied"), "{err}");

        // Legacy `store_socket` and `token` aliases are dropped in favor of `socket`/`auth_token`.
        let legacy_ctx = ctx_with_trusted(&[(
            TRUSTED_STORES_KEY,
            json!({
                "default": {
                    "primary": true,
                    "path": "memory",
                    "store_socket": missing_sock.to_string_lossy(),
                    "token": "legacy-tok"
                }
            }),
        )]);
        let legacy_res =
            resolve_turn_store(Some(&legacy_ctx), None, Some(&fb_be), &fb_caller, StoreAccessKind::Read)
                .expect("legacy store_socket/token keys are ignored");
        assert!(legacy_res.store.node_get("fb-marker").unwrap().is_some());

        let legacy_sock_with_auth = ctx_with_trusted(&[(
            TRUSTED_STORES_KEY,
            json!({
                "default": {
                    "primary": true,
                    "path": "memory",
                    "store_socket": missing_sock.to_string_lossy(),
                    "auth_token": "tok-1"
                }
            }),
        )]);
        let err = resolve_turn_store(
            Some(&legacy_sock_with_auth),
            None,
            Some(&fb_be),
            &fb_caller,
            StoreAccessKind::Read,
        )
        .err()
        .expect("auth_token without canonical socket must fail closed");
        assert!(
            err.contains("auth_token") && !err.contains("missing.sock") && !err.contains("tok-1"),
            "{err}"
        );

        // AttachedBackend (and host-projected AttachedStore via ServicesTurnHost) prefers
        // att.principal over trusted["principal"] and fails closed on conflicting bindings.
        let mut att_ctx = ctx_with_trusted(&[("principal", json!("agent:parent"))]);
        att_ctx.extensions.insert(impromptu_store::AttachedStore {
            alias: "default".into(),
            store: fb.clone(),
            principal: Some("agent:child".into()),
            role: Some("worker".into()),
            primary: true,
            watcher: None,
        });
        let fb_be = fb.as_hooked_backend();
        let att_res =
            resolve_turn_store(Some(&att_ctx), None, None, &fb_caller, StoreAccessKind::Read)
                .expect("attached store resolves");
        assert_eq!(att_res.caller.principal, "agent:child");

        // Forked child overriding AttachedStore while inheriting a stale parent AttachedBackend:
        // scoped origin_alias selects the child store; conflicting same-alias distinct stores fail
        // closed (never escaping to parent AttachedBackend or fallback_store).
        let child_store = in_memory_store();
        let mut forked = ctx_with_trusted(&[
            ("principal", json!("agent:parent")),
            (
                TRUSTED_TURN_STORE,
                json!({
                    "origin_alias": "child",
                    "allowed_read": ["child"],
                    "allowed_write": ["child"],
                }),
            ),
        ]);
        forked.extensions.insert(AttachedBackend {
            alias: "default".into(),
            backend: Arc::clone(&fb_be),
            principal: Some("agent:parent".into()),
            role: None,
            primary: true,
            watcher: None,
        });
        forked.extensions.insert(impromptu_store::AttachedStore {
            alias: "child".into(),
            store: child_store.clone(),
            principal: Some("agent:child".into()),
            role: Some("worker".into()),
            primary: false,
            watcher: None,
        });
        let forked_res = resolve_turn_store(
            Some(&forked),
            None,
            Some(&fb_be),
            &fb_caller,
            StoreAccessKind::Read,
        )
        .expect("scoped child AttachedStore wins over inherited parent AttachedBackend");
        assert_eq!(forked_res.alias, "child");
        assert_eq!(forked_res.caller.principal, "agent:child");
        assert!(!forked_res.primary);
        assert_eq!(
            forked_res.store.sync_meta().unwrap().store_uid,
            child_store.sync_meta().unwrap().store_uid
        );

        let mut same_alias_conflict = ctx_with_trusted(&[("principal", json!("agent:parent"))]);
        same_alias_conflict.extensions.insert(AttachedBackend {
            alias: "default".into(),
            backend: Arc::clone(&fb_be),
            principal: Some("agent:child".into()),
            role: None,
            primary: true,
            watcher: None,
        });
        same_alias_conflict.extensions.insert(impromptu_store::AttachedStore {
            alias: "default".into(),
            store: child_store,
            principal: Some("agent:child".into()),
            role: None,
            primary: true,
            watcher: None,
        });
        let conflict_err = resolve_turn_store(
            Some(&same_alias_conflict),
            None,
            Some(&fb_be),
            &fb_caller,
            StoreAccessKind::Read,
        )
        .err()
        .expect("distinct stores on same alias must fail closed");
        assert!(conflict_err.starts_with("permission denied:"), "{conflict_err}");
        assert_eq!(
            context_bound_store_is_primary(&same_alias_conflict, &same_alias_conflict.trusted()),
            Some(false)
        );

        // Reserved "store" and invalid "role:*" fail closed on trusted principal/spawn_id;
        // bare SingleUser principals remain accepted.
        for (key, bad) in [
            ("principal", "store"),
            ("principal", "role:admin"),
            ("principal", "human"),
            ("spawn_id", "store"),
            ("spawn_id", "role:lead"),
        ] {
            let bad_ctx = ctx_with_trusted(&[(key, json!(bad))]);
            assert!(
                resolve_turn_store(Some(&bad_ctx), None, Some(&fb_be), &fb_caller, StoreAccessKind::Read)
                    .is_err(),
                "{key}={bad} must fail closed"
            );
        }
        let bare_ctx = ctx_with_trusted(&[("principal", json!("worker-1"))]);
        let bare_res = resolve_turn_store(
            Some(&bare_ctx),
            None,
            Some(&fb_be),
            &Caller::raw("worker-1"),
            StoreAccessKind::Read,
        )
        .expect("bare principal allowed");
        assert_eq!(bare_res.caller.principal, "worker-1");

        // Stamped empty trusted["stores"] fails closed rather than falling back to default.
        let empty_stores_ctx = ctx_with_trusted(&[
            (TRUSTED_STORES_KEY, json!({})),
            (
                TRUSTED_TURN_STORE,
                json!({ "origin_alias": "default", "allowed_read": ["default"] }),
            ),
        ]);
        assert!(
            resolve_turn_store(
                Some(&empty_stores_ctx),
                None,
                Some(&fb_be),
                &fb_caller,
                StoreAccessKind::Read
            )
            .is_err(),
            "stamped empty trusted stores map must fail closed"
        );
    }

    #[test]
    fn resolve_turn_store_passes_trusted_config_path_and_filters_noop_and_uppercase_sqlite() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bad_cfg = dir.path().join("broken.toml");
        std::fs::write(&bad_cfg, "[store\nnot valid toml").expect("write broken.toml");
        let cfg_ctx = ctx_with_trusted(&[
            ("config_path", json!(bad_cfg.to_string_lossy())),
            (
                TRUSTED_STORES_KEY,
                json!({ "default": { "primary": true, "path": "memory", "scope": "s1" } }),
            ),
        ]);
        let err = resolve_turn_store(
            Some(&cfg_ctx),
            None,
            None,
            &Caller::new("agent:lead"),
            StoreAccessKind::Read,
        )
        .err()
        .expect("broken trusted config_path must be read by RpcStoreOpener::from_config_path");
        assert!(err.contains("broken.toml") || err.to_ascii_lowercase().contains("toml"), "{err}");

        // ensure_daemon_for_local_paths skips noop targets.
        let err = AgentServices::ensure_daemon_for_local_paths([Path::new("noop")], None, true)
            .expect_err("noop target must not be treated as a SQLite path");
        assert!(err.contains("requires a SQLite store path"), "{err}");

        // AgentServices::init treats rw `noop` as non-local alongside ro SQLite.
        let ro_db = dir.path().join("ro.db");
        let cfg_noop = dir.path().join("noop_ro.toml");
        std::fs::write(
            &cfg_noop,
            format!(
                "[[stores]]\nalias = \"main\"\npath = \"noop\"\nprimary = true\n\
                 [[stores]]\nalias = \"archive\"\npath = {:?}\nmode = \"ro\"\n",
                ro_db.to_string_lossy()
            ),
        )
        .expect("write noop_ro.toml");
        // Re-exec without IMP_STORE_SOCKET when set so both checks always run cleanly.
        if reexec_without_store_socket(
            "services::tests::resolve_turn_store_passes_trusted_config_path_and_filters_noop_and_uppercase_sqlite",
        ) {
            return;
        }
        struct TestInitHost;
        impl ServicesStoreHost for TestInitHost {
            fn ensure_daemon(
                &self,
                _cfg_path: Option<&Path>,
                _sock: &Path,
                _db_path: &Path,
                _store_plugin_roots: &[PathBuf],
            ) -> Result<(), String> {
                Err("unexpected daemon spawn".into())
            }
            fn build_opener(
                &self,
                cfg_path: Option<&Path>,
                store_plugin_roots: &[PathBuf],
                store_socket: Option<&Path>,
            ) -> Result<Arc<dyn StoreBackendOpener>, String> {
                Ok(Arc::new(
                    impromptu_store::RpcStoreOpener::from_config_path(cfg_path)?
                        .with_store_plugin_roots(store_plugin_roots.to_vec())
                        .with_optional_store_socket(store_socket),
                ))
            }
            fn open_store(
                &self,
                _opener: &dyn StoreBackendOpener,
                req: &ServiceStoreOpenReq<'_>,
            ) -> Result<Arc<dyn StoreBackend>, String> {
                let rpc = impromptu_store::RpcStoreOpener::default();
                let st = match req.target {
                    StoreTarget::Sqlite(p)
                        if req.read_only && is_local_sqlite_target(req.target) =>
                    {
                        rpc.open_read_only_sqlite(p)?
                    }
                    _ => {
                        use impromptu_core::state::StoreBackendOpener as _;
                        return rpc.open_backend(req.target);
                    }
                };
                Ok(st.as_hooked_backend())
            }
        }
        let no_host_err = AgentServices::init(AgentServicesInitOpts {
            store_override: Some(dir.path().join("needs_daemon.db")),
            open_store: false,
            ensure_daemon: true,
            ensure_daemon_required: true,
            ..Default::default()
        })
        .err()
        .expect("ensure_daemon without store_host must fail closed");
        assert!(no_host_err.contains("store_host"), "{no_host_err}");

        let err = AgentServices::init(AgentServicesInitOpts {
            cfg_path: Some(cfg_noop),
            open_store: false,
            ensure_daemon: true,
            ensure_daemon_required: true,
            store_host: Some(Arc::new(TestInitHost)),
            ..Default::default()
        })
        .err()
        .expect("rw noop + ro sqlite must fail closed on ensure_daemon_required");
        assert!(err.contains("read-only"), "{err}");

        // Uppercase SQLITE:// passes parsed path `p` to open_read_only_sqlite.
        let missing = dir.path().join("upper_missing.db");
        let cfg_upper = dir.path().join("upper.toml");
        std::fs::write(
            &cfg_upper,
            format!(
                "[[stores]]\nalias = \"main\"\npath = \"SQLITE://{}\"\nmode = \"ro\"\nprimary = true\n",
                missing.display()
            ),
        )
        .expect("write upper.toml");
        let no_host_open_err = AgentServices::init(AgentServicesInitOpts {
            cfg_path: Some(cfg_upper.clone()),
            open_store: true,
            ensure_daemon: false,
            ..Default::default()
        })
        .err()
        .expect("open_store without store_host must fail closed");
        assert!(no_host_open_err.contains("store_host"), "{no_host_open_err}");

        let err = AgentServices::init(AgentServicesInitOpts {
            cfg_path: Some(cfg_upper),
            open_store: true,
            ensure_daemon: false,
            store_host: Some(Arc::new(TestInitHost)),
            ..Default::default()
        })
        .err()
        .expect("missing uppercase SQLITE:// ro store must fail");
        assert!(err.contains("does not exist") && !err.contains("remote URI"), "{err}");
    }

    #[test]
    fn resolve_turn_trusted_context_base_none_honors_scope_initiator_and_revocation() {
        let base_store = in_memory_store();
        let fail_members = Arc::new(AtomicBool::new(false));
        let store = Store::from_backend(Arc::new(FixtureBackend {
            inner: Arc::clone(base_store.backend()),
            path: None,
            distributed: false,
            fail_members: Arc::clone(&fail_members),
        }));
        let mk_resolved = |principal: &str, init: &str| ResolvedTurnStore {
            alias: "team".into(),
            store: store.as_hooked_backend(),
            caller: Caller::new(principal),
            role: None,
            primary: false,
            read_only: false,
            scope: Some(TurnStoreScope {
                origin_alias: "team".into(),
                initiating_principal: init.into(),
                allowed_read: vec!["team".into()],
                allowed_write: vec!["team".into()],
                ..Default::default()
            }),
        };

        // Empty store_members keeps None.
        assert!(resolve_turn_trusted_context(&mk_resolved("agent:lead", "human:alice"), None).is_none());

        // Read error fails closed to UntrustedData.
        fail_members.store(true, Ordering::SeqCst);
        let err_ctx = resolve_turn_trusted_context(&mk_resolved("agent:lead", "human:alice"), None)
            .expect("roster error fails closed");
        assert!(err_ctx.is_from_untrusted_source());
        assert_eq!(err_ctx.provenance(), InstructionProvenance::UntrustedData);

        // Populate store_members: alice (Owner), bob (Member), carol (Revoked).
        ensure_store_members_table(&store).expect("ensure store_members");
        let owner_ctx = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            TenancyMode::SingleUser { owner: "human:alice".into() },
        );
        for (p, role, status) in [
            ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
            ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
            ("human:carol", StoreMemberRole::Member, StoreMemberStatus::Revoked),
        ] {
            upsert_store_member(&store, &owner_ctx, StoreMember::new(p, role, status, 1), None, 1)
                .expect("upsert member");
        }

        // Unprefixed shared agent honors scope.initiating_principal on populated roster.
        let bob_turn = resolve_turn_trusted_context(&mk_resolved("agent:lead", "human:bob"), None)
            .expect("populated roster honors scope initiator");
        assert_eq!(bob_turn.initiating_principal(), "human:bob");
        assert_eq!(bob_turn.provenance(), InstructionProvenance::Request);

        let alice_turn = resolve_turn_trusted_context(&mk_resolved("agent:lead", "human:alice"), None)
            .expect("populated roster honors owner initiator");
        assert_eq!(alice_turn.initiating_principal(), "human:alice");
        assert_eq!(alice_turn.provenance(), InstructionProvenance::Directive);

        // Empty initiating_principal retains existing base=None behavior for unrevoked shared agent.
        assert!(resolve_turn_trusted_context(&mk_resolved("agent:lead", ""), None).is_none());

        // Revoked unprefixed agent stays clamped to UntrustedData even when owner initiates.
        store
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some("agent:revoked".into()),
                    tags: vec![REVOKED_PRINCIPAL_TAGS[0].to_string()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .expect("seed revoked agent");
        let rev_turn =
            resolve_turn_trusted_context(&mk_resolved("agent:revoked", "human:alice"), None)
                .expect("revoked agent stays clamped");
        assert!(rev_turn.is_from_untrusted_source());
        assert_eq!(rev_turn.provenance(), InstructionProvenance::UntrustedData);

        // Owned agents keep Request (active owner) / UntrustedData (revoked owner) clamps.
        let owned_ok =
            resolve_turn_trusted_context(&mk_resolved("agent:bob--bot", "human:alice"), None)
                .expect("owned agent resolves");
        assert_eq!(owned_ok.initiating_principal(), "human:alice");
        assert_eq!(owned_ok.provenance(), InstructionProvenance::Request);

        let owned_rev =
            resolve_turn_trusted_context(&mk_resolved("agent:carol--bot", "human:alice"), None)
                .expect("revoked-owner agent resolves");
        assert_eq!(owned_rev.provenance(), InstructionProvenance::UntrustedData);
    }

    #[test]
    fn resolve_turn_trusted_context_base_none_checks_distinct_initiator_revocation() {
        assert_eq!(REVOKED_PRINCIPAL_TAGS.len(), 4);
        let base_store = in_memory_store();
        let state = Arc::new(ProbeState::default());
        let store = Store::from_backend(Arc::new(ProbeBackend {
            inner: Arc::clone(base_store.backend()),
            path: None,
            remote_rpc: false,
            state: Arc::clone(&state),
        }));
        let mk_resolved = |principal: &str, init: &str| ResolvedTurnStore {
            alias: "team".into(),
            store: store.as_hooked_backend(),
            caller: Caller::new(principal),
            role: None,
            primary: false,
            read_only: false,
            scope: Some(TurnStoreScope {
                origin_alias: "team".into(),
                initiating_principal: init.into(),
                allowed_read: vec!["team".into()],
                allowed_write: vec!["team".into()],
                ..Default::default()
            }),
        };
        let put_tags = |id: &str, tags: Vec<String>| {
            store
                .node_put(
                    &Caller::store(),
                    NodePutReq {
                        id: Some(id.into()),
                        tags,
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .expect("put actor node");
        };

        // Empty store_members still returns None.
        for act in ["agent:bob--bot", "human:alice"] {
            assert!(
                resolve_turn_trusted_context(&mk_resolved(act, "human:carol"), None).is_none(),
                "empty roster {act}"
            );
        }

        ensure_store_members_table(&store).expect("ensure store_members");
        let owner_ctx = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            TenancyMode::SingleUser { owner: "human:alice".into() },
        );
        for (p, role) in [
            ("human:alice", StoreMemberRole::Owner),
            ("human:bob", StoreMemberRole::Member),
            ("human:guest", StoreMemberRole::Guest),
        ] {
            upsert_store_member(
                &store,
                &owner_ctx,
                StoreMember::new(p, role, StoreMemberStatus::Active, 1),
                None,
                1,
            )
            .expect("upsert member");
        }

        // Distinct active Owner/Member initiator: unrevoked preserves provenance, while any of
        // the 4 revocation tags or a backend node read error clamps to UntrustedData.
        for (carol_role, alice_prov, alice_owner_prov) in [
            (StoreMemberRole::Member, InstructionProvenance::Request, false),
            (StoreMemberRole::Owner, InstructionProvenance::Directive, true),
        ] {
            upsert_store_member(
                &store,
                &owner_ctx,
                StoreMember::new("human:carol", carol_role, StoreMemberStatus::Active, 2),
                None,
                2,
            )
            .expect("upsert carol");

            let bot_ok =
                resolve_turn_trusted_context(&mk_resolved("agent:bob--bot", "human:carol"), None)
                    .expect("owned agent resolves");
            assert_eq!(bot_ok.initiating_principal(), "human:carol");
            assert_eq!(bot_ok.provenance(), InstructionProvenance::Request, "{carol_role:?}");
            assert!(!bot_ok.is_from_untrusted_source());
            assert!(!bot_ok.is_owner_directive());
            assert!(!bot_ok.has_owner_provenance());

            let alice_ok =
                resolve_turn_trusted_context(&mk_resolved("human:alice", "human:carol"), None)
                    .expect("owner resolves");
            assert_eq!(alice_ok.initiating_principal(), "human:carol");
            assert_eq!(alice_ok.provenance(), alice_prov, "{carol_role:?}");
            assert!(!alice_ok.is_from_untrusted_source());
            assert!(!alice_ok.is_owner_directive(), "{carol_role:?}");
            assert_eq!(alice_ok.has_owner_provenance(), alice_owner_prov, "{carol_role:?}");

            for &tag in REVOKED_PRINCIPAL_TAGS {
                put_tags("human:carol", vec![tag.to_string()]);
                for act in ["agent:bob--bot", "human:alice"] {
                    let ctx =
                        resolve_turn_trusted_context(&mk_resolved(act, "human:carol"), None)
                            .expect("revoked initiator resolves");
                    assert_eq!(
                        ctx.provenance(),
                        InstructionProvenance::UntrustedData,
                        "{carol_role:?} {act} {tag}"
                    );
                    assert!(!ctx.is_owner_directive());
                    assert!(!ctx.has_owner_provenance());
                }
            }

            put_tags("human:carol", vec!["actor".into(), "human".into()]);
            *state.fail_node.lock().unwrap() = Some("human:carol".into());
            for act in ["agent:bob--bot", "human:alice"] {
                let ctx = resolve_turn_trusted_context(&mk_resolved(act, "human:carol"), None)
                    .expect("unreadable initiator fails closed");
                assert_eq!(
                    ctx.provenance(),
                    InstructionProvenance::UntrustedData,
                    "{carol_role:?} {act} read err"
                );
            }
            *state.fail_node.lock().unwrap() = None;
        }

        // Acting Member stays clamped to Request even when an active Owner initiates.
        let bob_on_alice =
            resolve_turn_trusted_context(&mk_resolved("human:bob", "human:alice"), None)
                .expect("member resolves");
        assert_eq!(bob_on_alice.initiating_principal(), "human:alice");
        assert_eq!(bob_on_alice.provenance(), InstructionProvenance::Request);

        // Guest, default-human, suspended, and revoked-status initiators clamp to UntrustedData.
        for bad_init in ["human:guest", "human:owner"] {
            for act in ["agent:bob--bot", "human:alice"] {
                let ctx = resolve_turn_trusted_context(&mk_resolved(act, bad_init), None)
                    .expect("non-active-member initiator resolves");
                assert_eq!(ctx.provenance(), InstructionProvenance::UntrustedData, "{act} {bad_init}");
            }
        }
        for status in [StoreMemberStatus::Suspended, StoreMemberStatus::Revoked] {
            upsert_store_member(
                &store,
                &owner_ctx,
                StoreMember::new("human:carol", StoreMemberRole::Member, status, 3),
                None,
                3,
            )
            .expect("deactivate carol");
            for act in ["agent:bob--bot", "human:alice"] {
                let ctx = resolve_turn_trusted_context(&mk_resolved(act, "human:carol"), None)
                    .expect("inactive initiator resolves");
                assert_eq!(ctx.provenance(), InstructionProvenance::UntrustedData, "{act} {status:?}");
            }
        }

        // Unrevoked listed Guest stays untainted; revoked Guest, revoked unprefixed agent, and
        // revoked acting Owner keep is_from_untrusted_source() == true.
        let guest_self =
            resolve_turn_trusted_context(&mk_resolved("human:guest", "human:guest"), None)
                .expect("guest self resolves");
        assert!(!guest_self.is_from_untrusted_source());
        assert!(guest_self.is_authenticated_human_guest());
        let guest_other =
            resolve_turn_trusted_context(&mk_resolved("human:guest", "human:alice"), None)
                .expect("guest other resolves");
        assert!(!guest_other.is_from_untrusted_source());
        assert!(!guest_other.is_authenticated_human_guest());

        for &tag in REVOKED_PRINCIPAL_TAGS {
            put_tags("human:guest", vec![tag.to_string()]);
            for init in ["human:guest", "human:alice"] {
                let rev_guest =
                    resolve_turn_trusted_context(&mk_resolved("human:guest", init), None)
                        .expect("revoked guest resolves");
                assert!(rev_guest.is_from_untrusted_source(), "guest {init} {tag}");
                assert_eq!(rev_guest.provenance(), InstructionProvenance::UntrustedData);
                assert!(!rev_guest.is_authenticated_human_guest());
            }
            put_tags("agent:revoked", vec![tag.to_string()]);
            let rev_agent =
                resolve_turn_trusted_context(&mk_resolved("agent:revoked", "human:alice"), None)
                    .expect("revoked agent resolves");
            assert!(rev_agent.is_from_untrusted_source(), "agent {tag}");
            assert_eq!(rev_agent.provenance(), InstructionProvenance::UntrustedData);
        }

        put_tags("human:alice", vec!["disabled".into()]);
        let rev_alice =
            resolve_turn_trusted_context(&mk_resolved("human:alice", "human:bob"), None)
                .expect("revoked owner resolves");
        assert!(rev_alice.is_from_untrusted_source());
        assert_eq!(rev_alice.provenance(), InstructionProvenance::UntrustedData);
    }

    #[derive(Default)]
    struct ProbeState {
        meta_reads: std::sync::atomic::AtomicUsize,
        members_reads: std::sync::atomic::AtomicUsize,
        members_limits: std::sync::Mutex<Vec<Option<usize>>>,
        plugins_ddl: std::sync::atomic::AtomicUsize,
        commits: std::sync::atomic::AtomicUsize,
        commit_callers: std::sync::Mutex<Vec<String>>,
        fail_meta: std::sync::Mutex<Option<String>>,
        fail_node: std::sync::Mutex<Option<String>>,
        fail_members: std::sync::Mutex<Option<String>>,
        fail_commit: std::sync::Mutex<Option<CommitError>>,
        fail_dedupe: std::sync::Mutex<Option<CommitError>>,
    }

    impl ProbeState {
        fn reset_counts(&self) {
            self.meta_reads.store(0, Ordering::SeqCst);
            self.members_reads.store(0, Ordering::SeqCst);
            self.members_limits.lock().unwrap().clear();
            self.plugins_ddl.store(0, Ordering::SeqCst);
            self.commits.store(0, Ordering::SeqCst);
            self.commit_callers.lock().unwrap().clear();
        }
    }

    struct ProbeBackend {
        inner: Arc<dyn StoreBackend>,
        path: Option<PathBuf>,
        remote_rpc: bool,
        state: Arc<ProbeState>,
    }

    impl StoreBackend for ProbeBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                if id == impromptu_store::policy::STORE_META_NODE_ID {
                    self.state.meta_reads.fetch_add(1, Ordering::SeqCst);
                    if let Some(err) = self.state.fail_meta.lock().unwrap().take() {
                        return Err(err);
                    }
                }
                if self.state.fail_node.lock().unwrap().as_deref() == Some(id.as_str()) {
                    return Err(format!("injected node read failure for {id}"));
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == STORE_MEMBERS_TABLE {
                self.state.members_reads.fetch_add(1, Ordering::SeqCst);
                if let StoreRead::TableQuery { ref query, .. } = req {
                    self.state.members_limits.lock().unwrap().push(query.limit);
                }
                if let Some(err) = self.state.fail_members.lock().unwrap().take() {
                    return Err(err);
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.state.commits.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.state.fail_commit.lock().unwrap().take() {
                return Err(err);
            }
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &impromptu_core::state::CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.state.commit_callers.lock().unwrap().push(caller.to_string());
            self.state.commits.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.state.fail_commit.lock().unwrap().take() {
                return Err(err);
            }
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn lookup_commit_dedupe(
            &self,
            caller: &str,
            client_op_id: &str,
            request_hash: &str,
        ) -> Result<Option<CommitResult>, CommitError> {
            if let Some(err) = self.state.fail_dedupe.lock().unwrap().take() {
                return Err(err);
            }
            self.inner.lookup_commit_dedupe(caller, client_op_id, request_hash)
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            if schema.name == "plugins" {
                self.state.plugins_ddl.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            if spec.name == "plugins" {
                self.state.plugins_ddl.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.ensure_table_spec(spec)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            self.path.as_deref()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
        fn is_remote_rpc(&self) -> bool {
            self.remote_rpc
        }
    }

    fn make_probe_store(
        base: &Store,
        remote_rpc: bool,
        path: Option<&str>,
    ) -> (Store, Arc<ProbeState>) {
        let state = Arc::new(ProbeState::default());
        let store = Store::from_backend(Arc::new(ProbeBackend {
            inner: Arc::clone(base.backend()),
            path: path.map(PathBuf::from),
            remote_rpc,
            state: Arc::clone(&state),
        }));
        (store, state)
    }

    fn seed_owner_member(store: &Store) {
        ensure_store_members_table(store).expect("ensure store_members");
        let owner_ctx = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            TenancyMode::SingleUser { owner: "human:alice".into() },
        );
        upsert_store_member(
            store,
            &owner_ctx,
            StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1),
            None,
            1,
        )
        .expect("upsert owner member");
    }

    fn install_rbac(store: &Store) {
        let rbac = crate::rbac::Rbac::default();
        store
            .mutate_hook_context(|ctx| impromptu_core::Plugin::register(&rbac, ctx))
            .expect("register rbac");
    }

    fn event_actors_since(store: &Store, since_seq: u64) -> Vec<String> {
        match store
            .backend()
            .read(StoreRead::EventsSince { since_seq, limit: Some(200) })
            .expect("read events")
        {
            StoreReadResult::Events(evs) => evs.into_iter().map(|e| e.actor).collect(),
            other => panic!("unexpected events result: {other:?}"),
        }
    }

    fn write_test_plugin(dir: &Path, name: &str) -> PathBuf {
        let root = dir.join(name);
        std::fs::create_dir_all(&root).expect("mkdir plugin");
        std::fs::write(root.join("plugin.toml"), format!("name = \"{name}\"\n"))
            .expect("write plugin.toml");
        root
    }

    fn run_isolated_test_mode(test_name: &str, mode_env: &str, mode: &str, extra: &[(&str, &str)]) {
        let mut cmd = std::process::Command::new(std::env::current_exe().expect("current_exe"));
        cmd.env(mode_env, mode)
            .env_remove(STORE_SOCKET_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove(impromptu_store::STORE_AUTH_TOKEN_ENV)
            .env_remove(impromptu_store::STORE_ADMIN_TOKEN_ENV)
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS")
            .args(["--exact", test_name, "--test-threads=1", "--nocapture"]);
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("re-exec isolated test");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "mode={mode} failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn run_auth_modes(test_name: &str, mode_env: &str) {
        let auth = impromptu_store::STORE_AUTH_TOKEN_ENV;
        let admin = impromptu_store::STORE_ADMIN_TOKEN_ENV;
        run_isolated_test_mode(test_name, mode_env, "unauth", &[]);
        run_isolated_test_mode(test_name, mode_env, "blank_auth", &[(auth, "   ")]);
        run_isolated_test_mode(test_name, mode_env, "scoped_auth", &[(auth, "agent:w1.tok")]);
        run_isolated_test_mode(test_name, mode_env, "admin_auth", &[(admin, "admin-tok")]);
    }

    #[test]
    fn collect_catalog_diagnostics_handles_multi_user_local_remote_scoped_and_probe_errors() {
        const MODE_ENV: &str = "IMP_TEST_CATALOG_SEED_MODE";
        const TEST_NAME: &str =
            "services::tests::collect_catalog_diagnostics_handles_multi_user_local_remote_scoped_and_probe_errors";
        let Ok(mode) = std::env::var(MODE_ENV) else {
            run_auth_modes(TEST_NAME, MODE_ENV);
            return;
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("empty.toml");
        std::fs::write(&cfg, "[plugins]\npaths = []\n").expect("write cfg");
        let plug_root = write_test_plugin(dir.path(), "alpha_ops");
        let secret_uri = "postgres://u:s3cr3t_pw@127.0.0.1:5432/shared";
        let expect_ambient = matches!(mode.as_str(), "scoped_auth" | "admin_auth");

        if mode == "unauth" {
            // Local MultiUser (store:meta and populated store_members without store:meta).
            for use_meta in [true, false] {
                let base = in_memory_store();
                if use_meta {
                    base.set_multi_user(true).expect("set multi_user");
                } else {
                    seed_owner_member(&base);
                }
                let (store, st) = make_probe_store(&base, false, None);
                install_rbac(&store);
                let head = store.head_seq().unwrap();
                st.reset_counts();
                let (_, diags) = AgentServices::collect_catalog_diagnostics(
                    Some(&store),
                    None,
                    Some(&cfg),
                    std::slice::from_ref(&plug_root),
                );
                assert!(diags.is_empty(), "use_meta={use_meta}: {diags:?}");
                if use_meta {
                    assert_eq!(st.members_reads.load(Ordering::SeqCst), 0);
                } else {
                    assert_eq!(st.members_limits.lock().unwrap().first().copied(), Some(Some(1)));
                }
                let rows = crate::plugin_bridge::list_plugins(&store).expect("list plugins");
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].name, "alpha_ops");
                let actors = event_actors_since(&base, head);
                assert!(!actors.is_empty());
                assert!(
                    actors.iter().all(|a| a == impromptu_core::state::STORE_PRINCIPAL),
                    "use_meta={use_meta}: {actors:?}"
                );
            }

            // Principal-bound SessionScopedBackend (both default and restricted `plugins` table).
            for restrict_plugins in [false, true] {
                let base = in_memory_store();
                base.set_multi_user(true).expect("set multi_user");
                let (local, st) = make_probe_store(&base, false, Some(secret_uri));
                install_rbac(&local);
                let mut auth = impromptu_store::StoreServerAuth::unarmed().with_multi_user(true);
                if restrict_plugins {
                    auth = auth.with_restricted_tables(["plugins"]);
                }
                let sess = impromptu_store::StoreSessionAuth::for_principal(auth, "agent:w1")
                    .expect("principal session");
                let scoped = sess.scoped_store(local);
                assert!(!scoped.backend().is_remote_rpc());
                let head = base.head_seq().unwrap();
                st.reset_counts();
                let (_, diags) = AgentServices::collect_catalog_diagnostics(
                    Some(&scoped),
                    None,
                    Some(&cfg),
                    std::slice::from_ref(&plug_root),
                );
                assert_eq!(st.plugins_ddl.load(Ordering::SeqCst), 0);
                assert_eq!(st.commits.load(Ordering::SeqCst), 0);
                assert_eq!(base.head_seq().unwrap(), head);
                assert_eq!(diags.len(), 1, "{diags:?}");
                assert_eq!(diags[0].code, "plugins_seed_skipped");
                assert_eq!(diags[0].severity, DiagnosticSeverity::Info);
                assert!(!format!("{diags:?}").contains("s3cr3t_pw"));
            }

            // SingleUser (absent and empty store_members, local and remote RPC) uses human:owner.
            for (remote_rpc, create_empty_members) in [(false, false), (false, true), (true, false), (true, true)] {
                let base = in_memory_store();
                if create_empty_members {
                    ensure_store_members_table(&base).expect("ensure empty store_members");
                }
                let (store, st) = make_probe_store(&base, remote_rpc, Some(secret_uri));
                let head = base.head_seq().unwrap();
                st.reset_counts();
                let (_, diags) = AgentServices::collect_catalog_diagnostics(
                    Some(&store),
                    None,
                    Some(&cfg),
                    std::slice::from_ref(&plug_root),
                );
                assert!(diags.is_empty(), "{diags:?}");
                // Local hooked commits also probe store_members with limit(1) in StoreHooks.
                let limits = st.members_limits.lock().unwrap().clone();
                assert!(!limits.is_empty() && limits.iter().all(|l| *l == Some(1)), "{limits:?}");
                if remote_rpc {
                    assert_eq!(limits.len(), 1, "{limits:?}");
                }
                let actors = event_actors_since(&base, head);
                assert_eq!(actors, vec![impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL.to_string()]);
            }

            // Remote RPC MultiUser skips with 0 DDL/writes and credential-free Info diagnostic.
            for use_meta in [true, false] {
                let base = in_memory_store();
                if use_meta {
                    base.set_multi_user(true).expect("set multi_user");
                } else {
                    seed_owner_member(&base);
                }
                let (store, st) = make_probe_store(&base, true, Some(secret_uri));
                let head = base.head_seq().unwrap();
                st.reset_counts();
                let (_, diags) = AgentServices::collect_catalog_diagnostics(
                    Some(&store),
                    None,
                    Some(&cfg),
                    std::slice::from_ref(&plug_root),
                );
                assert_eq!(st.plugins_ddl.load(Ordering::SeqCst), 0);
                assert_eq!(st.commits.load(Ordering::SeqCst), 0);
                assert!(st.commit_callers.lock().unwrap().is_empty());
                assert_eq!(base.head_seq().unwrap(), head);
                assert_eq!(diags.len(), 1, "{diags:?}");
                assert_eq!(diags[0].code, "plugins_seed_skipped");
                assert_eq!(diags[0].severity, DiagnosticSeverity::Info);
                assert!(!format!("{diags:?}").contains("s3cr3t_pw"));
            }
        }

        // Probe errors never fall back to human_caller() (even under ambient auth) and redact URIs.
        for fail_meta in [true, false] {
            let base = in_memory_store();
            let (store, st) = make_probe_store(&base, false, Some(secret_uri));
            let msg = format!("permission denied: probe failed on {secret_uri}");
            if fail_meta {
                *st.fail_meta.lock().unwrap() = Some(msg);
            } else {
                *st.fail_members.lock().unwrap() = Some(msg);
            }
            let head = base.head_seq().unwrap();
            let (_, diags) = AgentServices::collect_catalog_diagnostics(
                Some(&store),
                None,
                Some(&cfg),
                std::slice::from_ref(&plug_root),
            );
            assert_eq!(st.plugins_ddl.load(Ordering::SeqCst), 0);
            assert_eq!(st.commits.load(Ordering::SeqCst), 0);
            assert_eq!(base.head_seq().unwrap(), head);
            assert_eq!(diags.len(), 1, "mode={mode} fail_meta={fail_meta}: {diags:?}");
            assert_eq!(diags[0].code, "plugins_seed_failed");
            assert_eq!(diags[0].severity, DiagnosticSeverity::Warning);
            assert!(!diags[0].message.contains("s3cr3t_pw"), "{}", diags[0].message);
            assert!(diags[0].message.contains("<redacted>"), "{}", diags[0].message);
        }

        // Seed permission-denied suppression matches has_ambient_store_auth() on both modes.
        for multi_user in [false, true] {
            let base = in_memory_store();
            if multi_user {
                base.set_multi_user(true).expect("set multi_user");
            }
            let (store, st) = make_probe_store(&base, false, Some(secret_uri));
            *st.fail_commit.lock().unwrap() = Some(CommitError::PermissionDenied(format!(
                "permission denied: blocked on {secret_uri}"
            )));
            let (_, diags) = AgentServices::collect_catalog_diagnostics(
                Some(&store),
                None,
                Some(&cfg),
                std::slice::from_ref(&plug_root),
            );
            if expect_ambient {
                assert!(diags.is_empty(), "mode={mode} mu={multi_user}: {diags:?}");
            } else {
                assert_eq!(diags.len(), 1, "mode={mode} mu={multi_user}: {diags:?}");
                assert_eq!(diags[0].code, "plugins_seed_failed");
                assert!(!diags[0].message.contains("s3cr3t_pw"), "{}", diags[0].message);
            }
            *st.fail_commit.lock().unwrap() =
                Some(CommitError::Backend(format!("disk error on {secret_uri}")));
            let (_, err_diags) = AgentServices::collect_catalog_diagnostics(
                Some(&store),
                None,
                Some(&cfg),
                std::slice::from_ref(&plug_root),
            );
            assert_eq!(err_diags.len(), 1, "mode={mode} mu={multi_user}: {err_diags:?}");
            assert_eq!(err_diags[0].code, PLUGINS_SEED_FAILED_CODE);
            assert!(!err_diags[0].message.contains("s3cr3t_pw"), "{}", err_diags[0].message);
        }
    }

    #[test]
    fn sync_startup_plugins_prunes_retired_builtins_and_fails_closed_on_local_multi_user() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("empty.toml");
        std::fs::write(&cfg, "[plugins]\npaths = []\n").expect("write cfg");
        let active_root = write_test_plugin(dir.path(), "active_builtin");
        let retired_path = dir.path().join("retired_builtin").display().to_string();
        let report = discover_config_root_and_builtin_plugins_with_contracts(
            Some(&cfg),
            &[],
            std::slice::from_ref(&active_root),
        );
        let mk_rec = |name: &str, source: &str| crate::plugin_bridge::PluginRecord {
            name: name.into(), path: retired_path.clone(), enabled: true, removed: false,
            source: source.into(), plugin_version: None, description: String::new(),
            capabilities: json!([]), widgets_count: 0, layouts_count: 0, tools_count: 0,
            skills_count: 0, manifest_error: None,
        };
        for use_meta in [true, false] {
            let base = in_memory_store();
            if use_meta { base.set_multi_user(true).unwrap(); } else { seed_owner_member(&base); }
            for (name, src) in [("retired_builtin", "builtin"), ("user_keep", "config")] {
                base.table_put(&Caller::store(), &mk_rec(name, src), Some(0), false).unwrap();
            }
            let (store, st) = make_probe_store(&base, false, None);
            install_rbac(&store);
            let head = base.head_seq().unwrap();
            st.reset_counts();
            let mut diags = Vec::new();
            sync_startup_plugins(&store, &report.plugins, std::slice::from_ref(&active_root), &mut diags)
                .expect("local multi-user seed and prune");
            assert!(diags.is_empty(), "use_meta={use_meta}: {diags:?}");
            let names: Vec<String> = crate::plugin_bridge::list_plugins(&store)
                .unwrap().into_iter().map(|r| r.name.clone()).collect();
            assert_eq!(names, vec!["active_builtin", "user_keep"], "use_meta={use_meta}");
            assert_eq!(
                event_actors_since(&base, head),
                vec![impromptu_core::state::STORE_PRINCIPAL, impromptu_core::state::STORE_PRINCIPAL]
            );
        }

        // Scoped backend skips pruning; non-permission caller-probe error fails closed (redacted).
        let secret_uri = "postgres://u:s3cr3t_pw@127.0.0.1:5432/shared";
        let base = in_memory_store();
        base.set_multi_user(true).unwrap();
        base.table_put(&Caller::store(), &mk_rec("retired_builtin", "builtin"), Some(0), false).unwrap();
        let (store, st) = make_probe_store(&base, false, Some(secret_uri));
        let sess = impromptu_store::StoreSessionAuth::for_principal(
            impromptu_store::StoreServerAuth::unarmed().with_multi_user(true),
            "human:bob",
        ).unwrap();
        let scoped = sess.scoped_store(store.clone());
        let mut diags = Vec::new();
        sync_startup_plugins(&scoped, &report.plugins, std::slice::from_ref(&active_root), &mut diags)
            .expect("scoped multi-user skips");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, PLUGINS_SEED_SKIPPED_CODE);
        assert_eq!(st.plugins_ddl.load(Ordering::SeqCst), 0);
        assert_eq!(st.commits.load(Ordering::SeqCst), 0);
        *st.fail_dedupe.lock().unwrap() =
            Some(CommitError::Backend(format!("dedupe read failed on {secret_uri}")));
        let err = sync_startup_plugins(&store, &report.plugins, std::slice::from_ref(&active_root), &mut diags)
            .expect_err("caller-probe backend error must fail closed");
        assert!(err.contains("dedupe read failed") && err.contains("<redacted>") && !err.contains("s3cr3t_pw"), "{err}");
        assert_eq!(st.plugins_ddl.load(Ordering::SeqCst), 0);
        assert_eq!(st.commits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cleanup_legacy_nodes_handles_remote_multi_user_and_ambient_auth_parity() {
        const MODE_ENV: &str = "IMP_TEST_CLEANUP_LEGACY_MODE";
        const TEST_NAME: &str =
            "services::tests::cleanup_legacy_nodes_handles_remote_multi_user_and_ambient_auth_parity";
        let Ok(mode) = std::env::var(MODE_ENV) else {
            run_auth_modes(TEST_NAME, MODE_ENV);
            return;
        };

        let secret_uri = "postgres://u:s3cr3t_pw@127.0.0.1:5432/shared";
        let expect_ambient = matches!(mode.as_str(), "scoped_auth" | "admin_auth");
        let seed_legacy = |base: &Store| {
            base.node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some("model:legacy".into()),
                    tags: vec!["model".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .expect("seed legacy model node");
        };

        // Zero extra store:meta / store_members reads when delete_legacy_nodes succeeds.
        let base_ok = in_memory_store();
        let (store_ok, st_ok) = make_probe_store(&base_ok, true, Some(secret_uri));
        AgentServices::cleanup_legacy_nodes(&store_ok).expect("empty cleanup succeeds");
        assert_eq!(st_ok.meta_reads.load(Ordering::SeqCst), 0);
        assert_eq!(st_ok.members_reads.load(Ordering::SeqCst), 0);

        // Permission denied across (remote_rpc, tenancy: single / meta / members).
        for (remote_rpc, kind) in [
            (false, "single"),
            (true, "single"),
            (false, "meta"),
            (true, "meta"),
            (true, "members"),
        ] {
            let base = in_memory_store();
            match kind {
                "meta" => {
                    base.set_multi_user(true).expect("set multi_user");
                }
                "members" => seed_owner_member(&base),
                _ => {}
            }
            seed_legacy(&base);
            let (store, st) = make_probe_store(&base, remote_rpc, Some(secret_uri));
            *st.fail_commit.lock().unwrap() = Some(CommitError::PermissionDenied(format!(
                "permission denied: rejected on {secret_uri}"
            )));
            let res = AgentServices::cleanup_legacy_nodes(&store);
            let expect_ok = expect_ambient || (remote_rpc && kind != "single");
            if expect_ok {
                assert!(res.is_ok(), "mode={mode} remote={remote_rpc} kind={kind}: {res:?}");
            } else {
                let err = res.expect_err("permission denied must remain fatal");
                assert!(err.starts_with("permission denied:") && !err.contains("s3cr3t_pw"), "{err}");
            }
        }

        // Probe error after permission denied on remote RPC stays fatal when unauthenticated.
        if !expect_ambient {
            let base = in_memory_store();
            seed_owner_member(&base);
            seed_legacy(&base);
            let (store, st) = make_probe_store(&base, true, Some(secret_uri));
            *st.fail_commit.lock().unwrap() = Some(CommitError::PermissionDenied(format!(
                "permission denied: rejected on {secret_uri}"
            )));
            *st.fail_members.lock().unwrap() = Some(format!("boom on {secret_uri}"));
            let err = AgentServices::cleanup_legacy_nodes(&store)
                .expect_err("failed multi-user probe must not swallow permission denied");
            assert!(err.starts_with("permission denied:") && !err.contains("s3cr3t_pw"), "{err}");
        }

        // Non-permission errors stay fatal even on remote MultiUser with ambient auth.
        let base_err = in_memory_store();
        base_err.set_multi_user(true).expect("set multi_user");
        seed_legacy(&base_err);
        let (store_err, st_err) = make_probe_store(&base_err, true, Some(secret_uri));
        *st_err.fail_commit.lock().unwrap() =
            Some(CommitError::Backend(format!("io error on {secret_uri}")));
        let err = AgentServices::cleanup_legacy_nodes(&store_err)
            .expect_err("non-permission error must stay fatal");
        assert!(err.contains("io error") && !err.contains("s3cr3t_pw"), "{err}");
    }

    #[tokio::test]
    async fn context_has_store_binding_treats_stamped_empty_stores_as_bound() {
        use crate::policy::{ToolPolicy, TOOL_POLICY_NAME};
        use crate::tool_access::ToolAccessRuntime;
        use impromptu_core::{CancellationToken, Event, Input, Plugin, StateFn};

        let scope = json!({
            "origin_alias": "default",
            "origin_profile": "personal",
            "allowed_read": ["default"],
            "allowed_write": ["default"],
        });
        let unstamped_empty = ctx_with_trusted(&[(TRUSTED_STORES_KEY, json!({}))]);
        let null_scope_empty = ctx_with_trusted(&[
            (TRUSTED_STORES_KEY, json!({})),
            (TRUSTED_TURN_STORE, Value::Null),
        ]);
        let stamped_empty = ctx_with_trusted(&[
            (TRUSTED_STORES_KEY, json!({})),
            (TRUSTED_TURN_STORE, scope.clone()),
        ]);
        let stamped_no_stores = ctx_with_trusted(&[(TRUSTED_TURN_STORE, scope.clone())]);
        let stamped_null_stores = ctx_with_trusted(&[
            (TRUSTED_STORES_KEY, Value::Null),
            (TRUSTED_TURN_STORE, scope),
        ]);
        let nonempty_unstamped = ctx_with_trusted(&[(
            TRUSTED_STORES_KEY,
            json!({ "default": { "primary": true, "path": "memory" } }),
        )]);

        assert!(!context_has_store_binding(&unstamped_empty));
        assert!(!context_has_store_binding(&null_scope_empty));
        assert!(!context_has_store_binding(&stamped_no_stores));
        assert!(!context_has_store_binding(&stamped_null_stores));
        assert!(context_has_store_binding(&nonempty_unstamped));
        assert!(context_has_store_binding(&stamped_empty));

        // ToolAccessRuntime keeps unstamped `{}` and stamped storeless intact; rejects stamped `{}`.
        let rt = ToolAccessRuntime::new("agent:lead");
        assert!(rt.resolve_for_turn(Some(&unstamped_empty)).is_ok());
        assert!(rt.resolve_for_turn(Some(&null_scope_empty)).is_ok());
        assert!(rt.resolve_for_turn(Some(&stamped_no_stores)).is_ok());
        let rt_err = rt
            .resolve_for_turn(Some(&stamped_empty))
            .err()
            .expect("stamped empty stores must fail closed in ToolAccessRuntime");
        assert!(rt_err.contains("unknown store 'default'"), "{rt_err}");

        // ToolPolicy must fail closed without reading `node:elev:el-1` from `sf` on stamped `{}`.
        let mut pol_ctx = Context::new();
        ToolPolicy::default().allow(["node_get"]).register(&mut pol_ctx).expect("register policy");
        let pol_fn = pol_ctx.funcs.iter().find(|f| f.name == TOOL_POLICY_NAME).unwrap().clone();
        let invoke = |ctx: &Context| {
            let pol_fn = pol_fn.clone();
            let elev_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let reads_c = Arc::clone(&elev_reads);
            let sf: StateFn = Arc::new(move |key: String| {
                let reads_c = Arc::clone(&reads_c);
                Box::pin(async move {
                    if key == "node:elev:el-1" {
                        reads_c.fetch_add(1, Ordering::SeqCst);
                        return Ok(Some(json!({
                            "tags": ["status:active"],
                            "body": { "status": "active", "expires_at_ms": 2_000, "tools": ["node_put"] }
                        })));
                    }
                    Ok(None)
                })
            });
            let snap = impromptu_core::agent::model::light_turn_snapshot(ctx, &CancellationToken::new());
            let payload = json!({
                "id": "c1",
                "name": "node_put",
                "door": "two_way",
                "args": { "body": {} },
                "elevation_id": "el-1",
                "now_ms": 1_000,
            });
            let inp = Input::new(TOOL_POLICY_NAME, Event::new("tool.call", payload), 1).with_ctx(snap);
            async move { (pol_fn.invoke(inp, Some(sf)).await, elev_reads.load(Ordering::SeqCst)) }
        };

        let (ok_res, ok_reads) = invoke(&unstamped_empty).await;
        assert!(ok_res.is_ok() && ok_reads == 1, "unstamped: {ok_res:?} reads={ok_reads}");
        let (null_res, null_reads) = invoke(&null_scope_empty).await;
        assert!(null_res.is_ok() && null_reads == 1, "null scope: {null_res:?} reads={null_reads}");
        let (denied_res, denied_reads) = invoke(&stamped_empty).await;
        assert!(denied_res.is_err(), "stamped empty stores must not honor elevation from sf");
        assert_eq!(denied_reads, 0, "stamped empty stores must not read elevation key from sf");
    }

    #[test]
    fn service_store_config_matches_core_store_section_and_stores_table_rules() {
        type ParityCase<'a> = (&'a str, Value, Option<&'a str>, &'a [(&'a str, &'a str)]);
        let pg_url_key = format!("IMP_{}_URL", "POSTGRES");
        let pg_url_env = [(pg_url_key.as_str(), "h/pgdb")];
        let pg_url_override_env = [(pg_url_key.as_str(), "postgres://h/from_env")];
        let cases: &[ParityCase<'_>] = &[
            // 1. `[store.<plugin>]` checks `uri` -> `target` -> `database`; unrelated subtable with `path`/`url` is ignored.
            (
                "plugin_uri_field",
                json!({ "postgres": { "uri": "postgres://u:pw@h/db1", "target": "t", "database": "d" } }),
                None,
                &[],
            ),
            (
                "plugin_target_beats_database",
                json!({ "postgres": { "target": "h/from_target", "database": "h/from_db" } }),
                None,
                &[],
            ),
            (
                "unrelated_subtable_with_path_and_url",
                json!({ "backup": { "path": "/tmp/snap.db", "url": "https://example.invalid" } }),
                None,
                &[],
            ),
            // 2. `_store` / `-store` suffix stripped from plugin backend for env prefix, scheme, and error text.
            (
                "postgres_store_env_url",
                json!({ "backend": "postgres_store" }),
                None,
                &pg_url_env,
            ),
            (
                "postgresql_store_bare_database",
                json!({ "backend": "postgresql_store", "postgres": { "database": "h/pgdb2" } }),
                None,
                &[],
            ),
            (
                "custom_store_bare_database",
                json!({ "backend": "custom_store", "custom": { "database": "org/prod/main" } }),
                None,
                &[],
            ),
            (
                "custom_hyphen_store_bare_database",
                json!({ "backend": "custom-store", "custom": { "database": "org/prod/alt" } }),
                None,
                &[],
            ),
            (
                "custom_store_missing_target_err",
                json!({ "backend": "custom_store" }),
                None,
                &[],
            ),
            // 3. Backend resolved before `path`: conflicts, memory override, invalid backend, and env vs non-URI/URI path precedence.
            (
                "sqlite_conflicts_with_remote_uri",
                json!({ "backend": "sqlite", "path": "postgres://u:s3cr3t@h/db" }),
                None,
                &[],
            ),
            (
                "memory_ignores_file_path",
                json!({ "backend": "memory", "path": "/tmp/ignored.db" }),
                None,
                &[],
            ),
            (
                "plugin_conflicts_with_memory_path",
                json!({ "backend": "postgres", "path": "memory" }),
                None,
                &[],
            ),
            (
                "invalid_backend_with_path",
                json!({ "backend": "bad/name", "path": "/tmp/x.db" }),
                None,
                &[],
            ),
            (
                "plugin_env_beats_uri_path",
                json!({ "backend": "postgres", "path": "postgres://h/from_path" }),
                None,
                &pg_url_override_env,
            ),
            (
                "plugin_non_uri_path_ignored",
                json!({ "backend": "postgres", "path": "/tmp/not_a_uri.db", "postgres": { "database": "h/from_sec" } }),
                None,
                &[],
            ),
            // 4. `IMP_STORE_TARGET` does not override sqlite/memory/unset and enforces postgres URI filter.
            (
                "ambient_env_target_unset_backend",
                json!({}),
                Some("/tmp/ambient.db"),
                &[],
            ),
            (
                "ambient_env_target_sqlite",
                json!({ "backend": "sqlite", "path": "/tmp/explicit.db" }),
                Some("/tmp/ambient.db"),
                &[],
            ),
            (
                "ambient_env_target_memory",
                json!({ "backend": "memory" }),
                Some("/tmp/ambient.db"),
                &[],
            ),
            (
                "ambient_file_env_target_filtered_for_postgres",
                json!({ "backend": "postgres", "postgres": { "uri": "postgres://h/cfg" } }),
                Some("/tmp/ambient.db"),
                &[],
            ),
            (
                "postgres_uri_env_target_adopted",
                json!({ "backend": "postgres", "postgres": { "uri": "postgres://h/cfg" } }),
                Some("postgresql://h/from_shared"),
                &[],
            ),
            (
                "shared_env_target_adopted_for_custom_plugin",
                json!({ "backend": "custom_store" }),
                Some("org/prod/main"),
                &[],
            ),
        ];

        for (label, raw, env_target, env_vars) in cases {
            let svc: ServiceStoreConfig = serde_json::from_value(raw.clone()).unwrap();
            let core_sec: impromptu_store::CoreStoreSection =
                serde_json::from_value(raw.clone()).unwrap();
            let lookup = |k: &str| {
                env_vars.iter().find(|(ek, _)| *ek == k).map(|(_, ev)| (*ev).to_string())
            };
            let got = svc.resolve_primary_target_with_env_lookup(*env_target, lookup);
            let want = core_sec
                .resolve_primary_target_with_env_lookup(None, *env_target, None, lookup)
                .map(|r| r.target);
            assert_eq!(got, want, "primary target parity mismatch for case '{label}'");
        }

        // `[stores.<alias>]` accepts `alias = ""`, rejects non-string `alias`, and rejects mismatch.
        let empty_alias = parse_stores_section(json!({ "docs": { "alias": "", "path": "/tmp/d.db" } }))
            .expect("empty inner alias should inherit section key");
        assert_eq!(empty_alias.len(), 1);
        assert_eq!(empty_alias[0].alias, "docs");
        assert!(
            parse_stores_section(json!({ "docs": { "alias": 123, "path": "/tmp/d.db" } })).is_err(),
            "non-string inner alias must fail deserialization"
        );
        let mismatch =
            parse_stores_section(json!({ "docs": { "alias": "other", "path": "/tmp/d.db" } }))
                .unwrap_err();
        assert!(mismatch.contains("does not match section key"), "got: {mismatch}");
    }

    #[test]
    fn turn_store_resolver_fallback_detects_read_only_slot() {
        struct RoOnlyResolver(Arc<dyn StoreBackend>);
        impl TurnStoreResolver for RoOnlyResolver {
            fn resolve_turn_store(
                &self,
                store_arg: Option<&str>,
                _trusted: Option<&BTreeMap<String, Value>>,
                access: StoreAccessKind,
            ) -> Result<impromptu_core::state::ResolvedTurnStore, String> {
                if access == StoreAccessKind::Write {
                    return Err("store 'archive' is mounted read-only".into());
                }
                Ok(impromptu_core::state::ResolvedTurnStore {
                    alias: store_arg.unwrap_or("archive").into(),
                    backend: Arc::clone(&self.0),
                    default_caller: Caller::new("reader"),
                    primary: false,
                })
            }
        }

        let st = impromptu_store::Store::noop();
        let fallback_caller = Caller::new("fallback");
        let mut ctx = Context::new();
        let resolver: Arc<dyn TurnStoreResolver> =
            Arc::new(RoOnlyResolver(st.as_hooked_backend()));
        ctx.extensions.insert(resolver);

        let hit = resolve_turn_store(
            Some(&ctx),
            Some("archive"),
            None,
            &fallback_caller,
            StoreAccessKind::Read,
        )
        .expect("read succeeds");
        assert!(hit.read_only, "TurnStoreResolver-only ro slot must report read_only=true on Read");
        assert!(
            resolve_turn_store(
                Some(&ctx),
                Some("archive"),
                None,
                &fallback_caller,
                StoreAccessKind::Write,
            )
            .is_err(),
            "write must still be denied"
        );
    }
}
