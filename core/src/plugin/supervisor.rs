//! LLM-free plugin command resolution, emit validation, host RPC registry, and [`PluginChildHandle`].

use super::super::config::fold_lex_path;
use super::inproc::{lookup_builtin_for_spec, BuiltinEntry, InprocLaunch};
use super::lifecycle::{
    ConfigReloadParams, ConfigReloadResult, EventHandleResult, EventParams, HelloParams,
    HelloReply, ShutdownParams, StateGetParams, StateGetResult, ToolCallParams, ToolCallResult,
};
use super::manifest::PluginSpec;
use super::peer::INPROC_DUPLEX_BUFFER_BYTES;
use super::protocol::{Capability, CapabilitySet, EmitMsg, PluginStoreBridge};
use super::{
    validate_rpc_version, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_STATE_GET, METHOD_TOOLS_CALL,
};
use crate::child::{run_command_pgid, scrub_std_child_env, ChildProcessGroup, CommandRunOutcome};
use crate::emit::EmitRouter;
use crate::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use crate::{lock_or_recover, Event, EventQueue, StateFn};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const ONESHOT_OBS_SEMAPHORE: usize = 8;
pub const PLUGIN_BIN_DIR_ENV: &str = "IMP_PLUGIN_BIN_DIR";
const MAX_PENDING_INBOX: usize = 1024;
const STDERR_TAIL_LINES: usize = 16;
const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const DEFAULT_TERM_GRACE: Duration = Duration::from_millis(1_000);

// ── Command resolution & oneshot runner ───────────────────────────────────────────────────────

/// Resolves a bare plugin executable name (`cmd = ["foo"]`, no path separator) via:
/// `IMP_PLUGIN_BIN_DIR` -> directory of `current_exe()` (and `deps` parent) -> workspace target.
pub fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) = std::env::var_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

fn check_confined_exe<T>(candidate: &Path, spec: &PluginSpec<T>, prog: &str) -> Result<PathBuf, String> {
    let folded = fold_lex_path(candidate, Some(&spec.root_dir))?;
    if !spec.root_dir.as_os_str().is_empty() && folded.exists() {
        if let (Ok(root_c), Ok(exe_c)) =
            (std::fs::canonicalize(&spec.root_dir), std::fs::canonicalize(&folded))
        {
            if !exe_c.starts_with(&root_c) {
                return Err(format!(
                    "plugin '{}': command '{}' escapes root '{}'",
                    spec.name,
                    prog,
                    spec.root_dir.display()
                ));
            }
        }
    }
    Ok(folded)
}

pub fn resolve_command_program<T>(prog: &str, spec: &PluginSpec<T>) -> Result<PathBuf, String> {
    let raw = Path::new(prog);
    if raw.is_absolute() {
        return Ok(raw.to_path_buf());
    }
    if prog.contains('/') || prog.contains('\\') {
        let from_cwd = check_confined_exe(&spec.cwd.join(raw), spec, prog)?;
        if from_cwd.exists() {
            return Ok(from_cwd);
        }
        return check_confined_exe(&spec.root_dir.join(raw), spec, prog);
    }
    let local_cwd = spec.cwd.join(prog);
    if local_cwd.is_file() {
        return Ok(local_cwd);
    }
    let local = spec.root_dir.join(prog);
    if local.is_file() {
        return Ok(local);
    }
    Ok(resolve_bare_plugin_exe(prog).unwrap_or_else(|| PathBuf::from(prog)))
}

pub fn build_plugin_command<T>(
    cmd: &[String],
    spec: &PluginSpec<T>,
    agent_id: &str,
) -> Result<StdCommand, String> {
    let prog = resolve_command_program(&cmd[0], spec)?;
    let mut c = StdCommand::new(&prog);
    c.args(&cmd[1..]);
    if !spec.cwd.as_os_str().is_empty() {
        c.current_dir(&spec.cwd);
    }
    scrub_std_child_env(&mut c, &[]);
    c.envs(&spec.env);
    if !spec.scoped_secrets.is_empty() {
        let dec = spec.setup.as_ref().map(|s| s.declared_env_vars());
        let d = dec.as_deref().unwrap_or(&[]);
        crate::child::inject_scoped_std_child_env(&mut c, d, &spec.scoped_secrets)?;
    }
    c.env("IMP_DIE_WITH_PARENT", "1");
    c.env("IMP_PLUGIN_NAME", &spec.name);
    if !spec.root_dir.as_os_str().is_empty() {
        c.env("IMP_PLUGIN_ROOT", &spec.root_dir);
    }
    c.env("IMP_AGENT_ID", agent_id);
    Ok(c)
}

pub fn oneshot_sem() -> Arc<Semaphore> {
    static ONESHOT_SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    ONESHOT_SEM.get_or_init(|| Arc::new(Semaphore::new(ONESHOT_OBS_SEMAPHORE))).clone()
}

pub async fn run_oneshot_command(
    cmd_parts: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    stdin_bytes: &[u8],
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Result<(i32, String, String), &'static str>, String> {
    let Some((prog, args)) = cmd_parts.split_first() else {
        return Err("oneshot plugin callback command is empty".into());
    };
    let mut c = StdCommand::new(prog);
    c.args(args);
    if !cwd.as_os_str().is_empty() {
        c.current_dir(cwd);
    }
    scrub_std_child_env(&mut c, &[]);
    c.envs(env);
    c.env("IMP_DIE_WITH_PARENT", "1");
    match run_command_pgid(c, Some(stdin_bytes), timeout, cancel).await {
        Ok(CommandRunOutcome::Exited { code, stdout, stderr }) => Ok(Ok((
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ))),
        Ok(CommandRunOutcome::TimedOut) => Ok(Err("timed out")),
        Ok(CommandRunOutcome::Cancelled) => Err("cancelled".into()),
        Err(e) => Err(format!("spawn oneshot '{prog}': {e}")),
    }
}

// ── Emit inbox, namespace checks, & active state slot ─────────────────────────────────────────

#[derive(Default)]
struct EmitInboxState {
    queue: Option<EventQueue>,
    pending: VecDeque<Event>,
    router: Option<Arc<EmitRouter>>,
}

#[derive(Clone, Default)]
pub struct EmitInbox {
    inner: Arc<Mutex<EmitInboxState>>,
    notify: Arc<Notify>,
}

impl EmitInbox {
    pub fn push(&self, ev: Event) {
        let mut g = lock_or_recover(&self.inner);
        if let Some(q) = &g.queue {
            q.push(ev);
        } else {
            if g.pending.len() >= MAX_PENDING_INBOX {
                g.pending.pop_front();
            }
            g.pending.push_back(ev);
            drop(g);
            self.notify.notify_one();
        }
    }

    pub fn notify_handle(&self) -> Arc<Notify> {
        self.notify.clone()
    }

    pub fn set_router(&self, router: Arc<EmitRouter>) {
        lock_or_recover(&self.inner).router = Some(router);
    }

    pub fn attach_with_router(&self, q: EventQueue, router: Arc<EmitRouter>) {
        let mut g = lock_or_recover(&self.inner);
        while let Some(ev) = g.pending.pop_front() {
            q.push(ev);
        }
        g.queue = Some(q);
        g.router = Some(router);
    }

    pub fn emit_router(&self) -> Option<Arc<EmitRouter>> {
        lock_or_recover(&self.inner).router.clone()
    }

    pub fn drain_pending(&self) -> Vec<Event> {
        lock_or_recover(&self.inner).pending.drain(..).collect()
    }
}

pub fn validate_emit_allowed(
    allowed: &CapabilitySet,
    emit_allow: &[String],
    msg: EmitMsg,
) -> Result<Event, String> {
    if !allowed.allows(Capability::EventsEmit) {
        return Err("capability 'events.emit' is not granted".into());
    }
    let ev = msg.into_event()?;
    if !emit_allow.is_empty()
        && !emit_allow.iter().any(|k| {
            k == "*"
                || k == &ev.kind
                || (k.ends_with(".*") && ev.kind.starts_with(&k[..k.len() - 1]))
        })
    {
        return Err(format!("emit event kind '{}' is not in emit_allow", ev.kind));
    }
    Ok(ev)
}

pub fn validate_emit_msg(
    allowed: &CapabilitySet,
    emit_allow: &[String],
    mut msg: EmitMsg,
) -> Result<(Event, Vec<String>), String> {
    let mut targets = Vec::with_capacity(msg.targets.len());
    for raw in std::mem::take(&mut msg.targets) {
        let t = raw.trim();
        if t.is_empty() {
            return Err("emit target must not be empty".into());
        }
        targets.push(t.to_string());
    }
    let ev = validate_emit_allowed(allowed, emit_allow, msg)?;
    if ev.kind == "store.commit.apply" {
        return Err("event 'store.commit.apply' cannot be emitted via host/emit".into());
    }
    Ok((ev, targets))
}

