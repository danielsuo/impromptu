//! Host-side Store-backed [`ToolAuthorizer`] for live read-only `net:<domain>` grant checks
//! against `tool_grants` with strict `turn_store.origin_alias` scoping and per-alias single-use
//! `allow_once` consumption.
//!
//! `packages/services` remains the sole owner and writer of `tool_grants`. This module never writes
//! to the Store, never declares a duplicate ORM table schema, and never pulls in SQLite.

use impromptu_core::pkg::runtime::{opt_trimmed, TRUSTED_CONFIG_PATH};
use impromptu_core::tool::{
    evaluate_net_grants, net_grant_principal_keys, parse_net_scope_pattern, ContextToolExt,
    DefaultTaintAuthorizer, DoorClass, NetAccessRequest, NetGrant, NetGrantDecision,
    NetGrantEffect, ToolAuthState, ToolAuthorizer, ToolInvocation,
};
use impromptu_core::{lock_or_recover, Context, RefFut};
use impromptu_services::{net_deny_matches_target, net_grant_covers_target};
use impromptu_store::adapter::{
    is_remote_origin_target, trusted_store_is_read_only, verify_pinned_store_uid, StoreProfile,
};
use impromptu_store::tools::{
    check_turn_store_access, load_config_attachments, open_alias_store, parse_trusted_store_entry,
    parse_trusted_stores_map, resolve_alias_caller, store_targets_match,
    trusted_stores_primary_alias, turn_store_scope_from_trusted, validate_trusted_caller_fields,
    AliasOpenSpec, StoreAccessKind, StoreRouter, TurnRouteOpts, TurnStoreScope,
};
use impromptu_store::{
    is_human_principal, is_memory_target, is_noop_target, is_remote_store_target, redact_store_uri,
    redact_uri_passwords_in_text, resolve_configured_store_target,
    resolve_shared_store_socket_path, AttachedStore, Caller, Filter, OrderBy, RowData,
    RpcStoreBackend, Store, StoreOpenParams, StoreTarget, TableQuery, DEFAULT_STORE_ALIAS,
    STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_BACKEND_ENV_TARGET, STORE_SOCKET_ENV,
};
use impromptu_turn::{classify_turn_store_trust, TurnStoreTrust};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const TOOL_GRANTS_TABLE: &str = "tool_grants";
/// Budget for blocking `tool_grants` lookups, kept strictly inside the default 5,000ms RPC
/// timeout so a stalled Store fails closed instead of timing out the caller.
const NET_AUTH_TIMEOUT: Duration = Duration::from_millis(4_000);
const MAX_INFLIGHT_NET_AUTH_CHECKS: usize = 16;

static NET_AUTH_PERMITS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();

async fn run_net_auth_blocking<T, F>(timeout: Duration, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let permits = NET_AUTH_PERMITS
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT_NET_AUTH_CHECKS)));
    impromptu_turn::plugin::run_bounded_blocking("safe-shell", permits, timeout, f).await
}

fn decode_net_grant_row(row: &RowData, now_ms: i64) -> Result<Option<NetGrant>, String> {
    if row.get_bool_lenient("revoked")? {
        return Ok(None);
    }
    let expires_at = if row.columns.contains_key("expires_at") {
        row.get::<Option<i64>>("expires_at")?
    } else {
        None
    };
    if expires_at.is_some_and(|exp| exp <= now_ms) {
        return Ok(None);
    }
    let scope: String = row.get("scope")?;
    let Some(pattern) = parse_net_scope_pattern(&scope) else {
        return Ok(None);
    };
    let id: String = row.get("id")?;
    if id.trim().is_empty() {
        return Err("tool_grants row has empty id".into());
    }
    let effect_raw: String = row.get("effect")?;
    let effect = match effect_raw.trim().to_ascii_lowercase().as_str() {
        "allow" => NetGrantEffect::Allow,
        "deny" => NetGrantEffect::Deny,
        other => return Err(format!("invalid tool_grants effect '{other}'")),
    };
    if effect == NetGrantEffect::Allow {
        let granted_by: String = row.get("granted_by")?;
        if !is_human_principal(&granted_by) {
            return Ok(None);
        }
    }
    let one_shot = if row.columns.contains_key("one_shot") {
        row.get_bool_lenient("one_shot")?
    } else {
        false
    };
    let created_at: i64 = row.get("created_at")?;
    Ok(Some(NetGrant {
        id,
        pattern: pattern.to_string(),
        effect,
        one_shot,
        created_at,
    }))
}

