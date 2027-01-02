//! Deterministic, bounded, zero-LLM coordination-axiom, typed-DAG & skill/prompt hygiene sweep
//! for `[flywheel.health]` (`suite_id = "coordination-axioms"`,
//! `check_cmd = ["builtin:coordination_axioms"]`).
//!
//! Runs strictly in background / explicit `flywheel_health_run` paths with zero
//! `store.commit.before` hooks and bounded Store + workspace budgets:
//! 1. **Coordination axiom drift**: `store.commit.before` hook ratchet (`<=` ceiling), role prompt
//!    budget on `agent/profiles/*/AGENT.md` (`<= 800` estimated tokens at `ceil(bytes/4)`),
//!    and duplicate or split-brain plugin/config TOML namespaces & duplicate tool ownership.
//! 2. **Typed Graph & DAG hygiene**: untyped (`kind == ""`) and retired legacy reply / blocker /
//!    parent Store edges via indexed `edge_list_by_kind`, plus prose-only `task-*` references in
//!    active task `parked_reason` / `blocked_reason` lacking typed `depends_on` (or reverse
//!    `blocks`) edges.
//! 3. **Skill & prompt hygiene**: frontmatter validity / unique names, and
//!    stale or contradictory coordination rules across `agent/profiles/*/AGENT.md`, `skills/*/SKILL.md`,
//!    and `packages/*/skills/*/SKILL.md`.

use crate::config::{HealthGateMode, HealthSuiteConfig, HealthSuiteKind};
use crate::health::{
    HealthMetric, HealthReport, HealthSeverity, HealthStatus, HealthViolation, MetricDirection,
    HEALTH_REPORT_SCHEMA_VERSION,
};
use crate::landing_gate::has_tag;
use impromptu_core::state::{
    opt_trimmed_str, PolicyGraphSchemaDoc, StoreBackend, StoreBackendExt, StoreRead,
    StoreReadResult, TagExclusion, TaggedPageQuery, POLICY_GRAPH_SCHEMA,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const COORDINATION_AXIOMS_SUITE_ID: &str = "coordination-axioms";
pub const COORDINATION_AXIOMS_KIND: &str = "coordination_axioms";
pub const BUILTIN_COORDINATION_AXIOMS_CMD: &str = "builtin:coordination_axioms";
const COORDINATION_AXIOMS_DESCRIPTION: &str = "Bounded zero-LLM sweep of pre-commit hook caps, typed Store edges and task DAG links, config/tool ownership, and role prompt token budgets and skill hygiene.";

pub const DEFAULT_MAX_BEFORE_COMMIT_HOOKS: usize = 10;
pub const DEFAULT_MAX_ROLE_PROMPT_TOKENS: usize = 800;
pub const DEFAULT_MAX_TASK_SCAN: usize = 512;
pub const DEFAULT_MAX_EDGE_SCAN: usize = 512;
pub const MAX_VIOLATIONS_PER_RULE: usize = 16;

const MAX_PLUGIN_DIRS: usize = 64;
const MAX_RUST_FILES_PER_PLUGIN: usize = 128;
const MAX_PROMPT_FILES: usize = 128;
const MAX_TEXT_FILE_BYTES: u64 = 512 * 1024;
const TARGET_BEFORE_COMMIT_HOOKS: f64 = 4.0;
/// Non-swarm general-purpose Chief-of-Staff persona overlay cap (`<=` ceiling, matching
/// `tools/verify/_path_guards.py::OSS_ROLE_PROMPT_OVERRIDES`).
const COS_ROLE_PROMPT_MAX_TOKENS: usize = 1500;

pub const RULE_BEFORE_COMMIT_CAP: &str = "axiom-before-commit-cap";
pub const RULE_ROLE_PROMPT_BUDGET: &str = "axiom-role-prompt-budget";
pub const RULE_DUPLICATE_TOML_NAMESPACE: &str = "axiom-duplicate-toml-namespace";
pub const RULE_GRAPH_UNTYPED_EDGE: &str = "graph-untyped-edge";
pub const RULE_GRAPH_LEGACY_EDGE: &str = "graph-legacy-edge";
pub const RULE_DAG_PROSE_ONLY_BLOCKER: &str = "dag-prose-only-parked-reason";
pub const RULE_SKILL_STALE_RULE: &str = "skill-stale-coordination-rule";

// Constructed via `concat!` so static edge-alias scanners flag production writers, not the
// detector auditing retired legacy reply edges.
const LEGACY_REPLY_EDGE: &str = concat!("reply", "_to");

const RETIRED_EDGE_KINDS: &[(&str, &str)] = &[
    (LEGACY_REPLY_EDGE, "replies_to"),
    ("blocked_by", "depends_on"),
    ("parent_of", "subtask_of"),
];

const RETIRED_SPLIT_SECTIONS: &[(&str, &str)] = &[
    ("swarm.tasks", "plugins.tasks"),
    ("swarm.dag", "plugins.tasks"),
    ("swarm.roles", "roles"),
    ("plugins.swarm.tasks", "plugins.tasks"),
    ("plugins.swarm.dag", "plugins.tasks"),
    ("plugins.swarm.roles", "roles"),
];

const WORKSPACE_CONFIG_CANDIDATES: &[&str] = &["config.toml", "impromptu.toml"];

const NEGATION_MARKERS: &[&str] = &[
    "retired",
    "legacy",
    "deprecated",
    "ban",
    "banned",
    "forbid",
    "forbidden",
    "never",
    "do not",
    "don't",
    "must not",
    "instead of",
    "replaced",
    "reject",
    "rejected",
    "disallow",
    "not ",
    "no untyped",
    "read-compat",
    "backfill",
    "detect",
    "detecting",
];

/// Bounded options for [`evaluate_coordination_axioms`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoordinationAuditOptions {
    pub suite_id: String,
    pub max_before_commit_hooks: usize,
    pub max_role_prompt_tokens: usize,
    pub max_task_scan: usize,
    pub max_edge_scan: usize,
    /// When `true`, untyped (`""`) and retired legacy Store edges emit `error` violations even
    /// before `GraphSchemaRegistry::require_non_empty_edge_kinds` is flipped on. Defaults to
    /// `false` so pre-backfill stores surface `warning` metrics with zero triage noise and
    /// automatically escalate to `error` once strict edge enforcement is enabled.
    pub strict_store_edges: bool,
    pub scan_workspace: bool,
    pub scan_store: bool,
}

impl Default for CoordinationAuditOptions {
    fn default() -> Self {
        Self {
            suite_id: COORDINATION_AXIOMS_SUITE_ID.to_string(),
            max_before_commit_hooks: DEFAULT_MAX_BEFORE_COMMIT_HOOKS,
            max_role_prompt_tokens: DEFAULT_MAX_ROLE_PROMPT_TOKENS,
            max_task_scan: DEFAULT_MAX_TASK_SCAN,
            max_edge_scan: DEFAULT_MAX_EDGE_SCAN,
            strict_store_edges: false,
            scan_workspace: true,
            scan_store: true,
        }
    }
}

