//! Comprehensive behavioral tests for `ContractGraph`: all 6 static contract checks,
//! scope partitioning & cross-scope relays, `simulate_group_toggle` connected-group
//! closure, atomic `Context` group toggling, `config.toml` group toggle & schema-checked
//! config patching, runtime undeclared-emit detection, and workspace manifest strict audit.

#[path = "support/spec.rs"]
mod test_spec;

use impromptu_core::pkg::runtime::{
    manifest_declares_store_scope, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
};
use impromptu_core::{Context, Event, Func, Output, Plugin};
use impromptu_services::plugin_config::{set_plugin_group_config, set_plugin_groups_enabled};
use impromptu_core::contracts::{
    detect_undeclared_emits_in_callback,
    ContextContractExt,
    EntityScope,
    FuncContractExt,
    PluginContractMeta,
    PluginGroupKind,
};
use impromptu_core::plugin::PluginSpec;
use test_spec::load_spec_with_grant as load_spec_from_path_with_default_grant;

fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw)
}

fn apply_host_and_config(
    specs: &mut [PluginSpec],
    host: &impromptu_core::plugin::HostContext,
    plugin_configs: &std::collections::BTreeMap<String, Value>,
) {
    use impromptu_core::plugin::manifest::{
        merge_scoped_plugin_config_stripping_enabled, resolve_spec_group_configs,
    };
    let (file_root, file_err) = match host.config_path.as_deref().filter(|p| p.exists()) {
        None => (None, None),
        Some(p) => match load_config_json(p) {
            Ok(v) => (v.as_object().cloned(), None),
            Err(e) => (None, Some(e)),
        },
    };
    let store_alias = host
        .store_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(':'));
    let empty_overrides = std::collections::BTreeMap::new();
    for spec in specs {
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
        if let Some(extra) = plugin_configs.get(&spec.name) {
            match (&mut merged, extra) {
                (Value::Object(dst), Value::Object(src)) => {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                (_, v) if !v.is_null() => merged = v.clone(),
                _ => {}
            }
        }
        spec.config = merged;
        if let Some(ref e) = file_err {
            if !spec.groups.is_empty() {
                spec.group_config_error = Some(e.clone());
                continue;
            }
        }
        match resolve_spec_group_configs(
            spec,
            file_root.as_ref(),
            host.role.as_deref(),
            store_alias,
            &empty_overrides,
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
}

fn load_scoped_plugins_for_test(
    cfg_path: Option<&Path>,
    store_scope: bool,
) -> Result<Vec<PluginSpec>, String> {
    use impromptu_core::plugin::manifest::is_spec_enabled_in_config;
    use impromptu_core::plugin::{CallbackDecl, HostContext, PluginsConfig};
    let Some(cfg) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let root_val = load_config_json(cfg)?;
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        reject_legacy_plugin_config_keys(obj, Some(cfg))?;
    }
    let section: PluginsConfig = match root_val.get("plugins") {
        None => PluginsConfig::default(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| e.to_string())?,
    };
    section.parse_policies()?;
    let host = HostContext {
        config_path: Some(cfg.to_path_buf()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let cfg_dir = cfg.parent();
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for raw in &section.paths {
        let p = PathBuf::from(raw.trim());
        let p = if p.is_relative() {
            cfg_dir.map(|d| d.join(&p)).filter(|j| j.exists()).unwrap_or(p)
        } else {
            p
        };
        if store_scope {
            let mp = if p.is_dir() { p.join("plugin.toml") } else { p.clone() };
            let Ok(raw_toml) = std::fs::read_to_string(&mp) else {
                continue;
            };
            if !manifest_declares_store_scope(&raw_toml) {
                continue;
            }
        }
        let mut spec = load_spec_from_path_with_default_grant(&p, Some(cfg), false)?;
        if store_scope {
            let n = spec.name.trim();
            if !spec.is_store_oop_eligible()
                || n == "store"
                || n.ends_with("_store")
                || n.ends_with("-store")
            {
                continue;
            }
            if !spec.is_store_scope() {
                let orig = spec.scope.clone();
                for g in &mut spec.groups {
                    if g.scope.is_none() {
                        g.scope = Some(g.effective_scope(orig.as_deref()).to_string());
                    }
                }
                spec.scope = Some("store".to_string());
                let store_cbs: Vec<CallbackDecl> = spec
                    .groups
                    .iter()
                    .filter(|g| g.effective_scope(Some("store")) == "store")
                    .flat_map(|g| g.callbacks.iter().cloned())
                    .collect();
                let non_store_cbs: Vec<CallbackDecl> = spec
                    .groups
                    .iter()
                    .filter(|g| g.effective_scope(Some("store")) != "store")
                    .flat_map(|g| g.callbacks.iter().cloned())
                    .collect();
                spec.callbacks.retain(|cb| {
                    let in_non = non_store_cbs.iter().any(|n| {
                        n.pattern == cb.pattern && n.mode == cb.mode && n.command == cb.command
                    });
                    let in_st = store_cbs.iter().any(|s| {
                        s.pattern == cb.pattern && s.mode == cb.mode && s.command == cb.command
                    });
                    !in_non || in_st
                });
                for cb in store_cbs {
                    if !spec.callbacks.iter().any(|e| {
                        e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command
                    }) {
                        spec.callbacks.push(cb);
                    }
                }
            }
        } else if !spec.is_agent_oop_eligible() {
            continue;
        }
        apply_host_and_config(
            std::slice::from_mut(&mut spec),
            &host,
            &std::collections::BTreeMap::new(),
        );
        if let Some(err) = spec.group_config_error.clone() {
            return Err(err);
        }
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            continue;
        }
        if !seen.insert(spec.name.clone()) {
            return Err(format!("duplicate plugin name '{}'", spec.name));
        }
        out.push(spec);
    }
    Ok(out)
}

fn load_plugins_from_config(cfg_path: Option<&Path>) -> Result<Vec<PluginSpec>, String> {
    load_scoped_plugins_for_test(cfg_path, false)
}

fn load_store_plugins_from_config(cfg_path: Option<&Path>) -> Result<Vec<PluginSpec>, String> {
    load_scoped_plugins_for_test(cfg_path, true)
}

fn collect_disabled_group_names(
    root: Option<&serde_json::Map<String, Value>>,
    scope: &str,
) -> std::collections::BTreeSet<String> {
    use impromptu_core::plugin::manifest::is_plugin_name_enabled_in_config;
    use impromptu_core::plugin::RESERVED_PLUGINS_TABLE_KEYS;
    let mut candidates = std::collections::BTreeSet::new();
    let Some(root) = root else {
        return candidates;
    };
    if let Some(t) = root.get("plugins").and_then(Value::as_object) {
        if let Some(arr) = t.get("disabled").and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    candidates.insert(s.to_string());
                }
            }
        }
        for k in t.keys() {
            if !RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
                candidates.insert(k.clone());
            }
        }
    }
    if !scope.eq_ignore_ascii_case("store") {
        for (k, v) in root {
            if !matches!(k.as_str(), "plugins" | "store" | "stores" | "roles")
                && v.get("enabled").and_then(Value::as_bool) == Some(false)
            {
                candidates.insert(k.clone());
            }
        }
    }
    candidates
        .into_iter()
        .filter(|name| {
            !is_plugin_name_enabled_in_config(Some(root), scope, name, true, None, None)
        })
        .collect()
}
use impromptu_core::{annotate_contract, annotate_contract_with_lifecycle};
use impromptu_services::{
    is_graph_state_key, ContractFindingKind, ContractGraph, ContractSeverity, PluginGroupContract,
    ToggleCheckError,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn group(name: &str, scope: EntityScope) -> PluginGroupContract {
    PluginGroupContract {
        name: name.to_string(),
        scope,
        enabled: true,
        kind: PluginGroupKind::Policy,
        has_tables_capability: true,
        ..PluginGroupContract::default()
    }
}

fn find_plugins_root(base: &Path, depth: usize) -> Option<PathBuf> {
    if base.join("packages/swarm/plugin.toml").is_file() {
        return Some(base.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(base).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_plugins_root(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn workspace_root() -> PathBuf {
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(dir)
            .parent()
            .and_then(|d| d.parent())
            .unwrap_or_else(|| Path::new(dir));
        if p.join("packages/swarm/plugin.toml").is_file() {
            return p.to_path_buf();
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_plugins_root(Path::new(&srcdir), 8) {
            return found;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_plugins_root(&cwd, 6) {
            return found;
        }
    }
    panic!("could not locate workspace plugins/ directory");
}

fn load_workspace_specs(root: &Path) -> Vec<PluginSpec> {
    let mut specs = Vec::new();
    let mut entries: Vec<PathBuf> = Vec::new();
    let agent_dir = root.join("agent");
    if agent_dir.join("plugin.toml").is_file() {
        entries.push(agent_dir);
    }
    for container in ["packages", "state"] {
        let dir = root.join(container);
        entries.extend(
            std::fs::read_dir(&dir)
                .unwrap_or_else(|e| panic!("read {container}/: {e}"))
                .filter_map(|e| e.ok().map(|d| d.path()))
                .filter(|p| p.join("plugin.toml").is_file()),
        );
    }
    entries.sort();
    for dir in entries {
        let spec = load_spec_from_path_with_default_grant(&dir, None, true)
            .unwrap_or_else(|e| panic!("load {}: {e}", dir.display()));
        specs.push(spec);
    }
    specs
}

#[test]
fn check1_duplicate_owner_and_unowned_table_are_scope_partitioned() {
    let mut a1 = group("alpha", EntityScope::Agent);
    a1.tools = vec!["shared_tool".into()];
    a1.owned_tables = vec!["alpha_rows".into()];
    a1.emit_schemes = vec!["agent".into()];

    let mut a2 = group("beta", EntityScope::Agent);
    a2.tools = vec!["shared_tool".into()];
    a2.owned_tables = vec!["alpha_rows".into()];
    a2.emit_schemes = vec!["AGENT://".into()];
    a2.read_tables = vec!["ghost_table".into()];

    // Identical tool & scheme in `Store` scope must NOT collide with `Agent`.
    let mut s1 = group("store_alpha", EntityScope::Store);
    s1.tools = vec!["shared_tool".into()];
    s1.emit_schemes = vec!["agent".into()];

    let mut g = ContractGraph::new();
    g.groups = vec![a1, a2, s1];
    let rep = g.check();

    let dup_subjects: Vec<&str> = rep
        .findings
        .iter()
        .filter(|f| {
            f.kind == ContractFindingKind::DuplicateOwner
                && f.severity == ContractSeverity::Error
                && f.scope == EntityScope::Agent
        })
        .map(|f| f.subject.as_str())
        .collect();
    assert_eq!(dup_subjects, vec!["tool:shared_tool", "table:alpha_rows", "agent://"]);

    assert!(rep.findings.iter().any(|f| {
        f.kind == ContractFindingKind::UnownedTable
            && f.severity == ContractSeverity::Error
            && f.plugin == "beta"
            && f.subject == "ghost_table"
    }));
    assert!(
        rep.filtered_by_scope(EntityScope::Store).is_clean(),
        "Store scope must not inherit Agent collisions: {:?}",
        rep.findings
    );
}

#[test]
fn check2_missing_requires_covers_plugins_schemes_and_scope_boundaries() {
    let mut store = group("store", EntityScope::Store);
    store.pinned = true;
    store.emit_schemes = vec!["store".into()];

    let mut disabled_cap = group("fs", EntityScope::Agent);
    disabled_cap.enabled = false;

    let mut safe_fs = group("safe_fs", EntityScope::Agent);
    safe_fs.requires = vec!["fs".into(), "missing_cap".into(), "store://".into()];

    let mut g = ContractGraph::new();
    g.groups = vec![store, disabled_cap, safe_fs];
    let rep = g.check();

    let reqs: Vec<(&str, Vec<&str>)> = rep
        .findings
        .iter()
        .filter(|f| {
            f.kind == ContractFindingKind::MissingRequires && f.severity == ContractSeverity::Error
        })
        .map(|f| {
            (
                f.subject.as_str(),
                f.related_plugins.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        })
        .collect();
    // `store://` in Store scope must NOT satisfy `store://` required in Agent scope.
    assert_eq!(
        reqs,
        vec![
            ("fs", vec!["fs"]),
            ("missing_cap", vec![]),
            ("store://", vec![]),
        ]
    );

    // Registering an enabled Agent-side `store://` bridge satisfies `store://`.
    let mut agent_store = group("store", EntityScope::Agent);
    agent_store.emit_schemes = vec!["store".into()];
    g.groups.push(agent_store);
    let rep2 = g.check();
    assert!(!rep2.findings.iter().any(|f| f.subject == "store://"));
}

#[test]
fn check3_and_check4_dangling_on_orphan_emit_no_consumer_loophole_and_relays() {
    // Two consumers listening on the same unproduced topic must BOTH be flagged
    // (eliminating the legacy consumer-callback-as-producer loophole).
    let mut c1 = group("listener_a", EntityScope::Agent);
    c1.on = vec!["phantom.event".into(), "app.start".into(), "trace.callback".into(), "lc.tick".into()];
    let mut c2 = group("listener_b", EntityScope::Agent);
    c2.on = vec!["phantom.event".into()];

    // `lifecycle_emits` satisfies `lc.tick` AND never triggers `orphan_emit` on `lc.unused`.
    let mut lc = group("clock", EntityScope::Agent);
    lc.lifecycle_emits = vec!["lc.tick".into(), "lc.unused".into()];
    lc.emits = vec!["domain.unheard".into(), "domain.widget_only".into()];

    // Widget subscription satisfies domain `emits`.
    let mut dash = group("dash", EntityScope::Agent);
    dash.widgets.push(impromptu_services::WidgetContract {
        id: "w1".into(),
        subscribes: vec!["domain.widget_*".replace('*', "")],
        ..Default::default()
    });
    dash.widgets[0].subscribes = vec!["domain.widget_only".into()];

    // Cross-scope relay: Store `wake.deliver` -> Agent `store.event` via `store_client`.
    let mut att = group("attention_cap", EntityScope::Store);
    att.emits = vec!["wake.deliver".into()];
    let store_bridge = group("store_client", EntityScope::Agent);
    let mut bridge_consumer = group("actor_bridge", EntityScope::Agent);
    bridge_consumer.on = vec!["store.event".into()];

    let mut g = ContractGraph::new();
    g.groups = vec![c1, c2, lc, dash, att, store_bridge, bridge_consumer];
    let rep = g.check();

    let dangling: Vec<(&str, &str)> = rep
        .findings
        .iter()
        .filter(|f| f.kind == ContractFindingKind::DanglingOn)
        .map(|f| (f.plugin.as_str(), f.subject.as_str()))
        .collect();
    assert_eq!(
        dangling,
        vec![("listener_a", "phantom.event"), ("listener_b", "phantom.event")],
        "both mutual consumers must be dangling while kernel, lifecycle, and relayed store.event pass"
    );

    let orphans: Vec<(&str, &str)> = rep
        .findings
        .iter()
        .filter(|f| f.kind == ContractFindingKind::OrphanEmit)
        .map(|f| (f.plugin.as_str(), f.subject.as_str()))
        .collect();
    assert_eq!(
        orphans,
        vec![("clock", "domain.unheard")],
        "domain.unheard must be orphan; lc.unused, domain.widget_only, and relayed wake.deliver must pass"
    );

    // Disabling the `via_group` (`store_client` in Agent) breaks BOTH ends of the cross-scope relay.
    g.group_mut(EntityScope::Agent, "store_client").unwrap().enabled = false;
    let rep_broken = g.check();
    assert!(rep_broken.findings.iter().any(|f| {
        f.kind == ContractFindingKind::DanglingOn
            && f.plugin == "actor_bridge"
            && f.subject == "store.event"
    }));
    assert!(rep_broken.findings.iter().any(|f| {
        f.kind == ContractFindingKind::OrphanEmit
            && f.plugin == "attention_cap"
            && f.subject == "wake.deliver"
    }));
}

#[test]
fn check5_state_keys_dangling_orphan_incomplete_pair_glob_and_graph_skip() {
    let mut skills = group("skills", EntityScope::Agent);
    skills.state_writes = vec!["skills.loaded".into(), "skills.unread_blob".into()];

    let mut guards = group("skill_guards", EntityScope::Agent);
    guards.state_reads = vec![
        "skills.loaded".into(),
        "skills.missing_key".into(),
        "node:agent:*".into(),
        "edges?kind=blocks".into(),
        "events?since=0".into(),
        "tag_entries:task".into(),
    ];

    // Store group sharing `swarm.pool.*` across `pool_caps` (writer) and `model_pool_caps` (reader).
    let mut pool = group("pool_caps", EntityScope::Store);
    pool.enabled = false;
    pool.state_reads = vec!["swarm.pool.*".into()];
    pool.state_writes = vec!["swarm.pool.*".into()];

    let mut model_pool = group("model_pool_caps", EntityScope::Store);
    model_pool.state_reads = vec!["swarm.pool.primary.count".into(), "node:*".into()];

    // An Agent-scope writer for `swarm.pool.*` must NOT satisfy Store-scope reader.
    let mut agent_decoy = group("agent_decoy", EntityScope::Agent);
    agent_decoy.state_reads = vec!["swarm.pool.*".into()];
    agent_decoy.state_writes = vec!["swarm.pool.*".into()];

    let mut g = ContractGraph::new();
    g.groups = vec![skills, guards, pool, model_pool, agent_decoy];
    let rep = g.check();

    assert!(rep.findings.iter().any(|f| {
        f.kind == ContractFindingKind::DanglingStateKey
            && f.plugin == "skill_guards"
            && f.subject == "skills.missing_key"
    }));
    assert!(rep.findings.iter().any(|f| {
        f.kind == ContractFindingKind::OrphanStateKey
            && f.plugin == "skills"
            && f.subject == "skills.unread_blob"
    }));
    assert!(rep.findings.iter().any(|f| {
        f.kind == ContractFindingKind::IncompleteStatePair
            && f.scope == EntityScope::Store
            && f.plugin == "model_pool_caps"
            && f.subject == "swarm.pool.primary.count"
            && f.related_plugins == vec!["pool_caps".to_string()]
    }));
    assert!(
        !rep.findings.iter().any(|f| {
            f.subject.starts_with("node")
                || f.subject.starts_with("edges")
                || f.subject.starts_with("events")
                || f.subject.starts_with("tag_entries")
                || f.subject == "skills.loaded"
        }),
        "graph paths and matched skills.loaded must be clean: {:?}",
        rep.findings
    );
}

#[test]
fn check5_graph_state_keys_include_head_seq_without_dangling_findings() {
    for key in ["nodes", "edges", "events", "head_seq", " head_seq "] {
        assert!(is_graph_state_key(key), "expected graph state key: {key:?}");
    }
    for key in ["", "head_seq:1", "head_seq?since=0", "head_seq_cursor", "swarm.head_seq"] {
        assert!(!is_graph_state_key(key), "expected non-graph state key: {key:?}");
    }

    let mut reader = group("store_reader", EntityScope::Store);
    reader.state_reads = vec![
        "nodes".into(),
        "edges".into(),
        "events".into(),
        "head_seq".into(),
        " head_seq ".into(),
        "head_seq_cursor".into(),
    ];

    let mut g = ContractGraph::new();
    g.groups = vec![reader];
    let rep = g.check();

    let dangling: Vec<&str> = rep
        .findings
        .iter()
        .filter(|f| f.kind == ContractFindingKind::DanglingStateKey)
        .map(|f| f.subject.as_str())
        .collect();
    assert_eq!(
        dangling,
        vec!["head_seq_cursor"],
        "exact Store graph keys (including head_seq) must not dangle: {:?}",
        rep.findings
    );
    assert_eq!(rep.findings.len(), 1, "unexpected extra findings: {:?}", rep.findings);
}

#[test]
fn check6_event_schema_compatibility_catches_type_required_and_enum_drift() {
    let mut prod = group("producer", EntityScope::Store);
    prod.emits = vec!["job.finished".into(), "job.progress".into()];
    prod.event_schemas.insert(
        "job.finished".into(),
        json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "status": { "type": "string", "enum": ["ok", "failed", "cancelled"] }
            }
        }),
    );
    prod.event_schemas.insert(
        "job.progress".into(),
        json!({
            "type": "object",
            "required": ["pct"],
            "properties": { "pct": { "type": "integer" } }
        }),
    );

    let mut cons = group("consumer", EntityScope::Store);
    cons.on = vec!["job.finished".into(), "job.progress".into()];
    cons.event_schemas.insert(
        "job.finished".into(),
        json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "status": { "type": "string", "enum": ["ok", "failed"] }
            }
        }),
    );
    // `integer` satisfies `number` — `job.progress` must pass cleanly.
    cons.event_schemas.insert(
        "job.progress".into(),
        json!({
            "type": "object",
            "required": ["pct"],
            "properties": { "pct": { "type": "number" } }
        }),
    );

    let mut g = ContractGraph::new();
    g.groups = vec![prod, cons];
    let rep = g.check();
    let mismatches: Vec<&str> = rep
        .findings
        .iter()
        .filter(|f| f.kind == ContractFindingKind::SchemaMismatch)
        .map(|f| f.subject.as_str())
        .collect();
    assert_eq!(mismatches, vec!["job.finished"]);
    let summaries = rep.check_summaries();
    assert_eq!(summaries.len(), 6);
    assert_eq!(summaries[5].id, "schema_mismatch");
    assert_eq!(summaries[5].errors, 1);
    assert!(!summaries[5].passed);
}

#[test]
fn workspace_manifests_pass_strict_and_simulate_toggle_computes_exact_closures() {
    let specs = load_workspace_specs(&workspace_root());
    let mut g = ContractGraph::from_specs(&specs).with_host_bridge_producers();

    let report = g.check();
    assert!(
        report.is_clean(),
        "OSS workspace plugins must have 0 errors and 0 warnings, got: {:#?}",
        report.findings
    );
    assert!(report.check_summaries().iter().all(|s| s.passed));

    // Pinned groups (`turn` in Agent, `store` in Store) fail closed with `Pinned`.
    assert_eq!(
        g.simulate_group_toggle(EntityScope::Agent, "turn", false),
        Err(ToggleCheckError::Pinned {
            scope: EntityScope::Agent,
            plugin: "turn".into()
        })
    );
    assert_eq!(
        g.simulate_group_toggle(EntityScope::Store, "store", false),
        Err(ToggleCheckError::Pinned {
            scope: EntityScope::Store,
            plugin: "store".into()
        })
    );
    assert_eq!(
        g.simulate_group_toggle(EntityScope::Store, "nonexistent", false),
        Err(ToggleCheckError::NotFound {
            scope: EntityScope::Store,
            plugin: "nonexistent".into()
        })
    );

    // Disabling `wake_router` computes the exact 3-group coordination closure (`tasks::task_dag`
    // uses `lifecycle_emits = ["task.unblocked", ...]` so it stays enabled in solo mode).
    let wake_impact = g
        .simulate_group_toggle(EntityScope::Store, "wake_router", false)
        .expect("simulate wake_router off");
    assert!(!wake_impact.has_blocking());
    assert!(wake_impact.has_warnings());
    assert!(wake_impact.requires_confirmation());
    assert_eq!(wake_impact.dangling_on.len(), 1);
    assert_eq!(wake_impact.dangling_on[0].plugin, "attention_cap");
    assert_eq!(wake_impact.dangling_on[0].subject, "wake.dispatch");
    assert_eq!(wake_impact.orphan_emits.len(), 2);
    assert_eq!(
        wake_impact.connected_group,
        vec!["wake_router", "attention_cap", "review_gate"]
    );

    // Applying the full connected_group disable leaves the Store scope 100% clean (0 errors, 0 warnings),
    // and simulating re-enable of `wake_router` recovers its downstream `attention_cap` closure cleanly.
    for name in &wake_impact.connected_group {
        g.group_mut(EntityScope::Store, name).unwrap().enabled = false;
    }
    assert!(
        g.check().is_clean(),
        "cascade-disabled graph must have 0 errors and 0 warnings: {:#?}",
        g.check().findings
    );
    let reenable = g
        .simulate_group_toggle(EntityScope::Store, "wake_router", true)
        .expect("simulate wake_router on");
    assert_eq!(
        reenable.connected_group,
        vec!["wake_router", "attention_cap", "review_gate"]
    );
    for name in &reenable.connected_group {
        g.group_mut(EntityScope::Store, name).unwrap().enabled = true;
    }
    assert!(g.check().is_clean());

    // Disabling `skills` catches both blocking `requires` AND `incomplete_state_pair` on `skills.loaded`.
    let skills_impact = g
        .simulate_group_toggle(EntityScope::Agent, "skills", false)
        .expect("simulate skills off");
    assert!(skills_impact.has_blocking());
    assert_eq!(skills_impact.blocking_requires.len(), 1);
    assert_eq!(skills_impact.incomplete_state_pairs.len(), 1);
    assert_eq!(skills_impact.incomplete_state_pairs[0].subject, "skills.loaded");
    assert_eq!(skills_impact.connected_group, vec!["skills", "skill_guards"]);

    // Disabling a leaf policy (`safe_shell`, `safe_fs`, `safe_net`, `path_locks`, `pool_caps`) is clean (0 warnings).
    for (scope, leaf) in [
        (EntityScope::Agent, "safe_shell"),
        (EntityScope::Agent, "safe_fs"),
        (EntityScope::Agent, "safe_net"),
        (EntityScope::Store, "path_locks"),
    ] {
        let imp = g.simulate_group_toggle(scope, leaf, false).unwrap();
        assert!(
            !imp.requires_confirmation(),
            "leaf policy {leaf} ({scope}) must disable with zero warnings, got {imp:#?}"
        );
        assert_eq!(imp.connected_group, vec![leaf.to_string()]);
    }
}

struct CountingRule {
    id: &'static str,
    on: &'static str,
    emits: &'static [&'static str],
    pinned: bool,
    hits: Arc<AtomicUsize>,
}

