//! `imp plugin {enable, disable, sync-manifest}` contract-aware group toggle and manifest sync.

use super::super::plugin::target_config_path;
use super::{
    build_cli_contract_graph, collect_manifest_dirs, normalize_schema_for_toml,
    probe_live_tools,
};
use crate::runtime::plugin_fs::{
    load_spec_from_path_with_default_grant, validate_and_load_plugin_path,
};
use crate::runtime::write_file_atomic;
use impromptu_services::plugin_config::set_plugin_groups_enabled;
use impromptu_core::contracts::EntityScope;
use impromptu_core::plugin::{is_store_backend_plugin, ToolDecl};
use impromptu_services::{ContractGraph, ToggleImpact};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

pub(crate) struct ToggleGroupOpts<'a> {
    pub name: &'a str,
    pub enabled: bool,
    pub scope: Option<&'a str>,
    pub with_connected: bool,
    pub yes: bool,
    pub dry_run: bool,
    pub json_out: bool,
    pub cfg: Option<&'a Path>,
}

fn resolve_toggle_scope(
    graph: &ContractGraph,
    name: &str,
    explicit: Option<&str>,
) -> Result<EntityScope, String> {
    if let Some(raw) = explicit {
        return EntityScope::parse(raw)
            .ok_or_else(|| format!("invalid --scope '{raw}' (expected 'agent' or 'store')"));
    }
    let matches: Vec<EntityScope> = [EntityScope::Agent, EntityScope::Store]
        .into_iter()
        .filter(|sc| graph.group(*sc, name).is_some())
        .collect();
    match matches.as_slice() {
        [only] => Ok(*only),
        [] => Err(format!("unknown plugin group '{name}'")),
        _ => Err(format!(
            "plugin group '{name}' exists in both 'agent' and 'store' scopes; pass --scope agent or --scope store"
        )),
    }
}

fn print_toggle_impact(impact: &ToggleImpact) {
    let te = crate::cli::style::Theme::stderr();
    let g = te.glyphs();
    let verb = if impact.enabled { "enable" } else { "disable" };
    eprintln!(
        "{} contract impact for `{verb} {}` (scope '{}'):",
        te.warn(g.warn),
        te.bold(&impact.plugin),
        impact.scope
    );
    for f in impact
        .blocking_requires
        .iter()
        .chain(&impact.unowned_tables)
        .chain(&impact.duplicate_owners)
    {
        eprintln!("  {} [blocking] {}", te.err(g.err), f.message);
    }
    for f in impact
        .dangling_on
        .iter()
        .chain(&impact.orphan_emits)
        .chain(&impact.incomplete_state_pairs)
    {
        eprintln!("  {} [warning] {}", te.warn(g.warn), f.message);
    }
    if impact.connected_group.len() > 1 {
        eprintln!(
            "  {} connected group: {} (pass --cascade to {verb} together, or --yes/--force to override)",
            te.accent(g.arrow),
            impact.connected_group.join(", ")
        );
    } else {
        eprintln!("  {} pass --yes to proceed despite contract impact", te.accent(g.arrow));
    }
}

fn emit_toggle_json(payload: &Value) -> Result<(), String> {
    crate::cli::style::print_json(payload)
}

fn render_dry_run_toggle(
    opts: &ToggleGroupOpts<'_>,
    scope: EntityScope,
    target_groups: &[String],
    impact: &ToggleImpact,
) -> Result<(), String> {
    if opts.json_out {
        return emit_toggle_json(&json!({
            "ok": true,
            "dry_run": true,
            "applied": false,
            "target_groups": target_groups,
            "impact": impact,
        }));
    }
    if impact.requires_confirmation() {
        print_toggle_impact(impact);
    } else {
        let t = crate::cli::style::Theme::stdout();
        let verb = if opts.enabled { "enable" } else { "disable" };
        println!(
            "{} dry-run: would {verb} [{}] in scope '{scope}' with 0 contract issues",
            t.ok(t.glyphs().ok),
            t.bold(&target_groups.join(", "))
        );
    }
    Ok(())
}

pub(crate) fn cmd_toggle_group(opts: ToggleGroupOpts<'_>) -> Result<(), String> {
    let dirs = collect_manifest_dirs(None, true, opts.cfg)?;
    let mut specs = Vec::new();
    for dir in &dirs {
        if let Ok(spec) = load_spec_from_path_with_default_grant(dir, opts.cfg, true) {
            specs.push(spec);
        }
    }
    let graph = build_cli_contract_graph(&specs, opts.cfg)?;
    let scope = resolve_toggle_scope(&graph, opts.name, opts.scope)?;
    let impact = graph.simulate_group_toggle(scope, opts.name, opts.enabled).map_err(|e| e.to_string())?;
    let target_groups: Vec<String> = if opts.with_connected {
        impact.connected_group.clone()
    } else {
        vec![opts.name.to_string()]
    };

    if opts.dry_run {
        return render_dry_run_toggle(&opts, scope, &target_groups, &impact);
    }
    if impact.requires_confirmation() && !opts.yes && !opts.with_connected {
        if opts.json_out {
            emit_toggle_json(&json!({
                "ok": false,
                "confirmation_required": true,
                "target_groups": target_groups,
                "impact": impact,
            }))?;
        } else {
            print_toggle_impact(&impact);
        }
        return Err(format!(
            "refusing to {} '{}' without --cascade or --yes",
            if opts.enabled { "enable" } else { "disable" },
            opts.name
        ));
    }
    if opts.with_connected && !opts.yes {
        let baseline: BTreeSet<String> = graph.check().errors.into_iter().collect();
        let mut after = graph.clone();
        for g in &target_groups {
            if let Some(node) = after.group_mut(scope, g) {
                node.enabled = opts.enabled;
            }
        }
        if let Some(rem) = after.check().errors.into_iter().find(|e| !baseline.contains(e)) {
            return Err(format!(
                "connected-group toggle still leaves blocking error: {rem} (pass --yes to force)"
            ));
        }
    }

    let cfg_path = target_config_path(opts.cfg);
    set_plugin_groups_enabled(&cfg_path, scope, &target_groups, opts.enabled)?;
    if opts.json_out {
        emit_toggle_json(&json!({
            "ok": true,
            "applied": true,
            "scope": scope,
            "enabled": opts.enabled,
            "target_groups": target_groups,
            "config_path": cfg_path.display().to_string(),
            "impact": impact,
        }))?;
    } else {
        let t = crate::cli::style::Theme::stdout();
        let verb = if opts.enabled { "enabled" } else { "disabled" };
        println!(
            "{} {verb} [{}] in scope '{scope}' ({})",
            t.ok(t.glyphs().ok),
            t.bold(&target_groups.join(", ")),
            t.dim(&cfg_path.display().to_string())
        );
    }
    Ok(())
}

