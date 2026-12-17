//! `imp`: thin open-source CLI binary composing [`impromptu::Agent`] + embedded `imp ui`.

#[path = "../ui_bridge.rs"]
mod ui_bridge;

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), String> {
    impromptu::register_oss_builtins();
    impromptu::register_self_store_daemon();
    impromptu::Agent::default()
        .with_default_config(impromptu::default_config::resolve_default_oss_config)
        .with_builtin_plugin_roots(impromptu::default_config::default_oss_plugin_roots())
        .with_detached_ui(ui_bridge::EmbeddedUi(impromptu_ui::Ui::auto_disabled()))
        .run()
        .await
}