impl Plugin for CountingRule {
    fn name(&self) -> &str {
        self.id
    }
    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if self.pinned {
            ctx.declare_plugin_contract(
                PluginContractMeta::new(self.id, EntityScope::Store)
                    .pinned(true)
                    .lifecycle_emits(self.emits),
            );
        }
        let hits = Arc::clone(&self.hits);
        let emits: Vec<String> = self.emits.iter().map(|s| (*s).to_string()).collect();
        let f = if self.pinned {
            annotate_contract_with_lifecycle(
                Func::on(self.id, [self.on], move |_inp, _st| {
                    let h = Arc::clone(&hits);
                    let em = emits.clone();
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        let mut out = Output::default();
                        for topic in em {
                            out.emit.push(Event::new(topic, Value::Null));
                        }
                        Ok(out)
                    }
                }),
                "pinned producer",
                &[],
                self.emits,
                &[],
                &[],
                &[],
            )
        } else {
            annotate_contract(
                Func::on(self.id, [self.on], move |_inp, _st| {
                    let h = Arc::clone(&hits);
                    let em = emits.clone();
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        let mut out = Output::default();
                        for topic in em {
                            out.emit.push(Event::new(topic, Value::Null));
                        }
                        Ok(out)
                    }
                }),
                "toggleable rule",
                self.emits,
                &[],
                &[],
                &["core_bus"],
            )
        };
        ctx.func(f);
        Ok(())
    }
}

