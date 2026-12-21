//! Standalone `impromptu-speech2text` NDJSON plugin entrypoint.

use impromptu_core::plugin::{maybe_handle_build_info_flag, parse_config_cli_arg};
use impromptu_speech2text::run_stdio_plugin;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    let cfg = parse_config_cli_arg(std::env::args());
    if let Err(e) = run_stdio_plugin(cfg.as_deref()).await {
        eprintln!("[speech2text] {e}");
        std::process::exit(1);
    }
}
