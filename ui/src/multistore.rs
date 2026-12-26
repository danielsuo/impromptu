//! Multi-store mount registry, target `store_id` routing, and federated state aggregation.

use crate::server::{blocking, json_ok, parse_req_json, req_str, ActiveStore, ApiErr, AppState};
use crate::{collect_ui_state_json, init_ui_store, plugins, AgentServices, ServerConfig};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use impromptu_core::config::resolve_path;
use impromptu_core::plugin::{CommandDescriptor, ObjectDescriptor};
use impromptu_services::plugin_host::PluginRuntimeStatus;
use impromptu_store::{
    epoch_now_ms as now_epoch_ms, is_memory_target, is_remote_store_target, opt_trimmed,
    validate_identifier, NodeQuery, RpcStoreOpener, Store, StoreOpener, StoreTarget,
    DEFAULT_STORE_ALIAS,
};
use impromptu_swarm::{
    actor_to_ui_json, query_conversation, roster_agent_list, ConversationQuery,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct MountedStore {
    pub(crate) store_id: String,
    pub(crate) store: Store,
    pub(crate) store_path: PathBuf,
    pub(crate) is_primary: bool,
}

fn canonical_or_clean(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn mount_configured_stores(
    cfg: &ServerConfig,
    primary_store: &Store,
    opener: &RpcStoreOpener,
) -> Result<(String, Vec<MountedStore>), String> {
    let p0_canon = canonical_or_clean(&cfg.store_path);
    let primary_id = cfg
        .stores
        .iter()
        .find(|(_, p)| canonical_or_clean(p) == p0_canon)
        .map(|(id, _)| validate_identifier("store_id", id).map_err(|e| e.to_string()))
        .transpose()?
        .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());

    let mut mounted = vec![MountedStore {
        store_id: primary_id.clone(),
        store: primary_store.clone(),
        store_path: cfg.store_path.clone(),
        is_primary: true,
    }];
    let mut seen_ids = HashSet::from([primary_id.to_ascii_lowercase()]);
    let mut seen_paths = HashSet::from([p0_canon]);

    for (raw_id, path) in &cfg.stores {
        let canon = canonical_or_clean(path);
        if seen_paths.contains(&canon) {
            continue;
        }
        let id = validate_identifier("store_id", raw_id).map_err(|e| e.to_string())?;
        if !seen_ids.insert(id.to_ascii_lowercase()) {
            return Err(format!("duplicate mounted store_id '{id}'"));
        }
        let raw_t = path.to_string_lossy().into_owned();
        let st_target = StoreTarget::parse(&raw_t)?;
        let store = opener.open(&st_target)?;
        crate::attach_sqlite_rbac(&store, &st_target, cfg.config_path.as_deref())?;
        init_ui_store(&store)?;
        seen_paths.insert(canon);
        mounted.push(MountedStore {
            store_id: id,
            store,
            store_path: path.clone(),
            is_primary: false,
        });
    }
    Ok((primary_id, mounted))
}

fn derive_store_id(path: &Path, mounted: &[MountedStore]) -> String {
    let safe = impromptu_store::redact_store_path(path);
    let raw_stem = Path::new(&safe).file_stem().and_then(|s| s.to_str()).unwrap_or("store");
    let mut base: String = raw_stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '-' })
        .collect();
    base = base.trim_matches('-').to_string();
    if base.is_empty() {
        base = "store".into();
    }
    let taken = |cand: &str| mounted.iter().any(|m| m.store_id.eq_ignore_ascii_case(cand));
    if !taken(&base) {
        return base;
    }
    for idx in 2usize.. {
        let cand = format!("{base}-{idx}");
        if !taken(&cand) {
            return cand;
        }
    }
    unreachable!()
}

pub(crate) fn register_or_find_switched_store(
    state: &AppState,
    store: &Store,
    path: &Path,
) -> (String, Store) {
    let canon = canonical_or_clean(path);
    let mut assigned = String::new();
    let mut out_store = store.clone();
    state.mounted.send_modify(|list| {
        if let Some(existing) = list.iter_mut().find(|m| canonical_or_clean(&m.store_path) == canon)
        {
            let sid = existing.store_id.clone();
            let tbl = state.rev_hub.get_or_register(&sid, path);
            let wrapped = crate::rev_table::wrap_store_with_rev_table(store, std::sync::Arc::clone(&tbl));
            existing.store = wrapped.clone();
            existing.store_path = path.to_path_buf();
            assigned = sid;
            out_store = wrapped;
            return;
        }
        let sid = derive_store_id(path, list);
        let (wrapped, _) = state
            .rev_hub
            .wrap_and_seed_store(&sid, path, store, Some(&state.cfg));
        list.push(MountedStore {
            store_id: sid.clone(),
            store: wrapped.clone(),
            store_path: path.to_path_buf(),
            is_primary: false,
        });
        assigned = sid;
        out_store = wrapped;
    });
    (assigned, out_store)
}

