//! `AttentionCap` (Store scope): immediate delivery of urgent/decision/human wakes and windowed
//! burst coalescing of routine `wake.dispatch` signals flushed on `cron.tick` into `wake.deliver`.

use crate::activity::{
    build_delivered_wake_put_op, delivered_wake_state_key, DeliveredWakeState,
};
use crate::path_locks::EVENT_CRON_TICK;
use crate::process::now_epoch_ms;
use crate::store_util::{read_state_typed, sanitize_state_segment};
use crate::wake_router::EVENT_WAKE_DISPATCH;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::{is_human_principal, CommitOp, StoreAfterCommit, STORE_PRINCIPAL};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const ATTENTION_CAP_NAME: &str = "attention_cap";
pub const EVENT_WAKE_DELIVER: &str = "wake.deliver";
pub const EVENT_TRACE_WAKE_COALESCED: &str = "trace.wake_coalesced";
/// Prefix on persisted [`EVENT_TRACE_WAKE_COALESCED`] targets so `StoreWatcher` principal/handle
/// filters do not immediately wake the coalesced actor when `watch_kinds` is empty.
pub const TRACE_TARGET_PREFIX: &str = "trace:";

fn default_true() -> bool {
    true
}
fn default_window_ms() -> i64 {
    30_000
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWakeBucket {
    pub target: String,
    pub last_delivered_ms: i64,
    pub flush_at_ms: i64,
    #[serde(default)]
    pub items: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWakeIndex {
    /// Maps `target -> flush_at_ms` for actors with buffered coalesced wakes.
    #[serde(default)]
    pub targets: BTreeMap<String, i64>,
}

const STATE_PENDING_INDEX: &str = "swarm.attention.pending_index";

/// Store-scoped wake coalescing rule (`name() == "attention_cap"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionCap {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_window_ms")]
    pub window_ms: i64,
    #[serde(default = "default_true")]
    pub deliver_leading_edge: bool,
}

impl Default for AttentionCap {
    fn default() -> Self {
        Self {
            enabled: true,
            window_ms: default_window_ms(),
            deliver_leading_edge: true,
        }
    }
}

impl AttentionCap {
    pub fn pending_key(target: &str) -> String {
        format!("swarm.attention.pending.{}", sanitize_state_segment(target))
    }
}

impl Plugin for AttentionCap {
    fn name(&self) -> &str {
        ATTENTION_CAP_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                ATTENTION_CAP_NAME,
                [EVENT_WAKE_DISPATCH, EVENT_CRON_TICK],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        match inp.event.kind.as_str() {
                            EVENT_WAKE_DISPATCH => cfg.on_wake(&inp.event.payload, &sf).await,
                            EVENT_CRON_TICK => cfg.on_tick(&inp.event.payload, &sf).await,
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "Coalesce non-urgent wake bursts while delivering urgent and human wakes immediately.",
            &[EVENT_WAKE_DELIVER, EVENT_TRACE_WAKE_COALESCED],
            &["swarm.attention.*"],
            &["swarm.attention.*"],
            &["store"],
        ));
        Ok(())
    }
}

impl AttentionCap {
    async fn on_wake(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let target = payload
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if target.is_empty() {
            return Ok(Output::default());
        }
        let now_ms = payload
            .get("now_ms")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_epoch_ms);
        let urgent = payload.get("urgent").and_then(Value::as_bool).unwrap_or(false);
        let reason = payload.get("reason").and_then(Value::as_str).unwrap_or("");
        // Human-authored wakes deliver immediately (<1s) without setting `urgent: true`, so they
        // never wait behind the 30s burst window and never preempt/cancel an active agent turn.
        let human_authored = reason == "human_post"
            || payload.get("actor").and_then(Value::as_str).is_some_and(is_human_principal);

        // Urgent wakes (P0, escalation markers, `needs_decision`) and human-authored wakes always
        // pass through with zero delay.
        if urgent || human_authored || self.window_ms <= 0 {
            let items = vec![payload.clone()];
            let proj = build_wake_projection_op(target, payload, &items, now_ms, sf).await?;
            return Ok(emit_wake_delivery(target, payload.clone(), 1, items, proj));
        }

        let pkey = Self::pending_key(target);
        let mut bucket: PendingWakeBucket = read_state_typed(sf, &pkey).await?.unwrap_or_default();
        bucket.target = target.to_string();

        let in_window = bucket.last_delivered_ms > 0
            && now_ms < bucket.last_delivered_ms.saturating_add(self.window_ms);
        if self.deliver_leading_edge && !in_window && bucket.items.is_empty() {
            bucket.last_delivered_ms = now_ms;
            bucket.flush_at_ms = 0;
            let items = vec![payload.clone()];
            let proj = build_wake_projection_op(target, payload, &items, now_ms, sf).await?;
            return Ok(
                emit_wake_delivery(target, payload.clone(), 1, items, proj)
                    .with_state_put(pkey, json!(bucket)),
            );
        }

        if bucket.flush_at_ms <= 0 {
            let anchor = if in_window { bucket.last_delivered_ms } else { now_ms };
            bucket.flush_at_ms = anchor.saturating_add(self.window_ms);
        }
        bucket.items.push(payload.clone());
        let pending_count = bucket.items.len();
        let flush_at_ms = bucket.flush_at_ms;

        let mut idx: PendingWakeIndex =
            read_state_typed(sf, STATE_PENDING_INDEX).await?.unwrap_or_default();
        idx.targets.insert(target.to_string(), flush_at_ms);

