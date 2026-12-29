//! Supervised, PGID-isolated ACP v1 JSON-RPC 2.0 stdio transport.
//!
//! Invariants:
//! - One PGID-isolated subprocess per session (`set_process_group`); `shutdown()` and `Drop`
//!   always close stdin and reap the entire process group via `terminate_child_process_group`
//!   (`SIGTERM -> grace -> SIGKILL -> wait`) — zero zombies or orphan grandchildren on crash,
//!   malformed frame, handshake mismatch, cancel, timeout, or close.
//! - Scrubbed environment via `configure_scrubbed_child_env_with_passthrough` — zero secrets in
//!   `argv`, zero cross-session ambient secret leakage.
//! - Bounded line framing (`MAX_FRAME_BYTES`) on stdout and bounded secret-scrubbed tail ring on
//!   stderr so neither oversized output nor chatty stderr can OOM or deadlock the adapter.
//! - Single FIFO inbound channel preserves exact ACP ordering (`session/update` frames emitted
//!   before `PromptResponse` are always processed before the response completes the turn).

use crate::config::ResolvedAcpLaunch;
use crate::protocol::{
    encode_jsonrpc_error, encode_jsonrpc_notification, encode_jsonrpc_request,
    encode_jsonrpc_result, parse_jsonrpc_line, AcpInboundFrame, AcpRpcError,
};
use crate::child::{
    inject_scoped_std_child_env, scrub_std_child_env, signal_process_group_kill,
    signal_process_group_term, spawn_std_child,
};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::{redact_secrets, ScopedSecretEnv};
use impromptu_core::rpc::RpcId;
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Maximum single NDJSON line length on ACP stdio (16 MiB, matching `core::rpc` framing).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_TAIL_BYTES: usize = 8 * 1024;
const MAX_STDERR_LINES: usize = 64;
const POLL_QUANTUM: Duration = Duration::from_millis(25);
const REAP_POLL_INTERVAL: Duration = Duration::from_millis(10);

