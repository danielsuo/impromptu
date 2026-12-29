//! Non-native `impromptu-skills` `core::rpc` protocol runtime.

use crate::contract::{
    SkillsAppStartPayload, SkillsCompactionDonePayload, SkillsPluginConfig, SkillsReloadParams,
    SkillsReloadResult, SkillsToolCallPayload, SkillsToolDonePayload, SkillsTurnDonePayload,
    SkillsTurnStartPayload, EVENT_APP_START, EVENT_COMPACTION_DONE, EVENT_TOOL_CALL,
    EVENT_TOOL_DONE, EVENT_TURN_DONE, EVENT_TURN_START, METHOD_SKILLS_RELOAD, PLUGIN_NAME,
    PLUGIN_VERSION, SKILLS_CALLBACK_SPECS,
};
use crate::handlers::{evaluate_turn_store_gate, TurnStoreGate};
use crate::{handle_app_start, handle_compaction_done, handle_turn_start};
use crate::contract::{SkillsStatePatch as StatePatch, SkillsTurnState as State};
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, EventHandleResult, EventParams, HelloParams, PluginBuilder,
    StateView,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(feature = "store")]
use {
    crate::handlers::{has_non_null_turn_store, PrimaryGateHint},
    crate::store::{
        ensure_skill_tables, ensure_skill_tables_only, read_agent_skill_selection,
        read_channel_prompt_files, read_dynamic_skill_paths, read_role_skill_bindings,
        seed_skill_paths_from_config, sync_skills_state_to_store_inner,
    },
    crate::{
        resolve_path, ChannelPromptFiles, DynamicSkillPaths, RoleSkillBindings, SkillSelection,
        SkillsState,
    },
    impromptu_core::lock_or_recover,
    impromptu_core::plugin::{Capability, PluginPeerSlot},
    impromptu_core::state::{
        human_caller, is_loopback_store_target, is_memory_target, is_noop_target,
        is_remote_backend_origin, is_remote_origin_target, is_remote_store_target,
        is_valid_store_uid, opt_trimmed, parse_store_uri_scheme, redact_store_uri,
        redact_uri_passwords_in_text, socket_backend_matches, store_targets_match_with,
        try_resolve_store_profile_backend, validate_store_identifier,
        verify_pinned_store_uid_backend, BridgeStoreBackend, Caller, PluginStoreHost,
        StoreAccessMode, StoreBackend, StoreBackendKind, StoreProfile, StoreTarget,
        TurnRouteRequest, DEFAULT_STORE_ALIAS, PERMISSION_DENIED_PREFIX, STORE_ADMIN_TOKEN_ENV,
        STORE_AUTH_TOKEN_ENV, STORE_BACKEND_ENV_TARGET, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    },
    serde::Deserialize,
    std::collections::BTreeSet,
    std::path::{Path, PathBuf},
    std::time::Instant,
    tokio::sync::{watch, Semaphore},
};

const DEFAULT_STORE_OP_TIMEOUT: Duration = Duration::from_millis(2_500);
#[cfg(feature = "store")]
const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.skills";

#[cfg(feature = "store")]
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct StandaloneStoreAttachment {
    pub alias: String,
    pub path: Option<String>,
    pub mode: StoreAccessMode,
    pub profile: Option<StoreProfile>,
    pub store_uid: Option<String>,
    pub primary: bool,
}

#[cfg(feature = "store")]
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct StandaloneStorePluginSection {
    database: Option<String>,
    target: Option<String>,
    uri: Option<String>,
}

#[cfg(feature = "store")]
impl StandaloneStorePluginSection {
    fn configured_target(&self) -> Option<String> {
        opt_trimmed(self.uri.as_deref())
            .or_else(|| opt_trimmed(self.target.as_deref()))
            .or_else(|| opt_trimmed(self.database.as_deref()))
    }
}

#[cfg(feature = "store")]
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct StandaloneStoreConfig {
    backend: Option<String>,
    path: Option<String>,
    profile: Option<StoreProfile>,
    schema_mode: Option<String>,
    attachments: Vec<StandaloneStoreAttachment>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[cfg(feature = "store")]
const KNOWN_NON_PLUGIN_STORE_KEYS: &[&str] = &[
    "client_only",
    "principal",
    "role",
    "watch",
    "watch_targets",
    "watch_kinds",
    "watch_mentions",
    "watch_tags",
    "since_seq",
    "turn",
    "exclude_self",
];

#[cfg(feature = "store")]
fn validate_attachment_uid(att: &mut StandaloneStoreAttachment) -> Result<(), String> {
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

#[cfg(feature = "store")]
fn parse_standalone_stores_value(raw: &Value) -> Result<Vec<StandaloneStoreAttachment>, String> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(arr) => arr
            .iter()
            .map(|v| {
                let mut att: StandaloneStoreAttachment = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [[stores]] entry: {e}"))?;
                att.alias = validate_store_identifier("store alias", &att.alias)?;
                validate_attachment_uid(&mut att)?;
                Ok(att)
            })
            .collect(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                let alias = validate_store_identifier("store alias", k)?;
                let mut att: StandaloneStoreAttachment = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [stores.{alias}] entry: {e}"))?;
                let inner = att.alias.trim();
                if !inner.is_empty() && inner != alias {
                    return Err(format!(
                        "[stores.{alias}] alias '{inner}' does not match section key '{alias}'"
                    ));
                }
                att.alias = alias;
                validate_attachment_uid(&mut att)?;
                Ok(att)
            })
            .collect(),
        _ => Err(
            "[stores] must be an array of tables (`[[stores]]`) or table map (`[stores.<alias>]`)"
                .into(),
        ),
    }
}

#[cfg(feature = "store")]
impl StandaloneStoreConfig {
    fn load_from_path(cfg: Option<&Path>) -> Result<Self, String> {
        let Some(path) = cfg else {
            return Ok(Self::default());
        };
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(redact_uri_passwords_in_text(&format!(
                    "failed to read {}: {e}",
                    path.display()
                )));
            }
        };
        let fmt = impromptu_core::pkg::runtime::ConfigFormat::from_path(path);
        let root = impromptu_core::pkg::runtime::parse_config_str(Some(fmt.as_str()), &raw)
            .map_err(|e| redact_uri_passwords_in_text(&format!("{}: {e}", path.display())))?;
        let mut sc: Self = match impromptu_core::pkg::runtime::lookup_config_value(&root, "store") {
            None | Some(Value::Null) => Self::default(),
            Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                redact_uri_passwords_in_text(&format!(
                    "invalid [store] in {}: {e}",
                    path.display()
                ))
            })?,
        };
        if let Some(ref mode) = sc.schema_mode {
            if !matches!(mode.as_str(), "off" | "warn" | "strict") {
                return Err(redact_uri_passwords_in_text(&format!(
                    "invalid [store].schema_mode '{}' in {}",
                    mode,
                    path.display()
                )));
            }
        }
        for att in &mut sc.attachments {
            att.alias = validate_store_identifier("store alias", &att.alias)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
            validate_attachment_uid(att)?;
        }
        if let Some(raw_stores) = impromptu_core::pkg::runtime::lookup_config_value(&root, "stores")
        {
            let extra = parse_standalone_stores_value(raw_stores)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
            sc.attachments.extend(extra);
        }
        let mut seen = BTreeSet::new();
        for att in &sc.attachments {
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
        }
        Ok(sc)
    }

    fn parse_plugin_section(v: &Value) -> Option<StandaloneStorePluginSection> {
        v.is_object()
            .then(|| serde_json::from_value::<StandaloneStorePluginSection>(v.clone()).ok())
            .flatten()
    }

    fn plugin_section(&self, name: &str) -> Option<StandaloneStorePluginSection> {
        let low = name.trim().to_ascii_lowercase();
        if KNOWN_NON_PLUGIN_STORE_KEYS.contains(&low.as_str()) {
            return None;
        }
        let short = low
            .strip_suffix("_store")
            .or_else(|| low.strip_suffix("-store"))
            .unwrap_or(&low);
        self.extra
            .get(&low)
            .or_else(|| self.extra.get(short))
            .or_else(|| self.extra.get(&format!("{short}_store")))
            .and_then(Self::parse_plugin_section)
    }

    fn resolve_backend(&self) -> Result<StoreBackendKind, String> {
        if self.extra.contains_key("plugins") {
            return Err(
                "legacy [store.plugins] section is no longer supported; move entries under [plugins]"
                    .into(),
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
        if let Some((name, _)) = self.extra.iter().find(|(k, v)| {
            !KNOWN_NON_PLUGIN_STORE_KEYS.contains(&k.as_str())
                && Self::parse_plugin_section(v)
                    .and_then(|s| s.configured_target())
                    .is_some()
        }) {
            return StoreBackendKind::parse(name);
        }
        Ok(StoreBackendKind::Sqlite)
    }

    fn resolve_primary_target(&self) -> Result<Option<String>, String> {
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
                .find_map(|k| std::env::var(k).ok().and_then(|v| opt_trimmed(Some(&v))));
                let shared_env_target = std::env::var(STORE_BACKEND_ENV_TARGET)
                    .ok()
                    .and_then(|v| opt_trimmed(Some(&v)))
                    .filter(|t| {
                        scheme != "postgres"
                            || parse_store_uri_scheme(t).is_some_and(|(s, _)| {
                                s.eq_ignore_ascii_case("postgres")
                                    || s.eq_ignore_ascii_case("postgresql")
                            })
                    });
                let target = shared_env_target
                    .or(plugin_env_target)
                    .or(raw_path)
                    .or_else(|| sec.as_ref().and_then(|s| s.configured_target()))
                    .ok_or_else(|| {
                        format!(
                            "[store] backend = '{name}' requires a target URI in [store].path, [store.{scheme}], or {env_prefix}_URL"
                        )
                    })?;
                Ok(Some(target))
            }
        }
    }

    fn effective_attachments(&self) -> Result<Vec<StandaloneStoreAttachment>, String> {
        let default_target = self.resolve_primary_target()?;
        let has_single_path = default_target.is_some();
        if self.attachments.is_empty() {
            return Ok(if has_single_path {
                vec![StandaloneStoreAttachment {
                    alias: DEFAULT_STORE_ALIAS.into(),
                    path: default_target,
                    mode: StoreAccessMode::Rw,
                    profile: self.profile,
                    store_uid: None,
                    primary: true,
                }]
            } else {
                Vec::new()
            });
        }
        let mut out = Vec::with_capacity(self.attachments.len() + usize::from(has_single_path));
        let mut seen = BTreeSet::new();
        if has_single_path {
            seen.insert(DEFAULT_STORE_ALIAS.to_ascii_lowercase());
            out.push(StandaloneStoreAttachment {
                alias: DEFAULT_STORE_ALIAS.into(),
                path: default_target,
                mode: StoreAccessMode::Rw,
                profile: self.profile,
                store_uid: None,
                primary: false,
            });
        }
        for raw in &self.attachments {
            let mut att = raw.clone();
            att.alias = validate_store_identifier("store alias", &att.alias)?;
            validate_attachment_uid(&mut att)?;
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
            let valid_target = opt_trimmed(att.path.as_deref()).is_some_and(|p| {
                is_memory_target(&p) || is_remote_store_target(&p) || resolve_path(&p).is_some()
            });
            if !valid_target {
                return Err(format!(
                    "store attachment '{}' requires a valid path",
                    att.alias
                ));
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
            }
        }
        Ok(out)
    }
}

