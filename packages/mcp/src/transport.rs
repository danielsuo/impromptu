//! Bounded stdio (`ChildProcessGroup`) and Streamable-HTTP (`reqwest`) MCP JSON-RPC 2.0
//! transports.

use crate::config::{expand_env_ref, validate_http_url, McpServerConfig, MAX_RPC_FRAME_BYTES};
use crate::protocol::{JsonRpcIncoming, JsonRpcNotification, JsonRpcRequest};
use impromptu_core::redact::redact_secrets;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use process_wrap::std::{ChildWrapper, CommandWrap};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex};
use tokio::task::JoinHandle;
use url::Url;

const MAX_STDERR_BYTES: usize = 8 * 1024;
const MCP_SESSION_HEADER: &str = "mcp-session-id";
type PendingRequests = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(raw) = i32::try_from(pid) {
        if raw > 1 {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(raw),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

/// Process-group wrapper (zero `unsafe`) that kills and reaps the spawned child's process group
/// on shutdown or `Drop`.
struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    fn spawn(cmd: Command) -> io::Result<Self> {
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
            wrap.wrap(JobObject);
        }
        let child = wrap.spawn()?;
        let pid = child.id();
        Ok(Self {
            child: Some(child),
            pid,
            kill_on_drop: true,
        })
    }

    fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(
        Option<TokioChildStdin>,
        Option<TokioChildStdout>,
        Option<TokioChildStderr>,
    )> {
        let Some(child) = self.child.as_mut() else {
            return Ok((None, None, None));
        };
        let inner = child.inner_mut();
        let stdin = inner.stdin().take().map(TokioChildStdin::from_std).transpose()?;
        let stdout = inner.stdout().take().map(TokioChildStdout::from_std).transpose()?;
        let stderr = inner.stderr().take().map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.try_wait();
        }
        #[cfg(unix)]
        kill_process_group(self.pid);
        self.kill_on_drop = false;
    }

    fn reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpNotification {
    pub server: String,
    pub method: String,
    pub params: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct McpTransportDrop {
    pub server: String,
    pub epoch: u64,
    pub reason: String,
}

pub enum McpTransport {
    Stdio(StdioTransport),
    Http(HttpTransport),
}

impl McpTransport {
    pub async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        match self {
            Self::Stdio(t) => t.request(method, params, timeout).await,
            Self::Http(t) => t.request(method, params, timeout).await,
        }
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        match self {
            Self::Stdio(t) => t.notify(method, params).await,
            Self::Http(t) => t.notify(method, params).await,
        }
    }

    pub async fn shutdown(&self) {
        match self {
            Self::Stdio(t) => t.shutdown().await,
            Self::Http(t) => t.shutdown(),
        }
    }
}

pub struct StdioTransport {
    server: String,
    next_id: AtomicU64,
    writer: Arc<TokioMutex<Option<tokio::process::ChildStdin>>>,
    pending: PendingRequests,
    child: Arc<StdMutex<Option<ChildProcessGroup>>>,
    stderr_tail: Arc<StdMutex<String>>,
    closing: Arc<AtomicBool>,
    reader_task: StdMutex<Option<JoinHandle<()>>>,
    stderr_task: StdMutex<Option<JoinHandle<()>>>,
}

impl StdioTransport {
    pub fn spawn(
        server: &str,
        cfg: &McpServerConfig,
        notify_tx: mpsc::UnboundedSender<McpNotification>,
    ) -> Result<Self, String> {
        Self::spawn_with_drop(server, cfg, notify_tx, None)
    }

    pub fn spawn_with_drop(
        server: &str,
        cfg: &McpServerConfig,
        notify_tx: mpsc::UnboundedSender<McpNotification>,
        drop_tx: Option<(mpsc::UnboundedSender<McpTransportDrop>, u64)>,
    ) -> Result<Self, String> {
        let prog = cfg
            .command
            .first()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("mcp server '{server}' has empty command"))?;
        let mut cmd = Command::new(prog);
        cmd.args(&cfg.command[1..]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = cfg.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.current_dir(cwd);
        }
        if cfg.clear_env {
            cmd.env_clear();
        }
        for (k, v) in &cfg.env {
            let expanded = expand_env_ref(v)?;
            cmd.env(k, expanded);
        }

