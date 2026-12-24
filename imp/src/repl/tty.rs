//! Interactive TTY raw-mode guard, `$EDITOR` compose, `/term` handoff, and TTY event loop.

use super::ansi::AnsiKeyDecoder;
use super::editor::{
    classify_repl_line, EditorOutcome, KeyEvent, Keymap, LineEditor, ReplLineAction,
};
use super::run_piped_repl;
use impromptu_core::{Event, EventQueue};
use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub(super) trait TermOps {
    type Saved;
    fn enter_raw(&self) -> Result<Self::Saved, String>;
    fn restore(&self, saved: &Self::Saved) -> Result<(), String>;
}

pub(super) struct RawModeGuard<T: TermOps> {
    ops: T,
    saved: Option<T::Saved>,
}

impl<T: TermOps> RawModeGuard<T> {
    pub(super) fn enter(ops: T) -> Result<Self, String> {
        let saved = ops.enter_raw()?;
        Ok(Self { ops, saved: Some(saved) })
    }
}

impl<T: TermOps> Drop for RawModeGuard<T> {
    fn drop(&mut self) {
        if let Some(ref saved) = self.saved {
            let _ = self.ops.restore(saved);
        }
    }
}

/// Prompts on stderr and reads a single secret line from an interactive TTY with terminal echo
/// disabled via an RAII `termios` guard (always restoring the original mode on return or drop).
pub(crate) fn prompt_secret_tty(prompt: &str) -> Result<impromptu_services::secrets::SecretInput, String> {
    use std::io::{BufRead, IsTerminal};
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err(
            "stdin is not a TTY; pipe the secret via `--stdin` (never pass secrets in CLI argv)"
                .into(),
        );
    }
    #[cfg(unix)]
    struct NoEchoOps;
    #[cfg(unix)]
    impl TermOps for NoEchoOps {
        type Saved = nix::sys::termios::Termios;
        fn enter_raw(&self) -> Result<Self::Saved, String> {
            use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
            use std::os::fd::AsFd;
            let orig = tcgetattr(std::io::stdin().as_fd())
                .map_err(|e| format!("read terminal settings: {e}"))?;
            let mut next = orig.clone();
            next.local_flags.remove(LocalFlags::ECHO);
            next.local_flags.insert(LocalFlags::ECHONL);
            tcsetattr(std::io::stdin().as_fd(), SetArg::TCSANOW, &next)
                .map_err(|e| format!("disable terminal echo: {e}"))?;
            Ok(orig)
        }
        fn restore(&self, saved: &Self::Saved) -> Result<(), String> {
            use nix::sys::termios::{SetArg, tcsetattr};
            use std::os::fd::AsFd;
            tcsetattr(std::io::stdin().as_fd(), SetArg::TCSANOW, saved)
                .map_err(|e| format!("restore terminal echo: {e}"))
        }
    }
    #[cfg(not(unix))]
    return Err("interactive hidden TTY prompt requires Unix termios; use `--stdin`".into());

    #[cfg(unix)]
    {
        let mut stderr = std::io::stderr().lock();
        write!(stderr, "{prompt}").map_err(|e| e.to_string())?;
        stderr.flush().map_err(|e| e.to_string())?;
        drop(stderr);
        let _guard = RawModeGuard::enter(NoEchoOps)?;
        let mut buf = impromptu_services::secrets::SecretInput::new(String::new());
        stdin
            .lock()
            .read_line(&mut buf)
            .map_err(|e| format!("read secret from TTY: {e}"))?;
        while buf.ends_with('\n') || buf.ends_with('\r') {
            buf.pop();
        }
        Ok(buf)
    }
}

/// Saved Unix terminal mode returned by [`enter_raw_stdin`].
#[cfg(unix)]
#[derive(Clone, Debug)]
struct RawStdinMode(nix::sys::termios::Termios);

