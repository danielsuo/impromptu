//! CI & local compatibility sweep, deterministic auto-fix patcher, and issue payload generator.

mod check;
mod patch;
mod sweep;

use super::plugin_check::collect_manifest_dirs;
use super::plugin_compat_schema::{
    check_protocol_schema_compatible, CompatFinding, Severity,
};
use super::plugin_registry::{load_and_validate_registry, resolve_registry_path};
use check::{check_plugin_dir, find_baseline_schema_path};
use patch::{build_issue_payload, build_unified_diff};
use crate::runtime::write_file_atomic;
use impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION;
use impromptu_core::rpc::MethodSpec;
use impromptu_turn::plugin::protocol_schema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use sweep::{next_unique_stem, sweep_registry_entry};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatPluginReport {
    pub plugin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_target: Option<String>,
    pub manifest: String,
    pub ok: bool,
    pub live_probed: bool,
    pub findings: Vec<CompatFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchProposal {
    pub plugin: String,
    pub manifest_path: String,
    pub applied: bool,
    pub unified_diff: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuePayload {
    pub plugin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_target: Option<String>,
    pub title: String,
    pub labels: Vec<String>,
    pub severity: Severity,
    pub findings: Vec<CompatFinding>,
    pub repro_cmd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_preview: Option<String>,
    pub body_markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatSweepReport {
    pub ok: bool,
    pub rpc_version: u32,
    pub schema_compatible: bool,
    pub schema_errors: Vec<String>,
    pub plugins_checked: usize,
    pub errors_count: usize,
    pub warnings_count: usize,
    pub plugins: Vec<CompatPluginReport>,
    pub patches: Vec<PatchProposal>,
    pub issues: Vec<IssuePayload>,
}

#[derive(Debug, Clone)]
pub struct CompatArgs {
    pub target: Option<String>,
    pub all: bool,
    pub registry: Option<PathBuf>,
    pub fetch: bool,
    pub live: bool,
    pub baseline_schema: Option<PathBuf>,
    pub emit_patch: Option<PathBuf>,
    pub apply: bool,
    pub emit_issues: Option<PathBuf>,
    pub json_out: bool,
}

struct CompatCollector<'a> {
    args: &'a CompatArgs,
    plugins: Vec<CompatPluginReport>,
    patches: Vec<PatchProposal>,
    issues: Vec<IssuePayload>,
    used_stems: BTreeSet<String>,
}

impl<'a> CompatCollector<'a> {
    fn new(args: &'a CompatArgs) -> Self {
        Self {
            args,
            plugins: Vec::new(),
            patches: Vec::new(),
            issues: Vec::new(),
            used_stems: BTreeSet::new(),
        }
    }

    fn process(
        &mut self,
        report: CompatPluginReport,
        patch_cand: Option<(String, String, PathBuf)>,
        writable: bool,
    ) -> Result<(), String> {
        let stem = next_unique_stem(&report.plugin, &mut self.used_stems);
        let mut patch_preview = None;
        if let Some((old_raw, fixed_toml, mpath)) = patch_cand {
            let label = format!("{stem}/plugin.toml");
            let diff = build_unified_diff(&label, &old_raw, &fixed_toml);
            if !diff.is_empty() {
                patch_preview = Some(diff.clone());
                let mut applied = false;
                if self.args.apply && writable {
                    write_file_atomic(&mpath, fixed_toml.as_bytes())?;
                    applied = true;
                }
                let mut patch_file = None;
                if let Some(pdir) = &self.args.emit_patch {
                    let out_path = pdir.join(format!("{stem}.patch"));
                    write_file_atomic(&out_path, diff.as_bytes())?;
                    patch_file = Some(out_path.display().to_string());
                }
                self.patches.push(PatchProposal {
                    plugin: report.plugin.clone(),
                    manifest_path: mpath.display().to_string(),
                    applied,
                    unified_diff: diff,
                    patch_file,
                });
            }
        }

        if !report.findings.is_empty() {
            let mut issue = build_issue_payload(&report, patch_preview, self.args.live);
            if let Some(idir) = &self.args.emit_issues {
                let json_path = idir.join(format!("{stem}.issue.json"));
                let md_path = idir.join(format!("{stem}.issue.md"));
                let json_s = serde_json::to_string_pretty(&issue).map_err(|e| e.to_string())?;
                write_file_atomic(&json_path, format!("{json_s}\n").as_bytes())?;
                write_file_atomic(&md_path, issue.body_markdown.as_bytes())?;
                issue.issue_file = Some(json_path.display().to_string());
            }
            self.issues.push(issue);
        }
        self.plugins.push(report);
        Ok(())
    }
}

fn resolve_local_targets(args: &CompatArgs, cfg: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let mut local_targets: Vec<PathBuf> = Vec::new();
    if let Some(t) = args.target.as_deref() {
        let p = Path::new(t);
        if p.is_file() {
            local_targets.push(p.parent().map(Path::to_path_buf).unwrap_or_else(|| p.to_path_buf()));
        } else if p.is_dir() && p.join("plugin.toml").is_file() {
            local_targets.push(p.to_path_buf());
        } else {
            local_targets = collect_manifest_dirs(Some(t), args.all, cfg)?;
        }
    } else if args.all {
        local_targets = collect_manifest_dirs(None, true, cfg)?;
    } else if args.registry.is_none() {
        let cwd = std::env::current_dir().map_err(|e| format!("cwd: {e}"))?;
        if cwd.join("plugin.toml").is_file() {
            local_targets.push(cwd);
        } else if let Ok(dirs) = collect_manifest_dirs(None, true, cfg) {
            local_targets = dirs;
        }
    }
    Ok(local_targets)
}

fn render_compat_sweep(sweep: &CompatSweepReport, json_out: bool) -> Result<(), String> {
    if json_out {
        return super::style::print_json(sweep);
    }
    let t = super::style::Theme::stdout();
    let te = super::style::Theme::stderr();
    let g = t.glyphs();
    let ge = te.glyphs();
    if sweep.schema_compatible {
        println!("{} core::rpc v{} schema compatibility verified", t.ok(g.ok), sweep.rpc_version);
    } else {
        for e in &sweep.schema_errors {
            eprintln!("{} schema: {e}", te.err(ge.err));
        }
    }
    for p in &sweep.plugins {
        if p.findings.is_empty() {
            println!("{} {} {} {}", t.ok(g.ok), t.bold(&p.plugin), t.dim(g.dash), t.dim(&p.manifest));
        } else {
            let marker = if p.ok { te.warn(ge.warn) } else { te.err(ge.err) };
            eprintln!("{marker} {} {} {}", te.bold(&p.plugin), te.dim(ge.dash), te.dim(&p.manifest));
            for f in &p.findings {
                eprintln!("  - [{}] {}", te.accent(&f.path), f.message);
            }
        }
    }
    if !sweep.patches.is_empty() {
        println!(
            "Generated {} auto-fix patch(es) ({} applied).",
            sweep.patches.len(),
            sweep.patches.iter().filter(|p| p.applied).count()
        );
    }
    if !sweep.issues.is_empty() {
        println!("Generated {} structured issue payload(s).", sweep.issues.len());
    }
    Ok(())
}

fn assembled_protocol_schema(extra_rpc_methods: &[MethodSpec]) -> Result<Value, String> {
    let mut schema = protocol_schema();
    let Some(methods) = schema.get_mut("rpc_methods").and_then(Value::as_array_mut) else {
        return Ok(schema);
    };
    let mut seen: BTreeSet<String> = methods
        .iter()
        .filter_map(|m| m.get("method").and_then(Value::as_str).map(str::to_string))
        .collect();
    for spec in crate::builtins::oss_builtin_contract_methods()
        .into_iter()
        .chain(extra_rpc_methods.iter().cloned())
    {
        if seen.insert(spec.method.clone()) {
            methods.push(
                serde_json::to_value(spec)
                    .map_err(|e| format!("failed to serialize RPC MethodSpec: {e}"))?,
            );
        }
    }
    Ok(schema)
}

pub(super) async fn cmd_compat(
    args: &CompatArgs,
    cfg: Option<&Path>,
    extra_rpc_methods: &[MethodSpec],
) -> Result<(), String> {
    let host_schema = assembled_protocol_schema(extra_rpc_methods)?;
    let mut schema_errors = Vec::new();
    if let Some(baseline_path) = find_baseline_schema_path(args.baseline_schema.as_deref()) {
        let raw = std::fs::read_to_string(&baseline_path)
            .map_err(|e| format!("failed to read baseline schema {}: {e}", baseline_path.display()))?;
        let baseline: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid baseline schema JSON {}: {e}", baseline_path.display()))?;
        schema_errors.extend(check_protocol_schema_compatible(&baseline, &host_schema));
    }

    if args.apply && args.fetch {
        return Err(
            "cannot combine --apply with --fetch (remote repos must use --emit-patch for PR review)"
                .into(),
        );
    }

    let local_targets = resolve_local_targets(args, cfg)?;
    if let Some(dir) = &args.emit_patch {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    }
    if let Some(dir) = &args.emit_issues {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    }

    let mut seen_manifests = BTreeSet::new();
    let mut collector = CompatCollector::new(args);

    for dir in local_targets {
        let canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen_manifests.insert(canon) {
            continue;
        }
        let hint = dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin").to_string();
        let (rep, patch_cand) = check_plugin_dir(&dir, &hint, None, None, args.live).await;
        collector.process(rep, patch_cand, true)?;
    }

    let reg_path = if let Some(explicit) = args.registry.as_deref() {
        Some(resolve_registry_path(Some(explicit), cfg))
    } else if args.target.is_none() {
        let p = resolve_registry_path(None, cfg);
        p.is_file().then_some(p)
    } else {
        None
    };

    if let Some(rp) = reg_path {
        let reg = load_and_validate_registry(&rp)?;
        let pkg_paths = crate::pkg::PkgPaths::resolve(cfg);
        for entry in &reg.plugins {
            if let Some((rep, patch_cand, writable)) = sweep_registry_entry(
                entry,
                rp.parent(),
                &pkg_paths,
                args.fetch,
                args.live,
                &mut seen_manifests,
            )
            .await
            {
                collector.process(rep, patch_cand, writable)?;
            }
        }
    }

    let errors_count: usize = collector
        .plugins
        .iter()
        .flat_map(|p| p.findings.iter())
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warnings_count: usize = collector
        .plugins
        .iter()
        .flat_map(|p| p.findings.iter())
        .filter(|f| f.severity == Severity::Warning)
        .count();
    let schema_compatible = schema_errors.is_empty();
    let ok = schema_compatible && errors_count == 0;

    let sweep = CompatSweepReport {
        ok,
        rpc_version: CORE_PLUGIN_RPC_VERSION,
        schema_compatible,
        schema_errors,
        plugins_checked: collector.plugins.len(),
        errors_count,
        warnings_count,
        plugins: collector.plugins,
        patches: collector.patches,
        issues: collector.issues,
    };

    render_compat_sweep(&sweep, args.json_out)?;
    if ok {
        Ok(())
    } else {
        Err("imp pkg compat detected incompatibilities".into())
    }
}
