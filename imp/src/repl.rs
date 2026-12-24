//! Interactive & piped stdin REPL `Source` driver for `imp repl` sessions.
//!
//! Features when stdin is a TTY:
//! - Emacs & vi-mode (`/vi` / `/emacs` toggle, `Esc` normal mode, motions, kill/yank, history, undo)
//! - `$EDITOR` / `$VISUAL` compose (`/edit`, `/compose`, `Ctrl-G`, `Ctrl-X Ctrl-E`, vi `v`)
//! - `/term [cmd...]` raw-mode-suspended PTY/TTY handoff
//! - RAII `RawModeGuard` restoring original `termios` on exit, `Ctrl-C`, `/term`, `$EDITOR`, or panic
//! - Pass-through of `/undo`, `/context`, `/compact`, and prompts as `"external"` events
//!
//! When stdin is piped (non-TTY), falls back cleanly to line-buffered async stdin.

mod ansi;
mod editor;
#[cfg(test)]
mod tests;
mod tty;
mod vi;

pub(crate) use tty::prompt_secret_tty;

use editor::{classify_repl_line, Keymap, ReplLineAction};
use impromptu_core::{Context, Event, EventQueue};
use impromptu_turn::ContextTurnExt;
use serde_json::json;
use std::future::Future;
use std::io::IsTerminal;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tty::{compose_with_editor, print_repl_help, run_term_handoff};

pub(super) async fn run_piped_repl(
    sink: &EventQueue,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        if *stop_rx.borrow() {
            break;
        }
        let line_res = tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
                continue;
            }
            r = lines.next_line() => r,
        };
        let Ok(Some(raw)) = line_res else { break };
        match classify_repl_line(&raw) {
            ReplLineAction::Noop => continue,
            ReplLineAction::Exit => {
                sink.push(Event::new("shutdown", json!({"reason": "repl_exit"})));
                break;
            }
            ReplLineAction::Help => print_repl_help(),
            ReplLineAction::SetKeymap(km) => {
                println!("[repl] keymap set to {}", if km == Keymap::Vi { "vi" } else { "emacs" });
            }
            ReplLineAction::Edit(seed) => {
                match tokio::task::spawn_blocking(move || compose_with_editor(&seed, None, false))
                    .await
                {
                    Ok(Ok(text)) if !text.trim().is_empty() => {
                        sink.push(Event::new("external", json!({"source": "repl", "text": text.trim()})));
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => eprintln!("[repl] $EDITOR failed: {e}"),
                    Err(e) => eprintln!("[repl] $EDITOR join failed: {e}"),
                }
            }
            ReplLineAction::Term(None) => {
                eprintln!("[repl] /term without a command requires an interactive TTY");
            }
            ReplLineAction::Term(Some(cmd)) => {
                match tokio::task::spawn_blocking(move || run_term_handoff(Some(&cmd), false)).await {
                    Ok(Ok(code)) => println!("[repl] /term exited ({code})"),
                    Ok(Err(e)) => eprintln!("[repl] /term failed: {e}"),
                    Err(e) => eprintln!("[repl] /term join failed: {e}"),
                }
            }
            ReplLineAction::Submit(t) => {
                sink.push(Event::new("external", json!({"source": "repl", "text": t})));
            }
        }
    }
}

pub(crate) async fn drive_repl<T>(
    ctx: &mut Context,
    drive: impl for<'a> FnOnce(
        &'a mut Context,
    ) -> Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>,
) -> Result<T, String> {
    ctx.source_with_ctx(|ac, sink, stop| {
        let root = !ac.trusted().contains_key("spawn_id");
        let is_tty = std::io::stdin().is_terminal();
        async move {
            if !root {
                return;
            }
            let stop_flag = Arc::new(AtomicBool::new(false));
            let sf = stop_flag.clone();
            let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
            tokio::spawn(async move {
                stop.cancelled().await;
                sf.store(true, Ordering::Release);
                let _ = stop_tx.send(true);
            });
            #[cfg(unix)]
            if is_tty {
                tty::run_interactive_tty_repl(&sink, stop_flag, stop_rx).await;
                return;
            }
            let _ = (is_tty, stop_flag);
            run_piped_repl(&sink, stop_rx).await;
        }
    });
    drive(ctx).await
}