pub(crate) fn mounted_stores_json(mounted: &[MountedStore], active_id: &str) -> Vec<Value> {
    mounted
        .iter()
        .map(|m| {
            json!({
                "store_id": m.store_id,
                "path": impromptu_store::redact_store_path(&m.store_path),
                "active": m.store_id == active_id,
                "primary": m.is_primary,
            })
        })
        .collect()
}

pub(crate) fn extract_store_id_param(
    query: &HashMap<String, String>,
    body: Option<&Value>,
) -> Result<Option<String>, ApiErr> {
    let q_id = opt_trimmed(query.get("store_id").map(String::as_str));
    let b_id = match body.and_then(|v| v.get("store_id")) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => opt_trimmed(Some(s.as_str())),
        Some(_) => return Err(ApiErr::bad("store_id must be a string")),
    };
    if let (Some(q), Some(b)) = (&q_id, &b_id) {
        if q != b {
            return Err(ApiErr::bad("conflicting store_id in query and body"));
        }
    }
    Ok(q_id.or(b_id))
}

pub(crate) fn extract_and_strip_store_id(
    query: &HashMap<String, String>,
    body: &mut Value,
) -> Result<Option<String>, ApiErr> {
    let sid = extract_store_id_param(query, Some(body))?;
    if let Some(obj) = body.as_object_mut() {
        obj.remove("store_id");
    }
    Ok(sid)
}

pub(crate) fn resolve_target_store(
    state: &AppState,
    store_id: Option<&str>,
) -> Result<MountedStore, ApiErr> {
    let mounted = state.mounted.borrow().clone();
    let Some(raw) = store_id.map(str::trim).filter(|s| !s.is_empty()) else {
        let act = state.active.borrow().clone();
        let is_primary =
            mounted.iter().find(|m| m.store_id == act.store_id).is_some_and(|m| m.is_primary);
        return Ok(MountedStore {
            store_id: act.store_id,
            store: act.store,
            store_path: act.store_path,
            is_primary,
        });
    };
    let clean = validate_identifier("store_id", raw).map_err(|e| ApiErr::bad(e.to_string()))?;
    mounted
        .into_iter()
        .find(|m| m.store_id == clean)
        .ok_or_else(|| ApiErr::not_found(format!("unknown store_id '{clean}'")))
}

pub(crate) fn resolve_stores_filter(
    state: &AppState,
    stores_param: Option<&str>,
) -> Result<Vec<MountedStore>, ApiErr> {
    let mounted = state.mounted.borrow().clone();
    let Some(raw) = stores_param.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(mounted);
    };
    if raw.eq_ignore_ascii_case("all") {
        return Ok(mounted);
    }
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for tok in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if tok.eq_ignore_ascii_case("all") {
            return Ok(mounted);
        }
        let id = validate_identifier("store_id", tok).map_err(|e| ApiErr::bad(e.to_string()))?;
        let found = mounted
            .iter()
            .find(|m| m.store_id == id)
            .cloned()
            .ok_or_else(|| ApiErr::bad(format!("unknown store_id '{id}'")))?;
        if seen.insert(found.store_id.clone()) {
            selected.push(found);
        }
    }
    if selected.is_empty() {
        return Err(ApiErr::bad("stores filter must not be empty"));
    }
    Ok(selected)
}

pub(crate) fn tag_value_store_id(mut val: Value, store_id: &str) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.insert("store_id".into(), Value::String(store_id.to_string()));
    }
    val
}

pub(crate) fn tag_array_store_id(val: &mut Value, store_id: &str) {
    if let Some(arr) = val.as_array_mut() {
        for item in arr {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("store_id".into(), Value::String(store_id.to_string()));
            }
        }
    }
}

pub(crate) fn tag_snapshot_store_id(snap: &mut Value, store_id: &str) {
    for key in [
        "nodes",
        "edges",
        "tags",
        "node_tags",
        "agents",
        "events",
        "conversation",
        "switch_plan",
    ] {
        if let Some(arr) = snap.get_mut(key) {
            tag_array_store_id(arr, store_id);
        }
    }
}

#[derive(Default)]
struct FederatedRows {
    agent_entries: Vec<(bool, i64, String, Value)>,
    nodes: Vec<(i64, String, Value)>,
    edges: Vec<Value>,
    tags: Vec<Value>,
    node_tags: Vec<Value>,
    events: Vec<(i64, u64, Value)>,
    conversation: Vec<(i64, String, Value)>,
}

fn push_tagged<T: serde::Serialize>(
    out: &mut Vec<Value>,
    rows: impl IntoIterator<Item = T>,
    store_id: &str,
) -> Result<(), String> {
    for item in rows {
        let v = serde_json::to_value(&item).map_err(|e| e.to_string())?;
        out.push(tag_value_store_id(v, store_id));
    }
    Ok(())
}