        let trace_payload = json!({
            "target": target,
            "pending_count": pending_count,
            "flush_at_ms": flush_at_ms,
            "reason": payload.get("reason").cloned().unwrap_or(Value::Null),
        });
        let trace_ev = Event::new(EVENT_TRACE_WAKE_COALESCED, trace_payload.clone());
        Ok(Output::default()
            .with_state_put(pkey, json!(bucket))
            .with_state_put(STATE_PENDING_INDEX, json!(idx))
            .with_emit(
                StoreAfterCommit {
                    preconditions: Vec::new(),
                    ops: vec![CommitOp::EmitEvent {
                        kind: EVENT_TRACE_WAKE_COALESCED.into(),
                        target: format!("{TRACE_TARGET_PREFIX}{target}"),
                        payload: trace_payload,
                        actor: STORE_PRINCIPAL.into(),
                    }],
                    on_ok_emit: vec![trace_ev],
                }
                .into_event(),
            ))
    }

    async fn on_tick(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let now_ms = payload
            .get("now_ms")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_epoch_ms);
        let mut idx: PendingWakeIndex =
            read_state_typed(sf, STATE_PENDING_INDEX).await?.unwrap_or_default();
        if idx.targets.is_empty() {
            return Ok(Output::default());
        }
        let due: Vec<String> = idx
            .targets
            .iter()
            .filter(|(_, at)| **at <= now_ms)
            .map(|(t, _)| t.clone())
            .collect();
        if due.is_empty() {
            return Ok(Output::default());
        }

        let mut out = Output::default();
        let mut all_ops = Vec::new();
        let mut all_emits = Vec::new();

        for target in due {
            idx.targets.remove(&target);
            let pkey = Self::pending_key(&target);
            let mut bucket: PendingWakeBucket =
                read_state_typed(sf, &pkey).await?.unwrap_or_default();
            let items = std::mem::take(&mut bucket.items);
            bucket.flush_at_ms = 0;
            if !items.is_empty() {
                bucket.last_delivered_ms = now_ms;
                let count = items.len();
                let head = items.last().cloned().unwrap_or(Value::Null);
                let proj = build_wake_projection_op(&target, &head, &items, now_ms, sf).await?;
                let (op, ev) = build_wake_delivery(&target, head, count, items);
                all_ops.push(op);
                if let Some(p) = proj {
                    all_ops.push(p);
                }
                all_emits.push(ev);
            }
            out = out.with_state_put(pkey, json!(bucket));
        }

        out = out.with_state_put(STATE_PENDING_INDEX, json!(idx));
        if !all_ops.is_empty() {
            out = out.with_emit(
                StoreAfterCommit {
                    preconditions: Vec::new(),
                    ops: all_ops,
                    on_ok_emit: all_emits,
                }
                .into_event(),
            );
        }
        Ok(out)
    }
}

fn build_wake_delivery(
    target: &str,
    head: Value,
    coalesced_count: usize,
    items: Vec<Value>,
) -> (CommitOp, Event) {
    let mut payload = json!({
        "target": target,
        "actor_kind": head.get("actor_kind").cloned().unwrap_or(Value::Null),
        "reason": if coalesced_count > 1 {
            json!("coalesced")
        } else {
            head.get("reason").cloned().unwrap_or(json!("wake"))
        },
        "urgent": head.get("urgent").and_then(Value::as_bool).unwrap_or(false),
        "node_id": head.get("node_id").cloned().unwrap_or(Value::Null),
        "actor": head.get("actor").cloned().unwrap_or(Value::Null),
        "source_seq": head.get("source_seq").cloned().unwrap_or(json!(0)),
        "summary": head.get("summary").cloned().unwrap_or(Value::Null),
        "coalesced_count": coalesced_count,
        "items": items,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(tid) =
            head.get("thread_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            obj.insert("thread_id".into(), json!(tid));
        }
        if coalesced_count == 1 {
            if let Some(detail) = head.get("tool_access") {
                obj.insert("tool_access".into(), detail.clone());
            }
        }
    }
    let op = CommitOp::EmitEvent {
        kind: EVENT_WAKE_DELIVER.into(),
        target: target.to_string(),
        payload: payload.clone(),
        actor: STORE_PRINCIPAL.into(),
    };
    (op, Event::new(EVENT_WAKE_DELIVER, payload))
}

async fn build_wake_projection_op(
    target: &str,
    head: &Value,
    items: &[Value],
    now_ms: i64,
    sf: &StateFn,
) -> Result<Option<CommitOp>, String> {
    if !target.trim().starts_with("agent:") {
        return Ok(None);
    }
    let wkey = delivered_wake_state_key(target);
    let prev: DeliveredWakeState = read_state_typed(sf, &wkey).await?.unwrap_or_default();
    Ok(build_delivered_wake_put_op(target, prev, head, items, now_ms))
}

fn emit_wake_delivery(
    target: &str,
    head: Value,
    coalesced_count: usize,
    items: Vec<Value>,
    projection_op: Option<CommitOp>,
) -> Output {
    let (op, ev) = build_wake_delivery(target, head, coalesced_count, items);
    let mut ops = vec![op];
    if let Some(proj) = projection_op {
        ops.push(proj);
    }
    Output::default().with_emit(
        StoreAfterCommit {
            preconditions: Vec::new(),
            ops,
            on_ok_emit: vec![ev],
        }
        .into_event(),
    )
}
