//! Standalone, zero-LLM `Pulse` plugin (`impromptu_pulse`) with Vim-style
//! optional inter-plugin pull (`pulse.collect.<source>`) and push
//! (`pulse.signal`) hooks.
//!
//! Neither [`Pulse`] nor contributor plugins depend on each other at compile
//! time or load order. See `plugins/pulse/README.md` for the wire protocol.

pub mod contract;
mod engine;
pub mod state;

pub use contract::{
    storage_key, CollectRequest, CollectResponse, CollectedItem, DedupKey, DismissAction,
    PulseBatchPayload, PulseCheckReq, PulseConfig, PulseCounts, PulseDismissReq, PulseDismissResp,
    PulseItem, PulseReport, PulseRunReq, PulseSignal, PulseSourcesReq, PulseSourcesResp, PulseTier,
    SignalOutcome, SignalResult, SourceBinding, SourceId, SourceInfo, SourceRunOutcome,
    SourceState, SourceStatus, Suppression, ValidatedCollect, COLLECT_PREFIX, DEFAULT_INTERVAL_MS,
    DEFAULT_SOURCE_TIMEOUT_MS, DEFAULT_STATE_NODE_ID, EVENT_PULSE_COLLECTED, EVENT_PULSE_DIGEST,
    EVENT_PULSE_SIGNAL, EVENT_PULSE_TICK, EVENT_PULSE_URGENT, MAX_CURSOR_LEN, MAX_DEDUP_KEY_LEN,
    MAX_INTERVAL_MS, MAX_ITEMS_PER_SOURCE, MAX_PENDING_ITEMS, MAX_REASON_CHARS, MAX_SEEN_ITEMS,
    MAX_SOURCE_ID_LEN, MAX_SOURCE_TIMEOUT_MS, MAX_SUMMARY_CHARS, MAX_TITLE_CHARS, MAX_URL_LEN,
    PLUGIN_NAME, STATE_NODE_TAG, STATE_SCHEMA_VERSION, TOOL_PULSE_CHECK, TOOL_PULSE_DISMISS,
    TOOL_PULSE_RUN, TOOL_PULSE_SOURCES, URGENT_EVENT_PRIORITY,
};
pub use engine::{discover_sources, DiscoveredSource, PulseClock};
pub use state::{PulseState, SeenEntry};

use crate::engine::PulseEngine;
use crate::state::StateBackend;
use impromptu_core::{
    annotate_contract_with_lifecycle, err_if, Context, Event, Func, Input, Output, Plugin,
};
use impromptu_store::{epoch_now_ms, Caller, Store};
use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn default_clock() -> PulseClock {
    Arc::new(|| u64::try_from(epoch_now_ms()).unwrap_or(0))
}

fn default_caller() -> Caller {
    Caller::agent(PLUGIN_NAME).expect("pulse is a valid agent principal")
}

fn json_output<T: Serialize>(value: &T, emit: Vec<Event>) -> Result<Output, String> {
    let text = serde_json::to_string(value).map_err(|e| format!("serialize pulse output: {e}"))?;
    let mut out = Output::text(text);
    out.emit = emit;
    Ok(out)
}

fn require_ctx<'a>(inp: &'a Input, who: &str) -> Result<&'a Context, String> {
    inp.ctx()
        .ok_or_else(|| format!("{who} requires an attached Context"))
}

/// Composable signal-aggregation [`Plugin`] supporting optional pull
/// (`pulse.collect.<source>`) and push (`pulse.signal`) contributors.
#[derive(Clone)]
pub struct Pulse {
    config: PulseConfig,
    store: Option<Arc<Store>>,
    caller: Caller,
    clock: PulseClock,
    engine: Arc<PulseEngine>,
}

impl Default for Pulse {
    fn default() -> Self {
        Self::new(PulseConfig::default()).expect("default PulseConfig is valid")
    }
}

