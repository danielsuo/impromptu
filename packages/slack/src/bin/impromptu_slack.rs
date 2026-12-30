//! Standalone out-of-process JSON-RPC stdio server for the `slack` plugin (`impromptu-slack`).

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_slack::run_stdio_plugin().await {
        eprintln!("[impromptu-slack] fatal: {}", impromptu_slack::redact_slack_text(&err));
        std::process::exit(1);
    }
}