fn append_mounted_store_rows(
    out: &mut FederatedRows,
    m: &MountedStore,
    cfg: &ServerConfig,
    now_ms: i64,
) -> Result<(), String> {
    let st = &m.store;
    if cfg.caches.as_ref().is_none_or(|c| !c.0.has_catalog(&m.store_path)) {
        AgentServices::ensure_store_tables(st)?;
    }
    let head_seq = st.head_seq()?;
    for row in roster_agent_list(st, cfg.stale_after_secs, now_ms)? {
        let (online, upd, id, val) = actor_to_ui_json(&row, cfg.stale_after_secs, now_ms);
        out.agent_entries.push((online, upd, id, tag_value_store_id(val, &m.store_id)));
    }
    for n in st.node_query(NodeQuery {
        exclude_tags: crate::state_excluded_node_tags(),
        limit: Some(500),
        ..Default::default()
    })? {
        let (upd, nid) = (n.updated_at, n.id.clone());
        let v = serde_json::to_value(&n).map_err(|e| e.to_string())?;
        out.nodes.push((upd, nid, tag_value_store_id(v, &m.store_id)));
    }
    push_tagged(&mut out.edges, st.edge_list(None, None)?, &m.store_id)?;
    let tsnap = crate::services::get_or_refresh_tags_snapshot_at(cfg, st, &m.store_path, head_seq)?;
    push_tagged(&mut out.tags, &tsnap.tags, &m.store_id)?;
    push_tagged(&mut out.node_tags, &tsnap.node_tags, &m.store_id)?;
    let since = head_seq.saturating_sub(200);
    for ev in st.events_since(since, Some(200))? {
        let v = serde_json::to_value(&ev).map_err(|e| e.to_string())?;
        out.events.push((ev.created_at, ev.seq, tag_value_store_id(v, &m.store_id)));
    }
    for msg in query_conversation(st, ConversationQuery { limit: Some(200), ..Default::default() })
        .map_err(|e| e.to_string())?
    {
        let v = serde_json::to_value(&msg).map_err(|e| e.to_string())?;
        out.conversation.push((msg.created_at, msg.id, tag_value_store_id(v, &m.store_id)));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn collect_federated_state_json(
    selected: &[MountedStore],
    all_mounted: &[MountedStore],
    active: &ActiveStore,
    cfg: &ServerConfig,
    now_ms: i64,
) -> Result<Value, String> {
    collect_federated_state_with_catalog(selected, all_mounted, active, cfg, now_ms)
        .map(|c| c.value)
}

struct CollectedFederatedState {
    value: Value,
    catalog: Arc<crate::services::CatalogSnapshot>,
    observatory: Arc<crate::services::ObservatoryCacheEntry>,
}

fn collect_federated_state_with_catalog(
    selected: &[MountedStore],
    all_mounted: &[MountedStore],
    active: &ActiveStore,
    cfg: &ServerConfig,
    now_ms: i64,
) -> Result<CollectedFederatedState, String> {
    let mut rows = FederatedRows::default();
    for m in selected {
        append_mounted_store_rows(&mut rows, m, cfg, now_ms)?;
    }
    rows.agent_entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
    let live_agents = rows.agent_entries.iter().filter(|a| a.0).count();
    let agents: Vec<Value> = rows.agent_entries.into_iter().map(|a| a.3).collect();
    rows.nodes.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let nodes: Vec<Value> = rows.nodes.into_iter().map(|n| n.2).collect();
    rows.events.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let events: Vec<Value> = rows.events.into_iter().map(|e| e.2).collect();
    rows.conversation.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let conversation: Vec<Value> = rows.conversation.into_iter().map(|c| c.2).collect();
    let (edges, tags, node_tags) = (rows.edges, rows.tags, rows.node_tags);

    let active_seq = active.store.head_seq()?;
    let obs = crate::api_observatory::get_or_refresh_observatory_snapshot_swr_at(
        cfg,
        &active.store,
        &active.store_path,
        Some(&agents),
        active_seq,
        now_ms,
    )?;
    let cat = crate::services::get_or_refresh_catalog_swr_at(
        cfg,
        &active.store,
        &active.store_path,
        active_seq,
    )?;
    let mut avail: BTreeSet<String> = cat.available_stores.iter().cloned().collect();
    for m in all_mounted {
        avail.insert(impromptu_store::redact_store_path(&m.store_path));
    }
    let store_ids: Vec<&str> = selected.iter().map(|m| m.store_id.as_str()).collect();
    let mut disabled_set = BTreeSet::new();
    for m in selected {
        if m.store_path == active.store_path {
            disabled_set.extend(cat.disabled_plugins.iter().cloned());
        } else {
            disabled_set.extend(crate::plugins::disabled_plugin_names_or_warn(
                &m.store,
                cfg.config_path.as_deref(),
            ));
        }
    }
    let switch_plan = crate::api_observatory::build_switch_plan(
        &agents,
        &obs.models,
        &obs.profile_rows,
        now_ms,
    );
    let user_name = crate::resolve_human_user(cfg);
    let mut out = json!({
        "store_path": impromptu_store::redact_store_path(&active.store_path),
        "active_store_id": active.store_id,
        "stores": store_ids,
        "mounted_stores": mounted_stores_json(all_mounted, &active.store_id),
        "available_stores": avail.into_iter().collect::<Vec<_>>(),
        "swarm_online": live_agents > 0,
        "live_agents": live_agents,
        "stale_after_secs": cfg.stale_after_secs,
        "server_now_ms": now_ms,
        "agents": agents,
        "nodes": nodes,
        "edges": edges,
        "events": events,
        "conversation": conversation,
        "ui_version": &cat.ui_version,
        "ui_build_id": &cat.ui_build_id,
        "hot_reload": cfg.hot_reload,
        "allow_restart": cfg.allow_restart,
        "construction_mode": cat.construction_mode.unwrap_or(cfg.construction_mode),
        "shortcuts": &cat.shortcuts,
        "commands": &cat.commands,
        "feedback": &cat.feedback,
        "models": &obs.slim_models,
        "default_model": &obs.default_model,
        "quota_profiles": &obs.slim_quota_profiles,
        "switch_plan": switch_plan,
        "usage_summary": &obs.usage_summary,
        "skills": &cat.skills,
        "role_skills": &cat.role_skills,
        "agent_skills": &cat.agent_skills,
        "skill_paths": &cat.skill_paths,
        "plugins": &cat.plugins,
        "diagnostics": &cat.diagnostics,
        "tags": tags,
        "node_tags": node_tags,
        "plugin_widgets": &cat.plugin_widgets,
        "plugin_layouts": &cat.plugin_layouts,
        "plugin_objects": &cat.plugin_objects,
        "oop_widgets": &cat.plugin_widgets,
        "oop_layouts": &cat.plugin_layouts,
    });
    if let Some(obj) = out.as_object_mut() {
        obj.insert("human_user".into(), json!(&user_name));
        obj.insert("user_name".into(), json!(&user_name));
        obj.insert("viewer".into(), crate::viewer_json(&user_name));
        obj.insert(
            "disabled_plugins".into(),
            json!(disabled_set.into_iter().collect::<Vec<_>>()),
        );
    }
    impromptu_store::redact_json_uri_passwords_in_place(&mut out);
    Ok(CollectedFederatedState { value: out, catalog: cat, observatory: obs })
}

pub(crate) fn hash_json_value(v: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Ok(s) = serde_json::to_vec(v) {
        s.hash(&mut h);
    }
    h.finish()
}

#[derive(Clone)]
struct StateOverlay {
    upd: Value,
    upg_enabled: bool,
    allow_restart: bool,
    boot_id: String,
    active: ActiveStore,
    all_mounted: Vec<MountedStore>,
    plugin_statuses: BTreeMap<String, PluginRuntimeStatus>,
    plugin_lock_held: bool,
    runtime_commands: Vec<CommandDescriptor>,
    runtime_objects: Vec<ObjectDescriptor>,
    frontend_gen: u64,
    cfg: ServerConfig,
}

impl StateOverlay {
    fn capture(state: &AppState) -> Self {
        Self {
            upd: json!(crate::api_ops::snapshot_update_status(state)),
            upg_enabled: state.cfg.upgrade.enabled,
            allow_restart: state.cfg.allow_restart,
            boot_id: state.boot_id.clone(),
            active: state.active.borrow().clone(),
            all_mounted: state.mounted.borrow().clone(),
            plugin_statuses: state.plugin_host.statuses(),
            plugin_lock_held: state.plugin_host.lock_held(),
            runtime_commands: state.plugin_host.command_descriptors(),
            runtime_objects: state.plugin_host.object_descriptors(),
            frontend_gen: *state.frontend_gen.borrow(),
            cfg: state.cfg.clone(),
        }
    }

    fn build_stamp(&self, head_seq: u64) -> crate::services::StateCacheStamp {
        let db_stamp = crate::services::db_file_stamp(&self.active.store_path);
        let (_, cfg_stamp) =
            crate::services::resolved_config_stamp(self.cfg.config_path.as_deref());
        let construction_mode = crate::effective_construction_mode(&self.cfg);
        crate::services::StateCacheStamp {
            head_seq,
            db_stamp,
            cfg_stamp,
            active_generation: self.active.generation,
            mounted_ids: self.all_mounted.iter().map(|m| m.store_id.clone()).collect(),
            frontend_gen: self.frontend_gen,
            plugin_digest: hash_json_value(&json!([
                &self.plugin_statuses,
                self.plugin_lock_held,
                &self.runtime_commands,
                &self.runtime_objects
            ])),
            update_digest: hash_json_value(&json!([
                &self.upd,
                self.upg_enabled,
                self.allow_restart,
                &self.boot_id
            ])),
            construction_mode,
        }
    }

    fn apply_common(
        &self,
        obj: &mut serde_json::Map<String, Value>,
        catalog: &crate::services::CatalogSnapshot,
        construction_mode: bool,
    ) {
        if let Some(p) = obj.remove("plugins") {
            obj.insert(
                "plugins".into(),
                plugins::merge_plugin_statuses(p, &self.plugin_statuses, self.plugin_lock_held),
            );
        }
        if !self.runtime_commands.is_empty() || !self.runtime_objects.is_empty() {
            let _ = plugins::merge_runtime_omnibox_into_state(
                obj,
                &self.active.store,
                &self.cfg,
                catalog,
                &self.runtime_commands,
                &self.runtime_objects,
            );
        }
        obj.insert("plugin_statuses".into(), json!(self.plugin_statuses));
        obj.insert("plugin_host_lock_held".into(), json!(self.plugin_lock_held));
        obj.insert("boot_id".into(), json!(self.boot_id));
        obj.insert("update_status".into(), self.upd.clone());
        obj.insert("upgrade_enabled".into(), json!(self.upg_enabled));
        obj.insert("allow_restart".into(), json!(self.allow_restart));
        obj.insert("construction_mode".into(), json!(construction_mode));
    }
}

fn state_json_response(bytes: Bytes) -> Response {
    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response()
}

fn start_or_join_state_rebuild(
    cache: &Arc<crate::services::UiReadCache>,
    key: crate::services::StateCacheKey,
    overlay: StateOverlay,
    initial_stamp: crate::services::StateCacheStamp,
    initial_tel_stamp: crate::services::DbFileStamp,
) -> tokio::sync::watch::Receiver<Option<Result<Bytes, String>>> {
    let inflight_key = crate::services::StateInflightKey {
        store_path: overlay.active.store_path.clone(),
        active_store_id: overlay.active.store_id.clone(),
        active_generation: initial_stamp.active_generation,
        construction_mode: initial_stamp.construction_mode,
        head_seq: initial_stamp.head_seq,
        db_stamp: initial_stamp.db_stamp,
        telemetry_stamp: initial_tel_stamp,
    };
    match cache.join_or_start_state_inflight(&inflight_key) {
        crate::services::StateInflight::Waiter(rx) => rx,
        crate::services::StateInflight::Leader(guard, rx) => {
            let cache = Arc::clone(cache);
            tokio::spawn(async move {
                let res = blocking(move || {
                    // Capture file stamps BEFORE `head_seq` so a concurrent commit between the two
                    // leaves a conservative older `db_stamp` instead of masking the new write.
                    let db_stamp = crate::services::db_file_stamp(&overlay.active.store_path);
                    let tel_stamp = crate::services::telemetry_db_stamp(&overlay.active.store_path);
                    let head_seq = overlay.active.store.head_seq()?;
                    let mut stamp = initial_stamp;
                    stamp.head_seq = head_seq;
                    stamp.db_stamp = db_stamp;
                    if let Some(cached_bytes) =
                        cache.try_get_state_bytes_checked(&overlay.active.store, &key, &stamp)
                    {
                        return Ok(cached_bytes);
                    }
                    // When sibling `telemetry.db` exists, `tel_stamp` (including `-shm` WAL-index
                    // header) tracks silent `usage` / `quota_samples` writes without an RPC.
                    let silent_marker = if tel_stamp.is_some() {
                        (None, None)
                    } else {
                        crate::services::query_silent_usage_marker(&overlay.active.store)
                    };
                    let mut collected = crate::collect_ui_state_json_with_context(
                        &overlay.active.store,
                        &overlay.active.store_path,
                        &overlay.cfg,
                        now_epoch_ms(),
                        head_seq,
                        stamp.construction_mode,
                    )?;
                    let silent_skills = collected.catalog.skills_marker;
                    tag_snapshot_store_id(&mut collected.value, &overlay.active.store_id);
                    if let Some(obj) = collected.value.as_object_mut() {
                        overlay.apply_common(obj, &collected.catalog, stamp.construction_mode);
                        obj.insert("active_store_id".into(), json!(overlay.active.store_id));
                        obj.insert(
                            "mounted_stores".into(),
                            json!(mounted_stores_json(
                                &overlay.all_mounted,
                                &overlay.active.store_id
                            )),
                        );
                    }
                    let bytes = Bytes::from(
                        serde_json::to_vec(&collected.value)
                            .map_err(|e| format!("serialize state: {e}"))?,
                    );
                    if cache.is_observatory_current(&key.store_path, &collected.observatory) {
                        cache.put_state_bytes_with_stamps(
                            key.clone(),
                            stamp,
                            tel_stamp,
                            silent_marker,
                            silent_skills,
                            bytes.clone(),
                        );
                        cache.evict_state_if_observatory_changed(
                            &key,
                            &bytes,
                            &collected.observatory,
                        );
                    }
                    Ok(bytes)
                })
                .await;
                match res {
                    Ok(bytes) => guard.finish(Ok(bytes)),
                    Err(err) => guard.finish(Err(err.1)),
                }
            });
            rx
        }
    }
}

enum StateFastCheck {
    Hit(Bytes),
    Stale(Bytes, crate::services::StateCacheStamp, crate::services::DbFileStamp),
    Miss(crate::services::StateCacheStamp, crate::services::DbFileStamp),
}

async fn state_response(
    state: &AppState,
    headers: &HeaderMap,
    stores_param: Option<&str>,
) -> Result<Response, ApiErr> {
    let overlay = StateOverlay::capture(state);
    let cache = Arc::clone(&state.read_cache);
    if let Some(raw) = stores_param {
        let selected = resolve_stores_filter(state, Some(raw))?;
        let fed_key = crate::services::FederatedStateCacheKey {
            active_store_path: overlay.active.store_path.clone(),
            active_store_id: overlay.active.store_id.clone(),
            selected_store_ids: selected.iter().map(|m| m.store_id.clone()).collect(),
        };
        let bytes = blocking(move || {
            let stamp = overlay.build_stamp(0);
            let active_tel_stamp =
                crate::services::telemetry_db_stamp(&overlay.active.store_path);
            let selected_stamps: Vec<(PathBuf, crate::services::DbFileStamp)> = selected
                .iter()
                .map(|m| (m.store_path.clone(), crate::services::db_file_stamp(&m.store_path)))
                .collect();
            if let Some(cached) = cache.try_get_federated_state_bytes(
                &fed_key,
                &stamp,
                active_tel_stamp,
                &selected_stamps,
            ) {
                return Ok(cached);
            }
            let CollectedFederatedState { mut value, catalog: cat, observatory: obs } =
                collect_federated_state_with_catalog(
                    &selected,
                    &overlay.all_mounted,
                    &overlay.active,
                    &overlay.cfg,
                    now_epoch_ms(),
                )?;
            if let Some(obj) = value.as_object_mut() {
                overlay.apply_common(obj, &cat, stamp.construction_mode);
            }
            let bytes = Bytes::from(
                serde_json::to_vec(&value).map_err(|e| format!("serialize state: {e}"))?,
            );
            if cache.is_observatory_current(&overlay.active.store_path, &obs) {
                cache.put_federated_state_bytes(
                    fed_key.clone(),
                    stamp,
                    active_tel_stamp,
                    selected_stamps,
                    bytes.clone(),
                );
                cache.evict_federated_if_observatory_changed(
                    &fed_key,
                    &overlay.active.store_path,
                    &bytes,
                    &obs,
                );
            }
            Ok(bytes)
        })
        .await?;
        return Ok(state_json_response(apply_request_viewer_override(
            bytes,
            &state.cfg,
            headers,
        )));
    }
    let key = crate::services::StateCacheKey {
        store_path: overlay.active.store_path.clone(),
        active_store_id: overlay.active.store_id.clone(),
    };
    let fast_check = {
        let overlay = overlay.clone();
        let cache = Arc::clone(&cache);
        let key = key.clone();
        blocking(move || {
            // Check file-backed stamps before calling `store.head_seq()` so warm hits and
            // TTL-only SWR reads never block behind a slow background RPC on the store driver.
            let mut stamp = overlay.build_stamp(0);
            let tel_stamp = crate::services::telemetry_db_stamp(&overlay.active.store_path);
            match cache.try_get_state_bytes_fast(&key, &stamp, tel_stamp) {
                crate::services::StateFastLookup::Fresh(bytes) => {
                    return Ok(StateFastCheck::Hit(bytes));
                }
                crate::services::StateFastLookup::Stale { body, head_seq } => {
                    stamp.head_seq = head_seq;
                    return Ok(StateFastCheck::Stale(body, stamp, tel_stamp));
                }
                crate::services::StateFastLookup::Miss => {}
            }
            stamp.head_seq = overlay.active.store.head_seq()?;
            if let Some(cached_bytes) =
                cache.try_get_state_bytes_checked(&overlay.active.store, &key, &stamp)
            {
                return Ok(StateFastCheck::Hit(cached_bytes));
            }
            Ok(StateFastCheck::Miss(stamp, tel_stamp))
        })
        .await?
    };
    let snap = match fast_check {
        StateFastCheck::Hit(bytes) => bytes,
        StateFastCheck::Stale(bytes, stamp, tel_stamp) => {
            let _ = start_or_join_state_rebuild(&cache, key, overlay, stamp, tel_stamp);
            bytes
        }
        StateFastCheck::Miss(initial_stamp, initial_tel_stamp) => {
            let mut rx = start_or_join_state_rebuild(
                &cache,
                key,
                overlay,
                initial_stamp,
                initial_tel_stamp,
            );
            loop {
                if let Some(res) = rx.borrow().clone() {
                    break res.map_err(|msg| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg))?;
                }
                if rx.changed().await.is_err() {
                    return Err(ApiErr(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "state refresh waiter closed".into(),
                    ));
                }
            }
        }
    };
    Ok(state_json_response(apply_request_viewer_override(
        snap,
        &state.cfg,
        headers,
    )))
}

fn apply_request_viewer_override(bytes: Bytes, cfg: &ServerConfig, headers: &HeaderMap) -> Bytes {
    let Some(req_user) = crate::auth::extract_request_human_user(headers) else {
        return bytes;
    };
    if req_user == crate::resolve_human_user(cfg) {
        return bytes;
    }
    let Ok(mut val) = serde_json::from_slice::<Value>(&bytes) else {
        return bytes;
    };
    if let Some(obj) = val.as_object_mut() {
        obj.insert("human_user".into(), json!(&req_user));
        obj.insert("user_name".into(), json!(&req_user));
        obj.insert("viewer".into(), crate::viewer_json(&req_user));
    }
    serde_json::to_vec(&val).map(Bytes::from).unwrap_or(bytes)
}

pub(crate) async fn handle_get_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    if state.cfg.ui_assets_root.is_some() {
        let _ = crate::server::refresh_ui_version(&state).await;
    }
    state_response(&state, &headers, q.get("stores").map(String::as_str)).await
}