impl Pulse {
    /// Creates an in-memory [`Pulse`] plugin after validating `config`.
    pub fn new(config: PulseConfig) -> Result<Self, String> {
        config.validate()?;
        let caller = default_caller();
        let clock = default_clock();
        let engine = Arc::new(PulseEngine::new(
            config.clone(),
            StateBackend::memory(),
            Arc::clone(&clock),
        ));
        Ok(Self {
            config,
            store: None,
            caller,
            clock,
            engine,
        })
    }

    /// Attaches an optional [`Store`] for CAS-guarded persistence of cursors,
    /// source health, pending digest signals, seen markers, and suppressions.
    pub fn with_store(mut self, store: Arc<Store>) -> Self {
        self.store = Some(store);
        self.rebuild_engine();
        self
    }

    /// Overrides the [`Caller`] principal used for `Store` commits (defaults to
    /// `agent:pulse`).
    pub fn with_caller(mut self, caller: Caller) -> Self {
        self.caller = caller;
        self.rebuild_engine();
        self
    }

    /// Overrides the epoch-millisecond clock (useful for deterministic tests).
    pub fn with_clock(mut self, clock: PulseClock) -> Self {
        self.clock = clock;
        self.rebuild_engine();
        self
    }

    fn rebuild_engine(&mut self) {
        let backend = match &self.store {
            Some(store) => StateBackend::store(
                Arc::clone(store),
                self.config.state_node_id.clone(),
                self.caller.clone(),
            ),
            None => StateBackend::memory(),
        };
        self.engine = Arc::new(PulseEngine::new(
            self.config.clone(),
            backend,
            Arc::clone(&self.clock),
        ));
    }

    pub fn config(&self) -> &PulseConfig {
        &self.config
    }

    pub fn is_persistent(&self) -> bool {
        self.engine.is_persistent()
    }

    pub fn sources(&self, ctx: &Context, req: PulseSourcesReq) -> Result<PulseSourcesResp, String> {
        self.engine.sources(ctx, req)
    }

    pub async fn check(&self, ctx: &Context, req: PulseCheckReq) -> Result<PulseReport, String> {
        self.engine.check(ctx, req).await
    }

    pub async fn run(
        &self,
        ctx: &Context,
        req: PulseRunReq,
    ) -> Result<(PulseReport, Vec<Event>), String> {
        self.engine.run(ctx, req).await
    }

    pub async fn ingest_signal(
        &self,
        signal: PulseSignal,
    ) -> Result<(SignalResult, Option<Event>), String> {
        self.engine.ingest_signal(signal).await
    }

    pub async fn dismiss(&self, req: PulseDismissReq) -> Result<PulseDismissResp, String> {
        self.engine.dismiss(req).await
    }
}

fn build_tools(engine: &Arc<PulseEngine>) -> Vec<Func> {
    let eng_sources = Arc::clone(engine);
    let sources_tool = Func::tool_typed_null_safe_with_door(
        TOOL_PULSE_SOURCES,
        "List dynamically discovered pulse.collect.<source> contributors, bindings, pending counts, and health.",
        DoorClass::Read,
        move |req: PulseSourcesReq, inp: Input| {
            let eng = Arc::clone(&eng_sources);
            async move {
                let ctx = require_ctx(&inp, TOOL_PULSE_SOURCES)?;
                let resp = eng.sources(ctx, req)?;
                json_output(&resp, Vec::new())
            }
        },
    );

    let eng_check = Arc::clone(engine);
    let check_tool = Func::tool_typed_null_safe_with_door(
        TOOL_PULSE_CHECK,
        "Dry-run a pulse check across discovered contributors and queued signals without advancing cursors or emitting events.",
        DoorClass::Read,
        move |req: PulseCheckReq, inp: Input| {
            let eng = Arc::clone(&eng_check);
            async move {
                let ctx = require_ctx(&inp, TOOL_PULSE_CHECK)?;
                let report = eng.check(ctx, req).await?;
                json_output(&report, Vec::new())
            }
        },
    );

    let eng_run = Arc::clone(engine);
    let run_tool = annotate_contract_with_lifecycle(
        Func::tool_typed_null_safe_with_door(
            TOOL_PULSE_RUN,
            "Run a pulse across discovered contributors and queued signals, committing cursors/state and emitting non-empty pulse.urgent or pulse.digest events (unless dry_run is true).",
            DoorClass::TwoWay,
            move |req: PulseRunReq, inp: Input| {
                let eng = Arc::clone(&eng_run);
                async move {
                    let ctx = require_ctx(&inp, TOOL_PULSE_RUN)?;
                    let (report, events) = eng.run(ctx, req).await?;
                    json_output(&report, events)
                }
            },
        ),
        "Poll pulse contributors, commit watermarks, and emit non-empty pulse batches.",
        &[],
        &[EVENT_PULSE_URGENT, EVENT_PULSE_DIGEST],
        &[],
        &[],
        &[],
    );

    let eng_dismiss = Arc::clone(engine);
    let dismiss_tool = Func::tool_typed_with_door(
        TOOL_PULSE_DISMISS,
        "Permanently dismiss, snooze (snooze_ms or until_ms), or clear suppression for a (source, dedup_key) pulse item.",
        DoorClass::TwoWay,
        move |req: PulseDismissReq, _inp: Input| {
            let eng = Arc::clone(&eng_dismiss);
            async move {
                let resp = eng.dismiss(req).await?;
                json_output(&resp, Vec::new())
            }
        },
    );

    vec![sources_tool, check_tool, run_tool, dismiss_tool]
}