fn query_active_net_grants(store: &Store, principal: &str) -> Result<Vec<NetGrant>, String> {
    let keys = net_grant_principal_keys(principal);
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let now_ms = store.now_ms();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for key in keys {
        let query = TableQuery::new()
            .filter(Filter::eq("revoked", false))
            .filter(Filter::eq("principal", key))
            .order_by(OrderBy::asc("created_at"));
        let rows = store.raw_table_query(TOOL_GRANTS_TABLE, query)?;
        for row in &rows {
            if let Some(grant) = decode_net_grant_row(row, now_ms)? {
                if seen.insert(grant.id.clone()) {
                    out.push(grant);
                }
            }
        }
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

fn discover_socket_for_target(target: &str) -> Option<PathBuf> {
    if is_memory_target(target) || is_noop_target(target) || is_remote_store_target(target) {
        return None;
    }
    let path_str = target.strip_prefix("sqlite://").unwrap_or(target);
    if path_str.is_empty() || path_str.contains("://") {
        return None;
    }
    let sock = resolve_shared_store_socket_path(Path::new(path_str));
    sock.exists().then_some(sock)
}

#[derive(Clone)]
struct DeferredNetGrantResolve {
    trusted: Arc<BTreeMap<String, Value>>,
    scope: Option<TurnStoreScope>,
    fallback_store: Option<Store>,
    fallback_principal: Option<String>,
    cfg_path: Option<PathBuf>,
}

/// Turn-scoped Store target resolved for a single `net:<domain>` grant evaluation.
#[derive(Clone)]
enum NetGrantStoreScope {
    /// Fail closed without reading any Store (malformed, denied, or unresolvable `turn_store`).
    Denied,
    /// Primary Store slot (may fall back to `injected_store` / `cached_rpc_store` / `store_target`).
    Primary {
        alias: String,
        ctx_store: Option<Box<Store>>,
        principal: Option<String>,
    },
    /// Explicitly bound Store (matching `AttachedStore` or `StoreRouter` slot); never falls back
    /// to `injected_store` or `cached_rpc_store`.
    Bound {
        alias: String,
        store: Box<Store>,
        principal: Option<String>,
    },
    /// Deferred read-only resolution via `trusted["stores"]` or `config.toml` `[[stores]]` inside
    /// the bounded blocking policy-check worker.
    Resolve(Box<DeferredNetGrantResolve>),
}

fn resolve_grant_principal(
    trusted: Option<&BTreeMap<String, Value>>,
    alias: &str,
    is_primary: bool,
    base_principal: Option<&str>,
    cfg_principal: Option<&str>,
    entry_principal: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(seed) = opt_trimmed(entry_principal)
        .or_else(|| opt_trimmed(cfg_principal))
        .or_else(|| opt_trimmed(base_principal))
    else {
        return Ok(None);
    };
    let fallback_raw = opt_trimmed(base_principal).unwrap_or(seed);
    let fallback =
        Caller::from_external(&fallback_raw).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let caller = resolve_alias_caller(trusted, alias, is_primary, &fallback, cfg_principal)?;
    Ok(opt_trimmed(Some(&caller.principal)))
}

/// Resolves the non-blocking [`NetGrantStoreScope`] for `ctx` strictly to
/// `turn_store.origin_alias`, failing closed to [`NetGrantStoreScope::Denied`] on malformed or
/// unresolvable scopes and never falling back to `personal`'s `AttachedStore`, `Store`, or
/// `cached_rpc_store`.
fn resolve_net_grant_store_scope(
    trusted: Option<Arc<BTreeMap<String, Value>>>,
    attached: Option<&AttachedStore>,
    router: Option<&StoreRouter>,
    ctx_store: Option<Store>,
    base_principal: Option<String>,
    cfg_path: Option<PathBuf>,
) -> NetGrantStoreScope {
    let t_ref = trusted.as_deref();
    let scope = match t_ref {
        Some(t) => match turn_store_scope_from_trusted(t) {
            Ok(sc) => sc,
            Err(_) => return NetGrantStoreScope::Denied,
        },
        None => None,
    };
    let stores_map = match parse_trusted_stores_map(t_ref, scope.is_some()) {
        Ok(m) => m,
        Err(_) => return NetGrantStoreScope::Denied,
    };

    // Forked in-process children bind a scoped `AttachedStore` without replacing the inherited
    // parent `StoreRouter` or `trusted["stores"]`, so honor `AttachedStore` first and fail closed
    // whenever `turn_store.origin_alias` names a different Store.
    if let Some(att) = attached {
        if let Some(ref sc) = scope {
            if sc.origin_alias != att.alias
                || StoreProfile::parse(&sc.origin_profile).is_none()
                || stores_map.is_some_and(serde_json::Map::is_empty)
            {
                return NetGrantStoreScope::Denied;
            }
        }
        let read_only = match t_ref {
            Some(t) => match trusted_store_is_read_only(t, &att.alias) {
                Ok(ro) => ro,
                Err(_) => return NetGrantStoreScope::Denied,
            },
            None => false,
        };
        if check_turn_store_access(
            &att.alias,
            scope.as_ref(),
            t_ref,
            read_only,
            StoreAccessKind::Read,
        )
        .is_err()
        {
            return NetGrantStoreScope::Denied;
        }
        if let (Some(t), true) = (t_ref, scope.is_some()) {
            if validate_trusted_caller_fields(t, None).is_err() {
                return NetGrantStoreScope::Denied;
            }
        }
        let principal = if !att.primary && scope.is_some() {
            match opt_trimmed(att.principal.as_deref()) {
                Some(p) => match Caller::from_external(&p) {
                    Ok(c) => Some(c.principal),
                    Err(_) => return NetGrantStoreScope::Denied,
                },
                None => base_principal,
            }
        } else {
            base_principal
        };
        return NetGrantStoreScope::Bound {
            alias: att.alias.clone(),
            store: Box::new(att.store.clone()),
            principal,
        };
    }

    if let (Some(t), true) = (t_ref, scope.is_some()) {
        if matches!(classify_turn_store_trust(t), TurnStoreTrust::Malformed { .. }) {
            return NetGrantStoreScope::Denied;
        }
    }

    if let Some(router) = router {
        let Ok(slot) = router.resolve_for_turn(None, t_ref, StoreAccessKind::Read) else {
            return NetGrantStoreScope::Denied;
        };
        if let Some(t) = t_ref {
            if trusted_store_is_read_only(t, &slot.alias).is_err() {
                return NetGrantStoreScope::Denied;
            }
        }
        let entry_principal = stores_map
            .and_then(|m| m.get(&slot.alias))
            .and_then(|v| v.get("principal"))
            .and_then(Value::as_str);
        let principal = if slot.primary && stores_map.is_none() {
            if let (Some(t), true) = (t_ref, scope.is_some()) {
                if validate_trusted_caller_fields(t, None).is_err() {
                    return NetGrantStoreScope::Denied;
                }
            }
            base_principal
        } else {
            let slot_def = (!slot.primary).then_some(slot.default_caller.principal.as_str());
            let fb = if slot.primary { base_principal.as_deref() } else { slot_def };
            match resolve_grant_principal(
                t_ref,
                &slot.alias,
                slot.primary,
                fb,
                slot_def,
                entry_principal,
            ) {
                Ok(p) => p,
                Err(_) => return NetGrantStoreScope::Denied,
            }
        };
        return NetGrantStoreScope::Bound {
            alias: slot.alias.clone(),
            store: Box::new(slot.store.clone()),
            principal,
        };
    }

    let needs_resolve = scope.is_some() || stores_map.is_some();
    if let Some(trusted) = trusted.filter(|_| needs_resolve) {
        return NetGrantStoreScope::Resolve(Box::new(DeferredNetGrantResolve {
            trusted,
            scope,
            fallback_store: ctx_store,
            fallback_principal: base_principal,
            cfg_path,
        }));
    }

    NetGrantStoreScope::Primary {
        alias: DEFAULT_STORE_ALIAS.to_string(),
        ctx_store: ctx_store.map(Box::new),
        principal: base_principal,
    }
}

fn scope_from_ctx(ctx: Option<&Context>, base_principal: Option<String>) -> NetGrantStoreScope {
    let trusted = ctx.map(ContextToolExt::trusted);
    let attached = ctx.and_then(|c| c.extensions.get::<AttachedStore>());
    let router = ctx.and_then(|c| c.extensions.get::<StoreRouter>());
    let ctx_store = ctx.and_then(|c| c.extensions.get::<Store>().map(|s| (*s).clone()));
    let cfg_path = trusted
        .as_deref()
        .and_then(|t| t.get(TRUSTED_CONFIG_PATH))
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))
        .map(PathBuf::from);
    resolve_net_grant_store_scope(
        trusted,
        attached.as_deref(),
        router.as_deref(),
        ctx_store,
        base_principal,
        cfg_path,
    )
}

