//! Dynamic, zero-hardcode projection of enabled built-in and plugin `[[ui.pages]]` (paired with
//! `[[ui.blocks]]` capabilities, representations, icons, and descriptions) into canonical
//! [`ViewClassRecord`] + active `surface = "page"` [`ViewInstanceRecord`] items (`specs/views.md`
//! §§5.1, 6; `specs/blocks.md` §2.6 `G1`, §6.1, `OD-5(A)`).
//!
//! Cached by `(config_stamp, store_plugins_stamp, root_dir_stamps)` so repeated `view_class_list`,
//! `view_class_get`, and `view_instance_list` reads perform zero per-request directory scans.

use crate::lifecycle::{validate_projected_page_class, ProjectedPageValidationInput};
use crate::model::*;
use crate::validate::{
    canonical_spec_sha256, clamp_tainted_manifest, is_confined_rel_path, is_proto_segment,
    is_taint_safe_ui_capability, is_valid_ident, is_valid_page_slug, is_valid_slug,
    is_valid_ui_capability, parse_param_type, validate_spec_for_paradigm_with_validator, Collector,
    SpecValidationInput,
};
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, parse_toml_str, reject_legacy_plugin_config_keys,
    ConfigFormat,
};
use impromptu_core::pkg::UiManifestValidator;
use impromptu_core::plugin::{
    is_spec_enabled_in_config, is_valid_plugin_ident, lookup_builtin_plugin,
    plugin_spec_from_manifest_toml, registered_builtin_plugins, Capability, PluginPolicyConfig,
    PluginsConfig, RESERVED_PLUGINS_TABLE_KEYS,
};
use impromptu_core::state::{
    RowData, SqlVal, StoreBackend, StoreBackendExt, StoreRead, StoreReadResult, TableQuery,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

const PLUGINS_TABLE: &str = "plugins";
const MAX_CATALOG_CACHE: usize = 32;
const MAX_PAGES_PER_PLUGIN: usize = 16;
const RESERVED_PAGE_IDS: &[&str] =
    &["default", "omnibox", "feedback", "back", "thread", "empty"];

/// Source options for discovering enabled plugin manifests without per-request disk scans.
#[derive(Clone, Default)]
pub struct PageCatalogContext {
    pub config_path: Option<PathBuf>,
    pub builtin_roots: Vec<PathBuf>,
    pub plugin_roots: Vec<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    /// When `true`, skips `<ui_dir>/widgets/*.view.json` projection (including fallback to
    /// `[plugins.views].ui_dir` and `<config_dir>/ui`) while retaining `config.toml` plugin policy
    /// (used for non-primary and shared Store attachments).
    pub suppress_ui_dir: bool,
    /// When `true`, skips reading, projecting, and canonicalizing local filesystem `path` entries
    /// from the Store's `plugins` table (including downgraded-builtin path overrides) while keeping
    /// `enabled`/`removed` disabling and host `builtin_roots`/`plugin_roots` intact.
    pub suppress_store_plugin_paths: bool,
    /// When `false`, suppresses implicit fallback to the host binary/workspace built-in plugin root
    /// (used by isolated unit tests that construct an in-memory `ViewsEngine::new(store)`).
    pub discover_default_builtins: bool,
    /// Optional injected `UiManifestValidator` hook (`specs/packages.md` §2.6 `W3.1`).
    pub ui_validator: Option<Arc<dyn UiManifestValidator>>,
}

impl std::fmt::Debug for PageCatalogContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageCatalogContext")
            .field("config_path", &self.config_path)
            .field("builtin_roots", &self.builtin_roots)
            .field("plugin_roots", &self.plugin_roots)
            .field("ui_dir", &self.ui_dir)
            .field("suppress_ui_dir", &self.suppress_ui_dir)
            .field("suppress_store_plugin_paths", &self.suppress_store_plugin_paths)
            .field("discover_default_builtins", &self.discover_default_builtins)
            .field("has_ui_validator", &self.ui_validator.is_some())
            .finish()
    }
}

impl PageCatalogContext {
    pub fn from_config_path(config_path: Option<PathBuf>) -> Self {
        Self::from_config_and_roots(
            config_path,
            env_path_list("IMP_BUILTIN_PLUGIN_ROOTS"),
            env_path_list("IMP_PLUGIN_ROOTS"),
        )
    }

    pub fn from_config_and_roots(
        config_path: Option<PathBuf>,
        builtin_roots: Vec<PathBuf>,
        plugin_roots: Vec<PathBuf>,
    ) -> Self {
        Self {
            config_path,
            builtin_roots,
            plugin_roots,
            ui_dir: None,
            suppress_ui_dir: false,
            suppress_store_plugin_paths: false,
            discover_default_builtins: true,
            ui_validator: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.discover_default_builtins
            || self.config_path.is_some()
            || (!self.suppress_ui_dir && self.ui_dir.is_some())
            || !self.builtin_roots.is_empty()
            || !self.plugin_roots.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProjectedPageCatalog {
    pub classes: Vec<ViewClassRecord>,
    pub instances: Vec<ViewInstanceRecord>,
}

impl ProjectedPageCatalog {
    pub fn find_class(&self, class_id: &str) -> Option<&ViewClassRecord> {
        let key = class_id.trim();
        self.classes.iter().find(|r| r.class.id == key)
    }

    pub fn find_class_or_user_slug(&self, class_id_or_slug: &str) -> Option<&ViewClassRecord> {
        let key = class_id_or_slug.trim();
        if let Some(hit) = self.find_class(key) {
            return Some(hit);
        }
        if !key.is_empty() && !key.starts_with("vc_") && !key.contains('.') {
            let cand = format!("vc_{key}");
            return self.find_class(&cand);
        }
        None
    }

    pub fn find_instance(&self, instance_id: &str) -> Option<&ViewInstanceRecord> {
        let key = instance_id.trim();
        self.instances.iter().find(|r| r.instance.id == key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FileStamp {
    len: u64,
    mtime_ns: u128,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(FileStamp {
        len: meta.len(),
        mtime_ns,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StorePluginRow {
    name: String,
    source: String,
    path: String,
    enabled: bool,
    removed: bool,
    version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogCacheKey {
    cfg_path: Option<PathBuf>,
    cfg_stamp: Option<FileStamp>,
    builtin_roots: Vec<(PathBuf, Option<FileStamp>)>,
    plugin_roots: Vec<(PathBuf, Option<FileStamp>)>,
    store_rows: Vec<StorePluginRow>,
    manifest_stamps: Vec<(PathBuf, Option<FileStamp>)>,
    view_file_stamps: Vec<(PathBuf, Option<FileStamp>)>,
    embedded_builtins: Vec<String>,
    suppress_ui_dir: bool,
    suppress_store_plugin_paths: bool,
}

struct CachedCatalogEntry {
    key: CatalogCacheKey,
    ui_validator_weak: Option<std::sync::Weak<dyn UiManifestValidator>>,
    catalog: Arc<ProjectedPageCatalog>,
}

static CATALOG_CACHE: OnceLock<Mutex<HashMap<String, CachedCatalogEntry>>> = OnceLock::new();
type ManifestDirCache = HashMap<PathBuf, (Option<FileStamp>, Vec<PathBuf>)>;
static MANIFEST_DIR_CACHE: OnceLock<Mutex<ManifestDirCache>> = OnceLock::new();

fn env_path_list(var: &str) -> Vec<PathBuf> {
    let Some(val) = std::env::var_os(var) else {
        return Vec::new();
    };
    std::env::split_paths(&val)
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

fn push_repo_builtin_roots(out: &mut Vec<PathBuf>, packages_dir: PathBuf) {
    let sibling_agent = packages_dir.parent().map(|repo| repo.join("agent"));
    push_unique_path(out, packages_dir);
    if let Some(agent_dir) = sibling_agent {
        if is_real_dir(&agent_dir) && is_real_file(&agent_dir.join("plugin.toml")) {
            push_unique_path(out, agent_dir);
        }
    }
}

fn default_builtin_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let resolved = std::fs::canonicalize(&exe).unwrap_or(exe);
        for anc in resolved.ancestors().skip(1).take(5) {
            let cand = anc.join("packages");
            if is_real_dir(&cand) && cand.join("views/plugin.toml").is_file() {
                push_repo_builtin_roots(&mut out, cand);
                break;
            }
        }
    }
    let compile_plugins = Path::new(env!("CARGO_MANIFEST_DIR")).parent().map(Path::to_path_buf);
    if let Some(cand) = compile_plugins {
        if is_real_dir(&cand) && cand.join("views/plugin.toml").is_file() {
            push_repo_builtin_roots(&mut out, cand);
        }
    }
    out
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

fn is_real_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
}

fn canon_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    let canon = canon_or_self(&path);
    if !out.iter().any(|p| canon_or_self(p) == canon) {
        out.push(path);
    }
}

fn cached_root_manifests(root: &Path) -> (Option<FileStamp>, Vec<PathBuf>) {
    let stamp = file_stamp(root);
    let cache = MANIFEST_DIR_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let g = lock_or_recover(cache);
        if let Some((prev_stamp, prev_list)) = g.get(root) {
            if prev_stamp == &stamp && stamp.is_some() {
                return (stamp, prev_list.clone());
            }
        }
    }
    let mut manifests = Vec::new();
    if root.file_name() == Some(OsStr::new("plugin.toml")) && is_real_file(root) {
        manifests.push(root.to_path_buf());
    } else if is_real_dir(root) {
        let direct = root.join("plugin.toml");
        if is_real_file(&direct) {
            manifests.push(direct);
        } else if let Ok(rd) = std::fs::read_dir(root) {
            for ent in rd.flatten() {
                let p = ent.path();
                if !is_real_dir(&p) {
                    continue;
                }
                let mf = p.join("plugin.toml");
                if is_real_file(&mf) {
                    manifests.push(mf);
                }
            }
        }
        manifests.sort();
    }
    let mut g = lock_or_recover(cache);
    if g.len() >= MAX_CATALOG_CACHE * 4 {
        g.clear();
    }
    g.insert(root.to_path_buf(), (stamp.clone(), manifests.clone()));
    (stamp, manifests)
}

fn read_store_plugin_rows(store: &dyn StoreBackend) -> Vec<StorePluginRow> {
    let Ok(snap) = store.read_snapshot(vec![StoreRead::TableQuery {
        table: PLUGINS_TABLE.to_string(),
        query: TableQuery {
            limit: Some(500),
            ..Default::default()
        },
    }]) else {
        return Vec::new();
    };
    let Some(StoreReadResult::TableRows(rows)) = snap.results.into_iter().next() else {
        return Vec::new();
    };
    let get_str = |r: &RowData, k: &str| match r.columns.get(k) {
        Some(SqlVal::Text(s)) => s.clone(),
        _ => String::new(),
    };
    let get_bool = |r: &RowData, k: &str, def: bool| match r.columns.get(k) {
        Some(SqlVal::Bool(b)) => *b,
        Some(SqlVal::Int(v)) => *v != 0,
        _ => def,
    };
    let mut out: Vec<StorePluginRow> = rows
        .into_iter()
        .map(|r| StorePluginRow {
            name: get_str(&r, "name"),
            source: get_str(&r, "source"),
            path: get_str(&r, "path"),
            enabled: get_bool(&r, "enabled", true),
            removed: get_bool(&r, "removed", false),
            version: r.version.unwrap_or(0),
        })
        .filter(|r| !r.name.is_empty())
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[derive(Default)]
struct ConfigSnapshot {
    root_obj: Option<Map<String, Value>>,
    policies: BTreeMap<String, PluginPolicyConfig>,
    stack_disabled: BTreeSet<String>,
    replaced: BTreeSet<String>,
    cmd_overridden: BTreeSet<String>,
    plugin_paths: Vec<PathBuf>,
    views_ui_dir: Option<PathBuf>,
}

const MAX_STACK_LABEL_LEN: usize = 64;

fn default_config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("impromptu/config.toml")
}

fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format!("invalid config in {}: {e}", path.display()))
}

fn resolve_stack_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let expanded = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(repo), Some(tail)) = (std::env::var("IMP_REPO_ROOT"), expanded.strip_prefix("//")) {
        return Some(Path::new(&repo).join(tail));
    }
    Some(PathBuf::from(expanded.as_ref()))
}

fn validate_stack_label(label: &str) -> Result<(), String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("stack entry label must not be empty".into());
    }
    if trimmed.len() > MAX_STACK_LABEL_LEN {
        return Err(format!(
            "stack entry label '{trimmed}' exceeds {MAX_STACK_LABEL_LEN} characters"
        ));
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return Err("stack entry label must not be empty".into());
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "stack entry label '{trimmed}' must start with a lowercase ASCII letter or digit"
        ));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(format!(
            "stack entry label '{trimmed}' must contain only lowercase ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(())
}

fn merge_config_leaf_keys(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(ov_map)) => {
            for (k, v) in ov_map {
                if let Some(existing) = base_map.get_mut(k) {
                    merge_config_leaf_keys(existing, v);
                } else {
                    base_map.insert(k.clone(), v.clone());
                }
            }
        }
        (dst, src) => *dst = src.clone(),
    }
}

