//! External `plugin.toml` discovery, path confinement, Store bridge, and host traits for `ui`.

use crate::server::ActiveStore;
use crate::standalone_assets::{
    merge_roots, standalone_pane_candidates, standalone_theme_candidates,
    standalone_window_candidates,
};
use impromptu_core::plugin::{is_reserved_core_table, is_safe_iframe_url, is_valid_plugin_ident, Capability, CommandDescriptor, LayoutDescriptor, ObjectDescriptor, PluginSpec, PluginStoreBridge, TableAccessDecl, TableDecl, WidgetDecl, WidgetDescriptor, WidgetMode};
use impromptu_store::rpc::{
    StoreEnsureTablesParams, StoreOkResult, METHOD_STORE_ENSURE_TABLES, METHOD_STORE_TABLE_QUERY,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{lock_or_recover, Event};
use impromptu_core::plugin::{
    discover_config_and_root_plugins_tolerant, discover_config_root_and_builtin_plugins_tolerant,
    lookup_builtin_plugin, plugin_spec_from_manifest, plugin_spec_from_manifest_toml,
    PluginManifest, PluginPolicyConfig, PluginsConfig,
};
use impromptu_services::plugin_host::{DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginRunState, PluginRuntimeStatus};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_services::plugin_bridge::{
    emit_plugin_event, emit_plugin_status_event, ensure_plugin_tables, exec_store_table_rpc,
    extract_store_table_and_write, list_plugins, prune_retired_builtin_plugins,
    publish_plugin_descriptors, row_to_json, seed_plugins_into_store, set_plugin_enabled,
    table_decl_to_spec, PluginRecord, RowFormat,
};
use impromptu_store::{
    NodeQuery, RowData, SqlVal, Store, StoreRead, StoreReadResult, StoreRecord, TableQuery,
    TableSpec, VersionedRow,
};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::watch;

const MAX_PLUGIN_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const MAX_WIDGET_TABLE_ROWS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PluginWidgetView {
    pub id: String,
    pub plugin: String,
    pub kind: String,
    pub title: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html_payload_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub subscribes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PluginLayoutView {
    pub id: String,
    pub plugin: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PluginOmniboxObjectView {
    pub id: String,
    pub plugin: String,
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_title: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mention: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
}

pub(crate) fn seed_and_list_plugins(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
) -> Result<Vec<VersionedRow<PluginRecord>>, String> {
    seed_and_list_plugins_with_builtins(store, cfg_path, plugin_roots, &[])
}

pub(crate) fn seed_and_list_plugins_with_builtins(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_plugin_roots: &[PathBuf],
) -> Result<Vec<VersionedRow<PluginRecord>>, String> {
    let (records, _) = seed_and_list_plugins_with_builtins_and_issues(
        store,
        cfg_path,
        plugin_roots,
        builtin_plugin_roots,
    )?;
    Ok(records)
}

pub(crate) fn seed_and_list_plugins_with_builtins_and_issues(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_plugin_roots: &[PathBuf],
) -> Result<(Vec<VersionedRow<PluginRecord>>, Vec<impromptu_core::plugin::PluginDiscoveryIssue>), String> {
    let mut report = if builtin_plugin_roots.is_empty() {
        discover_config_and_root_plugins_tolerant(cfg_path, plugin_roots)
    } else {
        discover_config_root_and_builtin_plugins_tolerant(
            cfg_path,
            plugin_roots,
            builtin_plugin_roots,
        )
    };
    // Callers that omit `builtin_plugin_roots` (e.g. `discover_active_plugins` / hot-reload) still
    // receive config-enabled in-process builtins with an empty `root_dir`; preserve an existing
    // valid on-disk builtin path so `plugins` rows do not flip-flop between `""` and disk.
    if builtin_plugin_roots.is_empty()
        && report
            .plugins
            .iter()
            .any(|(spec, _, src)| src == "builtin" && spec.root_dir.as_os_str().is_empty())
    {
        let existing: BTreeMap<String, String> = list_plugins(store)?
            .into_iter()
            .filter(|r| r.source == "builtin" && manifest_path_exists(&r.path))
            .map(|r| (r.name.clone(), r.path.clone()))
            .collect();
        for (spec, _, src) in &mut report.plugins {
            if src == "builtin" && spec.root_dir.as_os_str().is_empty() {
                if let Some(prev_path) = existing.get(&spec.name) {
                    spec.root_dir = PathBuf::from(prev_path);
                }
            }
        }
    }
    let caller = impromptu_store::human_caller();
    seed_plugins_into_store(store, &caller, &report.plugins)?;
    prune_retired_builtin_plugins(store, &caller, &report.plugins, builtin_plugin_roots)?;
    let records = list_plugins(store)?;
    if let Err(err) = sync_plugin_channels_for_records(store, cfg_path, &records) {
        eprintln!("[ui/plugins] warning: sync_plugin_channels_for_records: {err}");
    }
    Ok((records, report.issues))
}

pub(crate) fn list_plugins_json_for_config_from_records(
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
) -> Result<Value, String> {
    let mut val = serde_json::to_value(records).map_err(|e| e.to_string())?;
    let root_obj = load_plugin_config_root(cfg_path).ok().flatten();
    let cfg_disabled =
        impromptu_core::plugin::collect_disabled_group_names(root_obj.as_ref(), "agent");
    let stack_sel = std::env::var(impromptu_core::stack::STACK_ENV_VAR)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let stack_entries = root_obj
        .as_ref()
        .and_then(|obj| {
            impromptu_core::stack::parse_stack_entries(
                &Value::Object(obj.clone()),
                cfg_path.and_then(Path::parent),
            )
            .ok()
        })
        .unwrap_or_default();
    let stack_prov = if !stack_entries.is_empty() {
        let active_entries = match stack_sel.as_deref() {
            Some(sel) => impromptu_core::stack::resolve_bootstrap_stack(
                Some(sel),
                None,
                cfg_path,
                &stack_entries,
            )?,
            None => stack_entries.clone(),
        };
        impromptu_core::stack::resolve_stack(&active_entries, &[])
            .ok()
            .map(|r| impromptu_core::plugin::discovery::stack_provenance_map(&r))
            .unwrap_or_default()
    } else if let Some(sel) = stack_sel.as_deref() {
        if sel.split(',').map(str::trim).any(|t| {
            t.starts_with('/') || t.starts_with('~') || t.starts_with('.') || t.contains('/')
        }) {
            let active_entries =
                impromptu_core::stack::resolve_bootstrap_stack(Some(sel), None, cfg_path, &[])?;
            impromptu_core::stack::resolve_stack(&active_entries, &[])
                .ok()
                .map(|r| impromptu_core::plugin::discovery::stack_provenance_map(&r))
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        }
    } else {
        BTreeMap::new()
    };
    if let Value::Array(ref mut items) = val {
        for item in items {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            let name_opt = obj.get("name").and_then(Value::as_str).map(str::to_string);
            let is_cfg_disabled = name_opt.as_deref().is_some_and(|n| {
                is_plugin_entry_config_disabled(
                    n,
                    obj.get("path").and_then(Value::as_str),
                    obj.get("source").and_then(Value::as_str),
                    cfg_path,
                    root_obj.as_ref(),
                    &cfg_disabled,
                )
            });
            obj.insert("config_disabled".into(), json!(is_cfg_disabled));
            if is_cfg_disabled {
                obj.insert("enabled".into(), json!(false));
            }
            if let Some(prov) = name_opt.as_deref().and_then(|n| stack_prov.get(n)) {
                obj.insert("winning_label".into(), json!(prov.winning_label));
                obj.insert("shadowed_labels".into(), json!(prov.shadowed_labels));
                obj.insert("cmd_overridden".into(), json!(prov.cmd_overridden));
                if let Some(ref rev) = prov.base_rev {
                    obj.insert("base_rev".into(), json!(rev));
                }
            }
        }
    }
    if stack_sel.is_some() {
        filter_plugins_json_by_stack(&mut val, cfg_path, stack_sel.as_deref())?;
    }
    Ok(val)
}

/// Filters a serialized `/api/plugins` array to units visible under a stack label or path selector,
/// re-resolving the filtered stack so shadowed lower-layer plugins keep their lower-layer provenance.
/// No-op when the config has no `[[stack]]` entries and `stack_selector` is not a path token.
pub(crate) fn filter_plugins_json_by_stack(
    plugins: &mut Value,
    cfg_path: Option<&Path>,
    stack_selector: Option<&str>,
) -> Result<(), String> {
    let Some(sel) = stack_selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let root_obj = load_plugin_config_root(cfg_path)?.unwrap_or_default();
    let entries = impromptu_core::stack::parse_stack_entries(
        &Value::Object(root_obj),
        cfg_path.and_then(Path::parent),
    )?;
    let is_path_sel = sel.split(',').map(str::trim).any(|t| {
        t.starts_with('/') || t.starts_with('~') || t.starts_with('.') || t.contains('/')
    });
    if entries.is_empty() && !is_path_sel {
        return Ok(());
    }
    let full_names: BTreeSet<String> = if entries.is_empty() {
        BTreeSet::new()
    } else {
        impromptu_core::stack::resolve_stack(&entries, &[])?
            .plugins
            .into_keys()
            .collect()
    };
    let filtered_entries =
        impromptu_core::stack::resolve_bootstrap_stack(Some(sel), None, cfg_path, &entries)?;
    let filtered_resolved = impromptu_core::stack::resolve_stack(&filtered_entries, &[])?;
    let filtered_prov = impromptu_core::plugin::discovery::stack_provenance_map(&filtered_resolved);
    if let Value::Array(ref mut items) = plugins {
        items.retain_mut(|item| {
            let Some(name) = item.get("name").and_then(Value::as_str).map(str::to_string) else {
                return true;
            };
            if let Some(prov) = filtered_prov.get(&name) {
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("winning_label".into(), json!(prov.winning_label));
                    obj.insert("shadowed_labels".into(), json!(prov.shadowed_labels));
                    obj.insert("cmd_overridden".into(), json!(prov.cmd_overridden));
                    match prov.base_rev {
                        Some(ref rev) => {
                            obj.insert("base_rev".into(), json!(rev));
                        }
                        None => {
                            obj.remove("base_rev");
                        }
                    }
                }
                return true;
            }
            // Drop plugins that only exist in excluded higher layers; keep unrelated legacy rows.
            !full_names.contains(&name)
        });
    }
    Ok(())
}

pub(crate) fn runtime_status_json(
    name: &str,
    source: &str,
    enabled: bool,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    lock_held: bool,
) -> (Value, bool) {
    if let Some(st) = statuses.get(name) {
        let running = enabled && st.state == PluginRunState::Running;
        return (json!(st), running);
    }
    let builtin_active = source == "builtin" && enabled;
    let val = json!({
        "name": name,
        "state": if builtin_active { "running" } else { "stopped" },
        "restarts": 0,
        "spec_hash": 0,
        "lock_held": lock_held,
    });
    (val, builtin_active)
}

pub(crate) fn merge_plugin_statuses(
    plugins: Value,
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    lock_held: bool,
) -> Value {
    let Value::Array(mut items) = plugins else {
        return plugins;
    };
    for item in &mut items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        let source = obj.get("source").and_then(Value::as_str).unwrap_or("");
        let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        let (rt, _) = runtime_status_json(&name, source, enabled, statuses, lock_held);
        obj.insert("runtime".into(), rt);
    }
    Value::Array(items)
}

pub(crate) fn load_plugin_config_root(
    cfg_path: Option<&Path>,
) -> Result<Option<serde_json::Map<String, Value>>, String> {
    let Some(path) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(None);
    };
    let root = impromptu_core::config::load_config_json(path)?;
    Ok(root.as_object().cloned())
}

pub(crate) fn config_disabled_plugin_names(
    cfg_path: Option<&Path>,
) -> Result<BTreeSet<String>, String> {
    let root = load_plugin_config_root(cfg_path)?;
    Ok(impromptu_core::plugin::collect_disabled_group_names(
        root.as_ref(),
        "agent",
    ))
}

/// Returns the embedded `plugin.toml` for a registered in-process builtin plugin, if any.
pub(crate) fn builtin_manifest_toml(name: &str) -> Option<&'static str> {
    lookup_builtin_plugin(name).and_then(|entry| entry.manifest_toml)
}

fn manifest_path_exists(raw_path: &str) -> bool {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let p = Path::new(trimmed);
    if p.is_dir() {
        p.join("plugin.toml").is_file()
    } else {
        p.is_file()
    }
}

fn resolve_builtin_policy(
    cfg_path: Option<&Path>,
    name: &str,
) -> Result<PluginPolicyConfig, String> {
    let default_policy = || PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let Some(cfg) = impromptu_core::config::resolve_config_path(cfg_path).filter(|p| p.exists())
    else {
        return Ok(default_policy());
    };
    let root_val = impromptu_core::config::load_config_json(&cfg)?;
    if let Some(root_obj) = root_val.as_object() {
        impromptu_core::config::reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
    }
    let section: PluginsConfig =
        impromptu_core::config::try_load_config_section(&cfg, "plugins")?;
    Ok(section.parse_policies()?.remove(name).unwrap_or_else(default_policy))
}

/// Loads a [`PluginSpec`] for a `plugins` registry entry, resolving empty-path `builtin` records
/// from the in-process builtin registry instead of probing `""` on disk.
pub(crate) fn load_spec_for_entry(
    name: &str,
    raw_path: &str,
    source: &str,
    cfg_path: Option<&Path>,
) -> Result<PluginSpec, String> {
    let default_grant = source == "builtin";
    if raw_path.trim().is_empty() && default_grant {
        let Some(manifest_toml) = builtin_manifest_toml(name) else {
            return Err(format!(
                "builtin plugin '{name}' has empty path and no registered in-process manifest"
            ));
        };
        let policy = resolve_builtin_policy(cfg_path, name)?;
        return plugin_spec_from_manifest_toml(name, manifest_toml, PathBuf::new(), &policy);
    }
    impromptu_core::plugin::load_spec_from_path_with_default_grant(
        Path::new(raw_path),
        cfg_path,
        default_grant,
    )
}

const MAX_MANIFEST_ENABLE_CACHE_ENTRIES: usize = 256;

type ManifestFileStamp = (
    crate::services::PathMetaStamp,
    Option<crate::services::PathMetaStamp>,
);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ManifestEnableKey {
    Builtin(String),
    File(PathBuf),
}

#[derive(Clone)]
struct CachedManifestEnable {
    stamp: Option<ManifestFileStamp>,
    spec: Option<Arc<PluginSpec>>,
}

static MANIFEST_ENABLE_CACHE: OnceLock<Mutex<HashMap<ManifestEnableKey, CachedManifestEnable>>> =
    OnceLock::new();

#[cfg(test)]
static MANIFEST_ENABLE_PARSES: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
#[cfg(test)]
static MANIFEST_ENABLE_CLEARS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn manifest_enable_cache() -> &'static Mutex<HashMap<ManifestEnableKey, CachedManifestEnable>> {
    MANIFEST_ENABLE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn clear_manifest_enable_cache() {
    lock_or_recover(manifest_enable_cache()).clear();
    #[cfg(test)]
    MANIFEST_ENABLE_CLEARS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn manifest_enable_parses_for(path: &Path) -> u64 {
    let map = MANIFEST_ENABLE_PARSES.get_or_init(|| Mutex::new(HashMap::new()));
    lock_or_recover(map).get(path).copied().unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn manifest_enable_clears() -> u64 {
    MANIFEST_ENABLE_CLEARS.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn manifest_path_for_entry(raw_path: &str) -> Option<(PathBuf, PathBuf)> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml") && !p.is_dir() {
        let dir = p.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        Some((dir, p.to_path_buf()))
    } else {
        Some((p.to_path_buf(), p.join("plugin.toml")))
    }
}

fn manifest_file_stamp(path: &Path) -> Option<ManifestFileStamp> {
    let ls = crate::services::path_lstat_stamp(path)?;
    let target = if ls.is_symlink() {
        std::fs::metadata(path).ok().map(|m| crate::services::PathMetaStamp::from_metadata(&m))
    } else {
        None
    };
    Some((ls, target))
}

fn normalize_enable_spec(mut spec: PluginSpec) -> Arc<PluginSpec> {
    // `default_enabled = false` in `plugin.toml` only seeds the initial Store record
    // state (still toggleable via `/api/plugins/<name>/toggle`); here we test whether
    // operator `config.toml` itself disables the plugin.
    if spec.default_enabled == Some(false) {
        spec.default_enabled = Some(true);
        if spec.groups.is_empty() {
            spec.group_configs.remove(&spec.name);
        }
    }
    Arc::new(spec)
}

fn store_manifest_enable(
    key: ManifestEnableKey,
    stamp: Option<ManifestFileStamp>,
    spec: Option<Arc<PluginSpec>>,
) {
    let mut cache = lock_or_recover(manifest_enable_cache());
    if !cache.contains_key(&key) && cache.len() >= MAX_MANIFEST_ENABLE_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, CachedManifestEnable { stamp, spec });
}

