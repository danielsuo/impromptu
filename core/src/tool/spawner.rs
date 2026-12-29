//! Pure zero-I/O child process-group spawning contract (`ChildSpawner`, `ChildHandle`,
//! `ChildSpec`, `ChildOutput`, `ChildExit`, `ChildError`; `specs/packages.md` §§2.1, 2.8, 7.3).
//!
//! Host runtimes (such as `imp/src/runtime/`) implement [`ChildSpawner`] with OS process-group
//! isolation, sensitive-environment scrubbing, and parent-death signaling. This module contains
//! only pure data types, validation, and non-I/O `tokio::sync` channel handles so packages can
//! depend on it without pulling in OS process, filesystem, network, or environment I/O.
//!
//! Never place secrets in [`ChildSpec::args`] or [`ChildSpec::env`]; scoped zeroizing secret
//! bindings remain on `ScopedSecretEnv` until `W4.1a-2`/`W4.1b` relocates it out of the legacy
//! child I/O module without duplicating the type.

use super::remote::validate_env_key;
use crate::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const fn default_true() -> bool {
    true
}

const fn default_piped() -> ChildStdio {
    ChildStdio::Piped
}

/// Stdio disposition requested for a spawned child stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChildStdio {
    Inherit,
    #[default]
    Null,
    Piped,
}

/// Pure declarative specification for spawning a process-group-isolated child.
///
/// Environment application order enforced by host [`ChildSpawner`] implementations:
/// 1. If [`Self::env_clear`] is `true`, start from an empty environment; otherwise inherit parent.
/// 2. If [`Self::scrub_env`] is `true`, remove sensitive inherited variables except those matching
///    [`Self::env_passthrough`] (the host's non-passthrough denylist always wins).
/// 3. Remove keys listed in [`Self::env_remove`].
/// 4. Apply explicit non-secret overrides in [`Self::env`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChildSpec {
    /// Executable name or path (must be non-empty, non-whitespace, and free of NUL bytes).
    pub program: String,
    /// Positional arguments passed directly without a shell (must be free of NUL bytes).
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory for the child process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Explicit non-secret environment overrides applied after clearing, scrubbing, and removals.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Inherited environment variable names removed before applying [`Self::env`].
    #[serde(default)]
    pub env_remove: BTreeSet<String>,
    /// When `true`, start from an empty environment instead of inheriting from the parent.
    #[serde(default)]
    pub env_clear: bool,
    /// When `true` (default), scrub sensitive inherited parent environment variables except
    /// entries matching [`Self::env_passthrough`].
    #[serde(default = "default_true")]
    pub scrub_env: bool,
    /// Exact names or `*`/`?` wildcard patterns exempted from sensitive-env scrubbing.
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    /// Stdin disposition (`Null` by default; [`Self::with_stdin_bytes`] sets `Piped`).
    #[serde(default)]
    pub stdin: ChildStdio,
    /// Stdout disposition (`Piped` by default).
    #[serde(default = "default_piped")]
    pub stdout: ChildStdio,
    /// Stderr disposition (`Piped` by default).
    #[serde(default = "default_piped")]
    pub stderr: ChildStdio,
    /// Optional stdin payload written and closed before waiting in [`ChildSpawner::run`].
    /// Requires [`Self::stdin`] to be [`ChildStdio::Piped`]. Leave `None` when driving stdin
    /// interactively via [`ChildHandle::take_pipes`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin_bytes: Option<Vec<u8>>,
    /// Optional execution timeout; when present, must be greater than zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Duration>,
    /// Optional cap on captured stdout bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_stdout_bytes: Option<usize>,
    /// Optional cap on captured stderr bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_stderr_bytes: Option<usize>,
    /// Reap the entire child process group on drop unless disarmed after clean exit
    /// (defaults to `true`).
    #[serde(default = "default_true")]
    pub kill_on_drop: bool,
    /// Request parent-death termination when the spawning host exits (defaults to `true`).
    #[serde(default = "default_true")]
    pub die_with_parent: bool,
}

fn validate_strict_env_key(field: &str, key: &str) -> Result<(), ChildError> {
    if key.contains('=') {
        return Err(ChildError::invalid_spec(format!(
            "invalid {field} key (must be a name only, never KEY=VALUE)"
        )));
    }
    if key != key.trim() || validate_env_key(key).is_err() {
        return Err(ChildError::invalid_spec(format!(
            "invalid {field} key (expected trimmed ASCII identifier)"
        )));
    }
    Ok(())
}

