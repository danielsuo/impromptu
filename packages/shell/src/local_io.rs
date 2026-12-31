//! Crate-local config, path, atomic-write, asset-discovery, plugin-discovery, and
//! PGID subprocess I/O helpers for `impromptu_shell` (keeping `impromptu_core` usage pure).

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, parse_toml_str, reject_legacy_plugin_config_keys,
    ConfigFormat,
};
use impromptu_core::plugin::{
    merge_scoped_plugin_config_stripping_enabled, resolve_spec_group_configs, HostContext,
    PluginManifest, PluginPolicyConfig, PluginSpec, PluginsConfig, PLUGIN_BIN_DIR_ENV,
};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_DIR_DEPTH: usize = 3;

const SENSITIVE_ENV_EXACT: &[&str] = &["API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTHORIZATION"];
const SENSITIVE_ENV_SUFFIXES: &[&str] = &[
    "_KEY",
    "_APIKEY",
    "_TOKEN",
    "_TOKENS",
    "_SECRET",
    "_SECRETS",
    "_PASSWORD",
    "_PASS",
    "_PASSWD",
    "_AUTH",
    "_BEARER",
];
const SENSITIVE_ENV_PREFIXES: &[&str] = &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &[
    "IMP_STORE_ADMIN_TOKEN",
    "IMP_STORE_AUTH_TOKEN",
    "IMP_STORE_SCOPE_TOKEN",
];

pub(crate) fn env_or_process(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().or_else(|| std::env::var(key).ok())
}

fn xdg_path(env_key: &str, fallback: Option<PathBuf>, default_base: &str, sub: &str) -> PathBuf {
    std::env::var_os(env_key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from(default_base))
        .join(sub)
}

pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let p = xdg_path("XDG_CONFIG_HOME", dirs::config_dir(), ".config", "impromptu/config.toml");
        p.exists().then_some(p)
    })
}

pub(crate) fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    xdg_path("XDG_STATE_HOME", fb, "/tmp", "impromptu")
}

pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let s = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
        return Some(Path::new(&r).join(t));
    }
    Some(PathBuf::from(s.as_ref()))
}

fn format_config_parse_err(path: &Path, err: String) -> String {
    for prefix in ["invalid TOML: ", "invalid JSON5: "] {
        if let Some(rest) = err.strip_prefix(prefix) {
            let kind = prefix.trim_end_matches(": ");
            return format!("{kind} in {}: {rest}", path.display());
        }
    }
    if err == "config root must be a table/object" {
        return format!("config root in {} must be a table/object", path.display());
    }
    format!("{}: {err}", path.display())
}

/// Loads a TOML or JSON/JSON5 document into `T` (including top-level JSON5 arrays
/// used by drop-in tool files).
pub(crate) fn try_load_config<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if ConfigFormat::from_path(path).is_json() {
        json5::from_str(&raw).map_err(|e| format!("invalid JSON5 in {}: {e}", path.display()))
    } else {
        parse_toml_str(&raw).map_err(|e| format_config_parse_err(path, e))
    }
}

fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| format_config_parse_err(path, e))
}

pub(crate) fn policy_for_plugin(
    cfg_path: Option<&Path>,
    name: &str,
) -> Result<PluginPolicyConfig, String> {
    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok(PluginPolicyConfig::default());
    };
    let root_val = load_config_json(&cfg)?;
    if let Some(root_obj) = root_val.as_object() {
        reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
    }
    let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
        None => PluginsConfig::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg.display()))?,
    };
    let mut policies = section.parse_policies()?;
    Ok(policies.remove(name).unwrap_or_default())
}