impl CoordinationAuditOptions {
    /// Parses optional CLI-style flags after `check_cmd[0] == "builtin:coordination_axioms"`.
    pub fn parse_builtin_args(suite_id: &str, args: &[String]) -> Result<Self, String> {
        let mut opts = Self {
            suite_id: suite_id.to_string(),
            ..Self::default()
        };
        let mut i = 0usize;
        while i < args.len() {
            let flag = args[i].as_str();
            let next_usize = |i: &mut usize, min: usize| -> Result<usize, String> {
                *i += 1;
                let raw = args
                    .get(*i)
                    .ok_or_else(|| format!("{BUILTIN_COORDINATION_AXIOMS_CMD}: '{flag}' requires an integer value"))?;
                let parsed = raw.parse::<usize>().map_err(|_| {
                    format!("{BUILTIN_COORDINATION_AXIOMS_CMD}: invalid integer '{raw}' for '{flag}'")
                })?;
                if parsed < min {
                    return Err(format!(
                        "{BUILTIN_COORDINATION_AXIOMS_CMD}: '{flag}' must be >= {min}, got {parsed}"
                    ));
                }
                Ok(parsed)
            };
            match flag {
                "--max-before-commit-hooks" => {
                    opts.max_before_commit_hooks = next_usize(&mut i, 0)?;
                }
                "--max-role-prompt-tokens" => {
                    opts.max_role_prompt_tokens = next_usize(&mut i, 1)?;
                }
                "--max-task-scan" => {
                    opts.max_task_scan = next_usize(&mut i, 1)?;
                }
                "--max-edge-scan" => {
                    opts.max_edge_scan = next_usize(&mut i, 1)?;
                }
                "--strict-store-edges" => opts.strict_store_edges = true,
                "--no-workspace" => opts.scan_workspace = false,
                "--no-store" => opts.scan_store = false,
                other => {
                    return Err(format!(
                        "{BUILTIN_COORDINATION_AXIOMS_CMD}: unknown argument '{other}'"
                    ));
                }
            }
            i += 1;
        }
        if !opts.scan_workspace && !opts.scan_store {
            return Err(format!(
                "{BUILTIN_COORDINATION_AXIOMS_CMD}: cannot set both --no-workspace and --no-store"
            ));
        }
        Ok(opts)
    }
}

/// Returns `true` when `check_cmd` invokes the in-process coordination-axioms sweep.
pub fn is_builtin_coordination_axioms_cmd(check_cmd: &[String]) -> bool {
    check_cmd
        .first()
        .is_some_and(|c| c.trim() == BUILTIN_COORDINATION_AXIOMS_CMD)
}

/// Canonical `[[flywheel.health.suites]]` descriptor for the permanent coordination-axioms,
/// typed-DAG, and skill/prompt hygiene sweep (6-hourly schedule + relevant path triggers).
pub fn coordination_axioms_suite_config(
    working_dir: Option<String>,
    gate: HealthGateMode,
) -> HealthSuiteConfig {
    HealthSuiteConfig {
        id: COORDINATION_AXIOMS_SUITE_ID.to_string(),
        label: Some("Coordination Axioms, Typed DAG & Skill Hygiene".to_string()),
        description: Some(COORDINATION_AXIOMS_DESCRIPTION.to_string()),
        kind: HealthSuiteKind::Static,
        enabled: true,
        check_cmd: vec![BUILTIN_COORDINATION_AXIOMS_CMD.to_string()],
        ratchet_file: None,
        report_suite_id: None,
        gate,
        schedule_cron: Some("0 */6 * * *".to_string()),
        trigger_paths: vec![
            "agent/profiles/*/AGENT.md".to_string(),
            "agent/skills/**/SKILL.md".to_string(),
            "agent/plugin.toml".to_string(),
            "agent/src/**".to_string(),
            "skills/**/SKILL.md".to_string(),
            "packages/*/skills/**/SKILL.md".to_string(),
            "packages/*/plugin.toml".to_string(),
            "packages/*/src/**".to_string(),
            "state/*/skills/**/SKILL.md".to_string(),
            "state/*/plugin.toml".to_string(),
            "state/*/src/**".to_string(),
        ],
        timeout_secs: Some(30),
        working_dir,
    }
}

/// Runs the bounded coordination-axiom, typed-DAG, and skill/prompt hygiene sweep in-process.
///
/// Pure read-only evaluation: performs zero Store writes, registers zero hooks, and spawns zero
/// child processes.
pub fn evaluate_coordination_axioms(
    store: &dyn StoreBackend,
    workspace_root: Option<&Path>,
    opts: &CoordinationAuditOptions,
) -> Result<HealthReport, String> {
    let mut violations: Vec<HealthViolation> = Vec::new();
    let mut ws_metrics = WorkspaceMetrics::default();
    let mut graph_metrics = GraphMetrics::default();

    if opts.scan_workspace {
        if let Some(root) = workspace_root {
            if root.is_dir() {
                ws_metrics = scan_workspace_axioms_and_skills(root, opts, &mut violations)?;
            }
        }
    }

    if opts.scan_store {
        graph_metrics = scan_store_graph_and_dag(store, opts, &mut violations)?;
    }

    violations.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.gate_id.cmp(&b.gate_id))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    let mut seen_fp = BTreeSet::new();
    violations.retain(|v| seen_fp.insert(v.fingerprint.clone()));

    let status = if violations.iter().any(|v| v.severity == HealthSeverity::Error) {
        HealthStatus::Fail
    } else if violations.iter().any(|v| v.severity == HealthSeverity::Warning) {
        HealthStatus::Warn
    } else {
        HealthStatus::Pass
    };

    let bloated_surfaces = ws_metrics.bloated_role_prompts;
    // Order top 4 hero metrics first for Project Health Scorecard display; keep inline `baseline`
    // as `None` so grouped rule cards never emit a duplicate `[RATCHET]` card while optional
    // `ratchet_file` baselines still gate monotonic regressions on any subset of metrics.
    let metrics = vec![
        metric(
            "before_commit_hooks",
            "Before-Commit Hooks",
            ws_metrics.before_commit_hooks as f64,
            "hooks",
            Some(TARGET_BEFORE_COMMIT_HOOKS),
        ),
        metric(
            "prose_only_task_blockers",
            "Prose-Only Task Blockers",
            graph_metrics.prose_only_task_blockers as f64,
            "tasks",
            Some(0.0),
        ),
        metric(
            "store_untyped_edges",
            "Untyped Store Edges",
            graph_metrics.untyped_edges as f64,
            "edges",
            Some(0.0),
        ),
        metric(
            "stale_coordination_rules",
            "Stale Prompt/Skill Rules",
            ws_metrics.stale_coordination_rules as f64,
            "findings",
            Some(0.0),
        ),
        metric(
            "store_legacy_edges",
            "Legacy Store Edges",
            graph_metrics.legacy_edges as f64,
            "edges",
            Some(0.0),
        ),
        metric(
            "role_prompt_max_tokens",
            "Max Role Prompt Tokens (est)",
            ws_metrics.role_prompt_max_tokens as f64,
            "est_tokens",
            Some(opts.max_role_prompt_tokens as f64),
        ),
        metric(
            "duplicate_toml_namespaces",
            "Duplicate TOML Namespaces",
            ws_metrics.duplicate_toml_namespaces as f64,
            "namespaces",
            Some(0.0),
        ),
        metric(
            "bloated_prompt_surfaces",
            "Bloated AGENT Files",
            bloated_surfaces as f64,
            "files",
            Some(0.0),
        ),
    ];

    let suite_id = if opts.suite_id.trim().is_empty() {
        COORDINATION_AXIOMS_SUITE_ID.to_string()
    } else {
        opts.suite_id.trim().to_string()
    };

    Ok(HealthReport {
        schema_version: HEALTH_REPORT_SCHEMA_VERSION,
        suite_id,
        kind: COORDINATION_AXIOMS_KIND.to_string(),
        status,
        description: Some(COORDINATION_AXIOMS_DESCRIPTION.to_string()),
        revision: None,
        metrics,
        violations,
    })
}