fn can_reuse_primary_for_path(
    raw_path: Option<&str>,
    primary_target: Option<&StoreTarget>,
    inproc_primary: Option<&Store>,
    cfg_path: Option<&Path>,
    has_scope: bool,
) -> bool {
    match (raw_path, primary_target) {
        (None, _) => !has_scope || primary_target.is_some() || inproc_primary.is_some(),
        (Some(p), Some(pt)) => resolve_configured_store_target(Some(p), cfg_path)
            .ok()
            .and_then(|r| StoreTarget::parse(&r).ok())
            .is_some_and(|parsed| store_targets_match(&parsed, pt)),
        (Some(p), None) => inproc_primary.is_some_and(|fb| {
            is_memory_target(p) || (is_remote_origin_target(p) && fb.backend().is_distributed())
        }),
    }
}

fn target_to_raw(target: &StoreTarget) -> String {
    match target {
        StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
        StoreTarget::Memory => "memory".into(),
        StoreTarget::Uri(u) => u.clone(),
    }
}

/// Lazy, read-only Store-backed [`ToolAuthorizer`] for `net:<domain>` grants and in-process
/// `allow_once` consumption tracking.
///
/// Cloning shares the cached RPC connection and per-alias consumed `one_shot` grant ID sets so
/// single-use grants remain spent across concurrent calls and `config/reload`. Tool-name filtering
/// and `check_call` delegate to [`DefaultTaintAuthorizer`].
#[derive(Clone, Default)]
pub struct StoreNetAuthorizer {
    injected_store: Option<Store>,
    store_socket: Option<PathBuf>,
    store_target: Option<String>,
    config_path: Option<PathBuf>,
    has_ambient_auth: bool,
    cached_rpc_store: Arc<Mutex<Option<Store>>>,
    consumed_one_shot_grants: Arc<Mutex<BTreeMap<String, BTreeSet<String>>>>,
}

