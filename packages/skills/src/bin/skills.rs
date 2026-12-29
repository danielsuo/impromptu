//! Standalone `impromptu-skills` NDJSON plugin entrypoint.

use impromptu_core::plugin::maybe_handle_build_info_flag;
use impromptu_skills::plugin::run_stdio_plugin;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    if let Err(e) = run_stdio_plugin().await {
        eprintln!("[skills] {e}");
        std::process::exit(1);
    }
}
