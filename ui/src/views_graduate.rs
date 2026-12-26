//! Views M2b helpers: dynamic `/?view=v_<slug>` promoted-page projection + cache stamps and
//! decoupled live `ui_construct` auto-graduation via OOP `PluginHost` RPC (`0` `impromptu_views` dep).

use super::{
    call_views_rpc, canonical_or_clean, check_multi_user_config, internal_err,
    invalidate_views_list_cache, resolve_views_caller_with_cfg, AuthContext, ViewsRelayConfig,
    VIEWS_PLUGIN,
};
use crate::attachments::is_builtin_plugin_launchable;
use crate::multistore::MountedStore;
use crate::plugins::{disabled_plugin_names_from_records, load_spec_for_entry};
use crate::server::{blocking, ApiErr, AppState};
use crate::surface_verify::{is_taint_safe_capability, verify_view_spec_json};
use crate::ui_construct::{
    attach_graduation_to_construct_result, clamp_view_spec_value_read_only,
    extract_live_graduation_input, UiConstructGraduateInput, UiConstructGraduation,
    UiConstructTarget,
};
use crate::view_compiler::{compile_view_spec_with_options, MountMode, ViewCompileOptions};
use axum::http::{HeaderMap, StatusCode};
use impromptu_core::config::opt_trimmed;
use impromptu_core::plugin::exec::apply_host_config_and_groups_with_overlay;
use impromptu_core::plugin::{lookup_builtin_plugin, HostContext, PluginSpec};
use impromptu_services::plugin_bridge::list_plugins;
use impromptu_store::{Caller, Store};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const VIEWS_DEFAULT_BIN: &str = "impromptu-views";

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

pub(super) fn parse_views_relay_config(spec: &PluginSpec) -> Result<ViewsRelayConfig, ApiErr> {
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

fn is_multi_user_config(cfg_path: Option<&Path>) -> bool {
    check_multi_user_config(cfg_path).unwrap_or(true)
}

/// Reads a persisted `view_instance` node's `placement.workbench_scope`, falling back to legacy
/// `workspace_scope` only when the canonical key is absent (fail-closed) before `view_recover` runs.
pub(super) fn stored_instance_workbench_scope(body: &Value) -> Option<&str> {
    let pl = body.get("placement")?.as_object()?;
    match pl.get("workbench_scope") {
        Some(v) => v.as_str(),
        None => pl.get("workspace_scope").and_then(Value::as_str),
    }
}

pub(super) fn is_instance_visible_to_principal(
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

/// Combined `/api/mvp/plugins` cache stamp covering `plugins` rows and live promoted view pages.
pub(crate) fn read_mvp_plugins_stamp(store: &Store) -> Option<(bool, u64)> {
    crate::plugins::read_plugins_table_stamp(store)
        .ok()
        .map(|(has, hash)| (has, hash ^ read_promoted_view_pages_stamp(store).rotate_left(13)))
}

/// Fast content stamp over live `surface = "page"` `view_instance` nodes and their backing
/// `view_class` nodes so `/api/mvp/plugins` and `/` caches never serve stale 304s after promotion,
/// demotion, soft-close, restore, or class deletion (including direct OOP tool mutations).
pub(crate) fn read_promoted_view_pages_stamp(store: &Store) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let Ok(mut nodes) = store.node_query(impromptu_store::NodeQuery {
        tags: vec![
            "view_instance".into(),
            "view:surface:page".into(),
            "status:active".into(),
        ],
        limit: Some(500),
        ..Default::default()
    }) else {
        return 0;
    };
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    nodes.len().hash(&mut h);
    let mut class_ids = BTreeSet::new();
    for n in &nodes {
        (n.id.as_str(), n.version, n.owner.as_str()).hash(&mut h);
        if let Some(cid) = n.body.get("class_id").and_then(Value::as_str) {
            cid.hash(&mut h);
            class_ids.insert(cid.to_string());
        }
    }
    for cid in class_ids {
        match store.node_get(&cid) {
            Ok(Some(cn)) if !cn.deleted && cn.has_tag("view_class") => {
                (cid.as_str(), cn.version, cn.body.get("lifecycle").and_then(Value::as_str))
                    .hash(&mut h);
            }
            _ => (cid.as_str(), 0_u64).hash(&mut h),
        }
    }
    h.finish()
}

const MAX_PROMOTED_VIEW_CACHE_ENTRIES: usize = 32;
static PROMOTED_VIEW_SNAPSHOT_GEN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, PartialEq, Eq, Hash)]
struct PromotedViewCacheKey {
    rev_table_id: usize,
    store_path: PathBuf,
    store_uid: String,
    views_rev: u64,
    views_write_epoch: u64,
    mvp_epoch: u64,
}