/// Loads a `PluginSpec` solely for `is_spec_enabled_in_config` without re-reading `config.toml`
/// or walking colocated asset directories (`scan_colocated = false`), cached by `PathMetaStamp`.
fn load_cached_enable_spec(name: &str, raw_path: &str, src: &str) -> Option<Arc<PluginSpec>> {
    if raw_path.is_empty() {
        if src != "builtin" {
            return None;
        }
        let manifest_toml = builtin_manifest_toml(name)?;
        let key = ManifestEnableKey::Builtin(name.to_string());
        if let Some(hit) = lock_or_recover(manifest_enable_cache()).get(&key) {
            return hit.spec.clone();
        }
        let spec = plugin_spec_from_manifest_toml(
            name,
            manifest_toml,
            PathBuf::new(),
            &PluginPolicyConfig::default(),
        )
        .ok()
        .map(normalize_enable_spec);
        store_manifest_enable(key, None, spec.clone());
        return spec;
    }

    let (root_dir, manifest_path) = manifest_path_for_entry(raw_path)?;
    // Capture metadata before reading so a concurrent edit invalidates on the next lookup.
    let stamp = manifest_file_stamp(&manifest_path)?;
    let key = ManifestEnableKey::File(manifest_path.clone());
    if let Some(hit) = lock_or_recover(manifest_enable_cache()).get(&key) {
        if hit.stamp == Some(stamp) {
            return hit.spec.clone();
        }
    }
    #[cfg(test)]
    {
        let map = MANIFEST_ENABLE_PARSES.get_or_init(|| Mutex::new(HashMap::new()));
        *lock_or_recover(map).entry(manifest_path.clone()).or_insert(0) += 1;
    }
    let spec = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|raw| impromptu_core::config::parse_toml_str::<PluginManifest>(&raw).ok())
        .and_then(|manifest| {
            let dir_name = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin");
            let raw_name = manifest.name.as_deref().unwrap_or(dir_name).to_string();
            plugin_spec_from_manifest(
                &raw_name,
                manifest,
                root_dir,
                &PluginPolicyConfig::default(),
            )
            .ok()
        })
        .map(normalize_enable_spec);
    store_manifest_enable(key, Some(stamp), spec.clone());
    spec
}

/// Evaluates whether a plugin binary entry as a whole is disabled in `config.toml`.
///
/// For unsplit plugins this mirrors `collect_disabled_group_names`; for multi-group (`[[groups]]`)
/// plugins, disabling only the primary group `[plugins.<primary>].enabled = false` while a sibling
/// group in the same binary remains enabled returns `false` so the subprocess stays running and
/// receives live `config/reload` (`group_configs`), whereas `[plugins.<name>].enabled = false`
/// (with no explicit group enable override) or disabling all groups in scope returns `true`.
pub(crate) fn is_plugin_entry_config_disabled(
    name: &str,
    path: Option<&str>,
    source: Option<&str>,
    _cfg_path: Option<&Path>,
    root_obj: Option<&serde_json::Map<String, Value>>,
    cfg_disabled: &BTreeSet<String>,
) -> bool {
    let Some(root) = root_obj else {
        return false;
    };
    let raw_path = path.map(str::trim).unwrap_or("");
    let src = source.unwrap_or("");
    if let Some(spec) = load_cached_enable_spec(name, raw_path, src) {
        return !impromptu_core::plugin::is_spec_enabled_in_config(&spec, Some(root), None, None);
    }
    cfg_disabled.contains(name)
}

pub(crate) fn is_plugin_record_config_disabled(
    rec: &PluginRecord,
    cfg_path: Option<&Path>,
    root_obj: Option<&serde_json::Map<String, Value>>,
    cfg_disabled: &BTreeSet<String>,
) -> bool {
    is_plugin_entry_config_disabled(
        &rec.name,
        Some(&rec.path),
        Some(&rec.source),
        cfg_path,
        root_obj,
        cfg_disabled,
    )
}

fn collect_disabled_names<'a>(
    entries: impl IntoIterator<Item = (&'a str, Option<&'a str>, Option<&'a str>, bool, bool)>,
    cfg_path: Option<&Path>,
    root_obj: Option<&serde_json::Map<String, Value>>,
) -> BTreeSet<String> {
    let cfg_disabled =
        impromptu_core::plugin::collect_disabled_group_names(root_obj, "agent");
    let mut out = BTreeSet::new();
    let mut known = BTreeSet::new();
    for (name, path, source, enabled, removed) in entries {
        known.insert(name.to_string());
        if !enabled
            || removed
            || is_plugin_entry_config_disabled(name, path, source, cfg_path, root_obj, &cfg_disabled)
        {
            out.insert(name.to_string());
        }
    }
    for name in cfg_disabled {
        if !known.contains(&name) {
            out.insert(name);
        }
    }
    out
}

/// Validation stamp captured alongside [`disabled_plugin_names_with_stamp`] so read caches can
/// detect `silent: true` `plugins` table writes and `plugin.toml` edits without re-parsing TOML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DisabledPluginsStamp {
    pub(crate) table_present: bool,
    pub(crate) rows_hash: u64,
    pub(crate) manifest_paths: Vec<PathBuf>,
    pub(crate) manifest_stamp: u64,
}

fn plugin_row_text<'a>(row: &'a RowData, col: &str) -> &'a str {
    match row.columns.get(col) {
        Some(SqlVal::Text(s)) => s.as_str(),
        _ => "",
    }
}

fn plugin_row_bool(row: &RowData, col: &str) -> Option<bool> {
    match row.columns.get(col) {
        Some(SqlVal::Bool(b)) => Some(*b),
        Some(SqlVal::Int(i)) => Some(*i != 0),
        _ => None,
    }
}

type PluginEnableRow<'a> = (&'a str, &'a str, &'a str, Option<bool>, Option<bool>);

/// Order-independent hash of the `plugins` columns governing enablement, normalizing SQLite
/// introspected `Int(0/1)` booleans to match schema-typed `Bool` reads.
pub(crate) fn hash_plugin_table_rows(rows: &[RowData]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut items: Vec<PluginEnableRow<'_>> = rows
        .iter()
        .map(|r| {
            (
                plugin_row_text(r, "name"),
                plugin_row_text(r, "path"),
                plugin_row_text(r, "source"),
                plugin_row_bool(r, "enabled"),
                plugin_row_bool(r, "removed"),
            )
        })
        .collect();
    items.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    items.hash(&mut h);
    h.finish()
}

fn try_read_plugins_table_rows(store: &Store) -> Result<(bool, Vec<RowData>), String> {
    let spec = TableSpec::from(&PluginRecord::SCHEMA);
    let req = StoreRead::TableQuery {
        table: PluginRecord::SCHEMA.name.to_string(),
        query: TableQuery::new(),
    };
    match store.try_read_table_spec(&spec, req)? {
        Some(StoreReadResult::TableRows(rows)) => Ok((true, rows)),
        None => Ok((false, Vec::new())),
        Some(_) => Err(format!(
            "unexpected read result for table '{}'",
            PluginRecord::SCHEMA.name
        )),
    }
}

pub(crate) fn read_plugins_table_stamp(store: &Store) -> Result<(bool, u64), String> {
    let (present, rows) = try_read_plugins_table_rows(store)?;
    Ok((present, hash_plugin_table_rows(&rows)))
}

fn decode_plugin_records(raw_rows: &[RowData]) -> Result<Vec<VersionedRow<PluginRecord>>, String> {
    raw_rows
        .iter()
        .map(|row| {
            Ok(VersionedRow {
                record: PluginRecord::from_row(row)?,
                version: row.version.unwrap_or(0),
                updated_at: row.updated_at.unwrap_or(0),
            })
        })
        .collect()
}

fn collect_disabled_from_records(
    rows: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    root_obj: Option<&serde_json::Map<String, Value>>,
) -> BTreeSet<String> {
    let entries = rows.iter().map(|r| {
        (
            r.name.as_str(),
            Some(r.path.as_str()),
            Some(r.source.as_str()),
            r.enabled,
            r.removed,
        )
    });
    collect_disabled_names(entries, cfg_path, root_obj)
}

pub(crate) fn disabled_plugin_names(
    store: &Store,
    cfg_path: Option<&Path>,
) -> Result<BTreeSet<String>, String> {
    let (_, raw_rows) = try_read_plugins_table_rows(store)?;
    let rows = decode_plugin_records(&raw_rows)?;
    disabled_plugin_names_from_records(&rows, cfg_path)
}

pub(crate) fn disabled_plugin_names_with_stamp(
    store: &Store,
    cfg_path: Option<&Path>,
) -> Result<(BTreeSet<String>, DisabledPluginsStamp), String> {
    let (table_present, raw_rows) = try_read_plugins_table_rows(store)?;
    let rows_hash = hash_plugin_table_rows(&raw_rows);
    let rows = decode_plugin_records(&raw_rows)?;
    let root_obj = load_plugin_config_root(cfg_path)?;
    let manifest_paths: Vec<PathBuf> = if root_obj.is_some() {
        rows.iter()
            .filter(|r| r.enabled && !r.removed)
            .filter_map(|r| manifest_path_for_entry(&r.path).map(|(_, mp)| mp))
            .collect()
    } else {
        Vec::new()
    };
    let manifest_stamp = if manifest_paths.is_empty() {
        0
    } else {
        crate::services::hash_plugin_registry_paths(&manifest_paths)
    };
    let disabled = collect_disabled_from_records(&rows, cfg_path, root_obj.as_ref());
    Ok((
        disabled,
        DisabledPluginsStamp {
            table_present,
            rows_hash,
            manifest_paths,
            manifest_stamp,
        },
    ))
}

pub(crate) fn disabled_plugin_names_or_warn_with_stamp(
    store: &Store,
    cfg_path: Option<&Path>,
) -> (BTreeSet<String>, Option<DisabledPluginsStamp>) {
    match disabled_plugin_names_with_stamp(store, cfg_path) {
        Ok((set, stamp)) => (set, Some(stamp)),
        Err(err) => {
            eprintln!("[ui/plugins] warning: failed to resolve disabled plugins: {err}");
            (BTreeSet::new(), None)
        }
    }
}

pub(crate) fn try_read_plugin_records(store: &Store) -> Result<Vec<VersionedRow<PluginRecord>>, String> {
    let (_, raw_rows) = try_read_plugins_table_rows(store)?;
    decode_plugin_records(&raw_rows)
}

pub(crate) fn disabled_plugin_names_from_records_with_overlay(
    rows: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
    user_overlay: Option<&Path>,
) -> Result<BTreeSet<String>, String> {
    let root_obj =
        impromptu_services::plugin_setup::load_merged_config_root(cfg_path, user_overlay)?;
    Ok(collect_disabled_from_records(rows, cfg_path, root_obj.as_ref()))
}

pub(crate) fn disabled_plugin_names_from_records(
    rows: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
) -> Result<BTreeSet<String>, String> {
    let root_obj = load_plugin_config_root(cfg_path)?;
    Ok(collect_disabled_from_records(rows, cfg_path, root_obj.as_ref()))
}

pub(crate) fn disabled_plugin_names_or_warn(
    store: &Store,
    cfg_path: Option<&Path>,
) -> BTreeSet<String> {
    match disabled_plugin_names(store, cfg_path) {
        Ok(set) => set,
        Err(err) => {
            eprintln!("[ui/plugins] warning: failed to resolve disabled plugins: {err}");
            BTreeSet::new()
        }
    }
}

fn load_active_specs_with_errors(
    records: Vec<VersionedRow<PluginRecord>>,
    cfg_path: Option<&Path>,
    root_obj: Option<&serde_json::Map<String, Value>>,
) -> (Vec<PluginSpec>, Vec<String>) {
    let mut specs = Vec::new();
    let mut errors = Vec::new();
    let mut seen = BTreeSet::new();
    for r in records {
        if !r.enabled || r.removed {
            continue;
        }
        match load_spec_for_entry(&r.name, &r.path, &r.source, cfg_path) {
            Ok(mut spec) => {
                if spec.default_enabled == Some(false) {
                    spec.default_enabled = Some(true);
                    if spec.groups.is_empty() {
                        spec.group_configs.remove(&spec.name);
                    }
                }
                if let Ok(gc) = impromptu_core::plugin::resolve_spec_group_configs(
                    &spec,
                    root_obj,
                    None,
                    None,
                    &BTreeMap::new(),
                ) {
                    spec.group_configs = gc;
                }
                if !impromptu_core::plugin::is_spec_enabled_in_config(&spec, root_obj, None, None) {
                    continue;
                }
                if spec.groups.is_empty() {
                    if let Some(entry) = spec.group_configs.get_mut(&spec.name) {
                        entry.enabled = true;
                    }
                }
                if seen.insert(spec.name.clone()) {
                    specs.push(spec);
                }
            }
            Err(e) => {
                errors.push(format!(
                    "[ui] failed to load plugin spec '{}' ({}): {e}",
                    r.name, r.path
                ));
            }
        }
    }
    (specs, errors)
}

fn load_active_specs_for_records(
    records: Vec<VersionedRow<PluginRecord>>,
    cfg_path: Option<&Path>,
    root_obj: Option<&serde_json::Map<String, Value>>,
) -> Vec<PluginSpec> {
    let (specs, errors) = load_active_specs_with_errors(records, cfg_path, root_obj);
    for err in errors {
        eprintln!("{err}");
    }
    specs
}

pub(crate) fn build_exec_plugins_from_records(
    records: &[VersionedRow<PluginRecord>],
    cfg_path: Option<&Path>,
) -> Result<ExecPlugins, String> {
    let root_obj = load_plugin_config_root(cfg_path)?;
    let specs = load_active_specs_for_records(records.to_vec(), cfg_path, root_obj.as_ref());
    Ok(ExecPlugins::from_specs(specs))
}

pub(crate) fn discover_active_plugins(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
) -> Result<ExecPlugins, String> {
    discover_active_plugins_with_builtins(store, cfg_path, plugin_roots, &[])
}

pub(crate) fn discover_active_plugins_with_builtins(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_plugin_roots: &[PathBuf],
) -> Result<ExecPlugins, String> {
    let records = seed_and_list_plugins_with_builtins(
        store,
        cfg_path,
        plugin_roots,
        builtin_plugin_roots,
    )?;
    build_exec_plugins_from_records(&records, cfg_path)
}

#[derive(Debug, Clone)]
struct DeclaredPluginChannel {
    id: String,
    label: String,
    description: String,
    group: Option<String>,
    visibility_key: String,
    enabled_key: String,
    default_visible: bool,
    route_about_tags: Vec<String>,
    order: i64,
}