        let mut group = ChildProcessGroup::spawn(cmd).map_err(|e| {
            format!(
                "failed to spawn mcp server '{server}': {}",
                redact_secrets(&e.to_string())
            )
        })?;
        let (stdin, stdout, stderr) = group
            .take_tokio_pipes()
            .map_err(|e| format!("failed to attach stdio pipes for '{server}': {e}"))?;
        let stdin = stdin.ok_or_else(|| format!("mcp server '{server}' missing stdin pipe"))?;
        let stdout = stdout.ok_or_else(|| format!("mcp server '{server}' missing stdout pipe"))?;

        let pending: PendingRequests = Arc::new(StdMutex::new(HashMap::new()));
        let stderr_tail = Arc::new(StdMutex::new(String::new()));
        let closing = Arc::new(AtomicBool::new(false));

        let stderr_task = spawn_stderr_reader(stderr, Arc::clone(&stderr_tail));
        let reader_task = spawn_stdout_reader(
            server.to_string(),
            stdout,
            Arc::clone(&pending),
            Arc::clone(&stderr_tail),
            Arc::clone(&closing),
            notify_tx,
            drop_tx,
        );

        Ok(Self {
            server: server.to_string(),
            next_id: AtomicU64::new(1),
            writer: Arc::new(TokioMutex::new(Some(stdin))),
            pending,
            child: Arc::new(StdMutex::new(Some(group))),
            stderr_tail,
            closing,
            reader_task: StdMutex::new(Some(reader_task)),
            stderr_task: StdMutex::new(stderr_task),
        })
    }

    fn abort_and_kill(&self) -> Option<ChildProcessGroup> {
        self.closing.store(true, Ordering::Release);
        for holder in [&self.reader_task, &self.stderr_task] {
            if let Some(h) = holder.lock().unwrap_or_else(|e| e.into_inner()).take() {
                h.abort();
            }
        }
        let mut group = self.child.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        group.kill_group();
        Some(group)
    }

    async fn write_line(&self, line: &str) -> Result<(), String> {
        let mut guard = self.writer.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| format!("mcp server '{}' stdin closed", self.server))?;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("write to mcp server '{}' failed: {e}", self.server))?;
        stdin
            .write_all(b"\n")
            .await
            .map_err(|e| format!("write newline to mcp server '{}' failed: {e}", self.server))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("flush mcp server '{}' failed: {e}", self.server))?;
        Ok(())
    }

    pub async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id,
            method: method.to_string(),
            params,
        };
        let encoded = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        if let Err(e) = self.write_line(&encoded).await {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!(
                "mcp server '{}' dropped response for {method}",
                self.server
            )),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                let tail = self
                    .stderr_tail
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .trim()
                    .to_string();
                if tail.is_empty() {
                    Err(format!(
                        "mcp server '{}' timed out on {method} after {}ms",
                        self.server,
                        timeout.as_millis()
                    ))
                } else {
                    Err(format!(
                        "mcp server '{}' timed out on {method} after {}ms (stderr: {})",
                        self.server,
                        timeout.as_millis(),
                        redact_secrets(&tail)
                    ))
                }
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        let msg = JsonRpcNotification {
            jsonrpc: "2.0".into(),
            method: method.to_string(),
            params,
        };
        let encoded = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        self.write_line(&encoded).await
    }

    pub async fn shutdown(&self) {
        self.closing.store(true, Ordering::Release);
        {
            let mut w = self.writer.lock().await;
            drop(w.take());
        }
        if let Some(mut group) = self.abort_and_kill() {
            let _ = tokio::task::spawn_blocking(move || group.reap()).await;
        }
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        let _ = self.abort_and_kill();
    }
}

fn spawn_stderr_reader(
    stderr: Option<tokio::process::ChildStderr>,
    tail: Arc<StdMutex<String>>,
) -> Option<JoinHandle<()>> {
    stderr.map(|err_io| {
        tokio::spawn(async move {
            let mut reader = BufReader::new(err_io);
            let mut buf = [0u8; 1024];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]);
                        let mut g = tail.lock().unwrap_or_else(|e| e.into_inner());
                        g.push_str(&chunk);
                        if g.len() > MAX_STDERR_BYTES {
                            let mut start = g.len() - MAX_STDERR_BYTES;
                            while start < g.len() && !g.is_char_boundary(start) {
                                start += 1;
                            }
                            g.drain(..start);
                        }
                    }
                }
            }
        })
    })
}