pub async fn dispatch_validated_emit_targets<F>(
    ev: Event,
    targets: &[String],
    emit_router: Option<&Arc<EmitRouter>>,
    push_self: F,
) -> Result<(), String>
where
    F: FnOnce(Event),
{
    if targets.is_empty() {
        push_self(ev);
        return Ok(());
    }
    let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
    match emit_router {
        Some(r) if targets.iter().all(|t| t == "self") && !r.has_live() => {
            push_self(ev);
            Ok(())
        }
        Some(r) => r.emit(ev, Some(&refs), 0, None, None).await.map(|_| ()),
        None if targets.iter().all(|t| t == "self") => {
            push_self(ev);
            Ok(())
        }
        None => Err(format!("emit router unavailable for target(s): {}", targets.join(", "))),
    }
}

pub fn is_own_state_key(plugin_name: &str, key: &str) -> bool {
    key == plugin_name
        || key.strip_prefix(plugin_name).is_some_and(|rest| rest.starts_with('.'))
}

pub fn is_store_graph_query_key(key: &str) -> bool {
    key.starts_with("node:")
        || key == "nodes"
        || key.starts_with("nodes?")
        || key == "edges"
        || key.starts_with("edges?")
        || key == "events"
        || key.starts_with("events?")
}

pub fn validate_state_keys_scoped<'a>(
    plugin_name: &str,
    store_scope: bool,
    keys: impl IntoIterator<Item = &'a String>,
) -> Result<(), String> {
    for key in keys {
        let store_shared = store_scope
            && !is_store_graph_query_key(key)
            && !key.starts_with("state:")
            && key.strip_prefix("swarm.").is_some_and(|rest| !rest.is_empty());
        if !is_own_state_key(plugin_name, key) && !store_shared {
            return Err(format!(
                "plugin '{plugin_name}' attempted to patch foreign plugin_state key '{key}'"
            ));
        }
    }
    Ok(())
}

pub fn validate_state_keys_for_spec<'a, T>(
    spec: &PluginSpec<T>,
    keys: impl IntoIterator<Item = &'a String>,
) -> Result<(), String> {
    let store_scope = spec.is_store_scope();
    for key in keys {
        let store_shared = store_scope
            && !is_store_graph_query_key(key)
            && !key.starts_with("state:")
            && key.strip_prefix("swarm.").is_some_and(|rest| !rest.is_empty());
        let group_declared =
            !is_store_graph_query_key(key) && spec.allows_group_state_key(key, true);
        if !is_own_state_key(&spec.name, key) && !store_shared && !group_declared {
            return Err(format!(
                "plugin '{}' attempted to patch foreign plugin_state key '{key}'",
                spec.name
            ));
        }
    }
    Ok(())
}

type ActiveStateFrame = (u64, Option<StateFn>, bool);

#[derive(Clone, Default)]
pub struct ActiveStateSlot(Arc<Mutex<(u64, Vec<ActiveStateFrame>)>>);

pub struct ActiveStateGuard(Option<(ActiveStateSlot, u64)>);

impl Drop for ActiveStateGuard {
    fn drop(&mut self) {
        if let Some((slot, id)) = self.0.take() {
            lock_or_recover(&slot.0).1.retain(|(eid, _, _)| *eid != id);
        }
    }
}

impl ActiveStateSlot {
    pub fn enter(&self, state: Option<StateFn>, allow_foreign: bool) -> ActiveStateGuard {
        let mut g = lock_or_recover(&self.0);
        let id = g.0;
        g.0 += 1;
        g.1.push((id, state, allow_foreign));
        ActiveStateGuard(Some((self.clone(), id)))
    }

    pub fn current(&self) -> Option<(StateFn, bool)> {
        let g = lock_or_recover(&self.0);
        let (_, f, top_allow) = g.1.last()?;
        let allow = *top_allow && g.1.iter().all(|(_, _, a)| *a);
        Some((f.clone()?, allow))
    }
}

// ── Host RPC registry hook ────────────────────────────────────────────────────────────────────

/// Domain extension hook allowing `host/` (and future plugins) to register domain-specific
/// host-bound RPC handlers (`store/*`, `tools/*`) without coupling `core/`.
pub type HostRpcRegistrar = Arc<dyn Fn(&mut RpcRegistry, &PluginSpec) -> Result<(), String> + Send + Sync>;
pub type HelloMethodsValidator =
    Arc<dyn Fn(&str, &[crate::rpc::MethodSpec]) -> Result<(), String> + Send + Sync>;

const METHOD_STORE_ENSURE_TABLES: &str = "store/ensure_tables";
const METHOD_STORE_TABLE_QUERY: &str = "store/table_query";
const METHOD_STORE_TABLE_GET: &str = "store/table_get";
const METHOD_STORE_TABLE_PUT: &str = "store/table_put";
const METHOD_STORE_TABLE_PATCH: &str = "store/table_patch";
const METHOD_STORE_TABLE_DELETE: &str = "store/table_delete";

/// Host-side bridges wired into a spawned plugin's reverse-RPC registry and `plugin/hello` check.
#[derive(Clone, Default)]
pub struct HostBridges {
    pub store: Option<Arc<dyn PluginStoreBridge>>,
    pub emit_router: Option<Arc<EmitRouter>>,
    pub extra_rpcs: Option<HostRpcRegistrar>,
    pub validate_hello: Option<HelloMethodsValidator>,
}

fn register_store_ensure_tables(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    bridge: Option<Arc<dyn PluginStoreBridge>>,
) -> Result<(), String> {
    let spec_et = spec.clone();
    reg.register_rpc(
        METHOD_STORE_ENSURE_TABLES,
        move |raw: Value| {
            let (spec_et, bridge) = (spec_et.clone(), bridge.clone());
            async move {
                let pname = &spec_et.name;
                if !spec_et.allowed.allows(Capability::Tables) {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("plugin '{pname}': capability 'tables' denied"),
                    ));
                }
                let req_file = raw
                    .get("file")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut tables: Vec<super::TableDecl> = raw
                    .get("tables")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|e| {
                        RpcError::new(RpcErrorCode::InvalidParams, format!("invalid 'tables': {e}"))
                    })?
                    .unwrap_or_default();
                for t in &mut tables {
                    let Some(manifest_decl) = spec_et.tables.iter().find(|d| d.name == t.name) else {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!("plugin '{pname}': table '{}' is not declared in manifest", t.name),
                        ));
                    };
                    let expected_file = manifest_decl
                        .file
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let t_file = t.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    for f in [req_file, t_file].into_iter().flatten() {
                        if Some(f) != expected_file {
                            return Err(RpcError::new(
                                RpcErrorCode::Forbidden,
                                format!("plugin '{pname}': table '{}' is bound to file {expected_file:?}, not '{f}'", t.name),
                            ));
                        }
                    }
                    t.file = manifest_decl.file.clone();
                }
                let Some(b) = bridge else {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "Store bridge unavailable",
                    ));
                };
                b.ensure_tables(pname, &tables)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                Ok(json!({ "ok": true }))
            }
        },
    )
}

fn register_store_table_ops(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
) -> Result<(), String> {
    for (method, write) in [
        (METHOD_STORE_TABLE_QUERY, false),
        (METHOD_STORE_TABLE_GET, false),
        (METHOD_STORE_TABLE_PUT, true),
        (METHOD_STORE_TABLE_PATCH, true),
        (METHOD_STORE_TABLE_DELETE, true),
    ] {
        let spec_c = spec.clone();
        let bridge_c = store_bridge.clone();
        reg.register_rpc(method, move |params: Value| {
            let (spec_c, bridge_c) = (spec_c.clone(), bridge_c.clone());
            async move {
                if !spec_c.allowed.allows(Capability::Tables) {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("plugin '{}': capability 'tables' denied", spec_c.name),
                    ));
                }
                let table = params
                    .get("table")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "missing 'table'"))?;
                spec_c
                    .check_table_access(table, write)
                    .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                if let Some(raw_f) = params.get("file").filter(|v| !v.is_null()) {
                    let req_f = raw_f
                        .as_str()
                        .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "'file' must be a string"))?
                        .trim();
                    let expected_file = spec_c.declared_table_file(table);
                    if !req_f.is_empty() && Some(req_f) != expected_file {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!(
                                "plugin '{}': table '{table}' is bound to file {:?}, not '{req_f}'",
                                spec_c.name, expected_file
                            ),
                        ));
                    }
                }
                let Some(b) = bridge_c else {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "Store bridge unavailable",
                    ));
                };
                b.call_rpc(&spec_c.name, method, params)
            }
        })?;
    }
    Ok(())
}