fn validate_env_passthrough_pattern(pattern: &str) -> Result<(), ChildError> {
    if pattern.contains('=') {
        return Err(ChildError::invalid_spec(
            "invalid env_passthrough pattern (must be a name or wildcard, never KEY=VALUE)",
        ));
    }
    if pattern.is_empty()
        || pattern != pattern.trim()
        || pattern.as_bytes()[0].is_ascii_digit()
        || !pattern
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'*' | b'?'))
    {
        return Err(ChildError::invalid_spec(
            "invalid env_passthrough pattern (expected trimmed ASCII identifier or '*'/'?' wildcard)",
        ));
    }
    Ok(())
}

impl ChildSpec {
    /// Constructs a [`ChildSpec`] with fail-closed defaults (`scrub_env`, `kill_on_drop`, and
    /// `die_with_parent` enabled; `stdin = Null`, `stdout = Piped`, `stderr = Piped`).
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            env_remove: BTreeSet::new(),
            env_clear: false,
            scrub_env: true,
            env_passthrough: Vec::new(),
            stdin: ChildStdio::Null,
            stdout: ChildStdio::Piped,
            stderr: ChildStdio::Piped,
            stdin_bytes: None,
            timeout: None,
            max_stdout_bytes: None,
            max_stderr_bytes: None,
            kill_on_drop: true,
            die_with_parent: true,
        }
    }

    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn with_env_remove(mut self, key: impl Into<String>) -> Self {
        self.env_remove.insert(key.into());
        self
    }

    pub fn with_env_clear(mut self, env_clear: bool) -> Self {
        self.env_clear = env_clear;
        self
    }

    pub fn with_scrub_env(mut self, scrub_env: bool) -> Self {
        self.scrub_env = scrub_env;
        self
    }

    pub fn with_env_passthrough<I, S>(mut self, patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.env_passthrough.extend(patterns.into_iter().map(Into::into));
        self
    }

    pub fn with_stdio(
        mut self,
        stdin: ChildStdio,
        stdout: ChildStdio,
        stderr: ChildStdio,
    ) -> Self {
        self.stdin = stdin;
        self.stdout = stdout;
        self.stderr = stderr;
        self
    }

    /// Sets the stdin payload and switches [`Self::stdin`] to [`ChildStdio::Piped`].
    pub fn with_stdin_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = ChildStdio::Piped;
        self.stdin_bytes = Some(bytes.into());
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn with_max_stdout_bytes(mut self, max_bytes: usize) -> Self {
        self.max_stdout_bytes = Some(max_bytes);
        self
    }

    pub fn with_max_stderr_bytes(mut self, max_bytes: usize) -> Self {
        self.max_stderr_bytes = Some(max_bytes);
        self
    }

    pub fn with_kill_on_drop(mut self, kill_on_drop: bool) -> Self {
        self.kill_on_drop = kill_on_drop;
        self
    }

    pub fn with_die_with_parent(mut self, die_with_parent: bool) -> Self {
        self.die_with_parent = die_with_parent;
        self
    }

    /// Validates structural invariants before handing `self` to an OS-backed [`ChildSpawner`].
    pub fn validate(&self) -> Result<(), ChildError> {
        if self.program.trim().is_empty() {
            return Err(ChildError::invalid_spec("program must not be empty"));
        }
        if self.program.contains('\0') {
            return Err(ChildError::invalid_spec("program must not contain NUL bytes"));
        }
        for (idx, arg) in self.args.iter().enumerate() {
            if arg.contains('\0') {
                return Err(ChildError::invalid_spec(format!(
                    "args[{idx}] must not contain NUL bytes"
                )));
            }
        }
        if let Some(cwd) = &self.cwd {
            let raw = cwd.as_os_str();
            if raw.is_empty() {
                return Err(ChildError::invalid_spec("cwd must not be empty"));
            }
            if raw.as_encoded_bytes().contains(&0) {
                return Err(ChildError::invalid_spec("cwd must not contain NUL bytes"));
            }
        }
        for (key, value) in &self.env {
            validate_strict_env_key("env", key)?;
            if value.contains('\0') {
                return Err(ChildError::invalid_spec(format!(
                    "env['{key}'] value must not contain NUL bytes"
                )));
            }
        }
        for key in &self.env_remove {
            validate_strict_env_key("env_remove", key)?;
        }
        for pattern in &self.env_passthrough {
            validate_env_passthrough_pattern(pattern)?;
        }
        if self.stdin_bytes.is_some() && self.stdin != ChildStdio::Piped {
            return Err(ChildError::invalid_spec(
                "stdin_bytes requires stdin to be ChildStdio::Piped",
            ));
        }
        if self.timeout == Some(Duration::ZERO) {
            return Err(ChildError::invalid_spec("timeout must be greater than zero"));
        }
        Ok(())
    }
}

