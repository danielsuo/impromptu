//! Text and JSON output formatters for `imp inspect`.

use impromptu_core::plugin::CallbackMode;
use impromptu_services::{
    door_class_label, match_hooks_for_event, ConfigInspection, ConfigKeyProvenance,
    HookInspectEntry, MethodInspectEntry, PluginInspectEntry, RuntimeInspection, TableInspectEntry,
    ToolInspectEntry,
};
use impromptu_store::ScratchCommitResponse;
use serde::Serialize;
use serde_json::{json, Value};

pub(super) fn parse_json_arg(
    raw: Option<&str>,
    default_json: &str,
    label: &str,
) -> Result<Value, String> {
    let src = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(default_json);
    serde_json::from_str(src).map_err(|e| format!("invalid JSON for {label}: {e}"))
}

pub(super) fn print_json<T: Serialize>(value: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    println!("{s}");
    Ok(())
}

pub(super) fn compact_val(v: &Value) -> String {
    let raw = match v {
        Value::String(s) => format!("\"{s}\""),
        _ => serde_json::to_string(v).unwrap_or_else(|_| "null".into()),
    };
    if raw.chars().count() > 80 {
        let head: String = raw.chars().take(77).collect();
        format!("{head}...")
    } else {
        raw
    }
}

pub(super) fn render_overview(insp: &RuntimeInspection, as_json: bool) -> Result<(), String> {
    if as_json {
        return print_json(insp);
    }
    let s = &insp.summary;
    println!(
        "Impromptu {} Runtime Inspector (rpc v{}, mode={})",
        insp.imp_version,
        insp.rpc_version,
        if insp.live { "live" } else { "manifest" }
    );
    println!(
        "  plugins: {}/{} active  hooks: {}/{}  tools: {}/{}  methods: {}  tables: {}",
        s.plugins_active,
        s.plugins_total,
        s.hooks_active,
        s.hooks_total,
        s.tools_active,
        s.tools_total,
        s.methods_total,
        s.tables_total
    );
    println!(
        "  config:  {} ({} keys, {} overrides, exists={})",
        insp.config.config_path.as_deref().unwrap_or("<none>"),
        s.config_keys,
        s.config_overrides,
        insp.config.exists
    );
    if let Some(ref st) = insp.store {
        println!(
            "  store:   {} (exists={})",
            st["path"].as_str().unwrap_or("<none>"),
            st["exists"].as_bool().unwrap_or(false)
        );
    }
    if !insp.contract_warnings.is_empty() {
        println!("  warnings ({}):", insp.contract_warnings.len());
        for w in &insp.contract_warnings {
            println!("    - {w}");
        }
    }
    println!(
        "  drill down: imp inspect <plugins|stack|hooks|tools|methods|config|tables|trace|rpc|tool|commit> [--json]"
    );
    Ok(())
}

pub(super) fn render_stack(
    resolved: &impromptu_core::stack::ResolvedStack,
    as_json: bool,
) -> Result<(), String> {
    if as_json {
        return print_json(resolved);
    }
    println!("Stack layers ({}, bottom -> top):", resolved.entries.len());
    for entry in &resolved.entries {
        let loc = entry
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<embedded>".into());
        let rev = entry
            .base_rev
            .as_deref()
            .map(|r| format!(" (base_rev={r})"))
            .unwrap_or_default();
        println!("  - {:<12} {loc}{rev}", entry.label);
    }
    println!("Resolved plugins ({}):", resolved.plugins.len());
    for (name, unit) in &resolved.plugins {
        let prov = &unit.provenance;
        let shadowed = if prov.shadowed_labels.is_empty() {
            String::new()
        } else {
            format!(" shadows=[{}]", prov.shadowed_labels.join(","))
        };
        let cmd_flag = if prov.cmd_overridden { " cmd_overridden=true" } else { "" };
        let rev = prov
            .base_rev
            .as_deref()
            .map(|r| format!(" base_rev={r}"))
            .unwrap_or_default();
        let state = if unit.enabled { "active" } else { "disabled" };
        println!("  {name:<16} [{state:<8}] winner={}{shadowed}{cmd_flag}{rev}", prov.winning_label);
    }
    if !resolved.pinned_policies.is_empty() {
        println!("Pinned policy groups ({}):", resolved.pinned_policies.len());
        for p in &resolved.pinned_policies {
            println!("  - {} (plugin={}, layer={})", p.group, p.plugin, p.label);
        }
    }
    for d in &resolved.diagnostics {
        println!("  warning [{}]: {}", d.code, d.message);
    }
    Ok(())
}