struct PromotedViewCandidate {
    owner: String,
    scope: Option<String>,
    decl: crate::mvp_pages::MvpPluginPageDecl,
}

struct PromotedViewSnapshot {
    gen: u64,
    candidates: Vec<PromotedViewCandidate>,
}

/// Cache fencing inputs for [`collect_promoted_view_pages_cached`].
pub(crate) struct PromotedViewsCacheScope<'a> {
    pub(crate) store_path: &'a Path,
    pub(crate) store_uid: &'a str,
    pub(crate) rev_table: &'a crate::rev_table::DomainRevTable,
    pub(crate) mvp_epoch: u64,
}

fn load_promoted_view_candidates(store: &Store) -> Result<Vec<PromotedViewCandidate>, ()> {
    let nodes = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec![
                "view_instance".into(),
                "view:surface:page".into(),
                "status:active".into(),
            ],
            limit: Some(500),
            ..Default::default()
        })
        .map_err(|_| ())?;
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let mut class_cache: HashMap<String, Option<impromptu_store::Node>> = HashMap::new();
    let mut staged: Vec<(u32, String, String, PromotedViewCandidate)> = Vec::new();
    for node in nodes {
        if node.deleted
            || node.body.get("lifecycle").and_then(Value::as_str) != Some("active")
            || node.body.get("surface").and_then(Value::as_str) != Some("page")
            || node.body.get("detached_snapshot").is_some_and(|v| !v.is_null())
        {
            continue;
        }
        let Some(placement) = node.body.get("placement").and_then(Value::as_object) else {
            continue;
        };
        let scope = stored_instance_workbench_scope(&node.body).map(str::to_string);
        let Some(page_slug) = placement.get("page_slug").and_then(Value::as_str) else {
            continue;
        };
        if !crate::mvp_pages::is_valid_promoted_view_page_id(page_slug) {
            continue;
        }
        let Some(class_id) = node.body.get("class_id").and_then(Value::as_str) else {
            continue;
        };
        let cls_node = match class_cache.entry(class_id.to_string()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let loaded = store
                    .node_get(class_id)
                    .map_err(|_| ())?
                    .filter(|c| !c.deleted && c.has_tag("view_class"));
                e.insert(loaded)
            }
        };
        let Some(cn) = cls_node.as_ref() else {
            continue;
        };
        if !matches!(
            cn.body.get("lifecycle").and_then(Value::as_str),
            Some("active" | "deprecated")
        ) {
            continue;
        }
        let title = node
            .body
            .get("title_override")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| cn.body.get("title").and_then(Value::as_str))
            .unwrap_or(page_slug)
            .to_string();
        let description = cn
            .body
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let icon = cn
            .body
            .get("icon")
            .and_then(Value::as_str)
            .unwrap_or("eye")
            .to_string();
        let primary_nav = placement.get("page_nav").and_then(Value::as_str) == Some("primary");
        let order = placement
            .get("order")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        if let Some(decl) =
            crate::mvp_pages::build_promoted_view_page(crate::mvp_pages::PromotedViewPageInput {
                page_slug: page_slug.to_string(),
                instance_id: node.id.clone(),
                title,
                description,
                icon,
                primary_nav,
                order,
            })
        {
            staged.push((
                order,
                page_slug.to_string(),
                node.id,
                PromotedViewCandidate {
                    owner: node.owner,
                    scope,
                    decl,
                },
            ));
        }
    }
    staged.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    Ok(staged.into_iter().map(|(_, _, _, c)| c).collect())
}

