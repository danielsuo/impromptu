//! `impromptu_core`: minimal non-LLM async event kernel (`Context`, `Event`, `Func`, `Source`, `emit`, `Plugin`).

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::task::JoinSet;
pub use tokio_util::sync::CancellationToken;

pub mod agent;
pub mod child;
pub mod config;
pub mod contracts;
pub mod emit;
pub mod kernel;
pub mod pkg;
pub mod plugin;
pub mod protocol;
pub mod redact;
pub mod rpc;
pub mod stack;
pub mod state;
pub mod tool;
pub mod types;
pub mod watch;

pub use contracts::{
    annotate_contract, annotate_contract_with_lifecycle, EntityScope, FuncContract,
    FuncContractExt, PluginContractMeta, PluginGroupKind,
};
pub use {kernel::*, types::*};

/// Returns `Err(msg.into())` when `cond` is `true`, otherwise `Ok(())`.
#[inline]
pub fn err_if(cond: bool, msg: impl Into<String>) -> Result<(), String> {
    if cond { Err(msg.into()) } else { Ok(()) }
}

/// Parses a colon-separated (or JSON array) string into trimmed non-empty strings.
pub fn parse_env_string_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('[') {
        if let Ok(vec) = serde_json::from_str::<Vec<String>>(trimmed) {
            return vec;
        }
    }
    trimmed
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parses a colon-separated (or JSON array) environment variable into trimmed non-empty strings.
pub fn env_string_list(key: &str) -> Option<Vec<String>> {
    std::env::var(key).ok().map(|raw| parse_env_string_list(&raw))
}

pub const IMP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) fn is_zero_i32(v: &i32) -> bool { *v == 0 }
pub(crate) fn put_meta(meta: &mut Value, key: impl Into<String>, val: Value) {
    if !meta.is_object() {
        *meta = Value::Object(serde_json::Map::new());
    }
    meta.as_object_mut().expect("object").insert(key.into(), val);
}

type AnySync = dyn Any + Send + Sync;
pub type ExtMergeFn = Arc<dyn Fn(&AnySync, &AnySync) -> Arc<AnySync> + Send + Sync>;

/// Typed Copy-on-Write extension map keyed by [`TypeId`], attached to [`Context`] and [`Output`].
#[derive(Clone, Default)]
pub struct Extensions(Arc<HashMap<TypeId, Arc<AnySync>>>);

impl Extensions {
    pub fn insert<T: Send + Sync + 'static>(&mut self, val: T) -> Option<Arc<T>> {
        Arc::make_mut(&mut self.0).insert(TypeId::of::<T>(), Arc::new(val)).and_then(|p| p.downcast::<T>().ok())
    }
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.0.get(&TypeId::of::<T>()).and_then(|v| Arc::clone(v).downcast::<T>().ok())
    }
    pub fn remove<T: Send + Sync + 'static>(&mut self) -> Option<Arc<T>> {
        Arc::make_mut(&mut self.0).remove(&TypeId::of::<T>()).and_then(|p| p.downcast::<T>().ok())
    }
    pub fn contains<T: Send + Sync + 'static>(&self) -> bool { self.0.contains_key(&TypeId::of::<T>()) }
    pub fn is_empty(&self) -> bool { self.0.is_empty() }
    pub fn merge_from(&mut self, other: &Extensions, mergers: &HashMap<TypeId, ExtMergeFn>) {
        if other.0.is_empty() {
            return;
        }
        let map = Arc::make_mut(&mut self.0);
        for (&tid, rhs) in other.0.iter() {
            let next = match (map.get(&tid), mergers.get(&tid)) {
                (Some(lhs), Some(m)) => m(lhs.as_ref(), rhs.as_ref()),
                _ => Arc::clone(rhs),
            };
            map.insert(tid, next);
        }
    }
}

impl fmt::Debug for Extensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Extensions").field("len", &self.0.len()).finish()
    }
}

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;
pub type RefFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type StateFn = Arc<dyn Fn(String) -> BoxFut<Result<Option<Value>, String>> + Send + Sync>;
pub type StatePutFn = Arc<dyn Fn(BTreeMap<String, Option<Value>>) -> BoxFut<Result<(), String>> + Send + Sync>;
pub type FuncFn = Arc<dyn Fn(Input, Option<StateFn>) -> BoxFut<Result<Output, String>> + Send + Sync>;
pub type SourceFn = Arc<dyn Fn(EventQueue, CancellationToken) -> BoxFut<()> + Send + Sync>;
pub(crate) type CtxSourceFn = Arc<dyn Fn(&Context, EventQueue, CancellationToken) -> BoxFut<()> + Send + Sync>;