pub(super) fn render_plugins(
    plugins: &[PluginInspectEntry],
    filter: Option<&str>,
    as_json: bool,
) -> Result<(), String> {
    let items: Vec<&PluginInspectEntry> = match filter {
        Some(name) => plugins.iter().filter(|p| p.name == name).collect(),
        None => plugins.iter().collect(),
    };
    if filter.is_some() && items.is_empty() {
        return Err(format!("plugin '{}' not found", filter.unwrap_or_default()));
    }
    if as_json {
        return print_json(&items);
    }
    println!("Plugins ({}):", items.len());
    for p in items {
        let status = if p.enabled { "active" } else { "disabled" };
        let caps = if p.allowed_capabilities.is_empty() {
            "-".into()
        } else {
            p.allowed_capabilities.join(",")
        };
        println!(
            "  {:<16} [{:<8}] tools={} hooks={} tables={} widgets={} models={} caps=[{}]",
            p.name,
            status,
            p.tools_count,
            p.hooks_count,
            p.tables_count,
            p.widgets_count,
            p.models_count,
            caps
        );
        if let Some(ref err) = p.error {
            println!("    error: {err}");
        }
        for w in &p.warnings {
            println!("    warning: {w}");
        }
    }
    Ok(())
}

pub(super) fn render_hooks(
    hooks: &[HookInspectEntry],
    event: Option<&str>,
    as_json: bool,
) -> Result<(), String> {
    let items: Vec<&HookInspectEntry> = match event {
        Some(ev) => match_hooks_for_event(hooks, ev),
        None => hooks.iter().collect(),
    };
    if as_json {
        return print_json(&items);
    }
    match event {
        Some(ev) => println!("Hooks matching '{ev}' ({}):", items.len()),
        None => println!("Hooks ({}):", items.len()),
    }
    for h in items {
        let mode = match h.mode {
            CallbackMode::Blocking => "blocking",
            CallbackMode::Async => "async",
            CallbackMode::Observe => "observe",
        };
        let state = if h.enabled && h.permitted { "active" } else { "inactive" };
        println!(
            "  #{:<3} prio={:<5} {:<8} {:<24} <- {:<14} timeout={}ms [{}]",
            h.order, h.priority, mode, h.pattern, h.plugin, h.timeout_ms, state
        );
    }
    Ok(())
}

pub(super) fn render_tools(
    tools: &[ToolInspectEntry],
    filter: Option<&str>,
    show_schema: bool,
    as_json: bool,
) -> Result<(), String> {
    let items: Vec<&ToolInspectEntry> = match filter {
        Some(name) => tools.iter().filter(|t| t.name == name).collect(),
        None => tools.iter().collect(),
    };
    if filter.is_some() && items.is_empty() {
        return Err(format!("tool '{}' not found", filter.unwrap_or_default()));
    }
    if as_json {
        return print_json(&items);
    }
    println!("Tools ({}):", items.len());
    for t in &items {
        let state = if t.enabled && t.permitted { "active" } else { "blocked" };
        println!(
            "  {:<22} {:<8} source={:<14} [{}] {}",
            t.name,
            door_class_label(t.door),
            t.source,
            state,
            t.description
        );
        if show_schema || filter.is_some() {
            let pretty =
                serde_json::to_string_pretty(&t.parameters).unwrap_or_else(|_| "{}".into());
            for line in pretty.lines() {
                println!("    {line}");
            }
        }
    }
    Ok(())
}

pub(super) fn render_methods(
    methods: &[MethodInspectEntry],
    filter: Option<&str>,
    show_schema: bool,
    as_json: bool,
) -> Result<(), String> {
    let items: Vec<&MethodInspectEntry> = match filter {
        Some(q) => methods.iter().filter(|m| m.method == q || m.method.starts_with(q)).collect(),
        None => methods.iter().collect(),
    };
    if filter.is_some() && items.is_empty() {
        return Err(format!("method '{}' not found", filter.unwrap_or_default()));
    }
    if as_json {
        return print_json(&items);
    }
    println!("RPC MethodSpecs ({}):", items.len());
    for m in &items {
        println!(
            "  {:<28} {:<12} {:<14} providers=[{}]",
            m.method,
            m.mode,
            m.category,
            m.providers.join(",")
        );
        if show_schema || filter.is_some_and(|q| q == m.method) {
            let pretty =
                serde_json::to_string_pretty(&m.input_schema).unwrap_or_else(|_| "{}".into());
            println!("    input_schema:");
            for line in pretty.lines() {
                println!("      {line}");
            }
        }
    }
    Ok(())
}

