//! `AttentionCap` (Store scope): immediate delivery of urgent/decision/human wakes and windowed
//! burst coalescing of routine `wake.dispatch` signals flushed on `cron.tick` into `wake.deliver`.

use crate::activity::{
    build_delivered_wake_put_op_with_actor, delivered_wake_node_id, delivered_wake_state_key,
    is_wake_target_retired, prune_delivered_wakes, DeliveredWake, DeliveredWakeState,
    TAG_SWARM_WAKE,
};
use crate::actor_bridge::watchdog::EVENT_AGENT_RETIRED;
use crate::actors::{Actor, META_LIFECYCLE, META_RETIRED, TAG_RETIRED};
use crate::edges::DEFAULT_STALE_AFTER_SECS;
use crate::path_locks::EVENT_CRON_TICK;
use crate::process::now_epoch_ms;
use crate::store_util::{
    parse_after_event, read_node, read_nodes, read_state_typed, sanitize_state_segment,
};
use crate::wake_router::{WakeRouter, EVENT_WAKE_DISPATCH};
use crate::wake_router_mode::WakeTrust;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::{
    is_agent_principal, is_human_principal, CommitOp, Node, Precondition, StoreEvent,
    STORE_PRINCIPAL,
};
use impromptu_core::state::{StoreAfterCommit, EVENT_STORE_COMMIT_AFTER};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeProjectionIndex {
    /// Canonical `agent:<id>` targets whose `swarm_wake` node holds at least one human wake.
    #[serde(default)]
    pub targets: BTreeSet<String>,
}

