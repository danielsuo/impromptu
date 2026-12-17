//! `SpareQuota` (Store scope): drains queued low-priority / `spare-quota` backlog tasks onto idle
//! worker agents when a tracked `quota_buckets` window approaches reset with unspent headroom and
//! no active `quota.mark.*` throttle or competing P0/P1 queue.

use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::path_locks::EVENT_CRON_TICK;
use crate::process::now_epoch_ms;
use crate::review_gate::{EDGE_ASSIGNED_TO, EDGE_WORKING_ON};
use crate::store_util::{has_tag, read_edges, read_nodes, read_state_typed};
use crate::actors::{TAG_ACTOR, TAG_AGENT, TAG_OFFLINE};
use crate::task_dag::STATUS_TODO;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::{CommitOp, Node, StoreAfterCommit, STORE_PRINCIPAL};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const SPARE_QUOTA_NAME: &str = "spare_quota";
pub const EVENT_TRACE_SPARE_QUOTA_DISPATCH: &str = "trace.spare_quota_dispatch";
pub const STATE_SPARE_QUOTA_DISPATCHED: &str = "swarm.spare_quota.dispatched";

pub const DEFAULT_SPARE_RESET_HORIZON_MS: i64 = 30 * 60 * 1_000;
pub const DEFAULT_SPARE_MIN_REMAINING_PCT: u8 = 25;
pub const DEFAULT_SPARE_MAX_DISPATCH_PER_TICK: usize = 2;
pub const DEFAULT_SPARE_HIGH_PRIORITY_MAX: u8 = 1;
pub const DEFAULT_SPARE_MIN_BACKLOG_PRIORITY: u8 = 3;
pub const DEFAULT_SPARE_WAKE_ROLE_TAG: &str = "role:worker";

const TABLE_QUOTA_BUCKETS_KEY: &str = "table:quota_buckets?file=telemetry.db";
const STATE_QUOTA_MARK_PREFIX: &str = "quota.mark.";
const STATE_QUOTA_CLEARED_PREFIX: &str = "quota.cleared.";
const MAX_TRACKED_DISPATCH_RECORDS: usize = 512;

fn default_true() -> bool {
    true
}
fn default_reset_horizon_ms() -> i64 {
    DEFAULT_SPARE_RESET_HORIZON_MS
}
fn default_min_remaining_pct() -> u8 {
    DEFAULT_SPARE_MIN_REMAINING_PCT
}
fn default_max_dispatch_per_tick() -> usize {
    DEFAULT_SPARE_MAX_DISPATCH_PER_TICK
}
fn default_high_priority_max() -> u8 {
    DEFAULT_SPARE_HIGH_PRIORITY_MAX
}
fn default_min_backlog_priority() -> u8 {
    DEFAULT_SPARE_MIN_BACKLOG_PRIORITY
}
fn default_backlog_tags() -> Vec<String> {
    vec!["spare-quota".into(), "backlog".into()]
}
fn default_wake_role_tag() -> String {
    DEFAULT_SPARE_WAKE_ROLE_TAG.into()
}

/// One persisted per-window dispatch dedup entry under [`STATE_SPARE_QUOTA_DISPATCHED`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpareDispatchRecord {
    pub bucket_key: String,
    pub reset_time_ms: i64,
    pub task_id: String,
    pub target: String,
    pub dispatched_at_ms: i64,
}

/// Persisted dedup state for [`SpareQuota`], automatically pruned once `reset_time_ms <= now_ms`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpareQuotaState {
    pub records: Vec<SpareDispatchRecord>,
}

/// Decoded projection of a `quota_buckets` row read via `table:quota_buckets`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SpareQuotaBucketRow {
    pub bucket_key: String,
    pub provider: String,
    pub surface: String,
    pub rollup_group: Option<String>,
    pub bucket_id: String,
    pub no_limit: bool,
    pub remaining_fraction: Option<f64>,
    pub reset_time_ms: Option<i64>,
    pub meta: Value,
}