fn parse_declared_plugin_channels(spec: &PluginSpec) -> Vec<DeclaredPluginChannel> {
    let Some(schema) = spec.config_schema.as_ref().and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(arr) = schema.get("x-channels").and_then(Value::as_array) else {
        return Vec::new();
    };
    let plugin_slug = spec.name.trim().to_ascii_lowercase();
    let expected_id = format!("{}{plugin_slug}", impromptu_swarm::PLUGIN_CHANNEL_PREFIX);
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(raw_id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        let id = raw_id.trim().to_ascii_lowercase();
        // Each plugin may only contribute its own reserved `imp::<plugin>` channel namespace.
        if id != expected_id || !impromptu_swarm::is_valid_plugin_channel_name(&id) {
            continue;
        }
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_string();
        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let group = obj
            .get("group")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let visibility_key = obj
            .get("visibility_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("show_in_chat")
            .to_string();
        let enabled_key = obj
            .get("enabled_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("enabled")
            .to_string();
        let default_visible =
            obj.get("default_visible").and_then(Value::as_bool).unwrap_or(true);
        let mut route_about_tags = Vec::new();
        if let Some(tags) = obj.get("route_about_tags").and_then(Value::as_array) {
            for t in tags {
                if let Some(raw) = t.as_str() {
                    if let Ok(norm) = impromptu_store::backend::normalize_tag(raw) {
                        if !route_about_tags.contains(&norm) {
                            route_about_tags.push(norm);
                        }
                    }
                }
            }
        }
        let order = obj.get("order").and_then(Value::as_i64).unwrap_or(100);
        out.push(DeclaredPluginChannel {
            id,
            label,
            description,
            group,
            visibility_key,
            enabled_key,
            default_visible,
            route_about_tags,
            order,
        });
    }
    out
}

fn lookup_dotted_section<'a>(
    root: Option<&'a Map<String, Value>>,
    section: &str,
) -> Option<&'a Map<String, Value>> {
    let mut cur = root?;
    for seg in section.split('.').map(str::trim).filter(|s| !s.is_empty()) {
        cur = cur.get(seg)?.as_object()?;
    }
    Some(cur)
}

fn read_strict_bool(map: Option<&Map<String, Value>>, key: &str) -> Result<Option<bool>, ()> {
    let Some(val) = map.and_then(|m| m.get(key)) else {
        return Ok(None);
    };
    val.as_bool().map(Some).ok_or(())
}

/// Idempotently projects declarative `[[config_schema."x-channels"]]` plugin channel declarations
/// into Store `channel:imp::<plugin>` nodes so both `/api/channels`, `/api/feed`, and reactive UI
/// widgets observe live `enabled` / `show_in_chat` changes over SSE with zero page reload.
pub(crate) fn sync_plugin_channels_to_store(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_plugin_roots: &[PathBuf],
) -> Result<(), String> {
    let _ = seed_and_list_plugins_with_builtins(store, cfg_path, plugin_roots, builtin_plugin_roots)?;
    Ok(())
}

