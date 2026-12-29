//! Out-of-process JSON-RPC v1 server binary (`impromptu-acp`) for `packages/acp`.

#[tokio::main]
async fn main() {
    if let Err(err) = impromptu_acp::run_stdio_plugin().await {
        eprintln!("impromptu-acp: {err}");
        std::process::exit(1);
    }
}