#[tokio::test]
async fn live_context_atomic_batch_toggle_and_undeclared_emit_trace() {
    let h_bus = Arc::new(AtomicUsize::new(0));
    let h_prod = Arc::new(AtomicUsize::new(0));
    let h_cons = Arc::new(AtomicUsize::new(0));

    let mut store_ctx = Context::new();
    store_ctx
        .install(&CountingRule {
            id: "core_bus",
            on: "app.start",
            emits: &["bus.tick"],
            pinned: true,
            hits: Arc::clone(&h_bus),
        })
        .unwrap();
    store_ctx
        .install(&CountingRule {
            id: "rule_a",
            on: "bus.tick",
            emits: &["rule.signal"],
            pinned: false,
            hits: Arc::clone(&h_prod),
        })
        .unwrap();
    store_ctx
        .install(&CountingRule {
            id: "rule_b",
            on: "rule.signal",
            emits: &[],
            pinned: false,
            hits: Arc::clone(&h_cons),
        })
        .unwrap();

    // Same-name group in Agent scope verifies cross-scope disable isolation.
    let mut agent_ctx = Context::new();
    agent_ctx.func(
        Func::on("rule_a", ["app.start"], |_inp, _st| async { Ok(Output::default()) })
            .with_meta_field("plugin", json!("rule_a"))
            .with_contract("agent rule_a", &[], &[], &[], &[]),
    );

    assert!(ContractGraph::from_contexts(Some(&agent_ctx), Some(&store_ctx))
        .check()
        .is_clean());

    // Batch containing a pinned group rejects atomically without disabling `rule_a`.
    let err = store_ctx
        .set_plugin_groups_enabled(&["rule_a".into(), "core_bus".into()], false)
        .unwrap_err();
    assert!(err.contains("pinned"), "{err}");
    assert!(store_ctx.is_plugin_group_enabled("rule_a"));

    // Batch containing an unknown group rejects atomically without disabling `rule_a`.
    let err = store_ctx
        .set_plugin_groups_enabled(&["rule_a".into(), "no_such_group".into()], false)
        .unwrap_err();
    assert!(err.contains("not installed"), "{err}");
    assert!(store_ctx.is_plugin_group_enabled("rule_a"));

    // Atomic batch disable of `["rule_a", "rule_b"]` keeps `store_ctx` clean, preserves
    // Agent-scope `rule_a` enabled, and suppresses `rule_a` + `rule_b` callbacks.
    let changed = store_ctx
        .set_plugin_groups_enabled(&["rule_a".into(), "rule_b".into()], false)
        .unwrap();
    assert_eq!(changed, 2);
    let cg = ContractGraph::from_contexts(Some(&agent_ctx), Some(&store_ctx));
    assert!(cg.check().is_clean());
    assert!(!cg.group(EntityScope::Store, "rule_a").unwrap().enabled);
    assert!(!cg.group(EntityScope::Store, "rule_b").unwrap().enabled);
    assert!(cg.group(EntityScope::Agent, "rule_a").unwrap().enabled);

    store_ctx.run().await.unwrap();
    assert_eq!(h_bus.load(Ordering::SeqCst), 1);
    assert_eq!(h_prod.load(Ordering::SeqCst), 0);
    assert_eq!(h_cons.load(Ordering::SeqCst), 0);

    // Atomic re-enable restores both funcs and dispatches full `app.start -> bus.tick -> rule.signal`.
    let restored = store_ctx
        .set_plugin_groups_enabled(&["rule_a".into(), "rule_b".into()], true)
        .unwrap();
    assert_eq!(restored, 2);
    store_ctx.run().await.unwrap();
    assert_eq!(h_bus.load(Ordering::SeqCst), 2);
    assert_eq!(h_prod.load(Ordering::SeqCst), 1);
    assert_eq!(h_cons.load(Ordering::SeqCst), 1);

    // Runtime undeclared-emit check flags rogue domain events while allowing declared & trace.*.
    let trace_payload = json!({
        "input": { "name": "rule_a", "event": { "kind": "bus.tick" } },
        "output": {
            "Ok": {
                "emit": [
                    { "kind": "rule.signal" },
                    { "kind": "trace.debug" },
                    { "kind": "rogue.undeclared" }
                ]
            }
        }
    });
    let undeclared = detect_undeclared_emits_in_callback(&store_ctx, &trace_payload);
    assert_eq!(undeclared.len(), 1);
    assert_eq!(undeclared[0]["event"], "rogue.undeclared");
    assert_eq!(undeclared[0]["plugin"], "rule_a");
}

