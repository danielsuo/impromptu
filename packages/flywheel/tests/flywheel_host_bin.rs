//! Test-only NDJSON subprocess entrypoint wiring `impromptu_flywheel` with
//! `DefaultPluginStoreHost` (mirroring `imp/src/builtins.rs` in-process injection) for
//! host-backed UDS/multi-store and UI control/triage API integration suites.

use impromptu_flywheel::run_stdio_plugin_with_host;
use impromptu_store::tools::DefaultPluginStoreHost;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let host = Arc::new(DefaultPluginStoreHost);
    let res = if !args.is_empty() {
        impromptu_flywheel::cli::run_cli_from_args_with_host(&args, false, Some(host)).await
    } else {
        run_stdio_plugin_with_host(host).await
    };
    if let Err(err) = res {
        eprintln!("flywheel_host_bin: {err}");
        std::process::exit(1);
    }
}