fn coordination_metric_description(id: &str) -> Option<&'static str> {
    match id {
        "before_commit_hooks" => Some(
            "Registered pre-commit Store hooks across plugin manifests and Rust sources (target keeps commit gates minimal).",
        ),
        "prose_only_task_blockers" => Some(
            "Active task blocker or parked-reason fields citing task IDs without a matching typed dependency edge.",
        ),
        "store_untyped_edges" => {
            Some("Store edges with an empty kind that still need typed edge backfill.")
        }
        "stale_coordination_rules" => Some(
            "Invalid or duplicate frontmatter and stale coordination rules across role prompts and SKILL.md files.",
        ),
        "store_legacy_edges" => {
            Some("Store edges using retired legacy reply, blocker, or parent edge kinds.")
        }
        "role_prompt_max_tokens" => Some(
            "Estimated tokens (ceil(bytes/4)) of the largest swarm role prompt in agent/profiles/*/AGENT.md (excluding cos).",
        ),
        "duplicate_toml_namespaces" => Some(
            "Duplicate, split-brain, or unparseable plugin TOML config namespaces, plugin names, or tool owners.",
        ),
        "bloated_prompt_surfaces" => {
            Some("Role prompt files exceeding their estimated-token budget.")
        }
        _ => None,
    }
}

fn metric(id: &str, label: &str, value: f64, unit: &str, target: Option<f64>) -> HealthMetric {
    HealthMetric {
        id: id.to_string(),
        label: label.to_string(),
        description: coordination_metric_description(id).map(str::to_string),
        value,
        unit: unit.to_string(),
        direction: MetricDirection::Down,
        baseline: None,
        target,
    }
}

fn fingerprint(rule_id: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"coord-axioms:v1\0");
    hasher.update(rule_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("coord:{rule_id}:{}", &hex[..16])
}

fn push_capped(
    out: &mut Vec<HealthViolation>,
    counts: &mut BTreeMap<&'static str, usize>,
    rule_id: &'static str,
    v: HealthViolation,
) {
    let n = counts.entry(rule_id).or_insert(0);
    if *n < MAX_VIOLATIONS_PER_RULE {
        out.push(v);
    }
    *n += 1;
}

#[derive(Default)]
struct WorkspaceMetrics {
    before_commit_hooks: usize,
    role_prompt_max_tokens: usize,
    bloated_role_prompts: usize,
    duplicate_toml_namespaces: usize,
    stale_coordination_rules: usize,
}

#[derive(Default)]
struct GraphMetrics {
    untyped_edges: usize,
    legacy_edges: usize,
    prose_only_task_blockers: usize,
}

fn read_bounded_utf8(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_TEXT_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn sorted_child_dirs(dir: &Path, limit: usize) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if s.starts_with('.') || s == "target" || s == "node_modules" {
            continue;
        }
        out.push(entry.path());
    }
    out.sort();
    out.truncate(limit);
    out
}

fn collect_rust_files_bounded(dir: &Path, out: &mut Vec<PathBuf>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<(bool, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == "target" {
            continue;
        }
        if ft.is_dir() {
            paths.push((true, path));
        } else if ft.is_file() && name.ends_with(".rs") {
            paths.push((false, path));
        }
    }
    paths.sort_by(|a, b| a.1.cmp(&b.1));
    for (is_dir, p) in paths {
        if out.len() >= limit {
            break;
        }
        if is_dir {
            collect_rust_files_bounded(&p, out, limit);
        } else {
            out.push(p);
        }
    }
}

fn rel_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn scan_workspace_axioms_and_skills(
    root: &Path,
    opts: &CoordinationAuditOptions,
    violations: &mut Vec<HealthViolation>,
) -> Result<WorkspaceMetrics, String> {
    let mut m = WorkspaceMetrics::default();
    let mut rule_counts: BTreeMap<&'static str, usize> = BTreeMap::new();

    // (a1 + a3) Scan `agent/`, `packages/*`, and `state/*` manifests + Rust `store.commit.before` hook registrations.
    let mut plugin_dirs = Vec::new();
    let agent_dir = root.join("agent");
    if agent_dir.is_dir() && (agent_dir.join("plugin.toml").is_file() || agent_dir.join("src").is_dir()) {
        plugin_dirs.push(agent_dir);
    }
    let rem_pkg = MAX_PLUGIN_DIRS.saturating_sub(plugin_dirs.len());
    if rem_pkg > 0 {
        plugin_dirs.extend(sorted_child_dirs(&root.join("packages"), rem_pkg));
    }
    let rem = MAX_PLUGIN_DIRS.saturating_sub(plugin_dirs.len());
    if rem > 0 {
        plugin_dirs.extend(sorted_child_dirs(&root.join("state"), rem));
    }
    let mut hook_locations: Vec<String> = Vec::new();
    let mut ns_tracker = ManifestNamespaceTracker::default();

    for pdir in &plugin_dirs {
        let mut manifest_hooks = 0usize;
        let mut plugin_hook_locs: Vec<String> = Vec::new();
        let manifest_path = pdir.join("plugin.toml");
        if let Some(raw) = read_bounded_utf8(&manifest_path) {
            let rel = rel_posix(root, &manifest_path);
            match impromptu_core::pkg::runtime::parse_config_str(Some("toml"), &raw) {
                Ok(val) => {
                    manifest_hooks = inspect_plugin_manifest(
                        &rel,
                        &val,
                        &mut ns_tracker,
                        &mut m.duplicate_toml_namespaces,
                        violations,
                        &mut rule_counts,
                    );
                }
                Err(err) => {
                    m.duplicate_toml_namespaces += 1;
                    push_capped(
                        violations,
                        &mut rule_counts,
                        RULE_DUPLICATE_TOML_NAMESPACE,
                        HealthViolation {
                            fingerprint: fingerprint(RULE_DUPLICATE_TOML_NAMESPACE, &rel),
                            gate_id: RULE_DUPLICATE_TOML_NAMESPACE.to_string(),
                            severity: HealthSeverity::Error,
                            summary: format!("invalid plugin manifest TOML in {rel}: {err}"),
                            path: rel.clone(),
                            line: None,
                            detail: String::new(),
                        },
                    );
                }
            }
            if manifest_hooks > 0 {
                plugin_hook_locs.push(format!("{rel} ({manifest_hooks} group(s))"));
            }
        }

        let mut rs_files = Vec::new();
        collect_rust_files_bounded(&pdir.join("src"), &mut rs_files, MAX_RUST_FILES_PER_PLUGIN);
        let mut rust_hooks = 0usize;
        let mut rust_locs = Vec::new();
        for rpath in &rs_files {
            if let Some(src) = read_bounded_utf8(rpath) {
                let rel = rel_posix(root, rpath);
                for line in find_rust_before_commit_hooks(&src) {
                    rust_hooks += 1;
                    rust_locs.push(format!("{rel}:{line}"));
                }
            }
        }
        if rust_hooks >= manifest_hooks && rust_hooks > 0 {
            hook_locations.extend(rust_locs);
        } else {
            hook_locations.extend(plugin_hook_locs);
        }
        m.before_commit_hooks += manifest_hooks.max(rust_hooks);
    }

    if m.before_commit_hooks > opts.max_before_commit_hooks {
        let detail = format!(
            "Registered store.commit.before hooks ({}) exceed Axiom 2 ratchet ceiling ({}). \
             Prefer schema rules in ProtectedWrites or asynchronous store.commit.after handlers.\n\
             Sites: {}",
            m.before_commit_hooks,
            opts.max_before_commit_hooks,
            hook_locations.join(", ")
        );
        push_capped(
            violations,
            &mut rule_counts,
            RULE_BEFORE_COMMIT_CAP,
            HealthViolation {
                fingerprint: fingerprint(RULE_BEFORE_COMMIT_CAP, "packages/store.commit.before"),
                gate_id: RULE_BEFORE_COMMIT_CAP.to_string(),
                severity: HealthSeverity::Error,
                summary: format!(
                    "store.commit.before hook count {} exceeds ratchet ceiling {}",
                    m.before_commit_hooks, opts.max_before_commit_hooks
                ),
                path: "packages".to_string(),
                line: None,
                detail,
            },
        );
    }

    // Check optional top-level workspace config TOMLs for split-brain / duplicate namespaces.
    for candidate in WORKSPACE_CONFIG_CANDIDATES {
        let cpath = root.join(candidate);
        let Some(raw) = read_bounded_utf8(&cpath) else {
            continue;
        };
        let rel = rel_posix(root, &cpath);
        if let Ok(val) = impromptu_core::pkg::runtime::parse_config_str(Some("toml"), &raw) {
            inspect_workspace_config_toml(
                &rel,
                &val,
                &ns_tracker.dual_alias_sections,
                &mut m.duplicate_toml_namespaces,
                violations,
                &mut rule_counts,
            );
        }
    }

    // (a2 + c) Role prompts `agent/profiles/*/AGENT.md`: size budget + frontmatter + stale-rule sweep.
    let mut seen_role_names: BTreeMap<String, String> = BTreeMap::new();
    for adir in sorted_child_dirs(&root.join("agent/profiles"), MAX_PROMPT_FILES) {
        let apath = adir.join("AGENT.md");
        let Some(raw) = read_bounded_utf8(&apath) else {
            continue;
        };
        let rel = rel_posix(root, &apath);
        let is_cos = adir.file_name().and_then(|s| s.to_str()) == Some("cos");
        let token_cap = if is_cos {
            opts.max_role_prompt_tokens.max(COS_ROLE_PROMPT_MAX_TOKENS)
        } else {
            opts.max_role_prompt_tokens
        };
        let est_tokens = raw.len().div_ceil(4);
        if !is_cos {
            m.role_prompt_max_tokens = m.role_prompt_max_tokens.max(est_tokens);
        }
        if est_tokens > token_cap {
            m.bloated_role_prompts += 1;
            push_capped(
                violations,
                &mut rule_counts,
                RULE_ROLE_PROMPT_BUDGET,
                HealthViolation {
                    fingerprint: fingerprint(RULE_ROLE_PROMPT_BUDGET, &rel),
                    gate_id: RULE_ROLE_PROMPT_BUDGET.to_string(),
                    severity: HealthSeverity::Error,
                    summary: format!(
                        "{rel} exceeds Axiom 5 role-prompt budget ({est_tokens}/{token_cap} est \
                         tokens at ceil(bytes/4))"
                    ),
                    path: rel.clone(),
                    line: Some(1),
                    detail: "Move multi-paragraph procedures out of always-on role prompts into \
                             progressive-disclosure skills/*/SKILL.md."
                        .to_string(),
                },
            );
        }
        scan_prompt_or_skill_hygiene(
            &rel,
            &raw,
            "role prompt",
            &mut seen_role_names,
            &mut m.stale_coordination_rules,
            violations,
            &mut rule_counts,
        );
    }

    // (c) Skills `skills/*/SKILL.md` and `packages/*/skills/*/SKILL.md`.
    let mut skill_files: Vec<PathBuf> = Vec::new();
    for sdir in sorted_child_dirs(&root.join("skills"), MAX_PROMPT_FILES) {
        let sp = sdir.join("SKILL.md");
        if sp.is_file() {
            skill_files.push(sp);
        }
    }
    for pdir in &plugin_dirs {
        for sdir in sorted_child_dirs(&pdir.join("skills"), MAX_PROMPT_FILES) {
            if skill_files.len() >= MAX_PROMPT_FILES {
                break;
            }
            let sp = sdir.join("SKILL.md");
            if sp.is_file() {
                skill_files.push(sp);
            }
        }
    }
    skill_files.sort();
    skill_files.truncate(MAX_PROMPT_FILES);

    let mut seen_skill_names: BTreeMap<String, String> = BTreeMap::new();
    for spath in &skill_files {
        let Some(raw) = read_bounded_utf8(spath) else {
            continue;
        };
        let rel = rel_posix(root, spath);
        scan_prompt_or_skill_hygiene(
            &rel,
            &raw,
            "skill",
            &mut seen_skill_names,
            &mut m.stale_coordination_rules,
            violations,
            &mut rule_counts,
        );
    }

    Ok(m)
}