/// Puts standard input into unbuffered raw mode and returns the prior state for [`restore_stdin`].
#[cfg(unix)]
fn enter_raw_stdin() -> Result<RawStdinMode, String> {
    use nix::sys::termios::{
        tcgetattr, tcsetattr, InputFlags, LocalFlags, SetArg, SpecialCharacterIndices,
    };
    use std::os::fd::AsFd;
    let stdin = std::io::stdin();
    let orig = tcgetattr(stdin.as_fd()).map_err(|e| format!("tcgetattr: {e}"))?;
    let mut raw = orig.clone();
    raw.input_flags
        .remove(InputFlags::IXON | InputFlags::ICRNL | InputFlags::INLCR | InputFlags::IGNCR);
    raw.local_flags
        .remove(LocalFlags::ICANON | LocalFlags::ECHO | LocalFlags::ISIG | LocalFlags::IEXTEN);
    raw.control_chars[SpecialCharacterIndices::VMIN as usize] = 1;
    raw.control_chars[SpecialCharacterIndices::VTIME as usize] = 0;
    tcsetattr(stdin.as_fd(), SetArg::TCSANOW, &raw).map_err(|e| format!("tcsetattr: {e}"))?;
    Ok(RawStdinMode(orig))
}

/// Restores standard input attributes previously captured by [`enter_raw_stdin`].
#[cfg(unix)]
fn restore_stdin(saved: &RawStdinMode) -> Result<(), String> {
    use nix::sys::termios::{tcsetattr, SetArg};
    use std::os::fd::AsFd;
    let stdin = std::io::stdin();
    tcsetattr(stdin.as_fd(), SetArg::TCSANOW, &saved.0)
        .map_err(|e| format!("tcsetattr restore: {e}"))
}

/// Result of a bounded standard-input readiness poll.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StdinPoll {
    Ready,
    Timeout,
    Hup,
}

/// Polls standard input for readable bytes for up to `timeout_ms` milliseconds.
#[cfg(unix)]
fn poll_stdin_readable(timeout_ms: u16) -> Result<StdinPoll, String> {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    use std::os::fd::AsFd;
    let stdin = std::io::stdin();
    let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
    match poll(&mut fds, PollTimeout::from(timeout_ms)) {
        Ok(0) | Err(nix::errno::Errno::EINTR) => Ok(StdinPoll::Timeout),
        Ok(_) => {
            let rev = fds[0].revents().unwrap_or(PollFlags::empty());
            if rev.contains(PollFlags::POLLIN) {
                Ok(StdinPoll::Ready)
            } else if rev.contains(PollFlags::POLLHUP) {
                Ok(StdinPoll::Hup)
            } else if rev.intersects(PollFlags::POLLERR | PollFlags::POLLNVAL) {
                Err("tty stdin poll error".into())
            } else {
                Ok(StdinPoll::Timeout)
            }
        }
        Err(e) => Err(format!("poll tty stdin: {e}")),
    }
}

/// Returns `true` when `err` is Unix `EIO` (e.g. PTY master closed).
#[cfg(unix)]
fn is_io_eio(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(nix::errno::Errno::EIO as i32)
}

#[cfg(unix)]
struct NixTermOps;

#[cfg(unix)]
impl TermOps for NixTermOps {
    type Saved = RawStdinMode;

    fn enter_raw(&self) -> Result<Self::Saved, String> {
        enter_raw_stdin()
    }

    fn restore(&self, saved: &Self::Saved) -> Result<(), String> {
        restore_stdin(saved)
    }
}

