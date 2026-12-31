//! `agent_command` handlers for `packages/services` (`plugin.setup.*`, `plugin.toggle`,
//! `plugin.restart`, `plugin.delete`, `plugin.group.toggle`, `plugin.group.config`).
//!
//! Enforces `DoorClass::OneWay` human approval with strict `op` + `params_sha256` pinning on
//! destructive operations (`plugin.setup.install`, `plugin.setup.uninstall`, `plugin.delete`) and
//! never stores or echoes plaintext secrets in Store nodes or command payloads.

use crate::contracts::{ContractGraph, EntityScope, ToggleCheckError};
use crate::plugin_bridge::{list_plugins, remove_plugin, set_plugin_enabled, PluginRecord};
use crate::plugin_config::{
    ensure_default_model_if_unset, model_scheme, read_explicit_default_model, read_models_default,
    set_default_model, set_plugin_group_config, set_plugin_groups_enabled,
};
use crate::plugin_host::PluginHost;
use crate::elevations::REVOKED_PRINCIPAL_TAGS;
use crate::plugin_setup::{
    api_cancel_setup_auth, api_delete_plugin_secret, api_get_setup_auth_status,
    api_install_plugin_binary, api_list_plugins_setup, api_setup_auth_action,
    api_setup_auth_callback_sealed, api_setup_secret_set_sealed, api_uninstall_plugin_binary,
    api_update_provider_models, api_verify_plugin_setup, append_builtin_setup_entries,
    apply_active_default_model, canonicalize_provider_model_id, evaluate_plugin_setup,
    is_derived_acp_provider, load_merged_config_root, pick_report_default_model, redact_setup_json,
    sync_plugin_setup_inbox_blocking, sync_plugin_setup_node, sync_plugin_setup_node_blocking,
    validate_acp_config_patch, HostRecipeExecutor, HostSetupProbe, HttpDeleteSecretQuery,
    HttpSetupAuthBody, HttpSetupInstallBody, HttpSetupModelsBody, HttpSetupUninstallBody,
    HttpSetupVerifyBody, PluginSetupReport, PluginSetupState, PluginsSetupOverview, RecipeExecutor,
    SealedCommandMeta, SetupApiEnv, SetupApiError, SetupAuthCallbackOptions, SetupAuthExecOptions,
    SetupAuthManager, SetupModelsAction, SetupProbe, SetupVerifyOptions,
    OP_SETUP_AUTH_CALLBACK_SEALED, OP_SETUP_SECRET_SET_SEALED, PLUGIN_SETUP_NODE_TAG,
};
use crate::secrets::{
    HostSealEnvelope, SecretStore, E_SEALED_ENVELOPE_INVALID, E_SEALED_FORBIDDEN,
    HOST_SEAL_KEY_NODE_ID, HOST_SEAL_KEY_WRITER_PRINCIPAL,
};
use crate::settings::is_secret_setting_key;
use crate::local_io::plugin_fs::{
    collect_disabled_group_names, discover_config_root_and_builtin_plugins_tolerant,
    load_spec_from_path,
};
use impromptu_core::plugin::{is_valid_plugin_ident, validate_plugin_name, PluginSpec};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::state::{
    AgentCommandError, AgentCommandNode, AgentCommandResult, CommandContext, CommandHandler,
    CommandHandlerRegistry, DefaultCommandHandlerRegistry, E_APPROVAL_REQUIRED, E_HANDLER_FAILED,
    E_INVALID_COMMAND,
};
use impromptu_core::RefFut;
use impromptu_core::state::{
    is_human_principal, is_multi_user_backend, resolve_command_backend,
    resolve_store_members_caller_auth, sha256_hex_json, verify_one_way_approval_backend,
    ApprovalPolicy, Caller, CommitPrivilege, CommitProvenance, EventFilter, EventQuery, Node,
    NodeQuery, PolicyRole, StoreBackend, StoreBackendExt, StoreEvent, StoreEventKind,
    DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const OP_PLUGIN_SETUP_INSTALL: &str = "plugin.setup.install";
pub const OP_PLUGIN_SETUP_UNINSTALL: &str = "plugin.setup.uninstall";
pub const OP_PLUGIN_SETUP_VERIFY: &str = "plugin.setup.verify";
pub const OP_PLUGIN_SETUP_AUTH: &str = "plugin.setup.auth";
pub const OP_PLUGIN_SETUP_AUTH_CANCEL: &str = "plugin.setup.auth.cancel";
pub const OP_PLUGIN_TOGGLE: &str = "plugin.toggle";
pub const OP_PLUGIN_RESTART: &str = "plugin.restart";
pub const OP_PLUGIN_DELETE: &str = "plugin.delete";
pub const OP_PLUGIN_GROUP_TOGGLE: &str = "plugin.group.toggle";
pub const OP_PLUGIN_GROUP_CONFIG: &str = "plugin.group.config";
pub const OP_SETUP_LIST: &str = "setup.list";
pub const OP_SETUP_AUTH_STATUS: &str = "setup.auth_status";
pub const OP_SETUP_TOGGLE_PLUGIN: &str = "setup.toggle_plugin";
pub const OP_SETUP_SECRET_DELETE: &str = "setup.secret_delete";
pub const OP_SETUP_MODELS: &str = "setup.models";

/// Host runtime dependencies supplied to `plugin.*` [`CommandHandler`]s.
pub struct PluginCommandRuntime {
    pub config_path: Option<PathBuf>,
    pub user_config_path: Option<PathBuf>,
    pub plugin_roots: Vec<PathBuf>,
    pub builtin_plugin_roots: Vec<PathBuf>,
    pub secret_store: Arc<SecretStore>,
    pub probe: Arc<dyn SetupProbe>,
    pub executor: Arc<dyn RecipeExecutor>,
    pub setup_auth: Arc<SetupAuthManager>,
    pub plugin_host: Option<Arc<PluginHost>>,
    /// Optional explicit plugin inventory (for tests or headless runtimes without a host).
    pub plugins_override: Option<Vec<(PluginSpec, bool)>>,
}

impl Default for PluginCommandRuntime {
    fn default() -> Self {
        Self {
            config_path: None,
            user_config_path: None,
            plugin_roots: Vec::new(),
            builtin_plugin_roots: Vec::new(),
            secret_store: Arc::new(SecretStore::default_host()),
            probe: Arc::new(HostSetupProbe::default()),
            executor: Arc::new(HostRecipeExecutor),
            setup_auth: Arc::new(SetupAuthManager::default()),
            plugin_host: None,
            plugins_override: None,
        }
    }
}

impl PluginCommandRuntime {
    pub fn with_config_path(mut self, path: Option<PathBuf>) -> Self {
        self.config_path = path;
        self
    }

    pub fn with_secret_store(mut self, secret_store: Arc<SecretStore>) -> Self {
        self.secret_store = secret_store;
        self
    }

    pub fn with_probe(mut self, probe: Arc<dyn SetupProbe>) -> Self {
        self.probe = probe;
        self
    }

    pub fn with_executor(mut self, executor: Arc<dyn RecipeExecutor>) -> Self {
        self.executor = executor;
        self
    }

    pub fn with_plugin_host(mut self, host: Arc<PluginHost>) -> Self {
        self.plugin_host = Some(host);
        self
    }

    pub fn with_plugins_override(mut self, plugins: Vec<(PluginSpec, bool)>) -> Self {
        self.plugins_override = Some(plugins);
        self
    }

    /// Ensures the volatile boot-scoped HPKE public key is published to `system:host_seal_key`
    /// when `caller` is [`HOST_SEAL_KEY_WRITER_PRINCIPAL`] (`agent:lead`). Returns `Ok(false)`
    /// for other callers or when the Store already holds this runtime's active, unexpired key.
    pub fn ensure_host_seal_key_published(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        boot_id: &str,
        now_ms: i64,
    ) -> Result<bool, String> {
        if caller.principal.trim() != HOST_SEAL_KEY_WRITER_PRINCIPAL {
            return Ok(false);
        }
        let keyring = self.setup_auth.seal_keyring();
        if let Some(cur) = keyring.current_public_key(now_ms) {
            if let Ok(Some(existing)) = store.node_get(HOST_SEAL_KEY_NODE_ID) {
                if !existing.deleted
                    && existing.owner.trim() == HOST_SEAL_KEY_WRITER_PRINCIPAL
                    && existing.body.get("key_id").and_then(Value::as_str)
                        == Some(cur.key_id.as_str())
                    && existing
                        .body
                        .get("expires_at_ms")
                        .and_then(Value::as_i64)
                        .is_some_and(|exp| now_ms < exp)
                {
                    return Ok(false);
                }
            }
        }
        keyring
            .publish_to_store(store, caller, boot_id, now_ms)
            .map(|_| true)
            .map_err(|e| e.message)
    }

    /// Evaluates setup readiness for all discovered and registered built-in packages and
    /// idempotently projects every `has_setup` report (including disabled opt-in packages)
    /// onto `plugin_setup:<name>` Store nodes.
    pub fn sync_all_setup_nodes(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
    ) -> Result<PluginsSetupOverview, String> {
        let entries = self
            .collect_setup_entries(store)
            .map_err(|e| e.message)?;
        let env = SetupApiEnv {
            is_untrusted: false,
            plugins: &entries,
            secret_store: self.secret_store.as_ref(),
            probe: self.probe.as_ref(),
            executor: self.executor.as_ref(),
            store: Some((store, caller)),
        };
        let mut overview = api_list_plugins_setup(&env).map_err(|e| e.message().to_string())?;
        let active_default = self.read_active_default_model();
        for report in &mut overview.plugins {
            if report.has_setup {
                apply_active_default_model(report, active_default.as_deref());
                sync_plugin_setup_node(store, caller, report)?;
            }
        }
        Ok(overview)
    }

    fn read_merged_config_root(&self) -> Option<Map<String, Value>> {
        let cfg_p = self.config_path.as_deref().filter(|p| p.is_file());
        let user_cfg_p = self.user_config_path.as_deref().filter(|p| p.is_file());
        load_merged_config_root(cfg_p, user_cfg_p).ok().flatten()
    }

    fn read_active_default_model(&self) -> Option<String> {
        self.read_merged_config_root()
            .as_ref()
            .and_then(read_explicit_default_model)
    }

    fn read_configured_models_default(&self) -> Option<String> {
        self.read_merged_config_root()
            .as_ref()
            .and_then(read_models_default)
    }

    fn reconcile_default_model(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        report: &mut PluginSetupReport,
        mode: DefaultModelSync<'_>,
    ) -> bool {
        let mut cfg_changed = false;
        let is_ready =
            report.is_harness_provider && report.enabled && report.state == PluginSetupState::Ready;
        if let Some(cp) = self.config_path.as_deref() {
            if matches!(mode, DefaultModelSync::AutoAssign | DefaultModelSync::Reconcile { .. })
                && is_ready
                && self.read_active_default_model().is_none()
            {
                if let Some(dm) = pick_report_default_model(report) {
                    match ensure_default_model_if_unset(cp, &dm) {
                        Ok(true) => cfg_changed = true,
                        Ok(false) => {}
                        Err(err) => {
                            eprintln!(
                                "[setup] could not auto-configure default model '{dm}': {}",
                                redact_secrets(&err)
                            );
                        }
                    }
                }
            } else if let DefaultModelSync::Reconcile { removed_model } = mode {
                if report.is_harness_provider {
                    if let Some(cur) = self.read_configured_models_default() {
                        if model_scheme(&cur).eq_ignore_ascii_case(&report.plugin) {
                            let cur_canon =
                                canonicalize_provider_model_id(&report.plugin, &cur).ok();
                            let explicitly_disabled = cur_canon.as_deref().is_some_and(|cid| {
                                report.models.iter().any(|m| m.id == cid && !m.enabled)
                            });
                            let explicitly_removed = cur_canon.as_deref().is_some_and(|cid| {
                                removed_model == Some(cid)
                                    && !report.models.iter().any(|m| m.id == cid && m.enabled)
                            });
                            if !report.enabled || explicitly_disabled || explicitly_removed {
                                let next = if is_ready {
                                    pick_report_default_model(report)
                                } else {
                                    None
                                }
                                .or_else(|| find_fallback_ready_model(store, &report.plugin));
                                match set_default_model(cp, next.as_deref(), false) {
                                    Ok(true) => cfg_changed = true,
                                    Ok(false) => {}
                                    Err(err) => {
                                        eprintln!(
                                            "[setup] could not update default model after '{}' change: {}",
                                            report.plugin,
                                            redact_secrets(&err)
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let active = self.read_active_default_model();
        apply_active_default_model(report, active.as_deref());
        if cfg_changed {
            refresh_sibling_active_default_nodes(store, caller, &report.plugin, active.as_deref());
        }
        cfg_changed
    }

    fn reconcile_and_sync_setup_blocking(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        report: &mut PluginSetupReport,
        mode: DefaultModelSync<'_>,
    ) -> Result<bool, String> {
        let mut run = || {
            let cfg_changed = self.reconcile_default_model(store, caller, report, mode);
            let node_changed = sync_plugin_setup_node(store, caller, report)?;
            Ok(cfg_changed || node_changed)
        };
        if tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(run)
        } else {
            run()
        }
    }

    fn sync_setup_node_for_target(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        target: &str,
        enabled_override: Option<bool>,
    ) {
        let Ok(entries) = self.collect_setup_entries(store) else {
            return;
        };
        let mode = match enabled_override {
            Some(false) => DefaultModelSync::Reconcile { removed_model: None },
            _ => DefaultModelSync::AutoAssign,
        };
        for (spec, enabled) in &entries {
            if spec.name == target || spec.groups.iter().any(|g| g.name == target) {
                if spec.setup.as_ref().is_none_or(|s| s.is_empty()) {
                    continue;
                }
                let eff = enabled_override.unwrap_or(*enabled);
                let mut rep = evaluate_plugin_setup(
                    spec,
                    eff,
                    self.secret_store.as_ref(),
                    self.probe.as_ref(),
                );
                sync_plugin_setup_inbox_blocking(store, &rep, caller);
                let _ = self.reconcile_and_sync_setup_blocking(store, caller, &mut rep, mode);
            }
        }
    }

    fn collect_setup_entries(&self, store: &dyn StoreBackend) -> Result<Vec<(PluginSpec, bool)>, AgentCommandError> {
        if let Some(ref ov) = self.plugins_override {
            return Ok(ov.clone());
        }
        let cfg_p = self.config_path.as_deref().filter(|p| p.is_file());
        let user_cfg_p = self.user_config_path.as_deref().filter(|p| p.is_file());
        let mut by_name: BTreeMap<String, (PluginSpec, bool)> = BTreeMap::new();
        if let Some(ref host) = self.plugin_host {
            for (spec, enabled) in host.setup_entries() {
                by_name.insert(spec.name.clone(), (spec, enabled));
            }
        }

        if !self.plugin_roots.is_empty() || !self.builtin_plugin_roots.is_empty() || cfg_p.is_some()
        {
            let report = discover_config_root_and_builtin_plugins_tolerant(
                cfg_p,
                &self.plugin_roots,
                &self.builtin_plugin_roots,
            );
            for (spec, enabled, _) in report.plugins {
                by_name.entry(spec.name.clone()).or_insert((spec, enabled));
            }
        }

        let mut removed = BTreeSet::new();
        let mut store_rows = Vec::new();
        if let Ok(rows) = list_plugins(store) {
            for row in rows {
                if row.removed {
                    by_name.remove(&row.name);
                    removed.insert(row.name.clone());
                } else {
                    store_rows.push(row);
                }
            }
        }

        let mut entries: Vec<(PluginSpec, bool)> = by_name.into_values().collect();
        append_builtin_setup_entries(
            &mut entries,
            &self.builtin_plugin_roots,
            cfg_p,
            user_cfg_p,
            &removed,
        );
        let mut by_name: BTreeMap<String, (PluginSpec, bool)> = entries
            .into_iter()
            .map(|(spec, enabled)| (spec.name.clone(), (spec, enabled)))
            .collect();

        for row in store_rows {
            if let Some((_, enabled)) = by_name.get_mut(&row.name) {
                if row.source != "builtin" {
                    *enabled = row.enabled;
                }
            } else if !row.path.trim().is_empty() {
                if let Ok(spec) = load_spec_from_path(Path::new(&row.path), cfg_p) {
                    by_name.insert(spec.name.clone(), (spec, row.enabled));
                }
            }
        }

        Ok(by_name.into_values().collect())
    }
}

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, redact_secrets(&msg.into()))
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&msg.into()))
}

fn err_approval(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, redact_secrets(&msg.into()))
}

fn map_setup_err(err: SetupApiError) -> AgentCommandError {
    let code = match err {
        SetupApiError::BadRequest(_) | SetupApiError::NotFound(_) => E_INVALID_COMMAND,
        SetupApiError::Forbidden(_) => E_APPROVAL_REQUIRED,
        SetupApiError::Conflict(_)
        | SetupApiError::Unsupported { .. }
        | SetupApiError::Internal(_) => E_HANDLER_FAILED,
    };
    let mut out = AgentCommandError::new(code, redact_secrets(err.message()));
    if let Some(guidance) = err.guidance() {
        out = out.with_details(json!({ "guidance": redact_secrets(guidance) }));
    }
    out
}

fn parse_params_object(params: &Value) -> Result<Map<String, Value>, AgentCommandError> {
    params
        .as_object()
        .cloned()
        .ok_or_else(|| err_invalid("command params must be a JSON object"))
}

fn extract_plugin_name(obj: &mut Map<String, Value>) -> Result<String, AgentCommandError> {
    let raw = obj
        .remove("plugin")
        .or_else(|| obj.remove("name"))
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| err_invalid("params must include non-empty string 'plugin' (or 'name')"))?;
    validate_plugin_name(&raw).map_err(err_invalid)
}

fn is_valid_group_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

const PROVENANCE_PAGE_LIMIT: usize = 500;
const PROVENANCE_MAX_PAGES: usize = 20;

fn err_sealed_forbidden(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_SEALED_FORBIDDEN, redact_secrets(&msg.into()))
        .with_details(json!({ "status": 403 }))
}

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn node_is_revoked(node: &Node) -> bool {
    !node.deleted
        && node.tags.iter().any(|tag| {
            let clean = tag.trim();
            REVOKED_PRINCIPAL_TAGS
                .iter()
                .any(|rev| clean.eq_ignore_ascii_case(rev))
        })
}

fn query_target_events_bounded(
    store: &dyn StoreBackend,
    target_id: &str,
) -> Result<Vec<StoreEvent>, AgentCommandError> {
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..PROVENANCE_MAX_PAGES {
        let batch = store
            .events_query(EventQuery {
                since_seq,
                any_of: vec![EventFilter {
                    targets: vec![target_id.to_string()],
                    ..Default::default()
                }],
                limit: Some(PROVENANCE_PAGE_LIMIT),
                ..Default::default()
            })
            .map_err(|e| err_approval(format!("provenance event lookup failed: {e}")))?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            if last.seq <= since_seq {
                return Err(err_approval(format!(
                    "event history for '{target_id}' did not advance seq ({} <= {since_seq})",
                    last.seq
                )));
            }
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PROVENANCE_PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(err_approval(format!(
        "event history for '{target_id}' exceeded maximum bounded pages"
    )))
}

fn verify_active_human_owner(store: &dyn StoreBackend, principal: &str) -> Result<(), String> {
    let p = principal.trim();
    if !is_human_principal(p) {
        return Err(format!("principal '{p}' is not a canonical human:* principal"));
    }
    let actor_node = store
        .node_get(p)
        .map_err(|e| format!("actor lookup failed: {e}"))?
        .filter(|n| !n.deleted);
    if actor_node.as_ref().is_some_and(node_is_revoked) {
        return Err(format!("human principal '{p}' is disabled/revoked"));
    }
    if let Some(auth) = resolve_store_members_caller_auth(store, p)
        .map_err(|e| format!("owner authorization failed: {e}"))?
    {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err("multi-user Store forbids implicit human:owner principal".into());
        }
        let ok = auth.multi_user
            && auth.privilege == CommitPrivilege::Owner
            && auth.provenance == Some(CommitProvenance::Directive);
        if !ok {
            return Err(format!("human principal '{p}' is not an active Store Owner"));
        }
        return Ok(());
    }
    if is_multi_user_backend(store).map_err(|e| format!("tenancy lookup failed: {e}"))? {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err("multi-user Store forbids implicit human:owner principal".into());
        }
        if !actor_node.is_some_and(|n| n.has_tag("role:owner")) {
            return Err(format!("human principal '{p}' is not an active Store Owner"));
        }
    }
    Ok(())
}

fn verify_principal_not_revoked(store: &dyn StoreBackend, principal: &str) -> Result<(), AgentCommandError> {
    let p = principal.trim();
    let actor_node = store
        .node_get(p)
        .map_err(|e| err_approval(format!("owner lookup failed: {e}")))?
        .filter(|n| !n.deleted);
    if actor_node.as_ref().is_some_and(node_is_revoked) {
        return Err(err_approval(format!(
            "command owner '{p}' is disabled/revoked"
        )));
    }
    Ok(())
}

fn pinned_command_fields(body: &Value) -> (Value, Value, Value, Value) {
    (
        body.get("op").cloned().unwrap_or(Value::Null),
        body.get("door").cloned().unwrap_or(Value::Null),
        body.get("params").cloned().unwrap_or(Value::Null),
        body.get("approval").cloned().unwrap_or(Value::Null),
    )
}

fn required_put_body<'a>(
    ev: &'a StoreEvent,
    cmd_id: &str,
) -> Result<&'a Value, AgentCommandError> {
    if ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true) {
        return Err(err_approval(format!(
            "command '{cmd_id}' NodePut event has body_omitted=true"
        )));
    }
    ev.payload
        .get("body")
        .filter(|b| b.is_object())
        .ok_or_else(|| err_approval(format!("command '{cmd_id}' NodePut event missing body")))
}