impl std::fmt::Debug for StoreNetAuthorizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let consumed_count: usize = lock_or_recover(&self.consumed_one_shot_grants)
            .values()
            .map(BTreeSet::len)
            .sum();
        f.debug_struct("StoreNetAuthorizer")
            .field("has_injected_store", &self.injected_store.is_some())
            .field("store_socket", &self.store_socket)
            .field("store_target", &self.store_target.as_deref().map(redact_store_uri))
            .field("consumed_one_shot_count", &consumed_count)
            .finish()
    }
}

impl StoreNetAuthorizer {
    /// Builds an authorizer backed by an injected in-process [`Store`].
    pub fn with_store(store: Store) -> Self {
        Self {
            injected_store: Some(store),
            ..Self::default()
        }
    }

    /// Builds an authorizer from `hello.host.store_target` and the plugin bootstrap environment.
    pub fn from_host_and_env(
        host_store_target: Option<&str>,
        env: &BTreeMap<String, String>,
    ) -> Self {
        let env_trimmed = |k: &str| {
            env.get(k)
                .cloned()
                .or_else(|| std::env::var(k).ok())
                .and_then(|s| opt_trimmed(Some(&s)))
        };
        let store_socket = env_trimmed(STORE_SOCKET_ENV).map(PathBuf::from);
        let store_target = opt_trimmed(host_store_target)
            .or_else(|| env_trimmed(STORE_BACKEND_ENV_TARGET))
            .or_else(|| env_trimmed("IMP_STORE_PATH"));
        let config_path = env_trimmed("IMP_CONFIG_PATH").map(PathBuf::from);
        let has_ambient_auth = env_trimmed(STORE_AUTH_TOKEN_ENV).is_some()
            || env_trimmed(STORE_ADMIN_TOKEN_ENV).is_some();
        Self {
            injected_store: None,
            store_socket,
            store_target,
            config_path,
            has_ambient_auth,
            cached_rpc_store: Arc::default(),
            consumed_one_shot_grants: Arc::default(),
        }
    }

