//! Out-of-process JSON-RPC v1 server binary (`impromptu-agents`) for `packages/agents`,
//! plus `--hook-relay <hook_dir> [hook_event]` AF_UNIX hook forwarder for ephemeral `hook.sh`.

use std::path::Path;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    if let Some(first) = args.next() {
        if first == "--hook-relay" {
            let Some(dir) = args.next() else {
                eprintln!("impromptu-agents --hook-relay: missing <hook_dir>");
                std::process::exit(2);
            };
            let hook_event = args.next().unwrap_or_default();
            let code =
                impromptu_agents::hook_bridge::run_hook_relay_cli(Path::new(&dir), &hook_event)
                    .await;
            std::process::exit(code);
        }
    }
    if let Err(err) = impromptu_agents::run_stdio_plugin().await {
        eprintln!("impromptu-agents: {err}");
        std::process::exit(1);
    }
}
