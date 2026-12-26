//! Route-level `DomainRevTable` pre-query `304` adapters keeping `ui/src/api_*.rs` handlers
//! single-line and free of duplicated `DomainRevQuery` / `finalize_response_etag` plumbing.

use super::*;
use crate::flywheel_index::EncodedPayload;
use axum::body::Bytes;
use axum::response::IntoResponse;

/// Captured pre-query `DomainRevTable` ticket returned when a cached route must proceed to `200`.
pub(crate) struct PreparedRevResponse {
    table: Arc<DomainRevTable>,
    stamp: DomainRevStamp,
    redact_uris: bool,
}

impl PreparedRevResponse {
    pub(crate) fn pre_rev(&self) -> u64 {
        self.stamp.domain_rev
    }

    pub(crate) fn pre_schema_version(&self) -> u64 {
        self.stamp.schema_version
    }

    pub(crate) fn table(&self) -> &Arc<DomainRevTable> {
        &self.table
    }

    pub(crate) fn adopt_stamp(&mut self, stamp: DomainRevStamp) {
        self.stamp = stamp;
    }

    pub(crate) fn into_encoded_response(
        self,
        _cfg: &ServerConfig,
        req: (&Method, &HeaderMap, Option<&AuthContext>),
        payload: EncodedPayload,
    ) -> Response {
        let (method, headers, _) = req;
        let payload = if self.redact_uris {
            crate::config::redact_encoded_json_payload(payload)
        } else {
            payload
        };
        build_private_weak_etag_response(method, headers, self.stamp.etag, payload.raw, payload.gzip)
    }

    pub(crate) fn into_json_response(
        self,
        method: &Method,
        headers: &HeaderMap,
        body: &Value,
    ) -> Result<Response, ApiErr> {
        let raw = serde_json::to_vec(body).map_err(|e| format!("encode json: {e}"))?;
        Ok(build_private_weak_etag_response(
            method,
            headers,
            self.stamp.etag,
            Bytes::from(raw),
            None,
        ))
    }
}

struct RevTicket<'a> {
    domain: &'a str,
    extra_domains: Vec<&'static str>,
    params: Vec<(String, String)>,
    check_cfg: bool,
    fence_plugins: bool,
    fence_stalled_actors: bool,
}

async fn prepare_rev(
    state: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    ticket: RevTicket<'_>,
) -> Result<Result<PreparedRevResponse, Response>, ApiErr> {
    let (method, headers, auth) = req;
    let borrowed: Vec<(&str, &str)> = ticket
        .params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let spec = DomainRevQuery {
        domain: ticket.domain,
        extra_domains: &ticket.extra_domains,
        params: &borrowed,
        check_cfg: ticket.check_cfg,
        fence_plugins: ticket.fence_plugins,
        fence_stalled_actors: ticket.fence_stalled_actors,
        ..DomainRevQuery::simple(ticket.domain)
    };
    match precheck_domain_rev(state, target, method, headers, auth, &spec).await? {
        DomainRevCheck::NotModified(resp) => Ok(Err(resp)),
        DomainRevCheck::Proceed { table, stamp } => Ok(Ok(PreparedRevResponse {
            table,
            stamp,
            redact_uris: ticket.domain.starts_with("settings"),
        })),
    }
}