fn spawn_stdout_reader(
    srv_name: String,
    stdout: tokio::process::ChildStdout,
    pending: PendingRequests,
    stderr_tail: Arc<StdMutex<String>>,
    closing: Arc<AtomicBool>,
    notify_tx: mpsc::UnboundedSender<McpNotification>,
    drop_tx: Option<(mpsc::UnboundedSender<McpTransportDrop>, u64)>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut close_reason = None::<String>;
        loop {
            match read_bounded_line(&mut reader, MAX_RPC_FRAME_BYTES).await {
                Ok(None) => break,
                Err(e) => {
                    close_reason = Some(e);
                    break;
                }
                Ok(Some(line)) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<JsonRpcIncoming>(trimmed) else {
                        continue;
                    };
                    if let Some(id) = msg.id.as_ref().and_then(Value::as_u64) {
                        if let Some(tx) = pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                            let res = match msg.error {
                                Some(err) => Err(format!(
                                    "mcp error {}: {}",
                                    err.code,
                                    redact_secrets(&err.message)
                                )),
                                None => Ok(msg.result.unwrap_or(Value::Null)),
                            };
                            let _ = tx.send(res);
                        }
                        continue;
                    }
                    if let Some(method) = msg.method {
                        let _ = notify_tx.send(McpNotification {
                            server: srv_name.clone(),
                            method,
                            params: msg.params,
                        });
                    }
                }
            }
        }
        let stderr_note = {
            let raw = stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
            let t = raw.trim();
            if t.is_empty() {
                String::new()
            } else {
                format!(" (stderr: {})", redact_secrets(t))
            }
        };
        let base_err =
            close_reason.unwrap_or_else(|| format!("mcp server '{srv_name}' closed stdout"));
        let full_reason = format!("{base_err}{stderr_note}");
        for (_, tx) in pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
            let _ = tx.send(Err(full_reason.clone()));
        }
        if !closing.load(Ordering::Acquire) {
            if let Some((tx, epoch)) = drop_tx {
                let _ = tx.send(McpTransportDrop {
                    server: srv_name,
                    epoch,
                    reason: full_reason,
                });
            }
        }
    })
}

pub struct HttpTransport {
    server: String,
    url: Url,
    client: reqwest::Client,
    headers: HeaderMap,
    session_id: StdMutex<Option<String>>,
    next_id: AtomicU64,
    notify_tx: mpsc::UnboundedSender<McpNotification>,
    closing: Arc<AtomicBool>,
    drop_tx: Option<(mpsc::UnboundedSender<McpTransportDrop>, u64)>,
}

impl HttpTransport {
    pub fn connect(
        server: &str,
        cfg: &McpServerConfig,
        notify_tx: mpsc::UnboundedSender<McpNotification>,
    ) -> Result<Self, String> {
        Self::connect_with_drop(server, cfg, notify_tx, None)
    }

