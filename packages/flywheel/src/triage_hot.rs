//! Latency-critical, bounded projection for `GET /api/flywheel/triage`.
//!
//! Enforced by `tools/verify/doctor.sh` (`*_hot.rs`): zero subprocesses, zero
//! blocking filesystem/network I/O, and strictly bounded Store queries so a
//! multi-thousand-binding backlog never turns the triage list RPC into an
//! unbounded scan or multi-megabyte payload.

use crate::config::FlywheelConfig;
use crate::triage::{
    accumulate_triage_counts, build_source_label_map, effective_triage_status,
    inspect_binding_executions, is_binding_fixing_with_lookup, is_local_store_executor,
    load_bindings_bounded, serialize_triage_binding_with_labels, title_case_token, FlywheelBinding,
    TriageCounts, TriageRpcError, TriageState, MAX_TRIAGE_COUNT_SCAN,
    TRIAGE_STATUS_QUEUED_FOR_INTAKE,
};
use impromptu_core::state::{epoch_now_ms, StoreBackend, StoreRead, StoreReadResult};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Maximum bindings read in the primary single-RPC `GET /api/flywheel/triage` window
/// (counts paginate up to [`MAX_TRIAGE_COUNT_SCAN`] when saturated).
pub const MAX_TRIAGE_LIST_SCAN: usize = 500;

/// Maximum serialized triage items returned in one `GET /api/flywheel/triage` payload.
pub const MAX_TRIAGE_LIST_ITEMS: usize = 200;

fn source_matches_filter(binding: &FlywheelBinding, source_lc: &str, filter_lc: &str) -> bool {
    let is_health = || {
        source_lc == "health"
            || source_lc.starts_with("health:")
            || binding
                .metadata
                .get("health_suite_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
    };
    if filter_lc == "health" {
        is_health()
    } else if filter_lc == "self" {
        source_lc == "self"
            || source_lc == crate::shift_left::SHIFT_LEFT_SOURCE_NAME
            || is_health()
    } else if filter_lc == crate::config::SOURCE_KIND_FEATURE_MAP {
        source_lc == crate::config::SOURCE_KIND_FEATURE_MAP
            || crate::feature_map::is_feature_map_binding(binding)
    } else {
        source_lc == filter_lc
    }
}

fn read_triage_tag_counts(store: &dyn StoreBackend) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    if let Ok(StoreReadResult::TagCounts(rows)) = store.read(StoreRead::TagCounts {
        prefix: Some("triage:".to_string()),
    }) {
        for row in rows {
            if let Some(state) = row.tag.strip_prefix("triage:") {
                out.insert(state.to_string(), row.count);
            }
        }
    }
    out
}

