//! Dynamic `pulse.collect.<source>` discovery, isolated concurrent polling,
//! and runtime coordination over [`StateBackend`].

use crate::contract::{
    CollectRequest, CollectResponse, PulseCheckReq, PulseConfig, PulseDismissReq, PulseDismissResp,
    PulseReport, PulseRunReq, PulseSignal, PulseSourcesReq, PulseSourcesResp, SignalResult,
    SourceBinding, SourceId, SourceInfo, SourceState, SourceStatus, ValidatedCollect,
    COLLECT_PREFIX, EVENT_PULSE_COLLECTED,
};
use crate::state::{
    apply_dismiss, apply_run, apply_signal, PulledSource, RunApplyInput, StateBackend,
};
use impromptu_core::{err_if, Context, Event, Func, Input, Output};
use impromptu_turn::{DoorClass, FuncToolExt};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::{Id as TaskId, JoinSet};

/// Clock returning current Unix epoch milliseconds.
pub type PulseClock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Pull contributor discovered dynamically from [`Context::funcs`].
#[derive(Clone)]
pub struct DiscoveredSource {
    pub source: SourceId,
    pub binding: SourceBinding,
    pub func: Func,
    pub plugin: Option<String>,
    pub error: Option<String>,
}

fn exact_source_suffix(raw: &str) -> Option<SourceId> {
    let suffix = raw.strip_prefix(COLLECT_PREFIX)?;
    let parsed = SourceId::parse(suffix).ok()?;
    (parsed.as_str() == suffix).then_some(parsed)
}

fn resolve_plugin_label(func: &Func) -> Option<String> {
    let meta_plugin = func
        .meta
        .get("plugin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(oop_name) = func.name.strip_prefix("oop.").filter(|s| !s.is_empty()) {
        if meta_plugin.is_none() || meta_plugin == Some("exec_plugins") {
            return Some(oop_name.to_string());
        }
    }
    meta_plugin.map(str::to_string)
}

fn match_func_sources(func: &Func) -> Vec<(SourceId, SourceBinding)> {
    let mut matched = BTreeMap::new();
    if let Some(src) = exact_source_suffix(&func.name) {
        let binding = if func.is_tool() {
            SourceBinding::Tool
        } else {
            SourceBinding::Func
        };
        matched.insert(src, binding);
    }
    for pat in &func.on {
        if let Some(src) = exact_source_suffix(pat) {
            matched.entry(src).or_insert(SourceBinding::Callback);
        }
    }
    matched.into_iter().collect()
}

/// Dynamically discovers all `pulse.collect.<source>` contributors currently
/// registered on `ctx`, sorted by [`SourceId`].
///
/// Duplicate registrations claiming the same `<source>` and tool contributors
/// whose `DoorClass` is not `read` are retained with `error = Some(...)` so
/// they fail closed in isolation without breaking sibling sources.
pub fn discover_sources(ctx: &Context) -> Vec<DiscoveredSource> {
    let mut by_source: BTreeMap<SourceId, DiscoveredSource> = BTreeMap::new();
    for func in &ctx.funcs {
        for (source, binding) in match_func_sources(func) {
            if let Some(existing) = by_source.get_mut(&source) {
                if existing.error.is_none() {
                    existing.error = Some(format!(
                        "duplicate pulse contributor for source '{source}': '{}' and '{}'",
                        existing.func.name, func.name
                    ));
                }
                continue;
            }
            let error =
                (binding == SourceBinding::Tool && func.door() != DoorClass::Read).then(|| {
                    format!(
                        "pulse contributor tool '{}' must declare door = \"read\" (got \"{}\")",
                        func.name,
                        func.door().as_str()
                    )
                });
            by_source.insert(
                source.clone(),
                DiscoveredSource {
                    source,
                    binding,
                    plugin: resolve_plugin_label(func),
                    func: func.clone(),
                    error,
                },
            );
        }
    }
    by_source.into_values().collect()
}

fn parse_collect_output(
    source: &SourceId,
    out: Output,
    now_ms: u64,
) -> Result<ValidatedCollect, String> {
    let collected_events: Vec<&Event> = out
        .emit
        .iter()
        .filter(|e| e.kind == EVENT_PULSE_COLLECTED)
        .collect();

    err_if(
        !out.value.is_null() && !collected_events.is_empty(),
        format!(
            "contributor '{source}' returned both Output.value and '{EVENT_PULSE_COLLECTED}' event"
        ),
    )?;

    let raw: CollectResponse = if !out.value.is_null() {
        match out.value {
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    CollectResponse::default()
                } else {
                    serde_json::from_str(trimmed).map_err(|e| {
                        format!("contributor '{source}' returned invalid JSON response: {e}")
                    })?
                }
            }
            Value::Object(_) => serde_json::from_value(out.value).map_err(|e| {
                format!("contributor '{source}' returned invalid CollectResponse: {e}")
            })?,
            _ => {
                return Err(format!(
                    "contributor '{source}' must return a JSON object CollectResponse"
                ));
            }
        }
    } else {
        match collected_events.as_slice() {
            [] => CollectResponse::default(),
            [ev] => {
                err_if(
                    !ev.payload.is_object(),
                    format!(
                        "contributor '{source}' '{EVENT_PULSE_COLLECTED}' payload must be a JSON object"
                    ),
                )?;
                serde_json::from_value(ev.payload.clone()).map_err(|e| {
                    format!(
                        "contributor '{source}' emitted invalid '{EVENT_PULSE_COLLECTED}' payload: {e}"
                    )
                })?
            }
            _ => {
                return Err(format!(
                    "contributor '{source}' emitted multiple '{EVENT_PULSE_COLLECTED}' events"
                ));
            }
        }
    };

    raw.validate(source, now_ms)
}