    pub fn connect_with_drop(
        server: &str,
        cfg: &McpServerConfig,
        notify_tx: mpsc::UnboundedSender<McpNotification>,
        drop_tx: Option<(mpsc::UnboundedSender<McpTransportDrop>, u64)>,
    ) -> Result<Self, String> {
        let raw_url = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("mcp server '{server}' missing http url"))?;
        let url = validate_http_url(server, raw_url, cfg.allow_insecure_http)?;
        let mut headers = HeaderMap::new();
        for (k, v) in &cfg.headers {
            let name = HeaderName::from_bytes(k.trim().as_bytes())
                .map_err(|e| format!("invalid header name '{k}': {e}"))?;
            let expanded = expand_env_ref(v)?;
            let val = HeaderValue::from_str(&expanded)
                .map_err(|_| format!("invalid header value for '{k}'"))?;
            headers.insert(name, val);
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("failed to build HTTP client for '{server}': {e}"))?;
        Ok(Self {
            server: server.to_string(),
            url,
            client,
            headers,
            session_id: StdMutex::new(None),
            next_id: AtomicU64::new(1),
            notify_tx,
            closing: Arc::new(AtomicBool::new(false)),
            drop_tx,
        })
    }

    pub fn shutdown(&self) {
        self.closing.store(true, Ordering::Release);
    }

    fn emit_drop(&self, reason: &str) {
        if !self.closing.load(Ordering::Acquire) {
            if let Some((tx, epoch)) = &self.drop_tx {
                let _ = tx.send(McpTransportDrop {
                    server: self.server.clone(),
                    epoch: *epoch,
                    reason: reason.to_string(),
                });
            }
        }
    }

    fn build_post(&self, timeout: Duration) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .post(self.url.clone())
            .timeout(timeout)
            .headers(self.headers.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .header(CONTENT_TYPE, "application/json");
        if let Some(sid) = self
            .session_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
        {
            req = req.header(MCP_SESSION_HEADER, sid);
        }
        req
    }

    pub async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id,
            method: method.to_string(),
            params,
        };
        let resp = match self.build_post(timeout).json(&payload).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!(
                    "mcp http request to '{}' failed: {}",
                    self.server,
                    redact_secrets(&e.to_string())
                );
                self.emit_drop(&msg);
                return Err(msg);
            }
        };

        if let Some(sid) = resp
            .headers()
            .get(MCP_SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            let trimmed = sid.trim();
            if !trimmed.is_empty() {
                *self.session_id.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(trimmed.to_string());
            }
        }
        let status = resp.status();
        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = match read_bounded_bytes(resp, MAX_RPC_FRAME_BYTES).await {
            Ok(b) => b,
            Err(e) => {
                self.emit_drop(&e);
                return Err(e);
            }
        };
        let text = String::from_utf8_lossy(&body);
        if !status.is_success() {
            let msg = format!(
                "mcp server '{}' returned HTTP {}: {}",
                self.server,
                status.as_u16(),
                redact_secrets(text.trim())
            );
            if matches!(status.as_u16(), 404 | 410 | 502 | 503 | 504) {
                self.emit_drop(&msg);
            }
            return Err(msg);
        }

        if ctype.contains("text/event-stream") {
            return self.parse_sse_response(&text, id);
        }
        let msg: JsonRpcIncoming = serde_json::from_str(text.trim())
            .map_err(|e| format!("invalid JSON-RPC response from '{}': {e}", self.server))?;
        if let Some(err) = msg.error {
            return Err(format!(
                "mcp error {}: {}",
                err.code,
                redact_secrets(&err.message)
            ));
        }
        Ok(msg.result.unwrap_or(Value::Null))
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        let payload = JsonRpcNotification {
            jsonrpc: "2.0".into(),
            method: method.to_string(),
            params,
        };
        let resp = match self
            .build_post(Duration::from_secs(10))
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!(
                    "mcp http notification to '{}' failed: {}",
                    self.server,
                    redact_secrets(&e.to_string())
                );
                self.emit_drop(&msg);
                return Err(msg);
            }
        };
        if let Some(sid) = resp
            .headers()
            .get(MCP_SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            let trimmed = sid.trim();
            if !trimmed.is_empty() {
                *self.session_id.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(trimmed.to_string());
            }
        }
        if !resp.status().is_success() {
            return Err(format!(
                "mcp server '{}' rejected notification with HTTP {}",
                self.server,
                resp.status().as_u16()
            ));
        }
        Ok(())
    }

    fn parse_sse_response(&self, text: &str, expected_id: u64) -> Result<Value, String> {
        let mut reply: Option<Result<Value, String>> = None;
        let mut data_lines: Vec<&str> = Vec::new();
        for raw_line in text.lines().chain(std::iter::once("")) {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                if !data_lines.is_empty() {
                    let payload = data_lines.join("\n");
                    data_lines.clear();
                    if let Ok(msg) = serde_json::from_str::<JsonRpcIncoming>(&payload) {
                        if msg.id.as_ref().and_then(Value::as_u64) == Some(expected_id) {
                            reply = Some(if let Some(err) = msg.error {
                                Err(format!(
                                    "mcp error {}: {}",
                                    err.code,
                                    redact_secrets(&err.message)
                                ))
                            } else {
                                Ok(msg.result.unwrap_or(Value::Null))
                            });
                        } else if let Some(method) = msg.method {
                            let _ = self.notify_tx.send(McpNotification {
                                server: self.server.clone(),
                                method,
                                params: msg.params,
                            });
                        }
                    }
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
            }
        }
        reply.unwrap_or_else(|| {
            Err(format!(
                "mcp SSE stream from '{}' closed without response id {expected_id}",
                self.server
            ))
        })
    }
}

pub async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    loop {
        let avail = reader
            .fill_buf()
            .await
            .map_err(|e| format!("mcp stdout read error: {e}"))?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos + 1) > max_bytes {
                return Err(format!("mcp stdout frame exceeded {max_bytes} byte limit"));
            }
            buf.extend_from_slice(&avail[..pos + 1]);
            reader.consume(pos + 1);
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        if buf.len().saturating_add(avail.len()) > max_bytes {
            return Err(format!("mcp stdout frame exceeded {max_bytes} byte limit"));
        }
        buf.extend_from_slice(avail);
        let n = avail.len();
        reader.consume(n);
    }
}

async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| redact_secrets(&e.to_string()))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("mcp HTTP response exceeded {max_bytes} byte limit"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}