#[test]
fn config_group_toggle_and_schema_patch_validate_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        r#"
model = "gemini:test"

[plugins]
disabled = ["safe_shell"]

[plugins.custom]
enabled = false
grant_manifest = true

[plugins.attention_cap]
enabled = true
window_ms = 2000
"#,
    )
    .unwrap();

    // Reserved table keys (`oop`, `disabled`, `paths`, `dirs`, `auto_reload`) fail closed.
    for bad in ["oop", "disabled", "paths", "dirs", "auto_reload"] {
        assert!(
            set_plugin_groups_enabled(&cfg, EntityScope::Agent, &[bad.into()], false).is_err(),
            "expected reserved key {bad} to fail"
        );
        assert!(set_plugin_group_config(
            &cfg,
            EntityScope::Agent,
            bad,
            &serde_json::Map::new(),
            None
        )
        .is_err());
    }

    // Re-enabling strips `disabled` list and updates explicit `[plugins.custom].enabled`.
    set_plugin_groups_enabled(
        &cfg,
        EntityScope::Agent,
        &["safe_shell".into(), "custom".into()],
        true,
    )
    .unwrap();
    // Atomic multi-group Store toggle writes all 4 groups under [plugins.*] and preserves `window_ms` & `model`.
    set_plugin_groups_enabled(
        &cfg,
        EntityScope::Store,
        &[
            "wake_router".into(),
            "attention_cap".into(),
            "review_gate".into(),
            "task_dag".into(),
        ],
        false,
    )
    .unwrap();

    let loaded = load_config_json(&cfg).unwrap();
    assert_eq!(loaded["model"], "gemini:test");
    assert_eq!(loaded["plugins"]["safe_shell"]["enabled"], true);
    assert_eq!(loaded["plugins"]["disabled"], json!([]));
    assert_eq!(loaded["plugins"]["custom"]["enabled"], true);
    assert_eq!(loaded["plugins"]["custom"]["grant_manifest"], true);
    for g in ["wake_router", "attention_cap", "review_gate", "task_dag"] {
        assert_eq!(loaded["plugins"][g]["enabled"], false);
    }
    assert_eq!(loaded["plugins"]["attention_cap"]["window_ms"], 2000);

    // Schema validation rejects bad values, `enabled`, and host policy keys without mutating disk.
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "window_ms": { "type": "integer", "minimum": 0 },
            "max_open_ideas_per_scope": { "type": "integer", "minimum": 1 },
            "deliver_leading_edge": { "type": "boolean" }
        }
    });
    let before_bytes = std::fs::read_to_string(&cfg).unwrap();
    for bad_patch in [
        json!({ "max_open_ideas_per_scope": 0 }),
        json!({ "window_ms": "not-an-int" }),
        json!({ "unknown_key": true }),
        json!({ "enabled": true }),
        json!({ "grant_manifest": true }),
    ] {
        let map = bad_patch.as_object().unwrap();
        assert!(
            set_plugin_group_config(&cfg, EntityScope::Store, "attention_cap", map, Some(&schema))
                .is_err(),
            "expected invalid patch {bad_patch} to be rejected"
        );
    }
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), before_bytes);

    // Valid patch applies cleanly, preserves `enabled = false` & host policy keys, and `null` deletes optional keys.
    let eff = set_plugin_group_config(
        &cfg,
        EntityScope::Store,
        "attention_cap",
        json!({ "window_ms": 5000, "max_open_ideas_per_scope": 25, "deliver_leading_edge": false })
            .as_object()
            .unwrap(),
        Some(&schema),
    )
    .unwrap();
    assert_eq!(
        eff,
        json!({ "window_ms": 5000, "max_open_ideas_per_scope": 25, "deliver_leading_edge": false })
    );
    let eff2 = set_plugin_group_config(
        &cfg,
        EntityScope::Store,
        "attention_cap",
        json!({ "deliver_leading_edge": null }).as_object().unwrap(),
        Some(&schema),
    )
    .unwrap();
    assert_eq!(eff2, json!({ "window_ms": 5000, "max_open_ideas_per_scope": 25 }));
    let after = load_config_json(&cfg).unwrap();
    assert_eq!(after["plugins"]["attention_cap"]["enabled"], false);
    assert_eq!(after["plugins"]["attention_cap"]["window_ms"], 5000);
    assert!(after["plugins"]["attention_cap"].get("deliver_leading_edge").is_none());
    // Also verify preserving `grant_manifest` alongside schema-validated params with `additionalProperties = false`.
    let custom_eff = set_plugin_group_config(
        &cfg,
        EntityScope::Agent,
        "custom",
        json!({ "window_ms": 100 }).as_object().unwrap(),
        Some(&schema),
    )
    .unwrap();
    assert_eq!(custom_eff, json!({ "window_ms": 100 }));
    let after_custom = load_config_json(&cfg).unwrap();
    assert_eq!(after_custom["plugins"]["custom"]["grant_manifest"], true);
    assert_eq!(after_custom["plugins"]["custom"]["enabled"], true);
    assert_eq!(after_custom["plugins"]["custom"]["window_ms"], 100);
}

