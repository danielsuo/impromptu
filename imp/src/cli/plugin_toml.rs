//! Read-only `config.toml` helpers for `[plugins]` and `[plugins.<name>]`.

use impromptu_core::plugin::RESERVED_PLUGINS_TABLE_KEYS;
use std::collections::BTreeMap;
use std::path::Path;
use toml_edit::{Array, DocumentMut, Item, Value as TomlValue};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginConfigEntry {
    pub enabled: Option<bool>,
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

pub(super) fn str_array(items: &[String]) -> Array {
    let mut arr = Array::new();
    for item in items {
        arr.push(item.as_str());
    }
    arr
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
                PluginConfigEntry { enabled: t.get("enabled").and_then(Item::as_bool) },
            );
        } else if let Some(b) = item.as_bool() {
            entries.insert(name.to_string(), PluginConfigEntry { enabled: Some(b) });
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
