use clap::Parser;
use impromptu_tmux::web::{serve_tmux, WebConfig, WebHandle};
use impromptu_tmux::TmuxEngine;
use std::sync::{Arc, Mutex};

#[derive(Parser)]
#[command(name = "tmux-ui", about = "Minimal ui/tmux HTTP + SSE workspace shell")]
struct Cli {
    #[arg(long, default_value = "127.0.0.1")]
    bind: String,
    #[arg(long, default_value_t = 7710)]
    port: u16,
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let cli = Cli::parse();
    let engine = Arc::new(Mutex::new(TmuxEngine::new()));
    let handle: WebHandle = serve_tmux(
        engine,
        WebConfig {
            bind: cli.bind,
            port: cli.port,
        },
    )
    .await?;
    println!("tmux-ui listening on http://{}", handle.addr());
    let _ = tokio::signal::ctrl_c().await;
    handle.shutdown().await;
    Ok(())
}
