//! Store-free `SpawnLimits`: child count & depth caps, exponential restart backoff, and
//! rapid-crash circuit breaker over `spawn.before` / `spawn.started` / `spawn.exited`.

use crate::process::{now_epoch_ms, MAX_CHILDREN_PER_PARENT, MAX_SPAWN_DEPTH};
use crate::spawn::{EVENT_SPAWN_BEFORE, EVENT_SPAWN_EXITED, EVENT_SPAWN_STARTED};
use impromptu_core::{state_get_typed, Context, Event, Func, Input, Output, Plugin, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const SPAWN_LIMITS_NAME: &str = "spawn_limits";
pub const STATE_SPAWN_COUNTS: &str = "spawn.counts";
pub const STATE_SPAWN_RESTART_PREFIX: &str = "spawn.restart.";
pub const EVENT_TRACE_SPAWN_CIRCUIT_OPEN: &str = "trace.spawn_circuit_open";

fn default_max_children() -> usize {
    MAX_CHILDREN_PER_PARENT
}
fn default_max_depth() -> u32 {
    MAX_SPAWN_DEPTH
}
fn default_initial_backoff_ms() -> u64 {
    250
}
fn default_max_backoff_ms() -> u64 {
    30_000
}
fn default_max_rapid_crashes() -> u32 {
    5
}
fn default_stable_uptime_secs() -> u64 {
    60
}

/// Resource and crash-loop policy for local agent spawning (100% Store-free).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnLimits {
    #[serde(default = "default_max_children")]
    pub max_children: usize,
    #[serde(default = "default_max_depth")]
    pub max_depth: u32,
    #[serde(default = "default_initial_backoff_ms")]
    pub initial_backoff_ms: u64,
    #[serde(default = "default_max_backoff_ms")]
    pub max_backoff_ms: u64,
    #[serde(default = "default_max_rapid_crashes")]
    pub max_rapid_crashes: u32,
    #[serde(default = "default_stable_uptime_secs")]
    pub stable_uptime_secs: u64,
}

impl Default for SpawnLimits {
    fn default() -> Self {
        Self {
            max_children: default_max_children(),
            max_depth: default_max_depth(),
            initial_backoff_ms: default_initial_backoff_ms(),
            max_backoff_ms: default_max_backoff_ms(),
            max_rapid_crashes: default_max_rapid_crashes(),
            stable_uptime_secs: default_stable_uptime_secs(),
        }
    }
}

impl SpawnLimits {
    /// Parses a `[spawn_limits]` configuration value strictly, rejecting unknown or mistyped keys.
    pub fn from_config_value(val: &serde_json::Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        serde_json::from_value(val.clone()).map_err(|e| format!("invalid spawn_limits config: {e}"))
    }

    /// Computes exponential restart backoff (in milliseconds) for `consecutive_crashes` (`>= 1`).
    pub fn backoff_ms_for(&self, consecutive_crashes: u32) -> u64 {
        if self.initial_backoff_ms == 0 || self.max_backoff_ms == 0 || consecutive_crashes == 0 {
            return 0;
        }
        let shift = consecutive_crashes.saturating_sub(1).min(20);
        self.initial_backoff_ms
            .saturating_mul(1u64 << shift)
            .min(self.max_backoff_ms)
    }

    pub fn restart_key(child_id: &str) -> String {
        format!("{STATE_SPAWN_RESTART_PREFIX}{child_id}")
    }
}

/// Serialized state at `spawn.counts`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnCountsState {
    #[serde(default)]
    pub active: BTreeSet<String>,
    #[serde(default)]
    pub total_spawned: u64,
}

/// Serialized per-child restart/backoff state at `spawn.restart.<child_id>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnRestartState {
    #[serde(default)]
    pub consecutive_crashes: u32,
    #[serde(default)]
    pub last_backoff_ms: u64,
    #[serde(default)]
    pub next_allowed_ms: i64,
    #[serde(default)]
    pub last_started_ms: i64,
    #[serde(default)]
    pub circuit_open: bool,
}

impl Plugin for SpawnLimits {
    fn name(&self) -> &str {
        SPAWN_LIMITS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let cfg = self.clone();
        let func = impromptu_host::annotate_contract(
            Func::on(
                SPAWN_LIMITS_NAME,
                [EVENT_SPAWN_BEFORE, EVENT_SPAWN_STARTED, EVENT_SPAWN_EXITED],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move { cfg.handle(inp, state).await }
                },
            )
            .with_priority(-50),
            "Enforce child spawn count/depth limits, exponential restart backoff, and rapid-crash circuit breaker.",
            &[EVENT_TRACE_SPAWN_CIRCUIT_OPEN],
            &[STATE_SPAWN_COUNTS, "spawn.restart.*"],
            &[STATE_SPAWN_COUNTS, "spawn.restart.*"],
            &["spawn"],
        );
        ctx.func(func);
        Ok(())
    }
}

