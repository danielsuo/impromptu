//! Static architecture health checker (`G1–G11`) and monotonic ratchet evaluator.
//!
//! Produces a repo-generic [`HealthReport`] consumed by `imp inspect arch` and `tools/verify/doctor.sh`
//! while reusing `ContractGraph` and `PluginManifest` from `impromptu_core` (zero duplicate TOML
//! manifest parsers).

use super::{check_plugin_contracts_with_producers, PluginSpec};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::manifest::PluginManifest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[path = "arch_gates.rs"]
mod arch_gates;
use arch_gates::*;

pub const HEALTH_REPORT_SCHEMA_VERSION: u32 = 1;

/// Overall status of a [`HealthReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Pass,
    Warn,
    Fail,
}

impl HealthStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// Optimization direction for a [`HealthMetric`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricDirection {
    Down,
    Up,
}

/// Severity of an individual [`HealthViolation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverity {
    Error,
    Warning,
    Info,
}

/// Repo-generic health report emitted by `imp inspect arch --json` and consumed by downstream
/// health/ratchet drivers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthReport {
    pub schema_version: u32,
    pub suite_id: String,
    pub kind: String,
    pub status: HealthStatus,
    pub metrics: Vec<HealthMetric>,
    pub violations: Vec<HealthViolation>,
}

impl HealthReport {
    /// Returns true if any metric violates its baseline (or an explicit failure exists).
    pub fn has_regression(&self) -> bool {
        self.status == HealthStatus::Fail
    }

    /// Returns `(id, baseline, value)` tuples for metrics strictly better than baseline.
    pub fn tightenable_metrics(&self) -> Vec<(&str, u64, u64)> {
        self.metrics
            .iter()
            .filter_map(|m| match m.direction {
                MetricDirection::Down if m.value < m.baseline => {
                    Some((m.id.as_str(), m.baseline, m.value))
                }
                MetricDirection::Up if m.value > m.baseline => {
                    Some((m.id.as_str(), m.baseline, m.value))
                }
                _ => None,
            })
            .collect()
    }
}

/// One quantitative ratchet metric inside [`HealthReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthMetric {
    pub id: String,
    pub label: String,
    pub value: u64,
    pub unit: String,
    pub direction: MetricDirection,
    pub baseline: u64,
    pub target: u64,
}

/// One deterministic violation inside [`HealthReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthViolation {
    pub fingerprint: String,
    pub gate_id: String,
    pub severity: HealthSeverity,
    pub summary: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// Options for [`run_arch_check`].
#[derive(Debug, Clone)]
pub struct ArchCheckOptions {
    pub root: PathBuf,
    pub check: bool,
    pub stack: bool,
    pub ratchet: Option<PathBuf>,
}

