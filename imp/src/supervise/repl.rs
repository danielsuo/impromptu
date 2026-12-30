//! Lightweight interactive `imp>` command REPL for foreground TTY `imp up`.
//!
//! Dispatches `imp` subcommands directly to the running `imp` binary so users
//! can run `pair`, `status`, `open`, `pkg`, `secret`, `state`, `upgrade`, or
//! `agent` without opening a second terminal tab, and shuts down the supervised
//! triad cleanly on `down`/`stop`/`quit`/`exit` or EOF (`Ctrl+D`).

use super::triad::open_log_file_0600;
use super::{
    format_local_browser_url, SuperviseLayout, SupervisorStatusState, ENV_SUPERVISE_DETACHED,
};
use crate::cli::pair::{resolve_browser_opener, BrowserOpenerError};
use crate::cli::style::{OutputMode, Theme};
use impromptu_core::lock_or_recover;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Prompt printed by the foreground `imp up` interactive command loop.
pub const UP_REPL_PROMPT: &str = "imp> ";

/// One-line command bar printed in the `imp up` ready banner when the REPL is active.
pub const UP_REPL_COMMAND_BAR: &str =
    "Commands: pair · status · open · pkg · secret · upgrade · down · help  (Ctrl+C to stop)";

const BROWSER_OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DISPLAY_CMD_CHARS: usize = 64;
const PIPE_READ_BUF_BYTES: usize = 8 * 1024;
const PAIR_VALUE_FLAGS: &[&str] = &[
    "--label",
    "--url",
    "--ttl",
    "--revoke",
    "--config",
    "--state",
    "--store",
    "--output-format",
];

/// Supported `imp` subcommands forwarded to the running `imp` executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplSubcommand {
    Pair,
    Status,
    Secret,
    Pkg,
    State,
    Upgrade,
    Agent,
}

impl ReplSubcommand {
    /// Returns the canonical `imp` CLI subcommand name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pair => "pair",
            Self::Status => "status",
            Self::Secret => "secret",
            Self::Pkg => "pkg",
            Self::State => "state",
            Self::Upgrade => "upgrade",
            Self::Agent => "agent",
        }
    }
}

/// Parsed user action from a single `imp>` REPL input line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplCommand {
    Empty,
    Help,
    Open,
    Shutdown,
    Dispatch {
        subcommand: ReplSubcommand,
        args: Vec<String>,
    },
    Unknown(String),
}

/// Live supervisor paths inherited by dispatched `imp` subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplDispatchEnv {
    pub config_path: Option<PathBuf>,
    pub store_path: PathBuf,
    pub state_dir: PathBuf,
}

impl ReplDispatchEnv {
    pub(super) fn from_layout(layout: &SuperviseLayout) -> Self {
        Self {
            config_path: layout.config_path.clone(),
            store_path: layout.store_path.clone(),
            state_dir: layout.state_dir.clone(),
        }
    }
}

/// Injected async reader/writer streams for driving the `imp>` REPL in tests or
/// embedded callers without touching process-global `stdin`/`stdout`.
pub struct UpReplIo {
    pub reader: Box<dyn AsyncBufRead + Unpin + Send>,
    pub writer: Box<dyn AsyncWrite + Unpin + Send>,
    pub imp_bin: Option<PathBuf>,
}

impl UpReplIo {
    /// Creates an injected REPL I/O pair that uses the supervisor's resolved `imp` binary.
    pub fn new(
        reader: impl AsyncBufRead + Unpin + Send + 'static,
        writer: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Self {
        Self {
            reader: Box::new(reader),
            writer: Box::new(writer),
            imp_bin: None,
        }
    }

    /// Overrides the `imp` executable invoked when dispatching REPL subcommands.
    pub fn with_imp_bin(mut self, imp_bin: PathBuf) -> Self {
        self.imp_bin = Some(imp_bin);
        self
    }
}

/// Selects whether foreground `imp up` attaches the interactive `imp>` REPL.
pub(crate) enum UpReplMode {
    Disabled,
    Stdio,
    Injected(UpReplIo),
}

impl UpReplMode {
    pub(crate) const fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

/// Outcome of a completed `imp>` REPL loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplExit {
    ShutdownRequested,
    Cancelled,
}

pub(super) struct UpReplSession {
    pub imp_bin: PathBuf,
    pub dispatch_env: ReplDispatchEnv,
    pub fallback_ui_url: String,
    pub status_state: Arc<Mutex<SupervisorStatusState>>,
    pub shutdown_notify: Arc<Notify>,
    pub stop: CancellationToken,
    pub notice_rx: UnboundedReceiver<String>,
}

/// Normalizes `pair` arguments for the REPL: defaults to `--no-wait` so the QR,
/// short code, and URL print immediately and return to `imp>`, unless the user
/// passes `--wait` (stripped because `imp pair` waits by default on a TTY).
fn normalize_pair_args(args: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut after_dd = false;
    let mut skip_next = false;
    let mut saw_wait = false;
    let mut saw_no_wait = false;
    let mut skip_default_no_wait = false;

    for arg in args {
        if after_dd {
            out.push(arg.clone());
            continue;
        }
        if skip_next {
            skip_next = false;
            out.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" => {
                after_dd = true;
                out.push(arg.clone());
            }
            "--wait" => {
                saw_wait = true;
            }
            "--no-wait" => {
                saw_no_wait = true;
                out.push(arg.clone());
            }
            other => {
                if matches!(
                    other,
                    "-h" | "--help" | "--list" | "--revoke" | "--revoke-all"
                ) || other.starts_with("--revoke=")
                {
                    skip_default_no_wait = true;
                }
                if PAIR_VALUE_FLAGS.contains(&other) {
                    skip_next = true;
                }
                out.push(arg.clone());
            }
        }
    }

