//! Store-free `Spawn`: URI-inferred actor topology across in-process `Context::fork()`
//! (`inproc://<name>[?...]`), local OS process groups (`proc://<name>`), piped stdio subprocesses
//! (`stdio://<cmd>`), scheme-declared [`RemoteTransport`]s (e.g. `ssh://...`), and zero-supervision
//! external endpoints routed through `core::emit::EmitRouter` (`unix:///...`, `http(s)://...`,
//! `ui://...`), with unified `agent://<id>` addressing, configurable [`InprocOptions`], rolling
//! `agent_reload`, and `loop_breaker.escalate` / `turn.error` escalation.

mod inproc;
mod launch;
mod lifecycle;
mod proc_launch;
mod routing;
mod tools;
mod types;
mod uri;

#[cfg(feature = "store")]
pub(crate) use inproc::apply_inproc_system_prompt;
#[cfg(feature = "store")]
pub(crate) use launch::invoke_checked_tool;
#[cfg(feature = "store")]
pub(crate) use proc_launch::MAX_ARGV_PROMPT_BYTES;
pub use types::*;
pub use uri::*;

use crate::process::{validate_child_id, ProcessChild};
use inproc::ForkedInproc;
use impromptu_core::{
    lock_or_recover, matches_event, BoxFut, Context, Event, EventQueue, Func, Input, Output,
    Plugin, StateFn,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub const SPAWN_NAME: &str = "spawn";
pub const INPROC_SCHEME: &str = "inproc";
pub const PROC_SCHEME: &str = "proc";
pub const STDIO_SCHEME: &str = "stdio";
pub const UNIX_SCHEME: &str = "unix";
pub const AGENT_SCHEME: &str = "agent";
pub const DEFAULT_SPAWN_SCHEME: &str = PROC_SCHEME;

const SUPERVISOR_TOOL_NAMES: &[&str] =
    &["agent_spawn", "agent_start", "agent_stop", "agent_reload"];

pub const EVENT_SPAWN_BEFORE: &str = "spawn.before";
pub const EVENT_SPAWN_STARTED: &str = "spawn.started";
pub const EVENT_SPAWN_EXITED: &str = "spawn.exited";
pub const EVENT_SPAWN_RELOADED: &str = "spawn.reloaded";
pub const EVENT_LOOP_BREAKER_ESCALATE: &str = "loop_breaker.escalate";
pub const EVENT_TURN_ERROR: &str = "turn.error";
pub const EVENT_AGENT_EXIT: &str = "agent.exit";
pub const EVENT_AGENT_MESSAGE: &str = "agent.message";
pub const EVENT_AGENT_REPLY: &str = "agent.reply";
pub const EVENT_TRACE_ESCALATION: &str = "trace.escalation";

pub const STATE_SPAWN_ENV_PREFIX: &str = "spawn.env.";
pub const STATE_SPAWN_CWD_PREFIX: &str = "spawn.cwd.";
pub const STATE_SPAWN_TARGET_PREFIX: &str = "spawn.target.";
/// Optional workspace-creation tool invoked only when a spawn request explicitly sets `workspace`
/// (or an `inproc://` target sets `workspace=worktree|clone`).
pub const TOOL_WORKSPACE_CREATE: &str = "workspace_create";
/// Stop reason for an intentional, non-destructive operator/supervisor stop that latches
/// `stopped_by_parent` / `manually_stopped` while preserving any saved pause checkpoint for an
/// explicit `Resume`.
pub const STOP_REASON_SUPERVISOR_CONTROL: &str = "supervisor_control_stop";

pub(super) fn stop_reason_preserves_checkpoint(reason: Option<&str>) -> bool {
    matches!(reason, Some("parent_shutdown" | "idle_page_out" | STOP_REASON_SUPERVISOR_CONTROL))
}

/// Target pause-checkpoint sidecar for a non-resumable parent stop or exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CheckpointScope {
    /// Resolved non-primary `XDG_STATE_HOME` (`<csd>/impromptu/pause_checkpoint.json`).
    ScopedDir(PathBuf),
    /// Resolved primary `XDG_STATE_HOME` (`<csd>/impromptu/pause_checkpoint.json`).
    PrimaryDir(PathBuf),
    /// Primary or unmanaged-primary `<state_dir>/<principal>/impromptu/pause_checkpoint.json`.
    Primary,
    /// Non-primary or extension-pinned child without a scoped local `child_state_dir`.
    Skip,
}