impl Default for ArchCheckOptions {
    fn default() -> Self {
        Self {
            root: PathBuf::from("."),
            check: false,
            stack: false,
            ratchet: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ArchRatchetFile {
    #[serde(default)]
    metrics: BTreeMap<String, u64>,
    #[serde(default)]
    stack_metrics: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ManifestArchMeta {
    #[serde(default)]
    distribution: Option<String>,
    #[serde(default)]
    owns_edges: Vec<String>,
    #[serde(default)]
    reads_edges: Vec<String>,
    #[serde(default)]
    owns_tags: Vec<String>,
    #[serde(default)]
    reads_tags: Vec<String>,
    #[serde(default)]
    supersedes: Option<String>,
    #[serde(default)]
    ui: Option<toml::Value>,
    #[serde(default)]
    groups: Vec<GroupArchMeta>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct GroupArchMeta {
    #[serde(default)]
    name: String,
    #[serde(default)]
    supersedes: Option<String>,
    #[serde(default)]
    owns_edges: Vec<String>,
    #[serde(default)]
    reads_edges: Vec<String>,
    #[serde(default)]
    owns_tags: Vec<String>,
    #[serde(default)]
    reads_tags: Vec<String>,
}

#[derive(Debug, Clone)]
struct LoadedPlugin {
    layer: &'static str,
    dir_name: String,
    rel_dir: String,
    cargo_name: Option<String>,
    cargo_deps: Vec<String>,
    has_manifest: bool,
    manifest: Option<PluginManifest>,
    arch_meta: ManifestArchMeta,
    raw_toml: Option<toml::Value>,
    has_ui_dir: bool,
    prod_rs: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct MetricSpec {
    id: &'static str,
    label: &'static str,
    unit: &'static str,
    target: u64,
}

const METRIC_SPECS: &[MetricSpec] = &[
    MetricSpec {
        id: "l2_sibling_dep_edges",
        label: "L2 sibling crate dependency edges (G1)",
        unit: "edges",
        target: 0,
    },
    MetricSpec {
        id: "missing_manifests_or_unbundled",
        label: "Missing plugin.toml or unbundled plugins (G2)",
        unit: "plugins",
        target: 0,
    },
    MetricSpec {
        id: "empty_plugin_groups",
        label: "Plugins with zero declared [[groups]] (G2)",
        unit: "plugins",
        target: 0,
    },
    MetricSpec {
        id: "undeclared_or_colliding_tools",
        label: "Undeclared or colliding tools/groups (G3)",
        unit: "findings",
        target: 0,
    },
    MetricSpec {
        id: "edge_alias_and_unowned_seams",
        label: "Edge aliases and unowned shared edge/tag seams (G4)",
        unit: "findings",
        target: 0,
    },
    MetricSpec {
        id: "cross_plugin_state_or_config_peeks",
        label: "Cross-plugin state:* or sibling config peeks (G5/G6)",
        unit: "findings",
        target: 0,
    },
    MetricSpec {
        id: "missing_config_x_sections",
        label: "config_schema blocks missing x-section (G6)",
        unit: "schemas",
        target: 0,
    },
    MetricSpec {
        id: "undeclared_orm_tables",
        label: "Undeclared ORM tables, allowlists, or unused tables (G7)",
        unit: "findings",
        target: 0,
    },
    MetricSpec {
        id: "ui_manifest_drift",
        label: "UI manifest drift and legacy/sibling UI keys (G8)",
        unit: "findings",
        target: 0,
    },
    MetricSpec {
        id: "dead_or_unmounted_surfaces",
        label: "Dead crates and orphan pub mod surfaces (G9)",
        unit: "surfaces",
        target: 0,
    },
    MetricSpec {
        id: "ui_plugin_dep_count",
        label: "Plugin crate deps in clients/web/Cargo.toml (G10)",
        unit: "deps",
        target: 3,
    },
    MetricSpec {
        id: "arch_doc_drift",
        label: "Architecture doc and manifest status enum drift (G11)",
        unit: "findings",
        target: 0,
    },
];

pub const L1_SUBSTRATE_CRATES: &[&str] = &[
    "impromptu_turn",
    "impromptu_store",
    "impromptu_store_http",
    "impromptu_workspace",
    "impromptu_permissions",
    "impromptu_models",
    "impromptu_agents",
];
const CANONICAL_SHARED_EDGES: &[&str] = &[
    "assigned_to",
    "depends_on",
    "derived_from",
    "relates_to",
    "review_by",
    "superseded_by",
    "working_on",
    "replies_to",
    "promoted_to",
    "dismissed_by",
    "subtask_of",
    "blocks",
    "claims",
    "leads",
    "inbox_for",
    "awaits",
    "resolves",
];
const BANNED_EDGE_ALIASES: &[(&str, &str)] = &[
    ("reply_to", "replies_to"),
    ("promotes", "promoted_to"),
    ("dismisses", "dismissed_by"),
    ("step_of", "subtask_of"),
    ("supersedes", "superseded_by"),
];
const CANONICAL_SHARED_TAGS: &[&str] = &["status:", "priority:", "channel:"];

const OSS_TOP_LEVEL_DIRS: &[&str] = &[
    "agent",
    "clients",
    "core",
    "imp",
    "packages",
    "state",
    "ui",
    "eval",
    "mobile",
    "specs",
    "tools",
    "verifiers",
    "scripts",
    "docs",
    "skills",
    "target",
    ".git",
    ".github",
];

fn discover_stack_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            !name.starts_with('.')
                && !OSS_TOP_LEVEL_DIRS.contains(&name)
                && (p.join("plugins").is_dir()
                    || p.join("verifiers").join("arch_ratchet.toml").is_file())
        })
        .collect();
    out.sort();
    out
}

fn collect_stack_doctor_reports(root: &Path) -> Vec<HealthReport> {
    let mut reports = Vec::new();
    for sdir in discover_stack_dirs(root) {
        let vdir = sdir.join("verifiers");
        let Ok(entries) = fs::read_dir(&vdir) else {
            continue;
        };
        let mut scripts: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("doctor_") && n.ends_with(".sh"))
            })
            .collect();
        scripts.sort();
        for script in scripts {
            let rel_script = script
                .strip_prefix(root)
                .unwrap_or(&script)
                .to_string_lossy()
                .replace('\\', "/");
            let suite_id = script
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("stack-doctor")
                .to_string();
            let make_fail_report = |summary: String, detail: String| HealthReport {
                schema_version: HEALTH_REPORT_SCHEMA_VERSION,
                suite_id: suite_id.clone(),
                kind: "architecture".to_string(),
                status: HealthStatus::Fail,
                metrics: Vec::new(),
                violations: vec![HealthViolation {
                    fingerprint: fingerprint("G12", &rel_script, &summary),
                    gate_id: "G12".to_string(),
                    severity: HealthSeverity::Error,
                    summary,
                    path: rel_script.clone(),
                    line: None,
                    detail,
                }],
            };
            let output = match std::process::Command::new(&script)
                .arg("--root")
                .arg(root)
                .arg("--json")
                .output()
            {
                Ok(out) => out,
                Err(e) => {
                    reports.push(make_fail_report(
                        format!("stack doctor `{rel_script}` failed to execute: {e}"),
                        String::new(),
                    ));
                    continue;
                }
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            match serde_json::from_str::<HealthReport>(&stdout) {
                Ok(rep) => reports.push(rep),
                Err(e) if !output.status.success() => {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    reports.push(make_fail_report(
                        format!(
                            "stack doctor `{rel_script}` exited {:?} without valid HealthReport JSON: {e}",
                            output.status.code()
                        ),
                        stderr,
                    ));
                }
                Err(e) => {
                    reports.push(make_fail_report(
                        format!(
                            "stack doctor `{rel_script}` emitted invalid HealthReport JSON: {e}"
                        ),
                        stdout.trim().to_string(),
                    ));
                }
            }
        }
    }
    reports
}

/// Executes gates `G1–G11` against `opts.root` and evaluates monotonic baselines.
pub fn run_arch_check(opts: &ArchCheckOptions) -> Result<HealthReport, String> {
    let root = opts
        .root
        .canonicalize()
        .unwrap_or_else(|_| opts.root.clone());
    let baselines = load_ratchet_baselines(&root, opts.ratchet.as_deref(), opts.stack)?;
    let plugins = discover_workspace_plugins(&root, opts.stack)?;
    let builtins = parse_builtin_plugin_names(&root);
    let mut non_plugin_prod: Vec<(String, String)> = Vec::new();
    for top in [
        "core/src",
        "imp/src",
        "clients/web/src",
        "clients/web/manifest/src",
        "tools/eval/src",
    ] {
        non_plugin_prod.extend(collect_prod_rs_files(&root, &root.join(top)));
    }
    if opts.stack {
        for sdir in discover_stack_dirs(&root) {
            if let Ok(entries) = fs::read_dir(&sdir) {
                let mut subs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                subs.sort();
                for sub in subs {
                    if sub.is_dir() && sub.file_name().and_then(|n| n.to_str()) == Some("plugins") {
                        if let Ok(p_entries) = fs::read_dir(&sub) {
                            let mut top_rs: Vec<PathBuf> = p_entries
                                .flatten()
                                .map(|e| e.path())
                                .filter(|p| {
                                    p.is_file()
                                        && p.extension().is_some_and(|e| e == "rs")
                                        && !p.file_name().and_then(|n| n.to_str()).is_some_and(
                                            |n| n == "tests.rs" || n.ends_with("_test.rs"),
                                        )
                                })
                                .collect();
                            top_rs.sort();
                            for rs_path in top_rs {
                                if let Ok(body) = fs::read_to_string(&rs_path) {
                                    let rel = rs_path
                                        .strip_prefix(&root)
                                        .unwrap_or(&rs_path)
                                        .to_string_lossy()
                                        .replace('\\', "/");
                                    non_plugin_prod.push((rel, body));
                                }
                            }
                        }
                    } else if sub.is_dir() && sub.join("src").is_dir() {
                        non_plugin_prod.extend(collect_prod_rs_files(&root, &sub.join("src")));
                    }
                }
            }
        }
    }
    let mut counts: BTreeMap<&'static str, u64> = METRIC_SPECS.iter().map(|m| (m.id, 0)).collect();
    let mut violations = Vec::new();

    check_g1_dag(&root, &plugins, &mut counts, &mut violations);
    check_g2_manifests(&root, &plugins, &builtins, &mut counts, &mut violations);
    check_g3_tools_and_groups(
        &root,
        &plugins,
        &non_plugin_prod,
        &mut counts,
        &mut violations,
    );
    check_g4_edges_and_tags(&plugins, &non_plugin_prod, &mut counts, &mut violations);
    check_g5_g6_isolation_and_schemas(&root, &plugins, &mut counts, &mut violations);
    check_g7_orm_tables(
        &root,
        &plugins,
        &non_plugin_prod,
        &mut counts,
        &mut violations,
    );
    check_g8_ui_manifests(&root, &plugins, &mut counts, &mut violations);
    check_g9_dead_surfaces(
        &root,
        &plugins,
        &builtins,
        &non_plugin_prod,
        opts.stack,
        &mut counts,
        &mut violations,
    );
    check_g10_budgets(&root, &mut counts);
    check_g11_doc_sync(&root, &plugins, &builtins, &mut counts, &mut violations);

    let mut regressed = false;
    let mut above_target = false;
    let mut metrics: Vec<HealthMetric> = METRIC_SPECS
        .iter()
        .map(|spec| {
            let value = *counts.get(spec.id).unwrap_or(&0);
            let baseline = baselines
                .as_ref()
                .and_then(|b| b.get(spec.id).copied())
                .unwrap_or(spec.target);
            if value > baseline {
                regressed = true;
            }
            if value > spec.target {
                above_target = true;
            }
            HealthMetric {
                id: spec.id.to_string(),
                label: spec.label.to_string(),
                value,
                unit: spec.unit.to_string(),
                direction: MetricDirection::Down,
                baseline,
                target: spec.target,
            }
        })
        .collect();

    if opts.stack {
        for srep in collect_stack_doctor_reports(&root) {
            if srep.status == HealthStatus::Fail {
                regressed = true;
            } else if srep.status == HealthStatus::Warn {
                above_target = true;
            }
            for sm in srep.metrics {
                let is_reg = match sm.direction {
                    MetricDirection::Down => sm.value > sm.baseline,
                    MetricDirection::Up => sm.value < sm.baseline,
                };
                if is_reg {
                    regressed = true;
                }
                metrics.push(sm);
            }
            violations.extend(srep.violations);
        }
    }

    violations.sort_by(|a, b| {
        a.gate_id
            .cmp(&b.gate_id)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.unwrap_or(0).cmp(&b.line.unwrap_or(0)))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });

    let status = if regressed {
        HealthStatus::Fail
    } else if above_target || !violations.is_empty() {
        HealthStatus::Warn
    } else {
        HealthStatus::Pass
    };

    Ok(HealthReport {
        schema_version: HEALTH_REPORT_SCHEMA_VERSION,
        suite_id: if opts.stack { "arch-stack" } else { "arch" }.to_string(),
        kind: "architecture".to_string(),
        status,
        metrics,
        violations,
    })
}

/// Renders a concise human-readable report for `imp inspect arch`.
pub fn render_arch_text(report: &HealthReport, verbose: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "arch ({}) status: {}\n",
        report.suite_id,
        report.status.as_str().to_uppercase()
    ));
    out.push_str("metrics:\n");
    for m in &report.metrics {
        let marker = match m.direction {
            MetricDirection::Down => {
                if m.value > m.baseline {
                    "REGRESSED"
                } else if m.value < m.baseline {
                    "IMPROVED"
                } else {
                    "ok"
                }
            }
            MetricDirection::Up => {
                if m.value < m.baseline {
                    "REGRESSED"
                } else if m.value > m.baseline {
                    "IMPROVED"
                } else {
                    "ok"
                }
            }
        };
        out.push_str(&format!(
            "  - {:<36} {:>5} {} (baseline {}, target {}) [{}]\n",
            m.id, m.value, m.unit, m.baseline, m.target, marker
        ));
    }
    let tightenable = report.tightenable_metrics();
    if !tightenable.is_empty() {
        out.push_str("ratchet tighten hints:\n");
        for (id, base, val) in tightenable {
            out.push_str(&format!("  * {id}: baseline {base} -> {val}\n"));
        }
    }
    if verbose || report.status == HealthStatus::Fail {
        out.push_str(&format!("violations ({}):\n", report.violations.len()));
        for v in &report.violations {
            let loc = match v.line {
                Some(line) => format!("{}:{line}", v.path),
                None => v.path.clone(),
            };
            out.push_str(&format!(
                "  [{} {}] {loc} — {} ({})\n",
                v.gate_id,
                match v.severity {
                    HealthSeverity::Error => "ERR",
                    HealthSeverity::Warning => "WARN",
                    HealthSeverity::Info => "INFO",
                },
                v.summary,
                v.fingerprint
            ));
        }
    } else {
        out.push_str(&format!(
            "violations: {} baselined findings (pass --verbose or --json to list)\n",
            report.violations.len()
        ));
    }
    out
}

