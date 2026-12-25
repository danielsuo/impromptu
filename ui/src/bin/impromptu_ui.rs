//! Standalone `impromptu-ui` HTTP+SSE Store UI server binary.

use clap::Parser;
use impromptu_swarm::DEFAULT_STALE_AFTER_SECS;
use impromptu_ui::{Ui, UiServeArgs};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "impromptu-ui", about = "Impromptu Store Web UI server")]
struct Cli {
    #[arg(long, value_name = "PATH")]
    store: Option<PathBuf>,
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    #[arg(long, default_value = "127.0.0.1")]
    bind: String,
    #[arg(long, default_value_t = 7700)]
    port: u16,
    #[arg(long)]
    allow_remote: bool,
    #[arg(long = "no-auth", conflicts_with = "auth_token")]
    no_auth: bool,
    #[arg(long)]
    auth_token: Option<String>,
    #[arg(long, default_value_t = DEFAULT_STALE_AFTER_SECS)]
    stale_secs: u64,
    #[arg(long, conflicts_with = "no_hot_reload")]
    hot_reload: bool,
    #[arg(long = "no-hot-reload", conflicts_with = "hot_reload")]
    no_hot_reload: bool,
    #[arg(long, hide = true)]
    watch_exe: Option<PathBuf>,
    #[arg(long, hide = true)]
    reexec_args_json: Option<String>,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), String> {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    impromptu_ui::upgrade::set_build_version(option_env!("IMP_UI_BUILD_VERSION"));
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        impromptu_ui::upgrade::build_version(),
    ) {
        return Ok(());
    }
    let cli = Cli::parse();
    Ui::run_subcommand(
        cli.store.as_deref(),
        cli.config.as_deref(),
        false,
        UiServeArgs {
            bind: cli.bind,
            port: cli.port,
            allow_remote: cli.allow_remote,
            no_auth: cli.no_auth,
            auth_token: cli.auth_token,
            stale_secs: cli.stale_secs,
            hot_reload: cli.hot_reload,
            no_hot_reload: cli.no_hot_reload,
            watch_exe: cli.watch_exe,
            reexec_args_json: cli.reexec_args_json,
        },
        Some(Ui::auto_disabled()),
    )
    .await
}