fn is_declared_table(spec: &PluginSpec, table: &str) -> bool {
    spec.tables.iter().any(|t| t.name == table)
        || spec.table_access.iter().any(|a| a.name == table)
}

fn is_exact_table_grant(entry: &str) -> bool {
    let t = entry.trim();
    !t.is_empty() && t == entry && !t.contains('*')
}

fn has_exact_cross_plugin_table_grant(spec: &PluginSpec) -> bool {
    spec.tables_allow
        .iter()
        .chain(&spec.read_tables)
        .chain(&spec.write_tables)
        .any(|a| is_exact_table_grant(a) && !is_declared_table(spec, a))
}

fn check_bridge_sibling_file(spec: &PluginSpec, filename: &str) -> Result<(), String> {
    if !spec.allowed.allows(Capability::Tables) {
        return Err(format!(
            "plugin '{}': sibling file '{filename}' requires capability 'tables'",
            spec.name
        ));
    }
    let declared_match = spec
        .tables
        .iter()
        .filter_map(|t| t.file.as_deref())
        .chain(spec.table_access.iter().filter_map(|a| a.file.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|f| f == filename);
    if declared_match || has_exact_cross_plugin_table_grant(spec) {
        Ok(())
    } else {
        Err(format!("plugin '{}': sibling file '{filename}' is not permitted", spec.name))
    }
}

fn check_bridge_table_access(
    spec: &PluginSpec,
    table: &str,
    write: bool,
    req_file: Option<&str>,
) -> Result<(), String> {
    if !spec.allowed.allows(Capability::Tables) {
        return Err(format!("plugin '{}': capability 'tables' denied", spec.name));
    }
    if is_declared_table(spec, table) {
        spec.check_table_access(table, write)?;
        let expected_file = spec.declared_table_file(table);
        if req_file != expected_file {
            return Err(format!(
                "plugin '{}': table '{table}' is bound to file {expected_file:?}, not {req_file:?}",
                spec.name
            ));
        }
        return Ok(());
    }
    // Undeclared cross-plugin tables (for example `[capabilities].{read_tables,write_tables}`
    // granted by the host via `grant_manifest = true` or explicit `[plugins.<name>]` policy)
    // require an exact, non-wildcard table name match.
    let has_exact = |list: &[String]| list.iter().any(|a| is_exact_table_grant(a) && a == table);
    let permitted = if write {
        has_exact(&spec.tables_allow) || has_exact(&spec.write_tables)
    } else {
        has_exact(&spec.tables_allow)
            || has_exact(&spec.read_tables)
            || has_exact(&spec.write_tables)
    };
    if permitted {
        Ok(())
    } else {
        Err(format!("plugin '{}': table '{table}' is not permitted", spec.name))
    }
}

fn check_bridge_declared_table_spec(
    spec: &PluginSpec,
    table_spec: &crate::state::TableSpec,
) -> Result<(), String> {
    let Some(decl) = spec.tables.iter().find(|t| t.name == table_spec.name) else {
        return Ok(());
    };
    if table_spec.primary_key != decl.primary_key {
        return Err(format!(
            "plugin '{}': table '{}' primary_key '{}' does not match declared '{}'",
            spec.name, decl.name, table_spec.primary_key, decl.primary_key
        ));
    }
    if table_spec.versioned != decl.versioned {
        return Err(format!(
            "plugin '{}': table '{}' versioned={} does not match declared {}",
            spec.name, decl.name, table_spec.versioned, decl.versioned
        ));
    }
    if table_spec.columns.len() != decl.columns.len() {
        return Err(format!(
            "plugin '{}': table '{}' column count {} does not match declared {}",
            spec.name,
            decl.name,
            table_spec.columns.len(),
            decl.columns.len()
        ));
    }
    for dc in &decl.columns {
        let expected_ty = crate::state::parse_plugin_col_type(&dc.ty)?;
        let Some(col) = table_spec.columns.iter().find(|c| c.name == dc.name) else {
            return Err(format!(
                "plugin '{}': table '{}' missing declared column '{}'",
                spec.name, decl.name, dc.name
            ));
        };
        if col.ty != expected_ty || col.nullable != dc.nullable {
            return Err(format!(
                "plugin '{}': table '{}' column '{}' does not match declared schema",
                spec.name, decl.name, dc.name
            ));
        }
    }
    Ok(())
}

fn check_bridge_read_scope(spec: &PluginSpec, req: &crate::state::StoreRead) -> Result<(), String> {
    use crate::state::StoreRead;
    let plugin = &spec.name;
    match req {
        StoreRead::TableGet { .. } | StoreRead::TableQuery { .. } => {
            if spec.allowed.allows(Capability::Tables) {
                Ok(())
            } else {
                Err(format!("plugin '{plugin}': capability 'tables' denied"))
            }
        }
        StoreRead::HeadSeq | StoreRead::AfterCursor | StoreRead::SyncMeta => Ok(()),
        StoreRead::Snapshot { reads } => {
            reads.iter().try_for_each(|sub| check_bridge_read_scope(spec, sub))
        }
        StoreRead::Node { .. }
        | StoreRead::Nodes { .. }
        | StoreRead::TagCounts { .. }
        | StoreRead::NodeTagEntries { .. }
        | StoreRead::Edges { .. }
        | StoreRead::EventsSince { .. }
        | StoreRead::EventsQuery { .. } => {
            if spec.allowed.allows(Capability::GraphRead) {
                Ok(())
            } else {
                Err(format!(
                    "plugin '{plugin}': graph and raw event reads require capability 'graph.read'"
                ))
            }
        }
    }
}

fn check_bridge_request_scope(
    spec: &PluginSpec,
    parsed: &crate::state::BridgeStoreRequest,
) -> Result<(), RpcError> {
    use crate::state::{BridgeStoreRequest, CommitOp, Precondition};
    let forbid = |e: String| RpcError::new(RpcErrorCode::Forbidden, e);
    let check_file = |file: Option<&str>| -> Result<(), RpcError> {
        if let Some(f) = file {
            check_bridge_sibling_file(spec, f).map_err(forbid)?;
        }
        Ok(())
    };
    match parsed {
        BridgeStoreRequest::Read(p) => {
            check_file(p.file.as_deref())?;
            check_bridge_read_scope(spec, &p.req).map_err(forbid)
        }
        BridgeStoreRequest::TryReadTable(p) => {
            check_file(p.file.as_deref())?;
            check_bridge_read_scope(spec, &p.req).map_err(forbid)
        }
        BridgeStoreRequest::Commit(p) => {
            check_file(p.file.as_deref())?;
            let require_tables = || {
                if spec.allowed.allows(Capability::Tables) {
                    Ok(())
                } else {
                    Err(forbid(format!("plugin '{}': capability 'tables' denied", spec.name)))
                }
            };
            let require_graph_write = |what: &str| {
                if spec.allowed.allows(Capability::GraphWrite) {
                    Ok(())
                } else {
                    Err(forbid(format!(
                        "plugin '{}': {what} require capability 'graph.write'",
                        spec.name
                    )))
                }
            };
            for pre in &p.preconditions {
                match pre {
                    Precondition::TableVersion { .. } => require_tables()?,
                    Precondition::NodeVersion { .. } | Precondition::EdgeExists { .. } => {
                        require_graph_write("graph preconditions")?;
                    }
                }
            }
            for op in &p.ops {
                match op {
                    CommitOp::TablePut { .. }
                    | CommitOp::TablePatch { .. }
                    | CommitOp::TableDelete { .. } => require_tables()?,
                    CommitOp::EmitEvent { kind, .. } => {
                        if kind.trim() != kind {
                            return Err(forbid(format!(
                                "plugin '{}': emit event kind must not have leading or trailing whitespace",
                                spec.name
                            )));
                        }
                        validate_emit_msg(
                            &spec.allowed,
                            &spec.emit_allow,
                            EmitMsg {
                                kind: kind.clone(),
                                payload: Value::Null,
                                parts: Vec::new(),
                                priority: 0,
                                targets: Vec::new(),
                            },
                        )
                        .map_err(|e| forbid(format!("plugin '{}': {e}", spec.name)))?;
                    }
                    CommitOp::PutNode { .. }
                    | CommitOp::PatchNode { .. }
                    | CommitOp::DeleteNode { .. }
                    | CommitOp::AddTags { .. }
                    | CommitOp::RemoveTags { .. }
                    | CommitOp::PutEdge { .. }
                    | CommitOp::DeleteEdge { .. } => {
                        require_graph_write("graph mutations")?;
                    }
                }
            }
            Ok(())
        }
        BridgeStoreRequest::EnsureTable(p) => {
            check_file(p.file.as_deref())?;
            check_bridge_declared_table_spec(spec, &p.spec).map_err(forbid)
        }
        BridgeStoreRequest::OpenSibling(p) => {
            check_bridge_sibling_file(spec, &p.filename).map_err(forbid)
        }
    }
}

fn register_store_bridge_ops(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
) -> Result<(), String> {
    for method in crate::state::BRIDGE_STORE_METHODS {
        let spec_c = spec.clone();
        let bridge_c = store_bridge.clone();
        reg.register_rpc(method, move |params: Value| {
            let (spec_c, bridge_c) = (spec_c.clone(), bridge_c.clone());
            async move {
                let allows_tables = spec_c.allowed.allows(Capability::Tables);
                let allows_graph_read = method == crate::state::BRIDGE_METHOD_STORE_READ
                    && spec_c.allowed.allows(Capability::GraphRead);
                let allows_graph_write = method == crate::state::BRIDGE_METHOD_STORE_COMMIT
                    && spec_c.allowed.allows(Capability::GraphWrite);
                if !allows_tables && !allows_graph_read && !allows_graph_write {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("plugin '{}': capability 'tables' denied", spec_c.name),
                    ));
                }
                let parsed = crate::state::parse_and_validate_bridge_request(
                    &spec_c.name,
                    method,
                    params.clone(),
                    |table, write, file| check_bridge_table_access(&spec_c, table, write, file),
                )?;
                check_bridge_request_scope(&spec_c, &parsed)?;
                let Some(b) = bridge_c else {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "Store bridge unavailable",
                    ));
                };
                let pname = spec_c.name;
                tokio::task::spawn_blocking(move || b.call_rpc(&pname, method, params))
                    .await
                    .map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            format!("Store bridge task failed: {e}"),
                        )
                    })?
            }
        })?;
    }
    Ok(())
}

