//! Store-backed Window CRUD and `ui/tmux` activation endpoints (`/api/windows`).

use crate::multistore::{
    extract_store_id_param, resolve_stores_filter, resolve_target_store, MountedStore,
};
use crate::plugins::{self};
use crate::server::{blocking, json_ok, parse_req_json, ActiveStore, ApiErr, AppState};
use crate::services::{db_file_stamp, file_len_mtime, WindowsCacheKey, WindowsCacheStamp};
use crate::standalone_assets::ResolvedPluginWindow;
use crate::tmux_ui::{
    build_impromptu_engine_from_script_with_store, impromptu_project_layout_script,
    preset_layout_script, project_work_layout_script, validate_pane_chrome_spec,
    validate_state_chrome_specs, ChromeMode, PaneSurface, AGENTS_LAYOUT_TMUX, CHANNELS_LAYOUT_TMUX,
    COMPONENTS_LAYOUT_TMUX, DEFAULT_LAYOUT_TMUX, MODELS_LAYOUT_TMUX, SETTINGS_LAYOUT_TMUX,
    USAGE_LAYOUT_TMUX,
};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use impromptu_store::{
    epoch_now_ms, human_caller, next_node_id, opt_trimmed, validate_id, validate_identifier,
    CommitOp, Handle, Node, NodeQuery, Precondition,
};
use impromptu_tmux::{Event, LayoutKind, SplitDir, TmuxCmd, TmuxEngine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub(crate) struct WindowPaneSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chrome: Option<ChromeMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<PaneSurface>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub spec: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub workflow: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub(crate) struct WindowFloatingSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub spec: Value,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct WindowUpsertReq {
    id: Option<String>,
    title: String,
    script: Option<String>,
    layout: Option<LayoutKind>,
    chrome: Option<ChromeMode>,
    panes: Vec<WindowPaneSpec>,
    floating: Vec<WindowFloatingSpec>,
    stores: Vec<String>,
    workflows: Vec<Value>,
    edges: Vec<String>,
    expected_version: Option<u64>,
    activate: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct WindowActivateReq {
    id: String,
    mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct WindowDeleteReq {
    id: String,
    expected_version: Option<u64>,
}

fn api_err_500(m: impl std::fmt::Display) -> ApiErr {
    ApiErr(StatusCode::INTERNAL_SERVER_ERROR, m.to_string())
}

fn parse_script_cmds(script: &str) -> Result<Vec<TmuxCmd>, ApiErr> {
    let mut cmds = Vec::new();
    for raw in script.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cmd = TmuxCmd::parse(line).map_err(|e| ApiErr::bad(format!("invalid script: {e}")))?;
        cmds.push(cmd);
    }
    if cmds.is_empty() {
        return Err(ApiErr::bad("window script must contain at least one command"));
    }
    let mut probe = match cmds.first() {
        Some(TmuxCmd::NewSession { .. }) => TmuxEngine::empty(),
        _ => TmuxEngine::new(),
    };
    for cmd in &cmds {
        probe.run(cmd.clone()).map_err(|e| ApiErr::bad(format!("invalid script: {e}")))?;
    }
    validate_state_chrome_specs(probe.state())
        .map_err(|e| ApiErr::bad(format!("invalid script: {e}")))?;
    Ok(cmds)
}

fn window_json_from_node(node: &Node, store_id: &str) -> Value {
    let body = &node.body;
    json!({
        "id": node.id,
        "source": "store",
        "store_id": store_id,
        "readonly": false,
        "owner": node.owner,
        "version": node.version,
        "updated_at": node.updated_at,
        "title": body["title"].as_str().unwrap_or(&node.id),
        "layout": body.get("layout").cloned().unwrap_or(Value::Null),
        "chrome": body.get("chrome").cloned().unwrap_or(Value::Null),
        "script": body.get("script").cloned().unwrap_or(Value::Null),
        "panes": body.get("panes").cloned().unwrap_or_else(|| json!([])),
        "floating": body.get("floating").cloned().unwrap_or_else(|| json!([])),
        "stores": body.get("stores").cloned().unwrap_or_else(|| json!([])),
        "workflows": body.get("workflows").cloned().unwrap_or_else(|| json!([])),
    })
}

fn preset_window_json(id: &str, title: &str, script: &str) -> Value {
    let eng = TmuxEngine::from_script(script).ok();
    let chrome = eng
        .as_ref()
        .and_then(|e| e.state().sessions.first())
        .and_then(|s| {
            s.active_window
                .as_ref()
                .and_then(|aw| s.windows.iter().find(|w| &w.id == aw))
                .or_else(|| s.windows.first())
        })
        .map(ChromeMode::resolve_window)
        .unwrap_or_default();
    let panes: Vec<Value> = eng
        .as_ref()
        .and_then(|e| e.state().sessions.first())
        .map(|s| {
            s.windows
                .iter()
                .flat_map(|w| {
                    w.root.panes().into_iter().map(move |p| {
                        (w.name.clone(), ChromeMode::resolve_pane(p, w), p)
                    })
                })
                .map(|(wname, pchrome, p)| {
                    json!({
                        "id": p.id,
                        "kind": p.kind,
                        "title": p.title,
                        "chrome": pchrome.as_str(),
                        "spec": p.spec,
                        "window": wname,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let floating: Vec<Value> = eng
        .as_ref()
        .map(|e| {
            e.state()
                .floating
                .iter()
                .map(|f| json!({ "id": f.id, "kind": f.kind, "title": f.title, "spec": f.spec }))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "id": id,
        "source": "preset",
        "readonly": true,
        "title": title,
        "chrome": chrome.as_str(),
        "script": script,
        "panes": panes,
        "floating": floating,
        "stores": [],
        "workflows": [],
    })
}

pub(crate) fn windows_json_from_nodes(nodes: &[Node], store_id: &str) -> Vec<Value> {
    let mut out: Vec<(i64, String, Value)> = nodes
        .iter()
        .filter(|n| n.has_tag("window"))
        .take(200)
        .map(|n| (n.updated_at, n.id.clone(), window_json_from_node(n, store_id)))
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.into_iter().map(|(_, _, v)| v).collect()
}

pub(crate) fn collect_store_windows(selected: &[MountedStore]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for m in selected {
        let nodes = m.store.node_query(NodeQuery {
            tags: vec!["window".into()],
            limit: Some(200),
            ..Default::default()
        })?;
        for n in nodes {
            out.push((n.updated_at, n.id.clone(), window_json_from_node(&n, &m.store_id)));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(out.into_iter().map(|(_, _, v)| v).collect())
}

fn builtin_preset_windows() -> &'static [Value] {
    static PRESETS: OnceLock<Vec<Value>> = OnceLock::new();
    PRESETS.get_or_init(|| {
        vec![
            preset_window_json("preset:default", "Default Workspace", DEFAULT_LAYOUT_TMUX),
            preset_window_json(
                "preset:impromptu",
                "Impromptu Overview",
                &impromptu_project_layout_script(),
            ),
            preset_window_json(
                "preset:project-work",
                "Project Work",
                &project_work_layout_script(),
            ),
            preset_window_json("preset:settings", "Settings", SETTINGS_LAYOUT_TMUX),
            preset_window_json("preset:channels", "Channels", CHANNELS_LAYOUT_TMUX),
            preset_window_json("preset:agents", "Agents Observatory", AGENTS_LAYOUT_TMUX),
            preset_window_json("preset:models", "Models & Quota Observatory", MODELS_LAYOUT_TMUX),
            preset_window_json("preset:usage", "Usage & Quota Explorer", USAGE_LAYOUT_TMUX),
            preset_window_json(
                "preset:components",
                "Component Gallery",
                COMPONENTS_LAYOUT_TMUX,
            ),
        ]
    })
}

fn json_bytes_ok(bytes: Bytes) -> Response {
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

pub(crate) async fn handle_get_windows(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let selected = if let Some(sid) = opt_trimmed(q.get("store_id").map(String::as_str)) {
        vec![resolve_target_store(&s, Some(&sid))?]
    } else {
        resolve_stores_filter(&s, opt_trimmed(q.get("stores").map(String::as_str)).as_deref())?
    };
    let include_presets = q
        .get("include_presets")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true);
    let act = s.active.borrow().clone();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let active_tmux_window = {
        let eng = s.engine.lock().map_err(|e| api_err_500(format!("engine lock: {e}")))?;
        let st = eng.state();
        st.sessions
            .iter()
            .find(|sess| Some(&sess.id) == st.active_session.as_ref())
            .and_then(|sess| sess.active_window.clone())
    };
    let cache = s.read_cache.clone();
    let bytes = blocking(move || -> Result<Bytes, ApiErr> {
        let cache_key = WindowsCacheKey {
            store_ids: selected
                .iter()
                .map(|m| (m.store_id.clone(), m.store_path.clone()))
                .collect(),
            include_presets,
        };
        let store_stamps = selected
            .iter()
            .map(|m| {
                let seq = m.store.head_seq()?;
                Ok((seq, db_file_stamp(&m.store_path)))
            })
            .collect::<Result<Vec<_>, String>>()
            .map_err(api_err_500)?;
        let active_head_seq = selected
            .iter()
            .zip(store_stamps.iter())
            .find(|(m, _)| m.store_id == act.store_id && m.store_path == act.store_path)
            .map(|(_, (seq, _))| *seq)
            .map(Ok)
            .unwrap_or_else(|| act.store.head_seq())
            .map_err(api_err_500)?;
        let cache_stamp = WindowsCacheStamp {
            store_stamps,
            active_store_id: act.store_id.clone(),
            active_generation: act.generation,
            active_head_seq,
            active_db_stamp: db_file_stamp(&act.store_path),
            active_tmux_window: active_tmux_window.clone(),
            frontend_gen: cache.current_frontend_gen(),
            cfg_stamp: cfg_path.as_deref().and_then(file_len_mtime),
        };
        if let Some(hit) = cache.try_get_windows_bytes_checked(&selected, &act, &cache_key, &cache_stamp) {
            return Ok(hit);
        }
        let oop_layouts_hash = if include_presets {
            Some(crate::services::query_oop_layouts_hash(&act.store))
        } else {
            None
        };

        let mut all = Vec::new();
        if include_presets {
            all.extend_from_slice(builtin_preset_windows());
            let (_, layouts) = plugins::query_plugin_ui_metadata(
                &act.store,
                cfg_path.as_deref(),
                &plugin_roots,
            )?;
            for lay in layouts {
                let is_local = lay.plugin == "local";
                let win_id = if is_local {
                    format!("local:{}", lay.name)
                } else {
                    format!("plugin:{}", lay.id)
                };
                let mut row = json!({
                    "id": win_id,
                    "source": if is_local { "local" } else { "plugin" },
                    "readonly": true,
                    "title": lay.name,
                    "chrome": ChromeMode::Pane.as_str(),
                    "plugin": lay.plugin,
                    "name": lay.name,
                    "panes": [],
                    "floating": [],
                    "stores": [],
                    "workflows": [],
                });
                if let Ok(src) = plugins::read_plugin_window_source(
                    &act.store,
                    cfg_path.as_deref(),
                    &lay.id,
                    &plugin_roots,
                ) {
                    match src {
                        ResolvedPluginWindow::Script(script) => {
                            let parsed = preset_window_json(&lay.id, &lay.name, &script);
                            row["chrome"] = parsed["chrome"].clone();
                            row["panes"] = parsed["panes"].clone();
                            row["floating"] = parsed["floating"].clone();
                            row["script"] = Value::String(script);
                        }
                        ResolvedPluginWindow::Json(raw) => {
                            if let Ok(spec) = serde_json::from_str::<WindowUpsertReq>(&raw) {
                                row["chrome"] =
                                    Value::String(resolve_window_req_chrome(&spec).as_str().into());
                                if !spec.title.trim().is_empty() {
                                    row["title"] = Value::String(spec.title.trim().to_string());
                                }
                                row["panes"] = serde_json::to_value(&spec.panes).unwrap_or(json!([]));
                                row["floating"] =
                                    serde_json::to_value(&spec.floating).unwrap_or(json!([]));
                                row["stores"] = json!(spec.stores);
                                row["workflows"] = json!(spec.workflows);
                                if let Some(lk) = spec.layout {
                                    row["layout"] = serde_json::to_value(lk).unwrap_or(Value::Null);
                                }
                                if let Some(sc) = spec.script {
                                    row["script"] = Value::String(sc);
                                }
                            }
                        }
                    }
                }
                all.push(row);
            }
        }
        all.extend(collect_store_windows(&selected)?);
        let payload =
            json!({ "ok": true, "windows": all, "active_tmux_window": active_tmux_window });
        let bytes = Bytes::from(
            serde_json::to_vec(&payload).map_err(|e| api_err_500(format!("serialize: {e}")))?,
        );
        cache.put_windows_bytes_checked(
            cache_key,
            cache_stamp,
            oop_layouts_hash,
            bytes.clone(),
        );
        Ok(bytes)
    })
    .await?;
    Ok(json_bytes_ok(bytes))
}

pub(crate) async fn handle_post_windows(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let mut val: Value = parse_req_json(&b, "window")?;
    let sid = extract_store_id_param(&q, Some(&val))?;
    if let Some(obj) = val.as_object_mut() {
        obj.remove("store_id");
    }
    let req: WindowUpsertReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid window JSON: {e}")))?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let title = req.title.trim().to_string();
    if title.is_empty() {
        return Err(ApiErr::bad("window title must not be empty"));
    }
    let script = req.script.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    if let Some(ref sc) = script {
        parse_script_cmds(sc)?;
    }
    for (idx, p) in req.panes.iter().enumerate() {
        if p.kind.trim().is_empty() {
            return Err(ApiErr::bad(format!("panes[{idx}].kind must not be empty")));
        }
        if let Some(ref ps) = p.store_id {
            validate_identifier("pane.store_id", ps.trim())
                .map_err(|e| ApiErr::bad(e.to_string()))?;
        }
        validate_pane_chrome_spec(&p.spec)
            .map_err(|e| ApiErr::bad(format!("panes[{idx}]: {e}")))?;
    }
    for (idx, fw) in req.floating.iter().enumerate() {
        if fw.kind.trim().is_empty() {
            return Err(ApiErr::bad(format!("floating[{idx}].kind must not be empty")));
        }
    }
    let mut clean_stores = Vec::with_capacity(req.stores.len());
    for rs in &req.stores {
        clean_stores.push(
            validate_identifier("stores[]", rs.trim()).map_err(|e| ApiErr::bad(e.to_string()))?,
        );
    }
    if script.is_none() && req.panes.is_empty() && req.floating.is_empty() {
        return Err(ApiErr::bad("window requires non-empty script, panes, or floating widgets"));
    }
    let id = match req.id.as_deref().and_then(|v| opt_trimmed(Some(v))) {
        Some(raw) => validate_id("id", &raw).map_err(|e| ApiErr::bad(e.to_string()))?.to_string(),
        None => next_node_id(epoch_now_ms()),
    };
    let mut body = json!({
        "title": title,
        "panes": req.panes,
        "floating": req.floating,
        "stores": clean_stores,
        "workflows": req.workflows,
    });
    if let Some(layout) = req.layout {
        body["layout"] = serde_json::to_value(layout).map_err(api_err_500)?;
    }
    if let Some(chrome) = req.chrome {
        body["chrome"] = serde_json::to_value(chrome).map_err(api_err_500)?;
    }
    if let Some(ref sc) = script {
        body["script"] = Value::String(sc.clone());
    }

    let store_id = target.store_id.clone();
    let activate = req.activate.unwrap_or(false);
    let node_id = id.clone();
    let target_clone = target.clone();
    let expected_version = req.expected_version;
    let edges: Vec<Handle> = req
        .edges
        .iter()
        .map(|r| Handle::parse(r).map_err(ApiErr::bad))
        .collect::<Result<_, _>>()?;
    let (created, node, window) = blocking(move || -> Result<(bool, Node, Value), ApiErr> {
        let existed = target_clone.store.node_get(&node_id)?.is_some();
        let actor = human_caller().principal;
        let mut ops = Vec::with_capacity(1 + edges.len());
        ops.push(CommitOp::PutNode {
            id: Some(node_id.clone()),
            tags: vec!["window".into()],
            owner: actor.clone(),
            body,
        });
        for dst in edges {
            ops.push(CommitOp::PutEdge { actor: actor.clone(), src: node_id.clone(), dst, kind: None });
        }
        let preconditions = expected_version
            .map(|expected| vec![Precondition::NodeVersion { id: node_id.clone(), expected }])
            .unwrap_or_default();
        target_clone.store.commit_as(&human_caller(), &preconditions, &ops)?;
        let saved = target_clone
            .store
            .node_get(&node_id)?
            .ok_or_else(|| api_err_500("saved window missing after commit"))?;
        let win = window_json_from_node(&saved, &target_clone.store_id);
        Ok((!existed, saved, win))
    })
    .await?;

    s.read_cache.invalidate_windows();
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    if activate {
        let (tmux_win, tmux_state, tmux_events) = activate_store_window(&s, &target, &node, None)?;
        return Ok(json_ok(
            status,
            json!({
                "ok": true, "store_id": store_id, "window": window, "node": node,
                "tmux_window": tmux_win, "state": tmux_state, "events": tmux_events,
            }),
        ));
    }
    Ok(json_ok(status, json!({ "ok": true, "store_id": store_id, "window": window, "node": node })))
}

fn pane_explicit_chrome(p: &WindowPaneSpec) -> Option<ChromeMode> {
    ChromeMode::from_spec(&p.spec).or(p.chrome)
}

fn panes_need_split_chrome_guard(
    panes: &[WindowPaneSpec],
    window_chrome: Option<ChromeMode>,
) -> bool {
    window_chrome.is_none()
        && panes
            .iter()
            .any(|p| pane_explicit_chrome(p).is_some_and(|c| c != ChromeMode::Pane))
}

fn stamp_all_windows_chrome(eng: &mut TmuxEngine, chrome: ChromeMode) {
    let wids: Vec<String> = eng
        .state()
        .sessions
        .iter()
        .flat_map(|sess| sess.windows.iter().map(|w| w.id.clone()))
        .collect();
    for wid in wids {
        eng.set_window_param(&wid, "chrome", chrome.as_str());
    }
}

fn resolve_window_req_chrome(spec: &WindowUpsertReq) -> ChromeMode {
    if let Some((first, rest)) = spec.panes.split_first() {
        let mode_of =
            |p: &WindowPaneSpec| pane_explicit_chrome(p).or(spec.chrome).unwrap_or_default();
        let first_mode = mode_of(first);
        if rest.iter().all(|p| mode_of(p) == first_mode) {
            return first_mode;
        }
        if let Some(explicit) = spec.chrome {
            return explicit;
        }
        if spec.panes.iter().any(|p| mode_of(p) == ChromeMode::Pane) {
            return ChromeMode::Pane;
        }
        return ChromeMode::Window;
    }
    if let Some(sc) = spec.script.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(mut eng) = TmuxEngine::from_script(sc) {
            if let Some(chrome) = spec.chrome {
                stamp_all_windows_chrome(&mut eng, chrome);
            }
            if let Some(win) = eng.state().sessions.first().and_then(|s| {
                s.active_window
                    .as_ref()
                    .and_then(|aw| s.windows.iter().find(|w| &w.id == aw))
                    .or_else(|| s.windows.first())
            }) {
                return ChromeMode::resolve_window(win);
            }
        }
    }
    spec.chrome.unwrap_or_default()
}

fn merge_pane_spec(
    p: &WindowPaneSpec,
    window_stores: &[String],
    default_chrome: Option<ChromeMode>,
) -> Option<Value> {
    let mut obj = match &p.spec {
        Value::Object(m) => m.clone(),
        Value::Null => serde_json::Map::new(),
        other => return Some(other.clone()),
    };
    if let Some(chrome) = p.chrome.or(default_chrome) {
        if obj.get("chrome").is_none_or(Value::is_null) {
            obj.insert("chrome".into(), Value::String(chrome.as_str().into()));
        }
    }
    if let Some(surface) = p.surface {
        if obj.get("surface").is_none_or(Value::is_null) {
            obj.insert("surface".into(), Value::String(surface.as_str().into()));
        }
    }
    if let Some(ref sid) = p.store_id {
        obj.entry("store_id").or_insert_with(|| Value::String(sid.clone()));
    } else if !window_stores.is_empty() {
        obj.entry("stores").or_insert_with(|| json!(window_stores));
    }
    if !p.node_ids.is_empty() {
        obj.entry("node_ids").or_insert_with(|| json!(p.node_ids));
    }
    if !p.workflow.is_null() {
        obj.entry("workflow").or_insert_with(|| p.workflow.clone());
    }
    (!obj.is_empty()).then_some(Value::Object(obj))
}

struct ParsedWindowBody {
    title: String,
    script: Option<String>,
    layout: Option<LayoutKind>,
    chrome: Option<ChromeMode>,
    panes: Vec<WindowPaneSpec>,
    floating: Vec<WindowFloatingSpec>,
    stores: Vec<String>,
}

fn parse_window_body(node: &Node) -> Result<ParsedWindowBody, ApiErr> {
    let body = &node.body;
    Ok(ParsedWindowBody {
        title: body["title"].as_str().unwrap_or(&node.id).to_string(),
        script: body["script"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string),
        panes: body
            .get("panes")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| ApiErr::bad(format!("invalid window panes: {e}")))?
            .unwrap_or_default(),
        floating: body
            .get("floating")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| ApiErr::bad(format!("invalid window floating widgets: {e}")))?
            .unwrap_or_default(),
        layout: body
            .get("layout")
            .filter(|v| !v.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| ApiErr::bad(format!("invalid window layout: {e}")))?,
        chrome: body
            .get("chrome")
            .filter(|v| !v.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| ApiErr::bad(format!("invalid window chrome: {e}")))?,
        stores: body
            .get("stores")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .unwrap_or_default()
            .unwrap_or_default(),
    })
}

fn apply_floating_widgets(
    eng: &mut TmuxEngine,
    floating: &[WindowFloatingSpec],
) -> Result<(), ApiErr> {
    for fw in floating {
        eng.run(TmuxCmd::DisplayFloating {
            id: fw.id.clone(),
            title: fw.title.clone(),
            kind: fw.kind.clone(),
            spec: (!fw.spec.is_null()).then(|| fw.spec.clone()),
        })
        .map_err(|e| ApiErr::bad(format!("floating widget error: {e}")))?;
    }
    Ok(())
}

fn activate_replace_script(
    s: &AppState,
    mounted: &MountedStore,
    node_id: &str,
    parsed: &ParsedWindowBody,
    sc: &str,
) -> Result<(Option<String>, Value, Value), ApiErr> {
    let mut next_eng =
        build_impromptu_engine_from_script_with_store(sc, Some(s.active.subscribe()))
            .map_err(|e| ApiErr::bad(format!("invalid window script: {e}")))?;
    if let Some(chrome) = parsed.chrome {
        stamp_all_windows_chrome(&mut next_eng, chrome);
    }
    crate::tmux_ui::attach_tmux_persister(&mut next_eng, s.tmux_persister.clone());
    apply_floating_widgets(&mut next_eng, &parsed.floating)?;
    next_eng
        .emit(Event::new(
            "window.activated",
            json!({ "id": node_id, "store_id": mounted.store_id, "title": parsed.title }),
        ))
        .map_err(api_err_500)?;
    let st = serde_json::to_value(next_eng.state()).unwrap_or(Value::Null);
    let ev = serde_json::to_value(next_eng.history()).unwrap_or(Value::Null);
    let active_w = next_eng.state().sessions.first().and_then(|sess| sess.active_window.clone());
    let mut eng = s.engine.lock().map_err(|e| api_err_500(format!("engine lock: {e}")))?;
    *eng = next_eng;
    s.tmux_persister.mark_dirty(eng.state());
    Ok((active_w, st, ev))
}

pub(crate) fn engine_from_window_source(
    src: ResolvedPluginWindow,
    name_fallback: &str,
    store_rx: Option<tokio::sync::watch::Receiver<ActiveStore>>,
) -> Result<TmuxEngine, ApiErr> {
    match src {
        ResolvedPluginWindow::Script(script) => {
            build_impromptu_engine_from_script_with_store(&script, store_rx)
                .map_err(|e| ApiErr::bad(format!("invalid layout '{name_fallback}': {e}")))
        }
        ResolvedPluginWindow::Json(raw) => {
            let req: WindowUpsertReq = serde_json::from_str(&raw)
                .map_err(|e| ApiErr::bad(format!("invalid window JSON '{name_fallback}': {e}")))?;
            let script_opt =
                req.script.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
            if req.panes.is_empty() && req.floating.is_empty() && script_opt.is_none() {
                return Err(ApiErr::bad(format!(
                    "window JSON '{name_fallback}' requires non-empty panes, floating, or script"
                )));
            }
            let mut eng = if let Some(ref sc) = script_opt {
                if req.panes.is_empty() {
                    build_impromptu_engine_from_script_with_store(sc, store_rx)
                        .map_err(|e| ApiErr::bad(format!("invalid window script: {e}")))?
                } else {
                    build_impromptu_engine_from_script_with_store("new-session -n impromptu\n", store_rx)
                        .map_err(api_err_500)?
                }
            } else {
                build_impromptu_engine_from_script_with_store("new-session -n impromptu\n", store_rx)
                    .map_err(api_err_500)?
            };
            if let Some((first, rest)) = req.panes.split_first() {
                let win_title = if req.title.trim().is_empty() {
                    name_fallback.to_string()
                } else {
                    req.title.trim().to_string()
                };
                for (idx, p) in req.panes.iter().enumerate() {
                    validate_pane_chrome_spec(&p.spec).map_err(|e| {
                        ApiErr::bad(format!("invalid window JSON '{name_fallback}' panes[{idx}]: {e}"))
                    })?;
                }
                let split_default_chrome = req.chrome.or_else(|| {
                    panes_need_split_chrome_guard(&req.panes, req.chrome).then_some(ChromeMode::Pane)
                });
                eng.run(TmuxCmd::NewWindow {
                    session: None,
                    name: Some(win_title),
                    pane_kind: Some(first.kind.clone()),
                    pane_title: first.title.clone().or_else(|| Some(first.kind.clone())),
                    pane_spec: merge_pane_spec(first, &req.stores, req.chrome),
                })
                .map_err(|e| ApiErr::bad(format!("activate pane[0]: {e}")))?;
                let _ = eng.run(TmuxCmd::KillWindow { target: "w1".into() });
                for (idx, pane) in rest.iter().enumerate() {
                    eng.run(TmuxCmd::SplitWindow {
                        target: None,
                        dir: SplitDir::Horizontal,
                        ratio: None,
                        pane_kind: Some(pane.kind.clone()),
                        pane_title: pane.title.clone().or_else(|| Some(pane.kind.clone())),
                        pane_spec: merge_pane_spec(pane, &req.stores, split_default_chrome),
                    })
                    .map_err(|e| ApiErr::bad(format!("activate pane[{}]: {e}", idx + 1)))?;
                }
                if let Some(lk) = req.layout {
                    let wid = active_session_window(&eng);
                    eng.run(TmuxCmd::SelectLayout { target: wid, layout: lk })
                        .map_err(|e| ApiErr::bad(format!("activate layout: {e}")))?;
                }
            }
            if let Some(chrome) = req.chrome {
                stamp_all_windows_chrome(&mut eng, chrome);
            }
            apply_floating_widgets(&mut eng, &req.floating)?;
            Ok(eng)
        }
    }
}

fn active_session_window(eng: &TmuxEngine) -> Option<String> {
    let st = eng.state();
    st.sessions
        .iter()
        .find(|sess| Some(&sess.id) == st.active_session.as_ref())
        .and_then(|sess| sess.active_window.clone())
}

fn activate_store_window(
    s: &AppState,
    mounted: &MountedStore,
    node: &Node,
    mode: Option<&str>,
) -> Result<(Option<String>, Value, Value), ApiErr> {
    let parsed = parse_window_body(node)?;
    let replace_mode = mode.is_some_and(|m| m.eq_ignore_ascii_case("replace"))
        || parsed.script.as_deref().is_some_and(|sc| {
            sc.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .is_some_and(|l| l.starts_with("new-session"))
        });
    if replace_mode {
        if let Some(ref sc) = parsed.script {
            return activate_replace_script(s, mounted, &node.id, &parsed, sc);
        }
    }

    let mut eng = s.engine.lock().map_err(|e| api_err_500(format!("engine lock: {e}")))?;
    if eng.state().sessions.is_empty() {
        eng.run(TmuxCmd::NewSession { name: Some("impromptu".into()) }).map_err(api_err_500)?;
    }
    let is_set = parsed.title.trim().eq_ignore_ascii_case("settings")
        || (!parsed.panes.is_empty() && parsed.panes.iter().all(|p| p.kind == "settings"));
    let (prior_matching, can_pre_kill): (Vec<String>, bool) = eng
        .state()
        .sessions
        .iter()
        .find(|sess| Some(&sess.id) == eng.state().active_session.as_ref())
        .map(|sess| {
            let list: Vec<String> = sess
                .windows
                .iter()
                .filter(|w| w.name == parsed.title || (is_set && crate::tmux_ui::is_settings_window(w)))
                .map(|w| w.id.clone())
                .collect();
            (list.clone(), sess.windows.len() > list.len())
        })
        .unwrap_or_default();

    let mut created_wid: Option<String> = None;
    if let Some((first, rest)) = parsed.panes.split_first() {
        let mut bridge_wid: Option<String> = None;
        if can_pre_kill {
            for old_wid in &prior_matching {
                let _ = eng.run(TmuxCmd::KillWindow { target: old_wid.clone() });
            }
        } else if is_set && !prior_matching.is_empty() {
            eng.run(TmuxCmd::NewWindow {
                session: None,
                name: Some("__imp_replace_tmp".into()),
                pane_kind: Some("blank".into()),
                pane_title: None,
                pane_spec: None,
            })
            .map_err(|e| ApiErr::bad(format!("activate replace bridge: {e}")))?;
            bridge_wid = active_session_window(&eng);
            for old_wid in &prior_matching {
                let _ = eng.run(TmuxCmd::KillWindow { target: old_wid.clone() });
            }
        }
        let split_default_chrome = parsed.chrome.or_else(|| {
            panes_need_split_chrome_guard(&parsed.panes, parsed.chrome).then_some(ChromeMode::Pane)
        });
        eng.run(TmuxCmd::NewWindow {
            session: None,
            name: Some(parsed.title.clone()),
            pane_kind: Some(first.kind.clone()),
            pane_title: first.title.clone().or_else(|| Some(first.kind.clone())),
            pane_spec: merge_pane_spec(first, &parsed.stores, parsed.chrome),
        })
        .map_err(|e| ApiErr::bad(format!("activate pane[0]: {e}")))?;
        created_wid = active_session_window(&eng);
        for (idx, pane) in rest.iter().enumerate() {
            eng.run(TmuxCmd::SplitWindow {
                target: None,
                dir: SplitDir::Horizontal,
                ratio: None,
                pane_kind: Some(pane.kind.clone()),
                pane_title: pane.title.clone().or_else(|| Some(pane.kind.clone())),
                pane_spec: merge_pane_spec(pane, &parsed.stores, split_default_chrome),
            })
            .map_err(|e| ApiErr::bad(format!("activate pane[{}]: {e}", idx + 1)))?;
        }
        if let Some(lk) = parsed.layout {
            eng.run(TmuxCmd::SelectLayout { target: created_wid.clone(), layout: lk })
                .map_err(|e| ApiErr::bad(format!("activate layout: {e}")))?;
        }
        if let Some(bw) = bridge_wid {
            let _ = eng.run(TmuxCmd::KillWindow { target: bw });
        } else if !can_pre_kill {
        for old_wid in prior_matching {
            let _ = eng.run(TmuxCmd::KillWindow { target: old_wid });
        }
        }
        if let Some(ref wid) = created_wid {
            eng.run(TmuxCmd::SelectWindow { target: wid.clone() }).map_err(api_err_500)?;
            if let Some(chrome) = parsed.chrome {
                eng.set_window_param(wid, "chrome", chrome.as_str());
            }
        }
    } else if let Some(ref sc) = parsed.script {
        let prior_wids: std::collections::HashSet<String> = eng
            .state()
            .sessions
            .iter()
            .flat_map(|sess| sess.windows.iter().map(|w| w.id.clone()))
            .collect();
        for cmd in parse_script_cmds(sc)? {
            eng.run(cmd).map_err(|e| ApiErr::bad(format!("activate script: {e}")))?;
        }
        created_wid = active_session_window(&eng);
        if let Some(chrome) = parsed.chrome {
            let new_wids: Vec<String> = eng
                .state()
                .sessions
                .iter()
                .flat_map(|sess| sess.windows.iter().map(|w| w.id.clone()))
                .filter(|wid| !prior_wids.contains(wid))
                .collect();
            if new_wids.is_empty() {
                if let Some(ref wid) = created_wid {
                    eng.set_window_param(wid, "chrome", chrome.as_str());
                }
            } else {
                for wid in new_wids {
                    eng.set_window_param(&wid, "chrome", chrome.as_str());
                }
            }
        }
    }

    let _ = crate::tmux_ui::dedup_settings_windows_in_engine(&mut eng);
    apply_floating_widgets(&mut eng, &parsed.floating)?;
    eng.emit(Event::new(
        "window.activated",
        json!({ "id": node.id, "store_id": mounted.store_id, "title": parsed.title, "tmux_window": created_wid }),
    ))
    .map_err(api_err_500)?;
    let st = serde_json::to_value(eng.state()).unwrap_or(Value::Null);
    let ev = serde_json::to_value(eng.history()).unwrap_or(Value::Null);
    Ok((created_wid, st, ev))
}

fn activate_settings_in_session(
    s: &AppState,
    raw_id: &str,
    mode: Option<&str>,
) -> Result<Option<Value>, ApiErr> {
    if mode.is_some_and(|m| m.eq_ignore_ascii_case("replace")) {
        return Ok(None);
    }
    let mut eng = s.engine.lock().map_err(|e| api_err_500(format!("engine lock: {e}")))?;
    let active_sess_has_windows = {
        let st = eng.state();
        st.sessions
            .iter()
            .find(|sess| Some(&sess.id) == st.active_session.as_ref())
            .is_some_and(|sess| !sess.windows.is_empty())
    };
    if !active_sess_has_windows {
        return Ok(None);
    }

    let prev_wid = active_session_window(&eng);
    let mut events = crate::tmux_ui::dedup_settings_windows_in_engine(&mut eng);
    let existing: Option<(String, Option<String>)> = {
        let st = eng.state();
        st.sessions
            .iter()
            .find(|sess| Some(&sess.id) == st.active_session.as_ref())
            .and_then(|sess| sess.windows.iter().find(|w| crate::tmux_ui::is_settings_window(w)))
            .map(|w| (w.id.clone(), w.root.panes().into_iter().find(|p| p.kind == "settings").map(|p| p.id.clone())))
    };

    let settings_wid = if let Some((swid, settings_pid)) = existing {
        if let Some(ref pwid) = prev_wid {
            if pwid != &swid && eng.state().sessions.iter().any(|s| s.windows.iter().any(|w| w.id == *pwid)) {
                eng.set_window_param(&swid, "return_to", pwid);
            }
        }
        events.extend(eng.run(TmuxCmd::SelectWindow { target: swid.clone() }).map_err(api_err_500)?);
        if let Some(spid) = settings_pid {
            events.extend(eng.run(TmuxCmd::SelectPane { target: spid }).map_err(api_err_500)?);
        } else {
            events.extend(
                eng.run(TmuxCmd::SplitWindow {
                    target: None, dir: SplitDir::Horizontal, ratio: None,
                    pane_kind: Some("settings".into()), pane_title: Some("Settings".into()), pane_spec: None,
                }).map_err(api_err_500)?,
            );
        }
        Some(swid)
    } else {
        events.extend(
            eng.run(TmuxCmd::NewWindow {
                session: None,
                name: Some("Settings".into()),
                pane_kind: Some("settings".into()),
                pane_title: Some("Settings".into()),
                pane_spec: Some(json!({
                    "chrome": ChromeMode::Window.as_str(),
                    "surface": PaneSurface::Base.as_str(),
                })),
            })
            .map_err(api_err_500)?,
        );
        let swid = active_session_window(&eng);
        if let Some(ref wid) = swid {
            eng.set_window_param(wid, "chrome", ChromeMode::Window.as_str());
            if let Some(ref pwid) = prev_wid {
                eng.set_window_param(wid, "return_to", pwid);
            }
        }
        swid
    };

    if !eng.state().floating.iter().any(|f| f.kind == "window-bar") {
        events.extend(
            eng.run(TmuxCmd::DisplayFloating {
                id: Some("window-bar".into()),
                title: Some("Windows & Trail".into()),
                kind: "window-bar".into(),
                spec: Some(json!({ "dock": "top" })),
            })
            .map_err(api_err_500)?,
        );
    }
    if !eng.state().floating.iter().any(|f| f.kind == "toast") {
        events.extend(
            eng.run(TmuxCmd::DisplayFloating {
                id: Some("toast".into()),
                title: Some("Toast".into()),
                kind: "toast".into(),
                spec: Some(json!({ "dock": "bottom-left" })),
            })
            .map_err(api_err_500)?,
        );
    }
    if eng.state().floating.iter().any(|f| f.kind == "omni") {
        events.extend(
            eng.run(TmuxCmd::CloseFloating { target: Some("omni".into()) }).map_err(api_err_500)?,
        );
    }
    let st = serde_json::to_value(eng.state()).unwrap_or(Value::Null);
    let ev = serde_json::to_value(events).unwrap_or(Value::Null);
    Ok(Some(json!({
        "ok": true,
        "id": raw_id,
        "tmux_window": settings_wid,
        "return_to": prev_wid,
        "state": st,
        "events": ev,
    })))
}

pub(crate) async fn handle_post_windows_activate(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let res = post_windows_activate_impl(&s, &q, b).await;
    if res.is_ok() {
        s.read_cache.invalidate_windows();
    }
    res
}

async fn post_windows_activate_impl(
    s: &AppState,
    q: &HashMap<String, String>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let mut val: Value = parse_req_json(&b, "window activate")?;
    let sid = extract_store_id_param(q, Some(&val))?;
    if let Some(obj) = val.as_object_mut() {
        obj.remove("store_id");
    }
    let req: WindowActivateReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid window activate JSON: {e}")))?;
    let raw_id = req.id.trim().to_string();
    if raw_id.is_empty() {
        return Err(ApiErr::bad("window id must not be empty"));
    }

    if matches!(raw_id.as_str(), "preset:settings" | "settings") {
        if let Some(resp) = activate_settings_in_session(s, &raw_id, req.mode.as_deref())? {
            return Ok(json_ok(StatusCode::OK, resp));
        }
    }

    if let Some(script) = preset_layout_script(&raw_id) {
        let mut next_eng =
            build_impromptu_engine_from_script_with_store(&script, Some(s.active.subscribe()))
                .map_err(|e| ApiErr::bad(format!("invalid preset '{raw_id}': {e}")))?;
        crate::tmux_ui::attach_tmux_persister(&mut next_eng, s.tmux_persister.clone());
        let st = serde_json::to_value(next_eng.state()).unwrap_or(Value::Null);
        let ev = serde_json::to_value(next_eng.history()).unwrap_or(Value::Null);
        s.tmux_persister.mark_dirty(next_eng.state());
        *s.engine.lock().map_err(|e| api_err_500(format!("engine lock: {e}")))? = next_eng;
        return Ok(json_ok(
            StatusCode::OK,
            json!({ "ok": true, "id": raw_id, "state": st, "events": ev }),
        ));
    }

    let plugin_key = raw_id
        .strip_prefix("plugin:")
        .or_else(|| raw_id.strip_prefix("oop:"))
        .unwrap_or(&raw_id);
    if plugin_key.contains(':') {
        let act = s.active.borrow().clone();
        let cfg_path = s.cfg.config_path.clone();
        let plugin_roots = s.cfg.plugin_roots.clone();
        let key = plugin_key.to_string();
        let src = blocking(move || {
            plugins::read_plugin_window_source(
                &act.store,
                cfg_path.as_deref(),
                &key,
                &plugin_roots,
            )
            .map_err(|(code, msg)| {
                ApiErr(
                    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                    msg,
                )
            })
        })
        .await?;
        let mut next_eng = engine_from_window_source(src, plugin_key, Some(s.active.subscribe()))?;
        crate::tmux_ui::attach_tmux_persister(&mut next_eng, s.tmux_persister.clone());
        let st = serde_json::to_value(next_eng.state()).unwrap_or(Value::Null);
        let ev = serde_json::to_value(next_eng.history()).unwrap_or(Value::Null);
        s.tmux_persister.mark_dirty(next_eng.state());
        *s.engine.lock().map_err(|e| api_err_500(format!("engine lock: {e}")))? = next_eng;
        return Ok(json_ok(
            StatusCode::OK,
            json!({ "ok": true, "id": raw_id, "state": st, "events": ev }),
        ));
    }

    let (mounted, node) = if sid.is_some() {
        let m = resolve_target_store(s, sid.as_deref())?;
        let m_clone = m.clone();
        let id_clone = raw_id.clone();
        let n = blocking(move || Ok(m_clone.store.node_get(&id_clone)?))
            .await?
            .ok_or_else(|| ApiErr::not_found(format!("window '{raw_id}' not found")))?;
        (m, n)
    } else {
        let act = resolve_target_store(s, None)?;
        let all = s.mounted.borrow().clone();
        let id_clone = raw_id.clone();
        blocking(move || -> Result<(MountedStore, Node), ApiErr> {
            if let Some(n) = act.store.node_get(&id_clone)? {
                return Ok((act, n));
            }
            for m in all {
                if let Some(n) = m.store.node_get(&id_clone)? {
                    return Ok((m, n));
                }
            }
            Err(ApiErr::not_found(format!("window '{id_clone}' not found")))
        })
        .await?
    };

    if !node.has_tag("window") {
        return Err(ApiErr::bad(format!(
            "node '{}' has tags {:?}, expected tag 'window'",
            node.id, node.tags
        )));
    }
    let (tmux_win, tmux_state, tmux_events) =
        activate_store_window(s, &mounted, &node, req.mode.as_deref())?;
    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true, "id": node.id, "store_id": mounted.store_id,
            "tmux_window": tmux_win, "state": tmux_state, "events": tmux_events,
        }),
    ))
}

async fn delete_window_impl(
    s: &AppState,
    id: String,
    store_id: Option<String>,
    expected_version: Option<u64>,
) -> Result<Response, ApiErr> {
    let clean_id =
        validate_id("id", id.trim()).map_err(|e| ApiErr::bad(e.to_string()))?.to_string();
    let target = resolve_target_store(s, store_id.as_deref())?;
    let sid = target.store_id.clone();
    let del_id = clean_id.clone();
    blocking(move || -> Result<(), ApiErr> {
        let node = target
            .store
            .node_get(&del_id)?
            .ok_or_else(|| ApiErr::not_found(format!("window '{del_id}' not found")))?;
        if !node.has_tag("window") {
            return Err(ApiErr::bad(format!(
                "node '{}' has tags {:?}, expected tag 'window'",
                node.id, node.tags
            )));
        }
        let preconditions = expected_version
            .map(|expected| vec![Precondition::NodeVersion { id: del_id.clone(), expected }])
            .unwrap_or_default();
        let caller = human_caller();
        target.store.commit_as(
            &caller,
            &preconditions,
            &[CommitOp::DeleteNode { id: del_id, actor: caller.principal.clone() }],
        )?;
        Ok(())
    })
    .await?;
    s.read_cache.invalidate_windows();
    Ok(json_ok(
        StatusCode::OK,
        json!({ "ok": true, "deleted": true, "id": clean_id, "store_id": sid }),
    ))
}

pub(crate) async fn handle_delete_windows(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let mut val: Value =
        if b.is_empty() { json!({}) } else { parse_req_json(&b, "window delete")? };
    let sid = extract_store_id_param(&q, Some(&val))?;
    if let Some(obj) = val.as_object_mut() {
        obj.remove("store_id");
    }
    let req: WindowDeleteReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid window delete JSON: {e}")))?;
    let id = opt_trimmed(q.get("id").map(String::as_str))
        .or_else(|| opt_trimmed(Some(req.id.as_str())))
        .ok_or_else(|| ApiErr::bad("window id is required"))?;
    let expected_version = req
        .expected_version
        .or_else(|| q.get("expected_version").and_then(|v| v.trim().parse::<u64>().ok()));
    delete_window_impl(&s, id, sid, expected_version).await
}

pub(crate) async fn handle_delete_window_by_id(
    State(s): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    let expected_version = q.get("expected_version").and_then(|v| v.trim().parse::<u64>().ok());
    delete_window_impl(&s, id, sid, expected_version).await
}
