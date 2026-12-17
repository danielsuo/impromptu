//! Standalone `impromptu-mcp` `core::rpc` stdio plugin binary.

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    if let Err(e) = impromptu_mcp::run_mcp_stdio_plugin().await {
        eprintln!("[impromptu-mcp] {e}");
        std::process::exit(1);
    }
}
