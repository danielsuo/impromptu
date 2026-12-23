//! `imp inspect graph`: side-effect-free dependency web explorer (`table`, `json`, `dot`, `mermaid`)
//! and strict 6-check contract gate (`--check`, `--toggle <group>=on|off`) over [`ContractGraph`].

use impromptu_core::config::load_config_json;
use impromptu_core::contracts::{EntityScope, PluginGroupKind};
use impromptu_core::plugin::PluginSpec;
use impromptu_services::{ContractCheckReport, ContractGraph, PluginGroupContract, ToggleImpact};
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

pub(super) struct InspectGraphOpts<'a> {
    pub format: &'a str,
    pub scope: &'a str,
    pub check: bool,
    pub toggles: &'a [String],
    pub as_json: bool,
    pub cfg: Option<&'a Path>,
}

fn parse_toggle_arg(raw: &str) -> Result<(Option<EntityScope>, String, bool), String> {
    let (lhs, rhs) = raw.split_once('=').ok_or_else(|| {
        format!("invalid --toggle '{raw}' (expected '<group>=on|off' or '<scope>:<group>=on|off')")
    })?;
    let enabled = match rhs.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enable" | "enabled" => true,
        "off" | "false" | "0" | "disable" | "disabled" => false,
        _ => {
            return Err(format!(
                "invalid --toggle value '{rhs}' in '{raw}' (expected 'on' or 'off')"
            ));
        }
    };
    let (scope, name) = if let Some((sc, grp)) = lhs.trim().split_once(':') {
        let parsed = EntityScope::parse(sc.trim()).ok_or_else(|| {
            format!("invalid scope '{sc}' in --toggle '{raw}' (expected 'agent' or 'store')")
        })?;
        (Some(parsed), grp.trim().to_string())
    } else {
        (None, lhs.trim().to_string())
    };
    if name.is_empty() {
        return Err(format!("empty group name in --toggle '{raw}'"));
    }
    Ok((scope, name, enabled))
}

fn resolve_scope(
    graph: &ContractGraph,
    explicit: Option<EntityScope>,
    name: &str,
) -> Result<EntityScope, String> {
    if let Some(sc) = explicit {
        return Ok(sc);
    }
    let hits: Vec<EntityScope> = [EntityScope::Agent, EntityScope::Store]
        .into_iter()
        .filter(|sc| graph.group(*sc, name).is_some())
        .collect();
    match hits.as_slice() {
        [only] => Ok(*only),
        [] => Err(format!("unknown plugin group '{name}'")),
        _ => Err(format!(
            "group '{name}' exists in both scopes; pass 'agent:{name}=...' or 'store:{name}=...'"
        )),
    }
}

pub(super) fn run_inspect_graph(
    discovered: &[(PluginSpec, bool, String)],
    opts: InspectGraphOpts<'_>,
) -> Result<(), String> {
    let fmt = if opts.as_json {
        "json".to_string()
    } else {
        opts.format.trim().to_ascii_lowercase()
    };
    if !matches!(fmt.as_str(), "table" | "json" | "dot" | "mermaid") {
        return Err(format!(
            "invalid --format '{}' (expected 'table', 'json', 'dot', or 'mermaid')",
            opts.format
        ));
    }
    let scope_filter = match opts.scope.trim().to_ascii_lowercase().as_str() {
        "" | "all" => None,
        other => Some(EntityScope::parse(other).ok_or_else(|| {
            format!("invalid --scope '{}' (expected 'all', 'agent', or 'store')", opts.scope)
        })?),
    };

    let root_map = match opts.cfg.filter(|p| p.is_file()) {
        Some(path) => load_config_json(path)?.as_object().cloned(),
        None => None,
    };
    let mut graph = ContractGraph::new().with_host_bridge_producers();
    for (spec, enabled, _) in discovered {
        graph.ingest_spec(spec, *enabled, root_map.as_ref());
    }
    if let Some(cfg_path) = opts.cfg.filter(|p| p.is_file()) {
        if let Ok((store_specs, _)) =
            impromptu_core::plugin::load_store_plugins_with_disabled(Some(cfg_path))
        {
            for spec in &store_specs {
                let plugin_enabled = impromptu_core::plugin::is_spec_enabled_in_config(
                    spec,
                    root_map.as_ref(),
                    None,
                    None,
                );
                graph.ingest_spec(spec, plugin_enabled, root_map.as_ref());
            }
        }
    }
    ingest_inproc_agent_groups(&mut graph, root_map.as_ref());

    let mut toggle_impacts: Vec<ToggleImpact> = Vec::with_capacity(opts.toggles.len());
    for raw in opts.toggles {
        let (explicit, name, enabled) = parse_toggle_arg(raw)?;
        let sc = resolve_scope(&graph, explicit, &name)?;
        let impact = graph
            .simulate_group_toggle(sc, &name, enabled)
            .map_err(|e| e.to_string())?;
        if let Some(g) = graph.group_mut(sc, &name) {
            g.enabled = enabled;
        }
        toggle_impacts.push(impact);
    }

    let full_report = graph.check();
    let report: ContractCheckReport = match scope_filter {
        Some(sc) => full_report.filtered_by_scope(sc),
        None => full_report,
    };
    let groups: Vec<&PluginGroupContract> = graph
        .groups
        .iter()
        .filter(|g| scope_filter.is_none_or(|sc| g.scope == sc))
        .collect();
    let passed = report.is_clean();

    let rendered = match fmt.as_str() {
        "json" => render_json(&graph, &groups, &report, &toggle_impacts, scope_filter, passed)?,
        "dot" => render_dot(&graph, &groups, scope_filter),
        "mermaid" => render_mermaid(&graph, &groups, scope_filter),
        _ => render_table(&groups, &report, &toggle_impacts, scope_filter),
    };
    if let Err(e) = std::io::stdout().write_all(rendered.as_bytes()) {
        if e.kind() != std::io::ErrorKind::BrokenPipe {
            return Err(format!("stdout write failed: {e}"));
        }
    }

    if opts.check && !passed {
        return Err(format!(
            "contract graph check failed ({} error(s), {} warning(s))",
            report.errors.len(),
            report.warnings.len()
        ));
    }
    Ok(())
}