fn body_claimed_by(body: &Value) -> Result<Option<&str>, &'static str> {
    match body.get("claimed_by") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim()).filter(|t| !t.is_empty())),
        Some(_) => Err("claimed_by must be a string or null"),
    }
}

fn non_status_tags_from_slice(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .filter(|t| !t.starts_with("status:"))
        .cloned()
        .collect()
}

fn required_event_non_status_tags(
    ev: &StoreEvent,
    cmd_id: &str,
) -> Result<BTreeSet<String>, AgentCommandError> {
    let arr = ev
        .payload
        .get("tags")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            err_approval(format!(
                "command '{cmd_id}' event '{}' missing tags array",
                ev.kind
            ))
        })?;
    let mut out = BTreeSet::new();
    for item in arr {
        let tag = item.as_str().ok_or_else(|| {
            err_approval(format!(
                "command '{cmd_id}' event '{}' has non-string tag",
                ev.kind
            ))
        })?;
        if !tag.starts_with("status:") {
            out.insert(tag.to_string());
        }
    }
    Ok(out)
}

fn is_status_only_tag_delta(ev: &StoreEvent) -> bool {
    let Some(arr) = ev.payload.get("delta").and_then(Value::as_array) else {
        return false;
    };
    !arr.is_empty()
        && arr
            .iter()
            .all(|item| item.as_str().is_some_and(|t| t.starts_with("status:")))
}