fn parse_stack_cmd_array(val: &Value) -> Option<Vec<String>> {
    let arr = val.get("cmd")?.as_array()?;
    let cmd: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    (!cmd.is_empty()).then_some(cmd)
}

fn has_file_with_ext_ci(dir: &Path, exts: &[&str]) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().map(|e| e.path()).any(|p| {
        p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| exts.iter().any(|want| ext.eq_ignore_ascii_case(want)))
    })
}

fn is_declarative_stack_plugin(plugin_dir: &Path) -> bool {
    plugin_dir.join("SKILL.md").is_file()
        || plugin_dir.join("ui/theme.css").is_file()
        || has_file_with_ext_ci(&plugin_dir.join("themes"), &["css"])
        || has_file_with_ext_ci(&plugin_dir.join("ui/layouts"), &["json", "jsonc"])
        || has_file_with_ext_ci(&plugin_dir.join("layouts"), &["json", "jsonc"])
}

fn stack_plugin_enabled_in_config(config: &Value, name: &str) -> bool {
    if let Some(disabled) = config
        .get("plugins")
        .and_then(|p| p.get("disabled"))
        .and_then(Value::as_array)
    {
        if disabled.iter().any(|v| v.as_str() == Some(name)) {
            return false;
        }
    }
    if let Some(en) = config
        .get("plugins")
        .and_then(|p| p.get(name))
        .and_then(|p| p.get("enabled"))
        .and_then(Value::as_bool)
    {
        return en;
    }
    if let Some(en) = config
        .get(name)
        .and_then(|p| p.get("enabled"))
        .and_then(Value::as_bool)
    {
        return en;
    }
    true
}

struct StackPluginState {
    cmd: Option<Vec<String>>,
    cmd_overridden: bool,
    enabled: bool,
}

fn insert_stack_plugin(
    plugins: &mut BTreeMap<String, StackPluginState>,
    name: String,
    cmd: Option<Vec<String>>,
) {
    let cmd_overridden = plugins.remove(&name).is_some_and(|prev| match (&cmd, &prev.cmd) {
        (Some(new_cmd), Some(prev_cmd)) => new_cmd != prev_cmd,
        (Some(_), None) => true,
        (None, _) => false,
    });
    plugins.insert(
        name,
        StackPluginState {
            cmd,
            cmd_overridden,
            enabled: true,
        },
    );
}

fn resolve_stack_plugin_flags(
    root_val: &Value,
    cfg_dir: Option<&Path>,
) -> Result<BTreeMap<String, StackPluginState>, String> {
    let Some(raw_stack) = root_val.get("stack") else {
        return Ok(BTreeMap::new());
    };
    let arr = raw_stack
        .as_array()
        .ok_or_else(|| "config key 'stack' must be an array of [[stack]] tables".to_string())?;
    if arr.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut seen_labels = BTreeSet::new();
    let mut layer_paths = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            format!("stack[{idx}] must be a table with 'label' and optional 'path'")
        })?;
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| format!("stack[{idx}] missing string 'label'"))?
            .to_string();
        validate_stack_label(&label)?;
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate [[stack]] label '{label}'"));
        }
        let path = match obj.get("path") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let resolved = resolve_stack_path(raw)
                    .ok_or_else(|| format!("stack[{idx}] ('{label}') has invalid path '{raw}'"))?;
                Some(if resolved.is_relative() {
                    cfg_dir.map_or(resolved.clone(), |base| base.join(&resolved))
                } else {
                    resolved
                })
            }
            Some(_) => {
                return Err(format!("stack[{idx}] ('{label}') field 'path' must be a string"));
            }
        };
        layer_paths.push(path);
    }

    let mut merged_cfg = Value::Object(Map::new());
    let mut plugins = BTreeMap::new();
    for root in layer_paths.into_iter().flatten() {
        if !root.is_dir() {
            continue;
        }
        let cfg_path = root.join("config.toml");
        if cfg_path.is_file() {
            let mut layer_cfg = load_config_json(&cfg_path)?;
            if let Some(obj) = layer_cfg.as_object_mut() {
                obj.remove("stack");
            }
            merge_config_leaf_keys(&mut merged_cfg, &layer_cfg);
        }
        let plugins_dir = root.join("plugins");
        if !plugins_dir.is_dir() {
            continue;
        }
        let rd = std::fs::read_dir(&plugins_dir)
            .map_err(|e| format!("failed to read '{}': {e}", plugins_dir.display()))?;
        let mut child_dirs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        child_dirs.sort();
        for pdir in child_dirs {
            let Some(dir_name) = pdir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let manifest_path = pdir.join("plugin.toml");
            if manifest_path.is_file() {
                let raw = std::fs::read_to_string(&manifest_path)
                    .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
                let manifest: Value = parse_toml_str(&raw)?;
                let name = manifest
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!("manifest '{}' missing string 'name'", manifest_path.display())
                    })?;
                if dir_name.trim().is_empty()
                    || dir_name.contains('/')
                    || dir_name.contains('\\')
                    || dir_name == "."
                    || dir_name == ".."
                    || dir_name != name
                {
                    return Err(format!(
                        "plugin directory '{dir_name}' does not match manifest name '{name}' in {}",
                        manifest_path.display()
                    ));
                }
                insert_stack_plugin(&mut plugins, name.to_string(), parse_stack_cmd_array(&manifest));
            } else if is_declarative_stack_plugin(&pdir) {
                insert_stack_plugin(&mut plugins, dir_name.to_string(), None);
            }
        }
    }
    for (name, state) in &mut plugins {
        state.enabled = stack_plugin_enabled_in_config(&merged_cfg, name);
    }
    Ok(plugins)
}