pub async fn state_get(state: &Option<StateFn>, key: &str) -> Result<Option<Value>, String> {
    match state {
        Some(f) => f(key.to_string()).await,
        None => Ok(None),
    }
}

pub async fn state_get_typed<T: DeserializeOwned>(state: &Option<StateFn>, key: &str) -> Result<Option<T>, String> {
    match state_get(state, key).await? {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v).map(Some).map_err(|e| format!("invalid state '{key}': {e}")),
    }
}

pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;
    fn register(&self, ctx: &mut Context) -> Result<(), String>;
}
pub trait RunDriver: Send + Sync {
    fn run<'a>(&'a self, ctx: &'a mut Context, q: &'a EventQueue) -> RefFut<'a, Result<Output, String>>;
}
pub trait ForkHook: Send + Sync {
    fn on_fork(&self, parent: &Context, child: &mut Context);
}

pub fn lock_or_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

type EventQueueInner = (Mutex<(u64, BTreeMap<(std::cmp::Reverse<i32>, u64), Event>)>, Notify);

#[derive(Clone, Default)]
pub struct EventQueue(Arc<EventQueueInner>);

impl EventQueue {
    pub fn push(&self, ev: Event) { self.push_all(std::iter::once(ev)); }
    pub fn push_all(&self, events: impl IntoIterator<Item = Event>) {
        let mut g = lock_or_recover(&self.0 .0);
        let start = g.0;
        for ev in events {
            let id = g.0;
            g.0 += 1;
            g.1.insert((std::cmp::Reverse(ev.priority), id), ev);
        }
        let pushed = g.0 != start;
        drop(g);
        if pushed {
            self.0 .1.notify_waiters();
        }
    }
    pub fn try_pop(&self) -> Option<Event> { self.pop_where(|_| true) }
    pub fn pop_where(&self, pred: impl Fn(&Event) -> bool) -> Option<Event> {
        let mut g = lock_or_recover(&self.0 .0);
        let k = g.1.iter().find(|(_, e)| pred(e)).map(|(k, _)| *k)?;
        g.1.remove(&k)
    }
    pub fn drain_where(&self, pred: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut g = lock_or_recover(&self.0 .0);
        let keys: Vec<_> = g.1.iter().filter(|(_, e)| pred(e)).map(|(k, _)| *k).collect();
        keys.into_iter().filter_map(|k| g.1.remove(&k)).collect()
    }
    pub fn retain(&self, mut pred: impl FnMut(&Event) -> bool) { lock_or_recover(&self.0 .0).1.retain(|_, e| pred(e)); }
    pub fn has_pending(&self, pred: impl Fn(&Event) -> bool) -> bool { lock_or_recover(&self.0 .0).1.values().any(pred) }
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> { self.0 .1.notified() }
}

#[derive(Clone)]
pub struct Func {
    pub name: String,
    pub on: Vec<String>,
    pub priority: i32,
    pub meta: Value,
    pub(crate) run: FuncFn,
}

impl Func {
    pub fn new(name: impl Into<String>, on: impl IntoIterator<Item = impl AsRef<str>>, meta: Value, run: FuncFn) -> Self {
        let on = on.into_iter().map(|s| s.as_ref().trim().to_string()).collect();
        Self { name: name.into(), on, priority: 0, meta, run }
    }
    pub fn on<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        name: impl Into<String>,
        events: impl IntoIterator<Item = impl AsRef<str>>,
        f: impl Fn(Input, Option<StateFn>) -> Fut + Send + Sync + 'static,
    ) -> Self {
        Self::new(name, events, Value::Null, Arc::new(move |i, s| Box::pin(f(i, s))))
    }
    pub fn with_priority(mut self, priority: i32) -> Self { self.priority = priority; self }
    pub fn with_meta(mut self, meta: Value) -> Self { self.meta = meta; self }
    pub fn with_meta_field(mut self, key: impl Into<String>, value: Value) -> Self { put_meta(&mut self.meta, key, value); self }
    pub fn map_output(mut self, f: impl Fn(Output) -> Result<Output, String> + Send + Sync + 'static) -> Self {
        let (inner, f) = (self.run, Arc::new(f));
        self.run = Arc::new(move |inp, st| {
            let (fut, f) = (inner(inp, st), Arc::clone(&f));
            Box::pin(async move { f(fut.await?) })
        });
        self
    }
    pub async fn invoke(&self, input: Input, state: Option<StateFn>) -> Result<Output, String> { (self.run)(input, state).await }
}

