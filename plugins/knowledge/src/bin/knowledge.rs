//! Standalone `impromptu-knowledge` NDJSON plugin entrypoint.

use impromptu_host::plugin::maybe_handle_build_info_flag;
use impromptu_knowledge::run_stdio_plugin;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    if let Err(e) = run_stdio_plugin().await {
        eprintln!("[knowledge] {e}");
        std::process::exit(1);
    }
}