fn is_allowed_pre_claim_actor(owner: &str, actor: &str) -> bool {
    if is_human_principal(owner) {
        actor == owner
    } else {
        actor == owner || is_human_principal(actor)
    }
}

/// Loads `ctx.command_id`, verifies structural server-stamped `StoreEvent` provenance for
/// `cmd.owner`, and normalizes `cmd.version` to the verified pre-claim version without reading
/// the owner's actor node (so callers can map actor/role/revocation denials to their own code).
fn load_and_verify_command_provenance(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    expected_op: &str,
    expected_params: &Value,
) -> Result<AgentCommandNode, AgentCommandError> {
    let node = store
        .node_get(&ctx.command_id)
        .map_err(|e| err_approval(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            err_approval(format!(
                "command '{}' ({expected_op}) missing Store command node",
                ctx.command_id
            ))
        })?;
    let mut cmd = AgentCommandNode::from_node_and_edges(&node, &[]).map_err(err_approval)?;
    let owner = cmd.owner.trim().to_string();
    if owner.is_empty() {
        return Err(err_approval(format!("command '{}' has empty owner", cmd.id)));
    }
    if cmd.op != expected_op || &cmd.params != expected_params {
        return Err(err_approval(format!(
            "command '{}' body does not match executed op/params",
            cmd.id
        )));
    }

    let events = query_target_events_bounded(store, &cmd.id)?;
    let mut mutating: Vec<(&StoreEvent, u64)> = Vec::new();
    for ev in &events {
        if !is_mutating_node_event(ev) {
            continue;
        }
        if ev.kind == StoreEventKind::NodeDeleted.as_str() {
            return Err(err_approval(format!(
                "command '{}' has NodeDeleted event in provenance history",
                cmd.id
            )));
        }
        let Some(ver) = ev.payload.get("version").and_then(Value::as_u64) else {
            return Err(err_approval(format!(
                "command '{}' has unversioned '{}' mutation event",
                cmd.id, ev.kind
            )));
        };
        if ver > cmd.version {
            return Err(err_approval(format!(
                "command '{}' has mutation event v{ver} past loaded v{}",
                cmd.id, cmd.version
            )));
        }
        mutating.push((ev, ver));
    }
    mutating.sort_by_key(|(ev, ver)| (*ver, ev.seq));
    let has_contiguous_versions = !mutating.is_empty()
        && mutating.len() as u64 == cmd.version
        && mutating
            .iter()
            .enumerate()
            .all(|(idx, (_, ver))| *ver == (idx as u64) + 1);
    if !has_contiguous_versions {
        return Err(err_approval(format!(
            "command '{}' lacks complete server-stamped commit provenance through v{}",
            cmd.id, cmd.version
        )));
    }

    let (create_ev, create_ver) = mutating[0];
    if create_ver != 1
        || create_ev.kind != StoreEventKind::NodePut.as_str()
        || create_ev.actor != owner
        || create_ev
            .payload
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(owner.as_str())
    {
        return Err(err_approval(format!(
            "command '{}' ({expected_op}) lacks version-1 NodePut by '{owner}'",
            cmd.id
        )));
    }
    let create_body = required_put_body(create_ev, &cmd.id)?;
    if body_claimed_by(create_body)
        .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?
        .is_some()
    {
        return Err(err_approval(format!(
            "command '{}' version-1 NodePut must not be pre-claimed",
            cmd.id
        )));
    }

    let mut pre_claim_version = 1u64;
    let mut pre_claim_pinned = pinned_command_fields(create_body);
    let mut pre_claim_non_status_tags = required_event_non_status_tags(create_ev, &cmd.id)?;
    let executor_actor = ctx.agent_principal.trim();
    let mut in_post_claim = false;
    let mut saw_claim_put = false;

    for &(ev, ver) in &mutating[1..] {
        if !in_post_claim {
            let is_put = ev.kind == StoreEventKind::NodePut.as_str();
            let is_claimed_put = if is_put {
                let body = required_put_body(ev, &cmd.id)?;
                body_claimed_by(body)
                    .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?
                    .is_some()
            } else {
                false
            };
            let is_executor_status_tag = !is_put
                && !executor_actor.is_empty()
                && ev.actor == executor_actor
                && is_status_only_tag_delta(ev);
            let is_executor_claim_put =
                is_claimed_put && !executor_actor.is_empty() && ev.actor == executor_actor;
            if is_executor_claim_put || is_executor_status_tag {
                in_post_claim = true;
            } else if is_claimed_put {
                return Err(err_approval(format!(
                    "command '{}' claimed_by set by non-executor actor '{}'",
                    cmd.id, ev.actor
                )));
            } else {
                if !is_allowed_pre_claim_actor(&owner, &ev.actor) {
                    let reason = if is_human_principal(&owner) {
                        "non-owner actor"
                    } else {
                        "third-party agent"
                    };
                    return Err(err_approval(format!(
                        "command '{}' was mutated by {reason} before claim",
                        cmd.id
                    )));
                }
                if is_put {
                    if ev
                        .payload
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        != Some(owner.as_str())
                    {
                        return Err(err_approval(format!(
                            "command '{}' owner changed before claim",
                            cmd.id
                        )));
                    }
                    let body = required_put_body(ev, &cmd.id)?;
                    pre_claim_pinned = pinned_command_fields(body);
                }
                pre_claim_non_status_tags = required_event_non_status_tags(ev, &cmd.id)?;
                pre_claim_version = ver;
                continue;
            }
        }

        if executor_actor.is_empty() || ev.actor != executor_actor {
            return Err(err_approval(format!(
                "command '{}' was mutated by non-executor actor '{}' during execution",
                cmd.id, ev.actor
            )));
        }
        if ev.kind == StoreEventKind::NodePut.as_str() {
            if ev
                .payload
                .get("owner")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(owner.as_str())
            {
                return Err(err_approval(format!(
                    "command '{}' owner changed during claim/run",
                    cmd.id
                )));
            }
            let body = required_put_body(ev, &cmd.id)?;
            let claimed_by = body_claimed_by(body)
                .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?;
            if claimed_by != Some(executor_actor) {
                return Err(err_approval(format!(
                    "command '{}' executor altered claimed_by during claim/run",
                    cmd.id
                )));
            }
            if pinned_command_fields(body) != pre_claim_pinned {
                return Err(err_approval(format!(
                    "command '{}' executor altered pinned command fields during claim/run",
                    cmd.id
                )));
            }
            if required_event_non_status_tags(ev, &cmd.id)? != pre_claim_non_status_tags {
                return Err(err_approval(format!(
                    "command '{}' executor altered non-status tags during claim/run",
                    cmd.id
                )));
            }
            saw_claim_put = true;
        } else if ev.kind == StoreEventKind::NodeTagsAdded.as_str()
            || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
        {
            if !is_status_only_tag_delta(ev)
                || required_event_non_status_tags(ev, &cmd.id)? != pre_claim_non_status_tags
            {
                return Err(err_approval(format!(
                    "command '{}' executor altered non-status tags during claim/run",
                    cmd.id
                )));
            }
        } else {
            return Err(err_approval(format!(
                "command '{}' unexpected event kind '{}' during claim/run",
                cmd.id, ev.kind
            )));
        }
    }

    if in_post_claim && !saw_claim_put {
        return Err(err_approval(format!(
            "command '{}' has executor status tag mutation without claim NodePut",
            cmd.id
        )));
    }
    let live_claimed_by = body_claimed_by(&node.body)
        .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?;
    let expected_claimed_by = in_post_claim.then_some(executor_actor);
    if live_claimed_by != expected_claimed_by {
        return Err(err_approval(format!(
            "command '{}' live claimed_by does not match provenance",
            cmd.id
        )));
    }
    if pinned_command_fields(&node.body) != pre_claim_pinned {
        return Err(err_approval(format!(
            "command '{}' live body does not match pinned pre-claim provenance",
            cmd.id
        )));
    }
    if non_status_tags_from_slice(&node.tags) != pre_claim_non_status_tags {
        return Err(err_approval(format!(
            "command '{}' live non-status tags do not match pre-claim provenance",
            cmd.id
        )));
    }

    cmd.version = pre_claim_version;
    Ok(cmd)
}

