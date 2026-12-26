//! Store configuration loading, attachment resolution, and [`StoreAdapter`].

use crate::backend::{extend_unique, opt_trimmed, validate_non_empty, Caller};
use crate::rpc_backend::RpcStoreOpener;
use crate::store::{validate_identifier, Store, StoreOpener, StoreTarget};
use crate::tools::{StoreRouter, StoreSlot};
use crate::watcher::{
    build_watcher_config, effective_targets_for, targets_principal, watcher_enabled_fields,
    NodeTagLookup, StoreWatcher, StoreWatcherConfig, TagPredicate,
};
use impromptu_core::config::{config_path, resolve_path, try_load_config_section};
use impromptu_core::{Context, Event, Output};
use impromptu_turn::ContextTurnExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const DEFAULT_STORE_ALIAS: &str = "default";
pub(crate) const TRUSTED_STORES: &str = "stores";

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
    pub fn build_watcher(&self, store: Store) -> StoreWatcher {
        StoreWatcher::new(store, self.to_watcher_config())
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
    let root = impromptu_core::config::load_config_json(path)?;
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
    let root = impromptu_core::config::load_config_json(path)?;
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreConfig {
    pub backend: Option<String>,
    pub path: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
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
        let mut sc: Self = try_load_config_section(p, "store")?;
        for att in &mut sc.attachments {
            att.alias =
                validate_identifier("store alias", &att.alias).map_err(|e| e.to_string())?;
        }
        let extra = parse_stores_value(try_load_config_section::<Value>(p, "stores")?)?;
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

fn caller_for_ctx(t: &BTreeMap<String, Value>, sid: Option<&str>, def: &Caller) -> Caller {
    Caller::new(
        trusted_principal(t)
            .or_else(|| opt_trimmed(sid))
            .unwrap_or_else(|| def.principal.clone()),
    )
}

pub fn caller_for_store_ctx(
    t: &BTreeMap<String, Value>,
    alias: Option<&str>,
    sid: Option<&str>,
    def: &Caller,
) -> Caller {
    if let Some(entry) = trusted_store_entry(t, alias) {
        if let Some(p) = opt_trimmed(entry.get("principal").and_then(Value::as_str)) {
            return Caller::new(p);
        }
        if entry.get("primary").and_then(Value::as_bool) == Some(true) {
            return caller_for_ctx(t, sid, def);
        }
        return Caller::new(opt_trimmed(sid).unwrap_or_else(|| def.principal.clone()));
    }
    if t.get(TRUSTED_STORES)
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty())
    {
        return Caller::new(opt_trimmed(sid).unwrap_or_else(|| def.principal.clone()));
    }
    caller_for_ctx(t, sid, def)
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

#[derive(Clone, Default)]
pub struct StoreAdapter {
    stores: Vec<AttachedStore>,
    pub watcher: Option<StoreWatcherConfig>,
    tag_lookup: Option<NodeTagLookup>,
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
        }
    }
}