impl CheckpointScope {
    pub(super) fn remove(&self, spawn_state_dir: Option<&Path>, principal: &str) {
        match self {
            Self::ScopedDir(csd) | Self::PrimaryDir(csd) => {
                let path = crate::checkpoint::checkpoint_path_in_state_dir(&csd.join("impromptu"));
                crate::checkpoint::remove_checkpoint(&path);
            }
            Self::Primary => {
                crate::checkpoint::remove_checkpoint_for_principal(spawn_state_dir, principal);
            }
            Self::Skip => {}
        }
    }

    /// Combines the scope captured before `stop_internal` with the scope observed when removing
    /// the entry so a concurrent exit or spawn never widens cleanup onto the primary checkpoint.
    pub(super) fn reconcile(self, stopped: Self) -> Self {
        match (self, stopped) {
            (Self::Primary | Self::PrimaryDir(_), other) => other,
            (Self::ScopedDir(p), Self::Primary | Self::PrimaryDir(_) | Self::Skip) => {
                Self::ScopedDir(p)
            }
            (Self::ScopedDir(_), other @ Self::ScopedDir(_)) => other,
            (Self::Skip, Self::Primary | Self::PrimaryDir(_)) => Self::Skip,
            (Self::Skip, other) => other,
        }
    }
}

pub(super) fn process_checkpoint_scope(
    child_state_dir: Option<&Path>,
    is_primary_origin: bool,
    is_pinned: bool,
) -> CheckpointScope {
    if !is_primary_origin {
        return child_state_dir
            .map_or(CheckpointScope::Skip, |d| CheckpointScope::ScopedDir(d.to_path_buf()));
    }
    if is_pinned {
        return CheckpointScope::Skip;
    }
    child_state_dir
        .map_or(CheckpointScope::Primary, |d| CheckpointScope::PrimaryDir(d.to_path_buf()))
}