fn load_and_verify_command(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    expected_op: &str,
    expected_params: &Value,
) -> Result<AgentCommandNode, AgentCommandError> {
    let cmd = load_and_verify_command_provenance(store, ctx, expected_op, expected_params)?;
    verify_principal_not_revoked(store, &cmd.owner)?;
    Ok(cmd)
}

fn verify_human_command_provenance(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    op: &str,
    params: &Value,
) -> Result<String, AgentCommandError> {
    let cmd = load_and_verify_command_provenance(store, ctx, op, params)?;
    let owner = cmd.owner.trim().to_string();
    if !is_human_principal(&owner) {
        return Err(err_approval(format!(
            "mutating command '{}' ({op}) owned by '{owner}' requires human:* authorization",
            ctx.command_id
        )));
    }
    Ok(owner)
}

fn verify_human_admin_command_provenance(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    op: &str,
    params: &Value,
) -> Result<String, AgentCommandError> {
    let owner = verify_human_command_provenance(store, ctx, op, params)?;
    verify_active_human_owner(store, &owner).map_err(err_approval)?;
    Ok(owner)
}

fn require_owner_min_approver_role(
    lookup_id: &str,
    body: &Value,
) -> Result<(), AgentCommandError> {
    let (policy, _) = ApprovalPolicy::from_node_body(body, PolicyRole::Owner).map_err(|e| {
        err_approval(format!(
            "approval node '{lookup_id}' invalid approval_policy: {e}"
        ))
    })?;
    if policy.min_approver_role < PolicyRole::Owner {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' min_approver_role '{}' must be 'owner'",
            policy.min_approver_role.as_str()
        )));
    }
    for raw in [
        body.get("min_approver_role"),
        body.pointer("/approval_policy/min_approver_role"),
    ]
    .into_iter()
    .flatten()
    .filter(|v| !v.is_null())
    {
        let role_str = raw.as_str().ok_or_else(|| {
            err_approval(format!(
                "approval node '{lookup_id}' min_approver_role must be a string"
            ))
        })?;
        let role = PolicyRole::parse(role_str).map_err(|e| {
            err_approval(format!(
                "approval node '{lookup_id}' invalid min_approver_role: {e}"
            ))
        })?;
        if role < PolicyRole::Owner {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' min_approver_role '{}' must be 'owner'",
                role.as_str()
            )));
        }
    }
    Ok(())
}

fn verify_pinned_one_way_approval(
    ctx: &CommandContext,
    expected_op: &str,
    params: &Value,
) -> Result<String, AgentCommandError> {
    let ctx_store = resolve_command_backend(&ctx.store);
    if ctx.door != DoorClass::OneWay {
        return Err(err_approval(format!(
            "command '{}' ({expected_op}) requires DoorClass::OneWay approval",
            ctx.command_id
        )));
    }
    if ctx.op.trim() != expected_op {
        return Err(err_approval(format!(
            "command '{}' context op '{}' does not match '{expected_op}'",
            ctx.command_id, ctx.op
        )));
    }
    let cmd = load_and_verify_command(ctx_store.as_ref(), ctx, expected_op, params)?;
    if cmd.door != DoorClass::OneWay {
        return Err(err_approval(format!(
            "command '{}' ({expected_op}) requires door='one_way'",
            cmd.id
        )));
    }
    verify_one_way_approval_backend(ctx_store.as_ref(), &cmd, ctx.now_ms)
        .map_err(|e| AgentCommandError::new(e.code, redact_secrets(&e.message)))?;

    let appr = cmd
        .approval
        .as_ref()
        .ok_or_else(|| err_approval("missing verified human approval"))?;
    let approved_by = appr.approved_by.trim();
    verify_active_human_owner(ctx_store.as_ref(), approved_by).map_err(err_approval)?;

    let ref_id = appr.approval_ref.trim();
    let ref_is_store_node = ref_id.starts_with("inbox:")
        || ref_id.starts_with("approval:")
        || ref_id.starts_with("node:");
    let lookup_id = ref_id.strip_prefix("node:").unwrap_or(ref_id);
    let anode = ctx_store
        .node_get(lookup_id)
        .map_err(|e| err_approval(format!("approval node lookup failed: {e}")))?;

    let Some(anode) = anode else {
        if ref_is_store_node
            || !is_human_principal(&cmd.owner)
            || cmd.owner.trim() != approved_by
        {
            return Err(err_approval(format!(
                "one_way command '{}' missing referenced approval node '{lookup_id}'",
                ctx.command_id
            )));
        }
        return Ok(approved_by.to_string());
    };
    if anode.deleted {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' is deleted"
        )));
    }

    require_owner_min_approver_role(lookup_id, &anode.body)?;

    let target_cmd = anode
        .body
        .get("command_id")
        .or_else(|| anode.body.get("cmd_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err_approval(format!(
                "approval node '{lookup_id}' is missing mandatory command_id"
            ))
        })?;
    if target_cmd != cmd.id {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' targets '{target_cmd}', not '{}'",
            cmd.id
        )));
    }
    let op_pinned = anode
        .body
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if op_pinned != Some(expected_op) {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' must pin op '{expected_op}'"
        )));
    }
    let expected_sha = sha256_hex_json(params);
    let psha = anode
        .body
        .get("params_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err_approval(format!(
                "approval node '{lookup_id}' missing mandatory params_sha256 pin"
            ))
        })?;
    if !psha.eq_ignore_ascii_case(&expected_sha) {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' params_sha256 mismatch"
        )));
    }

    Ok(approved_by.to_string())
}

fn schema_marks_secret(schema: Option<&Value>) -> bool {
    let Some(obj) = schema.and_then(Value::as_object) else {
        return false;
    };
    obj.get("x-control")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("secret"))
        || obj
            .get("format")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("password"))
        || obj.get("writeOnly").and_then(Value::as_bool) == Some(true)
}

