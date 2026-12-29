//! Pure `core::state` `[store]` / `[[stores]]` configuration parsing, ephemeral Store directory
//! RAII guard, and backend-typed [`SwarmWatcherHooks`] / [`SwarmWatcherConfig`].

use crate::local_io::{load_config_json, resolve_path, state_dir};
use crate::process::opt_trimmed;
use impromptu_core::state::{
    extend_unique, is_ephemeral_temp_target, is_memory_target, is_remote_store_target,
    is_valid_store_uid, parse_store_uri_scheme, redact_store_uri, redact_uri_passwords_in_text,
    resolve_shared_store_socket_path_with, validate_non_empty, validate_store_identifier, Caller,
    StoreAccessMode, StoreBackend, StoreBackendKind, StoreProfile, StoreWatchFilter, TagPredicate,
    DEFAULT_STORE_ALIAS, DEFAULT_STORE_DB_NAME, STORE_BACKEND_ENV_SCOPE, STORE_BACKEND_ENV_TARGET,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static EPHEMERAL_SEQ: AtomicU64 = AtomicU64::new(1);

fn def_true() -> bool {
    true
}

/// Zero-setup ephemeral Store mode used by [`crate::StoreWiringOpts::ephemeral_when_unconfigured`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EphemeralStoreMode {
    Memory,
    TempSqlite,
}

/// RAII `0700` auto-temp directory guard holding an ephemeral `store.db` and its sidecars.
pub struct EphemeralStoreDir {
    dir: PathBuf,
    db: PathBuf,
}

impl fmt::Debug for EphemeralStoreDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralStoreDir").field("dir", &self.dir).finish()
    }
}

impl EphemeralStoreDir {
    pub fn allocate() -> Result<Self, String> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = EPHEMERAL_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = base.join(format!("imp-ephemeral-{pid}-{nanos:x}-{seq}"));
            match create_private_dir(&dir) {
                Ok(()) => {
                    let db = dir.join(DEFAULT_STORE_DB_NAME);
                    return Ok(Self { dir, db });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "failed to allocate ephemeral store dir '{}': {e}",
                        dir.display()
                    ));
                }
            }
        }
        Err("failed to allocate unique ephemeral store directory after 64 attempts".into())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db
    }
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().create(path)
}

impl Drop for EphemeralStoreDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Resolves the default `store.db` path (`override_path` or `<state_dir>/store.db`).
pub fn resolve_default_store_db_path(override_path: Option<&Path>) -> PathBuf {
    match override_path {
        Some(p) => p.to_path_buf(),
        None => state_dir().join(DEFAULT_STORE_DB_NAME),
    }
}

/// Resolves the shared `impromptu-store` Unix domain socket path for `db_path`.
pub fn resolve_shared_store_socket_path(db_path: &Path) -> PathBuf {
    resolve_shared_store_socket_path_with(
        db_path,
        |dir| std::fs::canonicalize(dir).ok(),
        std::env::temp_dir,
    )
}

/// Reads `[identity].principal` from `cfg_path` if present and non-empty.
pub fn read_identity_principal(cfg_path: Option<&Path>) -> Result<Option<String>, String> {
    let Some(p) = cfg_path.filter(|p| p.exists()) else {
        return Ok(None);
    };
    let root = load_config_json(p).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let Some(ident) = root.get("identity").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let obj = ident
        .as_object()
        .ok_or_else(|| format!("invalid [identity] in {}: expected a table", p.display()))?;
    match obj.get("principal") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(opt_trimmed(Some(s.as_str()))),
        Some(_) => {
            Err(format!("invalid [identity].principal in {}: expected a string", p.display()))
        }
    }
}

/// Backend-typed watcher lifecycle hooks (`cursor_get`, `cursor_set`, `on_heartbeat`, `on_shutdown`).
pub trait SwarmWatcherHooks: Send + Sync {
    fn cursor_get(&self, store: &dyn StoreBackend, principal: &str) -> Result<Option<u64>, String>;
    fn cursor_set(&self, store: &dyn StoreBackend, principal: &str, seq: u64)
        -> Result<(), String>;
    fn cursor_advance(
        &self,
        store: &dyn StoreBackend,
        principal: &str,
        seq: u64,
        _emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        self.cursor_set(store, principal, seq)
    }
    fn on_heartbeat(&self, _store: &dyn StoreBackend, _principal: &str, _interval_ms: i64) {}
    fn on_shutdown(&self, _store: &dyn StoreBackend, _principal: &str) {}
}

