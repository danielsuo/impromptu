use super::{
    ContractFinding, ContractFindingKind, ContractGraph, ContractSeverity, DroppedSurfaces,
    EntityScope, FindingKey, PluginGroupContract, ToggleCheckError, ToggleImpact,
    event_patterns_overlap, is_graph_state_key, normalize_scheme, push_unique,
    state_key_patterns_overlap,
};
use std::collections::BTreeSet;

impl ContractGraph {
    pub(super) fn has_active_incoming_relay(&self, dst_scope: EntityScope, pat: &str) -> bool {
        self.relays.iter().any(|relay| {
            if relay.dst_scope != dst_scope || !event_patterns_overlap(&relay.dst_topic, pat) {
                return false;
            }
            if relay
                .via_group
                .as_deref()
                .and_then(|via| self.group(dst_scope, via))
                .is_some_and(|n| !n.enabled)
            {
                return false;
            }
            let src_groups: Vec<&PluginGroupContract> = self
                .groups
                .iter()
                .filter(|g| g.scope == relay.src_scope)
                .collect();
            if src_groups.is_empty() {
                // Single-scope check: relay boundary is satisfied if `via_group`
                // itself is enabled in `dst_scope`.
                return relay
                    .via_group
                    .as_deref()
                    .and_then(|via| self.group(dst_scope, via))
                    .is_some_and(|g| g.enabled);
            }
            src_groups.iter().any(|g| {
                g.enabled
                    && g.all_produced_events()
                        .iter()
                        .any(|t| event_patterns_overlap(t, &relay.src_topic))
            })
        })
    }

    pub(super) fn has_active_outgoing_relay(&self, src_scope: EntityScope, topic: &str) -> bool {
        self.relays.iter().any(|relay| {
            if relay.src_scope != src_scope || !event_patterns_overlap(&relay.src_topic, topic) {
                return false;
            }
            let dst_groups: Vec<&PluginGroupContract> = self
                .groups
                .iter()
                .filter(|g| g.scope == relay.dst_scope)
                .collect();
            if dst_groups.is_empty() {
                // Single-scope Store check: `wake.deliver` exits to the Store
                // event log / Agent relay boundary.
                return true;
            }
            if relay
                .via_group
                .as_deref()
                .and_then(|via| self.group(relay.dst_scope, via))
                .is_some_and(|n| !n.enabled)
            {
                return false;
            }
            dst_groups.iter().any(|g| {
                g.enabled
                    && (g
                        .all_on()
                        .iter()
                        .any(|p| p.trim() != "*" && event_patterns_overlap(p, &relay.dst_topic))
                        || g.widgets.iter().any(|w| {
                            w.subscribes.iter().any(|s| {
                                s.trim() != "*" && event_patterns_overlap(s, &relay.dst_topic)
                            })
                        }))
            })
        })
    }

    /// Check 6 — simulates toggling `(scope, plugin)` to `enabled` and returns
    /// the typed `ToggleImpact` (newly introduced broken edges, dropped
    /// surfaces, and transitive `connected_group` fixed point).
    pub fn simulate_group_toggle(
        &self,
        scope: EntityScope,
        plugin: &str,
        enabled: bool,
    ) -> Result<ToggleImpact, ToggleCheckError> {
        let target = self
            .group(scope, plugin)
            .ok_or_else(|| ToggleCheckError::NotFound {
                scope,
                plugin: plugin.to_string(),
            })?;
        if !enabled && target.pinned {
            return Err(ToggleCheckError::Pinned {
                scope,
                plugin: plugin.to_string(),
            });
        }
        let already_in_state = target.enabled == enabled;
        let baseline: BTreeSet<FindingKey> =
            self.check().findings.into_iter().map(|f| f.key()).collect();

        let mut candidate = self.clone();
        if let Some(node) = candidate.group_mut(scope, plugin) {
            node.enabled = enabled;
        }
        let delta: Vec<ContractFinding> = candidate
            .check()
            .findings
            .into_iter()
            .filter(|f| !baseline.contains(&f.key()))
            .collect();

        let mut blocking_requires = Vec::new();
        let mut unowned_tables = Vec::new();
        let mut duplicate_owners = Vec::new();
        let mut dangling_on = Vec::new();
        let mut orphan_emits = Vec::new();
        let mut incomplete_state_pairs = Vec::new();

        for f in delta {
            match f.kind {
                ContractFindingKind::MissingRequires | ContractFindingKind::SchemaMismatch => {
                    blocking_requires.push(f);
                }
                ContractFindingKind::UnownedTable if f.severity == ContractSeverity::Error => {
                    unowned_tables.push(f);
                }
                ContractFindingKind::UnownedTable => dangling_on.push(f),
                ContractFindingKind::DuplicateOwner | ContractFindingKind::InvalidContract => {
                    duplicate_owners.push(f);
                }
                ContractFindingKind::DanglingOn => dangling_on.push(f),
                ContractFindingKind::OrphanEmit => orphan_emits.push(f),
                ContractFindingKind::DanglingStateKey
                | ContractFindingKind::OrphanStateKey
                | ContractFindingKind::IncompleteStatePair => incomplete_state_pairs.push(f),
            }
        }

        let dropped_surfaces = if !enabled {
            self.compute_dropped_surfaces(target)
        } else {
            DroppedSurfaces::default()
        };

        let connected_group = if already_in_state {
            vec![plugin.to_string()]
        } else {
            self.compute_connected_group(scope, plugin, enabled, &baseline)
        };

        Ok(ToggleImpact {
            scope,
            plugin: plugin.to_string(),
            enabled,
            already_in_state,
            blocking_requires,
            unowned_tables,
            duplicate_owners,
            dangling_on,
            orphan_emits,
            incomplete_state_pairs,
            dropped_surfaces,
            connected_group,
        })
    }