pub(crate) fn apply_host_config(spec: &mut PluginSpec, host: &HostContext) {
    let (file_root, file_err) = match host.config_path.as_deref().filter(|p| p.exists()) {
        None => (None, None),
        Some(p) => match load_config_json(p) {
            Ok(Value::Object(map)) => (Some(map), None),
            Ok(_) => (
                None,
                Some(format!("config file {} must contain a top-level table", p.display())),
            ),
            Err(e) => (None, Some(e)),
        },
    };
    let store_alias = host
        .store_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(':'));
    spec.host = host.clone();
    let scope = spec.effective_scope();
    let mut merged = if scope.eq_ignore_ascii_case("store") {
        Value::Null
    } else {
        file_root
            .as_ref()
            .and_then(|root| root.get(&spec.name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    merge_scoped_plugin_config_stripping_enabled(
        &mut merged,
        file_root.as_ref(),
        scope,
        &spec.name,
        host.role.as_deref(),
        store_alias,
    );
    spec.config = merged;
    if let Some(e) = file_err {
        if !spec.groups.is_empty() {
            spec.group_config_error = Some(e);
            return;
        }
    }
    match resolve_spec_group_configs(
        spec,
        file_root.as_ref(),
        host.role.as_deref(),
        store_alias,
        &BTreeMap::new(),
    ) {
        Ok(gc) => {
            spec.group_configs = gc;
            spec.group_config_error = None;
        }
        Err(e) => {
            spec.group_configs.clear();
            spec.group_config_error = Some(e);
        }
    }
}

pub(crate) fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dir {}: {e}", parent.display()))?;
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    #[cfg(unix)]
    let target_mode: u32 = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600)
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    if let Err(e) = (|| -> io::Result<()> {
        file.write_all(content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(target_mode))?;
        }
        file.sync_all()?;
        Ok(())
    })() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", tmp.display()));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to replace {}: {e}", path.display()));
    }
    Ok(())
}

// ── Asset discovery (drop-in tools) ───────────────────────────────────────────

pub(crate) struct DiscoveredAsset {
    pub(crate) path: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) include_only: Vec<String>,
    pub(crate) exclude: Vec<String>,
}

fn resolve_asset_path(raw: &str, cfg_dir: Option<&Path>) -> Option<PathBuf> {
    let p = resolve_path(raw)?;
    if p.is_relative() {
        if let Some(base) = cfg_dir {
            return Some(base.join(p));
        }
    }
    Some(p)
}

pub(crate) fn canonical_root_check(path: &Path, root: &Path) -> Result<PathBuf, String> {
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| format!("cannot canonicalize asset root '{}': {e}", root.display()))?;
    let canon_path = std::fs::canonicalize(path)
        .map_err(|e| format!("cannot canonicalize asset '{}': {e}", path.display()))?;
    if !canon_path.starts_with(&canon_root) {
        return Err(format!(
            "asset '{}' escapes configured root '{}'",
            path.display(),
            root.display()
        ));
    }
    Ok(canon_path)
}

fn asset_matches_patterns(patterns: &[String], id: &str, path: &Path) -> bool {
    let stem_raw = path.with_extension("");
    let stem = stem_raw.to_string_lossy();
    let stem = stem.trim_end_matches("/SKILL");
    patterns.iter().any(|raw| {
        let k = raw.trim().trim_matches('/');
        !k.is_empty() && (id == k || stem == k || stem.ends_with(&format!("/{k}")))
    })
}

pub(crate) fn asset_allowed(
    include_only: &[String],
    exclude: &[String],
    id: &str,
    path: &Path,
) -> bool {
    (include_only.is_empty() || asset_matches_patterns(include_only, id, path))
        && !asset_matches_patterns(exclude, id, path)
}

pub(crate) fn has_ext_ci(p: &Path, exts: &[&str]) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn is_decl_file(p: &Path) -> bool {
    has_ext_ci(p, &["json", "jsonc", "toml"])
}

fn is_manifest_doc(val: &Value, kind_key: &str) -> bool {
    let Some(obj) = val.as_object() else { return false };
    obj.get("inherits").is_some_and(Value::is_array)
        || obj.get("entries").is_some_and(Value::is_array)
        || obj.get(kind_key).is_some_and(Value::is_array)
}