/// Backend-typed watcher configuration paired with [`SwarmWatcherHooks`].
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SwarmWatcherConfig {
    pub caller: Caller,
    pub filter: StoreWatchFilter,
    pub since_seq: Option<u64>,
    #[serde(default = "def_true")]
    pub turn: bool,
    #[serde(skip)]
    pub hooks: Option<Arc<dyn SwarmWatcherHooks>>,
}

impl Default for SwarmWatcherConfig {
    fn default() -> Self {
        Self {
            caller: Caller::default(),
            filter: StoreWatchFilter::default(),
            since_seq: None,
            turn: true,
            hooks: None,
        }
    }
}

impl fmt::Debug for SwarmWatcherConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwarmWatcherConfig")
            .field("caller", &self.caller)
            .field("filter", &self.filter)
            .field("since_seq", &self.since_seq)
            .field("turn", &self.turn)
            .field("has_hooks", &self.hooks.is_some())
            .finish()
    }
}

fn watcher_enabled_fields(
    watch: bool,
    targets: &[String],
    kinds: &[String],
    mentions: &[String],
    tags: &TagPredicate,
) -> bool {
    watch
        || !targets.is_empty()
        || !kinds.is_empty()
        || !mentions.is_empty()
        || !tags.is_empty()
}

fn effective_targets_for(
    principal: Option<&str>,
    role: Option<&str>,
    enabled: bool,
    explicit: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    if enabled {
        if let Some(p) = opt_trimmed(principal) {
            let bare = p
                .strip_prefix("agent:")
                .or_else(|| p.strip_prefix("human:"))
                .unwrap_or(p.as_str());
            if p.starts_with("human:") {
                extend_unique(&mut out, [p.clone()]);
            } else {
                extend_unique(&mut out, [format!("agent:{bare}"), bare.to_string()]);
            }
        }
        if let Some(r) = opt_trimmed(role) {
            let bare = r.strip_prefix("role:").unwrap_or(r.as_str());
            if !bare.is_empty() {
                extend_unique(&mut out, [format!("role:{bare}")]);
            }
        }
    }
    extend_unique(
        &mut out,
        explicit.iter().filter_map(|t| opt_trimmed(Some(t.as_str()))),
    );
    out
}

/// Pure `[stores]` attachment entry (`0` `impromptu_store` dependency).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SwarmStoreAttachment {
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

impl Default for SwarmStoreAttachment {
    fn default() -> Self {
        Self {
            alias: String::new(),
            path: None,
            principal: None,
            role: None,
            mode: StoreAccessMode::Rw,
            profile: None,
            client_only: None,
            store_uid: None,
            watch: false,
            watch_targets: Vec::new(),
            watch_kinds: Vec::new(),
            watch_mentions: Vec::new(),
            watch_tags: TagPredicate::default(),
            since_seq: None,
            turn: None,
            exclude_self: true,
            primary: false,
        }
    }
}

impl SwarmStoreAttachment {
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

