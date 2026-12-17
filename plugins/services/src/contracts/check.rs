use super::report_ops::{format_plugin_func, json_schema_incompatibility};
use super::{
    ContractCheckReport, ContractFinding, ContractFindingKind, ContractGraph, ContractSeverity,
    EntityScope, PluginGroupContract, event_patterns_overlap, is_graph_state_key,
    is_kernel_event, normalize_scheme, state_key_patterns_overlap,
};
use impromptu_host::plugin::manifest::is_reserved_core_table;
use std::collections::{BTreeMap, BTreeSet};

type OwnerMap = BTreeMap<String, (usize, String)>;

impl ContractGraph {
    /// Runs all static contract checks across `EntityScope::Agent` and
    /// `EntityScope::Store`:
    /// 1. `duplicate_owner` (tools, owned tables, `emit` schemes) + `unowned_table` + `invalid_contract`
    /// 2. `missing_requires` (`<plugin>` and `<scheme>://`)
    /// 3. `dangling_on` (every `on` has an enabled producer, relay, or kernel event)
    /// 4. `orphan_emit` (every domain `emits` topic has an enabled subscriber, widget, or relay)
    /// 5. `dangling_state_key` / `orphan_state_key` / `incomplete_state_pair` (per `EntityScope`)
    pub fn check(&self) -> ContractCheckReport {
        let mut report = ContractCheckReport::default();
        for scope in [EntityScope::Agent, EntityScope::Store] {
            self.check_scope(scope, &mut report);
        }
        report
    }

    fn check_scope(&self, scope: EntityScope, report: &mut ContractCheckReport) {
        let all_in_scope: Vec<&PluginGroupContract> =
            self.groups.iter().filter(|g| g.scope == scope).collect();
        if all_in_scope.is_empty() {
            return;
        }
        let enabled: Vec<&PluginGroupContract> =
            all_in_scope.iter().copied().filter(|g| g.enabled).collect();
        let disabled: Vec<&PluginGroupContract> = all_in_scope
            .iter()
            .copied()
            .filter(|g| !g.enabled)
            .collect();

        let scheme_owners =
            self.check_owners_and_tables(scope, &enabled, &disabled, report);
        self.check_missing_requires(scope, &enabled, &disabled, &scheme_owners, report);
        self.check_dangling_on(scope, &enabled, &disabled, report);
        self.check_orphan_emits(scope, &enabled, &disabled, report);
        self.check_state_keys(scope, &enabled, &disabled, report);
        self.check_event_schemas(scope, &enabled, report);
    }

    fn check_owners_and_tables(
        &self,
        scope: EntityScope,
        enabled: &[&PluginGroupContract],
        disabled: &[&PluginGroupContract],
        report: &mut ContractCheckReport,
    ) -> OwnerMap {
        let mut tool_owners: OwnerMap = BTreeMap::new();
        let mut table_owners: OwnerMap = BTreeMap::new();
        let mut scheme_owners: OwnerMap = BTreeMap::new();

        for (gidx, g) in enabled.iter().enumerate() {
            collect_group_ownership(
                scope,
                gidx,
                g,
                &mut tool_owners,
                &mut table_owners,
                &mut scheme_owners,
                report,
            );
            check_empty_event_topics(scope, g, report);
        }

        // Non-reserved table access must have an enabled owner in scope (or
        // global Store table owner across scopes).
        let global_table_owners: BTreeSet<&str> = self
            .groups
            .iter()
            .filter(|g| g.enabled)
            .flat_map(|g| g.owned_tables.iter().map(String::as_str))
            .collect();
        for g in enabled {
            check_table_access_ownership(
                scope,
                g,
                disabled,
                &table_owners,
                &global_table_owners,
                report,
            );
        }
        scheme_owners
    }

