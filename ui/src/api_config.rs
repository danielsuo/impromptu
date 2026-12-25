//! Combined loaded configuration inspection & editable save endpoints (`/api/config`).

use crate::config::{
    build_config_schema_with_plugins, merge_runtime_defaults, restart_required_keys,
    validate_combined_config_at,
};
use crate::multistore::MountedStore;
use crate::plugins;
use crate::server::{blocking, json_ok, parse_req_json, ActiveStore, ApiErr, AppState};
use crate::{load_ui_models, ServerConfig};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_core::config::{find_unresolved_redacted, load_config_json, parse_config_str, render_config_toml};
use impromptu_skills::list_skills_snapshot_json;
use impromptu_store::epoch_now_ms;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ConfigSaveReq {
    config: Option<Value>,
    raw: Option<String>,
    format: Option<String>,
    validate_only: bool,
}

fn format_for_path(path: Option<&Path>) -> &'static str {
    match path.and_then(|p| p.extension()).and_then(|e| e.to_str()) {
        Some("json") => "json",
        Some("jsonc") => "jsonc",
        _ => "toml",
    }
}

fn build_sources_and_summary(
    cfg: &ServerConfig,
    act: &ActiveStore,
    mounted: &[MountedStore],
    config_path: Option<&Path>,
    exists: bool,
) -> (Vec<Value>, Value) {
    let mut sources = Vec::new();
    sources.push(json!({
        "id": "config_file",
        "kind": "config",
        "path": config_path.map(|p| p.to_string_lossy().to_string()),
        "loaded": exists,
        "format": format_for_path(config_path),
        "summary": if exists { "Loaded primary config file" } else { "Default/runtime config (will create on save)" },
    }));
    sources.push(json!({
        "id": act.store_id,
        "kind": "store",
        "path": impromptu_store::redact_store_path(&act.store_path),
        "loaded": true,
        "summary": format!("Active Store (generation {})", act.generation),
    }));
    for m in mounted {
        if m.store_id != act.store_id {
            sources.push(json!({
                "id": m.store_id,
                "kind": "mounted_store",
                "path": impromptu_store::redact_store_path(&m.store_path),
                "loaded": true,
                "summary": "Mounted peer store",
            }));
        }
    }
    for root in &cfg.plugin_roots {
        sources.push(json!({
            "id": format!("plugin_root:{}", root.display()),
            "kind": "plugins",
            "path": root.to_string_lossy().to_string(),
            "loaded": root.is_dir(),
            "summary": "Plugin discovery root",
        }));
    }
    if let Ok((_, pane_roots)) = crate::standalone_assets::standalone_pane_candidates(config_path) {
        for root in pane_roots {
            sources.push(json!({
                "id": format!("pane_root:{}", root.display()),
                "kind": "panes",
                "path": root.to_string_lossy().to_string(),
                "loaded": root.exists(),
                "summary": "Standalone [panes].paths discovery root",
            }));
        }
    }
    if let Ok((_, win_roots)) = crate::standalone_assets::standalone_window_candidates(config_path) {
        for root in win_roots {
            sources.push(json!({
                "id": format!("window_root:{}", root.display()),
                "kind": "windows",
                "path": root.to_string_lossy().to_string(),
                "loaded": root.exists(),
                "summary": "Standalone [windows].paths discovery root",
            }));
        }
    }

    let models_cat = load_ui_models(cfg, &act.store, &act.store_path, epoch_now_ms()).ok();
    let skills_count = list_skills_snapshot_json(&act.store)
        .ok()
        .and_then(|(skills, _, _)| skills.as_array().map(Vec::len))
        .unwrap_or(0);
    let (plugin_widgets, plugin_layouts) =
        plugins::query_plugin_ui_metadata(&act.store, cfg.config_path.as_deref(), &cfg.plugin_roots)
            .unwrap_or_default();

    let summary = json!({
        "active_store": act.store_id,
        "auth_configured": cfg.auth_token.is_some() || cfg.device_auth,
        "mounted_stores": mounted.iter().map(|m| json!({ "store_id": m.store_id, "path": impromptu_store::redact_store_path(&m.store_path) })).collect::<Vec<_>>(),
        "models_count": models_cat.as_ref().map(|c| c.models.len()).unwrap_or(0),
        "default_model": models_cat.as_ref().and_then(|c| c.default_model.clone()),
        "skills_count": skills_count,
        "plugin_widgets_count": plugin_widgets.len(),
        "plugin_layouts_count": plugin_layouts.len(),
        "oop_widgets_count": plugin_widgets.len(),
        "oop_layouts_count": plugin_layouts.len(),
    });
    (sources, summary)
}