fn record_ns_violation(
    key: &str,
    path: &str,
    summary: String,
    counter: &mut usize,
    violations: &mut Vec<HealthViolation>,
    rule_counts: &mut BTreeMap<&'static str, usize>,
) {
    *counter += 1;
    push_capped(
        violations,
        rule_counts,
        RULE_DUPLICATE_TOML_NAMESPACE,
        HealthViolation {
            fingerprint: fingerprint(RULE_DUPLICATE_TOML_NAMESPACE, key),
            gate_id: RULE_DUPLICATE_TOML_NAMESPACE.to_string(),
            severity: HealthSeverity::Error,
            summary,
            path: path.to_string(),
            line: None,
            detail: String::new(),
        },
    );
}

#[derive(Default)]
struct ManifestNamespaceTracker {
    seen_plugin_names: BTreeMap<String, String>,
    seen_exact_sections: BTreeMap<String, String>,
    seen_canonical_sections: BTreeMap<String, (String, String)>,
    dual_alias_sections: BTreeSet<String>,
    seen_tool_names: BTreeMap<String, String>,
}

fn inspect_plugin_manifest(
    rel: &str,
    val: &Value,
    tr: &mut ManifestNamespaceTracker,
    dup_count: &mut usize,
    violations: &mut Vec<HealthViolation>,
    rule_counts: &mut BTreeMap<&'static str, usize>,
) -> usize {
    let mut flag = |key: &str, summary: String| {
        record_ns_violation(key, rel, summary, dup_count, violations, rule_counts);
    };
    if let Some(name) = opt_trimmed_str(val.get("name").and_then(Value::as_str)) {
        if let Some(prev) = tr.seen_plugin_names.insert(name.to_string(), rel.to_string()) {
            flag(
                &format!("plugin:{name}"),
                format!("duplicate plugin manifest name '{name}' in {rel} (already owned by {prev})"),
            );
        }
    }

    let mut sections: Vec<String> = Vec::new();
    collect_x_sections(val.get("config_schema"), &mut sections);
    for sec in sections {
        for &(retired, replacement) in RETIRED_SPLIT_SECTIONS {
            if sec == retired || sec.starts_with(&format!("{retired}.")) {
                flag(
                    &format!("retired-section:{rel}:{sec}"),
                    format!(
                        "retired split-brain TOML section '[{sec}]' in {rel}; consolidate under '[{replacement}]'"
                    ),
                );
            }
        }
        if let Some(prev) = tr.seen_exact_sections.insert(sec.clone(), rel.to_string()) {
            flag(
                &format!("section:{sec}"),
                format!("duplicate TOML config section '[{sec}]' in {rel} (already declared in {prev})"),
            );
            continue;
        }
        let canonical = sec.strip_prefix("plugins.").unwrap_or(sec.as_str()).to_string();
        if let Some((prev_rel, prev_sec)) = tr.seen_canonical_sections.get(&canonical).cloned() {
            if prev_rel == rel {
                tr.dual_alias_sections.insert(canonical);
            } else {
                flag(
                    &format!("section-alias:{canonical}"),
                    format!(
                        "overlapping TOML namespace '[{sec}]' in {rel} collides with '[{prev_sec}]' in {prev_rel}"
                    ),
                );
            }
        } else {
            tr.seen_canonical_sections
                .insert(canonical, (rel.to_string(), sec));
        }
    }

    if let Some(tools) = val.get("tools").and_then(Value::as_array) {
        for t in tools {
            if let Some(tname) = opt_trimmed_str(t.get("name").and_then(Value::as_str)) {
                if let Some(prev) = tr.seen_tool_names.insert(tname.to_string(), rel.to_string()) {
                    flag(
                        &format!("tool:{tname}"),
                        format!(
                            "duplicate tool declaration '{tname}' in {rel} (single-owner violation with {prev})"
                        ),
                    );
                }
            }
        }
    }

    let mut before_groups = 0usize;
    if let Some(groups) = val.get("groups").and_then(Value::as_array) {
        for g in groups {
            let listens_before = g
                .get("on")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|v| v.as_str() == Some("store.commit.before"))
                });
            if listens_before {
                before_groups += 1;
            }
        }
    }
    before_groups
}

