use super::command::build_plugin_command;
use super::emit::{ActiveStateGuard, ActiveStateSlot, EmitInbox, ModelCompleteArgs};
use super::host_reg::{build_host_registry, HostBridges};
use super::super::inproc::{
    lookup_builtin_for_spec, BuiltinEntry, InprocLaunch, INPROC_DUPLEX_BUFFER_BYTES,
};
use super::super::rpc::ModelRpcError;
use super::super::{
    rpc_error_to_model, rpc_error_to_widget, validate_rpc_version, CompactParams, CompactResult,
    ConfigReloadParams, ConfigReloadResult, EventHandleResult, EventParams, HelloParams,
    HelloReply, ModelCompleteParams, ModelCompleteResult, PluginSpec, ShutdownParams,
    SkillReadParams, SkillReadResult, ToolCallParams, ToolCallResult, WidgetActionError,
    WidgetActionParams, WidgetActionResult, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
    METHOD_CONTEXT_COMPACT, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_MODEL_COMPLETE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_SKILL_READ, METHOD_TOOLS_CALL,
    METHOD_WIDGET_ACTION,
};
use crate::process::ChildProcessGroup;
use crate::rpc::RpcPeer;
use crate::{lock_or_recover, ChunkSink, ModelReply, StreamChunk};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const STDERR_TAIL_LINES: usize = 16;
const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const DEFAULT_TERM_GRACE: Duration = Duration::from_millis(1_000);

/// Tracks per-plugin incremental delivery for [`super::StateView::Delta`].
#[derive(Debug, Default)]
pub(crate) struct DeltaCursor {
    pub(crate) last_arc_ptr: usize,
    pub(crate) last_len: usize,
    pub(crate) last_first_hash: u64,
    pub(crate) last_tail_hash: u64,
    pub(crate) last_sys_hash: Option<u64>,
    pub(crate) last_tools_hash: Option<u64>,
    pub(crate) last_ps_hashes: std::collections::BTreeMap<String, u64>,
}

/// Long-lived plugin handle speaking `core::rpc` over either `process_wrap` stdio pipes (external
/// child process) or an in-memory `tokio::io::duplex` stream (registered built-in 1P plugin).
pub struct PluginChildHandle {
    plugin_name: String,
    pid_val: Option<u32>,
    peer: RpcPeer,
    group: Mutex<Option<ChildProcessGroup>>,
    inproc_task: Mutex<Option<JoinHandle<()>>>,
    alive: Arc<AtomicBool>,
    exit_notify: Arc<Notify>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
    exit_watch_task: Mutex<Option<JoinHandle<()>>>,
    pub(crate) delta_cursor: Mutex<DeltaCursor>,
    pub(crate) state_slot: ActiveStateSlot,
    supports_config_reload: AtomicBool,
}

fn push_stderr_line(tail: &Mutex<VecDeque<String>>, line: &str) {
    let mut g = lock_or_recover(tail);
    if g.len() >= STDERR_TAIL_LINES {
        g.pop_front();
    }
    g.push_back(line.to_string());
}

