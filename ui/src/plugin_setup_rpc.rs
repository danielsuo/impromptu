//! Thin human-only HTTP-to-`PluginHost` relay for platform-wide `plugin.toml [setup]` readiness,
//! `DoorClass::OneWay` binary install/uninstall recipes, manifest-declared CLI login/device-code/
//! logout execution, per-track live verification, and write-only scoped plugin secrets
//! (`GET /api/plugins/setup`, `POST /api/plugins/{name}/setup/{install,uninstall,verify,auth}`,
//! `GET|DELETE /api/plugins/{name}/setup/auth`, `POST /api/plugins/{name}/setup/auth/cancel`,
//! `PUT|DELETE /api/plugins/{name}/secrets`). All domain logic lives in `impromptu_services`.

use crate::api_settings::{
    is_direct_human_caller, is_settings_request_tainted, resolve_settings_paths,
    verify_mutation_csrf, SettingsTargetPaths,
};
use crate::auth::{effective_request_host, resolve_http_caller, AuthContext, TrustedProxy};
use crate::device_auth::DeviceScope;
use crate::server::{blocking, json_ok, AppState};
use crate::services::{
    build_settings_cache_slot, collect_settings_watch_and_host, hash_plugin_host_specs,
    payload_sha256_hex, settings_private_etag_response, CachedProjectionHit, PluginSetupCacheKey,
    SettingsCacheView, SettingsMetaArgs, SettingsSlotArgs,
};
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use impromptu_core::config::is_loopback_host;
use impromptu_core::plugin::{PluginSpec, SetupAuthDecl, SetupBinaryDecl};
use impromptu_core::redact::redact_secrets;
use impromptu_services::plugin_bridge::PluginRecord;
use impromptu_services::plugin_host::{PluginHost, PluginHostSetup, PluginRunState};
use impromptu_services::plugin_setup::{
    api_cancel_setup_auth, api_delete_plugin_secret, api_get_setup_auth_status,
    api_install_plugin_binary, api_list_plugins_setup, api_put_plugin_secret,
    api_setup_auth_action, api_uninstall_plugin_binary, api_verify_plugin_setup,
    append_builtin_setup_entries, apply_remote_auth_hint, evaluate_plugin_setup,
    evaluate_rpc_auth_probe_value, reconcile_setup_entries_with_overlay, sync_plugin_setup_inbox,
    AuthCompleteHook, AuthProbeOutcome, BinaryProbeOutcome, HostRecipeExecutor, HostSetupProbe,
    HttpDeleteSecretQuery, HttpPutSecretBody, HttpSetupAuthBody, HttpSetupAuthCancelBody,
    HttpSetupAuthCancelQuery, HttpSetupInstallBody, HttpSetupUninstallBody, HttpSetupVerifyBody,
    PluginsSetupOverview, SetupApiEnv, SetupApiError, SetupAuthExecOptions, SetupProbe,
    SetupVerifyOptions, SETUP_RECEIPTS_FILENAME,
};
use impromptu_services::secrets::SecretStore;
use impromptu_store::{Caller, Store, TableQuery};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const MAX_SETUP_BODY_BYTES: usize = 64 * 1024;
const LIVE_RPC_AUTH_PROBE_TIMEOUT: Duration = Duration::from_millis(3500);

#[derive(Clone)]
pub(crate) struct PluginSetupHook(pub(crate) Arc<PluginHostSetup>);

impl std::fmt::Debug for PluginSetupHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PluginSetupHook(..)")
    }
}

impl PartialEq for PluginSetupHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PluginSetupHook {}

fn no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn setup_err(err: SetupApiError) -> Response {
    let (status, code) = match &err {
        SetupApiError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
        SetupApiError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
        SetupApiError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
        SetupApiError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
        SetupApiError::Unsupported { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "unsupported"),
        SetupApiError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
    };
    let mut payload = json!({
        "ok": false,
        "code": code,
        "error": redact_secrets(err.message()),
    });
    if let Some(guidance) = err.guidance() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("guidance".into(), json!(redact_secrets(guidance)));
        }
    }
    no_store(json_ok(status, payload))
}

fn is_remote_http_session(headers: &HeaderMap, trusted_proxy: bool) -> bool {
    effective_request_host(headers, trusted_proxy).is_none_or(|h| !is_loopback_host(&h))
}

fn authorize_setup_auth_request(
    state: &AppState,
    headers: &HeaderMap,
    is_mutation: bool,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    auth_ctx: Option<Extension<AuthContext>>,
) -> Result<Caller, SetupApiError> {
    if let Some(Extension(AuthContext::Device(ref dev))) = auth_ctx {
        if !dev.has_scope(DeviceScope::Owner) {
            return Err(SetupApiError::Forbidden(
                "read_only device scope cannot access CLI setup auth endpoints".into(),
            ));
        }
    }
    authorize_human_admin_request(
        state,
        headers,
        is_mutation,
        trusted_proxy,
        auth_ctx,
        "plugin setup auth",
    )
}