/// Builds the bounded, slim UI-ready triage queue payload for `GET /api/flywheel/triage`.
///
/// Exposed `triage_counts: { pending, fixing, snoozed, dismissed }` matches
/// `/api/flywheel/dashboard` (`summary.triage_counts`) for `source=all` and
/// `/api/flywheel/health` (`triage_counts`) for `source=health` (`specs/flywheel.md` §2.2).
pub fn build_triage_list_payload(
    store: &dyn StoreBackend,
    config: &FlywheelConfig,
    status_filter: Option<&str>,
    source_filter: Option<&str>,
) -> Result<Value, TriageRpcError> {
    let status = status_filter
        .unwrap_or("pending")
        .trim()
        .to_ascii_lowercase();
    let status = match status.as_str() {
        "" | "pending" => "pending",
        "fixing" => "fixing",
        "accepted" => "accepted",
        TRIAGE_STATUS_QUEUED_FOR_INTAKE => TRIAGE_STATUS_QUEUED_FOR_INTAKE,
        "snoozed" => "snoozed",
        "deferred" => "deferred",
        "dismissed" => "dismissed",
        "rejected" => "rejected",
        "all" => "all",
        other => {
            return Err(TriageRpcError::InvalidParams(format!(
                "invalid triage status filter '{other}': expected pending, fixing, accepted, queued_for_intake, snoozed, deferred, dismissed, rejected, or all"
            )));
        }
    };
    let src_filter = source_filter
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(str::to_ascii_lowercase);

    let now_ms = epoch_now_ms();
    let (bindings, scan_saturated) =
        load_bindings_bounded(store, MAX_TRIAGE_COUNT_SCAN).map_err(TriageRpcError::Internal)?;
    let exec_lookup = inspect_binding_executions(store, &bindings, Some(config));
    let mut local_terminal_exec_ids = exec_lookup.terminal_or_missing.clone();
    local_terminal_exec_ids.extend(exec_lookup.missing_local.iter().cloned());

    let mut source_labels = build_source_label_map(config);
    let mut pending_by_source = BTreeMap::<String, usize>::new();
    let mut triage_counts = TriageCounts::default();
    let mut next_defer_expiry_ms: Option<i64> = None;
    let mut pending_count = 0usize;
    let mut accepted_count = 0usize;
    let mut queued_for_intake_count = 0usize;
    let mut rejected_count = 0usize;
    let mut deferred_count = 0usize;
    let mut total_count = 0usize;
    let mut matching = Vec::<(&FlywheelBinding, Option<String>)>::new();

    for binding in &bindings {
        let src_lc = binding.source_name.to_ascii_lowercase();
        if !source_labels.contains_key(&src_lc) {
            let src_kind = if src_lc.starts_with("health:") {
                "health"
            } else if src_lc == "shift_left" {
                "shift_left"
            } else if src_lc == crate::config::SOURCE_KIND_FEATURE_MAP
                || crate::feature_map::is_feature_map_binding(binding)
            {
                crate::config::SOURCE_KIND_FEATURE_MAP
            } else {
                "external"
            };
            source_labels.insert(
                src_lc.clone(),
                (
                    crate::triage_context::format_source_display_label(&binding.source_name),
                    src_kind.to_string(),
                ),
            );
        }
        let is_local = is_local_store_executor(Some(config), binding.executor_name.as_deref());
        let (raw_eff_status, _) = effective_triage_status(binding, now_ms);
        let missing_local_tid = (raw_eff_status == "accepted"
            && !binding.execution_phase.is_terminal()
            && is_local)
            .then(|| {
                binding
                    .execution_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| exec_lookup.missing_local.contains(*id))
                    .map(str::to_string)
            })
            .flatten();
        let eff_status = if missing_local_tid.is_some() {
            TRIAGE_STATUS_QUEUED_FOR_INTAKE
        } else {
            raw_eff_status
        };
        if eff_status == "pending" {
            *pending_by_source.entry(src_lc.clone()).or_default() += 1;
        }
        if !binding.execution_phase.is_terminal() {
            if let TriageState::Deferred {
                until_ms: Some(until),
                ..
            } = binding.triage_state
            {
                if until > now_ms {
                    next_defer_expiry_ms =
                        Some(next_defer_expiry_ms.map_or(until, |cur| cur.min(until)));
                }
            }
        }
        if src_filter
            .as_deref()
            .is_some_and(|sf| !source_matches_filter(binding, &src_lc, sf))
        {
            continue;
        }
        let term_set = if is_local {
            &local_terminal_exec_ids
        } else {
            &exec_lookup.terminal_or_missing
        };
        accumulate_triage_counts(&mut triage_counts, binding, term_set, now_ms);
        total_count += 1;
        match eff_status {
            "pending" => pending_count += 1,
            "accepted" => accepted_count += 1,
            TRIAGE_STATUS_QUEUED_FOR_INTAKE => queued_for_intake_count += 1,
            "rejected" => rejected_count += 1,
            "deferred" => deferred_count += 1,
            _ => {}
        }
        let matches_status = match status {
            "all" => true,
            "fixing" => is_binding_fixing_with_lookup(binding, &exec_lookup, Some(config)),
            "snoozed" => eff_status == "deferred",
            "dismissed" => eff_status == "rejected",
            other => other == eff_status,
        };
        if matches_status {
            matching.push((binding, missing_local_tid));
        }
    }

    if scan_saturated && src_filter.is_none() {
        let tag_counts = read_triage_tag_counts(store);
        pending_count = pending_count.max(tag_counts.get("pending").copied().unwrap_or(0));
        accepted_count = accepted_count.max(tag_counts.get("accepted").copied().unwrap_or(0));
        queued_for_intake_count = queued_for_intake_count.max(
            tag_counts
                .get(TRIAGE_STATUS_QUEUED_FOR_INTAKE)
                .copied()
                .unwrap_or(0),
        );
        rejected_count = rejected_count.max(tag_counts.get("rejected").copied().unwrap_or(0));
        deferred_count = deferred_count.max(tag_counts.get("deferred").copied().unwrap_or(0));
        total_count = total_count.max(
            pending_count
                + accepted_count
                + queued_for_intake_count
                + rejected_count
                + deferred_count,
        );
        triage_counts.pending = triage_counts.pending.max(pending_count);
        triage_counts.snoozed = triage_counts.snoozed.max(deferred_count);
        triage_counts.dismissed = triage_counts.dismissed.max(rejected_count);
    }

    matching.sort_by(|(a, _), (b, _)| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.binding_id.cmp(&b.binding_id))
    });
    let truncated = scan_saturated || matching.len() > MAX_TRIAGE_LIST_ITEMS;
    matching.truncate(MAX_TRIAGE_LIST_ITEMS);
    let matching_refs: Vec<&FlywheelBinding> = matching.iter().map(|(b, _)| *b).collect();
    let hydration = crate::triage_context::load_triage_hydration_for_bindings(store, &matching_refs);
    let items_json: Vec<Value> = matching
        .into_iter()
        .map(|(b, missing_tid)| {
            let mut val = serialize_triage_binding_with_labels(
                b,
                &source_labels,
                now_ms,
                false,
                Some(config),
                Some(&hydration),
            );
            if let (Some(tid), Some(obj)) = (missing_tid, val.as_object_mut()) {
                let msg = format!(
                    "linked task '{tid}' is missing or deleted; re-accept to create a new task"
                );
                obj.insert(
                    "triage_status".to_string(),
                    Value::String(TRIAGE_STATUS_QUEUED_FOR_INTAKE.to_string()),
                );
                obj.insert("execution_id".to_string(), Value::Null);
                obj.insert("execution_url".to_string(), Value::Null);
                obj.insert("intake_error".to_string(), Value::String(msg.clone()));
                obj.insert("reason".to_string(), Value::String(msg));
            }
            val
        })
        .collect();

    let mut executors: Vec<Value> = Vec::new();
    let has_explicit_impromptu = config
        .executors
        .iter()
        .any(|e| e.id.trim().eq_ignore_ascii_case("impromptu"));
    if !has_explicit_impromptu {
        executors.push(json!({
            "id": "impromptu",
            "label": "Impromptu",
            "kind": "impromptu",
            "enabled": true,
            "available": true,
            "stack_layer": Value::Null,
            "shadowed_layers": [],
        }));
    }
    for ex in &config.executors {
        let id = ex.id.trim();
        if id.is_empty() || !ex.enabled {
            continue;
        }
        executors.push(json!({
            "id": id,
            "label": ex.label.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| title_case_token(id)),
            "kind": ex.effective_kind().to_ascii_lowercase(),
            "enabled": ex.enabled,
            "available": true,
            "stack_layer": ex.stack_layer,
            "shadowed_layers": ex.shadowed_layers,
        }));
    }

    let cfg_sources_by_id: BTreeMap<String, &crate::config::FlywheelSourceConfig> = config
        .sources
        .iter()
        .map(|s| (s.id.trim().to_ascii_lowercase(), s))
        .collect();
    let sources: Vec<Value> = source_labels
        .into_iter()
        .map(|(id, (label, kind))| {
            let p_cnt = pending_by_source.get(&id).copied().unwrap_or(0);
            if let Some(cs) = cfg_sources_by_id.get(&id) {
                let eff_exec = cs
                    .executor
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .or_else(|| config.resolve_source_executor(cs))
                    .unwrap_or(crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID);
                json!({
                    "id": id,
                    "label": label,
                    "kind": cs.effective_kind().to_ascii_lowercase(),
                    "triage": cs.triage.as_str(),
                    "executor": eff_exec,
                    "enabled": cs.enabled,
                    "stack_layer": cs.stack_layer,
                    "shadowed_layers": cs.shadowed_layers,
                    "pending_count": p_cnt,
                })
            } else {
                json!({
                    "id": id,
                    "label": label,
                    "kind": kind,
                    "triage": "manual",
                    "executor": crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID,
                    "enabled": true,
                    "stack_layer": Value::Null,
                    "shadowed_layers": [],
                    "pending_count": p_cnt,
                })
            }
        })
        .collect();

    Ok(json!({
        "status": status,
        "source": src_filter.unwrap_or_else(|| "all".to_string()),
        "now_ms": now_ms,
        "next_defer_expiry_ms": next_defer_expiry_ms,
        "truncated": truncated,
        "triage_counts": triage_counts,
        "counts": {
            "pending": pending_count,
            "fixing": triage_counts.fixing,
            "snoozed": triage_counts.snoozed,
            "dismissed": triage_counts.dismissed,
            "accepted": accepted_count,
            "queued_for_intake": queued_for_intake_count,
            "rejected": rejected_count,
            "deferred": deferred_count,
            "all": total_count,
        },
        "executors": executors,
        "sources": sources,
        "items": items_json,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::triage::{
        commit_binding_cas, serialize_triage_binding, SourceItem, SourceItemKind, TriageState,
    };
    use impromptu_store::Caller;

    #[test]
    fn triage_list_payload_caps_flood_omits_raw_body_and_keeps_filtered_tabs_reachable() {
        let store = impromptu_store::in_memory_store();
        let caller = Caller::new("flywheel");
        let cfg = FlywheelConfig::default();
        let now = epoch_now_ms();
        let huge_body = "word ".repeat(2_000);

        store
            .node_put(
                &caller,
                impromptu_store::NodePutReq {
                    id: Some("task-acc-1".into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    body: json!({ "title": "Older accepted PR", "status": "in_progress" }),
                    expected_version: None,
                },
            )
            .unwrap();
        let mut old_acc = FlywheelBinding::from_source_item(
            &SourceItem {
                source_name: "github".into(),
                source_item_id: "acc-1".into(),
                dedup_key: "github:acc-1".into(),
                item_kind: SourceItemKind::PullRequest,
                author: "alice".into(),
                trusted_author: true,
                title: "Older accepted PR".into(),
                body: huge_body.clone(),
                url: Some("https://github.com/org/repo/pull/1".into()),
                labels: vec![],
                file_scopes: vec![],
                revision_fingerprint: "rev-acc-1".into(),
                head_sha: None,
                snapshot_id: None,
                priority: 1,
                created_at_ms: now - 10_000,
                updated_at_ms: now - 10_000,
                metadata: json!({}),
            },
            TriageState::Accepted {
                accepted_by: "human:alice".into(),
                accepted_at: now - 9_000,
                accepted_revision: "rev-acc-1".into(),
            },
            Some("impromptu"),
            now - 10_000,
        );
        old_acc.execution_id = Some("task-acc-1".into());
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &old_acc, None, None).unwrap();

        // Seed the 600-item pending flood in a single atomic commit rather than 600
        // sequential `commit_binding_cas` calls (in-memory Store clones its full state on
        // every commit, making 600 sequential commits O(N^2)); `old_acc` above exercises
        // `commit_binding_cas` while this test verifies `build_triage_list_payload` flood
        // capping, body omission, and tab reachability.
        let mut flood_ops = Vec::with_capacity(600);
        for i in 0..600 {
            let b = FlywheelBinding::from_source_item(
                &SourceItem {
                    source_name: "feedback".into(),
                    source_item_id: format!("fb-{i}"),
                    dedup_key: format!("feedback:fb-{i}"),
                    item_kind: SourceItemKind::Feedback,
                    author: "bot".into(),
                    trusted_author: false,
                    title: format!("Item {i}"),
                    body: if i < 10 { huge_body.clone() } else { "short body".into() },
                    url: None,
                    labels: vec![],
                    file_scopes: vec![],
                    revision_fingerprint: format!("rev-{i}"),
                    head_sha: None,
                    snapshot_id: None,
                    priority: 2,
                    created_at_ms: now + i,
                    updated_at_ms: now + i,
                    metadata: json!({}),
                },
                TriageState::Pending {
                    re_triage_reason: None,
                    prior_revision: None,
                },
                None,
                now + i,
            );
            flood_ops.push(impromptu_store::CommitOp::PutNode {
                id: Some(b.binding_id.clone()),
                tags: b.node_tags(),
                owner: caller.principal.clone(),
                body: serde_json::to_value(&b).unwrap(),
            });
        }
        store.commit_as(&caller, &[], &flood_ops).unwrap();

        let pending = build_triage_list_payload(store.as_hooked_backend().as_ref(), &cfg, Some("pending"), None).unwrap();
        assert_eq!(pending["truncated"], true);
        assert_eq!(pending["counts"]["pending"], 600);
        assert_eq!(pending["counts"]["accepted"], 1);
        let items = pending["items"].as_array().unwrap();
        assert_eq!(items.len(), MAX_TRIAGE_LIST_ITEMS);
        assert!(items.iter().all(|it| it.get("body").is_none()));
        assert!(items.iter().all(|it| it["body_preview"].is_string()));

        let accepted = build_triage_list_payload(store.as_hooked_backend().as_ref(), &cfg, Some("accepted"), None).unwrap();
        let acc_items = accepted["items"].as_array().unwrap();
        assert_eq!(acc_items.len(), 1);
        assert_eq!(acc_items[0]["source_item_id"], "acc-1");
        assert!(acc_items[0].get("body").is_none());

        // Single-item serializer keeps full body for mutation/conflict payloads.
        let single = serialize_triage_binding(&old_acc, &cfg, now);
        assert_eq!(single["body"].as_str().unwrap().len(), huge_body.len());
    }

    #[test]
    fn self_source_filter_matches_self_health_and_shift_left_only() {
        let store = impromptu_store::in_memory_store();
        let caller = Caller::new("flywheel");
        let cfg = FlywheelConfig::default();
        let now = epoch_now_ms();
        let cases = [
            ("self", "s1", json!({})),
            ("health", "h1", json!({})),
            ("health:arch", "h2", json!({})),
            (crate::shift_left::SHIFT_LEFT_SOURCE_NAME, "sl1", json!({})),
            ("custom", "hs1", json!({"health_suite_id": "arch"})),
            ("feedback", "fb1", json!({})),
            ("github_issues", "gh1", json!({})),
        ];
        for (src, id, metadata) in cases {
            let b = FlywheelBinding::from_source_item(
                &SourceItem {
                    source_name: src.into(),
                    source_item_id: id.into(),
                    dedup_key: format!("{src}:{id}"),
                    item_kind: SourceItemKind::Feedback,
                    author: "bot".into(),
                    trusted_author: false,
                    title: format!("Item {id}"),
                    body: "body".into(),
                    url: None,
                    labels: vec![],
                    file_scopes: vec![],
                    revision_fingerprint: format!("rev-{id}"),
                    head_sha: None,
                    snapshot_id: None,
                    priority: 2,
                    created_at_ms: now,
                    updated_at_ms: now,
                    metadata,
                },
                TriageState::Pending {
                    re_triage_reason: None,
                    prior_revision: None,
                },
                None,
                now,
            );
            commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &b, None, None).unwrap();
        }
        let payload = build_triage_list_payload(store.as_hooked_backend().as_ref(), &cfg, Some("pending"), Some("self")).unwrap();
        let mut ids: Vec<&str> = payload["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|it| it["source_item_id"].as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["h1", "h2", "hs1", "s1", "sl1"]);
        assert_eq!(payload["counts"]["pending"], 5);
    }

    #[test]
    fn triage_list_hydrates_health_and_shift_left_together_within_snapshot_cap() {
        use impromptu_store::NodePutReq;

        let store = impromptu_store::in_memory_store();
        let caller = Caller::store();
        let cfg = FlywheelConfig::default();
        let now = epoch_now_ms();

        // 20 health suites (capped to 16 snapshot reads) + 12 shift-left bindings (must stay <= 64).
        for i in 0..20 {
            let sid = format!("suite-{i:02}");
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(format!("{}{sid}", crate::health::FLYWHEEL_HEALTH_SNAPSHOT_PREFIX)),
                        tags: vec!["flywheel_health_snapshot".into()],
                        body: json!({ "open_violations": [] }),
                        expected_version: None,
                    },
                )
                .unwrap();
            let b = FlywheelBinding::from_source_item(
                &SourceItem {
                    source_name: format!("health:{sid}"),
                    source_item_id: format!("h-{i}"),
                    dedup_key: format!("h-{i}"),
                    item_kind: SourceItemKind::Custom("health_finding".into()),
                    author: "flywheel".into(),
                    trusted_author: true,
                    title: format!("Health {i}"),
                    body: "Detail: sample".into(),
                    url: None,
                    labels: vec![],
                    file_scopes: vec![],
                    revision_fingerprint: format!("rev-h-{i}"),
                    head_sha: None,
                    snapshot_id: None,
                    priority: 2,
                    created_at_ms: now,
                    updated_at_ms: now,
                    metadata: json!({ "health_suite_id": sid }),
                },
                TriageState::Pending { re_triage_reason: None, prior_revision: None },
                None,
                now,
            );
            commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &b, None, None).unwrap();
        }
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("rev-top".into()),
                    tags: vec!["review".into(), "channel:imp::flywheel".into()],
                    body: json!({ "task_id": "task-1", "comment": "TOP_REVIEW_EXCERPT" }),
                    expected_version: None,
                },
            )
            .unwrap();
        for i in 0..12 {
            let rids: Vec<String> = if i == 0 {
                vec!["rev-top".into(), "bad id".into()]
            } else {
                (0..8).map(|j| format!("rev-{i}-{j}")).collect()
            };
            let b = FlywheelBinding::from_source_item(
                &SourceItem {
                    source_name: "shift_left".into(),
                    source_item_id: format!("sl-{i}"),
                    dedup_key: format!("sl-{i}"),
                    item_kind: SourceItemKind::Custom("shift_left_ratchet".into()),
                    author: "shift_left".into(),
                    trusted_author: true,
                    title: "[shift-left:boundary] legacy".into(),
                    body: "Audit key: `[audit-key:x]`\nSignal: `review_defect`".into(),
                    url: None,
                    labels: vec![],
                    file_scopes: vec!["tools/verify/doctor.sh".into(), "tools/eval/".into()],
                    revision_fingerprint: format!("rev-sl-{i}"),
                    head_sha: None,
                    snapshot_id: None,
                    priority: if i == 0 { 1 } else { 3 },
                    created_at_ms: now - i,
                    updated_at_ms: now - i,
                    metadata: json!({
                        "defect_class": "boundary",
                        "source_kind": "review_defect",
                        "count": 2,
                        "threshold": 2,
                        "sample_review_ids": rids,
                    }),
                },
                TriageState::Pending { re_triage_reason: None, prior_revision: None },
                None,
                now - i,
            );
            commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &b, None, None).unwrap();
        }
        let payload = build_triage_list_payload(store.as_hooked_backend().as_ref(), &cfg, Some("pending"), None).unwrap();
        let top = payload["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["source_item_id"] == "sl-0")
            .unwrap();
        assert_eq!(top["revision_fingerprint"], "rev-sl-0");
        assert!(top.get("body").is_none());
        assert!(serde_json::to_string(&top["context"]["findings"]).unwrap().contains("TOP_REVIEW_EXCERPT"));
        assert!(top["context"]["downsides"].as_str().is_some());
    }
}
