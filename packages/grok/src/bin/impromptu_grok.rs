//! Standalone `core::rpc` v1 entrypoint for the `grok` model-provider plugin.

#[tokio::main]
async fn main() {
    if let Err(err) = impromptu_grok::run_grok_plugin_stdio().await {
        eprintln!("impromptu-grok: {}", impromptu_grok::redact_grok_text(&err));
        std::process::exit(1);
    }
}
