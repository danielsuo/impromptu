//! Pure snapshot & health-scorecard assembly helpers for [`crate::flywheel_index`].
//!
//! Converts cached, bounded Store nodes, parsed config, and the incremental
//! `EventTimelineIndex` into immutable window-independent `FlywheelBaseSnapshot`
//! and Project Health scorecard payloads off the HTTP request path.

use super::*;

pub(crate) const MAX_MERGE_TRAIN_EVENTS: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MergeTrainEventKind {
    Assembled {
        prep_ms: Option<u64>,
        overlap_ms: Option<u64>,
    },
    Peeled,
    Verified {
        verify_ms: Option<u64>,
        overlap_ms: Option<u64>,
    },
    Submitted {
        submit_ms: Option<u64>,
        overlap_ms: Option<u64>,
    },
    Promoted {
        promote_ms: Option<u64>,
    },
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MergeTrainEvent {
    pub(crate) at_ms: i64,
    pub(crate) batch_id: Option<u64>,
    pub(crate) kind: MergeTrainEventKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MergeTrainMetrics {
    pub(crate) batches_assembled: usize,
    pub(crate) batches_submitted: usize,
    pub(crate) batches_promoted: usize,
    pub(crate) peeled_conflicts: usize,
    pub(crate) last_batch_id: Option<u64>,
    pub(crate) last_prep_ms: Option<u64>,
    pub(crate) last_verify_ms: Option<u64>,
    pub(crate) last_submit_ms: Option<u64>,
    pub(crate) last_promote_ms: Option<u64>,
    pub(crate) last_overlap_ms: Option<u64>,
    pub(crate) total_overlap_ms: u64,
}

/// Appends a timestamped merge-train batch event, amortizing peak-size drains
/// during large backfills before [`prune_merge_train_events`] trims the tail.
pub(super) fn record_merge_train_event(
    events: &mut Vec<MergeTrainEvent>,
    kind: &str,
    at_ms: i64,
    payload: &Value,
) {
    let batch_id = payload.get("batch_id").and_then(Value::as_u64);
    let overlap_ms = || payload.get("overlap_ms").and_then(Value::as_u64);
    let ev_kind = match kind {
        "flywheel.batch.assembled" => MergeTrainEventKind::Assembled {
            prep_ms: payload.get("prep_ms").and_then(Value::as_u64),
            overlap_ms: overlap_ms(),
        },
        EVENT_BATCH_PEELED => MergeTrainEventKind::Peeled,
        "flywheel.batch.verified" => MergeTrainEventKind::Verified {
            verify_ms: payload.get("verify_ms").and_then(Value::as_u64),
            overlap_ms: overlap_ms(),
        },
        "flywheel.batch.submitted" => MergeTrainEventKind::Submitted {
            submit_ms: payload.get("submit_ms").and_then(Value::as_u64),
            overlap_ms: overlap_ms(),
        },
        "flywheel.batch.promoted" => MergeTrainEventKind::Promoted {
            promote_ms: payload.get("promote_ms").and_then(Value::as_u64),
        },
        _ if batch_id.is_some() => MergeTrainEventKind::Other,
        _ => return,
    };
    events.push(MergeTrainEvent {
        at_ms,
        batch_id,
        kind: ev_kind,
    });
    if events.len() >= MAX_MERGE_TRAIN_EVENTS * 2 {
        events.drain(..events.len() - MAX_MERGE_TRAIN_EVENTS);
    }
}

/// Drops merge-train events older than [`MAX_HISTORY_WINDOW_MS`] and caps
/// retained history at the newest [`MAX_MERGE_TRAIN_EVENTS`] entries.
pub(crate) fn prune_merge_train_events(events: &mut Vec<MergeTrainEvent>, now_ms: i64) {
    let cutoff = now_ms.saturating_sub(MAX_HISTORY_WINDOW_MS);
    events.retain(|ev| ev.at_ms >= cutoff);
    if events.len() > MAX_MERGE_TRAIN_EVENTS {
        events.drain(..events.len() - MAX_MERGE_TRAIN_EVENTS);
    }
}

/// Projects merge-train batch metrics strictly within `[start_ms, end_ms]`
/// in sequence order with zero I/O.
pub(crate) fn project_merge_train_metrics(
    events: &[MergeTrainEvent],
    start_ms: i64,
    end_ms: i64,
) -> MergeTrainMetrics {
    let mut out = MergeTrainMetrics::default();
    for ev in events {
        if ev.at_ms < start_ms || ev.at_ms > end_ms {
            continue;
        }
        if let Some(bid) = ev.batch_id {
            out.last_batch_id = Some(bid);
        }
        match ev.kind {
            MergeTrainEventKind::Assembled { prep_ms, overlap_ms } => {
                out.batches_assembled += 1;
                out.last_prep_ms = prep_ms.or(out.last_prep_ms);
                out.last_overlap_ms = overlap_ms.or(out.last_overlap_ms);
            }
            MergeTrainEventKind::Peeled => out.peeled_conflicts += 1,
            MergeTrainEventKind::Verified { verify_ms, overlap_ms } => {
                out.last_verify_ms = verify_ms.or(out.last_verify_ms);
                out.last_overlap_ms = overlap_ms.or(out.last_overlap_ms);
            }
            MergeTrainEventKind::Submitted { submit_ms, overlap_ms } => {
                out.batches_submitted += 1;
                out.last_submit_ms = submit_ms.or(out.last_submit_ms);
                if let Some(ms) = overlap_ms {
                    out.last_overlap_ms = Some(ms);
                    out.total_overlap_ms = out.total_overlap_ms.saturating_add(ms);
                }
            }
            MergeTrainEventKind::Promoted { promote_ms } => {
                out.batches_promoted += 1;
                out.last_promote_ms = promote_ms.or(out.last_promote_ms);
            }
            MergeTrainEventKind::Other => {}
        }
    }
    out
}

#[derive(Clone, Debug, Deserialize)]
struct SnapshotPayload {
    #[serde(default = "default_schema_v1")]
    schema_version: u32,
    executor: SnapshotExecutorMeta,
    #[serde(default)]
    updated_at_ms: Option<i64>,
    #[serde(default)]
    sources: Vec<SnapshotSourceMeta>,
    #[serde(default)]
    items: Vec<SnapshotItem>,
    #[serde(default)]
    lane_health: Option<Value>,
    #[serde(default)]
    capacity: Option<SnapshotCapacity>,
}

fn default_schema_v1() -> u32 {
    1
}

fn default_prio() -> i64 {
    2
}

#[derive(Clone, Debug, Deserialize)]
struct SnapshotExecutorMeta {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct SnapshotSourceMeta {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct SnapshotItem {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    stage: String,
    #[serde(default)]
    raw_status: Option<String>,
    #[serde(default = "default_prio")]
    priority: i64,
    #[serde(default)]
    created_ms: i64,
    #[serde(default)]
    stage_entered_ms: Option<i64>,
    #[serde(default)]
    updated_at_ms: i64,
    #[serde(default)]
    landed_ms: Option<i64>,
    #[serde(default)]
    batch_tier: Option<String>,
    #[serde(default)]
    change_ref: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    handoff_key: Option<String>,
    #[serde(default)]
    blocked_reason: Option<String>,
    #[serde(default)]
    parked_reason: Option<String>,
    #[serde(default)]
    blocker: Option<impromptu_tasks::TaskBlocker>,
    #[serde(default)]
    transitions: Vec<SnapshotTransition>,
}

#[derive(Clone, Debug, Deserialize)]
struct SnapshotTransition {
    at_ms: i64,
    stage: String,
}

fn is_generic_channel(ch: &str) -> bool {
    matches!(ch.trim().to_ascii_lowercase().as_str(), "" | "main" | "general")
}

fn task_is_in_flywheel_scope(
    node: &Node,
    feedback_channel: &str,
    fb_ch_tag: &str,
    fb_dedicated: bool,
    source_channels: &HashSet<String>,
    bound_task_ids: &HashSet<String>,
) -> bool {
    if bound_task_ids.contains(&node.id) {
        return true;
    }
    if node.tags.iter().any(|t| {
        t == "flywheel"
            || t == "flywheel_task_root"
            || t == "channel:imp::flywheel"
            || (fb_dedicated && t == fb_ch_tag)
            || t.strip_prefix("channel:")
                .is_some_and(|ch| source_channels.contains(ch))
    }) {
        return true;
    }
    if let Some(ch) = node.body.get("channel").and_then(Value::as_str) {
        if ch == "imp::flywheel"
            || (fb_dedicated && ch == feedback_channel)
            || source_channels.contains(ch)
            || (ch == feedback_channel && node.tags.iter().any(|t| t == "feedback"))
        {
            return true;
        }
    }
    node.body.get("flywheel").and_then(Value::as_bool) == Some(true)
}

fn infer_store_task_source(
    node: &Node,
    feedback_channel: &str,
    binding_source: Option<&str>,
    include_all_tasks: bool,
) -> (String, String) {
    if let Some(src) = binding_source.filter(|s| !s.is_empty()) {
        return (src.to_ascii_lowercase(), title_case_id(src));
    }
    if let Some(src) = node
        .body
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return (src.to_ascii_lowercase(), title_case_id(src));
    }
    if node.tags.iter().any(|t| t == "feedback")
        || node
            .body
            .get("description")
            .and_then(Value::as_str)
            .is_some_and(|d| d.contains("in-app feedback") || d.contains("Feedback:"))
    {
        return ("feedback".to_string(), "Feedback".to_string());
    }
    let ch = node
        .body
        .get("channel")
        .and_then(Value::as_str)
        .or_else(|| include_all_tasks.then(|| node.tag_value("channel:")).flatten())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(feedback_channel);
    (ch.to_ascii_lowercase(), ch.to_string())
}

const MAX_EXACT_F64_INT: f64 = (1_i64 << 53) as f64;

/// Parses the first strictly positive epoch-millisecond timestamp from `keys`,
/// accepting JSON integers and exact integral floats up to `2^53`.
fn parse_ms_field(body: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|k| {
        let v = body.get(*k)?;
        if let Some(ts) = v.as_i64() {
            return (ts > 0).then_some(ts);
        }
        let f = v.as_f64()?;
        (f.is_finite() && f > 0.0 && f <= MAX_EXACT_F64_INT && f.fract() == 0.0)
            .then_some(f as i64)
    })
}

fn normalize_transitions(
    mut raw: Vec<TransitionPoint>,
    created_ms: i64,
    final_stage: PipelineStage,
    final_at_ms: i64,
) -> Vec<TransitionPoint> {
    raw.sort_by_key(|t| t.at_ms);
    let mut deduped = Vec::with_capacity(raw.len() + 2);
    if raw.is_empty() {
        deduped.push(TransitionPoint {
            at_ms: created_ms.min(final_at_ms),
            stage: PipelineStage::Queued,
        });
    } else if created_ms > 0 && created_ms <= final_at_ms && raw[0].at_ms > created_ms {
        deduped.push(TransitionPoint {
            at_ms: created_ms,
            stage: PipelineStage::Queued,
        });
    }
    for tp in raw {
        if deduped.last().is_none_or(|last| last.stage != tp.stage) {
            deduped.push(tp);
        }
    }
    if deduped.last().is_none_or(|last| last.stage != final_stage) {
        let last_ms = deduped.last().map(|t| t.at_ms).unwrap_or(created_ms);
        deduped.push(TransitionPoint {
            at_ms: final_at_ms.max(last_ms),
            stage: final_stage,
        });
    }
    deduped
}

fn is_task_stopped(node: &Node, status_raw: &str) -> bool {
    super::is_task_stopped_node(node, status_raw)
}

fn task_node_is_terminal(node: &Node) -> bool {
    if node.deleted {
        return true;
    }
    let status = node
        .tag_value("status:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| node.body.get("status").and_then(Value::as_str))
        .unwrap_or("todo");
    is_task_hard_terminal(status)
        || matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "resolved" | "superseded" | "wontfix" | "duplicate"
        )
}

fn classify_store_queued_bucket(
    node: &Node,
    status_raw: &str,
    has_active_typed_dep: bool,
    dispatch_parked: bool,
    blocker: Option<&impromptu_tasks::TaskBlocker>,
) -> QueuedBucket {
    use impromptu_tasks::BlockerCategory;
    if is_task_stopped(node, status_raw) {
        return QueuedBucket::Stopped;
    }
    let task_marked_parked = dispatch_parked
        || node
            .body
            .get("circuit_open")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || node
            .tags
            .iter()
            .any(|t| t == "parked" || t == "circuit-open");
    if task_marked_parked || status_raw.eq_ignore_ascii_case("awaiting_trust") {
        return QueuedBucket::AttentionBlocked;
    }
    if let Some(b) = blocker {
        match b.category {
            BlockerCategory::Waiting
            | BlockerCategory::Failure
            | BlockerCategory::Parked
            | BlockerCategory::Other => return QueuedBucket::AttentionBlocked,
            // Typed `depends_on` waits are healthy `dag_waiting`; prose-only task blockers
            // lacking an active typed `depends_on` edge are stranded (`specs/flywheel.md` §2.2).
            BlockerCategory::Dependency if !has_active_typed_dep => {
                return QueuedBucket::AttentionBlocked;
            }
            BlockerCategory::Dependency => return QueuedBucket::DagWaiting,
        }
    }
    if has_active_typed_dep {
        return QueuedBucket::DagWaiting;
    }
    if status_raw.eq_ignore_ascii_case("blocked") {
        return QueuedBucket::AttentionBlocked;
    }
    QueuedBucket::Ready
}

fn classify_snapshot_queued_bucket(
    raw_status: &str,
    blocker: Option<&impromptu_tasks::TaskBlocker>,
) -> QueuedBucket {
    use impromptu_tasks::BlockerCategory;
    if raw_status.eq_ignore_ascii_case("stopped") {
        return QueuedBucket::Stopped;
    }
    if raw_status.eq_ignore_ascii_case("awaiting_trust") {
        return QueuedBucket::AttentionBlocked;
    }
    if let Some(b) = blocker {
        return match b.category {
            BlockerCategory::Dependency => QueuedBucket::DagWaiting,
            BlockerCategory::Waiting
            | BlockerCategory::Failure
            | BlockerCategory::Parked
            | BlockerCategory::Other => QueuedBucket::AttentionBlocked,
        };
    }
    if raw_status.eq_ignore_ascii_case("blocked") {
        return QueuedBucket::AttentionBlocked;
    }
    QueuedBucket::Ready
}

fn build_active_health_alerts(
    cfg: &ParsedFlywheelConfig,
    snapshots: &BTreeMap<String, Value>,
) -> (Vec<HealthSuiteAlert>, usize, usize) {
    let mut alerts = Vec::new();
    let mut active_count = 0usize;
    let mut clean_count = 0usize;
    for cs in &cfg.health_suites {
        if !cs.enabled {
            continue;
        }
        active_count += 1;
        let Some(snap) = snapshots.get(&cs.id) else {
            continue;
        };
        let status = non_empty_str(snap, "last_status").unwrap_or("pending");
        let last_error = non_empty_str(snap, "last_error");
        let last_run_at_ms = snap
            .get("last_run_at_ms")
            .and_then(Value::as_i64)
            .filter(|&t| t > 0);
        let is_blocking_gate = cs.gate.eq_ignore_ascii_case("blocking");
        let is_run_error = status.eq_ignore_ascii_case("error")
            || status.eq_ignore_ascii_case("run_error")
            || (status.eq_ignore_ascii_case("timeout"));
        let is_blocking_fail = is_blocking_gate
            && (status.eq_ignore_ascii_case("fail") || status.eq_ignore_ascii_case("failed"));
        if is_run_error || is_blocking_fail {
            let reason = last_error.map(str::to_string).unwrap_or_else(|| {
                if is_run_error {
                    format!("Health suite '{}' failed to execute ({status})", cs.label)
                } else {
                    format!("Blocking health gate '{}' failed", cs.label)
                }
            });
            alerts.push(HealthSuiteAlert {
                suite_id: cs.id.clone(),
                label: cs.label.clone(),
                blocking: true,
                reason,
                last_run_at_ms,
            });
        } else if status.eq_ignore_ascii_case("pass") || status.eq_ignore_ascii_case("passed") {
            clean_count += 1;
        }
    }
    (alerts, active_count, clean_count)
}

pub(super) fn assemble_base_snapshot(
    cfg: &ParsedFlywheelConfig,
    nodes: &CachedStoreNodes,
    event_index: &EventTimelineIndex,
    generation: u64,
    warming: bool,
    now_ms: i64,
) -> FlywheelBaseSnapshot {
    assemble_base_snapshot_scoped(cfg, nodes, event_index, generation, warming, now_ms, false)
}

pub(super) fn assemble_base_snapshot_scoped(
    cfg: &ParsedFlywheelConfig,
    nodes: &CachedStoreNodes,
    event_index: &EventTimelineIndex,
    generation: u64,
    warming: bool,
    now_ms: i64,
    include_all_tasks: bool,
) -> FlywheelBaseSnapshot {
    let mut bound_task_ids = HashSet::new();
    let mut binding_by_task: HashMap<String, (String, String, Option<String>)> = HashMap::new();
    let mut bindings = Vec::with_capacity(nodes.bindings.len());
    for b in nodes.bindings.values() {
        let execution_terminal = b
            .execution_id
            .as_deref()
            .and_then(|tid| nodes.binding_tasks.get(tid))
            .is_some_and(|t| t.terminal);
        bindings.push(BindingSnapshotEntry {
            binding_id: b.binding_id.clone(),
            title: b.title.clone(),
            source_id: b.source_id.clone(),
            suite_id: b.health_suite.clone(),
            executor_id: b.executor_id.clone(),
            execution_id: b.execution_id.clone(),
            expected_revision: (!b.expected_revision.trim().is_empty())
                .then(|| b.expected_revision.clone()),
            execution_terminal,
            priority: b.priority,
            created_at_ms: b.created_at_ms,
            updated_at_ms: b.updated_at_ms,
            triage: b.triage,
        });
        if let Some(ref tid) = b.execution_id {
            bound_task_ids.insert(tid.clone());
            if let (Some(ref e), Some(ref s)) = (&b.executor_id, &b.source_id) {
                binding_by_task.insert(tid.clone(), (e.clone(), s.clone(), b.dedup_key.clone()));
            }
        }
    }
    let next_defer_expiry_ms = next_binding_defer_expiry_ms(&nodes.bindings, now_ms);

    // Reverse dependency fan-out: count non-terminal downstream tasks blocked by each task ID.
    let mut blocks_count_by_task: HashMap<&str, usize> = HashMap::new();
    for (src_id, deps) in &nodes.task_deps {
        if nodes
            .tasks
            .get(src_id)
            .is_none_or(task_node_is_terminal)
        {
            continue;
        }
        for dep_id in deps {
            if dep_id != src_id {
                *blocks_count_by_task.entry(dep_id.as_str()).or_insert(0) += 1;
            }
        }
    }

    let mut executor_meta: BTreeMap<String, ExecutorMeta> = BTreeMap::new();
    for ce in cfg.executors.iter().filter(|e| e.enabled) {
        executor_meta.insert(
            ce.id.clone(),
            ExecutorMeta {
                label: ce.label.clone(),
                kind: ce.kind.clone(),
                enabled: ce.enabled,
                stack_layer: ce.stack_layer.clone(),
                shadowed_layers: ce.shadowed_layers.clone(),
                available: true,
                is_local_store: true,
                updated_at_ms: Some(now_ms),
                lane_health: None,
            },
        );
    }
    let mut source_meta: BTreeMap<String, SourceMeta> = BTreeMap::new();
    let mut source_channels = HashSet::new();
    for cs in cfg.sources.iter().filter(|s| s.enabled) {
        source_meta.insert(
            cs.id.clone(),
            SourceMeta {
                label: cs.label.clone(),
                kind: cs.kind.clone(),
                triage: cs.triage.clone(),
                executor: cs.executor.clone(),
                enabled: cs.enabled,
                stack_layer: cs.stack_layer.clone(),
                shadowed_layers: cs.shadowed_layers.clone(),
            },
        );
        if let Some(ref ch) = cs.channel {
            if !is_generic_channel(ch) {
                source_channels.insert(ch.clone());
            }
        }
    }

    let default_store_exec_id = cfg
        .executors
        .iter()
        .find(|e| e.enabled && (e.kind == DEFAULT_LOCAL_EXECUTOR_ID || e.id == DEFAULT_LOCAL_EXECUTOR_ID))
        .or_else(|| cfg.executors.iter().find(|e| e.enabled))
        .map(|e| e.id.clone())
        .unwrap_or_else(|| DEFAULT_LOCAL_EXECUTOR_ID.to_string());
    let default_store_exec_label = executor_meta
        .get(&default_store_exec_id)
        .map(|m| m.label.clone())
        .unwrap_or_else(|| {
            if default_store_exec_id == DEFAULT_LOCAL_EXECUTOR_ID {
                DEFAULT_LOCAL_EXECUTOR_LABEL.to_string()
            } else {
                title_case_id(&default_store_exec_id)
            }
        });

    let fb_dedicated = !is_generic_channel(&cfg.feedback_channel);
    let fb_ch_tag = format!("channel:{}", cfg.feedback_channel);
    let mut items = Vec::with_capacity(nodes.tasks.len());
    let mut seen_item_keys = HashSet::with_capacity(nodes.tasks.len());

    for node in nodes.tasks.values() {
        if node.deleted
            || (include_all_tasks
                && (impromptu_tasks::has_tag(&node.tags, impromptu_tasks::TAG_SUPERSEDED)
                    || super::is_task_container_cached(node, &nodes.task_children, &nodes.tasks)))
            || (!include_all_tasks
                && !task_is_in_flywheel_scope(
                    node,
                    &cfg.feedback_channel,
                    &fb_ch_tag,
                    fb_dedicated,
                    &source_channels,
                    &bound_task_ids,
                ))
        {
            continue;
        }
        let binding = binding_by_task.get(&node.id);
        let exec_id = node
            .body
            .get("executor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .or_else(|| binding.map(|b| b.0.clone()))
            .unwrap_or_else(|| default_store_exec_id.clone());
        let exec_label = executor_meta
            .get(&exec_id)
            .map(|m| m.label.clone())
            .unwrap_or_else(|| {
                if exec_id == default_store_exec_id {
                    default_store_exec_label.clone()
                } else {
                    title_case_id(&exec_id)
                }
            });
        executor_meta.entry(exec_id.clone()).or_insert_with(|| ExecutorMeta {
            label: exec_label.clone(),
            kind: "store".to_string(),
            enabled: true,
            stack_layer: None,
            shadowed_layers: Vec::new(),
            available: true,
            is_local_store: true,
            updated_at_ms: Some(now_ms),
            lane_health: None,
        });

        let (src_id, src_label) = infer_store_task_source(
            node,
            &cfg.feedback_channel,
            binding.map(|b| b.1.as_str()),
            include_all_tasks,
        );
        source_meta
            .entry(src_id.clone())
            .or_insert_with(|| SourceMeta {
                label: src_label.clone(),
                kind: "store".to_string(),
                triage: "manual".to_string(),
                executor: exec_id.clone(),
                enabled: true,
                stack_layer: None,
                shadowed_layers: Vec::new(),
            });

        let status_raw = node
            .tag_value("status:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| node.body.get("status").and_then(Value::as_str))
            .unwrap_or("todo");
        let tag_refs: Vec<&str> = node.tags.iter().map(String::as_str).collect();
        let resolution = extract_resolution(&node.body, &tag_refs);
        let has_submitted = impromptu_swarm::extract_submitted_change_id(&node.body).is_some();
        let final_stage = classify_store_stage(status_raw, has_submitted, resolution.as_deref());

        let ev_hist = event_index.tasks.get(&node.id);
        let created_ms = parse_ms_field(&node.body, &["created_ms", "created_at_ms", "created_at"])
            .or_else(|| ev_hist.and_then(|h| h.created_at_ms))
            .unwrap_or(node.updated_at);
        let updated_at_ms =
            parse_ms_field(&node.body, &["updated_at_ms", "updated_ms", "updated_at"])
                .unwrap_or(node.updated_at)
                .max(node.updated_at);

        let mut raw_tp: Vec<TransitionPoint> = ev_hist
            .map(|h| {
                h.transitions
                    .iter()
                    .map(|&(at_ms, stage)| TransitionPoint { at_ms, stage })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(sub_at) = parse_ms_field(&node.body, &["submitted_at_ms", "submitted_cl_at_ms"])
        {
            raw_tp.push(TransitionPoint {
                at_ms: sub_at,
                stage: PipelineStage::Submitted,
            });
        }
        let landed_ms = (final_stage == PipelineStage::Landed).then(|| {
            parse_ms_field(&node.body, &["landed_at_ms", "promoted_at_ms", "completed_at_ms"])
                .or_else(|| ev_hist.and_then(|h| h.promoted_at_ms))
                .unwrap_or(updated_at_ms)
        });
        let is_done_status = matches!(
            status_raw.trim().to_ascii_lowercase().as_str(),
            "done" | "resolved"
        );
        let (closed_no_change_reason, closed_no_change_ms) =
            if is_done_status && final_stage == PipelineStage::Cancelled {
                let reason = resolution
                    .clone()
                    .unwrap_or_else(|| "no_code".to_string());
                let closed_ms = parse_ms_field(
                    &node.body,
                    &[
                        "closed_at_ms",
                        "resolved_at_ms",
                        "landed_at_ms",
                        "completed_at_ms",
                        "promoted_at_ms",
                    ],
                )
                .unwrap_or(updated_at_ms);
                (Some(reason), Some(closed_ms))
            } else {
                (None, None)
            };
        let final_at_ms = landed_ms.or(closed_no_change_ms).unwrap_or(updated_at_ms);
        let transitions = normalize_transitions(raw_tp, created_ms, final_stage, final_at_ms);
        let stage_entered_ms = transitions.last().map_or(updated_at_ms, |t| t.at_ms);
        let batch_tier = event_index
            .batch_tiers_by_task
            .get(&node.id)
            .copied()
            .or_else(|| ev_hist.and_then(|h| h.batch_tier))
            .unwrap_or_else(|| infer_batch_tier_from_tags_or_scopes(&node.tags, &node.body));
        let change_ref = impromptu_swarm::extract_submitted_change_id(&node.body)
            .or_else(|| impromptu_swarm::extract_pending_change_id(&node.body));
        let title = node
            .body
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&node.id)
            .to_string();
        let priority = node
            .tag_value("priority:")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .or_else(|| node.body.get("priority").and_then(Value::as_i64))
            .unwrap_or(2);

        let raw_dep_ids = nodes
            .task_deps
            .get(&node.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let filtered_dep_ids: Vec<String>;
        let dep_ids = if nodes.tasks_truncated && !raw_dep_ids.is_empty() {
            filtered_dep_ids = raw_dep_ids
                .iter()
                .filter(|id| nodes.tasks.contains_key(id.as_str()))
                .cloned()
                .collect();
            filtered_dep_ids.as_slice()
        } else {
            raw_dep_ids
        };
        let blocker = if final_stage.is_active() {
            crate::api_tasks::project_node_blocker(
                node,
                status_raw.eq_ignore_ascii_case("awaiting_trust"),
                dep_ids,
                &nodes.tasks,
                false,
            )
        } else {
            None
        };

        let owner = node
            .body
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let has_active_typed_dep = dep_ids.iter().any(|did| {
            nodes
                .tasks
                .get(did)
                .is_some_and(|dn| !task_node_is_terminal(dn))
        });
        let dispatch_parked = final_stage.is_active()
            && (super::is_task_actively_dispatch_parked(node, &nodes.state.dispatch_parked_ids)
                || (include_all_tasks && super::is_task_explicitly_parked(node, status_raw)));
        let queued_bucket = (final_stage == PipelineStage::Queued).then(|| {
            classify_store_queued_bucket(
                node,
                status_raw,
                has_active_typed_dep,
                dispatch_parked,
                blocker.as_ref(),
            )
        });
        let conflict_peeled = matches!(
            final_stage,
            PipelineStage::Queued | PipelineStage::Working | PipelineStage::InReview
        ) && queued_bucket != Some(QueuedBucket::Stopped)
            && event_index
                .peeled_task_at_ms
                .get(&node.id)
                .is_some_and(|&peeled_ms| {
                    !transitions.iter().any(|tp| {
                        tp.at_ms > peeled_ms && super::is_post_peel_clearing_stage(tp.stage)
                    })
                });
        let blocks_count = blocks_count_by_task
            .get(node.id.as_str())
            .copied()
            .unwrap_or(0);

        seen_item_keys.insert((exec_id.clone(), node.id.clone()));
        items.push(CanonicalItem {
            id: node.id.clone(),
            title,
            owner,
            executor_id: exec_id,
            executor_label: exec_label,
            source_id: src_id,
            source_label: src_label,
            stage: final_stage,
            raw_status: status_raw.to_string(),
            priority,
            created_ms,
            stage_entered_ms,
            updated_at_ms,
            landed_ms,
            closed_no_change_reason,
            closed_no_change_ms,
            queued_bucket,
            dispatch_parked,
            conflict_peeled,
            blocks_count,
            batch_tier,
            change_ref,
            url: Some(if include_all_tasks {
                format!("/?view=tasks&tab=pipeline&task={}", node.id)
            } else {
                format!("/?view=tasks&task={}", node.id)
            }),
            dedup_key: binding.and_then(|b| b.2.clone()),
            blocker,
            transitions,
        });
    }

    let mut executor_capacity = HashMap::new();
    for snode in nodes.snapshots.values() {
        if snode.deleted {
            continue;
        }
        let Ok(snap) = SnapshotPayload::deserialize(&snode.body) else {
            continue;
        };
        if snap.schema_version != 1 || snap.executor.id.trim().is_empty() {
            continue;
        }
        let exec_id = snap.executor.id.trim().to_ascii_lowercase();
        if let Some(cap) = snap.capacity {
            executor_capacity.insert(exec_id.clone(), cap);
        }
        let exec_label = snap
            .executor
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| title_case_id(&exec_id));
        let exec_kind = snap
            .executor
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("external")
            .to_ascii_lowercase();
        let snap_updated_ms = snap.updated_at_ms.unwrap_or(snode.updated_at);
        let prior_prov = executor_meta
            .get(&exec_id)
            .map(|m| (m.enabled, m.stack_layer.clone(), m.shadowed_layers.clone()));
        executor_meta.insert(
            exec_id.clone(),
            ExecutorMeta {
                label: exec_label.clone(),
                kind: exec_kind,
                enabled: prior_prov.as_ref().is_none_or(|p| p.0),
                stack_layer: prior_prov.as_ref().and_then(|p| p.1.clone()),
                shadowed_layers: prior_prov.map(|p| p.2).unwrap_or_default(),
                available: true,
                is_local_store: false,
                updated_at_ms: Some(snap_updated_ms),
                lane_health: snap.lane_health,
            },
        );
        let mut snap_source_labels = HashMap::new();
        for src in &snap.sources {
            let sid = src.id.trim().to_ascii_lowercase();
            if sid.is_empty() {
                continue;
            }
            let slabel = src
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| title_case_id(&sid));
            let skind = src
                .kind
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("external")
                .to_ascii_lowercase();
            snap_source_labels.insert(sid.clone(), slabel.clone());
            source_meta.entry(sid).or_insert_with(|| SourceMeta {
                label: slabel,
                kind: skind,
                triage: "manual".to_string(),
                executor: exec_id.clone(),
                enabled: true,
                stack_layer: None,
                shadowed_layers: Vec::new(),
            });
        }

        for si in snap.items {
            let id = si.id.trim();
            if id.is_empty() || seen_item_keys.contains(&(exec_id.clone(), id.to_string())) {
                continue;
            }
            let Some(stage) = PipelineStage::parse(&si.stage) else {
                continue;
            };
            let src_id = si
                .source
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| exec_id.clone());
            let src_label = snap_source_labels
                .get(&src_id)
                .cloned()
                .or_else(|| source_meta.get(&src_id).map(|m| m.label.clone()))
                .unwrap_or_else(|| title_case_id(&src_id));
            source_meta
                .entry(src_id.clone())
                .or_insert_with(|| SourceMeta {
                    label: src_label.clone(),
                    kind: "external".to_string(),
                    triage: "manual".to_string(),
                    executor: exec_id.clone(),
                    enabled: true,
                    stack_layer: None,
                    shadowed_layers: Vec::new(),
                });

            let updated_ms = if si.updated_at_ms > 0 { si.updated_at_ms } else { snap_updated_ms };
            let created_ms = if si.created_ms > 0 { si.created_ms } else { updated_ms };
            let landed_ms = (stage == PipelineStage::Landed).then(|| si.landed_ms.unwrap_or(updated_ms));
            let raw_tp = si
                .transitions
                .into_iter()
                .filter_map(|t| {
                    PipelineStage::parse(&t.stage).map(|st| TransitionPoint { at_ms: t.at_ms, stage: st })
                })
                .collect();
            let transitions =
                normalize_transitions(raw_tp, created_ms, stage, landed_ms.unwrap_or(updated_ms));
            let stage_entered_ms = si
                .stage_entered_ms
                .or_else(|| transitions.last().map(|t| t.at_ms))
                .unwrap_or(updated_ms);
            let batch_tier = si.batch_tier.as_deref().map_or(BatchTier::Other, BatchTier::parse);
            let raw_status = si.raw_status.unwrap_or_else(|| stage.as_str().to_string());
            let blocker = si.blocker.or_else(|| {
                let is_blk = raw_status.eq_ignore_ascii_case("blocked");
                let is_trust = raw_status.eq_ignore_ascii_case("awaiting_trust");
                if !stage.is_active() || (!is_blk && !is_trust) {
                    return None;
                }
                impromptu_tasks::resolve_task_blocker(&impromptu_tasks::BlockerInput {
                    status: if is_blk {
                        impromptu_tasks::TaskStatus::Blocked
                    } else {
                        impromptu_tasks::TaskStatus::Todo
                    },
                    awaiting_trust: is_trust,
                    blocked_reason: si.blocked_reason.as_deref(),
                    parked_reason: si.parked_reason.as_deref(),
                    ..Default::default()
                })
            });
            seen_item_keys.insert((exec_id.clone(), id.to_string()));
            let raw_lc = raw_status.trim().to_ascii_lowercase();
            let (closed_no_change_reason, closed_no_change_ms) = if stage
                == PipelineStage::Cancelled
                && matches!(
                    raw_lc.as_str(),
                    "done"
                        | "resolved"
                        | "already_shipped"
                        | "no_code"
                        | "no_change"
                        | "duplicate"
                        | "superseded"
                        | "wontfix"
                )
            {
                let reason = match raw_lc.as_str() {
                    "done" | "resolved" => "no_code".to_string(),
                    other => other.to_string(),
                };
                (Some(reason), Some(updated_ms))
            } else {
                (None, None)
            };
            let queued_bucket = (stage == PipelineStage::Queued)
                .then(|| classify_snapshot_queued_bucket(&raw_status, blocker.as_ref()));
            items.push(CanonicalItem {
                id: id.to_string(),
                title: if si.title.trim().is_empty() { id.to_string() } else { si.title },
                owner: None,
                executor_id: exec_id.clone(),
                executor_label: exec_label.clone(),
                source_id: src_id,
                source_label: src_label,
                stage,
                raw_status,
                priority: si.priority,
                created_ms,
                stage_entered_ms,
                updated_at_ms: updated_ms,
                landed_ms,
                closed_no_change_reason,
                closed_no_change_ms,
                queued_bucket,
                dispatch_parked: false,
                conflict_peeled: false,
                blocks_count: 0,
                batch_tier,
                change_ref: si.change_ref,
                url: si.url,
                dedup_key: si.handoff_key,
                blocker,
                transitions,
            });
        }
    }

    let mut dedup_winners: HashMap<String, usize> = HashMap::new();
    let mut drop_indices: HashSet<usize> = HashSet::new();
    for (idx, it) in items.iter().enumerate() {
        let Some(ref key) = it.dedup_key else { continue };
        if let Some(&prev_idx) = dedup_winners.get(key) {
            let prev = &items[prev_idx];
            if (it.stage.dedup_rank(), it.updated_at_ms)
                > (prev.stage.dedup_rank(), prev.updated_at_ms)
            {
                drop_indices.insert(prev_idx);
                dedup_winners.insert(key.clone(), idx);
            } else {
                drop_indices.insert(idx);
            }
        } else {
            dedup_winners.insert(key.clone(), idx);
        }
    }
    if !drop_indices.is_empty() {
        let mut keep_idx = 0;
        items.retain(|_| {
            let keep = !drop_indices.contains(&keep_idx);
            keep_idx += 1;
            keep
        });
    }

    let active_prep = nodes
        .state
        .merge_active_prep
        .clone()
        .or_else(|| nodes.state.promote_active_prep.clone());
    let (health_alerts, active_suites_count, clean_suites_count) =
        build_active_health_alerts(cfg, &nodes.health_snapshots);
    let mut recovery_timestamps_ms = event_index.recovery_timestamps_ms.clone();
    if let Some(reset_ms) = nodes.state.dispatch.last_reset_at_ms {
        push_recovery_timestamp(&mut recovery_timestamps_ms, reset_ms);
    }
    FlywheelBaseSnapshot {
        generation,
        warming,
        truncated: nodes.tasks_truncated || nodes.bindings_truncated || event_index.truncated,
        default_store_exec_id,
        worker_pool_max: cfg.worker_pool_max,
        executor_meta,
        executor_capacity,
        source_meta,
        configured_executors: cfg.executors.clone(),
        configured_sources: cfg.sources.clone(),
        items,
        bindings,
        triage_floors: nodes.triage_floors,
        next_defer_expiry_ms,
        dispatch: nodes.state.dispatch.clone(),
        last_promoted_rev: nodes.state.promote_rev.or(event_index.last_promoted_rev),
        last_promoted_binary_rev: nodes.state.promote_binary_rev,
        active_prep,
        train_health: nodes.state.train_health.clone(),
        health_alerts,
        active_suites_count,
        clean_suites_count,
        recovery_timestamps_ms,
        merge_train_events: event_index.merge_train_events.clone(),
    }
}

const MAX_HEALTH_GATE_SUMMARIES: usize = 24;

struct SuiteHeader<'a> {
    sid: &'a str,
    label: &'a str,
    description: Option<&'a str>,
    kind: Value,
    gate: Value,
    enabled: bool,
    configured: bool,
    schedule_cron: Option<&'a str>,
    trigger_paths: &'a [String],
    ratchet_file: Option<&'a str>,
    timeout_secs: Option<u64>,
}

fn violation_severity_rank(v: &Value) -> u8 {
    match v.get("severity").and_then(Value::as_str).map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("error") => 0,
        Some(s) if s.eq_ignore_ascii_case("warning") || s.eq_ignore_ascii_case("warn") => 1,
        Some(s) if s.eq_ignore_ascii_case("info") => 2,
        _ => 3,
    }
}

#[derive(Default)]
struct SuiteResolutionIndex<'a> {
    by_id: HashMap<&'a str, &'a BindingSummary>,
    by_fingerprint: HashMap<&'a str, &'a BindingSummary>,
    by_rule: HashMap<&'a str, &'a BindingSummary>,
    ratchet: Option<&'a BindingSummary>,
}