/// Pre-query `304` wrapper for `GET /api/channels` (preserving idempotent plugin-channel seeding).
pub(crate) async fn serve_channels_cached(
    st: &AppState,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    store_id: Option<&str>,
) -> Response {
    let (method, headers, auth) = req;
    let target = match resolve_target_store(st, store_id) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let mut prep = match prepare_rev(
        st,
        &target,
        req,
        RevTicket {
            domain: "channels",
            extra_domains: Vec::new(),
            params: Vec::new(),
            check_cfg: true,
            fence_plugins: true,
            fence_stalled_actors: false,
        },
    )
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(not_mod)) => return not_mod,
        Err(e) => return e.into_response(),
    };
    let (pre_rev, pre_sv) = (prep.pre_rev(), prep.pre_schema_version());
    let (cache, cfg, tbl) = (
        Arc::clone(&st.read_cache),
        st.cfg.clone(),
        Arc::clone(prep.table()),
    );
    let (hdrs_c, auth_c) = (headers.clone(), auth.cloned());
    let res = blocking(move || {
        if let Err(err) = cache.get_or_seed_plugin_registry(
            &target.store,
            &target.store_path,
            cfg.config_path.as_deref(),
            &cfg.plugin_roots,
            &cfg.builtin_plugin_roots,
            &cfg.embedded_plugin_assets,
        ) {
            eprintln!("[ui] sync_plugin_channels_to_store (/api/channels): {err}");
        }
        // Snapshot post-seed stamp strictly BEFORE `query_channels` so any concurrent write
        // during the read never poisons the response ETag.
        let post_seed_stamp = (tbl.core_rev(CoreDomain::Channels) != pre_rev
            || tbl.meta_snapshot().schema_version != pre_sv)
            .then(|| {
                let spec = DomainRevQuery {
                    domain: "channels",
                    check_cfg: true,
                    fence_plugins: true,
                    ..DomainRevQuery::simple("channels")
                };
                snapshot_domain_rev_stamp(&tbl, &cfg, &hdrs_c, auth_c.as_ref(), &spec)
            });
        let (status, val) = crate::api_feed::query_channels(&target.store)?;
        Ok((status, val, post_seed_stamp))
    })
    .await;
    match res {
        Ok((StatusCode::OK, val, post_seed_stamp)) => {
            if let Some(stamp) = post_seed_stamp {
                prep.adopt_stamp(stamp);
            }
            prep.into_json_response(method, headers, &val)
                .unwrap_or_else(IntoResponse::into_response)
        }
        Ok((status, val, _)) => json_ok(status, val),
        Err(e) => e.into_response(),
    }
}

/// Pre-query `304` wrapper for thread / paginated / source_view `GET /api/feed`.
pub(crate) async fn serve_feed_scoped<F>(
    st: &AppState,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    scope: (Option<&str>, Option<&str>, &str, Option<&str>),
    page: (Option<usize>, Option<i64>, Option<&str>, Option<&str>),
    f: F,
) -> Response
where
    F: FnOnce(&ServerConfig, &MountedStore) -> Result<(StatusCode, Value), ApiErr> + Send + 'static,
{
    let (method, headers, auth) = req;
    let (store_id, thread_root, channel, viewer) = scope;
    let domain_key = match thread_root {
        Some(root_id) => thread_domain(root_id),
        None => {
            let eff = match resolve_target_store(st, store_id) {
                Ok(t) => match ensure_rev_table_fresh(st, &t, false, false).await {
                    Ok(tbl) => tbl.resolve_effective_channel(channel),
                    Err(e) => return e.into_response(),
                },
                Err(e) => return e.into_response(),
            };
            feed_domain(&eff)
        }
    };
    let norm_ch = normalize_requested_channel(channel);
    let include_rm = thread_root.is_none()
        && page.1.is_none()
        && page.2.is_none()
        && !crate::auth::is_http_untrusted(headers);
    let lim_s = page.0.map(|n| n.to_string()).unwrap_or_default();
    let bts_s = page.1.map(|n| n.to_string()).unwrap_or_default();
    let qparams = [
        ("ch", norm_ch.as_str()),
        ("thread", thread_root.unwrap_or("")),
        ("sv", page.3.map(str::trim).unwrap_or("")),
        ("limit", lim_s.as_str()),
        ("bts", bts_s.as_str()),
        ("bid", page.2.map(str::trim).unwrap_or("")),
        ("rxv", viewer.unwrap_or("")),
        ("rm", if include_rm { "1" } else { "0" }),
    ];
    let vdoms_rm = [domain_key.as_str(), "channels"];
    let vdoms_plain = [domain_key.as_str()];
    let spec = DomainRevQuery {
        domain: &domain_key,
        viewer_domains: if include_rm && viewer.is_some() {
            &vdoms_rm
        } else {
            &vdoms_plain
        },
        params: &qparams,
        fence_channel_registry: thread_root.is_none(),
        ..DomainRevQuery::simple(&domain_key)
    };
    domain_rev_json(st, method, headers, auth, store_id, &spec, f)
        .await
        .into_response()
}