impl ConfigSnapshot {
    fn load(cfg_path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = cfg_path else {
            return Ok(Self::default());
        };
        if !cp.exists() {
            return Ok(Self::default());
        }
        let root_val = load_config_json(cp)?;
        let Some(root_obj) = root_val.as_object() else {
            return Err(format!("invalid config in {}: expected table", cp.display()));
        };
        reject_legacy_plugin_config_keys(root_obj, Some(cp))?;
        let mut snap = Self {
            root_obj: Some(root_obj.clone()),
            ..Default::default()
        };
        let base_dir = cp.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(plugins_obj) = root_obj.get("plugins").and_then(Value::as_object) {
            for (name, val) in plugins_obj {
                if RESERVED_PLUGINS_TABLE_KEYS.contains(&name.as_str()) {
                    continue;
                }
                let Some(tbl) = val.as_object() else {
                    continue;
                };
                if tbl.get("replace").and_then(Value::as_bool) == Some(true) {
                    snap.replaced.insert(name.clone());
                }
                if tbl.get("cmd").is_some_and(|v| !v.is_null()) {
                    snap.cmd_overridden.insert(name.clone());
                }
            }
            if let Some(v_ui) = plugins_obj
                .get(PLUGIN_NAME)
                .and_then(Value::as_object)
                .and_then(|t| t.get("ui_dir"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let p = PathBuf::from(v_ui);
                snap.views_ui_dir = Some(if p.is_relative() {
                    base_dir.map_or(p.clone(), |b| b.join(&p))
                } else {
                    p
                });
            }
        }
        let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
            None => PluginsConfig::default(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid [plugins] in {}: {e}", cp.display()))?,
        };
        for raw_p in &section.paths {
            let p = PathBuf::from(raw_p);
            let resolved = if p.is_relative() {
                base_dir.map_or(p.clone(), |b| b.join(&p))
            } else {
                p
            };
            push_unique_path(&mut snap.plugin_paths, resolved);
        }
        snap.policies = section.parse_policies()?;
        for (name, pol) in &snap.policies {
            if pol.cmd.is_some() {
                snap.cmd_overridden.insert(name.clone());
            }
        }
        if let Ok(resolved) = resolve_stack_plugin_flags(&root_val, base_dir) {
            for (name, unit) in resolved {
                if !unit.enabled {
                    snap.stack_disabled.insert(name.clone());
                }
                if unit.cmd_overridden {
                    snap.cmd_overridden.insert(name);
                }
            }
        }
        Ok(snap)
    }

    fn is_downgraded(&self, plugin: &str) -> bool {
        self.replaced.contains(plugin) || self.cmd_overridden.contains(plugin)
    }

    fn policy_for(&self, plugin: &str, default_grant: bool) -> PluginPolicyConfig {
        self.policies
            .get(plugin)
            .cloned()
            .unwrap_or_else(|| PluginPolicyConfig {
                grant_manifest: default_grant,
                ..Default::default()
            })
    }
}

fn is_repo_local_dot_impromptu(path: &Path) -> bool {
    let has = |p: &Path| {
        p.components()
            .any(|c| matches!(c, Component::Normal(s) if s == OsStr::new(".impromptu")))
    };
    has(path) || std::fs::canonicalize(path).ok().is_some_and(|c| has(&c))
}

fn is_operator_config_dir(path: &Path, cfg_path: Option<&Path>) -> bool {
    let canon = canon_or_self(path);
    let mut prev_cfg = false;
    for comp in canon.components() {
        if let Component::Normal(seg) = comp {
            if prev_cfg && seg == OsStr::new("impromptu") {
                return true;
            }
            prev_cfg = seg == OsStr::new(".config");
        } else {
            prev_cfg = false;
        }
    }
    let def_cfg = default_config_path();
    if let Some(dir) = def_cfg.parent().filter(|d| !d.as_os_str().is_empty()) {
        if canon.starts_with(canon_or_self(dir)) {
            return true;
        }
    }
    if let Some(cp) = cfg_path {
        if let Some(dir) = cp.parent().filter(|d| !d.as_os_str().is_empty()) {
            let ui_sub = canon_or_self(dir).join("ui");
            if canon.starts_with(ui_sub) {
                return true;
            }
        }
    }
    false
}

fn resolve_embedded_assets_root_from(raw: Option<&str>) -> Option<PathBuf> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| PathBuf::from(s).join("packages"))
        .filter(|p| {
            is_real_dir(p) || p.parent().is_some_and(|repo| is_real_dir(&repo.join("agent")))
        })
}

fn resolve_staged_plugin_dir(embedded_assets_root: Option<&Path>, name: &str) -> PathBuf {
    embedded_assets_root
        .and_then(|r| {
            if name == "agents" && r.file_name() == Some(OsStr::new("packages")) {
                r.parent().map(|repo| repo.join("agent"))
            } else {
                is_real_dir(r).then(|| r.join(name))
            }
        })
        .filter(|d| is_real_dir(d))
        .unwrap_or_default()
}

/// Loads (or returns from stamp-verified cache) the projected built-in & plugin page catalog.
pub fn load_projected_page_catalog(
    store: &dyn StoreBackend,
    ctx: &PageCatalogContext,
) -> Arc<ProjectedPageCatalog> {
    if !ctx.is_active() {
        return Arc::new(ProjectedPageCatalog::default());
    }
    let cfg_path = ctx.config_path.clone();
    let cfg_stamp = cfg_path.as_deref().and_then(file_stamp);
    let store_rows = read_store_plugin_rows(store);
    let mut embedded_builtins: Vec<String> = if ctx.discover_default_builtins {
        registered_builtin_plugins()
            .into_iter()
            .filter(|e| e.manifest_toml.is_some())
            .map(|e| e.name)
            .collect()
    } else {
        Vec::new()
    };
    embedded_builtins.sort();
    let embedded_assets_root = if ctx.discover_default_builtins && ctx.builtin_roots.is_empty() {
        resolve_embedded_assets_root_from(std::env::var("IMP_UI_ASSETS_ROOT").ok().as_deref())
    } else {
        None
    };
    let ui_validator_ptr = ctx
        .ui_validator
        .as_ref()
        .map(|v| Arc::as_ptr(v) as *const () as usize);
    let slot_key = format!(
        "{}|{:?}|{:?}|{:?}|{}|{}|{:?}|{}|{:?}",
        cfg_path.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
        ctx.builtin_roots,
        ctx.plugin_roots,
        ctx.ui_dir,
        ctx.suppress_ui_dir,
        ctx.suppress_store_plugin_paths,
        embedded_assets_root,
        ctx.discover_default_builtins,
        ui_validator_ptr,
    );
    let cache = CATALOG_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cfg_stamp_stable = cfg_path
        .as_deref()
        .is_none_or(|cp| cfg_stamp.is_some() || std::fs::symlink_metadata(cp).is_err());
    if cfg_stamp_stable {
        let g = lock_or_recover(cache);
        if let Some(hit) = g.get(&slot_key) {
            let stamps_ok = |list: &[(PathBuf, Option<FileStamp>)]| {
                list.iter().all(|(p, st)| file_stamp(p).as_ref() == st.as_ref())
            };
            let validator_matches = match (&hit.ui_validator_weak, &ctx.ui_validator) {
                (None, None) => true,
                (Some(w), Some(cur)) => w.upgrade().is_some_and(|prev| Arc::ptr_eq(&prev, cur)),
                _ => false,
            };
            if hit.key.cfg_path == cfg_path
                && hit.key.cfg_stamp == cfg_stamp
                && hit.key.suppress_ui_dir == ctx.suppress_ui_dir
                && hit.key.suppress_store_plugin_paths == ctx.suppress_store_plugin_paths
                && validator_matches
                && hit.key.store_rows == store_rows
                && hit.key.embedded_builtins == embedded_builtins
                && stamps_ok(&hit.key.builtin_roots)
                && stamps_ok(&hit.key.plugin_roots)
                && stamps_ok(&hit.key.manifest_stamps)
                && stamps_ok(&hit.key.view_file_stamps)
            {
                return Arc::clone(&hit.catalog);
            }
        }
    }
    let Ok(cfg_snap) = ConfigSnapshot::load(cfg_path.as_deref()) else {
        // Fail closed on malformed config.toml.
        return Arc::new(ProjectedPageCatalog::default());
    };

    let mut builtin_roots = Vec::new();
    for r in &ctx.builtin_roots {
        push_unique_path(&mut builtin_roots, r.clone());
    }
    if ctx.discover_default_builtins && builtin_roots.is_empty() {
        for r in default_builtin_roots() {
            push_unique_path(&mut builtin_roots, r);
        }
    }
    let mut plugin_roots = Vec::new();
    for r in &ctx.plugin_roots {
        push_unique_path(&mut plugin_roots, r.clone());
    }
    for r in &cfg_snap.plugin_paths {
        push_unique_path(&mut plugin_roots, r.clone());
    }

    let mut builtin_root_stamps = Vec::with_capacity(builtin_roots.len());
    let mut manifest_candidates: Vec<(PathBuf, bool)> = Vec::new();
    for r in &builtin_roots {
        let (st, mfs) = cached_root_manifests(r);
        builtin_root_stamps.push((r.clone(), st));
        for mf in mfs {
            manifest_candidates.push((mf, true));
        }
    }
    let mut plugin_root_stamps = Vec::with_capacity(plugin_roots.len());
    for r in &plugin_roots {
        let (st, mfs) = cached_root_manifests(r);
        plugin_root_stamps.push((r.clone(), st));
        for mf in mfs {
            manifest_candidates.push((mf, false));
        }
    }
    if !ctx.suppress_store_plugin_paths {
        for row in &store_rows {
            if row.enabled && !row.removed && !row.path.is_empty() {
                let p = PathBuf::from(&row.path);
                let mf = if p.file_name() == Some(OsStr::new("plugin.toml")) {
                    p
                } else {
                    p.join("plugin.toml")
                };
                let is_builtin = row.source == "builtin"
                    && mf.parent().is_some_and(|d| {
                        let cd = canon_or_self(d);
                        builtin_roots.iter().any(|br| cd.starts_with(canon_or_self(br)))
                    });
                manifest_candidates.push((mf, is_builtin));
            }
        }
    }

    let mut manifest_stamps: Vec<(PathBuf, Option<FileStamp>)> = manifest_candidates
        .iter()
        .map(|(mf, _)| (mf.clone(), file_stamp(mf)))
        .collect();
    manifest_stamps.sort_by(|a, b| a.0.cmp(&b.0));
    manifest_stamps.dedup_by(|a, b| a.0 == b.0);

    let mut watched_view_paths: Vec<PathBuf> = Vec::new();
    let effective_ui_dir = if ctx.suppress_ui_dir {
        None
    } else {
        ctx.ui_dir
            .clone()
            .or_else(|| cfg_snap.views_ui_dir.clone())
            .or_else(|| ViewsConfig::default().effective_ui_dir(cfg_path.as_deref()))
    };
    let built = Arc::new(build_projected_catalog(
        &CatalogBuildInput {
            cfg_snap: &cfg_snap,
            cfg_path: cfg_path.as_deref(),
            builtin_roots: &builtin_roots,
            store_rows: &store_rows,
            candidates: &manifest_candidates,
            ui_dir: effective_ui_dir.as_deref(),
            embedded_assets_root: embedded_assets_root.as_deref(),
            include_embedded: ctx.discover_default_builtins,
            suppress_store_plugin_paths: ctx.suppress_store_plugin_paths,
            ui_validator: ctx.ui_validator.as_deref(),
        },
        &mut watched_view_paths,
    ));
    watched_view_paths.sort();
    watched_view_paths.dedup();
    let view_file_stamps: Vec<(PathBuf, Option<FileStamp>)> = watched_view_paths
        .into_iter()
        .map(|p| {
            let st = file_stamp(&p);
            (p, st)
        })
        .collect();
    let key = CatalogCacheKey {
        cfg_path: cfg_path.clone(),
        cfg_stamp,
        builtin_roots: builtin_root_stamps,
        plugin_roots: plugin_root_stamps,
        store_rows: store_rows.clone(),
        manifest_stamps,
        view_file_stamps,
        embedded_builtins,
        suppress_ui_dir: ctx.suppress_ui_dir,
        suppress_store_plugin_paths: ctx.suppress_store_plugin_paths,
    };
    let ui_validator_weak = ctx.ui_validator.as_ref().map(Arc::downgrade);
    let mut g = lock_or_recover(cache);
    if g.len() >= MAX_CATALOG_CACHE {
        g.clear();
    }
    g.insert(
        slot_key,
        CachedCatalogEntry {
            key,
            ui_validator_weak,
            catalog: Arc::clone(&built),
        },
    );
    built
}