fn collect_x_sections(schema: Option<&Value>, out: &mut Vec<String>) {
    let Some(obj) = schema.and_then(Value::as_object) else {
        return;
    };
    if let Some(sec) = opt_trimmed_str(obj.get("x-section").and_then(Value::as_str)) {
        out.push(sec.to_string());
    }
    if let Some(subs) = obj.get("x-sections").and_then(Value::as_array) {
        for sub in subs {
            collect_x_sections(Some(sub), out);
        }
    }
}

fn inspect_workspace_config_toml(
    rel: &str,
    val: &Value,
    dual_alias_sections: &BTreeSet<String>,
    dup_count: &mut usize,
    violations: &mut Vec<HealthViolation>,
    rule_counts: &mut BTreeMap<&'static str, usize>,
) {
    let Some(root_obj) = val.as_object() else {
        return;
    };
    // Detect dual top-level `[foo]` and `[plugins.foo]` ownership for the same plugin namespace.
    if let Some(plugins_obj) = root_obj.get("plugins").and_then(Value::as_object) {
        for pkey in plugins_obj.keys() {
            if pkey == "plugins" || dual_alias_sections.contains(pkey.as_str()) {
                continue;
            }
            if root_obj.get(pkey).is_some_and(Value::is_object)
                && plugins_obj.get(pkey).is_some_and(Value::is_object)
            {
                record_ns_violation(
                    &format!("cfg-dual:{rel}:{pkey}"),
                    rel,
                    format!(
                        "{rel} declares both '[{pkey}]' and '[plugins.{pkey}]'; keep a single canonical TOML namespace"
                    ),
                    dup_count,
                    violations,
                    rule_counts,
                );
            }
        }
    }
    for &(retired, replacement) in RETIRED_SPLIT_SECTIONS {
        if has_dotted_table(val, retired) {
            record_ns_violation(
                &format!("cfg-retired:{rel}:{retired}"),
                rel,
                format!(
                    "{rel} uses retired split-brain namespace '[{retired}]'; configure '[{replacement}]' instead"
                ),
                dup_count,
                violations,
                rule_counts,
            );
        }
    }
}

fn has_dotted_table(val: &Value, path: &str) -> bool {
    let mut cur = val;
    for seg in path.split('.') {
        let Some(next) = cur.as_object().and_then(|o| o.get(seg)) else {
            return false;
        };
        cur = next;
    }
    cur.is_object()
}

/// Returns 1-based line numbers of non-`#[cfg(test)]` `Func::on` / `Func::new` registrations
/// subscribing to `"store.commit.before"` or `EVENT_STORE_COMMIT_BEFORE`.
fn find_rust_before_commit_hooks(src: &str) -> Vec<usize> {
    let masked = mask_rust_comments_and_cfg_test(src);
    let mut lines = Vec::new();
    for needle in ["Func::on(", "Func::new("] {
        let mut from = 0usize;
        while let Some(rel_idx) = masked[from..].find(needle) {
            let start = from + rel_idx;
            let open_paren = start + needle.len() - 1;
            from = open_paren + 1;
            // Inspect the subscription array (`[ ... ]`) appearing before the closure body.
            let window_end = (open_paren + 512).min(masked.len());
            let slice = &masked[open_paren + 1..window_end];
            if let Some(b_open) = slice.find('[') {
                // Ensure no closure `|` or block `{` started before `[`.
                let prefix = &slice[..b_open];
                if prefix.contains('{') || prefix.contains('|') {
                    continue;
                }
                if let Some(b_rel_close) = slice[b_open + 1..].find(']') {
                    let events = &slice[b_open + 1..b_open + 1 + b_rel_close];
                    if events.contains("EVENT_STORE_COMMIT_BEFORE")
                        || events.contains("\"store.commit.before\"")
                    {
                        let line = src[..start].bytes().filter(|&b| b == b'\n').count() + 1;
                        lines.push(line);
                    }
                }
            }
        }
    }
    lines.sort_unstable();
    lines.dedup();
    lines
}

/// Replaces Rust comments and `#[cfg(test)]`-annotated items with spaces (preserving newlines so
/// byte offsets map cleanly to 1-based line numbers).
fn mask_rust_comments_and_cfg_test(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = bytes.to_vec();
    let n = bytes.len();
    let mut i = 0usize;
    let blank = |buf: &mut [u8], a: usize, b: usize| {
        for byte in &mut buf[a..b] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };

    // Pass 1: strip line & nested block comments while skipping string / raw-string literals.
    while i < n {
        if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            blank(&mut out, start, i);
        } else if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < n && depth > 0 {
                if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            blank(&mut out, start, i);
        } else if let Some(end) = skip_rust_string_literal(bytes, i) {
            i = end;
        } else {
            i += 1;
        }
    }

    // Pass 2: blank `#[cfg(test)]` items (modules/fns/impls/structs).
    let mut j = 0usize;
    while j < n {
        if let Some(end) = skip_rust_string_literal(&out, j) {
            j = end;
            continue;
        }
        if out[j] == b'#' {
            if let Some(after_attr) = match_cfg_test_attr(&out, j) {
                let item_end = find_rust_item_end(&out, after_attr);
                blank(&mut out, j, item_end);
                j = item_end;
                continue;
            }
        }
        j += 1;
    }

    String::from_utf8(out).unwrap_or_default()
}

fn skip_rust_string_literal(bytes: &[u8], i: usize) -> Option<usize> {
    let n = bytes.len();
    // Skip char / byte literals such as `'"'`, `'\\'`, `b'"'`, `b'{'` without swallowing lifetimes.
    let quote_idx = if bytes[i] == b'\'' {
        Some(i)
    } else if bytes[i] == b'b'
        && i + 1 < n
        && bytes[i + 1] == b'\''
        && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
    {
        Some(i + 1)
    } else {
        None
    };
    if let Some(q) = quote_idx {
        if q + 2 < n && bytes[q + 1] == b'\\' {
            // Escaped char/byte literal: find closing `'` on same line within 12 bytes.
            let end_bound = (q + 12).min(n);
            for (off, &b) in bytes[q + 3..end_bound].iter().enumerate() {
                if b == b'\n' {
                    break;
                }
                if b == b'\'' {
                    return Some(q + 4 + off);
                }
            }
        } else if q + 2 < n && bytes[q + 1] != b'\n' && bytes[q + 2] == b'\'' {
            return Some(q + 3);
        }
    }
    if bytes[i] == b'"' {
        let mut k = i + 1;
        while k < n {
            if bytes[k] == b'\\' {
                k = (k + 2).min(n);
            } else if bytes[k] == b'"' {
                return Some(k + 1);
            } else {
                k += 1;
            }
        }
        return Some(n);
    }
    let at_word_start =
        i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    if !at_word_start {
        return None;
    }
    let raw_start = if bytes[i] == b'r' {
        i + 1
    } else if bytes[i] == b'b' && i + 1 < n && bytes[i + 1] == b'r' {
        i + 2
    } else {
        return None;
    };
    let mut hashes = 0usize;
    let mut k = raw_start;
    while k < n && bytes[k] == b'#' {
        hashes += 1;
        k += 1;
    }
    if k >= n || bytes[k] != b'"' {
        return None;
    }
    k += 1;
    while k < n {
        if bytes[k] == b'"' && k + hashes < n && bytes[k + 1..k + 1 + hashes].iter().all(|&b| b == b'#')
        {
            return Some(k + 1 + hashes);
        }
        k += 1;
    }
    Some(n)
}