/// Pre-query `304` check for `GET /api/tasks` (when `is_list`) and `GET /api/tasks/summary`.
pub(crate) async fn precheck_tasks_cached(
    state: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    keys: (&[(String, String)], &impl serde::Serialize, Option<bool>),
) -> Result<Result<PreparedRevResponse, Response>, ApiErr> {
    let (query_pairs, viewer_key, fly_running) = keys;
    let q_ser = serde_json::to_string(query_pairs).unwrap_or_default();
    let v_ser = serde_json::to_string(viewer_key).unwrap_or_default();
    let (ep, extras, mut params, fence_stall) = match fly_running {
        Some(run) => (
            "list",
            Vec::new(),
            vec![("fly".to_string(), if run { "1" } else { "0" }.to_string())],
            true,
        ),
        None => ("summary", vec!["inbox", "waiting"], Vec::new(), true),
    };
    params.push(("ep".to_string(), ep.to_string()));
    params.push(("q".to_string(), q_ser));
    params.push(("vk".to_string(), v_ser));
    match prepare_rev(
        state,
        target,
        req,
        RevTicket {
            domain: "tasks",
            extra_domains: extras,
            params,
            check_cfg: true,
            fence_plugins: true,
            fence_stalled_actors: fence_stall,
        },
    )
    .await?
    {
        Ok(prep) => Ok(Ok(prep)),
        Err(resp) => {
            #[cfg(test)]
            crate::tasks_cache::record_prequery_fast_hit(&target.store_path);
            Ok(Err(resp))
        }
    }
}

/// Pre-query `304` wrapper for `GET /api/tasks/{id}`.
pub(crate) async fn serve_task_item_cached<F>(
    state: &AppState,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    scope: (Option<&str>, &str, &impl serde::Serialize),
    f: F,
) -> Result<Response, ApiErr>
where
    F: FnOnce(&ServerConfig, &MountedStore) -> Result<(StatusCode, Value), ApiErr> + Send + 'static,
{
    let (method, headers, auth) = req;
    let v_ser = serde_json::to_string(scope.2).unwrap_or_default();
    let qparams = [("ep", "get"), ("id", scope.1), ("vk", v_ser.as_str())];
    let spec = DomainRevQuery {
        domain: "tasks",
        params: &qparams,
        check_cfg: true,
        fence_plugins: true,
        ..DomainRevQuery::simple("tasks")
    };
    domain_rev_json(state, method, headers, auth, scope.0, &spec, f).await
}

/// Pre-query `304` check for `GET /api/plugins`.
pub(crate) async fn precheck_plugins_list(
    state: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    scope_filter: Option<&str>,
) -> Result<Result<PreparedRevResponse, Response>, ApiErr> {
    let lock_s = if state.plugin_host.lock_held() { "1" } else { "0" };
    let status_gen = (*state.plugin_host.subscribe_status().borrow()).to_string();
    let is_active = if target.store_id == state.active.borrow().store_id {
        "1"
    } else {
        "0"
    };
    let params = vec![
        ("scope".into(), scope_filter.unwrap_or("all").into()),
        ("active".into(), is_active.into()),
        ("lock".into(), lock_s.into()),
        ("sgen".into(), status_gen),
    ];
    prepare_rev(
        state,
        target,
        req,
        RevTicket {
            domain: "plugins",
            extra_domains: vec!["settings"],
            params,
            check_cfg: true,
            fence_plugins: false,
            fence_stalled_actors: false,
        },
    )
    .await
}

