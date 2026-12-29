//! Standalone `impromptu-insights` NDJSON plugin and diagnostics CLI entrypoint.

#![forbid(unsafe_code)]

use impromptu_core::plugin::maybe_handle_build_info_flag;
use impromptu_insights::{
    collect_skill_telemetry, diagnose_friction, format_friction_report,
    format_skill_prune_audit_report, format_skill_telemetry_report, run_skill_prune_audit,
    run_stdio_plugin, FrictionDiagnosisInput, PruneAuditTrigger, SkillPruneAuditInput,
};

const DIAGNOSE_USAGE: &str = "Usage: impromptu-insights diagnose-friction [--store <PATH>] [--tape <PATH>] [--agent <ID>] [--since-seq <N>] [--limit <N>] [--max-suggestions <N>] [--max-tips <N>] [--json]";
const SKILL_TELEMETRY_USAGE: &str = "Usage: impromptu-insights skill-telemetry [--store <PATH>] [--tape <PATH>...] [--tape-dir <DIR>] [--repo <DIR>] [--skill-root <DIR>...] [--skills-manifest <FILE>...] [--agent <ID>] [--since-seq <N>] [--limit <N>] [--json]";
const SKILL_AUDIT_USAGE: &str = "Usage: impromptu-insights skill-prune-audit [--store <PATH>] [--tape <PATH>...] [--tape-dir <DIR>] [--repo <DIR>] [--skill-root <DIR>...] [--skills-manifest <FILE>...] [--agent <ID>] [--trigger on_demand|periodic|spare_quota|model_generation_upgrade] [--model-generation <GEN>] [--previous-model-generation <GEN>] [--min-sessions <N>] [--force] [--json]";

