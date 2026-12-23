//! Combined workspace configuration defaults, schema, and validation for `/api/config`.

use crate::multistore::MountedStore;
use crate::server::ActiveStore;
use crate::settings::{
    apply_ui_runtime_defaults, ui_schema_sections, validate_ui_settings_value,
    UI_RESTART_REQUIRED_KEYS,
};
use crate::ServerConfig;
use impromptu_store::validate_identifier;
use impromptu_swarm::AgentCatalog;
use serde_json::{json, Map, Value};
use std::path::Path;

pub use crate::settings::{resolve_ui_auth_token, ui_config_hot_reload};
pub use crate::shortcuts::{load_ui_shortcuts, validate_shortcuts, ShortcutsConfig};

pub(crate) fn restart_required_keys() -> Vec<&'static str> {
    let mut keys = Vec::with_capacity(UI_RESTART_REQUIRED_KEYS.len() + 5);
    keys.extend_from_slice(UI_RESTART_REQUIRED_KEYS);
    keys.push("store.path");
    keys.push("upgrade");
    keys.push("panes.paths");
    keys.push("windows.paths");
    keys.push("tools.paths");
    keys
}

pub(crate) fn ensure_obj<'a>(
    root: &'a mut Map<String, Value>,
    key: &str,
) -> &'a mut Map<String, Value> {
    let entry = root
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().expect("object inserted above")
}

pub(crate) fn set_if_missing(map: &mut Map<String, Value>, key: &str, value: Value) {
    if !map.contains_key(key) {
        map.insert(key.to_string(), value);
    }
}

pub(crate) fn merge_runtime_defaults(
    cfg: &ServerConfig,
    act: &ActiveStore,
    mounted: &[MountedStore],
    mut disk: Map<String, Value>,
) -> Map<String, Value> {
    let store_obj = ensure_obj(&mut disk, "store");
    set_if_missing(store_obj, "backend", json!("sqlite"));
    set_if_missing(
        store_obj,
        "path",
        json!(act.store_path.to_string_lossy().to_string()),
    );
    set_if_missing(store_obj, "principal", Value::Null);
    set_if_missing(store_obj, "role", Value::Null);
    set_if_missing(store_obj, "watch", json!(false));
    set_if_missing(store_obj, "watch_targets", json!([]));
    set_if_missing(store_obj, "watch_kinds", json!([]));
    set_if_missing(store_obj, "watch_mentions", json!([]));
    set_if_missing(store_obj, "since_seq", Value::Null);
    set_if_missing(store_obj, "exclude_self", json!(true));

    if !disk.contains_key("stores") {
        let extra: Vec<Value> = mounted
            .iter()
            .filter(|m| m.store_id != "primary")
            .map(|m| json!({ "alias": m.store_id, "path": m.store_path.to_string_lossy() }))
            .collect();
        disk.insert("stores".into(), Value::Array(extra));
    }

    apply_ui_runtime_defaults(cfg, &mut disk);

    let upg_obj = ensure_obj(&mut disk, "upgrade");
    set_if_missing(upg_obj, "enabled", json!(cfg.upgrade.enabled));
    set_if_missing(upg_obj, "allow_remote", json!(cfg.upgrade.allow_remote));
    set_if_missing(upg_obj, "poll_secs", json!(cfg.upgrade.poll_secs));
    set_if_missing(
        upg_obj,
        "check_cmd",
        cfg.upgrade
            .check_cmd
            .as_ref()
            .map_or(Value::Null, |c| json!(c)),
    );
    set_if_missing(
        upg_obj,
        "apply_cmd",
        cfg.upgrade
            .apply_cmd
            .as_ref()
            .map_or(Value::Null, |c| json!(c)),
    );

    let plugins_obj = ensure_obj(&mut disk, "plugins");
    let roots: Vec<String> = cfg
        .plugin_roots
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    set_if_missing(plugins_obj, "paths", json!(roots));

    let skills_obj = ensure_obj(&mut disk, "skills");
    set_if_missing(skills_obj, "paths", json!([]));
    set_if_missing(skills_obj, "workspace", Value::Null);
    set_if_missing(skills_obj, "enforce_allowed_tools", json!(false));

    let panes_obj = ensure_obj(&mut disk, "panes");
    set_if_missing(panes_obj, "paths", json!([]));

    let windows_obj = ensure_obj(&mut disk, "windows");
    set_if_missing(windows_obj, "paths", json!([]));

    if !disk.contains_key("tools") || disk.get("tools").is_some_and(Value::is_object) {
        let tools_obj = ensure_obj(&mut disk, "tools");
        set_if_missing(tools_obj, "paths", json!([]));
        set_if_missing(tools_obj, "env_passthrough", json!([]));
    }

    let models_obj = ensure_obj(&mut disk, "models");
    set_if_missing(models_obj, "default", Value::Null);
    set_if_missing(models_obj, "fallbacks", json!([]));
    set_if_missing(models_obj, "cmd", Value::Null);
    set_if_missing(models_obj, "timeout_secs", Value::Null);
    set_if_missing(models_obj, "stream", Value::Null);
    set_if_missing(models_obj, "quota_dial", Value::Null);
    let policy_obj = ensure_obj(models_obj, "policy");
    set_if_missing(policy_obj, "allowed_providers", json!([]));
    set_if_missing(policy_obj, "blocked_providers", json!([]));
    set_if_missing(policy_obj, "require_https", json!(false));
    let retry_obj = ensure_obj(models_obj, "retry");
    set_if_missing(retry_obj, "max_retries_per_target", json!(0));
    set_if_missing(retry_obj, "retry_backoff_ms", json!(50));
    set_if_missing(retry_obj, "failover_on_429", json!(true));
    set_if_missing(retry_obj, "failover_on_5xx", json!(true));
    set_if_missing(retry_obj, "failover_on_4xx", json!(false));
    set_if_missing(retry_obj, "failover_on_transport_error", json!(true));
    ensure_obj(models_obj, "entries");

    let swarm_obj = ensure_obj(&mut disk, "swarm");
    set_if_missing(swarm_obj, "count", json!(3));

    ensure_obj(&mut disk, "agents");
    ensure_obj(&mut disk, "deploy");
    ensure_obj(&mut disk, "roles");

    disk
}