impl StoreAdapter {
    pub fn with_tag_lookup(mut self, lookup: NodeTagLookup) -> Self {
        self.tag_lookup = Some(lookup);
        self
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
            built.push(AttachedStore {
                alias: att.alias.clone(),
                store,
                principal: opt_trimmed(att.principal.as_deref()),
                role: opt_trimmed(att.role.as_deref()),
                primary: att.primary,
                watcher: att.watcher_enabled().then(|| att.to_watcher_config()),
            });
        }
        let adapter = Self::from_attached(built)?;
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
        let ev_alias = opt_trimmed(
            i.payload()["store_alias"]
                .as_str()
                .or_else(|| i.payload()["store"].as_str()),
        );
        let matched = !kind.is_empty()
            && shut_targets.iter().any(|rule| {
                if ev_alias.as_deref().is_some_and(|a| a != rule.alias) {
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
        let (stores, tag_lookup) = (self.stores, self.tag_lookup);
        for att in stores {
            let def = att.store.default_caller().clone();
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
            let path_pb = att.store.path().map(Path::to_path_buf);
            let path_val = path_pb.as_ref().map(|pb| pb.to_string_lossy().into_owned());
            trusted_map.insert(
                att.alias.clone(),
                json!({ "principal": eff_pr, "role": eff_role, "path": path_val, "primary": att.primary }),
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
                let mut watcher = StoreWatcher::new(att.store.clone(), wcfg).with_alias(&att.alias);
                if let Some(ref lookup) = tag_lookup {
                    watcher = watcher.with_tag_lookup(Arc::clone(lookup));
                }
                watcher.register_source(ctx);
            }
            if !ctrl_kinds.is_empty() {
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
            tools.register(ctx);
        }
        register_store_shutdown(ctx, shut_targets);
    }
}

pub const STORE_BACKEND_ENV_TARGET: &str = "IMP_STORE_TARGET";
pub const STORE_BACKEND_ENV_SCOPE: &str = "IMP_STORE_SCOPE";

/// Active `[store]` backend driver selected via config, URI, or CLI override.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreBackendKind {
    #[default]
    Sqlite,
    Memory,
    Plugin(String),
}

impl StoreBackendKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            "" | "sqlite" | "store" => Ok(Self::Sqlite),
            "memory" | ":memory:" => Ok(Self::Memory),
            "postgresql" => Ok(Self::Plugin("postgres".into())),
            "postgresql_store" | "postgresql-store" => Ok(Self::Plugin("postgres_store".into())),
            other => {
                if !other.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
                    return Err(format!(
                        "invalid [store].backend '{raw}' (expected 'sqlite', 'memory', or a plugin name)"
                    ));
                }
                Ok(Self::Plugin(other.to_string()))
            }
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Memory => "memory",
            Self::Plugin(name) => name.as_str(),
        }
    }

    pub fn plugin_name(&self) -> Option<&str> {
        match self {
            Self::Sqlite => Some("store"),
            Self::Memory => None,
            Self::Plugin(name) => Some(name.as_str()),
        }
    }

    pub fn binary_name(&self) -> Option<String> {
        match self {
            Self::Sqlite => Some("impromptu-store".into()),
            Self::Memory => None,
            Self::Plugin(name) => {
                let k = name.replace('_', "-");
                if k.ends_with("-store") {
                    Some(format!("impromptu-{k}"))
                } else {
                    Some(format!("impromptu-{k}-store"))
                }
            }
        }
    }
}

pub fn parse_store_uri_scheme(raw: &str) -> Option<(&str, &str)> {
    let trimmed = raw.trim();
    let idx = trimmed.find("://")?;
    let scheme = &trimmed[..idx];
    if scheme.is_empty()
        || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        || scheme.eq_ignore_ascii_case("file")
        || scheme.eq_ignore_ascii_case("memory")
    {
        return None;
    }
    Some((scheme, &trimmed[idx + 3..]))
}

pub fn is_remote_store_target(raw: &str) -> bool {
    parse_store_uri_scheme(raw).is_some()
}

