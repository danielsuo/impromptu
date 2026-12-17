//! Comment-preserving `config.toml` updates for `[plugins]` and `[plugins.<name>]`.

use impromptu_host::config::write_file_atomic;
use impromptu_host::plugin::RESERVED_PLUGINS_TABLE_KEYS;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginConfigEntry {
    pub enabled: Option<bool>,
    pub allow: Vec<String>,
    pub emit_allow: Vec<String>,
    pub tables_allow: Vec<String>,
    pub source: Option<String>,
    pub rev: Option<String>,
}

pub struct PluginConfigUpsert<'a> {
    pub name: &'a str,
    pub plugin_path: &'a Path,
    pub old_paths: &'a [PathBuf],
    pub allow: &'a [String],
    pub emit_allow: &'a [String],
    pub tables_allow: &'a [String],
    pub source: &'a str,
    pub rev: Option<&'a str>,
}

fn read_doc(cfg_path: &Path) -> Result<DocumentMut, String> {
    match std::fs::read_to_string(cfg_path) {
        Ok(raw) => raw
            .parse::<DocumentMut>()
            .map_err(|e| format!("invalid TOML in {}: {e}", cfg_path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(e) => Err(format!("failed to read {}: {e}", cfg_path.display())),
    }
}

fn write_doc(cfg_path: &Path, doc: &DocumentMut) -> Result<(), String> {
    let mut rendered = doc.to_string();
    if !rendered.is_empty() && !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    let _: DocumentMut = rendered
        .parse()
        .map_err(|e| format!("internal error rendering config TOML: {e}"))?;
    write_file_atomic(cfg_path, rendered.as_bytes())
}

fn ensure_subtable<'a>(root: &'a mut Table, key: &str, label: &str) -> Result<&'a mut Table, String> {
    if !root.contains_key(key) {
        let mut t = Table::new();
        t.set_implicit(false);
        root.insert(key, Item::Table(t));
    }
    let tbl = root
        .get_mut(key)
        .and_then(Item::as_table_mut)
        .ok_or_else(|| format!("expected [{label}] to be a TOML table"))?;
    tbl.set_implicit(false);
    Ok(tbl)
}

pub(super) fn str_array(items: &[String]) -> Array {
    let mut arr = Array::new();
    for item in items {
        arr.push(item.as_str());
    }
    arr
}

fn path_matches_any(raw: &str, targets: &[PathBuf]) -> bool {
    let p = Path::new(raw.trim());
    let p_canon = std::fs::canonicalize(p).ok();
    targets.iter().any(|t| {
        if p == t {
            return true;
        }
        match (&p_canon, std::fs::canonicalize(t).ok()) {
            (Some(a), Some(b)) => *a == b,
            _ => false,
        }
    })
}