pub(crate) fn build_config_schema_with_plugins(plugin_schemas: &[(String, Value)]) -> Vec<Value> {
    let mut out = build_config_schema_core();
    let mut seen: std::collections::BTreeSet<String> = out
        .iter()
        .filter_map(|v| v.get("section").and_then(Value::as_str).map(str::to_string))
        .collect();
    for (plugin, schema) in plugin_schemas {
        let Some(mut obj) = schema.as_object().cloned() else {
            continue;
        };
        let sec = obj
            .get("section")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(plugin.as_str())
            .to_string();
        if !seen.insert(sec.clone()) {
            continue;
        }
        obj.entry("section").or_insert_with(|| json!(sec));
        obj.entry("plugin").or_insert_with(|| json!(plugin));
        out.push(Value::Object(obj));
    }
    out
}

fn build_config_schema_core() -> Vec<Value> {
    let mut out = vec![
        json!({
            "section": "store",
            "title": "[store]",
            "fields": [
                { "key": "path", "type": "string", "restart_required": true, "description": "Primary SQLite Store path" },
                { "key": "principal", "type": "string", "nullable": true, "default": Value::Null, "description": "Default store caller principal" },
                { "key": "role", "type": "string", "nullable": true, "default": Value::Null, "description": "Default store role" },
                { "key": "watch", "type": "boolean", "default": false, "description": "Enable store watcher" },
                { "key": "watch_targets", "type": "array", "default": [], "description": "Actor handles watched by store watcher" },
                { "key": "watch_kinds", "type": "array", "default": [], "description": "Node kinds watched by store watcher" },
                { "key": "watch_mentions", "type": "array", "default": [], "description": "Mention prefixes watched" },
                { "key": "since_seq", "type": "number", "nullable": true, "default": Value::Null, "description": "Starting event sequence cursor" },
                { "key": "exclude_self", "type": "boolean", "default": true, "description": "Exclude self-emitted events" },
            ],
        }),
        json!({
            "section": "stores",
            "title": "[[stores]]",
            "is_array": true,
            "fields": [],
        }),
    ];
    out.extend(ui_schema_sections());
    out.extend([
        json!({
            "section": "upgrade",
            "title": "[upgrade]",
            "fields": [
                { "key": "enabled", "type": "boolean", "default": true, "restart_required": true, "description": "Enable in-UI upgrade checks and apply" },
                { "key": "allow_remote", "type": "boolean", "default": false, "restart_required": true, "description": "Allow remote clients to trigger upgrades or server restarts" },
                { "key": "poll_secs", "type": "number", "default": 600, "restart_required": true, "description": "Background update check interval (secs)" },
                { "key": "check_cmd", "type": "array", "nullable": true, "default": Value::Null, "restart_required": true, "description": "Update-check command argv" },
                { "key": "apply_cmd", "type": "array", "nullable": true, "default": Value::Null, "restart_required": true, "description": "Update-apply command argv" },
            ],
        }),
        json!({
            "section": "plugins",
            "title": "[plugins]",
            "fields": [
                { "key": "paths", "type": "array", "default": [], "description": "Plugin discovery directories/manifests" },
            ],
        }),
        json!({
            "section": "skills",
            "title": "[skills]",
            "fields": [
                { "key": "paths", "type": "array", "default": [], "description": "Skill directories or manifest files" },
                { "key": "workspace", "type": "string", "nullable": true, "default": Value::Null, "description": "Workspace skills root" },
                { "key": "enforce_allowed_tools", "type": "boolean", "default": false, "description": "Restrict tools to active skill allowlist" },
            ],
        }),
        json!({
            "section": "panes",
            "title": "[panes]",
            "fields": [
                { "key": "paths", "type": "array", "default": [], "restart_required": true, "description": "Explicitly configured standalone pane directories or manifests" },
            ],
        }),
        json!({
            "section": "windows",
            "title": "[windows]",
            "fields": [
                { "key": "paths", "type": "array", "default": [], "restart_required": true, "description": "Explicitly configured standalone window (.tmux/.json) directories or manifests" },
            ],
        }),
        json!({
            "section": "tools",
            "title": "[tools]",
            "fields": [
                { "key": "paths", "type": "array", "default": [], "restart_required": true, "description": "Explicitly configured ToolConfig (.json/.toml) directories or manifests" },
                { "key": "env_passthrough", "type": "array", "default": [], "restart_required": true, "description": "Env var names passed through to scrubbed shell/drop-in tools" },
            ],
        }),
        json!({
            "section": "models",
            "title": "[models]",
            "fields": [
                { "key": "default", "type": "string", "nullable": true, "default": Value::Null, "description": "Default provider/model spec" },
                { "key": "fallbacks", "type": "array", "default": [], "description": "Fallback model specs" },
                { "key": "cmd", "type": "string", "nullable": true, "default": Value::Null, "description": "External model command adapter" },
                { "key": "timeout_secs", "type": "number", "nullable": true, "default": Value::Null, "description": "Model HTTP timeout (secs)" },
                { "key": "stream", "type": "boolean", "nullable": true, "default": Value::Null, "description": "Stream completions when supported" },
                { "key": "quota_dial", "type": "string", "nullable": true, "default": Value::Null, "description": "Quota dial signal source (unset = automatic, 'default' = cap proximity, or plugin dial source ID)" },
            ],
        }),
        json!({
            "section": "models.policy",
            "title": "[models.policy]",
            "fields": [
                { "key": "allowed_providers", "type": "array", "default": [], "description": "Allowlisted model providers" },
                { "key": "blocked_providers", "type": "array", "default": [], "description": "Blocklisted model providers" },
                { "key": "require_https", "type": "boolean", "default": false, "description": "Require HTTPS for remote endpoints" },
            ],
        }),
        json!({
            "section": "models.retry",
            "title": "[models.retry]",
            "fields": [
                { "key": "max_retries_per_target", "type": "number", "default": 0, "description": "Retries per provider target" },
                { "key": "retry_backoff_ms", "type": "number", "default": 50, "description": "Initial retry backoff (ms)" },
                { "key": "failover_on_429", "type": "boolean", "default": true, "description": "Fail over on HTTP 429" },
                { "key": "failover_on_5xx", "type": "boolean", "default": true, "description": "Fail over on HTTP 5xx" },
                { "key": "failover_on_4xx", "type": "boolean", "default": false, "description": "Fail over on HTTP 4xx" },
                { "key": "failover_on_transport_error", "type": "boolean", "default": true, "description": "Fail over on transport errors" },
            ],
        }),
        json!({
            "section": "models.entries",
            "title": "[models.entries]",
            "fields": [],
        }),
        json!({
            "section": "swarm",
            "title": "[swarm]",
            "fields": [
                { "key": "count", "type": "number", "default": 3, "description": "Default worker count" },
            ],
        }),
        json!({
            "section": "agents",
            "title": "[agents]",
            "fields": [],
        }),
        json!({
            "section": "deploy",
            "title": "[deploy]",
            "fields": [],
        }),
        json!({
            "section": "roles",
            "title": "[roles]",
            "fields": [],
        }),
    ]);
    out
}