    fn check_missing_requires(
        &self,
        scope: EntityScope,
        enabled: &[&PluginGroupContract],
        disabled: &[&PluginGroupContract],
        scheme_owners: &BTreeMap<String, (usize, String)>,
        report: &mut ContractCheckReport,
    ) {
        let enabled_names: BTreeSet<&str> = enabled.iter().map(|g| g.name.as_str()).collect();
        for g in enabled {
            let mut seen_req = BTreeSet::new();
            let req_entries: Vec<(Option<String>, String)> = g
                .funcs
                .iter()
                .flat_map(|f| {
                    f.requires
                        .iter()
                        .map(move |r| (Some(f.name.clone()), r.clone()))
                })
                .chain(g.requires.iter().map(|r| (None, r.clone())))
                .collect();

            for (func_name, raw_req) in req_entries {
                let req = raw_req.trim();
                if req.is_empty() {
                    report.push(ContractFinding {
                        kind: ContractFindingKind::InvalidContract,
                        severity: ContractSeverity::Error,
                        scope,
                        plugin: g.name.clone(),
                        func: func_name,
                        subject: "requires".to_string(),
                        related_plugins: Vec::new(),
                        message: format!("plugin '{}' declares an empty requires entry", g.name),
                    });
                    continue;
                }
                if !seen_req.insert(req.to_string()) {
                    continue;
                }
                if let Some(raw_scheme) = req.strip_suffix("://") {
                    let scheme = normalize_scheme(raw_scheme);
                    if scheme_owners.contains_key(&scheme) {
                        continue;
                    }
                    let disabled_providers: Vec<String> = disabled
                        .iter()
                        .filter(|d| d.all_emit_schemes().iter().any(|s| s == &scheme))
                        .map(|d| d.name.clone())
                        .collect();
                    let label = format_plugin_func(&g.name, func_name.as_deref());
                    report.push(ContractFinding {
                        kind: ContractFindingKind::MissingRequires,
                        severity: ContractSeverity::Error,
                        scope,
                        plugin: g.name.clone(),
                        func: func_name,
                        subject: format!("{scheme}://"),
                        related_plugins: disabled_providers,
                        message: format!(
                            "{label} requires emit scheme '{scheme}://', but no enabled plugin in scope '{scope}' registers it"
                        ),
                    });
                } else if !enabled_names.contains(req) {
                    let related = if disabled.iter().any(|d| d.name == req) {
                        vec![req.to_string()]
                    } else {
                        Vec::new()
                    };
                    let label = format_plugin_func(&g.name, func_name.as_deref());
                    report.push(ContractFinding {
                        kind: ContractFindingKind::MissingRequires,
                        severity: ContractSeverity::Error,
                        scope,
                        plugin: g.name.clone(),
                        func: func_name,
                        subject: req.to_string(),
                        related_plugins: related,
                        message: format!(
                            "{label} requires plugin '{req}', which is not enabled in scope '{scope}'"
                        ),
                    });
                }
            }
        }
    }

    fn check_dangling_on(
        &self,
        scope: EntityScope,
        enabled: &[&PluginGroupContract],
        disabled: &[&PluginGroupContract],
        report: &mut ContractCheckReport,
    ) {
        let mut enabled_producers: Vec<&str> = Vec::new();
        let mut produced_topics_owned: Vec<String> = Vec::new();
        for g in enabled {
            for t in g.all_produced_events() {
                if !t.trim().is_empty() {
                    produced_topics_owned.push(t);
                }
            }
        }
        if let Some(extra) = self.extra_producers.get(&scope) {
            for t in extra {
                if !t.trim().is_empty() {
                    produced_topics_owned.push(t.clone());
                }
            }
        }
        for t in &produced_topics_owned {
            enabled_producers.push(t.as_str());
        }

        for g in enabled {
            let mut checked = BTreeSet::new();
            let on_entries: Vec<(Option<String>, String)> = g
                .funcs
                .iter()
                .flat_map(|f| f.on.iter().map(move |p| (Some(f.name.clone()), p.clone())))
                .chain(g.on.iter().map(|p| (None, p.clone())))
                .collect();

            for (func_name, raw_pat) in on_entries {
                let pat = raw_pat.trim();
                if pat.is_empty() || !checked.insert(pat.to_string()) {
                    continue;
                }
                if pat == "*"
                    || is_kernel_event(pat)
                    || enabled_producers
                        .iter()
                        .any(|prod| event_patterns_overlap(pat, prod))
                    || self.has_active_incoming_relay(scope, pat)
                {
                    continue;
                }
                let disabled_producers: Vec<String> = disabled
                    .iter()
                    .filter(|d| {
                        d.all_produced_events()
                            .iter()
                            .any(|t| event_patterns_overlap(pat, t))
                    })
                    .map(|d| d.name.clone())
                    .collect();
                let label = format_plugin_func(&g.name, func_name.as_deref());
                report.push(ContractFinding {
                    kind: ContractFindingKind::DanglingOn,
                    severity: ContractSeverity::Warning,
                    scope,
                    plugin: g.name.clone(),
                    func: func_name,
                    subject: pat.to_string(),
                    related_plugins: disabled_producers,
                    message: format!(
                        "{label} subscribes to '{pat}' (scope '{scope}') with no enabled producer"
                    ),
                });
            }
        }
    }