fn str_list(val: &Value) -> Vec<String> {
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn collect_dir_files(
    dir: &Path,
    root: &Path,
    depth: usize,
    check_root: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &dyn Fn(&Path) -> bool,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_DIR_DEPTH || check_root(dir, root).is_err() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if depth < MAX_DIR_DEPTH {
                collect_dir_files(&p, root, depth + 1, check_root, is_asset, out);
            }
        } else if (p.is_file() || std::fs::symlink_metadata(&p).is_ok()) && is_asset(&p) {
            out.push(p);
        }
    }
}

struct AssetWalk<'a> {
    kind_key: &'a str,
    check_root: &'a dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &'a dyn Fn(&Path) -> bool,
}

fn discover_target(
    target: &Path,
    walk: &AssetWalk<'_>,
    visited_manifests: &mut BTreeSet<PathBuf>,
    out: &mut Vec<DiscoveredAsset>,
) -> Result<(), String> {
    if target.is_dir() {
        let mut files = Vec::new();
        collect_dir_files(target, target, 0, walk.check_root, walk.is_asset, &mut files);
        for f in files {
            if is_decl_file(&f) {
                if let Ok(doc) = try_load_config::<Value>(&f) {
                    if is_manifest_doc(&doc, walk.kind_key) {
                        expand_manifest(&f, &doc, walk, visited_manifests, out)?;
                        continue;
                    }
                }
            }
            out.push(DiscoveredAsset {
                path: f,
                root: target.to_path_buf(),
                include_only: Vec::new(),
                exclude: Vec::new(),
            });
        }
        return Ok(());
    }
    if !target.exists() && std::fs::symlink_metadata(target).is_err() {
        return Ok(());
    }
    if is_decl_file(target) {
        if let Ok(doc) = try_load_config::<Value>(target) {
            if is_manifest_doc(&doc, walk.kind_key) {
                return expand_manifest(target, &doc, walk, visited_manifests, out);
            }
        }
    }
    if (walk.is_asset)(target) {
        out.push(DiscoveredAsset {
            path: target.to_path_buf(),
            root: target.to_path_buf(),
            include_only: Vec::new(),
            exclude: Vec::new(),
        });
    }
    Ok(())
}

fn expand_manifest(
    manifest_path: &Path,
    doc: &Value,
    walk: &AssetWalk<'_>,
    visited_manifests: &mut BTreeSet<PathBuf>,
    out: &mut Vec<DiscoveredAsset>,
) -> Result<(), String> {
    let key =
        std::fs::canonicalize(manifest_path).unwrap_or_else(|_| manifest_path.to_path_buf());
    if !visited_manifests.insert(key) {
        return Ok(());
    }
    let base_dir = manifest_path.parent();
    let manifest_exclude = str_list(&doc["exclude"]);
    let items = doc[walk.kind_key].as_array().or_else(|| doc["entries"].as_array());
    for entry in doc["inherits"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(items.into_iter().flatten())
    {
        let Some(raw) = entry.as_str().or_else(|| entry["path"].as_str()) else { continue };
        let Some(resolved) = resolve_asset_path(raw, base_dir) else { continue };
        let inc = str_list(&entry["include_only"]);
        let mut exc = str_list(&entry["exclude"]);
        exc.extend(manifest_exclude.iter().cloned());
        let mut nested = Vec::new();
        discover_target(&resolved, walk, visited_manifests, &mut nested)?;
        for mut item in nested {
            if item.include_only.is_empty() {
                item.include_only = inc.clone();
            } else if !inc.is_empty() {
                item.include_only.retain(|k| inc.contains(k));
            }
            item.exclude.extend(exc.iter().cloned());
            out.push(item);
        }
    }
    Ok(())
}

pub(crate) fn discover_assets_from_paths(
    paths: &[String],
    cfg_dir: Option<&Path>,
    kind_key: &str,
    check_root: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &dyn Fn(&Path) -> bool,
) -> Result<Vec<DiscoveredAsset>, String> {
    let walk = AssetWalk { kind_key, check_root, is_asset };
    let mut visited_manifests = BTreeSet::new();
    let mut out = Vec::new();
    for raw in paths {
        let Some(target) = resolve_asset_path(raw, cfg_dir) else { continue };
        discover_target(&target, &walk, &mut visited_manifests, &mut out)?;
    }
    Ok(out)
}

// ── Built-in plugin binary & manifest directory discovery ─────────────────────

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) = std::env::var_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn find_builtin_plugin_bin(
    env_var: &str,
    cargo_bin_env: Option<&str>,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(k) = cargo_bin_env {
        if let Some(p) = std::env::var_os(k) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(absolutize_path(pb));
            }
        }
    }
    resolve_bare_plugin_exe(bin_name)
}