    fn has_primary_source(&self, ctx_store: Option<&Store>) -> bool {
        ctx_store.is_some() || self.injected_store.is_some() || self.store_target.is_some()
    }

    fn primary_store_target(&self, fallback_store: Option<&Store>) -> Option<StoreTarget> {
        let raw = match fallback_store.or(self.injected_store.as_ref()) {
            Some(st) => st.path().map(|p| p.to_string_lossy().into_owned()),
            None => self.store_target.clone(),
        };
        raw.and_then(|s| StoreTarget::parse(&s).ok())
    }

    fn resolve_primary_store_blocking(
        &self,
        ctx_store: Option<Store>,
        alias: &str,
        pinned_uid: Option<&str>,
    ) -> Result<Option<(Store, bool)>, String> {
        let resolved = if let Some(st) = ctx_store {
            (st, false)
        } else if let Some(st) = &self.injected_store {
            (st.clone(), false)
        } else {
            // Drop the mutex guard before connecting or re-locking (Rust 2021 `if let` scopes).
            let cached = lock_or_recover(&self.cached_rpc_store).clone();
            if let Some(cached) = cached {
                (cached, true)
            } else {
                let Some(target) = self.store_target.as_deref() else {
                    return Ok(None);
                };
                let parsed =
                    StoreTarget::parse(target).map_err(|e| redact_uri_passwords_in_text(&e))?;
                let sock = match &self.store_socket {
                    Some(explicit) => explicit.clone(),
                    None => match discover_socket_for_target(target) {
                        Some(found) => found,
                        None => return Ok(None),
                    },
                };
                // Plugin URI backends (e.g. PostgreSQL) may reject read_only store/open; this
                // client only ever issues read-only `raw_table_query` calls.
                let open = StoreOpenParams {
                    target: target.to_string(),
                    read_only: matches!(parsed, StoreTarget::Sqlite(_) | StoreTarget::Memory),
                    config_path: None,
                    ..StoreOpenParams::default()
                };
                let backend = RpcStoreBackend::connect_unix(&sock, open)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                let store = Store::from_backend(Arc::new(backend));
                if let Some(uid) = opt_trimmed(pinned_uid) {
                    verify_pinned_store_uid(alias, &store, &uid)
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                }
                let mut slot = lock_or_recover(&self.cached_rpc_store);
                (slot.get_or_insert(store).clone(), true)
            }
        };
        if let Some(uid) = opt_trimmed(pinned_uid) {
            verify_pinned_store_uid(alias, &resolved.0, &uid)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
        }
        Ok(Some(resolved))
    }