#[cfg(feature = "store")]
pub(crate) fn parse_resolved_store_target(raw: &str) -> Result<StoreTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("store target must not be empty".into());
    }
    if is_memory_target(trimmed) {
        return Ok(StoreTarget::Memory);
    }
    StoreTarget::parse_with(trimmed, |p| {
        if is_memory_target(p) || is_noop_target(p) {
            PathBuf::from(p)
        } else {
            resolve_path(p).unwrap_or_else(|| PathBuf::from(p))
        }
    })
    .map_err(|e| redact_uri_passwords_in_text(&e))
}

#[cfg(feature = "store")]
pub(crate) fn store_targets_match(a: &StoreTarget, b: &StoreTarget) -> bool {
    store_targets_match_with(a, b, |p| std::fs::canonicalize(p).ok())
}

#[cfg(feature = "store")]
pub(crate) fn load_standalone_store_attachments(
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> Result<Vec<StandaloneStoreAttachment>, String> {
    let Some(cp) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let cfg = StandaloneStoreConfig::load_from_path(Some(cp))
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    if cfg.attachments.is_empty() && (primary_target.is_some() || preconfigured) {
        let _ = cfg
            .resolve_backend()
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        return Ok(Vec::new());
    }
    if !cfg.attachments.is_empty()
        && cfg.resolve_primary_target().is_err()
        && matches!(
            cfg.resolve_backend()
                .map_err(|e| redact_uri_passwords_in_text(&e))?,
            StoreBackendKind::Plugin(_)
        )
        && cfg.path.as_deref().map(str::trim).is_none_or(str::is_empty)
    {
        let mut adjusted = cfg.clone();
        let has_prim_or_def = cfg
            .attachments
            .iter()
            .any(|a| a.primary || a.alias.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS));
        if let Some(StoreTarget::Uri(raw_u)) = primary_target {
            let matches_att = cfg.attachments.iter().any(|a| {
                a.path
                    .as_deref()
                    .is_some_and(|p| redact_store_uri(p.trim()) == redact_store_uri(raw_u))
            });
            if !has_prim_or_def && !matches_att && parse_store_uri_scheme(raw_u).is_some() {
                adjusted.path = Some(raw_u.clone());
                if adjusted.resolve_primary_target().is_ok() {
                    return adjusted
                        .effective_attachments()
                        .map_err(|e| redact_uri_passwords_in_text(&e));
                }
                adjusted.path = None;
            }
        }
        adjusted.backend = None;
        return adjusted
            .effective_attachments()
            .map_err(|e| redact_uri_passwords_in_text(&e));
    }
    cfg.effective_attachments()
        .map_err(|e| redact_uri_passwords_in_text(&e))
}

#[cfg(feature = "store")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct PrimaryStoreMeta {
    primary_alias: String,
    alias: String,
    has_config_attachments: bool,
    is_primary: bool,
    read_only: bool,
    configured_profile: Option<StoreProfile>,
    pinned_uids: Vec<(String, String)>,
    config_error: bool,
}

#[cfg(feature = "store")]
impl PrimaryStoreMeta {
    fn failed_closed() -> Self {
        Self {
            primary_alias: DEFAULT_STORE_ALIAS.into(),
            alias: DEFAULT_STORE_ALIAS.into(),
            has_config_attachments: false,
            is_primary: false,
            read_only: true,
            configured_profile: Some(StoreProfile::Shared),
            pinned_uids: Vec::new(),
            config_error: true,
        }
    }
}

#[cfg(feature = "store")]
fn parse_attachment_target(raw: &str) -> Result<StoreTarget, String> {
    parse_resolved_store_target(raw)
}

#[cfg(feature = "store")]
fn resolve_primary_store_meta(
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
) -> Result<PrimaryStoreMeta, String> {
    let atts = load_standalone_store_attachments(cfg_path, primary_target, true)
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    let Some(primary_att) = atts.iter().find(|a| a.primary).or_else(|| atts.first()) else {
        let configured_profile = match cfg_path {
            Some(cp) => {
                let cfg = StandaloneStoreConfig::load_from_path(Some(cp))
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                match (cfg.profile, opt_trimmed(cfg.path.as_deref()), primary_target) {
                    (Some(StoreProfile::Personal), Some(raw_p), Some(pt)) => {
                        let parsed = parse_attachment_target(&raw_p)?;
                        store_targets_match(&parsed, pt).then_some(StoreProfile::Personal)
                    }
                    (prof, _, _) => prof,
                }
            }
            None => None,
        };
        return Ok(PrimaryStoreMeta {
            primary_alias: DEFAULT_STORE_ALIAS.into(),
            alias: DEFAULT_STORE_ALIAS.into(),
            has_config_attachments: false,
            is_primary: true,
            read_only: false,
            configured_profile,
            pinned_uids: Vec::new(),
            config_error: false,
        });
    };

    let primary_alias = primary_att.alias.clone();
    let is_pri = |a: &StandaloneStoreAttachment| a.primary || a.alias == primary_alias;
    if let Some(pt) = primary_target {
        let mut hits = Vec::new();
        for att in &atts {
            if let Some(raw_p) = opt_trimmed(att.path.as_deref()) {
                let parsed = parse_attachment_target(&raw_p)?;
                if store_targets_match(&parsed, pt) {
                    hits.push(att);
                }
            }
        }
        if !hits.is_empty() {
            let is_primary = hits.iter().all(|a| is_pri(a));
            let read_only = hits.iter().any(|a| a.mode.is_read_only());
            let alias = hits
                .iter()
                .find(|a| is_pri(a))
                .copied()
                .unwrap_or(hits[0])
                .alias
                .clone();
            let configured_profile = if !is_primary
                || hits.iter().any(|a| a.profile == Some(StoreProfile::Shared))
            {
                Some(StoreProfile::Shared)
            } else {
                hits.iter().find_map(|a| a.profile)
            };
            let pinned_uids = hits
                .iter()
                .filter_map(|a| opt_trimmed(a.store_uid.as_deref()).map(|u| (a.alias.clone(), u)))
                .collect();
            return Ok(PrimaryStoreMeta {
                primary_alias,
                alias,
                has_config_attachments: true,
                is_primary,
                read_only,
                configured_profile,
                pinned_uids,
                config_error: false,
            });
        }
    }

    // Never widen an unmatched explicit `store_target` with `primary_att`'s `profile = "personal"`.
    let configured_profile = if primary_target.is_some() {
        (primary_att.profile == Some(StoreProfile::Shared)).then_some(StoreProfile::Shared)
    } else {
        primary_att.profile
    };
    let pinned_uids = opt_trimmed(primary_att.store_uid.as_deref())
        .map(|u| (primary_att.alias.clone(), u))
        .into_iter()
        .collect();
    Ok(PrimaryStoreMeta {
        primary_alias: primary_alias.clone(),
        alias: primary_alias,
        has_config_attachments: true,
        is_primary: true,
        read_only: primary_att.mode.is_read_only(),
        configured_profile,
        pinned_uids,
        config_error: false,
    })
}

#[cfg(feature = "store")]
fn load_primary_store_meta(
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
) -> PrimaryStoreMeta {
    match resolve_primary_store_meta(cfg_path, primary_target) {
        Ok(meta) => meta,
        Err(err) => {
            eprintln!(
                "[skills] failed to load store config (defaulting to shared): {}",
                redact_uri_passwords_in_text(&err)
            );
            PrimaryStoreMeta::failed_closed()
        }
    }
}

#[cfg(feature = "store")]
fn host_allows_personal(raw_sp: &str, meta: &PrimaryStoreMeta, bridged: bool) -> bool {
    if meta.config_error || !meta.is_primary || meta.configured_profile == Some(StoreProfile::Shared)
    {
        return false;
    }
    let origin_remote = is_remote_origin_target(raw_sp);
    // `BridgeStoreBackend` hides the underlying `StoreOpenResult.path` and `is_distributed()`, so
    // a remote-origin bridged target defaults to `Shared` unless explicitly configured `Personal`
    // (which still probes live `store:meta` and `store_members`).
    if bridged && origin_remote {
        return meta.configured_profile == Some(StoreProfile::Personal);
    }
    !origin_remote
        || meta.configured_profile == Some(StoreProfile::Personal)
        || is_loopback_store_target(raw_sp)
}

