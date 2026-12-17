//! Pure `Func`-backed outbound event routing (`EmitRouter`, `SchemeRouter<F>`, `EmitReceipt`).

use crate::{lock_or_recover, Context, Event, EventQueue, Func, Input, Output, StateFn};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const DEFAULT_MAX_EVENT_DEPTH: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmitStatus {
    Queued,
    Sent,
    Scheduled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmitReceipt {
    pub status: EmitStatus,
    pub target: String,
}

pub struct SchemeRouter<F: ?Sized>(pub Arc<Mutex<BTreeMap<String, Arc<F>>>>);

impl<F: ?Sized> Clone for SchemeRouter<F> {
    fn clone(&self) -> Self { Self(Arc::clone(&self.0)) }
}
impl<F: ?Sized> Default for SchemeRouter<F> {
    fn default() -> Self { Self(Arc::new(Mutex::new(BTreeMap::new()))) }
}
impl<F: ?Sized> SchemeRouter<F> {
    pub fn register(&self, scheme: &str, f: Arc<F>) {
        lock_or_recover(&self.0).insert(scheme.trim().trim_end_matches("://").to_ascii_lowercase(), f);
    }
    pub fn insert(&self, scheme: impl Into<String>, f: Arc<F>) { self.register(&scheme.into(), f); }
    pub fn get(&self, scheme: &str) -> Option<Arc<F>> { lock_or_recover(&self.0).get(&scheme.trim().to_ascii_lowercase()).cloned() }
    pub fn resolve<'a>(&self, target: &'a str) -> (&'a str, Option<Arc<F>>) {
        let scheme = target.split_once("://").map_or(target, |(s, _)| s);
        (scheme, self.get(target).or_else(|| self.get(scheme)))
    }
    pub fn fork_snapshot(&self) -> Self {
        Self(Arc::new(Mutex::new(lock_or_recover(&self.0).clone())))
    }
}

pub(crate) type EmitConfigSnap = (BTreeMap<String, Arc<Func>>, Vec<String>, u32, bool);
enum Target {
    SelfQueue(String),
    Route(String, Arc<Func>),
}

pub struct EmitRouter {
    routes: SchemeRouter<Func>,
    live: Mutex<Option<(EventQueue, CancellationToken)>>,
    default_targets: Mutex<Vec<String>>,
    depth: AtomicU32,
    max_event_depth: AtomicU32,
    explicit_max_depth: AtomicBool,
}

impl Default for EmitRouter {
    fn default() -> Self {
        Self {
            routes: SchemeRouter::default(), live: Mutex::default(), default_targets: Mutex::default(),
            depth: AtomicU32::new(0), max_event_depth: AtomicU32::new(DEFAULT_MAX_EVENT_DEPTH),
            explicit_max_depth: AtomicBool::new(false),
        }
    }
}

