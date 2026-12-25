//! Thin, OSS-pure HTTP-to-OOP `PluginHost` relay for Diff Mode (`/api/diff/*`).
//!
//! Discovers enabled `diff` and `[contracts]` `diff_provider = 1` / `review_provider = 1` plugins
//! via `*/describe`, enforcing auth, device scope, multistore scoping, caller propagation,
//! `client_op_id` idempotency, safe `<= 2 MiB` file/blob payloads (no unsandboxed inline SVG), and
//! wait projection solely via [`crate::api::with_waiting_on_json`].

use crate::api::with_waiting_on_json;
use crate::api_ops::{
    bounded_op_outcome, existing_reserved_op_pair, extract_client_op_id, idempotency_mismatch_pair,
    InflightOpGuard,
};
use crate::attachments::is_builtin_plugin_launchable;
use crate::auth::{is_http_untrusted, resolve_http_caller, AuthContext};
use crate::blobs::store_blob_bytes_as;
use crate::device_auth::DeviceScope;
use crate::multistore::{
    extract_and_strip_store_id, extract_store_id_param, resolve_target_store, MountedStore,
};
use crate::plugins::{
    disabled_plugin_names_from_records, load_spec_for_entry, read_plugins_table_stamp,
    seed_and_list_plugins_with_builtins,
};
use crate::server::{blocking, json_ok, parse_req_json, ApiErr, AppState};
use crate::services::{
    config_content_stamp, db_file_stamp, hash_plugin_registry_paths, ConfigFileStamp, DbFileStamp,
};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use impromptu_core::config::opt_trimmed;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::exec::apply_host_config_and_groups_with_overlay;
use impromptu_core::plugin::{
    is_valid_plugin_ident, HostContext, PluginSpec, CORE_PLUGIN_RPC_VERSION, METHOD_TOOLS_CALL,
};
use impromptu_services::blobs::{
    get_blob_from_store, is_safe_inline_image, sanitize_filename, validate_blob_id,
};
use impromptu_services::plugin_bridge::{list_plugins, PluginRecord};
use impromptu_services::plugin_host::PluginRunState;
use impromptu_store::{
    sha256_hex_json, Caller, CommitError, NodeQuery, OpCompletion, OpReserveResult, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

const DIFF_PLUGIN: &str = "diff";
const WORKSPACE_PLUGIN: &str = "workspace";
const CONTRACT_DIFF: &str = "diff_provider";
const CONTRACT_REVIEW: &str = "review_provider";
const SCHEMA_V1: u64 = 1;
const MAX_CHANGE_REF_LEN: usize = 320;
const MAX_WORKSPACE_ID_LEN: usize = 64;
const MAX_INLINE_BLOB_BYTES: usize = 2 * 1024 * 1024;
const MAX_BODY_LIMIT: usize = MAX_INLINE_BLOB_BYTES + 1024 * 1024;
const MAX_CONTEXT_LINES: u32 = 5_000;
const MAX_BLAME_LINES: u32 = 500;
const MIN_TIMEOUT_MS: u64 = 100;
const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const DESCRIBE_TIMEOUT: Duration = Duration::from_secs(10);
const DESCRIBE_CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_DESCRIBE_CACHE: usize = 128;
const MAX_CATALOG_CACHE: usize = 64;
const MAX_DEDUPE_LOCKS: usize = 256;
const TIMEOUT_KEYS: &[&str] = &["diff_timeout_ms", "command_timeout_ms", "timeout_ms"];
const RESERVED_SCHEMES: &[&str] = &["git", "ws", "jj", "patch", "forge", "github", "review"];
const TAG_DIFF_COMMENT: &str = "diff_comment";
const TAG_DIFF_REVIEW: &str = "diff_review";
const TAG_TASK: &str = "task";
const ID_PREFIX_REVIEW: &str = "drev:";
const ID_PREFIX_BLOB: &str = "blob:";

/// Registers all `/api/diff/*` HTTP relay routes.
pub(crate) fn diff_routes() -> Router<AppState> {
    let lim = || DefaultBodyLimit::max(MAX_BODY_LIMIT);
    Router::new()
        .route("/api/diff/changes", get(handle_get_changes))
        .route("/api/diff/snapshot", get(handle_get_snapshot).post(handle_post_snapshot).layer(lim()))
        .route("/api/diff/file", get(handle_get_file))
        .route("/api/diff/tour", get(handle_get_tour).post(handle_post_tour).layer(lim()))
        .route("/api/diff/review", get(handle_get_review))
        .route("/api/diff/sync", post(handle_post_sync).layer(lim()))
        .route("/api/diff/progress", get(handle_get_progress).post(handle_post_progress))
        .route("/api/diff/reviews", post(handle_post_reviews).layer(lim()))
        .route("/api/diff/comments/{id}/reply", post(handle_post_reply))
        .route("/api/diff/comments/{id}/addressed", post(handle_post_addressed))
        .route("/api/diff/comments/{id}/resolve", post(handle_post_resolve))
}

/// Returns `true` when `rec` declares `[contracts] diff_provider = 1` or `review_provider = 1`.
pub(crate) fn plugin_record_declares_diff_contract(
    rec: &PluginRecord,
    cfg_path: Option<&Path>,
) -> bool {
    is_valid_plugin_ident(&rec.name)
        && load_spec_for_entry(&rec.name, &rec.path, &rec.source, cfg_path)
            .is_ok_and(|sp| has_contract(&sp, CONTRACT_DIFF) || has_contract(&sp, CONTRACT_REVIEW))
}

fn has_contract(spec: &PluginSpec, name: &str) -> bool {
    spec.contracts.get(name).copied() == Some(CORE_PLUGIN_RPC_VERSION)
}
fn internal_err(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg.into())
}
fn bad_gw(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::BAD_GATEWAY, msg.into())
}
fn forbidden(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::FORBIDDEN, msg.into())
}
fn too_large(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::PAYLOAD_TOO_LARGE, msg.into())
}
fn disabled_resp() -> Response {
    json_ok(
        StatusCode::NOT_FOUND,
        json!({ "ok": false, "code": "disabled", "disabled": true, "error": "diff plugin is disabled" }),
    )
}
fn put_opt<T: Serialize>(m: &mut Map<String, Value>, k: &str, v: Option<T>) {
    if let Some(val) = v {
        m.insert(k.into(), json!(val));
    }
}
fn q_str(q: &HashMap<String, String>, k: &str) -> Option<String> {
    opt_trimmed(q.get(k).map(String::as_str))
}
fn q_req(q: &HashMap<String, String>, k: &str) -> Result<String, ApiErr> {
    q_str(q, k).ok_or_else(|| ApiErr::bad(format!("missing required '{k}' parameter")))
}
fn q_bool(q: &HashMap<String, String>, k: &str) -> Result<Option<bool>, ApiErr> {
    match q_str(q, k).as_deref() {
        None => Ok(None),
        Some("true" | "1") => Ok(Some(true)),
        Some("false" | "0") => Ok(Some(false)),
        Some(raw) => Err(ApiErr::bad(format!("invalid boolean '{k}': '{raw}'"))),
    }
}
fn q_usize(q: &HashMap<String, String>, k: &str) -> Result<Option<usize>, ApiErr> {
    q_str(q, k).map(|r| r.parse().map_err(|_| ApiErr::bad(format!("invalid {k} '{r}'")))).transpose()
}
fn q_u32(q: &HashMap<String, String>, k: &str) -> Result<u32, ApiErr> {
    let r = q_req(q, k)?;
    r.parse().map_err(|_| ApiErr::bad(format!("invalid {k} '{r}'")))
}
fn canonical_or_clean(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

// --- Auth, device scope, multistore & request context ---

struct DiffCaller {
    caller: Caller,
    read_only: bool,
}

fn resolve_diff_caller(
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
    write: bool,
) -> Result<DiffCaller, ApiErr> {
    if is_http_untrusted(headers) {
        return Err(forbidden("permission denied: untrusted provenance cannot access /api/diff"));
    }
    let mut read_only = false;
    if let Some(AuthContext::Device(dev)) = auth_ctx {
        let is_owner = dev.has_scope(DeviceScope::Owner);
        if write && !is_owner {
            return Err(forbidden(format!(
                "permission denied: device principal '{}' lacks owner scope for diff mutation",
                dev.principal
            )));
        }
        if !is_owner && !dev.has_scope(DeviceScope::ReadOnly) {
            return Err(forbidden(format!(
                "permission denied: device principal '{}' lacks read scope for diff access",
                dev.principal
            )));
        }
        read_only = !is_owner;
    }
    let caller = resolve_http_caller(headers)?;
    if let Some(AuthContext::Device(dev)) = auth_ctx {
        if caller.is_human() && !impromptu_store::is_human_principal(&dev.principal) {
            return Err(forbidden(format!(
                "permission denied: device principal '{}' cannot act as human caller '{}'",
                dev.principal, caller.principal
            )));
        }
    }
    Ok(DiffCaller { caller, read_only })
}

fn resolve_diff_store(
    s: &AppState,
    q: &HashMap<String, String>,
    body: Option<&mut Value>,
) -> Result<MountedStore, ApiErr> {
    if q.contains_key("store")
        || body.as_ref().is_some_and(|v| v.as_object().is_some_and(|m| m.contains_key("store")))
    {
        return Err(ApiErr::bad("use 'store_id' to select a mounted store"));
    }
    let sid = match body {
        Some(v) => extract_and_strip_store_id(q, v)?,
        None => extract_store_id_param(q, None)?,
    };
    resolve_target_store(s, sid.as_deref())
}

struct ReqCtx<'a> {
    s: &'a AppState,
    dc: DiffCaller,
    target: MountedStore,
    cat: DiffCatalog,
    store_arg: Option<String>,
}

impl<'a> ReqCtx<'a> {
    async fn finish(
        s: &'a AppState,
        dc: DiffCaller,
        q: &HashMap<String, String>,
        body: Option<&mut Value>,
    ) -> Result<Option<Self>, ApiErr> {
        let target = resolve_diff_store(s, q, body)?;
        let Some(cat) = load_diff_catalog(s, &target).await? else { return Ok(None) };
        let same_startup = cat.diff_cfg.store_id.is_none()
            && (target.store_path == s.cfg.store_path
                || canonical_or_clean(&target.store_path) == canonical_or_clean(&s.cfg.store_path));
        let store_arg = (!same_startup).then(|| target.store_path.to_string_lossy().into_owned());
        Ok(Some(Self { s, dc, target, cat, store_arg }))
    }

    async fn open_read(
        s: &'a AppState,
        headers: &HeaderMap,
        auth: Option<&Extension<AuthContext>>,
        q: &HashMap<String, String>,
    ) -> Result<Option<Self>, ApiErr> {
        let dc = resolve_diff_caller(headers, auth.map(|e| &e.0), false)?;
        Self::finish(s, dc, q, None).await
    }

    async fn open_write(
        s: &'a AppState,
        headers: &HeaderMap,
        auth: Option<&Extension<AuthContext>>,
        q: &HashMap<String, String>,
        bytes: &[u8],
        label: &str,
    ) -> Result<Option<(Self, Value)>, ApiErr> {
        let dc = resolve_diff_caller(headers, auth.map(|e| &e.0), true)?;
        let mut body: Value = parse_req_json(bytes, label)?;
        Ok(Self::finish(s, dc, q, Some(&mut body)).await?.map(|ctx| (ctx, body)))
    }

    fn store_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        put_opt(&mut m, "store", self.store_arg.as_deref());
        m
    }

    fn set_store(&self, m: &mut Map<String, Value>) {
        m.remove("store");
        put_opt(m, "store", self.store_arg.as_deref());
    }

    async fn diff(&self, method: &str, tool: &str, params: Value) -> Result<Value, ApiErr> {
        call_diff_as(self.s, method, tool, params, &self.dc.caller, self.cat.diff_timeout).await
    }

    async fn rpc(&self, prov: &ProviderEntry, method: &str, params: Value) -> Result<Value, ApiErr> {
        call_plugin_rpc(self.s, &prov.plugin, method, params, prov.timeout).await
    }

    async fn read_review(&self, change_ref: &str) -> Result<Value, ApiErr> {
        let mut p = self.store_map();
        p.insert("change_ref".into(), json!(change_ref));
        self.diff("diff/review", "diff_review", Value::Object(p)).await
    }
}

// --- Config, timeouts, declarative discovery & `*/describe` routing ---

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct DiffRelayConfig {
    provider_priority: Vec<String>,
    store_id: Option<String>,
    command_timeout_ms: Option<u64>,
    allow_agent_self_task_spawn: bool,
}

#[derive(Debug, Clone)]
struct CandidatePlugin {
    name: String,
    timeout: Duration,
    is_diff: bool,
    is_review: bool,
}

#[derive(Debug, Clone)]
struct DiffCatalog {
    diff_cfg: DiffRelayConfig,
    diff_timeout: Duration,
    workspace_timeout: Option<Duration>,
    candidates: Vec<CandidatePlugin>,
    target_store_uid: Option<String>,
}

#[derive(Debug, Clone)]
struct ProviderEntry {
    plugin: String,
    id: String,
    schemes: Vec<String>,
    caps: Map<String, Value>,
    raw: Value,
    timeout: Duration,
    builtin_diff: bool,
}

impl ProviderEntry {
    fn has_cap(&self, name: &str) -> bool {
        self.caps.get(name).and_then(Value::as_bool) == Some(true)
    }
}

struct ProviderTable {
    entries: Vec<ProviderEntry>,
    routes: BTreeMap<String, ProviderEntry>,
}

fn parse_diff_relay_config(spec: &PluginSpec) -> Result<DiffRelayConfig, ApiErr> {
    let raw = spec
        .group_configs
        .get(&spec.name)
        .map(|g| &g.config)
        .filter(|v| !v.is_null() && !v.as_object().is_some_and(Map::is_empty))
        .unwrap_or(&spec.config);
    if raw.is_null() {
        return Ok(DiffRelayConfig::default());
    }
    let mut cfg: DiffRelayConfig = serde_json::from_value(raw.clone())
        .map_err(|e| internal_err(format!("invalid [plugins.diff] config: {e}")))?;
    cfg.store_id = cfg.store_id.as_deref().and_then(|s| opt_trimmed(Some(s)));
    for p in &cfg.provider_priority {
        if p.trim().is_empty() || p.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(internal_err(format!("invalid [plugins.diff].provider_priority '{p}'")));
        }
    }
    if let Some(ms) = cfg.command_timeout_ms {
        if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&ms) {
            return Err(internal_err(format!(
                "invalid [plugins.diff].command_timeout_ms {ms}: expected {MIN_TIMEOUT_MS}..={MAX_TIMEOUT_MS}"
            )));
        }
    }
    Ok(cfg)
}