pub(crate) async fn handle_get_config_schema(State(s): State<AppState>) -> Response {
    let plugin_schemas = s.plugin_host.config_schemas();
    json_ok(
        StatusCode::OK,
        json!({
            "schema": build_config_schema_with_plugins(&plugin_schemas),
        }),
    )
}

pub(crate) async fn handle_get_config(State(s): State<AppState>) -> Result<Response, ApiErr> {
    let cfg = s.cfg.clone();
    let act = s.active.borrow().clone();
    let mounted = s.mounted.borrow().clone();
    let plugin_schemas = s.plugin_host.config_schemas();
    let payload = blocking(move || -> Result<Value, ApiErr> {
        let target: Option<PathBuf> = cfg.config_path.clone();
        let exists = target.as_deref().is_some_and(Path::is_file);
        let disk_val = match target.as_deref() {
            Some(p) => load_config_json(p).map_err(ApiErr::bad)?,
            None => Value::Object(Map::new()),
        };
        let redacted_disk = crate::config::redact_config_json(&disk_val)
            .as_object()
            .cloned()
            .unwrap_or_default();
        let combined = Value::Object(merge_runtime_defaults(&cfg, &act, &mounted, redacted_disk));
        let toml =
            render_config_toml(&combined).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let (sources, runtime_summary) =
            build_sources_and_summary(&cfg, &act, &mounted, target.as_deref(), exists);
        let (_, live_diags) = crate::AgentServices::collect_catalog_diagnostics(
            None,
            Some(&act.store_path),
            target.as_deref(),
            &cfg.plugin_roots,
        );
        let diagnostics = crate::config::redact_diagnostics(crate::AgentServices::merge_diagnostics(&cfg.diagnostics, live_diags));
        Ok(json!({
            "ok": true,
            "config_path": target.as_ref().map(|p| p.to_string_lossy().to_string()),
            "exists": exists,
            "writable": target.is_some(),
            "format": format_for_path(target.as_deref()),
            "config": combined,
            "schema": build_config_schema_with_plugins(&plugin_schemas),
            "toml": toml,
            "sources": sources,
            "runtime_summary": runtime_summary,
            "diagnostics": diagnostics,
            "restart_required_keys": restart_required_keys(),
        }))
    })
    .await?;
    Ok(json_ok(StatusCode::OK, payload))
}