    pub fn to_watcher_config(&self) -> SwarmWatcherConfig {
        let caller = self.caller();
        let exclude_actor = self.exclude_self.then(|| caller.principal.clone());
        let scoped = self.watch_targets.is_empty()
            && (!self.watch_kinds.is_empty()
                || !self.watch_mentions.is_empty()
                || !self.watch_tags.is_empty());
        let turn = self.turn.unwrap_or(true);
        SwarmWatcherConfig {
            caller,
            filter: StoreWatchFilter {
                targets: if scoped { Vec::new() } else { self.effective_watch_targets() },
                kinds: self.watch_kinds.clone(),
                mentions: self.watch_mentions.clone(),
                tags: self.watch_tags.clone(),
                exclude_actor,
                ..Default::default()
            },
            since_seq: self.since_seq,
            turn,
            hooks: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct StorePluginSubSection {
    url: Option<String>,
    uri: Option<String>,
    database: Option<String>,
    target: Option<String>,
    scope: Option<String>,
    poll_ms: Option<u64>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl StorePluginSubSection {
    fn configured_target(&self) -> Option<String> {
        opt_trimmed(self.url.as_deref())
            .or_else(|| opt_trimmed(self.uri.as_deref()))
            .or_else(|| opt_trimmed(self.database.as_deref()))
            .or_else(|| opt_trimmed(self.target.as_deref()))
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SwarmResolvedTarget {
    pub kind: StoreBackendKind,
    pub target: Option<String>,
    pub scope: Option<String>,
    pub poll_ms: Option<u64>,
    pub options: BTreeMap<String, Value>,
}

impl fmt::Debug for SwarmResolvedTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let option_keys: Vec<&String> = self.options.keys().collect();
        f.debug_struct("SwarmResolvedTarget")
            .field("kind", &self.kind)
            .field("target", &self.target.as_deref().map(redact_store_uri))
            .field("scope", &self.scope)
            .field("poll_ms", &self.poll_ms)
            .field("option_keys", &option_keys)
            .finish()
    }
}

/// Declarative `[store].schema_mode` setting (`strict`, `warn`, `off`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwarmGraphSchemaMode {
    Strict,
    Warn,
    Off,
}

/// Pure `[store]` + `[[stores]]` configuration (`0` `impromptu_store` dependency).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SwarmStoreConfig {
    pub backend: Option<String>,
    pub path: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<StoreProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_mode: Option<SwarmGraphSchemaMode>,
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
    pub attachments: Vec<SwarmStoreAttachment>,
    #[serde(flatten)]
    pub plugins: BTreeMap<String, Value>,
}

impl Default for SwarmStoreConfig {
    fn default() -> Self {
        Self {
            backend: None,
            path: None,
            principal: None,
            role: None,
            profile: None,
            client_only: None,
            schema_mode: None,
            watch: false,
            watch_targets: Vec::new(),
            watch_kinds: Vec::new(),
            watch_mentions: Vec::new(),
            watch_tags: TagPredicate::default(),
            since_seq: None,
            turn: None,
            exclude_self: true,
            attachments: Vec::new(),
            plugins: BTreeMap::new(),
        }
    }
}

fn validate_attachment_store_uid(att: &mut SwarmStoreAttachment) -> Result<(), String> {
    match opt_trimmed(att.store_uid.as_deref()) {
        Some(uid) => {
            if !is_valid_store_uid(&uid) {
                return Err(format!(
                    "store attachment '{}' has invalid store_uid '{}' (expected non-empty identifier)",
                    att.alias,
                    redact_uri_passwords_in_text(&uid)
                ));
            }
            att.store_uid = Some(uid);
        }
        None => att.store_uid = None,
    }
    Ok(())
}

/// Parses a `[stores]` value (either `[[stores]]` array or `[stores.<alias>]` map).
pub(crate) fn parse_stores_value(raw: Value) -> Result<Vec<SwarmStoreAttachment>, String> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => items
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                let mut att: SwarmStoreAttachment = serde_json::from_value(item).map_err(|e| {
                    format!("invalid [[stores]] entry #{i}: {}", redact_uri_passwords_in_text(&e.to_string()))
                })?;
                att.alias = validate_store_identifier("store alias", &att.alias)?;
                validate_attachment_store_uid(&mut att)?;
                Ok(att)
            })
            .collect(),
        Value::Object(map) => {
            if map.is_empty() {
                return Ok(Vec::new());
            }
            map.into_iter()
                .map(|(alias_key, val)| {
                    let alias = validate_store_identifier("store alias", &alias_key)?;
                    let mut att: SwarmStoreAttachment =
                        serde_json::from_value(val).map_err(|e| {
                            format!(
                                "invalid [stores.{alias}]: {}",
                                redact_uri_passwords_in_text(&e.to_string())
                            )
                        })?;
                    if !att.alias.trim().is_empty() && att.alias.trim() != alias {
                        return Err(format!(
                            "mismatched alias '{}' inside [stores.{alias}]",
                            att.alias
                        ));
                    }
                    att.alias = alias;
                    validate_attachment_store_uid(&mut att)?;
                    Ok(att)
                })
                .collect()
        }
        _ => Err(
            "[stores] must be an array of tables (`[[stores]]`) or table map (`[stores.<alias>]`)"
                .into(),
        ),
    }
}