const STATE_PENDING_INDEX: &str = "swarm.attention.pending_index";
const STATE_PENDING_INDEX_NODE_ID: &str = "state:store:swarm.attention.pending_index";
const STATE_WAKE_INDEX: &str = "swarm.attention.wake_index";
const STATE_WAKE_INDEX_NODE_ID: &str = "state:store:swarm.attention.wake_index";
const PENDING_NODE_ID_PREFIX: &str = "state:store:swarm.attention.pending.";
const WAKE_NODE_ID_PREFIX: &str = "state:store:swarm.attention.wake.";
const CURSOR_NODE_ID_PREFIX: &str = "state:store:swarm.wake.cursor.";
const BACKLOG_SWEEP_PAGE_LIMIT: usize = 500;
const BACKLOG_SWEEP_MAX_DELETES_PER_TICK: usize = 150;
const BACKLOG_SWEEP_IDLE_BACKOFF_MS: i64 = 300_000;
const BACKLOG_SWEEP_ABSENT_GRACE_MS: i64 = 60_000;
const BACKLOG_QUERY_WAKE_TAGGED: &str = "nodes?owner=store&tag=state,swarm_wake&limit=500";
const BACKLOG_QUERY_OTHER_STATE: &str = "nodes?owner=store&tag=state&exclude_tag=swarm_wake&limit=500";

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

    fn pending_node_id(target: &str) -> String {
        format!("state:store:{}", Self::pending_key(target))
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
        let next_backlog_sweep_ms = Arc::new(AtomicI64::new(0));
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                ATTENTION_CAP_NAME,
                [EVENT_WAKE_DISPATCH, EVENT_CRON_TICK, EVENT_STORE_COMMIT_AFTER],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    let next_sweep = Arc::clone(&next_backlog_sweep_ms);
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        match inp.event.kind.as_str() {
                            EVENT_WAKE_DISPATCH => cfg.on_wake(&inp.event.payload, &sf).await,
                            EVENT_CRON_TICK => {
                                cfg.on_tick(&inp.event.payload, &sf, &next_sweep).await
                            }
                            EVENT_STORE_COMMIT_AFTER => {
                                cfg.on_after(&inp.event.payload, &sf).await
                            }
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "Coalesce non-urgent wake bursts while delivering urgent and human wakes immediately.",
            &[EVENT_WAKE_DELIVER, EVENT_TRACE_WAKE_COALESCED],
            &[
                "swarm.attention.*",
                "node:agent:*",
                "node:state:store:swarm.*",
                "nodes?owner=store*",
            ],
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
            let (proj, idx_change) =
                build_wake_projection_op(target, payload, &items, now_ms, sf).await?;
            let out = emit_wake_delivery(target, payload.clone(), 1, items, proj);
            return apply_wake_index_change(out, target, idx_change, sf).await;
        }

        let pkey = Self::pending_key(target);
        let mut bucket: PendingWakeBucket = read_state_typed(sf, &pkey).await?.unwrap_or_default();
        bucket.target = target.to_string();

        let in_window = in_cooldown_window(self.window_ms, bucket.last_delivered_ms, now_ms);
        if self.deliver_leading_edge && !in_window && bucket.items.is_empty() {
            bucket.last_delivered_ms = now_ms;
            bucket.flush_at_ms = 0;
            let items = vec![payload.clone()];
            let (proj, idx_change) =
                build_wake_projection_op(target, payload, &items, now_ms, sf).await?;
            let out = emit_wake_delivery(target, payload.clone(), 1, items, proj)
                .with_state_put(pkey, json!(bucket));
            return apply_wake_index_change(out, target, idx_change, sf).await;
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

    async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Output::default());
        };
        let Some(target) = detect_prunable_agent_target(&ev) else {
            return Ok(Output::default());
        };
        if !is_agent_target_absent_or_retired(target, sf).await? {
            return Ok(Output::default());
        }
        let mut out = Output::default();
        let p_nid = Self::pending_node_id(target);
        if let Some(p_node) = read_node(sf, &p_nid).await?.filter(|n| !n.deleted) {
            out = out.with_emit(
                guarded_wake_commit(
                    p_nid.clone(),
                    p_node.version,
                    CommitOp::DeleteNode { id: p_nid.clone(), actor: STORE_PRINCIPAL.into() },
                )
                .into_event(),
            );
        }
        let w_nid = delivered_wake_node_id(target);
        if let Some(w_node) = read_node(sf, &w_nid).await?.filter(|n| !n.deleted) {
            out = out.with_emit(
                guarded_wake_commit(
                    w_nid.clone(),
                    w_node.version,
                    CommitOp::DeleteNode { id: w_nid.clone(), actor: STORE_PRINCIPAL.into() },
                )
                .into_event(),
            );
        }
        let (pidx_opt, pidx_ver) =
            read_versioned_node_body::<PendingWakeIndex>(sf, STATE_PENDING_INDEX_NODE_ID).await?;
        if pidx_ver > 0 {
            if let Some(mut pidx) = pidx_opt {
                if pidx.targets.remove(target).is_some() {
                    out = out.with_emit(
                        StoreAfterCommit {
                            preconditions: vec![
                                Precondition::NodeVersion {
                                    id: STATE_PENDING_INDEX_NODE_ID.to_string(),
                                    expected: pidx_ver,
                                },
                                Precondition::NodeVersion { id: p_nid, expected: 0 },
                            ],
                            ops: vec![CommitOp::PutNode {
                                id: Some(STATE_PENDING_INDEX_NODE_ID.to_string()),
                                tags: vec!["state".into()],
                                owner: STORE_PRINCIPAL.into(),
                                body: json!(pidx),
                            }],
                            on_ok_emit: Vec::new(),
                        }
                        .into_event(),
                    );
                }
            }
        }
        let (widx_opt, widx_ver) =
            read_versioned_node_body::<WakeProjectionIndex>(sf, STATE_WAKE_INDEX_NODE_ID).await?;
        if widx_ver > 0 {
            if let Some(mut widx) = widx_opt {
                if widx.targets.remove(target) {
                    out = out.with_emit(
                        StoreAfterCommit {
                            preconditions: vec![
                                Precondition::NodeVersion {
                                    id: STATE_WAKE_INDEX_NODE_ID.to_string(),
                                    expected: widx_ver,
                                },
                                Precondition::NodeVersion { id: w_nid, expected: 0 },
                            ],
                            ops: vec![CommitOp::PutNode {
                                id: Some(STATE_WAKE_INDEX_NODE_ID.to_string()),
                                tags: vec!["state".into()],
                                owner: STORE_PRINCIPAL.into(),
                                body: json!(widx),
                            }],
                            on_ok_emit: Vec::new(),
                        }
                        .into_event(),
                    );
                }
            }
        }
        Ok(out)
    }

    async fn on_tick(
        &self,
        payload: &Value,
        sf: &StateFn,
        next_backlog_sweep_ms: &AtomicI64,
    ) -> Result<Output, String> {
        let now_ms = payload
            .get("now_ms")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_epoch_ms);
        let mut idx: PendingWakeIndex =
            read_state_typed(sf, STATE_PENDING_INDEX).await?.unwrap_or_default();
        let due: Vec<String> = idx
            .targets
            .iter()
            .filter(|(_, at)| **at <= now_ms)
            .map(|(t, _)| t.clone())
            .collect();
        let (wake_idx_opt, wake_idx_ver) =
            read_versioned_node_body::<WakeProjectionIndex>(sf, STATE_WAKE_INDEX_NODE_ID).await?;
        let mut wake_idx = wake_idx_opt.unwrap_or_default();
        let run_backlog_sweep = now_ms >= next_backlog_sweep_ms.load(Ordering::Relaxed);
        if due.is_empty() && wake_idx.targets.is_empty() && !run_backlog_sweep {
            return Ok(Output::default());
        }

        let mut out = Output::default();
        let mut delivery_ops = Vec::new();
        let mut delivery_emits = Vec::new();
        let mut proj_commits = Vec::new();
        let mut wake_idx_added = false;
        let mut removed_targets: Vec<(String, String, u64)> = Vec::new();
        let mut pending_removed_targets: Vec<(String, String)> = Vec::new();
        let mut handled_targets: BTreeSet<String> = BTreeSet::new();
        let mut handled_nids: BTreeSet<String> = BTreeSet::new();

        for target in &due {
            idx.targets.remove(target);
            let pkey = Self::pending_key(target);
            let mut bucket: PendingWakeBucket =
                read_state_typed(sf, &pkey).await?.unwrap_or_default();
            bucket.target = target.clone();
            let items = std::mem::take(&mut bucket.items);
            bucket.flush_at_ms = 0;
            if !items.is_empty() {
                bucket.last_delivered_ms = now_ms;
                let count = items.len();
                let head = items.last().cloned().unwrap_or(Value::Null);
                let trimmed = target.trim();
                let (proj, prev_ver, idx_change) =
                    build_wake_projection_op_versioned(trimmed, &head, &items, now_ms, sf).await?;
                let (op, ev) = build_wake_delivery(target, head, count, items);
                delivery_ops.push(op);
                let mut is_delete = false;
                if let Some(p) = proj {
                    let nid = delivered_wake_node_id(trimmed);
                    is_delete = matches!(p, CommitOp::DeleteNode { .. });
                    // Emit each projection write in its own CAS-guarded commit so a concurrent
                    // human wake append queued ahead of this tick's after-batch is never clobbered
                    // and a benign CAS conflict never drops `wake.deliver`.
                    handled_nids.insert(nid.clone());
                    proj_commits.push(guarded_wake_commit(nid, prev_ver, p));
                    handled_targets.insert(trimmed.to_string());
                }
                match idx_change {
                    WakeIndexChange::Add => {
                        wake_idx_added |= wake_idx.targets.insert(trimmed.to_string());
                    }
                    WakeIndexChange::Remove if is_delete => {
                        removed_targets.push((
                            trimmed.to_string(),
                            delivered_wake_node_id(trimmed),
                            0,
                        ));
                    }
                    // Defer index removal after a non-empty PutNode (V -> V+1) to the next tick so
                    // a concurrent human wake append also reaching V+1 cannot match the CAS check.
                    WakeIndexChange::Remove | WakeIndexChange::None => {}
                }
                delivery_emits.push(ev);
            }
            handled_nids.insert(Self::pending_node_id(target));
            if in_cooldown_window(self.window_ms, bucket.last_delivered_ms, now_ms) {
                out = out.with_state_put(pkey, json!(bucket));
            } else {
                out = out.with_state_delete(pkey);
            }
        }

        if !due.is_empty() {
            out = out.with_state_put(STATE_PENDING_INDEX, json!(idx));
        }

        let sweep_targets: Vec<String> = wake_idx
            .targets
            .iter()
            .filter(|t| !handled_targets.contains(t.trim()))
            .cloned()
            .collect();
        for target in sweep_targets {
            let nid = delivered_wake_node_id(&target);
            let (st_opt, ver) = read_versioned_node_body::<DeliveredWakeState>(sf, &nid).await?;
            let Some(mut st) = st_opt else {
                removed_targets.push((target, nid, ver));
                continue;
            };
            let actor = load_live_wake_actor(&target, now_ms, sf).await?;
            let Some(actor) = actor else {
                handled_nids.insert(nid.clone());
                proj_commits.push(guarded_wake_commit(
                    nid.clone(),
                    ver,
                    CommitOp::DeleteNode { id: nid.clone(), actor: STORE_PRINCIPAL.into() },
                ));
                removed_targets.push((target, nid, 0));
                continue;
            };
            let orig_len = st.wakes.len();
            prune_delivered_wakes(&mut st.wakes, Some(&actor), now_ms);
            let has_human = st.wakes.iter().any(DeliveredWake::is_human);
            if st.wakes.len() != orig_len {
                handled_nids.insert(nid.clone());
                if st.wakes.is_empty() {
                    proj_commits.push(guarded_wake_commit(
                        nid.clone(),
                        ver,
                        CommitOp::DeleteNode { id: nid.clone(), actor: STORE_PRINCIPAL.into() },
                    ));
                    removed_targets.push((target, nid, 0));
                } else {
                    proj_commits.push(guarded_wake_commit(
                        nid.clone(),
                        ver,
                        CommitOp::PutNode {
                            id: Some(nid),
                            tags: vec!["state".into(), TAG_SWARM_WAKE.into()],
                            owner: STORE_PRINCIPAL.into(),
                            body: json!(st),
                        },
                    ));
                }
            } else if !has_human {
                removed_targets.push((target, nid, ver));
            }
        }

        if run_backlog_sweep {
            let deleted_in_sweep = sweep_orphaned_swarm_state_backlog(
                now_ms,
                self.window_ms,
                sf,
                &mut handled_nids,
                &mut proj_commits,
                &mut pending_removed_targets,
                &mut removed_targets,
            )
            .await?;
            if deleted_in_sweep == 0 {
                next_backlog_sweep_ms.store(
                    now_ms.saturating_add(BACKLOG_SWEEP_IDLE_BACKOFF_MS),
                    Ordering::Relaxed,
                );
            }
        }

        if !delivery_ops.is_empty() {
            out = out.with_emit(
                StoreAfterCommit {
                    preconditions: Vec::new(),
                    ops: delivery_ops,
                    on_ok_emit: delivery_emits,
                }
                .into_event(),
            );
        }
        for commit in proj_commits {
            out = out.with_emit(commit.into_event());
        }
        if due.is_empty()
            && pending_removed_targets.iter().any(|(t, _)| idx.targets.contains_key(t))
        {
            let (pidx_opt, pidx_ver) =
                read_versioned_node_body::<PendingWakeIndex>(sf, STATE_PENDING_INDEX_NODE_ID)
                    .await?;
            if pidx_ver > 0 {
                if let Some(mut pidx) = pidx_opt {
                    let mut p_pre = Vec::with_capacity(pending_removed_targets.len() + 1);
                    p_pre.push(Precondition::NodeVersion {
                        id: STATE_PENDING_INDEX_NODE_ID.to_string(),
                        expected: pidx_ver,
                    });
                    for (target, nid) in pending_removed_targets {
                        if pidx.targets.remove(&target).is_some() {
                            p_pre.push(Precondition::NodeVersion { id: nid, expected: 0 });
                        }
                    }
                    if p_pre.len() > 1 {
                        out = out.with_emit(
                            StoreAfterCommit {
                                preconditions: p_pre,
                                ops: vec![CommitOp::PutNode {
                                    id: Some(STATE_PENDING_INDEX_NODE_ID.to_string()),
                                    tags: vec!["state".into()],
                                    owner: STORE_PRINCIPAL.into(),
                                    body: json!(pidx),
                                }],
                                on_ok_emit: Vec::new(),
                            }
                            .into_event(),
                        );
                    }
                }
            }
        }
        if wake_idx_added {
            // Persist additions synchronously and leave any removals for the next tick so we do
            // not guess the post-commit version of a recreated index node.
            out = out.with_state_put(STATE_WAKE_INDEX, json!(wake_idx));
        } else if wake_idx_ver > 0 && !removed_targets.is_empty() {
            // Guard index removals behind both the observed index version and each removed
            // target's post-prune wake-node version (0 when absent/deleted, unchanged `ver` when
            // no write was needed) so a concurrent `on_wake` that skipped updating `wake_index`
            // because the target was already present never leaves a live human wake unindexed.
            let mut idx_pre = Vec::with_capacity(removed_targets.len() + 1);
            idx_pre.push(Precondition::NodeVersion {
                id: STATE_WAKE_INDEX_NODE_ID.to_string(),
                expected: wake_idx_ver,
            });
            for (target, nid, expected) in removed_targets {
                if wake_idx.targets.remove(&target) {
                    idx_pre.push(Precondition::NodeVersion { id: nid, expected });
                }
            }
            if idx_pre.len() > 1 {
                out = out.with_emit(
                    StoreAfterCommit {
                        preconditions: idx_pre,
                        ops: vec![CommitOp::PutNode {
                            id: Some(STATE_WAKE_INDEX_NODE_ID.to_string()),
                            tags: vec!["state".into()],
                            owner: STORE_PRINCIPAL.into(),
                            body: json!(wake_idx),
                        }],
                        on_ok_emit: Vec::new(),
                    }
                    .into_event(),
                );
            }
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
    let trust = WakeTrust::from_delivery(&head, coalesced_count, &items);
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
        trust.stamp_into(obj);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeIndexChange {
    None,
    Add,
    Remove,
}

async fn load_live_wake_actor(
    target: &str,
    now_ms: i64,
    sf: &StateFn,
) -> Result<Option<Actor>, String> {
    let Some(node) = read_node(sf, target).await?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    let actor = Actor::from_node(&node, None);
    if is_wake_target_retired(&actor, DEFAULT_STALE_AFTER_SECS, now_ms) {
        return Ok(None);
    }
    Ok(Some(actor))
}

fn guarded_wake_commit(id: String, expected: u64, op: CommitOp) -> StoreAfterCommit {
    StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion { id, expected }],
        ops: vec![op],
        on_ok_emit: Vec::new(),
    }
}