fn json_to_toml_value(v: &Value) -> TomlValue {
    match v {
        Value::Null => TomlValue::from("null"),
        Value::Bool(b) => TomlValue::from(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                TomlValue::from(i)
            } else if let Some(u) = n.as_u64() {
                TomlValue::from(u as i64)
            } else {
                TomlValue::from(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => TomlValue::from(s.as_str()),
        Value::Array(arr) => {
            let mut a = Array::new();
            for item in arr {
                a.push(json_to_toml_value(item));
            }
            TomlValue::Array(a)
        }
        Value::Object(map) => {
            let mut tbl = InlineTable::new();
            for (k, val) in map {
                tbl.insert(k, json_to_toml_value(val));
            }
            TomlValue::InlineTable(tbl)
        }
    }
}

fn json_obj_to_toml_table(v: &Value) -> Table {
    let mut tbl = Table::new();
    tbl.set_implicit(false);
    if let Some(map) = v.as_object() {
        for (k, val) in map {
            match val {
                Value::Object(sub) if !sub.is_empty() => {
                    tbl.insert(k, Item::Table(json_obj_to_toml_table(val)));
                }
                _ => {
                    tbl.insert(k, Item::Value(json_to_toml_value(val)));
                }
            }
        }
    }
    tbl
}

pub(crate) fn render_tool_table(decl: &ToolDecl) -> Table {
    let mut t = Table::new();
    t.set_implicit(false);
    t.insert("name", toml_edit::value(decl.name.as_str()));
    t.insert("description", toml_edit::value(decl.description.as_str()));
    if let Some(ms) = decl.timeout_ms {
        t.insert("timeout_ms", toml_edit::value(ms as i64));
    }
    t.insert("door", toml_edit::value(decl.effective_door_slug()));
    t.insert(
        "parameters",
        Item::Table(json_obj_to_toml_table(&normalize_schema_for_toml(&decl.parameters))),
    );
    t
}

pub(crate) async fn cmd_sync_manifest(
    target: Option<&str>,
    all: bool,
    cfg: Option<&Path>,
    as_json: bool,
) -> Result<(), String> {
    let dirs = collect_manifest_dirs(target, all, cfg)?;
    let mut synced = Vec::new();
    for dir in dirs {
        let spec = validate_and_load_plugin_path(&dir.to_string_lossy(), None)?;
        if spec.cmd.is_empty() || is_store_backend_plugin(&spec.name) {
            continue;
        }
        let live_tools = probe_live_tools(&spec).await?;
        if live_tools.is_empty() && spec.tools.is_empty() {
            if as_json {
                synced.push(json!({"name": spec.name, "tools": 0, "changed": false}));
            } else {
                println!("= {} (0 tools)", spec.name);
            }
            continue;
        }

        let manifest_path = dir.join("plugin.toml");
        let raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
        let mut doc: DocumentMut = raw
            .parse()
            .map_err(|e| format!("invalid TOML in {}: {e}", manifest_path.display()))?;
        doc.remove("tools");
        if !live_tools.is_empty() {
            let mut aot = ArrayOfTables::new();
            for tool in &live_tools {
                aot.push(render_tool_table(tool));
            }
            doc.insert("tools", Item::ArrayOfTables(aot));
        }
        let mut rendered = doc.to_string();
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        let _: DocumentMut = rendered
            .parse()
            .map_err(|e| format!("rendered invalid TOML for {}: {e}", manifest_path.display()))?;
        write_file_atomic(&manifest_path, rendered.as_bytes())?;
        if as_json {
            synced.push(json!({
                "name": spec.name,
                "tools": live_tools.len(),
                "changed": rendered != raw,
                "manifest": manifest_path,
            }));
            continue;
        }
        let t = crate::cli::style::Theme::stdout();
        println!(
            "{} synced {} ({} tool(s)) -> {}",
            t.ok(t.glyphs().ok),
            t.bold(&spec.name),
            live_tools.len(),
            t.accent(&manifest_path.display().to_string())
        );
    }
    if as_json {
        crate::cli::style::print_json(&json!({"ok": true, "plugins": synced}))?;
    }
    Ok(())
}