fn read_timeout_key(obj: &Map<String, Value>, key: &str, plugin: &str) -> Result<Option<u64>, ApiErr> {
    let Some(v) = obj.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    v.as_u64()
        .map(Some)
        .ok_or_else(|| internal_err(format!("invalid [plugins.{plugin}].{key}: expected integer")))
}

fn resolve_plugin_rpc_timeout(
    spec: &PluginSpec,
    diff_configured_ms: Option<u64>,
) -> Result<Duration, ApiErr> {
    let mut cfg_vals: BTreeMap<&str, u64> = BTreeMap::new();
    let cfg_objs = spec
        .config
        .as_object()
        .into_iter()
        .chain(spec.group_configs.values().filter(|g| g.enabled).filter_map(|g| g.config.as_object()));
    for obj in cfg_objs {
        for &k in std::iter::once(&"rpc_timeout_ms").chain(TIMEOUT_KEYS.iter()) {
            if let Some(ms) = read_timeout_key(obj, k, &spec.name)? {
                cfg_vals.entry(k).and_modify(|c| *c = (*c).max(ms)).or_insert(ms);
            }
        }
    }
    let mut schema_vals: BTreeMap<&str, u64> = BTreeMap::new();
    let schemas = spec
        .config_schema
        .iter()
        .chain(spec.groups.iter().filter_map(|g| g.config_schema.as_ref()));
    for sc in schemas {
        let Some(props) = sc.get("properties").and_then(Value::as_object) else { continue };
        for &k in std::iter::once(&"rpc_timeout_ms").chain(TIMEOUT_KEYS.iter()) {
            if let Some(ms) = props.get(k).and_then(|p| p.get("default")).and_then(Value::as_u64) {
                schema_vals.entry(k).and_modify(|c| *c = (*c).max(ms)).or_insert(ms);
            }
        }
    }
    let chosen = if let Some(&ms) = cfg_vals.get("rpc_timeout_ms") {
        ms
    } else if !cfg_vals.is_empty() {
        TIMEOUT_KEYS
            .iter()
            .filter_map(|k| cfg_vals.get(k).or_else(|| schema_vals.get(k)).copied())
            .max()
            .unwrap_or(DEFAULT_TIMEOUT_MS)
    } else {
        schema_vals
            .values()
            .copied()
            .chain(spec.tools.iter().filter_map(|t| t.timeout_ms))
            .chain(diff_configured_ms)
            .max()
            .unwrap_or(DEFAULT_TIMEOUT_MS)
    };
    Ok(Duration::from_millis(chosen.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CatalogKey {
    boot_id: String,
    active_path: PathBuf,
    target_path: PathBuf,
    cfg_path: Option<PathBuf>,
    user_overlay: Option<PathBuf>,
    roots: Vec<PathBuf>,
    builtins: Vec<PathBuf>,
}

struct StorePluginsStamp {
    db: Mutex<DbFileStamp>,
    uid: String,
    table: (bool, u64),
}

impl StorePluginsStamp {
    fn capture(store: &Store, db: DbFileStamp) -> Option<Self> {
        let uid = store.sync_meta().ok()?.store_uid;
        let table = read_plugins_table_stamp(store).ok().filter(|(present, _)| *present)?;
        Some(Self { db: Mutex::new(db), uid, table })
    }

    fn matches(&self, store: &Store, path: &Path) -> bool {
        let cur_db = db_file_stamp(path);
        let prev_db = *lock_or_recover(&self.db);
        if cur_db.is_some() && cur_db == prev_db {
            return true;
        }
        if store.sync_meta().ok().as_ref().map(|m| m.store_uid.as_str()) != Some(self.uid.as_str())
            || read_plugins_table_stamp(store).ok() != Some(self.table)
        {
            return false;
        }
        if cur_db.is_some() {
            let mut g = lock_or_recover(&self.db);
            if *g == prev_db {
                *g = cur_db;
            }
        }
        true
    }
}

struct CatalogCacheEntry {
    cfg_stamp: ConfigFileStamp,
    overlay_stamp: Option<ConfigFileStamp>,
    rev_fence: Option<crate::rev_table::RelayPluginFence>,
    active: StorePluginsStamp,
    target: Option<StorePluginsStamp>,
    watch_paths: Vec<PathBuf>,
    watch_hash: u64,
    active_manifests: Vec<(PathBuf, ConfigFileStamp)>,
    missing_diff: bool,
    catalog: Option<DiffCatalog>,
}

static CATALOG_CACHE: OnceLock<Mutex<HashMap<CatalogKey, Arc<CatalogCacheEntry>>>> = OnceLock::new();
#[cfg(test)]
static CATALOG_BUILDS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn plugin_manifest_path(raw: &str) -> Option<PathBuf> {
    let p = PathBuf::from(opt_trimmed(Some(raw))?);
    Some(if p.file_name().and_then(|n| n.to_str()) == Some("plugin.toml") { p } else { p.join("plugin.toml") })
}

fn push_plugin_watch(paths: &mut Vec<PathBuf>, raw: &str) {
    let Some(mp) = plugin_manifest_path(raw) else { return };
    if let Some(parent) = mp.parent().filter(|p| !p.as_os_str().is_empty()) { paths.push(parent.to_path_buf()); }
    paths.push(mp);
}

struct CatalogLoadInput {
    key: CatalogKey,
    active_store: Store,
    target_store: Store,
    rev_fence: Option<crate::rev_table::RelayPluginFence>,
    cold: bool,
}

fn load_diff_catalog_sync(inp: CatalogLoadInput) -> Result<Option<DiffCatalog>, ApiErr> {
    let CatalogLoadInput { key, active_store, target_store, rev_fence, cold } = inp;
    let same_store = key.target_path == key.active_path;
    let cp = key.cfg_path.as_deref();
    let cfg_stamp = config_content_stamp(cp);
    let overlay_stamp = key.user_overlay.as_deref().map(|p| config_content_stamp(Some(p)));
    let cache = CATALOG_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(entry) = lock_or_recover(cache).get(&key).cloned() {
        if !(cold && entry.missing_diff)
            && entry.cfg_stamp == cfg_stamp
            && entry.overlay_stamp == overlay_stamp
            && entry.active.matches(&active_store, &key.active_path)
            && (if same_store { entry.target.is_none() } else { entry.target.as_ref().is_some_and(|t| t.matches(&target_store, &key.target_path)) })
            && hash_plugin_registry_paths(&entry.watch_paths) == entry.watch_hash
            && entry.active_manifests.iter().all(|(p, st)| config_content_stamp(Some(p)) == *st)
        {
            return Ok(entry.catalog.clone());
        }
    }

    #[cfg(test)]
    {
        let builds = CATALOG_BUILDS.get_or_init(|| Mutex::new(HashMap::new()));
        *lock_or_recover(builds).entry(key.boot_id.clone()).or_insert(0) += 1;
    }

    let host_ctx = HostContext { config_path: key.cfg_path.clone(), ..Default::default() };
    let (empty_cfg, empty_grp) = (BTreeMap::new(), BTreeMap::new());
    let hydrate = |spec: &mut PluginSpec| -> Result<(), ApiErr> {
        apply_host_config_and_groups_with_overlay(
            std::slice::from_mut(spec),
            &host_ctx,
            key.user_overlay.as_deref(),
            &empty_cfg,
            &empty_grp,
        );
        match spec.group_config_error.as_deref() {
            Some(err) => Err(internal_err(format!("invalid [plugins.{}] config: {err}", spec.name))),
            None => Ok(()),
        }
    };
    let active_db = db_file_stamp(&key.active_path);
    let mut active_stamp = StorePluginsStamp::capture(&active_store, active_db);
    let mut records = list_plugins(&active_store).map_err(ApiErr::from)?;
    let mut missing_diff = !records.iter().any(|r| r.name == DIFF_PLUGIN);
    if (records.is_empty() || (cold && missing_diff))
        && (!key.roots.is_empty() || !key.builtins.is_empty() || cp.is_some())
    {
        records = seed_and_list_plugins_with_builtins(&active_store, cp, &key.roots, &key.builtins)
            .map_err(ApiErr::from)?;
        missing_diff = !records.iter().any(|r| r.name == DIFF_PLUGIN);
        active_stamp = None;
    }
    let active_stamp = active_stamp.or_else(|| StorePluginsStamp::capture(&active_store, active_db));
    let (target_stamp, target_records) = if same_store {
        (None, Vec::new())
    } else {
        let target_db = db_file_stamp(&key.target_path);
        let pre_ts = StorePluginsStamp::capture(&target_store, target_db);
        let trecs = list_plugins(&target_store).map_err(ApiErr::from)?;
        (pre_ts.or_else(|| StorePluginsStamp::capture(&target_store, target_db)), trecs)
    };
    let mut watch_paths = Vec::new();
    for row in records.iter().chain(target_records.iter()) {
        if !row.removed && (row.enabled || row.name == DIFF_PLUGIN) {
            push_plugin_watch(&mut watch_paths, &row.path);
        }
    }
    watch_paths.sort();
    watch_paths.dedup();
    let watch_hash = hash_plugin_registry_paths(&watch_paths);
    let mut disabled = disabled_plugin_names_from_records(&records, cp).map_err(ApiErr::from)?;
    if !same_store {
        disabled.extend(disabled_plugin_names_from_records(&target_records, cp).map_err(ApiErr::from)?);
    }
    let target_store_uid = (if same_store { &active_stamp } else { &target_stamp }).as_ref().map(|s| s.uid.clone());
    let mut active_manifests = Vec::new();
    let mut stamp_manifest = |raw: &str| {
        if let Some(mp) = plugin_manifest_path(raw) {
            let st = config_content_stamp(Some(&mp));
            active_manifests.push((mp, st));
        }
    };
    let catalog = if disabled.contains(DIFF_PLUGIN) {
        None
    } else if let Some(drec) = records.iter().find(|r| r.name == DIFF_PLUGIN && r.enabled && !r.removed) {
        if drec.source == "builtin" && !is_builtin_plugin_launchable(&drec.record, cp) {
            None
        } else {
            stamp_manifest(&drec.path);
            let mut dspec = load_spec_for_entry(&drec.name, &drec.path, &drec.source, cp).map_err(ApiErr::from)?;
            hydrate(&mut dspec)?;
            let diff_cfg = parse_diff_relay_config(&dspec)?;
            let diff_timeout = resolve_plugin_rpc_timeout(&dspec, diff_cfg.command_timeout_ms)?;
            let (mut workspace_timeout, mut candidates) = (None, Vec::new());
            for row in &records {
                if row.name == DIFF_PLUGIN
                    || !row.enabled
                    || row.removed
                    || disabled.contains(&row.name)
                    || !is_valid_plugin_ident(&row.name)
                    || (row.source == "builtin" && !is_builtin_plugin_launchable(&row.record, cp))
                {
                    continue;
                }
                let Ok(mut spec) = load_spec_for_entry(&row.name, &row.path, &row.source, cp) else { continue };
                if !spec.is_agent_oop_eligible() {
                    continue;
                }
                let is_ws = row.name == WORKSPACE_PLUGIN;
                let (is_diff, is_review) =
                    (has_contract(&spec, CONTRACT_DIFF), has_contract(&spec, CONTRACT_REVIEW));
                if !is_ws && !is_diff && !is_review {
                    continue;
                }
                stamp_manifest(&row.path);
                hydrate(&mut spec)?;
                let timeout = resolve_plugin_rpc_timeout(&spec, diff_cfg.command_timeout_ms)?;
                if is_ws {
                    workspace_timeout = Some(timeout);
                }
                if is_diff || is_review {
                    candidates.push(CandidatePlugin { name: row.name.clone(), timeout, is_diff, is_review });
                }
            }
            candidates.sort_by(|a, b| a.name.cmp(&b.name));
            Some(DiffCatalog { diff_cfg, diff_timeout, workspace_timeout, candidates, target_store_uid })
        }
    } else {
        None
    };

    if !records.is_empty() && (same_store || target_stamp.is_some()) {
        if let Some(active) = active_stamp {
            let mut g = lock_or_recover(cache);
            if g.len() >= MAX_CATALOG_CACHE && !g.contains_key(&key) {
                g.clear();
            }
            g.insert(key, Arc::new(CatalogCacheEntry {
                cfg_stamp, overlay_stamp, rev_fence, active, target: target_stamp, watch_paths,
                watch_hash, active_manifests, missing_diff, catalog: catalog.clone(),
            }));
        }
    }
    Ok(catalog)
}

async fn load_diff_catalog(s: &AppState, target: &MountedStore) -> Result<Option<DiffCatalog>, ApiErr> {
    let _ = crate::rev_table::ensure_rev_table_fresh(s, target, false, true).await?;
    let rev_fence = crate::rev_table::fresh_relay_plugin_fence(s, target);
    let (active_store, active_path) = {
        let act = s.active.borrow();
        (act.store.clone(), act.store_path.clone())
    };
    let cfg_path = s.cfg.config_path.clone();
    let user_overlay = crate::api_settings::resolve_settings_paths(&s.cfg)
        .user_path
        .filter(|up| cfg_path.as_ref() != Some(up));
    let key = CatalogKey {
        boot_id: s.boot_id.clone(), active_path, target_path: target.store_path.clone(),
        cfg_path, user_overlay, roots: s.cfg.plugin_roots.clone(), builtins: s.cfg.builtin_plugin_roots.clone(),
    };
    let cold = s.plugin_host.statuses().is_empty();
    if rev_fence.is_some() {
        if let Some(e) = CATALOG_CACHE.get().and_then(|c| lock_or_recover(c).get(&key).cloned()).filter(|e| {
            !(cold && e.missing_diff) && e.rev_fence == rev_fence
                && e.cfg_stamp == config_content_stamp(key.cfg_path.as_deref())
                && e.overlay_stamp == key.user_overlay.as_deref().map(|p| config_content_stamp(Some(p)))
                && hash_plugin_registry_paths(&e.watch_paths) == e.watch_hash
                && e.active_manifests.iter().all(|(p, st)| config_content_stamp(Some(p)) == *st)
        }) {
            return Ok(e.catalog.clone());
        }
    }
    let inp = CatalogLoadInput { key, active_store, target_store: target.store.clone(), rev_fence, cold };
    blocking(move || load_diff_catalog_sync(inp)).await
}

type DescribeKey = (String, String, &'static str, u64, Option<u32>);
static DESCRIBE_CACHE: OnceLock<Mutex<HashMap<DescribeKey, (Instant, Value)>>> = OnceLock::new();

async fn fetch_describe(
    s: &AppState,
    cand: &CandidatePlugin,
    contract: &'static str,
    method: &'static str,
) -> Result<ProviderEntry, ApiErr> {
    let cache = DESCRIBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cached = s
        .plugin_host
        .status(&cand.name)
        .filter(|st| st.state == PluginRunState::Running)
        .and_then(|st| {
            let key = (s.boot_id.clone(), cand.name.clone(), contract, st.spec_hash, st.pid);
            let g = lock_or_recover(cache);
            g.get(&key).filter(|(t, _)| t.elapsed() < DESCRIBE_CACHE_TTL).map(|(_, v)| v.clone())
        });
    let raw = match cached {
        Some(v) => v,
        None => {
            let v = call_plugin_rpc(s, &cand.name, method, json!({}), DESCRIBE_TIMEOUT).await?;
            if let Some(st) = s.plugin_host.status(&cand.name) {
                let mut g = lock_or_recover(cache);
                if g.len() >= MAX_DESCRIBE_CACHE {
                    g.clear();
                }
                let key = (s.boot_id.clone(), cand.name.clone(), contract, st.spec_hash, st.pid);
                g.insert(key, (Instant::now(), v.clone()));
            }
            v
        }
    };
    parse_describe(&cand.name, cand.timeout, raw)
}

fn parse_describe(plugin: &str, timeout: Duration, raw: Value) -> Result<ProviderEntry, ApiErr> {
    let obj = raw.as_object().ok_or_else(|| bad_gw(format!("plugin '{plugin}' describe not object")))?;
    let ver = obj.get("schema_version").and_then(Value::as_u64).unwrap_or(0);
    if ver != SCHEMA_V1 {
        return Err(ApiErr(
            StatusCode::CONFLICT,
            format!("provider '{plugin}' unsupported schema_version {ver} (expected {SCHEMA_V1})"),
        ));
    }
    let id = obj.get("id").and_then(Value::as_str).ok_or_else(|| bad_gw(format!("plugin '{plugin}' missing 'id'")))?;
    validate_slug("provider id", id).map_err(bad_gw)?;
    let arr = obj.get("schemes").and_then(Value::as_array).ok_or_else(|| bad_gw(format!("plugin '{plugin}' missing 'schemes'")))?;
    let mut schemes = Vec::with_capacity(arr.len());
    for item in arr {
        let sc = item.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
            bad_gw(format!("provider '{id}' declared an empty or non-string scheme"))
        })?;
        if !schemes.iter().any(|e: &String| e == sc) {
            schemes.push(sc.to_string());
        }
    }
    let caps = match obj.get("caps") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(bad_gw(format!("provider '{id}' 'caps' must be an object"))),
    };
    Ok(ProviderEntry { plugin: plugin.into(), id: id.into(), schemes, caps, raw, timeout, builtin_diff: false })
}

fn build_route_table(
    label: &str,
    entries: &[ProviderEntry],
    priority: &[String],
) -> Result<BTreeMap<String, ProviderEntry>, ApiErr> {
    let mut by_scheme: BTreeMap<String, Vec<&ProviderEntry>> = BTreeMap::new();
    for e in entries {
        for sc in &e.schemes {
            let list = by_scheme.entry(sc.clone()).or_default();
            if !list.iter().any(|x| x.plugin == e.plugin && x.id == e.id) {
                list.push(e);
            }
        }
    }
    let mut routes = BTreeMap::new();
    for (scheme, claimants) in by_scheme {
        if claimants.len() == 1 {
            routes.insert(scheme, claimants[0].clone());
            continue;
        }
        // Later entry in `[plugins.diff].provider_priority` wins (matches `plugins/diff`).
        let rank = |e: &ProviderEntry| -> Option<usize> {
            let (ip, pp) = (priority.iter().position(|p| p == &e.id), priority.iter().position(|p| p == &e.plugin));
            if claimants.iter().any(|o| o.plugin != e.plugin && o.id == e.id) { pp.or(ip) } else { ip.or(pp) }
        };
        let (mut best, mut winners) = (None::<usize>, Vec::new());
        for c in &claimants {
            let r = rank(c);
            match r.cmp(&best) {
                std::cmp::Ordering::Greater => {
                    best = r;
                    winners = vec![*c];
                }
                std::cmp::Ordering::Equal => winners.push(*c),
                std::cmp::Ordering::Less => {}
            }
        }
        if winners.len() != 1 {
            let names: Vec<String> = winners
                .iter()
                .map(|w| if w.id == w.plugin { w.id.clone() } else { format!("{} ({})", w.id, w.plugin) })
                .collect();
            return Err(ApiErr(
                StatusCode::CONFLICT,
                format!("duplicate {label} scheme '{scheme}' claimed by {} without provider_priority ordering", names.join(", ")),
            ));
        }
        routes.insert(scheme, winners[0].clone());
    }
    Ok(routes)
}

async fn discover_providers(ctx: &ReqCtx<'_>, review: bool) -> Result<ProviderTable, ApiErr> {
    let (contract, method, label) = if review {
        (CONTRACT_REVIEW, "review_provider/describe", "ReviewProvider")
    } else {
        (CONTRACT_DIFF, "diff_provider/describe", "DiffProvider")
    };
    let matching: Vec<&CandidatePlugin> =
        ctx.cat.candidates.iter().filter(|c| if review { c.is_review } else { c.is_diff }).collect();
    let external = if matching.len() <= 1 {
        let mut out = Vec::with_capacity(matching.len());
        for c in matching {
            out.push(fetch_describe(ctx.s, c, contract, method).await?);
        }
        out
    } else {
        let mut set = tokio::task::JoinSet::new();
        for (idx, c) in matching.into_iter().enumerate() {
            let (s, cand) = (ctx.s.clone(), c.clone());
            set.spawn(async move { (idx, fetch_describe(&s, &cand, contract, method).await) });
        }
        let mut ordered = Vec::new();
        while let Some(joined) = set.join_next().await {
            let (idx, res) = joined.map_err(|e| internal_err(format!("describe task failed: {e}")))?;
            ordered.push((idx, res?));
        }
        ordered.sort_by_key(|(idx, _)| *idx);
        ordered.into_iter().map(|(_, e)| e).collect()
    };
    let mut all = Vec::new();
    if !review {
        for id in ["patch", "jj"] {
            all.push(ProviderEntry {
                plugin: DIFF_PLUGIN.into(),
                id: id.into(),
                schemes: vec![id.into()],
                caps: Map::new(),
                raw: Value::Null,
                timeout: ctx.cat.diff_timeout,
                builtin_diff: true,
            });
        }
    }
    all.extend(external.iter().cloned());
    let routes = build_route_table(label, &all, &ctx.cat.diff_cfg.provider_priority)?;
    Ok(ProviderTable { entries: external, routes })
}

// --- `ChangeRef`, path/side validation & `ws:<id>` delegation ---

struct ParsedRef {
    canonical: String,
    scheme: String,
    route_key: String,
    locator: String,
}

fn validate_slug(label: &str, raw: &str) -> Result<(), String> {
    let b = raw.as_bytes();
    if b.is_empty()
        || b.len() > 32
        || !b[0].is_ascii_lowercase()
        || !b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
    {
        return Err(format!("{label} '{raw}' must match [a-z][a-z0-9_-]{{0,31}}"));
    }
    Ok(())
}

fn parse_change_ref(raw: &str) -> Result<ParsedRef, ApiErr> {
    if raw.is_empty()
        || raw.len() > MAX_CHANGE_REF_LEN
        || raw.starts_with('-')
        || raw.contains("://")
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(ApiErr::bad(format!("invalid change_ref '{raw}'")));
    }
    let (scheme, rest) = raw
        .split_once(':')
        .filter(|(_, r)| !r.is_empty() && !r.starts_with('-'))
        .ok_or_else(|| ApiErr::bad(format!("invalid change_ref '{raw}'")))?;
    let route_key = match scheme {
        "git" | "jj" | "patch" | "github" => scheme.to_string(),
        "ws" => {
            let b = rest.as_bytes();
            if b.len() > MAX_WORKSPACE_ID_LEN
                || rest.contains("..")
                || !b[0].is_ascii_alphanumeric()
                || !b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            {
                return Err(ApiErr::bad(format!("invalid workspace id '{rest}'")));
            }
            "ws".to_string()
        }
        "forge" | "review" => {
            let (sub, _id) = rest
                .split_once(':')
                .filter(|(_, id)| !id.is_empty() && !id.starts_with('-'))
                .ok_or_else(|| ApiErr::bad(format!("invalid {scheme} change_ref '{raw}'")))?;
            validate_slug("adapter", sub).map_err(ApiErr::bad)?;
            if scheme == "review" && RESERVED_SCHEMES.contains(&sub) {
                return Err(ApiErr::bad(format!("review adapter '{sub}' collides with reserved scheme")));
            }
            format!("{scheme}:{sub}")
        }
        other => return Err(ApiErr::bad(format!("unsupported change_ref scheme '{other}'"))),
    };
    Ok(ParsedRef { canonical: raw.into(), scheme: scheme.into(), route_key, locator: rest.into() })
}