async fn read_versioned_node_body<T: DeserializeOwned>(
    sf: &StateFn,
    node_id: &str,
) -> Result<(Option<T>, u64), String> {
    let Some(node) = read_node(sf, node_id).await?.filter(|n| !n.deleted) else {
        return Ok((None, 0));
    };
    let version = node.version;
    if node.body.is_null() {
        return Ok((None, version));
    }
    let parsed = serde_json::from_value::<T>(node.body).map_err(|e| e.to_string())?;
    Ok((Some(parsed), version))
}

async fn build_wake_projection_op(
    target: &str,
    head: &Value,
    items: &[Value],
    now_ms: i64,
    sf: &StateFn,
) -> Result<(Option<CommitOp>, WakeIndexChange), String> {
    let trimmed = target.trim();
    if !trimmed.starts_with("agent:") {
        return Ok((None, WakeIndexChange::None));
    }
    // Read via the state key on the `.after` path so `StoreHooks` records the wake node version
    // for CAS retry whenever `on_wake` also persists a `state_patch`.
    let wkey = delivered_wake_state_key(trimmed);
    let prev_opt: Option<DeliveredWakeState> = read_state_typed(sf, &wkey).await?;
    build_wake_projection_from_prev(trimmed, prev_opt, head, items, now_ms, sf).await
}