async fn poll_one(
    disc: DiscoveredSource,
    req: CollectRequest,
    parent_ctx: Context,
    timeout: Duration,
    now_ms: u64,
) -> PulledSource {
    let source = disc.source.clone();
    if let Some(err) = disc.error {
        return PulledSource {
            source,
            duration_ms: 0,
            result: Err((SourceStatus::Error, err)),
        };
    }

    let payload = match serde_json::to_value(&req) {
        Ok(v) => v,
        Err(e) => {
            return PulledSource {
                source,
                duration_ms: 0,
                result: Err((
                    SourceStatus::Error,
                    format!("failed to serialize CollectRequest: {e}"),
                )),
            };
        }
    };

    let event_kind = match disc.binding {
        SourceBinding::Tool => "tool.invoke".to_string(),
        SourceBinding::Func | SourceBinding::Callback => source.collect_topic(),
    };
    let child_stop = parent_ctx.cancel.child_token();
    let child_ctx = parent_ctx.snap_with_stop(&child_stop);
    let state_fn = parent_ctx.state_fn();
    let input = Input::new(
        &disc.func.name,
        Event::new(event_kind, payload),
        parent_ctx.seq,
    )
    .with_ctx(child_ctx);

    let started = Instant::now();
    let invoked = tokio::time::timeout(timeout, disc.func.invoke(input, state_fn)).await;
    let duration_ms = started.elapsed().as_millis() as u64;

    let result = match invoked {
        Err(_) => {
            child_stop.cancel();
            Err((
                SourceStatus::Timeout,
                format!(
                    "contributor '{source}' timed out after {}ms",
                    timeout.as_millis()
                ),
            ))
        }
        Ok(Err(err)) => Err((SourceStatus::Error, err)),
        Ok(Ok(out)) => {
            parse_collect_output(&source, out, now_ms).map_err(|err| (SourceStatus::Error, err))
        }
    };

    PulledSource {
        source,
        duration_ms,
        result,
    }
}

pub(crate) struct PulseEngine {
    pub(crate) config: PulseConfig,
    backend: StateBackend,
    clock: PulseClock,
    /// Serializes committing runs so overlapping ticks never double-poll the
    /// same cursor, while leaving push signals, dismissals, and dry-runs free.
    run_lock: AsyncMutex<()>,
}

impl PulseEngine {
    pub(crate) fn new(config: PulseConfig, backend: StateBackend, clock: PulseClock) -> Self {
        Self {
            config,
            backend,
            clock,
            run_lock: AsyncMutex::new(()),
        }
    }

    pub(crate) fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    pub(crate) fn is_persistent(&self) -> bool {
        self.backend.is_persistent()
    }

    pub(crate) fn sources(
        &self,
        ctx: &Context,
        req: PulseSourcesReq,
    ) -> Result<PulseSourcesResp, String> {
        let now_ms = self.now_ms();
        let state = self.backend.load()?;
        let discovered: BTreeMap<SourceId, DiscoveredSource> = discover_sources(ctx)
            .into_iter()
            .map(|d| (d.source.clone(), d))
            .collect();

        let mut pending_by_source: BTreeMap<SourceId, usize> = BTreeMap::new();
        for item in &state.pending {
            *pending_by_source.entry(item.source.clone()).or_default() += 1;
        }
        let mut supp_by_source: BTreeMap<SourceId, usize> = BTreeMap::new();
        let mut suppression_total = 0usize;
        for supp in state.suppressions.values() {
            if supp.is_active(now_ms) {
                *supp_by_source.entry(supp.source.clone()).or_default() += 1;
                suppression_total += 1;
            }
        }

        let mut ids: BTreeSet<SourceId> = discovered.keys().cloned().collect();
        if req.include_inactive {
            ids.extend(state.sources.keys().cloned());
            ids.extend(pending_by_source.keys().cloned());
            ids.extend(supp_by_source.keys().cloned());
        }

        let sources = ids
            .into_iter()
            .map(|source| {
                let disc = discovered.get(&source);
                let health = state
                    .sources
                    .get(&source)
                    .cloned()
                    .unwrap_or_else(SourceState::default);
                SourceInfo {
                    enabled: self.config.allows_source(&source),
                    discovered: disc.is_some(),
                    binding: disc.map(|d| d.binding),
                    func_name: disc.map(|d| d.func.name.clone()),
                    plugin: disc.and_then(|d| d.plugin.clone()),
                    discovery_error: disc.and_then(|d| d.error.clone()),
                    pending_count: pending_by_source.get(&source).copied().unwrap_or(0),
                    suppression_count: supp_by_source.get(&source).copied().unwrap_or(0),
                    health,
                    source,
                }
            })
            .collect();

        Ok(PulseSourcesResp {
            checked_at_ms: now_ms,
            cadence_enabled: self.config.enabled,
            interval_ms: self.config.interval_ms,
            min_tier: self.config.min_tier,
            persistent: self.is_persistent(),
            pending_total: state.pending.len(),
            suppression_total,
            sources,
        })
    }

