//! Test-only NDJSON subprocess entrypoint wiring `impromptu_tasks` with `DefaultPluginStoreHost`
//! (mirroring `imp/src/builtins.rs` in-process injection) for env-isolated armed-UDS and
//! multi-store `oop_parity_test` suites.
#![forbid(unsafe_code)]

use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_tasks::run_stdio_plugin_with_host;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    if let Err(err) = run_stdio_plugin_with_host(Arc::new(DefaultPluginStoreHost)).await {
        eprintln!("[impromptu-tasks] fatal: {err}");
        std::process::exit(1);
    }
}