fn group_enabled_in_cfg(
    root: Option<&serde_json::Map<String, Value>>,
    group: &str,
) -> bool {
    let Some(plugins) = root.and_then(|r| r.get("plugins")).and_then(Value::as_object) else {
        return true;
    };
    if plugins
        .get("disabled")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(group)))
    {
        return false;
    }
    plugins
        .get(group)
        .and_then(Value::as_object)
        .and_then(|t| t.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

fn ingest_inproc_agent_groups(
    graph: &mut ContractGraph,
    root: Option<&serde_json::Map<String, Value>>,
) {
    let mut ctx = impromptu_core::Context::new();
    let policy = impromptu_services::ToolPolicy::default();
    let spawn = impromptu_swarm::Spawn::new(impromptu_swarm::SpawnConfig::default());
    let limits = impromptu_swarm::SpawnLimits::default();
    let _ = ctx.install(&policy);
    let _ = ctx.install(&spawn);
    let _ = ctx.install(&limits);
    let inproc = ContractGraph::from_context(&ctx, EntityScope::Agent);
    for mut g in inproc.groups {
        if graph.group(EntityScope::Agent, &g.name).is_some() {
            continue;
        }
        g.enabled = group_enabled_in_cfg(root, &g.name);
        if matches!(g.name.as_str(), "tool_policy" | "spawn_limits") {
            g.kind = PluginGroupKind::Policy;
        }
        graph.groups.push(g);
    }
    // `Spawn` installs the `agent://` emit handler onto the Agent context.
    if let Some(sp) = graph.group_mut(EntityScope::Agent, "spawn") {
        if !sp.emit_schemes.iter().any(|s| s == "agent") {
            sp.emit_schemes.push("agent".to_string());
        }
    }
    // Enrich discovered Store coordination groups with live in-proc `FuncContract`s
    // (priority, description, typed metadata) while preserving config-resolved `enabled`.
    if graph.groups.iter().any(|g| g.scope == EntityScope::Store) {
        let mut store_ctx = impromptu_core::Context::new();
        let _ = store_ctx.install(&impromptu_store::ProtectedWrites::default());
        crate::builtins::install_builtin_store_contract_plugins(&mut store_ctx);
        let _ = store_ctx.install(&impromptu_swarm::Swarm::default());
        let live_store = ContractGraph::from_context(&store_ctx, EntityScope::Store);
        for lg in live_store.groups {
            if let Some(existing) = graph.group_mut(EntityScope::Store, &lg.name) {
                existing.source = impromptu_services::ContractSource::Merged;
                existing.funcs = lg.funcs;
            }
        }
    }
}

fn render_json(
    graph: &ContractGraph,
    groups: &[&PluginGroupContract],
    report: &ContractCheckReport,
    toggle_impacts: &[ToggleImpact],
    scope_filter: Option<EntityScope>,
    passed: bool,
) -> Result<String, String> {
    let group_vals: Vec<Value> = groups
        .iter()
        .map(|g| {
            json!({
                "name": g.name,
                "binary": g.binary,
                "scope": g.scope,
                "kind": g.kind,
                "source": g.source,
                "enabled": g.enabled,
                "pinned": g.pinned,
                "requires": g.all_requires(),
                "emit_schemes": g.all_emit_schemes(),
                "on": g.all_on(),
                "emits": g.all_emits(),
                "lifecycle_emits": g.all_lifecycle_emits(),
                "state_reads": g.all_state_reads(),
                "state_writes": g.all_state_writes(),
                "tools": g.all_tools(),
                "funcs": g.funcs,
            })
        })
        .collect();
    let body = json!({
        "ok": passed,
        "passed": passed,
        "scope": scope_filter.map_or("all", EntityScope::as_str),
        "groups_checked": groups.len(),
        "checks": report.check_summaries(),
        "report": report,
        "groups": group_vals,
        "relays": graph.relays,
        "toggle_impacts": toggle_impacts,
    });
    let mut s = serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?;
    s.push('\n');
    Ok(s)
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn dot_escape(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

fn render_dot(
    graph: &ContractGraph,
    groups: &[&PluginGroupContract],
    scope_filter: Option<EntityScope>,
) -> String {
    let mut out = String::from("digraph plugin_contracts {\n  rankdir=LR;\n");
    for sc in [EntityScope::Agent, EntityScope::Store] {
        if scope_filter.is_some_and(|f| f != sc) {
            continue;
        }
        let _ = writeln!(out, "  subgraph cluster_{} {{\n    label=\"{}\";", sc.as_str(), sc.as_str());
        for g in groups.iter().filter(|g| g.scope == sc) {
            let gid = format!("g_{}_{}", sc.as_str(), sanitize_id(&g.name));
            let style = if g.enabled { "solid" } else { "dashed" };
            let _ = writeln!(
                out,
                "    {gid} [label=\"{} ({})\", shape=box, style={style}];",
                dot_escape(&g.name),
                g.kind.as_str()
            );
        }
        let _ = writeln!(out, "  }}");
    }
    for g in groups {
        let sc = g.scope.as_str();
        let gid = format!("g_{sc}_{}", sanitize_id(&g.name));
        for req in g.all_requires() {
            let rid = format!("g_{sc}_{}", sanitize_id(req.trim_end_matches("://")));
            let _ = writeln!(out, "  {gid} -> {rid} [label=\"requires\", style=bold];");
        }
        for ev in g.all_emits().into_iter().chain(g.all_lifecycle_emits()) {
            let eid = format!("ev_{sc}_{}", sanitize_id(&ev));
            let _ = writeln!(out, "  {eid} [label=\"{}\", shape=ellipse];", dot_escape(&ev));
            let _ = writeln!(out, "  {gid} -> {eid} [label=\"emits\"];");
        }
        for on in g.all_on().into_iter().filter(|p| p != "*") {
            let eid = format!("ev_{sc}_{}", sanitize_id(&on));
            let _ = writeln!(out, "  {eid} [label=\"{}\", shape=ellipse];", dot_escape(&on));
            let _ = writeln!(out, "  {eid} -> {gid} [label=\"on\"];");
        }
        for sk in g.all_state_writes() {
            let sid = format!("st_{sc}_{}", sanitize_id(&sk));
            let _ = writeln!(out, "  {sid} [label=\"state:{}\", shape=note];", dot_escape(&sk));
            let _ = writeln!(out, "  {gid} -> {sid} [label=\"writes\", style=dotted];");
        }
        for sk in g.all_state_reads() {
            let sid = format!("st_{sc}_{}", sanitize_id(&sk));
            let _ = writeln!(out, "  {sid} [label=\"state:{}\", shape=note];", dot_escape(&sk));
            let _ = writeln!(out, "  {sid} -> {gid} [label=\"reads\", style=dotted];");
        }
    }
    if scope_filter.is_none() {
        for r in &graph.relays {
            let src = format!("ev_{}_{}", r.src_scope.as_str(), sanitize_id(&r.src_topic));
            let dst = format!("ev_{}_{}", r.dst_scope.as_str(), sanitize_id(&r.dst_topic));
            let _ = writeln!(
                out,
                "  {src} -> {dst} [label=\"relay:{}\", style=dashed];",
                dot_escape(&r.id)
            );
        }
    }
    out.push_str("}\n");
    out
}

fn render_mermaid(
    graph: &ContractGraph,
    groups: &[&PluginGroupContract],
    scope_filter: Option<EntityScope>,
) -> String {
    let mut out = String::from("flowchart LR\n");
    for sc in [EntityScope::Agent, EntityScope::Store] {
        if scope_filter.is_some_and(|f| f != sc) {
            continue;
        }
        let _ = writeln!(out, "  subgraph {}[{}]", sc.as_str(), sc.as_str());
        for g in groups.iter().filter(|g| g.scope == sc) {
            let gid = format!("g_{}_{}", sc.as_str(), sanitize_id(&g.name));
            let state = if g.enabled { "" } else { " off" };
            let _ = writeln!(
                out,
                "    {gid}[\"{} ({}{state})\"]",
                dot_escape(&g.name),
                g.kind.as_str()
            );
        }
        let _ = writeln!(out, "  end");
    }
    for g in groups {
        let sc = g.scope.as_str();
        let gid = format!("g_{sc}_{}", sanitize_id(&g.name));
        for req in g.all_requires() {
            let rid = format!("g_{sc}_{}", sanitize_id(req.trim_end_matches("://")));
            let _ = writeln!(out, "  {gid} ==>|requires| {rid}");
        }
        for ev in g.all_emits() {
            let eid = format!("ev_{sc}_{}", sanitize_id(&ev));
            let _ = writeln!(out, "  {gid} -->|emits| {eid}((\"{}\"))", dot_escape(&ev));
        }
        for on in g.all_on().into_iter().filter(|p| p != "*") {
            let eid = format!("ev_{sc}_{}", sanitize_id(&on));
            let _ = writeln!(out, "  {eid}((\"{}\")) -->|on| {gid}", dot_escape(&on));
        }
        for sk in g.all_state_writes() {
            let sid = format!("st_{sc}_{}", sanitize_id(&sk));
            let _ = writeln!(out, "  {gid} -.->|writes| {sid}[/\"state:{}\"/]", dot_escape(&sk));
        }
        for sk in g.all_state_reads() {
            let sid = format!("st_{sc}_{}", sanitize_id(&sk));
            let _ = writeln!(out, "  {sid}[/\"state:{}\"/] -.->|reads| {gid}", dot_escape(&sk));
        }
    }
    if scope_filter.is_none() {
        for r in &graph.relays {
            let src = format!("ev_{}_{}", r.src_scope.as_str(), sanitize_id(&r.src_topic));
            let dst = format!("ev_{}_{}", r.dst_scope.as_str(), sanitize_id(&r.dst_topic));
            let _ = writeln!(out, "  {src} -.->|\"relay:{}\"| {dst}", dot_escape(&r.id));
        }
    }
    out
}

fn render_table(
    groups: &[&PluginGroupContract],
    report: &ContractCheckReport,
    toggle_impacts: &[ToggleImpact],
    scope_filter: Option<EntityScope>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "contract graph (scope={}, groups={}, errors={}, warnings={})",
        scope_filter.map_or("all", EntityScope::as_str),
        groups.len(),
        report.errors.len(),
        report.warnings.len()
    );
    let checks: Vec<String> = report
        .check_summaries()
        .into_iter()
        .map(|c| {
            if c.passed {
                format!("[PASS] {}", c.id)
            } else {
                format!("[FAIL:{}] {}", c.errors + c.warnings, c.id)
            }
        })
        .collect();
    let _ = writeln!(out, "checks: {}", checks.join("  "));
    let _ = writeln!(
        out,
        "{:<6} {:<22} {:<10} {:<10} {:>5} {:>4} {:>5} {:>5}  REQUIRES",
        "SCOPE", "GROUP", "KIND", "STATUS", "FUNCS", "ON", "EMITS", "STATE"
    );
    for g in groups {
        let status = match (g.enabled, g.pinned) {
            (true, true) => "pinned",
            (true, false) => "enabled",
            (false, _) => "disabled",
        };
        let emits = g.all_emits().len() + g.all_lifecycle_emits().len();
        let state = g.all_state_reads().len() + g.all_state_writes().len();
        let reqs = g.all_requires().join(",");
        let _ = writeln!(
            out,
            "{:<6} {:<22} {:<10} {:<10} {:>5} {:>4} {:>5} {:>5}  {}",
            g.scope.as_str(),
            g.name,
            g.kind.as_str(),
            status,
            g.funcs.len(),
            g.all_on().len(),
            emits,
            state,
            if reqs.is_empty() { "-" } else { reqs.as_str() }
        );
    }
    for imp in toggle_impacts {
        let _ = writeln!(
            out,
            "toggle {} ({}) -> {}  connected=[{}]",
            imp.plugin,
            imp.scope,
            if imp.enabled { "on" } else { "off" },
            imp.connected_group.join(", ")
        );
    }
    for err in &report.errors {
        let _ = writeln!(out, "error: {err}");
    }
    for warn in &report.warnings {
        let _ = writeln!(out, "warning: {warn}");
    }
    out
}
