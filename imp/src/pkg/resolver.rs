//! Declarative `[provides]` / `[requires]` dependency graph resolution, cycle rejection,
//! and uninstall `E_PKG_REQUIRED_BY` / `--cascade` analysis (`specs/packages.md` §§3.4, 5.2).

use super::lockfile::{PackagesConfigSection, PackagesLockFile};
use crate::builtins::OSS_BUILTIN_PLUGIN_NAMES;
use impromptu_core::pkg::{
    parse_package_manifest_str, validate_dependency_graph, CapabilityRef, PackageDepNode,
    PackageManifest, PkgError, PkgErrorCode, RequirementSpec, PACKAGE_MANIFEST_FILE,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Built-in core/OSS capability identifiers provided when compiled-in builtins are linked.
pub fn builtin_core_provides(cfg: &PackagesConfigSection) -> Vec<String> {
    let mut caps = Vec::new();
    let is_enabled = |name: &str| cfg.packages.get(name).and_then(|e| e.enabled).unwrap_or(true);
    let has_builtin = |name: &str| OSS_BUILTIN_PLUGIN_NAMES.contains(&name) && is_enabled(name);

    if has_builtin("store") || has_builtin("postgres_store") {
        caps.push("contract:store@1".to_string());
    }
    if has_builtin("agents") || has_builtin("claude") || has_builtin("codex") || has_builtin("acp") {
        caps.push("contract:agent_runtime@1".to_string());
    }
    if has_builtin("compaction") {
        caps.push("contract:compactor@1".to_string());
    }
    if has_builtin("swarm") {
        caps.push("protocol:swarm@1".to_string());
    }
    if has_builtin("tasks") {
        caps.push("protocol:tasks@1".to_string());
        caps.push("schema:tasks.task@1".to_string());
    }
    if has_builtin("flywheel") {
        caps.push("protocol:flywheel@1".to_string());
    }
    if has_builtin("workbench") {
        caps.push("contract:ui_shell@1".to_string());
    }
    if has_builtin("computer") {
        caps.push("contract:computer_use@1".to_string());
    }
    if has_builtin("diff") {
        caps.push("contract:diff_provider@1".to_string());
    }
    caps
}

pub fn load_dep_nodes(
    packages_dir: &Path,
    lock: &PackagesLockFile,
    cfg: &PackagesConfigSection,
) -> Result<Vec<PackageDepNode>, PkgError> {
    let mut nodes = Vec::new();
    for locked in &lock.package {
        let enabled = cfg.packages.get(&locked.name).and_then(|c| c.enabled).unwrap_or(true);
        let manifest_path = packages_dir.join(&locked.name).join(PACKAGE_MANIFEST_FILE);
        let requires = match fs::read_to_string(&manifest_path) {
            Ok(raw) => {
                let m = parse_package_manifest_str(&raw)?;
                m.requires.normalized_entries()
            }
            Err(_) => Vec::new(),
        };
        nodes.push(PackageDepNode {
            name: locked.name.clone(),
            enabled,
            provides: locked.provides.clone(),
            requires,
        });
    }
    Ok(nodes)
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedDeps {
    pub resolved_requires: BTreeMap<String, String>,
    pub missing_optional: Vec<String>,
}

/// Resolves all `[requires]` of `candidate` against `existing_nodes` + built-in providers,
/// rejecting cycles (`E_PKG_DEP_CYCLE`) and missing required providers (`E_PKG_UNSATISFIED_REQ`,
/// unless `allow_disabled` is true for `--no-deps`).
pub fn resolve_candidate_dependencies(
    candidate: &PackageManifest,
    candidate_enabled: bool,
    existing_nodes: &[PackageDepNode],
    cfg: &PackagesConfigSection,
    with_providers: &[String],
    allow_disabled: bool,
) -> Result<ResolvedDeps, PkgError> {
    let mut nodes: Vec<PackageDepNode> = existing_nodes
        .iter()
        .filter(|n| n.name != candidate.name)
        .cloned()
        .collect();
    let reqs: Vec<RequirementSpec> = candidate.requires.normalized_entries();
    nodes.push(PackageDepNode {
        name: candidate.name.clone(),
        enabled: candidate_enabled,
        provides: candidate.provides.items.clone(),
        requires: reqs.clone(),
    });

    let core_caps = builtin_core_provides(cfg);
    let core_refs: Vec<&str> = core_caps.iter().map(String::as_str).collect();

    if candidate_enabled {
        if let Err(err) = validate_dependency_graph(&nodes, &core_refs) {
            if err.code == PkgErrorCode::UnsatisfiedReq && allow_disabled {
                // --no-deps installs in disabled state.
            } else {
                return Err(enrich_unsatisfied_error(err, &reqs));
            }
        }
    }

    // Build deterministic provider lookup map for resolved_requires in packages.lock.toml.
    let mut providers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for &c in &core_refs {
        let provider_label = c
            .split_once(':')
            .and_then(|(_, rest)| rest.split_once('@'))
            .map(|(ident, _)| match ident {
                "agent_runtime" => "agent",
                "compactor" => "agent",
                "ui_shell" => "workbench",
                "tasks.task" => "tasks",
                other => other,
            })
            .unwrap_or("core")
            .to_string();
        providers.entry(c.to_string()).or_default().push(provider_label);
    }
    for n in nodes.iter().filter(|n| n.enabled) {
        for p in &n.provides {
            if let Ok(canon) = CapabilityRef::parse(p) {
                providers.entry(canon.canonical()).or_default().push(n.name.clone());
            }
        }
    }

    let mut resolved = BTreeMap::new();
    let mut missing_optional = Vec::new();
    for req in &reqs {
        let canon = CapabilityRef::parse(&req.target)?.canonical();
        let chosen = providers.get(&canon).and_then(|cands| {
            // Prefer --with provider, then config [packages.providers], then default_provider, else first sorted.
            with_providers
                .iter()
                .find(|w| cands.iter().any(|c| c == *w))
                .cloned()
                .or_else(|| {
                    let contract_key = canon
                        .split_once(':')
                        .and_then(|(_, r)| r.split_once('@'))
                        .map(|(i, _)| i)
                        .unwrap_or("");
                    cfg.providers
                        .get(contract_key)
                        .filter(|p| cands.iter().any(|c| c == *p))
                        .cloned()
                })
                .or_else(|| {
                    req.default_provider
                        .as_ref()
                        .filter(|dp| cands.iter().any(|c| c == *dp))
                        .cloned()
                })
                .or_else(|| cands.first().cloned())
        });
        match chosen {
            Some(p) => {
                resolved.insert(canon, p);
            }
            None => {
                if let Some(dp) = &req.default_provider {
                    if req.optional {
                        resolved.insert(canon.clone(), dp.clone());
                    }
                }
                missing_optional.push(canon);
            }
        }
    }

    Ok(ResolvedDeps { resolved_requires: resolved, missing_optional })
}

fn enrich_unsatisfied_error(err: PkgError, reqs: &[RequirementSpec]) -> PkgError {
    if err.code != PkgErrorCode::UnsatisfiedReq {
        return err;
    }
    let hints: Vec<String> = reqs
        .iter()
        .filter(|r| !r.optional)
        .filter_map(|r| {
            r.default_provider
                .as_ref()
                .map(|dp| format!("{} (hint: {dp})", r.target))
        })
        .collect();
    if hints.is_empty() {
        err
    } else {
        PkgError::at(
            PkgErrorCode::UnsatisfiedReq,
            "requires",
            format!("{}; suggested providers: {}", err.message, hints.join(", ")),
        )
    }
}

/// Computes reverse-dependent package names that require `target` (sole provider check),
/// honoring compiled-in `builtin_core_provides` so `--cascade` never removes unrelated packages
/// that depend on builtin capabilities.
pub fn find_reverse_dependents_for_uninstall(
    target: &str,
    nodes: &[PackageDepNode],
    builtin_core_provides: &[&str],
    cascade: bool,
    force: bool,
) -> Result<Vec<String>, PkgError> {
    if force {
        return Ok(Vec::new());
    }
    let collect_remaining = |removed: &BTreeSet<String>| -> BTreeSet<String> {
        let mut caps: BTreeSet<String> = builtin_core_provides
            .iter()
            .filter_map(|p| CapabilityRef::parse(p).ok().map(|c| c.canonical()))
            .collect();
        for n in nodes.iter().filter(|n| n.enabled && !removed.contains(&n.name)) {
            for p in &n.provides {
                if let Ok(c) = CapabilityRef::parse(p) {
                    caps.insert(c.canonical());
                }
            }
        }
        caps
    };

    let mut initial_removed = BTreeSet::new();
    initial_removed.insert(target.to_string());
    let initial_caps = collect_remaining(&initial_removed);
    let mut direct_blockers = Vec::new();
    for n in nodes.iter().filter(|n| n.enabled && n.name != target) {
        for req in n.requires.iter().filter(|r| !r.optional) {
            if let Ok(c) = CapabilityRef::parse(&req.target) {
                if !initial_caps.contains(&c.canonical()) {
                    direct_blockers.push(format!("{} (requires {})", n.name, req.target));
                }
            }
        }
    }
    if direct_blockers.is_empty() {
        return Ok(Vec::new());
    }
    if !cascade {
        return Err(PkgError::at(
            PkgErrorCode::RequiredBy,
            target,
            format!(
                "cannot remove/disable '{target}' because enabled package(s) depend on it: {}",
                direct_blockers.join(", ")
            ),
        ));
    }

    let mut to_remove = initial_removed;
    loop {
        let remaining_provides = collect_remaining(&to_remove);
        let mut newly_added = Vec::new();
        for n in nodes.iter().filter(|n| n.enabled && !to_remove.contains(&n.name)) {
            for req in n.requires.iter().filter(|r| !r.optional) {
                if let Ok(c) = CapabilityRef::parse(&req.target) {
                    if !remaining_provides.contains(&c.canonical()) {
                        newly_added.push(n.name.clone());
                    }
                }
            }
        }
        if newly_added.is_empty() {
            break;
        }
        to_remove.extend(newly_added);
    }
    to_remove.remove(target);
    Ok(to_remove.into_iter().collect())
}