#[cfg(feature = "store")]
fn try_resolve_bridge_profile(
    store: &dyn StoreBackend,
    raw_sp: &str,
    meta: &PrimaryStoreMeta,
    bridged: bool,
) -> Result<StoreProfile, String> {
    if meta.config_error {
        return Ok(StoreProfile::Shared);
    }
    let is_remote = is_remote_origin_target(raw_sp) || is_remote_backend_origin(store);
    if bridged && is_remote && meta.configured_profile != Some(StoreProfile::Personal) {
        return Ok(StoreProfile::Shared);
    }
    let store_path = store.path().map(|p| p.to_string_lossy());
    let target = match store_path.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(sp)
            if is_loopback_store_target(raw_sp)
                && !is_loopback_store_target(sp)
                && redact_store_uri(raw_sp) != sp =>
        {
            Some(sp)
        }
        _ => Some(raw_sp),
    };
    try_resolve_store_profile_backend(store, meta.is_primary, is_remote, target, meta.configured_profile)
}

#[cfg(feature = "store")]
fn resolve_bridge_profile(
    store: &dyn StoreBackend,
    raw_sp: &str,
    meta: &PrimaryStoreMeta,
    bridged: bool,
) -> StoreProfile {
    match try_resolve_bridge_profile(store, raw_sp, meta, bridged) {
        Ok(profile) => profile,
        Err(err) => {
            eprintln!(
                "[skills] failed to resolve store profile (defaulting to shared): {}",
                redact_uri_passwords_in_text(&err)
            );
            StoreProfile::Shared
        }
    }
}

#[cfg(feature = "store")]
fn is_permission_denied(err: &str) -> bool {
    err.starts_with(PERMISSION_DENIED_PREFIX.trim_end())
}

#[cfg(feature = "store")]
fn lookup_non_empty_env(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key)
        .and_then(|v| opt_trimmed(Some(v)))
        .or_else(|| std::env::var(key).ok().and_then(|v| opt_trimmed(Some(&v))))
}

#[cfg(feature = "store")]
fn has_ambient_store_auth(env: &BTreeMap<String, String>) -> bool {
    lookup_non_empty_env(env, STORE_AUTH_TOKEN_ENV).is_some()
        || lookup_non_empty_env(env, STORE_ADMIN_TOKEN_ENV).is_some()
}

#[cfg(feature = "store")]
fn primary_sqlite_socket(
    socket_override: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let env_sock = std::env::var(STORE_SOCKET_ENV)
        .ok()
        .and_then(|v| opt_trimmed(Some(&v)))
        .map(PathBuf::from);
    let candidate = socket_override
        .map(Path::to_path_buf)
        .or_else(|| env_sock.clone())?;
    let is_env_sock = socket_override.is_none() && env_sock.as_deref() == Some(candidate.as_path());
    let env_backend = lookup_non_empty_env(env, STORE_SOCKET_BACKEND_ENV);
    (!is_env_sock || socket_backend_matches(&StoreBackendKind::Sqlite, env_backend.as_deref()))
        .then_some(candidate)
}

#[cfg(feature = "store")]
fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
    timeout: Duration,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method: &str, params: Value| {
            let slot = slot.clone();
            let method = method.to_string();
            let cancel = slot.stop.clone();
            handle.block_on(async move {
                let peer = tokio::time::timeout(timeout, slot.wait())
                    .await
                    .map_err(|_| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "timed out waiting for Store bridge peer",
                        )
                    })?
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "Store bridge peer unavailable",
                        )
                    })?
                    .clone();
                peer.call(&method, params, Some(timeout), Some(cancel))
                    .await
            })
        },
    )))
}

#[cfg(feature = "store")]
#[derive(Clone)]
struct StoreBridgeSpec {
    raw_sp: String,
    target: StoreTarget,
    target_is_noop: bool,
    meta: PrimaryStoreMeta,
    principal: String,
    role: Option<String>,
    cfg_path: Option<PathBuf>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
    bridge_can_tables: bool,
    bridge_can_graph_read: bool,
    timeout: Duration,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    peer_slot: Option<PluginPeerSlot>,
}