impl EmitRouter {
    pub fn set_max_depth(&self, depth: u32) { self.store_max_depth(depth, true); }
    pub(crate) fn sync_max_depth(&self, depth: u32) {
        if !self.explicit_max_depth.load(Ordering::Relaxed) { self.store_max_depth(depth, false); }
    }
    fn store_max_depth(&self, depth: u32, explicit: bool) {
        self.max_event_depth.store(depth, Ordering::Relaxed);
        self.explicit_max_depth.store(explicit, Ordering::Relaxed);
    }
    pub fn max_depth(&self) -> u32 { self.max_event_depth.load(Ordering::Relaxed) }
    pub fn depth(&self) -> u32 { self.depth.load(Ordering::Relaxed) }
    pub fn reset_depth(&self) { self.depth.store(0, Ordering::Relaxed); }
    pub fn set_default_targets(&self, targets: Vec<String>) {
        *lock_or_recover(&self.default_targets) =
            targets.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    }
    pub fn default_targets(&self) -> Vec<String> { lock_or_recover(&self.default_targets).clone() }
    pub fn register(&self, scheme: impl Into<String>, handler: Func) { self.routes.insert(scheme, Arc::new(handler)); }
    pub fn has_scheme(&self, scheme: &str) -> bool { self.routes.get(scheme).is_some() }
    pub(crate) fn snapshot_config(&self) -> EmitConfigSnap {
        (lock_or_recover(&self.routes.0).clone(), self.default_targets(), self.max_depth(), self.explicit_max_depth.load(Ordering::Relaxed))
    }
    pub(crate) fn restore_config(&self, snap: EmitConfigSnap) {
        (*lock_or_recover(&self.routes.0), *lock_or_recover(&self.default_targets)) = (snap.0, snap.1);
        self.store_max_depth(snap.2, snap.3);
    }
    pub fn attach(&self, q: EventQueue, stop: CancellationToken) {
        self.depth.store(0, Ordering::Relaxed);
        *lock_or_recover(&self.live) = Some((q, stop));
    }
    pub fn detach(&self) {
        if let Some((_, stop)) = lock_or_recover(&self.live).take() {
            stop.cancel();
        }
    }
    pub fn has_live(&self) -> bool { lock_or_recover(&self.live).is_some() }
    pub fn fork_routes(&self) -> Self {
        Self {
            routes: self.routes.fork_snapshot(), live: Mutex::new(None),
            default_targets: Mutex::new(self.default_targets()), depth: AtomicU32::new(0),
            max_event_depth: AtomicU32::new(self.max_depth()),
            explicit_max_depth: AtomicBool::new(self.explicit_max_depth.load(Ordering::Relaxed)),
        }
    }
    fn resolve_targets(&self, targets: Option<&[&str]>) -> Result<Vec<Target>, String> {
        let names = match targets {
            Some(ts) if !ts.is_empty() => ts
                .iter()
                .map(|t| (!t.trim().is_empty()).then(|| t.trim().to_string()).ok_or_else(|| "emit target must not be empty".into()))
                .collect::<Result<Vec<_>, String>>()?,
            _ => match self.default_targets() {
                d if d.is_empty() => vec!["self".into()],
                d => d,
            },
        };
        names
            .into_iter()
            .map(|t| {
                if t == "self" {
                    Ok(Target::SelfQueue(t))
                } else {
                    let f = self.routes.resolve(&t).1.ok_or_else(|| format!("no emit handler registered for target '{t}'"))?;
                    Ok(Target::Route(t, f))
                }
            })
            .collect()
    }
    fn reserve_self_depths(&self, count: u32) -> Result<(), String> {
        let (max, mut cur) = (self.max_depth(), self.depth());
        if count == 0 || (max == 0 && !self.explicit_max_depth.load(Ordering::Relaxed)) { return Ok(()); }
        loop {
            let next = cur.saturating_add(count);
            if next > max {
                return Err(format!("self-emit loop guard: depth {next} exceeds max_event_depth ({max})"));
            }
            match self.depth.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return Ok(()),
                Err(actual) => cur = actual,
            }
        }
    }
    fn apply_route_output(&self, out: Output) -> Result<(), String> {
        if !out.state_patch.is_empty() || !out.extensions.is_empty() {
            return Err("emit route handler cannot mutate Context state (use Output.emit)".into());
        }
        if !out.emit.is_empty() {
            let (q, _) = lock_or_recover(&self.live).clone().ok_or("live event emitter unavailable")?;
            for ev in out.emit {
                self.reserve_self_depths(1)?;
                q.push(ev);
            }
        }
        Ok(())
    }
    fn route_input(target: String, ev: &Event, seq: u64, ctx: &Option<Arc<Context>>) -> Input {
        match ctx {
            Some(c) => Input::new(target, ev.clone(), seq).with_ctx(Arc::clone(c)),
            None => Input::new(target, ev.clone(), seq),
        }
    }
    pub async fn emit(
        &self, ev: Event, targets: Option<&[&str]>, seq: u64, state: Option<StateFn>, ctx: Option<Arc<Context>>,
    ) -> Result<Vec<EmitReceipt>, String> {
        if ev.kind.trim().is_empty() {
            return Err("emit event 'kind' must not be empty".into());
        }
        let resolved = self.resolve_targets(targets)?;
        let live_q = if resolved.iter().any(|r| matches!(r, Target::SelfQueue(_))) {
            Some(lock_or_recover(&self.live).clone().ok_or("live event emitter unavailable")?.0)
        } else {
            None
        };
        let mut receipts = Vec::with_capacity(resolved.len());
        for entry in resolved {
            match entry {
                Target::SelfQueue(target) => {
                    self.reserve_self_depths(1)?;
                    live_q.as_ref().expect("live_q").push(ev.clone());
                    receipts.push(EmitReceipt { status: EmitStatus::Queued, target });
                }
                Target::Route(target, func) => {
                    self.apply_route_output(func.invoke(Self::route_input(target.clone(), &ev, seq, &ctx), state.clone()).await?)?;
                    receipts.push(EmitReceipt { status: EmitStatus::Sent, target });
                }
            }
        }
        Ok(receipts)
    }
    pub async fn emit_delayed(
        self: &Arc<Self>, ev: Event, targets: Option<&[&str]>, delay: Duration, seq: u64, state: Option<StateFn>, ctx: Option<Arc<Context>>,
    ) -> Result<Vec<EmitReceipt>, String> {
        if delay.is_zero() {
            return self.emit(ev, targets, seq, state, ctx).await;
        }
        if ev.kind.trim().is_empty() {
            return Err("emit event 'kind' must not be empty".into());
        }
        let resolved = self.resolve_targets(targets)?;
        let (q, stop) = lock_or_recover(&self.live).clone().ok_or("live event emitter unavailable")?;
        self.reserve_self_depths(u32::try_from(resolved.iter().filter(|r| matches!(r, Target::SelfQueue(_))).count()).unwrap_or(u32::MAX))?;
        let receipts = resolved
            .iter()
            .map(|(Target::SelfQueue(t) | Target::Route(t, _))| EmitReceipt { status: EmitStatus::Scheduled, target: t.clone() })
            .collect();
        let this = Arc::clone(self);
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = stop.cancelled() => {}
                _ = tokio::time::sleep(delay) => {
                    for entry in resolved {
                        match entry {
                            Target::SelfQueue(_) => q.push(ev.clone()),
                            Target::Route(target, func) => {
                                let mut inp = Self::route_input(target, &ev, seq, &ctx);
                                inp.cancel = stop.child_token();
                                if let Ok(out) = func.invoke(inp, state.clone()).await {
                                    let _ = this.apply_route_output(out);
                                }
                            }
                        }
                    }
                }
            }
        });
        Ok(receipts)
    }
}

pub(crate) struct EmitAttachGuard(Arc<EmitRouter>);
impl EmitAttachGuard {
    pub(crate) fn new(router: Arc<EmitRouter>, q: EventQueue, stop: CancellationToken) -> Self {
        router.attach(q, stop);
        Self(router)
    }
}
impl Drop for EmitAttachGuard {
    fn drop(&mut self) {
        self.0.detach();
    }
}