    if saw_wait && saw_no_wait {
        return Err("Cannot combine '--wait' and '--no-wait'.".to_string());
    }
    if !saw_wait && !saw_no_wait && !skip_default_no_wait {
        out.insert(0, "--no-wait".to_string());
    }
    Ok(out)
}

/// Parses a single `imp>` REPL line using POSIX shell-word splitting and strips
/// an optional leading `imp` token so both `pair` and `imp pair` work.
pub fn parse_repl_line(line: &str) -> Result<ReplCommand, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(ReplCommand::Empty);
    }
    let Some(mut words) = shlex::split(trimmed) else {
        return Err(
            "Invalid quoting in command (unclosed quote or trailing backslash).".to_string(),
        );
    };
    if words.is_empty() {
        return Ok(ReplCommand::Empty);
    }
    if words[0] == "imp" {
        words.remove(0);
        if words.is_empty() {
            return Ok(ReplCommand::Help);
        }
    }

    let cmd = words.remove(0);
    match cmd.as_str() {
        "help" | "?" => Ok(ReplCommand::Help),
        "open" => {
            if words.is_empty() {
                Ok(ReplCommand::Open)
            } else {
                Err("Usage: open (opens the local web UI in your default browser).".to_string())
            }
        }
        "down" | "stop" | "quit" | "exit" => {
            if words.is_empty() {
                Ok(ReplCommand::Shutdown)
            } else {
                Err(format!(
                    "'{cmd}' takes no arguments here (stops Impromptu and preserves data)."
                ))
            }
        }
        "up" => Err(
            "Impromptu is already running in this session. Type 'status' to inspect or 'down' to stop."
                .to_string(),
        ),
        "pair" => Ok(ReplCommand::Dispatch {
            subcommand: ReplSubcommand::Pair,
            args: normalize_pair_args(&words)?,
        }),
        "status" => Ok(ReplCommand::Dispatch {
            subcommand: ReplSubcommand::Status,
            args: words,
        }),
        "secret" => Ok(ReplCommand::Dispatch {
            subcommand: ReplSubcommand::Secret,
            args: words,
        }),
        "pkg" => Ok(ReplCommand::Dispatch {
            subcommand: ReplSubcommand::Pkg,
            args: words,
        }),
        "state" => Ok(ReplCommand::Dispatch {
            subcommand: ReplSubcommand::State,
            args: words,
        }),
        "upgrade" => Ok(ReplCommand::Dispatch {
            subcommand: ReplSubcommand::Upgrade,
            args: words,
        }),
        "agent" => Ok(ReplCommand::Dispatch {
            subcommand: ReplSubcommand::Agent,
            args: words,
        }),
        _ => Ok(ReplCommand::Unknown(cmd)),
    }
}

/// Formats a friendly, control-character-safe hint for an unknown REPL command.
pub fn format_unknown_command(cmd: &str) -> String {
    let mut safe = String::new();
    let mut truncated = false;
    for (idx, ch) in cmd.chars().enumerate() {
        if idx >= MAX_DISPLAY_CMD_CHARS {
            truncated = true;
            break;
        }
        if ch.is_control() {
            safe.push('?');
        } else {
            safe.push(ch);
        }
    }
    if truncated {
        safe.push_str("...");
    }
    format!("Unknown command '{safe}'. Type 'help' for available commands.")
}

fn has_long_flag(args: &[String], names: &[&str]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if names.iter().any(|&name| {
            arg == name
                || arg
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with('='))
        }) {
            return true;
        }
    }
    false
}

/// Builds the argument vector (excluding `argv[0]`) for dispatching a REPL
/// subcommand to the running `imp` binary, inheriting `--config`, `--state`,
/// and (only on subcommands that accept it) `--data-dir` without overriding
/// flags explicitly passed by the user.
pub fn build_dispatch_argv(
    subcommand: ReplSubcommand,
    args: &[String],
    env: &ReplDispatchEnv,
) -> Vec<OsString> {
    // Bare `imp state` starts a stdio NDJSON server that would hijack the REPL's
    // terminal stdin; show `imp state --help` instead.
    let help_fallback = [String::from("--help")];
    let effective_args: &[String] = if subcommand == ReplSubcommand::State && args.is_empty() {
        &help_fallback
    } else {
        args
    };

    let mut argv = Vec::with_capacity(effective_args.len() + 7);
    if let Some(ref cfg) = env.config_path {
        if !has_long_flag(effective_args, &["--config"]) {
            argv.push(OsString::from("--config"));
            argv.push(cfg.as_os_str().to_os_string());
        }
    }
    if !has_long_flag(effective_args, &["--state", "--store"]) {
        argv.push(OsString::from("--state"));
        argv.push(env.store_path.as_os_str().to_os_string());
    }
    argv.push(OsString::from(subcommand.as_str()));

    let inject_data_dir = !has_long_flag(effective_args, &["--data-dir"]);
    let push_data_dir = |out: &mut Vec<OsString>| {
        out.push(OsString::from("--data-dir"));
        out.push(env.state_dir.as_os_str().to_os_string());
    };
    let push_rest = |out: &mut Vec<OsString>, slice: &[String]| {
        out.extend(slice.iter().map(OsString::from));
    };

    match subcommand {
        ReplSubcommand::Status => {
            if inject_data_dir {
                push_data_dir(&mut argv);
            }
            push_rest(&mut argv, effective_args);
        }
        ReplSubcommand::Upgrade => match effective_args.first().map(String::as_str) {
            Some("status" | "stage" | "apply" | "rollback") => {
                argv.push(OsString::from(&effective_args[0]));
                if inject_data_dir {
                    push_data_dir(&mut argv);
                }
                push_rest(&mut argv, &effective_args[1..]);
            }
            Some("check" | "sync") => push_rest(&mut argv, effective_args),
            _ => {
                if inject_data_dir {
                    push_data_dir(&mut argv);
                }
                push_rest(&mut argv, effective_args);
            }
        },
        ReplSubcommand::State => match effective_args.first().map(String::as_str) {
            Some("mirror" | "migrate" | "backup") => {
                argv.push(OsString::from(&effective_args[0]));
                if inject_data_dir {
                    push_data_dir(&mut argv);
                }
                push_rest(&mut argv, &effective_args[1..]);
            }
            _ => push_rest(&mut argv, effective_args),
        },
        ReplSubcommand::Pair
        | ReplSubcommand::Secret
        | ReplSubcommand::Pkg
        | ReplSubcommand::Agent => push_rest(&mut argv, effective_args),
    }
    argv
}

