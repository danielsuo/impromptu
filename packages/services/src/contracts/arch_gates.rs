//! Architecture gates `G1–G11` evaluated by [`super::run_arch_check`].

use super::*;

// ---------------------------------------------------------------------------
// G1: Strict 5-tier DAG (`l2_sibling_dep_edges`)
// ---------------------------------------------------------------------------

pub(super) fn check_g1_dag(
    root: &Path,
    plugins: &[LoadedPlugin],
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    if root.join("contracts").exists() {
        inc(counts, "l2_sibling_dep_edges");
        push_violation(
            violations,
            ViolationInput {
                gate_id: "G1",
                severity: HealthSeverity::Error,
                path: "contracts".into(),
                line: None,
                subject: "top-level-contracts-dir",
                summary: "disallowed top-level `contracts/` directory".into(),
                detail: "Keep two top-level tiers (`core/` + `packages/`); pure wire schemas live in L1 substrate crates (e.g. `packages/models::wire`).",
            },
        );
    }
    let mut plugin_pkgs: BTreeSet<String> = BTreeSet::new();
    for p in plugins {
        if let Some(pkg) = &p.cargo_name {
            plugin_pkgs.insert(pkg.clone());
        }
    }
    for p in plugins {
        if p.layer != "oss" {
            continue;
        }
        let Some(pkg) = &p.cargo_name else {
            continue;
        };
        let is_l1 = L1_SUBSTRATE_CRATES.contains(&pkg.as_str());
        if pkg == "impromptu_models" && p.cargo_deps.iter().any(|d| d == "reqwest") {
            let cargo_rel = format!("{}/Cargo.toml", p.rel_dir);
            let line =
                fs::read_to_string(root.join(&cargo_rel)).ok().and_then(|raw| find_line_of(&raw, "reqwest"));
            inc(counts, "l2_sibling_dep_edges");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G1",
                    severity: HealthSeverity::Error,
                    path: cargo_rel,
                    line,
                    subject: "impromptu_models->reqwest",
                    summary: "L1 substrate `impromptu_models` must not depend on `reqwest`".into(),
                    detail: "Provider HTTP transports live in peer L2/L3 provider plugins (e.g. `packages/gemini/`).",
                },
            );
        }
        if pkg == "impromptu_permissions" && p.cargo_deps.iter().any(|d| d == "reqwest") {
            let cargo_rel = format!("{}/Cargo.toml", p.rel_dir);
            let line =
                fs::read_to_string(root.join(&cargo_rel)).ok().and_then(|raw| find_line_of(&raw, "reqwest"));
            inc(counts, "l2_sibling_dep_edges");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G1",
                    severity: HealthSeverity::Error,
                    path: cargo_rel,
                    line,
                    subject: "impromptu_permissions->reqwest",
                    summary: "L1 substrate `impromptu_permissions` must not depend on `reqwest`".into(),
                    detail: "Keep the L1 permissions policy/sandbox/protocol substrate reqwest-free.",
                },
            );
        }
        for dep in &p.cargo_deps {
            let is_workspace_crate = plugin_pkgs.contains(dep)
                || matches!(
                    dep.as_str(),
                    "impromptu_core" | "impromptu" | "impromptu_ui" | "impromptu_eval"
                );
            if !is_workspace_crate {
                continue;
            }
            let allowed = if is_l1 {
                match pkg.as_str() {
                    "impromptu_turn" | "impromptu_workspace" | "impromptu_permissions" => {
                        dep == "impromptu_core"
                    }
                    "impromptu_store" => {
                        matches!(dep.as_str(), "impromptu_core" | "impromptu_turn")
                    }
                    "impromptu_store_http" => {
                        matches!(dep.as_str(), "impromptu_core" | "impromptu_store")
                    }
                    "impromptu_models" => matches!(
                        dep.as_str(),
                        "impromptu_core" | "impromptu_turn" | "impromptu_store"
                    ),
                    "impromptu_agents" => matches!(
                        dep.as_str(),
                        "impromptu_core"
                            | "impromptu_store"
                            | "impromptu_turn"
                            | "impromptu_permissions"
                            | "impromptu_models"
                    ),
                    _ => false,
                }
            } else {
                // L2/L3 plugin may depend on core or L1 substrate, never sibling L2/L3 plugin crates.
                !plugin_pkgs.contains(dep) || L1_SUBSTRATE_CRATES.contains(&dep.as_str())
            };
            if !allowed {
                let cargo_rel = format!("{}/Cargo.toml", p.rel_dir);
                let line = fs::read_to_string(root.join(&cargo_rel))
                    .ok()
                    .and_then(|raw| find_line_of(&raw, dep));
                inc(counts, "l2_sibling_dep_edges");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G1",
                        severity: HealthSeverity::Error,
                        path: cargo_rel,
                        line,
                        subject: &format!("{pkg}->{dep}"),
                        summary: format!("disallowed sibling/layer dependency edge `{pkg}` -> `{dep}`"),
                        detail: "Plugins may only depend on core and L1 substrate crates (turn, store, workspace, models, agents).",
                    },
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// G2: Manifest & entrypoint completeness
// ---------------------------------------------------------------------------

fn default_feature_enables_dep(
    features: &toml::map::Map<String, toml::Value>,
    dep_key: &str,
) -> bool {
    let uses_explicit_dep = features.values().any(|v| {
        v.as_array().is_some_and(|arr| {
            arr.iter().filter_map(toml::Value::as_str).any(|entry| {
                entry.strip_prefix("dep:") == Some(dep_key)
            })
        })
    });
    let mut visited = BTreeSet::new();
    let mut stack = vec!["default"];
    while let Some(feat) = stack.pop() {
        if !visited.insert(feat) {
            continue;
        }
        let Some(entries) = features.get(feat).and_then(toml::Value::as_array) else {
            continue;
        };
        for entry in entries.iter().filter_map(toml::Value::as_str) {
            if let Some(dep) = entry.strip_prefix("dep:") {
                if dep == dep_key {
                    return true;
                }
                continue;
            }
            if let Some((head, _)) = entry.split_once('/') {
                // Weak `dep?/feat` syntax does not activate an optional dependency.
                if !head.ends_with('?') && head == dep_key {
                    return true;
                }
                continue;
            }
            if features.contains_key(entry) {
                stack.push(entry);
            } else if !uses_explicit_dep && entry == dep_key {
                return true;
            }
        }
    }
    false
}

fn imp_links_default_dep(root: &Path, pkg: &str) -> bool {
    let Ok(raw) = fs::read_to_string(root.join("imp/Cargo.toml")) else {
        return false;
    };
    let Ok(val) = parse_toml_str::<toml::Value>(&raw) else {
        return false;
    };
    let Some(deps) = val.get("dependencies").and_then(toml::Value::as_table) else {
        return false;
    };
    let features = val.get("features").and_then(toml::Value::as_table);
    deps.iter().any(|(k, v)| {
        let tbl = v.as_table();
        let dep_pkg = tbl
            .and_then(|t| t.get("package"))
            .and_then(toml::Value::as_str)
            .unwrap_or(k.as_str());
        if dep_pkg != pkg {
            return false;
        }
        let optional = tbl
            .and_then(|t| t.get("optional"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        !optional || features.is_some_and(|f| default_feature_enables_dep(f, k))
    })
}

pub(super) fn check_g2_manifests(
    root: &Path,
    plugins: &[LoadedPlugin],
    builtins: &BTreeSet<String>,
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    let store_http_linked = imp_links_default_dep(root, "impromptu_store_http");
    let permissions_linked = imp_links_default_dep(root, "impromptu_permissions")
        || plugins.iter().any(|other| {
            other.layer == "oss"
                && other
                    .cargo_name
                    .as_deref()
                    .is_some_and(|pkg| imp_links_default_dep(root, pkg))
                && other
                    .cargo_deps
                    .iter()
                    .any(|d| d == "impromptu_permissions")
        });
    for p in plugins {
        if p.layer != "oss" {
            continue;
        }
        let ext_only = p.arch_meta.distribution.as_deref() == Some("external-only");
        if !p.has_manifest {
            inc(counts, "missing_manifests_or_unbundled");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G2",
                    severity: HealthSeverity::Error,
                    path: format!("{}/Cargo.toml", p.rel_dir),
                    line: None,
                    subject: "missing_plugin_toml",
                    summary: format!("plugin `{}` has no plugin.toml manifest", p.dir_name),
                    detail: "Every first-party plugin directory must ship a plugin.toml manifest.",
                },
            );
            continue;
        }
        let manifest_name = p
            .manifest
            .as_ref()
            .and_then(|m| m.name.as_deref())
            .unwrap_or(&p.dir_name);
        // `store_http` is the in-process HTTP/SSE transport library half of
        // `state/store` (no OOP `cmd`, linked by default in `imp/Cargo.toml`).
        let inproc_store_http = store_http_linked
            && manifest_name == "store_http"
            && p.cargo_name.as_deref() == Some("impromptu_store_http")
            && p.manifest.as_ref().is_some_and(|m| m.cmd.is_none());
        // `permissions` is the in-process L1 policy/sandbox/protocol substrate
        // (no OOP `cmd`, linked directly or via a default-linked OSS crate such
        // as `impromptu_agents` or `impromptu_shell`).
        let inproc_permissions = permissions_linked
            && manifest_name == "permissions"
            && p.cargo_name.as_deref() == Some("impromptu_permissions")
            && p.manifest.as_ref().is_some_and(|m| m.cmd.is_none());
        if !ext_only
            && !inproc_store_http
            && !inproc_permissions
            && !builtins.contains(manifest_name)
            && !builtins.contains(&p.dir_name)
        {
            inc(counts, "missing_manifests_or_unbundled");
            push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G2",
                        severity: HealthSeverity::Error,
                        path: format!("{}/plugin.toml", p.rel_dir),
                        line: Some(1),
                        subject: "unbundled_plugin",
                        summary: format!("plugin `{manifest_name}` is not registered in imp/src/builtins.rs"),
                        detail: "Register the builtin plugin or mark `distribution = \"external-only\"` in plugin.toml.",
                    },
                );
        }
        if let Some(m) = &p.manifest {
            if m.groups.is_empty() {
                inc(counts, "empty_plugin_groups");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G2",
                        severity: HealthSeverity::Warning,
                        path: format!("{}/plugin.toml", p.rel_dir),
                        line: Some(1),
                        subject: "empty_groups",
                        summary: format!("plugin `{manifest_name}` declares 0 [[groups]] entries"),
                        detail: "Declare at least one explicit [[groups]] capability entry in plugin.toml.",
                    },
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// G3: Tool & group uniqueness + source <-> manifest parity
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct OwnershipEntry {
    plugin_name: String,
    dir_name: String,
    manifest_path: String,
    group_name: Option<String>,
    supersedes: Option<String>,
}

fn supersedes_covers(sup: &str, target: &OwnershipEntry) -> bool {
    let s = sup.trim();
    if s == target.plugin_name || s == target.dir_name {
        return true;
    }
    if let Some(g) = &target.group_name {
        if s == format!("{}.{g}", target.plugin_name) || s == format!("{}.{g}", target.dir_name) {
            return true;
        }
    } else if s.starts_with(&format!("{}.", target.plugin_name))
        || s.starts_with(&format!("{}.", target.dir_name))
    {
        return true;
    }
    false
}

fn pair_waived_by_supersedes(a: &OwnershipEntry, b: &OwnershipEntry) -> bool {
    a.supersedes
        .as_deref()
        .is_some_and(|s| supersedes_covers(s, b))
        || b.supersedes
            .as_deref()
            .is_some_and(|s| supersedes_covers(s, a))
}

fn all_collisions_waived(entries: &[OwnershipEntry]) -> bool {
    for (i, a) in entries.iter().enumerate() {
        for b in &entries[i + 1..] {
            if a.manifest_path != b.manifest_path && !pair_waived_by_supersedes(a, b) {
                return false;
            }
        }
    }
    true
}

pub(super) fn check_g3_tools_and_groups(
    root: &Path,
    plugins: &[LoadedPlugin],
    non_plugin_prod: &[(String, String)],
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    let mut group_owners: BTreeMap<String, Vec<OwnershipEntry>> = BTreeMap::new();
    let mut tool_owners: BTreeMap<String, Vec<OwnershipEntry>> = BTreeMap::new();

    for p in plugins {
        let Some(m) = &p.manifest else {
            continue;
        };
        let manifest_path = format!("{}/plugin.toml", p.rel_dir);
        let plugin_name = m.name.as_deref().unwrap_or(&p.dir_name).to_string();

        for g in &m.groups {
            let group_supersedes = p
                .arch_meta
                .groups
                .iter()
                .find(|gm| gm.name == g.name)
                .and_then(|gm| gm.supersedes.clone())
                .or_else(|| p.arch_meta.supersedes.clone());
            let g_entry = OwnershipEntry {
                plugin_name: plugin_name.clone(),
                dir_name: p.dir_name.clone(),
                manifest_path: manifest_path.clone(),
                group_name: Some(g.name.clone()),
                supersedes: group_supersedes.clone(),
            };
            group_owners
                .entry(g.name.clone())
                .or_default()
                .push(g_entry);
            for t in &g.tools {
                tool_owners
                    .entry(t.clone())
                    .or_default()
                    .push(OwnershipEntry {
                        plugin_name: plugin_name.clone(),
                        dir_name: p.dir_name.clone(),
                        manifest_path: manifest_path.clone(),
                        group_name: Some(g.name.clone()),
                        supersedes: group_supersedes.clone(),
                    });
            }
        }

        let mut declared_tools: BTreeSet<String> = m.tools.iter().map(|t| t.name.clone()).collect();
        for g in &m.groups {
            for t in &g.tools {
                declared_tools.insert(t.clone());
            }
        }
        for t in &m.tools {
            tool_owners
                .entry(t.name.clone())
                .or_default()
                .push(OwnershipEntry {
                    plugin_name: plugin_name.clone(),
                    dir_name: p.dir_name.clone(),
                    manifest_path: manifest_path.clone(),
                    group_name: None,
                    supersedes: p.arch_meta.supersedes.clone(),
                });
        }

        // Source-to-manifest tool parity inside plugin Rust sources.
        for (rel, body) in &p.prod_rs {
            for (line_no, tool_name) in extract_registered_tool_names(body) {
                if !declared_tools.contains(&tool_name) {
                    inc(counts, "undeclared_or_colliding_tools");
                    push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G3",
                        severity: HealthSeverity::Error,
                        path: rel.clone(),
                        line: Some(line_no),
                        subject: &format!("undeclared_tool:{tool_name}"),
                        summary: format!("tool `{tool_name}` registered in source but missing from {manifest_path}"),
                        detail: "Declare every registered Func/ToolDecl in the owning plugin.toml.",
                    },
                );
                }
            }
        }
    }

    for (gname, owners) in &group_owners {
        let mut unique_plugins: BTreeSet<&str> = BTreeSet::new();
        for o in owners {
            unique_plugins.insert(o.manifest_path.as_str());
        }
        if unique_plugins.len() <= 1 || all_collisions_waived(owners) {
            continue;
        }
        let primary = &owners[0];
        for other in &owners[1..] {
            if other.manifest_path != primary.manifest_path
                && !pair_waived_by_supersedes(primary, other)
            {
                inc(counts, "undeclared_or_colliding_tools");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G3",
                        severity: HealthSeverity::Error,
                        path: other.manifest_path.clone(),
                        line: None,
                        subject: &format!("dup_group:{gname}"),
                        summary: format!(
                            "duplicate [[groups]] name `{gname}` (also in `{}`)",
                            primary.plugin_name
                        ),
                        detail: "Rename the group or declare `supersedes = \"<plugin>.<group>\"`.",
                    },
                );
            }
        }
    }

    for (tool, owners) in &tool_owners {
        let mut unique_paths: BTreeSet<&str> = BTreeSet::new();
        for o in owners {
            unique_paths.insert(o.manifest_path.as_str());
        }
        if unique_paths.len() > 1 && !all_collisions_waived(owners) {
            let paths: Vec<&str> = unique_paths.iter().copied().collect();
            inc(counts, "undeclared_or_colliding_tools");
            push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G3",
                        severity: HealthSeverity::Error,
                        path: paths[0].to_string(),
                        line: None,
                        subject: &format!("dup_tool:{tool}"),
                        summary: format!("tool `{tool}` declared across multiple manifests: {}", paths.join(", ")),
                        detail: "Each tool name must have a unique manifest owner unless an expiring `supersedes` marker naming the superseded plugin is set.",
                    },
                );
        }
    }

    // Run ContractGraph duplicate/contract checks over workspace PluginSpecs without touching user config.
    let no_cfg = root.join("__arch_no_user_config__.toml");
    let mut plugin_roots: Vec<PathBuf> = vec![root.join("packages")];
    let state_root = root.join("state");
    if state_root.is_dir() {
        plugin_roots.push(state_root);
    }
    let agent_root = root.join("agent");
    if agent_root.is_dir() {
        plugin_roots.push(agent_root);
    }
    if plugins.iter().any(|p| p.layer == "stack") {
        for sdir in discover_stack_dirs(root) {
            let sp = sdir.join("plugins");
            if sp.is_dir() {
                plugin_roots.push(sp);
            }
        }
    }
    let discovery = crate::local_io::plugin_fs::discover_config_and_root_plugins_tolerant(
        Some(&no_cfg),
        &plugin_roots,
    );
    let specs: Vec<PluginSpec> = discovery.plugins.into_iter().map(|(s, _, _)| s).collect();
    if let Ok(chk) = check_plugin_contracts_with_producers(&specs, &[]) {
        for finding in chk.findings {
            let tool_key = finding
                .subject
                .strip_prefix("tool:")
                .unwrap_or(&finding.subject);
            let waived_by_supersedes = finding.kind
                == crate::contracts::ContractFindingKind::DuplicateOwner
                && (tool_owners
                    .get(tool_key)
                    .is_some_and(|owners| owners.len() > 1 && all_collisions_waived(owners))
                    || group_owners
                        .get(&finding.subject)
                        .is_some_and(|owners| owners.len() > 1 && all_collisions_waived(owners)));
            if waived_by_supersedes {
                continue;
            }
            if matches!(
                finding.kind,
                crate::contracts::ContractFindingKind::DuplicateOwner
                    | crate::contracts::ContractFindingKind::InvalidContract
            ) {
                let finding_path = plugins
                    .iter()
                    .find(|p| {
                        p.manifest
                            .as_ref()
                            .and_then(|m| m.name.as_deref())
                            .unwrap_or(&p.dir_name)
                            == finding.plugin
                    })
                    .map(|p| format!("{}/plugin.toml", p.rel_dir))
                    .unwrap_or_else(|| format!("packages/{}/plugin.toml", finding.plugin));
                inc(counts, "undeclared_or_colliding_tools");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G3",
                        severity: HealthSeverity::Error,
                        path: finding_path,
                        line: None,
                        subject: &format!("contract:{}", finding.subject),
                        summary: finding.message,
                        detail: "ContractGraph static check failed.",
                    },
                );
            }
        }
    }

    // Also ensure imp/src/ does not register duplicate host tools.
    let mut host_tools: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for (rel, body) in non_plugin_prod
        .iter()
        .filter(|(r, _)| r.starts_with("imp/src/"))
    {
        for (line_no, tool_name) in extract_registered_tool_names(body) {
            if let Some((prev_rel, prev_line)) = host_tools.get(&tool_name) {
                inc(counts, "undeclared_or_colliding_tools");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G3",
                        severity: HealthSeverity::Error,
                        path: rel.clone(),
                        line: Some(line_no),
                        subject: &format!("dup_host_tool:{tool_name}"),
                        summary: format!(
                            "duplicate host tool `{tool_name}` (also at {prev_rel}:{prev_line})"
                        ),
                        detail: "Host tools in imp/src/ must be unique.",
                    },
                );
            } else {
                host_tools.insert(tool_name, (rel.clone(), line_no));
            }
        }
    }
}