    fn check_orphan_emits(
        &self,
        scope: EntityScope,
        enabled: &[&PluginGroupContract],
        disabled: &[&PluginGroupContract],
        report: &mut ContractCheckReport,
    ) {
        for g in enabled {
            let own_lifecycle = g.all_lifecycle_emits();
            let mut checked = BTreeSet::new();
            let emit_entries: Vec<(Option<String>, String)> = g
                .funcs
                .iter()
                .flat_map(|f| {
                    f.emits
                        .iter()
                        .map(move |t| (Some(f.name.clone()), t.clone()))
                })
                .chain(g.emits.iter().map(|t| (None, t.clone())))
                .collect();

            for (func_name, raw_topic) in emit_entries {
                let topic = raw_topic.trim();
                if topic.is_empty()
                    || !checked.insert(topic.to_string())
                    || topic.starts_with("trace.")
                    || is_kernel_event(topic)
                    || own_lifecycle.iter().any(|l| l.trim() == topic)
                {
                    continue;
                }

                let has_peer_subscriber = enabled.iter().any(|other| {
                    if other.name != g.name {
                        other
                            .all_on()
                            .iter()
                            .any(|p| p.trim() != "*" && event_patterns_overlap(p, topic))
                    } else if let Some(ref emitter_fn) = func_name {
                        other.funcs.iter().any(|f| {
                            &f.name != emitter_fn
                                && f.on
                                    .iter()
                                    .any(|p| p.trim() != "*" && event_patterns_overlap(p, topic))
                        }) || other
                            .on
                            .iter()
                            .any(|p| p.trim() != "*" && event_patterns_overlap(p, topic))
                    } else {
                        other
                            .all_on()
                            .iter()
                            .any(|p| p.trim() != "*" && event_patterns_overlap(p, topic))
                    }
                });
                let has_widget_subscriber = enabled.iter().any(|other| {
                    other.widgets.iter().any(|w| {
                        w.subscribes
                            .iter()
                            .any(|s| s.trim() != "*" && event_patterns_overlap(s, topic))
                    })
                });
                let has_relay_subscriber = self.has_active_outgoing_relay(scope, topic);

                if has_peer_subscriber || has_widget_subscriber || has_relay_subscriber {
                    continue;
                }

                let disabled_subscribers: Vec<String> = disabled
                    .iter()
                    .filter(|d| {
                        d.all_on()
                            .iter()
                            .any(|p| p.trim() != "*" && event_patterns_overlap(p, topic))
                            || d.widgets.iter().any(|w| {
                                w.subscribes
                                    .iter()
                                    .any(|s| s.trim() != "*" && event_patterns_overlap(s, topic))
                            })
                    })
                    .map(|d| d.name.clone())
                    .collect();
                let label = format_plugin_func(&g.name, func_name.as_deref());
                report.push(ContractFinding {
                    kind: ContractFindingKind::OrphanEmit,
                    severity: ContractSeverity::Warning,
                    scope,
                    plugin: g.name.clone(),
                    func: func_name,
                    subject: topic.to_string(),
                    related_plugins: disabled_subscribers,
                    message: format!(
                        "{label} emits domain event '{topic}' (scope '{scope}') with no enabled subscriber"
                    ),
                });
            }
        }
    }