#[test]
fn unsplit_agent_toggle_precedence_reserved_keys_and_config_stripping() {
    use impromptu_core::plugin::{HostContext, RESERVED_PLUGINS_TABLE_KEYS};
    use impromptu_services::discover_config_root_and_builtin_plugins_with_contracts as discover_config_root_and_builtin_plugins_tolerant;
    use impromptu_services::plugin_host::compute_spec_hash;
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("solo_agent");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(
        pdir.join("plugin.toml"),
        r#"
name = "solo_agent"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]
consumes = ["app.start"]

[capabilities]
allow = ["tools", "events.async"]

[config_schema]
type = "object"
additionalProperties = false
[config_schema.properties]
max_rps = { type = "integer", minimum = 1 }
mode = { type = "string", enum = ["strict", "warn"] }

[[tools]]
name = "solo_ping"
description = "Ping"
parameters = { type = "object" }

[[callbacks]]
pattern = "app.start"
mode = "async"
"#,
    )
    .unwrap();

    let cfg = tmp.path().join("config.toml");
    let pdir_toml = pdir.to_string_lossy().replace('\\', "/");
    std::fs::write(
        &cfg,
        format!("[plugins]\npaths = [\"{pdir_toml}\"]\n[plugins.solo_agent]\ngrant_manifest = true\n"),
    )
    .unwrap();

    // Every reserved [plugins] key is rejected identically by toggle and config writers.
    for reserved in RESERVED_PLUGINS_TABLE_KEYS {
        assert!(
            set_plugin_groups_enabled(
                &cfg,
                EntityScope::Agent,
                &[(*reserved).to_string()],
                false,
            )
            .is_err(),
            "reserved key '{reserved}' must be rejected by toggle"
        );
        assert!(
            set_plugin_group_config(
                &cfg,
                EntityScope::Agent,
                reserved,
                json!({"k": 1}).as_object().unwrap(),
                None,
            )
            .is_err(),
            "reserved key '{reserved}' must be rejected by config patch"
        );
    }

    // 1. Disabling an unsplit Agent plugin via `set_plugin_groups_enabled` disables it in runtime
    //    discovery, `load_plugins_from_config`, `has_any_enabled_group`, and tool/callback gates.
    set_plugin_groups_enabled(&cfg, EntityScope::Agent, &["solo_agent".into()], false).unwrap();
    let disc = discover_config_root_and_builtin_plugins_tolerant(Some(&cfg), &[], &[]);
    assert!(disc.issues.is_empty(), "{:?}", disc.issues);
    let (solo_spec, solo_en, _) = disc
        .plugins
        .iter()
        .find(|(s, _, _)| s.name == "solo_agent")
        .unwrap();
    assert!(!solo_en, "unsplit Agent plugin must be disabled in discovery");
    assert!(!solo_spec.has_any_enabled_group());
    assert!(!solo_spec.is_tool_enabled_by_groups("solo_ping"));
    assert!(!solo_spec.is_callback_enabled_by_groups("app.start"));
    assert!(
        load_plugins_from_config(Some(&cfg)).unwrap().is_empty(),
        "unsplit Agent plugin must be omitted by load_plugins_from_config"
    );

    // 2. Boolean `[plugins] solo_agent = false` and `[plugins] disabled = ["solo_agent"]` both disable.
    for snippet in [
        format!("[plugins]\npaths = [\"{pdir_toml}\"]\nsolo_agent = false\n"),
        format!("[plugins]\npaths = [\"{pdir_toml}\"]\ndisabled = [\"solo_agent\"]\n"),
    ] {
        std::fs::write(&cfg, snippet).unwrap();
        let d = discover_config_root_and_builtin_plugins_tolerant(Some(&cfg), &[], &[]);
        assert!(!d.plugins.iter().find(|(s, _, _)| s.name == "solo_agent").unwrap().1);
        assert!(load_plugins_from_config(Some(&cfg)).unwrap().is_empty());
    }

    // 3. `[plugins.solo_agent].enabled = true` overrides `[plugins] disabled = ["solo_agent"]`
    //    AND strips host-owned policy keys (`enabled`, `grant_manifest`) from `spec.config`.
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{pdir_toml}\"]\ndisabled = [\"solo_agent\"]\n[plugins.solo_agent]\nenabled = true\ngrant_manifest = true\n"
        ),
    )
    .unwrap();
    let d_override = discover_config_root_and_builtin_plugins_tolerant(Some(&cfg), &[], &[]);
    assert!(d_override.plugins.iter().find(|(s, _, _)| s.name == "solo_agent").unwrap().1);
    let loaded = load_plugins_from_config(Some(&cfg)).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(
        loaded[0].config,
        serde_json::Value::Null,
        "host-owned policy keys must be stripped from spec.config"
    );
    assert!(loaded[0].group_configs.is_empty());

    // 4. `set_plugin_group_config` on unsplit Agent plugin delivers `[plugins.solo_agent]` fields
    //    to `spec.config` without `"enabled"` or `grant_manifest`, and a subsequent no-op toggle
    //    does not alter `spec.config` or `compute_spec_hash`.
    let base_spec = load_spec_from_path_with_default_grant(&pdir, Some(&cfg), true).unwrap();
    let schema = base_spec.config_schema.clone().unwrap();
    std::fs::write(
        &cfg,
        format!("[plugins]\npaths = [\"{pdir_toml}\"]\n[plugins.solo_agent]\ngrant_manifest = true\n"),
    )
    .unwrap();
    set_plugin_group_config(
        &cfg,
        EntityScope::Agent,
        "solo_agent",
        json!({"max_rps": 64, "mode": "strict"}).as_object().unwrap(),
        Some(&schema),
    )
    .unwrap();
    let mut s1 = base_spec.clone();
    let hctx = HostContext {
        config_path: Some(cfg.clone()),
        ..Default::default()
    };
    apply_host_and_config(std::slice::from_mut(&mut s1), &hctx, &BTreeMap::new());
    assert_eq!(s1.config, json!({"max_rps": 64, "mode": "strict"}));
    assert!(s1.config.get("enabled").is_none());
    let hash_before = compute_spec_hash(&s1, &BTreeMap::new());

    set_plugin_groups_enabled(&cfg, EntityScope::Agent, &["solo_agent".into()], true).unwrap();
    let mut s2 = base_spec;
    apply_host_and_config(std::slice::from_mut(&mut s2), &hctx, &BTreeMap::new());
    assert_eq!(s2.config, json!({"max_rps": 64, "mode": "strict"}));
    assert_eq!(
        compute_spec_hash(&s2, &BTreeMap::new()),
        hash_before,
        "no-op enabled=true toggle must not perturb compute_spec_hash"
    );

    // 5. Unsplit `default_enabled = false` plugin MUST remain disabled
    //    when `[plugins.<name>]` sets parameters without an explicit
    //    `enabled = true`, and become enabled only once `enabled = true` is set.
    let opt_dir = tmp.path().join("opt_off");
    std::fs::create_dir_all(&opt_dir).unwrap();
    std::fs::write(
        opt_dir.join("plugin.toml"),
        r#"
name = "opt_off"
version = "0.1.0"
rpc_version = 1
default_enabled = false
cmd = ["/bin/true"]
handshake = true

[capabilities]
allow = ["tools", "events.async", "models"]

[config_schema]
type = "object"
additionalProperties = false
[config_schema.properties]
timeout_ms = { type = "integer", minimum = 1, default = 1000 }

[[tools]]
name = "opt_tool"
description = "Optional tool"
door = "read"
parameters = { type = "object" }

[[events]]
pattern = "app.start"
mode = "async"

[[models]]
name = "opt-model"
"#,
    )
    .unwrap();
    let opt_store_dir = tmp.path().join("opt_store_hook");
    std::fs::create_dir_all(&opt_store_dir).unwrap();
    std::fs::write(
        opt_store_dir.join("plugin.toml"),
        r#"
name = "opt_store_hook"
version = "0.1.0"
rpc_version = 1
scope = "store"
default_enabled = false
cmd = ["/bin/true"]
handshake = true

[capabilities]
allow = ["events.async"]

[[events]]
pattern = "app.start"
mode = "async"
"#,
    )
    .unwrap();
    let opt_toml = opt_dir.to_string_lossy().replace('\\', "/");
    let opt_store_toml = opt_store_dir.to_string_lossy().replace('\\', "/");
    let opt_cfg = tmp.path().join("opt.toml");
    std::fs::write(
        &opt_cfg,
        format!(
            "[plugins]\npaths = [\"{opt_toml}\", \"{opt_store_toml}\"]\n[plugins.opt_off]\ngrant_manifest = true\ntimeout_ms = 500\n\n[plugins.opt_store_hook]\ngrant_manifest = true\nmax_items = 10\n"
        ),
    )
    .unwrap();
    assert!(
        load_plugins_from_config(Some(&opt_cfg)).unwrap().is_empty(),
        "parameter-only [plugins.opt_off] must not auto-enable default_enabled=false plugin"
    );
    assert!(
        load_store_plugins_from_config(Some(&opt_cfg))
            .unwrap()
            .is_empty(),
        "parameter-only [plugins.opt_store_hook] must not auto-enable default_enabled=false plugin"
    );
    let d_opt = discover_config_root_and_builtin_plugins_tolerant(Some(&opt_cfg), &[], &[]);
    let (opt_spec, opt_en, _) =
        d_opt.plugins.iter().find(|(s, _, _)| s.name == "opt_off").unwrap();
    assert!(!opt_en, "discover must keep default_enabled=false plugin disabled without enabled=true");
    assert_eq!(opt_spec.config, json!({"timeout_ms": 500}));
    assert_eq!(
        opt_spec.group_configs.get("opt_off").map(|g| g.enabled),
        Some(false)
    );
    assert!(!opt_spec.has_any_enabled_group());
    assert!(!opt_spec.is_tool_enabled_by_groups("opt_tool"));
    assert!(!opt_spec.is_callback_enabled_by_groups("app.start"));
    assert!(!opt_spec.is_model_enabled_by_groups("opt-model"));

    // Explicit `enabled = true` preserves `timeout_ms = 500` (strips `enabled`) and enables all capabilities.
    set_plugin_groups_enabled(&opt_cfg, EntityScope::Agent, &["opt_off".into()], true).unwrap();
    set_plugin_groups_enabled(&opt_cfg, EntityScope::Store, &["opt_store_hook".into()], true).unwrap();
    let opt_loaded = load_plugins_from_config(Some(&opt_cfg)).unwrap();
    assert_eq!(opt_loaded.len(), 1);
    assert_eq!(opt_loaded[0].name, "opt_off");
    assert_eq!(opt_loaded[0].config, json!({"timeout_ms": 500}));
    assert!(opt_loaded[0].has_any_enabled_group());
    assert!(opt_loaded[0].is_tool_enabled_by_groups("opt_tool"));
    assert!(opt_loaded[0].is_callback_enabled_by_groups("app.start"));
    assert!(opt_loaded[0].is_model_enabled_by_groups("opt-model"));
    let d_opt_on = discover_config_root_and_builtin_plugins_tolerant(Some(&opt_cfg), &[], &[]);
    assert!(d_opt_on.plugins.iter().find(|(s, _, _)| s.name == "opt_off").unwrap().1);
    let opt_store_loaded =
        load_store_plugins_from_config(Some(&opt_cfg)).unwrap();
    assert_eq!(opt_store_loaded.len(), 1);
    assert_eq!(opt_store_loaded[0].name, "opt_store_hook");
}

