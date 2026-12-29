//! Out-of-process JSON-RPC v1 server binary (`impromptu-codex`) for `packages/codex`.

#[tokio::main]
async fn main() {
    if let Err(err) = impromptu_codex::run_stdio_plugin().await {
        eprintln!("impromptu-codex: {err}");
        std::process::exit(1);
    }
}
