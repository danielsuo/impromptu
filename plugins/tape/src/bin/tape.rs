//! Standalone `impromptu-tape` NDJSON plugin and diagnostics CLI entrypoint.

use impromptu_core::plugin::maybe_handle_build_info_flag;
use impromptu_tape::stdio_plugin::run_stdio_plugin;
use impromptu_tape::{diagnose_friction, format_friction_report, FrictionDiagnosisInput};

const DIAGNOSE_USAGE: &str = "Usage: impromptu-tape diagnose-friction [--store <PATH>] [--tape <PATH>] [--agent <ID>] [--since-seq <N>] [--limit <N>] [--max-suggestions <N>] [--max-tips <N>] [--json]";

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
                input.after_seq = next_val(i)?
                    .parse()
                    .map_err(|e| format!("invalid --since-seq: {e}"))?;
                i += 2;
            }
            "--limit" => {
                input.limit = next_val(i)?.parse().map_err(|e| format!("invalid --limit: {e}"))?;
                i += 2;
            }
            "--max-suggestions" => {
                input.max_suggestions = next_val(i)?
                    .parse()
                    .map_err(|e| format!("invalid --max-suggestions: {e}"))?;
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
                        eprintln!("[tape] {e}");
                        std::process::exit(2);
                    }
                }
            }
            Err(e) => {
                eprintln!("[tape] {e}");
                std::process::exit(2);
            }
        }
    }
    if let Err(e) = run_stdio_plugin().await {
        eprintln!("[tape] {e}");
        std::process::exit(1);
    }
}