fn parse_skill_cli_args(
    args: &[String],
    is_audit: bool,
) -> Result<Option<(SkillPruneAuditInput, bool)>, String> {
    let mut input = SkillPruneAuditInput::default();
    let mut json_out = false;
    let mut i = 0usize;
    while i < args.len() {
        let flag = args[i].as_str();
        let next_val = |idx: usize| -> Result<String, String> {
            args.get(idx + 1).cloned().ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag {
            "--store" => {
                input.telemetry.store_path = Some(next_val(i)?);
                i += 2;
            }
            "--tape" => {
                input.telemetry.tape_paths.push(next_val(i)?);
                i += 2;
            }
            "--tape-dir" => {
                input.telemetry.tape_dir = Some(next_val(i)?);
                i += 2;
            }
            "--repo" => {
                input.telemetry.repo_root = Some(next_val(i)?);
                i += 2;
            }
            "--skill-root" => {
                input.telemetry.skill_roots.push(next_val(i)?);
                i += 2;
            }
            "--skills-manifest" => {
                input.telemetry.skills_manifests.push(next_val(i)?);
                i += 2;
            }
            "--agent" => {
                input.telemetry.agent_id = Some(next_val(i)?);
                i += 2;
            }
            "--since-seq" => {
                input.telemetry.after_seq =
                    next_val(i)?.parse().map_err(|e| format!("invalid --since-seq: {e}"))?;
                i += 2;
            }
            "--limit" => {
                input.telemetry.limit =
                    next_val(i)?.parse().map_err(|e| format!("invalid --limit: {e}"))?;
                i += 2;
            }
            "--trigger" if is_audit => {
                let raw = next_val(i)?;
                input.trigger = Some(match raw.as_str() {
                    "on_demand" => PruneAuditTrigger::OnDemand,
                    "periodic" => PruneAuditTrigger::Periodic,
                    "spare_quota" => PruneAuditTrigger::SpareQuota,
                    "model_generation_upgrade" => PruneAuditTrigger::ModelGenerationUpgrade,
                    _ => return Err(format!("invalid --trigger: {raw}")),
                });
                i += 2;
            }
            "--model-generation" if is_audit => {
                input.model_generation = Some(next_val(i)?);
                i += 2;
            }
            "--previous-model-generation" if is_audit => {
                input.previous_model_generation = Some(next_val(i)?);
                i += 2;
            }
            "--min-sessions" if is_audit => {
                input.min_sessions = Some(
                    next_val(i)?.parse().map_err(|e| format!("invalid --min-sessions: {e}"))?,
                );
                i += 2;
            }
            "--force" if is_audit => {
                input.force = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Some((input, json_out)))
}

enum DiagnoseCli {
    Help,
    Run(FrictionDiagnosisInput, bool),
}

fn parse_diagnose_args(args: &[String]) -> Result<DiagnoseCli, String> {
    let mut input = FrictionDiagnosisInput::default();
    let mut json_out = false;
    let mut i = 0usize;
    while i < args.len() {
        let flag = args[i].as_str();
        let next_val = |idx: usize| -> Result<String, String> {
            args.get(idx + 1).cloned().ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag {
            "--store" => {
                input.store_path = Some(next_val(i)?);
                i += 2;
            }
            "--tape" => {
                input.tape_path = Some(next_val(i)?);
                i += 2;
            }
            "--agent" => {
                input.agent_id = Some(next_val(i)?);
                i += 2;
            }
            "--since-seq" => {
                input.after_seq =
                    next_val(i)?.parse().map_err(|e| format!("invalid --since-seq: {e}"))?;
                i += 2;
            }
            "--limit" => {
                input.limit = next_val(i)?.parse().map_err(|e| format!("invalid --limit: {e}"))?;
                i += 2;
            }
            "--max-suggestions" => {
                input.max_suggestions =
                    next_val(i)?.parse().map_err(|e| format!("invalid --max-suggestions: {e}"))?;
                i += 2;
            }
            "--max-tips" => {
                input.max_tips =
                    next_val(i)?.parse().map_err(|e| format!("invalid --max-tips: {e}"))?;
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "-h" | "--help" => return Ok(DiagnoseCli::Help),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(DiagnoseCli::Run(input, json_out))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("diagnose-friction") {
        match parse_diagnose_args(&args[1..]) {
            Ok(DiagnoseCli::Help) => {
                println!("{DIAGNOSE_USAGE}");
                return;
            }
            Ok(DiagnoseCli::Run(inp, as_json)) => {
                match diagnose_friction(&inp).and_then(|rep| {
                    if as_json {
                        serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())
                    } else {
                        Ok(format_friction_report(&rep))
                    }
                }) {
                    Ok(out) => {
                        println!("{out}");
                        return;
                    }
                    Err(e) => {
                        eprintln!("[insights] {e}");
                        std::process::exit(2);
                    }
                }
            }
            Err(e) => {
                eprintln!("[insights] {e}");
                std::process::exit(2);
            }
        }
    }
    if let Some(sub @ ("skill-telemetry" | "skill-prune-audit")) = args.first().map(String::as_str)
    {
        let is_audit = sub == "skill-prune-audit";
        let res = parse_skill_cli_args(&args[1..], is_audit).and_then(|parsed| match parsed {
            None => {
                Ok(if is_audit { SKILL_AUDIT_USAGE } else { SKILL_TELEMETRY_USAGE }.to_string())
            }
            Some((inp, as_json)) if is_audit => {
                let rep = run_skill_prune_audit(&inp)?;
                if as_json {
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())
                } else {
                    Ok(format_skill_prune_audit_report(&rep))
                }
            }
            Some((inp, as_json)) => {
                let rep = collect_skill_telemetry(&inp.telemetry)?;
                if as_json {
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())
                } else {
                    Ok(format_skill_telemetry_report(&rep))
                }
            }
        });
        match res {
            Ok(out) => {
                println!("{out}");
                return;
            }
            Err(e) => {
                eprintln!("[insights] {e}");
                std::process::exit(2);
            }
        }
    }
    if let Err(e) = run_stdio_plugin().await {
        eprintln!("[insights] {e}");
        std::process::exit(1);
    }
}