fn match_cfg_test_attr(bytes: &[u8], hash_idx: usize) -> Option<usize> {
    let n = bytes.len();
    let mut k = hash_idx + 1;
    while k < n && bytes[k].is_ascii_whitespace() {
        k += 1;
    }
    if k >= n || bytes[k] != b'[' {
        return None;
    }
    let mut depth = 1usize;
    let inner_start = k + 1;
    k += 1;
    while k < n && depth > 0 {
        if let Some(end) = skip_rust_string_literal(bytes, k) {
            k = end;
            continue;
        }
        if bytes[k] == b'[' {
            depth += 1;
        } else if bytes[k] == b']' {
            depth -= 1;
        }
        k += 1;
    }
    let inner: String = bytes[inner_start..k.saturating_sub(1)]
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|&b| b as char)
        .collect();
    if inner == "cfg(test)" {
        Some(k)
    } else {
        None
    }
}

fn find_rust_item_end(bytes: &[u8], mut k: usize) -> usize {
    let n = bytes.len();
    // Skip any stacked `#[...]` attributes before the item body.
    loop {
        while k < n && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if k < n && bytes[k] == b'#' {
            k += 1;
            while k < n && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < n && bytes[k] == b'[' {
                let mut d = 1usize;
                k += 1;
                while k < n && d > 0 {
                    if let Some(end) = skip_rust_string_literal(bytes, k) {
                        k = end;
                        continue;
                    }
                    if bytes[k] == b'[' {
                        d += 1;
                    } else if bytes[k] == b']' {
                        d -= 1;
                    }
                    k += 1;
                }
                continue;
            }
        }
        break;
    }
    while k < n {
        if let Some(end) = skip_rust_string_literal(bytes, k) {
            k = end;
            continue;
        }
        if bytes[k] == b';' {
            return k + 1;
        }
        if bytes[k] == b'{' {
            let mut depth = 1usize;
            k += 1;
            while k < n && depth > 0 {
                if let Some(end) = skip_rust_string_literal(bytes, k) {
                    k = end;
                    continue;
                }
                if bytes[k] == b'{' {
                    depth += 1;
                } else if bytes[k] == b'}' {
                    depth -= 1;
                }
                k += 1;
            }
            return k;
        }
        k += 1;
    }
    n
}

fn scan_prompt_or_skill_hygiene(
    rel: &str,
    raw: &str,
    surface_label: &str,
    seen_names: &mut BTreeMap<String, String>,
    stale_count: &mut usize,
    violations: &mut Vec<HealthViolation>,
    rule_counts: &mut BTreeMap<&'static str, usize>,
) {
    let mut flag = |line: usize, tag: &str, summary: String| {
        *stale_count += 1;
        push_capped(
            violations,
            rule_counts,
            RULE_SKILL_STALE_RULE,
            HealthViolation {
                fingerprint: fingerprint(RULE_SKILL_STALE_RULE, &format!("{rel}:{tag}")),
                gate_id: RULE_SKILL_STALE_RULE.to_string(),
                severity: HealthSeverity::Error,
                summary,
                path: rel.to_string(),
                line: Some(line),
                detail: String::new(),
            },
        );
    };

    // 1. YAML frontmatter check (`name` + `description`, plus unique `name` per surface).
    match parse_frontmatter(raw) {
        None => {
            flag(
                1,
                "missing-frontmatter",
                format!("{rel} is missing required YAML frontmatter (--- name / description ---)"),
            );
        }
        Some((name, has_desc)) => {
            match name {
                None => flag(
                    1,
                    "missing-name",
                    format!("{rel} frontmatter is missing non-empty 'name:'"),
                ),
                Some(n) => {
                    if let Some(prev) = seen_names.insert(n.clone(), rel.to_string()) {
                        flag(
                            1,
                            &format!("dup-name:{n}"),
                            format!(
                                "duplicate {surface_label} frontmatter name '{n}' in {rel} (collides with {prev})"
                            ),
                        );
                    }
                }
            }
            if !has_desc {
                flag(
                    1,
                    "missing-description",
                    format!("{rel} frontmatter is missing non-empty 'description:'"),
                );
            }
        }
    }

    // 2. Stale or contradictory coordination guidance (exempting explicit negation/ban notes).
    for (idx, line) in raw.lines().enumerate() {
        let lno = idx + 1;
        let low = line.to_ascii_lowercase();
        if NEGATION_MARKERS.iter().any(|m| low.contains(m)) {
            continue;
        }
        let compact: String = low.chars().filter(|c| !c.is_ascii_whitespace()).collect();

        let legacy_reply_dq = format!("\"{LEGACY_REPLY_EDGE}\"");
        let legacy_reply_sq = format!("'{LEGACY_REPLY_EDGE}'");
        if compact.contains(&format!("kind:{legacy_reply_dq}"))
            || compact.contains(&format!("kind={legacy_reply_sq}"))
            || compact.contains(&format!("kind={legacy_reply_dq}"))
            || compact.contains(&format!("kind:{legacy_reply_sq}"))
            || (low.contains("edge_put_kind") && low.contains(&legacy_reply_dq))
        {
            flag(
                lno,
                &format!("legacy-reply-to:{lno}"),
                format!(
                    "{rel}:{lno} instructs writing retired edge kind '{LEGACY_REPLY_EDGE}'; use canonical 'replies_to'"
                ),
            );
        } else if compact.contains("kind:\"\"")
            || compact.contains("kind:''")
            || compact.contains("kind=\"\"")
            || compact.contains("kind=''")
            || low.contains(".edge_put(")
        {
            flag(
                lno,
                &format!("untyped-edge:{lno}"),
                format!(
                    "{rel}:{lno} instructs writing an untyped edge; every edge write requires an explicit typed kind"
                ),
            );
        }

        for &(retired, replacement) in RETIRED_SPLIT_SECTIONS {
            if low.contains(&format!("[{retired}]")) {
                flag(
                    lno,
                    &format!("retired-ns:{retired}:{lno}"),
                    format!(
                        "{rel}:{lno} references retired TOML section '[{retired}]'; use '[{replacement}]'"
                    ),
                );
            }
        }

        if (low.contains("parked_reason") || low.contains("blocked_reason"))
            && !low.contains("depends_on")
            && !extract_task_id_refs(line).is_empty()
        {
            flag(
                lno,
                &format!("prose-only-park:{lno}"),
                format!(
                    "{rel}:{lno} models a task-* prerequisite via prose parked_reason/blocked_reason without typed 'depends_on'"
                ),
            );
        }
    }
}