/// Constructs the LLM-free host-side [`RpcRegistry`] serving `state/get` and invoking optional
/// `emit_registrar` / `extra_rpcs` hooks.
pub fn build_core_host_registry(
    spec: &PluginSpec,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
    state_slot: ActiveStateSlot,
    extra_rpcs: Option<&HostRpcRegistrar>,
) -> Result<RpcRegistry, String> {
    let mut reg = RpcRegistry::new();
    let spec_sg = spec.clone();
    reg.register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
        let spec_s = spec_sg.clone();
        let state_slot = state_slot.clone();
        let bridge_s = store_bridge.clone();
        async move {
            let pname = spec_s.name.as_str();
            let key = params.key.trim();
            if key.is_empty() {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, "missing 'key'"));
            }
            let node_read_via_bridge = key.starts_with("node:")
                && !key.starts_with("node:state:")
                && spec_s.allowed.allows(Capability::Tables);
            let value = if let Some((state_fn, allow_foreign)) = state_slot.current() {
                if !allow_foreign
                    && !node_read_via_bridge
                    && !is_own_state_key(pname, key)
                    && !spec_s.allows_group_state_key(key, false)
                {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "plugin '{pname}' cannot read foreign state key '{key}' under current state view"
                        ),
                    ));
                }
                state_fn(key.to_string())
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
            } else {
                None
            };
            if value.is_none() && node_read_via_bridge {
                if let Some(b) = bridge_s {
                    let val = b.call_rpc(pname, METHOD_STATE_GET, json!({ "key": key }))?;
                    return Ok(StateGetResult {
                        value: if val.is_null() { None } else { Some(val) },
                    });
                }
            }
            Ok(StateGetResult { value })
        }
    })?;
    if let Some(hook) = extra_rpcs {
        hook(&mut reg, spec)?;
    }
    Ok(reg)
}

/// Registers the default LLM-free `event/emit` notification handler on `reg`.
pub fn register_core_event_emit<T>(
    reg: &mut RpcRegistry,
    spec: &PluginSpec<T>,
    inbox: EmitInbox,
    bridge_emit_router: Option<Arc<EmitRouter>>,
) -> Result<(), String> {
    let (allowed, emit_allow) = (spec.allowed.clone(), spec.emit_allow.clone());
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let (allowed, emit_allow, inbox, emit_router) = (
            allowed.clone(),
            emit_allow.clone(),
            inbox.clone(),
            bridge_emit_router.clone(),
        );
        async move {
            let (ev, targets) = validate_emit_msg(&allowed, &emit_allow, msg)
                .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
            if targets.is_empty() && ev.kind == "io.stdout" {
                if let Some(text) = ev.payload.get("text").and_then(Value::as_str) {
                    let nl = ev.payload.get("newline").and_then(Value::as_bool).unwrap_or(true);
                    if nl {
                        println!("{text}");
                    } else {
                        use std::io::Write;
                        print!("{text}");
                        let _ = std::io::stdout().flush();
                    }
                }
                return Ok(());
            }
            let router = emit_router.or_else(|| inbox.emit_router());
            dispatch_validated_emit_targets(ev, &targets, router.as_ref(), |e| inbox.push(e))
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
        }
    })
}

// ── PluginChildHandle ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
pub struct DeltaCursor {
    pub last_arc_ptr: usize,
    pub last_len: usize,
    pub last_first_hash: u64,
    pub last_tail_hash: u64,
    pub last_sys_hash: Option<u64>,
    pub last_tools_hash: Option<u64>,
    pub last_ps_hashes: BTreeMap<String, u64>,
}

/// Long-lived plugin handle speaking `core::rpc` over either `process_wrap` stdio pipes
/// (external child process) or an in-memory `tokio::io::duplex` stream (registered 1P built-in).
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
    pub delta_cursor: Mutex<DeltaCursor>,
    pub state_slot: ActiveStateSlot,
    supports_config_reload: AtomicBool,
}

fn push_stderr_line(pname: &str, tail: &Mutex<VecDeque<String>>, raw: &str) {
    let t = raw.trim();
    if t.is_empty() {
        return;
    }
    let clean = crate::redact::redact_secrets(t);
    eprintln!("[plugin:{pname}] {clean}");
    let mut g = lock_or_recover(tail);
    if g.len() >= STDERR_TAIL_LINES {
        g.pop_front();
    }
    g.push_back(clean);
}