#[cfg(feature = "store")]
fn hello_config_path(hello: &HelloParams) -> Option<PathBuf> {
    hello.host.config_path.clone().or_else(|| {
        std::env::var_os("IMP_CONFIG_PATH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    })
}

#[cfg(feature = "store")]
impl StoreBridgeSpec {
    fn from_hello(
        hello: &HelloParams,
        bridged: bool,
        env: &BTreeMap<String, String>,
    ) -> Result<Option<Self>, String> {
        let raw_sp = hello
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("IMP_STORE_TARGET")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                std::env::var("IMP_STORE_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        let Some(raw_sp) = raw_sp else {
            return Ok(None);
        };
        let target_is_noop = is_noop_target(&raw_sp);
        let target = parse_resolved_store_target(&raw_sp)?;
        let cfg_path = hello_config_path(hello);
        let meta = if bridged && target_is_noop {
            PrimaryStoreMeta {
                primary_alias: DEFAULT_STORE_ALIAS.into(),
                alias: DEFAULT_STORE_ALIAS.into(),
                has_config_attachments: false,
                is_primary: true,
                read_only: false,
                configured_profile: None,
                pinned_uids: Vec::new(),
                config_error: false,
            }
        } else {
            load_primary_store_meta(cfg_path.as_deref(), Some(&target))
        };
        let principal = hello
            .host
            .principal
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("IMP_PRINCIPAL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| {
                let t = hello.agent_id.trim();
                if t.is_empty() {
                    "agent".into()
                } else {
                    t.into()
                }
            });
        let role = hello
            .host
            .role
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| lookup_non_empty_env(env, "IMP_ROLE"));
        let bridge_can_tables = hello
            .granted
            .iter()
            .any(|c| c == Capability::Tables.as_str());
        let bridge_can_graph_read = hello
            .granted
            .iter()
            .any(|c| c == Capability::GraphRead.as_str());
        Ok(Some(Self {
            raw_sp,
            target,
            target_is_noop,
            meta,
            principal,
            role,
            cfg_path,
            store_socket: None,
            env: env.clone(),
            bridge_can_tables,
            bridge_can_graph_read,
            timeout: DEFAULT_STORE_OP_TIMEOUT,
            store_host: None,
            peer_slot: None,
        }))
    }
}

#[cfg(feature = "store")]
struct StoreSnapshot {
    dyn_val: Value,
    sel_val: Value,
    role_bind_val: Value,
    chan_prompts_val: Option<Value>,
}

#[cfg(feature = "store")]
impl StoreSnapshot {
    fn apply(self, app: &mut State, patch: &mut StatePatch) {
        for (key, val) in [
            (DynamicSkillPaths::KEY, self.dyn_val),
            (SkillSelection::KEY, self.sel_val),
            (RoleSkillBindings::KEY, self.role_bind_val),
        ] {
            app.plugin_state.insert(key.into(), val.clone());
            patch.plugin_state_patch.insert(key.into(), val);
        }
        if let Some(cp) = self.chan_prompts_val {
            app.plugin_state
                .insert(ChannelPromptFiles::KEY.into(), cp.clone());
            patch
                .plugin_state_patch
                .insert(ChannelPromptFiles::KEY.into(), cp);
        }
    }
}

#[cfg(feature = "store")]
fn sync_key_parts(val: &Value) -> (&Value, u64) {
    let gen = val
        .get("reload_generation")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(1);
    (val.get("available").unwrap_or(&Value::Null), gen)
}

#[cfg(feature = "store")]
fn sync_key_matches(last: &Mutex<Option<(Value, u64)>>, val: &Value) -> bool {
    let (avail, gen) = sync_key_parts(val);
    let guard = lock_or_recover(last);
    guard
        .as_ref()
        .is_some_and(|(prev_avail, prev_gen)| *prev_gen == gen && avail == prev_avail)
}

#[cfg(feature = "store")]
enum BridgeOpenError {
    Unavailable(String),
    Fatal(String),
}

#[cfg(feature = "store")]
fn open_primary_store_with_host(
    host: &dyn PluginStoreHost,
    spec: &StoreBridgeSpec,
    open_ro: bool,
) -> Result<Arc<dyn StoreBackend>, String> {
    let map_err = |e: String| format!("skills store open: {}", redact_uri_passwords_in_text(&e));
    if open_ro {
        let fallback_caller = Caller::new(if spec.principal.is_empty() {
            PLUGIN_NAME
        } else {
            &spec.principal
        });
        let is_mem = matches!(&spec.target, StoreTarget::Memory)
            || matches!(&spec.target, StoreTarget::Sqlite(p) if is_memory_target(&p.to_string_lossy()));
        if is_mem {
            if let Some(sock) = primary_sqlite_socket(spec.store_socket.as_deref(), &spec.env) {
                let mem_target = StoreTarget::Memory;
                let opts = TurnRouteRequest {
                    label: PLUGIN_NAME,
                    cfg_path: spec.cfg_path.as_deref(),
                    primary_target: Some(&mem_target),
                    primary_socket: Some(sock.as_path()),
                    cfg_store_id: None,
                    preconfigured: false,
                    fallback_caller: &fallback_caller,
                };
                return host
                    .open_primary_read_only(&spec.meta.alias, &mem_target, &opts)
                    .map_err(map_err);
            }
        }
        let opts = TurnRouteRequest {
            label: PLUGIN_NAME,
            cfg_path: spec.cfg_path.as_deref(),
            primary_target: Some(&spec.target),
            primary_socket: spec.store_socket.as_deref(),
            cfg_store_id: None,
            preconfigured: false,
            fallback_caller: &fallback_caller,
        };
        return host
            .open_primary_read_only(&spec.meta.alias, &spec.target, &opts)
            .map_err(|e| redact_uri_passwords_in_text(&e));
    }
    host.open_from_config_with_socket(
        &spec.target,
        spec.cfg_path.as_deref(),
        spec.store_socket.as_deref(),
    )
    .map_err(map_err)
}

#[cfg(feature = "store")]
struct SkillsStoreBridge {
    store: Option<Arc<dyn StoreBackend>>,
    bridged: bool,
    raw_sp: String,
    meta: PrimaryStoreMeta,
    is_personal: AtomicBool,
    principal: String,
    role: Option<String>,
    cfg_path: Option<PathBuf>,
    env: BTreeMap<String, String>,
    tables_ensured: AtomicBool,
    last_synced: Mutex<Option<(Value, u64)>>,
}

#[cfg(feature = "store")]
impl SkillsStoreBridge {
    fn suppressed_shared(spec: &StoreBridgeSpec) -> Self {
        Self {
            store: None,
            bridged: spec.store_host.is_none(),
            raw_sp: spec.raw_sp.clone(),
            meta: spec.meta.clone(),
            is_personal: AtomicBool::new(false),
            principal: spec.principal.clone(),
            role: spec.role.clone(),
            cfg_path: spec.cfg_path.clone(),
            env: spec.env.clone(),
            tables_ensured: AtomicBool::new(false),
            last_synced: Mutex::new(None),
        }
    }

    fn open(
        spec: &StoreBridgeSpec,
        rt_handle: Option<tokio::runtime::Handle>,
    ) -> Result<Self, BridgeOpenError> {
        if spec.meta.config_error {
            return Ok(Self::suppressed_shared(spec));
        }
        if let Some(ref host) = spec.store_host {
            let allows_personal = host_allows_personal(&spec.raw_sp, &spec.meta, false);
            if !allows_personal && spec.meta.pinned_uids.is_empty() {
                return Ok(Self::suppressed_shared(spec));
            }
            let open_ro = spec.meta.read_only || !allows_personal;
            let store = open_primary_store_with_host(host.as_ref(), spec, open_ro)
                .map_err(BridgeOpenError::Unavailable)?;
            for (alias, uid) in &spec.meta.pinned_uids {
                verify_pinned_store_uid_backend(alias, store.as_ref(), uid)
                    .map_err(|e| BridgeOpenError::Fatal(redact_uri_passwords_in_text(&e)))?;
            }
            let profile = resolve_bridge_profile(store.as_ref(), &spec.raw_sp, &spec.meta, false);
            if !profile.is_personal() {
                return Ok(Self::suppressed_shared(spec));
            }
            return Ok(Self {
                store: Some(store),
                bridged: false,
                raw_sp: spec.raw_sp.clone(),
                meta: spec.meta.clone(),
                is_personal: AtomicBool::new(true),
                principal: spec.principal.clone(),
                role: spec.role.clone(),
                cfg_path: spec.cfg_path.clone(),
                env: spec.env.clone(),
                tables_ensured: AtomicBool::new(false),
                last_synced: Mutex::new(None),
            });
        }

        // Standalone OOP reverse-RPC mode over `BridgeStoreBackend`.
        if spec.target_is_noop {
            return Ok(Self::suppressed_shared(spec));
        }
        let allows_personal = host_allows_personal(&spec.raw_sp, &spec.meta, true);
        let has_pinned = !spec.meta.pinned_uids.is_empty();
        let can_verify_uid = has_pinned && (spec.bridge_can_tables || spec.bridge_can_graph_read);
        let can_access_skills =
            allows_personal && spec.bridge_can_tables && spec.bridge_can_graph_read;
        if !can_verify_uid && !can_access_skills {
            return Ok(Self::suppressed_shared(spec));
        }
        let peer_slot = spec.peer_slot.clone().ok_or_else(|| {
            BridgeOpenError::Unavailable("Store bridge peer unavailable".into())
        })?;
        let handle = rt_handle.ok_or_else(|| {
            BridgeOpenError::Unavailable("Store bridge runtime unavailable".into())
        })?;
        let store = build_bridge_store_backend(peer_slot, handle, spec.timeout);
        for (alias, uid) in &spec.meta.pinned_uids {
            verify_pinned_store_uid_backend(alias, store.as_ref(), uid)
                .map_err(|e| BridgeOpenError::Fatal(redact_uri_passwords_in_text(&e)))?;
        }
        if !can_access_skills {
            return Ok(Self::suppressed_shared(spec));
        }
        let profile = try_resolve_bridge_profile(store.as_ref(), &spec.raw_sp, &spec.meta, true)
            .map_err(|e| BridgeOpenError::Unavailable(redact_uri_passwords_in_text(&e)))?;
        if !profile.is_personal() {
            return Ok(Self::suppressed_shared(spec));
        }
        Ok(Self {
            store: Some(store),
            bridged: true,
            raw_sp: spec.raw_sp.clone(),
            meta: spec.meta.clone(),
            is_personal: AtomicBool::new(true),
            principal: spec.principal.clone(),
            role: spec.role.clone(),
            cfg_path: spec.cfg_path.clone(),
            env: spec.env.clone(),
            tables_ensured: AtomicBool::new(false),
            last_synced: Mutex::new(None),
        })
    }

    fn is_personal(&self) -> bool {
        self.is_personal.load(Ordering::Acquire)
    }

    fn ensure_tables_once(&self, store: &dyn StoreBackend) -> Result<(), String> {
        if !self.is_personal()
            || self.meta.read_only
            || self.tables_ensured.load(Ordering::Acquire)
        {
            return Ok(());
        }
        // Standalone bridged OOP intentionally omits `graph.write` and creates strictly its 4
        // declared skill tables without mutating legacy `skills:*` graph nodes.
        if self.bridged {
            ensure_skill_tables_only(store)?;
        } else {
            ensure_skill_tables(store)?;
        }
        self.tables_ensured.store(true, Ordering::Release);
        Ok(())
    }

    fn seed_and_inject(
        &self,
        channel: Option<&str>,
        allow_write: bool,
    ) -> Result<Option<StoreSnapshot>, String> {
        let Some(ref store) = self.store else {
            return Ok(None);
        };
        let store = store.as_ref();
        if !self.is_personal() {
            return Ok(None);
        }
        if allow_write && !self.meta.read_only {
            let scoped = self.bridged || has_ambient_store_auth(&self.env);
            let caller = if self.bridged {
                Caller::raw(BRIDGE_CALLER_PRINCIPAL)
            } else {
                human_caller()
            };
            let ensured = match self.ensure_tables_once(store) {
                Ok(()) => true,
                Err(e) if self.bridged && is_permission_denied(&e) => false,
                Err(e) => return Err(redact_uri_passwords_in_text(&e)),
            };
            if ensured {
                if let Err(e) =
                    seed_skill_paths_from_config(store, &caller, self.cfg_path.as_deref())
                {
                    if !scoped || !is_permission_denied(&e) {
                        return Err(redact_uri_passwords_in_text(&e));
                    }
                }
            }
        }
        let mut snap = self.refresh_state(allow_write)?;
        if let (Some(ref mut s), Some(ch)) = (
            snap.as_mut(),
            channel.map(str::trim).filter(|c| !c.is_empty()),
        ) {
            let cp = read_channel_prompt_files(store, Some(ch))?;
            if !cp.prompt_files.is_empty() {
                s.chan_prompts_val = Some(
                    serde_json::to_value(&cp)
                        .map_err(|e| format!("encode channel prompt_files: {e}"))?,
                );
            }
        }
        Ok(snap)
    }

    fn refresh_state(&self, allow_write: bool) -> Result<Option<StoreSnapshot>, String> {
        let Some(ref primary) = self.store else {
            return Ok(None);
        };
        let primary = primary.as_ref();
        if !self.is_personal() {
            return Ok(None);
        }
        if allow_write && !self.meta.read_only {
            if let Err(e) = self.ensure_tables_once(primary) {
                if !self.bridged || !is_permission_denied(&e) {
                    return Err(redact_uri_passwords_in_text(&e));
                }
            }
        }
        let dyn_paths = read_dynamic_skill_paths(primary)?;
        let dyn_val =
            serde_json::to_value(&dyn_paths).map_err(|e| format!("encode dynamic skills: {e}"))?;

        let sel = read_agent_skill_selection(primary, &self.principal, self.role.as_deref())?;
        let sel_val =
            serde_json::to_value(&sel).map_err(|e| format!("encode skill selection: {e}"))?;

        let role_bind = read_role_skill_bindings(primary, self.role.as_deref())?;
        let role_bind_val = serde_json::to_value(&role_bind)
            .map_err(|e| format!("encode role skill bindings: {e}"))?;

        Ok(Some(StoreSnapshot {
            dyn_val,
            sel_val,
            role_bind_val,
            chan_prompts_val: None,
        }))
    }

    fn sync_from_val(&self, val: &Value) -> Result<(), String> {
        let Some(ref store) = self.store else {
            return Ok(());
        };
        let store = store.as_ref();
        if !self.is_personal() || self.meta.read_only {
            return Ok(());
        }
        let (avail, gen) = sync_key_parts(val);
        let prev_gen = {
            let guard = lock_or_recover(&self.last_synced);
            if let Some((prev_avail, pg)) = guard.as_ref() {
                if *pg == gen && avail == prev_avail {
                    return Ok(());
                }
                Some(*pg)
            } else {
                None
            }
        };
        match try_resolve_bridge_profile(store, &self.raw_sp, &self.meta, self.bridged) {
            Ok(profile) if profile.is_personal() => {}
            Ok(_) => {
                self.is_personal.store(false, Ordering::Release);
                return Ok(());
            }
            Err(e) => return Err(redact_uri_passwords_in_text(&e)),
        }
        let force_reread = prev_gen.map_or(gen > 1, |pg| gen > pg);
        let st: SkillsState =
            serde_json::from_value(val.clone()).map_err(|e| format!("decode SkillsState: {e}"))?;
        if let Err(e) = self.ensure_tables_once(store) {
            if self.bridged && is_permission_denied(&e) {
                return Ok(());
            }
            return Err(redact_uri_passwords_in_text(&e));
        }
        let scoped = self.bridged || has_ambient_store_auth(&self.env);
        let caller = if self.bridged {
            Caller::raw(BRIDGE_CALLER_PRINCIPAL)
        } else if scoped {
            Caller::new(if self.principal.is_empty() {
                PLUGIN_NAME
            } else {
                &self.principal
            })
        } else {
            human_caller()
        };
        if let Err(e) = sync_skills_state_to_store_inner(
            store,
            &caller,
            &self.principal,
            self.role.as_deref(),
            &st,
            force_reread,
        ) {
            if !scoped || !is_permission_denied(&e) {
                return Err(redact_uri_passwords_in_text(&e));
            }
        }
        *lock_or_recover(&self.last_synced) = Some((avail.clone(), gen));
        Ok(())
    }
}

#[cfg(feature = "store")]
type OpenWatchRx = watch::Receiver<Option<Result<Arc<SkillsStoreBridge>, BridgeOpenError>>>;

#[cfg(feature = "store")]
#[derive(Clone, Default)]
struct SlotGateMeta {
    meta: Option<PrimaryStoreMeta>,
    target: Option<StoreTarget>,
    cfg_path: Option<PathBuf>,
}

#[cfg(feature = "store")]
enum StoreSlotState {
    Disabled,
    ConfigError(Option<String>),
    Rejected(String),
    Pending {
        gen: u64,
        spec: Box<StoreBridgeSpec>,
        opening: Option<(Instant, OpenWatchRx)>,
    },
    Ready {
        bridge: Arc<SkillsStoreBridge>,
    },
}

#[cfg(feature = "store")]
#[derive(Clone)]
struct StoreBridgeSlot {
    timeout: Duration,
    store_socket: Option<PathBuf>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    peer_slot: Option<PluginPeerSlot>,
    gen: Arc<Mutex<u64>>,
    gate_meta: Arc<Mutex<SlotGateMeta>>,
    inner: Arc<Mutex<StoreSlotState>>,
    open_sem: Arc<Semaphore>,
    read_sem: Arc<Semaphore>,
    sync_sem: Arc<Semaphore>,
}

#[cfg(feature = "store")]
impl StoreBridgeSlot {
    fn new(
        timeout: Duration,
        store_socket: Option<PathBuf>,
        store_host: Option<Arc<dyn PluginStoreHost>>,
        peer_slot: Option<PluginPeerSlot>,
    ) -> Self {
        Self {
            timeout,
            store_socket,
            store_host,
            peer_slot,
            gen: Arc::new(Mutex::new(0)),
            gate_meta: Arc::new(Mutex::new(SlotGateMeta::default())),
            inner: Arc::new(Mutex::new(StoreSlotState::Disabled)),
            open_sem: Arc::new(Semaphore::new(1)),
            read_sem: Arc::new(Semaphore::new(1)),
            sync_sem: Arc::new(Semaphore::new(1)),
        }
    }

    fn evaluate_gate(&self, trusted: &BTreeMap<String, Value>) -> TurnStoreGate {
        let mut gm = lock_or_recover(&self.gate_meta).clone();
        if gm.meta.is_none() && has_non_null_turn_store(trusted) {
            if let Some(ref cp) = gm.cfg_path {
                gm.meta = Some(load_primary_store_meta(Some(cp), None));
            }
        }
        let hint = match gm.meta.as_ref() {
            Some(m) => PrimaryGateHint {
                primary_alias: Some(m.primary_alias.as_str()),
                has_config_attachments: m.has_config_attachments,
                primary_target: gm.target.as_ref(),
                pinned_uids: &m.pinned_uids,
                read_only: m.read_only,
                config_error: m.config_error,
                router: None,
            },
            None => PrimaryGateHint {
                primary_target: gm.target.as_ref(),
                ..Default::default()
            },
        };
        evaluate_turn_store_gate(trusted, hint)
    }

    fn configure_from_hello(&self, hello: &HelloParams, env: &BTreeMap<String, String>) {
        let next_gen = {
            let mut g = lock_or_recover(&self.gen);
            *g = g.wrapping_add(1);
            *g
        };
        let bridged = self.store_host.is_none();
        match StoreBridgeSpec::from_hello(hello, bridged, env) {
            Ok(Some(mut spec)) => {
                spec.store_socket = self.store_socket.clone();
                spec.timeout = self.timeout;
                spec.store_host = self.store_host.clone();
                spec.peer_slot = self.peer_slot.clone();
                *lock_or_recover(&self.gate_meta) = SlotGateMeta {
                    meta: Some(spec.meta.clone()),
                    target: Some(spec.target.clone()),
                    cfg_path: spec.cfg_path.clone(),
                };
                if spec.meta.config_error || (bridged && spec.target_is_noop) {
                    *lock_or_recover(&self.inner) = StoreSlotState::Ready {
                        bridge: Arc::new(SkillsStoreBridge::suppressed_shared(&spec)),
                    };
                    return;
                }
                {
                    let mut st = lock_or_recover(&self.inner);
                    *st = StoreSlotState::Pending {
                        gen: next_gen,
                        spec: Box::new(spec),
                        opening: None,
                    };
                }
                // Pre-warm only host-injected opens; standalone reverse-RPC opens run lazily on
                // allowed events so `plugin/hello` and skipped partitions emit zero `store/*` RPCs.
                if !bridged && tokio::runtime::Handle::try_current().is_ok() {
                    let _ = self.start_open_if_idle();
                }
            }
            Ok(None) => {
                *lock_or_recover(&self.gate_meta) = SlotGateMeta {
                    cfg_path: hello_config_path(hello),
                    ..Default::default()
                };
                *lock_or_recover(&self.inner) = StoreSlotState::Disabled;
            }
            Err(e) => {
                *lock_or_recover(&self.gate_meta) = SlotGateMeta {
                    cfg_path: hello_config_path(hello),
                    ..Default::default()
                };
                *lock_or_recover(&self.inner) = StoreSlotState::ConfigError(Some(e));
            }
        }
    }

    fn refresh_from_hello_if_meta_changed(
        &self,
        hello: &HelloParams,
        env: &BTreeMap<String, String>,
    ) {
        let current = lock_or_recover(&self.gate_meta).clone();
        let Some(ref cfg_path) = current.cfg_path else {
            return;
        };
        let next_meta = load_primary_store_meta(Some(cfg_path), current.target.as_ref());
        if current.meta.as_ref() != Some(&next_meta) {
            let mut params = hello.clone();
            if params.host.role.is_none() {
                params.host.role = env
                    .get("IMP_ROLE")
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
            }
            self.configure_from_hello(&params, env);
        }
    }

    fn start_open_if_idle(&self) -> Option<(Instant, OpenWatchRx)> {
        let mut st = lock_or_recover(&self.inner);
        let StoreSlotState::Pending {
            gen,
            spec,
            opening,
        } = &mut *st
        else {
            return None;
        };
        if let Some((started_at, rx)) = opening {
            return Some((*started_at, rx.clone()));
        }
        let Ok(permit) = self.open_sem.clone().try_acquire_owned() else {
            return None;
        };
        let (tx, rx) = watch::channel(None);
        let started_at = Instant::now();
        *opening = Some((started_at, rx.clone()));
        let cur_gen = *gen;
        let spec_c = spec.clone();
        let inner_arc = Arc::clone(&self.inner);
        let rt_handle = tokio::runtime::Handle::try_current().ok();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let res = SkillsStoreBridge::open(&spec_c, rt_handle).map(Arc::new);
            {
                let mut g = lock_or_recover(&inner_arc);
                if let StoreSlotState::Pending {
                    gen: active_gen,
                    opening: active_open,
                    ..
                } = &mut *g
                {
                    if *active_gen == cur_gen {
                        match &res {
                            Ok(br) => {
                                *g = StoreSlotState::Ready {
                                    bridge: Arc::clone(br),
                                };
                            }
                            Err(BridgeOpenError::Fatal(err)) => {
                                *g = StoreSlotState::Rejected(err.clone());
                            }
                            Err(BridgeOpenError::Unavailable(_)) => {
                                *active_open = None;
                            }
                        }
                    }
                }
            }
            let _ = tx.send(Some(res));
        });
        Some((started_at, rx))
    }

    fn map_open_result(
        res: &Result<Arc<SkillsStoreBridge>, BridgeOpenError>,
    ) -> Result<Option<Arc<SkillsStoreBridge>>, RpcError> {
        match res {
            Ok(br) => Ok(Some(Arc::clone(br))),
            Err(BridgeOpenError::Fatal(e)) => {
                Err(RpcError::new(RpcErrorCode::InternalError, e.clone()))
            }
            Err(BridgeOpenError::Unavailable(e)) => {
                eprintln!("[skills] store bridge open unavailable (failing open): {e}");
                Ok(None)
            }
        }
    }

    async fn get_bridge_bounded(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<Option<Arc<SkillsStoreBridge>>, RpcError> {
        let wait_target = {
            let mut st = lock_or_recover(&self.inner);
            match &mut *st {
                StoreSlotState::Disabled => return Ok(None),
                StoreSlotState::ConfigError(err_opt) => {
                    if let Some(err) = err_opt.take() {
                        return Err(RpcError::new(RpcErrorCode::InternalError, err));
                    }
                    return Ok(None);
                }
                StoreSlotState::Rejected(err) => {
                    return Err(RpcError::new(RpcErrorCode::InternalError, err.clone()));
                }
                StoreSlotState::Ready { bridge } => return Ok(Some(Arc::clone(bridge))),
                StoreSlotState::Pending { opening, .. } => {
                    opening.as_ref().map(|(s, rx)| (*s, rx.clone()))
                }
            }
        };

        let (started_at, mut rx) = match wait_target {
            Some(pair) => pair,
            None => match self.start_open_if_idle() {
                Some(pair) => pair,
                None => {
                    let st = lock_or_recover(&self.inner);
                    return match &*st {
                        StoreSlotState::Ready { bridge } => Ok(Some(Arc::clone(bridge))),
                        StoreSlotState::Rejected(err) => {
                            Err(RpcError::new(RpcErrorCode::InternalError, err.clone()))
                        }
                        _ => Ok(None),
                    };
                }
            },
        };

        if let Some(res) = rx.borrow().as_ref() {
            return Self::map_open_result(res);
        }

        let elapsed = started_at.elapsed();
        if elapsed >= self.timeout {
            return Ok(None);
        }
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout.saturating_sub(elapsed));
        if rem.is_zero() {
            return Ok(None);
        }

        let waited = tokio::time::timeout(rem, rx.wait_for(|v| v.is_some())).await;
        match waited {
            Ok(Ok(guard)) => match guard.as_ref() {
                Some(res) => Self::map_open_result(res),
                None => Ok(None),
            },
            Ok(Err(_)) => Ok(None),
            Err(_) => {
                eprintln!(
                    "[skills] store bridge open timed out after {:?} (failing open)",
                    self.timeout
                );
                Ok(None)
            }
        }
    }

    async fn seed_and_inject_bounded(
        &self,
        bridge: &Arc<SkillsStoreBridge>,
        channel: Option<String>,
        allow_write: bool,
        deadline: tokio::time::Instant,
    ) -> Result<(Option<StoreSnapshot>, bool), String> {
        if !bridge.is_personal() {
            return Ok((None, false));
        }
        let Ok(permit) = self.read_sem.clone().try_acquire_owned() else {
            eprintln!("[skills] store seed/read busy (failing open)");
            return Ok((None, false));
        };
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout);
        if rem.is_zero() {
            return Ok((None, false));
        }
        let br = Arc::clone(bridge);
        let fut = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            br.seed_and_inject(channel.as_deref(), allow_write)
        });
        match tokio::time::timeout(rem, fut).await {
            Ok(Ok(Ok(snap))) => Ok((snap, true)),
            Ok(Ok(Err(e))) if e.starts_with("invalid ") => Err(redact_uri_passwords_in_text(&e)),
            Ok(Ok(Err(e))) => {
                eprintln!(
                    "[skills] store seed_and_inject failed (failing open): {}",
                    redact_uri_passwords_in_text(&e)
                );
                Ok((None, false))
            }
            Ok(Err(e)) => {
                eprintln!("[skills] store seed_and_inject join error (failing open): {e}");
                Ok((None, false))
            }
            Err(_) => {
                eprintln!(
                    "[skills] store seed_and_inject timed out after {:?} (failing open)",
                    rem
                );
                Ok((None, false))
            }
        }
    }

    async fn refresh_state_bounded(
        &self,
        bridge: &Arc<SkillsStoreBridge>,
        allow_write: bool,
        deadline: tokio::time::Instant,
    ) -> (Option<StoreSnapshot>, bool) {
        if !bridge.is_personal() {
            return (None, false);
        }
        let Ok(permit) = self.read_sem.clone().try_acquire_owned() else {
            eprintln!("[skills] store refresh busy (failing open)");
            return (None, false);
        };
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout);
        if rem.is_zero() {
            return (None, false);
        }
        let br = Arc::clone(bridge);
        let fut = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            br.refresh_state(allow_write)
        });
        match tokio::time::timeout(rem, fut).await {
            Ok(Ok(Ok(snap))) => (snap, true),
            Ok(Ok(Err(e))) => {
                eprintln!(
                    "[skills] store refresh_state failed (failing open): {}",
                    redact_uri_passwords_in_text(&e)
                );
                (None, false)
            }
            Ok(Err(e)) => {
                eprintln!("[skills] store refresh_state join error (failing open): {e}");
                (None, false)
            }
            Err(_) => {
                eprintln!(
                    "[skills] store refresh_state timed out after {:?} (failing open)",
                    rem
                );
                (None, false)
            }
        }
    }

    async fn sync_from_val_bounded(
        &self,
        bridge: &Arc<SkillsStoreBridge>,
        val: Value,
        deadline: tokio::time::Instant,
    ) {
        if !bridge.is_personal()
            || bridge.meta.read_only
            || sync_key_matches(&bridge.last_synced, &val)
        {
            return;
        }
        let Ok(permit) = self.sync_sem.clone().try_acquire_owned() else {
            return;
        };
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout);
        if rem.is_zero() {
            return;
        }
        let br = Arc::clone(bridge);
        let fut = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            br.sync_from_val(&val)
        });
        match tokio::time::timeout(rem, fut).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => {
                eprintln!(
                    "[skills] store sync failed (failing open): {}",
                    redact_uri_passwords_in_text(&e)
                );
            }
            Ok(Err(e)) => {
                eprintln!("[skills] store sync join error (failing open): {e}");
            }
            Err(_) => {
                eprintln!("[skills] store sync timed out after {:?} (failing open)", rem);
            }
        }
    }
}