fn parse_frontmatter(raw: &str) -> Option<(Option<String>, bool)> {
    let mut lines = raw.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut name: Option<String> = None;
    let mut has_desc = false;
    let mut closed = false;
    let mut pending_desc_block = false;
    for line in lines.take(80) {
        let trimmed = line.trim();
        if trimmed == "---" {
            closed = true;
            break;
        }
        if pending_desc_block {
            if (line.starts_with(' ') || line.starts_with('\t')) && !trimmed.is_empty() {
                has_desc = true;
                continue;
            }
            pending_desc_block = false;
        }
        if let Some(rest) = line.strip_prefix("name:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !v.is_empty() {
                name = Some(v.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("description:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if matches!(v, "|" | ">" | "|-" | ">-" | "|+" | ">+") || v.is_empty() {
                pending_desc_block = true;
            } else {
                has_desc = true;
            }
        }
    }
    closed.then_some((name, has_desc))
}

fn store_policy_enforces_strict_edges(store: &dyn StoreBackend) -> bool {
    if let Ok(Some(node)) = store.node_get(POLICY_GRAPH_SCHEMA) {
        if !node.deleted
            && serde_json::from_value::<PolicyGraphSchemaDoc>(node.body)
                .is_ok_and(|p| p.require_non_empty_edge_kinds || p.enforce_registered_schemas)
        {
            return true;
        }
    }
    // Also detect in-memory `GraphSchemaRegistry::require_non_empty_edge_kinds` /
    // `enforce_registered_schemas` on local hooked handles without touching `impromptu_store`:
    // `store.commit.before` runs before precondition checking, and the impossible `u64::MAX`
    // precondition guarantees zero mutation when hooks allow untyped edges.
    if !store.is_remote_rpc() {
        const PROBE_ID: &str = "__imp_strict_edge_probe__";
        let untyped_probe_kind: Option<String> = Option::default();
        if let Err(err) = store.commit_as_caller(
            impromptu_core::state::STORE_PRINCIPAL,
            &[impromptu_core::state::Precondition::NodeVersion {
                id: PROBE_ID.to_string(),
                expected: u64::MAX,
            }],
            &[impromptu_core::state::CommitOp::PutEdge {
                src: PROBE_ID.to_string(),
                dst: impromptu_core::state::Handle::Node(PROBE_ID.to_string()),
                actor: impromptu_core::state::STORE_PRINCIPAL.to_string(),
                kind: untyped_probe_kind,
            }],
            &[],
        ) {
            if err.to_string().contains("edge kind must not be empty") {
                return true;
            }
        }
    }
    false
}

fn scan_untyped_and_legacy_edges(
    store: &dyn StoreBackend,
    max_edges: usize,
) -> Result<(Vec<impromptu_core::state::Edge>, Vec<Vec<impromptu_core::state::Edge>>), String> {
    match store.edge_list_by_kind(None, None, Some("")) {
        Ok(untyped) => {
            let mut legacy_by_kind = Vec::with_capacity(RETIRED_EDGE_KINDS.len());
            for &(legacy_kind, _) in RETIRED_EDGE_KINDS {
                legacy_by_kind.push(store.edge_list_by_kind(None, None, Some(legacy_kind))?);
            }
            Ok((untyped, legacy_by_kind))
        }
        Err(err) if err.contains("unbounded Edges read rejected") => {
            let nodes = match store.read(StoreRead::Nodes {
                owner: None,
                tags: Vec::new(),
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                limit: Some(max_edges),
                order_by: None,
            })? {
                StoreReadResult::Nodes(nodes) => nodes,
                _ => return Err("unexpected StoreReadResult for Nodes".into()),
            };
            let mut untyped = Vec::new();
            let mut legacy_by_kind = vec![Vec::new(); RETIRED_EDGE_KINDS.len()];
            let mut scanned = 0usize;
            'nodes: for node in nodes {
                for edge in store.edge_list(Some(&node.id), None)? {
                    if edge.kind.is_empty() {
                        untyped.push(edge);
                    } else if let Some(idx) = RETIRED_EDGE_KINDS
                        .iter()
                        .position(|&(legacy_kind, _)| edge.kind == legacy_kind)
                    {
                        legacy_by_kind[idx].push(edge);
                    }
                    scanned += 1;
                    if scanned >= max_edges {
                        break 'nodes;
                    }
                }
            }
            Ok((untyped, legacy_by_kind))
        }
        Err(err) => Err(err),
    }
}