fn prefer_binding<'a>(cur: Option<&'a BindingSummary>, cand: &'a BindingSummary) -> &'a BindingSummary {
    match cur {
        Some(prev) if (prev.updated_at_ms, prev.binding_id.as_str()) >= (cand.updated_at_ms, cand.binding_id.as_str()) => prev,
        _ => cand,
    }
}

fn project_binding_resolution(
    b: &BindingSummary,
    binding_tasks: &HashMap<String, LinkedTaskSummary>,
    now_ms: i64,
) -> Option<Value> {
    let (triage_status, deferred_until_ms) = match b.triage {
        BindingTriageKind::Pending => ("pending", None),
        BindingTriageKind::DeferredUntil(until) if now_ms >= until => ("pending", Some(until)),
        BindingTriageKind::DeferredUntil(until) => ("deferred", Some(until)),
        BindingTriageKind::DeferredOpen => ("deferred", None),
        BindingTriageKind::Fixing => ("accepted", None),
        BindingTriageKind::Dismissed => ("rejected", None),
        BindingTriageKind::Resolved => return None,
    };
    let mut obj = serde_json::Map::with_capacity(10);
    obj.insert("binding_id".into(), Value::String(b.binding_id.clone()));
    obj.insert("triage_status".into(), Value::String(triage_status.to_string()));
    if !b.expected_revision.is_empty() {
        obj.insert(
            "expected_revision".into(),
            Value::String(b.expected_revision.clone()),
        );
    }
    if let Some(ref tid) = b.execution_id {
        obj.insert("task_id".into(), Value::String(tid.clone()));
        if let Some(task) = binding_tasks.get(tid) {
            obj.insert("task_status".into(), Value::String(task.status.clone()));
            if let Some(ref owner) = task.owner {
                obj.insert("task_owner".into(), Value::String(owner.clone()));
            }
            if let Some(ref cref) = task.change_ref {
                obj.insert("change_ref".into(), Value::String(cref.clone()));
            }
        }
    }
    if let Some(until) = deferred_until_ms {
        obj.insert("deferred_until_ms".into(), Value::from(until));
    }
    if let Some(ref reason) = b.reason {
        obj.insert("reason".into(), Value::String(reason.clone()));
    }
    if let Some(ref by) = b.triaged_by {
        obj.insert("triaged_by".into(), Value::String(by.clone()));
    }
    Some(Value::Object(obj))
}