fn validate_string_array(val: &Value, label: &str) -> Result<(), String> {
    if val.is_null() {
        return Ok(());
    }
    let arr = val
        .as_array()
        .ok_or_else(|| format!("{label} must be an array of strings"))?;
    for (idx, item) in arr.iter().enumerate() {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{label}[{idx}] must be a string"))?;
        if s.trim().is_empty() {
            return Err(format!("{label}[{idx}] must not be empty"));
        }
    }
    Ok(())
}

fn validate_store_entries(arr: &[Value], label: &str) -> Result<(), String> {
    for (idx, item) in arr.iter().enumerate() {
        let m = item
            .as_object()
            .ok_or_else(|| format!("{label}[{idx}] must be an object"))?;
        let alias = m.get("alias").and_then(Value::as_str).unwrap_or("");
        validate_identifier("alias", alias)
            .map_err(|e| format!("{label}[{idx}]: {e}"))?;
        if m.get("path")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err(format!("{label}[{idx}].path must be a non-empty string"));
        }
    }
    Ok(())
}

fn resolve_store_candidate(raw: &str) -> std::path::PathBuf {
    let trimmed = raw.trim();
    if impromptu_store::is_remote_store_target(trimmed)
        || impromptu_store::is_memory_target(trimmed)
    {
        return std::path::PathBuf::from(trimmed);
    }
    impromptu_core::config::resolve_path(trimmed)
        .unwrap_or_else(|| std::path::PathBuf::from(trimmed))
}