/// Renders the one-line interactive command bar for the `imp up` ready banner.
pub(crate) fn render_repl_command_bar(theme: Theme) -> String {
    if !theme.is_human() {
        return UP_REPL_COMMAND_BAR.to_string();
    }
    format!(
        "  {} {}  {}",
        theme.bold("Commands:"),
        "pair · status · open · pkg · secret · upgrade · down · help",
        theme.dim("(Ctrl+C to stop)"),
    )
}

/// Renders the concise `help` listing for the `imp>` REPL.
pub fn render_repl_help(theme: Theme) -> String {
    const ROWS: &[(&str, &str)] = &[
        (
            "pair [args...]",
            "Show pairing QR and short code (add --wait to wait for pairing)",
        ),
        (
            "status [args...]",
            "Show live URLs, processes, version, and health",
        ),
        ("open", "Open the local web UI in your default browser"),
        (
            "secret <args...>",
            "Store, list, or delete API keys and secrets",
        ),
        ("pkg <args...>", "Install, remove, and manage packages"),
        (
            "state <args...>",
            "Seed, backup, migrate, mirror, or scope state",
        ),
        (
            "upgrade [args...]",
            "Check for updates, upgrade, or roll back",
        ),
        ("agent <args...>", "Run or inspect agent peer options"),
        (
            "down",
            "Stop Impromptu and preserve data (also: stop, quit, exit, Ctrl+D)",
        ),
        (
            "help",
            "Show this help (also: ?; run '<cmd> --help' for command flags)",
        ),
    ];
    let mut out = format!(
        "{}\n",
        theme.bold("Available commands (leading 'imp ' is optional):")
    );
    for (cmd, desc) in ROWS {
        let padded = format!("{cmd:<18}");
        out.push_str(&format!("  {} {desc}\n", theme.code(&padded)));
    }
    out
}

/// Writes a background `[imp up]` supervisor notice to `supervisor.log` and
/// forwards it through the REPL notice channel when active so it never garbles
/// the `imp> ` prompt; falls back to `stderr` when no REPL is attached.
pub(super) fn emit_supervisor_notice(
    layout: &SuperviseLayout,
    notice_tx: Option<&UnboundedSender<String>>,
    msg: &str,
) {
    let Some(tx) = notice_tx else {
        eprintln!("{msg}");
        return;
    };
    if let Ok(mut file) = open_log_file_0600(&layout.logs_dir.join("supervisor.log")) {
        let _ = writeln!(file, "{msg}");
    }
    if tx.send(msg.to_string()).is_err() {
        eprintln!("{msg}");
    }
}

/// Spawns a detached OS thread that reads at most one line from `reader` per
/// request sent on `req_tx`. Keeping the thread idle between prompts avoids
/// stealing `stdin` bytes from interactive child commands (such as `imp secret
/// set`) and avoids blocking Tokio's runtime shutdown pool on `Ctrl+C`.
fn spawn_on_demand_line_reader<F>(
    mut read_one: F,
) -> (
    std::sync::mpsc::SyncSender<()>,
    tokio::sync::mpsc::Receiver<io::Result<Option<String>>>,
)
where
    F: FnMut(&mut String) -> io::Result<usize> + Send + 'static,
{
    let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (line_tx, line_rx) = tokio::sync::mpsc::channel::<io::Result<Option<String>>>(1);
    std::thread::spawn(move || {
        let mut buf = String::new();
        while req_rx.recv().is_ok() {
            buf.clear();
            let item = loop {
                match read_one(&mut buf) {
                    Ok(0) => break Ok(None),
                    Ok(_) => break Ok(Some(std::mem::take(&mut buf))),
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => break Err(err),
                }
            };
            let is_eof = matches!(item, Ok(None));
            if line_tx.blocking_send(item).is_err() || is_eof {
                break;
            }
        }
    });
    (req_tx, line_rx)
}