pub struct Context {
    pub funcs: Vec<Func>,
    pub(crate) sources: Vec<CtxSourceFn>,
    pub event_queue: Option<EventQueue>,
    pub extensions: Extensions,
    pub deadline: Option<Instant>,
    pub cancel: CancellationToken,
    pub max_event_depth: u32,
    pub seq: u64,
    pub shutting_down: bool,
    pub(crate) kv: Arc<BTreeMap<String, Value>>,
    pub(crate) memory_state: bool,
    pub(crate) state_fn: Option<StateFn>,
    pub(crate) state_put: Option<StatePutFn>,
    installed_plugins: Vec<String>,
    pub(crate) fork_hooks: Vec<Arc<dyn ForkHook>>,
    pub(crate) ext_mergers: Arc<HashMap<TypeId, ExtMergeFn>>,
    pub(crate) emit_router: Arc<emit::EmitRouter>,
    pub(crate) run_scope: Option<(CancellationToken, JoinSet<()>)>,
}

impl Default for Context {
    fn default() -> Self {
        Self {
            funcs: Vec::new(), sources: Vec::new(), event_queue: None, extensions: Extensions::default(),
            deadline: None, cancel: CancellationToken::new(), max_event_depth: emit::DEFAULT_MAX_EVENT_DEPTH,
            seq: 0, shutting_down: false, kv: Arc::default(), memory_state: false, state_fn: None, state_put: None,
            installed_plugins: Vec::new(), fork_hooks: Vec::new(), ext_mergers: Arc::default(),
            emit_router: Arc::default(), run_scope: None,
        }
    }
}

impl Clone for Context {
    fn clone(&self) -> Self {
        Self {
            funcs: self.funcs.clone(), sources: self.sources.clone(), event_queue: None,
            extensions: self.extensions.clone(), deadline: self.deadline, cancel: self.cancel.child_token(),
            max_event_depth: self.max_event_depth, seq: self.seq, shutting_down: self.shutting_down,
            kv: Arc::clone(&self.kv), memory_state: self.memory_state, state_fn: self.state_fn.clone(),
            state_put: self.state_put.clone(), installed_plugins: self.installed_plugins.clone(),
            fork_hooks: self.fork_hooks.clone(), ext_mergers: Arc::clone(&self.ext_mergers),
            emit_router: Arc::clone(&self.emit_router), run_scope: None,
        }
    }
}

