//! Optional `task_freshness` policy plugin (`cron.tick` stale-task nudge sweep).

use super::now_unix_ms;
use crate::badge::load_active_tasks;
use crate::config::TaskFreshnessConfig;
use crate::pulse::stale_pulse_signal_for_node;
use crate::types::{
    is_container_node, status_of_node, EVENT_CRON_TICK, EVENT_TRACE_TASK_NUDGE,
    TASK_FRESHNESS_NAME,
};
use impromptu_core::state::StoreBackend;
use impromptu_core::{annotate_contract, Context, Event, Func, Input, Output, Plugin};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Optional `task_freshness` policy (`cron.tick` sweep emitting bounded `trace.task_nudge`).
#[derive(Clone)]
pub struct TaskFreshness {
    pub config: TaskFreshnessConfig,
    pub store: Option<Arc<dyn StoreBackend>>,
    last_nudged_ms: Arc<Mutex<BTreeMap<String, i64>>>,
}

impl TaskFreshness {
    pub fn new(config: TaskFreshnessConfig, store: Option<Arc<dyn StoreBackend>>) -> Self {
        Self {
            config,
            store,
            last_nudged_ms: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn sweep_with_now(&self, store: &dyn StoreBackend, now_ms: i64) -> Result<Vec<Event>, String> {
        if !self.config.enabled {
            return Ok(Vec::new());
        }
        let tasks = load_active_tasks(store)?;
        let mut guard = self
            .last_nudged_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        let mut nudged = 0usize;
        for n in tasks {
            if is_container_node(&n) {
                continue;
            }
            let st = status_of_node(&n);
            if !st.is_active() {
                continue;
            }
            let updated_ms = n.updated_at;
            if now_ms.saturating_sub(updated_ms) < self.config.stale_after_ms {
                continue;
            }
            if let Some(&prev_ms) = guard.get(&n.id) {
                if now_ms.saturating_sub(prev_ms) < self.config.cooldown_ms {
                    continue;
                }
            }
            guard.insert(n.id.clone(), now_ms);
            let age_ms = now_ms.saturating_sub(updated_ms);
            events.push(Event::new(
                EVENT_TRACE_TASK_NUDGE,
                json!({
                    "task_id": n.id,
                    "status": st.as_str(),
                    "age_ms": age_ms,
                }),
            ));
            events.push(stale_pulse_signal_for_node(&n, age_ms, now_ms));
            nudged += 1;
            if nudged >= self.config.max_nudges_per_sweep {
                break;
            }
        }
        Ok(events)
    }
}

impl Plugin for TaskFreshness {
    fn name(&self) -> &str {
        TASK_FRESHNESS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.config.enabled {
            return Ok(());
        }
        let freshness = self.clone();
        ctx.func(annotate_contract(
            Func::on(TASK_FRESHNESS_NAME, [EVENT_CRON_TICK], move |_inp: Input, _sf| {
                let freshness = freshness.clone();
                async move {
                    let Some(st) = freshness.store.clone() else {
                        return Ok(Output::default());
                    };
                    let evs = tokio::task::spawn_blocking(move || {
                        freshness.sweep_with_now(st.as_ref(), now_unix_ms())
                    })
                    .await
                    .map_err(|e| format!("tasks worker join: {e}"))??;
                    let mut out = Output::default();
                    for ev in evs {
                        out = out.with_emit(ev);
                    }
                    Ok(out)
                }
            }),
            "Optional bounded trace.task_nudge fallback on cron.tick when pulse is absent.",
            &[EVENT_TRACE_TASK_NUDGE],
            &["node:*", "nodes?*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}