/// Termination outcome of a supervised child process group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChildExit {
    /// Process exited normally with an explicit exit status code.
    Exited { code: i32 },
    /// Process was terminated by an OS signal number.
    Signaled { signal: i32 },
    /// Process group was killed after exceeding [`ChildSpec::timeout`].
    TimedOut,
    /// Process group was killed because the caller's [`CancellationToken`] fired.
    Cancelled,
}

impl ChildExit {
    /// Returns `true` strictly when the child exited with status code `0`.
    pub const fn success(self) -> bool {
        matches!(self, Self::Exited { code: 0 })
    }

    /// Returns the exit status code when [`Self::Exited`].
    pub const fn code(self) -> Option<i32> {
        match self {
            Self::Exited { code } => Some(code),
            Self::Signaled { .. } | Self::TimedOut | Self::Cancelled => None,
        }
    }

    /// Returns the terminating signal number when [`Self::Signaled`].
    pub const fn signal(self) -> Option<i32> {
        match self {
            Self::Signaled { signal } => Some(signal),
            Self::Exited { .. } | Self::TimedOut | Self::Cancelled => None,
        }
    }

    /// Returns `true` when the child was terminated due to timeout.
    pub const fn is_timed_out(self) -> bool {
        matches!(self, Self::TimedOut)
    }

    /// Returns `true` when the child was terminated due to cancellation.
    pub const fn is_cancelled(self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// Captured termination status and buffered stdio returned by [`ChildSpawner::run`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChildOutput {
    pub exit: ChildExit,
    #[serde(default)]
    pub stdout: Vec<u8>,
    #[serde(default)]
    pub stderr: Vec<u8>,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
}

impl ChildOutput {
    pub fn exited(code: i32, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self {
            exit: ChildExit::Exited { code },
            stdout,
            stderr,
            stdout_truncated: false,
            stderr_truncated: false,
        }
    }

    pub fn timed_out() -> Self {
        Self {
            exit: ChildExit::TimedOut,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        }
    }

    pub fn cancelled() -> Self {
        Self {
            exit: ChildExit::Cancelled,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        }
    }

    /// Returns `true` strictly when [`Self::exit`] succeeded (`code == 0`).
    pub const fn success(&self) -> bool {
        self.exit.success()
    }

    /// Returns `true` when either stdout or stderr hit its configured capture cap.
    pub const fn is_truncated(&self) -> bool {
        self.stdout_truncated || self.stderr_truncated
    }
}

/// Classification of [`ChildSpawner`] / [`ChildHandle`] failures (distinct from process exit,
/// timeout, and cancellation outcomes carried by [`ChildExit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChildErrorKind {
    InvalidSpec,
    NotFound,
    PermissionDenied,
    SpawnFailed,
    WaitFailed,
    SignalFailed,
    AlreadyReaped,
    Unsupported,
}

impl ChildErrorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidSpec => "invalid_spec",
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::SpawnFailed => "spawn_failed",
            Self::WaitFailed => "wait_failed",
            Self::SignalFailed => "signal_failed",
            Self::AlreadyReaped => "already_reaped",
            Self::Unsupported => "unsupported",
        }
    }
}