fn terminate_child_pgid(child: &mut Child, grace: Duration) {
    let pid = child.id();
    if matches!(child.try_wait(), Ok(Some(_))) {
        let _ = signal_process_group_kill(pid);
        return;
    }
    let _ = signal_process_group_term(pid);
    let deadline = Instant::now() + grace;
    loop {
        if matches!(child.try_wait(), Ok(Some(_))) {
            // Sweep any surviving grandchildren in the session's PGID before returning.
            let _ = signal_process_group_kill(pid);
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep(
            deadline
                .saturating_duration_since(now)
                .min(REAP_POLL_INTERVAL),
        );
    }
    if !signal_process_group_kill(pid) {
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// Ordered event delivered by the background stdout reader thread.
#[derive(Debug)]
pub enum ReaderEvent {
    Frame(AcpInboundFrame),
    ProtocolError(String),
    IoError(String),
    Eof,
}

type StdinWriter = BufWriter<Box<dyn Write + Send>>;

/// Thread-safe handle for writing outbound JSON-RPC notifications (such as `session/cancel`) and
/// triggering PGID teardown concurrently while a turn holds the session reader.
#[derive(Clone)]
pub struct AcpControlHandle {
    pid: u32,
    stdin: Arc<Mutex<Option<StdinWriter>>>,
    child: Arc<Mutex<Option<Child>>>,
    terminated: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    cancel_deadline: Arc<Mutex<Option<Instant>>>,
    shutdown_grace: Duration,
}

impl AcpControlHandle {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::Acquire)
    }

    pub fn is_cancel_requested(&self) -> bool {
        self.cancel_requested.load(Ordering::Acquire)
    }

    pub fn cancel_deadline(&self) -> Option<Instant> {
        *lock_or_recover(&self.cancel_deadline)
    }

    pub fn clear_cancel(&self) {
        self.cancel_requested.store(false, Ordering::Release);
        *lock_or_recover(&self.cancel_deadline) = None;
    }

    fn arm_cancel_deadline(&self) {
        let mut dl = lock_or_recover(&self.cancel_deadline);
        if dl.is_none() {
            *dl = Some(Instant::now() + self.shutdown_grace);
        }
    }

    fn validate_outbound_line(line: &str) -> Result<(), String> {
        if line.len() > MAX_FRAME_BYTES {
            return Err(format!(
                "outbound ACP frame ({} bytes) exceeds MAX_FRAME_BYTES ({MAX_FRAME_BYTES})",
                line.len()
            ));
        }
        if line.contains('\n') || line.contains('\r') {
            return Err("outbound ACP frame must be single-line NDJSON".into());
        }
        Ok(())
    }

    fn write_validated_line(writer: &mut impl Write, line: &str) -> std::io::Result<()> {
        writer
            .write_all(line.as_bytes())
            .and_then(|()| writer.write_all(b"\n"))
            .and_then(|()| writer.flush())
    }

    /// Sends an ACP `session/cancel` JSON-RPC 2.0 notification immediately and arms a bounded
    /// escalation deadline (`shutdown_grace`) in case the subprocess ignores cooperative cancel.
    pub fn request_cancel(&self, acp_session_id: &str) -> Result<(), String> {
        if self.is_terminated() {
            self.cancel_requested.store(true, Ordering::Release);
            self.arm_cancel_deadline();
            return Ok(());
        }
        let encoded = encode_jsonrpc_notification(
            crate::protocol::ACP_METHOD_SESSION_CANCEL,
            serde_json::json!({ "sessionId": acp_session_id }),
        )
        .and_then(|line| {
            Self::validate_outbound_line(&line)?;
            Ok(line)
        });
        let line = match encoded {
            Ok(line) => line,
            Err(err) => {
                self.cancel_requested.store(true, Ordering::Release);
                self.arm_cancel_deadline();
                return Err(err);
            }
        };

        // Serialize flipping `cancel_requested` and flushing `session/cancel` under `self.stdin`
        // so a turn worker polling `is_cancel_requested()` cannot write a cancelled interaction
        // reply ahead of `session/cancel`. Arm `cancel_deadline` only after releasing `self.stdin`
        // to avoid nested mutex locks.
        let mut write_err = None;
        {
            let mut guard = lock_or_recover(&self.stdin);
            let already_requested = self.cancel_requested.swap(true, Ordering::AcqRel);
            if !already_requested && !self.is_terminated() {
                if let Some(writer) = guard.as_mut() {
                    if let Err(err) = Self::write_validated_line(writer, &line) {
                        // If stdin broke because the child exited concurrently, cancellation still
                        // holds and the turn worker observes EOF as cancellation.
                        if err.kind() != std::io::ErrorKind::BrokenPipe {
                            write_err = Some(format!(
                                "write to ACP subprocess stdin: {}",
                                redact_secrets(&err.to_string())
                            ));
                        }
                    }
                }
            }
        }
        self.arm_cancel_deadline();
        if let Some(err) = write_err {
            return Err(err);
        }
        Ok(())
    }

    pub fn write_raw_line(&self, line: &str) -> Result<(), String> {
        Self::validate_outbound_line(line)?;
        let mut guard = lock_or_recover(&self.stdin);
        let writer = guard
            .as_mut()
            .ok_or_else(|| "ACP subprocess stdin is closed".to_string())?;
        Self::write_validated_line(writer, line).map_err(|e| {
            format!(
                "write to ACP subprocess stdin: {}",
                redact_secrets(&e.to_string())
            )
        })
    }

    /// Idempotently closes stdin and terminates + reaps the entire subprocess PGID
    /// (`SIGTERM -> shutdown_grace -> SIGKILL -> wait`).
    pub fn terminate(&self) {
        self.terminated.store(true, Ordering::Release);
        // Drop stdin first so cooperative ACP servers observe EOF immediately.
        let _ = lock_or_recover(&self.stdin).take();
        let child_opt = lock_or_recover(&self.child).take();
        if let Some(mut child) = child_opt {
            terminate_child_pgid(&mut child, self.shutdown_grace);
        }
    }
}

/// Outcome of polling the ACP subprocess while waiting for an outbound RPC response.
#[derive(Debug)]
pub enum CallFailure {
    /// ACP server returned a structured JSON-RPC error response for our request.
    Rpc(AcpRpcError),
    /// Turn was cooperatively or forcefully cancelled (`session/cancel`).
    Cancelled(String),
    /// Request or turn exceeded its wall-clock deadline (child PGID terminated).
    Timeout(String),
    /// Malformed JSON-RPC frame, protocol violation, or oversized frame (child PGID terminated).
    Protocol(String),
    /// Subprocess crashed, exited, or hit stdio EOF/IO failure (child PGID terminated).
    Transport(String),
}

impl CallFailure {
    pub fn into_message(self) -> String {
        match self {
            Self::Rpc(e) => e.to_string(),
            Self::Cancelled(m) | Self::Timeout(m) | Self::Protocol(m) | Self::Transport(m) => m,
        }
    }
}

/// Supervised ACP v1 subprocess transport owned by a single ACP session.
pub struct AcpChildTransport {
    control: AcpControlHandle,
    next_id: AtomicU64,
    rx: mpsc::Receiver<ReaderEvent>,
    stderr_tail: Arc<Mutex<StderrTail>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct StderrTail {
    lines: VecDeque<String>,
    total_bytes: usize,
}

impl StderrTail {
    fn push(&mut self, raw_line: &str) {
        let trimmed = raw_line.trim_end_matches(['\r', '\n']).trim();
        if trimmed.is_empty() {
            return;
        }
        let scrubbed = redact_secrets(trimmed);
        let bounded = if scrubbed.len() > 1024 {
            let mut end = 1024;
            while !scrubbed.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...[truncated]", &scrubbed[..end])
        } else {
            scrubbed
        };
        self.total_bytes = self.total_bytes.saturating_add(bounded.len());
        self.lines.push_back(bounded);
        while self.lines.len() > MAX_STDERR_LINES
            || (self.total_bytes > MAX_STDERR_TAIL_BYTES && self.lines.len() > 1)
        {
            if let Some(front) = self.lines.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(front.len());
            }
        }
    }

    fn summary(&self) -> Option<String> {
        if self.lines.is_empty() {
            return None;
        }
        let joined: Vec<&str> = self.lines.iter().map(String::as_str).collect();
        Some(joined.join(" | "))
    }
}

/// Controls how an ACP server child process receives secret environment variables after scrubbing.
#[derive(Clone, Default)]
pub enum AcpChildSecretPolicy {
    /// Standalone / OOP child mode: inherit `launch.env_passthrough` from the process env.
    #[default]
    AmbientPassthrough,
    /// Authoritative `SecretStore` mode (in-process host): strip sensitive keys from ambient
    /// passthrough and inject only entries in this slice that are also in `launch.env_passthrough`.
    Scoped(Arc<[ScopedSecretEnv]>),
}

impl AcpChildTransport {
    /// Spawns a scrubbed, PGID-isolated ACP server child process and starts its bounded stdout
    /// and stderr reader threads.
    pub fn spawn(launch: &ResolvedAcpLaunch, cwd: &Path) -> Result<Self, String> {
        Self::spawn_with_secret_policy(launch, cwd, &AcpChildSecretPolicy::AmbientPassthrough)
    }

    /// Like [`Self::spawn`], applying an explicit [`AcpChildSecretPolicy`] after child env scrub
    /// without widening preset-scoped `env_passthrough` isolation.
    pub fn spawn_with_secret_policy(
        launch: &ResolvedAcpLaunch,
        cwd: &Path,
        secret_policy: &AcpChildSecretPolicy,
    ) -> Result<Self, String> {
        if !cwd.is_dir() {
            return Err(format!(
                "ACP session cwd '{}' does not exist or is not a directory",
                cwd.display()
            ));
        }

        let mut cmd = Command::new(&launch.command);
        cmd.args(&launch.args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let is_scrubbed_key = |name: &str| {
            launch
                .scrubbed_api_key_envs
                .iter()
                .any(|blocked| blocked == name)
        };
        let effective_passthrough: Vec<String> = launch
            .env_passthrough
            .iter()
            .filter(|k| !is_scrubbed_key(k))
            .cloned()
            .collect();
        match secret_policy {
            AcpChildSecretPolicy::AmbientPassthrough => {
                scrub_std_child_env(&mut cmd, &effective_passthrough);
                for (k, v) in &launch.env {
                    cmd.env(k, v);
                }
            }
            AcpChildSecretPolicy::Scoped(scoped_secrets) => {
                scrub_std_child_env(&mut cmd, &[]);
                for (k, v) in &launch.env {
                    cmd.env(k, v);
                }
                let allowed: Vec<ScopedSecretEnv> = if launch.credential_mode.is_cli_login() {
                    Vec::new()
                } else {
                    scoped_secrets
                        .iter()
                        .filter(|s| {
                            !is_scrubbed_key(s.env_var())
                                && effective_passthrough.iter().any(|p| p == s.env_var())
                        })
                        .cloned()
                        .collect()
                };
                if !allowed.is_empty() {
                    let decl: Vec<&str> =
                        effective_passthrough.iter().map(String::as_str).collect();
                    inject_scoped_std_child_env(&mut cmd, &decl, &allowed)?;
                }
            }
        }
        for blocked in &launch.scrubbed_api_key_envs {
            cmd.env_remove(blocked);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = spawn_std_child(cmd).map_err(|e| {
            format!(
                "failed to spawn ACP preset '{}' command '{}': {}",
                launch.preset_id,
                redact_secrets(&launch.command),
                redact_secrets(&e.to_string())
            )
        })?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ACP child missing piped stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ACP child missing piped stdout".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "ACP child missing piped stderr".to_string())?;

        let shutdown_grace = Duration::from_millis(launch.shutdown_grace_ms);
        let control = AcpControlHandle {
            pid,
            stdin: Arc::new(Mutex::new(Some(BufWriter::new(
                Box::new(stdin) as Box<dyn Write + Send>
            )))),
            child: Arc::new(Mutex::new(Some(child))),
            terminated: Arc::new(AtomicBool::new(false)),
            cancel_requested: Arc::new(AtomicBool::new(false)),
            cancel_deadline: Arc::new(Mutex::new(None)),
            shutdown_grace,
        };

        let (tx, rx) = mpsc::channel();
        let stdout_thread = thread::Builder::new()
            .name(format!("acp-stdout-{pid}"))
            .spawn(move || run_stdout_reader(stdout, tx))
            .map_err(|e| {
                control.terminate();
                format!("spawn ACP stdout reader thread: {e}")
            })?;

        let stderr_tail = Arc::new(Mutex::new(StderrTail::default()));
        let tail_clone = Arc::clone(&stderr_tail);
        let stderr_thread = thread::Builder::new()
            .name(format!("acp-stderr-{pid}"))
            .spawn(move || run_stderr_reader(stderr, tail_clone))
            .map_err(|e| {
                control.terminate();
                format!("spawn ACP stderr reader thread: {e}")
            })?;

        Ok(Self {
            control,
            next_id: AtomicU64::new(1),
            rx,
            stderr_tail,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
        })
    }

    pub fn control(&self) -> AcpControlHandle {
        self.control.clone()
    }

    pub fn pid(&self) -> u32 {
        self.control.pid()
    }

    pub fn is_alive(&self) -> bool {
        if self.control.is_terminated() {
            return false;
        }
        let mut guard = lock_or_recover(&self.control.child);
        match guard.as_mut() {
            None => false,
            Some(child) => matches!(child.try_wait(), Ok(None)),
        }
    }

    pub fn stderr_summary(&self) -> Option<String> {
        lock_or_recover(&self.stderr_tail).summary()
    }

    fn exit_status_label(&self) -> Option<String> {
        let mut guard = lock_or_recover(&self.control.child);
        let child = guard.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            _ => None,
        }
    }

    /// Shuts down the child (joining `stderr_thread` so buffered stderr drains
    /// to EOF) before appending the redacted stderr tail to `base`.
    fn shutdown_with_stderr(&mut self, base: String) -> String {
        self.shutdown();
        match self.stderr_summary() {
            Some(tail) => format!("{base} (stderr: {tail})"),
            None => base,
        }
    }

    pub fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        let line = encode_jsonrpc_notification(method, params)?;
        self.control.write_raw_line(&line)
    }

    pub fn send_result(&self, id: &RpcId, result: Value) -> Result<(), String> {
        let line = encode_jsonrpc_result(id, result)?;
        self.control.write_raw_line(&line)
    }

    pub fn send_error(
        &self,
        id: &RpcId,
        code: i64,
        message: impl Into<String>,
    ) -> Result<(), String> {
        let line = encode_jsonrpc_error(id, code, message)?;
        self.control.write_raw_line(&line)
    }

    /// Sends a JSON-RPC 2.0 request and drives interleaved server notifications and client-bound
    /// requests until the matching response arrives, cancellation escalates, the deadline expires,
    /// or the transport encounters a protocol/EOF error.
    ///
    /// On timeout, protocol violation, or EOF/crash, the child PGID is deterministically
    /// terminated and reaped before returning.
    pub fn call_with_handlers<FN, FR>(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        allow_cancel: bool,
        mut on_notification: FN,
        mut on_request: FR,
    ) -> Result<Value, CallFailure>
    where
        FN: FnMut(&str, Value),
        FR: FnMut(&mut Self, RpcId, &str, Value) -> Result<(), CallFailure>,
    {
        if self.control.is_terminated() {
            return Err(CallFailure::Transport(
                "ACP subprocess is already terminated".into(),
            ));
        }

        let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let expected_id = RpcId::Int(req_id);
        let encoded =
            encode_jsonrpc_request(req_id, method, params).map_err(CallFailure::Protocol)?;
        if let Err(e) = self.control.write_raw_line(&encoded) {
            return Err(CallFailure::Transport(self.shutdown_with_stderr(e)));
        }

        let hard_deadline = Instant::now() + timeout;

        loop {
            let now = Instant::now();
            if allow_cancel {
                if let Some(cdl) = self.control.cancel_deadline() {
                    if now >= cdl {
                        self.shutdown();
                        return Err(CallFailure::Cancelled(format!(
                            "ACP '{method}' cancelled (subprocess did not finish within cancel grace; PGID terminated)"
                        )));
                    }
                }
            }
            if now >= hard_deadline {
                let msg = self.shutdown_with_stderr(format!(
                    "ACP '{method}' timed out after {}ms (PGID terminated)",
                    timeout.as_millis()
                ));
                return Err(CallFailure::Timeout(msg));
            }

            let effective_deadline = match allow_cancel
                .then(|| self.control.cancel_deadline())
                .flatten()
            {
                Some(cdl) if cdl < hard_deadline => cdl,
                _ => hard_deadline,
            };
            let wait = effective_deadline
                .saturating_duration_since(now)
                .min(POLL_QUANTUM);

            match self.rx.recv_timeout(wait) {
                Ok(ReaderEvent::Frame(AcpInboundFrame::Response { id, outcome })) => {
                    if id != expected_id {
                        let msg = self.shutdown_with_stderr(format!(
                            "ACP protocol error: unexpected JSON-RPC response id {id:?} while awaiting '{method}' ({expected_id:?})"
                        ));
                        return Err(CallFailure::Protocol(msg));
                    }
                    return outcome.map_err(CallFailure::Rpc);
                }
                Ok(ReaderEvent::Frame(AcpInboundFrame::Notification {
                    method: notif_method,
                    params: notif_params,
                })) => {
                    on_notification(&notif_method, notif_params);
                }
                Ok(ReaderEvent::Frame(AcpInboundFrame::Request {
                    id,
                    method: req_method,
                    params: req_params,
                })) => {
                    on_request(self, id, &req_method, req_params)?;
                }
                Ok(ReaderEvent::ProtocolError(err)) => {
                    return Err(CallFailure::Protocol(self.shutdown_with_stderr(err)));
                }
                Ok(ReaderEvent::IoError(err)) => {
                    let msg = self.shutdown_with_stderr(format!("ACP stdout read failed: {err}"));
                    return Err(CallFailure::Transport(msg));
                }
                Ok(ReaderEvent::Eof) => {
                    if allow_cancel && self.control.is_cancel_requested() {
                        self.shutdown();
                        return Err(CallFailure::Cancelled(format!(
                            "ACP '{method}' cancelled (subprocess exited)"
                        )));
                    }
                    // Read exit status before shutdown takes the child handle.
                    let status = self
                        .exit_status_label()
                        .unwrap_or_else(|| "closed stdout".into());
                    let msg = self.shutdown_with_stderr(format!(
                        "ACP subprocess exited unexpectedly during '{method}' ({status})"
                    ));
                    return Err(CallFailure::Transport(msg));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if allow_cancel && self.control.is_cancel_requested() {
                        self.shutdown();
                        return Err(CallFailure::Cancelled(format!("ACP '{method}' cancelled")));
                    }
                    let msg = self.shutdown_with_stderr(format!(
                        "ACP stdout channel disconnected during '{method}'"
                    ));
                    return Err(CallFailure::Transport(msg));
                }
            }
        }
    }

    /// Convenience wrapper for control-plane RPCs (`initialize`, `session/new`, `session/close`)
    /// that automatically rejects unexpected server-to-client requests with `-32601`.
    pub fn call_simple<FN>(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        on_notification: FN,
    ) -> Result<Value, CallFailure>
    where
        FN: FnMut(&str, Value),
    {
        self.call_with_handlers(
            method,
            params,
            timeout,
            false,
            on_notification,
            |this, id, req_method, _params| {
                let _ = this.send_error(
                    &id,
                    crate::protocol::ACP_ERR_METHOD_NOT_FOUND,
                    format!("method '{req_method}' not available outside an active turn"),
                );
                Ok(())
            },
        )
    }

    /// Idempotently terminates the subprocess PGID and joins the reader threads.
    pub fn shutdown(&mut self) {
        self.control.terminate();
        if let Some(h) = self.stdout_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AcpChildTransport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_stdout_reader(stdout: ChildStdout, tx: mpsc::Sender<ReaderEvent>) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::with_capacity(4096);

    loop {
        buf.clear();
        match read_bounded_line(&mut reader, &mut buf, MAX_FRAME_BYTES) {
            Ok(BoundedLine::Eof) => {
                let _ = tx.send(ReaderEvent::Eof);
                return;
            }
            Ok(BoundedLine::TooLong(seen)) => {
                let _ = tx.send(ReaderEvent::ProtocolError(format!(
                    "ACP JSON-RPC frame exceeded MAX_FRAME_BYTES ({seen} > {MAX_FRAME_BYTES})"
                )));
                return;
            }
            Ok(BoundedLine::Line) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                }
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                if buf.is_empty() {
                    continue;
                }
                let line = match std::str::from_utf8(&buf) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(ReaderEvent::ProtocolError(format!(
                            "ACP JSON-RPC frame is not valid UTF-8: {e}"
                        )));
                        return;
                    }
                };
                match parse_jsonrpc_line(line) {
                    Ok(frame) => {
                        if tx.send(ReaderEvent::Frame(frame)).is_err() {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(ReaderEvent::ProtocolError(err));
                        return;
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(ReaderEvent::IoError(redact_secrets(&e.to_string())));
                return;
            }
        }
    }
}

enum BoundedLine {
    Line,
    Eof,
    TooLong(usize),
}

/// Reads up to `\n` while never buffering more than `max_bytes + 1` bytes in memory.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if out.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Line
            });
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            let payload_len = out.len() + pos;
            if payload_len > max_bytes {
                reader.consume(take);
                return Ok(BoundedLine::TooLong(payload_len));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(BoundedLine::Line);
        }
        let next_len = out.len() + available.len();
        if next_len > max_bytes {
            let consumed = available.len();
            reader.consume(consumed);
            return Ok(BoundedLine::TooLong(next_len));
        }
        out.extend_from_slice(available);
        let consumed = available.len();
        reader.consume(consumed);
    }
}