fn parse_agent_state(plugin_name: &str, kind: &str, state: Option<Value>) -> Result<State, RpcError> {
    let raw = state.ok_or_else(|| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!(
                "{plugin_name} '{kind}' callback requires include_state = true (missing state)"
            ),
        )
    })?;
    serde_json::from_value::<State>(raw).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{plugin_name} '{kind}' callback received invalid agent State: {e}"),
        )
    })
}

fn merge_patch(dst: &mut StatePatch, src: StatePatch) {
    if src.prepend_system.is_some() {
        dst.prepend_system = src.prepend_system;
    }
    if src.append_system.is_some() {
        dst.append_system = src.append_system;
    }
    if src.replace_messages.is_some() {
        dst.replace_messages = src.replace_messages;
    }
    if !src.append_messages.is_empty() {
        dst.append_messages.extend(src.append_messages);
    }
    if src.allow_tools.is_some() {
        dst.allow_tools = src.allow_tools;
    }
    if src.deny_tools.is_some() {
        dst.deny_tools = src.deny_tools;
    }
    for (k, v) in src.plugin_state_patch {
        dst.plugin_state_patch.insert(k, v);
    }
}

fn retain_enabled_group_callbacks(
    reply: &mut impromptu_core::plugin::HelloReply,
    skills_enabled: bool,
    guards_enabled: bool,
) {
    if skills_enabled && guards_enabled {
        return;
    }
    reply.events.retain(|cb| {
        let wanted_by_skills = skills_enabled
            && matches!(
                cb.pattern.as_str(),
                EVENT_APP_START | EVENT_TURN_START | EVENT_TURN_DONE | EVENT_COMPACTION_DONE
            );
        let wanted_by_guards =
            guards_enabled && crate::SKILL_GUARDS_EVENTS.contains(&cb.pattern.as_str());
        wanted_by_skills || wanted_by_guards
    });
}