fn is_named_manifest_dir(dir: &Path, plugin_name: &str) -> bool {
    let manifest_path = dir.join("plugin.toml");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return false;
    };
    parse_config_str(Some("toml"), &raw)
        .ok()
        .and_then(|v| serde_json::from_value::<PluginManifest>(v).ok())
        .is_some_and(|m| m.name.as_deref() == Some(plugin_name))
}

fn find_in_test_srcdir(file_name: &str, parent_filter: Option<&str>) -> Option<PathBuf> {
    let td = std::env::var_os("TEST_SRCDIR")?;
    let mut stack = vec![PathBuf::from(td)];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.file_name().and_then(|s| s.to_str()) != Some(file_name) {
                continue;
            }
            if let Some(par) = parent_filter {
                if p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()) != Some(par) {
                    continue;
                }
            }
            return Some(absolutize_path(p));
        }
    }
    None
}

pub(crate) fn find_builtin_plugin_dir(plugin_name: &str) -> Option<PathBuf> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    find_builtin_plugin_dir_in(plugin_name, manifest_dir.as_deref(), cwd.as_deref())
}

pub(crate) fn find_builtin_plugin_dir_in(
    plugin_name: &str,
    manifest_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let sub = format!("packages/{plugin_name}");
    for base in [manifest_dir, cwd].into_iter().flatten() {
        if is_named_manifest_dir(base, plugin_name) {
            return Some(absolutize_path(base.to_path_buf()));
        }
        for anc in base.ancestors().take(3) {
            let cand = anc.join(&sub);
            if is_named_manifest_dir(&cand, plugin_name) {
                return Some(absolutize_path(cand));
            }
        }
    }
    find_in_test_srcdir("plugin.toml", Some(plugin_name))
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|d| is_named_manifest_dir(d, plugin_name))
}

// ── Sensitive env scrubbing & PGID subprocess supervision ─────────────────────

pub(crate) fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

fn env_wildcard_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn should_scrub_env_var(name: &str, passthrough: &[String]) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if NON_PASSTHROUGH_ENV_EXACT.contains(&upper.as_str()) {
        return true;
    }
    let allowed = passthrough
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .any(|p| env_wildcard_match(p, name));
    is_sensitive_env_var(name) && !allowed
}

pub(crate) fn scrub_std_child_env(cmd: &mut Command, passthrough: &[String]) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name, passthrough) {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Stdio disposition applied after wrapping in
/// [`crate::process_extra::ChildProcessGroup::spawn_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildStdio {
    Inherit,
    Null,
    Piped,
}

impl From<ChildStdio> for Stdio {
    fn from(value: ChildStdio) -> Self {
        match value {
            ChildStdio::Inherit => Stdio::inherit(),
            ChildStdio::Null => Stdio::null(),
            ChildStdio::Piped => Stdio::piped(),
        }
    }
}

