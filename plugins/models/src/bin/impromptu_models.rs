//! Out-of-process `plugin.toml` binary (`impromptu-models`) for `[models]` & `CatalogDelta`.

use impromptu_models::oop_bin::run_models_plugin_stdio;

#[tokio::main]
async fn main() {
    if let Err(err) = run_models_plugin_stdio().await {
        eprintln!("[impromptu-models] error: {err}");
        std::process::exit(1);
    }
}