fn reject_secret_keys_in_patch(
    val: &Value,
    schema: Option<&Value>,
    declared_secrets: &BTreeSet<String>,
    path: &mut Vec<String>,
) -> Result<(), AgentCommandError> {
    match val {
        Value::Object(map) => {
            let props = schema
                .and_then(Value::as_object)
                .and_then(|o| o.get("properties"))
                .and_then(Value::as_object);
            for (k, v) in map {
                path.push(k.clone());
                let child_schema = props.and_then(|p| p.get(k));
                let is_declared = declared_secrets
                    .iter()
                    .any(|sk| sk.eq_ignore_ascii_case(k));
                if is_secret_setting_key(k) || is_declared || schema_marks_secret(child_schema) {
                    return Err(err_invalid(format!(
                        "secret-bearing config key '{}' is forbidden in plugin.group.config; store secrets in SecretStore instead",
                        path.join(".")
                    )));
                }
                reject_secret_keys_in_patch(v, child_schema, declared_secrets, path)?;
                path.pop();
            }
        }
        Value::Array(arr) => {
            let item_schema = schema
                .and_then(Value::as_object)
                .and_then(|o| o.get("items"));
            for (idx, item) in arr.iter().enumerate() {
                path.push(format!("[{idx}]"));
                reject_secret_keys_in_patch(item, item_schema, declared_secrets, path)?;
                path.pop();
            }
        }
        Value::String(s) if redact_secrets(s) != *s => {
            return Err(err_invalid(format!(
                "secret-like literal in config path '{}' is forbidden in plugin.group.config; store secrets in SecretStore instead",
                path.join(".")
            )));
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefaultModelSync<'a> {
    ReadOnly,
    AutoAssign,
    Reconcile { removed_model: Option<&'a str> },
}

fn load_projected_setup_reports(
    store: &dyn StoreBackend,
    skip_plugin: &str,
) -> Vec<PluginSetupReport> {
    let q = NodeQuery {
        tags: vec![PLUGIN_SETUP_NODE_TAG.to_string()],
        limit: Some(200),
        ..Default::default()
    };
    let Ok(nodes) = store.node_list(q) else {
        return Vec::new();
    };
    let mut reports = Vec::new();
    for node in nodes {
        if node.deleted || node.owner.trim() != HOST_SEAL_KEY_WRITER_PRINCIPAL {
            continue;
        }
        let Some(id_name) = node.id.strip_prefix("plugin_setup:") else {
            continue;
        };
        if id_name == skip_plugin {
            continue;
        }
        if let Ok(rep) = serde_json::from_value::<PluginSetupReport>(node.body) {
            if rep.plugin == id_name && rep.has_setup {
                reports.push(rep);
            }
        }
    }
    reports.sort_by(|a, b| {
        a.sort_order
            .unwrap_or(u32::MAX)
            .cmp(&b.sort_order.unwrap_or(u32::MAX))
            .then_with(|| a.plugin.cmp(&b.plugin))
    });
    reports
}

fn find_fallback_ready_model(store: &dyn StoreBackend, exclude_plugin: &str) -> Option<String> {
    load_projected_setup_reports(store, exclude_plugin)
        .into_iter()
        .filter(|r| r.is_harness_provider && r.enabled && r.state == PluginSetupState::Ready)
        .find_map(|r| pick_report_default_model(&r))
}

fn refresh_sibling_active_default_nodes(
    store: &dyn StoreBackend,
    caller: &Caller,
    skip_plugin: &str,
    active_default: Option<&str>,
) {
    for mut rep in load_projected_setup_reports(store, skip_plugin) {
        if apply_active_default_model(&mut rep, active_default) {
            let _ = sync_plugin_setup_node(store, caller, &rep);
        }
    }
}

fn emit_setup_updated(store: &dyn StoreBackend, caller: &Caller, plugin: &str, action: &str) {
    let _ = store.emit_event(
        caller,
        "plugin.setup_updated",
        "plugin_setup",
        Some(json!({ "plugin": plugin, "action": action })),
    );
}

fn reject_if_builtin_plugin(store: &dyn StoreBackend, name: &str) -> Result<(), AgentCommandError> {
    let rows = list_plugins(store).map_err(err_failed)?;
    if rows
        .iter()
        .any(|r| r.name == name && !r.removed && r.source == "builtin")
    {
        return Err(err_invalid(format!(
            "built-in core plugin '{name}' is managed by the host runtime"
        )));
    }
    Ok(())
}

fn is_plugin_record_config_disabled(
    rec: &PluginRecord,
    root_obj: Option<&Map<String, Value>>,
    cfg_disabled: &BTreeSet<String>,
) -> bool {
    if cfg_disabled.contains(&rec.name) {
        return true;
    }
    let Some(root) = root_obj else {
        return false;
    };
    let Some(plugins_tbl) = root.get("plugins").and_then(Value::as_object) else {
        return false;
    };
    if let Some(tbl) = plugins_tbl.get(&rec.name).and_then(Value::as_object) {
        if tbl.get("enabled").and_then(Value::as_bool) == Some(false) {
            return true;
        }
    }
    false
}

/// `plugin.setup.install` (`DoorClass::OneWay`, `op` + `params_sha256` pinned).
pub struct PluginSetupInstallHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginSetupInstallHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_SETUP_INSTALL
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_pinned_one_way_approval(ctx, OP_PLUGIN_SETUP_INSTALL, &params)?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            let mut req: HttpSetupInstallBody = serde_json::from_value(Value::Object(obj))
                .map_err(|e| err_invalid(format!("invalid plugin.setup.install params: {e}")))?;
            req.confirmed = true;

            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let out = api_install_plugin_binary(&env, &name, req)
                .await
                .map_err(map_setup_err)?;
            if out.executed {
                if let Some(ref rep) = out.setup {
                    let _ = sync_plugin_setup_node_blocking(ctx_store.as_ref(), &caller, rep);
                }
                emit_setup_updated(ctx_store.as_ref(), &caller, &name, "install");
                if let Some(ref host) = self.runtime.plugin_host {
                    host.notify_reconcile();
                }
            }
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `plugin.setup.uninstall` (`DoorClass::OneWay`, `op` + `params_sha256` pinned).
pub struct PluginSetupUninstallHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginSetupUninstallHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_SETUP_UNINSTALL
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_pinned_one_way_approval(ctx, OP_PLUGIN_SETUP_UNINSTALL, &params)?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            let mut req: HttpSetupUninstallBody = serde_json::from_value(Value::Object(obj))
                .map_err(|e| err_invalid(format!("invalid plugin.setup.uninstall params: {e}")))?;
            req.confirmed = true;

            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let out = api_uninstall_plugin_binary(&env, &name, req)
                .await
                .map_err(map_setup_err)?;
            if out.executed {
                if let Some(ref rep) = out.setup {
                    let _ = sync_plugin_setup_node_blocking(ctx_store.as_ref(), &caller, rep);
                }
                emit_setup_updated(ctx_store.as_ref(), &caller, &name, "uninstall");
                if let Some(ref host) = self.runtime.plugin_host {
                    host.notify_reconcile();
                }
            }
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `plugin.setup.verify` (`DoorClass::TwoWay`).
pub struct PluginSetupVerifyHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginSetupVerifyHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_SETUP_VERIFY
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_PLUGIN_SETUP_VERIFY,
                &params,
            )?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            let req: HttpSetupVerifyBody = serde_json::from_value(Value::Object(obj))
                .map_err(|e| err_invalid(format!("invalid plugin.setup.verify params: {e}")))?;

            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let mut opts = SetupVerifyOptions::default();
            // Derived ACP providers (`agy`, `opencode`, `muse`) are not registered as standalone
            // `PluginHost` instances; verify them via `HostSetupProbe`'s direct CLI auth probe.
            if !is_derived_acp_provider(&name) {
                if let Some(ref host) = self.runtime.plugin_host {
                    let host = Arc::clone(host);
                    opts = opts.with_rpc(Arc::new(move |plugin, method, timeout| {
                        let host = Arc::clone(&host);
                        Box::pin(async move {
                            Box::pin(host.call_rpc(&plugin, &method, json!({}), Some(timeout)))
                                .await
                        })
                    }));
                }
            }
            let mut out = api_verify_plugin_setup(&env, Arc::clone(&self.runtime.probe), &name, req, &opts)
                .await
                .map_err(map_setup_err)?;
            if let Some(ref mut rep) = out.setup {
                let _ = self.runtime.reconcile_and_sync_setup_blocking(
                    ctx_store.as_ref(),
                    &caller,
                    rep,
                    DefaultModelSync::AutoAssign,
                );
            }
            emit_setup_updated(ctx_store.as_ref(), &caller, &name, "verify");
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `plugin.setup.auth` (`DoorClass::TwoWay`, active human `Owner` only).
pub struct PluginSetupAuthHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginSetupAuthHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_SETUP_AUTH
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_PLUGIN_SETUP_AUTH,
                &params,
            )?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            let headless_or_remote = obj
                .remove("headless_or_remote")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut req: HttpSetupAuthBody = serde_json::from_value(Value::Object(obj))
                .map_err(|e| err_invalid(format!("invalid plugin.setup.auth params: {e}")))?;
            req.confirmed = true;

            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let opts = SetupAuthExecOptions {
                headless_or_remote,
                on_complete: None,
            };
            let mut out = api_setup_auth_action(
                &env,
                Arc::clone(&self.runtime.probe),
                &self.runtime.setup_auth,
                &name,
                req,
                &opts,
            )
            .await
            .map_err(map_setup_err)?;
            if let Some(ref mut rep) = out.setup {
                let _ = self.runtime.reconcile_and_sync_setup_blocking(
                    ctx_store.as_ref(),
                    &caller,
                    rep,
                    DefaultModelSync::AutoAssign,
                );
            }
            emit_setup_updated(ctx_store.as_ref(), &caller, &name, "auth");
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
            }
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `plugin.setup.auth.cancel` (`DoorClass::TwoWay`, active human `Owner` only).
pub struct PluginSetupAuthCancelHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginSetupAuthCancelHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_SETUP_AUTH_CANCEL
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_PLUGIN_SETUP_AUTH_CANCEL,
                &params,
            )?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            let session_id = obj
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let out = api_cancel_setup_auth(
                &env,
                Arc::clone(&self.runtime.probe),
                &self.runtime.setup_auth,
                &name,
                session_id.as_deref(),
            )
            .await
            .map_err(map_setup_err)?;
            if let Some(ref rep) = out.setup {
                let _ = sync_plugin_setup_node_blocking(ctx_store.as_ref(), &caller, rep);
            }
            emit_setup_updated(ctx_store.as_ref(), &caller, &name, "auth_cancel");
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
            }
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `plugin.toggle` (`DoorClass::TwoWay`).
pub struct PluginToggleHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginToggleHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_TOGGLE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let human_actor =
                verify_human_admin_command_provenance(ctx_store.as_ref(), ctx, OP_PLUGIN_TOGGLE, &params)?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            if !is_valid_plugin_ident(&name) {
                return Err(err_invalid("invalid plugin name"));
            }
            let enabled = match obj.get("enabled") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_bool()
                        .ok_or_else(|| err_invalid("enabled must be a boolean"))?,
                ),
            };
            reject_if_builtin_plugin(ctx_store.as_ref(), &name)?;

            let root_obj = load_merged_config_root(
                self.runtime.config_path.as_deref(),
                self.runtime.user_config_path.as_deref(),
            )
            .map_err(err_failed)?;
            let cfg_disabled = collect_disabled_group_names(root_obj.as_ref(), "agent");
            let existing_rec = list_plugins(ctx_store.as_ref())
                .map_err(err_failed)?
                .into_iter()
                .find(|r| r.name == name && !r.removed);
            let is_cfg_disabled = match existing_rec.as_ref() {
                Some(rec) => is_plugin_record_config_disabled(rec, root_obj.as_ref(), &cfg_disabled),
                None => cfg_disabled.contains(&name),
            };
            if is_cfg_disabled {
                return Err(err_failed(format!(
                    "plugin '{name}' is disabled in config.toml; re-enable its group(s) or edit config.toml"
                )));
            }

            let caller = Caller::new(&human_actor);
            let updated = set_plugin_enabled(ctx_store.as_ref(), &caller, &name, enabled)
                .map_err(err_failed)?
                .ok_or_else(|| err_invalid(format!("plugin '{name}' not found")))?;
            let agent_caller = Caller::new(&ctx.agent_principal);
            self.runtime.sync_setup_node_for_target(
                ctx_store.as_ref(),
                &agent_caller,
                &name,
                Some(updated.enabled),
            );
            let mut plugin_json = serde_json::to_value(&updated).map_err(|e| err_failed(e.to_string()))?;
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
                let runtime = host.status(&name);
                if let (Some(pobj), Some(rt)) = (plugin_json.as_object_mut(), runtime.as_ref()) {
                    pobj.insert("runtime".into(), json!(rt));
                }
                return Ok(redact_json(&json!({
                    "ok": true,
                    "plugin": plugin_json,
                    "runtime": runtime,
                    "lock_held": host.lock_held(),
                })));
            }
            Ok(redact_json(&json!({ "ok": true, "plugin": plugin_json })))
        })
    }
}

