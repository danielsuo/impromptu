//! Standalone `impromptu-cron` NDJSON plugin and `automation` CLI entrypoint.

use impromptu_core::plugin::maybe_handle_build_info_flag;
use impromptu_automations::automation::run_automation_cli;
use impromptu_automations::run_stdio_plugin;
use std::path::PathBuf;

fn parse_config_cli_arg<I>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = String>,
{
    let mut take_next = false;
    for arg in args.into_iter().skip(1) {
        if take_next {
            return Some(PathBuf::from(arg));
        }
        if arg == "--config" {
            take_next = true;
        } else if let Some(rest) = arg.strip_prefix("--config=").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("automation") {
        match run_automation_cli(&args[2..]).await {
            Ok(out) => {
                println!("{out}");
                return;
            }
            Err(e) => {
                eprintln!("[cron automation] {e}");
                std::process::exit(1);
            }
        }
    }
    let cfg = parse_config_cli_arg(args);
    if let Err(e) = run_stdio_plugin(cfg.as_deref()).await {
        eprintln!("[cron] {e}");
        std::process::exit(1);
    }
}
