//! `imp plugin check` and `imp plugin sync-manifest` manifest & live tool schema parity tools.

mod toggle;

pub(super) use toggle::{cmd_sync_manifest, cmd_toggle_group, render_tool_table, ToggleGroupOpts};

use super::plugin::{resolve_test_plugin_spec, target_config_path};
use super::plugin_toml::read_config_plugin_entries;
use crate::runtime::plugin_fs::{
    load_spec_from_path_with_default_grant, validate_and_load_plugin_path,
};
use crate::runtime::{load_config_json, resolve_path};
use impromptu_core::contracts::EntityScope;
use impromptu_core::plugin::{is_store_backend_plugin, Capability, PluginSpec, ToolDecl, CORE_PLUGIN_RPC_VERSION};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_services::{ContractCheckReport, ContractGraph};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item};

#[derive(Debug, Serialize)]
struct CheckReportItem {
    name: String,
    manifest: String,
    ok: bool,
    live_probed: bool,
    tools_checked: usize,
    errors: Vec<String>,
}

fn push_resolved_manifest_dir(
    dirs: &mut Vec<PathBuf>,
    seen: &mut BTreeSet<PathBuf>,
    raw: &str,
    cfg_dir: Option<&Path>,
) {
    let Some(mut p) = resolve_path(raw) else { return };
    if p.is_relative() {
        if let Some(d) = cfg_dir {
            p = d.join(p);
        }
    }
    let dir = if p.is_file() { p.parent().map(Path::to_path_buf).unwrap_or(p) } else { p };
    let canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    if dir.join("plugin.toml").is_file() && seen.insert(canon) {
        dirs.push(dir);
    }
}

pub(super) fn collect_manifest_dirs(
    target: Option<&str>,
    all: bool,
    cfg: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    let push_dir = |dirs: &mut Vec<PathBuf>, seen: &mut BTreeSet<PathBuf>, p: PathBuf| {
        let dir = if p.is_file() { p.parent().map(Path::to_path_buf).unwrap_or(p) } else { p };
        let canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if dir.join("plugin.toml").is_file() && seen.insert(canon) {
            dirs.push(dir);
        }
    };

    if all {
        let cwd = std::env::current_dir().map_err(|e| format!("cwd: {e}"))?;
        push_dir(&mut dirs, &mut seen, cwd.join("agent"));
        for container in ["packages", "state"] {
            let local_plugins = cwd.join(container);
            if local_plugins.is_dir() {
                let mut entries: Vec<_> = std::fs::read_dir(&local_plugins)
                    .map_err(|e| format!("read {}: {e}", local_plugins.display()))?
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .collect();
                entries.sort();
                for p in entries {
                    push_dir(&mut dirs, &mut seen, p);
                }
            }
        }
        let cfg_path = target_config_path(cfg);
        if cfg_path.is_file() {
            if let Ok(root) = load_config_json(&cfg_path) {
                if let Some(obj) = root.as_object() {
                    impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys(obj, Some(&cfg_path))?;
                }
            }
            let (paths, _) = read_config_plugin_entries(Some(&cfg_path))?;
            let cfg_dir = cfg_path.parent();
            for raw in &paths {
                push_resolved_manifest_dir(&mut dirs, &mut seen, raw, cfg_dir);
            }
        }
        if dirs.is_empty() {
            return Err("no plugins found in ./plugins or config.toml".into());
        }
        return Ok(dirs);
    }

    if let Some(t) = target {
        let spec = resolve_test_plugin_spec(t, cfg)?;
        push_dir(&mut dirs, &mut seen, spec.root_dir);
        return Ok(dirs);
    }

    let cwd = std::env::current_dir().map_err(|e| format!("cwd: {e}"))?;
    if cwd.join("plugin.toml").is_file() {
        push_dir(&mut dirs, &mut seen, cwd);
        return Ok(dirs);
    }
    Err("pass a plugin path/name, run inside a plugin dir, or pass --all".into())
}

fn check_static_manifest(dir: &Path) -> Result<PluginSpec, Vec<String>> {
    let manifest_path = dir.join("plugin.toml");
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|e| vec![format!("failed to read {}: {e}", manifest_path.display())])?;
    let doc: DocumentMut = raw
        .parse()
        .map_err(|e| vec![format!("invalid TOML in {}: {e}", manifest_path.display())])?;

    let mut errs = Vec::new();
    let spec = match validate_and_load_plugin_path(&dir.to_string_lossy(), None)
        .and_then(|_| load_spec_from_path_with_default_grant(dir, None, true))
    {
        Ok(s) => s,
        Err(e) => {
            errs.push(e);
            return Err(errs);
        }
    };

    if !spec.cmd.is_empty() {
        if doc.get("rpc_version").and_then(Item::as_integer) != Some(i64::from(CORE_PLUGIN_RPC_VERSION)) {
            errs.push(format!(
                "{}: runnable plugin.toml must declare `rpc_version = {CORE_PLUGIN_RPC_VERSION}`",
                manifest_path.display()
            ));
        }
        if !doc.contains_key("capabilities") {
            errs.push(format!("{}: runnable plugin.toml must declare `[capabilities]`", manifest_path.display()));
        }
    }

    let doc_emit_wildcard = doc
        .get("capabilities")
        .and_then(|c| c.get("emit_allow"))
        .and_then(Item::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str().is_some_and(|s| s.trim() == "*")));
    if doc_emit_wildcard || spec.emit_allow.iter().any(|k| k.trim() == "*") {
        errs.push(format!(
            "{}: wildcard `emit_allow = [\"*\"]` violates least privilege",
            manifest_path.display()
        ));
    }

    for t in &spec.tools {
        if t.door.is_none() {
            errs.push(format!(
                "{}: tool '{}' must declare explicit `door = \"read\" | \"two_way\" | \"one_way\"`",
                manifest_path.display(),
                t.name
            ));
        }
    }

    if errs.is_empty() { Ok(spec) } else { Err(errs) }
}