fn filter_promoted_view_candidates(
    candidates: &[PromotedViewCandidate],
    snapshot_gen: u64,
    cfg_path: Option<&Path>,
    viewer_principal: &str,
) -> (Vec<crate::mvp_pages::MvpPluginPageDecl>, u64) {
    if candidates.is_empty() || viewer_principal.is_empty() {
        return (Vec::new(), 0);
    }
    use std::hash::{Hash, Hasher};
    let multi_user = is_multi_user_config(cfg_path);
    let mut out = Vec::new();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    snapshot_gen.hash(&mut h);
    for (idx, c) in candidates.iter().enumerate() {
        if is_instance_visible_to_principal(&c.owner, c.scope.as_deref(), viewer_principal, multi_user)
        {
            idx.hash(&mut h);
            out.push(c.decl.clone());
        }
    }
    if out.is_empty() {
        return (out, 0);
    }
    let sig = h.finish().max(1);
    (out, sig)
}

/// Projects live, viewer-authorized `surface = "page"` `ViewInstance`s into `[[ui.pages]]`
/// descriptors for the `views` plugin (`/?view=v_<slug>`, `page_nav = "primary" | "none"`).
pub(crate) fn collect_promoted_view_pages(
    store: &Store,
    cfg_path: Option<&Path>,
    viewer_principal: &str,
) -> Vec<crate::mvp_pages::MvpPluginPageDecl> {
    if viewer_principal.is_empty() {
        return Vec::new();
    }
    let Ok(candidates) = load_promoted_view_candidates(store) else {
        return Vec::new();
    };
    filter_promoted_view_candidates(&candidates, 0, cfg_path, viewer_principal).0
}

/// Cached variant of [`collect_promoted_view_pages`] fenced by `domain_revs.views`,
/// `VIEWS_WRITE_EPOCH`, and `mvp_epoch`. Stores viewer-independent candidates and filters per
/// viewer on every call so personal pages never leak across principals.
///
/// Returns `(pages, filtered_sig, cache_hit)` where `filtered_sig` is `0` when `pages` is empty
/// and otherwise uniquely identifies the filtered snapshot for `GET /` ETag memoization.
pub(crate) fn collect_promoted_view_pages_cached(
    store: &Store,
    scope: &PromotedViewsCacheScope<'_>,
    cfg_path: Option<&Path>,
    viewer_principal: &str,
) -> (Vec<crate::mvp_pages::MvpPluginPageDecl>, u64, bool) {
    static CACHE: OnceLock<Mutex<HashMap<PromotedViewCacheKey, Arc<PromotedViewSnapshot>>>> =
        OnceLock::new();
    if viewer_principal.is_empty() {
        return (Vec::new(), 0, true);
    }
    let pre_rev = scope.rev_table.core_rev(crate::rev_table::CoreDomain::Views);
    let pre_epoch = super::VIEWS_WRITE_EPOCH.load(Ordering::Acquire);
    let key = PromotedViewCacheKey {
        rev_table_id: std::ptr::from_ref(scope.rev_table) as usize,
        store_path: scope.store_path.to_path_buf(),
        store_uid: scope.store_uid.to_string(),
        views_rev: pre_rev,
        views_write_epoch: pre_epoch,
        mvp_epoch: scope.mvp_epoch,
    };
    let lock = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = lock.lock().ok().and_then(|g| g.get(&key).cloned()) {
        let (pages, sig) =
            filter_promoted_view_candidates(&hit.candidates, hit.gen, cfg_path, viewer_principal);
        return (pages, sig, true);
    }
    let Ok(candidates) = load_promoted_view_candidates(store) else {
        return (Vec::new(), 0, false);
    };
    let snap = Arc::new(PromotedViewSnapshot {
        gen: PROMOTED_VIEW_SNAPSHOT_GEN.fetch_add(1, Ordering::Relaxed),
        candidates,
    });
    if scope.rev_table.core_rev(crate::rev_table::CoreDomain::Views) == pre_rev
        && super::VIEWS_WRITE_EPOCH.load(Ordering::Acquire) == pre_epoch
    {
        if let Ok(mut guard) = lock.lock() {
            guard.retain(|k, _| {
                k.rev_table_id != key.rev_table_id
                    || k.store_path != key.store_path
                    || k.store_uid != key.store_uid
            });
            if guard.len() >= MAX_PROMOTED_VIEW_CACHE_ENTRIES {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&snap));
        }
    }
    let (pages, sig) =
        filter_promoted_view_candidates(&snap.candidates, snap.gen, cfg_path, viewer_principal);
    (pages, sig, false)
}