fn resolve_violation_binding<'a>(
    sid: &str,
    v: &Value,
    idx: &SuiteResolutionIndex<'a>,
) -> Option<&'a BindingSummary> {
    if let Some(bid) = non_empty_str(v, "binding_id") {
        if let Some(&b) = idx.by_id.get(bid) {
            return Some(b);
        }
    }
    if let Some(fp) = non_empty_str(v, "fingerprint") {
        if let Some(&b) = idx.by_fingerprint.get(fp) {
            return Some(b);
        }
    }
    if violation_severity_rank(v) == 0 {
        let rule_key = non_empty_str(v, "gate_id").unwrap_or(sid);
        if let Some(&b) = idx.by_rule.get(rule_key) {
            return Some(b);
        }
    }
    None
}

fn summarize_violations(
    sid: &str,
    raw: &[Value],
    res_idx: Option<&SuiteResolutionIndex<'_>>,
    binding_tasks: &HashMap<String, LinkedTaskSummary>,
    now_ms: i64,
    detail_full: bool,
) -> (Value, Value, Value) {
    let mut totals = [0usize; 3];
    let mut by_gate: BTreeMap<String, [usize; 4]> = BTreeMap::new();
    for v in raw {
        let rank = violation_severity_rank(v);
        if (rank as usize) < 3 {
            totals[rank as usize] += 1;
        }
        let gate = v
            .get("gate_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("general");
        let entry = by_gate.entry(gate.to_string()).or_default();
        entry[0] += 1;
        if (rank as usize) < 3 {
            entry[rank as usize + 1] += 1;
        }
    }
    let mut gate_rows: Vec<(String, [usize; 4])> = by_gate.into_iter().collect();
    gate_rows.sort_by(|a, b| {
        b.1[1]
            .cmp(&a.1[1])
            .then_with(|| b.1[2].cmp(&a.1[2]))
            .then_with(|| b.1[0].cmp(&a.1[0]))
            .then_with(|| a.0.cmp(&b.0))
    });
    if !detail_full && gate_rows.len() > MAX_HEALTH_GATE_SUMMARIES {
        gate_rows.truncate(MAX_HEALTH_GATE_SUMMARIES);
    }
    let gates = Value::Array(
        gate_rows
            .into_iter()
            .map(|(gate_id, c)| {
                let rule_lookup = if gate_id == "general" { sid } else { gate_id.as_str() };
                let resolution = (c[1] > 0)
                    .then(|| {
                        res_idx
                            .and_then(|ix| {
                                ix.by_rule
                                    .get(gate_id.as_str())
                                    .or_else(|| ix.by_rule.get(rule_lookup))
                                    .copied()
                            })
                            .and_then(|b| project_binding_resolution(b, binding_tasks, now_ms))
                    })
                    .flatten();
                let mut row = json!({
                    "gate_id": gate_id,
                    "total": c[0],
                    "error": c[1],
                    "warning": c[2],
                    "info": c[3],
                });
                if let (Some(res), Some(obj)) = (resolution, row.as_object_mut()) {
                    obj.insert("resolution".into(), res);
                }
                row
            })
            .collect(),
    );
    let mut ordered: Vec<&Value> = raw.iter().collect();
    ordered.sort_by_key(|v| violation_severity_rank(v));
    let limit = if detail_full {
        ordered.len()
    } else {
        MAX_HEALTH_VIOLATIONS_PREVIEW
    };
    let preview = Value::Array(
        ordered
            .into_iter()
            .take(limit)
            .map(|v| {
                let mut out = v.clone();
                if let Some(res) = res_idx
                    .and_then(|ix| resolve_violation_binding(sid, v, ix))
                    .and_then(|b| project_binding_resolution(b, binding_tasks, now_ms))
                {
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("resolution".into(), res);
                    }
                }
                out
            })
            .collect(),
    );
    let counts = json!({
        "error": totals[0],
        "warning": totals[1],
        "info": totals[2],
    });
    (preview, counts, gates)
}

