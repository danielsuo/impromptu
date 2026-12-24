//! Thin human-only HTTP-to-`PluginHost` relay for platform-wide `plugin.toml [setup]` readiness,
//! `DoorClass::OneWay` binary install/uninstall recipes, and write-only scoped plugin secrets
//! (`GET /api/plugins/setup`, `POST /api/plugins/{name}/setup/{install,uninstall,verify}`,
//! `PUT|DELETE /api/plugins/{name}/secrets`). All domain logic lives in `impromptu_services`.

use crate::api_settings::{
    is_direct_human_caller, is_settings_request_tainted, resolve_settings_paths,
    verify_mutation_csrf,
};
use crate::auth::{resolve_http_caller, AuthContext, TrustedProxy};
use crate::server::{blocking, json_ok, AppState};
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use impromptu_core::plugin::PluginSpec;
use impromptu_core::redact::redact_secrets;
use impromptu_services::plugin_bridge::PluginRecord;
use impromptu_services::plugin_host::{PluginHost, PluginHostSetup};
use impromptu_services::plugin_setup::{
    api_delete_plugin_secret, api_install_plugin_binary, api_list_plugins_setup,
    api_put_plugin_secret, api_uninstall_plugin_binary, api_verify_plugin_setup,
    append_builtin_setup_entries, reconcile_setup_entries_with_overlay, HostRecipeExecutor,
    HostSetupProbe, HttpDeleteSecretQuery, HttpPutSecretBody, HttpSetupInstallBody,
    HttpSetupUninstallBody, HttpSetupVerifyBody, SetupApiEnv, SetupApiError, SetupVerifyOptions,
};
use impromptu_services::secrets::SecretStore;
use impromptu_store::{Caller, Store, TableQuery};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

const MAX_SETUP_BODY_BYTES: usize = 64 * 1024;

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
        SetupApiError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
    };
    no_store(json_ok(
        status,
        json!({ "ok": false, "code": code, "error": redact_secrets(err.message()) }),
    ))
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

async fn run_setup_op<T, F>(
    state: &AppState,
    caller: Caller,
    reconcile_on_ok: bool,
    op: F,
) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&SetupApiEnv<'_>) -> Result<T, SetupApiError> + Send + 'static,
{
    let host = Arc::clone(&state.plugin_host);
    let host_wake = Arc::clone(&state.plugin_host);
    let rt = resolve_setup_runtime(state);
    let store = state.active.borrow().store.clone();
    let (builtin_roots, cfg_path, user_cfg_path) = setup_discovery_paths(state);
    match blocking(move || {
        let entries = collect_setup_entries(
            &host,
            &store,
            &builtin_roots,
            cfg_path.as_deref(),
            user_cfg_path.as_deref(),
        );
        let env = SetupApiEnv {
            is_untrusted: false,
            plugins: &entries,
            secret_store: rt.secret_store.as_ref(),
            probe: rt.probe.as_ref(),
            executor: rt.executor.as_ref(),
            store: Some((&store, &caller)),
        };
        Ok(op(&env))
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

pub(crate) async fn handle_get_plugins_setup(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Response {
    match authorize_setup_request(&s, &headers, false, None, None) {
        Ok(c) => run_setup_op(&s, c, false, api_list_plugins_setup).await,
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
                state.plugin_host.notify_reconcile();
            }
            no_store(json_ok(StatusCode::OK, out))
        }
        Err(err) => setup_err(err),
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
    let caller = match authorize_setup_request(&s, &headers, true, tp, ac) {
        Ok(c) => c,
        Err(e) => return setup_err(e),
    };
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
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: rt.secret_store.as_ref(),
        probe: rt.probe.as_ref(),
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
    match api_verify_plugin_setup(&env, Arc::clone(&rt.probe), &name, req, &opts).await {
        Ok(out) => no_store(json_ok(StatusCode::OK, out)),
        Err(err) => setup_err(err),
    }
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
    run_setup_op(&s, caller, true, move |env| {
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
            run_setup_op(&s, c, true, move |env| {
                api_delete_plugin_secret(env, &name, query)
            })
            .await
        }
        Err(e) => setup_err(e),
    }
}
