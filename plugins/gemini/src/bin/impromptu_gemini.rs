//! Standalone `core::rpc` v1 entrypoint for the `gemini` model-provider plugin.

#[tokio::main]
async fn main() {
    if let Err(err) = impromptu_gemini::run_gemini_plugin_stdio().await {
        eprintln!("impromptu-gemini: {err}");
        std::process::exit(1);
    }
}
