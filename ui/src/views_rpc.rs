//! Thin, OSS-pure HTTP-to-OOP `PluginHost` relay for Views (`/api/views/*`).
//!
//! Zero dependency on `impromptu_views`: relays typed `views/*` RPCs (and per-caller `tools/call`
//! with out-of-band `trusted.caller` metadata for non-default principals), enforces `DeviceScope`,
//! human-only mutation gates, `?store_id=` scoping, `client_op_id` 2-phase idempotency, `404` when
//! `views` is disabled, viewer-scoped `Cache-Control: private, no-cache` + weak `ETag`/`304` on
//! cached `GET /api/views/{classes,instances}` (`private, no-store` on mutations, errors, and
//! other endpoints), and side-effect-free
//! read-only `GET /api/views/render` (`compile_view_spec_with_options` honoring `tainted_override`
//! plus strict symlink/traversal-safe root confinement for `imp.markdown@1` and `imp.frame@1`).

use crate::api_ops::{
    bounded_op_outcome, existing_reserved_op_pair, extract_client_op_id, idempotency_mismatch_pair,
    InflightOpGuard,
};
use crate::attachments::is_builtin_plugin_launchable;
use crate::auth::{is_http_untrusted, resolve_http_caller, AuthContext};
use crate::device_auth::DeviceScope;
use crate::flywheel_index::EncodedPayload;
use crate::multistore::{
    extract_and_strip_store_id, extract_store_id_param, resolve_target_store, MountedStore,
};
use crate::plugins::{
    is_plugin_record_config_disabled, load_plugin_config_root, load_spec_for_entry,
    seed_and_list_plugins_with_builtins,
};
use crate::server::{
    blocking, build_private_weak_etag_response, compute_viewer_etag_scope, json_ok, parse_req_json,
    weak_content_etag, ApiErr, AppState,
};
use crate::services::{db_file_stamp, path_lstat_stamp, DbFileStamp, PathMetaStamp};
use crate::surface_verify::verify_view_spec_json;
use crate::tasks_cache::{encode_json_payload, TasksConfigStamp};
use crate::ui_construct::{snapshot_store_sources, ui_assets_dir_for_config};
use crate::view_compiler::{
    compile_view_spec_with_options, sanitize_doc_id, validate_ui_document, MountMode, UiDocument,
    ViewCompileOptions,
};
use crate::ServerConfig;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use impromptu_core::config::opt_trimmed;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::exec::apply_host_config_and_groups_with_overlay;
use impromptu_core::plugin::{
    load_spec_from_path_with_overlay, lookup_builtin_plugin, HostContext, PluginSpec,
    METHOD_TOOLS_CALL,
};
use impromptu_services::plugin_bridge::PluginRecord;
use impromptu_services::plugin_host::PluginRunState;
use impromptu_store::{
    sha256_hex_json, Caller, ColType, CommitError, Node, OpCompletion, OpReserveResult, RowData,
    SqlVal, Store, StoreRead, StoreReadResult, StoreRecord, TableQuery, VersionedRow,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

#[path = "views_overlays.rs"]
mod overlays;
#[path = "views_render.rs"]
mod render;

const VIEWS_PLUGIN: &str = "views";
const VIEWS_DEFAULT_BIN: &str = "impromptu-views";
const VIEWS_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_VIEWS_BODY_BYTES: usize = 512 * 1024;
const MAX_VIEW_ASSET_BYTES: u64 = 64 * 1024;
const MAX_DEDUPE_LOCKS: usize = 512;
const MAX_CFG_CACHE: usize = 64;
const MAX_LIST_CACHE: usize = 128;
const MAX_LIST_SIG_NODES: usize = 500;
const VIEWS_CFG_CACHE_TTL: Duration = Duration::from_secs(30);
const VIEWS_LIST_CACHE_TTL: Duration = Duration::from_secs(60);

/// Registers all `/api/views/*` HTTP relay routes.
pub(crate) fn views_routes() -> Router<AppState> {
    let lim = || DefaultBodyLimit::max(MAX_VIEWS_BODY_BYTES);
    Router::new()
        .route("/api/views/classes", get(handle_list_classes).post(handle_save_class).layer(lim()))
        .route("/api/views/classes/{id}", get(handle_get_class))
        .route("/api/views/classes/{id}/approve-staged", post(overlays::handle_approve_staged).layer(lim()))
        .route("/api/views/classes/{id}/fork", post(handle_fork_class).layer(lim()))
        .route("/api/views/classes/{id}/revert", post(handle_revert_class).layer(lim()))
        .route("/api/views/classes/{id}/delete-plan", get(handle_delete_plan))
        .route("/api/views/classes/{id}/delete", post(handle_delete_class).layer(lim()))
        .route("/api/views/classes/{id}/restore", post(handle_restore_class).layer(lim()))
        .route(
            "/api/views/instances",
            get(handle_list_instances).post(handle_create_instance).layer(lim()),
        )
        .route("/api/views/instances/{id}", post(handle_update_instance).layer(lim()))
        .route("/api/views/instances/{id}/select", post(overlays::handle_select_instance).layer(lim()))
        .route("/api/views/instances/{id}/move", post(handle_move_instance).layer(lim()))
        .route("/api/views/instances/{id}/delete", post(handle_delete_instance).layer(lim()))
        .route("/api/views/render", get(handle_render))
        .route("/api/views/action", post(render::handle_view_action).layer(lim()))
        .merge(overlays::overlay_routes())
}

fn forbidden(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::FORBIDDEN, msg.into())
}

fn internal_err(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg.into())
}

fn private_json(status: StatusCode, body: Value) -> Response {
    let mut resp = json_ok(status, body);
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    h.insert(header::VARY, HeaderValue::from_static("Cookie, Authorization"));
    resp
}

fn disabled_resp() -> Response {
    private_json(
        StatusCode::NOT_FOUND,
        json!({
            "ok": false,
            "code": "E_PLUGIN_DISABLED",
            "error": "views plugin is disabled or unavailable",
        }),
    )
}

fn canonical_or_clean(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn clean_id(raw: &str, label: &str) -> Result<String, ApiErr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        return Err(ApiErr::bad(format!("invalid {label}")));
    }
    Ok(trimmed.to_string())
}

struct ViewsCaller {
    caller: Caller,
    read_only: bool,
    multi_user: bool,
}

fn has_explicit_principal_header(headers: &HeaderMap) -> bool {
    headers
        .get("x-impromptu-principal")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| !s.trim().is_empty())
}

fn check_multi_user_config(cfg_path: Option<&Path>) -> Result<bool, ApiErr> {
    let rbac = impromptu_services::Rbac::from_config_path(cfg_path)
        .map_err(|e| forbidden(format!("permission denied: rbac load: {e}")))?;
    Ok(matches!(
        rbac.config.tenancy,
        Some(impromptu_services::TenancyMode::MultiUser { .. })
    ))
}

fn resolve_scoped_http_caller(
    cfg_path: Option<&Path>,
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
    write: bool,
    action: &str,
) -> Result<(Caller, bool, bool), ApiErr> {
    let mut read_only = false;
    if let Some(AuthContext::Device(dev)) = auth_ctx {
        let is_owner = dev.has_scope(DeviceScope::Owner);
        if write && !is_owner {
            return Err(forbidden(format!(
                "permission denied: device principal '{}' lacks owner scope for {action}",
                dev.principal
            )));
        }
        if !is_owner && !dev.has_scope(DeviceScope::ReadOnly) {
            return Err(forbidden(format!(
                "permission denied: device principal '{}' lacks read scope for {action}",
                dev.principal
            )));
        }
        read_only = !is_owner;
    }
    let multi_user = check_multi_user_config(cfg_path)?;
    let explicit_hdr = has_explicit_principal_header(headers);
    let mut caller = resolve_http_caller(headers)?;
    if let Some(AuthContext::Device(dev)) = auth_ctx {
        let raw_dev = dev.principal.trim();
        let dev_caller = if raw_dev == "human" {
            impromptu_store::human_caller()
        } else {
            Caller::from_external(raw_dev).map_err(forbidden)?
        };
        if !explicit_hdr {
            caller = dev_caller;
        } else if (caller.is_human() || multi_user) && caller.principal != dev_caller.principal {
            return Err(forbidden(format!(
                "permission denied: device principal '{}' cannot act as caller '{}'",
                dev_caller.principal, caller.principal
            )));
        }
    } else if multi_user {
        let raw_hdr = headers
            .get("x-impromptu-principal")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .unwrap_or("");
        if !explicit_hdr || raw_hdr.eq_ignore_ascii_case("human") {
            return Err(forbidden(format!(
                "permission denied: multi_user {action} requires an explicit principal"
            )));
        }
    }
    Ok((caller, read_only, multi_user))
}

pub(crate) fn resolve_ui_construct_caller(
    cfg_path: Option<&Path>,
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
) -> Result<Caller, ApiErr> {
    resolve_scoped_http_caller(cfg_path, headers, auth_ctx, true, "ui_construct").map(|(c, _, _)| c)
}

fn resolve_views_caller_with_cfg(
    cfg_path: Option<&Path>,
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
    write: bool,
) -> Result<ViewsCaller, ApiErr> {
    if is_http_untrusted(headers) {
        return Err(forbidden("permission denied: untrusted provenance cannot access /api/views"));
    }
    let action = if write { "views mutation" } else { "views access" };
    let (caller, read_only, multi_user) =
        resolve_scoped_http_caller(cfg_path, headers, auth_ctx, write, action)?;
    if write && !caller.is_human() {
        return Err(forbidden(format!(
            "permission denied: /api/views mutations require a human caller (got '{}')",
            caller.principal
        )));
    }
    Ok(ViewsCaller { caller, read_only, multi_user })
}

fn resolve_views_store(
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct ViewsRelayConfig {
    pub(crate) store_id: Option<String>,
    pub(crate) ui_dir: Option<PathBuf>,
    #[serde(skip)]
    store_backed: bool,
}

/// Only the un-overridden first-party `impromptu-views` runtime is guaranteed to project lists
/// strictly from Store `view_*` nodes; custom/overridden OOP plugins may hold external state and
/// must bypass the Store-validated list cache (still returning a viewer-scoped weak `ETag`/`304`).
fn is_store_backed_views_spec(spec: &PluginSpec) -> bool {
    match lookup_builtin_plugin(VIEWS_PLUGIN) {
        Some(entry) => entry.matches_spec(spec),
        None => {
            !spec.cmd_overridden
                && spec.name == VIEWS_PLUGIN
                && spec.cmd.first().is_some_and(|p| p.trim() == VIEWS_DEFAULT_BIN)
        }
    }
}

fn parse_views_relay_config(spec: &PluginSpec) -> Result<ViewsRelayConfig, ApiErr> {
    let raw = spec
        .group_configs
        .get(VIEWS_PLUGIN)
        .map(|g| &g.config)
        .filter(|v| !v.is_null() && !v.as_object().is_some_and(Map::is_empty))
        .unwrap_or(&spec.config);
    let mut cfg: ViewsRelayConfig = if raw.is_null() {
        ViewsRelayConfig::default()
    } else {
        serde_json::from_value(raw.clone())
            .map_err(|e| internal_err(format!("invalid [plugins.views] config: {e}")))?
    };
    cfg.store_id = cfg.store_id.as_deref().and_then(|s| opt_trimmed(Some(s)));
    if cfg.ui_dir.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
        return Err(internal_err("invalid [plugins.views].ui_dir: must not be empty"));
    }
    cfg.store_backed = is_store_backed_views_spec(spec);
    Ok(cfg)
}