fn load_ratchet_baselines(
    root: &Path,
    explicit: Option<&Path>,
    stack: bool,
) -> Result<Option<BTreeMap<String, u64>>, String> {
    let path = match explicit {
        Some(p) => {
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            };
            if !resolved.is_file() {
                return Err(format!("ratchet file not found: {}", resolved.display()));
            }
            resolved
        }
        None => {
            let def = root.join("tools/verify/arch_ratchet.toml");
            if !def.is_file() {
                return Ok(None);
            }
            def
        }
    };
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read ratchet {}: {e}", path.display()))?;
    let val: toml::Value =
        parse_toml_str(&raw).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
    let mut base = if val.get("metrics").is_some() {
        let parsed: ArchRatchetFile = val
            .try_into()
            .map_err(|e| format!("invalid ratchet schema in {}: {e}", path.display()))?;
        parsed.metrics
    } else {
        let mut flat = BTreeMap::new();
        if let Some(tbl) = val.as_table() {
            for (k, v) in tbl {
                if k == "schema_version" {
                    continue;
                }
                if let Some(n) = v.as_integer().and_then(|n| u64::try_from(n).ok()) {
                    flat.insert(k.clone(), n);
                }
            }
        }
        flat
    };
    if stack && explicit.is_none() {
        for sdir in discover_stack_dirs(root) {
            let sratchet = sdir.join("verifiers").join("arch_ratchet.toml");
            if sratchet.is_file() {
                let sraw = fs::read_to_string(&sratchet)
                    .map_err(|e| format!("failed to read ratchet {}: {e}", sratchet.display()))?;
                let parsed: ArchRatchetFile = parse_toml_str(&sraw).map_err(|e| {
                    format!("invalid ratchet schema in {}: {e}", sratchet.display())
                })?;
                for (k, v) in parsed.stack_metrics {
                    base.insert(k, v);
                }
            }
        }
    }
    Ok(Some(base))
}