impl Context {
    pub fn new() -> Self { Self::default() }
    pub fn with(mut self, f: impl FnOnce(&mut Context)) -> Self { f(&mut self); self }
    pub fn install(&mut self, plugin: &dyn Plugin) -> Result<&mut Self, String> {
        let prior: HashSet<usize> = self.funcs.iter().map(|f| Arc::as_ptr(&f.run) as *const () as usize).collect();
        let snap = (
            self.funcs.clone(), self.sources.len(), self.fork_hooks.len(), self.installed_plugins.len(),
            self.extensions.clone(), self.ext_mergers.clone(), self.kv.clone(), self.memory_state,
            self.state_fn.clone(), self.state_put.clone(), self.deadline, self.max_event_depth,
            self.emit_router.snapshot_config(),
        );
        if let Err(err) = plugin.register(self) {
            (self.funcs, self.extensions, self.ext_mergers, self.kv, self.memory_state) =
                (snap.0, snap.4, snap.5, snap.6, snap.7);
            (self.state_fn, self.state_put, self.deadline, self.max_event_depth) = (snap.8, snap.9, snap.10, snap.11);
            self.sources.truncate(snap.1);
            self.fork_hooks.truncate(snap.2);
            self.installed_plugins.truncate(snap.3);
            self.emit_router.restore_config(snap.12);
            return Err(err);
        }
        let pname = plugin.name().to_string();
        for f in &mut self.funcs {
            if !prior.contains(&(Arc::as_ptr(&f.run) as *const () as usize))
                && f.meta.get("plugin").is_none_or(Value::is_null)
            {
                put_meta(&mut f.meta, "plugin", json!(pname));
            }
        }
        self.installed_plugins.push(pname);
        Ok(self)
    }
    pub fn installed_plugins(&self) -> &[String] { &self.installed_plugins }
    pub fn func(&mut self, func: Func) -> &mut Self {
        self.funcs.push(func);
        self.funcs.sort_by_key(|f| f.priority);
        self
    }
    pub fn on<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        &mut self, name: impl Into<String>, events: impl IntoIterator<Item = impl AsRef<str>>,
        f: impl Fn(Input, Option<StateFn>) -> Fut + Send + Sync + 'static,
    ) -> &mut Self {
        self.func(Func::on(name, events, f))
    }
    pub fn source<Fut: Future<Output = ()> + Send + 'static>(
        &mut self, f: impl Fn(EventQueue, CancellationToken) -> Fut + Send + Sync + 'static,
    ) -> &mut Self {
        let src: SourceFn = Arc::new(move |q, s| Box::pin(f(q, s)));
        self.sources.push(Arc::new(move |_, q, s| src(q, s)));
        self
    }
    pub fn source_with_ctx<Fut: Future<Output = ()> + Send + 'static>(
        &mut self, f: impl Fn(&Context, EventQueue, CancellationToken) -> Fut + Send + Sync + 'static,
    ) -> &mut Self {
        self.sources.push(Arc::new(move |c, q, s| Box::pin(f(c, q, s))));
        self
    }
    pub fn emit_router(&self) -> &Arc<emit::EmitRouter> { &self.emit_router }
    pub fn emit_handler(&mut self, scheme: impl Into<String>, handler: Func) -> &mut Self { self.emit_router.register(scheme, handler); self }
    pub fn on_emit<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        &mut self, scheme: impl Into<String>, f: impl Fn(Input, Option<StateFn>) -> Fut + Send + Sync + 'static,
    ) -> &mut Self {
        let s = scheme.into();
        let name = format!("emit.{s}");
        self.emit_handler(s, Func::on(name, std::iter::empty::<&str>(), f))
    }
    pub async fn emit(&self, ev: Event, targets: Option<&[&str]>) -> Result<Vec<emit::EmitReceipt>, String> {
        self.emit_router.emit(ev, targets, self.seq, self.state_fn(), Some(Arc::new(self.clone()))).await
    }
    pub async fn emit_delayed(&self, ev: Event, targets: Option<&[&str]>, d: Duration) -> Result<Vec<emit::EmitReceipt>, String> {
        self.emit_router.emit_delayed(ev, targets, d, self.seq, self.state_fn(), Some(Arc::new(self.clone()))).await
    }
    pub fn fork(&self) -> Context {
        let mut child = self.clone();
        child.sources.clear(); child.emit_router = Arc::new(self.emit_router.fork_routes());
        self.fork_hooks.iter().for_each(|h| h.on_fork(self, &mut child));
        child
    }
    pub async fn run(&mut self) -> Result<Output, String> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let (q, stop) = (self.event_queue.take().unwrap_or_default(), self.cancel.child_token());
        self.emit_router.sync_max_depth(self.max_event_depth);
        let _guard = emit::EmitAttachGuard::new(self.emit_router.clone(), q.clone(), stop.clone());
        self.shutting_down = false;
        if let Some(driver) = self.run_driver() {
            self.run_scope = Some((stop, JoinSet::new()));
            let res = driver.run(self, &q).await;
            self.run_scope = None;
            self.event_queue = Some(q);
            return res;
        }
        let (rid, mut bg) = (NEXT_ID.fetch_add(1, Ordering::Relaxed), JoinSet::new());
        if let Err((func, reason)) =
            self.dispatch_event(Event::new("app.start", json!({"runtime_id": rid})), 0, &q, &stop).await
        {
            let msg = format!("app.start failed ({func}): {reason}");
            eprintln!("[core] {msg}");
            self.event_queue = Some(q);
            return Err(msg);
        }
        self.spawn_sources(&q, &stop, &mut bg);
        let outcome = self.run_event_loop(&q, &stop, &mut bg).await;
        shutdown_sources(&stop, &mut bg).await;
        let _ = self.dispatch_event(Event::new("app.shutdown", json!({"runtime_id": rid})), self.seq, &q, &CancellationToken::new()).await;
        self.event_queue = Some(q);
        outcome
    }
}

pub fn matches_event_pattern(p: &str, k: &str) -> bool {
    (p == "*" && !k.starts_with("trace."))
        || p == k
        || p.strip_suffix(".*").is_some_and(|x| k.starts_with(x) && k.as_bytes().get(x.len()) == Some(&b'.'))
}
pub fn matches_event(on: &[String], k: &str) -> bool { on.iter().any(|p| matches_event_pattern(p, k)) }
