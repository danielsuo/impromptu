//! Out-of-process stdio JSON-RPC binary for the `flywheel` plugin.

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_flywheel::run_stdio_plugin().await {
        eprintln!("impromptu-flywheel: {err}");
        std::process::exit(1);
    }
}