#[test]
fn multi_group_spec_separates_primary_only_disable_from_whole_binary_disable() {
    use impromptu_core::plugin::{is_spec_enabled_in_config, parse_plugin_manifest_str};
    use std::path::Path;

    let raw = r#"
name = "duo"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[[groups]]
name = "duo"
scope = "agent"
kind = "capability"
emits = ["duo.tick"]

[[groups]]
name = "duo_side"
scope = "agent"
kind = "policy"
on = ["app.start"]
"#;
    let (spec, _) = parse_plugin_manifest_str("duo", Path::new("/tmp/duo"), raw, None).unwrap();

    // 1. Disabling only the primary group `[plugins.duo].enabled = false` keeps the binary enabled
    //    because sibling `duo_side` is still enabled.
    let primary_off = json!({ "plugins": { "duo": { "enabled": false } } });
    assert!(is_spec_enabled_in_config(&spec, primary_off.as_object(), None, None));
    let mut g1 = ContractGraph::new();
    g1.ingest_spec(&spec, true, primary_off.as_object());
    assert!(!g1.group(EntityScope::Agent, "duo").unwrap().enabled);
    assert!(g1.group(EntityScope::Agent, "duo_side").unwrap().enabled);

    // 2. Disabling both groups disables the binary and both groups.
    let both_off = json!({
        "plugins": { "duo": { "enabled": false }, "duo_side": { "enabled": false } }
    });
    assert!(!is_spec_enabled_in_config(&spec, both_off.as_object(), None, None));

    // 3. Disabling the whole plugin in Store (`plugin_enabled = false`, empty `config.toml`) marks
    //    every declared `[[groups]]` entry disabled in `ContractGraph`.
    let mut g_store_off = ContractGraph::new();
    g_store_off.ingest_spec(&spec, false, None);
    assert!(!g_store_off.group(EntityScope::Agent, "duo").unwrap().enabled);
    assert!(!g_store_off.group(EntityScope::Agent, "duo_side").unwrap().enabled);

    // 4. Whole-binary `[plugins.<pkg_name>].enabled = false` (when `pkg_name` is not itself a
    //    declared group name) disables all child groups unless a group has an explicit
    //    `[plugins.<g>].enabled = true` override.
    let pkg_raw = r#"
name = "duo_pkg"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[[groups]]
name = "g_main"
scope = "agent"
kind = "capability"
emits = ["duo.tick"]

[[groups]]
name = "g_side"
scope = "agent"
kind = "policy"
on = ["app.start"]
"#;
    let (pkg_spec, _) =
        parse_plugin_manifest_str("duo_pkg", Path::new("/tmp/duo_pkg"), pkg_raw, None).unwrap();
    let pkg_off = json!({ "plugins": { "duo_pkg": { "enabled": false } } });
    assert!(!is_spec_enabled_in_config(&pkg_spec, pkg_off.as_object(), None, None));
    let mut g_pkg_off = ContractGraph::new();
    g_pkg_off.ingest_spec(&pkg_spec, false, pkg_off.as_object());
    assert!(!g_pkg_off.group(EntityScope::Agent, "g_main").unwrap().enabled);
    assert!(!g_pkg_off.group(EntityScope::Agent, "g_side").unwrap().enabled);

    let pkg_sibling_on = json!({
        "plugins": {
            "duo_pkg": { "enabled": false },
            "g_side": { "enabled": true }
        }
    });
    assert!(is_spec_enabled_in_config(&pkg_spec, pkg_sibling_on.as_object(), None, None));
    let resolved_sib = impromptu_core::plugin::resolve_spec_group_configs(
        &pkg_spec,
        pkg_sibling_on.as_object(),
        None,
        None,
        &Default::default(),
    )
    .unwrap();
    assert!(!resolved_sib["g_main"].enabled);
    assert!(resolved_sib["g_side"].enabled);
}

#[test]
fn store_client_relay_exec_plugins_suppression_and_scoped_undeclared_emits() {
    use impromptu_core::{Context, Func, Output};
    use impromptu_core::contracts::{
        ContextContractExt,
        FuncContractExt,
        PluginContractMeta,
        detect_undeclared_emits_in_callback,
        detect_undeclared_emits_in_callback_scoped,
    };
    use impromptu_core::plugin::parse_plugin_manifest_str;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_services::ContractSource;
    use std::path::Path;

    // 1. `state/store/plugin.toml` merges cleanly with an Agent `Context` declaring `store_client`
    //    (zero DuplicateOwner errors) AND satisfies incoming `store.event` relays in single-scope
    //    Agent graphs via `via_group = "store_client"`.
    let root = workspace_root();
    let store_spec =
        load_spec_from_path_with_default_grant(&root.join("state/store"), None, true).unwrap();
    let mut agent_ctx = Context::new();
    agent_ctx.declare_plugin_contract(
        PluginContractMeta::new("store_client", EntityScope::Agent)
            .pinned(true)
            .binary("impromptu-store")
            .emit_schemes(&["store"])
            .lifecycle_emits(&["store.event"]),
    );
    agent_ctx.func(
        Func::on("actor_bridge.watch", ["store.event"], |_, _| async {
            Ok(Output::default())
        })
        .with_meta(json!({ "plugin": "actor_bridge" }))
        .with_contract("Watch store events", &[], &[], &[], &["store://"]),
    );
    let mut merged = ContractGraph::new();
    merged.ingest_spec(&store_spec, true, None);
    merged.ingest_context(&agent_ctx, EntityScope::Agent);
    let sc = merged.group(EntityScope::Agent, "store_client").unwrap();
    assert_eq!(sc.source, ContractSource::Merged);
    assert_eq!(sc.emit_schemes, vec!["store"]);
    let agent_report = merged.check().filtered_by_scope(EntityScope::Agent);
    assert!(
        agent_report.findings.is_empty(),
        "unexpected Agent findings after store_client merge: {:?}",
        agent_report.findings
    );

    // 2. Installing `ExecPlugins` onto a Store `Context` emits neither a phantom `exec_plugins`
    //    group nor a cross-scope Agent `host_tools` group.
    let (oop_spec, _) = parse_plugin_manifest_str(
        "ext_audit",
        Path::new("/tmp/ext_audit"),
        r#"
name = "ext_audit"
version = "0.1.0"
rpc_version = 1
scope = "store"
cmd = ["/bin/true"]
consumes = ["store.commit.after"]
[capabilities]
allow = ["events.async"]
[[callbacks]]
pattern = "store.commit.after"
mode = "async"
"#,
        None,
    )
    .unwrap();
    let exec = ExecPlugins::from_specs(vec![oop_spec]);
    let mut store_ctx = Context::new();
    store_ctx.install(&exec).unwrap();
    let store_graph = ContractGraph::from_context(&store_ctx, EntityScope::Store);
    assert!(
        store_graph.group(EntityScope::Store, "exec_plugins").is_none(),
        "phantom exec_plugins group must not appear on Store Context: {:?}",
        store_graph.groups
    );
    assert!(
        store_graph.group(EntityScope::Agent, "host_tools").is_none(),
        "cross-scope host_tools group must not leak onto Store Context: {:?}",
        store_graph.groups
    );

    // 3. `detect_undeclared_emits_in_callback(_scoped)` disambiguates dual-scope group names.
    let mut dual_ctx = Context::new();
    dual_ctx.declare_plugin_contract(
        PluginContractMeta::new("store", EntityScope::Agent).emits(&["agent.only"]),
    );
    dual_ctx.declare_plugin_contract(
        PluginContractMeta::new("store", EntityScope::Store).emits(&["store.only"]),
    );
    dual_ctx.func(
        Func::on("store.rule", ["store.commit.before"], |_, _| async {
            Ok(Output::default())
        })
        .with_meta(json!({ "plugin": "store" }))
        .with_scope(EntityScope::Store),
    );
    let ok_payload = json!({
        "input": { "name": "store.rule", "event": { "kind": "store.commit.before" } },
        "output": { "Ok": { "emit": [{ "kind": "store.only", "payload": {} }] } }
    });
    assert!(detect_undeclared_emits_in_callback(&dual_ctx, &ok_payload).is_empty());
    assert!(
        detect_undeclared_emits_in_callback_scoped(&dual_ctx, EntityScope::Store, &ok_payload)
            .is_empty()
    );
    let bad_payload = json!({
        "input": { "name": "store.rule", "event": { "kind": "store.commit.before" } },
        "output": { "Ok": { "emit": [{ "kind": "agent.only", "payload": {} }] } }
    });
    assert_eq!(detect_undeclared_emits_in_callback(&dual_ctx, &bad_payload).len(), 1);

    // 4. `packages/turn/plugin.toml` declares `turn.steer` in `lifecycle_emits`.
    let turn_spec =
        load_spec_from_path_with_default_grant(&root.join("packages/turn"), None, true).unwrap();
    let turn_graph = ContractGraph::from_specs(&[turn_spec]);
    let turn_group = turn_graph.group(EntityScope::Agent, "turn").unwrap();
    assert!(turn_group.lifecycle_emits.iter().any(|t| t == "turn.steer"));
}