pub(super) fn infer_graduation_metadata(spec: &Value, tainted: bool) -> (Value, Value, Value) {
    let mut caps = BTreeSet::from(["ui.read".to_string(), "state.read".to_string()]);
    let mut writes = BTreeSet::new();
    let allow_sandbox_cap = |c: &str| {
        !c.ends_with(":*")
            && !matches!(c, "agent.spawn" | "shell" | "plugin.action")
            && impromptu_services::blocks::is_valid_ui_capability(c)
    };
    if let Some(arr) = spec.get("capabilities").and_then(Value::as_array) {
        for raw in arr.iter().filter_map(Value::as_str).map(str::trim) {
            if raw.ends_with(":*") {
                continue;
            }
            if let Some(scope) = raw.strip_prefix("store.read:") {
                let scoped = format!("state.read:{scope}");
                if is_taint_safe_capability(&scoped) {
                    caps.insert(scoped);
                }
            } else if raw == "store.read" {
                caps.insert("state.read".into());
            } else if !tainted {
                if let Some(scope) = raw.strip_prefix("store.write:") {
                    let scoped = format!("state.write:{scope}");
                    if allow_sandbox_cap(&scoped) {
                        caps.insert(scoped);
                        writes.insert(scope.to_string());
                    }
                } else if raw == "store.write" {
                    caps.insert("state.write".into());
                } else if allow_sandbox_cap(raw) {
                    if let Some(scope) = raw.strip_prefix("state.write:") {
                        writes.insert(scope.to_string());
                    }
                    caps.insert(raw.to_string());
                }
            } else if is_taint_safe_capability(raw) {
                caps.insert(raw.to_string());
            }
        }
    }
    // Align with the compiled UiDocument manifest (query-tag read caps and lowered action
    // write/plugin.action caps). Omit `reads` alongside `state.read` (matching `plugins/views`
    // default_capabilities_for) so legacy `store.read:nodes` never shadows compiled tag scopes
    // or blocks later non-widening source-tag edits; mountDocument still enforces doc.capabilities.
    if let Some(mf) = serde_json::to_string(spec)
        .ok()
        .and_then(|raw| verify_view_spec_json(&raw, tainted).ok())
        .and_then(|v| {
            compile_view_spec_with_options(&v, MountMode::Widget, &ViewCompileOptions::default()).ok()
        })
        .and_then(|d| d.capabilities)
    {
        for c in mf.capabilities {
            if tainted {
                if !c.ends_with(":*") && is_taint_safe_capability(&c) {
                    caps.insert(c);
                }
            } else if allow_sandbox_cap(&c) {
                caps.insert(c);
            }
        }
        if !tainted {
            for w in mf.writes.into_iter().flatten() {
                if !w.trim().is_empty() && !impromptu_services::blocks::is_proto_segment(&w) {
                    writes.insert(w);
                }
            }
        }
    }
    let mut cap_obj = Map::new();
    cap_obj.insert("capabilities".into(), json!(caps.into_iter().collect::<Vec<_>>()));
    if !tainted && !writes.is_empty() {
        cap_obj.insert("writes".into(), json!(writes.into_iter().collect::<Vec<_>>()));
    }
    if tainted {
        cap_obj.insert("tainted".into(), json!(true));
    }

    let mut shared_reads = Vec::new();
    if let Some(sources) = spec.get("sources").and_then(Value::as_object) {
        for src in sources.values() {
            let sid = src.get("store_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let mut push_sr = |mut entry: Value| {
                if let (Some(o), Some(s)) = (entry.as_object_mut(), sid) {
                    o.insert("store_id".into(), json!(s));
                }
                shared_reads.push(entry);
            };
            if let Some(read) = src.get("read").and_then(Value::as_object) {
                if let Some(nodes) = read.get("Nodes").and_then(Value::as_object) {
                    let tags: Vec<String> = ["tags", "any_tags"]
                        .iter()
                        .filter_map(|k| nodes.get(*k).and_then(Value::as_array))
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    if !tags.is_empty() {
                        push_sr(json!({ "kind": "nodes", "tags": tags }));
                    }
                } else if let Some(tr) = read.get("TableRows").and_then(Value::as_object) {
                    if let Some(tbl) = tr.get("table").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        push_sr(json!({ "kind": "table", "table": tbl }));
                    }
                } else if let Some(ed) = read.get("Edges").and_then(Value::as_object) {
                    if let Some(k) = ed.get("kind").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        push_sr(json!({ "kind": "edges", "edge_kind": k }));
                    }
                } else if read.contains_key("Events") {
                    push_sr(json!({ "kind": "events" }));
                }
            } else if let Some(ep) = src
                .pointer("/rpc/endpoint")
                .and_then(Value::as_str)
                .filter(|e| e.starts_with("/api/") && !e.contains("..") && !e.contains("//"))
            {
                push_sr(json!({ "kind": "rpc", "endpoint": ep }));
            }
        }
    }
    let ownership = json!({ "shared_reads": shared_reads });

    let mut params_schema = Map::new();
    if let Some(params) = spec.get("params").and_then(Value::as_object) {
        for (k, v) in params {
            if let Some(po) = v.as_object() {
                if let Some(pt) = po.get("type").and_then(Value::as_str) {
                    let mut entry = Map::new();
                    entry.insert("type".into(), json!(pt));
                    if let Some(def) = po.get("default").filter(|d| !d.is_null()) {
                        entry.insert("default".into(), def.clone());
                    }
                    if let Some(req) = po.get("required").and_then(Value::as_bool) {
                        entry.insert("required".into(), json!(req));
                    }
                    if let Some(desc) = po.get("description").and_then(Value::as_str) {
                        entry.insert("description".into(), json!(desc));
                    }
                    params_schema.insert(k.clone(), Value::Object(entry));
                }
            }
        }
    }
    (Value::Object(cap_obj), ownership, Value::Object(params_schema))
}