fn prod_code_slice(body: &str) -> &str {
    if let Some(pos) = body.find("\n#[cfg(test)]") {
        &body[..pos]
    } else {
        body
    }
}

fn extract_registered_tool_names(body: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = prod_code_slice(body).lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with("///") {
            continue;
        }
        let mut candidates: Vec<usize> = Vec::new();
        let mut pos = 0;
        while let Some(found) = line[pos..].find("ToolDecl::new(") {
            let after = pos + found + "ToolDecl::new(".len();
            candidates.push(after);
            pos = after;
        }
        pos = 0;
        while let Some(found) = line[pos..].find("Func::tool") {
            let ident_start = pos + found + "Func::tool".len();
            let rest = &line[ident_start..];
            let bytes = rest.as_bytes();
            let mut i = 0;
            // Must be `Func::tool(` or `Func::tool_<ident>(` (avoid e.g. `Func::tooling`).
            if bytes.first().is_some_and(|&b| b == b'_') {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if rest[i..].starts_with("::<") {
                i += 2;
                let mut angle_depth = 0usize;
                while i < bytes.len() {
                    match bytes[i] {
                        b'<' => angle_depth += 1,
                        b'>' => {
                            angle_depth = angle_depth.saturating_sub(1);
                            if angle_depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
            }
            if bytes.get(i) == Some(&b'(') {
                candidates.push(ident_start + i + 1);
            }
            pos = ident_start;
        }

        for after_paren in candidates {
            let mut window = line[after_paren..].to_string();
            let mut look = idx + 1;
            while window.trim().is_empty() && look < lines.len() && look <= idx + 2 {
                let next_trim = lines[look].trim();
                if !next_trim.starts_with("//") {
                    window.push(' ');
                    window.push_str(next_trim);
                }
                look += 1;
            }
            if !window.trim_start().starts_with('"') {
                continue;
            }
            if let Some(first_q) = extract_quoted_strings(&window).into_iter().next() {
                if !first_q.is_empty()
                    && first_q
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    out.push((idx + 1, first_q));
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// G4: Edge/tag ownership and alias ban
// ---------------------------------------------------------------------------

pub(super) fn check_g4_edges_and_tags(
    plugins: &[LoadedPlugin],
    non_plugin_prod: &[(String, String)],
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    let mut edge_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut tag_owners: BTreeMap<String, String> = BTreeMap::new();

    for p in plugins {
        let manifest_path = format!("{}/plugin.toml", p.rel_dir);
        let mut declared_edges: BTreeSet<String> = BTreeSet::new();
        for e in p
            .arch_meta
            .owns_edges
            .iter()
            .chain(p.arch_meta.reads_edges.iter())
        {
            declared_edges.insert(e.clone());
        }
        for g in &p.arch_meta.groups {
            for e in g.owns_edges.iter().chain(g.reads_edges.iter()) {
                declared_edges.insert(e.clone());
            }
        }
        if let Some(m) = &p.manifest {
            for e in &m.isolated_edge_kinds {
                declared_edges.insert(e.clone());
            }
            for g in &m.groups {
                for sk in g.state_reads.iter().chain(g.state_writes.iter()) {
                    if let Some(rest) = sk.strip_prefix("edges?kind=") {
                        declared_edges.insert(rest.to_string());
                    }
                }
            }
        }

        for owned in p
            .arch_meta
            .owns_edges
            .iter()
            .chain(p.arch_meta.groups.iter().flat_map(|g| g.owns_edges.iter()))
        {
            if let Some(prev) = edge_owners.get(owned) {
                inc(counts, "edge_alias_and_unowned_seams");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G4",
                        severity: HealthSeverity::Error,
                        path: manifest_path.clone(),
                        line: None,
                        subject: &format!("dup_edge_owner:{owned}"),
                        summary: format!("duplicate owns_edges `{owned}` (also owned by {prev})"),
                        detail: "Each canonical edge kind may have at most one owns_edges owner.",
                    },
                );
            } else {
                edge_owners.insert(owned.clone(), manifest_path.clone());
            }
        }
        let mut declared_tags: BTreeSet<String> = BTreeSet::new();
        for t in p
            .arch_meta
            .owns_tags
            .iter()
            .chain(p.arch_meta.reads_tags.iter())
        {
            declared_tags.insert(t.clone());
        }
        for g in &p.arch_meta.groups {
            for t in g.owns_tags.iter().chain(g.reads_tags.iter()) {
                declared_tags.insert(t.clone());
            }
        }
        for owned in p
            .arch_meta
            .owns_tags
            .iter()
            .chain(p.arch_meta.groups.iter().flat_map(|g| g.owns_tags.iter()))
        {
            if let Some(prev) = tag_owners.get(owned) {
                inc(counts, "edge_alias_and_unowned_seams");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G4",
                        severity: HealthSeverity::Error,
                        path: manifest_path.clone(),
                        line: None,
                        subject: &format!("dup_tag_owner:{owned}"),
                        summary: format!("duplicate owns_tags `{owned}` (also owned by {prev})"),
                        detail: "Each canonical tag prefix may have at most one owns_tags owner.",
                    },
                );
            } else {
                tag_owners.insert(owned.clone(), manifest_path.clone());
            }
        }

        // Banned edge aliases and undeclared shared edge literals in plugin prod .rs.
        let mut seen_undeclared_edges: BTreeSet<String> = BTreeSet::new();
        for (rel, raw_body) in &p.prod_rs {
            if rel == "packages/services/src/contracts/arch.rs" {
                continue;
            }
            let body = prod_code_slice(raw_body);
            for (alias, canonical) in BANNED_EDGE_ALIASES {
                let needle = format!("\"{alias}\"");
                if let Some(line_no) = find_line_of(body, &needle) {
                    inc(counts, "edge_alias_and_unowned_seams");
                    push_violation(
                        violations,
                        ViolationInput {
                            gate_id: "G4",
                            severity: HealthSeverity::Error,
                            path: rel.clone(),
                            line: Some(line_no),
                            subject: &format!("edge_alias:{alias}"),
                            summary: format!(
                                "edge alias `{alias}` used instead of canonical `{canonical}`"
                            ),
                            detail: "Replace alias edge kind with canonical edge name.",
                        },
                    );
                }
            }
            if p.dir_name == "store" || p.dir_name == "tasks" {
                continue;
            }
            for tag_pref in CANONICAL_SHARED_TAGS {
                let tag_pat = format!("\"{tag_pref}");
                if !declared_tags.is_empty()
                    && !declared_tags.contains(*tag_pref)
                    && find_line_of(body, &tag_pat).is_some()
                {
                    let _ = tag_pref;
                }
            }
            for edge in CANONICAL_SHARED_EDGES {
                if declared_edges.contains(*edge) || seen_undeclared_edges.contains(*edge) {
                    continue;
                }
                let needle = format!("\"{edge}\"");
                if let Some(line_no) = find_line_of(body, &needle) {
                    seen_undeclared_edges.insert((*edge).to_string());
                    inc(counts, "edge_alias_and_unowned_seams");
                    push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G4",
                        severity: HealthSeverity::Warning,
                        path: rel.clone(),
                        line: Some(line_no),
                        subject: &format!("undeclared_edge:{edge}"),
                        summary: format!(
                            "shared edge `{edge}` used without owns_edges/reads_edges/isolated_edge_kinds in {manifest_path}"
                        ),
                        detail: "Declare shared edge ownership or read intent in plugin.toml.",
                    },
                );
                }
            }
        }
    }

    // Check clients/web/src for banned edge aliases too.
    for (rel, body) in non_plugin_prod
        .iter()
        .filter(|(r, _)| r.starts_with("clients/web/src/"))
    {
        for (alias, canonical) in BANNED_EDGE_ALIASES {
            let needle = format!("\"{alias}\"");
            if let Some(line_no) = find_line_of(body, &needle) {
                inc(counts, "edge_alias_and_unowned_seams");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G4",
                        severity: HealthSeverity::Error,
                        path: rel.clone(),
                        line: Some(line_no),
                        subject: &format!("edge_alias:{alias}"),
                        summary: format!(
                            "edge alias `{alias}` used in UI instead of canonical `{canonical}`"
                        ),
                        detail: "Replace alias edge kind with canonical edge name.",
                    },
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// G5/G6: Private state:* confinement, x-section, & config section confinement
// ---------------------------------------------------------------------------

pub(super) fn check_g5_g6_isolation_and_schemas(
    root: &Path,
    plugins: &[LoadedPlugin],
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    let mut plugin_names: BTreeSet<String> = BTreeSet::new();
    let mut section_owners: BTreeMap<String, String> = BTreeMap::new();

    for p in plugins {
        let manifest_path = format!("{}/plugin.toml", p.rel_dir);
        let pname = p
            .manifest
            .as_ref()
            .and_then(|m| m.name.as_deref())
            .unwrap_or(&p.dir_name)
            .to_string();
        plugin_names.insert(pname.clone());
        if !p.rel_dir.starts_with("state/") && p.rel_dir != "agent" {
            plugin_names.insert(p.dir_name.clone());
        }

        if let Some(raw) = &p.raw_toml {
            if let Some(cs) = raw.get("config_schema") {
                if let Some(xs) = cs.get("x-section").and_then(|v| v.as_str()) {
                    section_owners.insert(xs.to_string(), pname.clone());
                } else if cs.get("x-sections").is_none() {
                    inc(counts, "missing_config_x_sections");
                    push_violation(
                        violations,
                        ViolationInput {
                            gate_id: "G6",
                            severity: HealthSeverity::Warning,
                            path: manifest_path.clone(),
                            line: find_line_in_file(root, &manifest_path, "[config_schema]"),
                            subject: "missing_x_section:top",
                            summary: format!(
                                "top-level [config_schema] in {manifest_path} missing `x-section`"
                            ),
                            detail: "Declare `\"x-section\" = \"<section>\"` on config_schema.",
                        },
                    );
                }
                if let Some(arr) = cs.get("x-sections").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(xs) = item.get("x-section").and_then(|v| v.as_str()) {
                            section_owners.insert(xs.to_string(), pname.clone());
                        }
                    }
                }
            }
            if let Some(groups) = raw.get("groups").and_then(|v| v.as_array()) {
                for (idx, g) in groups.iter().enumerate() {
                    let gname = g.get("name").and_then(|v| v.as_str()).unwrap_or("unknown");
                    if let Some(cs) = g.get("config_schema") {
                        if let Some(xs) = cs.get("x-section").and_then(|v| v.as_str()) {
                            section_owners.insert(xs.to_string(), pname.clone());
                        } else if cs.get("x-sections").is_none() {
                            inc(counts, "missing_config_x_sections");
                            push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G6",
                        severity: HealthSeverity::Warning,
                        path: manifest_path.clone(),
                        line: find_line_in_file(root, &manifest_path, &format!("name = \"{gname}\"")),
                        subject: &format!("missing_x_section:group:{gname}:{idx}"),
                        summary: format!(
                                    "group `{gname}` config_schema in {manifest_path} missing `x-section`"
                                ),
                        detail: "Declare `\"x-section\"` on [[groups]].config_schema.",
                    },
                );
                        }
                        if let Some(arr) = cs.get("x-sections").and_then(|v| v.as_array()) {
                            for item in arr {
                                if let Some(xs) = item.get("x-section").and_then(|v| v.as_str()) {
                                    section_owners.insert(xs.to_string(), pname.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for p in plugins {
        let own_name = p
            .manifest
            .as_ref()
            .and_then(|m| m.name.as_deref())
            .unwrap_or(&p.dir_name);
        for (rel, body) in &p.prod_rs {
            for (idx, line) in prod_code_slice(body).lines().enumerate() {
                let line_no = idx + 1;
                if line.trim_start().starts_with("//") {
                    continue;
                }
                let maybe_state = line.contains("\"state:");
                let maybe_cfg = line.contains("try_load_config_section")
                    || line.contains("config_section")
                    || line_has_config_root_get(line);
                if !maybe_state && !maybe_cfg {
                    continue;
                }
                for q in extract_quoted_strings(line) {
                    if maybe_state {
                        if let Some(rest) = q.strip_prefix("state:") {
                            let mut parts = rest.splitn(3, ':');
                            let _scope = parts.next();
                            if let Some(tail) = parts.next() {
                                let target = tail.split('.').next().unwrap_or("");
                                if !target.is_empty()
                                    && target != own_name
                                    && target != p.dir_name
                                    && plugin_names.contains(target)
                                {
                                    inc(counts, "cross_plugin_state_or_config_peeks");
                                    push_violation(
                                        violations,
                                        ViolationInput {
                                            gate_id: "G5",
                                            severity: HealthSeverity::Error,
                                            path: rel.clone(),
                                            line: Some(line_no),
                                            subject: &format!("cross_state:{q}"),
                                            summary: format!(
                                                "plugin `{own_name}` peeks foreign state key `{q}`"
                                            ),
                                            detail: "Private state:<scope>:<plugin>.* keys may only be read/written by their owning plugin.",
                                        },
                                    );
                                }
                            }
                        }
                    }
                    if maybe_cfg {
                        let candidate = q.trim_start_matches("plugins.");
                        if let Some(owner) = section_owners
                            .get(&q)
                            .or_else(|| section_owners.get(candidate))
                        {
                            if owner != own_name && owner != &p.dir_name {
                                inc(counts, "cross_plugin_state_or_config_peeks");
                                push_violation(
                                    violations,
                                    ViolationInput {
                                        gate_id: "G6",
                                        severity: HealthSeverity::Error,
                                        path: rel.clone(),
                                        line: Some(line_no),
                                        subject: &format!("cross_cfg:{q}"),
                                        summary: format!(
                                            "plugin `{own_name}` peeks config section `{q}` owned by `{owner}`"
                                        ),
                                        detail: "Config sections belong exclusively to the declaring plugin.",
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn line_has_config_root_get(line: &str) -> bool {
    for pat in [
        "root.get(\"",
        "cfg.get(\"",
        "cfg_root.get(\"",
        "config.get(\"",
        "cfg_json.get(\"",
    ] {
        let mut pos = 0;
        while let Some(idx) = line[pos..].find(pat) {
            let abs = pos + idx;
            let boundary_ok = abs == 0
                || !line.as_bytes()[abs - 1].is_ascii_alphanumeric()
                    && line.as_bytes()[abs - 1] != b'_';
            if boundary_ok {
                return true;
            }
            pos = abs + pat.len();
        }
    }
    false
}

fn find_line_in_file(root: &Path, rel: &str, needle: &str) -> Option<usize> {
    fs::read_to_string(root.join(rel))
        .ok()
        .and_then(|raw| find_line_of(&raw, needle))
}

// ---------------------------------------------------------------------------
// G7: ORM table declaration, no hardcoded clients/web/src/ allowlists, unused owned tables
// ---------------------------------------------------------------------------

pub(super) fn check_g7_orm_tables(
    root: &Path,
    plugins: &[LoadedPlugin],
    non_plugin_prod: &[(String, String)],
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    let mut owned_tables: BTreeMap<String, String> = BTreeMap::new();
    let mut declared_readers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut has_table_exports: BTreeSet<String> = BTreeSet::new();

    for p in plugins {
        let Some(m) = &p.manifest else {
            continue;
        };
        let pname = m.name.as_deref().unwrap_or(&p.dir_name).to_string();
        let manifest_path = format!("{}/plugin.toml", p.rel_dir);
        for t in &m.tables {
            match t {
                impromptu_core::plugin::manifest::TableItem::Decl(d) => {
                    if let Some(prev) = owned_tables.get(&d.name) {
                        inc(counts, "undeclared_orm_tables");
                        push_violation(
                            violations,
                            ViolationInput {
                                gate_id: "G7",
                                severity: HealthSeverity::Error,
                                path: manifest_path.clone(),
                                line: None,
                                subject: &format!("dup_table:{}", d.name),
                                summary: format!(
                                    "duplicate [[tables]] owner for `{}` (also in {prev})",
                                    d.name
                                ),
                                detail: "Each ORM table must have exactly one owning plugin.",
                            },
                        );
                    } else {
                        owned_tables.insert(d.name.clone(), pname.clone());
                    }
                }
                impromptu_core::plugin::manifest::TableItem::Access(a) => {
                    declared_readers
                        .entry(a.name.clone())
                        .or_default()
                        .insert(pname.clone());
                }
            }
        }
        for rt in m
            .capabilities
            .read_tables
            .iter()
            .chain(m.capabilities.write_tables.iter())
        {
            declared_readers
                .entry(rt.clone())
                .or_default()
                .insert(pname.clone());
        }
        if !m.commands.is_empty() || !m.tools.is_empty() || !m.widgets.is_empty() {
            has_table_exports.insert(pname);
        }
    }

    // Scan production `store_table! { ... table: "<name>", ... }` and `TableSchema { ... name: "<name>", ... }`
    // definitions and verify every table is owned by a `[[tables]]` TableItem::Decl in its owning plugin.
    for p in plugins {
        let own_name = p
            .manifest
            .as_ref()
            .and_then(|m| m.name.as_deref())
            .unwrap_or(&p.dir_name);
        for (rel, body) in &p.prod_rs {
            if rel.starts_with("state/store/src/") {
                continue;
            }
            for (line_no, table_name) in extract_orm_table_defs(body) {
                match owned_tables.get(&table_name) {
                    None => {
                        inc(counts, "undeclared_orm_tables");
                        push_violation(
                            violations,
                            ViolationInput {
                                gate_id: "G7",
                                severity: HealthSeverity::Error,
                                path: rel.clone(),
                                line: Some(line_no),
                                subject: &format!("undeclared_orm_table:{table_name}"),
                                summary: format!(
                                    "ORM table `{table_name}` defined in source has no owning [[tables]] declaration in any plugin.toml"
                                ),
                                detail: "Declare `[[tables]] name = \"<table_name>\"` in the owning plugin.toml.",
                            },
                        );
                    }
                    Some(owner) if owner != own_name && owner != &p.dir_name => {
                        inc(counts, "undeclared_orm_tables");
                        push_violation(
                            violations,
                            ViolationInput {
                                gate_id: "G7",
                                severity: HealthSeverity::Error,
                                path: rel.clone(),
                                line: Some(line_no),
                                subject: &format!("wrong_owner_orm_table:{table_name}"),
                                summary: format!(
                                    "ORM table `{table_name}` defined in `{own_name}` is declared as owned by `{owner}`"
                                ),
                                detail: "Define each ORM table inside the plugin that owns its [[tables]] declaration.",
                            },
                        );
                    }
                    Some(_) => {}
                }
            }
        }
    }
    for (rel, body) in non_plugin_prod {
        for (line_no, table_name) in extract_orm_table_defs(body) {
            if !owned_tables.contains_key(&table_name) {
                inc(counts, "undeclared_orm_tables");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G7",
                        severity: HealthSeverity::Error,
                        path: rel.clone(),
                        line: Some(line_no),
                        subject: &format!("undeclared_orm_table:{table_name}"),
                        summary: format!(
                            "ORM table `{table_name}` defined outside plugins has no owning [[tables]] declaration in any plugin.toml"
                        ),
                        detail: "Move the table definition into its owning plugin or declare it in plugin.toml [[tables]].",
                    },
                );
            }
        }
    }

    // Check clients/web/src for hardcoded plugin table allowlists (functions matching >= 2 plugin tables
    // or naming `is_*_table(table: &str)` without taking an `err` parameter).
    for (rel, body) in non_plugin_prod
        .iter()
        .filter(|(r, _)| r.starts_with("clients/web/src/"))
    {
        let lines: Vec<&str> = body.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.contains("fn is_")
                && trimmed.contains("_table(")
                && !trimmed.contains("err:")
            {
                let block: String = lines[idx..lines.len().min(idx + 12)].join("\n");
                let hits = owned_tables
                    .keys()
                    .filter(|t| block.contains(&format!("\"{t}\"")))
                    .count();
                if hits >= 2 || trimmed.contains("sibling") || trimmed.contains("builtin") {
                    inc(counts, "undeclared_orm_tables");
                    push_violation(
                        violations,
                        ViolationInput {
                            gate_id: "G7",
                            severity: HealthSeverity::Warning,
                            path: rel.clone(),
                            line: Some(idx + 1),
                            subject: &format!("ui_table_allowlist:{trimmed}"),
                            summary: format!("hardcoded table allowlist helper in UI: `{trimmed}`"),
                            detail: "Drive table visibility from plugin.toml [[tables]] / RPC contracts instead of UI allowlists.",
                        },
                    );
                }
            }
        }
    }

    // Check owned tables in plugins/* for zero external readers & zero runtime reads in code
    // using a single pass over quoted table literals instead of scanning all files per table.
    let owned_set: std::collections::HashSet<&str> =
        owned_tables.keys().map(String::as_str).collect();
    let mut table_ext_hits: BTreeMap<&str, usize> = BTreeMap::new();
    let mut table_owner_hits: BTreeMap<&str, usize> = BTreeMap::new();

    for (rel, body) in plugins.iter().flat_map(|p| p.prod_rs.iter()).chain(
        non_plugin_prod
            .iter()
            .filter(|(r, _)| r.starts_with("clients/web/src/") || r.starts_with("imp/src/")),
    ) {
        for q in extract_quoted_strings(body) {
            if let Some(&tbl) = owned_set.get(q.as_str()) {
                if let Some(owner) = owned_tables.get(tbl) {
                    let is_owner_file = plugins.iter().any(|p| {
                        p.manifest
                            .as_ref()
                            .and_then(|m| m.name.as_deref())
                            .unwrap_or(&p.dir_name)
                            == owner
                            && rel.starts_with(&format!("{}/", p.rel_dir))
                    });
                    if is_owner_file {
                        *table_owner_hits.entry(tbl).or_default() += 1;
                    } else {
                        *table_ext_hits.entry(tbl).or_default() += 1;
                    }
                }
            }
        }
    }

    for (table, owner) in &owned_tables {
        let ext_readers = declared_readers
            .get(table)
            .map(|s| s.iter().filter(|r| *r != owner).count())
            .unwrap_or(0);
        let ext_code_hits = table_ext_hits.get(table.as_str()).copied().unwrap_or(0);
        let owner_code_hits = table_owner_hits.get(table.as_str()).copied().unwrap_or(0);
        if ext_readers == 0 && ext_code_hits == 0 && owner_code_hits <= 1 {
            let _ = &has_table_exports;
            if let Some(p) = plugins.iter().find(|p| {
                p.manifest
                    .as_ref()
                    .and_then(|m| m.name.as_deref())
                    .unwrap_or(&p.dir_name)
                    == *owner
            }) {
                let mpath = format!("{}/plugin.toml", p.rel_dir);
                let line = find_line_in_file(root, &mpath, &format!("\"{table}\""));
                inc(counts, "undeclared_orm_tables");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G7",
                        severity: HealthSeverity::Warning,
                        path: mpath,
                        line,
                        subject: &format!("unused_table:{table}"),
                        summary: format!("owned table `{table}` in `{owner}` has 0 external readers or consumers"),
                        detail: "Remove unused owned [[tables]] declarations or expose/consume them cleanly.",
                    },
                );
            }
        }
    }
}

fn extract_orm_table_defs(body: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = prod_code_slice(body).lines().collect();
    let mut idx = 0usize;
    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with("///") {
            idx += 1;
            continue;
        }
        let field_key = if line.contains("store_table!") {
            Some("table:")
        } else if line.contains("TableSchema {") && !line.contains("$table") {
            Some("name:")
        } else {
            None
        };
        if let Some(key) = field_key {
            let def_line = idx + 1;
            let end = (idx + 25).min(lines.len());
            let mut look = idx;
            while look < end {
                let ltrim = lines[look].trim_start();
                if !ltrim.starts_with("//") && ltrim.contains(key) {
                    if let Some(after) = ltrim.split_once(key).map(|(_, r)| r) {
                        if let Some(q) = extract_quoted_strings(after).into_iter().next() {
                            if !q.is_empty()
                                && q.chars()
                                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                            {
                                out.push((def_line, q));
                                break;
                            }
                        }
                    }
                }
                if look > idx && ltrim.starts_with('}') {
                    break;
                }
                look += 1;
            }
        }
        idx += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// G8: UI manifest schema canonicalization
// ---------------------------------------------------------------------------

fn push_g8_error(
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
    finding: super::super::arch_pages::PageGateFinding,
) {
    inc(counts, "ui_manifest_drift");
    push_violation(
        violations,
        ViolationInput {
            gate_id: "G8",
            severity: HealthSeverity::Error,
            path: finding.path,
            line: finding.line,
            subject: &finding.subject,
            summary: finding.summary,
            detail: finding.detail,
        },
    );
}

pub(super) fn check_g8_ui_manifests(
    root: &Path,
    plugins: &[LoadedPlugin],
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    use super::super::arch_pages::{
        parse_ui_pages_from_ui_table_with_role, scan_ui_shell_page_isolation,
        toml_declares_ui_shell, MvpPageMode, MvpPluginPageDecl, PageGateFinding,
        UiPageOwnerRole, SETTINGS_PAGE_ID,
    };

    let mut block_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut sibling_prefixes: BTreeSet<String> = BTreeSet::new();
    let mut sibling_widgets: BTreeSet<String> = BTreeSet::new();
    let mut sibling_views: BTreeSet<String> = BTreeSet::new();
    let mut ui_shells: Vec<(String, String)> = Vec::new();
    let mut all_pages: Vec<(String, MvpPluginPageDecl)> = Vec::new();
    let mut chrome_entries: Vec<(String, String, Option<String>, bool)> = Vec::new();

    for p in plugins {
        let is_oss = p.layer == "oss";
        let mpath = format!("{}/plugin.toml", p.rel_dir);
        let ui_sec = p.arch_meta.ui.as_ref().and_then(|v| v.as_table());
        if p.arch_meta.ui.is_some() && ui_sec.is_none() {
            inc(counts, "ui_manifest_drift");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G8",
                    severity: HealthSeverity::Error,
                    path: mpath.clone(),
                    line: None,
                    subject: "invalid_ui_section",
                    summary: format!("[ui] in {mpath} must be a TOML table"),
                    detail: "Declare `[ui]` as a TOML table with canonical `[[ui.blocks]]` entries.",
                },
            );
        } else if is_oss && p.has_ui_dir && ui_sec.is_none() {
            inc(counts, "ui_manifest_drift");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G8",
                    severity: HealthSeverity::Error,
                    path: mpath.clone(),
                    line: Some(1),
                    subject: "missing_ui_section",
                    summary: format!("{}/ui/ exists without [ui] section in {mpath}", p.rel_dir),
                    detail: "Declare `[ui]` assets/views in plugin.toml whenever packages/<p>/ui/ exists.",
                },
            );
        }
        if let Some(tbl) = ui_sec {
            let plugin_name = p
                .manifest
                .as_ref()
                .and_then(|m| m.name.as_deref())
                .unwrap_or(&p.dir_name);
            let ring = if p.arch_meta.distribution.as_deref() == Some("external-only") {
                crate::blocks::TrustRing::Ring2
            } else if is_oss {
                crate::blocks::TrustRing::Ring1a
            } else {
                crate::blocks::TrustRing::Ring1b
            };
            let role = UiPageOwnerRole::from_ui_shell(
                ring.is_first_party_plugin()
                    && p.raw_toml.as_ref().is_some_and(toml_declares_ui_shell),
            );
            if role.is_ui_shell() {
                ui_shells.push((p.rel_dir.clone(), plugin_name.to_string()));
            }
            let mut own_blocks: BTreeSet<String> = BTreeSet::new();
            let mut blocks_parsed = false;
            match impromptu_ui_manifest::blocks::parse_ui_blocks_from_ui_table_with_role(
                plugin_name,
                tbl,
                ring,
                role,
            ) {
                Ok(decls) => {
                    blocks_parsed = true;
                    for decl in decls {
                        own_blocks.insert(decl.kind.clone());
                        if !role.is_ui_shell() {
                            sibling_widgets.insert(decl.kind.clone());
                        }
                        if let Some(prev) = block_owners.get(&decl.kind) {
                            inc(counts, "ui_manifest_drift");
                            push_violation(
                                violations,
                                ViolationInput {
                                    gate_id: "G8",
                                    severity: HealthSeverity::Error,
                                    path: mpath.clone(),
                                    line: None,
                                    subject: &format!("dup_ui_block:{}", decl.kind),
                                    summary: format!(
                                        "duplicate [[ui.blocks]] kind `{}` in {mpath} (also declared in {prev})",
                                        decl.kind
                                    ),
                                    detail: "Each [[ui.blocks]] kind must be owned by a single plugin manifest.",
                                },
                            );
                        } else {
                            block_owners.insert(decl.kind, mpath.clone());
                        }
                    }
                }
                Err(errs) => {
                    for err in errs {
                        let subject = if err.code == "legacy_ui_widgets" {
                            "legacy_ui_key:widgets".to_string()
                        } else {
                            format!("ui_block:{}:{}", err.code, err.path)
                        };
                        let detail = if err.code == "legacy_ui_widgets" {
                            "Migrate legacy [ui].widgets / [[ui.widgets]] to canonical [[ui.blocks]] (specs/blocks.md §7.1)."
                        } else {
                            "Fix [[ui.blocks]] declaration to satisfy specs/blocks.md §§3.2, 6.1, and 7.1."
                        };
                        inc(counts, "ui_manifest_drift");
                        push_violation(
                            violations,
                            ViolationInput {
                                gate_id: "G8",
                                severity: HealthSeverity::Error,
                                path: mpath.clone(),
                                line: None,
                                subject: &subject,
                                summary: format!("{mpath}: {err}"),
                                detail,
                            },
                        );
                    }
                }
            }

            let (pages, page_findings) =
                parse_ui_pages_from_ui_table_with_role(plugin_name, &p.dir_name, &mpath, role, tbl);
            for finding in page_findings {
                push_g8_error(counts, violations, finding);
            }
            let ui_entry = tbl.get("entry").and_then(toml::Value::as_str);
            let plugin_dir = root.join(&p.rel_dir);
            for page in pages {
                if role.is_ui_shell() && page.id != SETTINGS_PAGE_ID && page.id != "drafts" {
                    push_g8_error(
                        counts,
                        violations,
                        PageGateFinding {
                            path: mpath.clone(),
                            line: None,
                            subject: format!("wb_extra_page:{}", page.id),
                            summary: format!(
                                "[[ui.pages]] `{}` in {mpath}: ui_shell provider may only own `settings` and `drafts`",
                                page.id
                            ),
                            detail: "Declare non-shell pages in the owning plugin's plugin.toml.",
                        },
                    );
                }
                match page.mode {
                    MvpPageMode::Module => {
                        if ui_entry != Some("ui/dist/index.js") {
                            push_g8_error(
                                counts,
                                violations,
                                PageGateFinding {
                                    path: mpath.clone(),
                                    line: None,
                                    subject: format!("ui_page_entry:{}", page.id),
                                    summary: format!(
                                        "[[ui.pages]] `{}` in {mpath} uses mode = \"module\" without `[ui].entry = \"ui/dist/index.js\"`",
                                        page.id
                                    ),
                                    detail: "Set `[ui].entry = \"ui/dist/index.js\"` for mode = \"module\" pages, or switch to mode = \"frame\".",
                                },
                            );
                        } else if !plugin_dir.join("ui/dist/index.js").is_file() {
                            push_g8_error(
                                counts,
                                violations,
                                PageGateFinding {
                                    path: mpath.clone(),
                                    line: None,
                                    subject: format!("ui_page_missing_entry:{}", page.id),
                                    summary: format!(
                                        "[[ui.pages]] `{}` in {mpath} requires missing `{}/ui/dist/index.js`",
                                        page.id, p.rel_dir
                                    ),
                                    detail: "Build the plugin UI bundle so `ui/dist/index.js` exists in the plugin asset tree.",
                                },
                            );
                        }
                        if blocks_parsed {
                            for (field, kind) in [
                                ("widget", page.widget.as_deref()),
                                ("detail_widget", page.detail_widget.as_deref()),
                                ("nav_widget", page.nav_widget.as_deref()),
                            ] {
                                if let Some(k) = kind {
                                    if !own_blocks.contains(k) {
                                        push_g8_error(
                                            counts,
                                            violations,
                                            PageGateFinding {
                                                path: mpath.clone(),
                                                line: None,
                                                subject: format!("ui_page_undeclared_block:{}:{k}", page.id),
                                                summary: format!(
                                                    "[[ui.pages]] `{}` {field} `{k}` in {mpath} is not declared in [[ui.blocks]]",
                                                    page.id
                                                ),
                                                detail: "Declare every page widget, detail_widget, and nav_widget in the same plugin's [[ui.blocks]].",
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                    MvpPageMode::Frame => {
                        for (field, rel_entry) in [
                            ("frame_entry", page.frame_entry.as_deref()),
                            ("detail_frame_entry", page.detail_frame_entry.as_deref()),
                        ] {
                            if let Some(fe) = rel_entry {
                                if !plugin_dir.join(fe).is_file() {
                                    push_g8_error(
                                        counts,
                                        violations,
                                        PageGateFinding {
                                            path: mpath.clone(),
                                            line: None,
                                            subject: format!("ui_page_missing_frame:{}:{field}", page.id),
                                            summary: format!(
                                                "[[ui.pages]] `{}` {field} `{fe}` in {mpath} is missing on disk",
                                                page.id
                                            ),
                                            detail: "Compile the frame module so the confined `ui/dist/<rel>.{js,mjs}` file exists.",
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
                for aux in &page.aux_views {
                    if !ring.is_first_party_plugin()
                        && aux.paradigm
                            == crate::contracts::arch_pages::MvpPageAuxParadigm::ImpModuleV1
                    {
                        push_g8_error(
                            counts,
                            violations,
                            PageGateFinding {
                                path: mpath.clone(),
                                line: None,
                                subject: format!("ui_page_aux_ring:{}:{}", page.id, aux.id),
                                summary: format!(
                                    "[[ui.pages]] `{}` aux_views `{}` in {mpath} uses imp.module@1 outside Ring 1",
                                    page.id, aux.id
                                ),
                                detail: "Non-first-party aux_views must use declarative imp.view@1 or imp.doc@1 with a confined spec_ref.",
                            },
                        );
                    }
                    if blocks_parsed {
                        if let Some(ref bk) = aux.block {
                            if !own_blocks.contains(bk) {
                                push_g8_error(
                                    counts,
                                    violations,
                                    PageGateFinding {
                                        path: mpath.clone(),
                                        line: None,
                                        subject: format!(
                                            "ui_page_aux_undeclared_block:{}:{}:{bk}",
                                            page.id, aux.id
                                        ),
                                        summary: format!(
                                            "[[ui.pages]] `{}` aux_views `{}` block `{bk}` in {mpath} is not declared in [[ui.blocks]]",
                                            page.id, aux.id
                                        ),
                                        detail: "Declare every aux_views block in the owning plugin's [[ui.blocks]].",
                                    },
                                );
                            }
                        }
                    }
                    if let Some(ref sr) = aux.spec_ref {
                        if !plugin_dir.join(sr).is_file() {
                            push_g8_error(
                                counts,
                                violations,
                                PageGateFinding {
                                    path: mpath.clone(),
                                    line: None,
                                    subject: format!(
                                        "ui_page_aux_missing_spec:{}:{}:{sr}",
                                        page.id, aux.id
                                    ),
                                    summary: format!(
                                        "[[ui.pages]] `{}` aux_views `{}` spec_ref `{sr}` in {mpath} is missing on disk",
                                        page.id, aux.id
                                    ),
                                    detail: "Commit the confined declarative .json spec referenced by aux_views.spec_ref.",
                                },
                            );
                        }
                    }
                }
                if !role.is_ui_shell() {
                    // Derive sibling command/widget prefixes from module-mode peer page plugins
                    // (frame-mode peer pages enforce `sibling_widgets` + `sibling_views`).
                    if page.mode == MvpPageMode::Module {
                        sibling_prefixes.insert(crate::blocks::plugin_block_prefix(plugin_name));
                    }
                    sibling_views.insert(page.id.clone());
                    for alias in &page.aliases {
                        sibling_views.insert(alias.id.clone());
                    }
                }
                all_pages.push((mpath.clone(), page));
            }

            for legacy in ["stylesheets", "omnibox_providers", "route"] {
                if tbl.contains_key(legacy) {
                    inc(counts, "ui_manifest_drift");
                    push_violation(
                        violations,
                        ViolationInput {
                            gate_id: "G8",
                            severity: HealthSeverity::Error,
                            path: mpath.clone(),
                            line: None,
                            subject: &format!("legacy_ui_key:{legacy}"),
                            summary: format!("[ui] in {mpath} uses legacy key `{legacy}`"),
                            detail:
                                "Migrate legacy [ui] alias keys to canonical `[ui].styles` / `[[ui.pages]]`.",
                        },
                    );
                }
            }
            if let Some(layouts) = tbl.get("layouts").and_then(|v| v.as_array()) {
                for l in layouts {
                    if let Some(req) = l.get("requires_plugin").and_then(|v| v.as_str()) {
                        if req != p.dir_name && req != plugin_name {
                            let lid = l.get("id").and_then(|v| v.as_str()).unwrap_or("layout");
                            inc(counts, "ui_manifest_drift");
                            push_violation(
                                violations,
                                ViolationInput {
                                    gate_id: "G8",
                                    severity: HealthSeverity::Error,
                                    path: mpath.clone(),
                                    line: None,
                                    subject: &format!("sibling_layout:{lid}:{req}"),
                                    summary: format!(
                                        "[ui.layouts] `{lid}` in {mpath} hardcodes sibling plugin `requires_plugin = \"{req}\"`"
                                    ),
                                    detail: "Each plugin must own its own [[ui.pages]]/[[ui.layouts]] rather than hardcoding sibling views.",
                                },
                            );
                        }
                    }
                }
            }
            if let Some(chrome) = tbl.get("chrome").and_then(|v| v.as_array()) {
                for c in chrome {
                    let cid = c.get("id").and_then(|v| v.as_str()).unwrap_or("chrome");
                    let cmd = c.get("command").and_then(|v| v.as_str()).map(str::to_string);
                    let has_view = c.get("view").is_some();
                    chrome_entries.push((mpath.clone(), cid.to_string(), cmd, has_view));
                }
            }
        }
    }

    // Global 3-pass uniqueness across OSS and downstream stack plugins (primary ID, alias ID, slash).
    let mut id_owners: BTreeMap<String, String> = BTreeMap::new();
    for (mpath, page) in &all_pages {
        if let Some(prev) = id_owners.get(&page.id) {
            push_g8_error(
                counts,
                violations,
                PageGateFinding {
                    path: mpath.clone(),
                    line: None,
                    subject: format!("dup_ui_page:{}", page.id),
                    summary: format!(
                        "duplicate [[ui.pages]] id `{}` in {mpath} (also declared in {prev})",
                        page.id
                    ),
                    detail: "Each [[ui.pages]] id must be globally unique across workspace and stack plugins.",
                },
            );
        } else {
            id_owners.insert(page.id.clone(), mpath.clone());
        }
    }
    for (mpath, page) in &all_pages {
        for alias in &page.aliases {
            if let Some(prev) = id_owners.get(&alias.id) {
                push_g8_error(
                    counts,
                    violations,
                    PageGateFinding {
                        path: mpath.clone(),
                        line: None,
                        subject: format!("dup_ui_page_alias:{}", alias.id),
                        summary: format!(
                            "duplicate [[ui.pages]] alias id `{}` on page `{}` in {mpath} (collides with {prev})",
                            alias.id, page.id
                        ),
                        detail: "Each [[ui.pages.aliases]] id must not collide with any page or alias id.",
                    },
                );
            } else {
                id_owners.insert(alias.id.clone(), mpath.clone());
            }
        }
    }
    let mut slash_owners: BTreeMap<String, String> = BTreeMap::new();
    for (mpath, page) in &all_pages {
        if let Some(sl) = &page.slash {
            if let Some(prev) = slash_owners.get(sl) {
                push_g8_error(
                    counts,
                    violations,
                    PageGateFinding {
                        path: mpath.clone(),
                        line: None,
                        subject: format!("dup_ui_page_slash:{sl}"),
                        summary: format!(
                            "duplicate [[ui.pages]] slash `/{sl}` on page `{}` in {mpath} (also declared in {prev})",
                            page.id
                        ),
                        detail: "Each [[ui.pages]] slash trigger must be unique across plugins (or set `slash = \"\"`).",
                    },
                );
            } else {
                slash_owners.insert(sl.clone(), mpath.clone());
            }
        }
    }
    for (mpath, page) in &all_pages {
        for alias in &page.aliases {
            if let Some(sl) = &alias.slash {
                if let Some(prev) = slash_owners.get(sl) {
                    push_g8_error(
                        counts,
                        violations,
                        PageGateFinding {
                            path: mpath.clone(),
                            line: None,
                            subject: format!("dup_ui_page_slash:{sl}"),
                            summary: format!(
                                "duplicate [[ui.pages]] slash `/{sl}` on alias `{}` in {mpath} (also declared in {prev})",
                                alias.id
                            ),
                            detail: "Each [[ui.pages.aliases]] slash trigger must be unique across plugins.",
                        },
                    );
                } else {
                    slash_owners.insert(sl.clone(), mpath.clone());
                }
            }
        }
    }
    let shell_view_prefixes: Vec<String> = ui_shells
        .iter()
        .map(|(_, name)| format!("{}.view.", crate::blocks::plugin_block_prefix(name)))
        .collect();
    for (mpath, cid, cmd, has_view) in chrome_entries {
        let is_view_cmd = cmd
            .as_deref()
            .is_some_and(|c| shell_view_prefixes.iter().any(|pfx| c.starts_with(pfx)));
        if has_view || is_view_cmd || id_owners.contains_key(&cid) {
            push_g8_error(
                counts,
                violations,
                PageGateFinding {
                    path: mpath.clone(),
                    line: None,
                    subject: format!("dup_ui_chrome_page:{cid}"),
                    summary: format!(
                        "[[ui.chrome]] `{cid}` in {mpath} duplicates a page view entry"
                    ),
                    detail: "Remove page-duplicating [[ui.chrome]] entries; [[ui.pages]] generates nav slots and routes.",
                },
            );
        }
    }
    for (shell_rel_dir, shell_name) in &ui_shells {
        for finding in scan_ui_shell_page_isolation(
            root,
            shell_rel_dir,
            shell_name,
            &sibling_prefixes,
            &sibling_widgets,
            &sibling_views,
        ) {
            push_g8_error(counts, violations, finding);
        }
    }
    let sc_paths: Vec<String> = plugins.iter().map(|p| format!("{}/plugin.toml", p.rel_dir)).collect();
    let sc_inputs: Vec<_> = plugins
        .iter()
        .zip(&sc_paths)
        .filter_map(|(p, mp)| {
            let tbl = p.arch_meta.ui.as_ref()?.as_table()?;
            let name = p.manifest.as_ref().and_then(|m| m.name.as_deref()).unwrap_or(&p.dir_name);
            let fp = p.arch_meta.distribution.as_deref() != Some("external-only");
            let ui_shell = fp && p.raw_toml.as_ref().is_some_and(toml_declares_ui_shell);
            Some(crate::shortcuts::ShortcutManifestCheckEntry {
                plugin: name,
                manifest_path: mp.as_str(),
                first_party: fp,
                ui_shell,
                ui_table: tbl,
            })
        })
        .collect();
    for finding in crate::shortcuts::check_ui_shortcut_manifests(&sc_inputs) {
        push_g8_error(counts, violations, finding);
    }
}

// ---------------------------------------------------------------------------
// G9: Dead crates and orphan `pub mod` detection (stack-aware in --stack)
// ---------------------------------------------------------------------------

pub(super) fn check_g9_dead_surfaces(
    root: &Path,
    plugins: &[LoadedPlugin],
    builtins: &BTreeSet<String>,
    non_plugin_prod: &[(String, String)],
    stack: bool,
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    // 1. Collect all workspace Cargo.toml dependencies across core/imp/ui/tools/eval/plugins + stack.
    let mut incoming_deps: BTreeSet<String> = BTreeSet::new();
    let mut cargo_roots = vec![
        root.join("core/Cargo.toml"),
        root.join("imp/Cargo.toml"),
        root.join("clients/web/Cargo.toml"),
        root.join("tools/eval/Cargo.toml"),
    ];
    for p in plugins {
        cargo_roots.push(root.join(&p.rel_dir).join("Cargo.toml"));
    }
    if let Ok(pkg_entries) = fs::read_dir(root.join("packages")) {
        let mut extra: Vec<PathBuf> = pkg_entries.flatten().map(|e| e.path()).collect();
        extra.sort();
        for d in extra {
            let ct = d.join("Cargo.toml");
            if d.is_dir() && d.join("package.toml").is_file() && ct.is_file() {
                cargo_roots.push(ct);
            }
        }
    }
    if stack {
        for sdir in discover_stack_dirs(root) {
            if let Ok(entries) = fs::read_dir(&sdir) {
                let mut subs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                subs.sort();
                for sub in subs {
                    if sub.is_dir()
                        && sub.file_name().and_then(|n| n.to_str()) != Some("plugins")
                        && sub.join("Cargo.toml").is_file()
                    {
                        cargo_roots.push(sub.join("Cargo.toml"));
                    }
                }
            }
        }
    }
    for cp in cargo_roots {
        if cp.is_file() {
            if let Ok((_name, deps)) = parse_cargo_package_and_deps(&cp) {
                for d in deps {
                    incoming_deps.insert(d);
                }
            }
        }
    }

    for p in plugins {
        if p.layer != "oss" {
            continue;
        }
        let ext_only = p.arch_meta.distribution.as_deref() == Some("external-only");
        let is_builtin = builtins.contains(&p.dir_name)
            || p.manifest
                .as_ref()
                .and_then(|m| m.name.as_deref())
                .is_some_and(|n| builtins.contains(n));
        if let Some(pkg) = &p.cargo_name {
            if !incoming_deps.contains(pkg) && !is_builtin && !ext_only {
                inc(counts, "dead_or_unmounted_surfaces");
                push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G9",
                        severity: HealthSeverity::Warning,
                        path: format!("{}/Cargo.toml", p.rel_dir),
                        line: Some(1),
                        subject: &format!("dead_crate:{pkg}"),
                        summary: format!("plugin crate `{pkg}` has 0 workspace dependents and is not bundled"),
                        detail: "Wire the plugin into builtins/workspace or mark distribution = \"external-only\".",
                    },
                );
            }
        }
    }

    // 2. Index all production Rust files (once, sliced to prod code) for O(N) module scan.
    let mut prod_slices: Vec<(&str, &str)> = Vec::new();
    for (r, body) in non_plugin_prod {
        prod_slices.push((r.as_str(), prod_code_slice(body)));
    }
    for p in plugins {
        for (r, body) in &p.prod_rs {
            prod_slices.push((r.as_str(), prod_code_slice(body)));
        }
    }

    // 3. Collect all candidate `pub mod <name>;` modules across OSS plugins, fast-check `<mod>::`,
    //    and resolve remaining symbols in a SINGLE O(N) identifier pass across `prod_slices`.
    struct ModCandidate<'a> {
        plugin_dir: &'a str,
        lib_rel: String,
        line_idx: usize,
        mod_name: String,
        mod_file_rel: String,
        mod_dir_rel: String,
        mod_dir_prefix: String,
        syms: Vec<String>,
        has_caller: bool,
    }

    let mut candidates: Vec<ModCandidate<'_>> = Vec::new();
    for p in plugins {
        if p.layer != "oss" {
            continue;
        }
        let lib_rel = format!("{}/src/lib.rs", p.rel_dir);
        let Some((_, lib_body)) = p.prod_rs.iter().find(|(r, _)| r == &lib_rel) else {
            continue;
        };
        for (idx, line) in prod_code_slice(lib_body).lines().enumerate() {
            let trimmed = line.trim();
            let Some(rest) = trimmed.strip_prefix("pub mod ") else {
                continue;
            };
            let Some(mod_name) = rest.strip_suffix(';') else {
                continue;
            };
            let mod_name = mod_name.trim();
            if matches!(mod_name, "bin" | "tests" | "contract" | "contracts" | "rpc") {
                continue;
            }
            let mod_file_rel = format!("{}/src/{mod_name}.rs", p.rel_dir);
            let mod_dir_rel = format!("{}/src/{mod_name}/mod.rs", p.rel_dir);
            let mod_dir_prefix = format!("{}/src/{mod_name}/", p.rel_dir);
            let mod_sources: Vec<&(String, String)> = p
                .prod_rs
                .iter()
                .filter(|(r, _)| {
                    r == &mod_file_rel || r == &mod_dir_rel || r.starts_with(&mod_dir_prefix)
                })
                .collect();
            if mod_sources.is_empty() {
                continue;
            }
            let syms = extract_top_level_pub_symbols(&mod_sources);
            if syms.is_empty() {
                continue;
            }
            candidates.push(ModCandidate {
                plugin_dir: &p.dir_name,
                lib_rel: lib_rel.clone(),
                line_idx: idx + 1,
                mod_name: mod_name.to_string(),
                mod_file_rel,
                mod_dir_rel,
                mod_dir_prefix,
                syms,
                has_caller: false,
            });
        }
    }

    // Fast pass: scan each prod file ONCE for `<ident>::` and record which files invoke `<mod_name>::`.
    let candidate_mod_names: std::collections::HashSet<&str> =
        candidates.iter().map(|c| c.mod_name.as_str()).collect();
    let mut mod_call_files: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut lib_filtered_cache: BTreeMap<(String, String), String> = BTreeMap::new();
    let lib_rels: std::collections::HashSet<&str> =
        candidates.iter().map(|c| c.lib_rel.as_str()).collect();

    for (r, body_prod) in &prod_slices {
        if lib_rels.contains(r) {
            continue;
        }
        scan_colon_prefixes(body_prod, &candidate_mod_names, |ident| {
            mod_call_files.entry(ident).or_default().push(*r);
        });
    }

    let mut unresolved_syms: std::collections::HashSet<String> = std::collections::HashSet::new();
    for c in &mut candidates {
        let mut hit = mod_call_files
            .get(c.mod_name.as_str())
            .is_some_and(|files| {
                files.iter().any(|r| {
                    *r != c.mod_file_rel && *r != c.mod_dir_rel && !r.starts_with(&c.mod_dir_prefix)
                })
            });
        if !hit {
            if let Some((_, lib_prod)) = prod_slices.iter().find(|(r, _)| *r == c.lib_rel) {
                let decl_line = format!("pub mod {};", c.mod_name);
                let reexport_prefix = format!("pub use {}::", c.mod_name);
                let lib_eff = filter_lib_reexports(lib_prod, &decl_line, &reexport_prefix);
                if lib_eff.contains(&format!("{}::", c.mod_name)) {
                    hit = true;
                } else {
                    lib_filtered_cache.insert((c.lib_rel.clone(), c.mod_name.clone()), lib_eff);
                }
            }
        }
        c.has_caller = hit;
        if !hit {
            for s in &c.syms {
                unresolved_syms.insert(s.clone());
            }
        }
    }

    if !unresolved_syms.is_empty() {
        let sym_refs: std::collections::HashSet<&str> =
            unresolved_syms.iter().map(String::as_str).collect();
        let mut sym_files: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (r, body_prod) in &prod_slices {
            scan_matching_idents(body_prod, &sym_refs, |ident| {
                sym_files.entry(ident).or_default().push(*r);
            });
        }
        for c in &mut candidates {
            if c.has_caller {
                continue;
            }
            let lib_eff_idents: Option<std::collections::HashSet<&str>> = lib_filtered_cache
                .get(&(c.lib_rel.clone(), c.mod_name.clone()))
                .map(|txt| {
                    let mut set = std::collections::HashSet::new();
                    scan_matching_idents(txt, &sym_refs, |id| {
                        set.insert(id);
                    });
                    set
                });
            c.has_caller = c.syms.iter().any(|sym| {
                sym_files.get(sym.as_str()).is_some_and(|files| {
                    files.iter().any(|r| {
                        if *r == c.mod_file_rel
                            || *r == c.mod_dir_rel
                            || r.starts_with(&c.mod_dir_prefix)
                        {
                            return false;
                        }
                        if *r == c.lib_rel {
                            return lib_eff_idents
                                .as_ref()
                                .is_some_and(|s| s.contains(sym.as_str()));
                        }
                        true
                    })
                })
            });
        }
    }

    for c in candidates {
        if !c.has_caller {
            inc(counts, "dead_or_unmounted_surfaces");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G9",
                    severity: HealthSeverity::Warning,
                    path: c.lib_rel,
                    line: Some(c.line_idx),
                    subject: &format!("orphan_pub_mod:{}::{}", c.plugin_dir, c.mod_name),
                    summary: format!(
                        "orphan `pub mod {};` in `{}` has 0 production callers",
                        c.mod_name, c.plugin_dir
                    ),
                    detail: "Make internal modules private or delete dead/unwired public modules.",
                },
            );
        }
    }
}

fn extract_top_level_pub_symbols(sources: &[&(String, String)]) -> Vec<String> {
    let mut syms = BTreeSet::new();
    let prefixes = [
        "pub fn ",
        "pub async fn ",
        "pub struct ",
        "pub enum ",
        "pub trait ",
        "pub type ",
        "pub const ",
        "pub static ",
    ];
    for (_, body) in sources {
        for line in body.lines() {
            // Only top-level declarations (0 leading whitespace) to avoid impl methods like `new`/`get`.
            if line.starts_with(char::is_whitespace) {
                continue;
            }
            for pref in prefixes {
                if let Some(rest) = line.strip_prefix(pref) {
                    let ident: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !ident.is_empty() {
                        syms.insert(ident);
                    }
                }
            }
        }
    }
    syms.into_iter().collect()
}

fn filter_lib_reexports(body_prod: &str, decl_line: &str, reexport_prefix: &str) -> String {
    let mut filtered = String::with_capacity(body_prod.len());
    let mut skipping_reexport = false;
    for l in body_prod.lines() {
        let t = l.trim();
        if t == decl_line {
            continue;
        }
        if t.starts_with(reexport_prefix) {
            skipping_reexport = !t.ends_with(';');
            continue;
        }
        if skipping_reexport {
            if t.ends_with(';') {
                skipping_reexport = false;
            }
            continue;
        }
        filtered.push_str(l);
        filtered.push('\n');
    }
    filtered
}

fn scan_colon_prefixes<'a>(
    src: &'a str,
    targets: &std::collections::HashSet<&str>,
    mut on_match: impl FnMut(&'a str),
) {
    if targets.is_empty() {
        return;
    }
    let mut seen: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
    let bytes = src.as_bytes();
    let mut i = 1;
    while i + 1 < bytes.len() {
        if bytes[i] == b':' && bytes[i + 1] == b':' {
            let end = i;
            let mut start = i;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
            {
                start -= 1;
            }
            if start < end {
                let tok = &src[start..end];
                if targets.contains(tok) && seen.insert(tok) {
                    on_match(tok);
                }
            }
            i += 2;
        } else {
            i += 1;
        }
    }
}

fn scan_matching_idents<'a>(
    src: &'a str,
    targets: &std::collections::HashSet<&str>,
    mut on_match: impl FnMut(&'a str),
) {
    if targets.is_empty() {
        return;
    }
    let mut first_byte = [false; 256];
    let mut min_len = usize::MAX;
    let mut max_len = 0usize;
    for &t in targets {
        if let Some(&b) = t.as_bytes().first() {
            first_byte[b as usize] = true;
            min_len = min_len.min(t.len());
            max_len = max_len.max(t.len());
        }
    }
    let mut seen: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let len = i - start;
            if len >= min_len && len <= max_len && first_byte[b as usize] {
                let tok = &src[start..i];
                if targets.contains(tok) && seen.insert(tok) {
                    on_match(tok);
                }
            }
        } else {
            i += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// G10: clients/web/ plugin crate dependency boundary
// ---------------------------------------------------------------------------

pub(super) fn check_g10_budgets(root: &Path, counts: &mut BTreeMap<&'static str, u64>) {
    if let Ok((_, ui_deps)) = parse_cargo_package_and_deps(&root.join("clients/web/Cargo.toml")) {
        let plugin_deps: Vec<String> = ui_deps
            .into_iter()
            .filter(|d| {
                d.starts_with("impromptu_")
                    && !matches!(
                        d.as_str(),
                        "impromptu_core" | "impromptu_ui_assets" | "impromptu_ui_manifest"
                    )
            })
            .collect();
        counts.insert("ui_plugin_dep_count", plugin_deps.len() as u64);
    }
}

// ---------------------------------------------------------------------------
// G11: Doc & status enum sync
// ---------------------------------------------------------------------------

pub(super) fn check_g11_doc_sync(
    root: &Path,
    plugins: &[LoadedPlugin],
    builtins: &BTreeSet<String>,
    counts: &mut BTreeMap<&'static str, u64>,
    violations: &mut Vec<HealthViolation>,
) {
    let arch_md = fs::read_to_string(root.join("ARCHITECTURE.md")).unwrap_or_default();
    let plugins_readme = fs::read_to_string(root.join("packages/README.md")).unwrap_or_default();
    let state_readme = fs::read_to_string(root.join("state/README.md")).unwrap_or_default();
    let agent_readme = fs::read_to_string(root.join("agent/README.md")).unwrap_or_default();
    for p in plugins {
        if p.layer != "oss" {
            continue;
        }
        let is_state = p.rel_dir.starts_with("state/");
        let is_agent = p.rel_dir == "agent";
        let doc_needle = if is_agent {
            "agent/"
        } else if is_state {
            p.rel_dir.as_str()
        } else {
            p.dir_name.as_str()
        };
        if !arch_md.is_empty() && !arch_md.contains(doc_needle) {
            inc(counts, "arch_doc_drift");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G11",
                    severity: HealthSeverity::Warning,
                    path: "ARCHITECTURE.md".to_string(),
                    line: None,
                    subject: &format!("missing_in_arch_md:{}", p.dir_name),
                    summary: format!("plugin `{}` missing from ARCHITECTURE.md", p.dir_name),
                    detail: "Document every packages/<p>/, state/<p>/, and agent/ crate in ARCHITECTURE.md.",
                },
            );
        }
        let (readme_path, readme_txt, readme_detail) = if is_agent {
            ("agent/README.md", &agent_readme, "Document the agent/ crate in agent/README.md.")
        } else if is_state {
            ("state/README.md", &state_readme, "Document every state/<p>/ crate in state/README.md.")
        } else {
            ("packages/README.md", &plugins_readme, "Document every packages/<p>/ crate in packages/README.md.")
        };
        if !readme_txt.is_empty() && !readme_txt.contains(doc_needle) {
            inc(counts, "arch_doc_drift");
            push_violation(
                violations,
                ViolationInput {
                    gate_id: "G11",
                    severity: HealthSeverity::Warning,
                    path: readme_path.to_string(),
                    line: None,
                    subject: &format!("missing_in_plugins_readme:{}", p.dir_name),
                    summary: format!("plugin `{}` missing from {readme_path}", p.dir_name),
                    detail: readme_detail,
                },
            );
        }
    }

    // Check `all N first-party OSS plugins` comment in imp/src/builtins.rs.
    let builtins_path = root.join("imp/src/builtins.rs");
    if let Ok(raw) = fs::read_to_string(&builtins_path) {
        for (idx, line) in raw.lines().enumerate() {
            if let Some(pos) = line.find("all ") {
                if line[pos..].contains("first-party OSS plugins") {
                    let num_str: String = line[pos + 4..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(claimed) = num_str.parse::<usize>() {
                        if claimed != builtins.len() {
                            inc(counts, "arch_doc_drift");
                            push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G11",
                        severity: HealthSeverity::Warning,
                        path: "imp/src/builtins.rs".to_string(),
                        line: Some(idx + 1),
                        subject: "builtins_count_comment_drift",
                        summary: format!(
                                    "builtins.rs doc comment claims {claimed} OSS plugins, actual list has {}",
                                    builtins.len()
                                ),
                        detail: "Keep OSS_BUILTIN_PLUGIN_NAMES doc count in sync with slice length.",
                    },
                );
                        }
                    }
                }
            }
        }
    }

    // Check flywheel SKILL.md claims about imp/Cargo.toml deps.
    let flywheel_skill = "packages/flywheel/skills/flywheel/SKILL.md";
    if let (Ok(skill_raw), Ok((_, imp_deps))) = (
        fs::read_to_string(root.join(flywheel_skill)),
        parse_cargo_package_and_deps(&root.join("imp/Cargo.toml")),
    ) {
        let imp_dep_set: BTreeSet<String> = imp_deps.into_iter().collect();
        for (idx, line) in skill_raw.lines().enumerate() {
            if line.contains("zero compile-time dependencies") {
                let leaking: Vec<&str> = [
                    "impromptu_models",
                    "impromptu_net",
                    "impromptu_tape",
                    "impromptu_telemetry",
                ]
                .into_iter()
                .filter(|d| imp_dep_set.contains(*d))
                .collect();
                if !leaking.is_empty() {
                    inc(counts, "arch_doc_drift");
                    push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G11",
                        severity: HealthSeverity::Warning,
                        path: flywheel_skill.to_string(),
                        line: Some(idx + 1),
                        subject: "flywheel_skill_imp_dep_drift",
                        summary: format!(
                            "SKILL.md claims imp has zero compile-time plugin deps, but imp/Cargo.toml depends on {}",
                            leaking.join(", ")
                        ),
                        detail: "Update SKILL.md or remove compile-time plugin edges from imp/Cargo.toml.",
                    },
                );
                }
            }
        }
    }

    // Check tasks/plugin.toml status enum against specs/tasks.md canonical TaskStatus.
    if let Some(tasks_p) = plugins.iter().find(|p| p.dir_name == "tasks") {
        let specs_tasks = root.join("specs/tasks.md");
        if let (Some(raw), Ok(spec_body)) = (&tasks_p.raw_toml, fs::read_to_string(&specs_tasks)) {
            if spec_body.contains("`approved`") {
                let mut has_approved = false;
                let mut has_status_enum = false;
                if let Some(groups) = raw.get("groups").and_then(|v| v.as_array()) {
                    for g in groups {
                        if let Some(xsecs) = g
                            .get("config_schema")
                            .and_then(|c| c.get("x-sections"))
                            .and_then(|x| x.as_array())
                        {
                            for xs in xsecs {
                                if let Some(en) = xs
                                    .get("properties")
                                    .and_then(|p| p.get("statuses"))
                                    .and_then(|s| s.get("items"))
                                    .and_then(|i| i.get("enum"))
                                    .and_then(|e| e.as_array())
                                {
                                    has_status_enum = true;
                                    if en.iter().any(|v| v.as_str() == Some("approved")) {
                                        has_approved = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if has_status_enum && !has_approved {
                    let mpath = format!("{}/plugin.toml", tasks_p.rel_dir);
                    inc(counts, "arch_doc_drift");
                    push_violation(
                    violations,
                    ViolationInput {
                        gate_id: "G11",
                        severity: HealthSeverity::Warning,
                        path: mpath.clone(),
                        line: find_line_in_file(root, &mpath, "\"statuses\""),
                        subject: "tasks_status_enum_missing_approved",
                        summary: "tasks/plugin.toml `statuses` enum omits `approved` documented in specs/tasks.md".to_string(),
                        detail: "Keep plugin.toml status enums synchronized with specs/tasks.md.",
                    },
                );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_report_fingerprint_is_deterministic() {
        let a = fingerprint("G1", "packages/foo/Cargo.toml", "foo->bar");
        let b = fingerprint("G1", "packages/foo/Cargo.toml", "foo->bar");
        let c = fingerprint("G1", "packages/foo/Cargo.toml", "foo->baz");
        assert_eq!(a.len(), 16);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn extract_tool_names_skips_comments_and_handles_multiline() {
        let src = r#"
            // Func::tool("commented_out", "d", json!({}))
            Func::tool("real_tool", "d", json!({}))
            Func::tool_in_group(
                "multi_line_tool",
                "grp",
                "d",
                json!({}),
            )
            Func::tool_typed_with_door("door_tool", "grp", "d", DoorClass::Read, |_, _| async { Ok(json!({})) })
            Func::tool_typed_null_safe_with_door::<Args, _, _>("null_safe_tool", "grp", "d", DoorClass::Read, |_, _| async { Ok(json!({})) })
            Func::tool_typed::<Args, _, _>("turbo_tool", "d", |_, _| async { Ok(json!({})) })
            Func::tool_with_state("state_tool", "d", |_, _| async { Ok(json!({})) })
            Func::tool(schema, move |_| Ok(json!({})))
            ToolDecl::new("decl_tool", "d")
        "#;
        let got = extract_registered_tool_names(src);
        assert_eq!(
            got,
            vec![
                (3, "real_tool".to_string()),
                (4, "multi_line_tool".to_string()),
                (10, "door_tool".to_string()),
                (11, "null_safe_tool".to_string()),
                (12, "turbo_tool".to_string()),
                (13, "state_tool".to_string()),
                (15, "decl_tool".to_string()),
            ]
        );
    }

    #[test]
    fn extract_orm_table_defs_handles_store_table_and_table_schema() {
        let src = r#"
            store_table! {
                pub struct FooTable => {
                    table: "foo_items",
                    kind: "foo_item",
                }
            }
            const BAR_SCHEMA: TableSchema = TableSchema {
                name: "bar_buckets",
                version: 1,
            };
        "#;
        assert_eq!(
            extract_orm_table_defs(src),
            vec![(2, "foo_items".to_string()), (8, "bar_buckets".to_string()),]
        );
    }
}