fn scan_store_graph_and_dag(
    store: &dyn StoreBackend,
    opts: &CoordinationAuditOptions,
    violations: &mut Vec<HealthViolation>,
) -> Result<GraphMetrics, String> {
    let mut m = GraphMetrics::default();
    let mut rule_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let edge_severity = if opts.strict_store_edges || store_policy_enforces_strict_edges(store) {
        HealthSeverity::Error
    } else {
        HealthSeverity::Warning
    };

    // (b1) Untyped `kind == ""` and retired legacy edges via covering `idx_edges_kind` on local
    // stores, with a bounded single-pass outgoing-edge fallback when standalone OOP
    // `BridgeStoreBackend` rejects unbounded `Edges { src: None, dst: None }` reads.
    let max_edges = opts.max_edge_scan.max(1);
    let (untyped, legacy_by_kind) = scan_untyped_and_legacy_edges(store, max_edges)?;
    m.untyped_edges = untyped.len();
    for edge in untyped.into_iter().take(max_edges.min(MAX_VIOLATIONS_PER_RULE)) {
        let dst = edge.dst.as_str();
        let key = format!("{}->{dst}", edge.src);
        push_capped(
            violations,
            &mut rule_counts,
            RULE_GRAPH_UNTYPED_EDGE,
            HealthViolation {
                fingerprint: fingerprint(RULE_GRAPH_UNTYPED_EDGE, &key),
                gate_id: RULE_GRAPH_UNTYPED_EDGE.to_string(),
                severity: edge_severity,
                summary: format!(
                    "untyped Store edge '{}' -> '{}' (kind == \"\") requires typed backfill",
                    edge.src, dst
                ),
                path: "state/store".to_string(),
                line: None,
                detail: String::new(),
            },
        );
    }

    for (&(legacy_kind, canonical_kind), legacy) in RETIRED_EDGE_KINDS.iter().zip(legacy_by_kind) {
        m.legacy_edges += legacy.len();
        for edge in legacy.into_iter().take(max_edges.min(MAX_VIOLATIONS_PER_RULE)) {
            let dst = edge.dst.as_str();
            let key = format!("{legacy_kind}:{}->{dst}", edge.src);
            push_capped(
                violations,
                &mut rule_counts,
                RULE_GRAPH_LEGACY_EDGE,
                HealthViolation {
                    fingerprint: fingerprint(RULE_GRAPH_LEGACY_EDGE, &key),
                    gate_id: RULE_GRAPH_LEGACY_EDGE.to_string(),
                    severity: edge_severity,
                    summary: format!(
                        "retired Store edge '{}' --[{legacy_kind}]--> '{}' (migrate to '{canonical_kind}')",
                        edge.src, dst
                    ),
                    path: "state/store".to_string(),
                    line: None,
                    detail: String::new(),
                },
            );
        }
    }

    // (b2) Bounded active-task scan for prose-only `task-*` refs in `parked_reason` /
    // `blocked_reason` without corresponding typed `depends_on` (or reverse `blocks`) edges.
    // Exclude terminal status tags up front so newer done/archived tasks cannot push older active
    // tasks past the `query_tagged_page` cap.
    let page = store.query_tagged_page(&TaggedPageQuery {
        tag: "task".to_string(),
        exclusion: TagExclusion {
            exclude_tags: TERMINAL_TASK_STATUS_TAGS
                .iter()
                .map(|t| (*t).to_string())
                .collect(),
            ..Default::default()
        },
        limit: Some(opts.max_task_scan.max(1)),
        ..Default::default()
    })?;

    let mut candidates: Vec<(String, &'static str, Vec<String>)> = Vec::new();
    for item in &page.items {
        let node = &item.node;
        if node.deleted || is_terminal_task(&node.tags, &node.body) {
            continue;
        }
        for field in ["parked_reason", "blocked_reason"] {
            let Some(reason) = opt_trimmed_str(node.body.get(field).and_then(Value::as_str)) else {
                continue;
            };
            let refs: Vec<String> = extract_task_id_refs(reason)
                .into_iter()
                .filter(|rid| !rid.eq_ignore_ascii_case(&node.id))
                .collect();
            if !refs.is_empty() {
                candidates.push((node.id.clone(), field, refs));
            }
        }
    }

    // Zero edge reads when no active task cites `task-*` in `parked_reason` / `blocked_reason`.
    if !candidates.is_empty() {
        let unique_ids: Vec<String> = candidates
            .iter()
            .map(|(id, _, _)| id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut reads = Vec::with_capacity(unique_ids.len() * 2);
        for tid in &unique_ids {
            reads.push(StoreRead::Edges {
                src: Some(tid.clone()),
                dst: None,
                kind: Some("depends_on".to_string()),
            });
            reads.push(StoreRead::Edges {
                src: None,
                dst: Some(format!("node:{tid}")),
                kind: Some("blocks".to_string()),
            });
        }
        let snap = store.read_snapshot(reads)?;
        let mut prereqs_by_task: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (idx, tid) in unique_ids.iter().enumerate() {
            let mut prereqs = BTreeSet::new();
            if let Some(StoreReadResult::Edges(dep_edges)) = snap.results.get(idx * 2) {
                for e in dep_edges {
                    if let Some(dst_id) = e.dst.strip_prefix("node:") {
                        prereqs.insert(dst_id.to_ascii_lowercase());
                    }
                }
            }
            if let Some(StoreReadResult::Edges(blk_edges)) = snap.results.get(idx * 2 + 1) {
                for e in blk_edges {
                    prereqs.insert(e.src.to_ascii_lowercase());
                }
            }
            prereqs_by_task.insert(tid.clone(), prereqs);
        }

        for (tid, field, refs) in candidates {
            let prereqs = prereqs_by_task.get(&tid);
            let missing: Vec<String> = refs
                .into_iter()
                .filter(|r| {
                    !prereqs.is_some_and(|set| set.contains(&r.to_ascii_lowercase()))
                })
                .collect();
            if missing.is_empty() {
                continue;
            }
            m.prose_only_task_blockers += 1;
            push_capped(
                violations,
                &mut rule_counts,
                RULE_DAG_PROSE_ONLY_BLOCKER,
                HealthViolation {
                    fingerprint: fingerprint(
                        RULE_DAG_PROSE_ONLY_BLOCKER,
                        &format!("{tid}:{field}:{}", missing.join(",")),
                    ),
                    gate_id: RULE_DAG_PROSE_ONLY_BLOCKER.to_string(),
                    severity: HealthSeverity::Error,
                    summary: format!(
                        "task '{tid}' {field} cites [{}] without typed 'depends_on' DAG edge(s)",
                        missing.join(", ")
                    ),
                    path: "packages/tasks".to_string(),
                    line: None,
                    detail: "Declare task-to-task prerequisites via typed 'depends_on' edges; \
                             reserve parked_reason/blocked_reason for non-task human or external waits."
                        .to_string(),
                },
            );
        }
    }

    Ok(m)
}

const TERMINAL_TASK_STATUS_TAGS: &[&str] = &[
    "status:done",
    "status:archived",
    "status:resolved",
    "status:cancelled",
    "status:canceled",
];

pub(crate) fn is_terminal_task(tags: &[String], body: &Value) -> bool {
    TERMINAL_TASK_STATUS_TAGS.iter().any(|t| has_tag(tags, t))
        || matches!(
            opt_trimmed_str(body.get("status").and_then(Value::as_str))
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("done" | "archived" | "resolved" | "cancelled" | "canceled")
        )
}

/// Extracts canonical lowercased `task-<id>` (and `node:task-<id>`) tokens matching
/// `packages/tasks::extract_task_id_refs` (kept local to avoid an L2 sibling crate dependency),
/// including immediate slash-chained continuations such as `task-95/task-112` and
/// `task-182/183/184`.
pub(crate) fn extract_task_id_refs(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let parse_task_suffix = |suffix_start: usize| -> (usize, usize, Option<(&str, bool)>) {
        let mut end = suffix_start;
        while end < len
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
        {
            end += 1;
        }
        let mut trimmed_end = end;
        while trimmed_end > suffix_start && matches!(bytes[trimmed_end - 1], b'-' | b'_') {
            trimmed_end -= 1;
        }
        let has_file_ext = trimmed_end == end
            && end + 1 < len
            && bytes[end] == b'.'
            && bytes[end + 1].is_ascii_alphabetic();
        if trimmed_end > suffix_start && !has_file_ext {
            let suffix = &text[suffix_start..trimmed_end];
            if suffix.bytes().any(|b| b.is_ascii_digit()) || suffix.contains('_') {
                let all_digits = suffix.bytes().all(|b| b.is_ascii_digit());
                return (end, trimmed_end, Some((suffix, all_digits)));
            }
        }
        (end, trimmed_end, None)
    };
    let mut push_ref = |suffix: &str| {
        let canonical = format!("task-{}", suffix.to_ascii_lowercase());
        if seen.insert(canonical.clone()) {
            out.push(canonical);
        }
    };
    let mut i = 0usize;
    while i + 5 < len {
        if !bytes[i..i + 5].eq_ignore_ascii_case(b"task-") {
            i += 1;
            continue;
        }
        let left_ok = if i == 0 {
            true
        } else {
            let prev = bytes[i - 1];
            if prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-' | b'/' | b'.') {
                false
            } else if prev == b':' {
                let scheme_end = i - 1;
                let mut scheme_start = scheme_end;
                while scheme_start > 0
                    && (bytes[scheme_start - 1].is_ascii_alphanumeric()
                        || bytes[scheme_start - 1] == b'_'
                        || bytes[scheme_start - 1] == b'-')
                {
                    scheme_start -= 1;
                }
                let scheme = &bytes[scheme_start..scheme_end];
                let before_scheme_ok = scheme_start == 0
                    || !matches!(bytes[scheme_start - 1], b'/' | b':' | b'.');
                before_scheme_ok && scheme.eq_ignore_ascii_case(b"node")
            } else {
                true
            }
        };
        let (end, trimmed_end, parsed) = parse_task_suffix(i + 5);
        let mut next_i = end.max(i + 1);
        if let (true, Some((suffix, mut numeric_chain))) = (left_ok, parsed) {
            push_ref(suffix);
            if trimmed_end == end && bytes.get(end) == Some(&b'/') {
                let mut pos = end;
                let mut chained: Vec<&str> = Vec::new();
                let mut chain_ok = true;
                while bytes.get(pos) == Some(&b'/') {
                    let seg_start = pos + 1;
                    if seg_start + 5 < len
                        && bytes[seg_start..seg_start + 5].eq_ignore_ascii_case(b"task-")
                    {
                        let (sub_end, sub_trim, sub_parsed) = parse_task_suffix(seg_start + 5);
                        if let Some((sub_suffix, sub_num)) = sub_parsed {
                            if sub_trim == sub_end || bytes.get(sub_end) != Some(&b'/') {
                                chained.push(sub_suffix);
                                numeric_chain = sub_num;
                                pos = sub_end;
                                continue;
                            }
                        }
                        chain_ok = false;
                        break;
                    }
                    if numeric_chain {
                        let mut num_end = seg_start;
                        while num_end < len && bytes[num_end].is_ascii_digit() {
                            num_end += 1;
                        }
                        let boundary_ok = num_end == len
                            || !(bytes[num_end].is_ascii_alphabetic()
                                || matches!(bytes[num_end], b'_' | b'-'));
                        let has_dot_cont = num_end + 1 < len
                            && bytes[num_end] == b'.'
                            && bytes[num_end + 1].is_ascii_alphanumeric();
                        if num_end > seg_start && boundary_ok && !has_dot_cont {
                            chained.push(&text[seg_start..num_end]);
                            pos = num_end;
                            continue;
                        }
                    }
                    chain_ok = false;
                    break;
                }
                if chain_ok {
                    for sub_suffix in chained {
                        push_ref(sub_suffix);
                    }
                }
                next_i = pos.max(next_i);
            }
        }
        i = next_i;
    }
    out
}