fn build_class_save_args(
    inp: &UiConstructGraduateInput,
    slug: &str,
    spec: &Value,
    effective_tainted: bool,
    store_arg: Option<&str>,
) -> Value {
    let (caps, ownership, params_schema) = infer_graduation_metadata(spec, effective_tainted);
    let mut obj = Map::new();
    if let Some(sa) = store_arg {
        obj.insert("store".into(), json!(sa));
    }
    obj.insert("slug".into(), json!(slug));
    obj.insert("title".into(), json!(inp.title));
    obj.insert("description".into(), json!(inp.status_text));
    obj.insert("origin".into(), json!("user"));
    obj.insert("paradigm".into(), json!("imp.view@1"));
    obj.insert("spec".into(), spec.clone());
    if params_schema.as_object().is_some_and(|m| !m.is_empty()) {
        obj.insert("params_schema".into(), params_schema);
    }
    obj.insert("capabilities".into(), caps);
    obj.insert("data_ownership".into(), ownership);
    if effective_tainted {
        obj.insert("tainted".into(), json!(true));
    }
    obj.insert("summary".into(), json!(format!("Graduated from ui_construct ({})", inp.session_id)));
    Value::Object(obj)
}

async fn graduate_live_with_host(
    host: &impromptu_services::plugin_host::PluginHost,
    store: &Store,
    caller: &Caller,
    store_arg: Option<&str>,
    inp: &UiConstructGraduateInput,
) -> Result<UiConstructGraduation, ApiErr> {
    let clamp_ro = inp.tainted || !caller.is_human();
    let spec = if clamp_ro {
        clamp_view_spec_value_read_only(&inp.view_spec, inp.tainted)
    } else {
        inp.view_spec.clone()
    };
    let save_args = build_class_save_args(inp, &inp.slug, &spec, inp.tainted, store_arg);
    let saved = match call_views_rpc(host, caller, "views/class_save", "view_class_save", save_args).await {
        Ok(v) => v,
        Err(e) if e.0 == StatusCode::CONFLICT && e.1.contains("restore before saving") => {
            let alt = crate::ui_construct::derive_construct_view_slug(
                &json!({ "id": format!("{}-{}", inp.slug, inp.session_id) }),
                &inp.session_id,
            );
            if alt == inp.slug {
                return Err(e);
            }
            let retry = build_class_save_args(inp, &alt, &spec, inp.tainted, store_arg);
            call_views_rpc(host, caller, "views/class_save", "view_class_save", retry).await?
        }
        Err(e) => return Err(e),
    };
    let cls = saved
        .pointer("/record/class")
        .ok_or_else(|| internal_err("views/class_save missing record.class"))?;
    let class_id = cls
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| internal_err("views/class_save missing class.id"))?
        .to_string();
    let slug = cls
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or(&inp.slug)
        .to_string();
    let class_version = cls
        .get("class_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);
    let lkg_version = cls
        .get("lkg_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(class_version);
    let staged_for_approval = saved
        .get("staged_for_approval")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ring = cls
        .get("ring")
        .and_then(Value::as_str)
        .unwrap_or(if inp.tainted { "ring3b" } else { "ring3a" })
        .to_string();
    let tainted = cls
        .get("tainted")
        .and_then(Value::as_bool)
        .unwrap_or(inp.tainted)
        || ring == "ring3b";
    let disk_mirror_path = cls
        .get("disk_mirror_path")
        .and_then(Value::as_str)
        .map(str::to_string);

    let desired_surface = match inp.target {
        UiConstructTarget::Split => "split",
        UiConstructTarget::Tab => "pane",
    };
    let reusable = if inp.previous_class_id.as_deref() == Some(class_id.as_str()) {
        inp.previous_instance_id.as_deref().and_then(|iid| {
            let st = store.clone();
            let id = iid.to_string();
            st.node_get(&id).ok().flatten().filter(|n| {
                !n.deleted
                    && n.has_tag("view_instance")
                    && n.body.get("class_id").and_then(Value::as_str) == Some(class_id.as_str())
                    && matches!(
                        n.body.get("lifecycle").and_then(Value::as_str),
                        Some("active" | "constructing")
                    )
                    && n.body.get("detached_snapshot").is_none_or(Value::is_null)
            })
        })
    } else {
        None
    };

    let inst_rec = if let Some(existing) = reusable {
        let mut upd = Map::new();
        if let Some(sa) = store_arg {
            upd.insert("store".into(), json!(sa));
        }
        upd.insert("instance_id".into(), json!(existing.id));
        upd.insert("title_override".into(), json!(inp.title));
        upd.insert("expected_version".into(), json!(existing.version));
        let updated = call_views_rpc(
            host,
            caller,
            "views/instance_update",
            "view_instance_update",
            Value::Object(upd),
        )
        .await?;
        let cur_surf = updated
            .pointer("/instance/surface")
            .and_then(Value::as_str)
            .unwrap_or(desired_surface);
        if matches!(cur_surf, "split" | "pane") && cur_surf != desired_surface {
            let mut mv = Map::new();
            if let Some(sa) = store_arg {
                mv.insert("store".into(), json!(sa));
            }
            mv.insert("instance_id".into(), json!(existing.id));
            mv.insert("surface".into(), json!(desired_surface));
            if let Some(nv) = updated.get("node_version").and_then(Value::as_u64) {
                mv.insert("expected_version".into(), json!(nv));
            }
            call_views_rpc(
                host,
                caller,
                "views/instance_move",
                "view_instance_move",
                Value::Object(mv),
            )
            .await
            .ok()
            .and_then(|r| r.get("record").cloned())
            .unwrap_or(updated)
        } else {
            updated
        }
    } else {
        let mut crt = Map::new();
        if let Some(sa) = store_arg {
            crt.insert("store".into(), json!(sa));
        }
        crt.insert("class_id".into(), json!(class_id));
        crt.insert("title_override".into(), json!(inp.title));
        crt.insert("surface".into(), json!(desired_surface));
        crt.insert("workbench_id".into(), json!("default"));
        call_views_rpc(
            host,
            caller,
            "views/instance_create",
            "view_instance_create",
            Value::Object(crt),
        )
        .await?
    };

    let inst = inst_rec
        .get("instance")
        .ok_or_else(|| internal_err("views instance response missing instance"))?;
    let instance_id = inst
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| internal_err("views instance response missing id"))?
        .to_string();
    let surface = inst
        .get("surface")
        .and_then(Value::as_str)
        .unwrap_or(desired_surface)
        .to_string();
    let workbench_id = inst
        .pointer("/placement/workbench_id")
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_string();

    Ok(UiConstructGraduation {
        class_id,
        slug,
        class_version,
        lkg_version,
        staged_for_approval,
        instance_id,
        surface,
        workbench_id,
        ring,
        tainted,
        disk_mirror_path,
    })
}