#[test]
fn store_scope_plugin_and_group_configs_ignore_top_level_host_sections() {
    use impromptu_core::plugin::{
        is_spec_enabled_in_config, parse_plugin_manifest_str, HostContext, PluginPolicyConfig,
    };
    use impromptu_turn::plugin::ExecPlugins;

    let tmp = tempfile::tempdir().unwrap();
    let swarm_dir = tmp.path().join("swarm");
    let rbac_dir = tmp.path().join("rbac");
    let agent_dir = tmp.path().join("shell");
    std::fs::create_dir_all(&swarm_dir).unwrap();
    std::fs::create_dir_all(&rbac_dir).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();

    let swarm_manifest = r#"
name = "swarm"
version = "0.1.0"
rpc_version = 1
scope = "store"
cmd = ["/bin/true"]
consumes = ["store.commit.before"]
requires = ["store"]
[capabilities]
allow = ["events.blocking"]
[[callbacks]]
pattern = "store.commit.before"
mode = "blocking"
[[groups]]
name = "task_dag"
scope = "store"
kind = "policy"
requires = ["store"]
on = ["store.commit.before"]
[[groups]]
name = "attention_cap"
scope = "store"
kind = "policy"
requires = ["store"]
on = ["store.commit.before"]
[[groups]]
name = "capsule"
scope = "agent"
kind = "adapter"
default_enabled = false
[[groups]]
name = "spawn"
scope = "agent"
kind = "capability"
[[groups]]
name = "spawn_limits"
scope = "agent"
kind = "policy"
[[groups]]
name = "actor_bridge"
scope = "agent"
kind = "adapter"
"#;
    let rbac_manifest = r#"
name = "rbac"
version = "0.1.0"
rpc_version = 1
scope = "store"
cmd = ["/bin/true"]
consumes = ["store.commit.before"]
requires = ["store"]
[capabilities]
allow = ["events.blocking"]
[[callbacks]]
pattern = "store.commit.before"
mode = "blocking"
"#;
    let shell_manifest = r#"
name = "shell"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]
[capabilities]
allow = ["tools"]
[[groups]]
name = "shell"
kind = "capability"
"#;
    std::fs::write(swarm_dir.join("plugin.toml"), swarm_manifest).unwrap();
    std::fs::write(rbac_dir.join("plugin.toml"), rbac_manifest).unwrap();
    std::fs::write(agent_dir.join("plugin.toml"), shell_manifest).unwrap();

    // Reproduces the live `:7700` `live_swarm.toml` collision: top-level `[swarm]` (written by
    // `clients/web/src/config.rs` / read by `resolve_role_and_swarm_models`) and top-level tables sharing a
    // store plugin/group name must not leak into `scope = "store"` plugin `config`,
    // `group_configs`, or disabled sets — while `[stores.<alias>.plugins.*]`
    // and Agent-scope top-level `[<name>]` tables continue to resolve normally.
    let cfg_path = tmp.path().join("live_swarm.toml");
    std::fs::write(
        &cfg_path,
        r#"
[swarm]
count = 3
model = "swarm/default"
enabled = false

[rbac]
enabled = false
leaked_top_level = true

[task_dag]
enabled = false
leaked_group_key = 99

[capsule]
enabled = true
remote_agent_bin = "imp"

[spawn]
allow_custom_cmd = true

[plugins.spawn]
enabled = false

[spawn_limits]
max_children = 4

[actor_bridge]
enabled = false

[shell]
timeout_secs = 45
"#,
    )
    .unwrap();

    let root = load_config_json(&cfg_path).unwrap();
    let root_obj = root.as_object();
    let store_disabled = collect_disabled_group_names(root_obj, "store");
    assert_eq!(
        store_disabled.into_iter().collect::<Vec<_>>(),
        vec!["spawn".to_string()],
        "top-level tables must not disable scope='store' plugins/groups (only explicit [plugins.spawn])"
    );

    let mut store_exec = ExecPlugins::from_store_config_with_roots(
        Some(&cfg_path),
        &[swarm_dir.clone(), rbac_dir.clone()],
    )
    .unwrap();
    let host_ctx = HostContext {
        config_path: Some(cfg_path.clone()),
        store_target: Some("primary".into()),
        ..Default::default()
    };
    store_exec.apply_host_context(&host_ctx);
    let specs = store_exec.specs();
    assert_eq!(specs.len(), 2, "both swarm and rbac store plugins must remain active");

    let swarm_spec = specs.iter().find(|s| s.name == "swarm").unwrap();
    assert!(
        swarm_spec.config.is_null(),
        "top-level [swarm] must not bleed into store-scope swarm HelloParams.config: {:?}",
        swarm_spec.config
    );
    assert!(is_spec_enabled_in_config(swarm_spec, root_obj, None, None));
    let td = swarm_spec.group_configs.get("task_dag").unwrap();
    assert!(td.enabled, "top-level [task_dag] must not disable store-scope task_dag");
    assert!(td.config.is_null(), "top-level [task_dag] must not leak into store group config");
    // Cross-scope (`scope = "agent"`) sibling groups on a `scope = "store"` manifest must never
    // bleed into the Store plugin's `HelloParams.group_configs` (or `compute_spec_hash`), while
    // `ContractGraph` still resolves their Agent-scope toggles and config payloads accurately.
    assert_eq!(
        swarm_spec.group_configs.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["attention_cap", "task_dag"],
        "store spec group_configs must contain only store-scope groups: {:?}",
        swarm_spec.group_configs
    );
    let mut dual_cg = ContractGraph::default();
    dual_cg.ingest_spec(swarm_spec, true, root_obj);
    let cap_node = dual_cg.group(EntityScope::Agent, "capsule").unwrap();
    assert!(cap_node.enabled);
    assert_eq!(cap_node.config, Some(json!({ "remote_agent_bin": "imp" })));
    let spawn_node = dual_cg.group(EntityScope::Agent, "spawn").unwrap();
    assert!(!spawn_node.enabled, "[plugins.spawn] enabled = false must disable Agent spawn node");
    assert_eq!(spawn_node.config, Some(json!({ "allow_custom_cmd": true })));
    let limits_node = dual_cg.group(EntityScope::Agent, "spawn_limits").unwrap();
    assert!(limits_node.enabled);
    assert_eq!(limits_node.config, Some(json!({ "max_children": 4 })));
    let bridge_node = dual_cg.group(EntityScope::Agent, "actor_bridge").unwrap();
    assert!(!bridge_node.enabled);
    assert!(dual_cg.group(EntityScope::Store, "task_dag").unwrap().enabled);

    let rbac_spec = specs.iter().find(|s| s.name == "rbac").unwrap();
    assert!(rbac_spec.config.is_null(), "unexpected rbac config: {:?}", rbac_spec.config);
    assert!(is_spec_enabled_in_config(rbac_spec, root_obj, None, None));

    // Agent-scope plugin continues to receive top-level `[shell]`.
    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let (mut shell_spec, _) =
        parse_plugin_manifest_str("shell", &agent_dir, shell_manifest, Some(&policy)).unwrap();
    apply_host_and_config(std::slice::from_mut(&mut shell_spec), &host_ctx, &Default::default());
    assert_eq!(shell_spec.config, json!({ "timeout_secs": 45 }));

    // Explicit `[plugins.*]` and `[stores.<alias>.plugins.*]` configure, disable, and
    // preserve unknown fields so strict `deny_unknown_fields` plugins fail closed.
    let scoped_cfg = tmp.path().join("scoped.toml");
    std::fs::write(
        &scoped_cfg,
        r#"
[swarm]
count = 3

[plugins.swarm.attention_cap]
window_ms = 250

[plugins.task_dag]
enabled = false

[stores.analytics.plugins.swarm.attention_cap]
window_ms = 900

[stores.analytics.plugins.rbac]
enabled = false
"#,
    )
    .unwrap();
    let mut scoped_exec = ExecPlugins::from_store_config_with_roots(
        Some(&scoped_cfg),
        &[swarm_dir.clone(), rbac_dir],
    )
    .unwrap();
    scoped_exec.apply_host_context(&HostContext {
        config_path: Some(scoped_cfg),
        store_target: Some("analytics".into()),
        ..Default::default()
    });
    let sw = scoped_exec.specs().iter().find(|s| s.name == "swarm").unwrap();
    assert_eq!(sw.config, json!({ "attention_cap": { "window_ms": 900 } }));
    assert!(!sw.group_configs.get("task_dag").unwrap().enabled);
    let rb = scoped_exec.specs().iter().find(|s| s.name == "rbac").unwrap();
    assert!(!rb.group_configs.get("rbac").unwrap().enabled);

    // Invalid keys placed explicitly under `[plugins.swarm]` are still passed verbatim to
    // the plugin so `#[serde(deny_unknown_fields)]` fails closed.
    let bad_scoped_cfg = tmp.path().join("bad_scoped.toml");
    std::fs::write(&bad_scoped_cfg, "[plugins.swarm]\ncount = 3\n").unwrap();
    let mut bad_exec =
        ExecPlugins::from_store_config_with_roots(Some(&bad_scoped_cfg), &[swarm_dir]).unwrap();
    bad_exec.apply_host_context(&HostContext {
        config_path: Some(bad_scoped_cfg),
        ..Default::default()
    });
    assert_eq!(bad_exec.specs()[0].config, json!({ "count": 3 }));
}