pub(crate) async fn handle_get_stores(State(state): State<AppState>) -> Result<Response, ApiErr> {
    let active = state.active.borrow().clone();
    let mounted = state.mounted.borrow().clone();
    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "active_store_id": active.store_id,
            "mounted_stores": mounted_stores_json(&mounted, &active.store_id),
        }),
    ))
}

pub(crate) async fn handle_post_store(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let req: Value = parse_req_json(&body, "store")?;
    let raw_path = req_str("path", req["path"].as_str().unwrap_or(""))?;
    let _guard = state.switch_lock.lock().await;
    let cfg = state.cfg.clone();
    let active_auth_dir = state.auth_dir.clone();
    let opener = Arc::clone(&state.store_opener);
    let (path, store, sp, mut snapshot) = blocking(move || {
        let trimmed = raw_path.trim();
        let (p, st_target) = if is_remote_store_target(trimmed) || is_memory_target(trimmed) {
            (PathBuf::from(trimmed), StoreTarget::parse(trimmed).map_err(ApiErr::bad)?)
        } else {
            let p =
                resolve_path(trimmed).ok_or_else(|| ApiErr::bad("store path must not be empty"))?;
            if !p.is_file() {
                let st = if p.exists() { StatusCode::BAD_REQUEST } else { StatusCode::NOT_FOUND };
                return Err(ApiErr(st, format!("store database unavailable: {}", p.display())));
            }
            if let Some(ref auth_dir) = active_auth_dir {
                crate::auth::validate_auth_dir_outside_stores(auth_dir, [p.as_path()])
                    .map_err(ApiErr::bad)?;
            }
            let target = StoreTarget::Sqlite(p.clone());
            (p, target)
        };
        let s = opener.open(&st_target).map_err(ApiErr::bad)?;
        crate::attach_sqlite_rbac(&s, &st_target, cfg.config_path.as_deref()).map_err(ApiErr::bad)?;
        init_ui_store(&s).map_err(ApiErr::bad)?;
        let (sp, snap) = collect_ui_state_json(&s, &p, &cfg, now_epoch_ms())?;
        Ok((p, s, sp, snap))
    })
    .await?;
    let (store_id, store) = register_or_find_switched_store(&state, &store, &path);
    {
        let cfg_c = state.cfg.clone();
        let st = store.clone();
        let tbl = state.rev_hub.get_or_register(&store_id, &path);
        blocking(move || {
            crate::plugins::ensure_active_plugin_tables(
                &st,
                cfg_c.config_path.as_deref(),
                &cfg_c.plugin_roots,
            )
            .map_err(ApiErr::bad)?;
            tbl.reconcile_store_sync(&st, Some(&cfg_c));
            Ok(())
        })
        .await?;
    }
    tag_snapshot_store_id(&mut snapshot, &store_id);
    state.active.send_modify(|c| {
        (c.store, c.store_path, c.store_id, c.generation) =
            (store, path, store_id.clone(), c.generation.saturating_add(1))
    });
    state.read_cache.invalidate_catalog();
    state.plugin_host.notify_reconcile();
    let mounted = state.mounted.borrow().clone();
    if let Some(obj) = snapshot.as_object_mut() {
        obj.insert("active_store_id".into(), json!(store_id));
        obj.insert("mounted_stores".into(), json!(mounted_stores_json(&mounted, &store_id)));
    }
    Ok(json_ok(
        StatusCode::OK,
        json!({ "ok": true, "store_id": store_id, "store_path": sp, "state": snapshot }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{Caller, NodePutReq};
    use impromptu_swarm::{reply_in_store, ReplyReq};

    #[test]
    fn federated_state_projects_message_tagged_nodes() {
        let store = impromptu_store::in_memory_store();
        let lead = Caller::new("lead");

        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("t-ms".into()),
                    tags: vec!["thread".into()],
                    body: json!({ "title": "Multistore thread" }),
                    expected_version: None,
                },
            )
            .unwrap();
        let legacy = reply_in_store(
            &store,
            &lead,
            ReplyReq {
                body: "Legacy multistore message".into(),
                thread_id: Some("t-ms".into()),
                ..Default::default()
            },
        )
        .unwrap();
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("msg-tagged-ms".into()),
                    tags: vec!["note".into()],
                    body: json!({
                        "text": "Tagged multistore message",
                        "thread_id": "t-ms",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        store.node_add_tags(&lead, "msg-tagged-ms", vec!["message".into()], None).unwrap();

        let mounted = MountedStore {
            store_id: "primary".into(),
            store,
            store_path: PathBuf::from(":memory:"),
            is_primary: true,
        };
        let mut cfg = ServerConfig::new(&mounted.store_path);
        cfg.stale_after_secs = 60;
        let mut rows = FederatedRows::default();
        append_mounted_store_rows(&mut rows, &mounted, &cfg, 1_000).unwrap();

        let ids: Vec<&str> = rows.conversation.iter().map(|(_, id, _)| id.as_str()).collect();
        assert!(ids.contains(&legacy.message.id.as_str()), "missing legacy message: {ids:?}");
        assert!(ids.contains(&"msg-tagged-ms"), "missing kind:message tagged note: {ids:?}");
    }

    #[test]
    fn federated_state_excludes_internal_state_node() {
        let store = impromptu_store::in_memory_store();
        let lead = Caller::new("lead");
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("metric-0".into()),
                    tags: vec!["metric".into()],
                    body: json!({ "latency_ms": 42 }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &impromptu_store::Caller::store(),
                NodePutReq {
                    id: Some("state:internal_kv".into()),
                    tags: vec![crate::INTERNAL_STATE_NODE_TAG.into()],
                    body: json!({ "k": 1 }),
                    expected_version: None,
                },
            )
            .unwrap();

        let mounted = MountedStore {
            store_id: "primary".into(),
            store,
            store_path: PathBuf::from(":memory:"),
            is_primary: true,
        };
        let mut cfg = ServerConfig::new(&mounted.store_path);
        cfg.stale_after_secs = 60;
        let mut rows = FederatedRows::default();
        append_mounted_store_rows(&mut rows, &mounted, &cfg, 1_000).unwrap();

        let node_ids: Vec<&str> = rows.nodes.iter().map(|(_, id, _)| id.as_str()).collect();
        assert_eq!(
            node_ids,
            vec!["metric-0"],
            "internal state node must never leak into federated /api/state nodes"
        );
    }

    #[test]
    fn multistore_state_includes_builtin_plugin_commands_and_objects() {
        let dir = tempfile::tempdir().unwrap();
        let builtin_root = dir.path().join("builtins");
        let fb_dir = builtin_root.join("feedback");
        std::fs::create_dir_all(&fb_dir).unwrap();
        std::fs::write(
            fb_dir.join("plugin.toml"),
            r#"
name = "feedback"
version = "0.1.0"
rpc_version = 1

[[commands]]
id = "feedback.report"
title = "Report Feedback"
kind = "widget_action"
target = "feedback:open"
default_enabled = true
"#,
        )
        .unwrap();

        let store_path = dir.path().join("store.db");
        let store = impromptu_store::in_memory_store();
        let mounted = MountedStore {
            store_id: "primary".into(),
            store: store.clone(),
            store_path: store_path.clone(),
            is_primary: true,
        };
        let active = ActiveStore {
            store,
            store_path: store_path.clone(),
            store_id: "primary".into(),
            generation: 1,
        };
        let cfg = crate::ServerConfig::new(&store_path).with_builtin_plugin_roots(vec![fb_dir]);
        let selected = [mounted];
        let state = collect_federated_state_json(&selected, &selected, &active, &cfg, 1_000).unwrap();
        assert_eq!(state["commands"]["feedback.report"]["title"], "Report Feedback");
        assert_eq!(state["commands"]["feedback.report"]["plugin"], "feedback");
    }
}
