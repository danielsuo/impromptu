//! Re-exported from `impromptu_ui_manifest::shortcuts` for backward compatibility (`W3.1`),
//! plus the [`legacy_shortcut_migration_ops`] adapter producing [`SettingsPatchOp`] batches.

pub use impromptu_ui_manifest::shortcuts::*;

use crate::settings_patch::SettingsPatchOp;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// Builds an atomic [`SettingsPatchOp`] batch migrating legacy `[ui.shortcuts]` entries into
/// canonical `[ui.shortcuts.plugins.<plugin>]` tables without overwriting explicit per-plugin
/// overrides already present in `raw_shortcuts`.
pub fn legacy_shortcut_migration_ops(
    raw_shortcuts: &Map<String, Value>,
    known_plugins: &BTreeSet<String>,
) -> Vec<SettingsPatchOp> {
    let mig = migrate_legacy_shortcuts(raw_shortcuts, known_plugins);
    let existing_plugins = raw_shortcuts.get("plugins").and_then(Value::as_object);
    let mut ops = Vec::new();
    for (plugin, cmds) in &mig.plugins {
        if !known_plugins.contains(plugin) {
            continue;
        }
        let existing_tbl = existing_plugins
            .and_then(|m| m.get(plugin))
            .and_then(Value::as_object);
        for (cmd, (chord, _)) in cmds {
            if existing_tbl.is_some_and(|t| t.contains_key(cmd)) {
                continue;
            }
            ops.push(SettingsPatchOp::Set {
                path: shortcut_entry_path(plugin, cmd),
                value: Value::String(chord.clone()),
            });
        }
    }
    let mut skipped_sources: BTreeSet<String> = BTreeSet::new();
    for w in &mig.warnings {
        if let Some(ref p) = w.plugin {
            if !known_plugins.contains(p) {
                skipped_sources.insert(w.path.clone());
            }
        }
    }
    for path in mig.source_paths_to_unset {
        if skipped_sources.contains(&path) {
            continue;
        }
        ops.push(SettingsPatchOp::Unset { path });
    }
    ops
}
