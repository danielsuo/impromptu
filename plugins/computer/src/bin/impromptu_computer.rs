//! Standalone `impromptu-computer` NDJSON JSON-RPC plugin entrypoint.

use impromptu_core::plugin::{maybe_handle_build_info_flag, parse_config_cli_arg};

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
