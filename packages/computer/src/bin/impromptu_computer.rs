//! Standalone `impromptu-computer` NDJSON JSON-RPC plugin entrypoint.

use impromptu_core::plugin::maybe_handle_build_info_flag;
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

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    let cfg = parse_config_cli_arg(std::env::args());
    if let Err(err) = impromptu_computer::run_stdio_plugin(cfg.as_deref()).await {
        eprintln!("[impromptu-computer] {err}");
        std::process::exit(1);
    }
}
