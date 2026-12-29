//! Store configuration loading, attachment resolution, and [`StoreAdapter`].

use crate::backend::{
    extend_unique, is_valid_store_uid, opt_trimmed, validate_non_empty, Caller,
};
use crate::rpc_backend::RpcStoreOpener;
use crate::store::{validate_identifier, Store, StoreOpener, StoreTarget};
use crate::tools::{StoreRouter, StoreSlot};
use crate::watcher::{
    build_watcher_config, effective_targets_for, read_wake_origin, targets_principal,
    watcher_enabled_fields, NodeTagLookup, StoreWatcher, StoreWatcherConfig, TagPredicate,
};
use crate::daemon::local_io::{load_config_json, resolve_path, try_load_config_section};
use impromptu_core::pkg::runtime::config_path;
use impromptu_core::tool::ContextToolExt;
use impromptu_core::{Context, Event, Output};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) const TRUSTED_STORES: &str = "stores";
pub use impromptu_core::state::{
    caller_for_store_ctx, trusted_store_is_read_only, AttachedBackend, AttachedBackendWatch,
    StoreAccessMode, StoreBackendKind, StoreProfile, DEFAULT_STORE_ALIAS,
    DRIVERLESS_BACKEND_ERR_MARKER, STORE_BACKEND_ENV_SCOPE, STORE_BACKEND_ENV_TARGET,
    TRUSTED_TURN_STORE,
};

fn def_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreAttachment {
    pub alias: String,
    pub path: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
    #[serde(default)]
    pub mode: StoreAccessMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<StoreProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_uid: Option<String>,
    pub watch: bool,
    pub watch_targets: Vec<String>,
    pub watch_kinds: Vec<String>,
    pub watch_mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "TagPredicate::is_empty")]
    pub watch_tags: TagPredicate,
    pub since_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<bool>,
    #[serde(default = "def_true")]
    pub exclude_self: bool,
    #[serde(default)]
    pub primary: bool,
}

impl StoreAttachment {
    pub fn watcher_enabled(&self) -> bool {
        watcher_enabled_fields(
            self.watch,
            &self.watch_targets,
            &self.watch_kinds,
            &self.watch_mentions,
            &self.watch_tags,
        )
    }
    pub fn caller(&self) -> Caller {
        Caller::new(opt_trimmed(self.principal.as_deref()).unwrap_or_else(|| "agent".into()))
    }
    pub fn effective_watch_targets(&self) -> Vec<String> {
        effective_targets_for(
            self.principal.as_deref(),
            self.role.as_deref(),
            self.watcher_enabled(),
            &self.watch_targets,
        )
    }
    pub fn to_watcher_config(&self) -> StoreWatcherConfig {
        build_watcher_config(self)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphSchemaMode {
    /// Fail-closed enforcement: rejects unregistered node/edge kinds, untyped edges, and schema
    /// violations on every commit (production default).
    #[default]
    Strict,
    /// Explicit opt-in compatibility/test mode: validates registered schemas when matched while
    /// allowing unregistered node/edge kinds and untyped edges during warning-only tests.
    Warn,
}

impl GraphSchemaMode {
    pub const fn is_strict(self) -> bool {
        matches!(self, Self::Strict)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Warn => "warn",
        }
    }
}

/// Resolves `[store].schema_mode` from `cfg_path`, defaulting to [`GraphSchemaMode::Strict`] when
/// `cfg_path` is absent or omits `schema_mode`, and failing closed on invalid values.
pub fn resolve_store_schema_mode(cfg_path: Option<&Path>) -> Result<GraphSchemaMode, String> {
    let Some(path) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(GraphSchemaMode::Strict);
    };
    let root = load_config_json(path)?;
    let Some(raw) = root.get("store").and_then(|s| s.get("schema_mode")) else {
        return Ok(GraphSchemaMode::Strict);
    };
    if raw.is_null() {
        return Ok(GraphSchemaMode::Strict);
    }
    serde_json::from_value::<GraphSchemaMode>(raw.clone()).map_err(|e| {
        format!(
            "invalid [store].schema_mode in {} (expected 'strict' or 'warn'): {e}",
            path.display()
        )
    })
}

/// Reads optional `[identity].principal` from `cfg_path` (`specs/multi-user.md` §3.4 / §5.4).
pub fn read_identity_principal(cfg_path: Option<&Path>) -> Result<Option<String>, String> {
    let Some(path) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(None);
    };
    let root = load_config_json(path)?;
    let Some(ident) = root.get("identity").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let obj = ident.as_object().ok_or_else(|| {
        format!("invalid [identity] section in {}: expected table", path.display())
    })?;
    let Some(raw) = obj.get("principal").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let s = raw.as_str().ok_or_else(|| {
        format!("invalid [identity].principal in {}: expected string", path.display())
    })?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "invalid [identity].principal in {}: must not be empty",
            path.display()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreConfig {
    pub backend: Option<String>,
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_file: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<StoreProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_mode: Option<GraphSchemaMode>,
    pub watch: bool,
    pub watch_targets: Vec<String>,
    pub watch_kinds: Vec<String>,
    pub watch_mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "TagPredicate::is_empty")]
    pub watch_tags: TagPredicate,
    pub since_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<bool>,
    #[serde(default = "def_true")]
    pub exclude_self: bool,
    #[serde(default)]
    pub attachments: Vec<StoreAttachment>,
    #[serde(flatten)]
    pub plugins: BTreeMap<String, Value>,
}

impl std::fmt::Debug for StoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let plugin_keys: Vec<&String> = self.plugins.keys().collect();
        f.debug_struct("StoreConfig")
            .field("backend", &self.backend)
            .field("path", &self.path.as_deref().map(redact_store_url_secrets))
            .field("url", &self.url.as_deref().map(redact_store_url_secrets))
            .field("url_file", &self.url_file)
            .field("principal", &self.principal)
            .field("role", &self.role)
            .field("profile", &self.profile)
            .field("client_only", &self.client_only)
            .field("schema_mode", &self.schema_mode)
            .field("watch", &self.watch)
            .field("watch_targets", &self.watch_targets)
            .field("watch_kinds", &self.watch_kinds)
            .field("watch_mentions", &self.watch_mentions)
            .field("watch_tags", &self.watch_tags)
            .field("since_seq", &self.since_seq)
            .field("turn", &self.turn)
            .field("exclude_self", &self.exclude_self)
            .field("attachments_len", &self.attachments.len())
            .field("plugin_keys", &plugin_keys)
            .finish()
    }
}

