use super::*;
use crate::flywheel_index::{
    invalidate_flywheel_store, lookup_dashboard_swr, refresh_flywheel_snapshot_sync,
    seed_dashboard_snapshot_bounded, test_cache_stats, test_mark_stale, BINDING_TAG, SNAPSHOT_TAG,
};
use impromptu_store::{Caller, NodePutReq, Store};
use std::path::Path;

fn build_dashboard_json(
    cfg_path: Option<&Path>,
    store: &Store,
    store_path: &Path,
    window: FlywheelWindow,
    executor_filter: Option<&str>,
    source_filter: Option<&str>,
    now_ms: i64,
) -> Result<Value, String> {
    let snap = refresh_flywheel_snapshot_sync(cfg_path, store, store_path, now_ms)?;
    Ok(project_dashboard_json(&snap, window, executor_filter, source_filter, now_ms))
}

#[test]
fn flywheel_dashboard_excludes_non_flywheel_tasks_and_conserves_stage_wip_across_executors() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let t0 = 1_797_900_000_000i64;

    // Non-flywheel task must be strictly excluded.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-non-fw".into()),
                tags: vec!["task".into(), "channel:main".into(), "status:approved".into()],
                body: json!({
                    "title": "Non flywheel task",
                    "status": "approved",
                    "channel": "main",
                    "created_ms": t0,
                    "updated_at_ms": t0 + 1000
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // Flywheel task 1: working
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-fw-1".into()),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    "status:in_progress".into(),
                    "ui".into(),
                ],
                body: json!({
                    "title": "Fix UI button",
                    "status": "in_progress",
                    "channel": "imp::flywheel",
                    "priority": 1,
                    "created_ms": t0,
                    "updated_at_ms": t0 + 600_000
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // Flywheel task 2: landed
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-fw-2".into()),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    "status:done".into(),
                    "docs".into(),
                ],
                body: json!({
                    "title": "Update docs",
                    "status": "done",
                    "channel": "imp::flywheel",
                    "priority": 2,
                    "submitted_cl": 1050001,
                    "created_ms": t0 - 1_800_000,
                    "updated_at_ms": t0 + 1_200_000,
                    "landed_at_ms": t0 + 1_200_000
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // External executor snapshot (`alpha` — generic OSS name, zero Google strings)
    let alpha_caller = Caller::agent("alpha").unwrap();
    store
        .node_put(
            &alpha_caller,
            NodePutReq {
                id: Some("state:agent:alpha:flywheel.executor.alpha.snapshot".into()),
                tags: vec!["state".into(), SNAPSHOT_TAG.into()],
                body: json!({
                    "schema_version": 1,
                    "executor": { "id": "alpha", "label": "Alpha", "kind": "external" },
                    "updated_at_ms": t0 + 1_800_000,
                    "capacity": { "workers_active": 14, "workers_max": 20, "reviewers_active": 2 },
                    "sources": [{ "id": "alpha_board", "label": "Alpha Board", "kind": "external" }],
                    "items": [
                        {
                            "id": "ext-1",
                            "title": "External approved waiting",
                            "source": "alpha_board",
                            "stage": "approved",
                            "priority": 1,
                            "created_ms": t0,
                            "stage_entered_ms": t0 + 900_000,
                            "updated_at_ms": t0 + 1_800_000,
                            "batch_tier": "binary",
                            "transitions": [
                                { "at_ms": t0, "stage": "queued" },
                                { "at_ms": t0 + 300_000, "stage": "working" },
                                { "at_ms": t0 + 900_000, "stage": "approved" }
                            ]
                        },
                        {
                            "id": "ext-2",
                            "title": "External landed",
                            "source": "alpha_board",
                            "stage": "landed",
                            "priority": 2,
                            "created_ms": t0 - 3_600_000,
                            "updated_at_ms": t0 + 1_000_000,
                            "landed_ms": t0 + 1_000_000,
                            "batch_tier": "ui"
                        }
                    ]
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let now_ms = t0 + 1_800_000;
    let all = build_dashboard_json(
        None,
        &store,
        &store_path,
        FlywheelWindow::H6,
        None,
        None,
        now_ms,
    )
    .unwrap();
    let ex_imp = build_dashboard_json(
        None,
        &store,
        &store_path,
        FlywheelWindow::H6,
        Some("impromptu"),
        None,
        now_ms,
    )
    .unwrap();
    let ex_alpha = build_dashboard_json(
        None,
        &store,
        &store_path,
        FlywheelWindow::H6,
        Some("alpha"),
        None,
        now_ms,
    )
    .unwrap();

    // Non-flywheel task excluded; exact sum conservation across executors.
    assert_eq!(all["summary"]["active_wip"], 2);
    assert_eq!(
        ex_imp["summary"]["active_wip"].as_u64().unwrap()
            + ex_alpha["summary"]["active_wip"].as_u64().unwrap(),
        all["summary"]["active_wip"].as_u64().unwrap()
    );
    assert_eq!(all["summary"]["landed_in_window"], 2);
    assert_eq!(
        ex_imp["summary"]["landed_in_window"].as_u64().unwrap()
            + ex_alpha["summary"]["landed_in_window"].as_u64().unwrap(),
        all["summary"]["landed_in_window"].as_u64().unwrap()
    );

    let items = all["items"].as_array().unwrap();
    assert!(!items.iter().any(|i| i["id"] == "task-non-fw"));

    // Verify exact pressure bucket conservation at every bucket.
    for b in all["pressure_series"]["buckets"].as_array().unwrap() {
        let total = b["total"].as_u64().unwrap();
        let stage_sum: u64 = b["by_stage"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(Value::as_u64)
            .sum();
        assert_eq!(stage_sum, total);
    }

    // Verify partial current bucket is marked partial and rate_by_executor sums to rate_per_hr.
    let tp_buckets = all["throughput_series"]["buckets"].as_array().unwrap();
    let partial_b = tp_buckets.iter().find(|b| b["partial"] == true).unwrap();
    let rate_sum: f64 = partial_b["rate_by_executor"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(Value::as_f64)
        .sum();
    assert!(
        (rate_sum - partial_b["rate_per_hr"].as_f64().unwrap()).abs() <= 0.02,
        "rate_sum={rate_sum} vs rate_per_hr={}",
        partial_b["rate_per_hr"]
    );
}

#[test]
fn flywheel_dashboard_handles_prefixed_state_nodes_main_feedback_rebound_and_cancelled_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let cfg_path = dir.path().join("live_swarm.toml");
    std::fs::write(
        &cfg_path,
        r#"
[ui.feedback]
channel = "main"

[swarm.pools.worker]
max_concurrent = 20
"#,
    )
    .unwrap();

    let store = impromptu_store::in_memory_store();
    let caller = Caller::agent("lead").unwrap();
    let t0 = 1_750_000_000_000i64;

    // 1) Non-flywheel task on `main` must NOT be swept into flywheel scope even when
    // `[ui.feedback].channel = "main"`.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-main-plain".into()),
                tags: vec!["task".into(), "channel:main".into(), "status:todo".into()],
                body: json!({
                    "title": "Plain main task",
                    "status": "todo",
                    "channel": "main",
                    "created_ms": t0,
                    "updated_at_ms": t0
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 2) Flywheel task that goes approved -> second approved node.put (no submitted_cl) ->
    // rebound to in_progress -> re-approved (must stay `approved`, never `submitted`).
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-rebound".into()),
                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:approved".into()],
                body: json!({
                    "title": "Rebound task",
                    "status": "approved",
                    "channel": "imp::flywheel",
                    "created_ms": t0,
                    "updated_at_ms": t0 + 10_000
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-rebound".into()),
                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:approved".into()],
                body: json!({
                    "title": "Rebound task",
                    "status": "approved",
                    "active_form": "waiting",
                    "channel": "imp::flywheel",
                    "created_ms": t0,
                    "updated_at_ms": t0 + 20_000
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 3) Cancelled Store task handed off to external executor (landed) via shared binding key.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-handoff-cancel".into()),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    "status:done".into(),
                    "cancelled".into(),
                ],
                body: json!({
                    "title": "Handed off",
                    "status": "done",
                    "channel": "imp::flywheel",
                    "created_ms": t0,
                    "updated_at_ms": t0 + 90_000
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("bind-handoff".into()),
                tags: vec![BINDING_TAG.into()],
                body: json!({
                    "executor_name": "impromptu",
                    "source_name": "feedback",
                    "execution_id": "task-handoff-cancel",
                    "source_item_id": "shared-item-99"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let beta = Caller::agent("beta").unwrap();
    store
        .node_put(
            &beta,
            NodePutReq {
                id: Some("state:agent:beta:flywheel.executor.beta.snapshot".into()),
                tags: vec!["state".into(), SNAPSHOT_TAG.into()],
                body: json!({
                    "schema_version": 1,
                    "executor": { "id": "beta", "label": "Beta", "kind": "external" },
                    "updated_at_ms": t0 + 100_000,
                    "items": [{
                        "id": "beta-99",
                        "title": "Handed off landed",
                        "source": "feedback",
                        "stage": "landed",
                        "created_ms": t0,
                        "updated_at_ms": t0 + 50_000,
                        "landed_ms": t0 + 50_000,
                        "handoff_key": "shared-item-99"
                    }]
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 4) Prefixed dispatch state with circuit_open = true and parked = 1.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("state:agent:lead:swarm.task_dispatch.state".into()),
                tags: vec!["state".into()],
                body: json!({
                    "circuit_open": true,
                    "external_pause_active": false,
                    "tasks": {
                        "task-rebound": { "parked": true }
                    }
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let out = build_dashboard_json(
        Some(&cfg_path),
        &store,
        &store_path,
        FlywheelWindow::H6,
        None,
        None,
        t0 + 120_000,
    )
    .unwrap();

    assert_eq!(out["summary"]["workers_max"], 20);
    assert_eq!(out["summary"]["approved"], 1);
    assert_eq!(out["summary"]["submitted"], 0);
    assert_eq!(out["summary"]["landed_in_window"], 1);
    assert_eq!(out["lane_health"]["circuit_breaker"]["state"], "open");
    assert_eq!(out["lane_health"]["circuit_breaker"]["parked_count"], 1);
    let items = out["items"].as_array().unwrap();
    assert!(!items.iter().any(|i| i["id"] == "task-main-plain"));
    assert!(items.iter().any(|i| i["id"] == "beta-99" && i["stage"] == "landed"));
}

#[test]
fn dashboard_aggregates_merge_train_batch_events_and_active_prep() {
    use impromptu_store::{human_caller, CommitOp};
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("merge_train_ui.db");
    let store = impromptu_store::in_memory_store();
    let caller = human_caller();
    let now = 1_798_000_000_000i64;

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("state:human:owner:flywheel.promote_train.state".into()),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({
                    "last_promoted_rev": 1001,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("state:human:owner:flywheel.merge_train.state".into()),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({
                    "active_prep": {
                        "batch_id": 2,
                        "base_rev": 1001,
                        "phase": "verifying",
                        "candidate_task_ids": ["t-a", "t-b"],
                        "pid": 42,
                        "started_at_ms": now - 1000,
                    }
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.assembled".into(),
                    actor: caller.principal.clone(),
                    target: "batch:2".into(),
                    payload: json!({ "batch_id": 2, "prep_ms": 120, "overlap_ms": 80 }),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.peeled".into(),
                    actor: caller.principal.clone(),
                    target: "batch:2".into(),
                    payload: json!({ "batch_id": 2, "task_id": "t-bad" }),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.verified".into(),
                    actor: caller.principal.clone(),
                    target: "batch:2".into(),
                    payload: json!({ "batch_id": 2, "verify_ms": 340, "overlap_ms": 420 }),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.submitted".into(),
                    actor: caller.principal.clone(),
                    target: "batch:2".into(),
                    payload: json!({ "batch_id": 2, "rev": 1002, "submit_ms": 50, "overlap_ms": 470 }),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.promoted".into(),
                    actor: caller.principal.clone(),
                    target: "batch:1".into(),
                    payload: json!({ "batch_id": 1, "rev": 1001, "promote_ms": 900 }),
                },
            ],
        )
        .unwrap();

    let out = build_dashboard_json(
        None,
        &store,
        &store_path,
        FlywheelWindow::H6,
        None,
        None,
        now,
    )
    .unwrap();

    assert_eq!(out["lane_health"]["submit_lane"]["state"], "verifying");
    assert_eq!(out["lane_health"]["submit_lane"]["active"], 1);
    assert_eq!(out["lane_health"]["submit_lane"]["active_prep"]["batch_id"], 2);
    assert_eq!(out["lane_health"]["merge_train"]["batches_assembled"], 1);
    assert_eq!(out["lane_health"]["merge_train"]["batches_submitted"], 1);
    assert_eq!(out["lane_health"]["merge_train"]["batches_promoted"], 1);
    assert_eq!(out["lane_health"]["merge_train"]["peeled_conflicts"], 1);
    assert_eq!(out["lane_health"]["merge_train"]["last_overlap_ms"], 470);
    assert_eq!(out["lane_health"]["merge_train"]["total_overlap_ms"], 470);
    assert_eq!(out["lane_health"]["merge_train"]["last_promote_ms"], 900);
}

#[test]
fn empty_store_cold_seed_returns_instant_non_warming_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("empty.db");
    let store = impromptu_store::in_memory_store();
    let now = 1_798_000_000_000i64;

    let snap = seed_dashboard_snapshot_bounded(None, &store, &store_path, now).unwrap();
    assert!(!snap.warming);
    assert!(!snap.truncated);
    let out = project_dashboard_json(&snap, FlywheelWindow::D4, None, None, now);
    assert_eq!(out["warming"], false);
    assert_eq!(out["summary"]["active_wip"], 0);
    assert_eq!(out["summary"]["pending_triage_count"], 0);
    assert_eq!(out["items"].as_array().unwrap().len(), 0);
}

#[test]
fn large_store_cold_seed_skips_event_scan_and_swr_ignores_unrelated_events() {
    use impromptu_store::{human_caller, CommitOp};
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("large.db");
    let store = impromptu_store::in_memory_store();
    let caller = human_caller();
    let now = epoch_now_ms();
    let hour = 3_600_000i64;

    // Seed 1,200 flywheel tasks, 1,200 pending bindings, 250 unrelated state nodes,
    // and 10,000 unrelated events + 2 merge-train batch events in batched commits.
    let mut ops = Vec::with_capacity(500);
    for i in 0..1_200 {
        let (status, stage_tag) = match i % 5 {
            0 => ("todo", "status:todo"),
            1 => ("in_progress", "status:in_progress"),
            2 => ("in_review", "status:in_review"),
            3 => ("approved", "status:approved"),
            _ => ("done", "status:done"),
        };
        let created = now - ((i as i64 % 160) + 1) * hour;
        let updated = created + 1_800_000;
        ops.push(CommitOp::PutNode {
            id: Some(format!("task-lg-{i:04}")),
            tags: vec!["task".into(), "channel:imp::flywheel".into(), stage_tag.into()],
            owner: caller.principal.clone(),
            body: json!({
                "title": format!("Large task {i}"),
                "status": status,
                "channel": "imp::flywheel",
                "priority": i % 3,
                "created_ms": created,
                "updated_at_ms": updated,
                "landed_at_ms": if status == "done" { Some(updated) } else { None },
                "submitted_cl": if status == "done" { Some(1_000_000 + i) } else { None },
            }),
        });
        if ops.len() == 400 {
            store.commit_as(&caller, &[], &ops).unwrap();
            ops.clear();
        }
    }
    for i in 0..1_200 {
        ops.push(CommitOp::PutNode {
            id: Some(format!("flywheel_binding:lg-{i:04}")),
            tags: vec![BINDING_TAG.into(), "triage:pending".into(), "source:feedback".into()],
            owner: caller.principal.clone(),
            body: json!({
                "source_name": "feedback",
                "triage_state": { "state": "pending" },
                "execution_phase": "awaiting_triage",
            }),
        });
        if ops.len() == 400 {
            store.commit_as(&caller, &[], &ops).unwrap();
            ops.clear();
        }
    }
    // Put promote_train state before 250 noisy state nodes (verifies targeted lookup
    // isn't evicted by the old 100-row `query_tag("state")` cap).
    ops.push(CommitOp::PutNode {
        id: Some("state:human:owner:flywheel.promote_train.state".into()),
        tags: vec!["state".into()],
        owner: caller.principal.clone(),
        body: json!({ "last_promoted_rev": 777_001 }),
    });
    for i in 0..250 {
        ops.push(CommitOp::PutNode {
            id: Some(format!("state:human:owner:noise.{i}")),
            tags: vec!["state".into()],
            owner: caller.principal.clone(),
            body: json!({ "pad": "x".repeat(512) }),
        });
    }
    ops.push(CommitOp::EmitEvent {
        kind: "flywheel.batch.assembled".into(),
        actor: caller.principal.clone(),
        target: "batch:1".into(),
        payload: json!({ "batch_id": 1 }),
    });
    ops.push(CommitOp::EmitEvent {
        kind: "flywheel.batch.assembled".into(),
        actor: caller.principal.clone(),
        target: "batch:2".into(),
        payload: json!({ "batch_id": 2 }),
    });
    store.commit_as(&caller, &[], &ops).unwrap();
    ops.clear();

    for chunk in 0..20 {
        for j in 0..500 {
            ops.push(CommitOp::EmitEvent {
                kind: "plugin.status".into(),
                actor: caller.principal.clone(),
                target: "node:plugin_status".into(),
                payload: json!({ "n": chunk * 500 + j }),
            });
        }
        store.commit_as(&caller, &[], &ops).unwrap();
        ops.clear();
    }

    // 1. Cold seed must read ZERO event pages on a >12k-event backlog and report warming=true.
    let t_cold = Instant::now();
    let cold = seed_dashboard_snapshot_bounded(None, &store, &store_path, now).unwrap();
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert!(cold.warming, "large cold store must return warming=true immediately");
    assert_eq!(cold.last_promoted_rev, Some(777_001));
    let (cold_pages, cold_reloads, _) = test_cache_stats(&store_path);
    assert_eq!(cold_pages, 0, "cold seed must not scan event backlog");
    assert_eq!(cold_reloads, 1);
    let cold_json = project_dashboard_json(&cold, FlywheelWindow::D4, None, None, now);
    assert_eq!(cold_json["warming"], true);
    assert_eq!(cold_json["summary"]["pending_triage_count"], 1_200);
    assert!(cold_ms < 500.0, "cold seed exceeded budget: {cold_ms:.2}ms");

    // 2. Background refresh backfills all 1,200 tasks + 2 batch events (no double-count).
    let warm = refresh_flywheel_snapshot_sync(None, &store, &store_path, now).unwrap();
    assert!(!warm.warming);
    assert_eq!(warm.items.len(), 1_200);
    assert_eq!(warm.merge_train.batches_assembled, 2);
    let (warm_pages, warm_reloads, warm_gen) = test_cache_stats(&store_path);
    assert!(warm_pages > 0);
    assert_eq!(warm_reloads, 2);

    // 3. Projecting every window (6h/24h/4d/7d) from the shared snapshot is fast & exact.
    for win in [FlywheelWindow::H6, FlywheelWindow::H24, FlywheelWindow::D4, FlywheelWindow::D7] {
        let tp = Instant::now();
        let encoded = project_and_cache(&warm, &store_path, win, None, None, now)
            .map_err(|e| e.1)
            .unwrap();
        let proj_ms = tp.elapsed().as_secs_f64() * 1000.0;
        assert!(proj_ms < 250.0, "projection {} exceeded budget: {proj_ms:.2}ms", win.as_str());
        let val: Value = serde_json::from_slice(&encoded.raw).unwrap();
        assert_eq!(val["items"].as_array().unwrap().len(), MAX_ACTIVE_ITEMS_RETURNED);
        assert_eq!(val["summary"]["active_wip"], 960);
        for b in val["pressure_series"]["buckets"].as_array().unwrap() {
            let total = b["total"].as_u64().unwrap();
            let sum: u64 = b["by_stage"].as_object().unwrap().values().filter_map(Value::as_u64).sum();
            assert_eq!(sum, total);
        }
    }

    // 4. Stale lookup serves cached encoded bytes immediately with needs_refresh=true.
    test_mark_stale(&store_path);
    let t_hit = Instant::now();
    match lookup_dashboard_swr(&store_path, "4d", None, None) {
        DashboardLookup::Encoded { needs_refresh, .. } => assert!(needs_refresh),
        _ => panic!("expected cached Encoded SWR hit"),
    }
    let hit_ms = t_hit.elapsed().as_secs_f64() * 1000.0;
    assert!(hit_ms < 25.0, "SWR cache hit exceeded budget: {hit_ms:.2}ms");

    // 5. Unrelated events (plugin.status) advance the index without reloading nodes or bumping gen.
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::EmitEvent {
                kind: "plugin.status".into(),
                actor: caller.principal.clone(),
                target: "node:plugin_status".into(),
                payload: json!({ "n": 99_999 }),
            }],
        )
        .unwrap();
    let after_noise = refresh_flywheel_snapshot_sync(None, &store, &store_path, now).unwrap();
    assert_eq!(after_noise.generation, warm.generation);
    assert_eq!(after_noise.merge_train.batches_assembled, 2);
    let (noise_pages, noise_reloads, noise_gen) = test_cache_stats(&store_path);
    assert_eq!(noise_pages, warm_pages + 1);
    assert_eq!(noise_reloads, warm_reloads);
    assert_eq!(noise_gen, warm_gen);
    assert!(matches!(
        lookup_dashboard_swr(&store_path, "7d", None, None),
        DashboardLookup::Encoded { needs_refresh: false, .. }
    ));

    // 6. Single-task mutation point-fetches without a full node reload and bumps generation.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-lg-0000".into()),
                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:done".into()],
                body: json!({
                    "title": "Large task 0 done",
                    "status": "done",
                    "channel": "imp::flywheel",
                    "created_ms": now - hour,
                    "updated_at_ms": now,
                    "landed_at_ms": now,
                    "submitted_cl": 2_000_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let after_edit = refresh_flywheel_snapshot_sync(None, &store, &store_path, now).unwrap();
    assert_ne!(after_edit.generation, warm.generation);
    let (_, edit_reloads, _) = test_cache_stats(&store_path);
    assert_eq!(edit_reloads, warm_reloads, "single task edit must not trigger full reload");
    let edited_json = project_dashboard_json(&after_edit, FlywheelWindow::H24, None, None, now);
    assert_eq!(edited_json["summary"]["active_wip"], 959);

    // 7. Invalidation clears cached snapshot while keeping the warmed event index.
    invalidate_flywheel_store(&store_path);
    assert!(matches!(lookup_dashboard_swr(&store_path, "4d", None, None), DashboardLookup::Miss));
    let (pre_pages, _, _) = test_cache_stats(&store_path);
    let reseeded = seed_dashboard_snapshot_bounded(None, &store, &store_path, now).unwrap();
    let (post_pages, _, _) = test_cache_stats(&store_path);
    assert_eq!(post_pages, pre_pages, "reseed at same head_seq must reuse warmed event index");
    assert_eq!(reseeded.merge_train.batches_assembled, 2);
}
