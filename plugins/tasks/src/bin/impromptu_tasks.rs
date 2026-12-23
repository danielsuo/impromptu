//! Standalone out-of-process JSON-RPC stdio server for the `tasks` plugin suite
//! (`tasks`, `task_dag`, `task_organize`, `task_freshness`).

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_tasks::run_stdio_plugin().await {
        eprintln!("[impromptu-tasks] fatal: {err}");
        std::process::exit(1);
    }
}