fn validate_attachment_store_uid(att: &mut StoreAttachment) -> Result<(), String> {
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

/// Verifies a configured pinned `store_uid` against the opened Store's live `sync_meta`,
/// failing closed on `sync_meta` errors or empty, invalid, or mismatched UIDs.
pub fn verify_pinned_store_uid(alias: &str, store: &Store, expected_uid: &str) -> Result<(), String> {
    impromptu_core::state::verify_pinned_store_uid_backend(alias, store.backend().as_ref(), expected_uid)
}

pub fn parse_stores_value(raw: Value) -> Result<Vec<StoreAttachment>, String> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(arr) => arr
            .into_iter()
            .map(|v| {
                let mut att: StoreAttachment = serde_json::from_value(v)
                    .map_err(|e| format!("invalid [[stores]] entry: {e}"))?;
                att.alias =
                    validate_identifier("store alias", &att.alias).map_err(|e| e.to_string())?;
                validate_attachment_store_uid(&mut att)?;
                Ok(att)
            })
            .collect(),
        Value::Object(map) => map
            .into_iter()
            .map(|(k, v)| {
                let alias = validate_identifier("store alias", &k).map_err(|e| e.to_string())?;
                let mut att: StoreAttachment = serde_json::from_value(v)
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

impl StoreConfig {
    pub fn load_from_path(cfg: Option<&Path>) -> Result<Self, String> {
        let Some(p) = cfg else {
            return Ok(Self::default());
        };
        let mut sc: Self =
            try_load_config_section(p, "store").map_err(|e| redact_uri_passwords_in_text(&e))?;
        for att in &mut sc.attachments {
            att.alias = validate_identifier("store alias", &att.alias)
                .map_err(|e| redact_uri_passwords_in_text(&e.to_string()))?;
            validate_attachment_store_uid(att)?;
        }
        let raw_stores = try_load_config_section::<Value>(p, "stores")
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let extra = parse_stores_value(raw_stores).map_err(|e| redact_uri_passwords_in_text(&e))?;
        sc.attachments.extend(extra);
        let mut seen = HashSet::new();
        for att in &sc.attachments {
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
        }
        Ok(sc)
    }
    pub fn to_core_config(&self) -> CoreStoreSection {
        CoreStoreSection {
            backend: self.backend.clone(),
            path: self.path.clone(),
            url: self.url.clone(),
            url_file: self.url_file.clone(),
            schema_mode: self.schema_mode,
            plugins: self.plugins.clone(),
        }
    }
    pub fn resolve_backend(&self) -> Result<StoreBackendKind, String> {
        self.to_core_config().resolve_backend()
    }
    pub fn resolve_primary_target(
        &self,
        override_target: Option<&str>,
    ) -> Result<ResolvedStoreTarget, String> {
        self.to_core_config()
            .resolve_primary_target(override_target)
    }
    fn as_default_attachment(&self, primary: bool, target: Option<String>) -> StoreAttachment {
        StoreAttachment {
            alias: DEFAULT_STORE_ALIAS.into(),
            path: target,
            principal: self.principal.clone(),
            role: self.role.clone(),
            mode: StoreAccessMode::Rw,
            profile: self.profile,
            client_only: self.client_only,
            store_uid: None,
            watch: self.watch,
            watch_targets: self.watch_targets.clone(),
            watch_kinds: self.watch_kinds.clone(),
            watch_mentions: self.watch_mentions.clone(),
            watch_tags: self.watch_tags.clone(),
            since_seq: self.since_seq,
            turn: self.turn,
            exclude_self: self.exclude_self,
            primary,
        }
    }
    pub fn watcher_enabled(&self) -> bool {
        watcher_enabled_fields(
            self.watch,
            &self.watch_targets,
            &self.watch_kinds,
            &self.watch_mentions,
            &self.watch_tags,
        )
    }
    pub fn caller(&self) -> Caller {
        Caller::new(opt_trimmed(self.principal.as_deref()).unwrap_or_else(|| "agent".into()))
    }
    pub fn effective_watch_targets(&self) -> Vec<String> {
        effective_targets_for(
            self.principal.as_deref(),
            self.role.as_deref(),
            self.watcher_enabled(),
            &self.watch_targets,
        )
    }
    pub fn effective_attachments(&self) -> Result<Vec<StoreAttachment>, String> {
        let resolved = self.resolve_primary_target(None)?;
        let default_target = resolved.target;
        let has_single_path = default_target.is_some();
        if self.attachments.is_empty() {
            return Ok(if has_single_path {
                vec![self.as_default_attachment(true, default_target)]
            } else {
                Vec::new()
            });
        }
        let mut out = Vec::with_capacity(self.attachments.len() + usize::from(has_single_path));
        let mut seen = HashSet::new();
        if has_single_path {
            seen.insert(DEFAULT_STORE_ALIAS.to_ascii_lowercase());
            out.push(self.as_default_attachment(false, default_target));
        }
        for raw in &self.attachments {
            let mut att = raw.clone();
            att.alias =
                validate_identifier("store alias", &att.alias).map_err(|e| e.to_string())?;
            validate_attachment_store_uid(&mut att)?;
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
            if !has_single_path {
                if att.principal.is_none() {
                    att.principal = self.principal.clone();
                }
                if att.role.is_none() {
                    att.role = self.role.clone();
                }
                att.watch |= self.watch;
                extend_unique(&mut att.watch_targets, self.watch_targets.iter().cloned());
                extend_unique(&mut att.watch_kinds, self.watch_kinds.iter().cloned());
                extend_unique(&mut att.watch_mentions, self.watch_mentions.iter().cloned());
                if att.since_seq.is_none() {
                    att.since_seq = self.since_seq;
                }
                if att.turn.is_none() {
                    att.turn = self.turn;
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

pub fn parse_store_override(raw: &str) -> Result<StoreAttachment, String> {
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
            Some(
                validate_non_empty("store principal", p)
                    .map_err(|e| e.to_string())?
                    .to_string(),
            ),
        ),
        None => (lhs, None),
    };
    let alias = validate_identifier("store alias", alias_raw).map_err(|e| e.to_string())?;
    let resolved = resolve_path(path_raw).unwrap_or_else(|| PathBuf::from(path_raw));
    Ok(StoreAttachment {
        alias,
        path: Some(resolved.to_string_lossy().into_owned()),
        principal,
        ..Default::default()
    })
}

pub fn resolve_configured_store_target(
    explicit: Option<&str>,
    cfg: Option<&Path>,
) -> Result<String, String> {
    if let Some(raw) = explicit {
        let t = raw.trim();
        if t.is_empty() {
            return Err("--store must not be empty".into());
        }
        if is_memory_target(t) {
            return Ok("memory".into());
        }
        if is_remote_store_target(t) {
            return Ok(t.to_string());
        }
        return Ok(resolve_path(t)
            .map(|pb| pb.to_string_lossy().into_owned())
            .unwrap_or_else(|| t.to_string()));
    }
    let loaded = StoreConfig::load_from_path(cfg)?;
    let atts = loaded.effective_attachments()?;
    atts.iter()
        .find(|a| a.primary)
        .or_else(|| atts.first())
        .and_then(|a| opt_trimmed(a.path.as_deref()))
        .map(|raw| {
            if is_memory_target(&raw) {
                "memory".into()
            } else if is_remote_store_target(&raw) {
                raw
            } else {
                resolve_path(&raw)
                    .map(|pb| pb.to_string_lossy().into_owned())
                    .unwrap_or(raw)
            }
        })
        .ok_or_else(|| {
            "--store <PATH> is required (or set [store].path / [store.<plugin>] / [[stores]] in --config)"
                .into()
        })
}

pub fn resolve_configured_store_path(
    explicit: Option<&Path>,
    cfg: Option<&Path>,
) -> Result<PathBuf, String> {
    let exp = explicit.map(|p| p.to_string_lossy().into_owned());
    let tgt = resolve_configured_store_target(exp.as_deref(), cfg)?;
    Ok(PathBuf::from(tgt))
}

pub(crate) fn trusted_principal(t: &BTreeMap<String, Value>) -> Option<String> {
    opt_trimmed(t.get("principal").and_then(Value::as_str))
}

pub(crate) fn trusted_store_entry<'a>(
    t: &'a BTreeMap<String, Value>,
    alias: Option<&str>,
) -> Option<&'a Map<String, Value>> {
    let a = alias.and_then(|s| opt_trimmed(Some(s)))?;
    t.get(TRUSTED_STORES)
        .and_then(Value::as_object)
        .and_then(|m| m.get(&a))
        .and_then(Value::as_object)
}

#[derive(Clone)]
pub struct AttachedStore {
    pub alias: String,
    pub store: Store,
    pub principal: Option<String>,
    pub role: Option<String>,
    pub primary: bool,
    pub watcher: Option<StoreWatcherConfig>,
}

impl AttachedStore {
    /// Projects this [`AttachedStore`] into a pure [`AttachedBackend`] (carrying
    /// [`Store::as_hooked_backend`] so commit hooks and validators stay active).
    pub fn to_attached_backend(&self) -> AttachedBackend {
        AttachedBackend {
            alias: self.alias.clone(),
            backend: self.store.as_hooked_backend(),
            principal: self.principal.clone(),
            role: self.role.clone(),
            primary: self.primary,
            watcher: self.watcher.as_ref().map(|w| AttachedBackendWatch {
                caller: w.caller.clone(),
                filter: w.filter.clone(),
                since_seq: w.since_seq,
                turn: w.turn,
            }),
        }
    }
}

#[derive(Clone, Default)]
pub struct StoreAdapter {
    stores: Vec<AttachedStore>,
    pub watcher: Option<StoreWatcherConfig>,
    tag_lookup: Option<NodeTagLookup>,
    modes: BTreeMap<String, StoreAccessMode>,
    profiles: BTreeMap<String, StoreProfile>,
    probed_profiles: BTreeSet<String>,
    client_only: BTreeMap<String, bool>,
    store_uids: BTreeMap<String, String>,
    remotes: BTreeMap<String, bool>,
}

impl From<Store> for StoreAdapter {
    fn from(store: Store) -> Self {
        Self {
            stores: vec![AttachedStore {
                alias: DEFAULT_STORE_ALIAS.into(),
                store,
                principal: None,
                role: None,
                primary: true,
                watcher: None,
            }],
            watcher: None,
            tag_lookup: None,
            modes: BTreeMap::new(),
            profiles: BTreeMap::new(),
            probed_profiles: BTreeSet::new(),
            client_only: BTreeMap::new(),
            store_uids: BTreeMap::new(),
            remotes: BTreeMap::new(),
        }
    }
}

impl StoreAdapter {
    pub fn with_tag_lookup(mut self, lookup: NodeTagLookup) -> Self {
        self.tag_lookup = Some(lookup);
        self
    }

    pub fn with_modes(mut self, modes: BTreeMap<String, StoreAccessMode>) -> Self {
        self.modes.extend(modes);
        self
    }

    pub fn with_profiles(mut self, profiles: BTreeMap<String, StoreProfile>) -> Self {
        for alias in profiles.keys() {
            self.probed_profiles.remove(alias);
        }
        self.profiles.extend(profiles);
        self
    }

    pub fn with_client_only(mut self, client_only: BTreeMap<String, bool>) -> Self {
        self.client_only.extend(client_only);
        self
    }

    pub fn with_store_uids(mut self, uids: BTreeMap<String, String>) -> Self {
        self.store_uids.extend(uids);
        self
    }

    pub fn with_remotes(mut self, remotes: BTreeMap<String, bool>) -> Self {
        self.remotes.extend(remotes);
        self
    }

    pub fn mode_for(&self, alias: &str) -> StoreAccessMode {
        self.modes.get(alias).copied().unwrap_or(StoreAccessMode::Rw)
    }

    pub fn from_attached(stores: Vec<AttachedStore>) -> Result<Self, String> {
        if stores.is_empty() {
            return Err("StoreAdapter requires at least one store".into());
        }
        let mut seen = HashSet::new();
        let mut primaries = 0usize;
        let mut normalized = Vec::with_capacity(stores.len());
        for mut att in stores {
            att.alias =
                validate_identifier("store alias", &att.alias).map_err(|e| e.to_string())?;
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
            if att.primary {
                primaries += 1;
            }
            normalized.push(att);
        }
        if primaries > 1 {
            return Err("at most one primary store is allowed".into());
        }
        if primaries == 0 {
            normalized[0].primary = true;
        }
        let watcher = normalized
            .iter()
            .find(|s| s.primary)
            .and_then(|s| s.watcher.clone());
        Ok(Self {
            stores: normalized,
            watcher,
            tag_lookup: None,
            modes: BTreeMap::new(),
            profiles: BTreeMap::new(),
            probed_profiles: BTreeSet::new(),
            client_only: BTreeMap::new(),
            store_uids: BTreeMap::new(),
            remotes: BTreeMap::new(),
        })
    }
    pub fn stores(&self) -> &[AttachedStore] {
        &self.stores
    }
    pub fn map_watchers(mut self, mut f: impl FnMut(&mut StoreWatcherConfig)) -> Self {
        for att in &mut self.stores {
            if let Some(ref mut w) = att.watcher {
                f(w);
            }
        }
        if let Some(ref mut w) = self.watcher {
            f(w);
        }
        self
    }
    pub fn from_config(cfg: &StoreConfig) -> Result<Option<(Self, Store)>, String> {
        let opener = RpcStoreOpener::from_core_config(cfg.to_core_config());
        Self::from_config_with_opener(cfg, &opener)
    }
    pub fn from_config_with_opener(
        cfg: &StoreConfig,
        opener: &dyn StoreOpener,
    ) -> Result<Option<(Self, Store)>, String> {
        let atts = cfg.effective_attachments()?;
        if atts.is_empty() {
            return Ok(None);
        }
        let mut built = Vec::with_capacity(atts.len());
        let mut modes = BTreeMap::new();
        let mut profiles = BTreeMap::new();
        let mut client_only = BTreeMap::new();
        let mut store_uids = BTreeMap::new();
        let mut remotes = BTreeMap::new();
        let mut primary_store: Option<Store> = None;
        for att in atts {
            let raw = att
                .path
                .as_deref()
                .ok_or_else(|| format!("store attachment '{}' missing valid path", att.alias))?;
            let target = StoreTarget::parse(raw)
                .map_err(|e| format!("store attachment '{}' invalid target: {e}", att.alias))?;
            let store = opener.open(&target)?.with_caller(att.caller());
            if att.primary {
                primary_store = Some(store.clone());
            }
            let att_remote = is_remote_origin_target(raw);
            modes.insert(att.alias.clone(), att.mode);
            remotes.insert(att.alias.clone(), att_remote);
            if let Some(co) = att.client_only {
                client_only.insert(att.alias.clone(), co);
            }
            if let Some(uid) = opt_trimmed(att.store_uid.as_deref()) {
                verify_pinned_store_uid(&att.alias, &store, &uid)?;
                store_uids.insert(att.alias.clone(), uid);
            }
            let att_profile =
                resolve_store_profile(&store, att.primary, att_remote, Some(raw), att.profile);
            profiles.insert(att.alias.clone(), att_profile);
            built.push(AttachedStore {
                alias: att.alias.clone(),
                store,
                principal: opt_trimmed(att.principal.as_deref()),
                role: opt_trimmed(att.role.as_deref()),
                primary: att.primary,
                watcher: att.watcher_enabled().then(|| att.to_watcher_config()),
            });
        }
        let mut adapter = Self::from_attached(built)?
            .with_modes(modes)
            .with_profiles(profiles)
            .with_client_only(client_only)
            .with_store_uids(store_uids)
            .with_remotes(remotes);
        adapter.probed_profiles.extend(adapter.profiles.keys().cloned());
        let primary = primary_store.unwrap_or_else(|| adapter.stores[0].store.clone());
        Ok(Some((adapter, primary)))
    }
}

struct ControlStopRule {
    alias: String,
    default_principal: String,
    targets: Vec<String>,
    control_kinds: Vec<String>,
}

fn register_store_shutdown(ctx: &mut Context, shut_targets: Vec<ControlStopRule>) {
    if shut_targets.is_empty() {
        return;
    }
    ctx.on("store-shutdown", ["store.event"], move |i, _| {
        let f = |k| opt_trimmed(i.payload()[k].as_str()).unwrap_or_default();
        let (kind, tgt, actor) = (f("kind"), f("target"), f("actor"));
        let ev_alias = read_wake_origin(&i.event)
            .filter(|wo| wo.primary)
            .and_then(|wo| opt_trimmed(Some(&wo.store_alias)));
        let matched = !kind.is_empty()
            && ev_alias.is_some()
            && shut_targets.iter().any(|rule| {
                if ev_alias.as_deref() != Some(rule.alias.as_str()) {
                    return false;
                }
                let kind_ok = rule.control_kinds.iter().any(|ck| {
                    let ck = ck.trim();
                    !ck.is_empty() && kind.eq_ignore_ascii_case(ck)
                });
                if !kind_ok {
                    return false;
                }
                let p = i.ctx().map_or_else(
                    || rule.default_principal.clone(),
                    |c| {
                        caller_for_store_ctx(
                            &c.trusted(),
                            Some(&rule.alias),
                            None,
                            &Caller::new(rule.default_principal.clone()),
                        )
                        .principal
                    },
                );
                targets_principal(&tgt, &p)
                    || (actor != p
                        && !tgt.is_empty()
                        && (tgt == "*" || rule.targets.iter().any(|t| *t == tgt || t == "*")))
            });
        let force = i.payload()["payload"]["force"].as_bool().unwrap_or(false);
        async move {
            Ok(if matched {
                let mut pl =
                    json!({"force": force, "reason": format!("store shutdown by {actor}")});
                if let Some(ref a) = ev_alias {
                    pl["store"] = json!(a);
                }
                Output {
                    emit: vec![Event::new("shutdown", pl).with_priority(1)],
                    ..Default::default()
                }
            } else {
                Output::default()
            })
        }
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreAttachmentInfo {
    pub alias: String,
    pub path: Option<PathBuf>,
    pub principal: String,
    pub role: Option<String>,
    pub primary: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreHandle {
    pub primary_path: Option<PathBuf>,
    pub primary_target: Option<String>,
    pub primary_principal: Option<String>,
    pub stores: Vec<StoreAttachmentInfo>,
}

impl StoreHandle {
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        let pb = path.into();
        let tgt = pb.to_string_lossy().into_owned();
        Self {
            primary_path: Some(pb),
            primary_target: Some(tgt),
            primary_principal: None,
            stores: Vec::new(),
        }
    }

    pub fn from_target(target: impl Into<String>) -> Self {
        let tgt = target.into();
        let pb =
            (!is_remote_store_target(&tgt) && !is_memory_target(&tgt)).then(|| PathBuf::from(&tgt));
        Self {
            primary_path: pb,
            primary_target: Some(tgt),
            primary_principal: None,
            stores: Vec::new(),
        }
    }

    pub fn primary_path(&self) -> Option<&Path> {
        self.primary_path.as_deref()
    }

    pub fn primary_target(&self) -> Option<&str> {
        self.primary_target.as_deref()
    }
}

impl StoreAdapter {
    pub fn register(mut self, ctx: &mut Context) {
        if self.stores.is_empty() {
            if let Ok(Some((r, _))) =
                StoreConfig::load_from_path(config_path(&ctx.trusted()).as_deref())
                    .and_then(|c| Self::from_config(&c))
            {
                r.register(ctx);
            }
            return;
        }
        if self.stores.len() == 1 && self.stores[0].watcher.is_none() && self.watcher.is_some() {
            self.stores[0].watcher = self.watcher.clone();
        }
        let mut trusted_map = Map::new();
        let mut store_infos = Vec::new();
        let mut slots = Vec::with_capacity(self.stores.len());
        let mut shut_targets: Vec<ControlStopRule> = Vec::new();
        let mut primary_hint: Option<(PathBuf, Option<String>)> = None;
        let (
            stores,
            tag_lookup,
            modes,
            profiles,
            probed_profiles,
            client_only,
            store_uids,
            remotes,
        ) = (
            self.stores,
            self.tag_lookup,
            self.modes,
            self.profiles,
            self.probed_profiles,
            self.client_only,
            self.store_uids,
            self.remotes,
        );
        for att in stores {
            let def = att.store.default_caller().clone();
            let att_mode = modes.get(&att.alias).copied().unwrap_or(StoreAccessMode::Rw);
            let att_remote = remotes
                .get(&att.alias)
                .copied()
                .unwrap_or_else(|| is_remote_store_origin(&att.store));
            let configured_profile = profiles.get(&att.alias).copied();
            let att_profile = match configured_profile {
                Some(profile) if probed_profiles.contains(&att.alias) => {
                    if att.primary { profile } else { StoreProfile::Shared }
                }
                _ => resolve_store_profile(
                    &att.store,
                    att.primary,
                    att_remote,
                    None,
                    configured_profile,
                ),
            };
            let att_uid = store_uids
                .get(&att.alias)
                .cloned()
                .or_else(|| {
                    (att.primary && !att_remote)
                        .then(|| att.store.sync_meta().ok().map(|m| m.store_uid))
                        .flatten()
                })
                .unwrap_or_default();
            let cur_trusted = ctx.trusted();
            let existing_entry = trusted_store_entry(&cur_trusted, Some(&att.alias));
            let eff_pr = att
                .principal
                .clone()
                .or_else(|| {
                    existing_entry
                        .and_then(|e| opt_trimmed(e.get("principal").and_then(Value::as_str)))
                })
                .or_else(|| {
                    att.primary
                        .then(|| opt_trimmed(ctx.trusted().get("principal").and_then(Value::as_str)))
                        .flatten()
                });
            let eff_role = att
                .role
                .clone()
                .or_else(|| {
                    existing_entry.and_then(|e| opt_trimmed(e.get("role").and_then(Value::as_str)))
                })
                .or_else(|| {
                    att.primary
                        .then(|| opt_trimmed(ctx.trusted().get("role").and_then(Value::as_str)))
                        .flatten()
                });
            let p = eff_pr.clone().unwrap_or_else(|| def.principal.clone());
            if att.primary {
                if ctx.trusted().get("principal").is_none() {
                    if let Some(ref pr) = eff_pr {
                        ctx.set_trusted("principal", json!(pr));
                    }
                }
                if ctx.trusted().get("role").is_none() {
                    if let Some(ref r) = eff_role {
                        ctx.set_trusted("role", json!(r));
                    }
                }
                if let Some(path) = att.store.path() {
                    primary_hint = Some((path.to_path_buf(), eff_pr.clone()));
                }
            }
            let att_client_only = resolve_client_only(
                att.primary,
                att_mode,
                att_profile,
                client_only.get(&att.alias).copied(),
            );
            let path_pb = att.store.path().map(Path::to_path_buf);
            let path_val = path_pb.as_ref().map(|pb| pb.to_string_lossy().into_owned());
            trusted_map.insert(
                att.alias.clone(),
                json!({
                    "principal": eff_pr,
                    "role": eff_role,
                    "path": path_val,
                    "primary": att.primary,
                    "mode": att_mode.as_str(),
                    "profile": att_profile.as_str(),
                    "client_only": att_client_only,
                    "remote": att_remote,
                    "store_uid": att_uid,
                }),
            );
            store_infos.push(StoreAttachmentInfo {
                alias: att.alias.clone(),
                path: path_pb,
                principal: p.clone(),
                role: eff_role.clone(),
                primary: att.primary,
            });
            slots.push(StoreSlot {
                alias: att.alias.clone(),
                store: att.store.clone(),
                default_caller: Caller::new(p.clone()),
                primary: att.primary,
            });
            let mut shut = effective_targets_for(Some(&p), eff_role.as_deref(), true, &[]);
            if let Ok(canon) = crate::backend::canonical_caller_principal(&p) {
                extend_unique(&mut shut, [canon]);
            }
            if let Some(ref r) = eff_role {
                let rt = if r.starts_with("role:") { r.clone() } else { format!("role:{r}") };
                extend_unique(&mut shut, [rt]);
            }
            let mut ctrl_kinds: Vec<String> = Vec::new();
            if let Some(mut wcfg) = att.watcher {
                if let Some(ref cks) = wcfg.filter.control_kinds {
                    extend_unique(&mut ctrl_kinds, cks.iter().cloned());
                }
                let wf = &mut wcfg.filter;
                if (!wf.targets.is_empty() && !wf.targets.iter().any(|t| t == "*"))
                    || (wf.targets.is_empty()
                        && wf.kinds.is_empty()
                        && wf.mentions.is_empty()
                        && wf.tags.is_empty())
                {
                    let targets =
                        effective_targets_for(Some(&p), eff_role.as_deref(), true, &wf.targets);
                    extend_unique(&mut wf.targets, targets);
                }
                extend_unique(&mut shut, wf.targets.iter().cloned());
                let mut watcher = StoreWatcher::new(att.store.clone(), wcfg)
                    .with_alias(&att.alias)
                    .with_primary(att.primary)
                    .with_remote(att_remote)
                    .with_profile(att_profile);
                if !att_uid.is_empty() {
                    watcher = watcher.with_store_uid(&att_uid);
                }
                if let Some(ref lookup) = tag_lookup {
                    watcher = watcher.with_tag_lookup(Arc::clone(lookup));
                }
                watcher.register_source(ctx);
            }
            if att.primary && !ctrl_kinds.is_empty() {
                shut_targets.push(ControlStopRule {
                    alias: att.alias,
                    default_principal: p,
                    targets: shut,
                    control_kinds: ctrl_kinds,
                });
            }
        }
        ctx.set_trusted(TRUSTED_STORES, Value::Object(trusted_map));
        if let Some((path, pr)) = primary_hint {
            if ctx.extensions.get::<StoreHandle>().is_none() {
                let target = path.to_string_lossy().into_owned();
                ctx.extensions.insert(StoreHandle {
                    primary_path: Some(path),
                    primary_target: Some(target),
                    primary_principal: pr,
                    stores: store_infos,
                });
            }
        }
        if let Ok(tools) = StoreRouter::from_stores(slots) {
            tools.with_modes(modes).register(ctx);
        }
        register_store_shutdown(ctx, shut_targets);
    }
}

// `STORE_BACKEND_ENV_TARGET`, `STORE_BACKEND_ENV_SCOPE`, `StoreBackendKind`, and
// `DRIVERLESS_BACKEND_ERR_MARKER` are canonically re-exported from `impromptu_core::state` above.

pub use impromptu_core::state::{
    is_loopback_store_target, is_memory_target, is_remote_backend_origin, is_remote_origin_target,
    is_remote_store_target, parse_store_uri_scheme, resolve_client_only,
    try_resolve_store_profile_backend, verify_pinned_store_uid_backend,
};

/// Returns `true` when `store` targets a remote or distributed Store rather than a local SQLite
/// file, in-memory store, or local `impromptu-store` RPC proxy over a local SQLite file.
pub fn is_remote_store_origin(store: &Store) -> bool {
    is_remote_backend_origin(store.backend().as_ref())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolves the effective [`StoreProfile`] for an attachment, returning a redacted `Err` on
/// `store:meta` or `store_members` probe failure so callers can avoid latching transient errors.
pub fn try_resolve_store_profile(
    store: &Store,
    primary: bool,
    origin_remote: bool,
    target: Option<&str>,
    configured: Option<StoreProfile>,
) -> Result<StoreProfile, String> {
    try_resolve_store_profile_backend(
        store.backend().as_ref(),
        primary,
        origin_remote,
        target,
        configured,
    )
}

/// Resolves the effective [`StoreProfile`] for an attachment (`specs/multi-user.md`).
///
/// Performs zero Store reads when the host does not allow `Personal`, and fails closed to
/// [`StoreProfile::Shared`] (logging a concise redacted diagnostic) on any probe error.
pub fn resolve_store_profile(
    store: &Store,
    primary: bool,
    origin_remote: bool,
    target: Option<&str>,
    configured: Option<StoreProfile>,
) -> StoreProfile {
    match try_resolve_store_profile(store, primary, origin_remote, target, configured) {
        Ok(profile) => profile,
        Err(err) => {
            eprintln!("[store] failed to resolve store profile (defaulting to shared): {err}");
            StoreProfile::Shared
        }
    }
}

pub fn format_store_uri(scheme: &str, target: &str) -> Result<String, String> {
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

pub use impromptu_core::state::{
    redact_json_uri_passwords_in_place, redact_store_path, redact_store_uri,
    redact_uri_passwords_in_text, REDACTED_URI_PASSWORD,
};

/// Shared multi-backend Store URL environment variable (`sqlite://`, `memory://`, `http(s)://`,
/// `postgres(ql)://`, or `<plugin>://`). Mutually exclusive with [`STORE_ENV_URL_FILE`].
pub const STORE_ENV_URL: &str = "IMP_STORE_URL";
/// Path to a regular file holding the primary Store URL (keeps credentials out of `argv` and env).
pub const STORE_ENV_URL_FILE: &str = "IMP_STORE_URL_FILE";
/// Path to a regular file holding the Store password when omitted from the URL (e.g. PostgreSQL).
pub const STORE_ENV_PASSWORD_FILE: &str = "IMP_STORE_PASSWORD_FILE";
/// Environment variable holding a Bearer token for remote `http(s)://` Store connections.
pub const STORE_ENV_TOKEN: &str = "IMP_STORE_TOKEN";
/// Path to a regular file holding a Bearer token for remote `http(s)://` Store connections.
pub const STORE_ENV_TOKEN_FILE: &str = "IMP_STORE_TOKEN_FILE";
/// Maximum size of a Store URL or token secret file (64 KiB).
pub const MAX_STORE_SECRET_FILE_BYTES: u64 = 64 * 1024;

fn is_secret_uri_param_key(key_low: &str) -> bool {
    matches!(
        key_low,
        "password"
            | "passwd"
            | "pwd"
            | "token"
            | "access_token"
            | "refresh_token"
            | "auth_token"
            | "scope_token"
            | "bearer"
            | "api_key"
            | "apikey"
            | "secret"
            | "client_secret"
            | "key"
            | "sig"
            | "signature"
    )
}

fn redact_secret_kv_pairs(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for (idx, pair) in segment.split('&').enumerate() {
        if idx > 0 {
            out.push('&');
        }
        let Some((k, v)) = pair.split_once('=') else {
            out.push_str(pair);
            continue;
        };
        let key_low = percent_decode_lossy(k).trim().to_ascii_lowercase();
        out.push_str(k);
        out.push('=');
        if is_secret_uri_param_key(&key_low) && !v.is_empty() {
            out.push_str(REDACTED_URI_PASSWORD);
        } else {
            out.push_str(v);
        }
    }
    out
}

/// Parses a Store URI scheme into its canonical [`StoreBackendKind`], normalizing `https` to
/// `http` (alongside `core`'s `postgresql` -> `postgres` normalization).
pub(crate) fn backend_kind_for_scheme(scheme: &str) -> Result<StoreBackendKind, String> {
    if scheme.eq_ignore_ascii_case("https") {
        return Ok(StoreBackendKind::Plugin("http".into()));
    }
    StoreBackendKind::parse(scheme)
}

/// Redacts embedded URI userinfo passwords, `direct_url` credentials, and secret query/fragment
/// parameters (`password`, `token`, `access_token`, `api_key`, `secret`, `bearer`, etc.) to
/// `<redacted>`, leaving local filesystem paths and credential-free URIs untouched. Idempotent.
pub fn redact_store_url_secrets(raw: &str) -> String {
    let base = redact_store_uri(raw);
    let trimmed_start = base.len() - base.trim_start().len();
    let trimmed_end = base.trim_end().len();
    if trimmed_start >= trimmed_end {
        return base;
    }
    let trimmed = &base[trimmed_start..trimmed_end];
    if parse_store_uri_scheme(trimmed).is_none() {
        return base;
    }
    let (before_frag, frag) = match trimmed.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (trimmed, None),
    };
    let (head, query) = match before_frag.split_once('?') {
        Some((h, q)) => (h, Some(q)),
        None => (before_frag, None),
    };
    if query.is_none() && frag.is_none() {
        return base;
    }
    let mut out = String::with_capacity(base.len());
    out.push_str(&base[..trimmed_start]);
    out.push_str(head);
    if let Some(q) = query {
        out.push('?');
        out.push_str(&redact_secret_kv_pairs(q));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(&redact_secret_kv_pairs(f));
    }
    out.push_str(&base[trimmed_end..]);
    out
}

/// Reads a bounded Store URL/token secret file into a zeroized-on-drop buffer, trimming
/// surrounding whitespace and rejecting missing, non-regular, oversized, empty, or
/// control-character-containing files without ever echoing file contents.
pub fn read_store_secret_file(label: &str, path: &Path) -> Result<zeroize::Zeroizing<String>, String> {
    use std::io::Read as _;
    let raw_p = path.to_string_lossy();
    let resolved = if raw_p.starts_with("~/") {
        resolve_path(&raw_p).unwrap_or_else(|| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    // Stat before opening so pointing a secret-file path at a FIFO cannot block `File::open`.
    let pre_meta = std::fs::metadata(&resolved)
        .map_err(|e| format!("failed to stat {label} '{}': {e}", resolved.display()))?;
    if !pre_meta.is_file() {
        return Err(format!("{label} '{}' must be a regular file", resolved.display()));
    }
    let file = std::fs::File::open(&resolved)
        .map_err(|e| format!("failed to open {label} '{}': {e}", resolved.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat {label} '{}': {e}", resolved.display()))?;
    if !meta.is_file() {
        return Err(format!("{label} '{}' must be a regular file", resolved.display()));
    }
    if meta.len() > MAX_STORE_SECRET_FILE_BYTES {
        return Err(format!(
            "{label} '{}' exceeds {MAX_STORE_SECRET_FILE_BYTES} bytes",
            resolved.display()
        ));
    }
    let mut buf = zeroize::Zeroizing::new(Vec::new());
    file.take(MAX_STORE_SECRET_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {label} '{}': {e}", resolved.display()))?;
    if buf.len() as u64 > MAX_STORE_SECRET_FILE_BYTES {
        return Err(format!(
            "{label} '{}' exceeds {MAX_STORE_SECRET_FILE_BYTES} bytes",
            resolved.display()
        ));
    }
    let text = std::str::from_utf8(&buf)
        .map_err(|_| format!("{label} '{}' is not valid UTF-8", resolved.display()))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} '{}' is empty", resolved.display()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "{label} '{}' must not contain embedded control characters",
            resolved.display()
        ));
    }
    Ok(zeroize::Zeroizing::new(trimmed.to_string()))
}

/// Resolves `IMP_STORE_URL` or `IMP_STORE_URL_FILE` via `lookup`, failing closed when both are set
/// or when `IMP_STORE_URL_FILE` cannot be read.
pub fn resolve_store_url_from_env_lookup(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<zeroize::Zeroizing<String>>, String> {
    let raw_url = lookup(STORE_ENV_URL).and_then(|v| opt_trimmed(Some(&v)));
    let raw_file = lookup(STORE_ENV_URL_FILE).and_then(|v| opt_trimmed(Some(&v)));
    match (raw_url, raw_file) {
        (Some(_), Some(_)) => Err(format!(
            "{STORE_ENV_URL} and {STORE_ENV_URL_FILE} are mutually exclusive"
        )),
        (Some(u), None) => {
            if u.chars().any(char::is_control) {
                return Err(format!("{STORE_ENV_URL} must not contain control characters"));
            }
            Ok(Some(zeroize::Zeroizing::new(u)))
        }
        (None, Some(f)) => read_store_secret_file(STORE_ENV_URL_FILE, Path::new(&f)).map(Some),
        (None, None) => Ok(None),
    }
}

fn percent_decode_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn uri_has_query_key(raw: &str, wanted: &str) -> bool {
    let Some((_, rest)) = raw.split_once('?') else {
        return false;
    };
    let query = rest.split('#').next().unwrap_or(rest);
    query.split('&').any(|pair| {
        pair.split_once('=')
            .is_some_and(|(k, _)| percent_decode_lossy(k).trim().eq_ignore_ascii_case(wanted))
    })
}

/// `[store.<backend>]` subtable for external OOP store plugins.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StorePluginSection {
    pub database: Option<String>,
    pub target: Option<String>,
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_file: Option<String>,
    pub scope: Option<String>,
    pub poll_ms: Option<u64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl std::fmt::Debug for StorePluginSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let extra_keys: Vec<&String> = self.extra.keys().collect();
        f.debug_struct("StorePluginSection")
            .field("database", &self.database.as_deref().map(redact_store_url_secrets))
            .field("target", &self.target.as_deref().map(redact_store_url_secrets))
            .field("uri", &self.uri.as_deref().map(redact_store_url_secrets))
            .field("url", &self.url.as_deref().map(redact_store_url_secrets))
            .field("url_file", &self.url_file)
            .field("scope", &self.scope)
            .field("poll_ms", &self.poll_ms)
            .field("extra_keys", &extra_keys)
            .finish()
    }
}

impl StorePluginSection {
    pub fn configured_target(&self) -> Option<String> {
        opt_trimmed(self.uri.as_deref())
            .or_else(|| opt_trimmed(self.url.as_deref()))
            .or_else(|| opt_trimmed(self.target.as_deref()))
            .or_else(|| opt_trimmed(self.database.as_deref()))
    }

    pub fn has_configured_target(&self) -> bool {
        self.configured_target().is_some() || opt_trimmed(self.url_file.as_deref()).is_some()
    }

    pub fn resolve_configured_target(&self, section_label: &str) -> Result<Option<String>, String> {
        let inline = self.configured_target();
        let file = opt_trimmed(self.url_file.as_deref());
        match (inline, file) {
            (Some(_), Some(_)) => Err(format!(
                "ambiguous [{section_label}]: specify either url_file or uri/url/target/database, not both"
            )),
            (Some(t), None) => Ok(Some(t)),
            (None, Some(f)) => read_store_secret_file(
                &format!("[{section_label}].url_file"),
                Path::new(&f),
            )
            .map(|s| Some(s.as_str().to_string())),
            (None, None) => Ok(None),
        }
    }
}

/// Pure `[store]` section parsed by `packages/store` and shared across `imp`/`ui`/store plugins.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CoreStoreSection {
    pub backend: Option<String>,
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_mode: Option<GraphSchemaMode>,
    #[serde(flatten)]
    pub plugins: BTreeMap<String, Value>,
}

impl std::fmt::Debug for CoreStoreSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let plugin_keys: Vec<&String> = self.plugins.keys().collect();
        f.debug_struct("CoreStoreSection")
            .field("backend", &self.backend)
            .field("path", &self.path.as_deref().map(redact_store_url_secrets))
            .field("url", &self.url.as_deref().map(redact_store_url_secrets))
            .field("url_file", &self.url_file)
            .field("schema_mode", &self.schema_mode)
            .field("plugin_keys", &plugin_keys)
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResolvedStoreTarget {
    pub kind: StoreBackendKind,
    pub target: Option<String>,
    pub scope: Option<String>,
    pub poll_ms: Option<u64>,
    pub options: BTreeMap<String, Value>,
}

impl std::fmt::Debug for ResolvedStoreTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let option_keys: Vec<&String> = self.options.keys().collect();
        f.debug_struct("ResolvedStoreTarget")
            .field("kind", &self.kind)
            .field("target", &self.target.as_deref().map(redact_store_url_secrets))
            .field("scope", &self.scope)
            .field("poll_ms", &self.poll_ms)
            .field("option_keys", &option_keys)
            .finish()
    }
}

impl CoreStoreSection {
    pub fn load_from_path(cfg: Option<&Path>) -> Result<Self, String> {
        let Some(p) = cfg else { return Ok(Self::default()) };
        if !p.exists() {
            return Ok(Self::default());
        }
        let sec: Self =
            try_load_config_section(p, "store").map_err(|e| redact_uri_passwords_in_text(&e))?;
        if sec.plugins.contains_key("plugins") {
            return Err(format!(
                "legacy [store.plugins] section is no longer supported in {}; move entries under [plugins] (routed automatically by plugin.toml scope)",
                p.display()
            ));
        }
        Ok(sec)
    }

    fn parse_plugin_val(v: &Value) -> Option<StorePluginSection> {
        v.is_object().then(|| serde_json::from_value::<StorePluginSection>(v.clone()).ok()).flatten()
    }

    fn resolve_plugin_scope(
        scheme: &str,
        sec: Option<&StorePluginSection>,
        env_scope: Option<&str>,
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let env_prefix = format!("IMP_{}", scheme.to_ascii_uppercase().replace('-', "_"));
        let plugin_env_scope = lookup(&format!("{env_prefix}_SCOPE"));
        opt_trimmed(env_scope)
            .or_else(|| opt_trimmed(plugin_env_scope.as_deref()))
            .or_else(|| sec.and_then(|s| opt_trimmed(s.scope.as_deref())))
    }

    pub fn plugin_section(&self, name: &str) -> Option<StorePluginSection> {
        let low = name.trim().to_ascii_lowercase();
        let short = low.strip_suffix("_store").or_else(|| low.strip_suffix("-store")).unwrap_or(&low);
        self.plugins
            .get(&low)
            .or_else(|| self.plugins.get(short))
            .or_else(|| self.plugins.get(&format!("{short}_store")))
            .and_then(Self::parse_plugin_val)
    }

    fn sqlite_section_path(&self) -> Option<String> {
        self.plugins
            .get("sqlite")
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("path"))
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
    }

    /// Resolves `[store].url` or `[store].url_file`, failing closed when both are set or when
    /// `url_file` cannot be read.
    pub fn resolve_store_url_field(&self) -> Result<Option<String>, String> {
        let inline = opt_trimmed(self.url.as_deref());
        let file = opt_trimmed(self.url_file.as_deref());
        match (inline, file) {
            (Some(_), Some(_)) => {
                Err("ambiguous [store]: specify either url or url_file, not both".into())
            }
            (Some(u), None) => Ok(Some(u)),
            (None, Some(f)) => {
                read_store_secret_file("[store].url_file", Path::new(&f))
                    .map(|s| Some(s.as_str().to_string()))
            }
            (None, None) => Ok(None),
        }
    }

    fn resolve_explicit_target_str(
        &self,
        ov: String,
        env_scope: Option<&str>,
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<ResolvedStoreTarget, String> {
        if is_memory_target(&ov) {
            return Ok(ResolvedStoreTarget {
                kind: StoreBackendKind::Memory,
                target: Some("memory".into()),
                ..Default::default()
            });
        }
        if let Some((scheme, _)) = parse_store_uri_scheme(&ov) {
            let kind = backend_kind_for_scheme(scheme)?;
            let canon = kind.as_str();
            let sec = self.plugin_section(canon);
            let scope = (!uri_has_query_key(&ov, "scope"))
                .then(|| Self::resolve_plugin_scope(canon, sec.as_ref(), env_scope, lookup))
                .flatten();
            let poll_ms = (!uri_has_query_key(&ov, "poll_ms"))
                .then(|| sec.as_ref().and_then(|s| s.poll_ms))
                .flatten();
            return Ok(ResolvedStoreTarget {
                kind,
                target: Some(ov),
                scope,
                poll_ms,
                options: sec.map(|s| s.extra).unwrap_or_default(),
            });
        }
        let p = resolve_path(&ov).unwrap_or_else(|| ov.into());
        Ok(ResolvedStoreTarget {
            kind: StoreBackendKind::Sqlite,
            target: Some(p.to_string_lossy().into_owned()),
            ..Default::default()
        })
    }

    pub fn resolve_backend(&self) -> Result<StoreBackendKind, String> {
        if self.plugins.contains_key("plugins") {
            return Err(
                "legacy [store.plugins] section is no longer supported; move entries under [plugins] (routed automatically by plugin.toml scope)"
                    .to_string(),
            );
        }
        if let Some(raw) = opt_trimmed(self.backend.as_deref()) {
            return StoreBackendKind::parse(&raw);
        }
        let configured_url = self.resolve_store_url_field()?;
        if let Some(p) = configured_url.or_else(|| opt_trimmed(self.path.as_deref())) {
            if is_memory_target(&p) {
                return Ok(StoreBackendKind::Memory);
            }
            if let Some((scheme, _)) = parse_store_uri_scheme(&p) {
                return backend_kind_for_scheme(scheme);
            }
            return Ok(StoreBackendKind::Sqlite);
        }
        if self.sqlite_section_path().is_some() {
            return Ok(StoreBackendKind::Sqlite);
        }
        if let Some((name, _)) = self.plugins.iter().find(|(name, v)| {
            Self::parse_plugin_val(v).is_some_and(|s| {
                // Unrelated subtables (e.g. `[store.backup]`) may carry a `url` key without
                // selecting a store backend; only `[store.http]` auto-selects from `url`.
                opt_trimmed(s.uri.as_deref()).is_some()
                    || opt_trimmed(s.target.as_deref()).is_some()
                    || opt_trimmed(s.database.as_deref()).is_some()
                    || opt_trimmed(s.url_file.as_deref()).is_some()
                    || (name.eq_ignore_ascii_case("http") && opt_trimmed(s.url.as_deref()).is_some())
            })
        }) {
            return StoreBackendKind::parse(name);
        }
        Ok(StoreBackendKind::Sqlite)
    }

    pub fn resolve_primary_target(&self, cli_override: Option<&str>) -> Result<ResolvedStoreTarget, String> {
        let env_target = std::env::var(STORE_BACKEND_ENV_TARGET).ok();
        let env_scope = std::env::var(STORE_BACKEND_ENV_SCOPE).ok();
        self.resolve_primary_target_with_env(cli_override, env_target.as_deref(), env_scope.as_deref())
    }

    pub fn resolve_primary_target_with_env(
        &self,
        cli_override: Option<&str>,
        env_target: Option<&str>,
        env_scope: Option<&str>,
    ) -> Result<ResolvedStoreTarget, String> {
        self.resolve_primary_target_with_env_lookup(cli_override, env_target, env_scope, |k| {
            std::env::var(k).ok()
        })
    }

    /// Like [`Self::resolve_primary_target_with_env`], reading `IMP_STORE_URL` /
    /// `IMP_STORE_URL_FILE` and plugin-scoped environment variables (`IMP_<BACKEND>_URL`,
    /// `IMP_<BACKEND>_URL_FILE`, `IMP_<BACKEND>_DATABASE`, `IMP_<BACKEND>_TARGET`,
    /// `IMP_<BACKEND>_SCOPE`) through `lookup` without reading or mutating process environment.
    pub fn resolve_primary_target_with_env_lookup(
        &self,
        cli_override: Option<&str>,
        env_target: Option<&str>,
        env_scope: Option<&str>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<ResolvedStoreTarget, String> {
        if let Some(ov) = opt_trimmed(cli_override) {
            return self.resolve_explicit_target_str(ov, env_scope, &lookup);
        }
        if let Some(env_url) = resolve_store_url_from_env_lookup(&lookup)? {
            return self.resolve_explicit_target_str(
                env_url.as_str().to_string(),
                env_scope,
                &lookup,
            );
        }

        let kind = self.resolve_backend()?;
        let configured_url = self.resolve_store_url_field()?;
        match kind {
            StoreBackendKind::Memory => Ok(ResolvedStoreTarget {
                kind,
                target: Some("memory".into()),
                ..Default::default()
            }),
            StoreBackendKind::Sqlite => {
                let raw_p = configured_url
                    .or_else(|| opt_trimmed(self.path.as_deref()))
                    .or_else(|| self.sqlite_section_path());
                if let Some(p) = raw_p.as_deref().filter(|p| is_remote_store_target(p)) {
                    return Err(format!(
                        "[store] backend = 'sqlite' conflicts with remote store URI '{}'",
                        redact_store_url_secrets(p)
                    ));
                }
                let resolved = match raw_p {
                    Some(p)
                        if parse_store_uri_scheme(&p)
                            .is_some_and(|(s, _)| s.eq_ignore_ascii_case("sqlite")) =>
                    {
                        match StoreTarget::parse(&p)? {
                            StoreTarget::Sqlite(pb) => Some(pb.to_string_lossy().into_owned()),
                            _ => None,
                        }
                    }
                    Some(p) => resolve_path(&p).map(|pb| pb.to_string_lossy().into_owned()),
                    None => None,
                };
                Ok(ResolvedStoreTarget { kind, target: resolved, ..Default::default() })
            }
            StoreBackendKind::Plugin(ref name) => {
                let scheme = name
                    .strip_suffix("_store")
                    .or_else(|| name.strip_suffix("-store"))
                    .unwrap_or(name);
                let sec = self.plugin_section(name);
                let raw_path = configured_url.or_else(|| opt_trimmed(self.path.as_deref()));
                if raw_path.as_deref().is_some_and(is_memory_target) {
                    return Err(format!(
                        "[store] backend = '{name}' conflicts with memory target in [store].path"
                    ));
                }
                let env_prefix = format!("IMP_{}", scheme.to_ascii_uppercase().replace('-', "_"));
                let plugin_env_url_key = format!("{env_prefix}_URL");
                let plugin_env_url_file_key = format!("{env_prefix}_URL_FILE");
                let plugin_env_url =
                    lookup(&plugin_env_url_key).and_then(|v| opt_trimmed(Some(&v)));
                let plugin_env_url_file =
                    lookup(&plugin_env_url_file_key).and_then(|v| opt_trimmed(Some(&v)));
                if plugin_env_url.is_some() && plugin_env_url_file.is_some() {
                    return Err(format!(
                        "{plugin_env_url_key} and {plugin_env_url_file_key} are mutually exclusive"
                    ));
                }
                let plugin_env_target = if let Some(u) = plugin_env_url {
                    Some(u)
                } else if let Some(f) = plugin_env_url_file {
                    Some(
                        read_store_secret_file(&plugin_env_url_file_key, Path::new(&f))?
                            .as_str()
                            .to_string(),
                    )
                } else {
                    [
                        format!("{env_prefix}_DATABASE"),
                        format!("{env_prefix}_TARGET"),
                    ]
                    .into_iter()
                    .find_map(|k| lookup(&k).and_then(|v| opt_trimmed(Some(&v))))
                };
                // `IMP_STORE_TARGET` is shared across backends (including SQLite file paths), so
                // for PostgreSQL only adopt it when it carries a `postgres://`/`postgresql://` URI.
                let shared_env_target = opt_trimmed(env_target).filter(|t| {
                    scheme != "postgres"
                        || parse_store_uri_scheme(t).is_some_and(|(s, _)| {
                            s.eq_ignore_ascii_case("postgres")
                                || s.eq_ignore_ascii_case("postgresql")
                        })
                });
                let raw_target = match shared_env_target
                    .or(plugin_env_target)
                    .or_else(|| raw_path.filter(|p| parse_store_uri_scheme(p).is_some()))
                {
                    Some(t) => Some(t),
                    None => match sec.as_ref() {
                        Some(s) => s.resolve_configured_target(&format!("store.{scheme}"))?,
                        None => None,
                    },
                }
                .ok_or_else(|| {
                    format!(
                        "[store] backend = '{name}' requires [store.{scheme}].database/target, {env_prefix}_URL, or [store].path URI"
                    )
                })?;
                let uri = format_store_uri(scheme, &raw_target)?;
                let scope = (!uri_has_query_key(&uri, "scope"))
                    .then(|| Self::resolve_plugin_scope(scheme, sec.as_ref(), env_scope, &lookup))
                    .flatten();
                let poll_ms = (!uri_has_query_key(&uri, "poll_ms"))
                    .then(|| sec.as_ref().and_then(|s| s.poll_ms))
                    .flatten();
                Ok(ResolvedStoreTarget {
                    kind,
                    target: Some(uri),
                    scope,
                    poll_ms,
                    options: sec.map(|s| s.extra).unwrap_or_default(),
                })
            }
        }
    }
}