pub fn is_memory_target(raw: &str) -> bool {
    let t = raw.trim().to_ascii_lowercase();
    t == "memory" || t == "memory://" || t == ":memory:"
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

pub const REDACTED_URI_PASSWORD: &str = "<redacted>";

/// Shared error substring emitted by an in-process store backend builtin compiled
/// without its live network client driver feature so [`crate::RpcStoreOpener`]
/// can fall back cleanly to an out-of-process binary.
pub const DRIVERLESS_BACKEND_ERR_MARKER: &str = "compiled without the '";

fn is_uri_scheme_str(scheme: &str) -> bool {
    let bytes = scheme.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
}

fn percent_decode_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let nib = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (nib(bytes[i + 1]), nib(bytes[i + 2])) {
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

fn redact_uri_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for (idx, pair) in query.split('&').enumerate() {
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
        if matches!(key_low.as_str(), "password" | "passwd") {
            if !v.is_empty() {
                out.push_str(REDACTED_URI_PASSWORD);
            }
        } else if key_low == "direct_url" {
            let decoded = percent_decode_lossy(v);
            let dec_red = redact_store_uri(&decoded);
            if dec_red != decoded {
                if v.contains("://") && !v.contains('%') {
                    out.push_str(&dec_red);
                } else {
                    out.push_str(REDACTED_URI_PASSWORD);
                }
            } else {
                out.push_str(v);
            }
        } else {
            out.push_str(v);
        }
    }
    out
}

/// Replaces embedded URI passwords (`scheme://user:pw@host`, `?password=pw`, and credentialed
/// `?direct_url=...`) with `<redacted>` while leaving local filesystem paths and passwordless
/// URIs untouched. Idempotent.
pub fn redact_store_uri(raw: &str) -> String {
    let trimmed_start = raw.len() - raw.trim_start().len();
    let trimmed_end = raw.trim_end().len();
    if trimmed_start >= trimmed_end {
        return raw.to_string();
    }
    let trimmed = &raw[trimmed_start..trimmed_end];
    let Some(idx) = trimmed.find("://") else {
        return raw.to_string();
    };
    let scheme = &trimmed[..idx];
    if !is_uri_scheme_str(scheme) {
        return raw.to_string();
    }
    let rest = &trimmed[idx + 3..];
    let (before_frag, frag) = match rest.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (rest, None),
    };
    let (auth_and_path, query) = match before_frag.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (before_frag, None),
    };
    let (authority, path) = match auth_and_path.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (auth_and_path, None),
    };
    let mut out = String::with_capacity(raw.len());
    out.push_str(&raw[..trimmed_start]);
    out.push_str(scheme);
    out.push_str("://");
    if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
        if let Some((user, _pw)) = userinfo.split_once(':') {
            out.push_str(user);
            out.push(':');
            out.push_str(REDACTED_URI_PASSWORD);
            out.push('@');
            out.push_str(hostport);
        } else {
            out.push_str(authority);
        }
    } else {
        out.push_str(authority);
    }
    if let Some(p) = path {
        out.push('/');
        out.push_str(p);
    }
    if let Some(q) = query {
        out.push('?');
        out.push_str(&redact_uri_query(q));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out.push_str(&raw[trimmed_end..]);
    out
}

/// Redacts embedded URI passwords in a displayable store [`Path`] (leaving local paths intact).
pub fn redact_store_path(path: &Path) -> String {
    redact_store_uri(&path.to_string_lossy())
}

/// Scans arbitrary text (errors, logs, diagnostics, JSON strings) and redacts passwords inside
/// every embedded `scheme://...` URI to `<redacted>`.
pub fn redact_uri_passwords_in_text(raw: &str) -> String {
    if !raw.contains("://") {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep = cursor + rel;
        let mut s_start = sep;
        while s_start > cursor {
            let b = bytes[s_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_') {
                s_start -= 1;
            } else {
                break;
            }
        }
        if !is_uri_scheme_str(&raw[s_start..sep]) {
            out.push_str(&raw[cursor..sep + 3]);
            cursor = sep + 3;
            continue;
        }
        out.push_str(&raw[cursor..s_start]);
        let mut end = sep + 3;
        let mut bracket_depth = 0usize;
        while end < bytes.len() {
            if bytes[end..].starts_with(REDACTED_URI_PASSWORD.as_bytes()) {
                end += REDACTED_URI_PASSWORD.len();
                continue;
            }
            let b = bytes[end];
            if b == b'[' {
                bracket_depth += 1;
                end += 1;
                continue;
            }
            if b == b']' && bracket_depth > 0 {
                bracket_depth -= 1;
                end += 1;
                continue;
            }
            if b.is_ascii_whitespace()
                || matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']' | b',' | b';' | b'\\')
            {
                break;
            }
            end += 1;
        }
        out.push_str(&redact_store_uri(&raw[s_start..end]));
        cursor = end;
    }
    out.push_str(&raw[cursor..]);
    out
}