impl SpawnLimits {
    async fn handle(&self, inp: Input, state: Option<StateFn>) -> Result<Output, String> {
        let p = &inp.event.payload;
        let child_id = p
            .get("principal")
            .or_else(|| p.get("child_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let now_ms = p.get("now_ms").and_then(|v| v.as_i64()).unwrap_or_else(now_epoch_ms);

        match inp.event.kind.as_str() {
            EVENT_SPAWN_BEFORE => self.handle_before(p, &child_id, now_ms, &state).await,
            EVENT_SPAWN_STARTED => self.handle_started(p, &child_id, now_ms, &state).await,
            EVENT_SPAWN_EXITED => self.handle_exited(p, &child_id, now_ms, &state).await,
            _ => Ok(Output::default()),
        }
    }

    async fn handle_before(
        &self,
        p: &Value,
        child_id: &str,
        now_ms: i64,
        state: &Option<StateFn>,
    ) -> Result<Output, String> {
        // Zero-supervision external endpoint registrations (`unix://`, `http(s)://`, `ui://`, ...)
        // traverse `spawn.before` for policy observation/veto without consuming local supervised
        // child-count, depth, or crash-backoff budgets.
        if p.get("supervised").and_then(|v| v.as_bool()) == Some(false) {
            return Ok(Output::default());
        }
        let parent_depth = p
            .get("parent_depth")
            .or_else(|| p.get("depth"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let child_depth = p
            .get("child_depth")
            .and_then(|v| v.as_u64())
            .map(|d| d as u32)
            .unwrap_or_else(|| parent_depth.saturating_add(1));
        if parent_depth >= self.max_depth || child_depth >= self.max_depth {
            return Err(format!(
                "max spawn depth ({}) reached (current depth={parent_depth})",
                self.max_depth
            ));
        }

        let is_reload = p.get("is_reload").and_then(|v| v.as_bool()).unwrap_or(false);
        let counts: SpawnCountsState =
            state_get_typed(state, STATE_SPAWN_COUNTS).await.ok().flatten().unwrap_or_default();
        let mut tracked_active = counts.active.len();
        if !child_id.is_empty() && counts.active.contains(child_id) {
            tracked_active = tracked_active.saturating_sub(1);
        }
        let reported_active = p.get("active_children").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        if !is_reload && tracked_active.max(reported_active) >= self.max_children {
            return Err(format!("max child agents ({}) reached", self.max_children));
        }

        if !child_id.is_empty() && !p.get("reset_circuit").and_then(|v| v.as_bool()).unwrap_or(false) {
            let rkey = Self::restart_key(child_id);
            let rs: SpawnRestartState =
                state_get_typed(state, &rkey).await.ok().flatten().unwrap_or_default();
            if rs.circuit_open {
                return Err(format!(
                    "rapid-crash circuit breaker open for '{child_id}' after {} consecutive crashes",
                    rs.consecutive_crashes
                ));
            }
            if !is_reload && rs.next_allowed_ms > now_ms {
                let rem = rs.next_allowed_ms - now_ms;
                return Err(format!("restart backoff active for '{child_id}' ({rem}ms remaining)"));
            }
        }
        Ok(Output::default())
    }

    async fn handle_started(
        &self,
        p: &Value,
        child_id: &str,
        now_ms: i64,
        state: &Option<StateFn>,
    ) -> Result<Output, String> {
        if child_id.is_empty() {
            return Ok(Output::default());
        }
        let mut counts: SpawnCountsState =
            state_get_typed(state, STATE_SPAWN_COUNTS).await.ok().flatten().unwrap_or_default();
        counts.active.insert(child_id.to_string());
        counts.total_spawned = counts.total_spawned.saturating_add(1);

        let rkey = Self::restart_key(child_id);
        let mut rs: SpawnRestartState =
            state_get_typed(state, &rkey).await.ok().flatten().unwrap_or_default();
        if p.get("reset_circuit").and_then(|v| v.as_bool()).unwrap_or(false) {
            rs = SpawnRestartState::default();
        }
        rs.last_started_ms = now_ms;

        Ok(Output::default()
            .with_state_put(STATE_SPAWN_COUNTS, json!(counts))
            .with_state_put(rkey, json!(rs)))
    }

    async fn handle_exited(
        &self,
        p: &Value,
        child_id: &str,
        now_ms: i64,
        state: &Option<StateFn>,
    ) -> Result<Output, String> {
        if child_id.is_empty() {
            return Ok(Output::default());
        }
        let mut counts: SpawnCountsState =
            state_get_typed(state, STATE_SPAWN_COUNTS).await.ok().flatten().unwrap_or_default();
        counts.active.remove(child_id);

        let rkey = Self::restart_key(child_id);
        let mut rs: SpawnRestartState =
            state_get_typed(state, &rkey).await.ok().flatten().unwrap_or_default();
        let clean = p.get("clean").and_then(|v| v.as_bool()).unwrap_or(false);
        let stopped = p.get("stopped_by_parent").and_then(|v| v.as_bool()).unwrap_or(false);
        let uptime_ms = p.get("uptime_ms").and_then(|v| v.as_i64()).unwrap_or_else(|| {
            if rs.last_started_ms > 0 {
                (now_ms - rs.last_started_ms).max(0)
            } else {
                0
            }
        });
        let stable_ms = (self.stable_uptime_secs as i64).saturating_mul(1_000);
        let mut out = Output::default().with_state_put(STATE_SPAWN_COUNTS, json!(counts));
        if clean || stopped || (stable_ms > 0 && uptime_ms >= stable_ms) {
            rs.consecutive_crashes = 0;
            rs.last_backoff_ms = 0;
            rs.next_allowed_ms = 0;
            rs.circuit_open = false;
        } else {
            rs.consecutive_crashes = rs.consecutive_crashes.saturating_add(1);
            let backoff = self.backoff_ms_for(rs.consecutive_crashes);
            rs.last_backoff_ms = backoff;
            rs.next_allowed_ms = now_ms.saturating_add(backoff as i64);
            if self.max_rapid_crashes > 0 && rs.consecutive_crashes >= self.max_rapid_crashes {
                rs.circuit_open = true;
                out = out.with_emit(Event::new(
                    EVENT_TRACE_SPAWN_CIRCUIT_OPEN,
                    json!({
                        "principal": child_id,
                        "consecutive_crashes": rs.consecutive_crashes,
                        "backoff_ms": backoff,
                    }),
                ));
            }
        }
        Ok(out.with_state_put(rkey, json!(rs)))
    }
}