fn run_stderr_reader(stderr: std::process::ChildStderr, tail: Arc<Mutex<StderrTail>>) {
    let mut reader = BufReader::new(stderr);
    let mut buf = Vec::with_capacity(1024);
    loop {
        buf.clear();
        match read_bounded_line(&mut reader, &mut buf, 64 * 1024) {
            Ok(BoundedLine::Eof) | Err(_) => return,
            Ok(BoundedLine::TooLong(_)) => {
                lock_or_recover(&tail).push("[stderr line exceeded 64 KiB; truncated]");
                // Drain remainder of oversized stderr line without retaining it.
                let _ = drain_until_newline(&mut reader);
            }
            Ok(BoundedLine::Line) => {
                let text = String::from_utf8_lossy(&buf);
                lock_or_recover(&tail).push(&text);
            }
        }
    }
}

fn drain_until_newline<R: BufRead>(reader: &mut R) -> std::io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            reader.consume(pos + 1);
            return Ok(());
        }
        let len = available.len();
        reader.consume(len);
    }
}

#[cfg(test)]
impl AcpControlHandle {
    pub(crate) fn new_for_test(
        stdin: Option<Box<dyn Write + Send>>,
        terminated: bool,
        shutdown_grace: Duration,
    ) -> Self {
        Self {
            pid: 0,
            stdin: Arc::new(Mutex::new(stdin.map(BufWriter::new))),
            child: Arc::new(Mutex::new(None)),
            terminated: Arc::new(AtomicBool::new(terminated)),
            cancel_requested: Arc::new(AtomicBool::new(false)),
            cancel_deadline: Arc::new(Mutex::new(None)),
            shutdown_grace,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::sync::Condvar;

    struct SharedBufferWriter {
        buf: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for SharedBufferWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            lock_or_recover(&self.buf).extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FailingWriter {
        kind: io::ErrorKind,
    }

    impl Write for FailingWriter {
        fn write(&mut self, _data: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(self.kind, "injected stdin write failure"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(self.kind, "injected stdin flush failure"))
        }
    }

    /// Synchronized writer that pauses the first write while `self.stdin` is held, letting a
    /// concurrent turn-worker thread observe `is_cancel_requested() == true` and attempt an
    /// immediate `write_raw_line` before `session/cancel` finishes flushing.
    struct RaceProbeWriter {
        buf: Arc<Mutex<Vec<u8>>>,
        gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
        probed: bool,
    }

    impl Write for RaceProbeWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if !self.probed {
                self.probed = true;
                let (lock, cvar) = &*self.gate;
                let mut state = lock_or_recover(lock);
                state.0 = true;
                cvar.notify_all();
                while !state.1 {
                    state = cvar
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
            lock_or_recover(&self.buf).extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn parse_recorded_frames(buf: &Arc<Mutex<Vec<u8>>>) -> Vec<Value> {
        let raw = String::from_utf8(lock_or_recover(buf).clone()).expect("utf8 wire output");
        raw.lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("jsonrpc frame"))
            .collect()
    }

    #[test]
    fn request_cancel_serializes_session_cancel_before_poll_wakeup_reply() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let control = AcpControlHandle::new_for_test(
            Some(Box::new(RaceProbeWriter {
                buf: Arc::clone(&buf),
                gate: Arc::clone(&gate),
                probed: false,
            })),
            false,
            Duration::from_millis(250),
        );

        let worker_control = control.clone();
        let worker_gate = Arc::clone(&gate);
        let worker = thread::spawn(move || {
            let (lock, cvar) = &*worker_gate;
            let mut state = lock_or_recover(lock);
            while !state.0 {
                state = cvar
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            assert!(
                worker_control.is_cancel_requested(),
                "cancel_requested must already be set while request_cancel holds stdin"
            );
            state.1 = true;
            cvar.notify_all();
            drop(state);

            let perm_reply = encode_jsonrpc_result(
                &RpcId::Int(505),
                serde_json::json!({ "outcome": { "outcome": "cancelled" } }),
            )
            .expect("encode permission reply");
            worker_control
                .write_raw_line(&perm_reply)
                .expect("write permission reply");
        });

        control
            .request_cancel("acp-sess-race")
            .expect("request_cancel succeeds");
        worker.join().expect("worker joins");

        assert!(control.is_cancel_requested());
        assert!(control.cancel_deadline().is_some());

        let frames = parse_recorded_frames(&buf);
        assert_eq!(frames.len(), 2, "expected cancel then reply, got {frames:?}");
        assert_eq!(frames[0]["method"], crate::protocol::ACP_METHOD_SESSION_CANCEL);
        assert_eq!(frames[0]["params"]["sessionId"], "acp-sess-race");
        assert_eq!(frames[1]["id"], 505);
        assert_eq!(frames[1]["result"]["outcome"]["outcome"], "cancelled");

        // Duplicate cancel within the same turn must not emit a second `session/cancel`.
        control
            .request_cancel("acp-sess-race")
            .expect("duplicate request_cancel is idempotent");
        assert_eq!(parse_recorded_frames(&buf).len(), 2);

        // Next turn clears cancel state and can issue a fresh `session/cancel`.
        control.clear_cancel();
        assert!(!control.is_cancel_requested());
        assert!(control.cancel_deadline().is_none());
        control
            .request_cancel("acp-sess-race")
            .expect("next-turn request_cancel succeeds");
        let after_next = parse_recorded_frames(&buf);
        assert_eq!(after_next.len(), 3);
        assert_eq!(
            after_next[2]["method"],
            crate::protocol::ACP_METHOD_SESSION_CANCEL
        );
    }

    #[test]
    fn request_cancel_arms_state_on_terminated_closed_stdin_and_error_paths() {
        let grace = Duration::from_millis(200);

        // Terminated subprocess still marks cancel_requested and arms cancel_deadline without I/O.
        let terminated_buf = Arc::new(Mutex::new(Vec::new()));
        let terminated = AcpControlHandle::new_for_test(
            Some(Box::new(SharedBufferWriter {
                buf: Arc::clone(&terminated_buf),
            })),
            true,
            grace,
        );
        terminated
            .request_cancel("acp-terminated")
            .expect("terminated request_cancel returns Ok");
        assert!(terminated.is_cancel_requested());
        assert!(terminated.cancel_deadline().is_some());
        assert!(lock_or_recover(&terminated_buf).is_empty());

        // Already-closed stdin (None) still marks cancel_requested and arms cancel_deadline.
        let closed_stdin = AcpControlHandle::new_for_test(None, false, grace);
        closed_stdin
            .request_cancel("acp-closed")
            .expect("closed stdin request_cancel returns Ok");
        assert!(closed_stdin.is_cancel_requested());
        assert!(closed_stdin.cancel_deadline().is_some());

        // Concurrent child exit (BrokenPipe) still holds cancellation without surfacing an error.
        let broken_pipe = AcpControlHandle::new_for_test(
            Some(Box::new(FailingWriter {
                kind: io::ErrorKind::BrokenPipe,
            })),
            false,
            grace,
        );
        broken_pipe
            .request_cancel("acp-broken-pipe")
            .expect("broken pipe request_cancel returns Ok");
        assert!(broken_pipe.is_cancel_requested());
        assert!(broken_pipe.cancel_deadline().is_some());

        // Non-BrokenPipe write error propagates Err while still arming cancel state + deadline.
        let write_fail = AcpControlHandle::new_for_test(
            Some(Box::new(FailingWriter {
                kind: io::ErrorKind::Other,
            })),
            false,
            grace,
        );
        let write_err = write_fail
            .request_cancel("acp-write-fail")
            .expect_err("non-BrokenPipe write failure must return Err");
        assert!(write_err.contains("write to ACP subprocess stdin"), "{write_err}");
        assert!(write_fail.is_cancel_requested());
        assert!(write_fail.cancel_deadline().is_some());

        // Oversized notification fails validation while still arming cancel state + deadline.
        let oversized_buf = Arc::new(Mutex::new(Vec::new()));
        let oversized = AcpControlHandle::new_for_test(
            Some(Box::new(SharedBufferWriter {
                buf: Arc::clone(&oversized_buf),
            })),
            false,
            grace,
        );
        let huge_sid = "x".repeat(MAX_FRAME_BYTES + 1);
        let enc_err = oversized
            .request_cancel(&huge_sid)
            .expect_err("oversized session/cancel must return Err");
        assert!(enc_err.contains("MAX_FRAME_BYTES"), "{enc_err}");
        assert!(oversized.is_cancel_requested());
        assert!(oversized.cancel_deadline().is_some());
        assert!(lock_or_recover(&oversized_buf).is_empty());
    }
}