    fn resolve_turn_blocking(
        &self,
        trusted: &BTreeMap<String, Value>,
        scope: Option<&TurnStoreScope>,
        fallback_store: Option<Store>,
        fallback_principal: Option<&str>,
        cfg_path: Option<&Path>,
    ) -> Result<Option<(String, String, Store, bool)>, String> {
        let eff_cfg = cfg_path.or(self.config_path.as_deref());
        let inproc_primary = fallback_store.as_ref().or(self.injected_store.as_ref());
        let primary_target = self.primary_store_target(fallback_store.as_ref());
        let has_primary = primary_target.is_some() || inproc_primary.is_some();
        let route_caller = Caller::default();
        let opts = TurnRouteOpts {
            label: "shell",
            cfg_path: eff_cfg,
            primary_target: primary_target.as_ref(),
            primary_socket: self.store_socket.as_deref(),
            cfg_store_id: None,
            preconfigured: inproc_primary.is_some(),
            fallback_caller: &route_caller,
            has_ambient_auth: self.has_ambient_auth,
        };

        if let Some(map) = parse_trusted_stores_map(Some(trusted), scope.is_some())? {
            let primary_alias = trusted_stores_primary_alias(map)?;
            let target_alias = match scope {
                Some(sc) => sc.origin_alias.as_str(),
                None => primary_alias.unwrap_or(DEFAULT_STORE_ALIAS),
            };
            let raw_entry = map
                .get(target_alias)
                .ok_or_else(|| format!("permission denied: unknown store '{target_alias}'"))?;
            let entry = parse_trusted_store_entry(trusted, target_alias, raw_entry)?;
            check_turn_store_access(
                target_alias,
                scope,
                Some(trusted),
                entry.read_only,
                StoreAccessKind::Read,
            )?;
            let Some(principal) = resolve_grant_principal(
                Some(trusted),
                target_alias,
                entry.primary,
                fallback_principal,
                None,
                entry.principal.as_deref(),
            )?
            else {
                return Ok(None);
            };
            if entry.primary
                && entry.socket.is_none()
                && entry.auth_token.is_none()
                && entry.scope.is_none()
                && can_reuse_primary_for_path(
                    entry.path.as_deref(),
                    primary_target.as_ref(),
                    inproc_primary,
                    eff_cfg,
                    scope.is_some(),
                )
            {
                let Some((store, cached)) = self.resolve_primary_store_blocking(
                    fallback_store,
                    target_alias,
                    entry.store_uid.as_deref(),
                )?
                else {
                    return Ok(None);
                };
                return Ok(Some((target_alias.to_string(), principal, store, cached)));
            }
            let raw_target = entry
                .path
                .or_else(|| {
                    entry.primary.then(|| primary_target.as_ref().map(target_to_raw)).flatten()
                })
                .ok_or_else(|| {
                    format!("permission denied: store '{target_alias}' has no configured path")
                })?;
            let store = open_alias_store(
                AliasOpenSpec {
                    alias: target_alias,
                    raw_target: &raw_target,
                    socket: entry.socket.as_deref(),
                    auth_token: entry.auth_token,
                    scope_param: entry.scope,
                    pinned_uid: entry.store_uid.as_deref(),
                    is_primary: entry.primary,
                    open_ro: true,
                    strict_env_socket: true,
                },
                &opts,
            )?;
            return Ok(Some((target_alias.to_string(), principal, store, false)));
        }

        let Some(sc) = scope else {
            return Ok(None);
        };
        let atts =
            load_config_attachments(eff_cfg, primary_target.as_ref(), inproc_primary.is_some())?;
        if atts.is_empty() {
            if sc.origin_alias != DEFAULT_STORE_ALIAS || !has_primary {
                return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
            }
            check_turn_store_access(
                DEFAULT_STORE_ALIAS,
                Some(sc),
                Some(trusted),
                false,
                StoreAccessKind::Read,
            )?;
            validate_trusted_caller_fields(trusted, None)?;
            let Some(principal) = opt_trimmed(fallback_principal) else {
                return Ok(None);
            };
            let pinned_uid = (StoreProfile::parse(&sc.origin_profile) == Some(StoreProfile::Shared))
                .then_some(sc.origin_uid.as_str());
            let Some((store, cached)) = self.resolve_primary_store_blocking(
                fallback_store,
                DEFAULT_STORE_ALIAS,
                pinned_uid,
            )?
            else {
                return Ok(None);
            };
            return Ok(Some((DEFAULT_STORE_ALIAS.to_string(), principal, store, cached)));
        }
        let primary_alias = atts
            .iter()
            .find(|a| a.primary)
            .or_else(|| atts.first())
            .map_or(DEFAULT_STORE_ALIAS, |a| a.alias.as_str());
        let att = atts
            .iter()
            .find(|a| a.alias.eq_ignore_ascii_case(&sc.origin_alias))
            .ok_or_else(|| format!("permission denied: unknown store '{}'", sc.origin_alias))?;
        let is_primary = att.primary || att.alias == primary_alias;
        check_turn_store_access(
            &att.alias,
            Some(sc),
            None,
            att.mode.is_read_only(),
            StoreAccessKind::Read,
        )?;
        let principal = if is_primary {
            validate_trusted_caller_fields(trusted, None)?;
            opt_trimmed(fallback_principal)
        } else {
            resolve_grant_principal(
                Some(trusted),
                &att.alias,
                false,
                fallback_principal,
                att.principal.as_deref(),
                None,
            )?
        };
        let Some(principal) = principal else {
            return Ok(None);
        };
        let pinned_uid = opt_trimmed(att.store_uid.as_deref());
        if is_primary
            && can_reuse_primary_for_path(
                att.path.as_deref(),
                primary_target.as_ref(),
                inproc_primary,
                eff_cfg,
                true,
            )
        {
            let Some((store, cached)) = self.resolve_primary_store_blocking(
                fallback_store,
                &att.alias,
                pinned_uid.as_deref(),
            )?
            else {
                return Ok(None);
            };
            return Ok(Some((att.alias.clone(), principal, store, cached)));
        }
        let raw_target = opt_trimmed(att.path.as_deref()).ok_or_else(|| {
            format!("permission denied: store '{}' has no configured path", att.alias)
        })?;
        let store = open_alias_store(
            AliasOpenSpec {
                alias: &att.alias,
                raw_target: &raw_target,
                socket: None,
                auth_token: None,
                scope_param: None,
                pinned_uid: pinned_uid.as_deref(),
                is_primary,
                open_ro: true,
                strict_env_socket: true,
            },
            &opts,
        )?;
        Ok(Some((att.alias.clone(), principal, store, false)))
    }