impl Plugin for Pulse {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        err_if(
            ctx.installed_plugins().iter().any(|p| p == PLUGIN_NAME),
            "pulse plugin is already installed on this Context",
        )?;
        impromptu_turn::install_host_hooks(ctx);

        for tool in build_tools(&self.engine) {
            ctx.tool(tool);
        }

        let eng_signal = Arc::clone(&self.engine);
        let on_signal = annotate_contract_with_lifecycle(
            Func::on("pulse.on_signal", [EVENT_PULSE_SIGNAL], move |inp, _state| {
                let eng = Arc::clone(&eng_signal);
                async move {
                    let signal: PulseSignal = inp.parse()?;
                    let (res, ev) = eng.ingest_signal(signal).await?;
                    Ok(Output {
                        value: serde_json::to_value(&res)
                            .map_err(|e| format!("serialize SignalResult: {e}"))?,
                        emit: ev.into_iter().collect(),
                        ..Output::default()
                    })
                }
            }),
            "Ingest passive pulse.signal push events, deduplicate/suppress, batch digest items, and emit pulse.urgent immediately.",
            &[],
            &[EVENT_PULSE_URGENT],
            &[],
            &[],
            &[],
        );
        ctx.func(on_signal);

        let eng_tick = Arc::clone(&self.engine);
        let on_tick = annotate_contract_with_lifecycle(
            Func::on("pulse.on_tick", [EVENT_PULSE_TICK], move |inp, _state| {
                let eng = Arc::clone(&eng_tick);
                async move {
                    let ctx = require_ctx(&inp, "pulse.on_tick")?;
                    let (report, events) = eng.run(ctx, PulseRunReq::default()).await?;
                    Ok(Output {
                        value: serde_json::to_value(&report)
                            .map_err(|e| format!("serialize PulseReport: {e}"))?,
                        emit: events,
                        ..Output::default()
                    })
                }
            }),
            "Execute a periodic committing pulse run on pulse.tick.",
            &[],
            &[EVENT_PULSE_URGENT, EVENT_PULSE_DIGEST],
            &[],
            &[],
            &[],
        );
        ctx.func(on_tick);

        if self.config.enabled {
            let period = Duration::from_millis(self.config.interval_ms);
            ctx.source(move |q, stop| async move {
                let start = tokio::time::Instant::now() + period;
                let mut interval = tokio::time::interval_at(start, period);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut tick: u64 = 0;
                loop {
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => break,
                        _ = interval.tick() => {
                            if !q.has_pending(|e| e.kind == EVENT_PULSE_TICK) {
                                tick = tick.saturating_add(1);
                                q.push(Event::new(EVENT_PULSE_TICK, json!({ "tick": tick })));
                            }
                        }
                    }
                }
            });
        }

        Ok(())
    }
}