async fn build_wake_projection_op_versioned(
    target: &str,
    head: &Value,
    items: &[Value],
    now_ms: i64,
    sf: &StateFn,
) -> Result<(Option<CommitOp>, u64, WakeIndexChange), String> {
    let trimmed = target.trim();
    if !trimmed.starts_with("agent:") {
        return Ok((None, 0, WakeIndexChange::None));
    }
    let nid = delivered_wake_node_id(trimmed);
    let (prev_opt, prev_ver) = read_versioned_node_body::<DeliveredWakeState>(sf, &nid).await?;
    let (op, chg) =
        build_wake_projection_from_prev(trimmed, prev_opt, head, items, now_ms, sf).await?;
    Ok((op, prev_ver, chg))
}

async fn build_wake_projection_from_prev(
    trimmed: &str,
    prev_opt: Option<DeliveredWakeState>,
    head: &Value,
    items: &[Value],
    now_ms: i64,
    sf: &StateFn,
) -> Result<(Option<CommitOp>, WakeIndexChange), String> {
    let prev_had_human =
        prev_opt.as_ref().is_some_and(|st| st.wakes.iter().any(DeliveredWake::is_human));
    let Some(actor) = load_live_wake_actor(trimmed, now_ms, sf).await? else {
        let del = prev_opt.is_some().then(|| CommitOp::DeleteNode {
            id: delivered_wake_node_id(trimmed),
            actor: STORE_PRINCIPAL.into(),
        });
        let chg = if prev_had_human || del.is_some() {
            WakeIndexChange::Remove
        } else {
            WakeIndexChange::None
        };
        return Ok((del, chg));
    };
    let prev = prev_opt.unwrap_or_default();
    match build_delivered_wake_put_op_with_actor(trimmed, prev, Some(&actor), head, items, now_ms) {
        Some((op, has_human)) => {
            let chg = if has_human {
                WakeIndexChange::Add
            } else if prev_had_human {
                WakeIndexChange::Remove
            } else {
                WakeIndexChange::None
            };
            Ok((Some(op), chg))
        }
        None => Ok((None, WakeIndexChange::None)),
    }
}