    fn load_grants_blocking(
        &self,
        target: NetGrantStoreScope,
    ) -> Result<Option<(String, Vec<NetGrant>)>, String> {
        let (alias, principal, store, from_rpc_cache) = match target {
            NetGrantStoreScope::Denied => return Ok(None),
            NetGrantStoreScope::Primary { alias, ctx_store, principal } => {
                let Some(principal) = opt_trimmed(principal.as_deref()) else {
                    return Ok(None);
                };
                let Some((store, cached)) =
                    self.resolve_primary_store_blocking(ctx_store.map(|s| *s), &alias, None)?
                else {
                    return Ok(None);
                };
                (alias, principal, store, cached)
            }
            NetGrantStoreScope::Bound { alias, store, principal } => {
                let Some(principal) = opt_trimmed(principal.as_deref()) else {
                    return Ok(None);
                };
                (alias, principal, *store, false)
            }
            NetGrantStoreScope::Resolve(req) => {
                let Some(resolved) = self.resolve_turn_blocking(
                    &req.trusted,
                    req.scope.as_ref(),
                    req.fallback_store,
                    req.fallback_principal.as_deref(),
                    req.cfg_path.as_deref(),
                )?
                else {
                    return Ok(None);
                };
                resolved
            }
        };
        match query_active_net_grants(&store, &principal) {
            Ok(rows) => Ok(Some((alias, rows))),
            Err(err) => {
                if from_rpc_cache {
                    *lock_or_recover(&self.cached_rpc_store) = None;
                }
                Err(err)
            }
        }
    }
}

impl ToolAuthorizer for StoreNetAuthorizer {
    fn filter_tool_names(
        &self,
        state: &ToolAuthState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        DefaultTaintAuthorizer.filter_tool_names(state, doors)
    }