#[derive(Default, Deserialize)]
struct RawManifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    distribution: Option<String>,
    #[serde(default)]
    ui: Option<RawUiSection>,
    #[serde(default)]
    widgets: Vec<impromptu_core::plugin::WidgetDecl>,
}

#[derive(Default, Deserialize)]
struct RawUiSection {
    #[serde(default)]
    entry: Option<String>,
    #[serde(default)]
    capabilities: Option<RawCapabilities>,
    #[serde(default)]
    blocks: Vec<RawBlockDecl>,
    #[serde(default)]
    pages: Vec<RawPageDecl>,
    #[serde(default)]
    views: Vec<Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUiViewDecl {
    id: String,
    spec_ref: String,
    #[serde(default)]
    paradigm: Option<String>,
    #[serde(default)]
    page: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    surfaces: Vec<String>,
    #[serde(default)]
    default_size_slot: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
struct RawCapabilities {
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    reads: Option<Vec<String>>,
    #[serde(default)]
    writes: Option<Vec<String>>,
}

#[derive(Clone, Default, Deserialize)]
struct RawBlockDecl {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    capabilities: Option<RawCapabilities>,
    #[serde(default)]
    representations: Vec<RawBlockRepr>,
}

#[derive(Clone, Default, Deserialize)]
struct RawBlockRepr {
    #[serde(default)]
    paradigm: String,
    #[serde(default)]
    display_modes: Vec<String>,
    #[serde(default)]
    size_slots: Vec<String>,
    #[serde(default)]
    offline: Option<String>,
    #[serde(default)]
    entry: Option<String>,
    #[serde(default)]
    spec_ref: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
struct RawPageDecl {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    nav: Option<String>,
    #[serde(default)]
    nav_order: i32,
    #[serde(default)]
    nav_widget: Option<String>,
    #[serde(default)]
    default_priority: Option<i32>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    layout: Option<String>,
    #[serde(default)]
    widget: Option<String>,
    #[serde(default)]
    detail_widget: Option<String>,
    #[serde(default)]
    detail_title: Option<String>,
    #[serde(default)]
    detail_param: Option<String>,
    #[serde(default)]
    frame_entry: Option<String>,
    #[serde(default)]
    detail_frame_entry: Option<String>,
    #[serde(default)]
    split: Option<RawSplitDecl>,
    #[serde(default)]
    params: Vec<String>,
    #[serde(default)]
    param_defaults: BTreeMap<String, String>,
    #[serde(default)]
    scope_param: Option<String>,
    #[serde(default)]
    filter_params: Vec<String>,
    #[serde(default)]
    keep_inactive_filters: bool,
    #[serde(default)]
    unwind_params: Vec<String>,
    #[serde(default)]
    aliases: Vec<RawAliasDecl>,
    #[serde(default)]
    aux_views: Vec<RawAuxViewDecl>,
    #[serde(default)]
    slash: Option<String>,
    #[serde(default)]
    slash_arg_param: Option<String>,
    #[serde(default)]
    omnibox: bool,
    #[serde(default)]
    focus: bool,
    #[serde(default)]
    search: Option<RawSearchDecl>,
    #[serde(default)]
    offline: Option<RawOfflineDecl>,
}

#[derive(Clone, Default, Deserialize)]
struct RawSplitDecl {
    #[serde(default)]
    ratios: Option<[f64; 2]>,
    #[serde(default)]
    min_sizes_px: Option<[u32; 2]>,
    #[serde(default)]
    persist_key: Option<String>,
    #[serde(default)]
    allow_swap_float: bool,
    #[serde(default)]
    drawer_below_px: Option<u32>,
    #[serde(default)]
    stack_below_px: Option<u32>,
}

#[derive(Clone, Default, Deserialize)]
struct RawAliasDecl {
    #[serde(default)]
    id: String,
    #[serde(default)]
    params: BTreeMap<String, String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    slash: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
struct RawAuxViewDecl {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    contexts: Vec<String>,
    #[serde(default)]
    paradigm: Option<String>,
    #[serde(default)]
    block: Option<String>,
    #[serde(default)]
    spec_ref: Option<String>,
    #[serde(default)]
    size_slot: Option<String>,
    #[serde(default)]
    max_rows: Option<u8>,
}

#[derive(Clone, Default, Deserialize)]
struct RawSearchDecl {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    placeholder: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
struct RawOfflineDecl {
    #[serde(default)]
    node_tag_tiers: Vec<Vec<String>>,
    #[serde(default)]
    row_table_tiers: Vec<Vec<String>>,
    #[serde(default)]
    row_budget_pct: u8,
    #[serde(default)]
    edge_budget_pct: u8,
}

fn is_valid_page_id(raw: &str) -> bool {
    let b = raw.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_PAGE_ID_LEN
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        && !RESERVED_PAGE_IDS.contains(&raw)
}

fn is_safe_dist_entry(plugin_dir: &Path, rel: &str) -> bool {
    if plugin_dir.as_os_str().is_empty()
        || !rel.starts_with("ui/dist/")
        || !(rel.ends_with(".js") || rel.ends_with(".mjs"))
    {
        return false;
    }
    let p = Path::new(rel);
    if p.components()
        .any(|c| !matches!(c, Component::Normal(s) if !s.to_string_lossy().starts_with('.')))
    {
        return false;
    }
    let mut cur = plugin_dir.to_path_buf();
    for comp in p.components() {
        cur.push(comp);
        let Ok(meta) = std::fs::symlink_metadata(&cur) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
    }
    cur.is_file()
}

struct ManifestRingInput<'a> {
    plugin: &'a str,
    raw_toml: &'a str,
    raw: &'a RawManifest,
    plugin_dir: &'a Path,
    is_builtin_candidate: bool,
    builtin_roots: &'a [PathBuf],
    cfg_path: Option<&'a Path>,
    cfg_snap: &'a ConfigSnapshot,
}

fn resolve_manifest_ring(inp: &ManifestRingInput<'_>) -> Option<(ViewTrustRing, ViewOrigin, bool)> {
    let ManifestRingInput {
        plugin,
        raw_toml,
        raw,
        plugin_dir,
        is_builtin_candidate,
        builtin_roots,
        cfg_path,
        cfg_snap,
    } = *inp;
    let canon_dir = canon_or_self(plugin_dir);
    let builtin_ring = if is_builtin_candidate {
        let primary = builtin_roots.first().map(|r| canon_or_self(r));
        let primary_agent = primary
            .as_ref()
            .filter(|p| p.file_name() == Some(OsStr::new("packages")))
            .and_then(|p| p.parent())
            .map(|repo| canon_or_self(&repo.join("agent")));
        builtin_roots.iter().find_map(|br| {
            let cbr = canon_or_self(br);
            let is_primary =
                primary.as_ref() == Some(&cbr) || primary_agent.as_ref() == Some(&cbr);
            canon_dir.starts_with(&cbr).then_some(if is_primary {
                ViewTrustRing::Ring1a
            } else {
                ViewTrustRing::Ring1b
            })
        })
    } else {
        None
    };
    let ext_only = raw
        .distribution
        .as_deref()
        .is_some_and(|d| d.trim() == "external-only");
    // `views` itself carries `distribution = "external-only"` in `plugin.toml` while being the
    // compiled first-party crate executing this catalog (still requiring `builtin_ring` and no
    // `cmd`/replace downgrade; HTTP remains host-authoritative via `embedded_plugin_assets`).
    let compiled_ext =
        !ext_only || plugin == PLUGIN_NAME || lookup_builtin_plugin(plugin).is_some();
    let ring = if is_repo_local_dot_impromptu(plugin_dir) {
        ViewTrustRing::Ring3b
    } else if let Some(br) = builtin_ring.filter(|_| compiled_ext && !cfg_snap.is_downgraded(plugin))
    {
        br
    } else if cfg_snap.replaced.contains(plugin) || is_operator_config_dir(plugin_dir, cfg_path) {
        ViewTrustRing::Ring3a
    } else {
        ViewTrustRing::Ring2
    };

    let pol = cfg_snap.policy_for(plugin, ring.is_first_party());
    let spec =
        plugin_spec_from_manifest_toml(plugin, raw_toml, plugin_dir.join("plugin.toml"), &pol)
            .ok()?;
    if spec.name != plugin
        || !is_spec_enabled_in_config(&spec, cfg_snap.root_obj.as_ref(), None, None)
    {
        return None;
    }
    let widgets_granted = spec.allowed.allows(Capability::Widgets);
    let origin = if ring == ViewTrustRing::Ring1a {
        ViewOrigin::Builtin
    } else {
        ViewOrigin::Plugin
    };
    Some((ring, origin, widgets_granted))
}

struct CatalogBuildInput<'a> {
    cfg_snap: &'a ConfigSnapshot,
    cfg_path: Option<&'a Path>,
    builtin_roots: &'a [PathBuf],
    store_rows: &'a [StorePluginRow],
    candidates: &'a [(PathBuf, bool)],
    ui_dir: Option<&'a Path>,
    embedded_assets_root: Option<&'a Path>,
    include_embedded: bool,
    suppress_store_plugin_paths: bool,
    ui_validator: Option<&'a dyn UiManifestValidator>,
}

fn build_projected_catalog(
    inp: &CatalogBuildInput<'_>,
    watched: &mut Vec<PathBuf>,
) -> ProjectedPageCatalog {
    let CatalogBuildInput {
        cfg_snap,
        cfg_path,
        builtin_roots,
        store_rows,
        candidates,
        ui_dir,
        embedded_assets_root,
        include_embedded,
        suppress_store_plugin_paths,
        ui_validator,
    } = *inp;
    let mut store_disabled = BTreeSet::new();
    let mut store_by_name: BTreeMap<&str, &StorePluginRow> = BTreeMap::new();
    for row in store_rows {
        store_by_name.insert(row.name.as_str(), row);
        if !row.enabled || row.removed {
            store_disabled.insert(row.name.as_str());
        }
    }

    // Group candidates by verified plugin directory, honoring non-1P replacements over builtins.
    struct SelectedPlugin {
        name: String,
        dir: PathBuf,
        raw: RawManifest,
        ring: ViewTrustRing,
        origin: ViewOrigin,
        widgets_granted: bool,
        embedded: bool,
    }
    let mut selected: BTreeMap<String, SelectedPlugin> = BTreeMap::new();
    let mut seen_dirs = BTreeSet::new();
    // Prefer explicit non-builtin overrides when `replace = true` / `cmd` overridden; otherwise
    // builtin roots cannot be shadowed by external Ring 2 plugins.
    for &(ref mf, is_builtin_cand) in candidates {
        let Some(dir) = mf.parent().map(Path::to_path_buf) else {
            continue;
        };
        let canon = canon_or_self(&dir);
        if !seen_dirs.insert((canon, is_builtin_cand)) || !is_real_file(mf) {
            continue;
        }
        let Ok(raw_toml) = std::fs::read_to_string(mf) else {
            continue;
        };
        let Ok(raw) = parse_toml_str::<RawManifest>(&raw_toml) else {
            continue;
        };
        let name = raw.name.trim().to_string();
        if name.is_empty()
            || !is_valid_plugin_ident(&name)
            || cfg_snap.stack_disabled.contains(&name)
            || store_disabled.contains(name.as_str())
        {
            continue;
        }
        // If a store row pins a different path for an overridden plugin, skip stale builtin candidate.
        if !suppress_store_plugin_paths && is_builtin_cand && cfg_snap.is_downgraded(&name) {
            if let Some(row) = store_by_name.get(name.as_str()) {
                if !row.path.is_empty() {
                    let rp = PathBuf::from(&row.path);
                    let rdir = if rp.file_name() == Some(OsStr::new("plugin.toml")) {
                        rp.parent().map(Path::to_path_buf)
                    } else {
                        Some(rp)
                    };
                    if let Some(rd) = rdir {
                        if canon_or_self(&rd) != canon_or_self(&dir) {
                            continue;
                        }
                    }
                }
            }
        }
        let Some((ring, origin, widgets_granted)) = resolve_manifest_ring(&ManifestRingInput {
            plugin: &name,
            raw_toml: &raw_toml,
            raw: &raw,
            plugin_dir: &dir,
            is_builtin_candidate: is_builtin_cand,
            builtin_roots,
            cfg_path,
            cfg_snap,
        }) else {
            continue;
        };
        if let Some(prev) = selected.get(&name) {
            // Never let a non-1P plugin shadow a verified Ring 1 builtin.
            if prev.ring.is_first_party() {
                continue;
            }
        }
        selected.insert(
            name.clone(),
            SelectedPlugin {
                name,
                dir,
                raw,
                ring,
                origin,
                widgets_granted,
                embedded: false,
            },
        );
    }

    // Fallback to compiled-in `BuiltinEntry` manifests when running as a standalone binary without
    // an adjacent `plugins/` checkout on disk (mirrors `derive_embedded_provenance` in `ui/`).
    if include_embedded {
        let mut embedded_manifests: Vec<(String, &'static str)> = registered_builtin_plugins()
            .into_iter()
            .filter_map(|e| e.manifest_toml.map(|m| (e.name, m)))
            .collect();
        if !embedded_manifests.iter().any(|(n, _)| n.trim() == PLUGIN_NAME) {
            embedded_manifests.push((PLUGIN_NAME.to_string(), VIEWS_PLUGIN_TOML));
        }
        for (raw_name, raw_toml) in embedded_manifests {
            let name = raw_name.trim().to_string();
            if name.is_empty()
                || !is_valid_plugin_ident(&name)
                || cfg_snap.stack_disabled.contains(&name)
                || store_disabled.contains(name.as_str())
                || selected
                    .get(&name)
                    .is_some_and(|p| p.ring.is_first_party() || cfg_snap.is_downgraded(&name))
            {
                continue;
            }
            let Ok(raw) = parse_toml_str::<RawManifest>(raw_toml) else {
                continue;
            };
            let ring = if cfg_snap.replaced.contains(&name) {
                ViewTrustRing::Ring3a
            } else if cfg_snap.cmd_overridden.contains(&name) {
                ViewTrustRing::Ring2
            } else {
                ViewTrustRing::Ring1a
            };
            let pol = cfg_snap.policy_for(&name, ring.is_first_party());
            let Ok(spec) = plugin_spec_from_manifest_toml(&name, raw_toml, PathBuf::new(), &pol)
            else {
                continue;
            };
            if spec.name != name
                || !is_spec_enabled_in_config(&spec, cfg_snap.root_obj.as_ref(), None, None)
            {
                continue;
            }
            let widgets_granted = spec.allowed.allows(Capability::Widgets);
            let origin = if ring == ViewTrustRing::Ring1a {
                ViewOrigin::Builtin
            } else {
                ViewOrigin::Plugin
            };
            let staged_dir = resolve_staged_plugin_dir(embedded_assets_root, &name);
            selected.insert(
                name.clone(),
                SelectedPlugin {
                    name,
                    dir: staged_dir,
                    raw,
                    ring,
                    origin,
                    widgets_granted,
                    embedded: true,
                },
            );
        }
    }

    // Collect pages across enabled plugins and resolve cross-plugin page_id collisions deterministically
    // by `(!(first_party && plugin == "workbench"), !first_party, plugin_name, decl_idx)` (matching
    // `clients/web/src/mvp_pages.rs` 1:1 so Ring 2 pages never win tie-breaks over Ring 1 pages).
    let mut plugins_vec: Vec<SelectedPlugin> = selected.into_values().collect();
    plugins_vec.sort_by(|a, b| {
        (
            !(a.ring.is_first_party() && a.name == "workbench"),
            !a.ring.is_first_party(),
            a.name.as_str(),
        )
            .cmp(&(
                !(b.ring.is_first_party() && b.name == "workbench"),
                !b.ring.is_first_party(),
                b.name.as_str(),
            ))
    });
    let mut claimed_pages = BTreeSet::new();
    let mut claimed_ids = BTreeSet::new();
    let mut paired_by_plugin: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut classes = Vec::new();
    let mut instances = Vec::new();
    for plug in &plugins_vec {
        let Some(ref ui) = plug.raw.ui else {
            continue;
        };
        if ui.pages.is_empty() {
            continue;
        }
        let has_entry = plugin_has_module_entry(&plug.dir, plug.embedded, ui.entry.as_deref());
        let pctx = PluginPageCtx {
            plugin: &plug.name,
            plugin_dir: &plug.dir,
            ring: plug.ring,
            origin: plug.origin,
            widgets_granted: plug.widgets_granted,
            has_entry,
            blocks: &ui.blocks,
            ui_caps: ui.capabilities.as_ref(),
        };
        for page in ui.pages.iter().take(MAX_PAGES_PER_PLUGIN) {
            if let Some((cls, inst, _)) = project_single_page(&pctx, page) {
                if !claimed_pages.insert(cls.class.slug.clone()) {
                    continue;
                }
                let paired = paired_by_plugin.entry(plug.name.clone()).or_default();
                for w in [&page.widget, &page.detail_widget, &page.nav_widget]
                    .into_iter()
                    .flatten()
                {
                    let wt = w.trim();
                    if !wt.is_empty() {
                        paired.insert(wt.to_string());
                    }
                }
                claimed_ids.insert(cls.class.id.clone());
                classes.push(cls);
                instances.push(inst);
            }
        }
    }

    // Pass 2: prebuilt declarative views (`spec_ref` on `[[ui.blocks]]`, `ui/views/*.view.json`,
    // `widgets/*.view.json`, `mode = "spec"` `[[widgets]]`) + standalone non-chrome `[[ui.blocks]]`
    // and `[[widgets]]` (`imp.frame@1` gated on `Capability::Widgets`, `imp.module@1` Ring-1 only).
    let mut claimed_block_kinds = BTreeSet::new();
    for plug in &plugins_vec {
        let paired = paired_by_plugin.get(&plug.name);
        project_plugin_prebuilt_views(
            &PluginPrebuiltInput {
                name: &plug.name,
                dir: &plug.dir,
                ring: plug.ring,
                origin: plug.origin,
                widgets_granted: plug.widgets_granted,
                embedded: plug.embedded,
                ui: plug.raw.ui.as_ref(),
                widgets: &plug.raw.widgets,
                paired_blocks: paired,
                ui_validator,
            },
            &mut claimed_block_kinds,
            &mut claimed_ids,
            &mut classes,
            watched,
        );
    }

    // Pass 3: unmirrored `<ui_dir>/widgets/*.view.json` (ignores `.trash/` & `exports/`; Store
    // `vc_<slug>` deduplication happens against live Store rows in `class_list`/`class_get`).
    if let Some(udir) = ui_dir {
        project_unmirrored_user_widget_views(
            udir,
            ui_validator,
            &mut claimed_ids,
            &mut classes,
            watched,
        );
    }

    classes.sort_by(|a, b| {
        a.class
            .slug
            .cmp(&b.class.slug)
            .then_with(|| a.class.id.cmp(&b.class.id))
    });
    instances.sort_by(|a, b| {
        a.instance
            .placement
            .order
            .cmp(&b.instance.placement.order)
            .then_with(|| a.instance.id.cmp(&b.instance.id))
    });
    ProjectedPageCatalog { classes, instances }
}

fn plugin_has_module_entry(dir: &Path, embedded: bool, raw_entry: Option<&str>) -> bool {
    if embedded {
        raw_entry.map(str::trim).is_some_and(|e| {
            e.starts_with("ui/dist/")
                && (e.ends_with(".js") || e.ends_with(".mjs"))
                && is_confined_rel_path(e, None, false)
        })
    } else {
        is_safe_dist_entry(dir, "ui/dist/index.js")
    }
}

struct PluginPageCtx<'a> {
    plugin: &'a str,
    plugin_dir: &'a Path,
    ring: ViewTrustRing,
    origin: ViewOrigin,
    widgets_granted: bool,
    has_entry: bool,
    blocks: &'a [RawBlockDecl],
    ui_caps: Option<&'a RawCapabilities>,
}

fn project_single_page(
    pctx: &PluginPageCtx<'_>,
    page: &RawPageDecl,
) -> Option<(ViewClassRecord, ViewInstanceRecord, i32)> {
    let PluginPageCtx {
        plugin,
        plugin_dir,
        ring,
        origin,
        widgets_granted,
        has_entry,
        blocks,
        ui_caps,
    } = *pctx;
    let page_id = page.id.trim();
    if !is_valid_page_id(page_id)
        || is_valid_page_slug(page_id)
        || (page_id == "settings" && plugin != "workbench")
        || (page_id == PLUGIN_NAME && plugin != PLUGIN_NAME)
    {
        return None;
    }
    let mode = page.mode.as_deref().unwrap_or("module").trim();
    let paradigm = match mode {
        "module" => {
            // Strict G1 / OD-5(A): `imp.module@1` ONLY for compiled Ring 1 first-party plugins.
            if !ring.is_first_party() || !has_entry {
                return None;
            }
            ViewParadigm::ImpModuleV1
        }
        "frame" => {
            if ring == ViewTrustRing::Ring3b || (!ring.is_first_party() && !widgets_granted) {
                return None;
            }
            let fe = page.frame_entry.as_deref()?.trim();
            if !is_safe_dist_entry(plugin_dir, fe) {
                return None;
            }
            if let Some(dfe) = page.detail_frame_entry.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !is_safe_dist_entry(plugin_dir, dfe) {
                    return None;
                }
            }
            ViewParadigm::ImpFrameV1
        }
        _ => return None,
    };

    let nav = match page.nav.as_deref().unwrap_or("primary").trim() {
        "primary" => PageNavMode::Primary,
        "actions" if plugin == "workbench" => PageNavMode::Actions,
        "actions" => return None,
        "none" => PageNavMode::None,
        _ => return None,
    };
    let layout = match page.layout.as_deref().unwrap_or("pane").trim() {
        "pane" => ViewPageLayout::Pane,
        "split" => ViewPageLayout::Split,
        _ => return None,
    };

    let primary_block = page
        .widget
        .as_deref()
        .and_then(|w| blocks.iter().find(|b| b.kind.trim() == w.trim()));
    let detail_block = page
        .detail_widget
        .as_deref()
        .and_then(|w| blocks.iter().find(|b| b.kind.trim() == w.trim()));

    let title = {
        let t = page.title.trim();
        if t.is_empty() { page_id.to_string() } else { t.to_string() }
    };
    let description = primary_block
        .and_then(|b| b.description.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let d = page.description.trim();
            (!d.is_empty()).then_some(d)
        })
        .unwrap_or(title.as_str())
        .to_string();
    let raw_icon = {
        let pi = page.icon.trim();
        if !pi.is_empty() {
            pi
        } else {
            primary_block
                .and_then(|b| b.icon.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("eye")
        }
    };
    let icon = if is_valid_ident(raw_icon) {
        raw_icon.to_string()
    } else {
        "eye".to_string()
    };

    let capabilities = merge_page_capabilities(ring, primary_block, detail_block, ui_caps);
    let mut representations = Vec::new();
    let mut block_offline = None;
    if let Some(pb) = primary_block {
        for rep in &pb.representations {
            let p = rep.paradigm.trim();
            if !p.is_empty() && !representations.iter().any(|x| x == p) {
                representations.push(p.to_string());
            }
            if block_offline.is_none() && rep.paradigm.trim() == paradigm.as_str() {
                block_offline = rep
                    .offline
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
        }
    }
    if representations.is_empty() {
        representations.push(paradigm.as_str().to_string());
    }

    let split = page.split.as_ref().map(|sp| {
        let ratios = sp.ratios.unwrap_or([0.6, 0.4]);
        ViewPageSplitSpec {
            ratios,
            min_sizes_px: sp.min_sizes_px.unwrap_or([320, 300]),
            persist_key: sp
                .persist_key
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("{plugin}.{page_id}.split")),
            allow_swap_float: sp.allow_swap_float,
            drawer_below_px: sp.drawer_below_px.unwrap_or(1120),
            stack_below_px: sp.stack_below_px.unwrap_or(768),
        }
    });
    let offline = page.offline.as_ref().map(|off| ViewPageOfflineSpec {
        node_tag_tiers: off.node_tag_tiers.clone(),
        row_table_tiers: off.row_table_tiers.clone(),
        row_budget_pct: off.row_budget_pct,
        edge_budget_pct: off.edge_budget_pct,
    });
    let aliases: Vec<ViewPageAliasSpec> = page
        .aliases
        .iter()
        .filter(|a| !a.id.trim().is_empty())
        .map(|a| ViewPageAliasSpec {
            id: a.id.trim().to_string(),
            params: a.params.clone(),
            title: a.title.clone(),
            slash: a.slash.clone(),
        })
        .collect();
    let tainted_page = ring == ViewTrustRing::Ring3b;
    let first_party_page = ring.is_first_party() && !tainted_page;
    let mut seen_aux_ids = BTreeSet::new();
    let mut seen_aux_ctxs = BTreeSet::new();
    let aux_views: Vec<ViewPageAuxSpec> = page
        .aux_views
        .iter()
        .take(4)
        .filter_map(|a| {
            let aid = a.id.trim();
            if !is_valid_page_id(aid)
                || is_proto_segment(aid)
                || !seen_aux_ids.insert(aid.to_string())
            {
                return None;
            }
            let mut ctxs = Vec::new();
            for raw_c in &a.contexts {
                let c = raw_c.trim();
                if !matches!(c, "hover" | "glance" | "inline") || !seen_aux_ctxs.insert(c.to_string()) {
                    return None;
                }
                ctxs.push(c.to_string());
            }
            if ctxs.is_empty() {
                return None;
            }
            let norm_p = plugin.replace('-', "_");
            let block = match a.block.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(bk) => {
                    let (pfx, rest) = bk.split_once('.')?;
                    if rest.is_empty() || rest.contains('.') || (pfx != plugin && pfx != norm_p) {
                        return None;
                    }
                    Some(bk.to_string())
                }
                None => None,
            };
            let spec_ref = match a.spec_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(sr) => {
                    if !is_confined_rel_path(sr, Some(".json"), false)
                        || !(sr.starts_with("ui/") || sr.starts_with("assets/"))
                        || sr.starts_with("ui/dist/")
                        || sr.starts_with("assets/dist/")
                        || sr.starts_with("assets/ui/dist/")
                    {
                        return None;
                    }
                    Some(sr.to_string())
                }
                None => None,
            };
            let allow_mod = first_party_page && mode == "module";
            let pdm = match a.paradigm.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some("imp.view@1") if spec_ref.is_some() => "imp.view@1",
                Some("imp.doc@1") if spec_ref.is_some() => "imp.doc@1",
                Some("imp.module@1") if allow_mod && block.is_some() && spec_ref.is_none() => "imp.module@1",
                None if spec_ref.is_some() => "imp.view@1",
                None if allow_mod && block.is_some() => "imp.module@1",
                _ => return None,
            };
            let max_rows = a.max_rows.unwrap_or(5);
            if !(1..=5).contains(&max_rows) {
                return None;
            }
            let size_slot = match a.size_slot.as_deref().map(str::trim) {
                Some("md") => SizeSlot::Md,
                None | Some("") | Some("sm") => SizeSlot::Sm,
                _ => return None,
            };
            let mut caps = BTreeSet::new();
            caps.insert("ui.read".to_string());
            for c in &capabilities.capabilities {
                if is_taint_safe_ui_capability(c) && (first_party_page || !c.ends_with(":*")) {
                    caps.insert(c.clone());
                }
            }
            Some(ViewPageAuxSpec {
                id: aid.to_string(),
                title: a.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                description: a.description.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                contexts: ctxs,
                paradigm: pdm.to_string(),
                block,
                spec_ref,
                spec_url: None,
                size_slot,
                max_rows,
                capabilities: caps.into_iter().collect(),
                tainted: tainted_page,
            })
        })
        .collect();

    let nav_order = u32::try_from(page.nav_order.max(0)).unwrap_or(0);
    let default_priority = page.default_priority.unwrap_or(match nav {
        PageNavMode::Primary => 500,
        PageNavMode::Actions | PageNavMode::None => 900,
    });
    if !(0..=1000).contains(&default_priority)
        || (default_priority == 1000 && !(plugin == "workbench" && page_id == "settings"))
    {
        return None;
    }
    let page_spec = ViewPageSpec {
        page_id: page_id.to_string(),
        nav,
        nav_order,
        nav_widget: page.nav_widget.clone(),
        default_priority,
        layout,
        widget: page.widget.clone(),
        detail_widget: page.detail_widget.clone(),
        detail_title: page.detail_title.clone(),
        detail_param: page.detail_param.clone(),
        frame_url: page.frame_entry.clone(),
        detail_frame_url: page.detail_frame_entry.clone(),
        split: split.clone(),
        params: page.params.clone(),
        param_defaults: page.param_defaults.clone(),
        scope_param: page.scope_param.clone(),
        filter_params: page.filter_params.clone(),
        keep_inactive_filters: page.keep_inactive_filters,
        unwind_params: page.unwind_params.clone(),
        slash: page.slash.clone(),
        slash_arg_param: page.slash_arg_param.clone(),
        omnibox: page.omnibox,
        focus: page.focus,
        search_placeholder: page
            .search
            .as_ref()
            .filter(|s| s.enabled)
            .and_then(|s| s.placeholder.clone()),
        block_offline,
        representations,
        offline: offline.clone(),
        aliases,
        aux_views,
    };

    let params_schema = build_page_params_schema(
        &page.params,
        &page.param_defaults,
        &page.filter_params,
        page.detail_param.as_deref(),
        page.scope_param.as_deref(),
    );
    let data_ownership = build_page_data_ownership(
        &capabilities,
        offline.as_ref(),
        &page.filter_params,
        split.as_ref().map(|s| s.persist_key.as_str()),
    );

    let mut supported_surfaces = vec![ViewSurface::Page];
    if layout == ViewPageLayout::Split {
        supported_surfaces.push(ViewSurface::Split);
    } else {
        supported_surfaces.push(ViewSurface::Pane);
    }

    let spec = build_page_spec_value(plugin, paradigm, &page_spec);
    validate_projected_page_class(ProjectedPageValidationInput {
        origin,
        ring,
        paradigm,
        widgets_granted,
        tainted: false,
        allow_tainted: false,
        allow_user_origin: false,
        title: &title,
        frame_entry: page.frame_entry.as_deref().map(str::trim),
        spec: &spec,
        capabilities: &capabilities,
        data_ownership: &data_ownership,
        params_schema: &params_schema,
        ui_validator: None,
    })
    .ok()?;
    let spec_sha256 = canonical_spec_sha256(&spec);
    let class_id = format!("{plugin}.{page_id}");
    let trust = ring.required_browser_trust();
    let owner = format!("plugin:{plugin}");

    let class = ViewClassBody {
        id: class_id.clone(),
        slug: page_id.to_string(),
        title,
        description,
        icon,
        origin,
        plugin: Some(plugin.to_string()),
        paradigm,
        class_version: 1,
        lkg_version: 1,
        prev_version: None,
        staged_version: None,
        spec,
        spec_sha256,
        disk_mirror_path: None,
        params_schema,
        param_migrations: None,
        capabilities: capabilities.clone(),
        granted_manifest: capabilities,
        data_ownership,
        federated_store_badge: None,
        page: Some(page_spec),
        supported_surfaces,
        default_size_slot: SizeSlot::Lg,
        ring,
        trust,
        tainted: false,
        lifecycle: ViewClassLifecycle::Active,
        trash_expires_ms: None,
        deletion_journal_id: None,
        promoted_from: None,
    };

    let filter_set: BTreeSet<&str> = page.filter_params.iter().map(String::as_str).collect();
    let mut param_values = Map::new();
    let mut filter_state = Map::new();
    for (k, v) in &page.param_defaults {
        param_values.insert(k.clone(), Value::String(v.clone()));
        if filter_set.contains(k.as_str()) {
            filter_state.insert(k.clone(), Value::String(v.clone()));
        }
    }
    let split_ratio = split
        .as_ref()
        .map(|s| s.ratios[0].clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO));
    let instance = ViewInstanceBody {
        id: projected_page_instance_id(plugin, page_id),
        class_id,
        block_id: page.widget.clone(),
        title_override: None,
        upgrade_policy: UpgradePolicy::FollowLatest,
        pinned_class_version: None,
        migration_notice: None,
        surface: ViewSurface::Page,
        placement: ViewPlacement {
            workbench_id: DEFAULT_WORKBENCH_ID.to_string(),
            workbench_scope: Some(WorkbenchScope::Shared),
            container_id: None,
            page_slug: Some(page_id.to_string()),
            page_nav: Some(nav),
            order: nav_order,
            grid: None,
            split_ratio,
            size_slot: SizeSlot::Lg,
            pinned: matches!(nav, PageNavMode::Primary | PageNavMode::Actions),
            tier_deltas: None,
        },
        param_values,
        filter_state,
        selection: None,
        link_bindings: None,
        detached_snapshot: None,
        lifecycle: ViewInstanceLifecycle::Active,
        soft_close_expires_ms: None,
    };

    Some((
        ViewClassRecord {
            node_version: 1,
            owner: owner.clone(),
            updated_at_ms: 0,
            class,
        },
        ViewInstanceRecord {
            node_version: 1,
            owner,
            updated_at_ms: 0,
            follows_selection_of: None,
            instance,
        },
        default_priority,
    ))
}