/// `plugin.restart` (`DoorClass::TwoWay`).
pub struct PluginRestartHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginRestartHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_RESTART
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(ctx_store.as_ref(), ctx, OP_PLUGIN_RESTART, &params)?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            if !is_valid_plugin_ident(&name) {
                return Err(err_invalid("invalid plugin name"));
            }
            reject_if_builtin_plugin(ctx_store.as_ref(), &name)?;
            let rec = list_plugins(ctx_store.as_ref())
                .map_err(err_failed)?
                .into_iter()
                .find(|r| r.name == name && !r.removed)
                .ok_or_else(|| err_invalid(format!("plugin '{name}' not found")))?;
            if !rec.enabled {
                return Err(err_failed(format!("plugin '{name}' is disabled")));
            }

            let caller = Caller::new(&ctx.agent_principal);
            let _ = ctx_store.emit_event(
                &caller,
                "plugin.restart_requested",
                &name,
                Some(json!({ "plugin": name, "requested_by": ctx.agent_principal })),
            );
            if let Some(ref host) = self.runtime.plugin_host {
                host.restart_plugin(&name);
                let runtime = host.status(&name);
                return Ok(redact_json(&json!({
                    "ok": true,
                    "plugin": name,
                    "runtime": runtime,
                    "lock_held": host.lock_held(),
                })));
            }
            Ok(redact_json(&json!({
                "ok": true,
                "plugin": name,
                "restarted": true,
            })))
        })
    }
}

/// `plugin.delete` (`DoorClass::OneWay`, `op` + `params_sha256` pinned).
pub struct PluginDeleteHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginDeleteHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_DELETE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let approved_by = verify_pinned_one_way_approval(ctx, OP_PLUGIN_DELETE, &params)?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            if !is_valid_plugin_ident(&name) {
                return Err(err_invalid("invalid plugin name"));
            }
            reject_if_builtin_plugin(ctx_store.as_ref(), &name)?;

            let caller = Caller::new(&approved_by);
            if !remove_plugin(ctx_store.as_ref(), &caller, &name).map_err(err_failed)? {
                return Err(err_invalid(format!("plugin '{name}' not found")));
            }
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
            }
            Ok(redact_json(&json!({ "ok": true, "removed": name })))
        })
    }
}

fn build_contract_graph_from_runtime(
    runtime: &PluginCommandRuntime,
    store: &dyn StoreBackend,
) -> Result<ContractGraph, AgentCommandError> {
    let entries = runtime.collect_setup_entries(store)?;
    let root_obj = load_merged_config_root(
        runtime.config_path.as_deref(),
        runtime.user_config_path.as_deref(),
    )
    .map_err(err_failed)?;
    let cfg_disabled = collect_disabled_group_names(root_obj.as_ref(), "agent");
    let mut cg = ContractGraph::new();
    for (spec, enabled) in &entries {
        let eff_enabled = *enabled && !cfg_disabled.contains(&spec.name);
        cg.ingest_spec(spec, eff_enabled, root_obj.as_ref());
    }
    Ok(cg)
}

/// `plugin.group.toggle` (`DoorClass::TwoWay`).
pub struct PluginGroupToggleHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginGroupToggleHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_GROUP_TOGGLE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let obj = parse_params_object(&params)?;
            let group = obj
                .get("group")
                .and_then(Value::as_str)
                .map(str::trim)
                .ok_or_else(|| err_invalid("plugin.group.toggle requires string 'group'"))?;
            if !is_valid_group_ident(group) {
                return Err(err_invalid("invalid plugin group name"));
            }
            let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let dry_run = obj.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            let force = obj.get("force").and_then(Value::as_bool).unwrap_or(false);
            let co_toggle = obj.get("co_toggle").and_then(Value::as_bool).unwrap_or(false);
            let scope = match obj.get("scope").and_then(Value::as_str).map(str::trim) {
                None | Some("") => EntityScope::Agent,
                Some(raw) => EntityScope::parse(raw)
                    .ok_or_else(|| err_invalid(format!("invalid scope '{raw}'")))?,
            };

            let cg = build_contract_graph_from_runtime(&self.runtime, ctx_store.as_ref())?;
            let impact = match cg.simulate_group_toggle(scope, group, enabled) {
                Ok(ok) => ok,
                Err(ToggleCheckError::Pinned { plugin, scope }) => {
                    return Err(err_approval(format!(
                        "plugin group '{plugin}' ({scope}) is pinned and cannot be disabled"
                    )));
                }
                Err(ToggleCheckError::NotFound { plugin, .. }) => {
                    return Err(err_invalid(format!("plugin group '{plugin}' not found")));
                }
            };
            let target_groups: Vec<String> = if co_toggle && !impact.connected_group.is_empty() {
                impact.connected_group.clone()
            } else {
                vec![group.to_string()]
            };
            if dry_run {
                return Ok(redact_json(&json!({
                    "ok": true,
                    "dry_run": true,
                    "applied": false,
                    "group": group,
                    "scope": scope.as_str(),
                    "enabled": enabled,
                    "toggled_groups": target_groups,
                    "requires_confirmation": impact.requires_confirmation(),
                    "blocking": impact.has_blocking(),
                    "impact": impact,
                })));
            }
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_PLUGIN_GROUP_TOGGLE,
                &params,
            )?;
            if !co_toggle && !force && impact.requires_confirmation() {
                return Err(err_failed(format!(
                    "toggling group '{group}' leaves incomplete plugin contracts (pass force=true or co_toggle=true)"
                )));
            }
            let cp = self.runtime.config_path.as_deref().ok_or_else(|| {
                err_invalid("config_path is not configured; cannot persist plugin group toggle")
            })?;
            set_plugin_groups_enabled(cp, scope, &target_groups, enabled).map_err(err_failed)?;
            let caller = Caller::new(&ctx.agent_principal);
            let override_en = (self.runtime.plugin_host.is_some()
                || self.runtime.plugins_override.is_some())
            .then_some(enabled);
            for g in &target_groups {
                self.runtime
                    .sync_setup_node_for_target(ctx_store.as_ref(), &caller, g, override_en);
            }
            let _ = ctx_store.emit_event(
                &caller,
                "plugin.group_toggled",
                group,
                Some(json!({
                    "group": group,
                    "scope": scope.as_str(),
                    "enabled": enabled,
                    "toggled_groups": target_groups,
                })),
            );
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
            }
            Ok(redact_json(&json!({
                "ok": true,
                "dry_run": false,
                "applied": true,
                "group": group,
                "scope": scope.as_str(),
                "enabled": enabled,
                "toggled_groups": target_groups,
            })))
        })
    }
}

/// `plugin.group.config` (`DoorClass::TwoWay`).
pub struct PluginGroupConfigHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for PluginGroupConfigHandler {
    fn op(&self) -> &str {
        OP_PLUGIN_GROUP_CONFIG
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_PLUGIN_GROUP_CONFIG,
                &params,
            )?;
            let obj = parse_params_object(&params)?;
            let group = obj
                .get("group")
                .and_then(Value::as_str)
                .map(str::trim)
                .ok_or_else(|| err_invalid("plugin.group.config requires string 'group'"))?;
            if !is_valid_group_ident(group) {
                return Err(err_invalid("invalid plugin group name"));
            }
            let patch = obj
                .get("config")
                .and_then(Value::as_object)
                .cloned()
                .ok_or_else(|| err_invalid("plugin.group.config requires JSON object 'config'"))?;
            let cp = self.runtime.config_path.as_deref().ok_or_else(|| {
                err_invalid("config_path is not configured; cannot persist plugin group config")
            })?;
            let scope = match obj.get("scope").and_then(Value::as_str).map(str::trim) {
                None | Some("") => EntityScope::Agent,
                Some(raw) => EntityScope::parse(raw)
                    .ok_or_else(|| err_invalid(format!("invalid scope '{raw}'")))?,
            };

            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let mut declared_secrets = BTreeSet::new();
            for (spec, _) in &entries {
                if spec.name == group || spec.groups.iter().any(|g| g.name == group) {
                    if let Some(ref setup) = spec.setup {
                        for sec in &setup.secrets {
                            declared_secrets.insert(sec.key.clone());
                        }
                    }
                }
            }
            let cg = build_contract_graph_from_runtime(&self.runtime, ctx_store.as_ref())?;
            let group_node = cg
                .group(scope, group)
                .ok_or_else(|| err_invalid(format!("plugin group '{group}' not found")))?;
            let schema = group_node.config_schema.as_ref();
            reject_secret_keys_in_patch(
                &Value::Object(patch.clone()),
                schema,
                &declared_secrets,
                &mut Vec::new(),
            )?;
            if group == "acp" {
                validate_acp_config_patch(&patch).map_err(err_invalid)?;
            }
            let effective =
                set_plugin_group_config(cp, scope, group, &patch, schema).map_err(err_invalid)?;

            let caller = Caller::new(&ctx.agent_principal);
            self.runtime
                .sync_setup_node_for_target(ctx_store.as_ref(), &caller, group, None);
            let keys: Vec<&String> = patch.keys().collect();
            let _ = ctx_store.emit_event(
                &caller,
                "plugin.group_config_updated",
                group,
                Some(json!({
                    "group": group,
                    "scope": scope.as_str(),
                    "keys": keys,
                })),
            );
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
            }
            Ok(redact_json(&json!({
                "ok": true,
                "group": group,
                "scope": scope.as_str(),
                "config": effective,
            })))
        })
    }
}