fn fingerprint(gate_id: &str, path: &str, subject: &str) -> String {
    let mut h = Sha256::new();
    h.update(gate_id.as_bytes());
    h.update(b"\0");
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(subject.as_bytes());
    let digest = h.finalize();
    hex::encode(&digest[..8])
}

struct ViolationInput<'a> {
    gate_id: &'a str,
    severity: HealthSeverity,
    path: String,
    line: Option<usize>,
    subject: &'a str,
    summary: String,
    detail: &'a str,
}

fn push_violation(violations: &mut Vec<HealthViolation>, input: ViolationInput<'_>) {
    let fp = fingerprint(input.gate_id, &input.path, input.subject);
    violations.push(HealthViolation {
        fingerprint: fp,
        gate_id: input.gate_id.to_string(),
        severity: input.severity,
        summary: input.summary,
        path: input.path,
        line: input.line,
        detail: input.detail.to_string(),
    });
}

fn inc(counts: &mut BTreeMap<&'static str, u64>, key: &'static str) {
    if let Some(v) = counts.get_mut(key) {
        *v += 1;
    }
}

fn discover_workspace_plugins(root: &Path, stack: bool) -> Result<Vec<LoadedPlugin>, String> {
    let mut dirs: Vec<(&'static str, PathBuf)> = Vec::new();
    let agent_dir = root.join("agent");
    if agent_dir.is_dir()
        && (!agent_dir.join("package.toml").is_file() || agent_dir.join("plugin.toml").is_file())
    {
        dirs.push(("oss", agent_dir));
    }
    collect_plugin_dirs(&root.join("packages"), "oss", &mut dirs);
    collect_plugin_dirs(&root.join("state"), "oss", &mut dirs);
    if stack {
        for sdir in discover_stack_dirs(root) {
            let stack_plugins = sdir.join("plugins");
            if stack_plugins.is_dir() {
                collect_plugin_dirs(&stack_plugins, "stack", &mut dirs);
            }
        }
    }
    let mut out = Vec::with_capacity(dirs.len());
    for (layer, dir) in dirs {
        let dir_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let rel_dir = rel_path(root, &dir);
        let cargo_path = dir.join("Cargo.toml");
        let (cargo_name, cargo_deps) = if cargo_path.is_file() {
            parse_cargo_package_and_deps(&cargo_path)?
        } else {
            (None, Vec::new())
        };
        let manifest_path = dir.join("plugin.toml");
        let has_manifest = manifest_path.is_file();
        let (manifest, arch_meta, raw_toml) = if has_manifest {
            let raw = fs::read_to_string(&manifest_path)
                .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
            let pm: PluginManifest = parse_toml_str(&raw)
                .map_err(|e| format!("invalid manifest {}: {e}", manifest_path.display()))?;
            let am: ManifestArchMeta = parse_toml_str(&raw)
                .map_err(|e| format!("invalid manifest meta {}: {e}", manifest_path.display()))?;
            let rv: toml::Value = parse_toml_str(&raw)
                .map_err(|e| format!("invalid TOML {}: {e}", manifest_path.display()))?;
            (Some(pm), am, Some(rv))
        } else {
            (None, ManifestArchMeta::default(), None)
        };
        let ui_dir = dir.join("ui");
        let has_ui_dir = ui_dir.is_dir()
            && fs::read_dir(&ui_dir)
                .map(|mut rd| rd.next().is_some())
                .unwrap_or(false);
        let prod_rs = collect_prod_rs_files(root, &dir.join("src"));
        out.push(LoadedPlugin {
            layer,
            dir_name,
            rel_dir,
            cargo_name,
            cargo_deps,
            has_manifest,
            manifest,
            arch_meta,
            raw_toml,
            has_ui_dir,
            prod_rs,
        });
    }
    Ok(out)
}

fn collect_plugin_dirs(base: &Path, layer: &'static str, out: &mut Vec<(&'static str, PathBuf)>) {
    let Ok(rd) = fs::read_dir(base) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    entries.sort();
    for p in entries {
        // Skip standalone v2 `package.toml` dirs (`packages/{imp,insights,media}`);
        // unmanifested `packages/<x>/` dirs still surface so G2 fails closed.
        if layer == "oss" && p.join("package.toml").is_file() && !p.join("plugin.toml").is_file() {
            continue;
        }
        out.push((layer, p));
    }
}