pub(super) fn render_config(
    cfg: &ConfigInspection,
    filter: Option<&str>,
    as_json: bool,
) -> Result<(), String> {
    if let Some(q) = filter {
        let prefix = format!("{q}.");
        let entries: Vec<_> =
            cfg.entries.iter().filter(|e| e.key == q || e.key.starts_with(&prefix)).collect();
        if as_json {
            return print_json(&json!({
                "config_path": cfg.config_path,
                "exists": cfg.exists,
                "filter": q,
                "layers": cfg.layers,
                "entries": entries,
            }));
        }
        println!("Config provenance matching '{q}' ({} keys):", entries.len());
        for e in entries {
            print_config_entry(e);
        }
        return Ok(());
    }
    if as_json {
        return print_json(cfg);
    }
    println!("Config layers (lowest -> highest precedence):");
    for l in &cfg.layers {
        println!(
            "  [{}] {:<12} {:<10} loaded={:<5} keys={:<3} {}",
            l.precedence, l.id, l.kind, l.loaded, l.key_count, l.label
        );
    }
    println!("Effective keys ({}, overrides={}):", cfg.entries.len(), cfg.override_count);
    for e in &cfg.entries {
        print_config_entry(e);
    }
    Ok(())
}

fn print_config_entry(e: &ConfigKeyProvenance) {
    let restart = if e.restart_required { " [restart]" } else { "" };
    println!("  {:<32} = {}  <- {}{}", e.key, compact_val(&e.value), e.source_id, restart);
    for prev in &e.overridden {
        println!("    overrides {}: {}", prev.layer_id, compact_val(&prev.value));
    }
}

pub(super) fn render_tables(
    tables: &[TableInspectEntry],
    filter: Option<&str>,
    as_json: bool,
) -> Result<(), String> {
    let items: Vec<&TableInspectEntry> = match filter {
        Some(name) => tables.iter().filter(|t| t.name == name).collect(),
        None => tables.iter().collect(),
    };
    if filter.is_some() && items.is_empty() {
        return Err(format!("table '{}' not found", filter.unwrap_or_default()));
    }
    if as_json {
        return print_json(&items);
    }
    println!("Store tables ({}):", items.len());
    for t in items {
        println!(
            "  {:<22} owner={:<12} pk={:<10} readers=[{}] writers=[{}]",
            t.name,
            t.owner.as_deref().unwrap_or(if t.core_table { "core" } else { "-" }),
            t.primary_key.as_deref().unwrap_or("-"),
            t.readers.join(","),
            t.writers.join(",")
        );
    }
    Ok(())
}

pub(super) fn render_scratch(resp: &ScratchCommitResponse, as_json: bool) -> Result<(), String> {
    if as_json {
        return print_json(resp);
    }
    println!(
        "*scratch* commit -> {} (rolled_back={}, seeded={}, source_head_seq={}, changes={}, events={})",
        if resp.ok { "OK" } else { "REJECTED" },
        resp.rolled_back,
        resp.fork.seeded_from_store,
        resp.fork.source_head_seq,
        resp.diff.change_count(),
        resp.events.len()
    );
    if let Some(ref err) = resp.error {
        println!("  error ({:?}): {err}", resp.error_kind);
    }
    if !resp.diff.nodes_created.is_empty() {
        println!("  +nodes: {}", resp.diff.nodes_created.len());
    }
    if !resp.diff.nodes_updated.is_empty() {
        println!("  ~nodes: {}", resp.diff.nodes_updated.len());
    }
    if !resp.diff.nodes_deleted.is_empty() {
        println!("  -nodes: {}", resp.diff.nodes_deleted.len());
    }
    if !resp.diff.edges_added.is_empty() || !resp.diff.edges_removed.is_empty() {
        println!("  edges: +{} -{}", resp.diff.edges_added.len(), resp.diff.edges_removed.len());
    }
    if !resp.diff.table_rows_upserted.is_empty() || !resp.diff.table_rows_deleted.is_empty() {
        println!(
            "  table_rows: ~{} -{}",
            resp.diff.table_rows_upserted.len(),
            resp.diff.table_rows_deleted.len()
        );
    }
    Ok(())
}