async fn apply_wake_index_change(
    out: Output,
    target: &str,
    change: WakeIndexChange,
    sf: &StateFn,
) -> Result<Output, String> {
    match change {
        WakeIndexChange::None => Ok(out),
        WakeIndexChange::Add => {
            let mut idx: WakeProjectionIndex =
                read_state_typed(sf, STATE_WAKE_INDEX).await?.unwrap_or_default();
            if idx.targets.insert(target.trim().to_string()) {
                Ok(out.with_state_put(STATE_WAKE_INDEX, json!(idx)))
            } else {
                Ok(out)
            }
        }
        WakeIndexChange::Remove => {
            let mut idx: WakeProjectionIndex =
                read_state_typed(sf, STATE_WAKE_INDEX).await?.unwrap_or_default();
            if idx.targets.remove(target.trim()) {
                Ok(out.with_state_put(STATE_WAKE_INDEX, json!(idx)))
            } else {
                Ok(out)
            }
        }
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwarmActorStateKind {
    Pending,
    Wake,
    Cursor,
}

fn decode_sanitized_state_segment(seg: &str) -> Option<String> {
    if seg.is_empty() || seg == "_" {
        return None;
    }
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let hex_nib = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' {
            out.push(b);
            i += 1;
        } else if b == b'_' && i + 2 < bytes.len() {
            let hi = hex_nib(bytes[i + 1])?;
            let lo = hex_nib(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            return None;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    (sanitize_state_segment(&decoded) == seg).then_some(decoded)
}

fn parse_swarm_actor_state_node_id(node_id: &str) -> Option<(SwarmActorStateKind, String)> {
    let (kind, seg) = if let Some(s) = node_id.strip_prefix(PENDING_NODE_ID_PREFIX) {
        (SwarmActorStateKind::Pending, s)
    } else if let Some(s) = node_id.strip_prefix(WAKE_NODE_ID_PREFIX) {
        (SwarmActorStateKind::Wake, s)
    } else {
        (
            SwarmActorStateKind::Cursor,
            node_id.strip_prefix(CURSOR_NODE_ID_PREFIX)?,
        )
    };
    let target = decode_sanitized_state_segment(seg)?;
    is_agent_principal(&target).then_some((kind, target))
}

fn has_explicit_retired_marker(actor: &Actor) -> bool {
    actor.meta.get(META_RETIRED).and_then(Value::as_bool) == Some(true)
        || [META_LIFECYCLE, "status"].iter().any(|k| {
            actor
                .meta
                .get(*k)
                .and_then(Value::as_str)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
        })
        || actor.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(TAG_RETIRED))
}

fn json_tags_contain_retired(val: Option<&Value>) -> bool {
    val.and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(|t| t.trim().eq_ignore_ascii_case(TAG_RETIRED)))
}

fn detect_prunable_agent_target(ev: &StoreEvent) -> Option<&str> {
    let target = ev.target.trim();
    if !is_agent_principal(target) {
        return None;
    }
    match ev.kind.as_str() {
        "node.deleted" | EVENT_AGENT_RETIRED => Some(target),
        "node.tags_added" => (json_tags_contain_retired(ev.payload.get("delta"))
            || json_tags_contain_retired(ev.payload.get("tags")))
        .then_some(target),
        "node.put" => {
            let retired_tag = json_tags_contain_retired(ev.payload.get("tags"));
            let retired_meta = ev.payload.pointer("/body/meta/retired").and_then(Value::as_bool)
                == Some(true)
                || ["/body/meta/lifecycle", "/body/meta/status"].iter().any(|ptr| {
                    ev.payload
                        .pointer(ptr)
                        .and_then(Value::as_str)
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
                });
            let body_omitted =
                ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true);
            (retired_tag || retired_meta || body_omitted).then_some(target)
        }
        _ => None,
    }
}