fn parse_cargo_package_and_deps(path: &Path) -> Result<(Option<String>, Vec<String>), String> {
    let raw =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let val: toml::Value =
        parse_toml_str(&raw).map_err(|e| format!("invalid Cargo.toml {}: {e}", path.display()))?;
    let pkg_name = val
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_string);
    let mut deps = Vec::new();
    let collect_dep_table = |tbl: &toml::map::Map<String, toml::Value>, out: &mut Vec<String>| {
        for (k, v) in tbl {
            let dep_pkg = v
                .as_table()
                .and_then(|t| t.get("package"))
                .and_then(|p| p.as_str())
                .unwrap_or(k.as_str());
            out.push(dep_pkg.to_string());
        }
    };
    if let Some(tbl) = val.get("dependencies").and_then(|d| d.as_table()) {
        collect_dep_table(tbl, &mut deps);
    }
    if let Some(targets) = val.get("target").and_then(|t| t.as_table()) {
        for cfg_val in targets.values() {
            if let Some(tbl) = cfg_val.get("dependencies").and_then(|d| d.as_table()) {
                collect_dep_table(tbl, &mut deps);
            }
        }
    }
    deps.sort();
    deps.dedup();
    Ok((pkg_name, deps))
}

fn collect_prod_rs_files(root: &Path, src_dir: &Path) -> Vec<(String, String)> {
    let mut files = Vec::new();
    walk_rs(src_dir, &mut files, false);
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            let rel = rel_path(root, &p);
            if rel.ends_with("_test.rs") || rel.contains("/tests/") || rel.ends_with("/tests.rs") {
                return None;
            }
            fs::read_to_string(&p).ok().map(|body| (rel, body))
        })
        .collect()
}

fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>, include_tests: bool) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | "node_modules" | ".git" | ".jj" | "benches") {
                continue;
            }
            if !include_tests && name == "tests" {
                continue;
            }
            walk_rs(&p, out, include_tests);
        } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn parse_builtin_plugin_names(root: &Path) -> BTreeSet<String> {
    let path = root.join("imp/src/builtins.rs");
    let Ok(raw) = fs::read_to_string(&path) else {
        return BTreeSet::new();
    };
    let mut out = BTreeSet::new();
    let Some(start) = raw.find("OSS_BUILTIN_PLUGIN_NAMES") else {
        return out;
    };
    let rest = &raw[start..];
    let Some(open) = rest.find('&') else {
        return out;
    };
    let Some(close) = rest[open..].find("];") else {
        return out;
    };
    let body = strip_outer_attributes(&rest[open..open + close]);
    for q in extract_quoted_strings(&body) {
        out.insert(q);
    }
    out
}

fn strip_outer_attributes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '#' && chars.peek() == Some(&'[') {
            chars.next();
            let mut depth = 1usize;
            while let Some(c) = chars.next() {
                match c {
                    '"' => {
                        while let Some(sc) = chars.next() {
                            if sc == '\\' {
                                let _ = chars.next();
                            } else if sc == '"' {
                                break;
                            }
                        }
                    }
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }
        out.push(ch);
        if ch == '"' {
            while let Some(sc) = chars.next() {
                out.push(sc);
                if sc == '\\' {
                    if let Some(esc) = chars.next() {
                        out.push(esc);
                    }
                } else if sc == '"' {
                    break;
                }
            }
        }
    }
    out
}

fn extract_quoted_strings(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if ch == '"' {
            let mut buf = String::new();
            while let Some((_, c)) = chars.next() {
                if c == '\\' {
                    if let Some((_, esc)) = chars.next() {
                        buf.push(esc);
                    }
                    continue;
                }
                if c == '"' {
                    break;
                }
                buf.push(c);
            }
            out.push(buf);
        }
    }
    out
}

fn find_line_of(body: &str, needle: &str) -> Option<usize> {
    body.find(needle)
        .map(|pos| body[..pos].bytes().filter(|&b| b == b'\n').count() + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_arch_check_scans_ui_manifest_src_prod_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let manifest_src = tmp.path().join("clients/web/manifest/src");
        fs::create_dir_all(&manifest_src).expect("create clients/web/manifest/src");
        fs::write(
            manifest_src.join("stray_table.rs"),
            "const STRAY: TableSchema = TableSchema {\n    name: \"stray_manifest_items\",\n    version: 1,\n};\n",
        )
        .expect("write stray_table.rs");
        fs::write(
            manifest_src.join("stray_table_test.rs"),
            "const IGNORED: TableSchema = TableSchema {\n    name: \"ignored_test_items\",\n    version: 1,\n};\n",
        )
        .expect("write stray_table_test.rs");

        let report = run_arch_check(&ArchCheckOptions {
            root: tmp.path().to_path_buf(),
            check: true,
            stack: false,
            ratchet: None,
        })
        .expect("run_arch_check");

        let g7_paths: Vec<&str> = report
            .violations
            .iter()
            .filter(|v| v.gate_id == "G7")
            .map(|v| v.path.as_str())
            .collect();
        assert_eq!(g7_paths, vec!["clients/web/manifest/src/stray_table.rs"]);
        assert!(report.has_regression());
    }
}