/// Pre-query `304` check for `GET /api/flywheel/health`.
pub(crate) async fn precheck_flywheel_health(
    state: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    detail_full: bool,
) -> Result<Result<String, Response>, ApiErr> {
    let (method, headers, auth) = req;
    let qparams = [("ep", "health"), ("detail", if detail_full { "full" } else { "slim" })];
    let spec = DomainRevQuery {
        domain: "flywheel",
        params: &qparams,
        check_cfg: true,
        fence_plugins: true,
        emit_now_ms: true,
        ..DomainRevQuery::simple("flywheel")
    };
    match precheck_domain_rev(state, target, method, headers, auth, &spec).await? {
        DomainRevCheck::NotModified(resp) => Ok(Err(resp)),
        DomainRevCheck::Proceed { stamp, .. } => Ok(Ok(stamp.etag)),
    }
}

pub(crate) type TasksViewerKey = (Vec<String>, Option<String>);
pub(crate) type TasksCachedKeys = (
    crate::tasks_cache::TasksEndpoint,
    Vec<(String, String)>,
    TasksViewerKey,
    Option<bool>,
);

/// Full pre-query `304` + cached `TasksReadCache` response flow for `/api/tasks` & `/api/tasks/summary`.
pub(crate) async fn serve_tasks_cached<B, Fut>(
    state: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    keys: TasksCachedKeys,
    build: B,
) -> Result<Response, ApiErr>
where
    B: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<crate::tasks_cache::TasksBuildResult, ApiErr>>
        + Send
        + 'static,
{
    let (endpoint, query, viewer, fly_opt) = keys;
    let prep = match precheck_tasks_cached(state, target, req, (&query, &viewer, fly_opt)).await? {
        Ok(p) => p,
        Err(not_mod) => return Ok(not_mod),
    };
    let cache_key = crate::tasks_cache::TasksCacheKey {
        store_path: target.store_path.clone(),
        store_id: target.store_id.clone(),
        endpoint,
        viewer,
        query,
    };
    let fly_run = fly_opt.unwrap_or(false);
    let (payload, _) = state
        .read_cache
        .tasks
        .get_or_build_scoped(
            cache_key,
            || crate::tasks_cache::TasksValidateInput {
                cfg: state.cfg.clone(),
                store: target.store.clone(),
                store_path: target.store_path.clone(),
                flywheel_running: fly_run,
            },
            build,
        )
        .await?;
    Ok(prep.into_encoded_response(&state.cfg, req, payload))
}

