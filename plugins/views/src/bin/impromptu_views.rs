//! Standalone out-of-process JSON-RPC stdio server for the `views` plugin (`impromptu-views`).

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_views::run_stdio_plugin().await {
        eprintln!("[impromptu-views] fatal: {err}");
        std::process::exit(1);
    }
}
