//! Pure C0-atomic event dispatch, dynamic `StateFn` plumbing, and cancellation/deadline preemption.

use crate::{
    lock_or_recover, matches_event, Context, Event, EventQueue, ExtMergeFn, Extensions, ForkHook,
    Input, Output, RunDriver, StateFn, StatePutFn,
};
use serde_json::{json, Value};
use std::any::TypeId;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq)]
pub enum PreemptReason {
    Interrupt(Value),
    ForceShutdown,
    Cancelled,
    DeadlineExceeded,
}

impl PreemptReason {
    pub fn status_reason(&self) -> &'static str {
        match self {
            Self::Interrupt(_) => "interrupt",
            Self::ForceShutdown => "force_shutdown",
            Self::Cancelled => "cancelled",
            Self::DeadlineExceeded => "deadline_exceeded",
        }
    }
    pub fn is_force_stop(&self) -> bool { !matches!(self, Self::Interrupt(_)) }
    pub fn interrupt_payload(&self) -> Option<&Value> {
        match self {
            Self::Interrupt(v) if !v.is_null() => Some(v),
            _ => None,
        }
    }
    pub fn halt_error(&self) -> Option<&'static str> {
        match self {
            Self::Interrupt(_) => None,
            Self::ForceShutdown => Some("force shutdown"),
            Self::Cancelled => Some("cancelled"),
            Self::DeadlineExceeded => Some("deadline exceeded"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Preempted {
    pub reason: PreemptReason,
    pub mid_turn_event: Option<Box<Event>>,
}
impl Preempted {
    pub fn from_reason(reason: PreemptReason) -> Self { Self { reason, mid_turn_event: None } }
}

#[derive(Debug, Clone)]
pub struct TraceRecord<'a> {
    pub kind: &'a str,
    pub seq: u64,
    pub input: Value,
    pub output: Value,
    pub ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct DispatchOutcome {
    pub value: Value,
    pub extensions: Extensions,
}

/// Optional `trace.callback` payload formatter registered in [`Context::extensions`].
pub type TraceFormatter = Arc<dyn Fn(&Input, &Result<Output, String>, u64) -> Value + Send + Sync>;

pub async fn shutdown_sources(stop: &CancellationToken, bg: &mut JoinSet<()>) {
    let force = stop.is_cancelled();
    stop.cancel();
    if !force && !bg.is_empty() {
        let _ = tokio::time::timeout(Duration::from_millis(250), async {
            while bg.join_next().await.is_some() {}
        })
        .await;
    }
    bg.shutdown().await;
}

pub fn has_pending_event(q: &EventQueue, pred: impl Fn(&Event) -> bool) -> bool { q.has_pending(pred) }

impl Context {
    pub fn on_fork(&mut self, hook: Arc<dyn ForkHook>) -> &mut Self {
        self.fork_hooks.push(hook);
        self
    }
    pub fn register_ext_merger<T: Send + Sync + 'static>(
        &mut self, merge: impl Fn(&T, &T) -> T + Send + Sync + 'static,
    ) -> &mut Self {
        let merger: ExtMergeFn = Arc::new(move |lhs, rhs| {
            Arc::new(merge(lhs.downcast_ref::<T>().expect("lhs"), rhs.downcast_ref::<T>().expect("rhs")))
        });
        Arc::make_mut(&mut self.ext_mergers).insert(TypeId::of::<T>(), merger);
        self
    }
    pub fn enable_memory_state(&mut self) -> &mut Self {
        self.memory_state = true;
        self
    }
    pub fn set_state_io(&mut self, get: StateFn, put: StatePutFn) -> &mut Self {
        (self.state_fn, self.state_put) = (Some(get), Some(put));
        self
    }
    pub fn has_state(&self) -> bool { self.state_fn.is_some() || self.memory_state }
    pub fn has_external_state(&self) -> bool { self.state_fn.is_some() }
    /// Resolve live [`StateFn`]: installed `state_fn`, else a fresh reader over `self.kv` when `memory_state`.
    pub fn state_fn(&self) -> Option<StateFn> {
        if let Some(ref f) = self.state_fn {
            Some(Arc::clone(f))
        } else if self.memory_state {
            let snap = Arc::clone(&self.kv);
            Some(Arc::new(move |key: String| {
                let val = snap.get(&key).cloned();
                Box::pin(async move { Ok(val) })
            }))
        } else {
            None
        }
    }
    pub fn memory_kv(&self) -> &Arc<BTreeMap<String, Value>> { &self.kv }
    pub fn set_memory_kv(&mut self, kv: BTreeMap<String, Value>) -> &mut Self {
        self.kv = Arc::new(kv);
        self
    }
    pub fn memory_put(&mut self, key: impl Into<String>, value: Value) -> &mut Self {
        Arc::make_mut(&mut self.kv).insert(key.into(), value);
        self
    }
    pub async fn apply_state_patch(&mut self, patch: BTreeMap<String, Option<Value>>) -> Result<(), String> {
        if patch.is_empty() {
            return Ok(());
        }
        if let Some(put) = self.state_put.clone() {
            return put(patch).await;
        }
        if !self.memory_state {
            return Err("state_patch requires enable_memory_state() or set_state_io()".into());
        }
        let kv = Arc::make_mut(&mut self.kv);
        for (k, v) in patch {
            match v {
                Some(val) => drop(kv.insert(k, val)),
                None => drop(kv.remove(&k)),
            }
        }
        Ok(())
    }
    pub async fn apply_output(&mut self, o: Output, q: &EventQueue) -> Result<Extensions, String> {
        self.apply_state_patch(o.state_patch).await?;
        self.extensions.merge_from(&o.extensions, &self.ext_mergers);
        q.push_all(o.emit);
        Ok(o.extensions)
    }
    pub fn set_run_driver(&mut self, driver: Arc<dyn RunDriver>) -> &mut Self {
        self.extensions.insert(driver);
        self
    }
    pub fn set_run_driver_opt(&mut self, driver: Option<Arc<dyn RunDriver>>) -> &mut Self {
        match driver {
            Some(d) => drop(self.extensions.insert(d)),
            None => drop(self.extensions.remove::<Arc<dyn RunDriver>>()),
        }
        self
    }
    pub fn run_driver(&self) -> Option<Arc<dyn RunDriver>> {
        self.extensions.get::<Arc<dyn RunDriver>>().map(|d| Arc::clone(&*d))
    }
    pub fn take_run_scope(&mut self) -> Option<(CancellationToken, JoinSet<()>)> { self.run_scope.take() }
    pub fn spawn_sources(&self, q: &EventQueue, stop: &CancellationToken, bg: &mut JoinSet<()>) {
        self.sources.iter().for_each(|s| drop(bg.spawn(s(self, q.clone(), stop.clone()))));
    }
    pub fn snap_with_stop(&self, stop: &CancellationToken) -> Arc<Self> {
        Arc::new(Self { cancel: stop.child_token(), ..self.clone() })
    }
    pub(crate) async fn run_event_loop(&mut self, q: &EventQueue, stop: &CancellationToken, bg: &mut JoinSet<()>) -> Result<Output, String> {
        while !self.shutting_down {
            let ev = match self.await_queue_event(q, stop, Some(bg), |_| true).await {
                Err(r) => {
                    self.shutting_down |= r == PreemptReason::ForceShutdown;
                    return Err(r.halt_error().unwrap_or("preempted").into());
                }
                Ok(None) => {
                    self.shutting_down = true;
                    break;
                }
                Ok(Some(ev)) => ev,
            };
            self.emit_trace_event(q, stop, TraceRecord { kind: "event", seq: self.seq, input: Value::Null, output: json!(&ev), ms: 0 }).await;
            if ev.kind == "shutdown" {
                self.shutting_down = true;
                if ev.payload["force"] == true {
                    return Err("force shutdown".into());
                }
                continue;
            }
            if self.max_event_depth > 0 && ev.meta.get("_depth").and_then(Value::as_u64).is_some_and(|d| d >= self.max_event_depth as u64) {
                return Err(format!("max_event_depth ({}) exceeded on '{}'", self.max_event_depth, ev.kind));
            }
            self.seq = self.seq.saturating_add(1);
            let kind = ev.kind.clone();
            if let Err((func, reason)) = self.dispatch_event(ev, self.seq, q, stop).await {
                let pl = json!({"kind": kind, "func": func, "error": reason, "seq": self.seq});
                let _ = self.dispatch_event(Event::new("trace.func_error", pl), self.seq, q, stop).await;
            }
        }
        Ok(Output::default())
    }
    pub async fn await_queue_event(
        &self, q: &EventQueue, stop: &CancellationToken, mut bg: Option<&mut JoinSet<()>>, pred: impl Fn(&Event) -> bool,
    ) -> Result<Option<Event>, PreemptReason> {
        loop {
            while bg.as_deref_mut().is_some_and(|b| b.try_join_next().is_some()) {}
            if stop.is_cancelled() {
                return Err(PreemptReason::Cancelled);
            }
            if self.deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(PreemptReason::DeadlineExceeded);
            }
            let n = q.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if let Some(ev) = q.pop_where(&pred) {
                return Ok(Some(ev));
            }
            if bg.as_ref().is_some_and(|b| b.is_empty()) {
                return Ok(None);
            }
            tokio::select! {
                biased;
                _ = stop.cancelled() => return Err(PreemptReason::Cancelled),
                _ = async { tokio::time::sleep_until(self.deadline.unwrap().into()).await }, if self.deadline.is_some() => return Err(PreemptReason::DeadlineExceeded),
                _ = &mut n => {},
                Some(_) = async { bg.as_deref_mut().unwrap().join_next().await }, if bg.is_some() => {},
            }
        }
    }
    pub async fn race_preempt<T>(&self, q: &EventQueue, stop: &CancellationToken, fut: impl Future<Output = T>) -> Result<T, Preempted> {
        let u = self.await_queue_event(q, stop, None, |e| e.kind == "interrupt" || (e.kind == "shutdown" && e.payload["force"] == true));
        tokio::select! {
            biased;
            res = u => Err(match res {
                Err(reason) => Preempted::from_reason(reason),
                Ok(Some(ev)) => Preempted {
                    reason: if ev.kind == "interrupt" { PreemptReason::Interrupt(ev.payload.clone()) } else { PreemptReason::ForceShutdown },
                    mid_turn_event: Some(Box::new(ev)),
                },
                Ok(None) => unreachable!(),
            }),
            res = fut => Ok(res),
        }
    }
    pub async fn dispatch_event(&mut self, ev: Event, seq: u64, q: &EventQueue, stop: &CancellationToken) -> Result<DispatchOutcome, (String, String)> {
        self.dispatch_event_with(ev, seq, q, stop, |_, _| {}).await
    }
    /// C0-atomic single-event dispatch: overlay `StateFn`, additive `extensions`, buffered `emit` (write-before-emit).
    pub async fn dispatch_event_with(
        &mut self, mut event: Event, seq: u64, q: &EventQueue, stop: &CancellationToken, mut on_each: impl FnMut(&mut Event, &Output),
    ) -> Result<DispatchOutcome, (String, String)> {
        let is_tr = event.kind.starts_with("trace.");
        let matching: Vec<_> = self.funcs.iter().filter(|f| matches_event(&f.on, &event.kind)).cloned().collect();
        if matching.is_empty() {
            return Ok(DispatchOutcome::default());
        }
        let trace_cb = !is_tr && self.funcs.iter().any(|f| matches_event(&f.on, "trace.callback"));
        let overlay: Arc<Mutex<BTreeMap<String, Option<Value>>>> = Arc::default();
        let active_state: Option<StateFn> = self.state_fn().map(|base| {
            let ov = Arc::clone(&overlay);
            let f: StateFn = Arc::new(move |key: String| {
                if let Some(cached) = lock_or_recover(&ov).get(&key).cloned() {
                    return Box::pin(async move { Ok(cached) });
                }
                let base = Arc::clone(&base);
                Box::pin(async move { base(key).await })
            });
            f
        });
        let (mut merged_ext, mut buffered_emit, mut last_value, mut last_writer) =
            (Extensions::default(), Vec::new(), Value::Null, String::new());
        for f in matching {
            let mut sc = Self { cancel: stop.child_token(), ..self.clone() };
            sc.extensions.merge_from(&merged_ext, &self.ext_mergers);
            if self.state_fn.is_some() {
                sc.state_fn = active_state.clone();
            } else if self.memory_state {
                for (k, v) in lock_or_recover(&overlay).iter() {
                    let kv = Arc::make_mut(&mut sc.kv);
                    match v { Some(val) => drop(kv.insert(k.clone(), val.clone())), None => drop(kv.remove(k)) }
                }
            }
            let (i, t0) = (Input::new(&f.name, event.clone(), seq).with_ctx(Arc::new(sc)), Instant::now());
            let res = f.invoke(i.clone(), active_state.clone()).await;
            if trace_cb {
                let ms = t0.elapsed().as_millis() as u64;
                let tpl = match self.extensions.get::<TraceFormatter>() {
                    Some(fmt) => fmt(&i, &res, ms),
                    None => json!({"input": &i, "output": &res, "ms": ms}),
                };
                let _ = Box::pin(self.dispatch_event(Event::new("trace.callback", tpl), seq, q, stop)).await;
            }
            let o = match res {
                Ok(o) => o,
                Err(_) if is_tr => continue,
                Err(r) => return Err((f.name, r)),
            };
            on_each(&mut event, &o);
            if !o.value.is_null() {
                last_value = o.value;
            }
            if !o.state_patch.is_empty() {
                last_writer = f.name;
                lock_or_recover(&overlay).extend(o.state_patch);
            }
            merged_ext.merge_from(&o.extensions, &self.ext_mergers);
            buffered_emit.extend(o.emit);
        }
        let staged = std::mem::take(&mut *lock_or_recover(&overlay));
        if let Err(err) = self.apply_state_patch(staged).await {
            return if is_tr { Ok(DispatchOutcome::default()) } else { Err((last_writer, err)) };
        }
        self.extensions.merge_from(&merged_ext, &self.ext_mergers);
        let next_d = event.meta.get("_depth").and_then(Value::as_u64).unwrap_or(0) + 1;
        let stamp_d = self.max_event_depth > 0 && self.run_driver().is_none();
        q.push_all(buffered_emit.into_iter().map(|mut e| {
            if stamp_d { crate::put_meta(&mut e.meta, "_depth", json!(next_d)); }
            e
        }));
        Ok(DispatchOutcome { value: last_value, extensions: merged_ext })
    }
    pub async fn emit_trace_event(&mut self, q: &EventQueue, stop: &CancellationToken, rec: TraceRecord<'_>) {
        let pl = json!({"input": rec.input, "output": rec.output, "ms": rec.ms});
        let _ = self.dispatch_event(Event::new(format!("trace.{}", rec.kind), pl), rec.seq, q, stop).await;
    }
}