pub fn projected_page_instance_id(plugin: &str, page_id: &str) -> String {
    format!("vp_{plugin}_{page_id}")
}

fn merge_page_capabilities(
    ring: ViewTrustRing,
    primary: Option<&RawBlockDecl>,
    detail: Option<&RawBlockDecl>,
    ui_caps: Option<&RawCapabilities>,
) -> ViewCapabilityManifest {
    let mut caps = Vec::new();
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let sources: [Option<&RawCapabilities>; 3] = [
        primary.and_then(|b| b.capabilities.as_ref()),
        detail.and_then(|b| b.capabilities.as_ref()),
        if primary.is_none() { ui_caps } else { None },
    ];
    for rc in sources.into_iter().flatten() {
        for c in &rc.capabilities {
            let ct = c.trim();
            if ct.is_empty() {
                continue;
            }
            if !ring.is_first_party()
                && matches!(ct, "agent.spawn" | "shell" | "plugin.action")
            {
                continue;
            }
            if !ring.is_first_party()
                && (ct.starts_with("plugin.action:") || ct.ends_with(":*"))
            {
                continue;
            }
            if !caps.iter().any(|x| x == ct) {
                caps.push(ct.to_string());
            }
        }
        for r in rc.reads.as_deref().unwrap_or(&[]) {
            let rt = r.trim();
            if !rt.is_empty() && !reads.iter().any(|x| x == rt) {
                reads.push(rt.to_string());
            }
        }
        for w in rc.writes.as_deref().unwrap_or(&[]) {
            let wt = w.trim();
            if !wt.is_empty() && !writes.iter().any(|x| x == wt) {
                writes.push(wt.to_string());
            }
        }
    }
    if caps.is_empty() {
        caps.push("ui.read".to_string());
    }
    ViewCapabilityManifest {
        capabilities: caps,
        reads: (!reads.is_empty()).then_some(reads),
        writes: (!writes.is_empty()).then_some(writes),
        tainted: None,
    }
}