fn resolve_editor_command() -> String {
    for key in ["VISUAL", "EDITOR"] {
        if let Ok(v) = std::env::var(key) {
            let t = v.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    "vi".to_string()
}

pub(super) fn compose_with_editor(
    initial: &str,
    editor_override: Option<&str>,
    inherit_stdin: bool,
) -> Result<String, String> {
    let mut tmp = tempfile::Builder::new()
        .prefix("imp-compose-")
        .suffix(".md")
        .tempfile()
        .map_err(|e| format!("create compose tempfile: {e}"))?;
    if !initial.is_empty() {
        tmp.write_all(initial.as_bytes())
            .map_err(|e| format!("write compose tempfile: {e}"))?;
        if !initial.ends_with('\n') {
            tmp.write_all(b"\n")
                .map_err(|e| format!("write compose newline: {e}"))?;
        }
        tmp.flush().map_err(|e| format!("flush compose file: {e}"))?;
    }
    let editor_cmd = editor_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(resolve_editor_command);
    let path = tmp.path().to_path_buf();
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor_cmd} \"$1\""))
        .arg("imp-editor")
        .arg(&path)
        .stdin(if inherit_stdin { Stdio::inherit() } else { Stdio::null() })
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("spawn editor `{editor_cmd}`: {e}"))?;
    if !status.success() {
        return Err(format!("editor `{editor_cmd}` exited with {status}"));
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("read compose file: {e}"))?;
    Ok(raw.trim_end_matches(&['\r', '\n'][..]).to_string())
}

pub(super) fn run_term_handoff(cmd: Option<&str>, inherit_stdin: bool) -> Result<i32, String> {
    let mut child_cmd = match cmd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => {
            let mut proc = Command::new("sh");
            proc.arg("-c").arg(c);
            proc
        }
        None => {
            let shell = std::env::var("SHELL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "/bin/sh".to_string());
            Command::new(shell)
        }
    };
    let status = child_cmd
        .stdin(if inherit_stdin { Stdio::inherit() } else { Stdio::null() })
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("spawn /term child: {e}"))?;
    Ok(status.code().unwrap_or(-1))
}

pub(super) fn print_repl_help() {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "REPL commands: /vi | /emacs | /edit [seed] (or Ctrl-G / Ctrl-X Ctrl-E / vi v) | /term [cmd] | /undo | /context | /compact [focus] | exit | quit"
    );
}