pub(crate) fn sync_plugin_channels_for_records(
    store: &Store,
    cfg_path: Option<&Path>,
    records: &[VersionedRow<PluginRecord>],
) -> Result<(), String> {
    let root_obj = load_plugin_config_root(cfg_path)?;
    let caller = impromptu_store::human_caller();
    let mut desired: BTreeMap<String, (Vec<String>, Value)> = BTreeMap::new();
    let mut unreadable_plugins: BTreeSet<String> = BTreeSet::new();

    for rec in records {
        if rec.removed {
            continue;
        }
        let Ok(spec) = load_spec_for_entry(&rec.name, &rec.path, &rec.source, cfg_path) else {
            unreadable_plugins.insert(rec.name.trim().to_ascii_lowercase());
            continue;
        };
        let decls = parse_declared_plugin_channels(&spec);
        if decls.is_empty() {
            continue;
        }
        let section_name = spec
            .config_schema
            .as_ref()
            .and_then(|s| s.get("x-section"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&spec.name);
        let section_obj = lookup_dotted_section(root_obj.as_ref(), section_name);
        let plugins_entry = root_obj
            .as_ref()
            .and_then(|r| r.get("plugins"))
            .and_then(Value::as_object)
            .and_then(|p| p.get(&spec.name))
            .and_then(Value::as_object);
        let spec_cfg_enabled =
            impromptu_core::plugin::is_spec_enabled_in_config(&spec, root_obj.as_ref(), None, None);
        let plugin_slug = spec.name.trim().to_ascii_lowercase();

        for decl in decls {
            let mut enabled = rec.enabled && spec_cfg_enabled;
            match read_strict_bool(plugins_entry, "enabled") {
                Ok(Some(false)) | Err(()) => enabled = false,
                Ok(Some(true) | None) => {}
            }
            match read_strict_bool(section_obj, &decl.enabled_key) {
                Ok(Some(false)) | Err(()) => enabled = false,
                Ok(Some(true) | None) => {}
            }
            let group_entry = if let Some(ref gname) = decl.group {
                let (g_scope, g_default) = spec
                    .groups
                    .iter()
                    .find(|g| g.name == *gname)
                    .map(|g| {
                        (
                            g.scope.as_deref().unwrap_or_else(|| spec.effective_scope()),
                            g.is_default_enabled(),
                        )
                    })
                    .unwrap_or(("store", true));
                match impromptu_core::plugin::resolve_named_plugin_group(
                    root_obj.as_ref(),
                    g_scope,
                    gname,
                    g_default,
                    None,
                    None,
                ) {
                    Ok(entry) => {
                        if !entry.enabled {
                            enabled = false;
                        }
                        Some(entry)
                    }
                    Err(_) => {
                        enabled = false;
                        None
                    }
                }
            } else {
                None
            };
            let group_cfg_obj = group_entry.as_ref().and_then(|e| e.config.as_object());
            match read_strict_bool(group_cfg_obj, &decl.enabled_key) {
                Ok(Some(false)) | Err(()) => enabled = false,
                Ok(Some(true) | None) => {}
            }
            // Fail closed on non-boolean visibility settings; group config overrides plugin/section.
            let show_in_chat = match (
                read_strict_bool(section_obj, &decl.visibility_key),
                read_strict_bool(plugins_entry, &decl.visibility_key),
                read_strict_bool(group_cfg_obj, &decl.visibility_key),
            ) {
                (Err(()), _, _) | (_, Err(()), _) | (_, _, Err(())) => false,
                (_, _, Ok(Some(b))) => b,
                (_, Ok(Some(b)), Ok(None)) => b,
                (Ok(Some(b)), Ok(None), Ok(None)) => b,
                (Ok(None), Ok(None), Ok(None)) => decl.default_visible,
            };
            let node_id = format!("channel:{}", decl.id);
            let tags = impromptu_store::backend::normalize_tags([
                "channel".to_string(),
                impromptu_swarm::TAG_PLUGIN_CHANNEL.to_string(),
                format!("plugin:{plugin_slug}"),
                node_id.clone(),
            ])?;
            let body = json!({
                "name": decl.id,
                "label": decl.label,
                "description": decl.description,
                "plugin": plugin_slug,
                "kind": "agent",
                "source": "plugin",
                "enabled": enabled,
                "show_in_chat": show_in_chat,
                "visible": enabled && show_in_chat,
                "route_about_tags": decl.route_about_tags,
                "order": decl.order,
            });
            desired.insert(node_id, (tags, body));
        }
    }

    for (node_id, (want_tags, want_body)) in &desired {
        let existing = store.node_get(node_id)?;
        if let Some(ref n) = existing {
            if !n.deleted && &n.tags == want_tags && &n.body == want_body {
                continue;
            }
        }
        let expected = existing.as_ref().map_or(0, |n| n.version);
        let owner = existing
            .as_ref()
            .filter(|n| !n.deleted && !n.owner.trim().is_empty())
            .map(|n| {
                if impromptu_store::is_store_principal(&n.owner) {
                    impromptu_store::OMITTED_ACTOR.to_string()
                } else {
                    n.owner.clone()
                }
            })
            .unwrap_or_else(|| caller.principal.clone());
        match store.commit_as(
            &caller,
            &[impromptu_store::Precondition::NodeVersion { id: node_id.clone(), expected }],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(node_id.clone()),
                tags: want_tags.clone(),
                owner,
                body: want_body.clone(),
            }],
        ) {
            Ok(_) | Err(impromptu_store::CommitError::PreconditionFailed(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
    }

    // Hide any previously projected plugin channel whose owning plugin was removed or retired,
    // while keeping the node so its historical messages stay isolated from `main`.
    if records.is_empty() {
        return Ok(());
    }
    let existing_entries =
        store.tag_entries_page(impromptu_swarm::TAG_PLUGIN_CHANNEL, None, None, Some(64))?;
    for entry in existing_entries {
        if desired.contains_key(&entry.node_id) {
            continue;
        }
        let Some(node) = store.node_get(&entry.node_id)? else {
            continue;
        };
        let Some(parsed) = impromptu_swarm::parse_plugin_channel_node(&node) else {
            continue;
        };
        if unreadable_plugins.contains(&parsed.plugin) {
            continue;
        }
        // Only hide channels owned by a plugin present as removed/disabled, or when the plugin is
        // absent from the current plugin table altogether.
        if !parsed.enabled && !parsed.visible {
            continue;
        }
        let mut next_body = node.body.clone();
        if let Some(obj) = next_body.as_object_mut() {
            obj.insert("enabled".into(), json!(false));
            obj.insert("visible".into(), json!(false));
        }
        match store.commit_as(
            &caller,
            &[impromptu_store::Precondition::NodeVersion {
                id: node.id.clone(),
                expected: node.version,
            }],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(node.id.clone()),
                tags: node.tags.clone(),
                owner: if impromptu_store::is_store_principal(&node.owner) {
                    impromptu_store::OMITTED_ACTOR.to_string()
                } else {
                    node.owner.clone()
                },
                body: next_body,
            }],
        ) {
            Ok(_) | Err(impromptu_store::CommitError::PreconditionFailed(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

pub(crate) fn sync_plugin_skills_to_store(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_plugin_roots: &[PathBuf],
) -> Result<(), String> {
    let records = seed_and_list_plugins_with_builtins(
        store,
        cfg_path,
        plugin_roots,
        builtin_plugin_roots,
    )?;
    sync_plugin_skills_for_records(store, cfg_path, records)
}

pub(crate) fn sync_plugin_skills_for_records(
    store: &Store,
    cfg_path: Option<&Path>,
    records: Vec<VersionedRow<PluginRecord>>,
) -> Result<(), String> {
    let root_obj = load_plugin_config_root(cfg_path)?;
    let specs = load_active_specs_for_records(records, cfg_path, root_obj.as_ref());
    sync_plugin_skills_for_specs(store, &specs)
}

pub(crate) fn sync_plugin_skills_for_specs(
    store: &Store,
    specs: &[PluginSpec],
) -> Result<(), String> {
    let mut bundles = Vec::new();
    for spec in specs {
        if !spec.allowed.allows(Capability::Skills) {
            continue;
        }
        if spec.skill_paths.is_empty() && spec.skills.is_empty() {
            continue;
        }
        let inline_skills = spec
            .skills
            .iter()
            .filter(|sk| sk.path.as_deref().is_none_or(|p| p.trim().is_empty()))
            .map(|sk| impromptu_skills::Skill {
                name: sk.name.clone(),
                description: sk.description.clone(),
                path: PathBuf::new(),
                tags: sk.tags.clone(),
                allowed_tools: sk.allowed_tools.clone(),
                user_invoked: sk.user_invoked,
                disable_model_invocation: sk.disable_model_invocation,
                body: sk.body.clone(),
                ..Default::default()
            })
            .collect();
        bundles.push(impromptu_skills::PluginSkillBundle {
            plugin_name: spec.name.clone(),
            skill_paths: spec.skill_paths.clone(),
            inline_skills,
        });
    }
    impromptu_skills::sync_plugin_skills(store, &impromptu_store::human_caller(), &bundles)
}

fn combined_roots(plugins: &ExecPlugins, plugin_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = plugin_roots.to_vec();
    for r in plugins.plugin_roots() {
        if !r.as_os_str().is_empty() && !roots.contains(&r) {
            roots.push(r);
        }
    }
    roots
}

fn find_plugin_toml_root(path: &Path) -> Option<PathBuf> {
    let mut cur = path.parent()?;
    loop {
        if cur.join("plugin.toml").is_file() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

pub(crate) fn confine_plugin_file(
    raw_entry: &str,
    allowed_exts: &[&str],
    plugin_roots: &[PathBuf],
) -> Result<PathBuf, String> {
    let trimmed = raw_entry.trim();
    if trimmed.is_empty() {
        return Err("empty plugin entry path".into());
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err("plugin entry path must be absolute".into());
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("plugin entry path must not contain '..'".into());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !allowed_exts.iter().any(|a| *a == ext) {
        return Err(format!("plugin entry extension '.{ext}' is not allowed"));
    }

    let canon_file = std::fs::canonicalize(path)
        .map_err(|e| format!("cannot canonicalize plugin file '{}': {e}", path.display()))?;
    let meta = std::fs::metadata(&canon_file)
        .map_err(|e| format!("cannot stat plugin file '{}': {e}", canon_file.display()))?;
    if !meta.is_file() {
        return Err("plugin entry is not a regular file".into());
    }
    if meta.len() > MAX_PLUGIN_ASSET_BYTES {
        return Err("plugin entry exceeds 2 MiB size limit".into());
    }

    if !plugin_roots.is_empty() {
        let allowed = plugin_roots
            .iter()
            .any(|r| std::fs::canonicalize(r).ok().is_some_and(|cr| canon_file.starts_with(&cr)));
        if !allowed {
            return Err("plugin entry escapes configured plugin roots".into());
        }
        return Ok(canon_file);
    }

    let lexical_root = find_plugin_toml_root(path).ok_or_else(|| {
        "plugin entry must live under a plugin.toml root or configured [plugins].paths".to_string()
    })?;
    let canon_root = std::fs::canonicalize(&lexical_root)
        .map_err(|e| format!("cannot canonicalize plugin root: {e}"))?;
    if !canon_file.starts_with(&canon_root) {
        return Err("plugin entry symlink escapes plugin root".into());
    }
    Ok(canon_file)
}

fn col_str<'a>(row: &'a RowData, name: &str) -> Option<&'a str> {
    match row.columns.get(name)? {
        SqlVal::Text(s) => Some(s.as_str()),
        _ => None,
    }
}

fn parse_str_list(row: &RowData, col: &str) -> Result<Vec<String>, String> {
    match row.columns.get(col) {
        None | Some(SqlVal::Null) => Ok(Vec::new()),
        Some(SqlVal::Json(v)) => serde_json::from_value::<Vec<String>>(v.clone())
            .map_err(|e| format!("invalid plugin widgets {col} JSON: {e}")),
        Some(SqlVal::Text(raw)) => {
            if raw.trim().is_empty() {
                return Ok(Vec::new());
            }
            serde_json::from_str::<Vec<String>>(raw)
                .map_err(|e| format!("invalid plugin widgets {col} JSON: {e}"))
        }
        _ => Err(format!("invalid plugin widgets {col} column type")),
    }
}

fn permitted_widget_tables(spec: &PluginSpec, widget_tables: &[String]) -> Vec<String> {
    let mut allowed = Vec::new();
    for t in &spec.tables {
        if !is_reserved_core_table(&t.name) && spec.check_table_access(&t.name, false).is_ok() {
            allowed.push(t.name.clone());
        }
    }
    for a in &spec.table_access {
        if spec.check_table_access(&a.name, false).is_ok() && !allowed.contains(&a.name) {
            allowed.push(a.name.clone());
        }
    }
    if widget_tables.is_empty() {
        allowed
    } else {
        widget_tables.iter().filter(|t| allowed.contains(t)).cloned().collect()
    }
}

struct WidgetViewParts<'a> {
    id: String,
    plugin: &'a str,
    kind: &'a str,
    title: String,
    mode: &'a str,
    entry: &'a str,
    url_raw: &'a str,
    has_inline_spec: bool,
    subscribes: Vec<String>,
    tables: Vec<String>,
}

fn widget_view_from_parts(p: WidgetViewParts<'_>, roots: &[PathBuf]) -> Option<PluginWidgetView> {
    if !is_valid_plugin_ident(p.plugin) || !is_valid_plugin_ident(p.kind) {
        return None;
    }
    let (plugin, kind) = (p.plugin, p.kind);
    match p.mode {
        "module" => {
            confine_plugin_file(p.entry, &["js", "mjs"], roots).ok().map(|canon| PluginWidgetView {
                id: p.id,
                plugin: plugin.into(),
                kind: kind.into(),
                title: p.title,
                mode: "module".into(),
                script_url: Some(format!("/widgets/plugins/{plugin}/{kind}.js")),
                etag: crate::services::file_len_mtime(&canon).map(|(l, m)| format!("{l:x}-{m:x}")),
                html_payload_url: None,
                spec_url: None,
                url: None,
                subscribes: p.subscribes,
                tables: p.tables,
            })
        }
        "iframe" => {
            let has_file = !p.entry.is_empty()
                && confine_plugin_file(p.entry, &["html", "htm"], roots).is_ok();
            let safe_url = is_safe_iframe_url(p.url_raw).then(|| p.url_raw.trim().to_string());
            (has_file || safe_url.is_some()).then(|| PluginWidgetView {
                id: p.id,
                plugin: plugin.into(),
                kind: kind.into(),
                title: p.title,
                mode: "iframe".into(),
                script_url: None,
                etag: None,
                html_payload_url: has_file.then(|| format!("/widgets/plugins/{plugin}/{kind}.json")),
                spec_url: None,
                url: safe_url,
                subscribes: p.subscribes,
                tables: p.tables,
            })
        }
        "spec" => {
            let confined_spec = (!p.entry.is_empty())
                .then(|| confine_plugin_file(p.entry, &["json", "jsonc", "toml"], roots).ok())
                .flatten();
            let has_file = confined_spec.is_some();
            let safe_url = is_safe_iframe_url(p.url_raw).then(|| p.url_raw.trim().to_string());
            let spec_url = (has_file || p.has_inline_spec)
                .then(|| format!("/widgets/plugins/{plugin}/{kind}.spec.json"));
            Some(PluginWidgetView {
                id: p.id,
                plugin: plugin.into(),
                kind: kind.into(),
                title: p.title,
                mode: "spec".into(),
                script_url: None,
                etag: confined_spec
                    .as_deref()
                    .and_then(crate::services::file_len_mtime)
                    .map(|(l, m)| format!("{l:x}-{m:x}")),
                html_payload_url: None,
                spec_url,
                url: safe_url,
                subscribes: p.subscribes,
                tables: p.tables,
            })
        }
        _ => None,
    }
}

pub(crate) fn query_plugin_ui_metadata(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
) -> Result<(Vec<PluginWidgetView>, Vec<PluginLayoutView>), String> {
    let plugins = discover_active_plugins(store, cfg_path, plugin_roots)?;
    let hidden = disabled_plugin_names(store, cfg_path)?;
    query_plugin_ui_metadata_with(store, cfg_path, plugin_roots, &plugins, &hidden)
}

pub(crate) fn query_plugin_ui_metadata_with(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    plugins: &ExecPlugins,
    hidden: &BTreeSet<String>,
) -> Result<(Vec<PluginWidgetView>, Vec<PluginLayoutView>), String> {
    let (local_panes, pane_roots) = standalone_pane_candidates(cfg_path).unwrap_or_else(|e| {
        eprintln!("[panes] failed loading standalone panes: {e}");
        (Vec::new(), Vec::new())
    });
    let (local_windows, win_roots) = standalone_window_candidates(cfg_path).unwrap_or_else(|e| {
        eprintln!("[windows] failed loading standalone windows: {e}");
        (Vec::new(), Vec::new())
    });
    let roots = combined_roots(plugins, plugin_roots);
    let pane_allowed_roots = merge_roots(&roots, &pane_roots);
    let win_allowed_roots = merge_roots(&roots, &win_roots);
    let (disk_widgets, disk_layouts) = plugins.static_ui_descriptors(cfg_path.is_some())?;

    let local_inline_views: BTreeSet<String> = crate::settings::load_ui_settings(cfg_path)
        .map(|s| s.views.into_keys().collect())
        .unwrap_or_default();
    let mut widgets = Vec::new();
    let mut seen_widgets = BTreeSet::new();
    for w in disk_widgets.into_iter().chain(local_panes) {
        let id = format!("{}:{}", w.plugin, w.kind);
        let tables = if w.plugin == "local" {
            Vec::new()
        } else {
            plugins
                .specs()
                .iter()
                .find(|s| s.name == w.plugin)
                .map(|s| permitted_widget_tables(s, &w.tables))
                .unwrap_or_default()
        };
        let mode_str = match w.mode {
            WidgetMode::Module => "module",
            WidgetMode::Iframe => "iframe",
            WidgetMode::Spec => "spec",
        };
        let check_roots = if w.plugin == "local" { &pane_allowed_roots } else { &roots };
        let has_inline_spec = w.spec.is_some()
            || (w.plugin == "local" && w.entry.is_none() && local_inline_views.contains(&w.kind));
        if let Some(view) = widget_view_from_parts(
            WidgetViewParts {
                id: id.clone(),
                plugin: &w.plugin,
                kind: &w.kind,
                title: w.title,
                mode: mode_str,
                entry: w.entry.as_deref().unwrap_or(""),
                url_raw: w.url.as_deref().unwrap_or(""),
                has_inline_spec,
                subscribes: w.subscribes,
                tables,
            },
            check_roots,
        ) {
            if seen_widgets.insert(id) {
                widgets.push(view);
            }
        }
    }

    for row in store.raw_table_query("oop_widgets", TableQuery::default())? {
        let (Some(plugin), Some(kind), Some(mode)) =
            (col_str(&row, "plugin"), col_str(&row, "kind"), col_str(&row, "mode"))
        else {
            continue;
        };
        if hidden.contains(plugin) {
            continue;
        }
        let id =
            col_str(&row, "id").map(str::to_string).unwrap_or_else(|| format!("{plugin}:{kind}"));
        if seen_widgets.contains(&id) {
            continue;
        }
        let Ok(subscribes) = parse_str_list(&row, "subscribes") else { continue };
        let tables = plugins
            .specs()
            .iter()
            .find(|s| s.name == plugin)
            .map(|s| permitted_widget_tables(s, &[]))
            .unwrap_or_default();
        if let Some(view) = widget_view_from_parts(
            WidgetViewParts {
                id: id.clone(),
                plugin,
                kind,
                title: col_str(&row, "title").unwrap_or(kind).to_string(),
                mode,
                entry: col_str(&row, "entry").unwrap_or(""),
                url_raw: col_str(&row, "url").unwrap_or(""),
                has_inline_spec: false,
                subscribes,
                tables,
            },
            &roots,
        ) {
            seen_widgets.insert(id);
            widgets.push(view);
        }
    }

    let mut layouts = Vec::new();
    let mut seen_layouts = BTreeSet::new();
    for l in disk_layouts.into_iter().chain(local_windows) {
        if !is_valid_plugin_ident(&l.plugin) || !is_valid_plugin_ident(&l.name) {
            continue;
        }
        let check_roots = if l.plugin == "local" { &win_allowed_roots } else { &roots };
        if confine_plugin_file(&l.path, &["tmux", "json", "jsonc"], check_roots).is_ok() {
            let id = format!("{}:{}", l.plugin, l.name);
            if seen_layouts.insert(id.clone()) {
                layouts.push(PluginLayoutView { id, plugin: l.plugin, name: l.name });
            }
        }
    }

    for row in store.raw_table_query("oop_layouts", TableQuery::default())? {
        let (Some(plugin), Some(name), Some(path)) =
            (col_str(&row, "plugin"), col_str(&row, "name"), col_str(&row, "path"))
        else {
            continue;
        };
        if hidden.contains(plugin) || !is_valid_plugin_ident(plugin) || !is_valid_plugin_ident(name)
        {
            continue;
        }
        let id =
            col_str(&row, "id").map(str::to_string).unwrap_or_else(|| format!("{plugin}:{name}"));
        if !seen_layouts.contains(&id)
            && confine_plugin_file(path, &["tmux", "json", "jsonc"], &roots).is_ok()
        {
            seen_layouts.insert(id.clone());
            layouts.push(PluginLayoutView { id, plugin: plugin.into(), name: name.into() });
        }
    }

    widgets.sort_by(|a, b| a.id.cmp(&b.id));
    layouts.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((widgets, layouts))
}

fn is_valid_command_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 128
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn merge_plugin_and_ui_commands_with(
    cfg_path: Option<&Path>,
    plugins: &ExecPlugins,
    ui_commands: &BTreeMap<String, crate::settings::UiCommandTomlConfig>,
) -> Result<BTreeMap<String, crate::settings::UiCommandTomlConfig>, String> {
    merge_plugin_and_ui_commands_with_runtime(cfg_path, plugins, ui_commands, &[])
}

pub(crate) fn merge_plugin_and_ui_commands_with_runtime(
    cfg_path: Option<&Path>,
    plugins: &ExecPlugins,
    ui_commands: &BTreeMap<String, crate::settings::UiCommandTomlConfig>,
    runtime_commands: &[CommandDescriptor],
) -> Result<BTreeMap<String, crate::settings::UiCommandTomlConfig>, String> {
    let mut descriptors = plugins.static_command_descriptors(cfg_path.is_some())?;
    for rc in runtime_commands {
        let active_match = plugins.specs().iter().any(|s| s.name == rc.plugin);
        if !active_match {
            continue;
        }
        if !descriptors.iter().any(|d| d.plugin == rc.plugin && d.id == rc.id) {
            descriptors.push(rc.clone());
        }
    }
    let user_claimed_chords: BTreeSet<String> = ui_commands
        .iter()
        .filter_map(|(id, cmd)| {
            let sc = cmd.shortcut.as_deref()?;
            crate::shortcuts::validate_shortcut_chord(&format!("ui.commands.{id}.shortcut"), sc)
                .ok()
                .filter(|c| !c.is_empty())
        })
        .collect();
    let mut out = BTreeMap::new();
    for cmd in descriptors {
        if !is_valid_plugin_ident(&cmd.plugin) || !is_valid_command_id(&cmd.id) {
            continue;
        }
        if let Some(k) = cmd.kind.as_deref() {
            let field = format!("plugin.{}.commands.{}.kind", cmd.plugin, cmd.id);
            if let Err(err) = crate::settings::validate_ui_command_kind(k, &field) {
                eprintln!("warning: skipping invalid plugin command: {err}");
                continue;
            }
        }
        let shortcut = match cmd.shortcut.as_deref() {
            Some(sc) => {
                let field = format!("plugin.{}.commands.{}.shortcut", cmd.plugin, cmd.id);
                match crate::shortcuts::validate_shortcut_chord(&field, sc) {
                    Ok(canon) if !canon.is_empty() && !user_claimed_chords.contains(&canon) => {
                        Some(canon)
                    }
                    Ok(_) => None,
                    Err(err) => {
                        eprintln!("warning: ignoring invalid plugin shortcut: {err}");
                        None
                    }
                }
            }
            None => None,
        };
        let key = if !out.contains_key(&cmd.id) {
            cmd.id.clone()
        } else {
            format!("{}:{}", cmd.plugin, cmd.id)
        };
        out.insert(
            key,
            crate::settings::UiCommandTomlConfig {
                title: cmd.title,
                subtitle: cmd.subtitle.or_else(|| Some(format!("Plugin · {}", cmd.plugin))),
                description: cmd.description,
                plugin: Some(cmd.plugin),
                category: cmd.category,
                kind: cmd.kind,
                target: cmd.target,
                method: cmd.method,
                payload: cmd.payload,
                shortcut,
                aliases: cmd.aliases,
                default_enabled: cmd.default_enabled,
            },
        );
    }
    for (k, v) in ui_commands {
        out.insert(k.clone(), v.clone());
    }
    Ok(out)
}

const MAX_PLUGIN_OMNIBOX_ROWS_PER_DECL: usize = 40;

fn interpolate_object_template(raw: &str, id: &str, title: &str, name: &str) -> String {
    raw.replace("{id}", id).replace("{title}", title).replace("{name}", name)
}

fn interpolate_object_json(val: &Value, id: &str, title: &str, name: &str) -> Value {
    match val {
        Value::String(s) => Value::String(interpolate_object_template(s, id, title, name)),
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|v| interpolate_object_json(v, id, title, name)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), interpolate_object_json(v, id, title, name)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn value_as_non_empty_str(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn validate_object_action_kind(raw: Option<&str>, plugin: &str, id: &str) -> Option<String> {
    let k = raw.map(str::trim).filter(|s| !s.is_empty())?;
    match crate::settings::validate_ui_command_kind(k, &format!("plugin.{plugin}.objects.{id}.action_kind")) {
        Ok(()) => Some(k.to_string()),
        Err(e) => {
            eprintln!("warning: {e}");
            None
        }
    }
}

fn project_plugin_object_entry(
    desc: &ObjectDescriptor,
    item_id: &str,
    title: &str,
    subtitle: Option<String>,
    name: &str,
    extra_keywords: Vec<String>,
) -> PluginOmniboxObjectView {
    let kind = desc.kind.as_deref().unwrap_or("object").trim().to_string();
    let target = desc
        .target
        .as_deref()
        .map(|t| interpolate_object_template(t, item_id, title, name));
    let mention = desc
        .mention
        .as_deref()
        .map(|m| interpolate_object_template(m, item_id, title, name));
    let payload = desc
        .payload
        .as_ref()
        .map(|p| interpolate_object_json(p, item_id, title, name));
    let mut keywords = desc.keywords.clone();
    keywords.push(item_id.to_string());
    keywords.push(title.to_string());
    if !name.is_empty() && name != title {
        keywords.push(name.to_string());
    }
    keywords.extend(extra_keywords);
    let mut aliases = desc.aliases.clone();
    if let Some(ref m) = mention {
        if !aliases.iter().any(|a| a == m) {
            aliases.push(m.clone());
        }
    }
    let item = PluginOmniboxObjectView {
        id: format!("{}:{}:{}", desc.plugin, desc.id, item_id),
        plugin: desc.plugin.clone(),
        source_id: desc.id.clone(),
        source_title: Some(desc.title.clone()),
        title: title.to_string(),
        subtitle: subtitle.or_else(|| desc.subtitle.clone()).or_else(|| Some(desc.plugin.clone())),
        description: desc.description.clone(),
        kind,
        prefix: desc.prefix.clone(),
        mention,
        action_kind: validate_object_action_kind(desc.action_kind.as_deref(), &desc.plugin, &desc.id),
        target,
        method: desc.method.clone(),
        payload,
        aliases,
        keywords,
        default_enabled: desc.default_enabled,
    };
    item
}

pub(crate) fn merge_runtime_omnibox_into_state(
    state_obj: &mut Map<String, Value>,
    store: &Store,
    cfg: &crate::ServerConfig,
    catalog: &crate::services::CatalogSnapshot,
    runtime_commands: &[CommandDescriptor],
    runtime_objects: &[ObjectDescriptor],
) -> Result<(), String> {
    if runtime_commands.is_empty() && runtime_objects.is_empty() {
        return Ok(());
    }
    let cfg_path = cfg.config_path.as_deref();
    if !runtime_commands.is_empty() {
        let merged = merge_plugin_and_ui_commands_with_runtime(
            cfg_path,
            &catalog.exec_plugins,
            &catalog.ui_commands,
            runtime_commands,
        )?;
        state_obj.insert("commands".into(), serde_json::to_value(&merged).map_err(|e| e.to_string())?);
    }
    if !runtime_objects.is_empty() {
        let objs = query_plugin_omnibox_objects_with(
            store,
            cfg_path,
            &catalog.exec_plugins,
            &catalog.disabled_plugins,
            runtime_objects,
        )?;
        state_obj.insert("plugin_objects".into(), serde_json::to_value(&objs).map_err(|e| e.to_string())?);
    }
    Ok(())
}

pub(crate) fn query_plugin_omnibox_objects_with(
    store: &Store,
    cfg_path: Option<&Path>,
    plugins: &ExecPlugins,
    hidden: &BTreeSet<String>,
    runtime_objects: &[ObjectDescriptor],
) -> Result<Vec<PluginOmniboxObjectView>, String> {
    let mut descriptors = plugins.static_object_descriptors(cfg_path.is_some())?;
    for ro in runtime_objects {
        if !plugins.specs().iter().any(|s| s.name == ro.plugin) {
            continue;
        }
        if !descriptors.iter().any(|d| d.plugin == ro.plugin && d.id == ro.id) {
            descriptors.push(ro.clone());
        }
    }
    let mut out = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for desc in descriptors {
        if hidden.contains(&desc.plugin) || !is_valid_plugin_ident(&desc.plugin) {
            continue;
        }
        let Some(spec) = plugins.specs().iter().find(|s| s.name == desc.plugin) else {
            continue;
        };
        if let Some(ref tbl) = desc.table {
            if cfg_path.is_some() && !spec.allowed.allows(Capability::Tables) {
                continue;
            }
            if spec.check_table_access(tbl, false).is_err() {
                continue;
            }
            let decl = spec.tables.iter().find(|t| t.name == *tbl);
            let access = spec.table_access.iter().find(|a| a.name == *tbl);
            let res = match exec_store_table_rpc(
                store,
                &spec.name,
                decl,
                access,
                METHOD_STORE_TABLE_QUERY,
                json!({ "table": tbl, "limit": MAX_PLUGIN_OMNIBOX_ROWS_PER_DECL }),
                RowFormat::Flat,
            ) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[ui/plugins] omnibox object query failed for '{}.{}': {}", spec.name, tbl, e.message);
                    continue;
                }
            };
            let rows = res
                .as_array()
                .or_else(|| res.get("rows").and_then(Value::as_array))
                .cloned()
                .unwrap_or_default();
            for row in rows.into_iter().take(MAX_PLUGIN_OMNIBOX_ROWS_PER_DECL) {
                let Some(obj) = row.as_object() else { continue };
                let item_id = desc
                    .id_field
                    .as_deref()
                    .and_then(|f| value_as_non_empty_str(obj.get(f)))
                    .or_else(|| value_as_non_empty_str(obj.get("id")))
                    .or_else(|| value_as_non_empty_str(obj.get("name")))
                    .unwrap_or_default();
                if item_id.is_empty() {
                    continue;
                }
                let name = value_as_non_empty_str(obj.get("name")).unwrap_or_else(|| item_id.clone());
                let title = desc
                    .title_field
                    .as_deref()
                    .and_then(|f| value_as_non_empty_str(obj.get(f)))
                    .or_else(|| value_as_non_empty_str(obj.get("title")))
                    .or_else(|| value_as_non_empty_str(obj.get("name")))
                    .or_else(|| value_as_non_empty_str(obj.get("summary")))
                    .unwrap_or_else(|| item_id.clone());
                let subtitle = desc
                    .subtitle_field
                    .as_deref()
                    .and_then(|f| value_as_non_empty_str(obj.get(f)))
                    .or_else(|| value_as_non_empty_str(obj.get("description")))
                    .or_else(|| value_as_non_empty_str(obj.get("subtitle")))
                    .or_else(|| value_as_non_empty_str(obj.get("status")));
                let item = project_plugin_object_entry(&desc, &item_id, &title, subtitle, &name, Vec::new());
                if seen_ids.insert(item.id.clone()) {
                    out.push(item);
                }
            }
            continue;
        }
        if !desc.tags.is_empty() {
            let Ok(nodes) = store.node_query(NodeQuery {
                tags: desc.tags.clone(),
                limit: Some(MAX_PLUGIN_OMNIBOX_ROWS_PER_DECL),
                ..Default::default()
            }) else {
                continue;
            };
            for node in nodes {
                if node.deleted {
                    continue;
                }
                let b = node.body.as_object();
                let item_id = node.id.clone();
                let name = b
                    .and_then(|m| value_as_non_empty_str(m.get("name")))
                    .unwrap_or_else(|| item_id.clone());
                let title = desc
                    .title_field
                    .as_deref()
                    .and_then(|f| b.and_then(|m| value_as_non_empty_str(m.get(f))))
                    .or_else(|| b.and_then(|m| value_as_non_empty_str(m.get("title"))))
                    .or_else(|| b.and_then(|m| value_as_non_empty_str(m.get("summary"))))
                    .or_else(|| b.and_then(|m| value_as_non_empty_str(m.get("name"))))
                    .unwrap_or_else(|| item_id.clone());
                let subtitle = desc
                    .subtitle_field
                    .as_deref()
                    .and_then(|f| b.and_then(|m| value_as_non_empty_str(m.get(f))))
                    .or_else(|| b.and_then(|m| value_as_non_empty_str(m.get("status"))))
                    .or_else(|| b.and_then(|m| value_as_non_empty_str(m.get("description"))));
                let item = project_plugin_object_entry(
                    &desc,
                    &item_id,
                    &title,
                    subtitle,
                    &name,
                    node.tags.clone(),
                );
                if seen_ids.insert(item.id.clone()) {
                    out.push(item);
                }
            }
            continue;
        }
        let item = project_plugin_object_entry(
            &desc,
            &desc.id,
            &desc.title,
            desc.subtitle.clone(),
            &desc.title,
            Vec::new(),
        );
        if seen_ids.insert(item.id.clone()) {
            out.push(item);
        }
    }
    Ok(out)
}

fn find_disk_widget(
    plugins: &ExecPlugins,
    plugin: &str,
    kind: &str,
    enforce_allow: bool,
) -> Result<Option<WidgetDescriptor>, String> {
    let (widgets, _) = plugins.static_ui_descriptors(enforce_allow)?;
    Ok(widgets.into_iter().find(|w| w.plugin == plugin && w.kind == kind))
}

fn find_plugin_widget_row(
    store: &Store,
    plugin: &str,
    kind: &str,
) -> Result<Option<RowData>, String> {
    if !is_valid_plugin_ident(plugin) || !is_valid_plugin_ident(kind) {
        return Ok(None);
    }
    store.raw_table_get("oop_widgets", format!("{plugin}:{kind}"))
}

fn prepare_plugin_asset_lookup(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin: &str,
    plugin_roots: &[PathBuf],
) -> Result<(ExecPlugins, Vec<PathBuf>), (u16, String)> {
    let hidden = disabled_plugin_names(store, cfg_path).map_err(|e| (500, e))?;
    if hidden.contains(plugin) {
        return Err((404, format!("plugin '{plugin}' is disabled or removed")));
    }
    let plugins = discover_active_plugins(store, cfg_path, plugin_roots).map_err(|e| (500, e))?;
    let roots = combined_roots(&plugins, plugin_roots);
    Ok((plugins, roots))
}

fn read_confined_text(
    entry: &str,
    exts: &[&str],
    roots: &[PathBuf],
) -> Result<String, (u16, String)> {
    let path = confine_plugin_file(entry, exts, roots).map_err(|e| (403, e))?;
    std::fs::read_to_string(&path).map_err(|e| (500, format!("read {}: {e}", path.display())))
}

fn find_local_widget(
    cfg_path: Option<&Path>,
    plugin: &str,
    kind: &str,
) -> Result<(WidgetDescriptor, Vec<PathBuf>), (u16, String)> {
    let (local_panes, pane_roots) = standalone_pane_candidates(cfg_path).map_err(|e| (500, e))?;
    let w = local_panes
        .into_iter()
        .find(|w| w.kind == kind)
        .ok_or_else(|| (404, format!("plugin widget {plugin}:{kind} not found")))?;
    Ok((w, pane_roots))
}

fn check_widget_mode(actual: WidgetMode, expected: WidgetMode, label: &str) -> Result<(), (u16, String)> {
    if actual != expected {
        return Err((400, format!("plugin widget is not mode '{label}'")));
    }
    Ok(())
}

fn read_widget_file_text(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin: &str,
    kind: &str,
    plugin_roots: &[PathBuf],
    expected_mode: WidgetMode,
    exts: &[&str],
) -> Result<(String, String), (u16, String)> {
    let mode_label = match expected_mode {
        WidgetMode::Module => "module",
        WidgetMode::Iframe => "iframe",
        WidgetMode::Spec => "spec",
    };
    let (plugins, roots) = prepare_plugin_asset_lookup(store, cfg_path, plugin, plugin_roots)?;
    if plugin == "local" {
        let (w, pane_roots) = find_local_widget(cfg_path, plugin, kind)?;
        check_widget_mode(w.mode, expected_mode, mode_label)?;
        let allowed = merge_roots(&roots, &pane_roots);
        let text = read_confined_text(w.entry.as_deref().unwrap_or(""), exts, &allowed)?;
        return Ok((w.title, text));
    }
    if let Some(w) =
        find_disk_widget(&plugins, plugin, kind, cfg_path.is_some()).map_err(|e| (500, e))?
    {
        check_widget_mode(w.mode, expected_mode, mode_label)?;
        let text = read_confined_text(w.entry.as_deref().unwrap_or(""), exts, &roots)?;
        return Ok((w.title, text));
    }
    let row = find_plugin_widget_row(store, plugin, kind)
        .map_err(|e| (500, e))?
        .ok_or_else(|| (404, format!("plugin widget {plugin}:{kind} not found")))?;
    if col_str(&row, "mode") != Some(mode_label) {
        return Err((400, format!("plugin widget is not mode '{mode_label}'")));
    }
    let title = col_str(&row, "title").unwrap_or(kind).to_string();
    let text = read_confined_text(col_str(&row, "entry").unwrap_or(""), exts, &roots)?;
    Ok((title, text))
}

fn read_confined_module_js(
    entry: &str,
    roots: &[PathBuf],
    cache_dir: &Path,
    node_bin: Option<&Path>,
) -> Result<String, (u16, String)> {
    let path = confine_plugin_file(entry, &["js", "mjs", "ts", "mts"], roots)
        .map_err(|e| (403, e))?;
    let served = impromptu_core::stack::strip_typescript_cached(&path, cache_dir, node_bin)
        .map_err(|e| (422, e))?;
    std::fs::read_to_string(&served).map_err(|e| (500, format!("read {}: {e}", served.display())))
}

pub(crate) fn read_plugin_widget_js_with_cache(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin: &str,
    kind: &str,
    plugin_roots: &[PathBuf],
    cache_dir: &Path,
    node_bin: Option<&Path>,
) -> Result<String, (u16, String)> {
    let (plugins, roots) = prepare_plugin_asset_lookup(store, cfg_path, plugin, plugin_roots)?;
    if plugin == "local" {
        let (w, pane_roots) = find_local_widget(cfg_path, plugin, kind)?;
        check_widget_mode(w.mode, WidgetMode::Module, "module")?;
        let allowed = merge_roots(&roots, &pane_roots);
        return read_confined_module_js(
            w.entry.as_deref().unwrap_or(""),
            &allowed,
            cache_dir,
            node_bin,
        );
    }
    if let Some(w) =
        find_disk_widget(&plugins, plugin, kind, cfg_path.is_some()).map_err(|e| (500, e))?
    {
        check_widget_mode(w.mode, WidgetMode::Module, "module")?;
        return read_confined_module_js(
            w.entry.as_deref().unwrap_or(""),
            &roots,
            cache_dir,
            node_bin,
        );
    }
    let row = find_plugin_widget_row(store, plugin, kind)
        .map_err(|e| (500, e))?
        .ok_or_else(|| (404, format!("plugin widget {plugin}:{kind} not found")))?;
    if col_str(&row, "mode") != Some("module") {
        return Err((400, "plugin widget is not mode 'module'".into()));
    }
    read_confined_module_js(
        col_str(&row, "entry").unwrap_or(""),
        &roots,
        cache_dir,
        node_bin,
    )
}

pub(crate) fn read_plugin_widget_js(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin: &str,
    kind: &str,
    plugin_roots: &[PathBuf],
) -> Result<String, (u16, String)> {
    let cache_dir = impromptu_core::stack::default_ui_cache_dir();
    read_plugin_widget_js_with_cache(
        store,
        cfg_path,
        plugin,
        kind,
        plugin_roots,
        &cache_dir,
        None,
    )
}

pub(crate) fn collect_plugin_themes(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
) -> Result<Vec<Value>, String> {
    let hidden = disabled_plugin_names(store, cfg_path)?;
    let plugins = discover_active_plugins(store, cfg_path, plugin_roots)?;
    let roots = combined_roots(&plugins, plugin_roots);
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_theme = |t: impromptu_core::plugin::ThemeDescriptor, allowed: &[PathBuf]| {
        if !is_valid_plugin_ident(&t.plugin)
            || !is_valid_plugin_ident(&t.id)
            || confine_plugin_file(&t.entry, &["css"], allowed).is_err()
        {
            return;
        }
        let full_id = format!("{}:{}", t.plugin, t.id);
        if seen.insert(full_id.clone()) {
            out.push(json!({
                "id": full_id,
                "plugin": t.plugin,
                "theme_id": t.id,
                "title": t.title,
                "description": t.description,
                "mode": t.mode.as_str(),
                "href": format!("/themes/oop/{}/{}.css", t.plugin, t.id),
            }));
        }
    };

    for t in plugins.static_theme_descriptors(cfg_path.is_some())? {
        if !hidden.contains(&t.plugin) {
            push_theme(t, &roots);
        }
    }
    if let Ok((local_themes, theme_roots)) = standalone_theme_candidates(cfg_path) {
        let allowed = merge_roots(&roots, &theme_roots);
        for t in local_themes {
            push_theme(t, &allowed);
        }
    }
    Ok(out)
}

pub(crate) fn read_plugin_theme_css(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin: &str,
    raw_file: &str,
    plugin_roots: &[PathBuf],
) -> Result<String, (u16, String)> {
    let Some(theme_id) = raw_file.strip_suffix(".css") else {
        return Err((404, format!("plugin theme '{plugin}/{raw_file}' must end with .css")));
    };
    if !is_valid_plugin_ident(plugin) || !is_valid_plugin_ident(theme_id) {
        return Err((403, format!("invalid plugin theme identifier '{plugin}/{raw_file}'")));
    }
    let (plugins, roots) = prepare_plugin_asset_lookup(store, cfg_path, plugin, plugin_roots)?;
    if plugin == "local" {
        let (local_themes, theme_roots) =
            standalone_theme_candidates(cfg_path).map_err(|e| (500, e))?;
        let t = local_themes
            .into_iter()
            .find(|t| t.id == theme_id)
            .ok_or_else(|| (404, format!("plugin theme {plugin}:{theme_id} not found")))?;
        return read_confined_text(&t.entry, &["css"], &merge_roots(&roots, &theme_roots));
    }
    let desc = plugins
        .static_theme_descriptors(cfg_path.is_some())
        .map_err(|e| (500, e))?
        .into_iter()
        .find(|t| t.plugin == plugin && t.id == theme_id)
        .ok_or_else(|| (404, format!("plugin theme {plugin}:{theme_id} not found")))?;
    read_confined_text(&desc.entry, &["css"], &roots)
}

pub(crate) fn read_plugin_widget_html(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin: &str,
    kind: &str,
    plugin_roots: &[PathBuf],
) -> Result<(String, String), (u16, String)> {
    read_widget_file_text(
        store,
        cfg_path,
        plugin,
        kind,
        plugin_roots,
        WidgetMode::Iframe,
        &["html", "htm"],
    )
}

fn verify_and_extract_view_spec(val: &Value) -> Result<Value, (u16, String)> {
    let spec_val = val
        .get("view_spec")
        .filter(|v| v.is_object())
        .or_else(|| val.get("spec").filter(|v| v.is_object()))
        .unwrap_or(val);
    let raw = serde_json::to_string(spec_val)
        .map_err(|e| (400, format!("failed to encode ViewSpec: {e}")))?;
    let verified = crate::surface_verify::verify_view_spec_json(&raw, false).map_err(|diags| {
        let summary = diags
            .iter()
            .take(3)
            .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        (400, format!("invalid ViewSpec: {summary}"))
    })?;
    serde_json::to_value(verified.spec)
        .map_err(|e| (500, format!("failed to serialize verified ViewSpec: {e}")))
}

fn read_confined_spec_file(entry: &str, roots: &[PathBuf]) -> Result<Value, (u16, String)> {
    let path = confine_plugin_file(entry, &["json", "jsonc", "toml"], roots).map_err(|e| (403, e))?;
    let val: Value = impromptu_core::config::try_load_config(&path)
        .map_err(|e| (400, format!("parse {}: {e}", path.display())))?;
    verify_and_extract_view_spec(&val)
}

pub(crate) fn read_plugin_widget_spec(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin: &str,
    kind: &str,
    plugin_roots: &[PathBuf],
) -> Result<Value, (u16, String)> {
    let (plugins, roots) = prepare_plugin_asset_lookup(store, cfg_path, plugin, plugin_roots)?;
    if plugin == "local" {
        let (w, pane_roots) = find_local_widget(cfg_path, plugin, kind)?;
        check_widget_mode(w.mode, WidgetMode::Spec, "spec")?;
        if let Some(entry) = w.entry.as_deref() {
            return read_confined_spec_file(entry, &merge_roots(&roots, &pane_roots));
        }
        if let Ok(ui_settings) = crate::settings::load_ui_settings(cfg_path) {
            if let Some(spec) = ui_settings.views.get(kind) {
                return verify_and_extract_view_spec(spec);
            }
        }
        return Err((404, format!("plugin widget {plugin}:{kind} spec not found")));
    }
    if let Some(w) =
        find_disk_widget(&plugins, plugin, kind, cfg_path.is_some()).map_err(|e| (500, e))?
    {
        check_widget_mode(w.mode, WidgetMode::Spec, "spec")?;
        if let Some(spec) = w.spec.as_ref() {
            return verify_and_extract_view_spec(spec);
        }
        return read_confined_spec_file(w.entry.as_deref().unwrap_or(""), &roots);
    }
    let row = find_plugin_widget_row(store, plugin, kind)
        .map_err(|e| (500, e))?
        .ok_or_else(|| (404, format!("plugin widget {plugin}:{kind} not found")))?;
    if col_str(&row, "mode") != Some("spec") {
        return Err((400, "plugin widget is not mode 'spec'".into()));
    }
    read_confined_spec_file(col_str(&row, "entry").unwrap_or(""), &roots)
}

fn resolve_widget_spec<'a>(
    plugins: &'a ExecPlugins,
    cfg_path: Option<&Path>,
    plugin: &str,
    kind: &str,
) -> Result<(&'a PluginSpec, &'a WidgetDecl), (u16, String)> {
    let spec = plugins
        .specs()
        .iter()
        .find(|s| s.name == plugin)
        .ok_or_else(|| (404, format!("plugin '{plugin}' not found")))?;
    let widget = spec
        .widgets
        .iter()
        .find(|w| w.kind == kind)
        .ok_or_else(|| (404, format!("plugin widget '{plugin}:{kind}' not found")))?;
    if cfg_path.is_some() && !spec.allowed.allows(Capability::Widgets) {
        return Err((403, format!("capability 'widgets' is not granted for plugin '{plugin}'")));
    }
    Ok((spec, widget))
}

pub(crate) fn read_plugin_widget_tables(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    plugin: &str,
    kind: &str,
    filter_table: Option<&str>,
) -> Result<Value, (u16, String)> {
    if !is_valid_plugin_ident(plugin) || !is_valid_plugin_ident(kind) {
        return Err((400, "invalid plugin widget identifier".into()));
    }
    let plugins = discover_active_plugins(store, cfg_path, plugin_roots).map_err(|e| (500, e))?;
    let (spec, widget) = resolve_widget_spec(&plugins, cfg_path, plugin, kind)?;

    let permitted = permitted_widget_tables(spec, &widget.tables);
    let target_tables = match filter_table.map(str::trim).filter(|s| !s.is_empty()) {
        Some(req_tbl) => {
            if !permitted.iter().any(|t| t == req_tbl) {
                return Err((
                    403,
                    format!("table '{req_tbl}' is not permitted for widget '{plugin}:{kind}'"),
                ));
            }
            vec![req_tbl.to_string()]
        }
        None => permitted,
    };

    let mut out = Map::new();
    let now_ms = store.now_ms();
    for tbl in target_tables {
        if tbl == "agents" {
            let actors =
                impromptu_swarm::roster_agent_list(store, 120, now_ms).map_err(|e| (500, e))?;
            let list = actors
                .iter()
                .map(|a| impromptu_swarm::actor_to_ui_json(a, 120, now_ms).3)
                .collect();
            out.insert(tbl, Value::Array(list));
            continue;
        }
        let target_sib = spec
            .declared_table_file(&tbl)
            .map(|f| store.open_sibling(f))
            .transpose()
            .map_err(|e| (500, e))?
            .flatten();
        let target_store = target_sib.as_ref().unwrap_or(store);
        let rows = target_store
            .raw_table_query(&tbl, TableQuery::new().limit(MAX_WIDGET_TABLE_ROWS))
            .map_err(|e| (500, e))?;
        let list = rows.iter().map(|r| row_to_json(r, RowFormat::Flat)).collect();
        out.insert(tbl, Value::Array(list));
    }
    Ok(Value::Object(out))
}

pub(crate) fn plugin_widget_store_rpc(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    plugin: &str,
    kind: &str,
    method: &str,
    params: Value,
) -> Result<Option<Value>, (u16, String)> {
    if !is_valid_plugin_ident(plugin) || !is_valid_plugin_ident(kind) {
        return Err((400, "invalid plugin widget identifier".into()));
    }
    let plugins = discover_active_plugins(store, cfg_path, plugin_roots).map_err(|e| (500, e))?;
    let (spec, widget) = resolve_widget_spec(&plugins, cfg_path, plugin, kind)?;
    if cfg_path.is_some() && !spec.allowed.allows(Capability::Tables) {
        return Err((403, format!("capability 'tables' is not granted for plugin '{plugin}'")));
    }
    let (table, write) = impromptu_services::plugin_bridge::extract_store_table_and_write(method, &params)
        .map_err(|e| (400, e.message))?;
    let permitted = permitted_widget_tables(spec, &widget.tables);
    if !permitted.iter().any(|t| t == &table) {
        return Err((
            403,
            format!("table '{table}' is not permitted for widget '{plugin}:{kind}'"),
        ));
    }
    spec.check_table_access(&table, write).map_err(|e| (403, e))?;
    let decl = spec.tables.iter().find(|t| t.name == table);
    let access = spec.table_access.iter().find(|a| a.name == table);
    impromptu_services::plugin_bridge::exec_store_table_rpc(
        store,
        "ui-widget",
        decl,
        access,
        method,
        params,
        RowFormat::Flat,
    )
    .map(Some)
    .map_err(|e| {
        let status = if e.code == RpcErrorCode::Forbidden.code() { 403 } else { 400 };
        (status, e.message)
    })
}

pub(crate) fn ensure_active_plugin_tables(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
) -> Result<(), String> {
    let plugins = discover_active_plugins(store, cfg_path, plugin_roots)?;
    ensure_plugin_tables(store, plugins.specs(), cfg_path.is_some())
}

pub(crate) struct UiDesiredPluginSource {
    pub active: watch::Sender<ActiveStore>,
    pub cfg_path: Option<PathBuf>,
    pub plugin_roots: Vec<PathBuf>,
    pub builtin_plugin_roots: Vec<PathBuf>,
    pub hot_reload: bool,
    pub seeded_stores: Mutex<BTreeSet<String>>,
}

pub(crate) fn bundle_default_user_overlay(cfg_path: Option<&Path>) -> Option<PathBuf> {
    let cp = cfg_path?;
    if !impromptu_core::config::is_bundle_default_config_path(cp, &[]) {
        return None;
    }
    let up = impromptu_core::config::default_config_path();
    (up != cp && up.is_file()).then_some(up)
}

fn plugin_record_is_setup_provider(rec: &PluginRecord) -> bool {
    rec.enabled
        && load_cached_enable_spec(&rec.name, rec.path.trim(), &rec.source).is_some_and(|spec| {
            spec.setup.as_ref().is_some_and(|s| !s.is_empty())
                && impromptu_services::plugin_setup::is_harness_provider(&spec)
        })
}

/// Propagates explicit `PATCH /api/settings` changes to `plugins.<name>.enabled` onto existing
/// non-builtin Store `plugins` rows (e.g. `source = "config"` entries listed in `[plugins].paths`,
/// whose `enabled` flag `seed_plugins_into_store` otherwise preserves).
pub(crate) fn sync_patched_plugin_enables(
    store: &Store,
    user_path: &Path,
    changed_paths: &[String],
) {
    let names: Vec<&str> = changed_paths
        .iter()
        .filter_map(|p| p.strip_prefix("plugins.")?.strip_suffix(".enabled"))
        .filter(|n| !n.is_empty() && !n.contains('.'))
        .collect();
    if names.is_empty() {
        return;
    }
    let Ok(root_obj) = load_plugin_config_root(Some(user_path)) else {
        return;
    };
    let caller = impromptu_store::human_caller();
    for name in names {
        let Ok(Some(cur)) = store.table_get_versioned::<PluginRecord>(name) else {
            continue;
        };
        if cur.removed || cur.source == "builtin" {
            continue;
        }
        let next_enabled = match load_spec_for_entry(&cur.name, &cur.path, &cur.source, Some(user_path)) {
            Ok(spec) => impromptu_core::plugin::is_spec_enabled_in_config(
                &spec,
                root_obj.as_ref(),
                None,
                None,
            ),
            Err(_) => match root_obj
                .as_ref()
                .and_then(|r| r.get("plugins"))
                .and_then(|p| p.get(name))
                .and_then(|e| e.get("enabled"))
                .and_then(Value::as_bool)
            {
                Some(b) => b,
                None => continue,
            },
        };
        if next_enabled != cur.enabled {
            let _ = set_plugin_enabled(store, &caller, name, Some(next_enabled));
        }
    }
}

impl DesiredPluginSource for UiDesiredPluginSource {
    fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
        let user_overlay = bundle_default_user_overlay(self.cfg_path.as_deref());
        self.list_desired_with_overlay(user_overlay.as_deref())
    }

    fn ensure_tables(&self, spec: &PluginSpec) -> Result<(), String> {
        let store = self.active.borrow().store.clone();
        ensure_plugin_tables(&store, std::slice::from_ref(spec), self.cfg_path.is_some())
    }
}

impl UiDesiredPluginSource {
    fn list_desired_with_overlay(
        &self,
        user_overlay: Option<&Path>,
    ) -> Result<Vec<DesiredPluginEntry>, String> {
        let (store, store_id) = {
            let act = self.active.borrow();
            (act.store.clone(), act.store_id.clone())
        };
        let should_seed = if self.hot_reload {
            true
        } else {
            lock_or_recover(&self.seeded_stores).insert(store_id)
        };
        let records = if should_seed {
            let seeded = seed_and_list_plugins_with_builtins(
                &store,
                self.cfg_path.as_deref(),
                &self.plugin_roots,
                &self.builtin_plugin_roots,
            )?;
            if let Some(up) = user_overlay {
                seed_and_list_plugins_with_builtins(
                    &store,
                    Some(up),
                    &self.plugin_roots,
                    &self.builtin_plugin_roots,
                )?
            } else {
                seeded
            }
        } else {
            list_plugins(&store)?
        };
        let root_obj = impromptu_services::plugin_setup::load_merged_config_root(
            self.cfg_path.as_deref(),
            user_overlay,
        )?;
        let cfg_disabled =
            impromptu_core::plugin::collect_disabled_group_names(root_obj.as_ref(), "agent");
        Ok(records
            .into_iter()
            .filter(|r| {
                // Host-managed builtin tools live in the agent runtime, except `tape` (`traces.db`
                // query RPCs), `models` (interactive `models.refresh`), `flywheel` (interactive
                // `/api/flywheel/health/run` RPCs and widget actions), `agents` (for
                // `/api/agents/*` peer-runtime coordination), `diff`/`workspace` (for
                // `/api/diff/*` and `ws:<id>` delegation), and any launchable builtin that
                // declaratively exposes `[[ui.attachment_sources]]` or `[contracts]`
                // `diff_provider = 1` / `review_provider = 1`.
                let ui_hosted_builtin = r.name == "tape"
                    || (r.name == "models"
                        && (impromptu_core::plugin::lookup_builtin_plugin("models").is_some()
                            || impromptu_core::plugin::resolve_bare_plugin_exe("impromptu-models")
                                .is_some()))
                    || (r.name == "gemini"
                        && (impromptu_core::plugin::lookup_builtin_plugin("gemini").is_some()
                            || impromptu_core::plugin::resolve_bare_plugin_exe("impromptu-gemini")
                                .is_some()))
                    || (r.name == "flywheel"
                        && (impromptu_core::plugin::lookup_builtin_plugin("flywheel").is_some()
                            || impromptu_core::plugin::resolve_bare_plugin_exe("impromptu-flywheel")
                                .is_some()
                            || crate::attachments::is_builtin_plugin_launchable(
                                &r.record,
                                self.cfg_path.as_deref(),
                            )))
                    || ((matches!(r.name.as_str(), "agents" | "diff" | "views" | "workspace")
                        || crate::diff_rpc::plugin_record_declares_diff_contract(
                            &r.record,
                            self.cfg_path.as_deref(),
                        )
                        || crate::attachments::plugin_record_declares_attachment_sources(&r.record)
                        || plugin_record_is_setup_provider(&r.record))
                        && crate::attachments::is_builtin_plugin_launchable(
                            &r.record,
                            self.cfg_path.as_deref(),
                        ));
                if (r.source == "builtin" && !ui_hosted_builtin)
                    || impromptu_core::plugin::is_store_backend_plugin(&r.name)
                {
                    return false;
                }
                if !r.path.trim().is_empty() || r.source == "builtin" {
                    if let Ok(spec) =
                        load_spec_for_entry(&r.name, &r.path, &r.source, self.cfg_path.as_deref())
                    {
                        if !spec.is_agent_oop_eligible() {
                            return false;
                        }
                    }
                }
                true
            })
            .map(|r| {
                let is_cfg_disabled = is_plugin_record_config_disabled(
                    &r.record,
                    self.cfg_path.as_deref(),
                    root_obj.as_ref(),
                    &cfg_disabled,
                );
                DesiredPluginEntry {
                    name: r.name.clone(),
                    path: PathBuf::from(&r.path),
                    enabled: r.enabled && !is_cfg_disabled,
                    removed: r.removed,
                    source: r.source.clone(),
                }
            })
            .collect())
    }
}

pub(crate) struct UiPluginEmitSink {
    pub active: watch::Sender<ActiveStore>,
    pub cfg_path: Option<PathBuf>,
    pub plugin_roots: Vec<PathBuf>,
    pub frontend_gen: watch::Sender<u64>,
    pub fs_wake: std::sync::Arc<tokio::sync::Notify>,
}

impl EmitSink for UiPluginEmitSink {
    fn emit_plugin_event(&self, plugin: &str, event: Event) -> Result<(), String> {
        let store = self.active.borrow().store.clone();
        let payload = event.payload.clone();
        emit_plugin_event(&store, plugin, &event.kind, "human", event.payload)?;
        if event.kind == "fs.changed" {
            self.fs_wake.notify_one();
            let _ = crate::hot_reload::apply_fail_safe_fs_change(
                &store,
                self.cfg_path.as_deref(),
                &self.plugin_roots,
                &self.frontend_gen,
                &payload,
            );
        }
        Ok(())
    }

    fn emit_status(&self, status: &PluginRuntimeStatus) -> Result<(), String> {
        let store = self.active.borrow().store.clone();
        let payload = serde_json::to_value(status).map_err(|e| e.to_string())?;
        emit_plugin_status_event(&store, payload).map(|_| ())
    }
}

pub(crate) struct UiPluginBridge {
    active: watch::Sender<ActiveStore>,
    cfg_path: Option<PathBuf>,
    schemas: Mutex<BTreeMap<(String, String), TableDecl>>,
    table_access: Mutex<BTreeMap<(String, String), TableAccessDecl>>,
    manifests_loaded: Mutex<BTreeSet<String>>,
}

impl UiPluginBridge {
    pub(crate) fn new(active: watch::Sender<ActiveStore>, cfg_path: Option<PathBuf>) -> Self {
        Self {
            active,
            cfg_path,
            schemas: Mutex::new(BTreeMap::new()),
            table_access: Mutex::new(BTreeMap::new()),
            manifests_loaded: Mutex::new(BTreeSet::new()),
        }
    }

    pub(crate) fn invalidate_schemas(&self, plugin: Option<&str>) {
        let mut g = lock_or_recover(&self.schemas);
        let mut a = lock_or_recover(&self.table_access);
        let mut m = lock_or_recover(&self.manifests_loaded);
        match plugin {
            Some(name) => {
                g.retain(|(p, _), _| p != name);
                a.retain(|(p, _), _| p != name);
                m.remove(name);
            }
            None => {
                g.clear();
                a.clear();
                m.clear();
            }
        }
    }

    fn ensure_manifest_loaded(&self, store: &Store, plugin: &str) -> bool {
        if lock_or_recover(&self.manifests_loaded).contains(plugin) {
            return true;
        }
        let Some(rec) = store.table_get_versioned::<PluginRecord>(plugin).ok().flatten() else {
            return false;
        };
        let Ok(spec) =
            load_spec_for_entry(&rec.name, &rec.path, &rec.source, self.cfg_path.as_deref())
        else {
            return false;
        };
        let mut g = lock_or_recover(&self.schemas);
        for t in &spec.tables {
            g.insert((spec.name.clone(), t.name.clone()), t.clone());
        }
        let mut a = lock_or_recover(&self.table_access);
        for acc in &spec.table_access {
            a.insert((spec.name.clone(), acc.name.clone()), acc.clone());
        }
        lock_or_recover(&self.manifests_loaded).insert(plugin.to_string());
        true
    }

    fn resolve_binding(
        &self,
        store: &Store,
        plugin: &str,
        table: &str,
    ) -> (Option<TableDecl>, Option<TableAccessDecl>) {
        let _ = self.ensure_manifest_loaded(store, plugin);
        let decl = lock_or_recover(&self.schemas).get(&(plugin.to_string(), table.to_string())).cloned();
        let access = lock_or_recover(&self.table_access)
            .get(&(plugin.to_string(), table.to_string()))
            .cloned();
        (decl, access)
    }
}

impl PluginStoreBridge for UiPluginBridge {
    fn ensure_tables(&self, plugin: &str, tables: &[TableDecl]) -> Result<(), String> {
        let store = self.active.borrow().store.clone();
        let has_manifest = self.ensure_manifest_loaded(&store, plugin);
        {
            let mut g = lock_or_recover(&self.schemas);
            for t in tables {
                let key = (plugin.to_string(), t.name.clone());
                if let Some(prev) = g.get(&key) {
                    let prev_f = prev.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let new_f = t.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if prev_f != new_f {
                        return Err(format!(
                            "plugin '{plugin}' table '{}' is bound to file {:?}, cannot rebind to {:?}",
                            t.name, prev_f, new_f
                        ));
                    }
                } else if has_manifest {
                    return Err(format!(
                        "plugin '{plugin}': table '{}' is not declared in manifest",
                        t.name
                    ));
                }
            }
            for t in tables {
                g.entry((plugin.to_string(), t.name.clone())).or_insert_with(|| t.clone());
            }
        }
        for t in tables {
            if !is_reserved_core_table(&t.name) {
                let sib = match t.file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(f) => store.open_sibling(f)?,
                    None => None,
                };
                sib.as_ref().unwrap_or(&store).ensure_table_spec(&table_decl_to_spec(t)?)?;
            }
        }
        Ok(())
    }

    fn call_rpc(&self, plugin: &str, method: &str, params: Value) -> Result<Value, RpcError> {
        let store = self.active.borrow().store.clone();
        if method == METHOD_STORE_ENSURE_TABLES {
            let mut req: StoreEnsureTablesParams = serde_json::from_value(params)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
            let has_manifest = self.ensure_manifest_loaded(&store, plugin);
            let req_file = req
                .file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            {
                let schemas = lock_or_recover(&self.schemas);
                for t in &mut req.tables {
                    let t_file = t.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if let Some(decl) = schemas.get(&(plugin.to_string(), t.name.clone())) {
                        let decl_file =
                            decl.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        if let Some(rf) = req_file.as_deref() {
                            if Some(rf) != decl_file {
                                return Err(RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    format!(
                                        "plugin '{plugin}': table '{}' is bound to file {:?}, not '{rf}'",
                                        t.name, decl_file
                                    ),
                                ));
                            }
                        }
                        if let Some(tf) = t_file {
                            if Some(tf) != decl_file {
                                return Err(RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    format!(
                                        "plugin '{plugin}': table '{}' is bound to file {:?}, not '{tf}'",
                                        t.name, decl_file
                                    ),
                                ));
                            }
                        }
                        t.file = decl.file.clone();
                    } else if has_manifest {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!(
                                "plugin '{plugin}': table '{}' is not declared in manifest",
                                t.name
                            ),
                        ));
                    } else if let Some(bad_f) = req_file.as_deref().or(t_file) {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!(
                                "plugin '{plugin}': undeclared table '{}' cannot target sibling file '{bad_f}'",
                                t.name
                            ),
                        ));
                    }
                }
            }
            self.ensure_tables(plugin, &req.tables)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            return Ok(json!(StoreOkResult { ok: true }));
        }
        let (table, _) = extract_store_table_and_write(method, &params)?;
        let (decl, access) = self.resolve_binding(&store, plugin, &table);
        exec_store_table_rpc(
            &store,
            &format!("plugin.{plugin}"),
            decl.as_ref(),
            access.as_ref(),
            method,
            params,
            RowFormat::Flat,
        )
    }

    fn publish_descriptors(
        &self,
        _plugin: &str,
        widgets: &[WidgetDescriptor],
        layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        let store = self.active.borrow().store.clone();
        publish_plugin_descriptors(&store, "ui", widgets, layouts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::open_store_path;

    fn write_dummy_plugin(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!("name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"true\"]\n"),
        )
        .unwrap();
        dir
    }

    #[test]
    fn ui_desired_plugin_source_no_hot_reload_observes_store_mutations_and_store_switches() {
        let tmp = tempfile::tempdir().unwrap();
        let store_a_path = tmp.path().join("a.db");
        let store_b_path = tmp.path().join("b.db");
        let store_a = open_store_path(&store_a_path).unwrap();
        let store_b = open_store_path(&store_b_path).unwrap();

        let plug_root = tmp.path().join("plugins");
        let boot_dir = write_dummy_plugin(&plug_root, "boot_plug");
        let extra_dir = write_dummy_plugin(&plug_root, "post_boot_cfg_plug");
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                "[plugins]\npaths = [\"{}\"]\n[plugins.boot_plug]\nenabled = true\n",
                boot_dir.display()
            ),
        )
        .unwrap();

        let (active_tx, _rx) = watch::channel(ActiveStore {
            store: store_a.clone(),
            store_path: store_a_path,
            store_id: "default".into(),
            generation: 1,
        });
        let src = UiDesiredPluginSource {
            active: active_tx.clone(),
            cfg_path: Some(cfg_path.clone()),
            plugin_roots: vec![],
            builtin_plugin_roots: vec![],
            hot_reload: false,
            seeded_stores: Mutex::new(BTreeSet::new()),
        };

        // Initial list_desired seeds `boot_plug` into store A.
        let init = src.list_desired().unwrap();
        assert_eq!(init.len(), 1);
        assert_eq!(init[0].name, "boot_plug");
        assert!(init[0].enabled);

        // Post-boot `config.toml` addition must NOT be seeded into store A when hot_reload == false.
        std::fs::write(
            &cfg_path,
            format!(
                "[plugins]\npaths = [\"{}\", \"{}\"]\n[plugins.boot_plug]\nenabled = true\n[plugins.post_boot_cfg_plug]\nenabled = true\n",
                boot_dir.display(),
                extra_dir.display()
            ),
        )
        .unwrap();
        let after_cfg_edit = src.list_desired().unwrap();
        assert_eq!(after_cfg_edit.len(), 1, "post-boot config.toml edit must not seed");

        // Live Store mutations (disable/enable/add/remove) MUST still be observed.
        let mut rec = store_a
            .table_get_versioned::<PluginRecord>("boot_plug")
            .unwrap()
            .unwrap()
            .record;
        rec.enabled = false;
        store_a.table_put(&impromptu_store::human_caller(), &rec, None, false).unwrap();
        let after_disable = src.list_desired().unwrap();
        assert!(!after_disable.iter().find(|p| p.name == "boot_plug").unwrap().enabled);

        rec.enabled = true;
        store_a.table_put(&impromptu_store::human_caller(), &rec, None, false).unwrap();
        let store_plug_dir = write_dummy_plugin(&plug_root, "store_added_plug");
        let added = PluginRecord {
            name: "store_added_plug".into(),
            source: "config".into(),
            path: store_plug_dir.display().to_string(),
            enabled: true,
            removed: false,
            ..rec
        };
        store_a.table_put(&impromptu_store::human_caller(), &added, None, false).unwrap();
        let after_store_add = src.list_desired().unwrap();
        assert!(after_store_add.iter().any(|p| p.name == "store_added_plug" && p.enabled));
        assert!(after_store_add.iter().any(|p| p.name == "boot_plug" && p.enabled));

        // Store switch to `secondary` (`store_b`) seeds the new store once and reads it live.
        active_tx
            .send(ActiveStore {
                store: store_b.clone(),
                store_path: store_b_path,
                store_id: "secondary".into(),
                generation: 2,
            })
            .unwrap();
        let after_switch = src.list_desired().unwrap();
        assert!(after_switch.iter().any(|p| p.name == "boot_plug"));
        assert!(after_switch.iter().any(|p| p.name == "post_boot_cfg_plug"));
    }

    #[test]
    fn widget_and_ui_bridge_reject_arbitrary_file_parameter() {
        let tmp = tempfile::tempdir().unwrap();
        let store_path = tmp.path().join("store.db");
        let store = open_store_path(&store_path).unwrap();
        let plug_root = tmp.path().join("plugins");
        let plug_dir = plug_root.join("board");
        std::fs::create_dir_all(&plug_dir).unwrap();
        std::fs::write(
            plug_dir.join("plugin.toml"),
            r#"name = "board"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]

[capabilities]
allow = ["tables", "widgets"]

[[tables]]
name = "board_items"
primary_key = "id"
versioned = true

[[tables.columns]]
name = "id"
type = "text"
nullable = false

[[widgets]]
kind = "board-view"
title = "Board"
mode = "module"
entry = "card.js"
tables = ["board_items"]
"#,
        )
        .unwrap();
        std::fs::write(plug_dir.join("card.js"), "export default {};").unwrap();
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                "[plugins]\npaths = [\"{}\"]\n[plugins.board]\nenabled = true\nallow = [\"tables\", \"widgets\"]\n",
                plug_dir.display()
            ),
        )
        .unwrap();

        ensure_active_plugin_tables(&store, Some(&cfg_path), &[]).unwrap();

        // Sandboxed widget with primary-only table access MUST get 403 on `"file": "evil.db"`.
        let (code, msg) = plugin_widget_store_rpc(
            &store,
            Some(&cfg_path),
            &[],
            "board",
            "board-view",
            "store/table_query",
            json!({ "table": "board_items", "file": "evil.db" }),
        )
        .unwrap_err();
        assert_eq!(code, 403, "expected 403 Forbidden, got {code}: {msg}");
        let (put_code, put_msg) = plugin_widget_store_rpc(
            &store,
            Some(&cfg_path),
            &[],
            "board",
            "board-view",
            "store/table_put",
            json!({ "table": "board_items", "row": { "id": "k1" }, "file": "telemetry.db" }),
        )
        .unwrap_err();
        assert_eq!(put_code, 403, "expected 403 Forbidden, got {put_code}: {put_msg}");
        assert!(!tmp.path().join("evil.db").exists());
        assert!(!tmp.path().join("telemetry.db").exists());

        // `UiPluginBridge` must likewise reject mismatched `file` on `store/ensure_tables` and `store/table_*`.
        let (active_tx, _rx) = watch::channel(ActiveStore {
            store: store.clone(),
            store_path,
            store_id: "default".into(),
            generation: 1,
        });
        let bridge = UiPluginBridge::new(active_tx, Some(cfg_path.clone()));
        let spec = impromptu_core::plugin::load_spec_from_path(&plug_dir, Some(&cfg_path)).unwrap();
        let rec = PluginRecord::from_spec(&spec, true, false, "config");
        store.table_put(&impromptu_store::human_caller(), &rec, None, false).unwrap();

        let ensure_err = bridge
            .call_rpc(
                "board",
                METHOD_STORE_ENSURE_TABLES,
                json!({
                    "file": "evil.db",
                    "tables": [{
                        "name": "board_items",
                        "primary_key": "id",
                        "versioned": true,
                        "columns": [{ "name": "id", "type": "text", "nullable": false }]
                    }]
                }),
            )
            .unwrap_err();
        assert_eq!(ensure_err.code, RpcErrorCode::Forbidden.code());
        let rpc_err = bridge
            .call_rpc(
                "board",
                "store/table_query",
                json!({ "table": "board_items", "file": "evil.db" }),
            )
            .unwrap_err();
        assert_eq!(rpc_err.code, RpcErrorCode::Forbidden.code());
        assert!(!tmp.path().join("evil.db").exists());
    }

    #[test]
    fn empty_path_builtin_plugin_resolves_in_process_and_preserves_disk_errors() {
        const BUILTIN_NAME: &str = "inproc_fb_test";
        const BUILTIN_TOML: &str = r#"name = "inproc_fb_test"
version = "0.1.0"
rpc_version = 1
description = "In-process builtin feedback fixture."
cmd = ["impromptu-inproc-fb-test"]
handshake = true
handshake_timeout_ms = 5000

[capabilities]
allow = ["tools", "tables", "events.blocking"]

[[groups]]
name = "inproc_fb_test"
scope = "agent"
kind = "capability"
default_enabled = true
tools = ["fb_submit"]

[[groups]]
name = "inproc_fb_sync"
scope = "agent"
kind = "capability"
default_enabled = true

[[tools]]
name = "fb_submit"
description = "Submit feedback"

[[tables]]
name = "inproc_fb_items"
primary_key = "id"
versioned = false

[[tables.columns]]
name = "id"
type = "text"
nullable = false

[[commands]]
id = "inproc_fb_test.triage"
title = "Feedback Triage"
kind = "widget_action"
target = "feedback:triage"
category = "commands"
default_enabled = true
"#;
        impromptu_core::plugin::register_builtin_plugin(
            impromptu_core::plugin::BuiltinEntry::new(
                BUILTIN_NAME,
                "impromptu-inproc-fb-test",
                Some(BUILTIN_TOML),
                |_launch, _r, _w| async { Ok(()) },
            ),
        );

        let tmp = tempfile::tempdir().unwrap();
        let store_path = tmp.path().join("store.db");
        let store = open_store_path(&store_path).unwrap();
        let ext_root = tmp.path().join("ext_plugins");
        let ext_dir = write_dummy_plugin(&ext_root, "ext_ok");
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                "[plugins]\npaths = []\n\n[plugins.{BUILTIN_NAME}]\nenabled = true\ngrant_manifest = true\n"
            ),
        )
        .unwrap();

        // Fresh seed without `builtin_plugin_roots` creates an empty-path builtin row.
        let records = seed_and_list_plugins(&store, Some(&cfg_path), std::slice::from_ref(&ext_dir)).unwrap();
        let fb_rec = records.iter().find(|r| r.name == BUILTIN_NAME).expect("builtin seeded");
        assert_eq!(fb_rec.path, "");
        assert_eq!(fb_rec.source, "builtin");

        let root_obj = load_plugin_config_root(Some(&cfg_path)).unwrap();
        let (specs, errors) =
            load_active_specs_with_errors(records.clone(), Some(&cfg_path), root_obj.as_ref());
        assert!(errors.is_empty(), "unexpected plugin load errors: {errors:?}");
        let fb_spec = specs.iter().find(|s| s.name == BUILTIN_NAME).expect("builtin resolved");
        assert!(fb_spec.allowed.allows(Capability::Tools));
        assert!(fb_spec.allowed.allows(Capability::Tables));
        assert_eq!(fb_spec.tables.len(), 1);
        assert!(specs.iter().any(|s| s.name == "ext_ok" && s.root_dir == ext_dir));

        // `combined_roots` must not leak an empty `PathBuf` (cwd) from in-process builtins, while
        // declared UI commands from the embedded manifest remain exposed.
        let exec = ExecPlugins::from_specs(specs);
        let roots = combined_roots(&exec, &[]);
        assert_eq!(roots, vec![ext_dir.clone()]);
        let merged_cmds =
            merge_plugin_and_ui_commands_with(Some(&cfg_path), &exec, &BTreeMap::new()).unwrap();
        assert!(
            merged_cmds.contains_key("inproc_fb_test.triage"),
            "expected embedded builtin command, got {merged_cmds:?}"
        );

        // Default grant applies when a builtin has no explicit `[plugins.<name>]` entry.
        let empty_cfg = tmp.path().join("empty.toml");
        std::fs::write(&empty_cfg, "[plugins]\npaths = []\n").unwrap();
        let unconfigured =
            load_spec_for_entry(BUILTIN_NAME, "", "builtin", Some(&empty_cfg)).unwrap();
        assert!(unconfigured.allowed.allows(Capability::Tools));

        // Multi-group config-disable check resolves the embedded manifest when path is empty.
        let partial_cfg = tmp.path().join("partial.toml");
        std::fs::write(
            &partial_cfg,
            format!("[plugins.{BUILTIN_NAME}]\nenabled = false\n[plugins.inproc_fb_sync]\nenabled = true\n"),
        )
        .unwrap();
        let partial_root = load_plugin_config_root(Some(&partial_cfg)).unwrap();
        let partial_disabled = config_disabled_plugin_names(Some(&partial_cfg)).unwrap();
        assert!(!is_plugin_entry_config_disabled(
            BUILTIN_NAME,
            Some(""),
            Some("builtin"),
            Some(&partial_cfg),
            partial_root.as_ref(),
            &partial_disabled,
        ));
        assert!(!disabled_plugin_names(&store, Some(&cfg_path)).unwrap().contains(BUILTIN_NAME));

        // `UiPluginBridge` and `plugin_graph` both load the embedded manifest cleanly.
        let (active_tx, _rx) = watch::channel(ActiveStore {
            store: store.clone(),
            store_path: store_path.clone(),
            store_id: "default".into(),
            generation: 1,
        });
        let bridge = UiPluginBridge::new(active_tx, Some(cfg_path.clone()));
        assert!(bridge.ensure_manifest_loaded(&store, BUILTIN_NAME));
        let (enriched, _graph) = crate::plugin_graph::build_enriched_plugins_and_graph_with_store(
            Some(&store),
            &records,
            Some(&cfg_path),
            &BTreeMap::new(),
            true,
            false,
            false,
        );
        let fb_json = enriched
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == BUILTIN_NAME)
            .expect("enriched builtin");
        assert!(fb_json["manifest_error"].is_null(), "unexpected error: {fb_json}");
        assert_eq!(fb_json["details"]["description"], "In-process builtin feedback fixture.");

        // Invalid non-empty path, empty-path 3P plugin, and unregistered empty-path builtin all
        // still report clear errors.
        let missing_dir = tmp.path().join("does_not_exist");
        let make_row = |name: &str, path: &str, source: &str| VersionedRow {
            record: PluginRecord {
                name: name.into(),
                path: path.into(),
                source: source.into(),
                enabled: true,
                removed: false,
                ..fb_rec.record.clone()
            },
            version: 1,
            updated_at: 0,
        };
        let bad_rows = vec![
            make_row("bad_ext", &missing_dir.to_string_lossy(), "config"),
            make_row("empty_ext", "", "config"),
            make_row("unregistered_builtin", "", "builtin"),
        ];
        let (bad_specs, bad_errors) =
            load_active_specs_with_errors(bad_rows, Some(&cfg_path), root_obj.as_ref());
        assert!(bad_specs.is_empty());
        assert_eq!(bad_errors.len(), 3, "expected 3 clear errors, got {bad_errors:?}");
        assert!(bad_errors[0].contains("bad_ext") && bad_errors[0].contains("does_not_exist"));
        assert!(bad_errors[1].contains("empty_ext"));
        assert!(bad_errors[2].contains("no registered in-process manifest"));

        // Seeding without `builtin_plugin_roots` must NOT overwrite a valid on-disk builtin path
        // with `""`, but SHOULD fall back to `""` once that on-disk directory disappears.
        let disk_builtin_root = tmp.path().join("builtin_plugins");
        let disk_fb_dir = disk_builtin_root.join(BUILTIN_NAME);
        std::fs::create_dir_all(&disk_fb_dir).unwrap();
        std::fs::write(disk_fb_dir.join("plugin.toml"), BUILTIN_TOML).unwrap();
        let with_disk = seed_and_list_plugins_with_builtins(
            &store,
            Some(&cfg_path),
            std::slice::from_ref(&ext_dir),
            std::slice::from_ref(&disk_fb_dir),
        )
        .unwrap();
        let disk_row = with_disk.iter().find(|r| r.name == BUILTIN_NAME).unwrap();
        assert_eq!(disk_row.path, disk_fb_dir.display().to_string());
        let disk_ver = disk_row.version;

        let reseeded = seed_and_list_plugins(&store, Some(&cfg_path), std::slice::from_ref(&ext_dir)).unwrap();
        let kept_row = reseeded.iter().find(|r| r.name == BUILTIN_NAME).unwrap();
        assert_eq!(kept_row.path, disk_fb_dir.display().to_string());
        assert_eq!(kept_row.version, disk_ver, "must not churn plugins table version");

        std::fs::remove_dir_all(&disk_fb_dir).unwrap();
        let after_rm = seed_and_list_plugins(&store, Some(&cfg_path), &[ext_dir]).unwrap();
        let rm_row = after_rm.iter().find(|r| r.name == BUILTIN_NAME).unwrap();
        assert_eq!(rm_row.path, "");
        let (rm_specs, rm_errors) =
            load_active_specs_with_errors(after_rm, Some(&cfg_path), root_obj.as_ref());
        assert!(rm_errors.is_empty(), "unexpected errors after disk removal: {rm_errors:?}");
        assert!(rm_specs.iter().any(|s| s.name == BUILTIN_NAME));
    }

    #[test]
    fn filter_plugins_json_by_stack_preserves_shadowed_base_and_legacy_configs() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let user = tmp.path().join("user");
        std::fs::create_dir_all(base.join("plugins/workbench")).unwrap();
        std::fs::create_dir_all(user.join("plugins/workbench")).unwrap();
        std::fs::create_dir_all(user.join("plugins/user_only")).unwrap();
        std::fs::write(base.join("plugins/workbench/plugin.toml"), "name = \"workbench\"\n").unwrap();
        std::fs::write(user.join("plugins/workbench/plugin.toml"), "name = \"workbench\"\n").unwrap();
        std::fs::write(user.join("plugins/user_only/plugin.toml"), "name = \"user_only\"\n").unwrap();

        let cfg_stack = tmp.path().join("stack.toml");
        std::fs::write(
            &cfg_stack,
            format!(
                "[[stack]]\nlabel = \"base\"\npath = \"{}\"\n[[stack]]\nlabel = \"user\"\npath = \"{}\"\n",
                base.display(),
                user.display()
            ),
        )
        .unwrap();

        let mut payload = json!([
            { "name": "workbench", "winning_label": "user", "shadowed_labels": ["base"] },
            { "name": "user_only", "winning_label": "user", "shadowed_labels": [] }
        ]);
        filter_plugins_json_by_stack(&mut payload, Some(&cfg_stack), Some("base")).unwrap();
        let arr = payload.as_array().unwrap();
        assert_eq!(arr.len(), 1, "shadowed base plugin must remain visible: {arr:?}");
        assert_eq!(arr[0]["name"], json!("workbench"));
        assert_eq!(arr[0]["winning_label"], json!("base"));
        assert_eq!(arr[0]["shadowed_labels"], json!([]));

        // Legacy config without [[stack]] must not error under IMPROMPTU_STACK=base.
        let cfg_legacy = tmp.path().join("legacy.toml");
        std::fs::write(&cfg_legacy, "[plugins]\npaths = []\n").unwrap();
        let mut legacy_payload = json!([{ "name": "workbench" }]);
        filter_plugins_json_by_stack(&mut legacy_payload, Some(&cfg_legacy), Some("base")).unwrap();
        assert_eq!(legacy_payload.as_array().unwrap().len(), 1);
    }

    #[test]
    fn list_desired_merges_bundle_user_overlay_and_hosts_enabled_builtin_setup_providers() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("store.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        let stub_bin = tmp.path().join("stub-provider");
        std::fs::write(&stub_bin, "#!/bin/sh\nexit 0\n").unwrap();

        let write_provider = |name: &str| -> PathBuf {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("plugin.toml"),
                format!(
                    r#"
name = "{name}"
version = "0.1.0"
cmd = ["{bin}"]
default_enabled = false
[contracts]
agent_runtime = 1
[[groups]]
name = "{name}"
kind = "capability"
default_enabled = false
[setup]
docs_url = "https://docs.example.com/{name}"
last_verified = "2026-12-24"
update_instructions = "Rotate key."
[[setup.secrets]]
key = "PROV_KEY"
optional = true
"#,
                    bin = stub_bin.display()
                ),
            )
            .unwrap();
            dir
        };

        // `ovprov`: listed in bundle-default `[plugins].paths` (source="config") AND builtin_roots.
        // `cfgonly`: listed only in `[plugins].paths` (source="config", NOT in builtin_roots).
        // `bionly`: omitted from `[plugins].paths` (source="builtin", in builtin_roots).
        let ov_dir = write_provider("ovprov");
        let cfg_dir = write_provider("cfgonly");
        let bi_dir = write_provider("bionly");

        let bundle_cfg = tmp.path().join("imp.default.toml");
        std::fs::write(
            &bundle_cfg,
            format!(
                "[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.ovprov]\ngrant_manifest = true\n",
                ov_dir.display(),
                cfg_dir.display()
            ),
        )
        .unwrap();
        // Non-state-dir path is not treated as a bundle default by bundle_default_user_overlay.
        assert!(bundle_default_user_overlay(Some(&bundle_cfg)).is_none());

        let (active, _rx) = watch::channel(ActiveStore {
            store: store.clone(),
            store_path: db.clone(),
            store_id: "s1".to_string(),
            generation: 1,
        });
        let builtin_roots = vec![ov_dir.clone(), bi_dir.clone()];
        let mut src = UiDesiredPluginSource {
            active,
            cfg_path: Some(bundle_cfg),
            plugin_roots: Vec::new(),
            builtin_plugin_roots: builtin_roots.clone(),
            hot_reload: false,
            seeded_stores: Mutex::new(BTreeSet::new()),
        };

        // Initial boot without user overlay: ovprov/cfgonly disabled, disabled bionly excluded.
        let d0 = src.list_desired_with_overlay(None).unwrap();
        assert!(!d0.iter().find(|e| e.name == "ovprov").unwrap().enabled);
        assert!(!d0.iter().find(|e| e.name == "cfgonly").unwrap().enabled);
        assert!(d0.iter().all(|e| e.name != "bionly"));

        // Simulate PATCH /api/settings writing user overlay + re-seeding + sync_patched_plugin_enables.
        let user_cfg = tmp.path().join("config.toml");
        std::fs::write(
            &user_cfg,
            "[plugins.ovprov]\nenabled = true\n[plugins.cfgonly]\nenabled = true\n[plugins.bionly]\nenabled = true\n",
        )
        .unwrap();
        seed_and_list_plugins_with_builtins(&store, Some(&user_cfg), &[], &builtin_roots).unwrap();
        sync_patched_plugin_enables(
            &store,
            &user_cfg,
            &["plugins.cfgonly.enabled".to_string()],
        );

        let d1 = src.list_desired_with_overlay(Some(&user_cfg)).unwrap();
        assert!(d1.iter().find(|e| e.name == "ovprov").unwrap().enabled);
        assert!(d1.iter().find(|e| e.name == "cfgonly").unwrap().enabled);
        assert!(d1.iter().find(|e| e.name == "bionly").unwrap().enabled);

        // hot_reload = true re-seeds from bundle then user overlay without snapping back to false.
        src.hot_reload = true;
        let d2 = src.list_desired_with_overlay(Some(&user_cfg)).unwrap();
        assert!(d2.iter().find(|e| e.name == "ovprov").unwrap().enabled);
        assert!(d2.iter().find(|e| e.name == "cfgonly").unwrap().enabled);
        assert!(d2.iter().find(|e| e.name == "bionly").unwrap().enabled);

        // Disabling in user overlay drops bionly from hosted builtins and disables ovprov/cfgonly.
        std::fs::write(&user_cfg, "").unwrap();
        sync_patched_plugin_enables(
            &store,
            &user_cfg,
            &["plugins.cfgonly.enabled".to_string()],
        );
        let d3 = src.list_desired_with_overlay(Some(&user_cfg)).unwrap();
        assert!(!d3.iter().find(|e| e.name == "ovprov").unwrap().enabled);
        assert!(!d3.iter().find(|e| e.name == "cfgonly").unwrap().enabled);
        assert!(d3.iter().all(|e| e.name != "bionly"));

        // Builtin `agents` coordinator (no `[setup]` or `[contracts]`) is hosted even when a
        // standalone user `--config` omits `[plugins].paths`, and honors explicit `enabled = false`.
        let agents_dir = tmp.path().join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("plugin.toml"),
            format!(
                "name = \"agents\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"{}\"]\nhandshake = true\n\n[[groups]]\nname = \"agents\"\nscope = \"agent\"\nkind = \"capability\"\ndefault_enabled = true\n",
                std::env::current_exe().unwrap().display()
            ),
        )
        .unwrap();
        let standalone_cfg = tmp.path().join("standalone.toml");
        std::fs::write(&standalone_cfg, "[plugins.bionly]\nenabled = true\n").unwrap();
        src.cfg_path = Some(standalone_cfg.clone());
        src.builtin_plugin_roots = vec![agents_dir, bi_dir];
        let d4 = src.list_desired_with_overlay(None).unwrap();
        let agents_entry = d4
            .iter()
            .find(|e| e.name == "agents")
            .expect("builtin agents coordinator must be UI-hosted without [plugins].paths");
        assert_eq!(agents_entry.source, "builtin");
        assert!(agents_entry.enabled);

        std::fs::write(&standalone_cfg, "[plugins.agents]\nenabled = false\n").unwrap();
        let d5 = src.list_desired_with_overlay(None).unwrap();
        assert!(!d5.iter().find(|e| e.name == "agents").unwrap().enabled);
    }
}