fn validate_rel_path(raw: &str) -> Result<String, ApiErr> {
    if raw.is_empty()
        || raw.len() > 1024
        || raw.starts_with('-')
        || raw.starts_with('/')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
        || raw.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(ApiErr::bad(format!("invalid diff path '{raw}'")));
    }
    Ok(raw.to_string())
}

fn validate_repo_root(raw: &str) -> Result<String, ApiErr> {
    let t = raw.trim();
    if t.is_empty() || t.starts_with('-') || t.chars().any(char::is_control) {
        return Err(ApiErr::bad("invalid repo_root"));
    }
    Ok(t.to_string())
}

fn parse_diff_side(raw: Option<&str>) -> Result<&'static str, ApiErr> {
    match raw.map(str::trim) {
        Some("old") => Ok("old"),
        Some("new") => Ok("new"),
        Some(o) => Err(ApiErr::bad(format!("invalid side '{o}': expected 'old' or 'new'"))),
        None => Err(ApiErr::bad("missing required 'side' parameter ('old' or 'new')")),
    }
}

struct ResolvedTarget {
    change_ref: String,
    provider: ProviderEntry,
    repo_root: Option<String>,
    aliases: Vec<String>,
    inline_patch: Option<String>,
}

async fn resolve_diff_target(
    ctx: &ReqCtx<'_>,
    table: &ProviderTable,
    raw_ref: &str,
    repo_root: Option<String>,
) -> Result<ResolvedTarget, ApiErr> {
    let parsed = parse_change_ref(raw_ref)?;
    let repo_root = repo_root.as_deref().map(validate_repo_root).transpose()?;
    if parsed.scheme != "ws" || table.routes.contains_key("ws") {
        let provider = table.routes.get(&parsed.route_key).cloned().ok_or_else(|| {
            ApiErr::not_found(format!("no enabled diff_provider for scheme '{}'", parsed.route_key))
        })?;
        return Ok(ResolvedTarget {
            change_ref: parsed.canonical,
            provider,
            repo_root,
            aliases: Vec::new(),
            inline_patch: None,
        });
    }
    let ws_to = ctx.cat.workspace_timeout.ok_or_else(|| {
        ApiErr::not_found(format!("workspace plugin is disabled for '{}'", parsed.canonical))
    })?;
    let list = call_plugin_tool(ctx.s, WORKSPACE_PLUGIN, "workspace_list", json!({}), &ctx.dc.caller, ws_to).await?;
    let ws = list
        .get("workspaces")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|w| w.get("id").and_then(Value::as_str) == Some(&parsed.locator)))
        .ok_or_else(|| ApiErr::not_found(format!("workspace '{}' not found", parsed.locator)))?;
    let backend = ws.get("backend").and_then(Value::as_str).unwrap_or("");
    let ws_path = ws.get("path").and_then(Value::as_str).map(validate_repo_root).transpose()?;
    let meta_ref = ws.pointer("/meta/change_ref").and_then(Value::as_str).and_then(|v| opt_trimmed(Some(v)));
    let (backing_ref, backing_root, inline_patch) = if let Some(mref) = meta_ref {
        let mp = parse_change_ref(&mref)?;
        if mp.scheme == "ws" {
            return Err(ApiErr::bad("recursive ws: change_ref delegation is forbidden"));
        }
        let root = if matches!(mp.scheme.as_str(), "git" | "jj") { repo_root.or(ws_path) } else { repo_root };
        (mp.canonical, root, None)
    } else if matches!(backend, "git_worktree" | "git")
        || ws_path.as_deref().is_some_and(|p| Path::new(p).join(".git").exists())
    {
        ("git:@worktree".into(), repo_root.or(ws_path), None)
    } else if backend == "jj" || ws_path.as_deref().is_some_and(|p| Path::new(p).join(".jj").exists()) {
        ("jj:@".into(), repo_root.or(ws_path), None)
    } else {
        let dv = call_plugin_tool(
            ctx.s,
            WORKSPACE_PLUGIN,
            "workspace_diff",
            json!({ "id": parsed.locator, "max_bytes": MAX_INLINE_BLOB_BYTES }),
            &ctx.dc.caller,
            ws_to,
        )
        .await?;
        let patch = dv.get("patch").and_then(Value::as_str).ok_or_else(|| bad_gw("workspace_diff omitted 'patch'"))?;
        if patch.len() > MAX_INLINE_BLOB_BYTES {
            return Err(too_large("workspace patch exceeds 2 MiB limit"));
        }
        (format!("patch:ws-{}", parsed.locator), None, Some(patch.to_string()))
    };
    let bp = parse_change_ref(&backing_ref)?;
    let provider = table.routes.get(&bp.route_key).cloned().ok_or_else(|| {
        ApiErr::not_found(format!("no enabled diff_provider for workspace '{}' scheme '{}'", parsed.locator, bp.route_key))
    })?;
    Ok(ResolvedTarget {
        change_ref: bp.canonical,
        provider,
        repo_root: backing_root,
        aliases: vec![parsed.canonical],
        inline_patch,
    })
}