/// Full pre-query `304` + idempotent plugin-seed flow for `GET /api/plugins`.
pub(crate) async fn serve_plugins_cached(
    state: &AppState,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    store_id: Option<&str>,
    scope_filter: Option<String>,
) -> Result<Response, ApiErr> {
    let (method, headers, auth) = req;
    let target = resolve_target_store(state, store_id)?;
    let (lock_held, active_id) = (
        state.plugin_host.lock_held(),
        state.active.borrow().store_id.clone(),
    );
    let mut prep =
        match precheck_plugins_list(state, &target, req, scope_filter.as_deref()).await? {
            Ok(p) => p,
            Err(not_mod) => return Ok(not_mod),
        };
    let (pre_rev, pre_sv) = (prep.pre_rev(), prep.pre_schema_version());
    let (cfg_path, roots, builtin_roots) = (
        state.cfg.config_path.clone(),
        state.cfg.plugin_roots.clone(),
        state.cfg.builtin_plugin_roots.clone(),
    );
    let statuses = state.plugin_host.statuses();
    let include_store_inproc = scope_filter.as_deref() == Some("store");
    let tbl = Arc::clone(prep.table());
    let (cfg_c, hdrs_c, auth_c) = (state.cfg.clone(), headers.clone(), auth.cloned());
    let sc_c = scope_filter.clone();
    let st_gen = (*state.plugin_host.subscribe_status().borrow()).to_string();
    let (rows, graph, post_seed_stamp) = blocking(move || {
        let records = crate::plugins::seed_and_list_plugins_with_builtins(
            &target.store,
            cfg_path.as_deref(),
            &roots,
            &builtin_roots,
        )?;
        let merge_runtime = target.store_id == active_id;
        // Snapshot post-seed stamp strictly BEFORE `build_enriched_plugins_and_graph_with_store`.
        let post_seed_stamp = (tbl.core_rev(CoreDomain::Plugins) != pre_rev
            || tbl.meta_snapshot().schema_version != pre_sv)
            .then(|| {
                let qp = [
                    ("scope", sc_c.as_deref().unwrap_or("all")),
                    ("active", if merge_runtime { "1" } else { "0" }),
                    ("lock", if lock_held { "1" } else { "0" }),
                    ("sgen", st_gen.as_str()),
                ];
                let spec = DomainRevQuery {
                    domain: "plugins",
                    extra_domains: &["settings"],
                    params: &qp,
                    check_cfg: true,
                    ..DomainRevQuery::simple("plugins")
                };
                snapshot_domain_rev_stamp(&tbl, &cfg_c, &hdrs_c, auth_c.as_ref(), &spec)
            });
        let (rows, graph) = crate::plugin_graph::build_enriched_plugins_and_graph_with_store(
            Some(&target.store),
            &records,
            cfg_path.as_deref(),
            &statuses,
            lock_held,
            merge_runtime,
            include_store_inproc,
        );
        Ok((rows, graph, post_seed_stamp))
    })
    .await?;
    if let Some(stamp) = post_seed_stamp {
        prep.adopt_stamp(stamp);
    }
    let (rows, graph) = crate::api_ops::apply_plugins_scope_filter(rows, graph, scope_filter.as_deref());
    prep.into_json_response(
        method,
        headers,
        &serde_json::json!({ "ok": true, "plugins": rows, "graph": graph, "lock_held": lock_held }),
    )
}

/// Pre-query `304` wrapper for `GET /api/attachments`.
pub(crate) async fn serve_attachments_cached<F>(
    state: &AppState,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    scope: (Option<&str>, usize, &str),
    f: F,
) -> Result<Response, ApiErr>
where
    F: FnOnce(&ServerConfig, &MountedStore) -> Result<(StatusCode, Value), ApiErr> + Send + 'static,
{
    let (method, headers, auth) = req;
    let lim_s = scope.1.to_string();
    let qp = [("limit", lim_s.as_str()), ("owner", scope.2)];
    let spec = DomainRevQuery {
        domain: "attachments",
        viewer_domains: &["attachments"],
        params: &qp,
        check_blobs: true,
        ..DomainRevQuery::simple("attachments")
    };
    domain_rev_json(state, method, headers, auth, scope.0, &spec, f).await
}

/// Concise parameterized `domain_rev_json` helper for `tags`, `threads`, & `inbox`.
pub(crate) async fn serve_domain_params<F>(
    state: &AppState,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    route: (Option<&str>, &str, bool, bool),
    params: &[(&str, &str)],
    f: F,
) -> Result<Response, ApiErr>
where
    F: FnOnce(&ServerConfig, &MountedStore) -> Result<(StatusCode, Value), ApiErr> + Send + 'static,
{
    let (method, headers, auth) = req;
    let (store_id, domain, fence_plugins, check_blobs) = route;
    let spec = DomainRevQuery {
        domain,
        params,
        fence_plugins,
        check_blobs,
        ..DomainRevQuery::simple(domain)
    };
    domain_rev_json(state, method, headers, auth, store_id, &spec, f).await
}