fn build_page_params_schema(
    params: &[String],
    defaults: &BTreeMap<String, String>,
    filter_params: &[String],
    detail_param: Option<&str>,
    scope_param: Option<&str>,
) -> BTreeMap<String, ViewParamDef> {
    let filter_set: BTreeSet<&str> = filter_params.iter().map(String::as_str).collect();
    let mut schema = BTreeMap::new();
    for raw in params {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        let role = if Some(name) == detail_param {
            "Split detail selection parameter"
        } else if Some(name) == scope_param {
            "Scope URL parameter"
        } else if filter_set.contains(name) {
            "Filter URL parameter"
        } else {
            "Route URL parameter"
        };
        schema.insert(
            name.to_string(),
            ViewParamDef {
                param_type: ParamType::String,
                default: defaults.get(name).map(|v| Value::String(v.clone())),
                required: None,
                enum_values: None,
                min: None,
                max: None,
                url: Some(true),
                label: Some(name.replace('_', " ")),
                description: Some(role.to_string()),
            },
        );
    }
    schema
}

fn build_page_data_ownership(
    caps: &ViewCapabilityManifest,
    offline: Option<&ViewPageOfflineSpec>,
    filter_params: &[String],
    split_persist_key: Option<&str>,
) -> DataOwnershipSpec {
    let mut shared_reads = Vec::new();
    let mut seen_tables = BTreeSet::new();
    if let Some(off) = offline {
        let mut tags = Vec::new();
        for tier in &off.node_tag_tiers {
            for tag in tier {
                let t = tag.trim();
                if !t.is_empty() && !tags.iter().any(|x| x == t) {
                    tags.push(t.to_string());
                }
            }
        }
        if !tags.is_empty() {
            shared_reads.push(SharedSourceRef {
                kind: SharedSourceKind::Nodes,
                tags: Some(tags),
                table: None,
                edge_kind: None,
                path: None,
                endpoint: None,
                store_id: None,
                description: Some("Offline-tiered shared Store graph nodes".into()),
            });
        }
        for tier in &off.row_table_tiers {
            for tbl in tier {
                let t = tbl.trim();
                if is_valid_ident(t) && seen_tables.insert(t.to_string()) {
                    shared_reads.push(SharedSourceRef {
                        kind: SharedSourceKind::Table,
                        tags: None,
                        table: Some(t.to_string()),
                        edge_kind: None,
                        path: None,
                        endpoint: None,
                        store_id: None,
                        description: None,
                    });
                }
            }
        }
    }
    if shared_reads.is_empty() {
        for r in caps.reads.as_deref().unwrap_or(&[]) {
            let scope = r.trim().trim_end_matches(":*");
            if scope.is_empty() {
                continue;
            }
            if scope == "*" {
                shared_reads.push(SharedSourceRef {
                    kind: SharedSourceKind::Events,
                    tags: None,
                    table: None,
                    edge_kind: None,
                    path: None,
                    endpoint: None,
                    store_id: None,
                    description: Some("Shared Store read scope (*)".into()),
                });
            } else if seen_tables.insert(scope.to_string()) {
                shared_reads.push(SharedSourceRef {
                    kind: SharedSourceKind::Nodes,
                    tags: Some(vec![scope.to_string()]),
                    table: None,
                    edge_kind: None,
                    path: None,
                    endpoint: None,
                    store_id: None,
                    description: Some(format!("Declared state.read scope '{r}'")),
                });
            }
        }
    }
    let sanitize_key = |prefix: &str, raw: &str| -> String {
        let mut s = String::from(prefix);
        for ch in raw.trim().chars() {
            if s.len() >= 64 {
                break;
            }
            s.push(if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') { ch } else { '_' });
        }
        s
    };
    let mut ephemeral = Vec::new();
    for fp in filter_params {
        let f = fp.trim();
        if !f.is_empty() {
            ephemeral.push(sanitize_key("url_", f));
        }
    }
    if let Some(pk) = split_persist_key.filter(|s| !s.trim().is_empty()) {
        ephemeral.push(sanitize_key("split_", pk));
    }
    DataOwnershipSpec {
        shared_reads,
        owned_data: None,
        ephemeral_keys: (!ephemeral.is_empty()).then_some(ephemeral),
    }
}

fn build_page_spec_value(plugin: &str, paradigm: ViewParadigm, page: &ViewPageSpec) -> Value {
    let mut obj = Map::new();
    obj.insert("v".into(), json!(1));
    obj.insert("paradigm".into(), json!(paradigm.as_str()));
    obj.insert("plugin".into(), json!(plugin));
    obj.insert("page_id".into(), json!(page.page_id));
    obj.insert("route".into(), json!(format!("/?view={}", page.page_id)));
    obj.insert("nav".into(), json!(page.nav.as_str()));
    obj.insert("nav_order".into(), json!(page.nav_order));
    obj.insert("layout".into(), json!(page.layout.as_str()));
    if let Some(ref w) = page.widget {
        obj.insert("widget".into(), json!(w));
    }
    if let Some(ref dw) = page.detail_widget {
        obj.insert("detail_widget".into(), json!(dw));
    }
    if let Some(ref dp) = page.detail_param {
        obj.insert("detail_param".into(), json!(dp));
    }
    if let Some(ref fu) = page.frame_url {
        obj.insert("entry".into(), json!(fu));
    }
    if let Some(ref dfu) = page.detail_frame_url {
        obj.insert("detail_entry".into(), json!(dfu));
    }
    if !page.params.is_empty() {
        obj.insert("params".into(), json!(page.params));
    }
    if !page.filter_params.is_empty() {
        obj.insert("filter_params".into(), json!(page.filter_params));
    }
    if !page.param_defaults.is_empty() {
        obj.insert("param_defaults".into(), json!(page.param_defaults));
    }
    Value::Object(obj)
}

#[path = "catalog/prebuilt.rs"]
mod prebuilt;
use prebuilt::{project_plugin_prebuilt_views, project_unmirrored_user_widget_views, PluginPrebuiltInput};

#[cfg(test)]
mod stack_config_tests {
    use super::*;

    #[test]
    fn load_config_json_handles_missing_blank_and_invalid() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_config_json(&dir.path().join("missing.toml")).unwrap(), json!({}));
        let blank = dir.path().join("blank.toml");
        std::fs::write(&blank, "  \n").unwrap();
        assert_eq!(load_config_json(&blank).unwrap(), json!({}));
        let non_obj = dir.path().join("arr.json");
        std::fs::write(&non_obj, "[1, 2]").unwrap();
        assert!(load_config_json(&non_obj).is_err());
        let bad = dir.path().join("bad.toml");
        std::fs::write(&bad, "not = [valid").unwrap();
        assert!(load_config_json(&bad).is_err());
    }

    #[test]
    fn resolve_stack_plugin_flags_tracks_shadowing_enabled_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base");
        let top = dir.path().join("top");
        std::fs::create_dir_all(base.join("plugins/alpha")).unwrap();
        std::fs::create_dir_all(base.join("plugins/beta")).unwrap();
        std::fs::create_dir_all(base.join("plugins/decl")).unwrap();
        std::fs::write(base.join("plugins/alpha/plugin.toml"), "name = \"alpha\"\ncmd = [\"a1\"]\n").unwrap();
        std::fs::write(base.join("plugins/beta/plugin.toml"), "name = \"beta\"\ncmd = [\"b1\"]\n").unwrap();
        std::fs::write(base.join("plugins/decl/SKILL.md"), "# skill\n").unwrap();
        std::fs::write(base.join("config.toml"), "[plugins.alpha]\nenabled = false\n[[stack]]\nlabel = \"BAD\"\n").unwrap();

        std::fs::create_dir_all(top.join("plugins/alpha")).unwrap();
        std::fs::create_dir_all(top.join("plugins/beta")).unwrap();
        std::fs::create_dir_all(top.join("plugins/decl")).unwrap();
        std::fs::write(top.join("plugins/alpha/plugin.toml"), "name = \"alpha\"\ncmd = [\"a2\"]\n").unwrap();
        std::fs::write(top.join("plugins/beta/SKILL.md"), "# shadows manifest\n").unwrap();
        std::fs::write(top.join("plugins/decl/plugin.toml"), "name = \"decl\"\ncmd = [\"d1\"]\n").unwrap();
        std::fs::write(top.join("config.toml"), "[plugins]\ndisabled = [\"beta\"]\n[plugins.alpha]\nenabled = true\n").unwrap();

        let root = json!({
            "stack": [
                { "label": "base", "path": "base" },
                { "label": "top", "path": "top" }
            ]
        });
        let resolved = resolve_stack_plugin_flags(&root, Some(dir.path())).unwrap();
        assert!(resolved["alpha"].enabled && resolved["alpha"].cmd_overridden);
        assert!(!resolved["beta"].enabled && !resolved["beta"].cmd_overridden);
        assert!(resolved["decl"].enabled && resolved["decl"].cmd_overridden);

        // Duplicate label, invalid label, overlong label, and dir-name mismatch fail closed.
        assert!(resolve_stack_plugin_flags(&json!({"stack": [{"label": "a"}, {"label": "a"}]}), None).is_err());
        assert!(resolve_stack_plugin_flags(&json!({"stack": [{"label": "Bad"}]}), None).is_err());
        assert!(resolve_stack_plugin_flags(&json!({"stack": [{"label": "a".repeat(65)}]}), None).is_err());
        std::fs::create_dir_all(top.join("plugins/wrong")).unwrap();
        std::fs::write(top.join("plugins/wrong/plugin.toml"), "name = \"other\"\n").unwrap();
        assert!(resolve_stack_plugin_flags(&root, Some(dir.path())).is_err());
    }

    #[test]
    fn embedded_assets_root_resolves_staged_packages_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("plugins/swarm")).unwrap();
        assert_eq!(
            resolve_embedded_assets_root_from(dir.path().to_str()),
            None,
            "legacy plugins/ overlay subdir must not resolve after packages/ relocation"
        );
        let pkgs = dir.path().join("packages");
        std::fs::create_dir_all(pkgs.join("swarm")).unwrap();
        assert_eq!(resolve_embedded_assets_root_from(dir.path().to_str()), Some(pkgs));
        assert_eq!(resolve_embedded_assets_root_from(Some("   ")), None);
        assert_eq!(resolve_embedded_assets_root_from(None), None);
    }

    #[test]
    fn builtin_roots_and_staged_dir_resolve_sibling_agent_as_ring1a() {
        let dir = tempfile::tempdir().unwrap();
        let pkgs = dir.path().join("packages");
        let agent_dir = dir.path().join("agent");
        let vendor_plugins = dir.path().join("vendor/plugins");
        let extra_dir = vendor_plugins.join("extra");
        std::fs::create_dir_all(pkgs.join("views")).unwrap();
        std::fs::create_dir_all(pkgs.join("swarm")).unwrap();
        std::fs::write(pkgs.join("views/plugin.toml"), "name = \"views\"\nversion = \"0.1.0\"\n")
            .unwrap();

        // Missing sibling agent/ is omitted, and legacy packages/agents is never resolved.
        let mut roots_without_agent = Vec::new();
        push_repo_builtin_roots(&mut roots_without_agent, pkgs.clone());
        assert_eq!(roots_without_agent, vec![pkgs.clone()]);
        std::fs::create_dir_all(pkgs.join("agents")).unwrap();
        assert_eq!(resolve_staged_plugin_dir(Some(&pkgs), "agents"), PathBuf::new());

        // Real sibling agent/plugin.toml is discovered alongside packages/ and stays Ring1a.
        let agents_toml = "name = \"agents\"\nversion = \"0.1.0\"\n";
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("plugin.toml"), agents_toml).unwrap();
        let extra_toml = "name = \"extra\"\nversion = \"0.1.0\"\n";
        std::fs::create_dir_all(&extra_dir).unwrap();
        std::fs::write(extra_dir.join("plugin.toml"), extra_toml).unwrap();

        let mut roots = Vec::new();
        push_repo_builtin_roots(&mut roots, pkgs.clone());
        assert_eq!(roots, vec![pkgs.clone(), agent_dir.clone()]);
        roots.push(vendor_plugins);

        let cfg_snap = ConfigSnapshot::default();
        let agents_raw = parse_toml_str::<RawManifest>(agents_toml).unwrap();
        let (agent_ring, agent_origin, _) = resolve_manifest_ring(&ManifestRingInput {
            plugin: "agents",
            raw_toml: agents_toml,
            raw: &agents_raw,
            plugin_dir: &agent_dir,
            is_builtin_candidate: true,
            builtin_roots: &roots,
            cfg_path: None,
            cfg_snap: &cfg_snap,
        })
        .expect("agents ring");
        assert_eq!((agent_ring, agent_origin), (ViewTrustRing::Ring1a, ViewOrigin::Builtin));

        let extra_raw = parse_toml_str::<RawManifest>(extra_toml).unwrap();
        let (extra_ring, extra_origin, _) = resolve_manifest_ring(&ManifestRingInput {
            plugin: "extra",
            raw_toml: extra_toml,
            raw: &extra_raw,
            plugin_dir: &extra_dir,
            is_builtin_candidate: true,
            builtin_roots: &roots,
            cfg_path: None,
            cfg_snap: &cfg_snap,
        })
        .expect("extra ring");
        assert_eq!((extra_ring, extra_origin), (ViewTrustRing::Ring1b, ViewOrigin::Plugin));

        // Staged dir maps "agents" to <root>/agent (including agent-only overlays) and others to packages/<name>.
        assert_eq!(resolve_staged_plugin_dir(Some(&pkgs), "agents"), agent_dir);
        assert_eq!(resolve_staged_plugin_dir(Some(&pkgs), "swarm"), pkgs.join("swarm"));
        let agent_only = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(agent_only.path().join("agent")).unwrap();
        let agent_only_root = resolve_embedded_assets_root_from(agent_only.path().to_str());
        assert_eq!(
            resolve_staged_plugin_dir(agent_only_root.as_deref(), "agents"),
            agent_only.path().join("agent")
        );
        assert_eq!(resolve_staged_plugin_dir(agent_only_root.as_deref(), "swarm"), PathBuf::new());
    }
}