/// Recursively redacts embedded URI passwords inside JSON string values in place,
/// skipping allocations for strings that cannot contain a credentialed URI.
pub fn redact_json_uri_passwords_in_place(val: &mut Value) {
    match val {
        Value::String(s) => {
            if s.contains("://") && (s.contains('@') || s.contains('?')) {
                let scrubbed = redact_uri_passwords_in_text(s);
                if scrubbed != *s {
                    *s = scrubbed;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_uri_passwords_in_place(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                redact_json_uri_passwords_in_place(v);
            }
        }
        _ => {}
    }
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
    pub scope: Option<String>,
    pub poll_ms: Option<u64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl std::fmt::Debug for StorePluginSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let extra_keys: Vec<&String> = self.extra.keys().collect();
        f.debug_struct("StorePluginSection")
            .field("database", &self.database.as_deref().map(redact_store_uri))
            .field("target", &self.target.as_deref().map(redact_store_uri))
            .field("uri", &self.uri.as_deref().map(redact_store_uri))
            .field("scope", &self.scope)
            .field("poll_ms", &self.poll_ms)
            .field("extra_keys", &extra_keys)
            .finish()
    }
}

impl StorePluginSection {
    pub fn configured_target(&self) -> Option<String> {
        opt_trimmed(self.uri.as_deref())
            .or_else(|| opt_trimmed(self.target.as_deref()))
            .or_else(|| opt_trimmed(self.database.as_deref()))
    }
}

/// Pure `[store]` section parsed by `plugins/store` and shared across `imp`/`ui`/store plugins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CoreStoreSection {
    pub backend: Option<String>,
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_mode: Option<GraphSchemaMode>,
    #[serde(flatten)]
    pub plugins: BTreeMap<String, Value>,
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
            .field("target", &self.target.as_deref().map(redact_store_uri))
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
        let sec: Self = try_load_config_section(p, "store")?;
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
            .plugins
            .iter()
            .find(|(_, v)| Self::parse_plugin_val(v).and_then(|s| s.configured_target()).is_some())
        {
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

    /// Like [`Self::resolve_primary_target_with_env`], reading plugin-scoped environment variables
    /// (`IMP_<BACKEND>_URL`, `IMP_<BACKEND>_DATABASE`, `IMP_<BACKEND>_TARGET`,
    /// `IMP_<BACKEND>_SCOPE`) through `lookup` without reading or mutating process environment.
    pub fn resolve_primary_target_with_env_lookup(
        &self,
        cli_override: Option<&str>,
        env_target: Option<&str>,
        env_scope: Option<&str>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<ResolvedStoreTarget, String> {
        if let Some(ov) = opt_trimmed(cli_override) {
            if is_memory_target(&ov) {
                return Ok(ResolvedStoreTarget {
                    kind: StoreBackendKind::Memory,
                    target: Some("memory".into()),
                    ..Default::default()
                });
            }
            if let Some((scheme, _)) = parse_store_uri_scheme(&ov) {
                let kind = StoreBackendKind::parse(scheme)?;
                let canon = kind.as_str();
                let sec = self.plugin_section(canon);
                let scope = (!uri_has_query_key(&ov, "scope"))
                    .then(|| Self::resolve_plugin_scope(canon, sec.as_ref(), env_scope, &lookup))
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
            return Ok(ResolvedStoreTarget {
                kind: StoreBackendKind::Sqlite,
                target: Some(p.to_string_lossy().into_owned()),
                ..Default::default()
            });
        }

        let kind = self.resolve_backend()?;
        match kind {
            StoreBackendKind::Memory => Ok(ResolvedStoreTarget {
                kind,
                target: Some("memory".into()),
                ..Default::default()
            }),
            StoreBackendKind::Sqlite => {
                let raw_p = opt_trimmed(self.path.as_deref());
                if let Some(p) = raw_p.as_deref().filter(|p| is_remote_store_target(p)) {
                    return Err(format!(
                        "[store] backend = 'sqlite' conflicts with remote store URI '{}'",
                        redact_store_uri(p)
                    ));
                }
                let resolved = raw_p.and_then(|p| resolve_path(&p)).map(|p| p.to_string_lossy().into_owned());
                Ok(ResolvedStoreTarget { kind, target: resolved, ..Default::default() })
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
                // `IMP_STORE_TARGET` is shared across backends (including SQLite file paths), so
                // for PostgreSQL only adopt it when it carries a `postgres://`/`postgresql://` URI.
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
                    .or_else(|| sec.as_ref().and_then(StorePluginSection::configured_target))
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

#[cfg(test)]
mod backend_config_tests {
    use super::*;

    #[test]
    fn store_section_switches_between_sqlite_plugin_and_memory() {
        assert_eq!(StoreBackendKind::parse("sqlite").unwrap(), StoreBackendKind::Sqlite);
        assert_eq!(StoreBackendKind::parse("store").unwrap(), StoreBackendKind::Sqlite);
        assert_eq!(
            StoreBackendKind::parse("remote").unwrap(),
            StoreBackendKind::Plugin("remote".into())
        );
        assert_eq!(
            StoreBackendKind::parse("remote_store").unwrap(),
            StoreBackendKind::Plugin("remote_store".into())
        );
        assert_eq!(StoreBackendKind::parse("memory").unwrap(), StoreBackendKind::Memory);
        assert!(StoreBackendKind::parse("bad/plugin").is_err());

        let mut plugins = BTreeMap::new();
        plugins.insert(
            "remote".into(),
            serde_json::to_value(StorePluginSection {
                database: Some("/projects/p/instances/i/databases/d".into()),
                scope: Some("team-a".into()),
                poll_ms: Some(150),
                ..Default::default()
            })
            .unwrap(),
        );
        let plugin_cfg = CoreStoreSection {
            backend: Some("remote_store".into()),
            path: None,
            schema_mode: None,
            plugins,
        };
        let resolved = plugin_cfg.resolve_primary_target_with_env(None, None, None).unwrap();
        assert_eq!(resolved.kind, StoreBackendKind::Plugin("remote_store".into()));
        assert_eq!(resolved.target.as_deref(), Some("remote:///projects/p/instances/i/databases/d"));
        assert_eq!(resolved.scope.as_deref(), Some("team-a"));
        assert_eq!(resolved.poll_ms, Some(150));

        // CLI override to a local sqlite path overrides [store.<plugin>] cleanly.
        let tmp = tempfile::tempdir().unwrap();
        let local_db = tmp.path().join("local.db");
        let ov_sqlite = plugin_cfg
            .resolve_primary_target_with_env(Some(&local_db.display().to_string()), None, None)
            .unwrap();
        assert_eq!(ov_sqlite.kind, StoreBackendKind::Sqlite);
        assert_eq!(ov_sqlite.target.as_deref(), Some(local_db.to_string_lossy().as_ref()));

        // Explicit plugin backend without database/target/uri fails loudly.
        let bad_plugin = CoreStoreSection { backend: Some("remote".into()), ..Default::default() };
        assert!(bad_plugin.resolve_primary_target_with_env(None, None, None).is_err());

        // Path-inferred URI selects Plugin(scheme) backend.
        let uri_cfg = CoreStoreSection {
            backend: None,
            path: Some("remote:///projects/p/instances/i/databases/d".into()),
            ..Default::default()
        };
        assert_eq!(uri_cfg.resolve_backend().unwrap(), StoreBackendKind::Plugin("remote".into()));

        // Explicit sqlite backend + remote URI path conflicts loudly without leaking passwords.
        let conflict = CoreStoreSection {
            backend: Some("store".into()),
            path: Some("postgres://alice:s3cr3t@db.example.com:5432/app".into()),
            ..Default::default()
        };
        let err = conflict.resolve_primary_target_with_env(None, None, None).unwrap_err();
        assert!(!err.contains("s3cr3t"), "leaked password: {err}");
        assert!(err.contains("alice:<redacted>@"), "expected <redacted>: {err}");
    }
}