fn hash_active_plugin_schemas(host: &impromptu_services::plugin_host::PluginHost) -> u64 {
    use std::hash::{Hash, Hasher};
    fn hash_json(v: &Value, h: &mut impl Hasher) {
        match v {
            Value::Null => 0u8.hash(h),
            Value::Bool(b) => (1u8, b).hash(h),
            Value::Number(n) => (2u8, n).hash(h),
            Value::String(s) => (3u8, s).hash(h),
            Value::Array(a) => {
                (4u8, a.len()).hash(h);
                for it in a {
                    hash_json(it, h);
                }
            }
            Value::Object(m) => {
                (5u8, m.len()).hash(h);
                for (k, val) in m {
                    k.hash(h);
                    hash_json(val, h);
                }
            }
        }
    }
    let mut schemas = host.config_schemas();
    schemas.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hh = std::collections::hash_map::DefaultHasher::new();
    schemas.len().hash(&mut hh);
    for (name, schema) in &schemas {
        name.hash(&mut hh);
        hash_json(schema, &mut hh);
    }
    hh.finish()
}

fn active_mounted_store(s: &AppState) -> MountedStore {
    let act = s.active.borrow().clone();
    MountedStore {
        store_id: act.store_id,
        store: act.store,
        store_path: act.store_path,
        is_primary: true,
    }
}

/// Computes a debounced (50ms when `config.toml` is unchanged; immediate on `config.toml` edits)
/// digest of the schema-determining disk inputs for `GET /api/settings?view=schema` (`allow_restart`,
/// `builtin_plugin_roots`, `plugin_roots`, `plugin_roots` entries in `config.toml`, and every
/// `<root>/plugin.toml` / `<root>/*/plugin.toml` `lstat` stamp) so value-only `PATCH /api/settings`
/// leaves the digest invariant while `plugin_roots` or manifest edits rotate it immediately.
fn settings_schema_roots_digest(cfg: &ServerConfig) -> u64 {
    use crate::services::{path_lstat_stamp, PathMetaStamp};
    use std::collections::{BTreeSet, HashMap};
    use std::hash::{Hash, Hasher};
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type SchemaRootsKey = (Option<PathBuf>, bool, Vec<PathBuf>, Vec<PathBuf>);
    struct SchemaRootsMemo {
        cfg_stamp: Option<PathMetaStamp>,
        bundle_stamp: Option<PathMetaStamp>,
        checked_at: Instant,
        digest: u64,
    }
    static MEMO: OnceLock<Mutex<HashMap<SchemaRootsKey, SchemaRootsMemo>>> = OnceLock::new();

    let paths = crate::api_settings::resolve_settings_paths(cfg);
    let cfg_stamp = paths.user_path.as_deref().and_then(path_lstat_stamp);
    let bundle_stamp = paths.bundle_path.as_deref().and_then(path_lstat_stamp);
    let memo_key = (
        paths.user_path.clone(),
        cfg.allow_restart,
        cfg.builtin_plugin_roots.clone(),
        cfg.plugin_roots.clone(),
    );
    let now = Instant::now();
    let cache = MEMO.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(hit) = g.get(&memo_key) {
            if hit.cfg_stamp == cfg_stamp
                && hit.bundle_stamp == bundle_stamp
                && now.saturating_duration_since(hit.checked_at) < Duration::from_millis(50)
            {
                return hit.digest;
            }
        }
    }

    let eff = paths
        .user_path
        .as_deref()
        .filter(|_| cfg_stamp.is_some())
        .or(paths.bundle_path.as_deref());
    let mut roots: BTreeSet<PathBuf> = cfg
        .builtin_plugin_roots
        .iter()
        .chain(cfg.plugin_roots.iter())
        .cloned()
        .collect();
    if let Ok(extra) = crate::load_plugin_roots(eff) {
        roots.extend(extra);
    }
    for p in [paths.user_path.as_deref(), paths.bundle_path.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(sd) = p.parent().map(|d| d.join("stacks")).filter(|d| d.exists()) {
            roots.insert(sd);
        }
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    cfg.allow_restart.hash(&mut h);
    bundle_stamp.hash(&mut h);
    for root in &roots {
        root.hash(&mut h);
        let direct = root.join("plugin.toml");
        if direct.is_file() {
            path_lstat_stamp(&direct).hash(&mut h);
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(root) {
            let mut kids: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path().join("plugin.toml"))
                .filter(|p| p.is_file())
                .collect();
            kids.sort();
            for mf in kids {
                mf.hash(&mut h);
                path_lstat_stamp(&mf).hash(&mut h);
            }
        }
    }
    let digest = h.finish();
    if let Ok(mut g) = cache.lock() {
        if g.len() >= 64 && !g.contains_key(&memo_key) {
            g.clear();
        }
        g.insert(
            memo_key,
            SchemaRootsMemo {
                cfg_stamp,
                bundle_stamp,
                checked_at: now,
                digest,
            },
        );
    }
    digest
}

