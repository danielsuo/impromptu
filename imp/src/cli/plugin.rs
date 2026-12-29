//! Shared manifest, capability, schema, and single-tool smoke helpers for `imp pkg`.

mod scaffold;

use super::plugin_toml::read_config_plugin_entries;
use crate::runtime::plugin_fs::validate_and_load_plugin_path;
use crate::runtime::{default_config_path, resolve_path};
use impromptu_core::plugin::{Capability, PluginManifest, PluginSpec};
use impromptu_turn::plugin::protocol_schema;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Returns explicit `--config` when given, otherwise `$XDG_CONFIG_HOME/impromptu/config.toml`.
pub fn target_config_path(explicit: Option<&Path>) -> PathBuf {
    explicit.map(Path::to_path_buf).unwrap_or_else(default_config_path)
}

pub(super) fn cmd_schema() -> Result<(), String> {
    let s = serde_json::to_string_pretty(&protocol_schema()).map_err(|e| e.to_string())?;
    println!("{s}");
    Ok(())
}

pub(super) async fn cmd_test(
    target: &str,
    tool: &str,
    args_raw: &str,
    cfg: Option<&Path>,
) -> Result<(), String> {
    scaffold::cmd_test(target, tool, args_raw, cfg).await
}

#[derive(Debug, Default)]
pub(super) struct DerivedCapabilities {
    pub allow: Vec<String>,
    pub emit_allow: Vec<String>,
    pub tables_allow: Vec<String>,
}

pub(super) fn derive_capabilities_from_manifest(manifest: &PluginManifest) -> DerivedCapabilities {
    let mut allow = BTreeSet::new();
    if !manifest.tools.is_empty() {
        allow.insert(Capability::Tools.as_str().to_string());
    }
    for cb in manifest.callbacks.iter().chain(manifest.events.iter()) {
        allow.insert(cb.mode.required_capability().as_str().to_string());
    }
    if !manifest.emits.is_empty() {
        allow.insert(Capability::EventsEmit.as_str().to_string());
    }
    if !manifest.skills.is_empty() {
        allow.insert(Capability::Skills.as_str().to_string());
    }
    if !manifest.widgets.is_empty() {
        allow.insert(Capability::Widgets.as_str().to_string());
    }
    if !manifest.layouts.is_empty() {
        allow.insert(Capability::Layouts.as_str().to_string());
    }
    if !manifest.themes.is_empty() {
        allow.insert(Capability::Themes.as_str().to_string());
    }
    if !manifest.tables.is_empty() {
        allow.insert(Capability::Tables.as_str().to_string());
    }
    if !manifest.models.is_empty() {
        allow.insert(Capability::Models.as_str().to_string());
    }
    let emit_allow: Vec<String> = manifest
        .emits
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let tables_allow: Vec<String> = manifest
        .tables
        .iter()
        .map(|t| match t {
            impromptu_core::plugin::TableItem::Access(a) => a.name.clone(),
            impromptu_core::plugin::TableItem::Decl(d) => d.name.clone(),
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    DerivedCapabilities { allow: allow.into_iter().collect(), emit_allow, tables_allow }
}

pub(super) fn derive_capabilities(spec: &PluginSpec, manifest: &PluginManifest) -> DerivedCapabilities {
    let mut base = derive_capabilities_from_manifest(manifest);
    let mut allow: BTreeSet<String> = base.allow.into_iter().collect();
    if !spec.tools.is_empty() {
        allow.insert(Capability::Tools.as_str().to_string());
    }
    for cb in &spec.callbacks {
        allow.insert(cb.mode.required_capability().as_str().to_string());
    }
    if !spec.skill_paths.is_empty() || !spec.skills.is_empty() {
        allow.insert(Capability::Skills.as_str().to_string());
    }
    if !spec.widgets.is_empty() {
        allow.insert(Capability::Widgets.as_str().to_string());
    }
    if !spec.layouts.is_empty() {
        allow.insert(Capability::Layouts.as_str().to_string());
    }
    if !spec.themes.is_empty() {
        allow.insert(Capability::Themes.as_str().to_string());
    }
    if !spec.tables.is_empty() || !spec.table_access.is_empty() {
        allow.insert(Capability::Tables.as_str().to_string());
    }
    base.allow = allow.into_iter().collect();
    let mut tables: BTreeSet<String> = base.tables_allow.into_iter().collect();
    for t in &spec.tables {
        tables.insert(t.name.clone());
    }
    for t in &spec.table_access {
        tables.insert(t.name.clone());
    }
    base.tables_allow = tables.into_iter().collect();
    base
}

pub(super) fn render_capabilities_table(caps: &DerivedCapabilities) -> toml_edit::Table {
    use super::plugin_toml::str_array;
    let mut cap_tbl = toml_edit::Table::new();
    cap_tbl.set_implicit(false);
    cap_tbl.insert(
        "allow",
        toml_edit::Item::Value(toml_edit::Value::Array(str_array(&caps.allow))),
    );
    if !caps.emit_allow.is_empty() {
        cap_tbl.insert(
            "emit_allow",
            toml_edit::Item::Value(toml_edit::Value::Array(str_array(&caps.emit_allow))),
        );
    }
    if !caps.tables_allow.is_empty() {
        cap_tbl.insert(
            "tables_allow",
            toml_edit::Item::Value(toml_edit::Value::Array(str_array(&caps.tables_allow))),
        );
    }
    cap_tbl
}

pub(super) fn resolve_test_plugin_spec(target: &str, cfg: Option<&Path>) -> Result<PluginSpec, String> {
    if let Some(p) = resolve_path(target) {
        if p.exists() {
            return validate_and_load_plugin_path(&p.to_string_lossy(), None);
        }
    }
    let cfg_path = target_config_path(cfg);
    let (paths, _) = read_config_plugin_entries(Some(&cfg_path))?;
    let cfg_dir = cfg_path.parent();
    for raw in paths {
        let Some(mut p) = resolve_path(&raw) else { continue };
        if p.is_relative() {
            if let Some(d) = cfg_dir {
                p = d.join(p);
            }
        }
        if let Ok(spec) = validate_and_load_plugin_path(&p.to_string_lossy(), None) {
            if spec.name == target {
                return Ok(spec);
            }
        }
    }
    Err(format!("plugin '{target}' not found (pass a local directory or configured plugin name)"))
}