fn render_prompt(editor: &LineEditor) {
    let prefix = editor.prompt_prefix();
    let display_buf = editor.buf.replace('\n', " ⏎ ");
    let prefix_chars = prefix.chars().count();
    let cursor_prefix_chars = editor.buf[..editor.cursor.min(editor.buf.len())]
        .chars()
        .map(|c| if c == '\n' { 3 } else { 1 })
        .sum::<usize>();
    let col = prefix_chars + cursor_prefix_chars + 1;
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\r\x1b[2K{prefix}{display_buf}\r\x1b[{col}G");
    let _ = out.flush();
}

#[cfg(unix)]
fn reenter_raw_mode(sink: &EventQueue) -> Option<RawModeGuard<NixTermOps>> {
    match RawModeGuard::enter(NixTermOps) {
        Ok(g) => Some(g),
        Err(e) => {
            eprintln!("[repl] failed to re-enter raw mode ({e}); exiting interactive TTY loop");
            sink.push(Event::new("shutdown", json!({"reason": "repl_tty_error"})));
            None
        }
    }
}

#[cfg(unix)]
fn read_next_key_blocking(
    decoder: &mut AnsiKeyDecoder,
    stop_flag: &AtomicBool,
) -> Result<Option<KeyEvent>, String> {
    use std::io::Read;

    if let Some(k) = decoder.pop_queued() {
        return Ok(Some(k));
    }
    let stdin = std::io::stdin();
    let mut byte_buf = [0u8; 64];
    loop {
        if stop_flag.load(Ordering::Acquire) {
            return Ok(None);
        }
        let timeout_ms: u16 = if decoder.buf.as_slice() == [0x1b] { 25 } else { 50 };
        match poll_stdin_readable(timeout_ms)? {
            StdinPoll::Timeout => {
                if let Some(esc) = decoder.flush_pending_esc() {
                    return Ok(Some(esc));
                }
            }
            StdinPoll::Hup => return Ok(None),
            StdinPoll::Ready => match stdin.lock().read(&mut byte_buf) {
                Ok(0) => return Ok(None),
                Ok(n) => {
                    let decoded = decoder.feed(&byte_buf[..n]);
                    decoder.queued.extend(decoded);
                    if let Some(k) = decoder.pop_queued() {
                        return Ok(Some(k));
                    }
                }
                Err(e) if is_io_eio(&e) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("read tty stdin: {e}")),
            },
        }
    }
}

#[cfg(unix)]
enum TtyLoopStep {
    Continue,
    Break,
}

#[cfg(unix)]
enum TtyKeyRead {
    Key(KeyEvent),
    Retry,
    Eof,
    Stop,
}

#[cfg(unix)]
async fn read_tty_key_async(
    decoder: &mut AnsiKeyDecoder,
    stop_flag: &Arc<AtomicBool>,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
    guard: &mut Option<RawModeGuard<NixTermOps>>,
    sink: &EventQueue,
) -> TtyKeyRead {
    if let Some(k) = decoder.pop_queued() {
        return TtyKeyRead::Key(k);
    }
    let sf = stop_flag.clone();
    let mut dec = std::mem::take(decoder);
    let read_fut = tokio::task::spawn_blocking(move || {
        let k = read_next_key_blocking(&mut dec, &sf);
        (dec, k)
    });
    let res = tokio::select! {
        _ = stop_rx.changed() => {
            return if *stop_rx.borrow() { TtyKeyRead::Stop } else { TtyKeyRead::Retry };
        }
        r = read_fut => r,
    };
    match res {
        Ok((dec, Ok(Some(k)))) => {
            *decoder = dec;
            TtyKeyRead::Key(k)
        }
        Ok((dec, Ok(None))) => {
            *decoder = dec;
            TtyKeyRead::Eof
        }
        Ok((_, Err(e))) => {
            drop(guard.take());
            let _ = writeln!(std::io::stderr().lock(), "\n[repl] input error: {e}");
            sink.push(Event::new("shutdown", json!({"reason": "repl_io_error"})));
            TtyKeyRead::Stop
        }
        Err(e) => {
            drop(guard.take());
            let _ = writeln!(std::io::stderr().lock(), "\n[repl] input task error: {e}");
            sink.push(Event::new("shutdown", json!({"reason": "repl_io_error"})));
            TtyKeyRead::Stop
        }
    }
}

#[cfg(unix)]
async fn handle_tty_submitted_line(
    line: &str,
    editor: &mut LineEditor,
    guard: &mut Option<RawModeGuard<NixTermOps>>,
    sink: &EventQueue,
) -> TtyLoopStep {
    let _ = writeln!(std::io::stdout().lock());
    match classify_repl_line(line) {
        ReplLineAction::Noop => render_prompt(editor),
        ReplLineAction::Exit => {
            drop(guard.take());
            sink.push(Event::new("shutdown", json!({"reason": "repl_exit"})));
            return TtyLoopStep::Break;
        }
        ReplLineAction::Help => {
            print_repl_help();
            render_prompt(editor);
        }
        ReplLineAction::SetKeymap(km) => {
            editor.set_keymap(km);
            let _ = writeln!(
                std::io::stdout().lock(),
                "[repl] keymap set to {}",
                if km == Keymap::Vi { "vi" } else { "emacs" }
            );
            render_prompt(editor);
        }
        ReplLineAction::Edit(seed) => {
            drop(guard.take());
            let res = tokio::task::spawn_blocking(move || compose_with_editor(&seed, None, true)).await;
            match res {
                Ok(Ok(text)) if !text.trim().is_empty() => {
                    let t = text.trim().to_string();
                    editor.push_history(&t);
                    sink.push(Event::new("external", json!({"source": "repl", "text": t})));
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    let _ = writeln!(std::io::stderr().lock(), "[repl] $EDITOR failed: {e}");
                }
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "[repl] $EDITOR join failed: {e}");
                }
            }
            *guard = reenter_raw_mode(sink);
            if guard.is_none() {
                return TtyLoopStep::Break;
            }
            render_prompt(editor);
        }
        ReplLineAction::Term(cmd) => {
            drop(guard.take());
            let res =
                tokio::task::spawn_blocking(move || run_term_handoff(cmd.as_deref(), true)).await;
            *guard = reenter_raw_mode(sink);
            if guard.is_none() {
                return TtyLoopStep::Break;
            }
            match res {
                Ok(Ok(code)) => {
                    let _ = writeln!(std::io::stdout().lock(), "[repl] /term exited ({code})");
                }
                Ok(Err(e)) => {
                    let _ = writeln!(std::io::stderr().lock(), "[repl] /term failed: {e}");
                }
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "[repl] /term join failed: {e}");
                }
            }
            render_prompt(editor);
        }
        ReplLineAction::Submit(text) => {
            sink.push(Event::new("external", json!({"source": "repl", "text": text})));
            render_prompt(editor);
        }
    }
    TtyLoopStep::Continue
}