/// Pre-query `304` check for `GET /api/settings` (`All`, `Values`, `Raw`, `Schema` views).
pub(crate) async fn precheck_settings_view(
    s: &AppState,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    view_name: &str,
) -> Result<Result<PreparedRevResponse, Response>, ApiErr> {
    let target = active_mounted_store(s);
    if view_name == "schema" {
        let params = vec![
            ("view".into(), "schema".into()),
            ("hh".into(), hash_active_plugin_schemas(&s.plugin_host).to_string()),
            ("rh".into(), settings_schema_roots_digest(&s.cfg).to_string()),
        ];
        return prepare_rev(
            s,
            &target,
            req,
            RevTicket {
                domain: "settings:schema",
                extra_domains: Vec::new(),
                params,
                check_cfg: false,
                fence_plugins: false,
                fence_stalled_actors: false,
            },
        )
        .await;
    }
    let params = vec![
        ("view".into(), view_name.into()),
        ("rgen".into(), s.settings_state.generation().to_string()),
        ("sep".into(), s.read_cache.settings_epoch().to_string()),
        ("hh".into(), hash_active_plugin_schemas(&s.plugin_host).to_string()),
    ];
    prepare_rev(
        s,
        &target,
        req,
        RevTicket {
            domain: "settings",
            extra_domains: Vec::new(),
            params,
            check_cfg: true,
            fence_plugins: true,
            fence_stalled_actors: false,
        },
    )
    .await
}

/// Paired `(active_fence, target_fence)` for plugin relay config caches (`views_rpc`, `diff_rpc`).
pub(crate) type RelayPluginFence = ((usize, u64, u64, u64), (usize, u64, u64, u64));

/// Returns `Some((active, target))` when both stores' [`DomainRevTable`]s are in-memory fresh
/// (`0` SQLite queries, `0` `blocking` spawns), rotating on any `plugins`, `settings`/`config.toml`,
/// or `ddl_reset_gen` change while staying constant across unrelated heartbeat/task/message writes.
pub(crate) fn fresh_relay_plugin_fence(
    s: &AppState,
    target: &MountedStore,
) -> Option<RelayPluginFence> {
    let (act_id, act_path) = {
        let act = s.active.borrow();
        (act.store_id.clone(), act.store_path.clone())
    };
    let act_tbl = s.rev_hub.get_or_register(&act_id, &act_path);
    if !act_tbl.is_in_memory_fresh(false, true) {
        return None;
    }
    let af = act_tbl.plugin_cfg_fence();
    if act_id == target.store_id && act_path == target.store_path {
        return Some((af, af));
    }
    let tgt_tbl = s.rev_hub.get_or_register(&target.store_id, &target.store_path);
    tgt_tbl
        .is_in_memory_fresh(false, true)
        .then(|| (af, tgt_tbl.plugin_cfg_fence()))
}