fn prepare_inproc_spec(spec: &PluginSpec, agent_id: &str) -> PluginSpec {
    let mut launch_spec = spec.clone();
    let env_nonempty = |k: &str| {
        spec.env
            .get(k)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if launch_spec.host.config_path.is_none() {
        launch_spec.host.config_path = env_nonempty("IMP_CONFIG_PATH").map(PathBuf::from);
    }
    if launch_spec.host.state_dir.is_none() {
        launch_spec.host.state_dir = env_nonempty("IMP_STATE_DIR").map(PathBuf::from);
    }
    if launch_spec.host.store_target.is_none() {
        launch_spec.host.store_target =
            env_nonempty("IMP_STORE_TARGET").or_else(|| env_nonempty("IMP_STORE_PATH"));
    }
    if launch_spec.host.principal.is_none() {
        launch_spec.host.principal = env_nonempty("IMP_PRINCIPAL");
    }
    launch_spec
        .env
        .entry("IMP_PLUGIN_NAME".into())
        .or_insert_with(|| spec.name.clone());
    if !spec.root_dir.as_os_str().is_empty() {
        launch_spec
            .env
            .entry("IMP_PLUGIN_ROOT".into())
            .or_insert_with(|| spec.root_dir.to_string_lossy().into_owned());
    }
    launch_spec
        .env
        .entry("IMP_AGENT_ID".into())
        .or_insert_with(|| agent_id.to_string());
    launch_spec
}

struct SpawnedTransport {
    pid_val: Option<u32>,
    peer: RpcPeer,
    group: Option<ChildProcessGroup>,
    inproc_task: Option<JoinHandle<()>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Option<JoinHandle<()>>,
    state_slot: ActiveStateSlot,
}

impl PluginChildHandle {
    pub(crate) async fn spawn(
        spec: &PluginSpec,
        agent_id: &str,
        inbox: EmitInbox,
        bridges: HostBridges,
    ) -> Result<(Arc<Self>, Option<HelloReply>), String> {
        if let Some(entry) = lookup_builtin_for_spec(spec) {
            return Self::spawn_inproc(entry, spec, agent_id, inbox, bridges).await;
        }
        let mut cmd = build_plugin_command(&spec.cmd, spec, agent_id)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut group = ChildProcessGroup::spawn(cmd, true)
            .map_err(|e| format!("plugin '{}' spawn failed: {e}", spec.name))?;
        let pid_val = group.id();
        let (stdin, stdout, stderr) = group
            .take_tokio_pipes()
            .map_err(|e| format!("plugin '{}' stdio pipes failed: {e}", spec.name))?;
        let stdin = stdin.ok_or_else(|| format!("plugin '{}' missing stdin pipe", spec.name))?;
        let stdout = stdout.ok_or_else(|| format!("plugin '{}' missing stdout pipe", spec.name))?;

        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let stderr_task = stderr.map(|err| {
            let tail = stderr_tail.clone();
            let pname = spec.name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let t = line.trim();
                    if t.is_empty() {
                        continue;
                    }
                    eprintln!("[plugin:{pname}] {t}");
                    push_stderr_line(&tail, t);
                }
            })
        });

        let state_slot = ActiveStateSlot::default();
        let host_reg = build_host_registry(spec, inbox, bridges, state_slot.clone())?;
        let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, host_reg);
        Self::finish_spawn(
            spec,
            agent_id,
            SpawnedTransport {
                pid_val: Some(pid_val),
                peer,
                group: Some(group),
                inproc_task: None,
                stderr_tail,
                stderr_task,
                state_slot,
            },
        )
        .await
    }

    async fn spawn_inproc(
        entry: BuiltinEntry,
        spec: &PluginSpec,
        agent_id: &str,
        inbox: EmitInbox,
        bridges: HostBridges,
    ) -> Result<(Arc<Self>, Option<HelloReply>), String> {
        let launch_spec = prepare_inproc_spec(spec, agent_id);
        let state_slot = ActiveStateSlot::default();
        let host_reg = build_host_registry(&launch_spec, inbox, bridges, state_slot.clone())?;
        let (host_io, plugin_io) = tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES);
        let (hr, hw) = tokio::io::split(host_io);
        let (pr, pw) = tokio::io::split(plugin_io);
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let tail = stderr_tail.clone();
        let pname = launch_spec.name.clone();
        let launch = InprocLaunch {
            spec: launch_spec.clone(),
            agent_id: agent_id.to_string(),
        };
        let factory = entry.factory;
        let inproc_task = tokio::spawn(async move {
            if let Err(e) = factory(launch, pr, pw).await {
                let t = e.trim();
                if !t.is_empty() {
                    eprintln!("[plugin:{pname}] {t}");
                    push_stderr_line(&tail, t);
                }
            }
        });
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, host_reg);
        Self::finish_spawn(
            &launch_spec,
            agent_id,
            SpawnedTransport {
                pid_val: None,
                peer,
                group: None,
                inproc_task: Some(inproc_task),
                stderr_tail,
                stderr_task: None,
                state_slot,
            },
        )
        .await
    }

    async fn finish_spawn(
        spec: &PluginSpec,
        agent_id: &str,
        transport: SpawnedTransport,
    ) -> Result<(Arc<Self>, Option<HelloReply>), String> {
        let alive = Arc::new(AtomicBool::new(true));
        let exit_notify = Arc::new(Notify::new());
        let (peer_w, alive_w, notify_w) =
            (transport.peer.clone(), alive.clone(), exit_notify.clone());
        let exit_watch_task = tokio::spawn(async move {
            peer_w.wait_closed().await;
            alive_w.store(false, Ordering::Release);
            notify_w.notify_waiters();
        });

        let handle = Arc::new(Self {
            plugin_name: spec.name.clone(),
            pid_val: transport.pid_val,
            peer: transport.peer,
            group: Mutex::new(transport.group),
            inproc_task: Mutex::new(transport.inproc_task),
            alive,
            exit_notify,
            stderr_tail: transport.stderr_tail,
            stderr_task: Mutex::new(transport.stderr_task),
            exit_watch_task: Mutex::new(Some(exit_watch_task)),
            delta_cursor: Mutex::new(DeltaCursor::default()),
            state_slot: transport.state_slot,
            supports_config_reload: AtomicBool::new(false),
        });

        let static_empty = spec.tools.is_empty()
            && spec.callbacks.is_empty()
            && spec.skills.is_empty()
            && spec.skill_paths.is_empty()
            && spec.widgets.is_empty()
            && spec.layouts.is_empty()
            && spec.tables.is_empty();
        let await_reg = match spec.handshake {
            Some(b) => b,
            None => static_empty || !spec.groups.is_empty(),
        };

        let dyn_reg = if await_reg {
            let timeout = Duration::from_millis(
                spec.handshake_timeout_ms
                    .unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT_MS)
                    .max(1),
            );
            let hello = HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: agent_id.to_string(),
                runtime_id: 0,
                granted: spec.allowed.as_strings(),
                host: spec.host.clone(),
                config: spec.config.clone(),
                group_configs: spec.group_configs.clone(),
                auth_token: None,
            };
            let reply = match handle
                .peer
                .call_typed::<HelloParams, HelloReply>(
                    METHOD_PLUGIN_HELLO,
                    &hello,
                    Some(timeout),
                    None,
                )
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    let tail = handle.stderr_summary();
                    handle.kill_now();
                    let suffix = if tail.is_empty() {
                        String::new()
                    } else {
                        format!(" (stderr: {tail})")
                    };
                    return Err(format!(
                        "plugin '{}' plugin/hello handshake failed: {e}{suffix}",
                        handle.plugin_name
                    ));
                }
            };
            if let Err(e) = validate_rpc_version(&handle.plugin_name, reply.rpc_version) {
                handle.kill_now();
                return Err(e);
            }
            if reply.methods.iter().any(|m| m.method == METHOD_CONFIG_RELOAD) {
                handle.supports_config_reload.store(true, Ordering::Release);
            }
            Some(reply)
        } else {
            None
        };

        Ok((handle, dyn_reg))
    }

    pub(crate) fn pid(&self) -> Option<u32> {
        self.pid_val
    }

    pub(crate) fn pgid(&self) -> Option<u32> {
        self.pid_val
    }

    /// Returns `true` when this handle is backed by an in-process built-in plugin task rather than
    /// an OS child process.
    pub fn is_inproc(&self) -> bool {
        self.pid_val.is_none()
    }

    pub fn peer(&self) -> &RpcPeer {
        &self.peer
    }

    pub fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    pub(crate) fn enter_state(
        &self,
        state: Option<crate::StateFn>,
        allow_foreign: bool,
    ) -> ActiveStateGuard {
        self.state_slot.enter(state, allow_foreign)
    }

    #[cfg(test)]
    pub(crate) fn for_test_peer(plugin_name: &str, peer: RpcPeer) -> Arc<Self> {
        Arc::new(Self {
            plugin_name: plugin_name.into(),
            pid_val: None,
            peer,
            group: Mutex::new(None),
            inproc_task: Mutex::new(None),
            alive: Arc::new(AtomicBool::new(true)),
            exit_notify: Arc::new(Notify::new()),
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stderr_task: Mutex::new(None),
            exit_watch_task: Mutex::new(None),
            delta_cursor: Mutex::new(DeltaCursor::default()),
            state_slot: ActiveStateSlot::default(),
            supports_config_reload: AtomicBool::new(false),
        })
    }

    pub fn supports_config_reload(&self) -> bool {
        self.supports_config_reload.load(Ordering::Acquire)
    }

    pub async fn request_config_reload(
        &self,
        params: ConfigReloadParams,
        timeout: Duration,
    ) -> Result<ConfigReloadResult, String> {
        self.peer
            .call_typed::<ConfigReloadParams, ConfigReloadResult>(
                METHOD_CONFIG_RELOAD,
                &params,
                Some(timeout),
                None,
            )
            .await
            .map_err(|e| format!("plugin '{}' config/reload error: {e}", self.plugin_name))
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.peer.is_closed()
    }

    pub(crate) async fn wait_until_exited(&self) {
        if !self.is_alive() {
            return;
        }
        self.peer.wait_closed().await;
    }

    pub(crate) async fn wait_exited(&self, timeout: Duration) -> bool {
        if !self.is_alive() {
            return true;
        }
        let n = self.exit_notify.notified();
        tokio::pin!(n);
        n.as_mut().enable();
        if !self.is_alive() {
            return true;
        }
        tokio::time::timeout(timeout, n).await.is_ok()
    }

    fn stderr_summary(&self) -> String {
        lock_or_recover(&self.stderr_tail)
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ")
    }

    pub(crate) fn exit_error_summary(&self) -> String {
        let status_msg = if let Some(ref mut g) = *lock_or_recover(&self.group) {
            let mut st = g.try_wait().ok().flatten();
            if st.is_none() && !self.is_alive() {
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(5));
                    st = g.try_wait().ok().flatten();
                    if st.is_some() {
                        break;
                    }
                }
            }
            match st {
                Some(s) => match s.code() {
                    Some(code) => format!("exited with status {code}"),
                    None => "terminated by signal".to_string(),
                },
                None => "process exited unexpectedly".to_string(),
            }
        } else if self.pid_val.is_none() {
            "in-process plugin task exited".to_string()
        } else {
            "process exited unexpectedly".to_string()
        };
        let tail = self.stderr_summary();
        if tail.is_empty() {
            status_msg
        } else {
            format!("{status_msg} (stderr: {tail})")
        }
    }

    pub(crate) async fn request_compact(
        &self,
        params: CompactParams,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<CompactResult, String> {
        self.peer
            .call_typed::<CompactParams, CompactResult>(
                METHOD_CONTEXT_COMPACT,
                &params,
                Some(timeout),
                cancel.cloned(),
            )
            .await
            .map_err(|e| format!("plugin '{}' context/compact: {e}", self.plugin_name))
    }

    pub(crate) async fn request_event(
        &self,
        params: EventParams,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<EventHandleResult, String> {
        self.peer
            .call_typed::<EventParams, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &params,
                Some(timeout),
                cancel.cloned(),
            )
            .await
            .map_err(|e| {
                if e.error_code() == Some(crate::rpc::RpcErrorCode::InvalidParams) {
                    e.message
                } else {
                    format!("plugin '{}' event/handle: {e}", self.plugin_name)
                }
            })
    }

    pub(crate) async fn send_observe(
        &self,
        params: EventParams,
        cancel: Option<&CancellationToken>,
    ) {
        if let Ok(v) = serde_json::to_value(params) {
            let fut = self.peer.notify(METHOD_EVENT_OBSERVE, v);
            match cancel {
                Some(tok) => {
                    let _ = tok.run_until_cancelled(fut).await;
                }
                None => {
                    let _ = fut.await;
                }
            }
        }
    }

    pub(crate) fn try_observe(&self, params: EventParams) {
        if let Ok(v) = serde_json::to_value(params) {
            let _ = self.peer.try_notify(METHOD_EVENT_OBSERVE, v);
        }
    }

    pub(crate) async fn send_async(&self, params: EventParams, cancel: Option<&CancellationToken>) {
        let _ = self
            .request_event(params, Duration::from_secs(5), cancel)
            .await;
    }

    pub(crate) fn try_send_async(&self, params: EventParams) {
        self.try_observe(params);
    }

    pub(crate) async fn request_tool_call(
        &self,
        name: &str,
        args: Value,
        turn: u64,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<ToolCallResult, String> {
        let params = ToolCallParams {
            name: name.to_string(),
            args,
            turn,
        };
        self.peer
            .call_typed::<ToolCallParams, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &params,
                Some(timeout),
                cancel.cloned(),
            )
            .await
            .map_err(|e| format!("plugin '{}' tool '{name}': {e}", self.plugin_name))
    }

    pub(crate) async fn request_skill_read(
        &self,
        name: &str,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<SkillReadResult, String> {
        let params = SkillReadParams {
            name: name.to_string(),
        };
        self.peer
            .call_typed::<SkillReadParams, SkillReadResult>(
                METHOD_SKILL_READ,
                &params,
                Some(timeout),
                cancel.cloned(),
            )
            .await
            .map_err(|e| format!("plugin '{}' skill '{name}': {e}", self.plugin_name))
    }

    pub(crate) async fn request_widget_action(
        &self,
        widget_kind: &str,
        action: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<WidgetActionResult, WidgetActionError> {
        let params = WidgetActionParams {
            widget_kind: widget_kind.to_string(),
            action: action.to_string(),
            payload,
        };
        self.peer
            .call_typed::<WidgetActionParams, WidgetActionResult>(
                METHOD_WIDGET_ACTION,
                &params,
                Some(timeout),
                None,
            )
            .await
            .map_err(rpc_error_to_widget)
    }

    pub(crate) async fn call_raw(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        self.peer
            .call(method, params, timeout, None)
            .await
            .map_err(|e| format!("plugin '{}' rpc '{method}': {e}", self.plugin_name))
    }

    pub(crate) async fn request_model_complete_detailed(
        &self,
        args: ModelCompleteArgs<'_>,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, (String, Option<ModelReply>)> {
        let params = ModelCompleteParams {
            model: args.model.to_string(),
            messages: args.messages.to_vec(),
            tool_specs: args.tool_specs.to_vec(),
            stream: args.stream,
        };
        let (tx, mut rx) = mpsc::unbounded_channel::<StreamChunk>();
        let call_fut = self
            .peer
            .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &params,
                Some(args.timeout),
                args.cancel.cloned(),
                move |chunk| {
                    let _ = tx.send(chunk);
                    Ok(())
                },
            );
        let drain_fut = async {
            while let Some(chunk) = rx.recv().await {
                on_chunk(chunk);
            }
        };
        let (res, ()) = tokio::join!(call_fut, drain_fut);
        match res {
            Ok(r) => Ok(r.reply),
            Err(err) => Err(rpc_error_to_model(err)),
        }
    }

    pub(crate) async fn request_model_complete_typed(
        &self,
        args: ModelCompleteArgs<'_>,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, ModelRpcError> {
        let params = ModelCompleteParams {
            model: args.model.to_string(),
            messages: args.messages.to_vec(),
            tool_specs: args.tool_specs.to_vec(),
            stream: args.stream,
        };
        let (tx, mut rx) = mpsc::unbounded_channel::<StreamChunk>();
        let call_fut = self
            .peer
            .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &params,
                Some(args.timeout),
                args.cancel.cloned(),
                move |chunk| {
                    let _ = tx.send(chunk);
                    Ok(())
                },
            );
        let drain_fut = async {
            while let Some(chunk) = rx.recv().await {
                on_chunk(chunk);
            }
        };
        let (res, ()) = tokio::join!(call_fut, drain_fut);
        match res {
            Ok(r) => Ok(r.reply),
            Err(err) => Err(ModelRpcError::from_rpc_error(err)),
        }
    }

    pub(crate) async fn request_model_complete(
        &self,
        args: ModelCompleteArgs<'_>,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.request_model_complete_detailed(args, on_chunk)
            .await
            .map_err(|(e, _)| e)
    }

    pub(crate) fn kill_now(&self) {
        self.alive.store(false, Ordering::Release);
        self.peer.close();
        if let Some(mut g) = lock_or_recover(&self.group).take() {
            g.kill_group();
        }
        if let Some(t) = lock_or_recover(&self.inproc_task).take() {
            t.abort();
        }
        if let Some(t) = lock_or_recover(&self.stderr_task).take() {
            t.abort();
        }
        if let Some(t) = lock_or_recover(&self.exit_watch_task).take() {
            t.abort();
        }
        self.exit_notify.notify_waiters();
    }

    pub(crate) async fn shutdown(&self) {
        self.shutdown_with_timeouts("shutdown", DEFAULT_SHUTDOWN_GRACE, DEFAULT_TERM_GRACE)
            .await;
    }

    pub(crate) async fn shutdown_with_timeouts(
        &self,
        reason: &str,
        shutdown_grace: Duration,
        term_grace: Duration,
    ) {
        let _ = self
            .peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                json!(ShutdownParams {
                    reason: reason.to_string()
                }),
            )
            .await;
        if !self.wait_exited(shutdown_grace).await {
            if self.is_inproc() {
                self.peer.close();
            } else if let Some(ref g) = *lock_or_recover(&self.group) {
                g.signal_term();
            }
            if !self.wait_exited(term_grace).await {
                if let Some(mut g) = lock_or_recover(&self.group).take() {
                    g.kill_group();
                }
            }
        }
        if let Some(mut g) = lock_or_recover(&self.group).take() {
            g.kill_group();
        }
        let inproc_task = lock_or_recover(&self.inproc_task).take();
        if let Some(mut t) = inproc_task {
            if tokio::time::timeout(term_grace, &mut t).await.is_err() {
                t.abort();
            }
        }
        self.alive.store(false, Ordering::Release);
        if let Some(t) = lock_or_recover(&self.stderr_task).take() {
            t.abort();
        }
        if let Some(t) = lock_or_recover(&self.exit_watch_task).take() {
            t.abort();
        }
        self.exit_notify.notify_waiters();
    }
}

impl Drop for PluginChildHandle {
    fn drop(&mut self) {
        self.kill_now();
    }
}