impl fmt::Display for ChildErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured error returned by [`ChildSpec::validate`], [`ChildSpawner`], and [`ChildHandle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChildError {
    pub kind: ChildErrorKind,
    pub message: String,
}

impl ChildError {
    pub fn new(kind: ChildErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    pub fn invalid_spec(message: impl Into<String>) -> Self {
        Self::new(ChildErrorKind::InvalidSpec, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ChildErrorKind::NotFound, message)
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::new(ChildErrorKind::PermissionDenied, message)
    }

    pub fn spawn_failed(message: impl Into<String>) -> Self {
        Self::new(ChildErrorKind::SpawnFailed, message)
    }

    pub fn wait_failed(message: impl Into<String>) -> Self {
        Self::new(ChildErrorKind::WaitFailed, message)
    }

    pub fn signal_failed(message: impl Into<String>) -> Self {
        Self::new(ChildErrorKind::SignalFailed, message)
    }

    pub fn already_reaped() -> Self {
        Self::new(ChildErrorKind::AlreadyReaped, "child already reaped")
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ChildErrorKind::Unsupported, message)
    }
}

impl fmt::Display for ChildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ChildError {}

/// Non-I/O channel-backed stdio pipes yielded once by [`ChildHandle::take_pipes`].
#[derive(Debug, Default)]
pub struct ChildPipes {
    pub stdin: Option<mpsc::Sender<Vec<u8>>>,
    pub stdout: Option<mpsc::Receiver<Vec<u8>>>,
    pub stderr: Option<mpsc::Receiver<Vec<u8>>>,
}

/// Handle to a long-lived child spawned into its own supervised process group.
pub trait ChildHandle: Send {
    /// Returns the OS process / process-group leader identifier.
    fn id(&self) -> u32;

    /// Takes the child's channel-backed stdio handles once; subsequent calls return empty pipes.
    fn take_pipes(&mut self) -> ChildPipes;

    /// Requests graceful termination (e.g. `SIGTERM` on Unix) for the entire process group.
    fn signal_term(&self) -> Result<(), ChildError>;

    /// Force-kills the process group and all descendants, disarming kill-on-drop.
    fn kill_group(&mut self) -> Result<(), ChildError>;

    /// Non-blocking check for whether the child has exited.
    fn try_wait(&mut self) -> Result<Option<ChildExit>, ChildError>;

    /// Asynchronously waits for the child process to exit.
    fn wait<'a>(&'a mut self) -> RefFut<'a, Result<ChildExit, ChildError>>;

    /// Returns `true` if the child or any process in its group is still alive.
    fn is_group_alive(&mut self) -> bool;

    /// Prevents `Drop` from killing the process group (call only after clean exit).
    fn disarm(&mut self);
}

/// Pure zero-I/O host contract for spawning and supervising process-group-isolated children.
pub trait ChildSpawner: Send + Sync {
    /// Runs `spec` to completion inside its own process group, writing optional
    /// [`ChildSpec::stdin_bytes`], enforcing [`ChildSpec::timeout`] and `cancel`, and reaping the
    /// full process group before returning.
    ///
    /// Implementations MUST validate `spec` via [`ChildSpec::validate`] and fail closed on error.
    fn run<'a>(
        &'a self,
        spec: &'a ChildSpec,
        cancel: Option<&'a CancellationToken>,
    ) -> RefFut<'a, Result<ChildOutput, ChildError>>;

    /// Spawns `spec` inside its own process group and returns a [`ChildHandle`] for long-lived or
    /// interactive callers.
    ///
    /// Defaults to validating `spec` and failing closed with [`ChildErrorKind::Unsupported`].
    fn spawn<'a>(
        &'a self,
        spec: &'a ChildSpec,
    ) -> RefFut<'a, Result<Box<dyn ChildHandle>, ChildError>> {
        let res = spec.validate().and_then(|()| {
            Err(ChildError::unsupported(
                "interactive child spawn is not supported by this ChildSpawner",
            ))
        });
        Box::pin(async move { res })
    }
}

/// Enforces fail-closed hook presence when an operation requires a wired [`ChildSpawner`].
pub fn require_child_spawner(
    spawner: Option<&dyn ChildSpawner>,
) -> Result<&dyn ChildSpawner, ChildError> {
    spawner.ok_or_else(|| {
        ChildError::unsupported("operation requires child spawning but no ChildSpawner is wired")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock_or_recover;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    struct RecordingSpawner {
        recorded: Mutex<Vec<ChildSpec>>,
        next: Mutex<Result<ChildOutput, ChildError>>,
    }

    impl RecordingSpawner {
        fn new(next: Result<ChildOutput, ChildError>) -> Self {
            Self { recorded: Mutex::new(Vec::new()), next: Mutex::new(next) }
        }
    }

    impl ChildSpawner for RecordingSpawner {
        fn run<'a>(
            &'a self,
            spec: &'a ChildSpec,
            cancel: Option<&'a CancellationToken>,
        ) -> RefFut<'a, Result<ChildOutput, ChildError>> {
            Box::pin(async move {
                spec.validate()?;
                lock_or_recover(&self.recorded).push(spec.clone());
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return Ok(ChildOutput::cancelled());
                }
                lock_or_recover(&self.next).clone()
            })
        }
    }

    struct EchoHandle {
        pid: u32,
        pipes: Option<ChildPipes>,
        termed: Arc<AtomicBool>,
        killed: Arc<AtomicBool>,
        kill_on_drop: bool,
        exit: Option<ChildExit>,
        reaped: bool,
    }

    impl ChildHandle for EchoHandle {
        fn id(&self) -> u32 {
            self.pid
        }

        fn take_pipes(&mut self) -> ChildPipes {
            self.pipes.take().unwrap_or_default()
        }

        fn signal_term(&self) -> Result<(), ChildError> {
            self.termed.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn kill_group(&mut self) -> Result<(), ChildError> {
            self.killed.store(true, Ordering::SeqCst);
            self.kill_on_drop = false;
            self.exit = Some(ChildExit::Signaled { signal: 9 });
            Ok(())
        }

        fn try_wait(&mut self) -> Result<Option<ChildExit>, ChildError> {
            if self.reaped {
                return Ok(None);
            }
            Ok(self.exit)
        }

        fn wait<'a>(&'a mut self) -> RefFut<'a, Result<ChildExit, ChildError>> {
            Box::pin(async move {
                if self.reaped {
                    return Err(ChildError::already_reaped());
                }
                let exit = self.exit.unwrap_or(ChildExit::Exited { code: 0 });
                self.exit = Some(exit);
                self.reaped = true;
                Ok(exit)
            })
        }

        fn is_group_alive(&mut self) -> bool {
            self.exit.is_none()
        }

        fn disarm(&mut self) {
            self.kill_on_drop = false;
        }
    }

    impl Drop for EchoHandle {
        fn drop(&mut self) {
            if self.kill_on_drop {
                self.killed.store(true, Ordering::SeqCst);
            }
        }
    }

    struct EchoSpawner {
        termed: Arc<AtomicBool>,
        killed: Arc<AtomicBool>,
    }

    impl ChildSpawner for EchoSpawner {
        fn run<'a>(
            &'a self,
            spec: &'a ChildSpec,
            _cancel: Option<&'a CancellationToken>,
        ) -> RefFut<'a, Result<ChildOutput, ChildError>> {
            let res = spec.validate().map(|()| ChildOutput::exited(0, Vec::new(), Vec::new()));
            Box::pin(async move { res })
        }

        fn spawn<'a>(
            &'a self,
            spec: &'a ChildSpec,
        ) -> RefFut<'a, Result<Box<dyn ChildHandle>, ChildError>> {
            Box::pin(async move {
                spec.validate()?;
                let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(4);
                let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(4);
                tokio::spawn(async move {
                    while let Some(chunk) = in_rx.recv().await {
                        if out_tx.send(chunk).await.is_err() {
                            break;
                        }
                    }
                });
                let pipes = ChildPipes {
                    stdin: (spec.stdin == ChildStdio::Piped).then_some(in_tx),
                    stdout: (spec.stdout == ChildStdio::Piped).then_some(out_rx),
                    stderr: None,
                };
                Ok(Box::new(EchoHandle {
                    pid: 4242,
                    pipes: Some(pipes),
                    termed: Arc::clone(&self.termed),
                    killed: Arc::clone(&self.killed),
                    kill_on_drop: spec.kill_on_drop,
                    exit: None,
                    reaped: false,
                }) as Box<dyn ChildHandle>)
            })
        }
    }

    fn strip_comments_and_strings(src: &str) -> String {
        let mut out = String::with_capacity(src.len());
        for line in src.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            let code = line.split("//").next().unwrap_or("");
            let mut in_str = false;
            let mut escaped = false;
            for ch in code.chars() {
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        in_str = false;
                    }
                    continue;
                }
                if ch == '"' {
                    in_str = true;
                } else {
                    out.push(ch);
                }
            }
            out.push('\n');
        }
        out
    }

    fn assert_no_qualified_children(file: &str, code: &str, root: &str, banned: &[&str]) {
        let needle = format!("{root}::");
        let bytes = code.as_bytes();
        let mut idx = 0;
        while let Some(rel) = code[idx..].find(&needle) {
            let pos = idx + rel;
            let prev_ok = pos == 0
                || (!bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_');
            let mut cur = pos + needle.len();
            idx = cur;
            if !prev_ok {
                continue;
            }
            while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
                cur += 1;
            }
            let rest = &code[cur..];
            if let Some(after_brace) = rest.strip_prefix('{') {
                let mut depth = 1usize;
                let mut seg_start = 0usize;
                let mut end = after_brace.len();
                let mut segs = Vec::new();
                for (i, ch) in after_brace.char_indices() {
                    match ch {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = i;
                                break;
                            }
                        }
                        ',' if depth == 1 => {
                            segs.push(&after_brace[seg_start..i]);
                            seg_start = i + 1;
                        }
                        _ => {}
                    }
                }
                segs.push(&after_brace[seg_start..end]);
                for seg in segs {
                    let ident: String = seg
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    assert!(
                        !banned.contains(&ident.as_str()),
                        "{file} must not reference {root}::{ident}"
                    );
                }
            } else {
                let ident: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                assert!(
                    !banned.contains(&ident.as_str()),
                    "{file} must not reference {root}::{ident}"
                );
            }
        }
    }

    #[test]
    fn spawner_and_trust_sources_are_strictly_zero_io() {
        for (file, raw) in [
            ("spawner.rs", include_str!("spawner.rs")),
            ("trust.rs", include_str!("trust.rs")),
        ] {
            let code = strip_comments_and_strings(raw);
            assert_no_qualified_children(file, &code, "std", &["fs", "net", "process", "env", "io"]);
            assert_no_qualified_children(file, &code, "tokio", &["fs", "net", "process", "io"]);
            for root in ["crate", "impromptu_core", "super::super"] {
                assert_no_qualified_children(
                    file,
                    &code,
                    root,
                    &["child", "config", "watch", "stack", "state", "agent", "protocol", "pkg"],
                );
            }
            assert!(
                !code
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|tok| tok == concat!("un", "safe")),
                "{file} must not contain unsafe code"
            );
        }
    }

    #[test]
    fn child_spec_defaults_serde_and_schema_are_fail_closed() {
        let spec = ChildSpec::new("git");
        assert!(spec.scrub_env);
        assert!(spec.kill_on_drop);
        assert!(spec.die_with_parent);
        assert!(!spec.env_clear);
        assert_eq!(spec.stdin, ChildStdio::Null);
        assert_eq!(spec.stdout, ChildStdio::Piped);
        assert_eq!(spec.stderr, ChildStdio::Piped);
        assert!(spec.validate().is_ok());

        let from_minimal: ChildSpec = serde_json::from_str(r#"{"program":"git"}"#).unwrap();
        assert_eq!(from_minimal, spec);

        assert!(serde_json::from_str::<ChildSpec>("{}").is_err());
        assert!(serde_json::from_str::<ChildSpec>(r#"{"program":"git","extra":1}"#).is_err());

        let full = ChildSpec::new("git")
            .with_arg("commit")
            .with_args(["-m", ""])
            .with_cwd("/tmp/repo")
            .with_env("GIT_TERMINAL_PROMPT", "0")
            .with_env_remove("DATABASE_URL")
            .with_env_clear(false)
            .with_scrub_env(true)
            .with_env_passthrough(["GH_TOKEN", "OPENAI_*", "CI_?_KEY"])
            .with_stdio(ChildStdio::Null, ChildStdio::Piped, ChildStdio::Inherit)
            .with_stdin_bytes(b"payload".to_vec())
            .with_timeout(Duration::from_secs(5))
            .with_max_stdout_bytes(1024)
            .with_max_stderr_bytes(0)
            .with_kill_on_drop(false)
            .with_die_with_parent(false);
        assert_eq!(full.stdin, ChildStdio::Piped);
        assert!(full.validate().is_ok());

        let json = serde_json::to_string(&full).unwrap();
        let round_tripped: ChildSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped, full);

        let schema = crate::rpc::schema::schema_for::<ChildSpec>();
        assert!(schema.is_object());
    }

    #[test]
    fn child_spec_validate_rejects_invalid_boundaries_without_leaking_values() {
        let mut mismatched_stdin = ChildSpec::new("cat").with_stdin_bytes(b"hi".to_vec());
        mismatched_stdin.stdin = ChildStdio::Null;

        let bad_cases = [
            ("empty program", ChildSpec::new("")),
            ("whitespace program", ChildSpec::new("   ")),
            ("nul program", ChildSpec::new("git\0")),
            ("nul arg", ChildSpec::new("git").with_arg("a\0b")),
            ("empty cwd", ChildSpec::new("git").with_cwd("")),
            ("nul cwd", ChildSpec::new("git").with_cwd("/tmp/a\0b")),
            ("empty env key", ChildSpec::new("git").with_env("", "1")),
            ("untrimmed env key", ChildSpec::new("git").with_env(" FOO", "1")),
            ("digit env key", ChildSpec::new("git").with_env("1FOO", "1")),
            ("nul env key", ChildSpec::new("git").with_env("FOO\0", "1")),
            ("nul env val", ChildSpec::new("git").with_env("FOO", "bar\0")),
            ("untrimmed env_remove", ChildSpec::new("git").with_env_remove("FOO ")),
            ("bad env_remove", ChildSpec::new("git").with_env_remove("FOO-BAR")),
            ("empty passthrough", ChildSpec::new("git").with_env_passthrough([""])),
            ("untrimmed passthrough", ChildSpec::new("git").with_env_passthrough([" GH_*"])),
            ("digit passthrough", ChildSpec::new("git").with_env_passthrough(["9_KEY"])),
            ("nul passthrough", ChildSpec::new("git").with_env_passthrough(["GH\0*"])),
            ("stdin mismatch", mismatched_stdin),
            ("zero timeout", ChildSpec::new("git").with_timeout(Duration::ZERO)),
        ];
        for (name, spec) in bad_cases {
            let err = spec.validate().expect_err(name);
            assert_eq!(err.kind, ChildErrorKind::InvalidSpec, "{name}: {err}");
        }

        for spec in [
            ChildSpec::new("git").with_env("FOO=top_secret_val", "1"),
            ChildSpec::new("git").with_env_remove("FOO=top_secret_val"),
            ChildSpec::new("git").with_env_passthrough(["FOO=top_secret_val"]),
        ] {
            let err = spec.validate().unwrap_err();
            assert_eq!(err.kind, ChildErrorKind::InvalidSpec);
            assert!(!err.to_string().contains("top_secret_val"), "{err}");
        }
    }

    #[test]
    fn child_exit_output_and_error_helpers_round_trip() {
        let ok = ChildOutput::exited(0, b"out".to_vec(), Vec::new());
        assert!(ok.success());
        assert!(!ok.is_truncated());
        assert_eq!(ok.exit.code(), Some(0));
        assert_eq!(ok.exit.signal(), None);
        assert!(!ok.exit.is_timed_out() && !ok.exit.is_cancelled());

        let mut trunc = ChildOutput::exited(2, b"part".to_vec(), b"err".to_vec());
        trunc.stdout_truncated = true;
        assert!(!trunc.success());
        assert!(trunc.is_truncated());
        assert_eq!(
            serde_json::from_str::<ChildOutput>(&serde_json::to_string(&trunc).unwrap()).unwrap(),
            trunc
        );

        let sig = ChildExit::Signaled { signal: 15 };
        assert!(!sig.success());
        assert_eq!(sig.code(), None);
        assert_eq!(sig.signal(), Some(15));

        let to = ChildOutput::timed_out();
        assert!(to.exit.is_timed_out() && !to.success() && to.stdout.is_empty());
        let cx = ChildOutput::cancelled();
        assert!(cx.exit.is_cancelled() && !cx.success() && cx.stderr.is_empty());

        let errs = [
            ChildError::invalid_spec("bad"),
            ChildError::not_found("missing"),
            ChildError::permission_denied("denied"),
            ChildError::spawn_failed("boom"),
            ChildError::wait_failed("wait"),
            ChildError::signal_failed("sig"),
            ChildError::already_reaped(),
            ChildError::unsupported("nope"),
        ];
        for err in errs {
            let formatted = err.to_string();
            assert!(formatted.starts_with(err.kind.as_str()), "{formatted}");
            let back: ChildError =
                serde_json::from_str(&serde_json::to_string(&err).unwrap()).unwrap();
            assert_eq!(back, err);
        }

        let missing = require_child_spawner(None).err().unwrap();
        assert_eq!(missing.kind, ChildErrorKind::Unsupported);
    }

    #[tokio::test]
    async fn one_shot_and_interactive_child_spawner_contract_round_trip() {
        let recorder = Arc::new(RecordingSpawner::new(Ok(ChildOutput::exited(
            0,
            b"hello\n".to_vec(),
            Vec::new(),
        ))));
        let spawner: Arc<dyn ChildSpawner> = Arc::clone(&recorder) as Arc<dyn ChildSpawner>;
        assert!(require_child_spawner(Some(spawner.as_ref())).is_ok());

        let spec = ChildSpec::new("echo").with_arg("hello").with_timeout(Duration::from_secs(1));
        let out = spawner.run(&spec, None).await.unwrap();
        assert_eq!(out, ChildOutput::exited(0, b"hello\n".to_vec(), Vec::new()));

        let cancel = CancellationToken::new();
        cancel.cancel();
        let cancelled = spawner.run(&spec, Some(&cancel)).await.unwrap();
        assert_eq!(cancelled.exit, ChildExit::Cancelled);
        assert_eq!(lock_or_recover(&recorder.recorded).len(), 2);

        // Default spawn validates before returning Unsupported.
        let bad_spawn = spawner.spawn(&ChildSpec::new("")).await.err().unwrap();
        assert_eq!(bad_spawn.kind, ChildErrorKind::InvalidSpec);
        let unsup = spawner.spawn(&spec).await.err().unwrap();
        assert_eq!(unsup.kind, ChildErrorKind::Unsupported);

        // Interactive handle lifecycle: pipes taken once, echo, signal_term, kill_group, reap.
        let termed = Arc::new(AtomicBool::new(false));
        let killed = Arc::new(AtomicBool::new(false));
        let interactive: Arc<dyn ChildSpawner> = Arc::new(EchoSpawner {
            termed: Arc::clone(&termed),
            killed: Arc::clone(&killed),
        });
        let pipe_spec =
            ChildSpec::new("cat").with_stdio(ChildStdio::Piped, ChildStdio::Piped, ChildStdio::Null);
        let mut handle = interactive.spawn(&pipe_spec).await.unwrap();
        assert_eq!(handle.id(), 4242);
        assert!(handle.is_group_alive());
        assert_eq!(handle.try_wait().unwrap(), None);

        let pipes = handle.take_pipes();
        let second = handle.take_pipes();
        assert!(second.stdin.is_none() && second.stdout.is_none() && second.stderr.is_none());

        pipes.stdin.unwrap().send(b"ping".to_vec()).await.unwrap();
        assert_eq!(pipes.stdout.unwrap().recv().await.unwrap(), b"ping".to_vec());

        handle.signal_term().unwrap();
        assert!(termed.load(Ordering::SeqCst));
        handle.kill_group().unwrap();
        assert!(killed.load(Ordering::SeqCst));
        assert!(!handle.is_group_alive());
        assert_eq!(handle.wait().await.unwrap(), ChildExit::Signaled { signal: 9 });
        assert_eq!(handle.wait().await.unwrap_err().kind, ChildErrorKind::AlreadyReaped);
        assert_eq!(handle.try_wait().unwrap(), None);

        // Disarming after clean exit prevents kill-on-drop.
        let killed_clean = Arc::new(AtomicBool::new(false));
        let clean_spawner = EchoSpawner {
            termed: Arc::new(AtomicBool::new(false)),
            killed: Arc::clone(&killed_clean),
        };
        {
            let mut h = clean_spawner.spawn(&ChildSpec::new("true")).await.unwrap();
            assert_eq!(h.wait().await.unwrap(), ChildExit::Exited { code: 0 });
            h.disarm();
        }
        assert!(!killed_clean.load(Ordering::SeqCst));
    }
}