/// Returns `true` when `raw` is a content-addressed 64-hex (or `sha256:<64-hex>`) snapshot hash.
pub(crate) fn is_pinned_diff_hash(raw: &str) -> bool {
    let hex = raw.strip_prefix("sha256:").unwrap_or(raw);
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn has_wildcard_if_none_match(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| s.split(',').any(|p| p.trim() == "*"))
}

fn stamp_diff_security_headers(resp: &mut Response, sandbox_csp: bool) {
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if sandbox_csp {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox"),
        );
    }
}

/// Pre-query `O(1)` `304` check for Store-backed `GET /api/diff/*` endpoints (`review`, `progress`,
/// `patch:*` snapshots, and `snapshot_hash`-pinned `snapshot`/`file`/`tour`). Never short-circuits
/// bare `If-None-Match: *` so nonexistent refs/snapshots continue to return `404`.
pub(crate) async fn precheck_diff_store_get(
    s: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    include_waiting: bool,
    params: &[(&str, &str)],
) -> Result<Result<DomainRevStamp, Response>, ApiErr> {
    let (method, headers, auth) = req;
    let extra: &[&str] = if include_waiting { &["waiting"] } else { &[] };
    let spec = DomainRevQuery {
        domain: "diff",
        extra_domains: extra,
        params,
        check_cfg: true,
        fence_plugins: true,
        ..DomainRevQuery::simple("diff")
    };
    if has_wildcard_if_none_match(headers) {
        let tbl = ensure_rev_table_fresh(s, target, false, true).await?;
        return Ok(Ok(snapshot_domain_rev_stamp(&tbl, &s.cfg, headers, auth, &spec)));
    }
    match precheck_domain_rev(s, target, method, headers, auth, &spec).await? {
        DomainRevCheck::NotModified(mut resp) => {
            stamp_diff_security_headers(&mut resp, false);
            Ok(Err(resp))
        }
        DomainRevCheck::Proceed { stamp, .. } => Ok(Ok(stamp)),
    }
}

/// Builds a canonical 6-part `W/"diff:<uid>:<viewer>:<drev>:<vrev>:<qhash>"` response (either from
/// a pre-query `pre_stamp` or post-fetch with payload digest folded into `qhash` for unpinned live
/// VCS / external review reads so off-Store mutations never serve stale `304`).
pub(crate) async fn finish_diff_etag_resp(
    s: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    pre_stamp: Option<DomainRevStamp>,
    meta: (bool, bool, &[&str], Vec<u8>),
) -> Result<Response, ApiErr> {
    use sha2::{Digest, Sha256};
    let (method, headers, auth) = req;
    let (include_waiting, sandbox_csp, extra_parts, enc) = meta;
    let etag = match pre_stamp {
        Some(st) => st.etag,
        None => {
            let tbl = ensure_rev_table_fresh(s, target, false, true).await?;
            let mut h = Sha256::new();
            for p in extra_parts {
                h.update((p.len() as u64).to_le_bytes());
                h.update(p.as_bytes());
            }
            h.update((enc.len() as u64).to_le_bytes());
            h.update(&enc);
            let digest = hex::encode(&h.finalize()[..16]);
            let extra: &[&str] = if include_waiting { &["waiting"] } else { &[] };
            let qp = [("d", digest.as_str())];
            let spec = DomainRevQuery {
                domain: "diff",
                extra_domains: extra,
                params: &qp,
                check_cfg: true,
                fence_plugins: true,
                ..DomainRevQuery::simple("diff")
            };
            snapshot_domain_rev_stamp(&tbl, &s.cfg, headers, auth, &spec).etag
        }
    };
    let mut resp = build_private_weak_etag_response(method, headers, etag, Bytes::from(enc), None);
    stamp_diff_security_headers(&mut resp, sandbox_csp);
    Ok(resp)
}