enum ReplTransport {
    Stdio {
        req_tx: std::sync::mpsc::SyncSender<()>,
        line_rx: tokio::sync::mpsc::Receiver<io::Result<Option<String>>>,
        line_pending: bool,
        theme: Theme,
        #[cfg(all(unix, feature = "pkg-turn"))]
        termios: Option<crate::cli::secret::StdinTermiosGuard>,
    },
    Injected {
        reader: Box<dyn AsyncBufRead + Unpin + Send>,
        writer: Box<dyn AsyncWrite + Unpin + Send>,
        line_buf: String,
        theme: Theme,
    },
}

impl ReplTransport {
    fn stdio() -> Self {
        let (req_tx, line_rx) =
            spawn_on_demand_line_reader(|buf| io::stdin().lock().read_line(buf));
        Self::Stdio {
            req_tx,
            line_rx,
            line_pending: false,
            theme: Theme::stdout(),
            #[cfg(all(unix, feature = "pkg-turn"))]
            termios: crate::cli::secret::StdinTermiosGuard::capture().ok(),
        }
    }

    fn injected(io: UpReplIo) -> Self {
        Self::Injected {
            reader: io.reader,
            writer: io.writer,
            line_buf: String::new(),
            theme: Theme::new(OutputMode::Plain, true, 100, false),
        }
    }

    const fn theme(&self) -> Theme {
        match self {
            Self::Stdio { theme, .. } | Self::Injected { theme, .. } => *theme,
        }
    }

    fn restore_terminal(&self) {
        #[cfg(all(unix, feature = "pkg-turn"))]
        if let Self::Stdio {
            termios: Some(guard),
            ..
        } = self
        {
            guard.restore();
        }
    }

    async fn write_text(&mut self, text: &str) {
        match self {
            Self::Stdio { .. } => {
                let mut out = io::stdout().lock();
                let _ = out.write_all(text.as_bytes());
                let _ = out.flush();
            }
            Self::Injected { writer, .. } => {
                let _ = writer.write_all(text.as_bytes()).await;
                let _ = writer.flush().await;
            }
        }
    }

    async fn write_prompt(&mut self) {
        let prompt = if self.theme().is_human() {
            self.theme().bold(UP_REPL_PROMPT)
        } else {
            UP_REPL_PROMPT.to_string()
        };
        self.write_text(&prompt).await;
    }

    async fn write_idle_notice(&mut self, msg: &str) {
        let line = if self.theme().is_human() {
            format!("\r\x1b[2K{}\n", self.theme().dim(msg))
        } else {
            format!("\n{msg}\n")
        };
        self.write_text(&line).await;
        self.write_prompt().await;
    }

    async fn next_line(&mut self) -> io::Result<Option<String>> {
        match self {
            Self::Stdio {
                req_tx,
                line_rx,
                line_pending,
                ..
            } => {
                if !*line_pending {
                    if req_tx.send(()).is_err() {
                        return Ok(None);
                    }
                    *line_pending = true;
                }
                let res = line_rx.recv().await;
                *line_pending = false;
                res.unwrap_or(Ok(None))
            }
            Self::Injected {
                reader, line_buf, ..
            } => match reader.read_line(line_buf).await {
                Ok(0) if line_buf.is_empty() => Ok(None),
                Ok(_) => Ok(Some(std::mem::take(line_buf))),
                Err(err) => {
                    line_buf.clear();
                    Err(err)
                }
            },
        }
    }

    /// Runs a dispatched `imp` child process, returning `true` if cancelled by `stop`.
    async fn run_child(
        &mut self,
        imp_bin: &Path,
        subcommand: ReplSubcommand,
        argv: &[OsString],
        stop: &CancellationToken,
    ) -> bool {
        let mut cmd = tokio::process::Command::new(imp_bin);
        cmd.args(argv)
            .env_remove(ENV_SUPERVISE_DETACHED)
            .kill_on_drop(true);

        match self {
            Self::Stdio { .. } => {
                cmd.stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(err) => {
                        self.write_text(&format!(
                            "Failed to run 'imp {}': {err}\n",
                            subcommand.as_str()
                        ))
                        .await;
                        return false;
                    }
                };
                let (cancelled, wait_err) = tokio::select! {
                    biased;
                    () = stop.cancelled() => {
                        let _ = child.kill().await;
                        (true, None)
                    }
                    res = child.wait() => (false, res.err()),
                };
                self.restore_terminal();
                if let Some(err) = wait_err {
                    self.write_text(&format!(
                        "Failed waiting for 'imp {}': {err}\n",
                        subcommand.as_str()
                    ))
                    .await;
                }
                cancelled
            }
            Self::Injected { writer, .. } => {
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(err) => {
                        let msg = format!("Failed to run 'imp {}': {err}\n", subcommand.as_str());
                        let _ = writer.write_all(msg.as_bytes()).await;
                        let _ = writer.flush().await;
                        return false;
                    }
                };
                stream_piped_child(&mut child, writer.as_mut(), subcommand.as_str(), stop).await
            }
        }
    }
}

async fn read_optional_pipe<R: AsyncRead + Unpin>(
    pipe: &mut Option<R>,
    buf: &mut [u8],
) -> io::Result<usize> {
    match pipe.as_mut() {
        Some(reader) => reader.read(buf).await,
        None => std::future::pending().await,
    }
}