struct LiveRpcSetupProbe {
    inner: Arc<dyn SetupProbe>,
    host: Arc<PluginHost>,
    runtime: tokio::runtime::Handle,
    enabled_plugins: BTreeSet<String>,
}

impl LiveRpcSetupProbe {
    fn wrap(
        inner: Arc<dyn SetupProbe>,
        host: Arc<PluginHost>,
        runtime: tokio::runtime::Handle,
        entries: &[(PluginSpec, bool)],
    ) -> Arc<dyn SetupProbe> {
        if inner.has_rpc_auth_probe() {
            return inner;
        }
        let enabled_plugins: BTreeSet<String> = entries
            .iter()
            .filter(|(spec, enabled)| {
                *enabled
                    && spec
                        .setup
                        .as_ref()
                        .and_then(|s| s.auth.as_ref())
                        .and_then(|a| a.probe_rpc.as_ref())
                        .is_some()
            })
            .map(|(spec, _)| spec.name.clone())
            .collect();
        if enabled_plugins.is_empty() {
            return inner;
        }
        Arc::new(Self {
            inner,
            host,
            runtime,
            enabled_plugins,
        })
    }
}

impl SetupProbe for LiveRpcSetupProbe {
    fn target_os(&self) -> &'static str {
        self.inner.target_os()
    }

    fn has_binary(&self, binary: &str) -> bool {
        self.inner.has_binary(binary)
    }

    fn probe_binary(
        &self,
        decl: &SetupBinaryDecl,
        override_path: Option<&str>,
    ) -> BinaryProbeOutcome {
        self.inner.probe_binary(decl, override_path)
    }

    fn has_rpc_auth_probe(&self) -> bool {
        self.inner.has_rpc_auth_probe() || !self.enabled_plugins.is_empty()
    }

    fn probe_auth(&self, plugin: &str, decl: &SetupAuthDecl) -> AuthProbeOutcome {
        let Some(ref method) = decl.probe_rpc else {
            return self.inner.probe_auth(plugin, decl);
        };
        // Never block cold `GET /api/plugins/setup` on disabled plugins or error-stopped hosts.
        if !self.enabled_plugins.contains(plugin) || self.host.lock_held() {
            return self.inner.probe_auth(plugin, decl);
        }
        if let Some(st) = self.host.status(plugin) {
            if !matches!(st.state, PluginRunState::Running | PluginRunState::Starting) {
                return self.inner.probe_auth(plugin, decl);
            }
        }
        let host = Arc::clone(&self.host);
        let plugin_owned = plugin.to_string();
        let method_owned = method.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            let out = tokio::time::timeout(
                LIVE_RPC_AUTH_PROBE_TIMEOUT,
                host.call_rpc(
                    &plugin_owned,
                    &method_owned,
                    json!({}),
                    Some(LIVE_RPC_AUTH_PROBE_TIMEOUT),
                ),
            )
            .await;
            let _ = tx.send(out);
        });
        let recv_wait = LIVE_RPC_AUTH_PROBE_TIMEOUT + Duration::from_millis(250);
        match rx.recv_timeout(recv_wait) {
            Ok(Ok(Ok(val))) => evaluate_rpc_auth_probe_value(&val, decl.ok_json_path.as_deref()),
            Ok(Ok(Err(err))) if err.contains("not running") => AuthProbeOutcome::Unauthenticated {
                detail: Some(format!(
                    "plugin '{plugin}' is not running yet for '{method}'"
                )),
            },
            Ok(Ok(Err(err))) => AuthProbeOutcome::Error(redact_secrets(&err)),
            Ok(Err(_)) | Err(_) => {
                AuthProbeOutcome::Error(format!("RPC auth probe '{method}' timed out"))
            }
        }
    }
}

pub(crate) fn authorize_human_admin_request(
    state: &AppState,
    headers: &HeaderMap,
    is_mutation: bool,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    auth_ctx: Option<Extension<AuthContext>>,
    scope: &str,
) -> Result<Caller, SetupApiError> {
    if is_mutation {
        let tp = trusted_proxy.is_some_and(|Extension(v)| v.0);
        if verify_mutation_csrf(
            &state.cfg,
            headers,
            tp,
            auth_ctx.as_ref().map(|Extension(c)| c),
        )
        .is_err()
        {
            return Err(SetupApiError::Forbidden(format!(
                "forbidden cross-site {scope} mutation"
            )));
        }
    }
    let caller = resolve_http_caller(headers).map_err(|e| {
        if e.0 == StatusCode::FORBIDDEN {
            SetupApiError::Forbidden(e.1)
        } else {
            SetupApiError::BadRequest(e.1)
        }
    })?;
    if is_settings_request_tainted(state, headers) {
        return Err(SetupApiError::Forbidden(format!(
            "untrusted or tainted HTTP requests cannot access {scope} endpoints"
        )));
    }
    if !is_direct_human_caller(&caller, headers) {
        return Err(SetupApiError::Forbidden(format!(
            "only direct human callers may access {scope} endpoints"
        )));
    }
    let act = state.active.borrow().clone();
    crate::api::require_ui_roster_admin(&state.cfg, &act.store, false, &caller)
        .map_err(|e| SetupApiError::Forbidden(e.1))?;
    Ok(caller)
}