async fn is_agent_target_absent_or_retired(target: &str, sf: &StateFn) -> Result<bool, String> {
    let Some(node) = read_node(sf, target).await?.filter(|n| !n.deleted) else {
        return Ok(true);
    };
    let actor = Actor::from_node(&node, None);
    Ok(has_explicit_retired_marker(&actor))
}

/// Appends a single-op CAS-guarded `DeleteNode` for `state:store:swarm.wake.cursor.<seg>` when a
/// `store.commit.after` event deletes or explicitly retires an `agent:<id>` actor node.
pub(crate) async fn append_cursor_prune_events(
    payload: &Value,
    sf: &StateFn,
    out: Output,
) -> Result<Output, String> {
    let Some(ev) = parse_after_event(payload) else {
        return Ok(out);
    };
    let Some(target) = detect_prunable_agent_target(&ev) else {
        return Ok(out);
    };
    if !is_agent_target_absent_or_retired(target, sf).await? {
        return Ok(out);
    }
    let cursor_nid = format!("state:store:{}", WakeRouter::cursor_key(target));
    let Some(cursor_node) = read_node(sf, &cursor_nid).await?.filter(|n| !n.deleted) else {
        return Ok(out);
    };
    Ok(out.with_emit(
        guarded_wake_commit(
            cursor_nid.clone(),
            cursor_node.version,
            CommitOp::DeleteNode { id: cursor_nid, actor: STORE_PRINCIPAL.into() },
        )
        .into_event(),
    ))
}