fn item_strings(item: Option<&Item>) -> Vec<String> {
    item.and_then(Item::as_array)
        .map(|a| a.iter().filter_map(TomlValue::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn reject_legacy_sections(doc: &DocumentMut, cfg_path: Option<&Path>) -> Result<(), String> {
    let in_path = cfg_path
        .map(|p| format!(" in {}", p.display()))
        .unwrap_or_default();
    if doc.get("plugins").and_then(Item::as_table).is_some_and(|p| p.contains_key("oop")) {
        return Err(format!(
            "legacy [plugins.oop] section is no longer supported{in_path}; move entries directly under [plugins.<name>]"
        ));
    }
    if doc.get("store").and_then(Item::as_table).is_some_and(|s| s.contains_key("plugins")) {
        return Err(format!(
            "legacy [store.plugins] section is no longer supported{in_path}; move entries under [plugins] (routed automatically by plugin.toml scope)"
        ));
    }
    if let Some(stores_tbl) = doc.get("stores").and_then(Item::as_table) {
        for (alias, item) in stores_tbl {
            if item
                .as_table()
                .and_then(|s| s.get("plugins"))
                .and_then(Item::as_table)
                .is_some_and(|p| p.contains_key("oop"))
            {
                return Err(format!(
                    "legacy [stores.{alias}.plugins.oop] section is no longer supported{in_path}; move entries under [stores.{alias}.plugins.<name>]"
                ));
            }
        }
    }
    Ok(())
}

pub fn upsert_plugin_in_config(cfg_path: &Path, up: &PluginConfigUpsert<'_>) -> Result<(), String> {
    let mut doc = read_doc(cfg_path)?;
    reject_legacy_sections(&doc, Some(cfg_path))?;
    let plugins_tbl = ensure_subtable(doc.as_table_mut(), "plugins", "plugins")?;

    let mut drop_targets = up.old_paths.to_vec();
    drop_targets.push(up.plugin_path.to_path_buf());
    let mut paths_arr = match plugins_tbl.get("paths") {
        None => Array::new(),
        Some(item) => {
            let existing = item
                .as_array()
                .ok_or_else(|| "expected [plugins].paths to be a TOML array".to_string())?;
            let mut next = Array::new();
            for v in existing {
                if let Some(s) = v.as_str() {
                    if path_matches_any(s, &drop_targets) {
                        continue;
                    }
                }
                next.push(v.clone());
            }
            next
        }
    };
    paths_arr.push(up.plugin_path.to_string_lossy().as_ref());
    plugins_tbl.insert("paths", Item::Value(TomlValue::Array(paths_arr)));

    let entry = ensure_subtable(plugins_tbl, up.name, &format!("plugins.{}", up.name))?;
    entry.insert("enabled", toml_edit::value(true));
    entry.insert("allow", Item::Value(TomlValue::Array(str_array(up.allow))));
    if up.emit_allow.is_empty() {
        entry.remove("emit_allow");
    } else {
        entry.insert("emit_allow", Item::Value(TomlValue::Array(str_array(up.emit_allow))));
    }
    if up.tables_allow.is_empty() {
        entry.remove("tables_allow");
    } else {
        entry.insert("tables_allow", Item::Value(TomlValue::Array(str_array(up.tables_allow))));
    }
    entry.insert("source", toml_edit::value(up.source));
    match up.rev {
        Some(r) => {
            entry.insert("rev", toml_edit::value(r));
        }
        None => {
            entry.remove("rev");
        }
    }
    write_doc(cfg_path, &doc)
}

pub fn remove_plugin_from_config(
    cfg_path: &Path,
    name: &str,
    candidate_paths: &[PathBuf],
) -> Result<bool, String> {
    if !cfg_path.exists() {
        return Ok(false);
    }
    let mut doc = read_doc(cfg_path)?;
    reject_legacy_sections(&doc, Some(cfg_path))?;
    let mut changed = false;

    let mut targets = candidate_paths.to_vec();
    if let Some(plugins_tbl) = doc.get_mut("plugins").and_then(Item::as_table_mut) {
        if let Some(entry) = plugins_tbl.get(name).and_then(Item::as_table) {
            if let Some(src) = entry.get("source").and_then(Item::as_str) {
                if let Some(local) = src.strip_prefix("local:") {
                    targets.push(PathBuf::from(local));
                }
            }
        }
        if !RESERVED_PLUGINS_TABLE_KEYS.contains(&name) && plugins_tbl.remove(name).is_some() {
            changed = true;
        }
        if let Some(arr) = plugins_tbl.get_mut("paths").and_then(Item::as_array_mut) {
            let before = arr.len();
            let mut next = Array::new();
            for v in arr.iter() {
                if v.as_str().is_some_and(|s| path_matches_any(s, &targets)) {
                    continue;
                }
                next.push(v.clone());
            }
            if next.len() != before {
                *arr = next;
                changed = true;
            }
        }
    }
    if changed {
        write_doc(cfg_path, &doc)?;
    }
    Ok(changed)
}

pub fn update_plugin_rev_in_config(
    cfg_path: &Path,
    name: &str,
    new_rev: &str,
) -> Result<bool, String> {
    if !cfg_path.exists() {
        return Ok(false);
    }
    let mut doc = read_doc(cfg_path)?;
    reject_legacy_sections(&doc, Some(cfg_path))?;
    let Some(plugins_tbl) = doc.get_mut("plugins").and_then(Item::as_table_mut) else {
        return Ok(false);
    };
    let Some(entry) = plugins_tbl.get_mut(name).and_then(Item::as_table_mut) else {
        return Ok(false);
    };
    entry.insert("rev", toml_edit::value(new_rev));
    write_doc(cfg_path, &doc)?;
    Ok(true)
}

pub fn read_config_plugin_entries(
    cfg_path: Option<&Path>,
) -> Result<(Vec<String>, BTreeMap<String, PluginConfigEntry>), String> {
    let Some(path) = cfg_path.filter(|p| p.exists()) else {
        return Ok((Vec::new(), BTreeMap::new()));
    };
    let doc = read_doc(path)?;
    reject_legacy_sections(&doc, Some(path))?;
    let Some(plugins_tbl) = doc.get("plugins").and_then(Item::as_table) else {
        return Ok((Vec::new(), BTreeMap::new()));
    };
    let paths = item_strings(plugins_tbl.get("paths"));
    let mut entries = BTreeMap::new();
    for (name, item) in plugins_tbl {
        if RESERVED_PLUGINS_TABLE_KEYS.contains(&name) {
            continue;
        }
        if let Some(t) = item.as_table() {
            entries.insert(
                name.to_string(),
                PluginConfigEntry {
                    enabled: t.get("enabled").and_then(Item::as_bool),
                    allow: item_strings(t.get("allow")),
                    emit_allow: item_strings(t.get("emit_allow")),
                    tables_allow: item_strings(t.get("tables_allow")),
                    source: t.get("source").and_then(Item::as_str).map(str::to_string),
                    rev: t.get("rev").and_then(Item::as_str).map(str::to_string),
                },
            );
        } else if let Some(b) = item.as_bool() {
            entries.insert(
                name.to_string(),
                PluginConfigEntry {
                    enabled: Some(b),
                    ..Default::default()
                },
            );
        }
    }
    for name in item_strings(plugins_tbl.get("disabled")) {
        let entry = entries.entry(name).or_default();
        if entry.enabled.is_none() {
            entry.enabled = Some(false);
        }
    }
    Ok((paths, entries))
}