fn authorize_setup_request(
    state: &AppState,
    headers: &HeaderMap,
    is_mutation: bool,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    auth_ctx: Option<Extension<AuthContext>>,
) -> Result<Caller, SetupApiError> {
    authorize_human_admin_request(
        state,
        headers,
        is_mutation,
        trusted_proxy,
        auth_ctx,
        "plugin setup or secret",
    )
}

pub(crate) fn resolve_setup_runtime(state: &AppState) -> PluginHostSetup {
    if let Some(rt) = state.plugin_host.setup_runtime() {
        return rt.clone();
    }
    if let Some(ref hook) = state.cfg.plugin_setup {
        return (*hook.0).clone();
    }
    PluginHostSetup {
        secret_store: Arc::new(SecretStore::default_host()),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: None,
    }
}

fn parse_bounded_json<T: DeserializeOwned>(
    body: &Bytes,
    redact_parse_detail: bool,
) -> Result<T, SetupApiError> {
    if body.len() > MAX_SETUP_BODY_BYTES {
        return Err(SetupApiError::BadRequest(format!(
            "request body exceeds {MAX_SETUP_BODY_BYTES} bytes"
        )));
    }
    serde_json::from_slice(body).map_err(|e| {
        if redact_parse_detail {
            SetupApiError::BadRequest(format!(
                "invalid secret payload JSON at line {} column {}",
                e.line(),
                e.column()
            ))
        } else {
            SetupApiError::BadRequest(format!(
                "invalid JSON body: {}",
                redact_secrets(&e.to_string())
            ))
        }
    })
}

fn collect_setup_entries(
    host: &PluginHost,
    store: &Store,
    builtin_roots: &[PathBuf],
    cfg_path: Option<&FsPath>,
    user_cfg_path: Option<&FsPath>,
) -> Vec<(PluginSpec, bool)> {
    let mut entries = host.setup_entries();
    let mut removed = BTreeSet::new();
    let mut store_enabled = BTreeMap::new();
    if let Ok(rows) = store.table_query_versioned::<PluginRecord>(TableQuery::new()) {
        for r in rows {
            if r.removed {
                removed.insert(r.name.clone());
            } else {
                store_enabled.insert(r.name.clone(), r.enabled);
            }
        }
    }
    reconcile_setup_entries_with_overlay(&mut entries, cfg_path, user_cfg_path, &store_enabled);
    append_builtin_setup_entries(&mut entries, builtin_roots, cfg_path, user_cfg_path, &removed);
    entries
}

async fn collect_setup_entries_async(
    state: &AppState,
    store: &Store,
) -> Result<Vec<(PluginSpec, bool)>, SetupApiError> {
    let host = Arc::clone(&state.plugin_host);
    let store = store.clone();
    let (builtin_roots, cfg_path, user_cfg_path) = setup_discovery_paths(state);
    blocking(move || {
        Ok(collect_setup_entries(
            &host,
            &store,
            &builtin_roots,
            cfg_path.as_deref(),
            user_cfg_path.as_deref(),
        ))
    })
    .await
    .map_err(|e| SetupApiError::Internal(redact_secrets(&e.1)))
}

fn setup_discovery_paths(state: &AppState) -> (Vec<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    let cfg_path = state.cfg.config_path.clone();
    let user_cfg_path = resolve_settings_paths(&state.cfg)
        .user_path
        .filter(|up| cfg_path.as_ref() != Some(up));
    (state.cfg.builtin_plugin_roots.clone(), cfg_path, user_cfg_path)
}

fn emit_setup_updated(store: &Store, caller: &Caller, plugin: &str, action: &str) {
    let _ = store.emit_event(
        caller,
        "plugin.setup_updated",
        &format!("plugin:{plugin}"),
        Some(json!({ "plugin": plugin, "action": action })),
    );
}