/// Parses a CLI `--stores ALIAS[:PRINCIPAL]=PATH` override.
pub(crate) fn parse_store_override(raw: &str) -> Result<SwarmStoreAttachment, String> {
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
    Ok(SwarmStoreAttachment {
        alias,
        path: Some(resolved.to_string_lossy().into_owned()),
        principal,
        ..Default::default()
    })
}

fn uri_has_query_key(uri: &str, key: &str) -> bool {
    let Some((_, q)) = uri.split_once('?') else {
        return false;
    };
    let q = q.split('#').next().unwrap_or(q);
    q.split('&').any(|kv| kv.split('=').next() == Some(key))
}

impl SwarmStoreConfig {
    pub fn load_from_path(cfg: Option<&Path>) -> Result<Self, String> {
        let Some(p) = cfg else {
            return Ok(Self::default());
        };
        if !p.exists() {
            return Ok(Self::default());
        }
        #[derive(Deserialize, Default)]
        struct StoreConfigEnvelope {
            #[serde(default)]
            store: Option<Value>,
            #[serde(default)]
            stores: Option<Value>,
        }
        let root_val = load_config_json(p).map_err(|e| redact_uri_passwords_in_text(&e))?;
        let env: StoreConfigEnvelope = serde_json::from_value(root_val)
            .map_err(|e| redact_uri_passwords_in_text(&e.to_string()))?;
        let mut sc: Self = match env.store {
            None | Some(Value::Null) => Self::default(),
            Some(v) => serde_json::from_value(v).map_err(|e| {
                format!(
                    "invalid [store] in {}: {}",
                    p.display(),
                    redact_uri_passwords_in_text(&e.to_string())
                )
            })?,
        };
        if sc.plugins.contains_key("plugins") {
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
        if let Some(raw_stores) = env.stores {
            let extra =
                parse_stores_value(raw_stores).map_err(|e| redact_uri_passwords_in_text(&e))?;
            sc.attachments.extend(extra);
        }
        let mut seen = HashSet::new();
        for att in &sc.attachments {
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
        }
        Ok(sc)
    }

    fn parse_plugin_val(v: &Value) -> Option<StorePluginSubSection> {
        v.is_object()
            .then(|| serde_json::from_value::<StorePluginSubSection>(v.clone()).ok())
            .flatten()
    }

    fn plugin_section(&self, name: &str) -> Option<StorePluginSubSection> {
        let low = name.trim().to_ascii_lowercase();
        let short =
            low.strip_suffix("_store").or_else(|| low.strip_suffix("-store")).unwrap_or(&low);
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

    pub fn resolve_primary_target(
        &self,
        cli_override: Option<&str>,
    ) -> Result<SwarmResolvedTarget, String> {
        let env_target = std::env::var(STORE_BACKEND_ENV_TARGET).ok();
        let env_scope = std::env::var(STORE_BACKEND_ENV_SCOPE).ok();
        self.resolve_primary_target_with_env(
            cli_override,
            env_target.as_deref(),
            env_scope.as_deref(),
            |k| std::env::var(k).ok(),
        )
    }

    pub fn resolve_primary_target_with_env(
        &self,
        cli_override: Option<&str>,
        env_target: Option<&str>,
        env_scope: Option<&str>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<SwarmResolvedTarget, String> {
        let plugin_scope = |scheme: &str, sec: Option<&StorePluginSubSection>| -> Option<String> {
            let env_prefix = format!("IMP_{}", scheme.to_ascii_uppercase().replace('-', "_"));
            let p_env = lookup(&format!("{env_prefix}_SCOPE"));
            opt_trimmed(env_scope)
                .or_else(|| opt_trimmed(p_env.as_deref()))
                .or_else(|| sec.and_then(|s| opt_trimmed(s.scope.as_deref())))
        };
        if let Some(ov) = opt_trimmed(cli_override) {
            if is_memory_target(&ov) {
                return Ok(SwarmResolvedTarget {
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
                    .then(|| plugin_scope(canon, sec.as_ref()))
                    .flatten();
                let poll_ms = (!uri_has_query_key(&ov, "poll_ms"))
                    .then(|| sec.as_ref().and_then(|s| s.poll_ms))
                    .flatten();
                return Ok(SwarmResolvedTarget {
                    kind,
                    target: Some(ov),
                    scope,
                    poll_ms,
                    options: sec.map(|s| s.extra).unwrap_or_default(),
                });
            }
            let p = resolve_path(&ov).unwrap_or_else(|| ov.into());
            return Ok(SwarmResolvedTarget {
                kind: StoreBackendKind::Sqlite,
                target: Some(p.to_string_lossy().into_owned()),
                ..Default::default()
            });
        }
        if let Some(et) = opt_trimmed(env_target) {
            return self.resolve_primary_target_with_env(Some(&et), None, env_scope, lookup);
        }
        let kind = self.resolve_backend()?;
        match kind {
            StoreBackendKind::Memory => Ok(SwarmResolvedTarget {
                kind,
                target: Some("memory".into()),
                ..Default::default()
            }),
            StoreBackendKind::Sqlite => {
                let target = opt_trimmed(self.path.as_deref()).map(|raw_p| {
                    if is_ephemeral_temp_target(&raw_p) {
                        raw_p
                    } else {
                        resolve_path(&raw_p)
                            .unwrap_or_else(|| PathBuf::from(&raw_p))
                            .to_string_lossy()
                            .into_owned()
                    }
                });
                Ok(SwarmResolvedTarget { kind, target, ..Default::default() })
            }
            StoreBackendKind::Plugin(ref scheme) => {
                let sec = self.plugin_section(scheme);
                let env_prefix = format!("IMP_{}", scheme.to_ascii_uppercase().replace('-', "_"));
                let env_url = lookup(&format!("{env_prefix}_URL"))
                    .or_else(|| lookup(&format!("{env_prefix}_URI")))
                    .or_else(|| lookup(&format!("{env_prefix}_DATABASE")))
                    .or_else(|| lookup(&format!("{env_prefix}_TARGET")));
                let mut target = opt_trimmed(env_url.as_deref())
                    .or_else(|| opt_trimmed(self.path.as_deref()))
                    .or_else(|| sec.as_ref().and_then(StorePluginSubSection::configured_target));
                if let Some(ref t) = target {
                    if parse_store_uri_scheme(t).is_none() {
                        target = Some(format!("{scheme}://{t}"));
                    }
                }
                let scope = target
                    .as_deref()
                    .is_none_or(|t| !uri_has_query_key(t, "scope"))
                    .then(|| plugin_scope(scheme, sec.as_ref()))
                    .flatten();
                let poll_ms = target
                    .as_deref()
                    .is_none_or(|t| !uri_has_query_key(t, "poll_ms"))
                    .then(|| sec.as_ref().and_then(|s| s.poll_ms))
                    .flatten();
                Ok(SwarmResolvedTarget {
                    kind,
                    target,
                    scope,
                    poll_ms,
                    options: sec.map(|s| s.extra).unwrap_or_default(),
                })
            }
        }
    }

    fn as_default_attachment(
        &self,
        primary: bool,
        target: Option<String>,
    ) -> SwarmStoreAttachment {
        SwarmStoreAttachment {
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

    pub fn effective_attachments(&self) -> Result<Vec<SwarmStoreAttachment>, String> {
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
            att.alias = validate_store_identifier("store alias", &att.alias)?;
            validate_attachment_store_uid(&mut att)?;
            if !seen.insert(att.alias.to_ascii_lowercase()) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
            let valid_target = opt_trimmed(att.path.as_deref()).is_some_and(|p| {
                is_memory_target(&p)
                    || is_ephemeral_temp_target(&p)
                    || is_remote_store_target(&p)
                    || resolve_path(&p).is_some()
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