/// Owns a child spawned into its own process group (`ProcessGroup::leader` on Unix,
/// `JobObject` on Windows) and kills the full group on drop unless disarmed.
pub(crate) struct ChildProcessGroup {
    child: Box<dyn ChildWrapper>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    pub(crate) fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        Self::spawn_with_stdio(cmd, kill_on_drop, None, None, None)
    }

    pub(crate) fn spawn_with_stdio(
        mut cmd: Command,
        kill_on_drop: bool,
        stdin: Option<ChildStdio>,
        stdout: Option<ChildStdio>,
        stderr: Option<ChildStdio>,
    ) -> io::Result<Self> {
        if let Some(s) = stdin {
            cmd.stdin(Stdio::from(s));
        }
        if let Some(s) = stdout {
            cmd.stdout(Stdio::from(s));
        }
        if let Some(s) = stderr {
            cmd.stderr(Stdio::from(s));
        }
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
            wrap.wrap(JobObject);
        }
        let child = wrap.spawn()?;
        let pid = child.id();
        Ok(Self { child, pid, kill_on_drop })
    }

    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn take_std_pipes(
        &mut self,
    ) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
        (
            self.child.inner_mut().stdin().take(),
            self.child.inner_mut().stdout().take(),
            self.child.inner_mut().stderr().take(),
        )
    }

    pub(crate) fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let (stdin, stdout, stderr) = self.take_std_pipes();
        let stdin = stdin.map(TokioChildStdin::from_std).transpose()?;
        let stdout = stdout.map(TokioChildStdout::from_std).transpose()?;
        let stderr = stderr.map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    pub(crate) fn signal_term(&self) {
        #[cfg(unix)]
        let _ = self.child.signal(15);
    }

    pub(crate) fn kill_group(&mut self) {
        if self.child.kill().is_err() {
            let _ = self.child.try_wait();
        }
        #[cfg(unix)]
        if let Ok(raw) = i32::try_from(self.pid) {
            if raw > 1 {
                let pgid = nix::unistd::Pid::from_raw(raw);
                let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
            }
        }
        self.kill_on_drop = false;
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    pub(crate) fn is_group_alive(&mut self) -> bool {
        if self.child.try_wait().ok().flatten().is_none() {
            return true;
        }
        #[cfg(unix)]
        {
            if let Ok(raw) = i32::try_from(self.pid) {
                if raw > 1 {
                    return nix::sys::signal::killpg(nix::unistd::Pid::from_raw(raw), None).is_ok();
                }
            }
            false
        }
        #[cfg(not(unix))]
        false
    }

    pub(crate) fn disarm(&mut self) {
        self.kill_on_drop = false;
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

/// Captures output or timeout/cancellation from [`run_command_pgid`].
pub enum CommandRunOutcome {
    Exited { code: i32, stdout: Vec<u8>, stderr: Vec<u8> },
    TimedOut,
    Cancelled,
}

fn read_pipe_to_end<R>(pipe: Option<R>) -> JoinHandle<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let Some(mut r) = pipe else {
            return Vec::new();
        };
        let mut buf = Vec::new();
        let _ = tokio::io::AsyncReadExt::read_to_end(&mut r, &mut buf).await;
        buf
    })
}

