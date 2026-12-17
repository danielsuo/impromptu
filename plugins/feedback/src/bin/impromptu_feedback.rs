//! Standalone out-of-process JSON-RPC stdio server for the `feedback` and
//! `feedback_flywheel` plugins (`impromptu-feedback`).

#[tokio::main]
async fn main() {
    if impromptu_host::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_feedback::run_stdio_plugin().await {
        eprintln!("[impromptu-feedback] fatal: {err}");
        std::process::exit(1);
    }
}