/// Auto-graduates a completed `POST /api/ui/construct` (`stage = "live"`) into a durable
/// `ViewClass` + `ViewRevision` + placed `ViewInstance` via `PluginHost` RPC, falling back
/// gracefully when `plugins/views` is disabled or unavailable.
pub(crate) async fn maybe_graduate_http_ui_construct(
    s: &AppState,
    target: &MountedStore,
    cfg: &ViewsRelayConfig,
    caller: &Caller,
    fallback_ui_dir: Option<&Path>,
    out: &mut Value,
) {
    let st = target.store.clone();
    let snap = out.clone();
    let Ok(Some(inp)) = blocking(move || Ok::<_, ApiErr>(extract_live_graduation_input(&st, &snap))).await
    else {
        return;
    };
    let same_startup = cfg.store_id.is_none()
        && canonical_or_clean(&target.store_path) == canonical_or_clean(&s.cfg.store_path);
    let store_arg = (!same_startup).then(|| target.store_path.to_string_lossy().into_owned());
    let eff_ui_dir = cfg
        .ui_dir
        .clone()
        .or_else(|| fallback_ui_dir.map(Path::to_path_buf));
    match graduate_live_with_host(&s.plugin_host, &target.store, caller, store_arg.as_deref(), &inp)
        .await
    {
        Ok(grad) => {
            let st = target.store.clone();
            let c = caller.clone();
            let mut updated = out.clone();
            if let Ok(next) = blocking(move || {
                attach_graduation_to_construct_result(
                    &st,
                    &c,
                    eff_ui_dir.as_deref(),
                    &mut updated,
                    &grad,
                )
                .map(|()| updated)
                .map_err(internal_err)
            })
            .await
            {
                *out = next;
            }
            invalidate_views_list_cache(&target.store_path);
            s.read_cache.invalidate_mvp_plugins();
        }
        Err(err)
            if matches!(
                err.0,
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::NOT_FOUND
            ) => {}
        Err(err) => {
            eprintln!(
                "[ui_construct] views auto-graduation skipped for '{}': {}",
                inp.session_id, err.1
            );
        }
    }
}