type ViewsDbStamp = Option<(DbFileStamp, PathMetaStamp)>;
type ViewsManifestStamp = (PathMetaStamp, Option<PathMetaStamp>);

fn capture_db_stamp(path: &Path) -> ViewsDbStamp {
    let db = db_file_stamp(path)?;
    let meta = path_lstat_stamp(path)?;
    Some((Some(db), meta))
}

fn views_manifest_path(raw_path: &str) -> Option<PathBuf> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml") && !p.is_dir() {
        Some(p.to_path_buf())
    } else {
        Some(p.join("plugin.toml"))
    }
}

fn views_manifest_stamp(path: &Path) -> Option<ViewsManifestStamp> {
    let ls = path_lstat_stamp(path)?;
    let target = ls
        .is_symlink()
        .then(|| std::fs::metadata(path).ok().map(|m| PathMetaStamp::from_metadata(&m)))
        .flatten();
    Some((ls, target))
}

fn manifests_match(entries: &[(PathBuf, Option<ViewsManifestStamp>)]) -> bool {
    entries.iter().all(|(p, st)| views_manifest_stamp(p) == *st)
}

fn is_missing_table_err(err: &str) -> bool {
    err.contains("is not registered") || err.contains("no such table")
}

/// Decodes a `plugins` row, normalizing SQLite-introspected `Bool` (`Int`) and `Json` (`Text`)
/// columns returned by raw `StoreRead::TableGet` before `ensure_table("plugins")` has run.
fn decode_plugin_row(row: &RowData) -> Result<VersionedRow<PluginRecord>, String> {
    let record = PluginRecord::from_row(row).or_else(|_| {
        let mut norm = row.clone();
        for col in PluginRecord::SCHEMA.columns {
            let Some(v) = norm.columns.get_mut(col.name) else { continue };
            match (col.ty, &*v) {
                (ColType::Bool, &SqlVal::Int(n)) => *v = SqlVal::Bool(n != 0),
                (ColType::Json, SqlVal::Text(s)) => {
                    let parsed = serde_json::from_str::<Value>(s).map_err(|e| e.to_string())?;
                    *v = SqlVal::Json(parsed);
                }
                _ => {}
            }
        }
        PluginRecord::from_row(&norm)
    })?;
    Ok(VersionedRow { record, version: row.version.unwrap_or(0), updated_at: row.updated_at.unwrap_or(0) })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewsRowStamp {
    version: u64,
    updated_at: i64,
    path: String,
    source: String,
    enabled: bool,
    removed: bool,
}

impl ViewsRowStamp {
    fn from_row(r: &VersionedRow<PluginRecord>) -> Self {
        Self {
            version: r.version, updated_at: r.updated_at, path: r.path.clone(),
            source: r.source.clone(), enabled: r.enabled, removed: r.removed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ViewsCfgKey {
    boot_id: String,
    active_path: PathBuf,
    target_path: PathBuf,
    config_path: Option<PathBuf>,
}

#[derive(Clone)]
struct ViewsCfgEntry {
    cfg_stamp: TasksConfigStamp,
    rev_fence: Option<crate::rev_table::RelayPluginFence>,
    active_db: ViewsDbStamp,
    target_db: ViewsDbStamp,
    active_row: Option<ViewsRowStamp>,
    target_row: Option<ViewsRowStamp>,
    manifests: Vec<(PathBuf, Option<ViewsManifestStamp>)>,
    same_startup_path: bool,
    cfg: Option<ViewsRelayConfig>,
    cached_at: Instant,
}

impl ViewsCfgEntry {
    fn active_missing(&self) -> bool {
        self.active_row.as_ref().is_none_or(|r| r.removed)
    }

    fn base_valid(&self, cfg_stamp: &TasksConfigStamp, cold: bool, now: Instant) -> bool {
        now.duration_since(self.cached_at) < VIEWS_CFG_CACHE_TTL
            && self.cfg_stamp == *cfg_stamp
            && !(cold && self.active_missing())
            && manifests_match(&self.manifests)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ViewsListKind {
    Classes,
    Instances,
}

impl ViewsListKind {
    fn tag(self) -> &'static str {
        match self { Self::Classes => "view_class", Self::Instances => "view_instance" }
    }
    fn method(self) -> &'static str {
        match self { Self::Classes => "views/class_list", Self::Instances => "views/instance_list" }
    }
    fn tool(self) -> &'static str {
        match self { Self::Classes => "view_class_list", Self::Instances => "view_instance_list" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ViewsListKey {
    boot_id: String,
    store_path: PathBuf,
    store_id: String,
    kind: ViewsListKind,
    multi_user: bool,
    viewer_scope: String,
    principal: String,
    projected_digest: String,
    query: String,
}

#[derive(Clone)]
struct ViewsListEntry {
    store_uid: String,
    db_stamp: ViewsDbStamp,
    node_sig: Option<u64>,
    write_epoch: u64,
    payload: EncodedPayload,
    cached_at: Instant,
}

#[derive(Debug, Clone)]
struct ViewsListProbe {
    store_uid: String,
    seq: u64,
    empty: bool,
    has_pending_journal: bool,
    node_sig: Option<u64>,
}

static VIEWS_CFG_CACHE: OnceLock<Mutex<HashMap<ViewsCfgKey, ViewsCfgEntry>>> = OnceLock::new();
static VIEWS_LIST_CACHE: OnceLock<Mutex<HashMap<ViewsListKey, ViewsListEntry>>> = OnceLock::new();
static VIEWS_WRITE_EPOCH: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
static VIEWS_CFG_PARSES: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn views_cfg_cache() -> &'static Mutex<HashMap<ViewsCfgKey, ViewsCfgEntry>> {
    VIEWS_CFG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn views_list_cache() -> &'static Mutex<HashMap<ViewsListKey, ViewsListEntry>> {
    VIEWS_LIST_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalidate_views_list_cache(store_path: &Path) {
    VIEWS_WRITE_EPOCH.fetch_add(1, Ordering::AcqRel);
    lock_or_recover(views_list_cache()).retain(|k, _| k.store_path != store_path);
}

fn prune_oldest<K: Clone + Eq + Hash, V>(
    map: &mut HashMap<K, V>,
    max: usize,
    ttl: Duration,
    now: Instant,
    ts: impl Fn(&V) -> Instant,
) {
    if map.len() < max {
        return;
    }
    map.retain(|_, v| now.duration_since(ts(v)) < ttl);
    while map.len() >= max {
        let Some(oldest) = map.iter().min_by_key(|(_, v)| ts(v)).map(|(k, _)| k.clone()) else {
            break;
        };
        map.remove(&oldest);
    }
}

fn plugin_state_allows_fast_read(state: Option<PluginRunState>) -> bool {
    matches!(state, None | Some(PluginRunState::Starting | PluginRunState::Running))
}

fn opt_enum_in(params: &Map<String, Value>, key: &str, allowed: &[&str]) -> bool {
    match params.get(key) {
        None => true,
        Some(Value::String(s)) => allowed.contains(&s.as_str()),
        Some(_) => false,
    }
}

/// Returns `true` only when every parameter is known-valid for `plugins/views` so invalid enums
/// or out-of-range limits still delegate to the plugin RPC and fail closed with `400`.
fn is_valid_empty_list_query(kind: ViewsListKind, params: &Map<String, Value>) -> bool {
    if let Some(lim) = params.get("limit") {
        if !lim.as_u64().is_some_and(|n| (1..=500).contains(&n)) {
            return false;
        }
    }
    match kind {
        ViewsListKind::Classes => {
            opt_enum_in(params, "lifecycle", &["active", "deprecated", "trashed", "deleted"])
                && opt_enum_in(params, "origin", &["builtin", "plugin", "user", "workspace_repo"])
                && params.get("include_trashed").is_none_or(Value::is_boolean)
        }
        ViewsListKind::Instances => {
            opt_enum_in(params, "lifecycle", &["constructing", "active", "soft_closed", "closed"])
                && opt_enum_in(
                    params,
                    "surface",
                    &["inline", "split", "pane", "grid", "page", "glance"],
                )
                && params.get("include_closed").is_none_or(Value::is_boolean)
                && params
                    .get("class_id")
                    .is_none_or(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
                && params
                    .get("workbench_id")
                    .is_none_or(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
        }
    }
}

fn canonical_params_key(params: &Map<String, Value>) -> String {
    let ordered: BTreeMap<&str, &Value> =
        params.iter().filter(|(k, _)| k.as_str() != "store").map(|(k, v)| (k.as_str(), v)).collect();
    serde_json::to_string(&ordered).unwrap_or_else(|_| "{}".to_string())
}

struct HashWriter<'a, H>(&'a mut H);

impl<H: Hasher> std::io::Write for HashWriter<'_, H> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_nodes_into(h: &mut impl Hasher, nodes: &[Node]) {
    let mut order: Vec<&Node> = nodes.iter().collect();
    order.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    order.len().hash(h);
    for n in order {
        n.id.hash(h);
        n.version.hash(h);
        n.updated_at.hash(h);
        n.owner.hash(h);
        n.deleted.hash(h);
        n.tags.hash(h);
        let _ = serde_json::to_writer(HashWriter(h), &n.body);
        0xffu8.hash(h);
    }
}

fn nodes_read(tag: &str, exclude: &[&str], limit: usize) -> StoreRead {
    StoreRead::Nodes {
        owner: None,
        tags: vec![tag.to_string()],
        any_tags: Vec::new(),
        exclude_tags: exclude.iter().map(|t| (*t).to_string()).collect(),
        order_by: None,
        limit: Some(limit),
    }
}

/// Reads the optional single `plugins["views"]` row plus list-signature nodes in one non-DDL
/// `StoreRead::Snapshot` round-trip (zero `EnsureTable`, zero sibling plugin rows).
fn read_views_snapshot(
    store: &Store,
    want_plugin_row: bool,
    kind: ViewsListKind,
    include_classes_for_slug: bool,
) -> Result<(Option<VersionedRow<PluginRecord>>, ViewsListProbe), ApiErr> {
    let build_reads = |with_row: bool| {
        let mut reads = Vec::with_capacity(4);
        if with_row {
            reads.push(StoreRead::TableGet {
                table: PluginRecord::SCHEMA.name.to_string(),
                pk: SqlVal::Text(VIEWS_PLUGIN.to_string()),
            });
        }
        reads.push(nodes_read(kind.tag(), &[], MAX_LIST_SIG_NODES));
        reads.push(nodes_read("view_deletion_journal", &["status:completed"], 1));
        if include_classes_for_slug {
            reads.push(nodes_read("view_class", &[], MAX_LIST_SIG_NODES));
        }
        reads
    };
    let (had_row_read, snap) = match store.read_snapshot(build_reads(want_plugin_row)) {
        Ok(snap) => (want_plugin_row, snap),
        Err(e) if want_plugin_row && is_missing_table_err(&e) => {
            (false, store.read_snapshot(build_reads(false)).map_err(ApiErr::from)?)
        }
        Err(e) => return Err(ApiErr::from(e)),
    };
    let mut it = snap.results.into_iter();
    let row = if had_row_read {
        match it.next() {
            Some(StoreReadResult::TableRow(Some(r))) => match decode_plugin_row(&r) {
                Ok(decoded) => Some(decoded),
                Err(_) => store.try_table_get_versioned::<PluginRecord>(VIEWS_PLUGIN).map_err(ApiErr::from)?,
            },
            Some(StoreReadResult::TableRow(None)) => None,
            _ => return Err(internal_err("unexpected plugins row result in views snapshot")),
        }
    } else {
        None
    };
    let take_nodes = |it: &mut std::vec::IntoIter<StoreReadResult>| match it.next() {
        Some(StoreReadResult::Nodes(ns)) => Ok(ns),
        _ => Err(internal_err("unexpected nodes result in views snapshot")),
    };
    let primary = take_nodes(&mut it)?;
    let journals = take_nodes(&mut it)?;
    let slug_classes = if include_classes_for_slug { Some(take_nodes(&mut it)?) } else { None };
    let has_pending_journal = !journals.is_empty();
    let complete = !has_pending_journal
        && primary.len() < MAX_LIST_SIG_NODES
        && slug_classes.as_ref().is_none_or(|c| c.len() < MAX_LIST_SIG_NODES);
    let node_sig = complete.then(|| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        hash_nodes_into(&mut h, &primary);
        if let Some(ref classes) = slug_classes {
            hash_nodes_into(&mut h, classes);
        }
        h.finish()
    });
    Ok((
        row,
        ViewsListProbe {
            store_uid: snap.store_uid,
            seq: snap.seq,
            empty: primary.is_empty(),
            has_pending_journal,
            node_sig,
        },
    ))
}

struct ViewsCfgInput {
    boot_id: String,
    server_cfg: ServerConfig,
    active_store: Store,
    active_path: PathBuf,
    target_store: Store,
    target_path: PathBuf,
    rev_fence: Option<crate::rev_table::RelayPluginFence>,
    cold: bool,
}

impl ViewsCfgInput {
    fn from_state(s: &AppState, target: &MountedStore) -> Self {
        let rev_fence = crate::rev_table::fresh_relay_plugin_fence(s, target);
        let (active_store, active_path) = {
            let act = s.active.borrow();
            (act.store.clone(), act.store_path.clone())
        };
        Self {
            boot_id: s.boot_id.clone(),
            server_cfg: s.cfg.clone(),
            active_store,
            active_path,
            target_store: target.store.clone(),
            target_path: target.store_path.clone(),
            rev_fence,
            cold: s.plugin_host.statuses().is_empty(),
        }
    }

    fn same_store(&self) -> bool {
        self.target_path == self.active_path
    }

    fn cache_key(&self) -> ViewsCfgKey {
        ViewsCfgKey {
            boot_id: self.boot_id.clone(),
            active_path: self.active_path.clone(),
            target_path: self.target_path.clone(),
            config_path: self.server_cfg.config_path.clone(),
        }
    }
}

struct ResolvedViewsCfg {
    cfg: ViewsRelayConfig,
    same_startup_path: bool,
}

struct CfgStamps {
    cfg_stamp: TasksConfigStamp,
    active_db: ViewsDbStamp,
    target_db: ViewsDbStamp,
    now: Instant,
}

impl CfgStamps {
    fn capture(inp: &ViewsCfgInput) -> Self {
        let cfg_stamp = TasksConfigStamp::capture(&inp.server_cfg);
        let active_db = capture_db_stamp(&inp.active_path);
        let target_db =
            if inp.same_store() { active_db } else { capture_db_stamp(&inp.target_path) };
        Self { cfg_stamp, active_db, target_db, now: Instant::now() }
    }
}

fn lookup_cfg_tier1(
    key: &ViewsCfgKey,
    st: &CfgStamps,
    rev_fence: Option<crate::rev_table::RelayPluginFence>,
    cold: bool,
) -> Option<Option<ResolvedViewsCfg>> {
    let entry = lock_or_recover(views_cfg_cache()).get(key).cloned()?;
    let fence_match = rev_fence.is_some() && entry.rev_fence == rev_fence;
    let db_match = st.active_db.is_some()
        && st.target_db.is_some()
        && entry.active_db == st.active_db
        && entry.target_db == st.target_db;
    if (fence_match || db_match) && entry.base_valid(&st.cfg_stamp, cold, st.now) {
        if !fence_match && rev_fence.is_some() {
            if let Some(cur) = lock_or_recover(views_cfg_cache()).get_mut(key) {
                if cur.cached_at == entry.cached_at { cur.rev_fence = rev_fence; }
            }
        }
        return Some(entry.cfg.map(|cfg| ResolvedViewsCfg { cfg, same_startup_path: entry.same_startup_path }));
    }
    None
}

fn is_views_row_disabled(
    row: Option<&VersionedRow<PluginRecord>>,
    cp: Option<&Path>,
    root_obj: Option<&Map<String, Value>>,
    cfg_disabled: &BTreeSet<String>,
) -> bool {
    match row {
        Some(r) => {
            !r.enabled
                || r.removed
                || is_plugin_record_config_disabled(&r.record, cp, root_obj, cfg_disabled)
        }
        None => cfg_disabled.contains(VIEWS_PLUGIN),
    }
}

fn resolve_views_config_with_rows(
    inp: &ViewsCfgInput,
    st: CfgStamps,
    mut active_row: Option<VersionedRow<PluginRecord>>,
    target_row: Option<VersionedRow<PluginRecord>>,
) -> Result<Option<ResolvedViewsCfg>, ApiErr> {
    let key = inp.cache_key();
    let same_store = inp.same_store();
    let active_stamp = active_row.as_ref().map(ViewsRowStamp::from_row);
    let target_stamp = target_row.as_ref().map(ViewsRowStamp::from_row);

    // Tier 2: DB changed (e.g. unrelated heartbeat), but `views` row, config, and manifest match.
    let cached_entry = { lock_or_recover(views_cfg_cache()).get(&key).cloned() };
    if let Some(entry) = cached_entry {
        if entry.active_row == active_stamp
            && entry.target_row == target_stamp
            && entry.base_valid(&st.cfg_stamp, inp.cold, st.now)
        {
            let mut g = lock_or_recover(views_cfg_cache());
            if let Some(cur) = g.get_mut(&key) {
                if cur.cached_at == entry.cached_at {
                    cur.rev_fence = inp.rev_fence;
                    cur.active_db = st.active_db;
                    cur.target_db = st.target_db;
                }
            }
            return Ok(entry
                .cfg
                .map(|cfg| ResolvedViewsCfg { cfg, same_startup_path: entry.same_startup_path }));
        }
    }

    let cfg_path = &inp.server_cfg.config_path;
    let cp = cfg_path.as_deref();
    let roots = &inp.server_cfg.plugin_roots;
    let builtins = &inp.server_cfg.builtin_plugin_roots;
    let has_sources = !roots.is_empty() || !builtins.is_empty() || cp.is_some();
    let missing = active_row.as_ref().is_none_or(|r| r.removed);
    if missing && has_sources {
        let should_seed = inp.cold
            || inp
                .active_store
                .try_table_query_versioned::<PluginRecord>(
                    TableQuery::where_eq("removed", false).limit(1),
                )
                .map_err(ApiErr::from)?
                .is_empty();
        if should_seed {
            let seeded =
                seed_and_list_plugins_with_builtins(&inp.active_store, cp, roots, builtins)
                    .map_err(ApiErr::from)?;
            active_row = seeded.into_iter().find(|r| r.name == VIEWS_PLUGIN);
        }
    }

    let mut manifests = Vec::new();
    for r in active_row.iter().chain(target_row.iter()) {
        if let Some(mp) = views_manifest_path(&r.path) {
            if !manifests.iter().any(|(p, _)| *p == mp) {
                let ms = views_manifest_stamp(&mp);
                manifests.push((mp, ms));
            }
        }
    }

    #[cfg(test)]
    {
        let m = VIEWS_CFG_PARSES.get_or_init(|| Mutex::new(HashMap::new()));
        *lock_or_recover(m).entry(inp.boot_id.clone()).or_insert(0) += 1;
    }

    let cfg = match active_row.as_ref().filter(|r| r.enabled && !r.removed) {
        None => None,
        Some(rec) => {
            let root_obj = load_plugin_config_root(cp).map_err(ApiErr::from)?;
            let cfg_disabled =
                impromptu_core::plugin::collect_disabled_group_names(root_obj.as_ref(), "agent");
            let disabled = is_views_row_disabled(Some(rec), cp, root_obj.as_ref(), &cfg_disabled)
                || (!same_store
                    && is_views_row_disabled(
                        target_row.as_ref(),
                        cp,
                        root_obj.as_ref(),
                        &cfg_disabled,
                    ));
            if disabled || (rec.source == "builtin" && !is_builtin_plugin_launchable(&rec.record, cp))
            {
                None
            } else {
                let user_overlay = crate::api_settings::resolve_settings_paths(&inp.server_cfg)
                    .user_path
                    .filter(|up| cfg_path.as_ref() != Some(up));
                let mut spec = if !rec.path.trim().is_empty() && user_overlay.is_some() {
                    load_spec_from_path_with_overlay(
                        Path::new(&rec.path), cp, user_overlay.as_deref(), rec.source == "builtin",
                    )
                } else {
                    load_spec_for_entry(&rec.name, &rec.path, &rec.source, cp)
                }
                .map_err(ApiErr::from)?;
                let host_ctx = HostContext { config_path: cfg_path.clone(), ..Default::default() };
                let (empty_cfg, empty_grp) = (BTreeMap::new(), BTreeMap::new());
                apply_host_config_and_groups_with_overlay(
                    std::slice::from_mut(&mut spec),
                    &host_ctx,
                    user_overlay.as_deref(),
                    &empty_cfg,
                    &empty_grp,
                );
                if let Some(err) = spec.group_config_error.as_deref() {
                    return Err(internal_err(format!("invalid [plugins.views] config: {err}")));
                }
                if spec.group_configs.get(VIEWS_PLUGIN).is_some_and(|g| !g.enabled) {
                    None
                } else {
                    Some(parse_views_relay_config(&spec)?)
                }
            }
        }
    };

    let same_startup_path = cfg.is_some()
        && canonical_or_clean(&inp.target_path) == canonical_or_clean(&inp.server_cfg.store_path);
    let entry = ViewsCfgEntry {
        cfg_stamp: st.cfg_stamp,
        rev_fence: inp.rev_fence,
        active_db: st.active_db,
        target_db: st.target_db,
        active_row: active_row.as_ref().map(ViewsRowStamp::from_row),
        target_row: target_stamp,
        manifests,
        same_startup_path,
        cfg: cfg.clone(),
        cached_at: st.now,
    };
    {
        let mut g = lock_or_recover(views_cfg_cache());
        prune_oldest(&mut g, MAX_CFG_CACHE, VIEWS_CFG_CACHE_TTL, st.now, |e| e.cached_at);
        g.insert(key, entry);
    }
    Ok(cfg.map(|cfg| ResolvedViewsCfg { cfg, same_startup_path }))
}

fn load_views_config_sync(inp: &ViewsCfgInput) -> Result<Option<ResolvedViewsCfg>, ApiErr> {
    let st = CfgStamps::capture(inp);
    if let Some(hit) = lookup_cfg_tier1(&inp.cache_key(), &st, inp.rev_fence, inp.cold) {
        return Ok(hit);
    }
    let active_row = inp
        .active_store
        .try_table_get_versioned::<PluginRecord>(VIEWS_PLUGIN)
        .map_err(ApiErr::from)?;
    let target_row = if inp.same_store() {
        None
    } else {
        inp.target_store
            .try_table_get_versioned::<PluginRecord>(VIEWS_PLUGIN)
            .map_err(ApiErr::from)?
    };
    resolve_views_config_with_rows(inp, st, active_row, target_row)
}

pub(crate) async fn load_views_config(
    s: &AppState,
    target: &MountedStore,
) -> Result<Option<ViewsRelayConfig>, ApiErr> {
    Ok(load_resolved_views_config(s, target).await?.map(|r| r.cfg))
}

async fn load_resolved_views_config(
    s: &AppState,
    target: &MountedStore,
) -> Result<Option<ResolvedViewsCfg>, ApiErr> {
    let inp = ViewsCfgInput::from_state(s, target);
    if inp.rev_fence.is_some() {
        let hit = {
            let entry = lock_or_recover(views_cfg_cache()).get(&inp.cache_key()).cloned();
            entry.and_then(|e| {
                (e.rev_fence == inp.rev_fence
                    && e.base_valid(&TasksConfigStamp::capture(&inp.server_cfg), inp.cold, Instant::now()))
                .then(|| e.cfg.map(|cfg| ResolvedViewsCfg { cfg, same_startup_path: e.same_startup_path }))
            })
        };
        if let Some(resolved) = hit {
            return Ok(resolved);
        }
    }
    blocking(move || load_views_config_sync(&inp)).await
}

struct ListPrepReq {
    cfg_inp: ViewsCfgInput,
    list_key: ViewsListKey,
    params: Map<String, Value>,
    projected: pages::ProjectedViewsSnapshot,
    has_class_id: bool,
    empty_ok: bool,
    fast_ok: bool,
}

enum ListPrep {
    Disabled,
    Hit { payload: EncodedPayload },
    Miss {
        resolved: ResolvedViewsCfg,
        probe: ViewsListProbe,
        target_db: Box<ViewsDbStamp>,
        pre_epoch: u64,
    },
}

fn store_list_cache_entry(key: ViewsListKey, entry: ViewsListEntry) {
    let now = entry.cached_at;
    let mut g = lock_or_recover(views_list_cache());
    prune_oldest(&mut g, MAX_LIST_CACHE, VIEWS_LIST_CACHE_TTL, now, |e| e.cached_at);
    g.insert(key, entry);
}

fn prepare_views_list_sync(req: &ListPrepReq) -> Result<ListPrep, ApiErr> {
    let pre_epoch = VIEWS_WRITE_EPOCH.load(Ordering::Acquire);
    let inp = &req.cfg_inp;
    let st = CfgStamps::capture(inp);
    let now = st.now;
    let target_db = st.target_db;
    let kind = req.list_key.kind;
    let tier1 = lookup_cfg_tier1(&inp.cache_key(), &st, inp.rev_fence, inp.cold);
    if let Some(ref hit) = tier1 {
        let Some(res) = hit else { return Ok(ListPrep::Disabled) };
        if req.fast_ok && res.cfg.store_backed && target_db.is_some() {
            let g = lock_or_recover(views_list_cache());
            if let Some(entry) = g.get(&req.list_key) {
                if entry.db_stamp == target_db
                    && entry.write_epoch == pre_epoch
                    && now.duration_since(entry.cached_at) < VIEWS_LIST_CACHE_TTL
                {
                    return Ok(ListPrep::Hit {
                        payload: entry.payload.clone(),
                    });
                }
            }
        }
    }

    let (resolved, probe) = match tier1 {
        Some(Some(res)) => {
            let (_, probe) =
                read_views_snapshot(&inp.target_store, false, kind, req.has_class_id)?;
            (res, probe)
        }
        Some(None) => return Ok(ListPrep::Disabled),
        None if inp.same_store() => {
            let (active_row, probe) =
                read_views_snapshot(&inp.active_store, true, kind, req.has_class_id)?;
            let Some(res) = resolve_views_config_with_rows(inp, st, active_row, None)? else {
                return Ok(ListPrep::Disabled);
            };
            (res, probe)
        }
        None => {
            let active_row = inp
                .active_store
                .try_table_get_versioned::<PluginRecord>(VIEWS_PLUGIN)
                .map_err(ApiErr::from)?;
            let (target_row, probe) =
                read_views_snapshot(&inp.target_store, true, kind, req.has_class_id)?;
            let Some(res) = resolve_views_config_with_rows(inp, st, active_row, target_row)? else {
                return Ok(ListPrep::Disabled);
            };
            (res, probe)
        }
    };

    if req.fast_ok && resolved.cfg.store_backed {
        if let Some(sig) = probe.node_sig {
            {
                let mut g = lock_or_recover(views_list_cache());
                if let Some(entry) = g.get_mut(&req.list_key) {
                    if entry.store_uid == probe.store_uid
                        && entry.node_sig == Some(sig)
                        && now.duration_since(entry.cached_at) < VIEWS_LIST_CACHE_TTL
                    {
                        entry.db_stamp = target_db;
                        entry.write_epoch = pre_epoch;
                        return Ok(ListPrep::Hit {
                            payload: entry.payload.clone(),
                        });
                    }
                }
            }
            if probe.empty && req.empty_ok {
                let val = match kind {
                    ViewsListKind::Classes => {
                        pages::merge_projected_classes(None, &req.projected, &req.params)
                    }
                    ViewsListKind::Instances => {
                        pages::merge_projected_instances(None, &req.projected, &req.params)
                    }
                };
                let payload = encode_json_payload(&val)?;
                if VIEWS_WRITE_EPOCH.load(Ordering::Acquire) == pre_epoch {
                    store_list_cache_entry(
                        req.list_key.clone(),
                        ViewsListEntry {
                            store_uid: probe.store_uid.clone(), db_stamp: target_db, node_sig: Some(sig),
                            write_epoch: pre_epoch, payload: payload.clone(), cached_at: now,
                        },
                    );
                }
                return Ok(ListPrep::Hit { payload });
            }
        }
    }

    Ok(ListPrep::Miss { resolved, probe, target_db: Box::new(target_db), pre_epoch })
}

struct ReqCtx<'a> {
    s: &'a AppState,
    vc: ViewsCaller,
    target: MountedStore,
    cfg: ViewsRelayConfig,
    store_arg: Option<String>,
}

impl<'a> ReqCtx<'a> {
    async fn open_read(
        s: &'a AppState,
        headers: &HeaderMap,
        auth: Option<&Extension<AuthContext>>,
        q: &HashMap<String, String>,
    ) -> Result<Option<Self>, ApiErr> {
        let vc = resolve_views_caller_with_cfg(s.cfg.config_path.as_deref(), headers, auth.map(|e| &e.0), false)?;
        Self::finish(s, vc, q, None).await
    }

    async fn open_write(
        s: &'a AppState,
        headers: &HeaderMap,
        auth: Option<&Extension<AuthContext>>,
        q: &HashMap<String, String>,
        bytes: &Bytes,
        label: &str,
    ) -> Result<Option<(Self, Value)>, ApiErr> {
        let vc = resolve_views_caller_with_cfg(s.cfg.config_path.as_deref(), headers, auth.map(|e| &e.0), true)?;
        let mut body: Value = parse_req_json(bytes, label)?;
        if !body.is_object() {
            return Err(ApiErr::bad("request body must be an object"));
        }
        let Some(ctx) = Self::finish(s, vc, q, Some(&mut body)).await? else {
            return Ok(None);
        };
        Ok(Some((ctx, body)))
    }

    fn from_resolved(
        s: &'a AppState,
        vc: ViewsCaller,
        target: MountedStore,
        resolved: ResolvedViewsCfg,
    ) -> Self {
        let same_startup = resolved.cfg.store_id.is_none() && resolved.same_startup_path;
        let store_arg = (!same_startup).then(|| target.store_path.to_string_lossy().into_owned());
        Self { s, vc, target, cfg: resolved.cfg, store_arg }
    }

    async fn finish(
        s: &'a AppState,
        vc: ViewsCaller,
        q: &HashMap<String, String>,
        body: Option<&mut Value>,
    ) -> Result<Option<Self>, ApiErr> {
        let target = resolve_views_store(s, q, body)?;
        let Some(resolved) = load_resolved_views_config(s, &target).await? else {
            return Ok(None);
        };
        Ok(Some(Self::from_resolved(s, vc, target, resolved)))
    }

    fn store_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        self.set_store(&mut m);
        m
    }

    fn set_store(&self, obj: &mut Map<String, Value>) {
        if let Some(ref sa) = self.store_arg {
            obj.insert("store".into(), json!(sa));
        }
    }

    fn effective_ui_dir(&self) -> Option<PathBuf> {
        self.cfg
            .ui_dir
            .clone()
            .or_else(|| ui_assets_dir_for_config(self.s.cfg.config_path.as_deref()))
    }

    async fn call(&self, method: &str, tool: &str, params: Value) -> Result<Value, ApiErr> {
        call_views_rpc(&self.s.plugin_host, &self.vc.caller, method, tool, params).await
    }
}

async fn call_views_rpc(
    host: &impromptu_services::plugin_host::PluginHost,
    caller: &Caller,
    method: &str,
    tool: &str,
    params: Value,
) -> Result<Value, ApiErr> {
    if caller.principal == impromptu_store::human_caller().principal {
        Box::pin(host.call_rpc(VIEWS_PLUGIN, method, params, Some(VIEWS_RPC_TIMEOUT)))
            .await
            .map_err(|e| map_rpc_err(e, false))
    } else {
        let p = &caller.principal;
        let env = json!({
            "name": tool,
            "args": params,
            "turn": 0,
            "trusted": { "caller": p, "principal": p },
        });
        let raw = Box::pin(host.call_rpc(
            VIEWS_PLUGIN,
            METHOD_TOOLS_CALL,
            env,
            Some(VIEWS_RPC_TIMEOUT),
        ))
        .await
        .map_err(|e| map_rpc_err(e, true))?;
        let text = raw.get("text").and_then(Value::as_str).ok_or_else(|| {
            ApiErr(StatusCode::BAD_GATEWAY, format!("plugin 'views' tool '{tool}' empty result"))
        })?;
        serde_json::from_str(text).map_err(|e| {
            ApiErr(
                StatusCode::BAD_GATEWAY,
                format!("plugin 'views' tool '{tool}' invalid JSON: {e}"),
            )
        })
    }
}

fn is_multi_user_config(cfg_path: Option<&Path>) -> bool {
    check_multi_user_config(cfg_path).unwrap_or(true)
}

/// Reads a persisted `view_instance` node's `placement.workbench_scope`, falling back to legacy
/// `workspace_scope` only when the canonical key is absent (fail-closed) before `view_recover` runs.
fn stored_instance_workbench_scope(body: &Value) -> Option<&str> {
    let pl = body.get("placement")?.as_object()?;
    match pl.get("workbench_scope") {
        Some(v) => v.as_str(),
        None => pl.get("workspace_scope").and_then(Value::as_str),
    }
}

fn is_instance_visible_to_principal(
    owner: &str,
    workbench_scope: Option<&str>,
    viewer_principal: &str,
    multi_user: bool,
) -> bool {
    if workbench_scope == Some("shared") || owner == viewer_principal {
        return true;
    }
    if impromptu_store::is_human_principal(owner) {
        return false;
    }
    !multi_user && impromptu_store::is_human_principal(viewer_principal)
}

/// Resolves the authenticated viewer principal for scoping personal promoted `v_<slug>` pages,
/// using the exact same caller identity contract as `/api/views/*` and `/api/ui/construct`.
pub(crate) fn resolve_views_viewer_principal(
    cfg: &crate::ServerConfig,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
) -> String {
    resolve_views_caller_with_cfg(cfg.config_path.as_deref(), headers, auth, false)
        .map(|vc| vc.caller.principal)
        .unwrap_or_default()
}

#[path = "views_graduate.rs"]
mod graduate;
#[path = "views_pages.rs"]
mod pages;
pub(crate) use graduate::{
    collect_promoted_view_pages, maybe_graduate_http_ui_construct,
    maybe_graduate_tool_ui_construct, read_mvp_plugins_stamp,
};
pub(crate) use pages::clamp_raw_view_spec_for_taint;
pub(crate) use render::clamp_doc_read_only;
#[cfg(test)]
use graduate::{infer_graduation_metadata, read_promoted_view_pages_stamp};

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
    if err.starts_with("plugin '")
        && (err.contains("is not running") || err.contains("not found or disabled"))
    {
        return ApiErr(StatusCode::SERVICE_UNAVAILABLE, err);
    }
    if from_tool && err.contains("rpc error -32603:") {
        for code in [
            "E_TAINT_BLOCKED",
            "E_OFFLINE_ONE_WAY",
            "E_VIEW_CLASS_BUILTIN",
            "E_CAPABILITY_DENIED",
            "E_CROSS_PRINCIPAL_CASCADE",
            "E_SHARED_DATA_PROTECTED",
        ] {
            if err.contains(code) {
                return forbidden(err);
            }
        }
        for code in ["E_PLAN_STALE", "E_VIEW_CLASS_IN_USE", "E_ROW_CAP_EXCEEDED"] {
            if err.contains(code) {
                return ApiErr(StatusCode::CONFLICT, err);
            }
        }
        for code in [
            "E_CONFIRM_REQUIRED", "E_VIEW_LINK_CYCLE", "E_UNSAFE_PATH", "E_UNSAFE_URL",
            "E_INVALID_DOC", "E_INVALID_BINDING", "E_DISALLOWED_TAG", "E_PROTO_KEY",
            "E_SIZE_LIMIT", "E_MAX_NODES", "E_MAX_DEPTH", "E_DUPLICATE_ID",
            "E_DANGLING_CHILD", "E_CYCLE",
        ] {
            if err.contains(code) {
                return ApiErr::bad(err);
            }
        }
        let low = err.to_ascii_lowercase();
        if low.contains("permission denied:") || low.contains("commit vetoed by") {
            return forbidden(err);
        }
        if low.contains("not found") {
            return ApiErr::not_found(err);
        }
        if [
            "expected_version",
            "version mismatch",
            "precondition failed",
            "is already '",
            "already exists",
            "already claimed",
            "restore before saving",
            "detached snapshot",
            "cannot promote",
            "cannot restore",
            "cannot instantiate",
            "cannot fork deleted",
            "is closed",
            "already closed",
        ]
        .iter()
        .any(|n| low.contains(n))
        {
            return ApiErr(StatusCode::CONFLICT, err);
        }
        if [
            "invalid",
            "unknown field",
            "missing field",
            "missing_field",
            "empty_field",
            "unsupported_surface",
            "out_of_range",
            "must be",
            "must not",
            "requires ",
            "exceeds ",
            "schema_error",
        ]
        .iter()
        .any(|n| low.contains(n))
        {
            return ApiErr::bad(err);
        }
    }
    internal_err(err)
}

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
    let Some((op_id, req_hash)) = client_op else {
        return Ok((StatusCode::OK, exec().await?));
    };
    let mtx = dedupe_lock(&ctx.target.store_id, &ctx.vc.caller.principal, op_id);
    let _lock = mtx.lock().await;
    let tuple = || {
        (
            ctx.target.store.clone(),
            ctx.vc.caller.clone(),
            op_id.to_string(),
            ctx.s.boot_id.clone(),
        )
    };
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
                    "ok": true,
                    "truncated": true,
                    "class_id": body.pointer("/record/class/id").or_else(|| body.get("class_id")),
                    "instance_id": body.pointer("/instance/id").or_else(|| body.pointer("/record/instance/id")),
                    "journal_id": body.get("journal_id"),
                })
            })
            .unwrap_or_else(|| body.clone());
            let (st, c, op, b) = tuple();
            let seq = blocking(move || {
                let seq = st.head_seq().ok();
                st.complete_op(&c, &op, &b, OpCompletion::Committed { seq, outcome })
                    .map(|_| seq)
                    .map_err(|e| {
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
                let out = json!({ "ok": false, "error": &msg, "http_status": status.as_u16() });
                let comp = OpCompletion::Rejected { error: msg, outcome: Some(out) };
                Ok(st.complete_op(&c, &op, &b, comp).is_ok()
                    || st.fail_op_unknown(&c, &op, &b).is_ok())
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

struct WriteOp {
    method: &'static str,
    tool: &'static str,
    path_field: Option<(&'static str, String)>,
    bytes: Bytes,
}

async fn run_write_op(
    s: &AppState,
    headers: &HeaderMap,
    auth: Option<&Extension<AuthContext>>,
    q: &HashMap<String, String>,
    op: WriteOp,
) -> Result<Response, ApiErr> {
    let Some((ctx, mut body)) = ReqCtx::open_write(s, headers, auth, q, &op.bytes, op.method).await?
    else {
        return Ok(disabled_resp());
    };
    let op_id = extract_client_op_id(headers, &mut body, &[])?;
    if let Some((field, raw_id)) = op.path_field {
        let id = clean_id(&raw_id, field)?;
        let obj = body.as_object_mut().ok_or_else(|| ApiErr::bad("request body must be an object"))?;
        if obj.get(field).filter(|v| !v.is_null()).is_some_and(|v| v.as_str() != Some(id.as_str())) {
            return Err(ApiErr::bad(format!("body {field} does not match URL path id")));
        }
        obj.insert(field.into(), json!(id));
    }
    if ctx.vc.multi_user {
        if let Some(obj) = body.as_object() {
            let check_ids: Vec<String> = ["instance_id", "clone_from_instance_id", "rebind_instance_id"]
                .iter()
                .filter_map(|k| obj.get(*k).and_then(Value::as_str))
                .map(str::to_string)
                .collect();
            if !check_ids.is_empty() {
                let st = ctx.target.store.clone();
                let viewer = ctx.vc.caller.principal.clone();
                blocking(move || {
                    for iid in check_ids {
                        if let Some(n) = st.node_get(&iid).map_err(ApiErr::from)? {
                            if !n.deleted && n.has_tag("view_instance") {
                                let scope = stored_instance_workbench_scope(&n.body);
                                if !is_instance_visible_to_principal(&n.owner, scope, &viewer, true) {
                                    return Err(forbidden(format!(
                                        "permission denied: caller '{viewer}' cannot access personal view_instance '{iid}'"
                                    )));
                                }
                            }
                        }
                    }
                    Ok(())
                })
                .await?;
            }
        }
    }
    // Defense-in-depth G1 / OD-5(A) + `E_VIEW_CLASS_BUILTIN` guard at the HTTP boundary before RPC.
    if op.method == "views/class_save" {
        render::reject_duplicate_save_keys(&op.bytes)?;
        if let Some(orig) = body.get("origin").and_then(Value::as_str) {
            if matches!(orig, "builtin" | "plugin") {
                return Err(forbidden(format!(
                    "E_VIEW_CLASS_BUILTIN: permission denied: origin '{orig}' is reserved for server-discovered plugin manifests"
                )));
            }
        }
        if body.get("paradigm").and_then(Value::as_str) == Some("imp.module@1") {
            let tainted = body.get("tainted").and_then(Value::as_bool) == Some(true)
                || body.get("origin").and_then(Value::as_str) == Some("workspace_repo");
            let code = if tainted { "E_TAINT_BLOCKED" } else { "E_CAPABILITY_DENIED" };
            return Err(forbidden(format!(
                "{code}: permission denied: paradigm 'imp.module@1' is strictly reserved for compiled Ring 1 first-party plugin manifests (OD-5(A))"
            )));
        }
        if let Some(slug) = body.get("slug").and_then(Value::as_str).map(str::trim).filter(|s| s.contains('.')) {
            reject_if_projected_builtin_class(&ctx, slug, false).await?;
        }
    } else if matches!(
        op.method,
        "views/class_delete" | "views/class_revert" | "views/class_restore"
    ) {
        if let Some(cid) = body.get("class_id").and_then(Value::as_str) {
            reject_if_projected_builtin_class(&ctx, cid, false).await?;
        }
    } else if op.method == "views/instance_create" {
        if let Some(cid) = body.get("class_id").and_then(Value::as_str) {
            reject_if_projected_builtin_class(&ctx, cid, true).await?;
        }
    } else if op.method == "views/class_fork" {
        if let Some(cid) = body.get("source_class_id").and_then(Value::as_str).map(str::trim) {
            match find_unshadowed_projected_for_ctx(&ctx, cid).await? {
                Some(rec) => {
                    let pdm = rec.pointer("/class/paradigm").and_then(Value::as_str).unwrap_or("");
                    if !matches!(pdm, "imp.view@1" | "imp.doc@1" | "imp.markdown@1") {
                        return Err(forbidden(format!(
                            "E_CAPABILITY_DENIED: compiled '{pdm}' view_class '{cid}' cannot be forked until declarative ViewSpec support is available"
                        )));
                    }
                }
                None if cid.contains('.') => {
                    return Err(ApiErr::not_found(format!("source view_class '{cid}' not found")));
                }
                None => {}
            }
        }
    } else if matches!(
        op.method,
        "views/instance_update" | "views/instance_move" | "views/instance_delete"
    ) {
        if let Some(iid) = body.get("instance_id").and_then(Value::as_str) {
            let proj = load_projected_for_ctx(&ctx).await?;
            if proj.find_instance(iid).is_some() {
                return Err(forbidden(format!(
                    "E_VIEW_CLASS_BUILTIN: built-in/plugin page view_instance '{iid}' cannot be mutated or deleted"
                )));
            }
        }
        if op.method == "views/instance_update" {
            if let Some(rcid) = body.get("rebind_class_id").and_then(Value::as_str) {
                reject_if_projected_builtin_class(&ctx, rcid, true).await?;
            }
        }
    }
    let req_hash = op_id.as_ref().map(|_| sha256_hex_json(&json!({ "op": op.method, "body": &body })));
    if let Some(obj) = body.as_object_mut() {
        ctx.set_store(obj);
    }
    let res = run_reserved_op(&ctx, op_id.as_deref().zip(req_hash.as_deref()), || {
        ctx.call(op.method, op.tool, body)
    })
    .await;
    invalidate_views_list_cache(&ctx.target.store_path);
    s.read_cache.invalidate_mvp_plugins();
    let (st, payload) = res?;
    Ok(private_json(st, payload))
}

fn put_q_str(q: &HashMap<String, String>, out: &mut Map<String, Value>, key: &str) {
    if let Some(v) = opt_trimmed(q.get(key).map(String::as_str)) {
        out.insert(key.into(), json!(v));
    }
}

fn put_q_bool(q: &HashMap<String, String>, out: &mut Map<String, Value>, key: &str) -> Result<(), ApiErr> {
    let Some(v) = opt_trimmed(q.get(key).map(String::as_str)) else { return Ok(()) };
    let b = match v.as_str() {
        "true" | "1" => true,
        "false" | "0" => false,
        _ => return Err(ApiErr::bad(format!("query '{key}' must be true or false"))),
    };
    out.insert(key.into(), json!(b));
    Ok(())
}

fn put_q_u64(q: &HashMap<String, String>, out: &mut Map<String, Value>, key: &str) -> Result<(), ApiErr> {
    let Some(v) = opt_trimmed(q.get(key).map(String::as_str)) else { return Ok(()) };
    let n: u64 = v.parse().map_err(|_| ApiErr::bad(format!("query '{key}' must be an integer")))?;
    out.insert(key.into(), json!(n));
    Ok(())
}

fn build_list_params(
    kind: ViewsListKind,
    q: &HashMap<String, String>,
) -> Result<Map<String, Value>, ApiErr> {
    let mut p = Map::new();
    match kind {
        ViewsListKind::Classes => {
            put_q_str(q, &mut p, "lifecycle");
            put_q_str(q, &mut p, "origin");
            put_q_bool(q, &mut p, "include_trashed")?;
            put_q_u64(q, &mut p, "limit")?;
        }
        ViewsListKind::Instances => {
            for k in ["class_id", "workbench_id", "surface", "lifecycle"] {
                put_q_str(q, &mut p, k);
            }
            put_q_bool(q, &mut p, "include_closed")?;
            put_q_u64(q, &mut p, "limit")?;
        }
    }
    Ok(p)
}

async fn handle_list_common(
    s: &AppState,
    method: &Method,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
    q: &HashMap<String, String>,
    kind: ViewsListKind,
) -> Result<Response, ApiErr> {
    let vc = resolve_views_caller_with_cfg(s.cfg.config_path.as_deref(), headers, auth, false)?;
    let target = resolve_views_store(s, q, None)?;
    let mut params = match build_list_params(kind, q) {
        Ok(p) => p,
        Err(err) => {
            if load_resolved_views_config(s, &target).await?.is_none() {
                return Ok(disabled_resp());
            }
            return Err(err);
        }
    };
    let viewer_scope = compute_viewer_etag_scope(&s.cfg, headers, auth);
    let fast_ok =
        plugin_state_allows_fast_read(s.plugin_host.status(VIEWS_PLUGIN).map(|st| st.state));
    // Project built-in/plugin `[[ui.pages]]` from the active host store's cached bundle registry
    // (zero per-request disk scan); secondary federated `?store_id=` queries still project the
    // enabled Workbench/plugin pages scoped against `target` when plugin overrides live there.
    let proj_store = target.store.clone();
    let proj_path = target.store_path.clone();
    let proj_cache = s.read_cache.clone();
    let proj_cfg = s.cfg.clone();
    let proj_ov = s.cfg.ui_asset_overlay();
    let _ = crate::rev_table::ensure_rev_table_fresh(s, &target, false, true).await?;
    let Some(pre_resolved) = load_resolved_views_config(s, &target).await? else {
        return Ok(disabled_resp());
    };
    let use_domain_rev = pre_resolved.cfg.store_backed;
    let query_params = params.clone();
    let query_canon = canonical_params_key(&params);
    let kind_s = match kind { ViewsListKind::Classes => "classes", ViewsListKind::Instances => "instances" };
    let (wep_s, mu_s) = (VIEWS_WRITE_EPOCH.load(Ordering::Acquire).to_string(), if vc.multi_user { "1" } else { "0" });
    let qparams = [("kind", kind_s), ("mu", mu_s), ("p", vc.caller.principal.as_str()), ("q", &query_canon), ("wep", &wep_s)];
    let rev_spec = crate::rev_table::DomainRevQuery {
        domain: "views", extra_domains: &["shell"], params: &qparams,
        check_cfg: true, fence_plugins: true, ..crate::rev_table::DomainRevQuery::simple("views")
    };
    let stamp = if use_domain_rev && fast_ok {
        match crate::rev_table::precheck_domain_rev(s, &target, method, headers, auth, &rev_spec).await? {
            crate::rev_table::DomainRevCheck::NotModified(resp) => return Ok(resp),
            crate::rev_table::DomainRevCheck::Proceed { stamp, .. } => Some(stamp),
        }
    } else if use_domain_rev {
        let tbl = crate::rev_table::ensure_rev_table_fresh(s, &target, false, true).await?;
        Some(crate::rev_table::snapshot_domain_rev_stamp(&tbl, &s.cfg, headers, auth, &rev_spec))
    } else {
        None
    };
    let proj_ui_dir = pre_resolved
        .cfg
        .ui_dir
        .or_else(|| ui_assets_dir_for_config(s.cfg.config_path.as_deref()));
    let projected = blocking(move || {
        Ok(pages::project_enabled_page_views(
            &proj_store, &proj_path, &proj_cache, &proj_cfg, &proj_ov, proj_ui_dir.as_deref(),
        ))
    })
    .await?;
    let list_key = ViewsListKey {
        boot_id: s.boot_id.clone(),
        store_path: target.store_path.clone(),
        store_id: target.store_id.clone(),
        kind,
        multi_user: vc.multi_user,
        viewer_scope: viewer_scope.clone(),
        principal: vc.caller.principal.clone(),
        projected_digest: projected.digest.clone(),
        query: query_canon,
    };
    let prep_req = ListPrepReq {
        cfg_inp: ViewsCfgInput::from_state(s, &target),
        list_key: list_key.clone(),
        params: query_params.clone(),
        projected: projected.clone(),
        has_class_id: kind == ViewsListKind::Instances && params.contains_key("class_id"),
        empty_ok: is_valid_empty_list_query(kind, &params),
        fast_ok,
    };
    match blocking(move || prepare_views_list_sync(&prep_req)).await? {
        ListPrep::Disabled => Ok(disabled_resp()),
        ListPrep::Hit { payload } => {
            let etag = stamp.map(|st| st.etag).unwrap_or_else(|| {
                weak_content_etag("views", &viewer_scope, &[&target.store_id], &payload.raw)
            });
            Ok(build_private_weak_etag_response(method, headers, etag, payload.raw, payload.gzip))
        }
        ListPrep::Miss { resolved, probe, target_db, pre_epoch } => {
            let target_db = *target_db;
            let ctx = ReqCtx::from_resolved(s, vc, target, resolved);
            ctx.set_store(&mut params);
            let mut val = ctx.call(kind.method(), kind.tool(), Value::Object(params)).await?;
            if kind == ViewsListKind::Instances {
                let (multi_user, viewer) = (ctx.vc.multi_user, ctx.vc.caller.principal.as_str());
                if let Some(arr) = val.get_mut("instances").and_then(Value::as_array_mut) {
                    arr.retain(|rec| {
                        let owner = rec.get("owner").and_then(Value::as_str).unwrap_or("");
                        let scope = rec
                            .pointer("/instance/placement/workbench_scope")
                            .and_then(Value::as_str);
                        is_instance_visible_to_principal(owner, scope, viewer, multi_user)
                    });
                }
                val = pages::merge_projected_instances(Some(val), &projected, &query_params);
            } else {
                val = pages::merge_projected_classes(Some(val), &projected, &query_params);
            }
            let payload = encode_json_payload(&val)?;
            if fast_ok
                && ctx.cfg.store_backed
                && !probe.has_pending_journal
                && VIEWS_WRITE_EPOCH.load(Ordering::Acquire) == pre_epoch
            {
                let sp = ctx.target.store_path.clone();
                let st = ctx.target.store.clone();
                let entry_payload = payload.clone();
                let store_uid = probe.store_uid.clone();
                let node_sig = probe.node_sig;
                let pre_seq = probe.seq;
                let _ = blocking(move || {
                    let stable = if target_db.is_some() {
                        capture_db_stamp(&sp) == target_db
                    } else {
                        node_sig.is_some() && st.head_seq().ok() == Some(pre_seq)
                    };
                    if stable && VIEWS_WRITE_EPOCH.load(Ordering::Acquire) == pre_epoch {
                        store_list_cache_entry(
                            list_key,
                            ViewsListEntry {
                                store_uid, db_stamp: target_db, node_sig,
                                write_epoch: pre_epoch, payload: entry_payload, cached_at: Instant::now(),
                            },
                        );
                    }
                    Ok::<(), ApiErr>(())
                })
                .await;
            }
            let etag = stamp.map(|st| st.etag).unwrap_or_else(|| {
                weak_content_etag("views", &viewer_scope, &[&ctx.target.store_id, &probe.store_uid], &payload.raw)
            });
            Ok(build_private_weak_etag_response(method, headers, etag, payload.raw, payload.gzip))
        }
    }
}

async fn handle_list_classes(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    handle_list_common(&s, &method, &headers, auth.as_ref().map(|e| &e.0), &q, ViewsListKind::Classes)
        .await
}

async fn load_projected_for_ctx(ctx: &ReqCtx<'_>) -> Result<pages::ProjectedViewsSnapshot, ApiErr> {
    let st = ctx.target.store.clone();
    let sp = ctx.target.store_path.clone();
    let rc = ctx.s.read_cache.clone();
    let cfg = ctx.s.cfg.clone();
    let ov = ctx.s.cfg.ui_asset_overlay();
    let ud = ctx.effective_ui_dir();
    blocking(move || Ok(pages::project_enabled_page_views(&st, &sp, &rc, &cfg, &ov, ud.as_deref()))).await
}

async fn find_unshadowed_projected_for_ctx(
    ctx: &ReqCtx<'_>,
    cid: &str,
) -> Result<Option<Value>, ApiErr> {
    let key = cid.trim();
    let proj = load_projected_for_ctx(ctx).await?;
    let hit = proj.find_class(key).cloned().or_else(|| {
        (!key.is_empty() && !key.starts_with("vc_") && !key.contains('.'))
            .then(|| proj.find_class(&format!("vc_{key}")).cloned())
            .flatten()
    });
    Ok(hit)
}

async fn reject_if_projected_builtin_class(
    ctx: &ReqCtx<'_>,
    cid: &str,
    for_instantiate: bool,
) -> Result<(), ApiErr> {
    if let Some(rec) = find_unshadowed_projected_for_ctx(ctx, cid).await? {
        let id = rec.pointer("/class/id").and_then(Value::as_str).unwrap_or(cid);
        let pdm = rec.pointer("/class/paradigm").and_then(Value::as_str).unwrap_or("");
        let page_or_mod =
            rec.pointer("/class/page").is_some() || pdm == "imp.module@1" || id == "views.views";
        if !for_instantiate || page_or_mod {
            let orig = rec.pointer("/class/origin").and_then(Value::as_str).unwrap_or("builtin");
            let plug = rec.pointer("/class/plugin").and_then(Value::as_str).unwrap_or("widgets");
            return Err(forbidden(format!(
                "E_VIEW_CLASS_BUILTIN: prebuilt {orig} view_class '{id}' cannot be mutated or deleted (source: '{plug}')"
            )));
        }
    } else if for_instantiate && cid.trim().contains('.') {
        return Err(ApiErr::not_found(format!("view_class '{}' not found", cid.trim())));
    }
    Ok(())
}

async fn handle_get_class(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else {
        return Ok(disabled_resp());
    };
    let cid = clean_id(&id, "class_id")?;
    if let Some(rec) = find_unshadowed_projected_for_ctx(&ctx, &cid).await? {
        return Ok(private_json(StatusCode::OK, pages::projected_class_get_response(&rec, &q)?));
    }
    let mut p = ctx.store_map();
    p.insert("class_id".into(), json!(cid));
    put_q_u64(&q, &mut p, "version")?;
    put_q_bool(&q, &mut p, "include_revisions")?;
    let val = ctx.call("views/class_get", "view_class_get", Value::Object(p)).await?;
    if val.pointer("/record/class/page").is_some()
        || val.pointer("/record/owner").and_then(Value::as_str) == Some("local:widgets")
        || matches!(
            val.pointer("/record/class/origin").and_then(Value::as_str),
            Some("builtin" | "plugin")
        )
    {
        return Err(ApiErr::not_found(format!("view_class '{cid}' not found")));
    }
    Ok(private_json(StatusCode::OK, val))
}

async fn handle_delete_plan(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else {
        return Ok(disabled_resp());
    };
    let cid = clean_id(&id, "class_id")?;
    reject_if_projected_builtin_class(&ctx, &cid, false).await?;
    let mut p = ctx.store_map();
    p.insert("class_id".into(), json!(cid));
    put_q_str(&q, &mut p, "instance_policy");
    put_q_str(&q, &mut p, "data_policy");
    put_q_u64(&q, &mut p, "trash_ttl_ms")?;
    Ok(private_json(
        StatusCode::OK,
        ctx.call("views/class_delete_plan", "view_class_delete_plan", Value::Object(p)).await?,
    ))
}

async fn handle_list_instances(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    handle_list_common(&s, &method, &headers, auth.as_ref().map(|e| &e.0), &q, ViewsListKind::Instances)
        .await
}

async fn handle_save_class(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/class_save", tool: "view_class_save", path_field: None, bytes }).await
}

async fn handle_fork_class(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/class_fork", tool: "view_class_fork", path_field: Some(("source_class_id", id)), bytes }).await
}

async fn handle_revert_class(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/class_revert", tool: "view_class_revert", path_field: Some(("class_id", id)), bytes }).await
}

async fn handle_delete_class(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/class_delete", tool: "view_class_delete", path_field: Some(("class_id", id)), bytes }).await
}

async fn handle_restore_class(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/class_restore", tool: "view_class_restore", path_field: Some(("class_id", id)), bytes }).await
}

async fn handle_create_instance(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/instance_create", tool: "view_instance_create", path_field: None, bytes }).await
}

async fn handle_update_instance(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/instance_update", tool: "view_instance_update", path_field: Some(("instance_id", id)), bytes }).await
}

async fn handle_move_instance(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/instance_move", tool: "view_instance_move", path_field: Some(("instance_id", id)), bytes }).await
}

async fn handle_delete_instance(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/instance_delete", tool: "view_instance_delete", path_field: Some(("instance_id", id)), bytes }).await
}

/// Reads a UTF-8 file strictly confined inside `ui_dir`, rejecting traversal, dotfiles, symlinks
/// at every path component, disallowed extensions, and files exceeding `max_bytes`.
fn read_confined_ui_file(
    ui_dir: Option<&Path>,
    rel: &str,
    allowed_exts: &[&str],
    max_bytes: u64,
) -> Result<(String, String), ApiErr> {
    let Some(root) = ui_dir else {
        return Err(ApiErr::not_found("UI assets directory is not configured"));
    };
    if rel.is_empty()
        || rel.len() > 256
        || rel.contains('\\')
        || rel.contains(':')
        || rel.chars().any(char::is_control)
        || rel.starts_with('/')
        || rel.ends_with('/')
    {
        return Err(forbidden("E_UNSAFE_PATH: asset path must be a clean relative path"));
    }
    let mut segs = Vec::new();
    for comp in Path::new(rel).components() {
        let Component::Normal(os) = comp else {
            return Err(forbidden("E_UNSAFE_PATH: path traversal is forbidden"));
        };
        let Some(s) = os.to_str() else {
            return Err(forbidden("E_UNSAFE_PATH: non-UTF-8 path segment"));
        };
        if s.is_empty() || s.starts_with('.') {
            return Err(forbidden("E_UNSAFE_PATH: hidden path segments are forbidden"));
        }
        segs.push(s.to_string());
    }
    let Some(last) = segs.last() else {
        return Err(forbidden("E_UNSAFE_PATH: empty asset path"));
    };
    let ext = Path::new(last)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| forbidden("E_UNSAFE_PATH: asset path requires a file extension"))?;
    if !allowed_exts.contains(&ext.as_str()) {
        return Err(forbidden(format!("E_UNSAFE_PATH: unsupported asset extension '.{ext}'")));
    }
    let canon_root = std::fs::canonicalize(root).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ApiErr::not_found("UI assets directory not found"),
        _ => forbidden(format!("E_UNSAFE_PATH: cannot resolve UI assets root: {e}")),
    })?;
    let mut cur = canon_root.clone();
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let meta = std::fs::symlink_metadata(&cur).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ApiErr::not_found("view asset not found"),
            _ => forbidden(format!("E_UNSAFE_PATH: cannot stat view asset: {e}")),
        })?;
        if meta.file_type().is_symlink() {
            return Err(forbidden("E_UNSAFE_PATH: symlinked view asset is forbidden"));
        }
        let is_last = idx + 1 == segs.len();
        if is_last && !meta.file_type().is_file() {
            return Err(forbidden("E_UNSAFE_PATH: view asset must be a regular file"));
        }
        if !is_last && !meta.file_type().is_dir() {
            return Err(forbidden("E_UNSAFE_PATH: parent segment is not a directory"));
        }
        if is_last && meta.len() > max_bytes {
            return Err(ApiErr::bad(format!("view asset exceeds {max_bytes}-byte limit")));
        }
    }
    let canon_file = std::fs::canonicalize(&cur)
        .map_err(|e| forbidden(format!("E_UNSAFE_PATH: cannot resolve view asset: {e}")))?;
    if !canon_file.starts_with(&canon_root) {
        return Err(forbidden("E_UNSAFE_PATH: view asset escapes UI assets root"));
    }
    use std::io::Read as _;
    let file = std::fs::File::open(&canon_file)
        .map_err(|e| internal_err(format!("failed to open view asset: {e}")))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| internal_err(format!("failed to read view asset: {e}")))?;
    if (bytes.len() as u64) > max_bytes {
        return Err(ApiErr::bad(format!("view asset exceeds {max_bytes}-byte limit")));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| ApiErr::bad("view asset must be valid UTF-8"))?;
    Ok((text, ext))
}

