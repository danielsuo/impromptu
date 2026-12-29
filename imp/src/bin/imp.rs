//! `imp`: thin open-source CLI binary composing [`impromptu::Agent`] + optional embedded `imp ui`.

#[cfg(feature = "ui")]
#[path = "../ui_bridge.rs"]
mod ui_bridge;

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), String> {
    impromptu::set_build_version(option_env!("IMP_BUILD_VERSION"));
    if let Some(res) = impromptu::try_run_subsystem_cli_from_env().await {
        return res;
    }
    #[cfg(feature = "ui")]
    {
        impromptu_ui::register_ui_assets!(impromptu_ui_assets);
        if let Some(res) = ui_bridge::try_run_static_ui_from_env().await {
            return res;
        }
    }
    impromptu::register_oss_builtins();
    impromptu::register_self_store_daemon();
    let agent = impromptu::Agent::default()
        .with_default_config(impromptu::default_config::resolve_default_oss_config)
        .with_builtin_plugin_roots(impromptu::default_config::default_oss_plugin_roots());
    #[cfg(feature = "ui")]
    let agent = agent.with_detached_ui(ui_bridge::oss_embedded_ui());
    agent.run().await
}