impl SpareQuotaBucketRow {
    fn models(&self) -> Vec<String> {
        self.meta
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    }

    fn mark_keys(&self) -> Vec<String> {
        let mut keys = BTreeSet::new();
        for raw in [
            Some(self.bucket_key.as_str()),
            Some(self.provider.as_str()),
            Some(self.bucket_id.as_str()),
            self.rollup_group.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let t = raw.trim();
            if !t.is_empty() {
                keys.insert(t.to_string());
            }
        }
        for m in self.models() {
            keys.insert(m);
        }
        keys.into_iter().collect()
    }

    fn matches_task(&self, task: &Node) -> bool {
        let models = self.models();
        let has_constraint = task.tags.iter().any(|t| {
            t.starts_with("model:") || t.starts_with("provider:") || t.starts_with("pool:")
        });
        if !has_constraint {
            return false;
        }
        let eq_ci = |a: &str, b: &str| !a.is_empty() && a.eq_ignore_ascii_case(b);
        for tag in &task.tags {
            if let Some(m) = tag.strip_prefix("model:") {
                if eq_ci(m, &self.bucket_key)
                    || eq_ci(m, &self.bucket_id)
                    || models.iter().any(|bm| eq_ci(m, bm))
                {
                    return true;
                }
            } else if let Some(p) = tag.strip_prefix("provider:") {
                if eq_ci(p, &self.provider) || eq_ci(p, &self.surface) {
                    return true;
                }
            } else if let Some(pool) = tag.strip_prefix("pool:") {
                if eq_ci(pool, &self.bucket_key)
                    || eq_ci(pool, &self.bucket_id)
                    || self.rollup_group.as_deref().is_some_and(|rg| eq_ci(pool, rg))
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Store-scoped spare-quota backlog scheduler (`name() == "spare_quota"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpareQuota {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Maximum milliseconds before `reset_time_ms` during which spare quota may drain backlog.
    #[serde(default = "default_reset_horizon_ms")]
    pub reset_horizon_ms: i64,
    /// Minimum remaining bucket percentage (`1..=100`) required to treat capacity as spare.
    #[serde(default = "default_min_remaining_pct")]
    pub min_remaining_pct: u8,
    /// Maximum backlog tasks dispatched on a single `cron.tick` (0 disables dispatch).
    #[serde(default = "default_max_dispatch_per_tick")]
    pub max_dispatch_per_tick: usize,
    /// Yield when any unparked `task + status:todo` card with `priority <= high_priority_max` waits.
    #[serde(default = "default_true")]
    pub reserve_for_high_priority: bool,
    #[serde(default = "default_high_priority_max")]
    pub high_priority_max: u8,
    /// Minimum numeric task priority (`0..=4`, default `3` = P3/P4) treated as backlog even without `backlog_tags`.
    #[serde(default = "default_min_backlog_priority")]
    pub min_backlog_priority: u8,
    /// Explicit task tags (e.g. `["spare-quota", "backlog"]`) opting queued tasks into spare-quota draining.
    #[serde(default = "default_backlog_tags")]
    pub backlog_tags: Vec<String>,
    /// Required tag on online idle agent Actor nodes selected for wake delivery (empty allows any online idle agent).
    #[serde(default = "default_wake_role_tag")]
    pub wake_role_tag: String,
}

impl Default for SpareQuota {
    fn default() -> Self {
        Self {
            enabled: true,
            reset_horizon_ms: default_reset_horizon_ms(),
            min_remaining_pct: default_min_remaining_pct(),
            max_dispatch_per_tick: default_max_dispatch_per_tick(),
            reserve_for_high_priority: true,
            high_priority_max: default_high_priority_max(),
            min_backlog_priority: default_min_backlog_priority(),
            backlog_tags: default_backlog_tags(),
            wake_role_tag: default_wake_role_tag(),
        }
    }
}

impl Plugin for SpareQuota {
    fn name(&self) -> &str {
        SPARE_QUOTA_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_host::annotate_contract(
            Func::on(
                SPARE_QUOTA_NAME,
                [EVENT_CRON_TICK],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        cfg.on_tick(&inp.event.payload, &sf).await
                    }
                },
            ),
            "Drain queued low-priority and spare-quota backlog tasks onto idle workers when tracked quota buckets approach reset with unspent headroom.",
            &[EVENT_WAKE_DELIVER, EVENT_TRACE_SPARE_QUOTA_DISPATCH],
            &[
                TABLE_QUOTA_BUCKETS_KEY,
                "node:*",
                "nodes?*",
                "edges?*",
                "swarm.spare_quota.*",
            ],
            &["swarm.spare_quota.*"],
            &["store"],
        ));
        Ok(())
    }
}

impl SpareQuota {
    async fn on_tick(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        if self.max_dispatch_per_tick == 0 || self.reset_horizon_ms <= 0 {
            return Ok(Output::default());
        }
        let now_ms = payload
            .get("now_ms")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_epoch_ms);

        let eligible = self.collect_eligible_buckets(sf, now_ms).await?;
        let mut st: SpareQuotaState =
            read_state_typed(sf, STATE_SPARE_QUOTA_DISPATCHED).await?.unwrap_or_default();
        let prev_len = st.records.len();
        st.records.retain(|r| r.reset_time_ms > now_ms);
        let pruned = st.records.len() != prev_len;

        let pruned_or_empty = |pruned: bool, st: &SpareQuotaState| {
            if pruned {
                Output::default().with_state_put(STATE_SPARE_QUOTA_DISPATCHED, json!(st))
            } else {
                Output::default()
            }
        };
        if eligible.is_empty() {
            return Ok(pruned_or_empty(pruned, &st));
        }

        let todo_tasks = read_nodes(sf, &format!("nodes?tags=task,{STATUS_TODO}")).await?;
        let unparked_todo: Vec<Node> =
            todo_tasks.into_iter().filter(|t| !t.deleted && !is_task_parked(t)).collect();
        if self.reserve_for_high_priority
            && unparked_todo
                .iter()
                .any(|t| !self.has_explicit_backlog_tag(t) && task_priority(t) <= self.high_priority_max)
        {
            return Ok(pruned_or_empty(pruned, &st));
        }

        let mut backlog: Vec<Node> =
            unparked_todo.into_iter().filter(|t| self.is_backlog_candidate(t)).collect();
        if backlog.is_empty() {
            return Ok(pruned_or_empty(pruned, &st));
        }
        let mut idle_workers = self.find_idle_workers(sf).await?;
        if idle_workers.is_empty() {
            return Ok(pruned_or_empty(pruned, &st));
        }

        let assigned_map = load_assigned_map(sf).await?;
        backlog.sort_by(|a, b| {
            b_flag(self.has_explicit_backlog_tag(a))
                .cmp(&b_flag(self.has_explicit_backlog_tag(b)))
                .then_with(|| task_priority(a).cmp(&task_priority(b)))
                .then_with(|| a.id.cmp(&b.id))
        });

        let (ops, emits) = self.dispatch_eligible_buckets(
            &eligible,
            &backlog,
            &mut idle_workers,
            &assigned_map,
            now_ms,
            &mut st,
        );
        if st.records.len() > MAX_TRACKED_DISPATCH_RECORDS {
            let drop_n = st.records.len() - MAX_TRACKED_DISPATCH_RECORDS;
            st.records.drain(0..drop_n);
        }

        let mut out = Output::default();
        if pruned || !ops.is_empty() {
            out = out.with_state_put(STATE_SPARE_QUOTA_DISPATCHED, json!(st));
        }
        if !ops.is_empty() {
            out = out.with_emit(
                StoreAfterCommit { preconditions: Vec::new(), ops, on_ok_emit: emits }.into_event(),
            );
        }
        Ok(out)
    }

    async fn collect_eligible_buckets(
        &self,
        sf: &StateFn,
        now_ms: i64,
    ) -> Result<Vec<(i64, f64, SpareQuotaBucketRow)>, String> {
        let raw_buckets: Vec<SpareQuotaBucketRow> =
            read_state_typed(sf, TABLE_QUOTA_BUCKETS_KEY).await?.unwrap_or_default();
        let min_frac = f64::from(self.min_remaining_pct.clamp(1, 100)) / 100.0;
        let mut candidates: Vec<(i64, f64, SpareQuotaBucketRow)> = Vec::new();
        for b in raw_buckets {
            if b.no_limit || b.bucket_key.trim().is_empty() {
                continue;
            }
            let (Some(reset_ms), Some(rem)) = (b.reset_time_ms, b.remaining_fraction) else {
                continue;
            };
            let ttr = reset_ms.saturating_sub(now_ms);
            if ttr <= 0 || ttr > self.reset_horizon_ms || !rem.is_finite() || rem + 1e-9 < min_frac {
                continue;
            }
            candidates.push((ttr, rem, b));
        }
        let cooled = if candidates.is_empty() {
            BTreeSet::new()
        } else {
            load_active_quota_marks(sf, now_ms).await?
        };
        let mut eligible: Vec<(i64, f64, SpareQuotaBucketRow)> = candidates
            .into_iter()
            .filter(|(_, _, b)| !b.mark_keys().iter().any(|k| cooled.contains(k)))
            .collect();
        // Drain buckets closest to expiring first; break ties by highest remaining fraction then key.
        eligible.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.bucket_key.cmp(&b.2.bucket_key))
        });
        Ok(eligible)
    }

    fn dispatch_eligible_buckets(
        &self,
        eligible: &[(i64, f64, SpareQuotaBucketRow)],
        backlog: &[Node],
        idle_workers: &mut Vec<Node>,
        assigned_map: &BTreeMap<String, String>,
        now_ms: i64,
        st: &mut SpareQuotaState,
    ) -> (Vec<CommitOp>, Vec<Event>) {
        let mut used_tasks = BTreeSet::new();
        let mut ops = Vec::new();
        let mut emits = Vec::new();

        for (ttr, rem, bucket) in eligible {
            if emits.len() / 2 >= self.max_dispatch_per_tick || idle_workers.is_empty() {
                break;
            }
            let reset_ms = bucket.reset_time_ms.unwrap_or(now_ms);
            let mut ordered_indices: Vec<usize> = (0..backlog.len())
                .filter(|&i| {
                    let t = &backlog[i];
                    !used_tasks.contains(&t.id)
                        && !st.records.iter().any(|r| r.task_id == t.id)
                        && task_compatible_with_bucket(t, bucket)
                })
                .collect();
            ordered_indices.sort_by_key(|&i| usize::from(!bucket.matches_task(&backlog[i])));

            for idx in ordered_indices {
                if emits.len() / 2 >= self.max_dispatch_per_tick || idle_workers.is_empty() {
                    break;
                }
                let task = &backlog[idx];
                let Some(worker_pos) = select_worker(idle_workers, task, assigned_map) else {
                    continue;
                };
                let worker = idle_workers.remove(worker_pos);
                used_tasks.insert(task.id.clone());

                let prio = task_priority(task);
                let suggested_model = bucket.models().into_iter().next();
                let title = task.body.get("title").and_then(Value::as_str).unwrap_or("");
                let summary = format!(
                    "spare quota on {} ({:.0}% left, resets in {}s): {}",
                    bucket.bucket_key,
                    rem * 100.0,
                    ttr / 1_000,
                    if title.is_empty() { task.id.as_str() } else { title }
                );
                let item = json!({
                    "target": worker.id,
                    "reason": "spare_quota",
                    "urgent": false,
                    "node_id": task.id,
                    "task_id": task.id,
                    "priority": prio,
                    "bucket_key": bucket.bucket_key,
                    "provider": bucket.provider,
                    "model": suggested_model,
                    "remaining_fraction": rem,
                    "reset_time_ms": reset_ms,
                    "time_to_reset_ms": ttr,
                    "summary": summary,
                });
                let wake_payload = json!({
                    "target": worker.id,
                    "reason": "spare_quota",
                    "urgent": false,
                    "node_id": task.id,
                    "task_id": task.id,
                    "actor": STORE_PRINCIPAL,
                    "source_seq": 0,
                    "summary": summary,
                    "bucket_key": bucket.bucket_key,
                    "provider": bucket.provider,
                    "model": suggested_model,
                    "remaining_fraction": rem,
                    "reset_time_ms": reset_ms,
                    "time_to_reset_ms": ttr,
                    "coalesced_count": 1,
                    "items": [item.clone()],
                });
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_WAKE_DELIVER.into(),
                    target: worker.id.clone(),
                    payload: wake_payload.clone(),
                    actor: STORE_PRINCIPAL.into(),
                });
                emits.push(Event::new(EVENT_WAKE_DELIVER, wake_payload));
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TRACE_SPARE_QUOTA_DISPATCH.into(),
                    target: task.id.clone(),
                    payload: item.clone(),
                    actor: STORE_PRINCIPAL.into(),
                });
                emits.push(Event::new(EVENT_TRACE_SPARE_QUOTA_DISPATCH, item));
                st.records.push(SpareDispatchRecord {
                    bucket_key: bucket.bucket_key.clone(),
                    reset_time_ms: reset_ms,
                    task_id: task.id.clone(),
                    target: worker.id,
                    dispatched_at_ms: now_ms,
                });
            }
        }
        (ops, emits)
    }

    fn has_explicit_backlog_tag(&self, task: &Node) -> bool {
        self.backlog_tags.iter().any(|bt| {
            let clean = bt.trim();
            !clean.is_empty() && has_tag(&task.tags, clean)
        })
    }

    fn is_backlog_candidate(&self, task: &Node) -> bool {
        self.has_explicit_backlog_tag(task) || task_priority(task) >= self.min_backlog_priority
    }

    async fn find_idle_workers(&self, sf: &StateFn) -> Result<Vec<Node>, String> {
        let role = self.wake_role_tag.trim();
        let actors = read_nodes(sf, &format!("nodes?tags={TAG_ACTOR},{TAG_AGENT}")).await?;
        let working = read_edges(sf, &format!("edges?kind={EDGE_WORKING_ON}")).await?;
        let busy: BTreeSet<String> = working.into_iter().map(|e| e.src).collect();
        let mut out: Vec<Node> = actors
            .into_iter()
            .filter(|a| {
                !a.deleted
                    && !has_tag(&a.tags, TAG_OFFLINE)
                    && !busy.contains(&a.id)
                    && (role.is_empty() || has_tag(&a.tags, role))
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }
}

fn b_flag(yes: bool) -> u8 {
    u8::from(!yes)
}

fn is_task_parked(task: &Node) -> bool {
    has_tag(&task.tags, "parked")
        || task
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn task_priority(task: &Node) -> u8 {
    if let Some(p) = task.body.get("priority").and_then(Value::as_u64) {
        return u8::try_from(p.min(4)).unwrap_or(4);
    }
    for tag in &task.tags {
        if let Some(rest) = tag.strip_prefix("priority:") {
            let digits = rest.trim().trim_start_matches(['p', 'P']);
            if let Ok(p) = digits.parse::<u8>() {
                return p.min(4);
            }
        }
    }
    2
}

fn task_compatible_with_bucket(task: &Node, bucket: &SpareQuotaBucketRow) -> bool {
    let constrained = task.tags.iter().any(|t| {
        t.starts_with("model:") || t.starts_with("provider:") || t.starts_with("pool:")
    });
    !constrained || bucket.matches_task(task)
}

fn split_state_node_key(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("state:")?;
    if let Some(k) = rest.strip_prefix("store:").or_else(|| rest.strip_prefix("swarm:")) {
        return Some(k);
    }
    let after_kind = rest.strip_prefix("agent:").or_else(|| rest.strip_prefix("human:"))?;
    let (_, key) = after_kind.split_once(':')?;
    Some(key)
}

/// Collects model/bucket identifiers with an active (unexpired, uncleared) shared `quota.mark.*`
/// across both `state:swarm:*` and per-agent `state:<actor>:quota.mark.*` nodes.
async fn load_active_quota_marks(sf: &StateFn, now_ms: i64) -> Result<BTreeSet<String>, String> {
    let now_u = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let nodes = read_nodes(sf, "nodes?tags=state").await?;
    // key -> (until_ms, last_429_ms)
    let mut marks: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut cleared: BTreeMap<String, u64> = BTreeMap::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let Some(sk) = split_state_node_key(&node.id) else {
            continue;
        };
        if let Some(target) = sk.strip_prefix(STATE_QUOTA_MARK_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            let until = node.body.get("until_ms").and_then(Value::as_u64).unwrap_or(0);
            if until <= now_u {
                continue;
            }
            let stamped = node
                .body
                .get("marked_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| u64::try_from(node.updated_at.max(0)).unwrap_or(0));
            let entry = marks.entry(target.to_string()).or_insert((0, 0));
            if until > entry.0 {
                entry.0 = until;
            }
            if stamped > entry.1 {
                entry.1 = stamped;
            }
        } else if let Some(target) = sk.strip_prefix(STATE_QUOTA_CLEARED_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            if let Some(ts) = node
                .body
                .get("cleared_at_ms")
                .and_then(Value::as_u64)
                .or_else(|| node.body.as_u64())
            {
                let entry = cleared.entry(target.to_string()).or_insert(0);
                *entry = (*entry).max(ts);
            }
        }
    }
    Ok(marks
        .into_iter()
        .filter(|(k, (_, stamped))| {
            cleared.get(k).is_none_or(|&clr| *stamped > 0 && clr < *stamped)
        })
        .map(|(k, _)| k)
        .collect())
}

async fn load_assigned_map(sf: &StateFn) -> Result<BTreeMap<String, String>, String> {
    let edges = read_edges(sf, &format!("edges?kind={EDGE_ASSIGNED_TO}")).await?;
    let mut map = BTreeMap::new();
    for e in edges {
        if !e.src.is_empty() && !e.dst.is_empty() {
            map.entry(e.src).or_insert(e.dst);
        }
    }
    Ok(map)
}

fn select_worker(
    idle_workers: &[Node],
    task: &Node,
    assigned_map: &BTreeMap<String, String>,
) -> Option<usize> {
    let preferred_owner = assigned_map
        .get(&task.id)
        .map(String::as_str)
        .or_else(|| task.body.get("owner").and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty());
    if let Some(owner) = preferred_owner {
        return idle_workers
            .iter()
            .position(|w| w.id == owner || w.id.strip_prefix("agent:") == Some(owner));
    }
    let task_topics: BTreeSet<&str> = task
        .tags
        .iter()
        .map(String::as_str)
        .filter(|t| {
            !matches!(*t, "task" | "spare-quota" | "backlog")
                && !t.starts_with("status:")
                && !t.starts_with("priority:")
        })
        .collect();
    idle_workers
        .iter()
        .enumerate()
        .max_by(|(ia, a), (ib, b)| {
            let oa = a.tags.iter().filter(|t| task_topics.contains(t.as_str())).count();
            let ob = b.tags.iter().filter(|t| task_topics.contains(t.as_str())).count();
            oa.cmp(&ob).then_with(|| ib.cmp(ia))
        })
        .map(|(i, _)| i)
}