pub fn prepare_inproc_spec<T: Clone>(spec: &PluginSpec<T>, agent_id: &str) -> PluginSpec<T> {
    let mut launch_spec = spec.clone();
    let env_nonempty = |k: &str| {
        spec.env.get(k).map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_string)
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
    launch_spec.env.entry("IMP_PLUGIN_NAME".into()).or_insert_with(|| spec.name.clone());
    if !spec.root_dir.as_os_str().is_empty() {
        launch_spec
            .env
            .entry("IMP_PLUGIN_ROOT".into())
            .or_insert_with(|| spec.root_dir.to_string_lossy().into_owned());
    }
    launch_spec.env.entry("IMP_AGENT_ID".into()).or_insert_with(|| agent_id.to_string());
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
    pub async fn spawn_with_registry<F>(
        spec: &PluginSpec,
        agent_id: &str,
        build_reg: F,
    ) -> Result<(Arc<Self>, Option<HelloReply>), String>
    where
        F: FnOnce(&PluginSpec, ActiveStateSlot) -> Result<RpcRegistry, String>,
    {
        if let Some(entry) = lookup_builtin_for_spec(spec) {
            return Self::spawn_inproc_with_registry(entry, spec, agent_id, build_reg).await;
        }
        let mut cmd = build_plugin_command(&spec.cmd, spec, agent_id)?;
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut group = tokio::task::spawn_blocking(move || ChildProcessGroup::spawn(cmd, true))
            .await
            .map_err(|e| format!("plugin '{}' spawn task failed: {e}", spec.name))?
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
                    push_stderr_line(&pname, &tail, &line);
                }
            })
        });

        let state_slot = ActiveStateSlot::default();
        let host_reg = build_reg(spec, state_slot.clone())?;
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

    async fn spawn_inproc_with_registry<F>(
        entry: BuiltinEntry,
        spec: &PluginSpec,
        agent_id: &str,
        build_reg: F,
    ) -> Result<(Arc<Self>, Option<HelloReply>), String>
    where
        F: FnOnce(&PluginSpec, ActiveStateSlot) -> Result<RpcRegistry, String>,
    {
        let mut launch_spec = prepare_inproc_spec(spec, agent_id);
        let scoped = std::mem::take(&mut launch_spec.scoped_secrets);
        if !scoped.is_empty() {
            let dec = launch_spec.setup.as_ref().map(|s| s.declared_env_vars());
            crate::child::apply_scoped_secrets(dec.as_deref().unwrap_or(&[]), &scoped, |_, _| {})?;
        }
        let state_slot = ActiveStateSlot::default();
        let host_reg = build_reg(&launch_spec, state_slot.clone())?;
        let (host_io, plugin_io) = tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES);
        let (hr, hw) = tokio::io::split(host_io);
        let (pr, pw) = tokio::io::split(plugin_io);
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let tail = stderr_tail.clone();
        let pname = launch_spec.name.clone();
        let mut spec = launch_spec.clone();
        spec.scoped_secrets = scoped;
        let launch = InprocLaunch { spec, agent_id: agent_id.to_string() };
        let factory = entry.factory;
        let inproc_task = tokio::spawn(async move {
            if let Err(e) = factory(launch, pr, pw).await {
                push_stderr_line(&pname, &tail, &e);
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
        let await_reg = spec.handshake.unwrap_or(static_empty || !spec.groups.is_empty());

        let dyn_reg = if await_reg {
            let timeout = Duration::from_millis(
                spec.handshake_timeout_ms.unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT_MS).max(1),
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
                    let suffix =
                        if tail.is_empty() { String::new() } else { format!(" (stderr: {tail})") };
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

    pub fn for_test_peer(plugin_name: &str, peer: RpcPeer) -> Arc<Self> {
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

    pub fn pid(&self) -> Option<u32> {
        self.pid_val
    }

    pub fn pgid(&self) -> Option<u32> {
        self.pid_val
    }

    pub fn is_inproc(&self) -> bool {
        self.pid_val.is_none()
    }

    pub fn peer(&self) -> &RpcPeer {
        &self.peer
    }

    pub fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    pub fn enter_state(&self, state: Option<StateFn>, allow_foreign: bool) -> ActiveStateGuard {
        self.state_slot.enter(state, allow_foreign)
    }

    pub fn supports_config_reload(&self) -> bool {
        self.supports_config_reload.load(Ordering::Acquire)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.peer.is_closed()
    }

    pub async fn wait_until_exited(&self) {
        if self.is_alive() {
            self.peer.wait_closed().await;
        }
    }

    pub async fn wait_exited(&self, timeout: Duration) -> bool {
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
        lock_or_recover(&self.stderr_tail).iter().cloned().collect::<Vec<_>>().join(" | ")
    }

    pub fn exit_error_summary(&self) -> String {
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

    // ── Generic typed JSON-RPC methods (used by domain plugins & CL-4/CL-5) ───────────────────

    pub async fn request<P, R>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<R, RpcError>
    where
        P: Serialize + Sync,
        R: DeserializeOwned,
    {
        self.peer.call_typed(method, params, Some(timeout), cancel.cloned()).await
    }

    pub async fn request_stream<P, C, R, F>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
        mut on_chunk: F,
    ) -> Result<R, RpcError>
    where
        P: Serialize + Sync,
        C: DeserializeOwned + Send + 'static,
        R: DeserializeOwned,
        F: FnMut(C) + Send,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<C>();
        let call_fut = self.peer.stream_typed::<P, C, R, _>(
            method,
            params,
            Some(timeout),
            cancel.cloned(),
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
        res
    }

    pub async fn call_raw(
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

    pub async fn notify<P: Serialize>(
        &self,
        method: &str,
        params: &P,
        cancel: Option<&CancellationToken>,
    ) {
        if let Ok(v) = serde_json::to_value(params) {
            let fut = self.peer.notify(method, v);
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

    pub fn try_notify<P: Serialize>(&self, method: &str, params: &P) {
        if let Ok(v) = serde_json::to_value(params) {
            let _ = self.peer.try_notify(method, v);
        }
    }

    // ── Core lifecycle / event / tool methods ─────────────────────────────────────────────────

    pub async fn request_config_reload(
        &self,
        params: ConfigReloadParams,
        timeout: Duration,
    ) -> Result<ConfigReloadResult, String> {
        self.request(METHOD_CONFIG_RELOAD, &params, timeout, None)
            .await
            .map_err(|e| format!("plugin '{}' config/reload error: {e}", self.plugin_name))
    }

    pub async fn request_event(
        &self,
        params: EventParams,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<EventHandleResult, String> {
        self.request(METHOD_EVENT_HANDLE, &params, timeout, cancel).await.map_err(|e| {
            if e.error_code() == Some(RpcErrorCode::InvalidParams) {
                e.message
            } else {
                format!("plugin '{}' event/handle: {e}", self.plugin_name)
            }
        })
    }

    pub async fn send_observe(&self, params: EventParams, cancel: Option<&CancellationToken>) {
        self.notify(METHOD_EVENT_OBSERVE, &params, cancel).await;
    }

    pub fn try_observe(&self, params: EventParams) {
        self.try_notify(METHOD_EVENT_OBSERVE, &params);
    }

    pub async fn send_async(&self, params: EventParams, cancel: Option<&CancellationToken>) {
        let _ = self.request_event(params, Duration::from_secs(5), cancel).await;
    }

    pub fn try_send_async(&self, params: EventParams) {
        self.try_observe(params);
    }

    /// Spawns a plugin child (or `inproc://` task) with the full core host reverse-RPC registry
    /// (`state/get`, `event/emit`, `store/*` table bridge, and optional `bridges.extra_rpcs`).
    pub async fn spawn(
        spec: &PluginSpec,
        agent_id: &str,
        inbox: EmitInbox,
        bridges: HostBridges,
    ) -> Result<(Arc<Self>, Option<HelloReply>), String> {
        Self::spawn_with_registry(spec, agent_id, move |launch_spec, state_slot| {
            let mut reg = build_core_host_registry(
                launch_spec,
                bridges.store.clone(),
                state_slot,
                bridges.extra_rpcs.as_ref(),
            )?;
            register_core_event_emit(&mut reg, launch_spec, inbox, bridges.emit_router)?;
            register_store_ensure_tables(&mut reg, launch_spec, bridges.store.clone())?;
            register_store_table_ops(&mut reg, launch_spec, bridges.store.clone())?;
            register_store_bridge_ops(&mut reg, launch_spec, bridges.store)?;
            Ok(reg)
        })
        .await
    }

    pub async fn request_widget_action(
        &self,
        widget_kind: &str,
        action: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<super::WidgetActionResult, super::WidgetActionError> {
        let params = json!({
            "widget_kind": widget_kind,
            "action": action,
            "payload": payload,
        });
        self.request("widget/action", &params, timeout, None)
            .await
            .map_err(|err| match err.error_code() {
                Some(RpcErrorCode::Forbidden) => super::WidgetActionError::Forbidden(err.message),
                Some(RpcErrorCode::NotFound) => super::WidgetActionError::NotFound(err.message),
                Some(RpcErrorCode::InvalidParams | RpcErrorCode::InvalidRequest) => {
                    super::WidgetActionError::BadRequest(err.message)
                }
                _ => super::WidgetActionError::Upstream(err.message),
            })
    }

    pub async fn request_tool_call(
        &self,
        name: &str,
        args: Value,
        turn: u64,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<ToolCallResult, String> {
        let params = ToolCallParams { name: name.to_string(), args, turn };
        self.request(METHOD_TOOLS_CALL, &params, timeout, cancel)
            .await
            .map_err(|e| format!("plugin '{}' tool '{name}': {e}", self.plugin_name))
    }

    pub fn kill_now(&self) {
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

    pub async fn shutdown(&self) {
        self.shutdown_with_timeouts("shutdown", DEFAULT_SHUTDOWN_GRACE, DEFAULT_TERM_GRACE).await;
    }

    pub async fn shutdown_with_timeouts(
        &self,
        reason: &str,
        shutdown_grace: Duration,
        term_grace: Duration,
    ) {
        self.notify(METHOD_PLUGIN_SHUTDOWN, &ShutdownParams { reason: reason.to_string() }, None)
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

#[cfg(test)]
mod store_bridge_acl_tests {
    use super::*;
    use crate::plugin::{
        plugin_spec_from_manifest_toml, LayoutDescriptor, PluginPolicyConfig, TableDecl,
        WidgetDescriptor,
    };
    use crate::state::{
        ColSpec, ColType, CommitOp, EventQuery, Handle, Precondition, SqlVal, StoreRead, TableSpec,
        BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
        BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
    };

    struct EchoBridge(Mutex<Vec<(String, String)>>);

    impl PluginStoreBridge for EchoBridge {
        fn ensure_tables(&self, _plugin: &str, _tables: &[TableDecl]) -> Result<(), String> {
            Ok(())
        }
        fn call_rpc(&self, plugin: &str, method: &str, _params: Value) -> Result<Value, RpcError> {
            lock_or_recover(&self.0).push((plugin.to_string(), method.to_string()));
            Ok(json!({ "ok": true }))
        }
        fn publish_descriptors(
            &self,
            _plugin: &str,
            _widgets: &[WidgetDescriptor],
            _layouts: &[LayoutDescriptor],
        ) -> Result<(), String> {
            Ok(())
        }
    }

    fn make_spec(toml: &str, policy: &PluginPolicyConfig) -> PluginSpec {
        plugin_spec_from_manifest_toml("demo", toml, PathBuf::from("/tmp/demo"), policy).unwrap()
    }

    fn spawn_bridge_pair(spec: &PluginSpec, echo: Arc<EchoBridge>) -> (RpcPeer, RpcPeer) {
        let mut reg = RpcRegistry::new();
        register_store_bridge_ops(&mut reg, spec, Some(echo)).unwrap();
        let (cw, sr) = tokio::io::duplex(16 * 1024);
        let (sw, cr) = tokio::io::duplex(16 * 1024);
        let srv = RpcPeer::spawn(BufReader::new(sr), sw, reg);
        let cli = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        (srv, cli)
    }

    #[tokio::test]
    async fn register_store_bridge_ops_enforces_caps_exact_tables_and_file_bindings() {
        let manifest = r#"
name = "demo"
rpc_version = 1
cmd = ["demo-bin"]

[[tables]]
name = "owned_sib"
file = "sib.db"
primary_key = "id"
versioned = true
[[tables.columns]]
name = "id"
type = "text"
nullable = false
[[tables.columns]]
name = "note"
type = "text"
nullable = true

[capabilities]
allow = ["tables"]
read_tables = ["models", "*"]
write_tables = ["quota_profiles", "owned_sib"]
"#;
        let grant_all = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
        let echo = Arc::new(EchoBridge(Mutex::new(Vec::new())));

        // 1. Without `tables` capability, every bridge call fails closed with Forbidden.
        let no_cap = make_spec(manifest, &PluginPolicyConfig::default());
        let (_srv, cli) = spawn_bridge_pair(&no_cap, echo.clone());
        let err = cli
            .call(BRIDGE_METHOD_STORE_READ, json!({ "req": StoreRead::HeadSeq }), None, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code());
        assert!(lock_or_recover(&echo.0).is_empty());

        // 2. With `grant_manifest = true`: exact undeclared read/write allowed, wildcard `*` does
        //    NOT unlock undeclared tables, declared sibling binding enforced, snapshot checked.
        let granted = make_spec(manifest, &grant_all);
        let (_srv2, cli2) = spawn_bridge_pair(&granted, echo.clone());

        let get = |t: &str| StoreRead::TableGet { table: t.into(), pk: SqlVal::Text("1".into()) };
        for ok_read in [
            get("models"),
            StoreRead::HeadSeq,
            StoreRead::AfterCursor,
            StoreRead::SyncMeta,
            StoreRead::Snapshot { reads: vec![get("models"), StoreRead::HeadSeq] },
        ] {
            assert!(
                cli2.call(BRIDGE_METHOD_STORE_READ, json!({ "req": ok_read }), None, None)
                    .await
                    .is_ok(),
                "expected allowed: {ok_read:?}"
            );
        }
        // Wildcard `*` must not grant undeclared `secrets_tbl`, even nested inside `Snapshot`.
        let snap_err = cli2
            .call(
                BRIDGE_METHOD_STORE_READ,
                json!({ "req": StoreRead::Snapshot { reads: vec![get("models"), get("secrets_tbl")] } }),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(snap_err.code, RpcErrorCode::Forbidden.code());
        // Graph node/edge reads and raw event reads fail closed under `Capability::Tables`.
        let nodes_read = StoreRead::Nodes {
            owner: None,
            tags: vec![],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        };
        for denied_read in [
            StoreRead::Node { id: "pub:1".into() },
            nodes_read.clone(),
            StoreRead::TagCounts { prefix: None },
            StoreRead::NodeTagEntries {
                id: None,
                tag: Some("vis".into()),
                before_ts: None,
                before_id: None,
                limit: None,
            },
            StoreRead::Edges { src: Some("pub:1".into()), dst: None, kind: None },
            StoreRead::EventsSince { since_seq: 0, limit: Some(10) },
            StoreRead::EventsQuery { query: EventQuery::default() },
            StoreRead::Snapshot { reads: vec![get("models"), nodes_read] },
        ] {
            let err = cli2
                .call(BRIDGE_METHOD_STORE_READ, json!({ "req": denied_read }), None, None)
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "read={denied_read:?}: {err:?}");
        }
        // Graph mutations, graph preconditions, and `EmitEvent` without `events.emit` fail closed.
        for denied_op in [
            CommitOp::PutNode {
                id: Some("n1".into()),
                tags: vec![],
                owner: "agent:demo".into(),
                body: json!({}),
            },
            CommitOp::PatchNode { id: "n1".into(), patch: json!({}), actor: "agent:demo".into() },
            CommitOp::DeleteNode { id: "n1".into(), actor: "agent:demo".into() },
            CommitOp::AddTags { id: "n1".into(), tags: vec!["t".into()], actor: "agent:demo".into() },
            CommitOp::RemoveTags {
                id: "n1".into(),
                tags: vec!["t".into()],
                actor: "agent:demo".into(),
            },
            CommitOp::PutEdge {
                actor: "agent:demo".into(),
                src: "n1".into(),
                dst: Handle::Node("n2".into()),
                kind: None,
            },
            CommitOp::DeleteEdge {
                actor: "agent:demo".into(),
                src: "n1".into(),
                dst: Handle::Node("n2".into()),
                kind: None,
            },
            CommitOp::EmitEvent {
                kind: "quota.updated".into(),
                actor: "agent:demo".into(),
                target: "quota".into(),
                payload: json!({}),
            },
        ] {
            let err = cli2
                .call(BRIDGE_METHOD_STORE_COMMIT, json!({ "ops": [denied_op] }), None, None)
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "op={denied_op:?}: {err:?}");
        }
        for denied_pre in [
            Precondition::NodeVersion { id: "n1".into(), expected: 1 },
            Precondition::EdgeExists {
                src: "n1".into(),
                dst: Handle::Node("n2".into()),
                kind: None,
                exists: true,
            },
        ] {
            let err = cli2
                .call(
                    BRIDGE_METHOD_STORE_COMMIT,
                    json!({ "preconditions": [denied_pre], "ops": [] }),
                    None,
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "pre={denied_pre:?}: {err:?}");
        }
        // Read-only `models` cannot be written; `quota_profiles` can be written in sibling file
        // with a `TableVersion` precondition, and cross-plugin grant permits `open_sibling`.
        let ro_err = cli2
            .call(
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::TableDelete {
                        table: "models".into(),
                        pk: SqlVal::Text("1".into()),
                        actor: "agent:demo".into(),
                        silent: false,
                    }]
                }),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(ro_err.code, RpcErrorCode::Forbidden.code());
        assert!(cli2
            .call(
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "file": "telemetry.db",
                    "preconditions": [Precondition::TableVersion {
                        table: "quota_profiles".into(),
                        pk: SqlVal::Text("1".into()),
                        expected: 1,
                    }],
                    "ops": [CommitOp::TableDelete {
                        table: "quota_profiles".into(),
                        pk: SqlVal::Text("1".into()),
                        actor: "agent:demo".into(),
                        silent: false,
                    }]
                }),
                None,
                None,
            )
            .await
            .is_ok());
        assert!(cli2
            .call(
                BRIDGE_METHOD_STORE_OPEN_SIBLING,
                json!({ "filename": "telemetry.db" }),
                None,
                None,
            )
            .await
            .is_ok());

        // Declared `owned_sib` allows `sib.db` and rejects both `other.db` and omitted `file`.
        assert!(cli2
            .call(
                BRIDGE_METHOD_STORE_READ,
                json!({ "file": "sib.db", "req": get("owned_sib") }),
                None,
                None,
            )
            .await
            .is_ok());
        for bad_read in [
            json!({ "file": "other.db", "req": get("owned_sib") }),
            json!({ "req": get("owned_sib") }),
        ] {
            let err = cli2.call(BRIDGE_METHOD_STORE_READ, bad_read, None, None).await.unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code());
        }

        // `store/ensure_table` on a declared table enforces file binding and schema parity.
        let owned_spec = TableSpec {
            name: "owned_sib".into(),
            primary_key: "id".into(),
            versioned: true,
            columns: vec![
                ColSpec { name: "id".into(), ty: ColType::Text, nullable: false },
                ColSpec { name: "note".into(), ty: ColType::Text, nullable: true },
            ],
            indexes: Vec::new(),
        };
        cli2.call(
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "file": "sib.db", "spec": owned_spec }),
            None,
            None,
        )
        .await
        .unwrap();
        let omitted_ensure = cli2
            .call(BRIDGE_METHOD_STORE_ENSURE_TABLE, json!({ "spec": owned_spec }), None, None)
            .await
            .unwrap_err();
        assert_eq!(omitted_ensure.code, RpcErrorCode::Forbidden.code());
        let mut bad_pk = owned_spec.clone();
        bad_pk.primary_key = "note".into();
        bad_pk.columns[1].nullable = false;
        let mut bad_ver = owned_spec.clone();
        bad_ver.versioned = false;
        let mut bad_ty = owned_spec.clone();
        bad_ty.columns[1].ty = ColType::Int;
        let mut bad_null = owned_spec.clone();
        bad_null.columns[1].nullable = false;
        let mut bad_extra = owned_spec.clone();
        bad_extra.columns.push(ColSpec { name: "extra".into(), ty: ColType::Text, nullable: true });
        for bad_spec in [bad_pk, bad_ver, bad_ty, bad_null, bad_extra] {
            let err = cli2
                .call(
                    BRIDGE_METHOD_STORE_ENSURE_TABLE,
                    json!({ "file": "sib.db", "spec": bad_spec }),
                    None,
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "spec={bad_spec:?}: {err:?}");
        }

        // 3. `EmitEvent` with `events.emit` respects `emit_allow` and blocks `store.commit.apply`;
        //    primary-table-only plugins (even with wildcard `*`) cannot open arbitrary siblings.
        let primary_only_toml = r#"
name = "demo"
rpc_version = 1
cmd = ["demo-bin"]

[[tables]]
name = "owned_primary"
primary_key = "id"
[[tables.columns]]
name = "id"
type = "text"

[capabilities]
allow = ["tables", "events.emit"]
emit_allow = ["quota.updated", "store.commit.apply"]
read_tables = ["*", "owned_primary"]
"#;
        let primary_only = make_spec(primary_only_toml, &grant_all);
        let (_srv3, cli3) = spawn_bridge_pair(&primary_only, echo.clone());
        let emit = |kind: &str| {
            json!({
                "ops": [CommitOp::EmitEvent {
                    kind: kind.into(),
                    actor: "agent:demo".into(),
                    target: "quota".into(),
                    payload: json!({}),
                }]
            })
        };
        assert!(cli3.call(BRIDGE_METHOD_STORE_COMMIT, emit("quota.updated"), None, None).await.is_ok());
        for bad_kind in [
            "plugin.status",
            "models.refresh",
            "store.commit.apply",
            " quota.updated",
            "",
        ] {
            let err = cli3
                .call(BRIDGE_METHOD_STORE_COMMIT, emit(bad_kind), None, None)
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "kind={bad_kind:?}: {err:?}");
        }
        let evil_open = cli3
            .call(BRIDGE_METHOD_STORE_OPEN_SIBLING, json!({ "filename": "evil.db" }), None, None)
            .await
            .unwrap_err();
        assert_eq!(evil_open.code, RpcErrorCode::Forbidden.code());
        let evil_head = cli3
            .call(
                BRIDGE_METHOD_STORE_READ,
                json!({ "file": "evil.db", "req": StoreRead::HeadSeq }),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(evil_head.code, RpcErrorCode::Forbidden.code());

        // 4. A plugin with only a declared sibling table may open that sibling, not `evil.db`.
        let sib_only_toml = r#"
name = "demo"
rpc_version = 1
cmd = ["demo-bin"]

[[tables]]
name = "owned_sib"
file = "sib.db"
primary_key = "id"
[[tables.columns]]
name = "id"
type = "text"

[capabilities]
allow = ["tables"]
"#;
        let sib_only = make_spec(sib_only_toml, &grant_all);
        let (_srv4, cli4) = spawn_bridge_pair(&sib_only, echo.clone());
        assert!(cli4
            .call(BRIDGE_METHOD_STORE_OPEN_SIBLING, json!({ "filename": "sib.db" }), None, None)
            .await
            .is_ok());
        let sib_evil = cli4
            .call(BRIDGE_METHOD_STORE_OPEN_SIBLING, json!({ "filename": "evil.db" }), None, None)
            .await
            .unwrap_err();
        assert_eq!(sib_evil.code, RpcErrorCode::Forbidden.code());

        // 5. `graph.read`-only permits graph/event + metadata reads on `store/read`, rejects
        //    table reads (even when `read_tables` is listed), mixed snapshots, sibling files,
        //    `state:*` nodes/edges, and all other four bridge methods.
        let graph_only_toml = r#"
name = "demo"
rpc_version = 1
cmd = ["demo-bin"]

[capabilities]
allow = ["graph.read"]
read_tables = ["models"]
"#;
        let graph_only = make_spec(graph_only_toml, &grant_all);
        let (_srv5, cli5) = spawn_bridge_pair(&graph_only, echo.clone());
        let graph_reads = [
            StoreRead::HeadSeq,
            StoreRead::AfterCursor,
            StoreRead::SyncMeta,
            StoreRead::Node { id: "store:meta".into() },
            StoreRead::Nodes {
                owner: None,
                tags: vec![],
                any_tags: vec![],
                exclude_tags: vec![],
                order_by: None,
                limit: Some(5),
            },
            StoreRead::TagCounts { prefix: None },
            StoreRead::NodeTagEntries {
                id: None,
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(5),
            },
            StoreRead::Edges { src: Some("pub:1".into()), dst: None, kind: None },
            StoreRead::EventsSince { since_seq: 0, limit: Some(10) },
            StoreRead::EventsQuery { query: EventQuery::default() },
            StoreRead::Snapshot {
                reads: vec![
                    StoreRead::HeadSeq,
                    StoreRead::Node { id: "inbox_decision_1".into() },
                    StoreRead::EventsSince { since_seq: 0, limit: Some(10) },
                ],
            },
        ];
        for ok_read in graph_reads {
            assert!(
                cli5.call(BRIDGE_METHOD_STORE_READ, json!({ "req": ok_read }), None, None)
                    .await
                    .is_ok(),
                "expected graph.read to allow {ok_read:?}"
            );
        }
        for denied_read in [
            get("models"),
            StoreRead::TableQuery {
                table: "models".into(),
                query: crate::state::TableQuery::new(),
            },
            StoreRead::Snapshot {
                reads: vec![StoreRead::Node { id: "store:meta".into() }, get("models")],
            },
            StoreRead::Node { id: "state:secret".into() },
            StoreRead::Edges { src: Some("state:secret".into()), dst: None, kind: None },
        ] {
            let err = cli5
                .call(BRIDGE_METHOD_STORE_READ, json!({ "req": denied_read }), None, None)
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "read={denied_read:?}: {err:?}");
        }
        let graph_sib = cli5
            .call(
                BRIDGE_METHOD_STORE_READ,
                json!({ "file": "sib.db", "req": StoreRead::Node { id: "store:meta".into() } }),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(graph_sib.code, RpcErrorCode::Forbidden.code());
        for (method, params) in [
            (
                crate::state::BRIDGE_METHOD_STORE_TRY_READ_TABLE,
                json!({ "spec": owned_spec, "req": get("owned_sib") }),
            ),
            (BRIDGE_METHOD_STORE_COMMIT, json!({ "ops": [] })),
            (BRIDGE_METHOD_STORE_ENSURE_TABLE, json!({ "spec": owned_spec })),
            (BRIDGE_METHOD_STORE_OPEN_SIBLING, json!({ "filename": "sib.db" })),
        ] {
            let err = cli5.call(method, params, None, None).await.unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "method={method}: {err:?}");
        }

        // 6. `tables` + `graph.read` permits mixed snapshots while keeping graph mutations,
        //    graph preconditions, and ungranted tables strictly forbidden.
        let both_toml = r#"
name = "demo"
rpc_version = 1
cmd = ["demo-bin"]

[capabilities]
allow = ["tables", "graph.read"]
read_tables = ["tool_grants", "store_members"]
"#;
        let both = make_spec(both_toml, &grant_all);
        let (_srv6, cli6) = spawn_bridge_pair(&both, echo.clone());
        assert!(cli6
            .call(
                BRIDGE_METHOD_STORE_READ,
                json!({
                    "req": StoreRead::Snapshot {
                        reads: vec![
                            get("tool_grants"),
                            StoreRead::Node { id: "store:meta".into() },
                            StoreRead::EventsSince { since_seq: 0, limit: Some(10) },
                        ]
                    }
                }),
                None,
                None,
            )
            .await
            .is_ok());
        assert_eq!(
            cli6.call(BRIDGE_METHOD_STORE_READ, json!({ "req": get("models") }), None, None)
                .await
                .unwrap_err()
                .code,
            RpcErrorCode::Forbidden.code()
        );
        assert_eq!(
            cli6.call(
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::PutNode {
                        id: Some("n1".into()),
                        tags: vec![],
                        owner: "agent:demo".into(),
                        body: json!({}),
                    }]
                }),
                None,
                None,
            )
            .await
            .unwrap_err()
            .code,
            RpcErrorCode::Forbidden.code()
        );
        assert_eq!(
            cli6.call(
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "preconditions": [Precondition::NodeVersion { id: "n1".into(), expected: 0 }],
                    "ops": []
                }),
                None,
                None,
            )
            .await
            .unwrap_err()
            .code,
            RpcErrorCode::Forbidden.code()
        );

        // 7. `graph.write`-only allows graph ops/preconditions on `store/commit`, while rejecting
        //    the other 4 bridge methods, all `Table*` ops/preconditions (even with declared/granted
        //    tables), sibling `file`, unallowed `EmitEvent` / `store.commit.apply`, and
        //    `state:*` / `node:state:*` across nodes, edges, preconditions, and events.
        let gw_toml = r#"
name = "demo"
rpc_version = 1
cmd = ["demo-bin"]

[capabilities]
allow = ["graph.write"]
write_tables = ["models"]
"#;
        let gw = make_spec(gw_toml, &grant_all);
        let (_srv7, cli7) = spawn_bridge_pair(&gw, echo.clone());
        assert!(cli7
            .call(
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "preconditions": [
                        Precondition::NodeVersion { id: "n1".into(), expected: 0 },
                        Precondition::EdgeExists {
                            src: "n1".into(),
                            dst: Handle::Node("n2".into()),
                            kind: None,
                            exists: false,
                        },
                    ],
                    "ops": [
                        CommitOp::PutNode {
                            id: Some("n1".into()),
                            tags: vec!["cron_trigger".into()],
                            owner: "agent:plugin.demo".into(),
                            body: json!({}),
                        },
                        CommitOp::PatchNode {
                            id: "n1".into(),
                            patch: json!({ "a": 1 }),
                            actor: "agent:plugin.demo".into(),
                        },
                        CommitOp::AddTags {
                            id: "n1".into(),
                            tags: vec!["t".into()],
                            actor: "agent:plugin.demo".into(),
                        },
                        CommitOp::RemoveTags {
                            id: "n1".into(),
                            tags: vec!["t".into()],
                            actor: "agent:plugin.demo".into(),
                        },
                        CommitOp::PutEdge {
                            src: "n1".into(),
                            dst: Handle::Node("n2".into()),
                            kind: None,
                            actor: "agent:plugin.demo".into(),
                        },
                        CommitOp::DeleteEdge {
                            src: "n1".into(),
                            dst: Handle::Node("n2".into()),
                            kind: None,
                            actor: "agent:plugin.demo".into(),
                        },
                        CommitOp::DeleteNode {
                            id: "n1".into(),
                            actor: "agent:plugin.demo".into(),
                        },
                    ],
                }),
                None,
                None,
            )
            .await
            .is_ok());
        for (method, params) in [
            (BRIDGE_METHOD_STORE_READ, json!({ "req": StoreRead::HeadSeq })),
            (
                BRIDGE_METHOD_STORE_READ,
                json!({ "req": StoreRead::Node { id: "n1".into() } }),
            ),
            (
                crate::state::BRIDGE_METHOD_STORE_TRY_READ_TABLE,
                json!({ "spec": owned_spec, "req": get("owned") }),
            ),
            (BRIDGE_METHOD_STORE_ENSURE_TABLE, json!({ "spec": owned_spec })),
            (BRIDGE_METHOD_STORE_OPEN_SIBLING, json!({ "filename": "sib.db" })),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "file": "sib.db",
                    "ops": [CommitOp::DeleteNode { id: "n1".into(), actor: "agent:plugin.demo".into() }],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "preconditions": [Precondition::TableVersion {
                        table: "models".into(),
                        pk: SqlVal::Text("1".into()),
                        expected: 0,
                    }],
                    "ops": [],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [
                        CommitOp::DeleteNode { id: "n1".into(), actor: "agent:plugin.demo".into() },
                        CommitOp::TableDelete {
                            table: "models".into(),
                            pk: SqlVal::Text("1".into()),
                            actor: "agent:plugin.demo".into(),
                            silent: false,
                        },
                    ],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::EmitEvent {
                        kind: "demo.ok".into(),
                        actor: "agent:plugin.demo".into(),
                        target: "n1".into(),
                        payload: json!({}),
                    }],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::DeleteNode { id: "node:state:s".into(), actor: "agent:plugin.demo".into() }],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "preconditions": [Precondition::NodeVersion { id: "node:state:s".into(), expected: 0 }],
                    "ops": [],
                }),
            ),
        ] {
            let err = cli7.call(method, params, None, None).await.unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "method={method}: {err:?}");
        }

        // 8. `tables` + `graph.write` + `events.emit` permits mixed commits on allowed tables and
        //    allowlisted events, while still blocking `store.commit.apply`, ungranted tables,
        //    graph reads (without `graph.read`), and `state:*`/`node:state:*` event targets.
        let mixed_toml = r#"