fn verify_human_owner_command_provenance(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    op: &str,
    params: &Value,
) -> Result<String, AgentCommandError> {
    let owner = verify_human_command_provenance(store, ctx, op, params)?;
    verify_active_human_owner(store, &owner).map_err(|_| {
        err_sealed_forbidden(format!(
            "command '{op}' requires active human Owner authorization"
        ))
    })?;
    Ok(owner)
}

fn parse_sealed_command_inputs(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    params: Value,
) -> Result<(HostSealEnvelope, String, String), AgentCommandError> {
    let client_op_id = ctx
        .client_op_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentCommandError::new(
                E_SEALED_ENVELOPE_INVALID,
                "sealed setup command requires non-empty client_op_id",
            )
            .with_details(json!({ "status": 400 }))
        })?
        .to_string();
    let store_uid = store
        .sync_meta()
        .map(|m| m.store_uid)
        .ok()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| {
            AgentCommandError::new(
                E_SEALED_ENVELOPE_INVALID,
                "unable to resolve store_uid for sealed setup command",
            )
            .with_details(json!({ "status": 400 }))
        })?;
    let envelope: HostSealEnvelope = serde_json::from_value(params).map_err(|_| {
        AgentCommandError::new(E_SEALED_ENVELOPE_INVALID, "invalid sealed envelope params JSON")
            .with_details(json!({ "status": 400 }))
    })?;
    Ok((envelope, store_uid, client_op_id))
}

/// `setup.secret_set_sealed` (`DoorClass::TwoWay`, human `Owner`, HPKE-sealed via
/// `system:host_seal_key`; zero plaintext ever enters `Store`).
pub struct SetupSecretSetSealedHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for SetupSecretSetSealedHandler {
    fn op(&self) -> &str {
        OP_SETUP_SECRET_SET_SEALED
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let _owner = verify_human_owner_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_SETUP_SECRET_SET_SEALED,
                &params,
            )?;
            let (envelope, store_uid, client_op_id) =
                parse_sealed_command_inputs(ctx_store.as_ref(), ctx, params)?;
            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let meta = SealedCommandMeta {
                store_uid: &store_uid,
                client_op_id: &client_op_id,
                now_ms: ctx.now_ms,
            };
            let mut out = api_setup_secret_set_sealed(
                &env,
                self.runtime.setup_auth.seal_keyring(),
                &envelope,
                meta,
            )
            .map_err(|e| {
                AgentCommandError::new(e.code, redact_secrets(&e.message))
                    .with_details(json!({ "status": e.status }))
            })?;
            let _ = self.runtime.reconcile_and_sync_setup_blocking(
                ctx_store.as_ref(),
                &caller,
                &mut out.setup,
                DefaultModelSync::AutoAssign,
            );
            emit_setup_updated(ctx_store.as_ref(), &caller, &out.plugin, "secret_put");
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
            }
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `setup.auth_callback_sealed` (`DoorClass::TwoWay`, human `Owner`, HPKE-sealed via
/// `system:host_seal_key`; delivers OAuth callback URL or OOB code to the 10-point validator).
pub struct SetupAuthCallbackSealedHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for SetupAuthCallbackSealedHandler {
    fn op(&self) -> &str {
        OP_SETUP_AUTH_CALLBACK_SEALED
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let _owner = verify_human_owner_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_SETUP_AUTH_CALLBACK_SEALED,
                &params,
            )?;
            let (envelope, store_uid, client_op_id) =
                parse_sealed_command_inputs(ctx_store.as_ref(), ctx, params)?;
            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let meta = SealedCommandMeta {
                store_uid: &store_uid,
                client_op_id: &client_op_id,
                now_ms: ctx.now_ms,
            };
            let out = api_setup_auth_callback_sealed(
                &env,
                Arc::clone(&self.runtime.probe),
                &self.runtime.setup_auth,
                &envelope,
                meta,
                &SetupAuthCallbackOptions::default(),
            )
            .await
            .map_err(|e| {
                let mut details = json!({ "status": e.status });
                if let (Some(rem), Some(obj)) = (e.remaining_attempts, details.as_object_mut()) {
                    obj.insert("remaining_attempts".into(), json!(rem));
                }
                AgentCommandError::new(e.code, redact_secrets(&e.message)).with_details(details)
            })?;
            let mut out = out;
            if !out.pending {
                if let Some(ref mut rep) = out.setup {
                    let _ = self.runtime.reconcile_and_sync_setup_blocking(
                        ctx_store.as_ref(),
                        &caller,
                        rep,
                        DefaultModelSync::AutoAssign,
                    );
                }
                emit_setup_updated(ctx_store.as_ref(), &caller, &out.plugin, "auth_callback");
                if let Some(ref host) = self.runtime.plugin_host {
                    host.notify_reconcile();
                }
            }
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `setup.list` (`DoorClass::Read`, human `Owner`): refreshes package setup readiness,
/// projects `plugin_setup:<name>` nodes, ensures `system:host_seal_key` is published when
/// executed by `agent:lead`, and returns the plaintext-free [`PluginsSetupOverview`].
pub struct SetupListHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for SetupListHandler {
    fn op(&self) -> &str {
        OP_SETUP_LIST
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_SETUP_LIST,
                &params,
            )?;
            if !params.is_null() {
                let mut obj = parse_params_object(&params)?;
                if let Some(v) = obj.remove("refresh") {
                    if !v.is_boolean() {
                        return Err(err_invalid("setup.list 'refresh' must be a boolean"));
                    }
                }
                if let Some(extra) = obj.keys().next() {
                    return Err(err_invalid(format!("unknown setup.list param '{extra}'")));
                }
            }
            let rt = Arc::clone(&self.runtime);
            let caller = Caller::new(&ctx.agent_principal);
            let boot_id = ctx.boot_id.clone();
            let now_ms = ctx.now_ms;
            let overview = tokio::task::spawn_blocking(move || {
                if let Err(err) =
                    rt.ensure_host_seal_key_published(ctx_store.as_ref(), &caller, &boot_id, now_ms)
                {
                    eprintln!("[setup] failed to publish {HOST_SEAL_KEY_NODE_ID}: {err}");
                }
                rt.sync_all_setup_nodes(ctx_store.as_ref(), &caller)
            })
            .await
            .map_err(|e| err_failed(format!("setup.list task panicked: {e}")))?
            .map_err(err_failed)?;
            let val = serde_json::to_value(&overview).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `setup.auth_status` (`DoorClass::Read`, human `Owner`): polls an active or completed CLI
/// auth session and syncs `plugin_setup:<name>` when a fresh setup report is evaluated.
pub struct SetupAuthStatusHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for SetupAuthStatusHandler {
    fn op(&self) -> &str {
        OP_SETUP_AUTH_STATUS
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_SETUP_AUTH_STATUS,
                &params,
            )?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            let force_refresh = match obj.remove("refresh") {
                None | Some(Value::Null) => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| err_invalid("setup.auth_status 'refresh' must be a boolean"))?,
            };
            if let Some(extra) = obj.keys().next() {
                return Err(err_invalid(format!(
                    "unknown setup.auth_status param '{extra}'"
                )));
            }
            let rt = Arc::clone(&self.runtime);
            let caller = Caller::new(&ctx.agent_principal);
            let out = tokio::task::spawn_blocking(move || {
                let entries = rt.collect_setup_entries(ctx_store.as_ref())?;
                let env = SetupApiEnv {
                    is_untrusted: false,
                    plugins: &entries,
                    secret_store: rt.secret_store.as_ref(),
                    probe: rt.probe.as_ref(),
                    executor: rt.executor.as_ref(),
                    store: Some((ctx_store.as_ref(), &caller)),
                };
                let mut res = api_get_setup_auth_status(&env, &rt.setup_auth, &name, force_refresh)
                    .map_err(map_setup_err)?;
                if let Some(ref mut rep) = res.setup {
                    let cfg_changed = rt.reconcile_default_model(
                        ctx_store.as_ref(),
                        &caller,
                        rep,
                        DefaultModelSync::AutoAssign,
                    );
                    let node_changed =
                        sync_plugin_setup_node(ctx_store.as_ref(), &caller, rep).unwrap_or(false);
                    if cfg_changed || node_changed {
                        emit_setup_updated(ctx_store.as_ref(), &caller, &name, "auth_status");
                    }
                }
                Ok::<_, AgentCommandError>(res)
            })
            .await
            .map_err(|e| err_failed(format!("setup.auth_status task panicked: {e}")))??;
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `setup.toggle_plugin` (`DoorClass::TwoWay`, human `Owner`): enables or disables a built-in
/// or installed setup package by persisting `[plugins.<group>].enabled` in `config.toml`,
/// reconciling any attached [`PluginHost`], and projecting the fresh `plugin_setup:<name>` node.
pub struct SetupTogglePluginHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for SetupTogglePluginHandler {
    fn op(&self) -> &str {
        OP_SETUP_TOGGLE_PLUGIN
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let human_actor = verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_SETUP_TOGGLE_PLUGIN,
                &params,
            )?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            if !is_valid_plugin_ident(&name) {
                return Err(err_invalid("invalid package name"));
            }
            let enabled = obj
                .remove("enabled")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| err_invalid("setup.toggle_plugin requires boolean 'enabled'"))?;
            if let Some(extra) = obj.keys().next() {
                return Err(err_invalid(format!(
                    "unknown setup.toggle_plugin param '{extra}'"
                )));
            }
            let cp = self
                .runtime
                .config_path
                .clone()
                .ok_or_else(|| {
                    err_invalid("config_path is not configured; cannot persist package toggle")
                })?;

            let rt = Arc::clone(&self.runtime);
            let caller = Caller::new(&ctx.agent_principal);
            let boot_id = ctx.boot_id.clone();
            let now_ms = ctx.now_ms;
            let (target_groups, hot_reloaded, rep, active_default) = tokio::task::spawn_blocking(move || {
                let entries = rt.collect_setup_entries(ctx_store.as_ref())?;
                let (spec, _) = entries
                    .into_iter()
                    .find(|(s, _)| s.name == name)
                    .ok_or_else(|| err_invalid(format!("package '{name}' not found")))?;
                let target_groups: Vec<String> = if spec.groups.is_empty() {
                    vec![spec.name.clone()]
                } else {
                    spec.groups.iter().map(|g| g.name.clone()).collect()
                };
                if !enabled {
                    let cg = build_contract_graph_from_runtime(&rt, ctx_store.as_ref())?;
                    for g in &target_groups {
                        match cg.simulate_group_toggle(EntityScope::Agent, g, false) {
                            Err(ToggleCheckError::Pinned { plugin, scope }) => {
                                return Err(err_approval(format!(
                                    "package group '{plugin}' ({scope}) is pinned and cannot be disabled"
                                )));
                            }
                            Ok(_) | Err(ToggleCheckError::NotFound { .. }) => {}
                        }
                    }
                }
                // Update any non-builtin Store registry row before mutating config.toml so a
                // Store rejection never leaves config.toml partially updated. Table `plugins`
                // requires a human or store caller (matching `PluginToggleHandler`).
                if let Ok(rows) = list_plugins(ctx_store.as_ref()) {
                    if rows
                        .iter()
                        .any(|r| r.name == name && !r.removed && r.source != "builtin")
                    {
                        let human_caller = Caller::new(&human_actor);
                        set_plugin_enabled(
                            ctx_store.as_ref(),
                            &human_caller,
                            &name,
                            Some(enabled),
                        )
                        .map_err(err_failed)?;
                    }
                }
                set_plugin_groups_enabled(&cp, EntityScope::Agent, &target_groups, enabled)
                    .map_err(err_failed)?;
                let hot_reloaded = if let Some(ref host) = rt.plugin_host {
                    host.notify_reconcile();
                    true
                } else {
                    false
                };
                let (fresh_spec, eff_enabled) =
                    if rt.plugin_host.is_none() && rt.plugins_override.is_none() {
                        rt.collect_setup_entries(ctx_store.as_ref())?
                            .into_iter()
                            .find(|(s, _)| s.name == name)
                            .unwrap_or((spec, enabled))
                    } else {
                        (spec, enabled)
                    };
                let mut rep = evaluate_plugin_setup(
                    &fresh_spec,
                    eff_enabled,
                    rt.secret_store.as_ref(),
                    rt.probe.as_ref(),
                );
                if rep.has_setup {
                    let sync_mode = if eff_enabled {
                        DefaultModelSync::AutoAssign
                    } else {
                        DefaultModelSync::Reconcile { removed_model: None }
                    };
                    rt.reconcile_default_model(ctx_store.as_ref(), &caller, &mut rep, sync_mode);
                    sync_plugin_setup_inbox_blocking(ctx_store.as_ref(), &rep, &caller);
                    sync_plugin_setup_node(ctx_store.as_ref(), &caller, &rep)
                        .map_err(err_failed)?;
                }
                if enabled {
                    if let Err(err) = rt.ensure_host_seal_key_published(
                        ctx_store.as_ref(),
                        &caller,
                        &boot_id,
                        now_ms,
                    ) {
                        eprintln!("[setup] failed to publish {HOST_SEAL_KEY_NODE_ID}: {err}");
                    }
                }
                emit_setup_updated(ctx_store.as_ref(), &caller, &name, "toggle");
                let active_default = rt.read_active_default_model();
                Ok::<_, AgentCommandError>((target_groups, hot_reloaded, rep, active_default))
            })
            .await
            .map_err(|e| err_failed(format!("setup.toggle_plugin task panicked: {e}")))??;

            let activation = if hot_reloaded {
                "hot_reloaded"
            } else {
                "saved_for_next_run"
            };
            Ok(redact_setup_json(&json!({
                "ok": true,
                "plugin": rep.plugin,
                "enabled": rep.enabled,
                "toggled_groups": target_groups,
                "hot_reloaded": hot_reloaded,
                "activation": activation,
                "active_default_model": active_default,
                "setup": rep,
            })))
        })
    }
}

