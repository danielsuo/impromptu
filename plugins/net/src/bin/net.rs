//! Standalone `impromptu-net` NDJSON plugin entrypoint.

use impromptu_host::plugin::{maybe_handle_build_info_flag, parse_config_cli_arg};
use impromptu_net::run_stdio_plugin_with_opts;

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