/// Auto-graduates a direct agent `ui_construct(stage = "live")` tool call via a short-lived OOP
/// `PluginHost` handle when `views` is enabled in `store`, no-oping cleanly when disabled/absent.
pub(crate) async fn maybe_graduate_tool_ui_construct(
    store: Arc<Store>,
    caller: Caller,
    cfg_path: Option<PathBuf>,
    ui_dir: Option<PathBuf>,
    out: &mut Value,
) {
    let snap = out.clone();
    let st_spec = Arc::clone(&store);
    let cp_spec = cfg_path.clone();
    let ui_spec = ui_dir.clone();
    let prep = blocking(move || {
        let cp = cp_spec.as_deref();
        let records = list_plugins(&st_spec).map_err(ApiErr::from)?;
        let disabled = disabled_plugin_names_from_records(&records, cp).map_err(ApiErr::from)?;
        if disabled.contains(VIEWS_PLUGIN) {
            return Ok::<_, ApiErr>(None);
        }
        let Some(rec) = records.iter().find(|r| r.name == VIEWS_PLUGIN && r.enabled && !r.removed)
        else {
            return Ok(None);
        };
        if rec.source == "builtin" && !is_builtin_plugin_launchable(&rec.record, cp) {
            return Ok(None);
        }
        let mut spec =
            load_spec_for_entry(&rec.name, &rec.path, &rec.source, cp).map_err(ApiErr::from)?;
        let store_path = st_spec.path().map(Path::to_path_buf);
        let Some(sp) = store_path else {
            return Ok(None);
        };
        let host_ctx = HostContext {
            config_path: cp_spec.clone(),
            store_target: Some(sp.to_string_lossy().into_owned()),
            principal: Some(caller.principal.clone()),
            ..Default::default()
        };
        let (empty_cfg, empty_grp) = (BTreeMap::new(), BTreeMap::new());
        apply_host_config_and_groups_with_overlay(
            std::slice::from_mut(&mut spec),
            &host_ctx,
            None,
            &empty_cfg,
            &empty_grp,
        );
        if spec.group_config_error.is_some()
            || spec.group_configs.get(VIEWS_PLUGIN).is_some_and(|g| !g.enabled)
        {
            return Ok(None);
        }
        let mut vcfg = parse_views_relay_config(&spec)?;
        let mut config_overrides = BTreeMap::new();
        if vcfg.ui_dir.is_none() {
            if let Some(ref ud) = ui_spec {
                vcfg.ui_dir = Some(ud.clone());
                let mut m = spec.config.as_object().cloned().unwrap_or_default();
                m.entry("ui_dir".to_string())
                    .or_insert_with(|| json!(ud.to_string_lossy()));
                config_overrides.insert(VIEWS_PLUGIN.to_string(), Value::Object(m));
            }
        }
        let Some(inp) = extract_live_graduation_input(&st_spec, &snap) else {
            return Ok(None);
        };
        let entry = impromptu_services::plugin_host::DesiredPluginEntry {
            name: rec.name.clone(),
            path: PathBuf::from(&rec.path),
            enabled: true,
            removed: false,
            source: rec.source.clone(),
        };
        let store_arg = Some(sp.to_string_lossy().into_owned());
        Ok(Some((entry, config_overrides, cp_spec, vcfg.ui_dir, store_arg, inp, caller)))
    })
    .await;
    let Ok(Some((entry, plugin_configs, cfg_path, eff_ui_dir, store_arg, inp, caller))) = prep
    else {
        return;
    };
    struct SingleEntry(impromptu_services::plugin_host::DesiredPluginEntry);
    impl impromptu_services::plugin_host::DesiredPluginSource for SingleEntry {
        fn list_desired(
            &self,
        ) -> Result<Vec<impromptu_services::plugin_host::DesiredPluginEntry>, String> {
            Ok(vec![self.0.clone()])
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }
    struct NoopEmit;
    impl impromptu_services::plugin_host::EmitSink for NoopEmit {
        fn emit_plugin_event(
            &self,
            _plugin: &str,
            _event: impromptu_core::Event,
        ) -> Result<(), String> {
            Ok(())
        }
    }
    let mut extra_env = BTreeMap::new();
    if let Some(ref sa) = store_arg {
        extra_env.insert("IMP_STORE_PATH".into(), sa.clone());
    }
    if let Some(ref cp) = cfg_path {
        extra_env.insert("IMP_CONFIG_PATH".into(), cp.to_string_lossy().into_owned());
    }
    let host = impromptu_services::plugin_host::PluginHost::new(
        impromptu_services::plugin_host::PluginHostConfig {
            agent_id: "ui-construct-graduate".into(),
            principal: Some(caller.principal.clone()),
            cfg_path,
            extra_env,
            plugin_configs,
            ..Default::default()
        },
        Arc::new(SingleEntry(entry)),
        Arc::new(NoopEmit),
        None,
    );
    let res = if host.reconcile_once().await.is_ok() {
        graduate_live_with_host(&host, &store, &caller, store_arg.as_deref(), &inp).await
    } else {
        Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "views plugin unavailable".into()))
    };
    host.shutdown().await;
    if let Ok(grad) = res {
        let mut updated = out.clone();
        if let Ok(next) = blocking(move || {
            attach_graduation_to_construct_result(
                &store,
                &caller,
                eff_ui_dir.as_deref(),
                &mut updated,
                &grad,
            )
            .map(|()| updated)
            .map_err(internal_err)
        })
        .await
        {
            *out = next;
        }
    }
}