async fn run_setup_op<T, F>(
    state: &AppState,
    caller: Caller,
    mutation: Option<(String, &'static str)>,
    op: F,
) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&SetupApiEnv<'_>) -> Result<T, SetupApiError> + Send + 'static,
{
    let host = Arc::clone(&state.plugin_host);
    let host_wake = Arc::clone(&state.plugin_host);
    let cache = Arc::clone(&state.read_cache);
    let rt = resolve_setup_runtime(state);
    let store = state.active.borrow().store.clone();
    let (builtin_roots, cfg_path, user_cfg_path) = setup_discovery_paths(state);
    let reconcile_on_ok = mutation.is_some();
    let runtime = tokio::runtime::Handle::current();
    match blocking(move || {
        let entries = collect_setup_entries(
            &host,
            &store,
            &builtin_roots,
            cfg_path.as_deref(),
            user_cfg_path.as_deref(),
        );
        let probe = LiveRpcSetupProbe::wrap(Arc::clone(&rt.probe), Arc::clone(&host), runtime, &entries);
        let env = SetupApiEnv {
            is_untrusted: false,
            plugins: &entries,
            secret_store: rt.secret_store.as_ref(),
            probe: probe.as_ref(),
            executor: rt.executor.as_ref(),
            store: Some((&store, &caller)),
        };
        let out = op(&env);
        if out.is_ok() {
            if let Some((plugin, action)) = mutation {
                cache.invalidate_plugin_setup();
                emit_setup_updated(&store, &caller, &plugin, action);
            }
        }
        Ok(out)
    })
    .await
    {
        Ok(Ok(res)) => {
            if reconcile_on_ok {
                host_wake.notify_reconcile();
            }
            no_store(json_ok(StatusCode::OK, res))
        }
        Ok(Err(err)) => setup_err(err),
        Err(e) => setup_err(SetupApiError::Internal(e.1)),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct GetPluginsSetupQuery {
    #[serde(default)]
    refresh: Option<String>,
}

fn wants_live_refresh(query: &GetPluginsSetupQuery) -> bool {
    query
        .refresh
        .as_deref()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn build_setup_cache_key(
    cfg: &crate::ServerConfig,
    store_path: &FsPath,
    store_id: &str,
    paths: &SettingsTargetPaths,
    secret_state_dir: &FsPath,
    remote_session: bool,
) -> PluginSetupCacheKey {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        &cfg.plugin_roots,
        &cfg.builtin_plugin_roots,
        &paths.protected_paths,
        remote_session,
        std::env::var(impromptu_core::stack::STACK_ENV_VAR).ok(),
    )
        .hash(&mut h);
    PluginSetupCacheKey {
        store_path: store_path.to_path_buf(),
        store_id: store_id.to_string(),
        config_path: cfg.config_path.clone(),
        user_path: paths.user_path.clone(),
        bundle_path: paths.bundle_path.clone(),
        secret_state_dir: secret_state_dir.to_path_buf(),
        roots_hash: h.finish(),
    }
}

fn setup_etag_digest(overview: &PluginsSetupOverview, raw: &[u8], epoch: u64) -> String {
    let mut stable = overview.clone();
    for rep in &mut stable.plugins {
        rep.checked_at_ms = 0;
    }
    let content = serde_json::to_vec(&stable)
        .map_or_else(|_| payload_sha256_hex(raw), |b| payload_sha256_hex(&b));
    format!("{epoch}:{content}")
}

async fn load_cached_plugins_setup(
    state: &AppState,
    caller: Caller,
    force_refresh: bool,
    remote_session: bool,
) -> Result<(CachedProjectionHit, String), SetupApiError> {
    let cfg = state.cfg.clone();
    let host = Arc::clone(&state.plugin_host);
    let settings_rt = Arc::clone(&state.settings_state);
    let cache = Arc::clone(&state.read_cache);
    let rt = resolve_setup_runtime(state);
    let act = state.active.borrow().clone();
    let runtime = tokio::runtime::Handle::current();
    blocking(move || {
        let paths = resolve_settings_paths(&cfg);
        let key = build_setup_cache_key(
            &cfg,
            &act.store_path,
            &act.store_id,
            &paths,
            rt.secret_store.state_dir(),
            remote_session,
        );
        let try_hit = |k: &PluginSetupCacheKey| {
            let cs = crate::tasks_cache::TasksConfigStamp::capture(&cfg);
            let gens = (settings_rt.generation(), hash_plugin_host_specs(&host));
            cache.get_plugin_setup_cached(k, &cs, (&act.store, &act.store_path), gens)
        };
        if !force_refresh {
            if let Some(hit) = try_hit(&key) {
                return Ok(Ok((hit, act.store_id)));
            }
        }
        let flight = cache.plugin_setup_flight_lock(&act.store_path);
        let _guard = flight.lock().unwrap_or_else(|e| e.into_inner());
        if !force_refresh {
            if let Some(hit) = try_hit(&key) {
                return Ok(Ok((hit, act.store_id)));
            }
        }
        let ep = cache.plugin_setup_epoch();
        let pre_cfg = crate::tasks_cache::TasksConfigStamp::capture(&cfg);
        let pre_gen = settings_rt.generation();
        let pre_hh = hash_plugin_host_specs(&host);
        let pre_tbl = crate::plugins::read_plugins_table_stamp(&act.store).ok();
        let cfg_path = cfg.config_path.clone();
        let user_cfg_path = paths.user_path.clone().filter(|up| cfg_path.as_ref() != Some(up));
        let entries = collect_setup_entries(
            &host,
            &act.store,
            &cfg.builtin_plugin_roots,
            cfg_path.as_deref(),
            user_cfg_path.as_deref(),
        );
        let probe = LiveRpcSetupProbe::wrap(
            Arc::clone(&rt.probe),
            Arc::clone(&host),
            runtime,
            &entries,
        );
        let env = SetupApiEnv {
            is_untrusted: false,
            plugins: &entries,
            secret_store: rt.secret_store.as_ref(),
            probe: probe.as_ref(),
            executor: rt.executor.as_ref(),
            store: Some((&act.store, &caller)),
        };
        let mut overview = match api_list_plugins_setup(&env) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        for rep in &mut overview.plugins {
            apply_remote_auth_hint(rep, remote_session);
        }
        let payload = match crate::tasks_cache::encode_json_payload(&overview) {
            Ok(p) => p,
            Err(e) => return Ok(Err(SetupApiError::Internal(redact_secrets(&e.1)))),
        };
        let eff = paths
            .user_path
            .as_deref()
            .filter(|p| p.exists())
            .or(paths.bundle_path.as_deref())
            .or(cfg.config_path.as_deref());
        let (_, mut wp, post_hh) = collect_settings_watch_and_host(SettingsMetaArgs {
            cfg: &cfg,
            user_path: paths.user_path.as_deref(),
            bundle_path: paths.bundle_path.as_deref(),
            protected_paths: &paths.protected_paths,
            host: &host,
            eff,
            view: SettingsCacheView::All,
        });
        wp.push(rt.secret_store.vault_path());
        wp.push(rt.secret_store.meta_path());
        wp.push(rt.secret_store.state_dir().join(SETUP_RECEIPTS_FILENAME));
        let mut env_vars = BTreeSet::new();
        env_vars.insert("PATH".to_string());
        for (spec, _) in &entries {
            if !spec.root_dir.as_os_str().is_empty() {
                wp.push(spec.root_dir.clone());
                wp.push(spec.root_dir.join("plugin.toml"));
            }
            if let Some(ref setup) = spec.setup {
                for sec in &setup.secrets {
                    env_vars.insert(sec.key.clone());
                    let ev = sec.effective_env_var();
                    if !ev.is_empty() {
                        env_vars.insert(ev.to_string());
                    }
                }
            }
        }
        wp.sort();
        wp.dedup();
        let post_cfg = crate::tasks_cache::TasksConfigStamp::capture(&cfg);
        let post_gen = settings_rt.generation();
        let mut slot = build_settings_cache_slot(SettingsSlotArgs {
            cfg_stamp: post_cfg.clone(),
            user_writable: false,
            watched_paths: wp,
            host_hash: post_hh,
            env_vars: env_vars.into_iter().collect(),
            store: &act.store,
            store_path: &act.store_path,
            runtime_gen: post_gen,
            payload: payload.clone(),
        });
        slot.body_digest = setup_etag_digest(&overview, &payload.raw, ep);
        let hit = CachedProjectionHit {
            payload,
            store_uid: slot.store_uid.clone().unwrap_or_default(),
            body_digest: slot.body_digest.clone(),
        };
        let post_key = build_setup_cache_key(
            &cfg,
            &act.store_path,
            &act.store_id,
            &paths,
            rt.secret_store.state_dir(),
            remote_session,
        );
        if post_key == key
            && post_cfg == pre_cfg
            && post_gen == pre_gen
            && post_hh == pre_hh
            && slot.plugins_table_stamp == pre_tbl
        {
            cache.put_plugin_setup_cached(ep, post_key, slot);
        }
        Ok(Ok((hit, act.store_id)))
    })
    .await
    .map_err(|e| SetupApiError::Internal(redact_secrets(&e.1)))?
}

pub(crate) async fn handle_get_plugins_setup(
    State(s): State<AppState>,
    method: Method,
    Query(query): Query<GetPluginsSetupQuery>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
    headers: HeaderMap,
) -> Response {
    let tp_flag = tp.as_ref().is_some_and(|Extension(v)| v.0);
    let caller = match authorize_setup_request(&s, &headers, false, tp, auth.clone()) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    let remote_session = is_remote_http_session(&headers, tp_flag);
    match load_cached_plugins_setup(&s, caller, wants_live_refresh(&query), remote_session).await {
        Ok((hit, sid)) => settings_private_etag_response(
            &s.cfg,
            &method,
            &headers,
            auth.as_ref().map(|Extension(c)| c),
            "plugin-setup",
            &sid,
            hit,
        ),
        Err(e) => setup_err(e),
    }
}

async fn run_recipe_op(
    state: &AppState,
    caller: Caller,
    name: String,
    install: Option<HttpSetupInstallBody>,
    uninstall: Option<HttpSetupUninstallBody>,
) -> Response {
    let store = state.active.borrow().store.clone();
    let entries = match collect_setup_entries_async(state, &store).await {
        Ok(v) => v,
        Err(e) => return setup_err(e),
    };
    let rt = resolve_setup_runtime(state);
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: rt.secret_store.as_ref(),
        probe: rt.probe.as_ref(),
        executor: rt.executor.as_ref(),
        store: Some((&store, &caller)),
    };
    let action = if install.is_some() { "install" } else { "uninstall" };
    let res = if let Some(req) = install {
        api_install_plugin_binary(&env, &name, req).await
    } else if let Some(req) = uninstall {
        api_uninstall_plugin_binary(&env, &name, req).await
    } else {
        Err(SetupApiError::Internal("missing recipe request".into()))
    };
    match res {
        Ok(out) => {
            if out.executed {
                state.read_cache.invalidate_plugin_setup();
                let _ = blocking(move || {
                    emit_setup_updated(&store, &caller, &name, action);
                    Ok(())
                })
                .await;
                state.plugin_host.notify_reconcile();
            }
            no_store(json_ok(StatusCode::OK, out))
        }
        Err(err) => {
            state.read_cache.invalidate_plugin_setup();
            setup_err(err)
        }
    }
}

pub(crate) async fn handle_post_plugin_setup_install(
    State(s): State<AppState>,
    Path(name): Path<String>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match authorize_setup_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    match parse_bounded_json(&body, false) {
        Ok(req) => run_recipe_op(&s, caller, name, Some(req), None).await,
        Err(e) => setup_err(e),
    }
}

pub(crate) async fn handle_post_plugin_setup_uninstall(
    State(s): State<AppState>,
    Path(name): Path<String>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match authorize_setup_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    match parse_bounded_json(&body, false) {
        Ok(req) => run_recipe_op(&s, caller, name, None, Some(req)).await,
        Err(e) => setup_err(e),
    }
}

pub(crate) async fn handle_post_plugin_setup_verify(
    State(s): State<AppState>,
    Path(name): Path<String>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tp_flag = tp.as_ref().is_some_and(|Extension(v)| v.0);
    let caller = match authorize_setup_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    let remote_session = is_remote_http_session(&headers, tp_flag);
    let req: HttpSetupVerifyBody =
        if body.len() <= MAX_SETUP_BODY_BYTES && body.iter().all(u8::is_ascii_whitespace) {
            HttpSetupVerifyBody::default()
        } else {
            match parse_bounded_json(&body, true) {
                Ok(v) => v,
                Err(e) => return setup_err(e),
            }
        };
    let store = s.active.borrow().store.clone();
    let entries = match collect_setup_entries_async(&s, &store).await {
        Ok(v) => v,
        Err(e) => return setup_err(e),
    };
    let rt = resolve_setup_runtime(&s);
    let probe = LiveRpcSetupProbe::wrap(
        Arc::clone(&rt.probe),
        Arc::clone(&s.plugin_host),
        tokio::runtime::Handle::current(),
        &entries,
    );
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: rt.secret_store.as_ref(),
        probe: probe.as_ref(),
        executor: rt.executor.as_ref(),
        store: Some((&store, &caller)),
    };
    let host = Arc::clone(&s.plugin_host);
    let opts = SetupVerifyOptions::default().with_rpc(Arc::new(move |plugin, method, timeout| {
        let host = Arc::clone(&host);
        Box::pin(async move {
            Box::pin(host.call_rpc(&plugin, &method, json!({}), Some(timeout))).await
        })
    }));
    match api_verify_plugin_setup(&env, Arc::clone(&probe), &name, req, &opts).await {
        Ok(mut out) => {
            if let Some(ref mut rep) = out.setup {
                apply_remote_auth_hint(rep, remote_session);
            }
            s.read_cache.invalidate_plugin_setup();
            let _ = blocking(move || {
                emit_setup_updated(&store, &caller, &name, "verify");
                Ok(())
            })
            .await;
            no_store(json_ok(StatusCode::OK, out))
        }
        Err(err) => setup_err(err),
    }
}

fn build_auth_complete_hook(state: &AppState, caller: Caller) -> AuthCompleteHook {
    let state = state.clone();
    Arc::new(move |plugin, action, _final_state| {
        let state = state.clone();
        let caller = caller.clone();
        Box::pin(async move {
            // Invalidate immediately before re-evaluating so concurrent readers never observe
            // pre-completion cached setup state.
            state.read_cache.invalidate_plugin_setup();
            state.read_cache.invalidate_catalog();
            let store = state.active.borrow().store.clone();
            let rt = resolve_setup_runtime(&state);
            let host = Arc::clone(&state.plugin_host);
            let (builtin_roots, cfg_path, user_cfg_path) = setup_discovery_paths(&state);
            let runtime = tokio::runtime::Handle::current();
            let plugin_for_eval = plugin.clone();
            let action_label = action.as_str();
            let _ = blocking(move || {
                let entries = collect_setup_entries(
                    &host,
                    &store,
                    &builtin_roots,
                    cfg_path.as_deref(),
                    user_cfg_path.as_deref(),
                );
                let probe = LiveRpcSetupProbe::wrap(
                    Arc::clone(&rt.probe),
                    Arc::clone(&host),
                    runtime,
                    &entries,
                );
                if let Some((spec, enabled)) =
                    entries.iter().find(|(sp, _)| sp.name == plugin_for_eval)
                {
                    let rep = evaluate_plugin_setup(
                        spec,
                        *enabled,
                        rt.secret_store.as_ref(),
                        probe.as_ref(),
                    );
                    let _ = sync_plugin_setup_inbox(&store, &rep, &caller);
                }
                emit_setup_updated(&store, &caller, &plugin_for_eval, action_label);
                Ok(())
            })
            .await;
            state.read_cache.invalidate_plugin_setup();
            state.read_cache.invalidate_catalog();
            state.rev_hub.bump_config_all(Some(&state.cfg));
            state.plugin_host.notify_reconcile();
        })
    })
}

pub(crate) async fn handle_post_plugin_setup_auth(
    State(s): State<AppState>,
    Path(name): Path<String>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tp_flag = tp.as_ref().is_some_and(|Extension(v)| v.0);
    let caller = match authorize_setup_auth_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    let req: HttpSetupAuthBody = match parse_bounded_json(&body, false) {
        Ok(v) => v,
        Err(e) => return setup_err(e),
    };
    let store = s.active.borrow().store.clone();
    let entries = match collect_setup_entries_async(&s, &store).await {
        Ok(v) => v,
        Err(e) => return setup_err(e),
    };
    let rt = resolve_setup_runtime(&s);
    let probe = LiveRpcSetupProbe::wrap(
        Arc::clone(&rt.probe),
        Arc::clone(&s.plugin_host),
        tokio::runtime::Handle::current(),
        &entries,
    );
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: rt.secret_store.as_ref(),
        probe: probe.as_ref(),
        executor: rt.executor.as_ref(),
        store: Some((&store, &caller)),
    };
    let remote_session = is_remote_http_session(&headers, tp_flag);
    let opts = SetupAuthExecOptions {
        headless_or_remote: remote_session,
        on_complete: Some(build_auth_complete_hook(&s, caller.clone())),
    };
    let is_cancel_action = req.action == impromptu_services::plugin_setup::SetupAuthAction::Cancel;
    match api_setup_auth_action(&env, Arc::clone(&probe), &s.setup_auth, &name, req, &opts).await {
        Ok(mut out) => {
            if let Some(ref mut rep) = out.setup {
                apply_remote_auth_hint(rep, remote_session);
                // Non-cancel settled actions already ran `on_complete` (invalidation, Inbox sync,
                // event emission, and `notify_reconcile`) before publishing terminal state.
                if is_cancel_action {
                    s.read_cache.invalidate_plugin_setup();
                    let _ = blocking(move || {
                        emit_setup_updated(&store, &caller, &name, "cancel");
                        Ok(())
                    })
                    .await;
                    s.plugin_host.notify_reconcile();
                }
            }
            no_store(json_ok(StatusCode::OK, out))
        }
        Err(err) => setup_err(err),
    }
}

