//! Out-of-process JSON-RPC v1 server binary (`impromptu-claude`) for `packages/claude`.

#[tokio::main]
async fn main() {
    if let Err(err) = impromptu_claude::run_stdio_plugin().await {
        eprintln!("impromptu-claude: {err}");
        std::process::exit(1);
    }
}