#[test]
fn unified_plugins_routes_dual_scope_and_isolates_agent_vs_store_hosts() {
    use impromptu_core::plugin::HostContext;
    use std::collections::BTreeSet;

    let tmp = tempfile::tempdir().unwrap();
    let agent_only = tmp.path().join("agent_only");
    let store_only = tmp.path().join("store_only");
    let dual_fb = tmp.path().join("feedback");
    for d in [&agent_only, &store_only, &dual_fb] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        agent_only.join("plugin.toml"),
        "name = \"agent_only\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n[capabilities]\nallow = [\"tools\"]\n[[tools]]\nname = \"a_tool\"\ndescription = \"a\"\nparameters = { type = \"object\" }\n",
    )
    .unwrap();
    std::fs::write(
        store_only.join("plugin.toml"),
        "name = \"rbac\"\nversion = \"0.1.0\"\nrpc_version = 1\nscope = \"store\"\ncmd = [\"/bin/true\"]\n[capabilities]\nallow = [\"events.blocking\"]\n[[callbacks]]\npattern = \"store.commit.before\"\nmode = \"blocking\"\n",
    )
    .unwrap();
    std::fs::write(
        dual_fb.join("plugin.toml"),
        r#"
name = "feedback"
version = "0.1.0"
rpc_version = 1
scope = "agent"
cmd = ["/bin/true"]

[capabilities]
allow = ["tools", "events.blocking", "events.emit"]
emit_allow = ["store.commit.apply"]

[[groups]]
name = "feedback"
kind = "capability"

[[groups.callbacks]]
pattern = "turn.start"
mode = "blocking"

[[groups]]
name = "feedback_flywheel"
kind = "policy"
scope = "store"
on = ["store.commit.after"]

[[groups.callbacks]]
pattern = "store.commit.after"
mode = "async"

[[tools]]
name = "fb_submit"
description = "submit"
parameters = { type = "object" }
"#,
    )
    .unwrap();

    let cfg = tmp.path().join("unified.toml");
    std::fs::write(
        &cfg,
        format!(
            r#"
[plugins]
paths = ["{}", "{}", "{}"]

[plugins.agent_only]
enabled = true
grant_manifest = true

[plugins.rbac]
enabled = true
grant_manifest = true

[plugins.feedback]
enabled = true
grant_manifest = true
"#,
            agent_only.display(),
            store_only.display(),
            dual_fb.display(),
        ),
    )
    .unwrap();

    // Agent host loads ONLY agent_only + feedback (never store-only rbac).
    let agent_specs = load_plugins_from_config(Some(&cfg)).unwrap();
    let agent_names: BTreeSet<&str> = agent_specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(agent_names, BTreeSet::from(["agent_only", "feedback"]));
    let fb_agent = agent_specs.iter().find(|s| s.name == "feedback").unwrap();
    assert_eq!(fb_agent.effective_scope(), "agent");
    assert!(fb_agent.group_configs.contains_key("feedback"));
    assert!(!fb_agent.group_configs.contains_key("feedback_flywheel"));
    assert!(fb_agent.callbacks.iter().any(|c| c.pattern == "turn.start"));
    assert!(!fb_agent.callbacks.iter().any(|c| c.pattern == "store.commit.after"));

    // Store host loads ONLY rbac + feedback (never agent-only agent_only), routed by scope,
    // freezing implicit-scope agent groups and stripping non-store [[groups.callbacks]].
    let store_specs = load_store_plugins_from_config(Some(&cfg)).unwrap();
    let store_names: BTreeSet<&str> = store_specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(store_names, BTreeSet::from(["feedback", "rbac"]));
    let fb_store = store_specs.iter().find(|s| s.name == "feedback").unwrap();
    assert_eq!(fb_store.effective_scope(), "store");
    assert!(fb_store.group_configs.contains_key("feedback_flywheel"));
    assert!(!fb_store.group_configs.contains_key("feedback"));
    assert!(fb_store.callbacks.iter().any(|c| c.pattern == "store.commit.after"));
    assert!(!fb_store.callbacks.iter().any(|c| c.pattern == "turn.start"));

    // Root-discovered dual-scope plugin preserves store sibling group even when `[plugins.feedback].enabled = false`.
    let split_cfg = tmp.path().join("split_disabled.toml");
    std::fs::write(
        &split_cfg,
        "[plugins]\npaths = []\n\n[plugins.feedback]\nenabled = false\ngrant_manifest = true\n",
    )
    .unwrap();
    let mut store_exec =
        impromptu_turn::plugin::ExecPlugins::from_store_config_with_roots(
            Some(&split_cfg),
            &[dual_fb.clone(), agent_only.clone()],
        )
        .unwrap();
    store_exec.apply_host_context(&HostContext {
        config_path: Some(split_cfg),
        ..Default::default()
    });
    let exec_names: BTreeSet<&str> = store_exec.specs().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(exec_names, BTreeSet::from(["feedback"]));
    let fb_root = store_exec.specs().iter().find(|s| s.name == "feedback").unwrap();
    assert!(fb_root.group_configs.contains_key("feedback_flywheel"));
    assert!(!fb_root.group_configs.contains_key("feedback"));
    assert!(fb_root.allowed.allows(impromptu_core::plugin::Capability::EventsBlocking));
}

#[test]
fn plugin_contracts_enforce_consumes_producers_and_table_ownership() {
    use impromptu_services::discover_config_and_root_plugins_with_contracts as discover_config_and_root_plugins_tolerant;
    let load_spec_from_path =
        |p: &Path, cfg: Option<&Path>| load_spec_from_path_with_default_grant(p, cfg, false);
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_services::{
        check_plugin_contracts_with_producers, validate_plugin_contracts,
    };

    let dir = tempfile::tempdir().unwrap();
    let cons_dir = dir.path().join("plugs/cons");
    std::fs::create_dir_all(&cons_dir).unwrap();
    std::fs::write(
        cons_dir.join("plugin.toml"),
        "name = \"cons\"\nrpc_version = 1\nconsumes = [\"missing.topic\"]\n",
    )
    .unwrap();
    let cfg_cons = dir.path().join("config_cons.toml");
    std::fs::write(
        &cfg_cons,
        format!("[plugins]\npaths = [\"{}\"]\n", cons_dir.display()),
    )
    .unwrap();
    let spec = load_spec_from_path(&cons_dir, Some(&cfg_cons)).unwrap();
    let chk = check_plugin_contracts_with_producers(std::slice::from_ref(&spec), &[]).unwrap();
    assert!(chk.errors.is_empty());
    assert!(chk.warnings.iter().any(|w| w.contains("missing.topic")));
    assert!(validate_plugin_contracts(&[spec]).is_err());

    let consumer = dir.path().join("consumer");
    let producer = dir.path().join("producer");
    std::fs::create_dir_all(&consumer).unwrap();
    std::fs::create_dir_all(&producer).unwrap();
    std::fs::write(
        consumer.join("plugin.toml"),
        "name = \"consumer\"\nconsumes = [\"app.start\", \"custom.tick\"]\n",
    )
    .unwrap();
    std::fs::write(
        producer.join("plugin.toml"),
        "name = \"producer\"\nemits = [\"custom.tick\"]\n",
    )
    .unwrap();

    let empty_cfg = dir.path().join("empty.toml");
    std::fs::write(&empty_cfg, "").unwrap();
    let rep = discover_config_and_root_plugins_tolerant(Some(&empty_cfg), std::slice::from_ref(&consumer));
    let specs: Vec<_> =
        rep.plugins.iter().filter(|(_, en, _)| *en).map(|(s, _, _)| s.clone()).collect();
    assert!(validate_plugin_contracts(&specs).unwrap_err().contains("custom.tick"));

    let host_consumer = dir.path().join("host_consumer");
    std::fs::create_dir_all(&host_consumer).unwrap();
    std::fs::write(
        host_consumer.join("plugin.toml"),
        "name = \"host_consumer\"\nconsumes = [\"app.start\", \"host.route.send\"]\n",
    )
    .unwrap();
    let oop_with_host = ExecPlugins::load_with_roots(None, &[host_consumer])
        .unwrap()
        .with_known_event_producers(["host.route.send"]);
    let chk = check_plugin_contracts_with_producers(
        oop_with_host.specs(),
        &["host.route.send".to_string()],
    )
    .unwrap();
    assert!(chk.errors.is_empty() && chk.warnings.is_empty(), "chk={chk:?}");

    let ws_root = workspace_root();
    let fs_dir = ws_root.join("packages/fs");
    let tel_dir = ws_root.join("packages/telemetry");
    if fs_dir.join("plugin.toml").is_file() && tel_dir.join("plugin.toml").is_file() {
        let cfg = dir.path().join("real_tables.toml");
        std::fs::write(
            &cfg,
            format!(
                "[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.fs]\nenabled = true\ngrant_manifest = true\n\n[plugins.telemetry]\nenabled = true\ngrant_manifest = true\n",
                fs_dir.display(),
                tel_dir.display()
            ),
        )
        .unwrap();
        let real_specs = load_plugins_from_config(Some(&cfg)).unwrap();
        let real_chk = check_plugin_contracts_with_producers(&real_specs, &[]).unwrap();
        assert!(real_chk.errors.is_empty(), "real fs+tel failed: {real_chk:?}");
    }
}