async fn stream_piped_child(
    child: &mut tokio::process::Child,
    writer: &mut (dyn AsyncWrite + Unpin + Send),
    label: &str,
    stop: &CancellationToken,
) -> bool {
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut out_buf = vec![0u8; PIPE_READ_BUF_BYTES];
    let mut err_buf = vec![0u8; PIPE_READ_BUF_BYTES];
    let mut last_byte: Option<u8> = None;

    while stdout.is_some() || stderr.is_some() {
        tokio::select! {
            biased;
            () = stop.cancelled() => {
                let _ = child.kill().await;
                return true;
            }
            res = read_optional_pipe(&mut stdout, &mut out_buf) => {
                match res {
                    Ok(0) | Err(_) => stdout = None,
                    Ok(n) => {
                        last_byte = Some(out_buf[n - 1]);
                        let _ = writer.write_all(&out_buf[..n]).await;
                        let _ = writer.flush().await;
                    }
                }
            }
            res = read_optional_pipe(&mut stderr, &mut err_buf) => {
                match res {
                    Ok(0) | Err(_) => stderr = None,
                    Ok(n) => {
                        last_byte = Some(err_buf[n - 1]);
                        let _ = writer.write_all(&err_buf[..n]).await;
                        let _ = writer.flush().await;
                    }
                }
            }
        }
    }

    let wait_res = tokio::select! {
        biased;
        () = stop.cancelled() => {
            let _ = child.kill().await;
            return true;
        }
        res = child.wait() => res,
    };
    if last_byte.is_some_and(|b| b != b'\n') {
        let _ = writer.write_all(b"\n").await;
    }
    if let Err(err) = wait_res {
        let msg = format!("Failed waiting for 'imp {label}': {err}\n");
        let _ = writer.write_all(msg.as_bytes()).await;
    }
    let _ = writer.flush().await;
    false
}

async fn open_browser_url(url: &str, stop: &CancellationToken) -> Option<String> {
    let (opener_name, opener) = match resolve_browser_opener() {
        Ok(pair) => pair,
        Err(BrowserOpenerError::NoDisplay) => {
            return Some(format!(
                "No desktop display (DISPLAY/WAYLAND_DISPLAY) available; open {url} manually.\n"
            ));
        }
        Err(BrowserOpenerError::NotFound(name)) => {
            return Some(format!(
                "Browser opener '{name}' was not found in PATH; open {url} manually.\n"
            ));
        }
    };
    let mut cmd = tokio::process::Command::new(&opener);
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return Some(format!(
                "Failed to launch '{opener_name}': {err}; open {url} manually.\n"
            ));
        }
    };
    tokio::select! {
        biased;
        () = stop.cancelled() => {
            let _ = child.kill().await;
            None
        }
        () = tokio::time::sleep(BROWSER_OPEN_TIMEOUT) => {
            let _ = child.kill().await;
            Some(format!("Timed out waiting for '{opener_name}'; open {url} manually.\n"))
        }
        res = child.wait() => match res {
            Ok(status) if status.success() => Some(format!("Opened {url}\n")),
            Ok(status) => Some(format!(
                "'{opener_name}' exited with status {status}; open {url} manually.\n"
            )),
            Err(err) => Some(format!(
                "Failed waiting for '{opener_name}': {err}; open {url} manually.\n"
            )),
        },
    }
}

fn current_local_ui_url(
    status_state: &Arc<Mutex<SupervisorStatusState>>,
    fallback: &str,
) -> String {
    let raw = lock_or_recover(status_state)
        .ui_url
        .clone()
        .unwrap_or_else(|| fallback.to_string());
    format_local_browser_url(&raw).0
}

fn request_shutdown(status_state: &Arc<Mutex<SupervisorStatusState>>, shutdown_notify: &Notify) {
    {
        let mut st = lock_or_recover(status_state);
        st.shutting_down = true;
        st.phase = "stopping".to_string();
    }
    shutdown_notify.notify_one();
    shutdown_notify.notify_waiters();
}

pub(super) async fn run_up_repl_stdio(session: UpReplSession) -> ReplExit {
    run_up_repl_loop(ReplTransport::stdio(), session).await
}

pub(super) async fn run_up_repl_injected(io: UpReplIo, session: UpReplSession) -> ReplExit {
    run_up_repl_loop(ReplTransport::injected(io), session).await
}

