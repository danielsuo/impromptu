//! Out-of-process `impromptu-postgres-store` `core::rpc` v1 stdio plugin entrypoint.

use impromptu_core::plugin::parse_config_cli_arg;
use impromptu_postgres_store::{
    run_stdio_postgres_store_server_with_options, PostgresStoreOptions,
};
use std::process::ExitCode;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let config_path = parse_config_cli_arg(std::env::args().skip(1));
    let opts = PostgresStoreOptions::from_process_env().with_config_path(config_path);
    match run_stdio_postgres_store_server_with_options(opts).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("impromptu-postgres-store: {err}");
            ExitCode::FAILURE
        }
    }
}
