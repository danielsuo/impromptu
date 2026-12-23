//! Out-of-process stdio JSON-RPC binary for the `flywheel` plugin.

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        if let Err(err) = impromptu_flywheel::ui_fast::run_cli_from_args(&args, false).await {
            eprintln!("impromptu-flywheel: {err}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(err) = impromptu_flywheel::run_stdio_plugin().await {
        eprintln!("impromptu-flywheel: {err}");
        std::process::exit(1);
    }
}