struct HelloConfigSlot {
    hello: HelloParams,
    config: SkillsPluginConfig,
    /// `true` once `config/reload` supplies an explicit non-null `config`, allowing it to override
    /// on-disk `host.config_path` values (including clearing `pinned_skills` to `[]`).
    reloaded: bool,
    env: std::collections::BTreeMap<String, String>,
}

fn parse_skills_env_list(raw: &str) -> Vec<String> {
    let t = raw.trim();
    if t.is_empty() {
        return Vec::new();
    }
    if t.starts_with('[') {
        if let Ok(items) = serde_json::from_str::<Vec<String>>(t) {
            return items.into_iter().filter(|s| !s.trim().is_empty()).collect();
        }
    }
    vec![t.to_string()]
}

fn hydrate_skills_config_state(s: &mut State, hello_slot: &Arc<Mutex<Option<HelloConfigSlot>>>) {
    let guard = impromptu_core::lock_or_recover(hello_slot);
    let Some(HelloConfigSlot {
        hello: ref h,
        config: ref parsed_cfg,
        reloaded,
        ref env,
    }) = *guard
    else {
        return;
    };
    let mut cfg_st: crate::SkillsConfigState =
        crate::read_plugin_state(s, crate::SkillsConfigState::KEY).unwrap_or_default();
    if cfg_st.config_path.is_none() {
        cfg_st.config_path = h.host.config_path.clone();
    }
    if cfg_st.role.is_none() {
        cfg_st.role = h.host.role.clone().or_else(|| {
            env.get("IMP_ROLE")
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        });
    }
    if cfg_st.cwd.is_none() {
        cfg_st.cwd = h.host.cwd.clone().or_else(|| {
            env.get("IMP_CWD")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
        });
    }
    if cfg_st.channel.is_none() {
        if let Some(ch) = env.get("IMP_CHANNEL").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            cfg_st.channel = Some(ch.to_string());
        }
    }
    if cfg_st.workspace.is_none() {
        if let Some(ws) = env.get("IMP_WORKSPACE").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            cfg_st.workspace = Some(std::path::PathBuf::from(ws));
        }
    }
    if cfg_st.paths.is_empty() {
        if let Some(raw) = env.get("IMP_SKILLS_CLI") {
            cfg_st.paths = parse_skills_env_list(raw);
        }
    }
    if cfg_st.fallback_paths.is_empty() {
        if let Some(raw) = env.get("IMP_SKILL_FALLBACK_PATHS") {
            cfg_st.fallback_paths = parse_skills_env_list(raw)
                .into_iter()
                .map(std::path::PathBuf::from)
                .collect();
        }
    }
    if cfg_st.config_path.is_none() {
        if cfg_st.workspace.is_none() {
            if let Some(ws) = parsed_cfg.workspace.as_deref() {
                cfg_st.workspace = Some(std::path::PathBuf::from(ws.trim()));
            }
        }
        if parsed_cfg.enforce_allowed_tools && cfg_st.enforce_allowed_tools.is_none() {
            cfg_st.enforce_allowed_tools = Some(true);
        }
        if cfg_st.fallback_paths.is_empty()
            && cfg_st.paths.is_empty()
            && !parsed_cfg.paths.is_empty()
        {
            cfg_st.fallback_paths = parsed_cfg
                .paths
                .iter()
                .map(|p| std::path::PathBuf::from(p.trim()))
                .collect();
        }
        if cfg_st.pinned_skills.is_empty() && !parsed_cfg.pinned_skills.is_empty() {
            cfg_st.pinned_skills = parsed_cfg.pinned_skills.clone();
        }
        if cfg_st.channel_prompt_files.is_empty() && !parsed_cfg.channel_prompt_files.is_empty() {
            cfg_st.channel_prompt_files = parsed_cfg.channel_prompt_files.clone();
        }
    }
    if reloaded {
        cfg_st.pinned_skills = parsed_cfg.pinned_skills.clone();
        cfg_st.pinned_skills_override = true;
        cfg_st.channel_prompt_files = parsed_cfg.channel_prompt_files.clone();
        cfg_st.channel_prompt_files_override = true;
    }
    if parsed_cfg.no_global_skills {
        cfg_st.no_global_skills = true;
    }
    if cfg_st.paths.is_empty() {
        if let Some(cli_p) = parsed_cfg.skills_cli.as_deref() {
            cfg_st.paths = vec![cli_p.trim().to_string()];
        }
    }
    if let Ok(v) = serde_json::to_value(&cfg_st) {
        s.plugin_state.insert(crate::SkillsConfigState::KEY.into(), v);
    }
}