pub(crate) async fn handle_post_config(
    State(s): State<AppState>,
    headers: HeaderMap,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = crate::auth::resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let req: ConfigSaveReq = parse_req_json(&b, "config")?;
    let target_opt = s.cfg.config_path.clone();
    if !req.validate_only {
        let act = s.active.borrow().clone();
        crate::api::require_ui_roster_admin(&s.cfg, &act.store, untrusted, &caller)?;
        if target_opt.is_none() {
            return Err(ApiErr::bad("config_path is not configured on this server"));
        }
    }
    let fmt = req
        .format
        .clone()
        .unwrap_or_else(|| format_for_path(target_opt.as_deref()).to_string());
    let mut next_val = if let Some(raw) = req.raw.as_deref().filter(|r| !r.trim().is_empty()) {
        parse_config_str(Some(&fmt), raw).map_err(ApiErr::bad)?
    } else if let Some(v) = req.config {
        v
    } else {
        return Err(ApiErr::bad("request must provide either 'config' or 'raw'"));
    };
    validate_combined_config_at(&next_val, target_opt.as_deref()).map_err(ApiErr::bad)?;
    if let Some(raw_auth_dir) =
        crate::settings::effective_config_auth_dir(next_val.get("ui"), s.cfg.auth_dir.as_deref())
    {
        let mounted = s.mounted.borrow().clone();
        let active_path = s.active.borrow().store_path.clone();
        let paths = std::iter::once(active_path.as_path())
            .chain(mounted.iter().map(|m| m.store_path.as_path()));
        crate::auth::validate_auth_dir_outside_stores(&raw_auth_dir, paths).map_err(ApiErr::bad)?;
    }
    if let Some(ui_obj) = next_val.get_mut("ui").and_then(Value::as_object_mut) {
        for key in ["logo_fg", "logo_bg", "logo_accent"] {
            if let Some(val) = ui_obj.get_mut(key) {
                if let Some(canon) = val
                    .as_str()
                    .and_then(|raw| crate::logo::HexColor::parse(raw).ok())
                {
                    *val = Value::String(canon.to_hex());
                }
            }
        }
    }
    // Verify TOML/JSON round-trip before touching disk.
    let _ = render_config_toml(&next_val).map_err(ApiErr::bad)?;
    let restart_keys = restart_required_keys();
    let plugin_schemas = s.plugin_host.config_schemas();

    let (act, mounted) = (s.active.borrow().clone(), s.mounted.borrow().clone());
    if req.validate_only {
        let payload = blocking(move || -> Result<Value, ApiErr> {
            let existing = target_opt
                .as_deref()
                .and_then(|p| load_config_json(p).ok())
                .unwrap_or_else(|| Value::Object(Map::new()));
            let resolved = crate::config::restore_ui_config_secrets(&next_val, &existing, Some(&act.store_path), &mounted).map_err(ApiErr::bad)?;
            if let Some(bad_path) = find_unresolved_redacted(&resolved, "") {
                return Err(ApiErr::bad(format!(
                    "unresolved [REDACTED] placeholder at '{bad_path}': enter a real value or remove the key"
                )));
            }
            let redacted = crate::config::redact_config_json(&resolved);
            let toml = render_config_toml(&redacted).map_err(ApiErr::bad)?;
            Ok(json!({
                "ok": true,
                "validated": true,
                "config_path": target_opt.as_ref().map(|p| p.to_string_lossy().to_string()),
                "format": format_for_path(target_opt.as_deref()),
                "config": redacted,
                "schema": build_config_schema_with_plugins(&plugin_schemas),
                "toml": toml,
                "restart_required_keys": restart_keys,
            }))
        })
        .await?;
        return Ok(json_ok(StatusCode::OK, payload));
    }

    let target = target_opt.expect("checked non-None above");
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let payload = blocking(move || -> Result<Value, ApiErr> {
        let existing = load_config_json(&target).unwrap_or_else(|_| Value::Object(Map::new()));
        let saved = crate::config::save_ui_config_json(&target, &next_val, &existing, Some(&act.store_path), &mounted).map_err(ApiErr::bad)?;
        if let Err(e) = crate::plugins::seed_and_list_plugins_with_builtins(
            &act.store,
            Some(&target),
            &plugin_roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] seed_and_list_plugins_with_builtins (/api/config): {e}");
        }
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(
            &act.store,
            Some(&target),
            &plugin_roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] sync_plugin_skills_to_store (/api/config): {e}");
        }
        let redacted = crate::config::redact_config_json(&saved);
        let toml = render_config_toml(&redacted).map_err(ApiErr::bad)?;
        let saved_at_ms = epoch_now_ms();
        let sections: Vec<String> = redacted
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let _ = act.store.emit_event(
            &caller,
            "config.updated",
            "ui",
            Some(json!({
                "path": target.to_string_lossy(),
                "sections": sections,
                "saved_at_ms": saved_at_ms,
            })),
        );
        Ok(json!({
            "ok": true,
            "config_path": target.to_string_lossy().to_string(),
            "exists": true,
            "writable": true,
            "format": format_for_path(Some(&target)),
            "config": redacted,
            "schema": build_config_schema_with_plugins(&plugin_schemas),
            "toml": toml,
            "saved_at_ms": saved_at_ms,
            "restart_required_keys": restart_keys,
        }))
    })
    .await?;
    s.plugin_bridge.invalidate_schemas(None);
    s.read_cache.invalidate_catalog();
    s.plugin_host.notify_reconcile();
    Ok(json_ok(StatusCode::OK, payload))
}