name = "demo"
rpc_version = 1
cmd = ["demo-bin"]

[capabilities]
allow = ["tables", "graph.write", "events.emit"]
emit_allow = ["demo.ok", "store.commit.apply"]
write_tables = ["models"]
"#;
        let mixed = make_spec(mixed_toml, &grant_all);
        let (_srv8, cli8) = spawn_bridge_pair(&mixed, echo);
        assert!(cli8
            .call(
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "preconditions": [
                        Precondition::NodeVersion { id: "n1".into(), expected: 0 },
                        Precondition::TableVersion {
                            table: "models".into(),
                            pk: SqlVal::Text("1".into()),
                            expected: 0,
                        },
                    ],
                    "ops": [
                        CommitOp::DeleteNode { id: "n1".into(), actor: "agent:plugin.demo".into() },
                        CommitOp::TableDelete {
                            table: "models".into(),
                            pk: SqlVal::Text("1".into()),
                            actor: "agent:plugin.demo".into(),
                            silent: false,
                        },
                        CommitOp::EmitEvent {
                            kind: "demo.ok".into(),
                            actor: "agent:plugin.demo".into(),
                            target: "n1".into(),
                            payload: json!({}),
                        },
                    ],
                }),
                None,
                None,
            )
            .await
            .is_ok());
        for (method, params) in [
            (
                BRIDGE_METHOD_STORE_READ,
                json!({ "req": StoreRead::Node { id: "n1".into() } }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::TableDelete {
                        table: "other".into(),
                        pk: SqlVal::Text("1".into()),
                        actor: "agent:plugin.demo".into(),
                        silent: false,
                    }],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::EmitEvent {
                        kind: "store.commit.apply".into(),
                        actor: "agent:plugin.demo".into(),
                        target: "n1".into(),
                        payload: json!({}),
                    }],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::EmitEvent {
                        kind: "demo.ok".into(),
                        actor: "agent:plugin.demo".into(),
                        target: "node:state:secret".into(),
                        payload: json!({}),
                    }],
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::EmitEvent {
                        kind: "demo.ok".into(),
                        actor: "agent:plugin.demo".into(),
                        target: "n1".into(),
                        payload: json!({ "id": "state:secret" }),
                    }],
                }),
            ),
        ] {
            let err = cli8.call(method, params, None, None).await.unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "method={method}: {err:?}");
        }
    }
}
