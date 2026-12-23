//! Pure snapshot & health-scorecard assembly helpers for [`crate::flywheel_index`].
//!
//! Converts cached, bounded Store nodes, parsed config, and the incremental
//! `EventTimelineIndex` into immutable window-independent `FlywheelBaseSnapshot`
//! and Project Health scorecard payloads off the HTTP request path.

use super::*;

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
        .unwrap_or(feedback_channel);
    (ch.trim().to_ascii_lowercase(), ch.to_string())
}

fn parse_ms_field(body: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|k| body.get(*k).and_then(Value::as_i64).filter(|&x| x > 0))
}

fn extract_cl_string(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(|s| s.trim().to_string()))
        })
        .filter(|s| !s.is_empty())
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
    } else if raw[0].at_ms > created_ms && created_ms > 0 {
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

pub(super) fn assemble_base_snapshot(
    cfg: &ParsedFlywheelConfig,
    nodes: &CachedStoreNodes,
    event_index: &EventTimelineIndex,
    generation: u64,
    warming: bool,
    now_ms: i64,
) -> FlywheelBaseSnapshot {
    let mut bound_task_ids = HashSet::new();
    let mut binding_by_task: HashMap<String, (String, String, Option<String>)> = HashMap::new();
    let mut pending_bindings = Vec::new();
    for b in nodes.bindings.values() {
        if b.triage != BindingTriageKind::Other {
            pending_bindings.push((b.source_id.clone(), b.triage));
        }
        if let Some(ref tid) = b.execution_id {
            bound_task_ids.insert(tid.clone());
            if let (Some(ref e), Some(ref s)) = (&b.executor_id, &b.source_id) {
                binding_by_task.insert(tid.clone(), (e.clone(), s.clone(), b.dedup_key.clone()));
            }
        }
    }

    let mut executor_meta: BTreeMap<String, ExecutorMeta> = BTreeMap::new();
    for ce in &cfg.executors {
        executor_meta.insert(
            ce.id.clone(),
            ExecutorMeta {
                label: ce.label.clone(),
                kind: ce.kind.clone(),
                available: true,
                is_local_store: true,
                updated_at_ms: Some(now_ms),
                lane_health: None,
            },
        );
    }
    let mut source_meta: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut source_channels = HashSet::new();
    for cs in &cfg.sources {
        source_meta.insert(cs.id.clone(), (cs.label.clone(), cs.kind.clone()));
        if let Some(ref ch) = cs.channel {
            if !is_generic_channel(ch) {
                source_channels.insert(ch.clone());
            }
        }
    }

    let default_store_exec_id = cfg
        .executors
        .iter()
        .find(|e| e.kind == DEFAULT_LOCAL_EXECUTOR_ID || e.id == DEFAULT_LOCAL_EXECUTOR_ID)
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
            || !task_is_in_flywheel_scope(
                node,
                &cfg.feedback_channel,
                &fb_ch_tag,
                fb_dedicated,
                &source_channels,
                &bound_task_ids,
            )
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
            available: true,
            is_local_store: true,
            updated_at_ms: Some(now_ms),
            lane_health: None,
        });

        let (src_id, src_label) =
            infer_store_task_source(node, &cfg.feedback_channel, binding.map(|b| b.1.as_str()));
        source_meta
            .entry(src_id.clone())
            .or_insert_with(|| (src_label.clone(), "store".to_string()));

        let status_raw = node
            .tag_value("status:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| node.body.get("status").and_then(Value::as_str))
            .unwrap_or("todo");
        let tag_refs: Vec<&str> = node.tags.iter().map(String::as_str).collect();
        let resolution = extract_resolution(&node.body, &tag_refs);
        let has_submitted = node.body.get("submitted_cl").is_some_and(extract_cl_present);
        let final_stage = classify_store_stage(status_raw, has_submitted, resolution.as_deref());

        let created_ms =
            parse_ms_field(&node.body, &["created_ms", "created_at_ms"]).unwrap_or(node.updated_at);
        let updated_at_ms = parse_ms_field(&node.body, &["updated_at_ms", "updated_ms"])
            .unwrap_or(node.updated_at)
            .max(node.updated_at);

        let ev_hist = event_index.tasks.get(&node.id);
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
            parse_ms_field(&node.body, &["landed_at_ms", "promoted_at_ms"])
                .or_else(|| ev_hist.and_then(|h| h.promoted_at_ms))
                .unwrap_or(updated_at_ms)
        });
        let transitions =
            normalize_transitions(raw_tp, created_ms, final_stage, landed_ms.unwrap_or(updated_at_ms));
        let stage_entered_ms = transitions.last().map_or(updated_at_ms, |t| t.at_ms);
        let batch_tier = event_index
            .batch_tiers_by_task
            .get(&node.id)
            .copied()
            .or_else(|| ev_hist.and_then(|h| h.batch_tier))
            .unwrap_or_else(|| infer_batch_tier_from_tags_or_scopes(&node.tags, &node.body));
        let change_ref = extract_cl_string(&node.body, "submitted_cl")
            .or_else(|| extract_cl_string(&node.body, "pending_cl"));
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

        seen_item_keys.insert((exec_id.clone(), node.id.clone()));
        items.push(CanonicalItem {
            id: node.id.clone(),
            title,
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
            batch_tier,
            change_ref,
            url: Some(format!("/?view=tasks&task={}", node.id)),
            dedup_key: binding.and_then(|b| b.2.clone()),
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
        executor_meta.insert(
            exec_id.clone(),
            ExecutorMeta {
                label: exec_label.clone(),
                kind: exec_kind,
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
            source_meta.entry(sid).or_insert((slabel, skind));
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
                .or_else(|| source_meta.get(&src_id).map(|m| m.0.clone()))
                .unwrap_or_else(|| title_case_id(&src_id));
            source_meta
                .entry(src_id.clone())
                .or_insert_with(|| (src_label.clone(), "external".to_string()));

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
            seen_item_keys.insert((exec_id.clone(), id.to_string()));
            items.push(CanonicalItem {
                id: id.to_string(),
                title: if si.title.trim().is_empty() { id.to_string() } else { si.title },
                executor_id: exec_id.clone(),
                executor_label: exec_label.clone(),
                source_id: src_id,
                source_label: src_label,
                stage,
                raw_status: si.raw_status.unwrap_or_else(|| stage.as_str().to_string()),
                priority: si.priority,
                created_ms,
                stage_entered_ms,
                updated_at_ms: updated_ms,
                landed_ms,
                batch_tier,
                change_ref: si.change_ref,
                url: si.url,
                dedup_key: si.handoff_key,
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
    FlywheelBaseSnapshot {
        generation,
        warming,
        truncated: nodes.tasks_truncated || nodes.bindings_truncated || event_index.truncated,
        default_store_exec_id,
        worker_pool_max: cfg.worker_pool_max,
        executor_meta,
        executor_capacity,
        source_meta,
        items,
        pending_bindings,
        pending_triage_floor: nodes.pending_triage_floor,
        dispatch: nodes.state.dispatch,
        last_promoted_rev: nodes.state.promote_rev.or(event_index.last_promoted_rev),
        active_prep,
        merge_train: event_index.merge_train.clone(),
    }
}

struct SuiteHeader<'a> {
    sid: &'a str,
    label: &'a str,
    kind: Value,
    gate: Value,
    enabled: bool,
}

fn format_suite_snapshot(
    hdr: SuiteHeader<'_>,
    snap: &Value,
    open_triage: usize,
    detail_full: bool,
) -> Value {
    let raw_violations = snap.get("open_violations").and_then(Value::as_array);
    let violations_count = raw_violations.map_or(0, Vec::len);
    let open_violations = match raw_violations {
        None => Value::Array(Vec::new()),
        Some(arr) if detail_full || arr.len() <= MAX_HEALTH_VIOLATIONS_PREVIEW => {
            Value::Array(arr.clone())
        }
        Some(arr) => Value::Array(arr[..MAX_HEALTH_VIOLATIONS_PREVIEW].to_vec()),
    };
    let history = match snap.get("history").and_then(Value::as_array) {
        None => Value::Array(Vec::new()),
        Some(arr) if detail_full || arr.len() <= MAX_HEALTH_HISTORY_POINTS => {
            Value::Array(arr.clone())
        }
        Some(arr) => Value::Array(arr[arr.len() - MAX_HEALTH_HISTORY_POINTS..].to_vec()),
    };
    json!({
        "suite_id": hdr.sid,
        "label": hdr.label,
        "kind": hdr.kind,
        "gate": hdr.gate,
        "enabled": hdr.enabled,
        "last_run_at_ms": snap.get("last_run_at_ms").cloned().unwrap_or(Value::Null),
        "last_status": snap.get("last_status").cloned().unwrap_or_else(|| json!("pending")),
        "last_error": snap.get("last_error").cloned().unwrap_or(Value::Null),
        "ratchet_ok": snap.get("ratchet_ok").and_then(Value::as_bool).unwrap_or(true),
        "ratchet_failures": snap.get("ratchet_failures").cloned().unwrap_or_else(|| json!([])),
        "metrics": snap.get("metrics").cloned().unwrap_or_else(|| json!([])),
        "open_violations": open_violations,
        "open_violations_count": violations_count,
        "open_triage_count": open_triage,
        "history": history,
    })
}

pub(super) fn assemble_health_json(
    cfg: &ParsedFlywheelConfig,
    snapshots: &BTreeMap<String, Value>,
    bindings: &BTreeMap<String, BindingSummary>,
    now_ms: i64,
    detail_full: bool,
) -> Value {
    let mut open_triage_by_suite: BTreeMap<&str, usize> = BTreeMap::new();
    for b in bindings.values() {
        if let Some(ref sid) = b.health_suite_open {
            *open_triage_by_suite.entry(sid.as_str()).or_insert(0) += 1;
        }
    }
    let mut seen = HashSet::with_capacity(cfg.health_suites.len());
    let mut suites = Vec::with_capacity(cfg.health_suites.len() + snapshots.len());
    for cs in &cfg.health_suites {
        seen.insert(cs.id.as_str());
        let open_triage = open_triage_by_suite.get(cs.id.as_str()).copied().unwrap_or(0);
        if let Some(snap) = snapshots.get(&cs.id) {
            suites.push(format_suite_snapshot(
                SuiteHeader {
                    sid: &cs.id,
                    label: &cs.label,
                    kind: json!(cs.kind),
                    gate: json!(cs.gate),
                    enabled: cs.enabled,
                },
                snap,
                open_triage,
                detail_full,
            ));
        } else {
            suites.push(json!({
                "suite_id": cs.id,
                "label": cs.label,
                "kind": cs.kind,
                "gate": cs.gate,
                "enabled": cs.enabled,
                "last_run_at_ms": Value::Null,
                "last_status": "pending",
                "last_error": Value::Null,
                "ratchet_ok": true,
                "ratchet_failures": [],
                "metrics": [],
                "open_violations": [],
                "open_violations_count": 0,
                "open_triage_count": open_triage,
                "history": [],
            }));
        }
    }
    for (sid, snap) in snapshots {
        if seen.contains(sid.as_str()) {
            continue;
        }
        let open_triage = open_triage_by_suite.get(sid.as_str()).copied().unwrap_or(0);
        let label = snap
            .get("label")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(sid);
        suites.push(format_suite_snapshot(
            SuiteHeader {
                sid,
                label,
                kind: snap.get("kind").cloned().unwrap_or_else(|| json!("static")),
                gate: snap.get("gate").cloned().unwrap_or_else(|| json!("triage")),
                enabled: false,
            },
            snap,
            open_triage,
            detail_full,
        ));
    }
    let open_triage_count: usize = open_triage_by_suite.values().sum();
    json!({
        "now_ms": now_ms,
        "enabled": cfg.health_enabled,
        "ratchet_warn_pct": cfg.health_warn_pct,
        "open_triage_count": open_triage_count,
        "suites": suites,
    })
}