// --- `PluginHost::call_rpc`, caller propagation & error mapping ---

fn is_idempotency_mismatch(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    ["idempotency", "different request", "different payload", "request_hash", "request hash", "already used with", "already used for"]
        .iter()
        .any(|n| low.contains(n))
}

fn map_rpc_err(err: String, from_tool: bool) -> ApiErr {
    const CODES: &[(&str, StatusCode)] = &[
        ("rpc error -32001:", StatusCode::FORBIDDEN),
        ("rpc error -32007:", StatusCode::UNAUTHORIZED),
        ("rpc error -32002:", StatusCode::NOT_FOUND),
        ("rpc error -32003:", StatusCode::GATEWAY_TIMEOUT),
        ("rpc error -32005:", StatusCode::BAD_GATEWAY),
        ("rpc error -32006:", StatusCode::CONFLICT),
        ("rpc error -32602:", StatusCode::BAD_REQUEST),
        ("rpc error -32600:", StatusCode::BAD_REQUEST),
        ("rpc error -32601:", StatusCode::BAD_REQUEST),
    ];
    for &(pat, st) in CODES {
        if err.contains(pat) {
            return ApiErr(st, err);
        }
    }
    if err.contains("timed out") {
        return ApiErr(StatusCode::GATEWAY_TIMEOUT, err);
    }
    if err.starts_with("plugin '") && (err.contains("is not running") || err.contains("not found or disabled")) {
        return ApiErr(StatusCode::SERVICE_UNAVAILABLE, err);
    }
    if from_tool && err.contains("rpc error -32603:") {
        let low = err.to_ascii_lowercase();
        if low.contains("permission denied:") || low.contains("commit vetoed by") {
            return forbidden(err);
        }
        if low.contains("not found") || low.contains("no cached snapshot") {
            return ApiErr::not_found(err);
        }
        const CONFLICTS: &[&str] = &[
            "version mismatch", "already in progress", "previously rejected", "ended in unknown state",
            "cannot submit in 'amend' mode", "cas retry limit", "precondition failed",
        ];
        if is_idempotency_mismatch(&low) || CONFLICTS.iter().any(|n| low.contains(n)) {
            return ApiErr(StatusCode::CONFLICT, err);
        }
        const BAD: &[&str] = &[
            "invalid ", "unknown field", "missing field", "must be ", "must not ", "must use ",
            "unsupported ", "cannot attach reply", "cannot mark a reply", "only writes local_draft",
            "requires a ", "exceeds ", "duplicate draft", "duplicate selected", "belongs to ",
            "mismatches", "is not a diff:reply",
            "is local-only", "is read-only", "deserialize", "expected ",
            "tour synthesis rejected", "coverage invariant",
        ];
        if BAD.iter().any(|n| low.contains(n)) {
            return ApiErr::bad(err);
        }
    }
    internal_err(err)
}

async fn call_plugin_rpc(s: &AppState, plugin: &str, method: &str, params: Value, timeout: Duration) -> Result<Value, ApiErr> {
    Box::pin(s.plugin_host.call_rpc(plugin, method, params, Some(timeout))).await.map_err(|e| map_rpc_err(e, false))
}

async fn call_plugin_tool(
    s: &AppState,
    plugin: &str,
    tool: &str,
    args: Value,
    caller: &Caller,
    timeout: Duration,
) -> Result<Value, ApiErr> {
    let env = json!({
        "name": tool,
        "args": args,
        "turn": 0,
        "trusted": { "caller": caller.principal, "principal": caller.principal },
    });
    let raw = Box::pin(s.plugin_host.call_rpc(plugin, METHOD_TOOLS_CALL, env, Some(timeout))).await.map_err(|e| map_rpc_err(e, true))?;
    let text = raw.get("text").and_then(Value::as_str).ok_or_else(|| bad_gw(format!("plugin '{plugin}' tool '{tool}' empty result")))?;
    serde_json::from_str(text).map_err(|e| bad_gw(format!("plugin '{plugin}' tool '{tool}' invalid JSON: {e}")))
}

/// Dispatches to `diff/*` directly for the host's default human principal (preserving typed RPC
/// error codes) and via `tools/call` with out-of-band `trusted` caller metadata for all other
/// principals so `plugins/diff` enforces per-caller authorship, progress, dedupe, and policy.
async fn call_diff_as(
    s: &AppState,
    method: &str,
    tool: &str,
    params: Value,
    caller: &Caller,
    timeout: Duration,
) -> Result<Value, ApiErr> {
    if caller.principal == impromptu_store::human_caller().principal {
        call_plugin_rpc(s, DIFF_PLUGIN, method, params, timeout).await
    } else {
        call_plugin_tool(s, DIFF_PLUGIN, tool, params, caller, timeout).await
    }
}

fn require_schema_v1(label: &str, val: &Value) -> Result<(), ApiErr> {
    let ver = val.get("schema_version").and_then(Value::as_u64).unwrap_or(0);
    if ver != SCHEMA_V1 {
        return Err(bad_gw(format!("{label} unsupported schema_version {ver} (expected {SCHEMA_V1})")));
    }
    Ok(())
}

// --- Safe `<= 2 MiB` payloads, SVG blocking & `with_waiting_on_json` ---

fn is_safe_inline_image_strict(mime: &str, path: &str, bytes: Option<&[u8]>) -> bool {
    let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let plow = path.to_ascii_lowercase();
    if !is_safe_inline_image(&base) || plow.ends_with(".svg") || plow.ends_with(".svgz") {
        return false;
    }
    !bytes.is_some_and(|b| {
        let low = String::from_utf8_lossy(&b[..b.len().min(512)]).to_ascii_lowercase();
        let t = low.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        t.starts_with("<svg") || t.starts_with("<?xml") || t.starts_with("<!doctype svg") || t.contains("<svg")
    })
}

fn sanitize_snapshot_media(val: &mut Value) {
    if let Some(items) = val.get_mut("media").and_then(Value::as_array_mut) {
        for obj in items.iter_mut().filter_map(Value::as_object_mut) {
            if obj.contains_key("safe_inline_image") {
                let mime = obj.get("mime_type").and_then(Value::as_str).unwrap_or("");
                let path = obj.get("path").and_then(Value::as_str).unwrap_or("");
                obj.insert("safe_inline_image".into(), Value::Bool(is_safe_inline_image_strict(mime, path, None)));
            }
        }
    }
}

fn snapshot_etag_hash<'a>(val: &'a Value, ptr: &str) -> Option<&'a str> {
    val.pointer(ptr).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

struct DiffEtagOpts<'a> {
    snapshot_hash: Option<&'a str>,
    extra: &'a [&'a str],
    pre_stamp: Option<crate::rev_table::DomainRevStamp>,
    include_waiting: bool,
    bounded: bool,
    sandbox_csp: bool,
}

async fn diff_snapshot_etag_resp(
    ctx: &ReqCtx<'_>,
    method: &axum::http::Method,
    headers: &HeaderMap,
    auth: Option<&Extension<AuthContext>>,
    val: &Value,
    opts: DiffEtagOpts<'_>,
) -> Result<Response, ApiErr> {
    let enc = serde_json::to_vec(val).map_err(|e| internal_err(e.to_string()))?;
    if opts.bounded && enc.len() > MAX_INLINE_BLOB_BYTES {
        return Err(too_large("diff payload exceeds 2 MiB limit"));
    }
    let Some(sh) = opts.snapshot_hash.map(str::trim).filter(|s| !s.is_empty()) else {
        return raw_json_no_store(enc, opts.sandbox_csp);
    };
    let mut parts = Vec::with_capacity(opts.extra.len() + 3);
    parts.push(ctx.target.store_id.as_str());
    parts.push(ctx.cat.target_store_uid.as_deref().unwrap_or(""));
    parts.push(sh);
    parts.extend_from_slice(opts.extra);
    crate::rev_table::finish_diff_etag_resp(
        ctx.s, &ctx.target, (method, headers, auth.map(|e| &e.0)), opts.pre_stamp,
        (opts.include_waiting, opts.sandbox_csp, &parts, enc),
    ).await
}

fn raw_json_no_store(enc: Vec<u8>, sandbox_csp: bool) -> Result<Response, ApiErr> {
    let mut b = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_LENGTH, enc.len().to_string());
    if sandbox_csp {
        b = b.header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
    b.body(Body::from(enc)).map_err(|e| internal_err(e.to_string()))
}

fn bounded_json(val: &Value, sandbox_csp: bool) -> Result<Response, ApiErr> {
    let enc = serde_json::to_vec(val).map_err(|e| internal_err(e.to_string()))?;
    if enc.len() > MAX_INLINE_BLOB_BYTES {
        return Err(too_large("diff payload exceeds 2 MiB limit"));
    }
    raw_json_no_store(enc, sandbox_csp)
}

fn raw_blob_resp(mime: &str, path: &str, bytes: Vec<u8>) -> Result<Response, ApiErr> {
    if bytes.len() > MAX_INLINE_BLOB_BYTES {
        return Err(too_large("blob exceeds 2 MiB limit"));
    }
    let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let mut b = Response::builder()
        .status(StatusCode::OK)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_LENGTH, bytes.len().to_string());
    if is_safe_inline_image_strict(&base, path, Some(&bytes)) {
        b = b.header(header::CONTENT_TYPE, base.as_str()).header(header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox");
    } else {
        let disp = format!("attachment; filename=\"{}\"", sanitize_filename(path.rsplit('/').next()));
        b = b
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, disp)
            .header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
    b.body(Body::from(bytes)).map_err(|e| internal_err(e.to_string()))
}

fn node_tags(store: &Store, id: Option<&str>) -> Result<Vec<String>, ApiErr> {
    let Some(id) = id else { return Ok(Vec::new()) };
    Ok(store.node_get(id).map_err(ApiErr::from)?.filter(|n| !n.deleted).map(|n| n.tags).unwrap_or_default())
}

fn query_tag_map(store: &Store, tags: Vec<String>) -> Result<HashMap<String, Vec<String>>, ApiErr> {
    let nodes = store.node_query(NodeQuery { tags, ..Default::default() }).map_err(ApiErr::from)?;
    Ok(nodes.into_iter().filter(|n| !n.deleted).map(|n| (n.id, n.tags)).collect())
}

async fn project_review_waits(store: &Store, mut resp: Value) -> Result<Value, ApiErr> {
    let store = store.clone();
    blocking(move || {
        let Some(obj) = resp.as_object_mut() else { return Ok(resp) };
        let ck = obj.get("change_key").and_then(Value::as_str).map(str::to_string);
        if let Some(rev) = obj.get_mut("review").filter(|v| v.is_object()) {
            let tags = node_tags(&store, rev.get("id").and_then(Value::as_str))?;
            *rev = with_waiting_on_json(rev, &tags)?;
        }
        if let Some(comments) = obj.get_mut("comments").and_then(Value::as_array_mut).filter(|a| !a.is_empty()) {
            let map = match ck {
                Some(k) => query_tag_map(&store, vec![TAG_DIFF_COMMENT.into(), format!("change:{k}")])?,
                None => HashMap::new(),
            };
            for c in comments {
                let id = c.get("id").and_then(Value::as_str);
                let tags = match id.and_then(|i| map.get(i)) {
                    Some(t) => t.clone(),
                    None => node_tags(&store, id)?,
                };
                *c = with_waiting_on_json(c, &tags)?;
            }
        }
        Ok(resp)
    })
    .await
}

async fn project_changes_waits(store: &Store, mut resp: Value) -> Result<Value, ApiErr> {
    if resp.pointer("/page/items").and_then(Value::as_array).is_none_or(|a| a.is_empty()) {
        return Ok(resp);
    }
    let store = store.clone();
    blocking(move || {
        let map = query_tag_map(&store, vec![TAG_DIFF_REVIEW.into()])?;
        if let Some(items) = resp.pointer_mut("/page/items").and_then(Value::as_array_mut) {
            for item in items {
                let tags = item
                    .get("change_key")
                    .and_then(Value::as_str)
                    .and_then(|ck| map.get(&format!("{ID_PREFIX_REVIEW}{ck}")))
                    .map_or(&[][..], Vec::as_slice);
                *item = with_waiting_on_json(item, tags)?;
            }
        }
        Ok(resp)
    })
    .await
}

async fn project_field_waits(store: &Store, mut resp: Value, fields: &'static [&'static str]) -> Result<Value, ApiErr> {
    let store = store.clone();
    blocking(move || {
        if let Some(obj) = resp.as_object_mut() {
            for &f in fields {
                if let Some(item) = obj.get_mut(f).filter(|v| v.is_object()) {
                    let tags = node_tags(&store, item.get("id").and_then(Value::as_str))?;
                    *item = with_waiting_on_json(item, &tags)?;
                }
            }
        }
        Ok(resp)
    })
    .await
}

// --- Async `client_op_id` serialization & 2-phase reservation ---

static DEDUPE_LOCKS: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();

fn dedupe_lock(store_id: &str, principal: &str, op_id: &str) -> Arc<AsyncMutex<()>> {
    let key = format!("{}:{store_id}:{}:{principal}:{op_id}", store_id.len(), principal.len());
    let mut g = lock_or_recover(DEDUPE_LOCKS.get_or_init(|| Mutex::new(HashMap::new())));
    if g.len() >= MAX_DEDUPE_LOCKS {
        g.retain(|_, v| Arc::strong_count(v) > 1);
    }
    Arc::clone(g.entry(key).or_insert_with(|| Arc::new(AsyncMutex::new(()))))
}