/// `setup.secret_delete` (`DoorClass::OneWay`, `op` + `params_sha256` pinned, human `Owner`):
/// removes a stored secret (or revokes a package's global grant) from [`SecretStore`] without
/// ever touching or echoing secret plaintext, then refreshes `plugin_setup:<name>`.
pub struct SetupSecretDeleteHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for SetupSecretDeleteHandler {
    fn op(&self) -> &str {
        OP_SETUP_SECRET_DELETE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_pinned_one_way_approval(ctx, OP_SETUP_SECRET_DELETE, &params)?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            let query: HttpDeleteSecretQuery = serde_json::from_value(Value::Object(obj))
                .map_err(|e| err_invalid(format!("invalid setup.secret_delete params: {e}")))?;
            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let mut out = api_delete_plugin_secret(&env, &name, query).map_err(map_setup_err)?;
            let _ = self.runtime.reconcile_and_sync_setup_blocking(
                ctx_store.as_ref(),
                &caller,
                &mut out.setup,
                DefaultModelSync::ReadOnly,
            );
            emit_setup_updated(ctx_store.as_ref(), &caller, &out.plugin, "secret_delete");
            if let Some(ref host) = self.runtime.plugin_host {
                host.notify_reconcile();
            }
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// `setup.models` (`DoorClass::TwoWay`, human `Owner`/admin): adds or removes a custom model ID or
/// refreshes a provider's discovered model catalog (via its manifest-declared `https://` `/models`
/// validation endpoint when an API key is configured), then projects `plugin_setup:<name>`.
pub struct SetupModelsHandler {
    runtime: Arc<PluginCommandRuntime>,
}

impl CommandHandler for SetupModelsHandler {
    fn op(&self) -> &str {
        OP_SETUP_MODELS
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            verify_human_admin_command_provenance(
                ctx_store.as_ref(),
                ctx,
                OP_SETUP_MODELS,
                &params,
            )?;
            let mut obj = parse_params_object(&params)?;
            let name = extract_plugin_name(&mut obj)?;
            if !is_valid_plugin_ident(&name) {
                return Err(err_invalid("invalid package name"));
            }
            let req: HttpSetupModelsBody = serde_json::from_value(Value::Object(obj))
                .map_err(|e| err_invalid(format!("invalid setup.models params: {e}")))?;

            let entries = self.runtime.collect_setup_entries(ctx_store.as_ref())?;
            let caller = Caller::new(&ctx.agent_principal);
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: self.runtime.secret_store.as_ref(),
                probe: self.runtime.probe.as_ref(),
                executor: self.runtime.executor.as_ref(),
                store: Some((ctx_store.as_ref(), &caller)),
            };
            let opts = SetupVerifyOptions::default();
            let mut out = api_update_provider_models(
                &env,
                Arc::clone(&self.runtime.probe),
                &name,
                req,
                &opts,
            )
            .await
            .map_err(map_setup_err)?;
            let rt = Arc::clone(&self.runtime);
            let store_c = Arc::clone(&ctx_store);
            let caller_c = caller.clone();
            let out = tokio::task::spawn_blocking(move || {
                match out.action {
                    SetupModelsAction::SetDefault => {
                        let is_ready =
                            out.setup.enabled && out.setup.state == PluginSetupState::Ready;
                        if is_ready {
                            if let (Some(cp), Some(ref id)) = (rt.config_path.as_deref(), &out.model)
                            {
                                set_default_model(cp, Some(id), true).map_err(err_failed)?;
                                let active = rt.read_active_default_model();
                                refresh_sibling_active_default_nodes(
                                    store_c.as_ref(),
                                    &caller_c,
                                    &out.plugin,
                                    active.as_deref(),
                                );
                            }
                        } else {
                            let label =
                                out.setup.display_name.as_deref().unwrap_or(&out.plugin);
                            out.note = Some(format!(
                                "Saved as {label}'s default model. Enable and finish setup to make it the active default."
                            ));
                        }
                        rt.reconcile_default_model(
                            store_c.as_ref(),
                            &caller_c,
                            &mut out.setup,
                            DefaultModelSync::ReadOnly,
                        );
                    }
                    SetupModelsAction::Add | SetupModelsAction::Refresh => {
                        rt.reconcile_default_model(
                            store_c.as_ref(),
                            &caller_c,
                            &mut out.setup,
                            DefaultModelSync::AutoAssign,
                        );
                    }
                    SetupModelsAction::Toggle => {
                        rt.reconcile_default_model(
                            store_c.as_ref(),
                            &caller_c,
                            &mut out.setup,
                            DefaultModelSync::Reconcile { removed_model: None },
                        );
                    }
                    SetupModelsAction::Remove => {
                        let removed = out.model.clone();
                        rt.reconcile_default_model(
                            store_c.as_ref(),
                            &caller_c,
                            &mut out.setup,
                            DefaultModelSync::Reconcile {
                                removed_model: removed.as_deref(),
                            },
                        );
                    }
                }
                out.active_default_model = rt.read_active_default_model();
                sync_plugin_setup_node(store_c.as_ref(), &caller_c, &out.setup)
                    .map_err(err_failed)?;
                emit_setup_updated(store_c.as_ref(), &caller_c, &out.plugin, "models");
                Ok::<_, AgentCommandError>(out)
            })
            .await
            .map_err(|e| err_failed(format!("setup.models sync task panicked: {e}")))??;
            let val = serde_json::to_value(&out).map_err(|e| err_failed(e.to_string()))?;
            Ok(redact_setup_json(&val))
        })
    }
}

/// Registers all `plugin.*` and `setup.*` `CommandHandler`s in `packages/services` on
/// `registry`.
pub fn register_services_command_handlers(
    registry: &mut DefaultCommandHandlerRegistry,
    runtime: Arc<PluginCommandRuntime>,
) -> Result<(), String> {
    registry.register(Arc::new(PluginSetupInstallHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginSetupUninstallHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginSetupVerifyHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginSetupAuthHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginSetupAuthCancelHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SetupListHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SetupAuthStatusHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SetupTogglePluginHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SetupModelsHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SetupSecretSetSealedHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SetupSecretDeleteHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SetupAuthCallbackSealedHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginToggleHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginRestartHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginDeleteHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginGroupToggleHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(PluginGroupConfigHandler { runtime }))?;
    Ok(())
}
