//! Standalone `impromptu-telemetry` NDJSON plugin entrypoint.

use impromptu_host::plugin::{maybe_handle_build_info_flag, parse_config_cli_arg};
use impromptu_telemetry::run_stdio_plugin;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    let cfg = parse_config_cli_arg(std::env::args());
    if let Err(e) = run_stdio_plugin(cfg.as_deref()).await {
        eprintln!("[telemetry] {e}");
        std::process::exit(1);
    }
}
