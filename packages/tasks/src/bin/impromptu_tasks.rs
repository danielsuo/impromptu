//! Standalone out-of-process JSON-RPC stdio server for the `tasks` plugin suite
//! (`tasks`, `task_dag`, `task_organize`, `task_freshness`).
#![forbid(unsafe_code)]

#[tokio::main]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("migrate") {
        let rest = args[1..].to_vec();
        let res = tokio::task::spawn_blocking(move || impromptu_tasks::run_migrate_cli(&rest))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
        match res {
            Ok(out) => {
                println!("{out}");
                return;
            }
            Err(err) => {
                eprintln!("[impromptu-tasks migrate] error: {err}");
                std::process::exit(1);
            }
        }
    }
    if let Err(err) = impromptu_tasks::run_stdio_plugin().await {
        eprintln!("[impromptu-tasks] fatal: {err}");
        std::process::exit(1);
    }
}