async fn run_reserved_op<F: Future<Output = Result<Value, ApiErr>>>(
    ctx: &ReqCtx<'_>,
    client_op: Option<(&str, &str)>,
    exec: impl FnOnce() -> F,
) -> Result<(StatusCode, Value), ApiErr> {
    let Some((op_id, req_hash)) = client_op else { return Ok((StatusCode::OK, exec().await?)) };
    let mtx = dedupe_lock(&ctx.target.store_id, &ctx.dc.caller.principal, op_id);
    let _lock = mtx.lock().await;
    let tuple = || (ctx.target.store.clone(), ctx.dc.caller.clone(), op_id.to_string(), ctx.s.boot_id.clone());

    let ((st, c, op, b), h) = (tuple(), req_hash.to_string());
    let replay = blocking(move || match st.reserve_op(&c, &op, &b, &h) {
        Ok(OpReserveResult::Reserved) => Ok(None),
        Ok(OpReserveResult::Existing { record }) => Ok(Some(existing_reserved_op_pair(record))),
        Err(CommitError::IdempotencyConflict(msg)) => Ok(Some(idempotency_mismatch_pair(msg))),
        Err(other) => Err(other.into()),
    })
    .await?;
    if let Some(pair) = replay {
        return Ok(pair);
    }
    let (st, c, op, b) = tuple();
    let mut guard = InflightOpGuard::arm(st, c, op, b);
    match exec().await {
        Ok(mut body) => {
            let outcome = bounded_op_outcome(&body, || {
                json!({
                    "ok": true, "truncated": true,
                    "comment_id": body.pointer("/comment/id"),
                    "reply_id": body.pointer("/reply/id"),
                    "root_status": body.get("root_status"),
                })
            })
            .unwrap_or_else(|| body.clone());
            let (st, c, op, b) = tuple();
            let seq = blocking(move || {
                let seq = st.head_seq().ok();
                st.complete_op(&c, &op, &b, OpCompletion::Committed { seq, outcome }).map(|_| seq).map_err(|e| {
                    let _ = st.fail_op_unknown(&c, &op, &b);
                    ApiErr::from(e)
                })
            })
            .await?;
            guard.disarm();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("client_op_id".into(), json!(op_id));
                obj.entry("deduped".to_string()).or_insert_with(|| json!(false));
                if let Some(sq) = seq {
                    obj.entry("seq".to_string()).or_insert_with(|| json!(sq));
                }
            }
            Ok((StatusCode::OK, body))
        }
        Err(err) => {
            let ((st, c, op, b), status, msg) = (tuple(), err.0, err.1.clone());
            let done = blocking(move || {
                if status.is_server_error() {
                    return Ok(st.fail_op_unknown(&c, &op, &b).is_ok());
                }
                let mut out = json!({ "ok": false, "error": &msg, "http_status": status.as_u16() });
                if status == StatusCode::CONFLICT {
                    out["code"] = json!("E_CAS_CONFLICT");
                }
                let comp = OpCompletion::Rejected { error: msg, outcome: Some(out) };
                Ok(st.complete_op(&c, &op, &b, comp).is_ok() || st.fail_op_unknown(&c, &op, &b).is_ok())
            })
            .await
            .unwrap_or(false);
            if done {
                guard.disarm();
            }
            Err(err)
        }
    }
}

// --- Shared snapshot & tour helpers ---

async fn resolve_external_snapshot(
    ctx: &ReqCtx<'_>,
    rt: &ResolvedTarget,
    rev: Option<&str>,
    scope: Option<&str>,
    ingest: bool,
) -> Result<Value, ApiErr> {
    let mut p = Map::from_iter([("change_ref".into(), json!(rt.change_ref))]);
    put_opt(&mut p, "rev", rev);
    put_opt(&mut p, "scope", scope);
    put_opt(&mut p, "repo_root", rt.repo_root.as_deref());
    let mut snap = ctx.rpc(&rt.provider, "diff_provider/resolve", Value::Object(p)).await?;
    require_schema_v1("diff_provider/resolve", &snap)?;
    sanitize_snapshot_media(&mut snap);
    if !ingest {
        return Ok(snap);
    }
    let mut ing = ctx.store_map();
    ing.insert("snapshot".into(), snap);
    if !rt.aliases.is_empty() {
        ing.insert("aliases".into(), json!(rt.aliases));
    }
    let resp = ctx.diff("diff/ingest_snapshot", "diff_ingest_snapshot", Value::Object(ing)).await?;
    let mut out = resp.get("snapshot").cloned().ok_or_else(|| bad_gw("diff/ingest_snapshot omitted 'snapshot'"))?;
    sanitize_snapshot_media(&mut out);
    Ok(out)
}

async fn ensure_inline_patch(ctx: &ReqCtx<'_>, rt: &ResolvedTarget) -> Result<(), ApiErr> {
    let Some(ref patch) = rt.inline_patch else { return Ok(()) };
    let mut p = ctx.store_map();
    p.insert("change_ref".into(), json!(rt.change_ref));
    p.insert("patch".into(), json!(patch));
    let _ = ctx.diff("diff/snapshot", "diff_snapshot", Value::Object(p)).await?;
    Ok(())
}

async fn ensure_snapshot_hash(ctx: &ReqCtx<'_>, rt: &ResolvedTarget, explicit: Option<String>) -> Result<String, ApiErr> {
    if let Some(sh) = explicit {
        return Ok(sh);
    }
    let mut p = ctx.store_map();
    p.insert("change_ref".into(), json!(rt.change_ref));
    if let Some(sh) = ctx
        .diff("diff/snapshot", "diff_snapshot", Value::Object(p))
        .await
        .ok()
        .filter(|sn| sn.get("mutable").and_then(Value::as_bool) != Some(true))
        .and_then(|sn| sn.pointer("/rev/snapshot_hash").and_then(Value::as_str).map(str::to_string))
    {
        return Ok(sh);
    }
    let snap = resolve_external_snapshot(ctx, rt, None, None, !ctx.dc.read_only).await?;
    snap.pointer("/rev/snapshot_hash")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| bad_gw("snapshot omitted rev.snapshot_hash"))
}

fn is_tour_verified(tour: &Value) -> bool {
    let Some(cov) = tour.get("coverage").and_then(Value::as_object) else { return false };
    let eq = |a: &str, b: &str| {
        cov.get(a).and_then(Value::as_u64).zip(cov.get(b).and_then(Value::as_u64)).is_some_and(|(x, y)| x == y)
    };
    cov.get("verified").and_then(Value::as_bool) == Some(true)
        && eq("covered_hunks", "total_hunks")
        && eq("covered_file_only", "total_file_only")
        && eq("covered_changed_lines", "total_changed_lines")
}

fn is_zero_tool_candidate(c: &Value) -> bool {
    c.as_object().is_some_and(|o| {
        ["tools_used", "tools"]
            .iter()
            .all(|k| o.get(*k).filter(|v| !v.is_null()).is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)))
    })
}

// --- HTTP handlers ---

async fn handle_get_changes(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else { return Ok(disabled_resp()) };
    let (diff_tbl, rev_tbl) = tokio::try_join!(discover_providers(&ctx, false), discover_providers(&ctx, true))?;
    let (scope, state, cursor) = (q_str(&q, "scope"), q_str(&q, "state"), q_str(&q, "cursor"));
    let (attn, limit) = (q_bool(&q, "attention_only")?, q_usize(&q, "limit")?);
    let (prov_filter, remote) = (q_str(&q, "provider"), q_bool(&q, "remote")?.unwrap_or(false));

    let mut p = ctx.store_map();
    put_opt(&mut p, "scope", scope.as_deref());
    put_opt(&mut p, "state", state.as_deref());
    put_opt(&mut p, "attention_only", attn);
    put_opt(&mut p, "limit", limit);
    put_opt(&mut p, "cursor", cursor.as_deref());
    let mut resp = ctx.diff("diff/list", "diff_list", Value::Object(p)).await?;

    if let Some(obj) = resp.as_object_mut() {
        let mut provs = obj.get("providers").and_then(Value::as_array).cloned().unwrap_or_default();
        for ext in &diff_tbl.entries {
            match provs.iter().position(|x| x.get("id").and_then(Value::as_str) == Some(&ext.id)) {
                Some(i) => provs[i] = ext.raw.clone(),
                None => provs.push(ext.raw.clone()),
            }
        }
        obj.insert("providers".into(), Value::Array(provs));
        obj.insert("review_providers".into(), Value::Array(rev_tbl.entries.iter().map(|e| e.raw.clone()).collect()));
    }

    if remote || prov_filter.is_some() {
        let targets: Vec<&ProviderEntry> = match prov_filter.as_deref() {
            Some(pid) => {
                let f = rev_tbl.entries.iter().find(|e| e.id == pid || e.plugin == pid)
                    .ok_or_else(|| ApiErr::not_found(format!("review_provider '{pid}' not found")))?;
                if !f.has_cap("list_changes") {
                    return Err(ApiErr::bad(format!("review_provider '{}' does not support list_changes", f.id)));
                }
                vec![f]
            }
            None => rev_tbl.entries.iter().filter(|e| e.has_cap("list_changes")).collect(),
        };
        let mut req = Map::new();
        put_opt(&mut req, "relation", scope.as_deref().filter(|v| matches!(*v, "incoming" | "authored" | "cc")));
        put_opt(&mut req, "state", state.as_deref());
        put_opt(&mut req, "attention_only", attn);
        put_opt(&mut req, "limit", limit);
        put_opt(&mut req, "cursor", cursor.as_deref());
        for prov in targets {
            let page = ctx.rpc(prov, "review_provider/list_changes", Value::Object(req.clone())).await?;
            require_schema_v1("review_provider/list_changes", &page)?;
            if prov_filter.is_some() {
                if let Some(obj) = resp.as_object_mut() {
                    obj.insert("page".into(), page);
                }
            } else if let (Some(dst), Some(src)) = (
                resp.pointer_mut("/page/items").and_then(Value::as_array_mut),
                page.get("items").and_then(Value::as_array),
            ) {
                fn item_key(i: &Value) -> Option<&str> {
                    i.get("change_key").or_else(|| i.get("change_ref")).and_then(Value::as_str)
                }
                let mut seen: BTreeSet<String> = dst.iter().filter_map(item_key).map(str::to_string).collect();
                for item in src {
                    if let Some(k) = item_key(item).filter(|k| !k.is_empty()) {
                        if seen.insert(k.to_string()) {
                            dst.push(item.clone());
                        }
                    }
                }
            }
        }
    }
    let body = project_changes_waits(&ctx.target.store, resp).await?;
    diff_snapshot_etag_resp(
        &ctx, &method, &headers, auth.as_ref(), &body,
        DiffEtagOpts { snapshot_hash: Some("changes"), extra: &["changes"], pre_stamp: None, include_waiting: true, bounded: false, sandbox_csp: false },
    ).await
}