pub(crate) fn validate_combined_config_at(
    val: &Value,
    config_path: Option<&Path>,
) -> Result<(), String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "config root must be a table/object".to_string())?;

    if let Some(ui) = obj.get("ui") {
        validate_ui_settings_value(ui)?;
    }
    if let Some(store) = obj.get("store") {
        let st_obj = store
            .as_object()
            .ok_or_else(|| "[store] must be an object/table".to_string())?;
        if let Some(b) = st_obj.get("backend") {
            if !b.is_null() {
                let raw = b
                    .as_str()
                    .ok_or_else(|| "store.backend must be a string".to_string())?;
                impromptu_store::StoreBackendKind::parse(raw)?;
            }
        }
        if let Some(p) = st_obj.get("path") {
            if !p.is_null() && !p.is_string() {
                return Err("store.path must be a string".into());
            }
        }
        if let Some(att) = st_obj.get("attachments") {
            let arr = att
                .as_array()
                .ok_or_else(|| "store.attachments must be an array".to_string())?;
            validate_store_entries(arr, "store.attachments")?;
        }
    }
    if let Some(stores) = obj.get("stores") {
        if !stores.is_null() {
            if let Some(arr) = stores.as_array() {
                validate_store_entries(arr, "stores")?;
            } else if !stores.is_object() {
                return Err("[[stores]] must be an array of tables or object map".into());
            }
        }
    }
    if let Some(raw_auth_dir) = crate::settings::effective_config_auth_dir(obj.get("ui"), None) {
        let mut store_paths = Vec::new();
        if let Some(st_obj) = obj.get("store").and_then(Value::as_object) {
            if let Some(p) = st_obj.get("path").and_then(Value::as_str) {
                store_paths.push(resolve_store_candidate(p));
            }
            if let Some(arr) = st_obj.get("attachments").and_then(Value::as_array) {
                for item in arr {
                    if let Some(p) = item.get("path").and_then(Value::as_str) {
                        store_paths.push(resolve_store_candidate(p));
                    }
                }
            }
        }
        if let Some(arr) = obj.get("stores").and_then(Value::as_array) {
            for item in arr {
                if let Some(p) = item.get("path").and_then(Value::as_str) {
                    store_paths.push(resolve_store_candidate(p));
                }
            }
        } else if let Some(map) = obj.get("stores").and_then(Value::as_object) {
            for item in map.values() {
                if let Some(p) = item
                    .as_str()
                    .or_else(|| item.get("path").and_then(Value::as_str))
                {
                    store_paths.push(resolve_store_candidate(p));
                }
            }
        }
        crate::auth::validate_auth_dir_outside_stores(
            &raw_auth_dir,
            store_paths.iter().map(std::path::PathBuf::as_path),
        )?;
    }
    if let Some(upg) = obj.get("upgrade") {
        let upg_obj = upg
            .as_object()
            .ok_or_else(|| "[upgrade] must be an object/table".to_string())?;
        for key in ["enabled", "allow_remote"] {
            if let Some(v) = upg_obj.get(key) {
                if !v.is_null() && !v.is_boolean() {
                    return Err(format!("upgrade.{key} must be a boolean"));
                }
            }
        }
        if let Some(v) = upg_obj.get("poll_secs") {
            if !v.is_null() && !v.is_u64() {
                return Err("upgrade.poll_secs must be an integer >= 0".into());
            }
        }
        for key in ["check_cmd", "apply_cmd"] {
            if let Some(v) = upg_obj.get(key) {
                validate_string_array(v, &format!("upgrade.{key}"))?;
            }
        }
    }
    impromptu_core::config::reject_legacy_plugin_config_keys(obj, None)?;
    impromptu_core::plugin::validate_plugins_group_entries(obj, "agent")?;
    if let Some(plugins) = obj.get("plugins") {
        let p_obj = plugins
            .as_object()
            .ok_or_else(|| "[plugins] must be an object/table".to_string())?;
        if let Some(paths) = p_obj.get("paths") {
            validate_string_array(paths, "plugins.paths")?;
        }
        if let Some(dv) = p_obj
            .get("workbench")
            .and_then(Value::as_object)
            .and_then(|wb| wb.get("default_view"))
            .filter(|v| !v.is_null())
        {
            if !dv
                .as_str()
                .is_some_and(|s| s.is_empty() || crate::mvp_pages::is_valid_page_id(s))
            {
                return Err(
                    "plugins.workbench.default_view must be empty or match ^[a-z][a-z0-9_-]{0,31}$"
                        .into(),
                );
            }
        }
    }
    for sec in ["panes", "windows"] {
        if let Some(val) = obj.get(sec) {
            let s_obj = val
                .as_object()
                .ok_or_else(|| format!("[{sec}] must be an object/table"))?;
            if let Some(paths) = s_obj.get("paths") {
                validate_string_array(paths, &format!("{sec}.paths"))?;
            }
        }
    }
    if let Some(tools) = obj.get("tools") {
        if let Some(t_obj) = tools.as_object() {
            if let Some(paths) = t_obj.get("paths") {
                validate_string_array(paths, "tools.paths")?;
            }
            if let Some(pass) = t_obj.get("env_passthrough") {
                validate_string_array(pass, "tools.env_passthrough")?;
            }
        } else if !tools.is_array() && !tools.is_null() {
            return Err("[tools] must be an object/table or [[tools]] array".into());
        }
    }
    if let Some(skills) = obj.get("skills") {
        let s_obj = skills
            .as_object()
            .ok_or_else(|| "[skills] must be an object/table".to_string())?;
        if let Some(paths) = s_obj.get("paths") {
            validate_string_array(paths, "skills.paths")?;
        }
        if let Some(enf) = s_obj.get("enforce_allowed_tools") {
            if !enf.is_null() && !enf.is_boolean() {
                return Err("skills.enforce_allowed_tools must be a boolean".into());
            }
        }
    }
    if let Some(swarm) = obj.get("swarm") {
        let sw_obj = swarm
            .as_object()
            .ok_or_else(|| "[swarm] must be an object/table".to_string())?;
        if let Some(c) = sw_obj.get("count") {
            if !c.is_null() && c.as_u64().is_none_or(|n| n == 0) {
                return Err("swarm.count must be >= 1".into());
            }
        }
        if let Some(pools) = sw_obj.get("pools") {
            if !pools.is_null() && !pools.is_object() {
                return Err("[swarm.pools] must be a table/object".into());
            }
        }
    }
    for sec in ["agents", "deploy", "roles"] {
        if let Some(v) = obj.get(sec) {
            if !v.is_null() && !v.is_object() {
                return Err(format!("[{sec}] must be a table/object"));
            }
        }
    }
    let mut cat_root = Map::new();
    for sec in ["agents", "deploy", "roles"] {
        if let Some(m) = obj.get(sec).and_then(Value::as_object).filter(|m| !m.is_empty()) {
            cat_root.insert(sec.to_string(), Value::Object(m.clone()));
        }
    }
    if let Some(pools) = obj
        .get("swarm")
        .and_then(|s| s.get("pools"))
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        cat_root.insert("swarm".to_string(), json!({ "pools": pools }));
    }
    if !cat_root.is_empty() {
        let path = config_path.unwrap_or_else(|| Path::new("config.toml"));
        AgentCatalog::from_config_root(&Value::Object(cat_root), path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_schema_merges_plugin_sections_and_deduplicates_core() {
        let merged = build_config_schema_with_plugins(&[
            (
                "store".into(),
                json!({ "section": "store", "title": "Duplicate Core", "fields": [] }),
            ),
            (
                "acme".into(),
                json!({
                    "section": "acme",
                    "title": "Acme Plugin",
                    "fields": [{ "key": "mode", "type": "string" }]
                }),
            ),
        ]);
        let store_cnt = merged.iter().filter(|v| v["section"] == "store").count();
        assert_eq!(store_cnt, 1, "core section must not be duplicated");
        let acme = merged.iter().find(|v| v["section"] == "acme").expect("acme section merged");
        assert_eq!(acme["plugin"], "acme");
        let ui_sec = merged.iter().find(|v| v["section"] == "ui").expect("ui section");
        let ui_fields = ui_sec["fields"].as_array().unwrap();
        assert_eq!(ui_fields.iter().find(|f| f["key"] == "hot_reload").unwrap()["default"], json!(true));
        assert_eq!(ui_fields.iter().find(|f| f["key"] == "allow_restart").unwrap()["default"], json!(true));
        assert_eq!(ui_fields.iter().find(|f| f["key"] == "construction_mode").unwrap()["default"], json!(true));
        let upg_sec = merged.iter().find(|v| v["section"] == "upgrade").expect("upgrade section");
        let upg_fields = upg_sec["fields"].as_array().unwrap();
        assert_eq!(upg_fields.iter().find(|f| f["key"] == "enabled").unwrap()["default"], json!(true));
        assert_eq!(upg_fields.iter().find(|f| f["key"] == "allow_remote").unwrap()["default"], json!(false));
        assert!(merged.iter().any(|v| v["section"] == "agents"), "agents section present");
        assert!(merged.iter().any(|v| v["section"] == "deploy"), "deploy section present");
        assert!(merged.iter().any(|v| v["section"] == "roles"), "legacy roles section retained");
    }

    #[test]
    fn validate_combined_config_accepts_agents_deploy_and_legacy_roles_and_rejects_conflicts() {
        let valid = json!({
            "agents": {
                "cos": {
                    "trust_domain": "personal",
                    "config": { "model": "cos-model" }
                },
                "cos/workflow-auditor": {
                    "config": { "model": "auditor-model" }
                }
            },
            "deploy": {
                "cos": {
                    "type": "cos",
                    "lifecycle": "standing",
                    "max_concurrent": 1
                }
            },
            "roles": {
                "reviewer": { "model": "legacy-reviewer" }
            }
        });
        validate_combined_config_at(&valid, None).expect("valid canonical + disjoint legacy config");

        for (bad, needle) in [
            (json!({ "agents": "nope" }), "[agents] must be a table/object"),
            (json!({ "deploy": [] }), "[deploy] must be a table/object"),
            (json!({ "roles": 42 }), "[roles] must be a table/object"),
            (json!({ "swarm": { "pools": "bad" } }), "[swarm.pools] must be a table/object"),
            (
                json!({ "agents": { "cos": {} }, "roles": { "Cos": {} } }),
                "conflicting agent definition",
            ),
            (
                json!({
                    "agents": { "worker": {} },
                    "deploy": { "worker": { "type": "worker" } },
                    "swarm": { "pools": { "worker": { "lifecycle": "scoped" } } }
                }),
                "conflicting deployment definition",
            ),
            (
                json!({ "deploy": { "ghost": { "type": "missing-agent" } } }),
                "unknown agent type",
            ),
        ] {
            let err = validate_combined_config_at(&bad, None)
                .expect_err(&format!("expected error for {bad}"));
            assert!(err.contains(needle), "expected '{needle}' in '{err}'");
        }
    }
}