struct RenderInput {
    doc_id: String,
    paradigm: String,
    spec: Value,
    spec_sha256: String,
    version: u64,
    class_tainted: bool,
    read_only: bool,
    frozen: bool,
    mode: MountMode,
    ui_dir: Option<PathBuf>,
    rpc_payloads: BTreeMap<String, Value>,
    param_overrides: BTreeMap<String, Value>,
}

fn compile_render_payload(store: &Store, mut inp: RenderInput) -> Result<Value, ApiErr> {
    let eff_tainted = inp.class_tainted || inp.read_only || inp.frozen;
    if let Some(obj) = inp.spec.as_object_mut() {
        obj.remove("read_only_snapshot");
        obj.remove("frozen_paradigm");
    }
    match inp.paradigm.as_str() {
        "imp.view@1" => {
            let raw = serde_json::to_string(&inp.spec)
                .map_err(|e| ApiErr::bad(format!("failed to encode ViewSpec: {e}")))?;
            let verified = verify_view_spec_json(&raw, eff_tainted).map_err(|diags| {
                let msg = diags
                    .iter()
                    .take(3)
                    .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                ApiErr::bad(format!("invalid ViewSpec: {msg}"))
            })?;
            let opts = ViewCompileOptions {
                source_snapshots: snapshot_store_sources(store, &verified),
                rpc_payloads: inp.rpc_payloads,
                param_overrides: inp.param_overrides,
                doc_id_override: Some(sanitize_doc_id(&inp.doc_id, "view")),
                root_id_override: Some("root".to_string()),
            };
            let doc = compile_view_spec_with_options(&verified, inp.mode, &opts)
                .map_err(|e| ApiErr::bad(format!("ViewSpec compile failed: {e}")))?;
            Ok(json!({
                "paradigm": "imp.view@1",
                "spec_sha256": inp.spec_sha256,
                "version": inp.version,
                "tainted": eff_tainted || verified.tainted,
                "frozen": inp.frozen,
                "ui_document": doc,
            }))
        }
        "imp.doc@1" => {
            let mut doc: UiDocument = serde_json::from_value(inp.spec)
                .map_err(|e| ApiErr::bad(format!("invalid UiDocument: {e}")))?;
            let doc_tainted = eff_tainted
                || doc.capabilities.as_ref().and_then(|c| c.tainted) == Some(true);
            if doc_tainted {
                clamp_doc_read_only(&mut doc);
            }
            validate_ui_document(&doc, inp.mode)
                .map_err(|e| ApiErr::bad(format!("invalid UiDocument: {e}")))?;
            Ok(json!({
                "paradigm": "imp.doc@1",
                "spec_sha256": inp.spec_sha256,
                "version": inp.version,
                "tainted": doc_tainted,
                "frozen": inp.frozen,
                "ui_document": doc,
            }))
        }
        "imp.markdown@1" => {
            let obj = inp.spec.as_object().ok_or_else(|| ApiErr::bad("invalid markdown spec"))?;
            let markdown = if let Some(c) = obj.get("content").and_then(Value::as_str) {
                c.to_string()
            } else if let Some(p) = obj.get("path").and_then(Value::as_str) {
                read_confined_ui_file(inp.ui_dir.as_deref(), p, &["md"], MAX_VIEW_ASSET_BYTES)?.0
            } else {
                return Err(ApiErr::bad("imp.markdown@1 spec requires 'content' or 'path'"));
            };
            Ok(json!({
                "paradigm": "imp.markdown@1",
                "spec_sha256": inp.spec_sha256,
                "version": inp.version,
                "tainted": eff_tainted,
                "frozen": inp.frozen,
                "markdown": markdown,
                "title": obj.get("title").and_then(Value::as_str),
                "empty_label": obj.get("empty_label").and_then(Value::as_str),
            }))
        }
        "imp.frame@1" => {
            let obj = inp.spec.as_object().ok_or_else(|| ApiErr::bad("invalid frame spec"))?;
            if inp.frozen {
                return Ok(json!({
                    "paradigm": "imp.frame@1",
                    "spec_sha256": inp.spec_sha256,
                    "version": inp.version,
                    "tainted": true,
                    "frozen": true,
                    "title": obj.get("title").and_then(Value::as_str),
                }));
            }
            if inp.class_tainted {
                return Err(forbidden(
                    "E_TAINT_BLOCKED: imp.frame@1 is forbidden on Ring 3b and tainted ViewClasses",
                ));
            }
            let protocol = match obj.get("protocol").and_then(Value::as_str) {
                None | Some("imp") => "imp",
                Some("mcp-apps") => "mcp-apps",
                Some(other) => return Err(ApiErr::bad(format!("invalid frame protocol '{other}'"))),
            };
            let mut out = json!({
                "paradigm": "imp.frame@1",
                "spec_sha256": inp.spec_sha256,
                "version": inp.version,
                "tainted": eff_tainted,
                "frozen": false,
                "protocol": protocol,
                "title": obj.get("title").and_then(Value::as_str),
            });
            if let Some(code) = obj.get("module_ts").and_then(Value::as_str) {
                if (code.len() as u64) > MAX_VIEW_ASSET_BYTES {
                    return Err(ApiErr::bad("frame module_ts exceeds 64 KiB limit"));
                }
                out["src_module"] = json!(code);
            } else if let Some(entry) = obj.get("entry").and_then(Value::as_str) {
                let (text, ext) = read_confined_ui_file(
                    inp.ui_dir.as_deref(),
                    entry,
                    &["js", "mjs", "html"],
                    MAX_VIEW_ASSET_BYTES,
                )?;
                if ext == "html" {
                    out["src_html"] = json!(text);
                } else {
                    out["src_module"] = json!(text);
                }
            } else {
                return Err(ApiErr::bad("imp.frame@1 spec requires 'entry' or 'module_ts'"));
            }
            Ok(out)
        }
        other => Err(ApiErr::bad(format!("unsupported view paradigm '{other}'"))),
    }
}