async fn handle_get_snapshot(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else { return Ok(disabled_resp()) };
    let (raw_ref, rev, base, scope) = (q_req(&q, "change_ref")?, q_str(&q, "rev"), q_str(&q, "base"), q_str(&q, "scope"));
    let repo_root = q_str(&q, "repo_root");
    let store_pinned = parse_change_ref(&raw_ref).ok().filter(|p| {
        p.route_key == "patch"
            || (rev.as_deref().is_some_and(crate::rev_table::is_pinned_diff_hash)
                && base.as_deref().is_none_or(|b| b == "last_seen" || crate::rev_table::is_pinned_diff_hash(b)))
    });
    let pre_stamp = if let Some(ref p) = store_pinned {
        let qp = [
            ("ep", "snapshot"), ("cr", p.canonical.as_str()), ("rev", rev.as_deref().unwrap_or("")),
            ("base", base.as_deref().unwrap_or("")), ("scope", scope.as_deref().unwrap_or("")),
            ("rr", repo_root.as_deref().unwrap_or("")), ("ro", if ctx.dc.read_only { "1" } else { "0" }),
        ];
        match crate::rev_table::precheck_diff_store_get(&s, &ctx.target, (&method, &headers, auth.as_ref().map(|e| &e.0)), false, &qp).await? {
            Ok(st) => Some(st), Err(not_mod) => return Ok(not_mod),
        }
    } else { None };
    let tbl = discover_providers(&ctx, false).await?;
    let rt = resolve_diff_target(&ctx, &tbl, &raw_ref, repo_root).await?;
    let snap = if rt.provider.builtin_diff {
        let mut p = ctx.store_map();
        p.insert("change_ref".into(), json!(rt.change_ref));
        put_opt(&mut p, "rev", rev);
        put_opt(&mut p, "base", base);
        put_opt(&mut p, "scope", scope);
        put_opt(&mut p, "patch", rt.inline_patch);
        put_opt(&mut p, "repo_root", rt.repo_root);
        let mut snap = ctx.diff("diff/snapshot", "diff_snapshot", Value::Object(p)).await?;
        sanitize_snapshot_media(&mut snap);
        snap
    } else {
        let eff_base = match base.as_deref() {
            Some("last_seen") => ctx.read_review(&rt.change_ref).await?
                .pointer("/progress/last_seen_rev").and_then(Value::as_str).map(str::to_string),
            Some(b) => Some(b.to_string()),
            None => None,
        };
        if let Some(from_rev) = eff_base {
            if !rt.provider.has_cap("interdiff") {
                return Err(ApiErr::bad(format!("diff_provider '{}' does not support interdiff", rt.provider.id)));
            }
            let to_rev = match rev {
                Some(r) => r,
                None => resolve_external_snapshot(&ctx, &rt, None, scope.as_deref(), !ctx.dc.read_only)
                    .await?
                    .pointer("/rev/rev_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| bad_gw("snapshot omitted rev.rev_id"))?,
            };
            let mut p = Map::from_iter([
                ("change_ref".into(), json!(rt.change_ref)),
                ("from_rev".into(), json!(from_rev)),
                ("to_rev".into(), json!(to_rev)),
            ]);
            put_opt(&mut p, "repo_root", rt.repo_root.as_deref());
            let mut snap = ctx.rpc(&rt.provider, "diff_provider/interdiff", Value::Object(p)).await?;
            require_schema_v1("diff_provider/interdiff", &snap)?;
            sanitize_snapshot_media(&mut snap);
            if !ctx.dc.read_only && snap.get("interdiff").is_some_and(Value::is_object) {
                let mut ing = ctx.store_map();
                ing.insert("snapshot".into(), snap);
                let resp = ctx.diff("diff/ingest_snapshot", "diff_ingest_snapshot", Value::Object(ing)).await?;
                snap = resp.get("snapshot").cloned().ok_or_else(|| bad_gw("diff/ingest_snapshot omitted 'snapshot'"))?;
                sanitize_snapshot_media(&mut snap);
            }
            snap
        } else {
            resolve_external_snapshot(&ctx, &rt, rev.as_deref(), scope.as_deref(), !ctx.dc.read_only).await?
        }
    };
    let sh = snapshot_etag_hash(&snap, "/rev/snapshot_hash");
    let from_sh = snapshot_etag_hash(&snap, "/interdiff/from_snapshot_hash").unwrap_or("");
    let to_sh = snapshot_etag_hash(&snap, "/interdiff/to_snapshot_hash").unwrap_or("");
    diff_snapshot_etag_resp(&ctx, &method, &headers, auth.as_ref(), &snap,
        DiffEtagOpts { snapshot_hash: sh, extra: &[from_sh, to_sh], pre_stamp, include_waiting: false, bounded: false, sandbox_csp: false }).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureBody {
    change_ref: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    include_untracked: Option<bool>,
    #[serde(default)]
    patch: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    repo_root: Option<String>,
}

async fn handle_post_snapshot(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let Some((ctx, raw)) = ReqCtx::open_write(&s, &headers, auth.as_ref(), &q, &bytes, "diff snapshot capture").await? else {
        return Ok(disabled_resp());
    };
    let req: CaptureBody = serde_json::from_value(raw).map_err(|e| ApiErr::bad(format!("invalid capture JSON: {e}")))?;
    if req.patch.as_ref().is_some_and(|p| p.len() > MAX_INLINE_BLOB_BYTES) {
        return Err(too_large("patch exceeds 2 MiB limit"));
    }
    let tbl = discover_providers(&ctx, false).await?;
    let rt = resolve_diff_target(&ctx, &tbl, &req.change_ref, req.repo_root).await?;
    if rt.provider.builtin_diff {
        let mut p = ctx.store_map();
        p.insert("change_ref".into(), json!(rt.change_ref));
        put_opt(&mut p, "label", req.label);
        put_opt(&mut p, "include_untracked", req.include_untracked);
        put_opt(&mut p, "patch", req.patch.or(rt.inline_patch));
        put_opt(&mut p, "title", req.title);
        return Ok(json_ok(StatusCode::OK, ctx.diff("diff/capture", "diff_capture", Value::Object(p)).await?));
    }
    if req.patch.is_some() || req.title.is_some() {
        return Err(ApiErr::bad("'patch' and 'title' are only supported for patch: capture"));
    }
    if !rt.provider.has_cap("local_snapshots") {
        return Err(ApiErr::bad(format!("diff_provider '{}' does not support local_snapshots", rt.provider.id)));
    }
    let mut p = Map::from_iter([("change_ref".into(), json!(rt.change_ref))]);
    put_opt(&mut p, "label", req.label);
    put_opt(&mut p, "include_untracked", req.include_untracked);
    put_opt(&mut p, "repo_root", rt.repo_root.as_deref());
    let rev_meta = ctx.rpc(&rt.provider, "diff_provider/snapshot_capture", Value::Object(p)).await?;
    let rev_id = rev_meta.get("rev_id").and_then(Value::as_str).ok_or_else(|| bad_gw("snapshot_capture omitted rev_id"))?;
    let ingested = resolve_external_snapshot(&ctx, &rt, Some(rev_id), None, true).await?;
    let ck = ingested.get("change_key").and_then(Value::as_str).unwrap_or("");
    Ok(json_ok(StatusCode::OK, json!({ "change_ref": rt.change_ref, "change_key": ck, "rev": rev_meta, "created": true })))
}

async fn handle_blob_payload(ctx: &ReqCtx<'_>, path: &str, want_raw: bool, mut blob: Value) -> Result<Response, ApiErr> {
    require_schema_v1("diff_provider/blob", &blob)?;
    let obj = blob.as_object_mut().ok_or_else(|| bad_gw("diff_provider/blob must return an object"))?;
    if !matches!(obj.get("side").and_then(Value::as_str), Some("old" | "new")) {
        return Err(bad_gw("diff_provider/blob invalid side (expected 'old' or 'new')"));
    }
    let mime = obj.get("mime_type").and_then(Value::as_str).unwrap_or("application/octet-stream").to_string();
    let declared_size = obj.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
    let max_b64 = MAX_INLINE_BLOB_BYTES.div_ceil(3) * 4 + 16;
    let decoded = match obj.remove("data_base64") {
        None | Some(Value::Null) => None,
        Some(Value::String(b64)) => {
            if b64.len() > max_b64 {
                return Err(too_large("blob payload exceeds 2 MiB limit"));
            }
            let bytes = B64.decode(b64.trim()).map_err(|e| bad_gw(format!("invalid blob base64: {e}")))?;
            if bytes.len() > MAX_INLINE_BLOB_BYTES {
                return Err(too_large("blob payload exceeds 2 MiB limit"));
            }
            let sha = hex::encode(Sha256::digest(&bytes));
            if let Some(exp) = obj.get("sha256").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                if !exp.eq_ignore_ascii_case(&sha) {
                    return Err(bad_gw("blob sha256 does not match decoded payload"));
                }
            }
            obj.insert("sha256".into(), json!(sha));
            obj.insert("size_bytes".into(), json!(bytes.len()));
            Some((bytes, b64))
        }
        Some(_) => return Err(bad_gw("blob data_base64 must be a string")),
    };
    if let Some((bytes, b64)) = decoded {
        if want_raw {
            return raw_blob_resp(&mime, path, bytes);
        }
        let safe = is_safe_inline_image_strict(&mime, path, Some(&bytes));
        obj.insert("safe_inline_image".into(), Value::Bool(safe));
        if !bytes.is_empty() && !ctx.dc.read_only {
            let base_mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            let store_mime = if !safe && is_safe_inline_image(&base_mime) {
                "application/octet-stream".to_string()
            } else {
                mime
            };
            let (store, caller, fname) = (
                ctx.target.store.clone(),
                ctx.dc.caller.clone(),
                path.rsplit('/').next().unwrap_or("blob").to_string(),
            );
            let stored = blocking(move || {
                store_blob_bytes_as(&store, &caller, Some(&store_mime), Some(&fname), &bytes).map(|(m, _)| m).map_err(ApiErr::from)
            })
            .await?;
            obj.insert("blob_ref".into(), json!(format!("{ID_PREFIX_BLOB}{}", stored.id)));
        } else if safe && b64.len() + 4096 <= MAX_INLINE_BLOB_BYTES {
            obj.insert("data_base64".into(), Value::String(b64));
        }
        return bounded_json(&blob, true);
    }
    if declared_size > MAX_INLINE_BLOB_BYTES as u64 {
        if want_raw {
            return Err(too_large("blob exceeds 2 MiB limit"));
        }
        obj.insert("oversized".into(), Value::Bool(true));
        obj.insert("safe_inline_image".into(), Value::Bool(false));
        return bounded_json(&blob, true);
    }
    if want_raw {
        let rref = obj.get("blob_ref").and_then(Value::as_str).ok_or_else(|| ApiErr::not_found("blob missing blob_ref"))?;
        let id = validate_blob_id(rref.strip_prefix(ID_PREFIX_BLOB).unwrap_or(rref)).map_err(ApiErr::bad)?;
        let store = ctx.target.store.clone();
        let stored = blocking(move || {
            get_blob_from_store(&store, &id).map_err(ApiErr::from)?.ok_or_else(|| ApiErr::not_found(format!("blob '{id}' not found")))
        })
        .await?;
        return raw_blob_resp(&stored.meta.mime_type, path, stored.data);
    }
    obj.insert("safe_inline_image".into(), Value::Bool(is_safe_inline_image_strict(&mime, path, None)));
    bounded_json(&blob, true)
}

async fn handle_get_file(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else { return Ok(disabled_resp()) };
    let (raw_ref, path) = (q_req(&q, "change_ref")?, validate_rel_path(&q_req(&q, "path")?)?);
    let (kind, snap_hash, repo_root) = (q_str(&q, "kind").unwrap_or_else(|| "diff".into()), q_str(&q, "snapshot_hash"), q_str(&q, "repo_root"));
    let ro_s = if ctx.dc.read_only { "1" } else { "0" };
    let auth_ref = auth.as_ref().map(|e| &e.0);
    let cref_key = parse_change_ref(&raw_ref).map(|p| p.canonical).unwrap_or_else(|_| raw_ref.clone());
    let pre_stamp = match (kind.as_str(), snap_hash.as_deref()) {
        ("diff", Some(sh)) => {
            let (ws, cur, lim) = (if q_bool(&q, "ignore_whitespace")?.unwrap_or(false) { "1" } else { "0" }, q_str(&q, "cursor"), q_usize(&q, "limit")?.map(|n| n.to_string()).unwrap_or_default());
            let qp = [("ep", "file"), ("k", "diff"), ("cr", &cref_key), ("sh", sh), ("p", &path), ("ws", ws), ("c", cur.as_deref().unwrap_or("")), ("l", &lim), ("rr", repo_root.as_deref().unwrap_or("")), ("ro", ro_s)];
            match crate::rev_table::precheck_diff_store_get(&s, &ctx.target, (&method, &headers, auth_ref), false, &qp).await? { Ok(st) => Some(st), Err(nm) => return Ok(nm) }
        }
        ("context" | "blame", Some(sh)) => {
            let (side, start, end) = (parse_diff_side(q.get("side").map(String::as_str))?, q_u32(&q, "start")?, q_u32(&q, "end")?);
            let max_span = if kind == "context" { MAX_CONTEXT_LINES } else { MAX_BLAME_LINES };
            if start == 0 || end < start || end - start + 1 > max_span {
                return Err(ApiErr::bad(format!("invalid {kind} range {start}..={end} (max {max_span} lines)")));
            }
            let rng = format!("{side}:{start}:{end}");
            let qp = [("ep", "file"), ("k", &kind), ("cr", &cref_key), ("sh", sh), ("p", &path), ("r", &rng), ("rr", repo_root.as_deref().unwrap_or("")), ("ro", ro_s)];
            match crate::rev_table::precheck_diff_store_get(&s, &ctx.target, (&method, &headers, auth_ref), false, &qp).await? { Ok(st) => Some(st), Err(nm) => return Ok(nm) }
        }
        _ => None,
    };
    let tbl = discover_providers(&ctx, false).await?;
    let rt = resolve_diff_target(&ctx, &tbl, &raw_ref, repo_root).await?;

    match kind.as_str() {
        "diff" => {
            let (ig_ws, cursor, limit) = (q_bool(&q, "ignore_whitespace")?, q_str(&q, "cursor"), q_usize(&q, "limit")?);
            let mut p = if rt.provider.builtin_diff {
                ensure_inline_patch(&ctx, &rt).await?;
                let mut m = ctx.store_map();
                put_opt(&mut m, "snapshot_hash", snap_hash.as_deref());
                m
            } else {
                let sh = ensure_snapshot_hash(&ctx, &rt, snap_hash.clone()).await?;
                Map::from_iter([("snapshot_hash".into(), json!(sh))])
            };
            p.insert("change_ref".into(), json!(rt.change_ref));
            p.insert("path".into(), json!(path));
            put_opt(&mut p, "ignore_whitespace", ig_ws);
            put_opt(&mut p, "cursor", cursor.as_deref());
            put_opt(&mut p, "limit", limit);
            put_opt(&mut p, "repo_root", rt.repo_root.as_deref());
            let mut val = if rt.provider.builtin_diff {
                ctx.diff("diff/file", "diff_file", Value::Object(p)).await?
            } else {
                let fd = ctx.rpc(&rt.provider, "diff_provider/file_diff", Value::Object(p)).await?;
                require_schema_v1("diff_provider/file_diff", &fd)?;
                fd
            };
            if let Some(bin) = val.get_mut("binary").and_then(Value::as_object_mut) {
                let mime = bin.get("mime_type").and_then(Value::as_str).unwrap_or("");
                bin.insert("safe_inline_image".into(), Value::Bool(is_safe_inline_image_strict(mime, &path, None)));
            }
            let sh = snapshot_etag_hash(&val, "/snapshot_hash").or(snap_hash.as_deref());
            let ws_s = if ig_ws.unwrap_or(false) { "1" } else { "0" };
            let lim_s = limit.map(|n| n.to_string()).unwrap_or_default();
            diff_snapshot_etag_resp(&ctx, &method, &headers, auth.as_ref(), &val, DiffEtagOpts {
                snapshot_hash: sh, extra: &[&kind, &path, ws_s, cursor.as_deref().unwrap_or(""), &lim_s],
                pre_stamp, include_waiting: false, bounded: true, sandbox_csp: false,
            }).await
        }
        "context" | "blame" => {
            let side = parse_diff_side(q.get("side").map(String::as_str))?;
            let (start, end) = (q_u32(&q, "start")?, q_u32(&q, "end")?);
            let max_span = if kind == "context" { MAX_CONTEXT_LINES } else { MAX_BLAME_LINES };
            if start == 0 || end < start || end - start + 1 > max_span {
                return Err(ApiErr::bad(format!("invalid {kind} range {start}..={end} (max {max_span} lines)")));
            }
            if rt.provider.builtin_diff || !rt.provider.has_cap(&kind) {
                return Err(ApiErr::bad(format!("diff_provider '{}' does not support {kind}", rt.provider.id)));
            }
            let sh = ensure_snapshot_hash(&ctx, &rt, snap_hash).await?;
            let mut p = Map::from_iter([
                ("change_ref".into(), json!(rt.change_ref)), ("snapshot_hash".into(), json!(sh)),
                ("path".into(), json!(path)), ("side".into(), json!(side)),
                ("start".into(), json!(start)), ("end".into(), json!(end)),
            ]);
            put_opt(&mut p, "repo_root", rt.repo_root.as_deref());
            let rpc_method = if kind == "context" { "diff_provider/context" } else { "diff_provider/blame" };
            let val = ctx.rpc(&rt.provider, rpc_method, Value::Object(p)).await?;
            if kind == "context" {
                require_schema_v1(rpc_method, &val)?;
            }
            let range = format!("{side}:{start}:{end}");
            diff_snapshot_etag_resp(&ctx, &method, &headers, auth.as_ref(), &val,
                DiffEtagOpts { snapshot_hash: Some(sh.as_str()), extra: &[&kind, &path, &range], pre_stamp, include_waiting: false, bounded: true, sandbox_csp: false }).await
        }
        "blob" => {
            let side = parse_diff_side(q.get("side").map(String::as_str))?;
            let want_raw = q_bool(&q, "raw")?.unwrap_or(false);
            if rt.provider.builtin_diff || !rt.provider.has_cap("blobs") {
                return Err(ApiErr::bad(format!("diff_provider '{}' does not support blobs", rt.provider.id)));
            }
            let sh = ensure_snapshot_hash(&ctx, &rt, snap_hash).await?;
            let mut p = Map::from_iter([
                ("change_ref".into(), json!(rt.change_ref)), ("snapshot_hash".into(), json!(sh)),
                ("path".into(), json!(path)), ("side".into(), json!(side)),
            ]);
            put_opt(&mut p, "repo_root", rt.repo_root.as_deref());
            let blob = ctx.rpc(&rt.provider, "diff_provider/blob", Value::Object(p)).await?;
            handle_blob_payload(&ctx, &path, want_raw, blob).await
        }
        other => Err(ApiErr::bad(format!("invalid file kind '{other}': expected diff, context, blame, or blob"))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TourBody {
    change_ref: String,
    #[serde(default)]
    snapshot_hash: Option<String>,
    #[serde(default)]
    base_snapshot_hash: Option<String>,
    #[serde(default)]
    candidate: Option<Value>,
    #[serde(default)]
    force_rebuild: Option<bool>,
    #[serde(default)]
    repo_root: Option<String>,
}

async fn run_tour_value(ctx: &ReqCtx<'_>, mut req: TourBody) -> Result<(Value, bool), ApiErr> {
    let tbl = discover_providers(ctx, false).await?;
    let rt = resolve_diff_target(ctx, &tbl, &req.change_ref, req.repo_root).await?;
    let mut mutable_unpinned = false;
    if rt.provider.builtin_diff {
        ensure_inline_patch(ctx, &rt).await?;
    } else if req.snapshot_hash.is_none() && req.candidate.is_none() {
        let mut sp = ctx.store_map();
        sp.insert("change_ref".into(), json!(rt.change_ref));
        let cached_mut = ctx
            .diff("diff/snapshot", "diff_snapshot", Value::Object(sp))
            .await
            .ok()
            .is_some_and(|sn| sn.get("mutable").and_then(Value::as_bool) == Some(true));
        if cached_mut {
            if ctx.dc.read_only {
                // Read-only callers cannot re-ingest a live mutable snapshot, so suppress ETags.
                mutable_unpinned = true;
            } else {
                let live = resolve_external_snapshot(ctx, &rt, None, None, true).await?;
                req.snapshot_hash = snapshot_etag_hash(&live, "/rev/snapshot_hash").map(str::to_string);
            }
        }
    }
    let candidate = req.candidate.as_ref().filter(|c| !c.is_null() && is_zero_tool_candidate(c));
    let (mut ingested, mut try_cand) = (false, candidate.is_some());
    loop {
        let mut p = ctx.store_map();
        p.insert("change_ref".into(), json!(rt.change_ref));
        put_opt(&mut p, "snapshot_hash", req.snapshot_hash.as_deref());
        put_opt(&mut p, "base_snapshot_hash", req.base_snapshot_hash.as_deref());
        put_opt(&mut p, "force_rebuild", req.force_rebuild);
        put_opt(&mut p, "repo_root", rt.repo_root.as_deref());
        put_opt(&mut p, "candidate", if try_cand { candidate } else { None });
        match ctx.diff("diff/tour", "diff_tour", Value::Object(p)).await {
            Ok(tour) if is_tour_verified(&tour) => return Ok((tour, mutable_unpinned)),
            Ok(_) if try_cand => try_cand = false,
            Ok(_) => return Err(internal_err("diff/tour returned unverified coverage receipt")),
            Err(err) if err.0 == StatusCode::NOT_FOUND && !rt.provider.builtin_diff && !ctx.dc.read_only && !ingested => {
                ingested = true;
                let snap = resolve_external_snapshot(ctx, &rt, None, None, true).await?;
                if req.snapshot_hash.as_deref().is_some_and(|want| {
                    snap.pointer("/rev/snapshot_hash").and_then(Value::as_str) != Some(want)
                }) {
                    return Err(err);
                }
            }
            Err(err) if try_cand && matches!(err.0, StatusCode::BAD_REQUEST | StatusCode::INTERNAL_SERVER_ERROR) => {
                try_cand = false;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn handle_get_tour(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else { return Ok(disabled_resp()) };
    let (change_ref, snap_hash, base_sh, repo_root) = (q_req(&q, "change_ref")?, q_str(&q, "snapshot_hash"), q_str(&q, "base_snapshot_hash"), q_str(&q, "repo_root"));
    let pre_stamp = if let Some(ref sh) = snap_hash {
        let cref_key = parse_change_ref(&change_ref).map(|p| p.canonical).unwrap_or_else(|_| change_ref.clone());
        let ro_s = if ctx.dc.read_only { "1" } else { "0" };
        let qp = [("ep", "tour"), ("cr", &cref_key), ("sh", sh), ("bsh", base_sh.as_deref().unwrap_or("")), ("rr", repo_root.as_deref().unwrap_or("")), ("ro", ro_s)];
        match crate::rev_table::precheck_diff_store_get(&s, &ctx.target, (&method, &headers, auth.as_ref().map(|e| &e.0)), false, &qp).await? { Ok(st) => Some(st), Err(nm) => return Ok(nm) }
    } else { None };
    let (tour, mutable_unpinned) = run_tour_value(&ctx, TourBody {
        change_ref, snapshot_hash: snap_hash, base_snapshot_hash: base_sh.clone(), candidate: None, force_rebuild: None, repo_root,
    }).await?;
    let sh = (!mutable_unpinned).then(|| snapshot_etag_hash(&tour, "/snapshot_hash")).flatten();
    diff_snapshot_etag_resp(
        &ctx, &method, &headers, auth.as_ref(), &tour,
        DiffEtagOpts { snapshot_hash: sh, extra: &["tour", base_sh.as_deref().unwrap_or("")], pre_stamp, include_waiting: false, bounded: false, sandbox_csp: false },
    ).await
}

async fn handle_post_tour(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let Some((ctx, raw)) = ReqCtx::open_write(&s, &headers, auth.as_ref(), &q, &bytes, "diff tour").await? else {
        return Ok(disabled_resp());
    };
    let req: TourBody = serde_json::from_value(raw).map_err(|e| ApiErr::bad(format!("invalid diff tour JSON: {e}")))?;
    let (tour, _) = run_tour_value(&ctx, req).await?;
    Ok(json_ok(StatusCode::OK, tour))
}

async fn handle_get_review(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else { return Ok(disabled_resp()) };
    let parsed = parse_change_ref(&q_req(&q, "change_ref")?)?;
    let (snap_hash, unresolved_only) = (q_str(&q, "snapshot_hash"), q_bool(&q, "unresolved_only")?);
    let (kind, author_kind) = (q_str(&q, "kind"), q_str(&q, "author_kind"));
    let unres_s = match unresolved_only { Some(true) => "1", Some(false) => "0", None => "" };
    let ro_s = if ctx.dc.read_only { "1" } else { "0" };
    let qp = [
        ("ep", "review"), ("cr", parsed.canonical.as_str()), ("sh", snap_hash.as_deref().unwrap_or("")),
        ("unres", unres_s), ("kind", kind.as_deref().unwrap_or("")), ("ak", author_kind.as_deref().unwrap_or("")), ("ro", ro_s),
    ];
    let pre_stamp = match crate::rev_table::precheck_diff_store_get(&s, &ctx.target, (&method, &headers, auth.as_ref().map(|e| &e.0)), true, &qp).await? {
        Ok(st) => st, Err(not_mod) => return Ok(not_mod),
    };
    let mut p = ctx.store_map();
    p.insert("change_ref".into(), json!(parsed.canonical));
    put_opt(&mut p, "snapshot_hash", snap_hash.as_deref());
    put_opt(&mut p, "unresolved_only", unresolved_only);
    put_opt(&mut p, "kind", kind.as_deref());
    put_opt(&mut p, "author_kind", author_kind.as_deref());
    let resp = ctx.diff("diff/review", "diff_review", Value::Object(p)).await?;
    let projected = project_review_waits(&ctx.target.store, resp).await?;
    let opts = DiffEtagOpts { snapshot_hash: Some("review"), extra: &[], pre_stamp: Some(pre_stamp), include_waiting: true, bounded: false, sandbox_csp: false };
    diff_snapshot_etag_resp(&ctx, &method, &headers, auth.as_ref(), &projected, opts).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncBody {
    #[serde(default)]
    change_ref: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    delta: Option<Value>,
}

async fn handle_post_sync(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let Some((ctx, raw)) = ReqCtx::open_write(&s, &headers, auth.as_ref(), &q, &bytes, "diff sync").await? else {
        return Ok(disabled_resp());
    };
    let req: SyncBody = serde_json::from_value(raw).map_err(|e| ApiErr::bad(format!("invalid diff sync JSON: {e}")))?;
    let delta = match req.delta.filter(|v| !v.is_null()) {
        Some(d) => {
            if !d.is_object() {
                return Err(ApiErr::bad("'delta' must be a JSON object"));
            }
            if let Some(ref cref) = req.change_ref {
                let parsed = parse_change_ref(cref)?;
                if d.pointer("/review/change_ref").and_then(Value::as_str) != Some(parsed.canonical.as_str()) {
                    return Err(ApiErr::bad("change_ref does not match delta.review.change_ref"));
                }
            }
            d
        }
        None => {
            let raw_ref = req.change_ref.as_deref().and_then(|v| opt_trimmed(Some(v)))
                .ok_or_else(|| ApiErr::bad("diff sync requires 'change_ref' or 'delta'"))?;
            let parsed = parse_change_ref(&raw_ref)?;
            let rev_tbl = discover_providers(&ctx, true).await?;
            let prov = rev_tbl.routes.get(&parsed.route_key).ok_or_else(|| {
                ApiErr::not_found(format!("no enabled review_provider for scheme '{}'", parsed.route_key))
            })?;
            let (mut cursor, mut etag) = (req.cursor, req.etag);
            if cursor.is_none() && etag.is_none() && prov.has_cap("incremental_sync") {
                if let Ok(rv) = ctx.read_review(&parsed.canonical).await {
                    cursor = rv.pointer("/review/sync_cursor").and_then(Value::as_str).map(str::to_string);
                    etag = rv.pointer("/review/etag").and_then(Value::as_str).map(str::to_string);
                }
            }
            let mut p = Map::from_iter([("change_ref".into(), json!(parsed.canonical))]);
            put_opt(&mut p, "cursor", cursor);
            put_opt(&mut p, "etag", etag);
            put_opt(&mut p, "limit", req.limit);
            let d = ctx.rpc(prov, "review_provider/sync", Value::Object(p)).await?;
            require_schema_v1("review_provider/sync", &d)?;
            d
        }
    };
    let mut ing = ctx.store_map();
    ing.insert("delta".into(), delta);
    let resp = ctx.diff("diff/ingest_review", "diff_ingest_review", Value::Object(ing)).await?;
    let store = ctx.target.store.clone();
    let resp = blocking(move || {
        let tags = node_tags(&store, resp.get("review_id").and_then(Value::as_str))?;
        with_waiting_on_json(&resp, &tags)
    })
    .await?;
    Ok(json_ok(StatusCode::OK, resp))
}

async fn handle_get_progress(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else { return Ok(disabled_resp()) };
    let parsed = parse_change_ref(&q_req(&q, "change_ref")?)?;
    let qp = [("ep", "progress"), ("cr", parsed.canonical.as_str()), ("ro", if ctx.dc.read_only { "1" } else { "0" })];
    let pre_stamp = match crate::rev_table::precheck_diff_store_get(&s, &ctx.target, (&method, &headers, auth.as_ref().map(|e| &e.0)), false, &qp).await? {
        Ok(st) => st, Err(not_mod) => return Ok(not_mod),
    };
    let rv = ctx.read_review(&parsed.canonical).await?;
    let body = json!({
        "schema_version": SCHEMA_V1,
        "change_ref": rv.get("change_ref").cloned().unwrap_or_else(|| json!(parsed.canonical)),
        "change_key": rv.get("change_key").cloned().unwrap_or(Value::Null),
        "progress": rv.get("progress").cloned().unwrap_or(Value::Null),
    });
    let opts = DiffEtagOpts { snapshot_hash: Some("progress"), extra: &[], pre_stamp: Some(pre_stamp), include_waiting: false, bounded: false, sandbox_csp: false };
    diff_snapshot_etag_resp(&ctx, &method, &headers, auth.as_ref(), &body, opts).await
}

async fn handle_post_progress(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let Some((ctx, mut body)) = ReqCtx::open_write(&s, &headers, auth.as_ref(), &q, &bytes, "diff progress").await? else {
        return Ok(disabled_resp());
    };
    ctx.set_store(body.as_object_mut().ok_or_else(|| ApiErr::bad("request body must be an object"))?);
    Ok(json_ok(StatusCode::OK, ctx.diff("diff/progress", "diff_progress", body).await?))
}

async fn enforce_submit_trust_gate(ctx: &ReqCtx<'_>, obj: &Map<String, Value>) -> Result<(), ApiErr> {
    let caller = &ctx.dc.caller;
    if caller.is_human() {
        return Ok(());
    }
    if obj.get("selected_comments").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
        return Err(forbidden(format!(
            "permission denied: non-human caller '{}' cannot spawn tasks from existing/external review comments",
            caller.principal
        )));
    }
    let spawns = obj.get("drafts").and_then(Value::as_array).is_some_and(|ds| {
        ds.iter().filter_map(Value::as_object).any(|m| {
            m.get("spawn_task").and_then(Value::as_bool)
                .unwrap_or_else(|| m.get("kind").and_then(Value::as_str).unwrap_or("action") == "action")
        })
    });
    if !spawns {
        return Ok(());
    }
    let tid = obj.get("reviewed_task_id").and_then(Value::as_str).and_then(|v| opt_trimmed(Some(v)));
    let ok = match tid {
        Some(tid) if ctx.cat.diff_cfg.allow_agent_self_task_spawn && caller.is_agent() => {
            let (store, principal) = (ctx.target.store.clone(), caller.principal.clone());
            blocking(move || {
                Ok(store.node_get(&tid).map_err(ApiErr::from)?.is_some_and(|n| {
                    !n.deleted && n.tags.iter().any(|t| t == TAG_TASK) && n.owner == principal
                }))
            })
            .await?
        }
        _ => false,
    };
    if !ok {
        return Err(forbidden(format!(
            "permission denied: only human callers may spawn tasks from diff comments (caller '{}')",
            caller.principal
        )));
    }
    Ok(())
}

async fn handle_post_reviews(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let Some((ctx, mut body)) = ReqCtx::open_write(&s, &headers, auth.as_ref(), &q, &bytes, "diff review submit").await? else {
        return Ok(disabled_resp());
    };
    let op_id = extract_client_op_id(&headers, &mut body, &[])?
        .ok_or_else(|| ApiErr::bad("POST /api/diff/reviews requires 'client_op_id' or 'Idempotency-Key'"))?;
    let obj = body.as_object_mut().ok_or_else(|| ApiErr::bad("request body must be an object"))?;
    enforce_submit_trust_gate(&ctx, obj).await?;
    obj.insert("client_op_id".into(), json!(op_id));
    ctx.set_store(obj);

    // `diff/submit_review` owns the Store `reserve_op`/`complete_op` row for `(caller, client_op_id)`.
    let mtx = dedupe_lock(&ctx.target.store_id, &ctx.dc.caller.principal, &op_id);
    let _lock = mtx.lock().await;
    match ctx.diff("diff/submit_review", "diff_submit_review", body).await {
        Ok(resp) => Ok(json_ok(StatusCode::OK, resp)),
        Err(err) if err.0 == StatusCode::CONFLICT && is_idempotency_mismatch(&err.1) => {
            let (st, payload) = idempotency_mismatch_pair(err.1);
            Ok(json_ok(st, payload))
        }
        Err(err) => Err(err),
    }
}

struct CommentOp {
    id: String,
    bytes: Bytes,
    method: &'static str,
    tool: &'static str,
    wait_fields: &'static [&'static str],
}

async fn run_comment_op(
    s: &AppState,
    headers: &HeaderMap,
    auth: Option<&Extension<AuthContext>>,
    q: &HashMap<String, String>,
    op: CommentOp,
) -> Result<Response, ApiErr> {
    let Some((ctx, mut body)) = ReqCtx::open_write(s, headers, auth, q, &op.bytes, op.method).await? else {
        return Ok(disabled_resp());
    };
    let cid = op.id.trim().to_string();
    if cid.is_empty() || cid.chars().any(char::is_control) {
        return Err(ApiErr::bad("invalid comment id"));
    }
    let op_id = extract_client_op_id(headers, &mut body, &[])?;
    {
        let obj = body.as_object_mut().ok_or_else(|| ApiErr::bad("request body must be an object"))?;
        if obj.get("comment_id").filter(|v| !v.is_null()).is_some_and(|v| v.as_str() != Some(cid.as_str())) {
            return Err(ApiErr::bad("body comment_id does not match URL path id"));
        }
        obj.insert("comment_id".into(), json!(cid));
    }
    let req_hash = op_id.as_ref().map(|_| sha256_hex_json(&json!({ "op": op.method, "comment_id": &cid, "body": &body })));
    if let Some(obj) = body.as_object_mut() {
        ctx.set_store(obj);
    }
    let (st, payload) = run_reserved_op(&ctx, op_id.as_deref().zip(req_hash.as_deref()), || async {
        let resp = ctx.diff(op.method, op.tool, body).await?;
        project_field_waits(&ctx.target.store, resp, op.wait_fields).await
    })
    .await?;
    Ok(json_ok(st, payload))
}

async fn handle_post_reply(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_comment_op(&s, &headers, auth.as_ref(), &q, CommentOp { id, bytes, method: "diff/reply", tool: "diff_comment_reply", wait_fields: &["reply"] }).await
}

async fn handle_post_addressed(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_comment_op(&s, &headers, auth.as_ref(), &q, CommentOp { id, bytes, method: "diff/addressed", tool: "diff_mark_addressed", wait_fields: &["comment", "staged_reply"] }).await
}

async fn handle_post_resolve(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_comment_op(&s, &headers, auth.as_ref(), &q, CommentOp { id, bytes, method: "diff/resolve", tool: "diff_comment_resolve", wait_fields: &["comment"] }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::plugin::{PluginGroupDecl, ToolDecl};

    fn ok<T>(r: Result<T, ApiErr>) -> T {
        r.unwrap_or_else(|e| panic!("unexpected {}: {}", e.0, e.1))
    }

    #[test]
    fn timeout_resolution_honors_manifest_config_and_300s_cap() {
        let mut spec = PluginSpec { name: "mock".into(), ..Default::default() };
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_secs(15));
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, Some(180_000))), Duration::from_secs(180));
        spec.config = json!({ "command_timeout_ms": 200 });
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_millis(200));
        spec.config = Value::Null;
        spec.groups.push(PluginGroupDecl {
            name: "mock".into(),
            config_schema: Some(json!({ "properties": {
                "command_timeout_ms": { "default": 60_000 },
                "diff_timeout_ms": { "default": 120_000 }
            }})),
            ..Default::default()
        });
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_secs(120));
        spec.tools.push(ToolDecl {
            name: "mock_sync".into(), description: "sync".into(), parameters: json!({}),
            timeout_ms: Some(130_000), door: None, command: None, ui_renderer: None,
        });
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_secs(130));
        spec.config = json!({ "command_timeout_ms": 45_000 });
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_secs(120));
        spec.config = json!({ "command_timeout_ms": 60_000, "diff_timeout_ms": 240_000 });
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_secs(240));
        spec.config = json!({ "diff_timeout_ms": 500_000 });
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_secs(300));
        spec.config = json!({ "rpc_timeout_ms": 250 });
        assert_eq!(ok(resolve_plugin_rpc_timeout(&spec, None)), Duration::from_millis(250));
        spec.config = json!({ "command_timeout_ms": "bad" });
        assert!(resolve_plugin_rpc_timeout(&spec, None).is_err());
    }

    #[test]
    fn route_table_fails_closed_on_unordered_duplicates_and_orders_later_wins() {
        let mk = |plugin: &str, id: &str| ProviderEntry {
            plugin: plugin.into(), id: id.into(), schemes: vec!["review:demo".into()],
            caps: Map::new(), raw: json!({}), timeout: Duration::from_secs(15), builtin_diff: false,
        };
        let (a, b) = (mk("plug_a", "alpha"), mk("plug_b", "beta"));
        assert_eq!(build_route_table("DiffProvider", &[a.clone(), b.clone()], &[]).err().unwrap().0, StatusCode::CONFLICT);
        assert_eq!(ok(build_route_table("DiffProvider", &[a.clone(), b.clone()], &["alpha".into(), "beta".into()]))["review:demo"].id, "beta");
        assert_eq!(ok(build_route_table("DiffProvider", &[a, b], &["alpha".into()]))["review:demo"].id, "alpha");
        let (sa, sb) = (mk("plug_a", "demo"), mk("plug_b", "demo"));
        assert!(build_route_table("DiffProvider", &[sa.clone(), sb.clone()], &[]).is_err());
        assert_eq!(ok(build_route_table("DiffProvider", &[sa, sb], &["plug_b".into()]))["review:demo"].plugin, "plug_b");
    }

    #[test]
    fn strict_side_and_svg_guards() {
        assert_eq!(ok(parse_diff_side(Some("old"))), "old");
        assert_eq!(ok(parse_diff_side(Some("new"))), "new");
        assert!(parse_diff_side(Some("left")).is_err());
        assert!(parse_diff_side(Some("right")).is_err());
        assert!(!is_safe_inline_image_strict("image/svg+xml", "a.svg", None));
        assert!(!is_safe_inline_image_strict("image/png", "a.svg", None));
        assert!(!is_safe_inline_image_strict("image/png", "a.png", Some(b"<svg></svg>")));
        assert!(is_safe_inline_image_strict("image/png", "a.png", Some(b"\x89PNG\r\n\x1a\n")));
    }

    #[test]
    fn catalog_cache_reuses_across_unrelated_writes_and_invalidates_on_config_table_and_manifest() {
        use impromptu_services::plugin_bridge::set_plugin_enabled;
        use impromptu_store::{in_memory_store, NodePutReq};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("plugins");
        let write_plug = |name: &str, body: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("plugin.toml"), body).unwrap();
        };
        let mk_prov = |ms: u64| {
            format!(
                "name = \"prov\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
                 handshake = true\n[contracts]\ndiff_provider = 1\n[capabilities]\nallow = []\n\
                 [[groups]]\nname = \"prov\"\nscope = \"agent\"\nkind = \"capability\"\ndefault_enabled = true\n\
                 [groups.config_schema]\ntype = \"object\"\n\"x-section\" = \"plugins.prov\"\n\
                 [groups.config_schema.properties]\ncommand_timeout_ms = {{ type = \"integer\", default = {ms} }}\n"
            )
        };
        write_plug("diff", "name = \"diff\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
            handshake = true\n[capabilities]\nallow = []\n\
            [[groups]]\nname = \"diff\"\nscope = \"agent\"\nkind = \"capability\"\ndefault_enabled = true\n\
            [groups.config_schema]\ntype = \"object\"\n\"x-section\" = \"plugins.diff\"\n\
            [groups.config_schema.properties]\nprovider_priority = { type = \"array\", items = { type = \"string\" } }\n");
        write_plug("prov", &mk_prov(250));
        write_plug("idle", "name = \"idle\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\nhandshake = true\n[capabilities]\nallow = []\n");
        let roots = vec![root.join("diff"), root.join("prov"), root.join("idle")];
        let cfg = tmp.path().join("config.toml");
        std::fs::write(&cfg, "[plugins.diff]\nenabled = true\nprovider_priority = [\"a\", \"b\"]\n[plugins.prov]\nenabled = true\n[plugins.idle]\nenabled = true\n").unwrap();

        let (active, target) = (in_memory_store(), in_memory_store());
        let caller = Caller::new("human:owner");
        let boot_id = format!("diff-cat-test-{}", tmp.path().display());
        let builds = || *lock_or_recover(CATALOG_BUILDS.get().unwrap()).get(&boot_id).unwrap_or(&0);
        let load = |ts: &Store, tp: &str, cold: bool| {
            ok(load_diff_catalog_sync(CatalogLoadInput {
                key: CatalogKey {
                    boot_id: boot_id.clone(), active_path: tmp.path().join("a.db"),
                    target_path: tmp.path().join(tp), cfg_path: Some(cfg.clone()),
                    user_overlay: None, roots: roots.clone(), builtins: Vec::new(),
                },
                active_store: active.clone(), target_store: ts.clone(), rev_fence: None, cold,
            }))
        };

        let c1 = load(&active, "a.db", true).expect("diff enabled");
        assert_eq!(builds(), 1);
        assert_eq!(c1.target_store_uid.as_deref(), Some(active.sync_meta().unwrap().store_uid.as_str()));
        assert_eq!(c1.candidates.len(), 1);
        assert_eq!(c1.candidates[0].timeout, Duration::from_millis(250));
        assert_eq!(c1.diff_cfg.provider_priority, vec!["a", "b"]);

        // Warm hit + unrelated Store write do not rebuild catalog.
        let _ = active.node_put(&caller, NodePutReq { id: Some("n1".into()), tags: vec!["note".into()], body: json!({}), ..Default::default() }).unwrap();
        assert_eq!(load(&active, "a.db", false).unwrap().candidates.len(), 1);
        assert_eq!(builds(), 1);

        // Same-length config.toml rewrite invalidates immediately.
        std::fs::write(&cfg, "[plugins.diff]\nenabled = true\nprovider_priority = [\"b\", \"a\"]\n[plugins.prov]\nenabled = true\n[plugins.idle]\nenabled = true\n").unwrap();
        assert_eq!(load(&active, "a.db", false).unwrap().diff_cfg.provider_priority, vec!["b", "a"]);
        assert_eq!(builds(), 2);

        // Same-length candidate plugin.toml edit and non-candidate contract edit invalidate.
        write_plug("prov", &mk_prov(900));
        assert_eq!(load(&active, "a.db", false).unwrap().candidates[0].timeout, Duration::from_millis(900));
        assert_eq!(builds(), 3);
        write_plug("idle", "name = \"idle\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\nhandshake = true\n[contracts]\ndiff_provider = 1\n[capabilities]\nallow = []\n");
        assert_eq!(load(&active, "a.db", false).unwrap().candidates.len(), 2);
        assert_eq!(builds(), 4);

        // `plugins` table toggle invalidates on active store and distinct target store.
        set_plugin_enabled(&active, &caller, "prov", Some(false)).unwrap();
        assert_eq!(load(&active, "a.db", false).unwrap().candidates.len(), 1);
        assert_eq!(builds(), 5);
        set_plugin_enabled(&active, &caller, "diff", Some(false)).unwrap();
        assert!(load(&active, "a.db", false).is_none());
        assert_eq!(builds(), 6);
        set_plugin_enabled(&active, &caller, "diff", Some(true)).unwrap();
        let _ = seed_and_list_plugins_with_builtins(&target, Some(&cfg), &roots, &[]).unwrap();
        let ct = load(&target, "b.db", false).expect("target diff enabled");
        assert_eq!(ct.target_store_uid.as_deref(), Some(target.sync_meta().unwrap().store_uid.as_str()));
        let b_before = builds();
        assert!(load(&target, "b.db", false).is_some());
        assert_eq!(builds(), b_before);
        set_plugin_enabled(&target, &caller, "diff", Some(false)).unwrap();
        assert!(load(&target, "b.db", false).is_none());
        assert_eq!(builds(), b_before + 1);
    }
}