    fn check_state_keys(
        &self,
        scope: EntityScope,
        enabled: &[&PluginGroupContract],
        disabled: &[&PluginGroupContract],
        report: &mut ContractCheckReport,
    ) {
        for g in enabled {
            let mut checked_reads = BTreeSet::new();
            let read_entries: Vec<(Option<String>, String)> = g
                .funcs
                .iter()
                .flat_map(|f| {
                    f.state_reads
                        .iter()
                        .map(move |k| (Some(f.name.clone()), k.clone()))
                })
                .chain(g.state_reads.iter().map(|k| (None, k.clone())))
                .collect();

            for (func_name, raw_key) in read_entries {
                let rk = raw_key.trim();
                if rk.is_empty()
                    || is_graph_state_key(rk)
                    || !checked_reads.insert(rk.to_string())
                {
                    continue;
                }
                let has_writer = enabled.iter().any(|w| {
                    w.all_state_writes()
                        .iter()
                        .any(|wk| !is_graph_state_key(wk) && state_key_patterns_overlap(rk, wk))
                });
                if has_writer {
                    continue;
                }
                let disabled_writers: Vec<String> = disabled
                    .iter()
                    .filter(|d| {
                        d.all_state_writes().iter().any(|wk| {
                            !is_graph_state_key(wk) && state_key_patterns_overlap(rk, wk)
                        })
                    })
                    .map(|d| d.name.clone())
                    .collect();
                let label = format_plugin_func(&g.name, func_name.as_deref());
                if !disabled_writers.is_empty() {
                    report.push(ContractFinding {
                        kind: ContractFindingKind::IncompleteStatePair,
                        severity: ContractSeverity::Warning,
                        scope,
                        plugin: g.name.clone(),
                        func: func_name,
                        subject: rk.to_string(),
                        related_plugins: disabled_writers.clone(),
                        message: format!(
                            "{label} reads state key '{rk}' (scope '{scope}'), whose writer [{}] is disabled",
                            disabled_writers.join(", ")
                        ),
                    });
                } else {
                    report.push(ContractFinding {
                        kind: ContractFindingKind::DanglingStateKey,
                        severity: ContractSeverity::Warning,
                        scope,
                        plugin: g.name.clone(),
                        func: func_name,
                        subject: rk.to_string(),
                        related_plugins: Vec::new(),
                        message: format!(
                            "{label} reads state key '{rk}' (scope '{scope}') with no enabled writer"
                        ),
                    });
                }
            }

            let mut checked_writes = BTreeSet::new();
            let write_entries: Vec<(Option<String>, String)> = g
                .funcs
                .iter()
                .flat_map(|f| {
                    f.state_writes
                        .iter()
                        .map(move |k| (Some(f.name.clone()), k.clone()))
                })
                .chain(g.state_writes.iter().map(|k| (None, k.clone())))
                .collect();

            for (func_name, raw_key) in write_entries {
                let wk = raw_key.trim();
                if wk.is_empty()
                    || is_graph_state_key(wk)
                    || !checked_writes.insert(wk.to_string())
                {
                    continue;
                }
                let has_reader = enabled.iter().any(|r| {
                    r.all_state_reads()
                        .iter()
                        .any(|rk| !is_graph_state_key(rk) && state_key_patterns_overlap(wk, rk))
                });
                if has_reader {
                    continue;
                }
                let disabled_readers: Vec<String> = disabled
                    .iter()
                    .filter(|d| {
                        d.all_state_reads().iter().any(|rk| {
                            !is_graph_state_key(rk) && state_key_patterns_overlap(wk, rk)
                        })
                    })
                    .map(|d| d.name.clone())
                    .collect();
                let label = format_plugin_func(&g.name, func_name.as_deref());
                if !disabled_readers.is_empty() {
                    report.push(ContractFinding {
                        kind: ContractFindingKind::IncompleteStatePair,
                        severity: ContractSeverity::Warning,
                        scope,
                        plugin: g.name.clone(),
                        func: func_name,
                        subject: wk.to_string(),
                        related_plugins: disabled_readers.clone(),
                        message: format!(
                            "{label} writes state key '{wk}' (scope '{scope}'), whose reader [{}] is disabled",
                            disabled_readers.join(", ")
                        ),
                    });
                } else {
                    report.push(ContractFinding {
                        kind: ContractFindingKind::OrphanStateKey,
                        severity: ContractSeverity::Warning,
                        scope,
                        plugin: g.name.clone(),
                        func: func_name,
                        subject: wk.to_string(),
                        related_plugins: Vec::new(),
                        message: format!(
                            "{label} writes state key '{wk}' (scope '{scope}') with no enabled reader"
                        ),
                    });
                }
            }
        }
    }