pub(super) async fn probe_live_tools(spec: &PluginSpec) -> Result<Vec<ToolDecl>, String> {
    let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let mut probe = spec.clone();
    if probe.groups.is_empty() && probe.default_enabled == Some(false) {
        probe.default_enabled = Some(true);
    }
    probe.allowed.0.insert(Capability::Tools);
    probe.host.cwd = Some(tmp.path().to_path_buf());
    probe.env.insert("IMP_STATE_DIR".into(), tmp.path().join("state").display().to_string());
    let mut oop = ExecPlugins::from_specs(vec![probe]).with_agent_id("imp-plugin-check");
    oop.prepare().await?;
    let tools = match oop.plugin_proxy(&spec.name) {
        Some(proxy) => proxy.list_tools().await,
        None => Err(format!("plugin '{}' failed to start live probe", spec.name)),
    };
    oop.shutdown().await;
    tools
}

fn normalize_schema_for_toml(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                if !val.is_null() {
                    out.insert(k.clone(), normalize_schema_for_toml(val));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter().filter(|item| !item.is_null()).map(normalize_schema_for_toml).collect(),
        ),
        other => other.clone(),
    }
}

pub(super) fn diff_tools(manifest_tools: &[ToolDecl], live_tools: &[ToolDecl]) -> Vec<String> {
    let mut errs = Vec::new();
    for lt in live_tools {
        let Some(mt) = manifest_tools.iter().find(|t| t.name == lt.name) else {
            errs.push(format!("missing `[[tools]]` entry '{}' in plugin.toml", lt.name));
            continue;
        };
        if mt.description != lt.description {
            errs.push(format!(
                "tool '{}' description drift (manifest={:?}, live={:?})",
                lt.name, mt.description, lt.description
            ));
        }
        if mt.effective_door_slug() != lt.effective_door_slug() {
            errs.push(format!(
                "tool '{}' door drift (manifest={}, live={})",
                lt.name,
                mt.effective_door_slug(),
                lt.effective_door_slug()
            ));
        }
        if mt.timeout_ms != lt.timeout_ms {
            errs.push(format!(
                "tool '{}' timeout_ms drift (manifest={:?}, live={:?})",
                lt.name, mt.timeout_ms, lt.timeout_ms
            ));
        }
        if normalize_schema_for_toml(&mt.parameters) != normalize_schema_for_toml(&lt.parameters) {
            errs.push(format!(
                "tool '{}' parameters schema drift between plugin.toml and live PluginBuilder",
                lt.name
            ));
        }
    }
    for mt in manifest_tools {
        if !live_tools.iter().any(|lt| lt.name == mt.name) {
            errs.push(format!("stale `[[tools]]` entry '{}' not exported by live plugin", mt.name));
        }
    }
    errs
}

pub(super) struct CheckOpts<'a> {
    pub target: Option<&'a str>,
    pub all: bool,
    pub live: bool,
    pub strict: bool,
    pub scope: &'a str,
    pub json_out: bool,
    pub cfg: Option<&'a Path>,
}

fn build_cli_contract_graph(
    specs: &[PluginSpec],
    cfg: Option<&Path>,
) -> Result<ContractGraph, String> {
    let cfg_path = target_config_path(cfg);
    let root_map = if cfg_path.is_file() {
        load_config_json(&cfg_path)?.as_object().cloned()
    } else {
        None
    };
    let mut graph = ContractGraph::new().with_host_bridge_producers();
    for spec in specs {
        graph.ingest_spec(spec, true, root_map.as_ref());
    }
    Ok(graph)
}