pub(crate) async fn handle_get_plugin_setup_auth(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<GetPluginsSetupQuery>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
) -> Response {
    let tp_flag = tp.as_ref().is_some_and(|Extension(v)| v.0);
    let caller = match authorize_setup_auth_request(&s, &headers, false, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    let remote_session = is_remote_http_session(&headers, tp_flag);
    let force_refresh = wants_live_refresh(&query);
    let store = s.active.borrow().store.clone();
    let rt = resolve_setup_runtime(&s);
    let host = Arc::clone(&s.plugin_host);
    let manager = Arc::clone(&s.setup_auth);
    let (builtin_roots, cfg_path, user_cfg_path) = setup_discovery_paths(&s);
    let runtime = tokio::runtime::Handle::current();
    match blocking(move || {
        let entries = collect_setup_entries(
            &host,
            &store,
            &builtin_roots,
            cfg_path.as_deref(),
            user_cfg_path.as_deref(),
        );
        let probe = LiveRpcSetupProbe::wrap(Arc::clone(&rt.probe), Arc::clone(&host), runtime, &entries);
        let env = SetupApiEnv {
            is_untrusted: false,
            plugins: &entries,
            secret_store: rt.secret_store.as_ref(),
            probe: probe.as_ref(),
            executor: rt.executor.as_ref(),
            store: Some((&store, &caller)),
        };
        let mut res = match api_get_setup_auth_status(&env, &manager, &name, force_refresh) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        if let Some(ref mut rep) = res.setup {
            apply_remote_auth_hint(rep, remote_session);
        }
        Ok(Ok(res))
    })
    .await
    {
        Ok(Ok(out)) => no_store(json_ok(StatusCode::OK, out)),
        Ok(Err(err)) => setup_err(err),
        Err(e) => setup_err(SetupApiError::Internal(redact_secrets(&e.1))),
    }
}

async fn run_cancel_auth_op(
    state: &AppState,
    caller: Caller,
    name: String,
    session_id: Option<String>,
    confirmed: bool,
    remote_session: bool,
) -> Response {
    let store = state.active.borrow().store.clone();
    let entries = match collect_setup_entries_async(state, &store).await {
        Ok(v) => v,
        Err(e) => return setup_err(e),
    };
    let rt = resolve_setup_runtime(state);
    let probe = LiveRpcSetupProbe::wrap(
        Arc::clone(&rt.probe),
        Arc::clone(&state.plugin_host),
        tokio::runtime::Handle::current(),
        &entries,
    );
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: rt.secret_store.as_ref(),
        probe: probe.as_ref(),
        executor: rt.executor.as_ref(),
        store: Some((&store, &caller)),
    };
    match api_cancel_setup_auth(
        &env,
        Arc::clone(&probe),
        &state.setup_auth,
        &name,
        session_id.as_deref(),
        confirmed,
    )
    .await
    {
        Ok(mut out) => {
            if let Some(ref mut rep) = out.setup {
                apply_remote_auth_hint(rep, remote_session);
            }
            state.read_cache.invalidate_plugin_setup();
            let _ = blocking(move || {
                emit_setup_updated(&store, &caller, &name, "auth_cancel");
                Ok(())
            })
            .await;
            state.plugin_host.notify_reconcile();
            no_store(json_ok(StatusCode::OK, out))
        }
        Err(err) => setup_err(err),
    }
}

