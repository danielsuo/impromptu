//! Test-only NDJSON subprocess entrypoint wiring `CronRuntime` with `DefaultPluginStoreHost`
//! (mirroring `imp/src/builtins.rs` in-process injection) for env-isolated armed-UDS and
//! multi-store `rpc_contract_test` suites.

use impromptu_automations::run_stdio_plugin_with_host;
use impromptu_store::tools::DefaultPluginStoreHost;
use std::path::PathBuf;
use std::sync::Arc;

fn parse_config_cli_arg<I>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = String>,
{
    let mut take_next = false;
    for arg in args.into_iter().skip(1) {
        if take_next {
            return Some(PathBuf::from(arg));
        }
        if arg == "--config" {
            take_next = true;
        } else if let Some(rest) = arg.strip_prefix("--config=").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cfg = parse_config_cli_arg(std::env::args());
    if let Err(e) =
        run_stdio_plugin_with_host(cfg.as_deref(), Arc::new(DefaultPluginStoreHost)).await
    {
        eprintln!("[cron] {e}");
        std::process::exit(1);
    }
}