#[cfg(feature = "store")]
fn resolve_store_channel_hint(s: &State, payload: &Value) -> Option<String> {
    if let Some(ch) = payload
        .get("channel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        return Some(ch.to_string());
    }
    let cfg_st: crate::SkillsConfigState =
        crate::read_plugin_state(s, crate::SkillsConfigState::KEY).unwrap_or_default();
    if let Some(ch) = cfg_st.channel.filter(|c| !c.trim().is_empty()) {
        return Some(ch);
    }
    if let Ok(ch) = std::env::var("IMP_CHANNEL") {
        if !ch.trim().is_empty() {
            return Some(ch);
        }
    }
    if let Ok(rs) = crate::discovery::resolve_role_settings(
        cfg_st.config_path.as_deref(),
        cfg_st.role.as_deref(),
        cfg_st.shell_access,
        cfg_st.no_global_skills,
        &[],
    ) {
        if rs.channel.is_some() {
            return rs.channel;
        }
    }
    None
}

struct DispatchCtx<'a> {
    hello_slot: &'a Arc<Mutex<Option<HelloConfigSlot>>>,
    skills_enabled: bool,
    guards_policy: &'a crate::SkillGuards,
    bust_cache_slot: &'a AtomicBool,
    #[cfg(feature = "store")]
    store_slot: &'a StoreBridgeSlot,
}

