//! Out-of-process stdio JSON-RPC binary for `packages/media` (`impromptu-media`).

#![forbid(unsafe_code)]

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_media::run_stdio_plugin().await {
        eprintln!("[media] {err}");
        std::process::exit(1);
    }
}