fn non_empty_str<'a>(snap: &'a Value, key: &str) -> Option<&'a str> {
    snap.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn slim_history_point(pt: &Value) -> Value {
    let Some(obj) = pt.as_object() else {
        return pt.clone();
    };
    let mut out = serde_json::Map::with_capacity(obj.len());
    for (k, v) in obj {
        if k != "metric_values" {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

fn format_suite_snapshot(
    hdr: SuiteHeader<'_>,
    snap: &Value,
    triage_counts: FlywheelTriageCounts,
    res_idx: Option<&SuiteResolutionIndex<'_>>,
    binding_tasks: &HashMap<String, LinkedTaskSummary>,
    now_ms: i64,
    detail_full: bool,
) -> Value {
    let raw_violations = snap
        .get("open_violations")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let violations_count = raw_violations.len();
    let (open_violations, violation_counts, violation_gates) = summarize_violations(
        hdr.sid,
        raw_violations,
        res_idx,
        binding_tasks,
        now_ms,
        detail_full,
    );
    let ratchet_resolution = res_idx
        .and_then(|ix| {
            non_empty_str(snap, "ratchet_binding_id")
                .and_then(|bid| ix.by_id.get(bid).copied())
                .or(ix.ratchet)
        })
        .and_then(|b| project_binding_resolution(b, binding_tasks, now_ms));
    let raw_history = snap
        .get("history")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let history_count = raw_history.len();
    let last_duration_ms = snap
        .get("last_duration_ms")
        .and_then(Value::as_u64)
        .or_else(|| raw_history.last().and_then(|h| h.get("duration_ms")).and_then(Value::as_u64));
    let history = if detail_full {
        Value::Array(raw_history.to_vec())
    } else {
        let start = raw_history.len().saturating_sub(MAX_HEALTH_HISTORY_POINTS);
        Value::Array(raw_history[start..].iter().map(slim_history_point).collect())
    };
    let description = hdr.description.or_else(|| non_empty_str(snap, "description"));
    let last_promoted_rev = snap
        .get("last_promoted_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    let mut out = json!({
        "suite_id": hdr.sid,
        "label": hdr.label,
        "description": description,
        "kind": hdr.kind,
        "gate": hdr.gate,
        "enabled": hdr.enabled,
        "configured": hdr.configured,
        "schedule_cron": hdr.schedule_cron,
        "trigger_paths": hdr.trigger_paths,
        "ratchet_file": hdr.ratchet_file,
        "timeout_secs": hdr.timeout_secs,
        "last_run_at_ms": snap.get("last_run_at_ms").cloned().unwrap_or(Value::Null),
        "last_duration_ms": last_duration_ms,
        "last_trigger": non_empty_str(snap, "last_trigger"),
        "last_revision": non_empty_str(snap, "last_revision"),
        "last_promoted_rev": last_promoted_rev,
        "last_status": snap.get("last_status").cloned().unwrap_or_else(|| json!("pending")),
        "last_error": snap.get("last_error").cloned().unwrap_or(Value::Null),
        "ratchet_ok": snap.get("ratchet_ok").and_then(Value::as_bool).unwrap_or(true),
        "ratchet_failures": snap.get("ratchet_failures").cloned().unwrap_or_else(|| json!([])),
        "metrics": snap.get("metrics").cloned().unwrap_or_else(|| json!([])),
        "open_violations": open_violations,
        "open_violations_count": violations_count,
        "violation_counts": violation_counts,
        "violation_gates": violation_gates,
        "open_triage_count": triage_counts.pending,
        "triage_counts": triage_counts,
        "history_count": history_count,
        "history": history,
    });
    if let (Some(res), Some(obj)) = (ratchet_resolution, out.as_object_mut()) {
        obj.insert("ratchet_resolution".into(), res);
    }
    out
}

pub(super) fn assemble_health_json(
    cfg: &ParsedFlywheelConfig,
    snapshots: &BTreeMap<String, Value>,
    bindings: &BTreeMap<String, BindingSummary>,
    binding_tasks: &HashMap<String, LinkedTaskSummary>,
    current_promoted_rev: Option<u64>,
    now_ms: i64,
    detail_full: bool,
) -> Value {
    let mut triage_counts = FlywheelTriageCounts::default();
    let mut suite_triage: BTreeMap<&str, FlywheelTriageCounts> = BTreeMap::new();
    let mut suite_res: HashMap<&str, SuiteResolutionIndex<'_>> = HashMap::new();
    for b in bindings.values() {
        let is_health = b.health_suite.is_some()
            || b.source_id
                .as_deref()
                .is_some_and(|s| s == "health" || s.starts_with("health:"));
        if !is_health {
            continue;
        }
        let execution_terminal = b
            .execution_id
            .as_deref()
            .and_then(|tid| binding_tasks.get(tid))
            .is_some_and(|t| t.terminal);
        triage_counts.record(b.triage, execution_terminal, now_ms);
        if let Some(ref sid) = b.health_suite {
            suite_triage
                .entry(sid.as_str())
                .or_default()
                .record(b.triage, execution_terminal, now_ms);
            if b.triage != BindingTriageKind::Resolved {
                let ix = suite_res.entry(sid.as_str()).or_default();
                ix.by_id.insert(b.binding_id.as_str(), b);
                if b.is_ratchet {
                    ix.ratchet = Some(prefer_binding(ix.ratchet, b));
                } else {
                    for fp in &b.fingerprints {
                        let slot = ix.by_fingerprint.get(fp.as_str()).copied();
                        ix.by_fingerprint
                            .insert(fp.as_str(), prefer_binding(slot, b));
                    }
                    if let Some(ref rid) = b.rule_id {
                        let slot = ix.by_rule.get(rid.as_str()).copied();
                        ix.by_rule.insert(rid.as_str(), prefer_binding(slot, b));
                    }
                }
            }
        }
    }
    let mut seen = HashSet::with_capacity(cfg.health_suites.len());
    let mut suites = Vec::with_capacity(cfg.health_suites.len() + snapshots.len());
    for cs in &cfg.health_suites {
        seen.insert(cs.id.as_str());
        let sc = suite_triage.get(cs.id.as_str()).copied().unwrap_or_default();
        if let Some(snap) = snapshots.get(&cs.id) {
            suites.push(format_suite_snapshot(
                SuiteHeader {
                    sid: &cs.id,
                    label: &cs.label,
                    description: cs.description.as_deref(),
                    kind: json!(cs.kind),
                    gate: json!(cs.gate),
                    enabled: cs.enabled,
                    configured: true,
                    schedule_cron: cs.schedule_cron.as_deref(),
                    trigger_paths: &cs.trigger_paths,
                    ratchet_file: cs.ratchet_file.as_deref(),
                    timeout_secs: cs.timeout_secs,
                },
                snap,
                sc,
                suite_res.get(cs.id.as_str()),
                binding_tasks,
                now_ms,
                detail_full,
            ));
        } else {
            suites.push(json!({
                "suite_id": cs.id,
                "label": cs.label,
                "description": cs.description,
                "kind": cs.kind,
                "gate": cs.gate,
                "enabled": cs.enabled,
                "configured": true,
                "schedule_cron": cs.schedule_cron,
                "trigger_paths": cs.trigger_paths,
                "ratchet_file": cs.ratchet_file,
                "timeout_secs": cs.timeout_secs,
                "last_run_at_ms": Value::Null,
                "last_duration_ms": Value::Null,
                "last_trigger": Value::Null,
                "last_revision": Value::Null,
                "last_promoted_rev": Value::Null,
                "last_status": "pending",
                "last_error": Value::Null,
                "ratchet_ok": true,
                "ratchet_failures": [],
                "metrics": [],
                "open_violations": [],
                "open_violations_count": 0,
                "violation_counts": { "error": 0, "warning": 0, "info": 0 },
                "violation_gates": [],
                "open_triage_count": sc.pending,
                "triage_counts": sc,
                "history_count": 0,
                "history": [],
            }));
        }
    }
    for (sid, snap) in snapshots {
        if seen.contains(sid.as_str()) {
            continue;
        }
        let sc = suite_triage.get(sid.as_str()).copied().unwrap_or_default();
        let label = non_empty_str(snap, "label").unwrap_or(sid);
        suites.push(format_suite_snapshot(
            SuiteHeader {
                sid,
                label,
                description: None,
                kind: snap.get("kind").cloned().unwrap_or_else(|| json!("static")),
                gate: snap.get("gate").cloned().unwrap_or_else(|| json!("triage")),
                enabled: false,
                configured: false,
                schedule_cron: None,
                trigger_paths: &[],
                ratchet_file: None,
                timeout_secs: None,
            },
            snap,
            sc,
            suite_res.get(sid.as_str()),
            binding_tasks,
            now_ms,
            detail_full,
        ));
    }
    json!({
        "now_ms": now_ms,
        "enabled": cfg.health_enabled,
        "detail_full": detail_full,
        "ratchet_warn_pct": cfg.health_warn_pct,
        "current_promoted_rev": current_promoted_rev.filter(|&r| r > 0),
        "open_triage_count": triage_counts.pending,
        "triage_counts": triage_counts,
        "suites": suites,
    })
}

#[cfg(test)]
mod stack_config_tests {
    use super::*;
    use crate::api_flywheel_hot::{project_dashboard_json, FlywheelWindow};

    fn build_dashboard_json(
        cfg_path: Option<&Path>,
        store: &Store,
        store_path: &Path,
        window: FlywheelWindow,
        now_ms: i64,
    ) -> Result<Value, String> {
        let snap = refresh_flywheel_snapshot_sync(cfg_path, store, store_path, now_ms)?;
        Ok(project_dashboard_json(&snap, window, None, None, now_ms))
    }

    #[test]
    fn flywheel_dashboard_merges_stack_layers_projects_provenance_and_invalidates_on_layer_change() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stack_fw.db");
        let store = impromptu_store::in_memory_store();
        let base_dir = dir.path().join("base");
        let org_dir = dir.path().join("org");
        let user_dir = dir.path().join("user");
        for d in [&base_dir, &org_dir, &user_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            base_dir.join("config.toml"),
            concat!(
                "[[plugins.flywheel.executors]]\n",
                "id = \"impromptu\"\nlabel = \"Impromptu\"\nkind = \"impromptu\"\n",
                "[[plugins.flywheel.executors]]\n",
                "id = \"retired_exec\"\nlabel = \"Retired\"\nkind = \"external\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"feedback\"\nlabel = \"Feedback\"\nkind = \"store_channel\"\nchannel = \"imp::flywheel\"\ntriage = \"trusted_owners\"\nexecutor = \"impromptu\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"retired_src\"\nlabel = \"Retired Src\"\nkind = \"external\"\ntriage = \"manual\"\nexecutor = \"retired_exec\"\n",
            ),
        )
        .unwrap();
        std::fs::write(
            org_dir.join("config.toml"),
            concat!(
                "[[plugins.flywheel.executors]]\n",
                "id = \"org_exec\"\nlabel = \"Org Exec\"\nkind = \"external\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"org_issues\"\nlabel = \"Org Issues\"\nkind = \"github_issues\"\nrepo = \"example-org/service\"\ntriage = \"auto\"\nexecutor = \"impromptu\"\n",
            ),
        )
        .unwrap();
        let user_cfg = user_dir.join("config.toml");
        std::fs::write(
            &user_cfg,
            concat!(
                "[[plugins.flywheel.executors]]\n",
                "id = \"retired_exec\"\nenabled = false\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"retired_src\"\nenabled = false\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"org_issues\"\ntriage = \"manual\"\nexecutor = \"org_exec\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"self\"\nlabel = \"Self\"\nkind = \"self\"\n",
            ),
        )
        .unwrap();
        let root_cfg = dir.path().join("config.toml");
        std::fs::write(
            &root_cfg,
            format!(
                "[[stack]]\nlabel = \"base\"\npath = {:?}\n[[stack]]\nlabel = \"org\"\npath = {:?}\n[[stack]]\nlabel = \"user\"\npath = {:?}\n",
                base_dir.display().to_string(),
                org_dir.display().to_string(),
                user_dir.display().to_string(),
            ),
        )
        .unwrap();

        let now = 1_798_220_000_000i64;
        let d1 =
            build_dashboard_json(Some(&root_cfg), &store, &db, FlywheelWindow::H6, now).unwrap();
        let active_execs: Vec<&str> = d1["executors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(active_execs, vec!["impromptu", "org_exec"]);
        let active_srcs: Vec<&str> = d1["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap())
            .collect();
        assert_eq!(active_srcs, vec!["feedback", "org_issues", "self"]);

        let cfg_srcs = d1["configured_sources"].as_array().unwrap();
        assert_eq!(cfg_srcs.len(), 4);
        let find_src = |id: &str| cfg_srcs.iter().find(|s| s["id"] == id).unwrap();
        assert_eq!(
            find_src("feedback"),
            &json!({
                "id": "feedback",
                "label": "Feedback",
                "kind": "store_channel",
                "triage": "trusted_owners",
                "executor": "impromptu",
                "enabled": true,
                "stack_layer": "base",
                "shadowed_layers": [],
            })
        );
        assert_eq!(
            find_src("retired_src"),
            &json!({
                "id": "retired_src",
                "label": "Retired Src",
                "kind": "external",
                "triage": "manual",
                "executor": "retired_exec",
                "enabled": false,
                "stack_layer": "user",
                "shadowed_layers": ["base"],
            })
        );
        assert_eq!(
            find_src("org_issues"),
            &json!({
                "id": "org_issues",
                "label": "Org Issues",
                "kind": "github_issues",
                "triage": "manual",
                "executor": "org_exec",
                "enabled": true,
                "stack_layer": "user",
                "shadowed_layers": ["org"],
            })
        );
        assert_eq!(find_src("self")["triage"], "manual");
        assert_eq!(find_src("self")["executor"], "impromptu");
        assert_eq!(find_src("self")["stack_layer"], "user");

        let cfg_execs = d1["configured_executors"].as_array().unwrap();
        let retired_ex = cfg_execs.iter().find(|e| e["id"] == "retired_exec").unwrap();
        assert_eq!(retired_ex["enabled"], false);
        assert_eq!(retired_ex["stack_layer"], "user");
        assert_eq!(retired_ex["shadowed_layers"], json!(["base"]));

        // Mutating only `user/config.toml` (root `config.toml` untouched) invalidates
        // `load_cached_config` and refreshes projected sources/provenance.
        std::fs::write(
            &user_cfg,
            concat!(
                "[[plugins.flywheel.executors]]\n",
                "id = \"retired_exec\"\nenabled = false\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"retired_src\"\nenabled = false\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"self\"\nkind = \"self\"\nenabled = false\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"user_cmd\"\nlabel = \"User Cmd\"\nkind = \"command\"\ntriage = \"manual\"\nexecutor = \"impromptu\"\n",
            ),
        )
        .unwrap();
        let d2 = build_dashboard_json(Some(&root_cfg), &store, &db, FlywheelWindow::H6, now + 5_000)
            .unwrap();
        let active_srcs2: Vec<&str> = d2["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap())
            .collect();
        assert_eq!(active_srcs2, vec!["feedback", "org_issues", "user_cmd"]);
        let org2 = d2["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "org_issues")
            .unwrap();
        assert_eq!(org2["triage"], "auto");
        assert_eq!(org2["executor"], "impromptu");
        assert_eq!(org2["stack_layer"], "org");
        assert_eq!(org2["shadowed_layers"], json!([]));
        let self2 = d2["configured_sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "self")
            .unwrap();
        assert_eq!(self2["enabled"], false);
        assert_eq!(self2["kind"], "self");
    }
}