fn parse_mount_mode(raw: Option<&str>) -> Result<MountMode, ApiErr> {
    match raw {
        None | Some("widget") => Ok(MountMode::Widget),
        Some("inline") => Ok(MountMode::Inline),
        Some("layout") => Ok(MountMode::Layout),
        Some(other) => Err(ApiErr::bad(format!("invalid mount mode '{other}'"))),
    }
}

fn detect_frozen_paradigm(doc: &Value) -> Result<&'static str, ApiErr> {
    if doc.get("frozen_paradigm").and_then(Value::as_str) == Some("imp.frame@1") {
        return Ok("imp.frame@1");
    }
    if doc.get("schemaVersion").and_then(Value::as_u64) == Some(1) && doc.get("root").is_some() {
        return Ok("imp.doc@1");
    }
    if doc.get("v").and_then(Value::as_u64) == Some(1) && doc.get("atoms").is_some_and(Value::is_array) {
        return Ok("imp.view@1");
    }
    if doc.get("content").is_some_and(Value::is_string) || doc.get("path").is_some_and(Value::is_string) {
        return Ok("imp.markdown@1");
    }
    Err(ApiErr::bad("unrecognized detached snapshot paradigm"))
}

async fn handle_render(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else {
        return Ok(disabled_resp());
    };
    let mode = parse_mount_mode(opt_trimmed(q.get("mode").map(String::as_str)).as_deref())?;
    let q_tainted = match opt_trimmed(q.get("tainted").map(String::as_str)).as_deref() {
        None | Some("false") | Some("0") => false,
        Some("true") | Some("1") => true,
        Some(_) => return Err(ApiErr::bad("query 'tainted' must be true or false")),
    };
    let q_class = opt_trimmed(q.get("class_id").map(String::as_str));
    let q_inst = opt_trimmed(q.get("instance_id").map(String::as_str));
    if q_class.is_some() == q_inst.is_some() {
        return Err(ApiErr::bad("GET /api/views/render requires exactly one of 'class_id' or 'instance_id'"));
    }
    let ui_dir = ctx.effective_ui_dir();
    let (class_id, req_version) = if let Some(raw_iid) = q_inst {
        let iid = clean_id(&raw_iid, "instance_id")?;
        let st = ctx.target.store.clone();
        let iid_c = iid.clone();
        let node = blocking(move || st.node_get(&iid_c).map_err(ApiErr::from)).await?;
        let Some(node) = node.filter(|n| !n.deleted && n.tags.iter().any(|t| t == "view_instance")) else {
            return Err(ApiErr::not_found(format!("view_instance '{iid}' not found")));
        };
        let scope = stored_instance_workbench_scope(&node.body);
        if !is_instance_visible_to_principal(
            &node.owner,
            scope,
            &ctx.vc.caller.principal,
            ctx.vc.multi_user,
        ) {
            return Err(forbidden(format!(
                "permission denied: caller '{}' cannot read personal view_instance '{iid}'",
                ctx.vc.caller.principal
            )));
        }
        if let Some(snap) = node.body.get("detached_snapshot").filter(|v| v.is_object()) {
            let frozen_doc = snap.get("frozen_document").cloned().unwrap_or(Value::Null);
            let paradigm = detect_frozen_paradigm(&frozen_doc)?.to_string();
            let version = snap.get("source_class_version").and_then(Value::as_u64).unwrap_or(1);
            let sha = sha256_hex_json(&frozen_doc);
            let st = ctx.target.store.clone();
            let inp = RenderInput {
                doc_id: iid,
                paradigm,
                spec: frozen_doc,
                spec_sha256: sha,
                version,
                class_tainted: true,
                read_only: true,
                frozen: true,
                mode,
                ui_dir,
                rpc_payloads: BTreeMap::new(),
                param_overrides: BTreeMap::new(),
            };
            let out = blocking(move || compile_render_payload(&st, inp)).await?;
            return Ok(private_json(StatusCode::OK, out));
        }
        let cid = node
            .body
            .get("class_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiErr::bad("view_instance missing class_id"))?
            .to_string();
        let pinned = (node.body.get("upgrade_policy").and_then(Value::as_str) == Some("pin_version"))
            .then(|| node.body.get("pinned_class_version").and_then(Value::as_u64))
            .flatten();
        (cid, pinned)
    } else {
        let cid = clean_id(q_class.as_deref().unwrap_or(""), "class_id")?;
        let ver = match opt_trimmed(q.get("version").map(String::as_str)) {
            Some(v) => Some(v.parse::<u64>().map_err(|_| ApiErr::bad("query 'version' must be an integer"))?),
            None => None,
        };
        (cid, ver)
    };

    let got = if let Some(rec) = find_unshadowed_projected_for_ctx(&ctx, &class_id).await? {
        let mut qv = HashMap::new();
        if let Some(v) = req_version {
            qv.insert("version".into(), v.to_string());
        }
        pages::projected_class_get_response(&rec, &qv)?
    } else {
        let mut p = ctx.store_map();
        p.insert("class_id".into(), json!(class_id));
        if let Some(v) = req_version {
            p.insert("version".into(), json!(v));
            p.insert("include_revisions".into(), json!(true));
        }
        let g = ctx.call("views/class_get", "view_class_get", Value::Object(p)).await?;
        if g.pointer("/record/class/page").is_some()
            || g.pointer("/record/owner").and_then(Value::as_str) == Some("local:widgets")
            || matches!(
                g.pointer("/record/class/origin").and_then(Value::as_str),
                Some("builtin" | "plugin")
            )
        {
            return Err(ApiErr::not_found(format!("view_class '{class_id}' not found")));
        }
        g
    };
    let cls = got
        .pointer("/record/class")
        .ok_or_else(|| ApiErr(StatusCode::BAD_GATEWAY, "views/class_get missing record.class".into()))?;
    let active_ver = got.get("active_version").and_then(Value::as_u64).unwrap_or(1);
    let paradigm = got
        .get("revisions")
        .and_then(Value::as_array)
        .and_then(|revs| revs.iter().find(|r| r.get("version").and_then(Value::as_u64) == Some(active_ver)))
        .and_then(|r| r.get("paradigm").and_then(Value::as_str))
        .or_else(|| cls.get("paradigm").and_then(Value::as_str))
        .ok_or_else(|| ApiErr(StatusCode::BAD_GATEWAY, "views/class_get missing paradigm".into()))?
        .to_string();
    let class_tainted = q_tainted
        || cls.get("tainted").and_then(Value::as_bool) == Some(true)
        || cls.get("ring").and_then(Value::as_str) == Some("ring3b");
    let mut spec = got.get("active_spec").cloned().unwrap_or(Value::Null);
    let spec_sha256 = got
        .get("active_spec_sha256")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| sha256_hex_json(&spec));
    if paradigm == "imp.frame@1"
        && !class_tainted
        && matches!(cls.get("origin").and_then(Value::as_str), Some("builtin" | "plugin"))
    {
        if let (Some(plug), Some(entry)) = (
            cls.get("plugin").and_then(Value::as_str).map(str::to_string),
            spec.get("entry").and_then(Value::as_str).map(str::to_string),
        ) {
            let (st, sp, rc, cfg, ov) = (
                ctx.target.store.clone(), ctx.target.store_path.clone(),
                ctx.s.read_cache.clone(), ctx.s.cfg.clone(), ctx.s.cfg.ui_asset_overlay(),
            );
            let code = blocking(move || {
                pages::read_projected_plugin_frame_asset(&st, &sp, &rc, &cfg, &ov, &plug, &entry)
                    .ok_or_else(|| ApiErr::not_found(format!("plugin frame asset '{plug}:{entry}' not found")))
            })
            .await?;
            if let Some(obj) = spec.as_object_mut() {
                obj.insert("module_ts".into(), json!(code));
            }
        }
    }
    let (rpc_payloads, param_overrides) = if paradigm == "imp.view@1" {
        render::prepare_view_render_inputs(
            &ctx, &headers, auth.as_ref(), &spec, cls.get("granted_manifest"),
            q.get("params").map(String::as_str), class_tainted || ctx.vc.read_only,
        ).await?
    } else {
        (BTreeMap::new(), BTreeMap::new())
    };
    let slug = cls.get("slug").and_then(Value::as_str).unwrap_or("view").to_string();
    let st = ctx.target.store.clone();
    let inp = RenderInput {
        doc_id: slug,
        paradigm,
        spec,
        spec_sha256,
        version: active_ver,
        class_tainted,
        read_only: ctx.vc.read_only,
        frozen: false,
        mode,
        ui_dir,
        rpc_payloads,
        param_overrides,
    };
    let out = blocking(move || compile_render_payload(&st, inp)).await?;
    Ok(private_json(StatusCode::OK, out))
}

#[cfg(test)]
#[path = "views_rpc_test.rs"]
mod tests;