    fn compute_dropped_surfaces(&self, target: &PluginGroupContract) -> DroppedSurfaces {
        let emitted_events = target.all_produced_events();
        let emit_schemes = target.all_emit_schemes();
        let mut downstream_plugins = Vec::new();
        let mut downstream_widgets = Vec::new();

        for other in &self.groups {
            if !other.enabled || (other.scope == target.scope && other.name == target.name) {
                continue;
            }
            if other.scope == target.scope {
                let depends_on_target = other.all_requires().iter().any(|r| {
                    let r = r.trim();
                    r == target.name
                        || r.strip_suffix("://")
                            .is_some_and(|s| emit_schemes.contains(&normalize_scheme(s)))
                }) || other.all_on().iter().any(|pat| {
                    pat.trim() != "*"
                        && emitted_events
                            .iter()
                            .any(|ev| event_patterns_overlap(pat, ev))
                }) || other
                    .read_tables
                    .iter()
                    .chain(other.write_tables.iter())
                    .any(|t| target.owned_tables.iter().any(|o| o == t))
                    || other.all_state_reads().iter().any(|rk| {
                        !is_graph_state_key(rk)
                            && target.all_state_writes().iter().any(|wk| {
                                !is_graph_state_key(wk) && state_key_patterns_overlap(rk, wk)
                            })
                    });
                if depends_on_target {
                    push_unique(&mut downstream_plugins, other.name.clone());
                }
                for w in &other.widgets {
                    let affected = w.subscribes.iter().any(|s| {
                        s.trim() != "*"
                            && emitted_events
                                .iter()
                                .any(|ev| event_patterns_overlap(s, ev))
                    }) || w
                        .tables
                        .iter()
                        .any(|t| target.owned_tables.iter().any(|o| o == t));
                    if affected {
                        push_unique(&mut downstream_widgets, w.id.clone());
                    }
                }
            }
        }

        DroppedSurfaces {
            tools: target.all_tools(),
            widgets: target.widgets.iter().map(|w| w.id.clone()).collect(),
            layouts: target.layouts.clone(),
            skills: target.skills.clone(),
            models: target.models.clone(),
            owned_tables: target.owned_tables.clone(),
            emitted_events,
            emit_schemes,
            downstream_plugins,
            downstream_widgets,
        }
    }

    fn compute_connected_group(
        &self,
        scope: EntityScope,
        plugin: &str,
        enabled: bool,
        baseline: &BTreeSet<FindingKey>,
    ) -> Vec<String> {
        let mut group = vec![plugin.to_string()];
        let mut seen: BTreeSet<String> = [plugin.to_string()].into_iter().collect();

        loop {
            let mut candidate = self.clone();
            for name in &group {
                if let Some(node) = candidate.group_mut(scope, name) {
                    node.enabled = enabled;
                }
            }
            let delta: Vec<ContractFinding> = candidate
                .check()
                .findings
                .into_iter()
                .filter(|f| f.scope == scope && !baseline.contains(&f.key()))
                .collect();

            let mut additions = BTreeSet::new();
            if !enabled {
                for f in &delta {
                    match f.kind {
                        ContractFindingKind::MissingRequires
                        | ContractFindingKind::UnownedTable
                        | ContractFindingKind::DanglingOn
                        | ContractFindingKind::OrphanEmit
                        | ContractFindingKind::IncompleteStatePair
                        | ContractFindingKind::DanglingStateKey
                        | ContractFindingKind::OrphanStateKey => {
                            if !seen.contains(&f.plugin)
                                && candidate
                                    .group(scope, &f.plugin)
                                    .is_some_and(|g| g.enabled && !g.pinned)
                            {
                                additions.insert(f.plugin.clone());
                            }
                        }
                        ContractFindingKind::DuplicateOwner
                        | ContractFindingKind::SchemaMismatch
                        | ContractFindingKind::InvalidContract => {}
                    }
                }
            } else {
                for f in &delta {
                    match f.kind {
                        ContractFindingKind::MissingRequires
                        | ContractFindingKind::UnownedTable
                        | ContractFindingKind::DanglingOn
                        | ContractFindingKind::OrphanEmit
                        | ContractFindingKind::IncompleteStatePair => {
                            for rel in &f.related_plugins {
                                if !seen.contains(rel)
                                    && candidate.group(scope, rel).is_some_and(|g| !g.enabled)
                                {
                                    additions.insert(rel.clone());
                                }
                            }
                        }
                        ContractFindingKind::DanglingStateKey
                        | ContractFindingKind::OrphanStateKey
                        | ContractFindingKind::DuplicateOwner
                        | ContractFindingKind::SchemaMismatch
                        | ContractFindingKind::InvalidContract => {}
                    }
                }
            }

            if additions.is_empty() {
                break;
            }
            for name in additions {
                seen.insert(name.clone());
                group.push(name);
            }
        }
        group
    }
}