    fn check_call<'a>(
        &'a self,
        state: &'a ToolAuthState,
        call: &'a ToolInvocation,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        DefaultTaintAuthorizer.check_call(state, call, door)
    }

    fn check_net_access<'a>(
        &'a self,
        ctx: Option<&'a Context>,
        req: &'a NetAccessRequest,
    ) -> RefFut<'a, NetGrantDecision> {
        if req.hosts.is_empty() {
            let ambiguous = req.ambiguous;
            return Box::pin(async move {
                NetGrantDecision {
                    ambiguous,
                    ..NetGrantDecision::default()
                }
            });
        }
        let target = scope_from_ctx(ctx, opt_trimmed(req.principal.as_deref()));
        let ready = match &target {
            NetGrantStoreScope::Denied => false,
            NetGrantStoreScope::Primary { ctx_store, principal, .. } => {
                opt_trimmed(principal.as_deref()).is_some()
                    && self.has_primary_source(ctx_store.as_deref())
            }
            NetGrantStoreScope::Bound { principal, .. } => {
                opt_trimmed(principal.as_deref()).is_some()
            }
            NetGrantStoreScope::Resolve(_) => true,
        };
        if !ready {
            let decision = NetGrantDecision::fail_closed(&req.hosts, req.ambiguous);
            return Box::pin(async move { decision });
        }
        let authorizer = self.clone();
        Box::pin(async move {
            let loaded = run_net_auth_blocking(NET_AUTH_TIMEOUT, move || {
                authorizer.load_grants_blocking(target)
            })
            .await;
            match loaded {
                Ok(Ok(Some((alias, grants)))) => {
                    let mut consumed = lock_or_recover(&self.consumed_one_shot_grants);
                    evaluate_net_grants(
                        req,
                        &grants,
                        &alias,
                        &mut consumed,
                        net_grant_covers_target,
                        net_deny_matches_target,
                    )
                }
                _ => NetGrantDecision::fail_closed(&req.hosts, req.ambiguous),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::SqlVal;

    fn base_row() -> RowData {
        let mut cols = BTreeMap::new();
        cols.insert("id".into(), SqlVal::Text("grant1".into()));
        cols.insert("principal".into(), SqlVal::Text("agent:w1".into()));
        cols.insert("scope".into(), SqlVal::Text("net:api.example.com".into()));
        cols.insert("effect".into(), SqlVal::Text("allow".into()));
        cols.insert("granted_by".into(), SqlVal::Text("human:owner".into()));
        cols.insert("expires_at".into(), SqlVal::Int(2_000));
        cols.insert("revoked".into(), SqlVal::Bool(false));
        cols.insert("created_at".into(), SqlVal::Int(1_000));
        RowData {
            columns: cols,
            version: Some(1),
            updated_at: Some(1_000),
        }
    }

    #[test]
    fn store_net_decode_row_handles_legacy_one_shot_and_fails_closed_on_malformed() {
        // Absent `one_shot` column (pre-migration row) decodes as `false`.
        let mut row = base_row();
        let decoded = decode_net_grant_row(&row, 1_500).unwrap().unwrap();
        assert!(!decoded.one_shot);
        assert_eq!(decoded.effect, NetGrantEffect::Allow);

        // SQLite integer boolean `1` decodes as `true`.
        row.columns.insert("one_shot".into(), SqlVal::Int(1));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().unwrap().one_shot);

        // Malformed `one_shot` or `effect` returns `Err` (fail closed).
        row.columns.insert("one_shot".into(), SqlVal::Text("maybe".into()));
        assert!(decode_net_grant_row(&row, 1_500).is_err());
        row.columns.insert("one_shot".into(), SqlVal::Bool(false));
        row.columns.insert("effect".into(), SqlVal::Text("allow_once".into()));
        assert!(decode_net_grant_row(&row, 1_500).is_err());

        // Expired at exact boundary (`expires_at == now_ms`) and revoked are skipped.
        row.columns.insert("effect".into(), SqlVal::Text("allow".into()));
        assert!(decode_net_grant_row(&row, 2_000).unwrap().is_none());
        row.columns.insert("revoked".into(), SqlVal::Int(1));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().is_none());

        // Non-human `granted_by` is ignored for `allow` but still honored for `deny`.
        row.columns.insert("revoked".into(), SqlVal::Bool(false));
        row.columns.insert("granted_by".into(), SqlVal::Text("agent:rogue".into()));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().is_none());
        row.columns.insert("effect".into(), SqlVal::Text("deny".into()));
        assert_eq!(
            decode_net_grant_row(&row, 1_500).unwrap().unwrap().effect,
            NetGrantEffect::Deny
        );

        // Non-net scopes never decode as network grants.
        row.columns.insert("scope".into(), SqlVal::Text("tool:run_shell_command".into()));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().is_none());
    }

    #[tokio::test]
    async fn store_net_authorizer_preserves_taint_baseline_and_redacts_debug() {
        let auth = StoreNetAuthorizer::from_host_and_env(
            Some("postgres://user:s3cr3t@db.example:5432/app"),
            &BTreeMap::new(),
        );
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains("s3cr3t"), "debug leaked password: {dbg}");

        let tainted = ToolAuthState { tainted: true, ..Default::default() };
        let doors = BTreeMap::from([
            ("read_file".to_string(), DoorClass::Read),
            ("run_shell_command".to_string(), DoorClass::OneWay),
        ]);
        assert_eq!(auth.filter_tool_names(&tainted, &doors), Some(vec!["read_file".to_string()]));
        let call = ToolInvocation {
            id: "1".into(),
            name: "run_shell_command".into(),
            args: Value::Null,
        };
        assert!(auth.check_call(&tainted, &call, DoorClass::OneWay).await.is_err());
    }
}