async fn run_up_repl_loop(mut transport: ReplTransport, mut session: UpReplSession) -> ReplExit {
    let mut notices_closed = false;

    loop {
        while let Ok(msg) = session.notice_rx.try_recv() {
            let line = if transport.theme().is_human() {
                format!("{}\n", transport.theme().dim(&msg))
            } else {
                format!("{msg}\n")
            };
            transport.write_text(&line).await;
        }
        if session.stop.is_cancelled() {
            transport.restore_terminal();
            return ReplExit::Cancelled;
        }

        transport.write_prompt().await;

        let line_res = loop {
            tokio::select! {
                biased;
                () = session.stop.cancelled() => {
                    transport.write_text("\n").await;
                    transport.restore_terminal();
                    return ReplExit::Cancelled;
                }
                notice = session.notice_rx.recv(), if !notices_closed => {
                    match notice {
                        Some(msg) => transport.write_idle_notice(&msg).await,
                        None => notices_closed = true,
                    }
                }
                res = transport.next_line() => break res,
            }
        };

        let line = match line_res {
            Ok(Some(line)) => line,
            Ok(None) => {
                transport
                    .write_text("\nStopping Impromptu (data preserved)...\n")
                    .await;
                request_shutdown(&session.status_state, &session.shutdown_notify);
                transport.restore_terminal();
                return ReplExit::ShutdownRequested;
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                transport
                    .write_text(&format!("Failed reading input: {err}\n"))
                    .await;
                continue;
            }
            Err(err) => {
                transport
                    .write_text(&format!(
                        "\nInput stream closed ({err}); press Ctrl+C or run 'imp down' to stop.\n"
                    ))
                    .await;
                transport.restore_terminal();
                return ReplExit::Cancelled;
            }
        };

        match parse_repl_line(&line) {
            Ok(ReplCommand::Empty) => {}
            Ok(ReplCommand::Help) => {
                let help = render_repl_help(transport.theme());
                transport.write_text(&help).await;
            }
            Ok(ReplCommand::Open) => {
                let url = current_local_ui_url(&session.status_state, &session.fallback_ui_url);
                match open_browser_url(&url, &session.stop).await {
                    Some(msg) => transport.write_text(&msg).await,
                    None => {
                        transport.restore_terminal();
                        return ReplExit::Cancelled;
                    }
                }
            }
            Ok(ReplCommand::Shutdown) => {
                transport
                    .write_text("Stopping Impromptu (data preserved)...\n")
                    .await;
                request_shutdown(&session.status_state, &session.shutdown_notify);
                transport.restore_terminal();
                return ReplExit::ShutdownRequested;
            }
            Ok(ReplCommand::Dispatch { subcommand, args }) => {
                let argv = build_dispatch_argv(subcommand, &args, &session.dispatch_env);
                if transport
                    .run_child(&session.imp_bin, subcommand, &argv, &session.stop)
                    .await
                {
                    transport.restore_terminal();
                    return ReplExit::Cancelled;
                }
            }
            Ok(ReplCommand::Unknown(cmd)) => {
                transport
                    .write_text(&format!("{}\n", format_unknown_command(&cmd)))
                    .await;
            }
            Err(msg) => {
                transport.write_text(&format!("{msg}\n")).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::AgentCli;
    use clap::Parser;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::BufReader;

    fn sample_env() -> ReplDispatchEnv {
        ReplDispatchEnv {
            config_path: Some(PathBuf::from("/tmp/cfg/config.toml")),
            store_path: PathBuf::from("/tmp/state/store.db"),
            state_dir: PathBuf::from("/tmp/state"),
        }
    }

    fn argv_strings(argv: &[OsString]) -> Vec<String> {
        argv.iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    fn parse_and_build(line: &str, env: &ReplDispatchEnv) -> Vec<String> {
        match parse_repl_line(line).expect("parse repl line") {
            ReplCommand::Dispatch { subcommand, args } => {
                argv_strings(&build_dispatch_argv(subcommand, &args, env))
            }
            other => panic!("expected Dispatch for {line:?}, got {other:?}"),
        }
    }

    #[test]
    fn parses_builtin_empty_prefixed_quoted_and_unknown_commands() {
        for blank in ["", "   ", "\t\r\n"] {
            assert_eq!(parse_repl_line(blank), Ok(ReplCommand::Empty));
        }
        for help in ["help", "?", "  help  ", "imp", "imp help", "imp ?"] {
            assert_eq!(parse_repl_line(help), Ok(ReplCommand::Help));
        }
        for open in ["open", "imp open"] {
            assert_eq!(parse_repl_line(open), Ok(ReplCommand::Open));
        }
        assert!(parse_repl_line("open https://example.com").is_err());

        for stop in ["down", "stop", "quit", "exit", "imp down", "  quit\n"] {
            assert_eq!(parse_repl_line(stop), Ok(ReplCommand::Shutdown));
        }
        for bad_stop in [
            "down --help",
            "down --dry-run",
            "down --tailscale-off",
            "exit 1",
        ] {
            let err = parse_repl_line(bad_stop).expect_err("stop with args must not shut down");
            assert!(err.contains("takes no arguments here"), "got {err}");
        }

        let up_err = parse_repl_line("imp up").expect_err("nested up must be rejected");
        assert!(up_err.contains("already running"), "got {up_err}");

        assert_eq!(
            parse_repl_line(r#"pair --label "Owner's iPhone" --ttl 600"#),
            Ok(ReplCommand::Dispatch {
                subcommand: ReplSubcommand::Pair,
                args: vec![
                    "--no-wait".into(),
                    "--label".into(),
                    "Owner's iPhone".into(),
                    "--ttl".into(),
                    "600".into(),
                ],
            })
        );
        assert_eq!(
            parse_repl_line("imp pair --label 'Living Room iPad'"),
            Ok(ReplCommand::Dispatch {
                subcommand: ReplSubcommand::Pair,
                args: vec![
                    "--no-wait".into(),
                    "--label".into(),
                    "Living Room iPad".into()
                ],
            })
        );
        assert_eq!(
            parse_repl_line("pair --wait"),
            Ok(ReplCommand::Dispatch {
                subcommand: ReplSubcommand::Pair,
                args: vec![],
            })
        );
        assert_eq!(
            parse_repl_line("pair --no-wait"),
            Ok(ReplCommand::Dispatch {
                subcommand: ReplSubcommand::Pair,
                args: vec!["--no-wait".into()],
            })
        );
        assert_eq!(
            parse_repl_line("pair --label --wait"),
            Ok(ReplCommand::Dispatch {
                subcommand: ReplSubcommand::Pair,
                args: vec!["--no-wait".into(), "--label".into(), "--wait".into()],
            })
        );
        assert_eq!(
            parse_repl_line("pair -- --wait"),
            Ok(ReplCommand::Dispatch {
                subcommand: ReplSubcommand::Pair,
                args: vec!["--no-wait".into(), "--".into(), "--wait".into()],
            })
        );
        assert_eq!(
            parse_repl_line("pair --list"),
            Ok(ReplCommand::Dispatch {
                subcommand: ReplSubcommand::Pair,
                args: vec!["--list".into()],
            })
        );
        assert_eq!(
            parse_repl_line("pair --wait --no-wait"),
            Err("Cannot combine '--wait' and '--no-wait'.".into())
        );
        assert!(parse_repl_line(r#"pair --label "unclosed"#).is_err());
        assert!(parse_repl_line(r"pair --label foo\").is_err());

        assert_eq!(
            parse_repl_line("frobnicate 1 2"),
            Ok(ReplCommand::Unknown("frobnicate".into()))
        );
        assert_eq!(
            format_unknown_command("frobnicate"),
            "Unknown command 'frobnicate'. Type 'help' for available commands."
        );
        let escaped = format_unknown_command("bad\x1b[31mcmd\n");
        assert!(
            !escaped.contains('\x1b') && !escaped.contains('\n'),
            "got {escaped:?}"
        );
        let long = format_unknown_command(&"x".repeat(120));
        assert!(long.contains("..."), "got {long}");
    }

    #[test]
    fn builds_valid_clap_argv_and_inherits_live_flags_without_clobbering_overrides() {
        let env = sample_env();

        assert_eq!(
            parse_and_build("pair", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "pair",
                "--no-wait",
            ]
        );
        assert_eq!(
            parse_and_build("imp pair", &env),
            parse_and_build("pair", &env)
        );
        assert_eq!(
            parse_and_build("pair --wait", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "pair",
            ]
        );
        assert_eq!(
            parse_and_build("status", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "status",
                "--data-dir",
                "/tmp/state",
            ]
        );
        assert_eq!(
            parse_and_build(
                "status --config=/other/c.toml --state /other/s.db --data-dir /other",
                &env
            ),
            vec![
                "status",
                "--config=/other/c.toml",
                "--state",
                "/other/s.db",
                "--data-dir",
                "/other",
            ]
        );
        assert_eq!(
            parse_and_build("secret list", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "secret",
                "list",
            ]
        );
        assert_eq!(
            parse_and_build("pkg list", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "pkg",
                "list",
            ]
        );
        assert_eq!(
            parse_and_build("state", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "state",
                "--help",
            ]
        );
        assert_eq!(
            parse_and_build("state backup --dry-run", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "state",
                "backup",
                "--data-dir",
                "/tmp/state",
                "--dry-run",
            ]
        );
        assert_eq!(
            parse_and_build("upgrade --check", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "upgrade",
                "--data-dir",
                "/tmp/state",
                "--check",
            ]
        );
        assert_eq!(
            parse_and_build("upgrade status", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "upgrade",
                "status",
                "--data-dir",
                "/tmp/state",
            ]
        );
        assert_eq!(
            parse_and_build("upgrade check", &env),
            vec![
                "--config",
                "/tmp/cfg/config.toml",
                "--state",
                "/tmp/state/store.db",
                "upgrade",
                "check",
            ]
        );

        let no_cfg_env = ReplDispatchEnv {
            config_path: None,
            ..env.clone()
        };
        assert_eq!(
            parse_and_build("pair", &no_cfg_env),
            vec!["--state", "/tmp/state/store.db", "pair", "--no-wait"]
        );

        // Verify every generated argv parses cleanly with the real `imp` clap surface.
        for line in [
            "pair",
            "imp pair",
            "pair --wait",
            "pair --list",
            r#"pair --label "My Phone""#,
            "status",
            "status --check",
            "status --config=/other/c.toml --state /other/s.db --data-dir /other",
            "secret list",
            "pkg list",
            "state seed --dry-run",
            "state mirror --status",
            "state migrate --dry-run",
            "state backup",
            "upgrade --check",
            "upgrade status",
            "upgrade check",
            "agent --name worker1 --state-url http://127.0.0.1:7701",
        ] {
            let mut full = vec!["imp".to_string()];
            full.extend(parse_and_build(line, &env));
            let parsed = AgentCli::try_parse_from(&full);
            assert!(
                parsed.is_ok(),
                "line {line:?} -> {full:?} failed: {:?}",
                parsed.err()
            );
        }

        // Bare `state` triggers DisplayHelp rather than launching a stdio NDJSON server.
        let mut bare_state = vec!["imp".to_string()];
        bare_state.extend(parse_and_build("state", &env));
        let err = AgentCli::try_parse_from(&bare_state).expect_err("bare state must display help");
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
    }

    #[test]
    fn renders_command_bar_and_help_plain_and_human() {
        let plain = Theme::new(OutputMode::Plain, true, 100, false);
        assert_eq!(render_repl_command_bar(plain), UP_REPL_COMMAND_BAR);
        let help = render_repl_help(plain);
        assert!(!help.contains('\x1b'));
        for cmd in [
            "pair", "status", "open", "secret", "pkg", "state", "upgrade", "agent", "down", "help",
        ] {
            assert!(help.contains(cmd), "help missing {cmd}:\n{help}");
        }

        let human = Theme::new(OutputMode::Human, true, 100, true);
        let bar = render_repl_command_bar(human);
        assert!(bar.contains("pair · status · open · pkg · secret · upgrade · down · help"));
        assert!(bar.contains("(Ctrl+C to stop)"));
    }

    #[tokio::test]
    async fn on_demand_reader_does_not_read_ahead_between_requests() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_bg = Arc::clone(&calls);
        let (req_tx, mut line_rx) = spawn_on_demand_line_reader(move |buf| {
            let n = calls_bg.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => {
                    buf.push_str("first\n");
                    Ok(6)
                }
                1 => {
                    buf.push_str("second\n");
                    Ok(7)
                }
                _ => Ok(0),
            }
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "must stay idle before first prompt"
        );

        req_tx.send(()).unwrap();
        assert_eq!(
            line_rx.recv().await.unwrap().unwrap().as_deref(),
            Some("first\n")
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "must not steal stdin while child runs"
        );

        req_tx.send(()).unwrap();
        assert_eq!(
            line_rx.recv().await.unwrap().unwrap().as_deref(),
            Some("second\n")
        );
        req_tx.send(()).unwrap();
        assert_eq!(line_rx.recv().await.unwrap().unwrap(), None);
    }

    #[tokio::test]
    async fn repl_loop_handles_notices_eof_and_cancels_inflight_child() {
        let tmp = tempfile::TempDir::new().unwrap();
        let layout = SuperviseLayout::from_dirs(
            tmp.path().join("cfg"),
            None,
            tmp.path().join("state"),
            tmp.path().join("state/store.db"),
            "127.0.0.1".into(),
            7700,
        );
        std::fs::create_dir_all(&layout.logs_dir).unwrap();

        let (mut in_tx, in_rx) = tokio::io::duplex(4096);
        let (out_tx, mut out_rx) = tokio::io::duplex(4096);
        let (notice_tx, notice_rx) = tokio::sync::mpsc::unbounded_channel();
        let status_state = Arc::new(Mutex::new(SupervisorStatusState::new(None)));
        let shutdown_notify = Arc::new(Notify::new());
        let stop = CancellationToken::new();

        let task = tokio::spawn(run_up_repl_injected(
            UpReplIo::new(BufReader::new(in_rx), out_tx),
            UpReplSession {
                imp_bin: PathBuf::from("/bin/sh"),
                dispatch_env: ReplDispatchEnv::from_layout(&layout),
                fallback_ui_url: "http://127.0.0.1:7700".into(),
                status_state: Arc::clone(&status_state),
                shutdown_notify: Arc::clone(&shutdown_notify),
                stop: stop.clone(),
                notice_rx,
            },
        ));

        let mut captured = String::new();
        let mut buf = [0u8; 1024];
        while !captured.ends_with(UP_REPL_PROMPT) {
            let n = out_rx.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF waiting for prompt: {captured:?}");
            captured.push_str(&String::from_utf8_lossy(&buf[..n]));
        }

        emit_supervisor_notice(&layout, Some(&notice_tx), "[imp up] imp ui restarted");
        while !captured.contains("[imp up] imp ui restarted\nimp> ") {
            let n = out_rx.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF waiting for notice: {captured:?}");
            captured.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        let log_text = std::fs::read_to_string(layout.logs_dir.join("supervisor.log")).unwrap();
        assert!(log_text.contains("[imp up] imp ui restarted"));

        in_tx.write_all(b"help\nnope\n").await.unwrap();
        drop(in_tx);
        let mut tail = String::new();
        let (exit_res, _) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(task, out_rx.read_to_string(&mut tail))
        })
        .await
        .expect("repl exits on EOF");
        assert_eq!(exit_res.unwrap(), ReplExit::ShutdownRequested);
        assert!(lock_or_recover(&status_state).shutting_down);
        captured.push_str(&tail);
        assert!(captured.contains("Available commands"));
        assert!(captured.contains("Unknown command 'nope'. Type 'help' for available commands."));
        assert!(captured.contains("Stopping Impromptu (data preserved)..."));

        // Cancellation kills and reaps an in-flight child command promptly.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let sleeper = tmp.path().join("fake-imp.sh");
            std::fs::write(&sleeper, "#!/bin/sh\necho started\nexec sleep 30\n").unwrap();
            std::fs::set_permissions(&sleeper, std::fs::Permissions::from_mode(0o755)).unwrap();

            let (mut in_tx2, in_rx2) = tokio::io::duplex(4096);
            let (out_tx2, mut out_rx2) = tokio::io::duplex(4096);
            let (_ntx, nrx) = tokio::sync::mpsc::unbounded_channel();
            let stop2 = CancellationToken::new();
            let task2 = tokio::spawn(run_up_repl_injected(
                UpReplIo::new(BufReader::new(in_rx2), out_tx2),
                UpReplSession {
                    imp_bin: sleeper,
                    dispatch_env: ReplDispatchEnv::from_layout(&layout),
                    fallback_ui_url: "http://127.0.0.1:7700".into(),
                    status_state: Arc::new(Mutex::new(SupervisorStatusState::new(None))),
                    shutdown_notify: Arc::new(Notify::new()),
                    stop: stop2.clone(),
                    notice_rx: nrx,
                },
            ));
            in_tx2.write_all(b"status\n").await.unwrap();
            let mut seen = String::new();
            while !seen.contains("started\n") {
                let n = tokio::time::timeout(Duration::from_secs(5), out_rx2.read(&mut buf))
                    .await
                    .expect("child starts")
                    .unwrap();
                assert!(n > 0, "unexpected EOF waiting for child output: {seen:?}");
                seen.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            stop2.cancel();
            let exit2 = tokio::time::timeout(Duration::from_secs(5), task2)
                .await
                .expect("repl cancels promptly")
                .unwrap();
            assert_eq!(exit2, ReplExit::Cancelled);
        }
    }
}
