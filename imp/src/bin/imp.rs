//! `imp`: thin open-source CLI binary composing [`impromptu::Agent`] + optional embedded `imp ui`.

use std::process::ExitCode;

#[cfg(feature = "ui")]
#[path = "../ui_bridge.rs"]
mod ui_bridge;

const RUNTIME_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

fn main() -> ExitCode {
    impromptu::cli::style::init_from_env_args();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            impromptu::cli::style::emit_error(&format!("tokio runtime init failed: {e}"), 1);
            return ExitCode::from(1);
        }
    };
    let res = rt.block_on(run());
    rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    match res {
        Ok(code) => code,
        Err(err) => {
            impromptu::cli::style::emit_error(&err, 1);
            ExitCode::from(1)
        }
    }
}

async fn run() -> Result<ExitCode, String> {
    impromptu::set_build_version(option_env!("IMP_BUILD_VERSION"));
    impromptu::cli::version::set_build_commit(
        option_env!("IMP_BUILD_COMMIT"),
        option_env!("IMP_BUILD_DIRTY"),
    );
    impromptu::enable_oss_default_update_checker();
    if let Some(res) = impromptu::try_run_subsystem_cli_from_env().await {
        return res.map(|()| ExitCode::SUCCESS);
    }
    #[cfg(feature = "ui")]
    {
        impromptu_ui::register_ui_assets!(impromptu_ui_assets);
        if let Some(res) = ui_bridge::try_run_static_ui_from_env().await {
            return res.map(|()| ExitCode::SUCCESS);
        }
    }
    let cli = match impromptu::cli::parse_cli_from_env() {
        impromptu::cli::CliParseOutcome::Run(cli) => *cli,
        impromptu::cli::CliParseOutcome::Exit(code) => return Ok(code),
    };
    impromptu::register_oss_builtins();
    impromptu::register_self_store_daemon();
    let agent = impromptu::Agent::default()
        .with_cli(cli)
        .with_default_config(impromptu::default_config::resolve_default_oss_config)
        .with_builtin_plugin_roots(impromptu::default_config::default_oss_plugin_roots());
    #[cfg(feature = "ui")]
    let agent = agent.with_detached_ui(ui_bridge::oss_embedded_ui());
    agent.run().await.map(|()| ExitCode::SUCCESS)
}
