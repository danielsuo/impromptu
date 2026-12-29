//! Standalone out-of-process JSON-RPC stdio server for the `github` plugin (`impromptu-github`).

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_github::run_stdio_plugin().await {
        eprintln!("[impromptu-github] fatal: {err}");
        std::process::exit(1);
    }
}