    fn check_event_schemas(
        &self,
        scope: EntityScope,
        enabled: &[&PluginGroupContract],
        report: &mut ContractCheckReport,
    ) {
        for (pidx, prod) in enabled.iter().enumerate() {
            if prod.event_schemas.is_empty() {
                continue;
            }
            let produced = prod.all_produced_events();
            for (topic, p_schema) in &prod.event_schemas {
                if !produced.iter().any(|p| event_patterns_overlap(p, topic)) {
                    continue;
                }
                for (cidx, cons) in enabled.iter().enumerate() {
                    if pidx == cidx || cons.event_schemas.is_empty() {
                        continue;
                    }
                    if !cons.all_on().iter().any(|pat| pat != "*" && event_patterns_overlap(pat, topic)) {
                        continue;
                    }
                    let Some(c_schema) = cons.event_schemas.get(topic).or_else(|| {
                        cons.event_schemas
                            .iter()
                            .find(|(k, _)| event_patterns_overlap(k, topic))
                            .map(|(_, v)| v)
                    }) else {
                        continue;
                    };
                    if let Some(reason) = json_schema_incompatibility(p_schema, c_schema) {
                        report.push(ContractFinding {
                            kind: ContractFindingKind::SchemaMismatch,
                            severity: ContractSeverity::Error,
                            scope,
                            plugin: cons.name.clone(),
                            func: None,
                            subject: topic.clone(),
                            related_plugins: vec![prod.name.clone()],
                            message: format!(
                                "event schema mismatch on '{topic}' (scope '{scope}') between producer '{}' and consumer '{}': {reason}",
                                prod.name, cons.name
                            ),
                        });
                    }
                }
            }
        }
    }
}

fn collect_group_ownership(
    scope: EntityScope,
    gidx: usize,
    g: &PluginGroupContract,
    tool_owners: &mut BTreeMap<String, (usize, String)>,
    table_owners: &mut BTreeMap<String, (usize, String)>,
    scheme_owners: &mut BTreeMap<String, (usize, String)>,
    report: &mut ContractCheckReport,
) {
    for tool in g.all_tools() {
        if let Some((pidx, prev)) = tool_owners.get(&tool) {
            if *pidx != gidx {
                report.push(ContractFinding {
                    kind: ContractFindingKind::DuplicateOwner,
                    severity: ContractSeverity::Error,
                    scope,
                    plugin: g.name.clone(),
                    func: Some(tool.clone()),
                    subject: format!("tool:{tool}"),
                    related_plugins: vec![prev.clone()],
                    message: format!(
                        "duplicate tool '{tool}' declared by both '{prev}' and '{}' (scope '{scope}')",
                        g.name
                    ),
                });
            }
        } else {
            tool_owners.insert(tool, (gidx, g.name.clone()));
        }
    }

    for table in &g.owned_tables {
        if table.trim().is_empty() {
            continue;
        }
        if let Some((pidx, prev)) = table_owners.get(table) {
            if *pidx != gidx {
                report.push(ContractFinding {
                    kind: ContractFindingKind::DuplicateOwner,
                    severity: ContractSeverity::Error,
                    scope,
                    plugin: g.name.clone(),
                    func: None,
                    subject: format!("table:{table}"),
                    related_plugins: vec![prev.clone()],
                    message: format!(
                        "duplicate [[tables]] owner for '{table}': declared by both '{prev}' and '{}' (scope '{scope}')",
                        g.name
                    ),
                });
            }
        } else {
            table_owners.insert(table.clone(), (gidx, g.name.clone()));
        }
    }

    for scheme in g.all_emit_schemes() {
        if let Some((pidx, prev)) = scheme_owners.get(&scheme) {
            if *pidx != gidx {
                report.push(ContractFinding {
                    kind: ContractFindingKind::DuplicateOwner,
                    severity: ContractSeverity::Error,
                    scope,
                    plugin: g.name.clone(),
                    func: None,
                    subject: format!("{scheme}://"),
                    related_plugins: vec![prev.clone()],
                    message: format!(
                        "duplicate emit scheme '{scheme}://' declared by both '{prev}' and '{}' (scope '{scope}')",
                        g.name
                    ),
                });
            }
        } else {
            scheme_owners.insert(scheme, (gidx, g.name.clone()));
        }
    }
}