async fn dispatch_plugin_event(
    kind: &str,
    payload: &Value,
    s: &mut State,
    trusted: &BTreeMap<String, Value>,
    ctx: &DispatchCtx<'_>,
) -> Result<StatePatch, RpcError> {
    let bad = |e: String| RpcError::new(RpcErrorCode::InvalidParams, e);
    match kind {
        EVENT_TOOL_CALL => {
            let _ = SkillsToolCallPayload::from_event_payload(payload)?;
            return crate::handle_tool_call_with_policy(s, payload, ctx.guards_policy).map_err(bad);
        }
        EVENT_TOOL_DONE => {
            let _ = SkillsToolDonePayload::from_event_payload(payload)?;
            return crate::handle_tool_done_with_policy(s, payload, ctx.guards_policy).map_err(bad);
        }
        EVENT_APP_START | EVENT_TURN_START | EVENT_TURN_DONE | EVENT_COMPACTION_DONE => {}
        _ => return Ok(StatePatch::default()),
    }

    #[cfg(feature = "store")]
    let gate = ctx.store_slot.evaluate_gate(trusted);
    #[cfg(not(feature = "store"))]
    let gate = evaluate_turn_store_gate(trusted);
    #[cfg(feature = "store")]
    let (allow_store_read, allow_store_write) = match gate {
        TurnStoreGate::Allow {
            allow_store_read,
            allow_store_write,
        } => (allow_store_read, allow_store_write),
        TurnStoreGate::Skip => return Ok(StatePatch::default()),
        TurnStoreGate::Malformed(err) => {
            if matches!(kind, EVENT_TURN_START | EVENT_COMPACTION_DONE) {
                return Err(bad(err));
            }
            return Ok(StatePatch::default());
        }
    };
    #[cfg(not(feature = "store"))]
    match gate {
        TurnStoreGate::Allow {} => {}
        TurnStoreGate::Skip => return Ok(StatePatch::default()),
        TurnStoreGate::Malformed(err) => {
            if matches!(kind, EVENT_TURN_START | EVENT_COMPACTION_DONE) {
                return Err(bad(err));
            }
            return Ok(StatePatch::default());
        }
    }

    hydrate_skills_config_state(s, ctx.hello_slot);
    match kind {
        EVENT_APP_START => {
            let _ = SkillsAppStartPayload::from_event_payload(payload)?;
            if !ctx.skills_enabled {
                return Ok(StatePatch::default());
            }
            let mut out = StatePatch::default();
            #[cfg(feature = "store")]
            let (bridge_opt, store_healthy) = if allow_store_read {
                let deadline = tokio::time::Instant::now() + ctx.store_slot.timeout;
                let br = ctx.store_slot.get_bridge_bounded(deadline).await?;
                let mut healthy = true;
                if let Some(ref b) = br {
                    if b.is_personal() {
                        let ch_hint = resolve_store_channel_hint(s, payload);
                        let (snap, ok) = ctx
                            .store_slot
                            .seed_and_inject_bounded(b, ch_hint, allow_store_write, deadline)
                            .await
                            .map_err(bad)?;
                        if let Some(snap) = snap {
                            snap.apply(s, &mut out);
                        }
                        healthy = ok;
                    } else {
                        healthy = false;
                    }
                }
                (br, healthy)
            } else {
                (None, false)
            };
            let snap = s.clone();
            let p_c = payload.clone();
            let sub = tokio::task::spawn_blocking(move || handle_app_start(&snap, &p_c))
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                .map_err(bad)?;
            merge_patch(&mut out, sub);
            #[cfg(feature = "store")]
            if allow_store_write && store_healthy {
                if let (Some(br), Some(sv)) = (
                    bridge_opt.as_ref(),
                    out.plugin_state_patch.get(SkillsState::KEY).cloned(),
                ) {
                    let deadline = tokio::time::Instant::now() + ctx.store_slot.timeout;
                    ctx.store_slot.sync_from_val_bounded(br, sv, deadline).await;
                }
            }
            Ok(out)
        }
        EVENT_TURN_START => {
            let _ = SkillsTurnStartPayload::from_event_payload(payload)?;
            let mut out = StatePatch::default();
            if ctx.skills_enabled {
                #[cfg(feature = "store")]
                let (bridge_opt, store_healthy) = if allow_store_read {
                    let deadline = tokio::time::Instant::now() + ctx.store_slot.timeout;
                    let br = ctx.store_slot.get_bridge_bounded(deadline).await?;
                    let mut healthy = true;
                    if let Some(ref b) = br {
                        let (snap, ok) = ctx
                            .store_slot
                            .refresh_state_bounded(b, allow_store_write, deadline)
                            .await;
                        if let Some(snap) = snap {
                            snap.apply(s, &mut out);
                        }
                        healthy = ok;
                    }
                    (br, healthy)
                } else {
                    (None, false)
                };
                let rpc_bust = ctx.bust_cache_slot.swap(false, Ordering::AcqRel);
                let turn_payload = if rpc_bust {
                    let mut obj = match payload {
                        Value::Object(map) => map.clone(),
                        _ => serde_json::Map::new(),
                    };
                    obj.insert("bust_cache".into(), Value::Bool(true));
                    std::borrow::Cow::Owned(Value::Object(obj))
                } else {
                    std::borrow::Cow::Borrowed(payload)
                };
                let snap = s.clone();
                let tp_owned = turn_payload.into_owned();
                let guards_on = ctx.guards_policy.enabled;
                let sub = tokio::task::spawn_blocking(move || {
                    if guards_on {
                        handle_turn_start(&snap, &tp_owned)
                    } else {
                        crate::handle_turn_start_capability_only(&snap, &tp_owned)
                    }
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                .map_err(bad)?;
                merge_patch(&mut out, sub);
                #[cfg(feature = "store")]
                if allow_store_write && store_healthy {
                    if let (Some(br), Some(sv)) = (
                        bridge_opt.as_ref(),
                        out.plugin_state_patch.get(SkillsState::KEY).cloned(),
                    ) {
                        let deadline = tokio::time::Instant::now() + ctx.store_slot.timeout;
                        ctx.store_slot.sync_from_val_bounded(br, sv, deadline).await;
                    }
                }
            } else if ctx.guards_policy.enabled {
                let snap = s.clone();
                let gp = ctx.guards_policy.clone();
                out = tokio::task::spawn_blocking(move || crate::handle_guard_turn_start(&snap, &gp))
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                    .map_err(bad)?;
            }
            Ok(out)
        }
        EVENT_TURN_DONE => {
            let _ = SkillsTurnDonePayload::from_event_payload(payload)?;
            #[cfg(feature = "store")]
            if ctx.skills_enabled && allow_store_read && allow_store_write {
                if let Some(sv) = s.plugin_state.get(SkillsState::KEY).cloned() {
                    let deadline = tokio::time::Instant::now() + ctx.store_slot.timeout;
                    match ctx.store_slot.get_bridge_bounded(deadline).await {
                        Ok(Some(ref br)) => {
                            ctx.store_slot.sync_from_val_bounded(br, sv, deadline).await;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            eprintln!(
                                "[skills] store bridge unavailable on turn.done (skipping sync): {}",
                                e.message
                            );
                        }
                    }
                }
            }
            Ok(StatePatch::default())
        }
        EVENT_COMPACTION_DONE => {
            let _ = SkillsCompactionDonePayload::from_event_payload(payload)?;
            if !ctx.skills_enabled {
                return Ok(StatePatch::default());
            }
            let snap = s.clone();
            let p_c = payload.clone();
            tokio::task::spawn_blocking(move || handle_compaction_done(&snap, &p_c))
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                .map_err(bad)
        }
        _ => Ok(StatePatch::default()),
    }
}

pub fn plugin_builder() -> PluginBuilder {
    plugin_builder_with_store_timeout(DEFAULT_STORE_OP_TIMEOUT)
}

/// Builds the `impromptu-skills` [`PluginBuilder`] backed by a host-injected [`PluginStoreHost`].
#[cfg(feature = "store")]
pub fn plugin_builder_with_host(host: Arc<dyn PluginStoreHost>) -> PluginBuilder {
    plugin_builder_with_opts(
        DEFAULT_STORE_OP_TIMEOUT,
        std::collections::BTreeMap::new(),
        true,
        Some(host),
    )
}

#[doc(hidden)]
pub fn plugin_builder_with_store_timeout(store_timeout: Duration) -> PluginBuilder {
    plugin_builder_with_opts(
        store_timeout,
        std::collections::BTreeMap::new(),
        true,
        #[cfg(feature = "store")]
        None,
    )
}

#[cfg(feature = "store")]
#[doc(hidden)]
pub fn plugin_builder_with_store_timeout_and_host(
    store_timeout: Duration,
    host: Arc<dyn PluginStoreHost>,
) -> PluginBuilder {
    plugin_builder_with_opts(
        store_timeout,
        std::collections::BTreeMap::new(),
        true,
        Some(host),
    )
}

fn plugin_builder_with_opts(
    store_timeout: Duration,
    env: std::collections::BTreeMap<String, String>,
    allow_chdir: bool,
    #[cfg(feature = "store")] store_host: Option<Arc<dyn PluginStoreHost>>,
) -> PluginBuilder {
    #[cfg(not(feature = "store"))]
    let _ = store_timeout;
    let hello_slot: Arc<Mutex<Option<HelloConfigSlot>>> = Arc::default();
    let groups_slot: Arc<Mutex<(bool, crate::SkillGuards)>> =
        Arc::new(Mutex::new((true, crate::SkillGuards::default())));
    let bust_cache_slot = Arc::new(AtomicBool::new(false));
    let (hello_set, hello_reload) = (hello_slot.clone(), hello_slot.clone());
    let (groups_hello, groups_reload, groups_reload_rpc) =
        (groups_slot.clone(), groups_slot.clone(), groups_slot.clone());
    let bust_rpc = bust_cache_slot.clone();
    #[cfg(feature = "store")]
    let peer_slot = PluginPeerSlot::new();
    #[cfg(feature = "store")]
    let store_socket = env
        .get(STORE_SOCKET_ENV)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    #[cfg(feature = "store")]
    let store_slot = StoreBridgeSlot::new(
        store_timeout,
        store_socket,
        store_host,
        Some(peer_slot.clone()),
    );
    #[cfg(feature = "store")]
    let store_hello = store_slot.clone();
    #[cfg(feature = "store")]
    let store_reload = store_slot.clone();

    let callbacks: Vec<CallbackDecl> = SKILLS_CALLBACK_SPECS
        .iter()
        .map(|spec| CallbackDecl {
            pattern: spec.pattern.into(),
            mode: CallbackMode::Blocking,
            state: StateView::Own,
            include_state: true,
            timeout_ms: Some(spec.timeout_ms),
            on_timeout: spec.on_timeout,
            ..CallbackDecl::default()
        })
        .collect();

    let builder = PluginBuilder::new(PLUGIN_NAME).version(PLUGIN_VERSION);
    #[cfg(feature = "store")]
    let builder = builder.with_slot(peer_slot);
    builder
        .callbacks(callbacks)
        .config_schema(SkillsPluginConfig::ui_config_schema())
        .on_hello(move |params, reply, _| {
            let parsed_cfg = SkillsPluginConfig::from_plugin_value(&params.config)?;
            let skills_enabled = params
                .group_configs
                .get(PLUGIN_NAME)
                .is_none_or(|g| g.enabled);
            let guards = parse_skill_guards_group(&params.group_configs)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            retain_enabled_group_callbacks(reply, skills_enabled, guards.enabled);
            if allow_chdir {
                if let Some(cwd) = params.host.cwd.as_deref() {
                    let _ = std::env::set_current_dir(cwd);
                }
            }
            *impromptu_core::lock_or_recover(&hello_set) = Some(HelloConfigSlot {
                hello: params.clone(),
                config: parsed_cfg,
                reloaded: false,
                env: env.clone(),
            });
            *impromptu_core::lock_or_recover(&groups_hello) = (skills_enabled, guards);
            #[cfg(feature = "store")]
            {
                let mut store_params = params;
                if store_params.host.role.is_none() {
                    store_params.host.role = env
                        .get("IMP_ROLE")
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty());
                }
                store_hello.configure_from_hello(&store_params, &env);
            }
            Ok(())
        })
        .on_config_reload(move |params: impromptu_core::plugin::ConfigReloadParams| {
            let groups_reload = groups_reload.clone();
            let hello_reload = hello_reload.clone();
            #[cfg(feature = "store")]
            let store_reload = store_reload.clone();
            async move {
                if !params.config.is_null() {
                    let parsed = SkillsPluginConfig::from_plugin_value(&params.config)?;
                    if let Some(ref mut slot) = *impromptu_core::lock_or_recover(&hello_reload) {
                        slot.config = parsed;
                        slot.reloaded = true;
                    }
                }
                #[cfg(feature = "store")]
                {
                    let snap = impromptu_core::lock_or_recover(&hello_reload)
                        .as_ref()
                        .map(|slot| (slot.hello.clone(), slot.env.clone()));
                    if let Some((hello, env)) = snap {
                        let _ = tokio::task::spawn_blocking(move || {
                            store_reload.refresh_from_hello_if_meta_changed(&hello, &env);
                        })
                        .await;
                    }
                }
                let mut active_groups = Vec::new();
                {
                    let mut gs = impromptu_core::lock_or_recover(&groups_reload);
                    if let Some(sg) = params.group_configs.get(PLUGIN_NAME) {
                        gs.0 = sg.enabled;
                    }
                    if params.group_configs.contains_key(crate::SKILL_GUARDS_NAME) {
                        gs.1 = parse_skill_guards_group(&params.group_configs)
                            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    }
                    if gs.0 {
                        active_groups.push(PLUGIN_NAME.to_string());
                    }
                    if gs.1.enabled {
                        active_groups.push(crate::SKILL_GUARDS_NAME.to_string());
                    }
                }
                Ok(impromptu_core::plugin::ConfigReloadResult {
                    ok: true,
                    active_groups,
                    ..Default::default()
                })
            }
        })
        .rpc_method(METHOD_SKILLS_RELOAD, move |params: SkillsReloadParams| {
            let groups_reload_rpc = groups_reload_rpc.clone();
            let bust_rpc = bust_rpc.clone();
            async move {
                let skills_enabled = impromptu_core::lock_or_recover(&groups_reload_rpc).0;
                if !skills_enabled {
                    return Ok(SkillsReloadResult {
                        ok: false,
                        bust_cache: params.bust_cache,
                        pending_bust_cache: false,
                    });
                }
                if params.bust_cache {
                    bust_rpc.store(true, Ordering::Release);
                }
                Ok(SkillsReloadResult {
                    ok: true,
                    bust_cache: params.bust_cache,
                    pending_bust_cache: bust_rpc.load(Ordering::Acquire),
                })
            }
        })
        .on_event_handle_with_trusted(move |ev: EventParams, trusted: BTreeMap<String, Value>| {
            #[cfg(feature = "store")]
            let store_ev = store_slot.clone();
            let hello_ev = hello_slot.clone();
            let groups_ev = groups_slot.clone();
            let bust_ev = bust_cache_slot.clone();
            async move {
                let mut s = parse_agent_state(PLUGIN_NAME, &ev.kind, ev.state)?;
                let (skills_enabled, guards_policy) =
                    impromptu_core::lock_or_recover(&groups_ev).clone();
                let ctx = DispatchCtx {
                    hello_slot: &hello_ev,
                    skills_enabled,
                    guards_policy: &guards_policy,
                    bust_cache_slot: &bust_ev,
                    #[cfg(feature = "store")]
                    store_slot: &store_ev,
                };
                let patch =
                    dispatch_plugin_event(&ev.kind, &ev.payload, &mut s, &trusted, &ctx).await?;
                let patch_val = serde_json::to_value(patch).map_err(|e| {
                    RpcError::new(RpcErrorCode::InternalError, format!("encode state patch: {e}"))
                })?;
                Ok(EventHandleResult { patch: Some(patch_val), ..Default::default() })
            }
        })
}

fn parse_skill_guards_group(
    groups: &std::collections::BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> Result<crate::SkillGuards, String> {
    match groups.get(crate::SKILL_GUARDS_NAME) {
        Some(g) => {
            let mut parsed = crate::SkillGuards::from_config_value(&g.config)?;
            if !g.enabled {
                parsed.enabled = false;
            }
            Ok(parsed)
        }
        None => Ok(crate::SkillGuards::default()),
    }
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

/// Runs the `skills` plugin over `(reader, writer)` using an injected [`PluginStoreHost`].
#[cfg(feature = "store")]
pub async fn run_plugin_io_with_host<R, W>(
    reader: R,
    writer: W,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_host(host).serve_io(reader, writer).await
}

/// Runs the `skills` plugin in-process over `(reader, writer)` using per-instance `env` without
/// mutating the host process environment or working directory.
pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: std::collections::BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_opts(
        DEFAULT_STORE_OP_TIMEOUT,
        env,
        false,
        #[cfg(feature = "store")]
        None,
    )
    .serve_io(reader, writer)
    .await
}

/// Runs the `skills` plugin in-process over `(reader, writer)` with per-instance `env` and a
/// host-injected [`PluginStoreHost`], preserving socket and read-only Store parity without any
/// normal dependency on `impromptu_store`.
#[cfg(feature = "store")]
pub async fn run_plugin_io_with_env_and_host<R, W>(
    reader: R,
    writer: W,
    env: std::collections::BTreeMap<String, String>,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_opts(DEFAULT_STORE_OP_TIMEOUT, env, false, Some(host))
        .serve_io(reader, writer)
        .await
}

#[doc(hidden)]
pub async fn run_plugin_io_with_store_timeout<R, W>(
    reader: R,
    writer: W,
    store_timeout: Duration,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_store_timeout(store_timeout)
        .serve_io(reader, writer)
        .await
}

#[cfg(feature = "store")]
#[doc(hidden)]
pub async fn run_plugin_io_with_store_timeout_and_host<R, W>(
    reader: R,
    writer: W,
    store_timeout: Duration,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_store_timeout_and_host(store_timeout, host)
        .serve_io(reader, writer)
        .await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    plugin_builder().serve_stdio().await
}