fn resolve_checkpoint_scope(
    runtime: Option<&ActiveRuntime>,
    saved: Option<&SavedSpecEntry>,
    pinned_token: Option<u64>,
) -> CheckpointScope {
    match runtime {
        Some(ActiveRuntime::Process {
            child_state_dir,
            is_primary_origin,
            pinned_token: proc_pinned,
            ..
        }) => process_checkpoint_scope(
            child_state_dir.as_deref(),
            *is_primary_origin,
            proc_pinned.is_some() || pinned_token.is_some(),
        ),
        Some(ActiveRuntime::Inproc { .. } | ActiveRuntime::Remote { .. }) => {
            if pinned_token.is_some()
                || saved.is_some_and(|s| !s.is_primary_origin || s.pinned_token.is_some())
            {
                CheckpointScope::Skip
            } else {
                CheckpointScope::Primary
            }
        }
        None => {
            if let Some(tok) = pinned_token {
                match saved {
                    Some(s) if s.pinned_token == Some(tok) && !s.is_primary_origin => s
                        .child_state_dir
                        .as_ref()
                        .map_or(CheckpointScope::Skip, |d| CheckpointScope::ScopedDir(d.clone())),
                    _ => CheckpointScope::Skip,
                }
            } else if let Some(s) =
                saved.filter(|s| !s.is_primary_origin || s.pinned_token.is_some())
            {
                if s.pinned_token.is_some() {
                    CheckpointScope::Skip
                } else {
                    s.child_state_dir
                        .as_ref()
                        .map_or(CheckpointScope::Skip, |d| CheckpointScope::ScopedDir(d.clone()))
                }
            } else {
                CheckpointScope::Primary
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct SavedSpecEntry {
    pub(super) spec: ChildSpec,
    pub(super) pinned_token: Option<u64>,
    pub(super) is_primary_origin: bool,
    pub(super) child_state_dir: Option<PathBuf>,
}

enum ActiveRuntime {
    Inproc {
        queue: EventQueue,
        cancel: CancellationToken,
        options: InprocOptions,
        started_at: Instant,
    },
    Process {
        scheme: String,
        endpoint: String,
        child: Arc<Mutex<Option<ProcessChild>>>,
        stdin: Arc<Mutex<Option<std::process::ChildStdin>>>,
        pid: u32,
        started_at: Instant,
        inbox: Arc<Mutex<Vec<Event>>>,
        stop_flag: Arc<AtomicBool>,
        delete_flag: Arc<AtomicBool>,
        suppress_exit_hook: Arc<AtomicBool>,
        child_state_dir: Option<PathBuf>,
        is_primary_origin: bool,
        pinned_token: Option<u64>,
    },
    Remote {
        scheme: String,
        transport: Arc<dyn RemoteTransport>,
        handle: RemoteHandle,
        started_at: Instant,
    },
}

impl ActiveRuntime {
    fn scheme(&self) -> &str {
        match self {
            Self::Inproc { .. } => INPROC_SCHEME,
            Self::Process { scheme, .. } | Self::Remote { scheme, .. } => scheme.as_str(),
        }
    }
    fn pid(&self) -> Option<u32> {
        match self {
            Self::Process { pid, .. } => Some(*pid),
            _ => None,
        }
    }
    fn endpoint(&self, principal: &str) -> String {
        match self {
            Self::Inproc { .. } => format!("{INPROC_SCHEME}://{principal}"),
            Self::Process { endpoint, .. } => endpoint.clone(),
            Self::Remote { handle, .. } => handle.endpoint.clone(),
        }
    }
    fn is_detached_inproc(&self) -> bool {
        matches!(
            self,
            Self::Inproc { options: InprocOptions { lifetime: InprocLifetime::Detached, .. }, .. }
        )
    }
}

struct ManagedEntry {
    spec: ChildSpec,
    depth: u32,
    runtime: ActiveRuntime,
}

#[derive(Clone)]
struct ExternalEntry {
    scheme: String,
    endpoint: String,
    spec: ChildSpec,
}

type HookFn = Arc<Func>;

#[cfg(feature = "store")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordedExit {
    pub(crate) clean: bool,
    pub(crate) exit_code: Option<i32>,
    pub(crate) summary: String,
    pub(crate) stopped_by_parent: bool,
    pub(crate) stop_reason: Option<String>,
}

struct SpawnShared {
    cfg: RwLock<SpawnConfig>,
    active: Mutex<BTreeMap<String, ManagedEntry>>,
    externals: Mutex<BTreeMap<String, ExternalEntry>>,
    saved_specs: Mutex<BTreeMap<String, SavedSpecEntry>>,
    #[cfg(feature = "store")]
    last_exits: Mutex<BTreeMap<String, RecordedExit>>,
    hook_state: Mutex<BTreeMap<String, Value>>,
    lifecycle_funcs: RwLock<Vec<HookFn>>,
    base_ctx: RwLock<Option<Context>>,
    next_seq: AtomicU64,
    expected_turns: AtomicU64,
    turns_done: AtomicU64,
    in_flight_exits: AtomicU64,
    reload_lock: tokio::sync::Mutex<()>,
    spawn_gate: tokio::sync::Mutex<()>,
}

/// Cloneable programmatic controller for a registered [`Spawn`] instance.
#[derive(Clone)]
pub struct SpawnHandle {
    shared: Arc<SpawnShared>,
}

/// Store-free URI-inferred agent spawn & supervision `core::Plugin` (`name() == "spawn"`).
#[derive(Clone)]
pub struct Spawn {
    handle: SpawnHandle,
}

impl Spawn {
    pub fn new(cfg: SpawnConfig) -> Self {
        let shared = Arc::new(SpawnShared {
            cfg: RwLock::new(cfg),
            active: Mutex::new(BTreeMap::new()),
            externals: Mutex::new(BTreeMap::new()),
            saved_specs: Mutex::new(BTreeMap::new()),
            #[cfg(feature = "store")]
            last_exits: Mutex::new(BTreeMap::new()),
            hook_state: Mutex::new(BTreeMap::new()),
            lifecycle_funcs: RwLock::new(Vec::new()),
            base_ctx: RwLock::new(None),
            next_seq: AtomicU64::new(1),
            expected_turns: AtomicU64::new(1),
            turns_done: AtomicU64::new(0),
            in_flight_exits: AtomicU64::new(0),
            reload_lock: tokio::sync::Mutex::new(()),
            spawn_gate: tokio::sync::Mutex::new(()),
        });
        Self { handle: SpawnHandle { shared } }
    }

    pub fn with_defaults() -> Self {
        Self::new(SpawnConfig::default())
    }

    pub fn handle(&self) -> SpawnHandle {
        self.handle.clone()
    }
}

impl Plugin for Spawn {
    fn name(&self) -> &str {
        SPAWN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        {
            use impromptu_core::{EntityScope, PluginContractMeta};
            use impromptu_core::contracts::ContextContractExt;
            ctx.declare_plugin_contract(
                PluginContractMeta::new("spawn", EntityScope::Agent)
                    .kind(impromptu_core::contracts::PluginGroupKind::Capability)
                    .binary("impromptu-swarm")
                    .description("URI-inferred child agent and subprocess spawner (inproc://, proc://, stdio://, agent:// routing and spawn.* lifecycle).")
                    .emit_schemes(&[
                        INPROC_SCHEME,
                        PROC_SCHEME,
                        STDIO_SCHEME,
                        UNIX_SCHEME,
                        AGENT_SCHEME,
                    ])
                    .lifecycle_emits(&[
                        EVENT_SPAWN_BEFORE,
                        EVENT_SPAWN_STARTED,
                        EVENT_SPAWN_EXITED,
                        EVENT_SPAWN_RELOADED,
                    ]),
            );
        }
        let h = self.handle.clone();
        routing::register_emit_handlers(&h, ctx);
        register_lifecycle_and_source(&h, ctx);
        if self.handle.config().register_tools {
            tools::register_spawn_tools(&h, ctx);
        }
        self.handle.sync_context(ctx);
        Ok(())
    }
}

fn register_lifecycle_and_source(h: &SpawnHandle, ctx: &mut Context) {
    let h_esc = h.clone();
    ctx.func(impromptu_core::annotate_contract(
        Func::on(
            "spawn.escalation",
            [EVENT_LOOP_BREAKER_ESCALATE, EVENT_TURN_ERROR],
            move |inp: Input, _| {
                let h = h_esc.clone();
                async move {
                    if inp.ctx.as_ref().is_some_and(|c| c.extensions.contains::<ForkedInproc>()) {
                        return Ok(Output::default());
                    }
                    h.handle_escalation(inp.event).await
                }
            },
        ),
        "Handle loop_breaker.escalate and turn.error events for spawned child agents.",
        &[EVENT_TRACE_ESCALATION],
        &[],
        &[],
        &[],
    ));

    let h_life = h.clone();
    ctx.func(impromptu_core::annotate_contract(
        Func::on(
            "spawn.lifecycle",
            ["app.start", "turn.start", "turn.done", "app.shutdown"],
            move |inp: Input, _| {
                let h = h_life.clone();
                async move {
                    match inp.event.kind.as_str() {
                        "app.shutdown" => h.shutdown_for_restart().await,
                        "turn.done" => {
                            h.shared.turns_done.fetch_add(1, Ordering::Release);
                        }
                        _ => {
                            if let Some(ref c) = inp.ctx {
                                h.sync_context(c);
                            }
                        }
                    }
                    Ok(Output::default())
                }
            },
        ),
        "Refresh spawn hook snapshot on start/turn and terminate supervised children on shutdown.",
        &[],
        &[],
        &[],
        &[],
    ));

    let h_src = h.clone();
    ctx.source_with_ctx(move |c, sink, stop| {
        let is_forked = c.extensions.get::<ForkedInproc>().is_some();
        let h = h_src.clone();
        async move {
            if is_forked {
                return;
            }
            h.set_parent_sink(Some(sink));
            let cfg = h.config();
            if cfg.persistent {
                stop.cancelled().await;
                cfg.shutdown.cancel();
            } else {
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => {
                            cfg.shutdown.cancel();
                            break;
                        }
                        _ = tokio::time::sleep(Duration::from_millis(25)) => {
                            let done = h.shared.turns_done.load(Ordering::Acquire);
                            let exp = h.shared.expected_turns.load(Ordering::Acquire);
                            let exiting = h.shared.in_flight_exits.load(Ordering::Acquire);
                            if done >= exp
                                && h.parent_scoped_active_count() == 0
                                && exiting == 0
                            {
                                break;
                            }
                        }
                    }
                }
            }
        }
    });
}

impl SpawnHandle {
    pub fn config(&self) -> SpawnConfig {
        self.shared.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_parent_sink(&self, sink: Option<EventQueue>) {
        self.shared.cfg.write().unwrap_or_else(|e| e.into_inner()).parent_sink = sink;
    }

    pub fn set_remote_transport(&self, remote: Option<Arc<dyn RemoteTransport>>) {
        let mut g = self.shared.cfg.write().unwrap_or_else(|e| e.into_inner());
        g.remotes.clear();
        if let Some(r) = remote {
            g.remotes.push(r);
        }
    }

    /// Appends a scheme-declared [`RemoteTransport`] (replacing any prior transport claiming the
    /// exact same scheme) and registers its scheme(s) onto any cached parent `Context`.
    pub fn register_remote_transport(&self, remote: Arc<dyn RemoteTransport>) {
        let claimed: Vec<String> =
            remote.schemes().iter().map(|s| s.trim().to_ascii_lowercase()).collect();
        self.shared.cfg.write().unwrap_or_else(|e| e.into_inner()).remotes.push(remote);
        if let Some(ref mut base) =
            *self.shared.base_ctx.write().unwrap_or_else(|e| e.into_inner())
        {
            for rs in claimed {
                if rs.is_empty() {
                    continue;
                }
                let hr = self.clone();
                let fname = format!("spawn.route_{rs}");
                base.emit_handler(
                    rs,
                    Func::on(fname, std::iter::empty::<&str>(), move |inp: Input, _| {
                        let hr = hr.clone();
                        async move {
                            hr.deliver_uri_event_with_ctx(inp.ctx.as_deref(), &inp.name, inp.event)
                                .await?;
                            Ok(Output::default())
                        }
                    }),
                );
            }
        }
    }

    pub fn registered_remote_schemes(&self) -> Vec<String> {
        let cfg = self.config();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for r in &cfg.remotes {
            for raw in r.schemes() {
                let s = raw.trim().to_ascii_lowercase();
                if !s.is_empty()
                    && !matches!(
                        s.as_str(),
                        INPROC_SCHEME | PROC_SCHEME | STDIO_SCHEME | UNIX_SCHEME | AGENT_SCHEME
                    )
                    && seen.insert(s.clone())
                {
                    out.push(s);
                }
            }
        }
        out
    }

    pub fn remote_for_scheme(&self, scheme: &str) -> Option<Arc<dyn RemoteTransport>> {
        let want = scheme.trim().to_ascii_lowercase();
        let cfg = self.config();
        cfg.remotes
            .iter()
            .rev()
            .find(|r| r.schemes().iter().any(|s| s.trim().eq_ignore_ascii_case(&want)))
            .cloned()
    }

    pub fn set_extension(&self, ext: Option<Arc<dyn SpawnExtension>>) {
        self.shared.cfg.write().unwrap_or_else(|e| e.into_inner()).extension = ext;
    }

    /// Refreshes the `Context` snapshot used for `ctx.fork()` subagents and `spawn.*` hooks.
    pub fn sync_context(&self, ctx: &Context) {
        if ctx.extensions.contains::<ForkedInproc>() {
            return;
        }
        let spawn_events = [
            EVENT_SPAWN_BEFORE,
            EVENT_SPAWN_STARTED,
            EVENT_SPAWN_EXITED,
            EVENT_SPAWN_RELOADED,
            EVENT_TRACE_ESCALATION,
            "trace.spawn_circuit_open",
        ];
        let mut funcs: Vec<(i32, usize, Arc<Func>)> = ctx
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| spawn_events.iter().any(|ev| matches_event(&f.on, ev)))
            .map(|(i, f)| (f.priority, i, Arc::new(f.clone())))
            .collect();
        funcs.sort_by_key(|(p, i, _)| (*p, *i));
        *self.shared.lifecycle_funcs.write().unwrap_or_else(|e| e.into_inner()) =
            funcs.into_iter().map(|(_, _, f)| f).collect();
        *self.shared.base_ctx.write().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
    }

    /// Returns a clone of the latest cached base `Context` snapshot, if synced.
    #[cfg(feature = "store")]
    pub(crate) fn base_context(&self) -> Option<Context> {
        self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Returns `true` when `path` is permitted as an explicit child `cwd` under the cached base
    /// `Context`'s active filesystem/shell jail (if any).
    #[cfg(feature = "store")]
    pub(crate) fn allows_child_cwd(&self, path: &std::path::Path) -> bool {
        let base = self.base_context();
        inproc::enforce_parent_jail_containment(base.as_ref(), "cwd", path).is_ok()
    }

    /// Releases the cached base `Context` snapshot during runtime teardown so plugin handles drop.
    pub fn clear_base_context(&self) {
        *self.shared.base_ctx.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.lifecycle_funcs.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Reads a local `spawn.*` hook state entry (e.g. `spawn.counts`, `spawn.restart.<id>`).
    pub fn hook_state_get(&self, key: &str) -> Option<Value> {
        lock_or_recover(&self.shared.hook_state).get(key).cloned()
    }

    /// Drains buffered `agent://<principal>` events delivered to a local process child without Store.
    pub fn take_process_inbox(&self, principal: &str) -> Vec<Event> {
        let g = lock_or_recover(&self.shared.active);
        match g.get(principal).map(|e| &e.runtime) {
            Some(ActiveRuntime::Process { inbox, .. }) => {
                std::mem::take(&mut *lock_or_recover(inbox))
            }
            _ => Vec::new(),
        }
    }

    pub fn active_count(&self) -> usize {
        self.reap_finished_processes();
        lock_or_recover(&self.shared.active).len()
    }

    /// Count of active children bound to this parent's lifetime (excludes `Detached` `inproc://`
    /// children and zero-supervision external actors).
    pub fn parent_scoped_active_count(&self) -> usize {
        self.reap_finished_processes();
        lock_or_recover(&self.shared.active)
            .values()
            .filter(|e| !e.runtime.is_detached_inproc())
            .count()
    }

    pub fn is_running(&self, principal: &str) -> bool {
        self.reap_finished_processes();
        lock_or_recover(&self.shared.active).contains_key(principal)
    }

    pub fn saved_spec(&self, principal: &str) -> Option<ChildSpec> {
        lock_or_recover(&self.shared.saved_specs).get(principal).map(|e| e.spec.clone())
    }

    pub(super) fn saved_spec_entry(&self, principal: &str) -> Option<SavedSpecEntry> {
        lock_or_recover(&self.shared.saved_specs).get(principal).cloned()
    }

    pub(super) fn take_saved_spec_for_token(
        &self,
        principal: &str,
        token: u64,
    ) -> Option<SavedSpecEntry> {
        let mut saved = lock_or_recover(&self.shared.saved_specs);
        if saved.get(principal).is_some_and(|e| e.pinned_token == Some(token)) {
            saved.remove(principal)
        } else {
            None
        }
    }

    pub(super) fn remove_pinned_saved_spec(&self, principal: &str) {
        let mut saved = lock_or_recover(&self.shared.saved_specs);
        if saved.get(principal).is_some_and(|e| e.pinned_token.is_some()) {
            saved.remove(principal);
        }
    }

    pub(super) fn capture_checkpoint_scope(&self, principal: &str) -> CheckpointScope {
        let pinned_token =
            self.config().extension.as_ref().and_then(|e| e.pinned_child_token(principal));
        let active = lock_or_recover(&self.shared.active);
        let saved = lock_or_recover(&self.shared.saved_specs);
        resolve_checkpoint_scope(
            active.get(principal).map(|e| &e.runtime),
            saved.get(principal),
            pinned_token,
        )
    }

    pub fn list(&self, scheme: Option<&str>, include_stopped: bool) -> Vec<ChildStatus> {
        self.reap_finished_processes();
        let want_scheme = scheme.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let matches_filter = |cand: &str| {
            want_scheme.as_deref().is_none_or(|w| cand.eq_ignore_ascii_case(w))
        };
        let active = lock_or_recover(&self.shared.active);
        let externals = lock_or_recover(&self.shared.externals);
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for (id, entry) in active.iter() {
            let sc = entry.runtime.scheme();
            if !matches_filter(sc) {
                continue;
            }
            seen.insert(id.clone());
            out.push(ChildStatus {
                principal: id.clone(),
                scheme: sc.to_string(),
                running: true,
                supervised: true,
                pid: entry.runtime.pid(),
                endpoint: entry.runtime.endpoint(id),
                role: entry.spec.role.clone(),
                model: entry.spec.model.clone(),
                depth: entry.depth,
            });
        }
        for (id, ext) in externals.iter() {
            if seen.contains(id) || !matches_filter(&ext.scheme) {
                continue;
            }
            seen.insert(id.clone());
            out.push(ChildStatus {
                principal: id.clone(),
                scheme: ext.scheme.clone(),
                running: true,
                supervised: false,
                pid: None,
                endpoint: ext.endpoint.clone(),
                role: ext.spec.role.clone(),
                model: ext.spec.model.clone(),
                depth: 0,
            });
        }
        if include_stopped {
            let saved = lock_or_recover(&self.shared.saved_specs);
            let cfg = self.config();
            let child_depth = cfg.depth.saturating_add(1);
            for (id, entry) in saved.iter() {
                let spec = &entry.spec;
                let sc = spec.scheme().unwrap_or_else(|| cfg.default_scheme.clone());
                if seen.contains(id) || !matches_filter(&sc) {
                    continue;
                }
                out.push(ChildStatus {
                    principal: id.clone(),
                    scheme: sc,
                    running: false,
                    supervised: true,
                    pid: None,
                    endpoint: String::new(),
                    role: spec.role.clone(),
                    model: spec.model.clone(),
                    depth: child_depth,
                });
            }
        }
        out
    }

    fn hook_state_fn(&self) -> StateFn {
        let shared = Arc::clone(&self.shared);
        Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
            let val = lock_or_recover(&shared.hook_state).get(&key).cloned();
            Box::pin(async move { Ok(val) })
        })
    }

    pub(super) async fn dispatch_lifecycle(&self, event: Event) -> Result<(), String> {
        let mut queue = std::collections::VecDeque::from([event]);
        let state_fn = self.hook_state_fn();
        while let Some(mut ev) = queue.pop_front() {
            let target_key = (ev.kind == EVENT_SPAWN_BEFORE)
                .then(|| ev.payload.get("principal").and_then(Value::as_str))
                .flatten()
                .map(|p| format!("{STATE_SPAWN_TARGET_PREFIX}{p}"));
            let orig_target = target_key.as_ref().map(|_| {
                (
                    ev.payload.get("target").cloned(),
                    ev.payload.get("scheme").cloned(),
                )
            });
            let funcs: Vec<Arc<Func>> = self
                .shared
                .lifecycle_funcs
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|f| matches_event(&f.on, &ev.kind))
                .cloned()
                .collect();
            for f in funcs {
                let out = f.invoke(Input::new(&f.name, ev.clone(), 0), Some(state_fn.clone())).await?;
                if !out.state_patch.is_empty() {
                    let mut st = lock_or_recover(&self.shared.hook_state);
                    for (k, v) in out.state_patch {
                        if target_key.as_deref() == Some(k.as_str()) {
                            reflect_spawn_target_override(&mut ev.payload, v.as_ref(), orig_target.as_ref());
                        }
                        match v {
                            Some(val) => {
                                st.insert(k, val);
                            }
                            None => {
                                st.remove(&k);
                            }
                        }
                    }
                }
                for em in out.emit {
                    queue.push_back(em);
                }
            }
        }
        Ok(())
    }

    pub(super) fn take_hook_env_and_cwd(
        &self,
        principal: &str,
    ) -> (BTreeMap<String, String>, Option<PathBuf>) {
        let mut st = lock_or_recover(&self.shared.hook_state);
        let env = st
            .remove(&format!("{STATE_SPAWN_ENV_PREFIX}{principal}"))
            .and_then(|v| serde_json::from_value::<BTreeMap<String, String>>(v).ok())
            .unwrap_or_default();
        let cwd = st
            .remove(&format!("{STATE_SPAWN_CWD_PREFIX}{principal}"))
            .and_then(|v| v.as_str().map(PathBuf::from));
        (env, cwd)
    }

    pub(super) fn take_hook_target(&self, principal: &str) -> Result<Option<String>, String> {
        let key = format!("{STATE_SPAWN_TARGET_PREFIX}{principal}");
        let Some(val) = lock_or_recover(&self.shared.hook_state).remove(&key) else {
            return Ok(None);
        };
        let Some(raw) = val.as_str() else {
            return Err(format!("invalid '{key}' hook override: expected string URI"));
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("invalid '{key}' hook override: target URI must not be empty"));
        }
        Ok(Some(trimmed.to_string()))
    }

    pub(super) fn clear_hook_overrides(&self, principal: &str) {
        let mut st = lock_or_recover(&self.shared.hook_state);
        st.remove(&format!("{STATE_SPAWN_ENV_PREFIX}{principal}"));
        st.remove(&format!("{STATE_SPAWN_CWD_PREFIX}{principal}"));
        st.remove(&format!("{STATE_SPAWN_TARGET_PREFIX}{principal}"));
    }

    fn reap_finished_processes(&self) {
        let mut g = lock_or_recover(&self.shared.active);
        let dead: Vec<String> = g
            .iter()
            .filter_map(|(id, e)| match &e.runtime {
                ActiveRuntime::Process { child, .. } => {
                    let done = lock_or_recover(child)
                        .as_mut()
                        .is_none_or(|c| c.try_wait().ok().flatten().is_some());
                    done.then(|| id.clone())
                }
                _ => None,
            })
            .collect();
        for id in dead {
            let empty = matches!(
                g.get(&id).map(|e| &e.runtime),
                Some(ActiveRuntime::Process { child, .. }) if lock_or_recover(child).is_none()
            );
            if empty {
                g.remove(&id);
            }
        }
    }

    pub(super) fn next_auto_principal(&self, role: &str) -> Result<String, String> {
        let cfg = self.config();
        if let Some(ref ext) = cfg.extension {
            if let Some(id) = ext.next_principal(role)? {
                return validate_child_id(&id);
            }
        }
        let active = lock_or_recover(&self.shared.active);
        let saved = lock_or_recover(&self.shared.saved_specs);
        let prefix = role
            .chars()
            .map(|c| if c == '/' { '-' } else { c })
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(112)
            .collect::<String>();
        let prefix = if prefix.is_empty() { "worker".to_string() } else { prefix };
        for _ in 0..10_000 {
            let n = self.shared.next_seq.fetch_add(1, Ordering::Relaxed);
            let cand = format!("{prefix}{n}");
            if cand != cfg.self_principal && !active.contains_key(&cand) && !saved.contains_key(&cand)
            {
                return Ok(cand);
            }
        }
        Err("exhausted auto-generated child agent names".into())
    }
}

fn reflect_spawn_target_override(
    payload: &mut Value,
    override_val: Option<&Value>,
    orig: Option<&(Option<Value>, Option<Value>)>,
) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    match override_val.and_then(Value::as_str).map(str::trim) {
        Some(new_target) if !new_target.is_empty() => {
            obj.insert("target".into(), Value::String(new_target.to_string()));
            if let Some(scheme) = parse_emit_scheme(new_target) {
                obj.insert("scheme".into(), Value::String(scheme));
            }
        }
        None if override_val.is_none() => {
            if let Some((orig_target, orig_scheme)) = orig {
                if let Some(t) = orig_target {
                    obj.insert("target".into(), t.clone());
                }
                if let Some(s) = orig_scheme {
                    obj.insert("scheme".into(), s.clone());
                }
            }
        }
        _ => {}
    }
}
