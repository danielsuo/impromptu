//! Standalone `impromptu-net` NDJSON plugin entrypoint.

use impromptu_core::plugin::maybe_handle_build_info_flag;
use impromptu_net::run_stdio_plugin_with_opts;
use std::path::PathBuf;

fn parse_config_cli_arg<I: IntoIterator<Item = String>>(args: I) -> Option<PathBuf> {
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
    let defer_listen = args.iter().any(|a| a == "--defer-listen");
    let cfg = parse_config_cli_arg(args);
    if let Err(e) = run_stdio_plugin_with_opts(cfg.as_deref(), defer_listen).await {
        eprintln!("[net] {e}");
        std::process::exit(1);
    }
}