pub(crate) async fn handle_delete_plugin_setup_auth(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<HttpSetupAuthCancelQuery>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tp_flag = tp.as_ref().is_some_and(|Extension(v)| v.0);
    let caller = match authorize_setup_auth_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    let body_req: HttpSetupAuthCancelBody =
        if body.len() <= MAX_SETUP_BODY_BYTES && body.iter().all(u8::is_ascii_whitespace) {
            HttpSetupAuthCancelBody::default()
        } else {
            match parse_bounded_json(&body, false) {
                Ok(v) => v,
                Err(e) => return setup_err(e),
            }
        };
    let confirmed = query.confirmed || body_req.confirmed;
    let session_id = query.session_id.or(body_req.session_id);
    let remote_session = is_remote_http_session(&headers, tp_flag);
    run_cancel_auth_op(&s, caller, name, session_id, confirmed, remote_session).await
}

pub(crate) async fn handle_post_plugin_setup_auth_cancel(
    State(s): State<AppState>,
    Path(name): Path<String>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tp_flag = tp.as_ref().is_some_and(|Extension(v)| v.0);
    let caller = match authorize_setup_auth_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    let req: HttpSetupAuthCancelBody = match parse_bounded_json(&body, false) {
        Ok(v) => v,
        Err(e) => return setup_err(e),
    };
    let remote_session = is_remote_http_session(&headers, tp_flag);
    run_cancel_auth_op(&s, caller, name, req.session_id, req.confirmed, remote_session).await
}

pub(crate) async fn handle_put_plugin_secret(
    State(s): State<AppState>,
    Path(name): Path<String>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match authorize_setup_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
    let req: HttpPutSecretBody = match parse_bounded_json(&body, true) {
        Ok(v) => v,
        Err(e) => return setup_err(e),
    };
    let ev_name = name.clone();
    run_setup_op(&s, caller, Some((ev_name, "secret_put")), move |env| {
        api_put_plugin_secret(env, &name, req)
    })
    .await
}

pub(crate) async fn handle_delete_plugin_secret(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<HttpDeleteSecretQuery>,
    tp: Option<Extension<TrustedProxy>>,
    ac: Option<Extension<AuthContext>>,
    headers: HeaderMap,
) -> Response {
    match authorize_setup_request(&s, &headers, true, tp, ac) {
        Ok(c) => {
            let ev_name = name.clone();
            run_setup_op(&s, c, Some((ev_name, "secret_delete")), move |env| {
                api_delete_plugin_secret(env, &name, query)
            })
            .await
        }
        Err(e) => setup_err(e),
    }
}