async fn check_single_dir(
    dir: &Path,
    live: bool,
) -> (CheckReportItem, Option<PluginSpec>) {
    let manifest_path = dir.join("plugin.toml");
    match check_static_manifest(dir) {
        Err(errs) => (
            CheckReportItem {
                name: dir.file_name().and_then(|n| n.to_str()).unwrap_or("unknown").to_string(),
                manifest: manifest_path.display().to_string(),
                ok: false,
                live_probed: false,
                tools_checked: 0,
                errors: errs,
            },
            None,
        ),
        Ok(spec) => {
            let mut errs = Vec::new();
            let mut live_probed = false;
            let mut tools_checked = spec.tools.len();
            if live && !spec.cmd.is_empty() && !is_store_backend_plugin(&spec.name) {
                live_probed = true;
                match probe_live_tools(&spec).await {
                    Ok(live_tools) => {
                        tools_checked = live_tools.len();
                        errs.extend(diff_tools(&spec.tools, &live_tools));
                    }
                    Err(e) => errs.push(e),
                }
            }
            let item = CheckReportItem {
                name: spec.name.clone(),
                manifest: manifest_path.display().to_string(),
                ok: errs.is_empty(),
                live_probed,
                tools_checked,
                errors: errs,
            };
            (item, Some(spec))
        }
    }
}

fn render_check_report(
    items: &[CheckReportItem],
    contracts: Option<&(usize, ContractCheckReport)>,
    scope_filter: Option<EntityScope>,
    strict: bool,
    json_out: bool,
    any_failed: bool,
) -> Result<(), String> {
    if json_out {
        let mut payload = json!({ "ok": !any_failed, "plugins": items });
        if let Some((group_count, rep)) = contracts {
            payload["contracts"] = json!({
                "strict": strict,
                "scope": scope_filter.map_or("all", EntityScope::as_str),
                "groups_checked": group_count,
                "checks": rep.check_summaries(),
                "errors": rep.errors,
                "warnings": rep.warnings,
                "findings": rep.findings,
            });
        }
        super::style::print_json(&payload)?;
    } else {
        let t = super::style::Theme::stdout();
        let te = super::style::Theme::stderr();
        let g = t.glyphs();
        let ge = te.glyphs();
        for item in items {
            if item.ok {
                let live_tag = if item.live_probed { " + live" } else { "" };
                println!(
                    "{} {} ({} tools{live_tag}) {} {}",
                    t.ok(g.ok),
                    t.bold(&item.name),
                    item.tools_checked,
                    t.dim(g.dash),
                    t.dim(&item.manifest)
                );
            } else {
                eprintln!(
                    "{} {} {} {}",
                    te.err(ge.err),
                    te.bold(&item.name),
                    te.dim(ge.dash),
                    te.dim(&item.manifest)
                );
                for err in &item.errors {
                    eprintln!("  - {err}");
                }
            }
        }
        if let Some((group_count, rep)) = contracts {
            if rep.is_clean() {
                println!(
                    "{} contracts clean ({group_count} plugin groups checked, 0 errors, 0 warnings)",
                    t.ok(g.ok)
                );
            } else {
                for err in &rep.errors {
                    eprintln!("{} contract error: {err}", te.err(ge.err));
                }
                for warn in &rep.warnings {
                    if strict {
                        eprintln!("{} contract warning (strict): {warn}", te.err(ge.err));
                    } else {
                        eprintln!("{} contract warning: {warn}", te.warn(ge.warn));
                    }
                }
            }
        }
    }
    if any_failed { Err("imp pkg check failed".into()) } else { Ok(()) }
}

pub(super) async fn cmd_check(opts: CheckOpts<'_>) -> Result<(), String> {
    let CheckOpts { target, all, live, strict, scope, json_out, cfg } = opts;
    let scope_filter = match scope.trim().to_ascii_lowercase().as_str() {
        "" | "all" => None,
        other => Some(EntityScope::parse(other).ok_or_else(|| {
            format!("invalid --scope '{scope}' (expected 'all', 'agent', or 'store')")
        })?),
    };
    let cwd_has_manifest =
        std::env::current_dir().ok().is_some_and(|c| c.join("plugin.toml").is_file());
    let check_workspace = all || (target.is_none() && !cwd_has_manifest);
    let dirs = collect_manifest_dirs(target, check_workspace, cfg)?;
    let mut items = Vec::new();
    let mut loaded_specs = Vec::new();
    let mut any_failed = false;

    let spinner = super::style::Spinner::start_if(
        !json_out && !dirs.is_empty(),
        format!("Checking {} plugin manifest(s)...", dirs.len()),
    );
    for dir in dirs {
        let (item, spec_opt) = check_single_dir(&dir, live).await;
        if !item.ok {
            any_failed = true;
        }
        items.push(item);
        if let Some(spec) = spec_opt {
            loaded_specs.push(spec);
        }
    }

    let contracts: Option<(usize, ContractCheckReport)> = if check_workspace || strict {
        let graph = build_cli_contract_graph(&loaded_specs, cfg)?;
        let group_count = match scope_filter {
            Some(sc) => graph.groups.iter().filter(|g| g.scope == sc).count(),
            None => graph.groups.len(),
        };
        let full_report = graph.check();
        let report = match scope_filter {
            Some(sc) => full_report.filtered_by_scope(sc),
            None => full_report,
        };
        if report.has_errors() || (strict && !report.warnings.is_empty()) {
            any_failed = true;
        }
        Some((group_count, report))
    } else {
        None
    };
    spinner.finish_clear();

    render_check_report(&items, contracts.as_ref(), scope_filter, strict, json_out, any_failed)
}