    pub(crate) async fn check(
        &self,
        ctx: &Context,
        req: PulseCheckReq,
    ) -> Result<PulseReport, String> {
        let (report, _) = self
            .run(
                ctx,
                PulseRunReq {
                    sources: req.sources,
                    min_tier: req.min_tier,
                    dry_run: true,
                },
            )
            .await?;
        Ok(report)
    }

    pub(crate) async fn run(
        &self,
        ctx: &Context,
        req: PulseRunReq,
    ) -> Result<(PulseReport, Vec<Event>), String> {
        let _guard = if req.dry_run {
            None
        } else {
            Some(self.run_lock.lock().await)
        };

        let now_ms = self.now_ms();
        let min_tier = req.min_tier.unwrap_or(self.config.min_tier);
        let source_filter: Option<BTreeSet<SourceId>> =
            req.sources.map(|list| list.into_iter().collect());

        let snapshot = self.backend.load()?;
        let targets: Vec<DiscoveredSource> = discover_sources(ctx)
            .into_iter()
            .filter(|d| {
                self.config.allows_source(&d.source)
                    && source_filter
                        .as_ref()
                        .is_none_or(|set| set.contains(&d.source))
            })
            .collect();

        let timeout = Duration::from_millis(self.config.source_timeout_ms);
        let mut set = JoinSet::new();
        let mut task_sources: HashMap<TaskId, SourceId> = HashMap::new();
        for disc in targets {
            let prior = snapshot.sources.get(&disc.source);
            let collect_req = CollectRequest {
                since_ms: prior.and_then(|s| s.since_ms),
                cursor: prior.and_then(|s| s.cursor.clone()),
                config: self.config.config_for(&disc.source),
            };
            let parent_ctx = ctx.clone();
            let source = disc.source.clone();
            let abort = set.spawn(poll_one(disc, collect_req, parent_ctx, timeout, now_ms));
            task_sources.insert(abort.id(), source);
        }

        let mut pulled_map: BTreeMap<SourceId, PulledSource> = BTreeMap::new();
        while let Some(joined) = set.join_next_with_id().await {
            match joined {
                Ok((id, res)) => {
                    task_sources.remove(&id);
                    pulled_map.insert(res.source.clone(), res);
                }
                Err(err) => {
                    if let Some(source) = task_sources.remove(&err.id()) {
                        pulled_map.insert(
                            source.clone(),
                            PulledSource {
                                source: source.clone(),
                                duration_ms: 0,
                                result: Err((
                                    SourceStatus::Error,
                                    format!("contributor '{source}' panicked or aborted: {err}"),
                                )),
                            },
                        );
                    }
                }
            }
        }
        let pulled: Vec<PulledSource> = pulled_map.into_values().collect();

        if req.dry_run {
            let mut preview = snapshot;
            return Ok(apply_run(
                &mut preview,
                RunApplyInput {
                    now_ms,
                    dry_run: true,
                    config: &self.config,
                    min_tier,
                    source_filter: source_filter.as_ref(),
                    pulled: &pulled,
                },
            ));
        }

        self.backend
            .mutate(|state| {
                apply_run(
                    state,
                    RunApplyInput {
                        now_ms,
                        dry_run: false,
                        config: &self.config,
                        min_tier,
                        source_filter: source_filter.as_ref(),
                        pulled: &pulled,
                    },
                )
            })
            .await
    }

    pub(crate) async fn ingest_signal(
        &self,
        signal: PulseSignal,
    ) -> Result<(SignalResult, Option<Event>), String> {
        let now_ms = self.now_ms();
        let item = signal.into_item(now_ms)?;
        self.backend
            .mutate(|state| apply_signal(state, &self.config, item.clone(), now_ms))
            .await
    }

    pub(crate) async fn dismiss(&self, req: PulseDismissReq) -> Result<PulseDismissResp, String> {
        let now_ms = self.now_ms();
        let (source, dedup_key, action) = req.into_action(now_ms)?;
        self.backend
            .mutate(|state| {
                apply_dismiss(
                    state,
                    source.clone(),
                    dedup_key.clone(),
                    action.clone(),
                    now_ms,
                )
            })
            .await
    }
}