#[cfg(unix)]
pub(super) async fn run_interactive_tty_repl(
    sink: &EventQueue,
    stop_flag: Arc<AtomicBool>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut guard = match RawModeGuard::enter(NixTermOps) {
        Ok(g) => Some(g),
        Err(e) => {
            eprintln!("[repl] raw mode unavailable ({e}); falling back to cooked stdin");
            run_piped_repl(sink, stop_rx).await;
            return;
        }
    };

    let mut editor = LineEditor::new(Keymap::Emacs);
    let mut decoder = AnsiKeyDecoder::default();
    render_prompt(&editor);

    loop {
        if *stop_rx.borrow() {
            break;
        }
        let next_key =
            match read_tty_key_async(&mut decoder, &stop_flag, &mut stop_rx, &mut guard, sink).await
            {
                TtyKeyRead::Key(k) => k,
                TtyKeyRead::Retry => continue,
                TtyKeyRead::Eof => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    drop(guard.take());
                    let _ = writeln!(std::io::stdout().lock());
                    sink.push(Event::new("shutdown", json!({"reason": "repl_eof"})));
                    break;
                }
                TtyKeyRead::Stop => break,
            };

        match editor.handle_key(next_key) {
            EditorOutcome::Noop => {}
            EditorOutcome::Redraw => render_prompt(&editor),
            EditorOutcome::Interrupt => {
                let _ = writeln!(std::io::stdout().lock(), "^C");
                render_prompt(&editor);
            }
            EditorOutcome::Eof => {
                drop(guard.take());
                let _ = writeln!(std::io::stdout().lock());
                sink.push(Event::new("shutdown", json!({"reason": "repl_exit"})));
                break;
            }
            EditorOutcome::OpenEditor => {
                let seed = editor.buf.clone();
                drop(guard.take());
                let _ = writeln!(std::io::stdout().lock());
                let res =
                    tokio::task::spawn_blocking(move || compose_with_editor(&seed, None, true))
                        .await;
                match res {
                    Ok(Ok(edited)) => editor.set_buffer(edited),
                    Ok(Err(e)) => {
                        let _ = writeln!(std::io::stderr().lock(), "[repl] $EDITOR failed: {e}");
                    }
                    Err(e) => {
                        let _ =
                            writeln!(std::io::stderr().lock(), "[repl] $EDITOR join failed: {e}");
                    }
                }
                guard = reenter_raw_mode(sink);
                if guard.is_none() {
                    break;
                }
                render_prompt(&editor);
            }
            EditorOutcome::Submit(line) => {
                if matches!(
                    handle_tty_submitted_line(&line, &mut editor, &mut guard, sink).await,
                    TtyLoopStep::Break
                ) {
                    break;
                }
            }
        }
    }
    drop(guard.take());
}
