//! Test-only NDJSON subprocess entrypoint wiring `impromptu_views` with `DefaultPluginStoreHost`
//! (mirroring in-process host injection) for env-isolated armed-UDS and multi-store
//! `rpc_contract_test` suites.

use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_views::run_stdio_plugin_with_host;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    if let Err(err) = run_stdio_plugin_with_host(Arc::new(DefaultPluginStoreHost)).await {
        eprintln!("[impromptu-views] fatal: {err}");
        std::process::exit(1);
    }
}
