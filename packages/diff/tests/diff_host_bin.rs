//! Test-only NDJSON subprocess entrypoint wiring `impromptu_diff` with `DefaultPluginStoreHost`
//! (mirroring in-process host injection) for env-isolated armed-UDS, multi-store, and UI relay
//! integration test suites.

use impromptu_diff::run_stdio_plugin_with_host;
use impromptu_store::tools::DefaultPluginStoreHost;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    if let Err(err) = run_stdio_plugin_with_host(Arc::new(DefaultPluginStoreHost)).await {
        eprintln!("[impromptu-diff] fatal: {err}");
        std::process::exit(1);
    }
}