/// Runs `cmd` inside its own `process_wrap` process group, writing optional `stdin_bytes`,
/// enforcing `timeout` and `cancel`, and killing the full process group on timeout/cancellation.
pub async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = ChildProcessGroup::spawn(cmd, true)?;
    let (stdin, stdout, stderr) = group.take_tokio_pipes()?;
    let in_task = match (stdin_bytes, stdin) {
        (Some(bytes), Some(mut w)) => {
            let owned = bytes.to_vec();
            Some(tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = w.write_all(&owned).await;
                let _ = w.shutdown().await;
            }))
        }
        _ => None,
    };
    let out_task = read_pipe_to_end(stdout);
    let err_task = read_pipe_to_end(stderr);

    let deadline = tokio::time::Instant::now() + timeout;
    let mut exit_code: Option<i32> = None;
    let mut outcome_kind: Option<CommandRunOutcome> = None;

    loop {
        if let Some(st) = group.try_wait()? {
            exit_code = Some(st.code().unwrap_or(1));
            break;
        }
        let cancelled = async {
            match cancel {
                Some(tok) => tok.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
                outcome_kind = Some(CommandRunOutcome::Cancelled);
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
                outcome_kind = Some(CommandRunOutcome::TimedOut);
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }

    if let Some(t) = in_task {
        t.abort();
    }
    if let Some(kind) = outcome_kind {
        out_task.abort();
        err_task.abort();
        return Ok(kind);
    }
    group.kill_group();
    group.disarm();
    let (stdout, stderr) = match tokio::time::timeout(Duration::from_millis(500), async {
        tokio::join!(out_task, err_task)
    })
    .await
    {
        Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
        Err(_) => (Vec::new(), Vec::new()),
    };
    Ok(CommandRunOutcome::Exited { code: exit_code.unwrap_or(1), stdout, stderr })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_w4_dropin_json5_array_and_manifest_cycle() {
        let tmp = tempfile::tempdir().unwrap();
        let arr = tmp.path().join("batch.jsonc");
        std::fs::write(
            &arr,
            "// leading JSON5 comment\n[\n  { \"name\": \"alpha\", \"cmd\": \"echo a\" },\n  { \"name\": \"beta\", \"cmd\": \"echo b\" },\n  { \"name\": \"gamma\", \"cmd\": \"echo g\" },\n]\n",
        )
        .unwrap();
        let manifest = tmp.path().join("manifest.json");
        std::fs::write(
            &manifest,
            r#"{"inherits":["manifest.json"],"exclude":["beta"],"tools":[{"path":"batch.jsonc","include_only":["alpha","beta"]}]}"#,
        )
        .unwrap();
        let loaded =
            crate::load_dropin_tools(&["manifest.json".to_string()], Some(tmp.path())).unwrap();
        let names: Vec<&str> = loaded.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["alpha"]);
    }

    #[test]
    fn shell_w4_env_scrub_non_passthrough_and_wildcards() {
        let all = vec!["*".to_string()];
        let imp_glob = vec!["IMP_*".to_string()];
        let explicit = vec!["IMP_STORE_SCOPE_TOKEN".to_string()];
        assert!(should_scrub_env_var("IMP_STORE_ADMIN_TOKEN", &all));
        assert!(should_scrub_env_var("IMP_STORE_AUTH_TOKEN", &all));
        for pass in [&all, &imp_glob, &explicit] {
            assert!(should_scrub_env_var("IMP_STORE_SCOPE_TOKEN", pass));
            assert!(should_scrub_env_var("imp_store_scope_token", pass));
        }
        assert!(should_scrub_env_var("IMP_STORE_ADMIN_TOKEN", &imp_glob));
        assert!(should_scrub_env_var("IMP_STORE_AUTH_TOKEN", &imp_glob));
        assert!(!should_scrub_env_var("IMP_CUSTOM_TOKEN", &imp_glob));
        assert!(!should_scrub_env_var("OPENAI_API_KEY", &all));
        assert!(should_scrub_env_var("OPENAI_API_KEY", &[]));
        assert!(!should_scrub_env_var("OPENAI_API_KEY", &["OPENAI_*".to_string()]));
        assert!(!should_scrub_env_var("PATH", &[]));
    }

    #[test]
    fn shell_w4_write_file_atomic_mode_and_policy_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("nested/state.json");
        write_file_atomic(&target, b"one").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"one");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
            write_file_atomic(&target, b"two").unwrap();
            assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o640);
        }
        let missing = tmp.path().join("missing.toml");
        let missing_policy = policy_for_plugin(Some(&missing), "shell").unwrap();
        assert!(
            missing_policy.enabled.is_none()
                && missing_policy.allow.is_none()
                && missing_policy.cmd.is_none()
                && !missing_policy.grant_manifest
        );
        let bad = tmp.path().join("bad.toml");
        std::fs::write(&bad, "[plugins\n").unwrap();
        let err = policy_for_plugin(Some(&bad), "shell").unwrap_err();
        assert!(err.contains("invalid TOML in "), "unexpected error: {err}");
    }
}
