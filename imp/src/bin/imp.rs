//! `imp`: thin open-source CLI binary composing [`impromptu::Agent`] + embedded `imp ui`.

#[path = "../ui_bridge.rs"]
mod ui_bridge;

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), String> {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    impromptu::set_build_version(option_env!("IMP_BUILD_VERSION"));
    impromptu::register_oss_builtins();
    impromptu::register_self_store_daemon();
    let embedded_packs = impromptu::builtins::oss_embedded_plugin_ui_assets()
        .iter()
        .map(|&(plugin, assets)| impromptu_ui::EmbeddedPluginAssetPack { plugin, assets });
    let builtin_roots = impromptu::default_config::default_oss_plugin_roots();
    impromptu::Agent::default()
        .with_default_config(impromptu::default_config::resolve_default_oss_config)
        .with_builtin_plugin_roots(builtin_roots.clone())
        .with_detached_ui(ui_bridge::EmbeddedUi(
            impromptu_ui::Ui::auto_disabled()
                .with_builtin_plugin_roots(builtin_roots)
                .with_embedded_plugin_assets(embedded_packs),
        ))
        .run()
        .await
}