fn in_cooldown_window(window_ms: i64, last_delivered_ms: i64, now_ms: i64) -> bool {
    window_ms > 0
        && last_delivered_ms > 0
        && now_ms < last_delivered_ms.saturating_add(window_ms)
}

fn is_expired_empty_cooldown_bucket(body: &Value, window_ms: i64, now_ms: i64) -> bool {
    let Ok(bucket) = PendingWakeBucket::deserialize(body) else {
        return false;
    };
    bucket.items.is_empty()
        && bucket.flush_at_ms <= 0
        && bucket.last_delivered_ms > 0
        && !in_cooldown_window(window_ms, bucket.last_delivered_ms, now_ms)
}

async fn sweep_orphaned_swarm_state_backlog(
    now_ms: i64,
    window_ms: i64,
    sf: &StateFn,
    handled_nids: &mut BTreeSet<String>,
    proj_commits: &mut Vec<StoreAfterCommit>,
    pending_removed_targets: &mut Vec<(String, String)>,
    wake_removed_targets: &mut Vec<(String, String, u64)>,
) -> Result<usize, String> {
    let mut remaining = BACKLOG_SWEEP_MAX_DELETES_PER_TICK;
    let mut deleted_total = 0usize;
    let mut actor_cache: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut saturated_pages: Vec<(&'static str, usize)> = Vec::new();

    for query in [BACKLOG_QUERY_WAKE_TAGGED, BACKLOG_QUERY_OTHER_STATE] {
        if remaining == 0 {
            break;
        }
        let nodes = read_nodes(sf, query).await?;
        let page_len = nodes.len();
        let mut pass_deletes = 0usize;
        for node in nodes {
            if remaining == 0 {
                break;
            }
            if node.deleted || handled_nids.contains(&node.id) {
                continue;
            }
            let Some((kind, target)) = parse_swarm_actor_state_node_id(&node.id) else {
                continue;
            };
            let actor_node = if let Some(cached) = actor_cache.get(&target) {
                cached.as_ref()
            } else {
                let fetched = read_node(sf, &target).await?.filter(|n| !n.deleted);
                actor_cache.insert(target.clone(), fetched);
                actor_cache.get(&target).and_then(Option::as_ref)
            };
            let should_delete = match actor_node {
                Some(an) => {
                    has_explicit_retired_marker(&Actor::from_node(an, None))
                        || (kind == SwarmActorStateKind::Pending
                            && is_expired_empty_cooldown_bucket(&node.body, window_ms, now_ms))
                }
                None => {
                    node.updated_at <= 0
                        || now_ms.saturating_sub(node.updated_at) >= BACKLOG_SWEEP_ABSENT_GRACE_MS
                }
            };
            if !should_delete {
                continue;
            }
            handled_nids.insert(node.id.clone());
            proj_commits.push(guarded_wake_commit(
                node.id.clone(),
                node.version,
                CommitOp::DeleteNode { id: node.id.clone(), actor: STORE_PRINCIPAL.into() },
            ));
            remaining -= 1;
            deleted_total += 1;
            pass_deletes += 1;
            match kind {
                SwarmActorStateKind::Pending => {
                    pending_removed_targets.push((target, node.id));
                }
                SwarmActorStateKind::Wake => {
                    wake_removed_targets.push((target, node.id, 0));
                }
                SwarmActorStateKind::Cursor => {}
            }
        }
        if page_len >= BACKLOG_SWEEP_PAGE_LIMIT && pass_deletes == 0 {
            saturated_pages.push((query, page_len));
        }
    }
    if deleted_total == 0 {
        for (query, page_len) in saturated_pages {
            eprintln!(
                "[attention_cap] backlog sweep page saturated ({page_len} non-orphan state rows on '{query}'); backing off {BACKLOG_SWEEP_IDLE_BACKOFF_MS}ms"
            );
        }
    }
    Ok(deleted_total)
}
