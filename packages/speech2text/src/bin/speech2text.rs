//! Standalone `impromptu-speech2text` binary:
//! - Default (`[--config <PATH>]`): `core::rpc` v1 NDJSON stdio plugin
//! - `serve`: standalone HTTP Capability Server (`service:speech2text`)
//! - `descriptor`: emit `service:speech2text` Store node JSON

use impromptu_core::plugin::maybe_handle_build_info_flag;
use impromptu_speech2text::server::run_cli_from_args;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    if let Err(e) = run_cli_from_args(std::env::args()).await {
        eprintln!("[speech2text] {e}");
        std::process::exit(1);
    }
}