fn check_empty_event_topics(
    scope: EntityScope,
    g: &PluginGroupContract,
    report: &mut ContractCheckReport,
) {
    for pat in g.all_on() {
        if pat.trim().is_empty() {
            report.push(ContractFinding {
                kind: ContractFindingKind::InvalidContract,
                severity: ContractSeverity::Error,
                scope,
                plugin: g.name.clone(),
                func: None,
                subject: "on".to_string(),
                related_plugins: Vec::new(),
                message: format!("plugin '{}' declares an empty consumes topic", g.name),
            });
        }
    }
    for topic in g.all_produced_events() {
        if topic.trim().is_empty() {
            report.push(ContractFinding {
                kind: ContractFindingKind::InvalidContract,
                severity: ContractSeverity::Error,
                scope,
                plugin: g.name.clone(),
                func: None,
                subject: "emits".to_string(),
                related_plugins: Vec::new(),
                message: format!("plugin '{}' declares an empty emits topic", g.name),
            });
        }
    }
}

fn check_table_access_ownership(
    scope: EntityScope,
    g: &PluginGroupContract,
    disabled: &[&PluginGroupContract],
    table_owners: &BTreeMap<String, (usize, String)>,
    global_table_owners: &BTreeSet<&str>,
    report: &mut ContractCheckReport,
) {
    let has_table_policy =
        !g.read_tables.is_empty() || !g.write_tables.is_empty() || !g.capability_tables.is_empty();
    if has_table_policy && !g.has_tables_capability {
        report.push(ContractFinding {
            kind: ContractFindingKind::UnownedTable,
            severity: ContractSeverity::Warning,
            scope,
            plugin: g.name.clone(),
            func: None,
            subject: "capability:tables".to_string(),
            related_plugins: Vec::new(),
            message: format!(
                "plugin '{}' declares table access/policy without 'tables' capability",
                g.name
            ),
        });
    }
    let mut accessed: BTreeSet<&str> = BTreeSet::new();
    for t in g.read_tables.iter().chain(g.write_tables.iter()) {
        let name = t.trim();
        if !name.is_empty() && !g.owned_tables.iter().any(|o| o == name) {
            accessed.insert(name);
        }
    }
    for name in &accessed {
        if is_reserved_core_table(name)
            || table_owners.contains_key(*name)
            || global_table_owners.contains(*name)
        {
            continue;
        }
        let disabled_owners: Vec<String> = disabled
            .iter()
            .filter(|d| d.owned_tables.iter().any(|o| o == name))
            .map(|d| d.name.clone())
            .collect();
        report.push(ContractFinding {
            kind: ContractFindingKind::UnownedTable,
            severity: ContractSeverity::Error,
            scope,
            plugin: g.name.clone(),
            func: None,
            subject: (*name).to_string(),
            related_plugins: disabled_owners,
            message: format!(
                "plugin '{}' declares [[tables]] access for unknown/unowned table '{name}'",
                g.name
            ),
        });
    }
    for raw in &g.capability_tables {
        let name = raw.trim();
        if name.is_empty()
            || name == "*"
            || accessed.contains(name)
            || is_reserved_core_table(name)
            || table_owners.contains_key(name)
            || global_table_owners.contains(name)
        {
            continue;
        }
        let disabled_owners: Vec<String> = disabled
            .iter()
            .filter(|d| d.owned_tables.iter().any(|o| o == name))
            .map(|d| d.name.clone())
            .collect();
        report.push(ContractFinding {
            kind: ContractFindingKind::UnownedTable,
            severity: ContractSeverity::Warning,
            scope,
            plugin: g.name.clone(),
            func: None,
            subject: name.to_string(),
            related_plugins: disabled_owners,
            message: format!(
                "plugin '{}' references table '{name}' in capabilities, which is not a core Store table or owned by any enabled plugin",
                g.name
            ),
        });
    }
}
