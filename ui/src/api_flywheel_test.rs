use super::*;
use crate::flywheel_index::{
    invalidate_flywheel_store, lookup_dashboard_swr, project_merge_train_metrics,
    prune_merge_train_events, refresh_flywheel_snapshot_sync, seed_dashboard_snapshot_bounded,
    test_cache_stats, test_mark_stale, MergeTrainEvent, MergeTrainEventKind, BINDING_TAG,
    MAX_MERGE_TRAIN_EVENTS, SNAPSHOT_TAG,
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
fn flywheel_dashboard_parked_count_excludes_terminal_and_missing_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("parked_count.db");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::agent("lead").unwrap();
    let now = 1_798_000_000_000i64;

    let put_node = |id: &str, tags: Vec<&str>, body: Value| {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    put_node(
        "task-done-landed",
        vec!["task", "channel:imp::flywheel", "status:done", "parked", "circuit-open"],
        json!({ "title": "Landed", "status": "done", "submitted_cl": 1001, "updated_at_ms": now }),
    );
    put_node(
        "task-done-shipped",
        vec!["task", "channel:imp::flywheel", "status:done", "parked"],
        json!({ "title": "Shipped", "status": "done", "resolution": "already_shipped" }),
    );
    put_node(
        "task-done-superseded",
        vec!["task", "channel:imp::flywheel", "status:done", "parked", "circuit-open"],
        json!({ "title": "Superseded", "status": "done", "resolution": "superseded" }),
    );
    put_node(
        "task-done-duplicate",
        vec!["task", "channel:imp::flywheel", "status:done"],
        json!({ "title": "Duplicate", "status": "done", "resolution": "duplicate" }),
    );
    put_node(
        "task-done-body-only",
        vec!["task", "channel:imp::flywheel"],
        json!({ "title": "Body-only done", "status": "done" }),
    );
    put_node(
        "task-archived",
        vec!["task", "channel:imp::flywheel", "status:archived", "parked"],
        json!({ "title": "Archived", "status": "archived" }),
    );
    put_node(
        "task-deleted",
        vec!["task", "channel:imp::flywheel", "status:blocked", "parked"],
        json!({ "title": "Deleted", "status": "blocked" }),
    );
    store.node_delete(&caller, "task-deleted", None).unwrap();
    put_node("note-not-task", vec!["note", "status:blocked"], json!({ "title": "Not a task" }));

    let put_dispatch = |circuit_open: bool, include_active: bool| {
        let mut tasks = json!({
            "task-done-landed": { "parked": true },
            "task-done-shipped": { "parked": true },
            "task-done-superseded": { "parked": true },
            "task-done-duplicate": { "parked": true },
            "task-done-body-only": { "parked": true },
            "task-archived": { "parked": true },
            "task-deleted": { "parked": true },
            "task-missing": { "parked": true },
            "note-not-task": { "parked": true },
        });
        if include_active {
            tasks["t-blocked-active"] = json!({ "parked": true });
        }
        put_node(
            "state:agent:lead:swarm.task_dispatch.state",
            vec!["state"],
            json!({
                "circuit_open": circuit_open,
                "external_pause_active": false,
                "tasks": tasks,
            }),
        );
    };

    // 1. Only terminal, soft-deleted, missing, and non-task parked entries -> 0 / closed.
    put_dispatch(false, false);
    let out = build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now)
        .unwrap();
    assert_eq!(out["lane_health"]["circuit_breaker"]["parked_count"], 0);
    assert_eq!(out["lane_health"]["circuit_breaker"]["state"], "closed");
    let (_, reloads_initial, _) = test_cache_stats(&store_path);

    // 2. A genuinely active `status:blocked` auto-parked task -> 1 / partial.
    put_node(
        "t-blocked-active",
        vec!["task", "channel:imp::flywheel", "status:blocked", "parked", "circuit-open"],
        json!({ "title": "Blocked", "status": "blocked", "circuit_open": true }),
    );
    put_dispatch(false, true);
    let out_active =
        build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now)
            .unwrap();
    assert_eq!(out_active["lane_health"]["circuit_breaker"]["parked_count"], 1);
    assert_eq!(out_active["lane_health"]["circuit_breaker"]["state"], "partial");

    // 3. Task-only transition to `done` (without updating dispatch state) drops back to
    //    0 / closed incrementally without a full node reload.
    put_node(
        "t-blocked-active",
        vec!["task", "channel:imp::flywheel", "status:done", "parked"],
        json!({ "title": "Blocked now done", "status": "done", "resolution": "superseded" }),
    );
    let out_closed =
        build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now)
            .unwrap();
    assert_eq!(out_closed["lane_health"]["circuit_breaker"]["parked_count"], 0);
    assert_eq!(out_closed["lane_health"]["circuit_breaker"]["state"], "closed");

    // 4. Re-blocking (even with an unclosed `already_shipped` + `pending_cl` conflict) restores
    //    1 / partial, and soft-deleting drops back to 0 / closed without a full reload.
    put_node(
        "t-blocked-active",
        vec!["task", "channel:imp::flywheel", "status:blocked", "parked"],
        json!({
            "title": "Blocked conflict",
            "status": "blocked",
            "resolution": "already_shipped",
            "pending_cl": "4401",
        }),
    );
    let out_reblocked =
        build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now)
            .unwrap();
    assert_eq!(out_reblocked["lane_health"]["circuit_breaker"]["parked_count"], 1);
    assert_eq!(out_reblocked["lane_health"]["circuit_breaker"]["state"], "partial");

    store.node_delete(&caller, "t-blocked-active", None).unwrap();
    let out_deleted =
        build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now)
            .unwrap();
    assert_eq!(out_deleted["lane_health"]["circuit_breaker"]["parked_count"], 0);
    assert_eq!(out_deleted["lane_health"]["circuit_breaker"]["state"], "closed");

    // 5. Global `circuit_open` still reports `open` even when 0 active tasks are parked.
    put_dispatch(true, true);
    let out_open =
        build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now)
            .unwrap();
    assert_eq!(out_open["lane_health"]["circuit_breaker"]["parked_count"], 0);
    assert_eq!(out_open["lane_health"]["circuit_breaker"]["state"], "open");
    let (_, reloads_after, _) = test_cache_stats(&store_path);
    assert_eq!(reloads_after, reloads_initial, "incremental edits must not trigger full reload");

    // 6. Truncated cold seed (> 500 tasks) still point-fetches uncached parked task IDs.
    let trunc_path = dir.path().join("parked_trunc.db");
    let trunc_store = impromptu_store::in_memory_store();
    let put_trunc = |id: &str, tags: Vec<&str>, body: Value| {
        trunc_store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };
    put_trunc(
        "aaa-blocked-first",
        vec!["task", "status:blocked", "parked"],
        json!({ "title": "First", "status": "blocked" }),
    );
    for i in 0..510 {
        let id = format!("mmm-done-{i:03}");
        put_trunc(&id, vec!["task", "status:done"], json!({ "title": id, "status": "done" }));
    }
    put_trunc(
        "zzz-blocked-last",
        vec!["task", "status:blocked", "parked"],
        json!({ "title": "Last", "status": "blocked" }),
    );
    put_trunc(
        "state:agent:lead:swarm.task_dispatch.state",
        vec!["state"],
        json!({
            "circuit_open": false,
            "external_pause_active": false,
            "tasks": {
                "aaa-blocked-first": { "parked": true },
                "zzz-blocked-last": { "parked": true },
                "mmm-done-000": { "parked": true },
                "mmm-done-509": { "parked": true },
                "missing-trunc": { "parked": true },
            },
        }),
    );
    let seed = seed_dashboard_snapshot_bounded(None, &trunc_store, &trunc_path, now).unwrap();
    assert!(seed.truncated, "expected cold seed with >500 tasks to truncate task scan");
    let seed_json = project_dashboard_json(&seed, FlywheelWindow::H24, None, None, now);
    assert_eq!(seed_json["lane_health"]["circuit_breaker"]["parked_count"], 2);
    assert_eq!(seed_json["lane_health"]["circuit_breaker"]["state"], "partial");
}

#[test]
fn flywheel_dashboard_excludes_non_shipped_done_resolutions_from_landed_throughput() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let now = 1_797_900_000_000i64;
    let put = |id: &str, status: &str, res: Option<&str>, sub: Option<u64>| {
        let mut body = json!({
            "title": id,
            "status": status,
            "channel": "imp::flywheel",
            "created_ms": now - 60_000,
            "updated_at_ms": now - 1_000,
        });
        if let Some(r) = res {
            body["resolution"] = json!(r);
        }
        if let Some(cl) = sub {
            body["submitted_cl"] = json!(cl);
            body["landed_at_ms"] = json!(now - 1_000);
        }
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "channel:imp::flywheel".into(), format!("status:{status}")],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };
    put("t-landed", "done", None, Some(42));
    put("t-sup", "done", Some("superseded"), None);
    put("t-ship", "done", Some("already_shipped"), None);
    put("t-dup", "done", Some("duplicate"), None);
    put("t-nocode", "done", Some("no_code"), None);
    put("t-ship-rev", "in_review", Some("already_shipped"), None);

    let dash = build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now).unwrap();
    assert_eq!(dash["summary"]["landed_in_window"], 1);
    assert_eq!(dash["summary"]["active_wip"], 1);
}

#[test]
fn dashboard_aggregates_merge_train_batch_events_and_active_prep() {
    use impromptu_store::{human_caller, CommitOp};
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("merge_train_ui.db");
    let store = impromptu_store::in_memory_store();
    let caller = human_caller();
    let started = epoch_now_ms();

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
                        "started_at_ms": started - 1000,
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

    let now = epoch_now_ms();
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
fn flywheel_snapshot_projects_canonical_pending_and_submitted_change() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("canon.db");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let now = epoch_now_ms();
    for (id, body) in [
        (
            "t-pend",
            json!({ "title": "P", "status": "approved", "channel": "imp::flywheel", "pending_change": "cl/42001", "pending_cl": "111", "created_ms": now - 1_000, "updated_at_ms": now }),
        ),
        (
            "t-sub",
            json!({ "title": "S", "status": "approved", "channel": "imp::flywheel", "submitted_change": { "id": "cl/42002" }, "created_ms": now - 1_000, "updated_at_ms": now }),
        ),
        (
            "t-oss",
            json!({ "title": "O", "status": "approved", "channel": "imp::flywheel", "submitted_change": "deadbeef12", "created_ms": now - 1_000, "updated_at_ms": now }),
        ),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:approved".into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let out = build_dashboard_json(None, &store, &store_path, FlywheelWindow::D4, None, None, now + 100).unwrap();
    let items = out["items"].as_array().unwrap();
    let find = |id: &str| items.iter().find(|i| i["id"] == id).unwrap();
    assert_eq!(find("t-pend")["stage"], "approved");
    assert_eq!(find("t-pend")["change_ref"], "cl/42001");
    assert_eq!(find("t-sub")["stage"], "submitted");
    assert_eq!(find("t-sub")["change_ref"], "cl/42002");
    assert_eq!(find("t-oss")["stage"], "submitted");
    assert_eq!(find("t-oss")["change_ref"], "deadbeef12");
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
    let assembled_total = |s: &FlywheelBaseSnapshot| {
        project_merge_train_metrics(&s.merge_train_events, i64::MIN, i64::MAX).batches_assembled
    };
    assert_eq!(assembled_total(&warm), 2);
    let (warm_pages, warm_reloads, warm_gen) = test_cache_stats(&store_path);
    assert!(warm_pages > 0);
    assert_eq!(warm_reloads, 2);

    // 3. Projecting every window (6h/24h/4d/7d) from the shared snapshot is fast & exact.
    for win in [FlywheelWindow::H6, FlywheelWindow::H24, FlywheelWindow::D4, FlywheelWindow::D7] {
        let tp = Instant::now();
        let encoded = project_and_cache(&warm, &store_path, win, None, None, 0, now)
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
    match lookup_dashboard_swr(&store_path, "4d", None, None, 0) {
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
    assert_eq!(assembled_total(&after_noise), 2);
    let (noise_pages, noise_reloads, noise_gen) = test_cache_stats(&store_path);
    assert_eq!(noise_pages, warm_pages + 1);
    assert_eq!(noise_reloads, warm_reloads);
    assert_eq!(noise_gen, warm_gen);
    assert!(matches!(
        lookup_dashboard_swr(&store_path, "7d", None, None, 0),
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
    assert!(matches!(lookup_dashboard_swr(&store_path, "4d", None, None, 0), DashboardLookup::Miss));
    let (pre_pages, _, _) = test_cache_stats(&store_path);
    let reseeded = seed_dashboard_snapshot_bounded(None, &store, &store_path, now).unwrap();
    let (post_pages, _, _) = test_cache_stats(&store_path);
    assert_eq!(post_pages, pre_pages, "reseed at same head_seq must reuse warmed event index");
    assert_eq!(assembled_total(&reseeded), 2);
}

#[test]
fn flywheel_dashboard_projects_item_blockers_and_refreshes_on_depends_on_edge() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let now = 1_797_900_000_000i64;

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-pre".into()),
                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:in_progress".into()],
                body: json!({
                    "title": "Publish page schema",
                    "status": "in_progress",
                    "channel": "imp::flywheel",
                    "created_ms": now - 60_000,
                    "updated_at_ms": now - 30_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-dep".into()),
                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:blocked".into()],
                body: json!({
                    "title": "Wire dynamic pages",
                    "status": "blocked",
                    "channel": "imp::flywheel",
                    "active_form": "Awaiting 1/1 review on change 99",
                    "last_promote_error": "Error: \"server failed (failed health probes (1s): GET /api/models returned HTTP 404; server log tail: ok)\"",
                    "created_ms": now - 50_000,
                    "updated_at_ms": now - 20_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let dash1 = build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now).unwrap();
    let find_item = |d: &Value, id: &str| {
        d["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["id"] == id)
            .cloned()
            .unwrap()
    };
    let it1 = find_item(&dash1, "task-dep");
    assert_eq!(it1["blocker"]["category"], "failure");
    assert_eq!(it1["blocker"]["label"], "Promote failed");
    assert_eq!(it1["blocker"]["summary"], "Promote failed: GET /api/models returned HTTP 404");
    assert!(it1["blocker"].get("detail").is_none());

    // Adding a `depends_on` edge refreshes the cached blocker without a full task edit.
    store
        .edge_put_kind(
            &caller,
            "task-dep",
            &impromptu_store::Handle::Node("task-pre".into()),
            "depends_on",
        )
        .unwrap();
    let dash2 = build_dashboard_json(None, &store, &store_path, FlywheelWindow::H24, None, None, now + 1000).unwrap();
    let it2 = find_item(&dash2, "task-dep");
    assert_eq!(it2["blocker"]["category"], "dependency");
    assert_eq!(it2["blocker"]["summary"], "Blocked by 1 task: Publish page schema");
}

#[test]
fn dashboard_scopes_merge_train_tiers_dwell_and_landed_items_to_window() {
    use impromptu_store::{human_caller, CommitOp};
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("window_scope.db");
    let store = impromptu_store::in_memory_store();
    let caller = human_caller();
    let hour = 3_600_000i64;
    let day = 24 * hour;

    // 1. Merge-train batch events must be projected strictly inside [window_start_ms, now_ms].
    store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.assembled".into(),
                    actor: caller.principal.clone(),
                    target: "batch:9".into(),
                    payload: json!({ "batch_id": 9, "prep_ms": 100, "overlap_ms": 60 }),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.peeled".into(),
                    actor: caller.principal.clone(),
                    target: "batch:9".into(),
                    payload: json!({ "batch_id": 9, "task_id": "t-peel" }),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.submitted".into(),
                    actor: caller.principal.clone(),
                    target: "batch:9".into(),
                    payload: json!({ "batch_id": 9, "rev": 900, "submit_ms": 40, "overlap_ms": 250 }),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.promoted".into(),
                    actor: caller.principal.clone(),
                    target: "batch:9".into(),
                    payload: json!({ "batch_id": 9, "rev": 900, "promote_ms": 500 }),
                },
            ],
        )
        .unwrap();
    let t_ev = epoch_now_ms();
    let snap = refresh_flywheel_snapshot_sync(None, &store, &store_path, t_ev).unwrap();

    let mt_at = |win: FlywheelWindow, at: i64| {
        project_dashboard_json(&snap, win, None, None, at)["lane_health"]["merge_train"].clone()
    };
    let assert_mt_empty = |mt: &Value, label: &str| {
        assert_eq!(mt["batches_assembled"], 0, "{label}: assembled");
        assert_eq!(mt["batches_submitted"], 0, "{label}: submitted");
        assert_eq!(mt["batches_promoted"], 0, "{label}: promoted");
        assert_eq!(mt["peeled_conflicts"], 0, "{label}: peeled");
        assert_eq!(mt["total_overlap_ms"], 0, "{label}: total_overlap_ms");
        assert!(mt["last_batch_id"].is_null(), "{label}: last_batch_id");
    };
    assert_mt_empty(&mt_at(FlywheelWindow::H6, t_ev + 10 * hour), "10h-old in 6h");
    let in_24h = mt_at(FlywheelWindow::H24, t_ev + 10 * hour);
    assert_eq!(in_24h["batches_assembled"], 1);
    assert_eq!(in_24h["batches_submitted"], 1);
    assert_eq!(in_24h["batches_promoted"], 1);
    assert_eq!(in_24h["peeled_conflicts"], 1);
    assert_eq!(in_24h["total_overlap_ms"], 250);
    assert_eq!(in_24h["last_batch_id"], 9);

    assert_mt_empty(&mt_at(FlywheelWindow::H24, t_ev + 3 * day), "3d-old in 24h");
    assert_eq!(mt_at(FlywheelWindow::D4, t_ev + 3 * day)["batches_assembled"], 1);
    assert_mt_empty(&mt_at(FlywheelWindow::D4, t_ev + 6 * day), "6d-old in 4d");
    assert_eq!(mt_at(FlywheelWindow::D7, t_ev + 6 * day)["batches_assembled"], 1);
    assert_mt_empty(&mt_at(FlywheelWindow::D7, t_ev + 8 * day), "8d-old in 7d");
    assert_mt_empty(&mt_at(FlywheelWindow::H6, t_ev - hour), "future +1h in 6h");

    // 2. Floored first throughput bucket must not leak into summary.landed_by_tier,
    //    and future transitions must not pollute/inflate stage_dwell.
    let tier_path = dir.path().join("tier_scope.db");
    let tier_store = impromptu_store::in_memory_store();
    let base_hr = (1_797_900_000_000i64 / hour) * hour;
    let now = base_hr + 30 * 60_000;
    let tp_start = base_hr - 6 * hour; // window_start is tp_start + 30m
    tier_store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("state:human:owner:flywheel.executor.ext.snapshot".into()),
                tags: vec!["state".into(), SNAPSHOT_TAG.into()],
                body: json!({
                    "schema_version": 1,
                    "executor": { "id": "ext", "label": "Ext", "kind": "external" },
                    "updated_at_ms": now,
                    "items": [
                        {
                            "id": "pre-win-docs",
                            "title": "Landed in floored bucket before window_start",
                            "stage": "landed",
                            "created_ms": tp_start - hour,
                            "updated_at_ms": tp_start + 10 * 60_000,
                            "landed_ms": tp_start + 10 * 60_000,
                            "batch_tier": "docs"
                        },
                        {
                            "id": "in-win-ui",
                            "title": "Landed inside 6h window",
                            "stage": "landed",
                            "created_ms": now - hour,
                            "updated_at_ms": now - 10 * 60_000,
                            "landed_ms": now - 10 * 60_000,
                            "batch_tier": "ui"
                        },
                        {
                            "id": "future-transition",
                            "title": "Active with future transition",
                            "stage": "in_review",
                            "created_ms": now - 20 * 60_000,
                            "updated_at_ms": now + 10 * 60_000,
                            "transitions": [
                                { "at_ms": now - 20 * 60_000, "stage": "working" },
                                { "at_ms": now + 10 * 60_000, "stage": "in_review" }
                            ]
                        }
                    ]
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let tier_out = build_dashboard_json(None, &tier_store, &tier_path, FlywheelWindow::H6, None, None, now).unwrap();
    assert_eq!(tier_out["summary"]["landed_in_window"], 1);
    assert_eq!(tier_out["throughput_series"]["buckets"][0]["total"], 1);
    assert_eq!(tier_out["throughput_series"]["buckets"][0]["by_tier"]["docs"], 1);
    assert_eq!(
        tier_out["summary"]["landed_by_tier"],
        json!({ "docs": 0, "ui": 1, "binary": 0, "other": 0 })
    );
    let stages = tier_out["stages"].as_array().unwrap();
    let working = stages.iter().find(|s| s["id"] == "working").unwrap();
    let in_review = stages.iter().find(|s| s["id"] == "in_review").unwrap();
    assert_eq!(working["median_dwell_ms"], 20 * 60_000);
    assert!(in_review["median_dwell_ms"].is_null(), "future transition must not emit 0ms dwell");
    assert_eq!(tier_out["items_total"], 2);
    assert_eq!(tier_out["items_truncated"], false);

    // 3. Truncating > 250 items keeps active first, sorts landed newest-first, and reports totals.
    let cap_path = dir.path().join("cap_scope.db");
    let cap_store = impromptu_store::in_memory_store();
    let mut ops = Vec::with_capacity(270);
    for i in 0..10 {
        ops.push(CommitOp::PutNode {
            id: Some(format!("task-act-{i:02}")),
            tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:in_progress".into()],
            owner: caller.principal.clone(),
            body: json!({
                "title": format!("Active {i}"),
                "status": "in_progress",
                "channel": "imp::flywheel",
                "priority": i % 3,
                "created_ms": now - 2 * hour,
                "updated_at_ms": now - hour,
            }),
        });
    }
    for i in 0..260 {
        let landed_at = now - (260 - i as i64) * 60_000;
        ops.push(CommitOp::PutNode {
            id: Some(format!("task-lnd-{i:03}")),
            tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:done".into()],
            owner: caller.principal.clone(),
            body: json!({
                "title": format!("Landed {i}"),
                "status": "done",
                "channel": "imp::flywheel",
                // Give oldest P0 and newest P2 so priority-first sorting fails loudly.
                "priority": if i == 259 { 2 } else { i % 3 },
                "created_ms": landed_at - 30 * 60_000,
                "updated_at_ms": landed_at,
                "landed_at_ms": landed_at,
                "submitted_cl": 3_000_000 + i,
            }),
        });
    }
    cap_store.commit_as(&caller, &[], &ops).unwrap();
    let cap_out = build_dashboard_json(None, &cap_store, &cap_path, FlywheelWindow::H24, None, None, now).unwrap();
    let items = cap_out["items"].as_array().unwrap();
    assert_eq!(items.len(), MAX_ACTIVE_ITEMS_RETURNED);
    assert_eq!(cap_out["items_total"], 270);
    assert_eq!(cap_out["items_truncated"], true);
    assert_eq!(cap_out["summary"]["landed_in_window"], 260);
    assert!(items[..10].iter().all(|it| it["is_active"] == true));
    assert_eq!(items[10]["id"], "task-lnd-259");
    assert_eq!(items[249]["id"], "task-lnd-020");
    assert!(!items.iter().any(|it| it["id"] == "task-lnd-000"));

    // 4. Mixed multi-window merge-train events (-15d/-10d/-6d/-2d/-12h/-2h/+1h) + 14d & cap pruning.
    let mk_asm = |at_ms: i64, id: u64| MergeTrainEvent {
        at_ms,
        batch_id: Some(id),
        kind: MergeTrainEventKind::Assembled { prep_ms: Some(id * 10), overlap_ms: None },
    };
    let mut mixed = vec![
        mk_asm(now - 15 * day, 1),
        mk_asm(now - 10 * day, 2),
        mk_asm(now - 6 * day, 3),
        MergeTrainEvent { at_ms: now - 2 * day, batch_id: Some(4), kind: MergeTrainEventKind::Peeled },
        mk_asm(now - 2 * day, 4),
        mk_asm(now - 12 * hour, 5),
        MergeTrainEvent {
            at_ms: now - 12 * hour,
            batch_id: Some(5),
            kind: MergeTrainEventKind::Submitted { submit_ms: Some(50), overlap_ms: Some(100) },
        },
        mk_asm(now - 2 * hour, 6),
        MergeTrainEvent {
            at_ms: now - 2 * hour,
            batch_id: Some(6),
            kind: MergeTrainEventKind::Submitted { submit_ms: Some(60), overlap_ms: Some(200) },
        },
        mk_asm(now + hour, 7),
    ];
    prune_merge_train_events(&mut mixed, now);
    assert!(!mixed.iter().any(|e| e.batch_id == Some(1)), "15d-old event must be pruned");
    assert!(mixed.iter().any(|e| e.batch_id == Some(2)), "10d-old event stays inside 14d index");

    let m6 = project_merge_train_metrics(&mixed, now - 6 * hour, now);
    assert_eq!((m6.batches_assembled, m6.batches_submitted, m6.peeled_conflicts, m6.total_overlap_ms, m6.last_batch_id), (1, 1, 0, 200, Some(6)));
    let m24 = project_merge_train_metrics(&mixed, now - day, now);
    assert_eq!((m24.batches_assembled, m24.batches_submitted, m24.peeled_conflicts, m24.total_overlap_ms, m24.last_batch_id), (2, 2, 0, 300, Some(6)));
    let m4d = project_merge_train_metrics(&mixed, now - 4 * day, now);
    assert_eq!((m4d.batches_assembled, m4d.batches_submitted, m4d.peeled_conflicts, m4d.last_batch_id), (3, 2, 1, Some(6)));
    let m7d = project_merge_train_metrics(&mixed, now - 7 * day, now);
    assert_eq!((m7d.batches_assembled, m7d.batches_submitted, m7d.peeled_conflicts, m7d.last_batch_id), (4, 2, 1, Some(6)));

    let mut overflow: Vec<MergeTrainEvent> = (0..(MAX_MERGE_TRAIN_EVENTS + 25))
        .map(|i| mk_asm(now - hour + i as i64, i as u64))
        .collect();
    prune_merge_train_events(&mut overflow, now);
    assert_eq!(overflow.len(), MAX_MERGE_TRAIN_EVENTS);
    assert_eq!(overflow.first().and_then(|e| e.batch_id), Some(25));
    assert_eq!(overflow.last().and_then(|e| e.batch_id), Some((MAX_MERGE_TRAIN_EVENTS + 24) as u64));
}

struct M12BindingSpec<'a> {
    id: &'a str,
    source: &'a str,
    triage_tag: &'a str,
    triage_state: Value,
    phase: &'a str,
    execution_id: Option<&'a str>,
    metadata: Value,
    at_ms: i64,
}

fn put_m12_binding(store: &Store, caller: &Caller, spec: M12BindingSpec<'_>) {
    let M12BindingSpec {
        id,
        source,
        triage_tag,
        triage_state,
        phase,
        execution_id,
        metadata,
        at_ms,
    } = spec;
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags: vec![
                    BINDING_TAG.into(),
                    format!("source:{source}"),
                    format!("triage:{triage_tag}"),
                    format!("phase:{phase}"),
                ],
                body: json!({
                    "binding_id": id,
                    "dedup_key": format!("{source}:{id}"),
                    "source_name": source,
                    "source_item_id": id,
                    "title": format!("Finding {id}"),
                    "priority": 1,
                    "triage_state": triage_state,
                    "execution_phase": phase,
                    "execution_id": execution_id,
                    "metadata": metadata,
                    "created_at_ms": at_ms,
                    "updated_at_ms": at_ms,
                }),
                expected_version: None,
            },
        )
        .unwrap();
}

#[test]
fn m1_2_property_reconciles_canonical_kpis_verdict_dag_waits_and_auto_fixing() {
    use crate::flywheel_index::build_health_scorecard_json;
    use impromptu_store::Handle;

    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.flywheel.health]
enabled = true

[[plugins.flywheel.health.suites]]
id = "arch"
label = "Architecture"
kind = "arch"
gate = "triage"
check_cmd = ["true"]
"#,
    )
    .unwrap();
    let caller = Caller::raw("store");
    let hour = 3_600_000i64;
    let day = 86_400_000i64;
    let now = 1_798_050_000_000i64;
    let no_change_resolutions = ["already_shipped", "duplicate", "superseded", "no_code", "wontfix"];

    for seed in 0..32u64 {
        let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let store = impromptu_store::in_memory_store();
        let store_path = dir.path().join(format!("prop_{seed}.db"));

        // Ensure dedicated coverage of: healthy_idle (seed 0), pure DAG-wait swarm_working (seed 1),
        // operator pause action_needed (seed 2), paused_breaker_open blocking (seed 3), plus 28
        // randomized combinations of tasks, deps, parks, bindings, landings, and train states.
        let n_ready = match seed {
            0 | 1 => 0,
            _ => (next_u64(&mut rng) % 4) as usize,
        };
        let ready_over_sla = seed >= 4 && (next_u64(&mut rng) & 3 == 0) && n_ready > 0;
        let n_dag = match seed {
            0 => 0,
            1 => 3,
            _ => (next_u64(&mut rng) % 4) as usize,
        };
        let n_attn_blocked = match seed {
            0..=2 => 0,
            _ => (next_u64(&mut rng) % 3) as usize,
        };
        let n_stopped = match seed {
            0 => 1, // stopped-only task must NOT prevent healthy_idle
            1 => 0,
            _ => (next_u64(&mut rng) % 3) as usize,
        };
        let n_working = match seed {
            0 => 0,
            1 => 1,
            _ => (next_u64(&mut rng) % 4) as usize,
        };
        let n_review = if seed <= 1 { 0 } else { (next_u64(&mut rng) % 3) as usize };
        let n_approved = if seed <= 1 { 0 } else { (next_u64(&mut rng) % 3) as usize };
        let n_submitted = if seed <= 1 { 0 } else { (next_u64(&mut rng) % 3) as usize };
        let n_landed = if seed == 0 { 1 } else { (next_u64(&mut rng) % 7) as usize };
        let n_no_change = if seed == 0 { 1 } else { (next_u64(&mut rng) % 5) as usize };

        let mut blocker_id: Option<String> = None;
        for i in 0..n_working {
            let id = format!("task-work-{i}");
            if blocker_id.is_none() {
                blocker_id = Some(id.clone());
            }
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(id),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            "status:in_progress".into(),
                        ],
                        body: json!({
                            "title": format!("Working {i}"),
                            "status": "in_progress",
                            "owner": format!("worker-{i}"),
                            "channel": "imp::flywheel",
                            "created_ms": now - 20 * 60_000,
                            "updated_at_ms": now - 5 * 60_000,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        if n_dag > 0 && blocker_id.is_none() {
            // Create a fresh ready root dependency if no working task exists.
            let root = "task-dag-root".to_string();
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(root.clone()),
                        tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:todo".into()],
                        body: json!({
                            "title": "DAG root",
                            "status": "todo",
                            "channel": "imp::flywheel",
                            "created_ms": now - 5 * 60_000,
                            "updated_at_ms": now - 5 * 60_000,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
            blocker_id = Some(root);
        }
        let expected_ready = n_ready + usize::from(n_dag > 0 && n_working == 0);

        for i in 0..n_ready {
            let age_ms = if ready_over_sla && i == 0 {
                60 * 60_000
            } else {
                10 * 60_000
            };
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(format!("task-ready-{i}")),
                        tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:todo".into()],
                        body: json!({
                            "title": format!("Ready {i}"),
                            "status": "todo",
                            "channel": "imp::flywheel",
                            "created_ms": now - age_ms,
                            "updated_at_ms": now - age_ms,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        for i in 0..n_dag {
            let id = format!("task-dag-{i}");
            let st = if i % 2 == 0 { "blocked" } else { "todo" };
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(id.clone()),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            format!("status:{st}"),
                        ],
                        body: json!({
                            "title": format!("DAG waiting {i}"),
                            "status": st,
                            "channel": "imp::flywheel",
                            // Old age (3h) verifies DAG waits never trigger queued bottleneck SLA!
                            "created_ms": now - 3 * hour,
                            "updated_at_ms": now - 3 * hour,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
            store
                .edge_put_kind(
                    &caller,
                    &id,
                    &Handle::Node(blocker_id.clone().unwrap()),
                    "depends_on",
                )
                .unwrap();
        }

        let mut parked_map = serde_json::Map::new();
        for i in 0..n_attn_blocked {
            let id = format!("task-attn-{i}");
            match i % 3 {
                0 => {
                    // Zombie-parked `todo` task in dispatcher `parked` map.
                    store
                        .node_put(
                            &caller,
                            NodePutReq {
                                id: Some(id.clone()),
                                tags: vec![
                                    "task".into(),
                                    "channel:imp::flywheel".into(),
                                    "status:todo".into(),
                                ],
                                body: json!({
                                    "title": format!("Parked todo {i}"),
                                    "status": "todo",
                                    "channel": "imp::flywheel",
                                    "created_ms": now - 30 * 60_000,
                                    "updated_at_ms": now - 15 * 60_000,
                                }),
                                expected_version: None,
                            },
                        )
                        .unwrap();
                    parked_map.insert(
                        id,
                        json!({
                            "parked": true,
                            "park_reason": "verify failed 3x",
                            "consecutive_failures": 3,
                            "parked_at_ms": now - 15 * 60_000,
                        }),
                    );
                }
                1 => {
                    store
                        .node_put(
                            &caller,
                            NodePutReq {
                                id: Some(id),
                                tags: vec![
                                    "task".into(),
                                    "channel:imp::flywheel".into(),
                                    "status:blocked".into(),
                                ],
                                body: json!({
                                    "title": format!("Waiting on human {i}"),
                                    "status": "blocked",
                                    "waiting_on": "human:owner",
                                    "channel": "imp::flywheel",
                                    "created_ms": now - 25 * 60_000,
                                    "updated_at_ms": now - 10 * 60_000,
                                }),
                                expected_version: None,
                            },
                        )
                        .unwrap();
                }
                _ => {
                    // Prose-only stranded blocked task (no typed `depends_on`).
                    store
                        .node_put(
                            &caller,
                            NodePutReq {
                                id: Some(id),
                                tags: vec![
                                    "task".into(),
                                    "channel:imp::flywheel".into(),
                                    "status:blocked".into(),
                                ],
                                body: json!({
                                    "title": format!("Stranded {i}"),
                                    "status": "blocked",
                                    "blocked_reason": "missing upstream artifact",
                                    "channel": "imp::flywheel",
                                    "created_ms": now - 40 * 60_000,
                                    "updated_at_ms": now - 20 * 60_000,
                                }),
                                expected_version: None,
                            },
                        )
                        .unwrap();
                }
            }
        }

        for i in 0..n_stopped {
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(format!("task-stop-{i}")),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            "status:blocked".into(),
                        ],
                        body: json!({
                            "title": format!("Stopped {i}"),
                            "status": "blocked",
                            "stopped": true,
                            "parked_reason": "Stopped by operator",
                            "channel": "imp::flywheel",
                            "created_ms": now - 2 * hour,
                            "updated_at_ms": now - hour,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        for i in 0..n_review {
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(format!("task-rev-{i}")),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            "status:in_review".into(),
                        ],
                        body: json!({
                            "title": format!("Review {i}"),
                            "status": "in_review",
                            "channel": "imp::flywheel",
                            "created_ms": now - 15 * 60_000,
                            "updated_at_ms": now - 4 * 60_000,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        let mut prep_ids = Vec::new();
        for i in 0..n_approved {
            let id = format!("task-app-{i}");
            if i == 0 {
                prep_ids.push(id.clone());
            }
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(id),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            "status:approved".into(),
                        ],
                        body: json!({
                            "title": format!("Approved {i}"),
                            "status": "approved",
                            "channel": "imp::flywheel",
                            "created_ms": now - 12 * 60_000,
                            "updated_at_ms": now - 2 * 60_000,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        if !prep_ids.is_empty() {
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some("state:flywheel.merge_train.state".into()),
                        tags: vec!["state".into()],
                        body: json!({
                            "active_prep": {
                                "batch_id": 42,
                                "phase": "verifying",
                                "candidate_task_ids": prep_ids,
                            }
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        for i in 0..n_submitted {
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(format!("task-sub-{i}")),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            "status:approved".into(),
                        ],
                        body: json!({
                            "title": format!("Promoting {i}"),
                            "status": "approved",
                            "submitted_cl": (500 + i) as u64,
                            "channel": "imp::flywheel",
                            "created_ms": now - 18 * 60_000,
                            "updated_at_ms": now - 60_000,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        let landing_offsets = [
            20 * 60_000,
            3 * hour,
            12 * hour,
            2 * day,
            5 * day,
            10 * day,
            30 * 60_000,
        ];
        for i in 0..n_landed {
            let off = landing_offsets[i % landing_offsets.len()];
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(format!("task-land-{i}")),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            "status:done".into(),
                        ],
                        body: json!({
                            "title": format!("Landed {i}"),
                            "status": "done",
                            "submitted_cl": (300 + i) as u64,
                            "channel": "imp::flywheel",
                            "created_ms": now - off - 15 * 60_000,
                            "updated_at_ms": now - off,
                            "promoted_at_ms": now - off,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        for i in 0..n_no_change {
            let res = no_change_resolutions[(i + seed as usize) % no_change_resolutions.len()];
            let off = landing_offsets[(i + 1) % landing_offsets.len()];
            store
                .node_put(
                    &caller,
                    NodePutReq {
                        id: Some(format!("task-nc-{i}")),
                        tags: vec![
                            "task".into(),
                            "channel:imp::flywheel".into(),
                            "status:done".into(),
                        ],
                        body: json!({
                            "title": format!("Closed no change {i}"),
                            "status": "done",
                            "resolution": res,
                            "channel": "imp::flywheel",
                            "created_ms": now - off - 10 * 60_000,
                            "updated_at_ms": now - off,
                        }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        // Dispatch state (circuit breaker / operator pause / parked map).
        let (circuit_open, ext_pause) = match seed {
            0 | 1 => (false, false),
            2 => (false, true),
            3 => (true, true),
            _ => (
                next_u64(&mut rng).is_multiple_of(7),
                next_u64(&mut rng).is_multiple_of(6),
            ),
        };
        store
            .node_put(
                &Caller::raw("store"),
                NodePutReq {
                    id: Some("state:swarm.task_dispatch.state".into()),
                    tags: vec!["state".into()],
                    body: json!({
                        "circuit_open": circuit_open,
                        "external_pause_active": ext_pause,
                        "circuit_opened_at_ms": if circuit_open || ext_pause { json!(now - 60_000) } else { Value::Null },
                        "tasks": Value::Object(parked_map),
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &Caller::raw("store"),
                NodePutReq {
                    id: Some("state:flywheel.promote_train.state".into()),
                    tags: vec!["state".into()],
                    body: json!({
                        "last_promoted_rev": 450u64,
                        "last_promoted_binary_rev": 448u64,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();

        // Triage bindings across states: pending, future-deferred, expired-deferred, fixing
        // (linked to active working task), accepted-landed (linked to done task), rejected,
        // and clean-run auto-resolved (pending + cancelled).
        let mut exp_pending = 0usize;
        let mut exp_fixing = 0usize;
        let mut exp_snoozed = 0usize;
        let mut exp_dismissed = 0usize;

        // Future deferred & rejected & auto-resolved & accepted-terminal never trigger needs_you!
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: "b-fut",
                source: "health:arch",
                triage_tag: "deferred",
                triage_state: json!({"state": "deferred", "by": "human:owner", "at_ms": now - 1000, "until_ms": now + hour}),
                phase: "awaiting_triage",
                execution_id: None,
                metadata: json!({"rule_id": "G1", "severity": "error"}),
                at_ms: now - 1000,
            },
        );
        exp_snoozed += 1;

        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: "b-rej",
                source: "health:arch",
                triage_tag: "rejected",
                triage_state: json!({"state": "rejected", "by": "human:owner", "at_ms": now - 1000, "reason": "false positive"}),
                phase: "cancelled",
                execution_id: None,
                metadata: json!({"rule_id": "G2", "severity": "error"}),
                at_ms: now - 1000,
            },
        );
        exp_dismissed += 1;

        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: "b-autoresolved",
                source: "health:arch",
                triage_tag: "resolved",
                triage_state: json!({"state": "pending"}),
                phase: "cancelled",
                execution_id: None,
                metadata: json!({"rule_id": "G3", "severity": "error", "health_resolved": true, "auto_resolve_reason": "auto_resolved_clean_runs(count=2, rev=450)"}),
                at_ms: now - 1000,
            },
        );

        if n_landed > 0 {
            put_m12_binding(
                &store,
                &caller,
                M12BindingSpec {
                    id: "b-acc-done",
                    source: "health:arch",
                    triage_tag: "accepted",
                    triage_state: json!({"state": "accepted", "by": "human:owner", "at_ms": now - 5000, "executor": "impromptu"}),
                    phase: "in_progress",
                    execution_id: Some("task-land-0"),
                    metadata: json!({"rule_id": "G4", "severity": "error"}),
                    at_ms: now - 5000,
                },
            );
        }

        if n_working > 0 && (seed == 1 || seed % 2 == 1) {
            put_m12_binding(
                &store,
                &caller,
                M12BindingSpec {
                    id: "b-fixing",
                    source: "health:arch",
                    triage_tag: "accepted",
                    triage_state: json!({"state": "accepted", "by": "human:owner", "at_ms": now - 3000, "executor": "impromptu"}),
                    phase: "in_progress",
                    execution_id: Some("task-work-0"),
                    metadata: json!({"rule_id": "G5", "severity": "error"}),
                    at_ms: now - 3000,
                },
            );
            exp_fixing += 1;
        }

        if seed >= 4 && (next_u64(&mut rng) & 1 == 1) {
            put_m12_binding(
                &store,
                &caller,
                M12BindingSpec {
                    id: "b-pend",
                    source: "health:arch",
                    triage_tag: "pending",
                    triage_state: json!({"state": "pending"}),
                    phase: "awaiting_triage",
                    execution_id: None,
                    metadata: json!({"rule_id": "G6", "severity": "error"}),
                    at_ms: now - 2000,
                },
            );
            exp_pending += 1;
        }
        if seed >= 4 && (next_u64(&mut rng) & 1 == 1) {
            put_m12_binding(
                &store,
                &caller,
                M12BindingSpec {
                    id: "b-exp-def",
                    source: "shift_left",
                    triage_tag: "deferred",
                    triage_state: json!({"state": "deferred", "by": "human:owner", "at_ms": now - hour, "until_ms": now - 1}),
                    phase: "awaiting_triage",
                    execution_id: None,
                    metadata: json!({}),
                    at_ms: now - hour,
                },
            );
            exp_pending += 1;
        }

        let snap = refresh_flywheel_snapshot_sync(Some(&cfg_path), &store, &store_path, now).unwrap();
        let health = build_health_scorecard_json(Some(&cfg_path), &store, now, false).unwrap();

        let mut prev_landed: Option<u64> = None;
        for win in [
            FlywheelWindow::H6,
            FlywheelWindow::H24,
            FlywheelWindow::D4,
            FlywheelWindow::D7,
        ] {
            let dash = project_dashboard_json(&snap, win, None, None, now);
            let s = &dash["summary"];
            let v = &dash["verdict"];

            // 1. Queued algebraic conservation: Q == ready + dag_waiting + attention_blocked + stopped.
            let q = s["queued"].as_u64().unwrap() as usize;
            let r = s["ready"].as_u64().unwrap() as usize;
            let dw = s["dag_waiting"].as_u64().unwrap() as usize;
            let ab = s["attention_blocked"].as_u64().unwrap() as usize;
            let st = s["stopped"].as_u64().unwrap() as usize;
            assert_eq!(q, r + dw + ab + st, "seed={seed} win={win:?}: queued conservation");
            assert_eq!(
                (r, dw, ab, st),
                (expected_ready, n_dag, n_attn_blocked, n_stopped),
                "seed={seed}: exact queued partition"
            );

            // DAG waits NEVER trigger false queued bottleneck!
            if ab == 0 && !ready_over_sla {
                assert_ne!(
                    s["bottleneck_stage"].as_str(),
                    Some("queued"),
                    "seed={seed}: healthy DAG waits / fresh ready must never bottleneck queued"
                );
            }

            // 2. Stage & WIP conservation.
            let working = s["working"].as_u64().unwrap() as usize;
            let review = s["in_review"].as_u64().unwrap() as usize;
            let in_flight = s["in_flight"].as_u64().unwrap() as usize;
            let approved = s["approved"].as_u64().unwrap() as usize;
            let in_batch = s["approved_in_batch"].as_u64().unwrap() as usize;
            let wait_batch = s["approved_waiting_batch"].as_u64().unwrap() as usize;
            let submitted = s["submitted"].as_u64().unwrap() as usize;
            assert_eq!(in_flight, working + review);
            assert_eq!(approved, in_batch + wait_batch);
            assert_eq!(
                s["active_wip"].as_u64().unwrap() as usize,
                q + in_flight + approved + submitted
            );

            // 3. Done reconciliation & monotonic window landings.
            let l_win = s["landed_in_window"].as_u64().unwrap();
            let l_1h = s["landed_last_1h"].as_u64().unwrap();
            let l_all = s["landed_all_time"].as_u64().unwrap();
            let nc_all = s["closed_no_change_all_time"].as_u64().unwrap();
            let total_done = s["total_done"].as_u64().unwrap();
            assert_eq!(l_all, n_landed as u64, "seed={seed}");
            assert_eq!(nc_all, n_no_change as u64, "seed={seed}");
            assert_eq!(l_all + nc_all, total_done, "seed={seed}: L_all + nc_all == total_done");
            assert!(l_1h <= l_win && l_win <= l_all, "seed={seed}");
            if let Some(prev) = prev_landed {
                assert!(prev <= l_win, "seed={seed}: window landings monotonic");
            }
            prev_landed = Some(l_win);

            // 4. Needs You & Auto-Fixing conservation + strict disjointness.
            let ny = v["needs_you_count"].as_u64().unwrap();
            let blk = v["blocking_count"].as_u64().unwrap();
            let act = v["action_needed_count"].as_u64().unwrap();
            assert_eq!(ny, blk + act, "seed={seed}");
            assert_eq!(ny, dash["attention_items_total"].as_u64().unwrap());
            assert_eq!(ny, s["needs_you_count"].as_u64().unwrap());
            let by_kind_sum: u64 = ["breaker", "train", "parked", "triage", "stranded", "gate"]
                .iter()
                .map(|k| v["by_kind"][k].as_u64().unwrap())
                .sum();
            assert_eq!(by_kind_sum, ny, "seed={seed}: by_kind sums to needs_you_count");

            let attn = dash["attention_items"].as_array().unwrap();
            let afix = dash["auto_fixing"].as_array().unwrap();
            assert_eq!(afix.len(), exp_fixing, "seed={seed}: active accepted fix in auto_fixing");
            for af in afix {
                let bid = af["binding_id"].as_str().unwrap();
                assert_eq!(bid, "b-fixing");
                assert_eq!(af["task_id"], json!("task-work-0"));
                assert!(
                    !attn.iter().any(|a| a["binding_id"].as_str() == Some(bid)),
                    "seed={seed}: auto_fixing binding must never appear in attention_items"
                );
            }
            for forbidden in ["b-fut", "b-rej", "b-autoresolved", "b-acc-done"] {
                assert!(
                    !attn.iter().any(|a| a["binding_id"].as_str() == Some(forbidden)),
                    "seed={seed}: {forbidden} must never appear in attention_items"
                );
                assert!(
                    !afix.iter().any(|a| a["binding_id"].as_str() == Some(forbidden)),
                    "seed={seed}: {forbidden} must never appear in auto_fixing"
                );
            }

            // 5. Triage counts 1:1 parity across dashboard and health.
            assert_eq!(
                dash["triage_counts"],
                json!({
                    "pending": exp_pending,
                    "fixing": exp_fixing,
                    "snoozed": exp_snoozed,
                    "dismissed": exp_dismissed,
                }),
                "seed={seed}"
            );
            assert_eq!(dash["triage_counts"], s["triage_counts"]);
            assert_eq!(s["pending_triage_count"], json!(exp_pending));
            assert_eq!(dash["health_triage_counts"], health["triage_counts"], "seed={seed}");
            assert_eq!(health["open_triage_count"], health["triage_counts"]["pending"]);

            // 6. Verdict 3-state & breaker state exactness.
            let expected_state = if ny > 0 {
                "needs_you"
            } else if (q - st) + in_flight + approved + submitted + exp_fixing > 0 {
                "swarm_working"
            } else {
                "healthy_idle"
            };
            assert_eq!(v["state"], json!(expected_state), "seed={seed}");
            if ny > 0 {
                let exp_sev = if blk > 0 { "blocking" } else { "action_needed" };
                assert_eq!(v["severity"], json!(exp_sev), "seed={seed}");
            } else {
                assert_eq!(v["severity"], json!("none"), "seed={seed}");
            }
            if circuit_open && ext_pause {
                assert_eq!(dash["lane_health"]["circuit_breaker"]["state"], "paused_breaker_open");
                assert_eq!(
                    dash["lane_health"]["circuit_breaker"]["label"],
                    "Paused (breaker open)"
                );
                assert!(blk >= 1, "seed={seed}: open breaker must not hide behind pause");
            } else if ext_pause {
                assert_eq!(dash["lane_health"]["circuit_breaker"]["state"], "paused");
            }
        }
        let d_check = project_dashboard_json(&snap, FlywheelWindow::H24, None, None, now);
        match seed {
            0 => assert_eq!(d_check["verdict"]["state"], "healthy_idle"),
            1 => assert_eq!(d_check["verdict"]["state"], "swarm_working"),
            2 => {
                assert_eq!(d_check["verdict"]["state"], "needs_you");
                assert_eq!(d_check["verdict"]["severity"], "action_needed");
            }
            3 => {
                assert_eq!(d_check["verdict"]["state"], "needs_you");
                assert_eq!(d_check["verdict"]["severity"], "blocking");
            }
            _ => {}
        }
    }
}

#[test]
fn m1_2_projects_local_midnight_today_post_recovery_cycle_promoting_roles_and_merge_train_units() {
    use impromptu_store::CommitOp;

    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::raw("store");

    // Step 1: exercise real Store event emission for `post_recovery_cycle` + windowed `merge_train`
    // (real `ev.created_at` around `epoch_now_ms()`, then advance query `now` by `+4h` / `+10h`).
    let hour = 3_600_000i64;
    let ev_base = store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.assembled".into(),
                    actor: caller.principal.clone(),
                    target: "batch:1".into(),
                    payload: json!({"batch_id": 1}),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.peeled".into(),
                    actor: caller.principal.clone(),
                    target: "node:task-peel-1".into(),
                    payload: json!({"batch_id": 1, "task_id": "task-peel-1"}),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.peeled".into(),
                    actor: caller.principal.clone(),
                    target: "node:task-peel-2".into(),
                    payload: json!({"batch_id": 1, "task_id": "task-peel-2"}),
                },
                CommitOp::EmitEvent {
                    kind: "flywheel.batch.submitted".into(),
                    actor: caller.principal.clone(),
                    target: "batch:1".into(),
                    payload: json!({"batch_id": 1, "submit_ms": 50}),
                },
                CommitOp::EmitEvent {
                    kind: impromptu_swarm::task_dispatch::EVENT_TASK_DISPATCH_RESUME.into(),
                    actor: caller.principal.clone(),
                    target: "state:swarm.task_dispatch.state".into(),
                    payload: json!({"by": "human:owner"}),
                },
            ],
        )
        .unwrap();
    let recovery_ms = ev_base
        .events
        .iter()
        .find(|e| e.kind == impromptu_swarm::task_dispatch::EVENT_TASK_DISPATCH_RESUME)
        .unwrap()
        .created_at;

    // Anchor at `now_rec = recovery_ms + 4h`: batch 1 + recovery are inside 6h and 24h;
    // projecting at `now_far = recovery_ms + 10h` drops batch 1 out of 6h while keeping it in 24h!
    let now_rec = recovery_ms + 4 * hour;
    for (id, cl, created_ms, landed_ms) in [
        ("task-pre-1", 101u64, recovery_ms - 10 * hour, recovery_ms - 6 * hour),
        ("task-pre-2", 102u64, recovery_ms - 5 * hour, recovery_ms - 2 * hour),
        ("task-post-1", 103u64, recovery_ms + hour - 10 * 60_000, recovery_ms + hour),
        ("task-post-2", 104u64, recovery_ms + 3 * hour - 20 * 60_000, recovery_ms + 3 * hour),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:done".into()],
                    body: json!({
                        "title": id,
                        "status": "done",
                        "submitted_cl": cl,
                        "channel": "imp::flywheel",
                        "created_ms": created_ms,
                        "updated_at_ms": landed_ms,
                        "promoted_at_ms": landed_ms,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Two submitted changes awaiting promotion: @109 and @112 (target_tip = @112), while
    // live_promoted_rev = @106 and last_promoted_binary_rev = @104 (docs/UI fast-path ahead).
    for (id, cl) in [("task-prom-1", 109u64), ("task-prom-2", 112u64)] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        "task".into(),
                        "channel:imp::flywheel".into(),
                        "status:approved".into(),
                    ],
                    body: json!({
                        "title": id,
                        "status": "approved",
                        "submitted_cl": cl,
                        "channel": "imp::flywheel",
                        "created_ms": now_rec - 15 * 60_000,
                        "updated_at_ms": now_rec - 60_000,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("state:flywheel.promote_train.state".into()),
                tags: vec!["state".into()],
                body: json!({
                    "last_promoted_rev": 106u64,
                    "last_promoted_binary_rev": 104u64,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let snap = refresh_flywheel_snapshot_sync(None, &store, &store_path, now_rec).unwrap();
    let d_rec = project_dashboard_json_with_tz(&snap, FlywheelWindow::H24, None, None, 0, now_rec);

    // `post_recovery_cycle` captures only post-recovery landings (10m, 20m) alongside full-window (N=4).
    assert_eq!(d_rec["summary"]["cycle_sample_count"], 4);
    let post = &d_rec["summary"]["post_recovery_cycle"];
    assert_eq!(post["recovered_at_ms"], recovery_ms);
    assert_eq!(post["sample_count"], 2);
    assert_eq!(post["landed_since_recovery"], 2);
    assert_eq!(post["median_ms"], 20 * 60_000);
    assert_eq!(post["p90_ms"], 20 * 60_000);
    assert!(
        post["p90_ms"].as_i64().unwrap() < d_rec["summary"]["p90_cycle_ms"].as_i64().unwrap(),
        "post-recovery p90 must isolate healthy post-stall cycle from pre-stall outlier"
    );

    // Explicit revision-role labels: promoting `to @112` vs `live @106` (binary `@104`).
    let pl = &d_rec["lane_health"]["promote_lane"];
    assert_eq!(pl["live_promoted_rev"], 106);
    assert_eq!(pl["last_promoted_rev"], 106);
    assert_eq!(pl["last_promoted_binary_rev"], 104);
    assert_eq!(pl["target_tip"], "112");
    assert_eq!(pl["promoting_targets"], json!(["109", "112"]));
    assert_eq!(d_rec["summary"]["live_promoted_rev"], 106);
    assert_eq!(d_rec["summary"]["last_promoted_binary_rev"], 104);
    assert_eq!(d_rec["summary"]["promoting_target_tip"], "112");

    // Windowed `merge_train` metrics with explicit unit-labeled `tasks_peeled`.
    let now_far = recovery_ms + 10 * hour;
    let d_far_6h = project_dashboard_json_with_tz(&snap, FlywheelWindow::H6, None, None, 0, now_far);
    let mt6 = &d_far_6h["lane_health"]["merge_train"];
    assert_eq!(mt6["window"], "6h");
    assert_eq!(mt6["batches_assembled"], 0);
    assert_eq!(mt6["pass_pct"], Value::Null);
    assert_eq!(mt6["tasks_peeled"], 0);
    assert_eq!(mt6["tasks_peeled_unit"], "tasks");

    let d_far_24h =
        project_dashboard_json_with_tz(&snap, FlywheelWindow::H24, None, None, 0, now_far);
    let mt24 = &d_far_24h["lane_health"]["merge_train"];
    assert_eq!(mt24["window"], "24h");
    assert_eq!(mt24["batches_assembled"], 1);
    assert_eq!(mt24["batches_submitted"], 1);
    assert_eq!(mt24["pass_pct"], 100.0);
    assert_eq!(mt24["tasks_peeled"], 2);
    assert_eq!(mt24["tasks_peeled_unit"], "tasks");

    // Step 2: viewer-local-midnight `today` (`OD-4`) at 2026-12-23T06:00:00Z:
    // UTC=2 (>= 00:00Z), PT(-480)=4 (>= Dec 22 08:00Z), JST(+540)=3 (>= Dec 22 15:00Z).
    let tz_store = impromptu_store::in_memory_store();
    let tz_path = dir.path().join("tz.db");
    let utc_midnight = 1_798_070_400_000i64; // 2026-12-23T00:00:00Z
    let now_tz = utc_midnight + 6 * hour;
    for (id, cl, landed_ms) in [
        ("tz-1", 1u64, utc_midnight - 14 * hour),
        ("tz-2", 2u64, utc_midnight - 6 * hour),
        ("tz-3", 3u64, utc_midnight + 3 * hour),
        ("tz-4", 4u64, utc_midnight + 5 * hour),
    ] {
        tz_store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:done".into()],
                    body: json!({
                        "title": id,
                        "status": "done",
                        "submitted_cl": cl,
                        "channel": "imp::flywheel",
                        "created_ms": landed_ms - 600_000,
                        "updated_at_ms": landed_ms,
                        "promoted_at_ms": landed_ms,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let tz_snap = refresh_flywheel_snapshot_sync(None, &tz_store, &tz_path, now_tz).unwrap();
    let d_utc = project_dashboard_json_with_tz(&tz_snap, FlywheelWindow::H24, None, None, 0, now_tz);
    let d_pt =
        project_dashboard_json_with_tz(&tz_snap, FlywheelWindow::H24, None, None, -480, now_tz);
    let d_jst =
        project_dashboard_json_with_tz(&tz_snap, FlywheelWindow::H24, None, None, 540, now_tz);
    assert_eq!(d_utc["summary"]["landed_today"], 2);
    assert_eq!(d_utc["summary"]["landed_today_utc"], 2);
    assert_eq!(d_pt["summary"]["landed_today"], 4);
    assert_eq!(d_pt["summary"]["landed_today_local"], 4);
    assert_eq!(d_pt["summary"]["landed_today_utc"], 2);
    assert_eq!(d_jst["summary"]["landed_today"], 3);
    assert_eq!(d_jst["tz_offset_min"], 540);
}

#[test]
fn m1_2_unclamped_triage_parity_past_fast_nodes_clamp_and_per_violation_resolution() {
    use crate::flywheel_index::build_health_scorecard_json;

    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("big_triage.db");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.flywheel.health]
enabled = true

[[plugins.flywheel.health.suites]]
id = "arch"
label = "Architecture"
kind = "arch"
gate = "triage"
check_cmd = ["true"]

[[plugins.flywheel.health.suites]]
id = "runtime"
label = "Runtime"
kind = "runtime"
gate = "triage"
check_cmd = ["true"]
"#,
    )
    .unwrap();

    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let now = 1_798_100_000_000i64;
    let hour = 3_600_000i64;

    // Active and terminal linked tasks for `fixing` vs `landed` resolution linkage.
    for (id, status) in [("task-fix-active", "in_progress"), ("task-fix-done", "done")] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        "task".into(),
                        "channel:imp::flywheel".into(),
                        format!("status:{status}"),
                    ],
                    body: json!({
                        "title": id,
                        "status": status,
                        "submitted_cl": if status == "done" { json!(777) } else { Value::Null },
                        "channel": "imp::flywheel",
                        "created_ms": now - 10 * 60_000,
                        "updated_at_ms": now - 60_000,
                        "promoted_at_ms": if status == "done" { json!(now - 60_000) } else { Value::Null },
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Seed 620 bindings (> FAST_NODES_CLAMP = 500):
    // - 520 pending (310 health:arch, 90 health:runtime, 120 github:issues)
    // - 25 expired deferred -> count as pending (15 health:arch, 10 shift_left)
    // - 35 future deferred -> count as snoozed (20 health:arch, 15 github:issues)
    // - 15 accepted on active task -> count as fixing (10 health:arch, 5 shift_left)
    // - 5 accepted on done task -> excluded from fixing (5 health:arch)
    // - 12 rejected -> count as dismissed (7 health:arch, 5 github:issues)
    // - 8 auto-resolved (pending + cancelled) -> excluded from all 4 active buckets (8 health:arch)
    for i in 0..520usize {
        let src = if i < 310 {
            "health:arch"
        } else if i < 400 {
            "health:runtime"
        } else {
            "github:issues"
        };
        let meta = if i == 0 {
            json!({"rule_id": "G-PEND", "severity": "error", "fingerprints": ["fp-pend"]})
        } else {
            json!({"rule_id": format!("R-{i}"), "severity": "error"})
        };
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: &format!("b-p-{i:04}"),
                source: src,
                triage_tag: "pending",
                triage_state: json!({"state": "pending"}),
                phase: "awaiting_triage",
                execution_id: None,
                metadata: meta,
                at_ms: now - 1000 - i as i64,
            },
        );
    }
    for i in 0..25usize {
        let src = if i < 15 { "health:arch" } else { "shift_left" };
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: &format!("b-ed-{i:04}"),
                source: src,
                triage_tag: "deferred",
                triage_state: json!({"state": "deferred", "by": "human:owner", "at_ms": now - 2 * hour, "until_ms": now - 500}),
                phase: "awaiting_triage",
                execution_id: None,
                metadata: json!({"rule_id": format!("ED-{i}"), "severity": "error"}),
                at_ms: now - 2 * hour,
            },
        );
    }
    let snooze_until = now + 2 * hour;
    for i in 0..35usize {
        let src = if i < 20 { "health:arch" } else { "github:issues" };
        let meta = if i == 0 {
            json!({"rule_id": "G-SNOOZE", "severity": "error", "fingerprints": ["fp-snooze"]})
        } else {
            json!({"rule_id": format!("SN-{i}"), "severity": "error"})
        };
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: &format!("b-sn-{i:04}"),
                source: src,
                triage_tag: "deferred",
                triage_state: json!({"state": "deferred", "by": "human:owner", "at_ms": now - 5000, "until_ms": snooze_until}),
                phase: "awaiting_triage",
                execution_id: None,
                metadata: meta,
                at_ms: now - 5000,
            },
        );
    }
    for i in 0..15usize {
        let src = if i < 10 { "health:arch" } else { "shift_left" };
        let meta = if i == 0 {
            json!({"rule_id": "G-FIX", "severity": "error", "fingerprints": ["fp-fix"]})
        } else {
            json!({"rule_id": format!("FX-{i}"), "severity": "error"})
        };
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: &format!("b-fx-{i:04}"),
                source: src,
                triage_tag: "accepted",
                triage_state: json!({"state": "accepted", "by": "human:owner", "at_ms": now - 4000, "executor": "impromptu"}),
                phase: "in_progress",
                execution_id: Some("task-fix-active"),
                metadata: meta,
                at_ms: now - 4000,
            },
        );
    }
    for i in 0..5usize {
        let meta = if i == 0 {
            json!({"rule_id": "G-DONE", "severity": "error", "fingerprints": ["fp-done"]})
        } else {
            json!({"rule_id": format!("DN-{i}"), "severity": "error"})
        };
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: &format!("b-dn-{i:04}"),
                source: "health:arch",
                triage_tag: "accepted",
                triage_state: json!({"state": "accepted", "by": "human:owner", "at_ms": now - 9000, "executor": "impromptu"}),
                phase: "in_progress",
                execution_id: Some("task-fix-done"),
                metadata: meta,
                at_ms: now - 9000,
            },
        );
    }
    for i in 0..12usize {
        let src = if i < 7 { "health:arch" } else { "github:issues" };
        let meta = if i == 0 {
            json!({"rule_id": "G-REJ", "severity": "error", "fingerprints": ["fp-rej"]})
        } else {
            json!({"rule_id": format!("RJ-{i}"), "severity": "error"})
        };
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: &format!("b-rj-{i:04}"),
                source: src,
                triage_tag: "rejected",
                triage_state: json!({"state": "rejected", "by": "human:owner", "at_ms": now - 3000, "reason": "intentional design"}),
                phase: "cancelled",
                execution_id: None,
                metadata: meta,
                at_ms: now - 3000,
            },
        );
    }
    for i in 0..8usize {
        put_m12_binding(
            &store,
            &caller,
            M12BindingSpec {
                id: &format!("b-ar-{i:04}"),
                source: "health:arch",
                triage_tag: "resolved",
                triage_state: json!({"state": "pending"}),
                phase: "cancelled",
                execution_id: None,
                metadata: json!({"rule_id": format!("AR-{i}"), "severity": "error", "health_resolved": true}),
                at_ms: now - 2000,
            },
        );
    }

    // Seed `arch` health snapshot with violations covering every resolution state.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("flywheel_health:arch".into()),
                tags: vec!["flywheel_health_snapshot".into(), "suite:arch".into()],
                body: json!({
                    "suite_id": "arch",
                    "kind": "arch",
                    "last_status": "fail",
                    "last_run_at_ms": now - 30_000,
                    "ratchet_ok": true,
                    "open_violations": [
                        {"fingerprint": "fp-pend", "gate_id": "G-PEND", "severity": "error", "summary": "Pending finding"},
                        {"fingerprint": "fp-fix", "gate_id": "G-FIX", "severity": "error", "summary": "Fixing finding"},
                        {"fingerprint": "fp-done", "gate_id": "G-DONE", "severity": "error", "summary": "Landed fix finding"},
                        {"fingerprint": "fp-snooze", "gate_id": "G-SNOOZE", "severity": "error", "summary": "Snoozed finding"},
                        {"fingerprint": "fp-rej", "gate_id": "G-REJ", "severity": "error", "summary": "Dismissed finding"},
                        {"fingerprint": "fp-warn", "gate_id": "G-WARN", "severity": "warning", "summary": "Advisory warning"},
                    ],
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let expected_all = json!({
        "pending": 545,  // 520 + 25 expired deferred (zero future deferred, zero clamp at 500!)
        "fixing": 15,    // 15 active accepted (excludes 5 terminal done)
        "snoozed": 35,   // 35 future deferred
        "dismissed": 12, // 12 rejected
    });
    let expected_health = json!({
        "pending": 415,  // 310 arch + 90 runtime + 15 expired arch
        "fixing": 10,
        "snoozed": 20,
        "dismissed": 7,
    });

    // Even cold-seed bounded dashboard MUST report exact un-clamped counts (> 500 bindings)!
    let cold = seed_dashboard_snapshot_bounded(Some(&cfg_path), &store, &store_path, now).unwrap();
    let cold_dash = project_dashboard_json(&cold, FlywheelWindow::H24, None, None, now);
    assert_eq!(cold_dash["triage_counts"], expected_all);
    assert_eq!(cold_dash["summary"]["pending_triage_count"], 545);
    assert_eq!(cold_dash["health_triage_counts"], expected_health);

    // Warm refresh + health scorecard (slim & full) MUST match 1:1.
    let dash = build_dashboard_json(
        Some(&cfg_path),
        &store,
        &store_path,
        FlywheelWindow::H24,
        None,
        None,
        now,
    )
    .unwrap();
    let health_slim = build_health_scorecard_json(Some(&cfg_path), &store, now, false).unwrap();
    let health_full = build_health_scorecard_json(Some(&cfg_path), &store, now, true).unwrap();

    assert_eq!(dash["triage_counts"], expected_all);
    assert_eq!(dash["summary"]["triage_counts"], expected_all);
    assert_eq!(dash["verdict"]["by_kind"]["triage"], 545);
    assert_eq!(dash["health_triage_counts"], expected_health);
    assert_eq!(health_slim["triage_counts"], expected_health);
    assert_eq!(health_full["triage_counts"], expected_health);
    assert_eq!(health_slim["open_triage_count"], 415);

    // Verify per-violation `resolution` linkage on `arch` suite.
    let arch = health_full["suites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["suite_id"] == "arch")
        .unwrap();
    assert_eq!(
        arch["triage_counts"],
        json!({ "pending": 325, "fixing": 10, "snoozed": 20, "dismissed": 7 })
    );
    let by_fp: std::collections::HashMap<&str, &Value> = arch["open_violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["fingerprint"].as_str().unwrap(), &v["resolution"]))
        .collect();
    assert_eq!(by_fp["fp-pend"]["triage_status"], "pending");
    assert_eq!(by_fp["fp-pend"]["binding_id"], "b-p-0000");
    assert_eq!(by_fp["fp-fix"]["triage_status"], "accepted");
    assert_eq!(by_fp["fp-fix"]["binding_id"], "b-fx-0000");
    assert_eq!(by_fp["fp-fix"]["task_id"], "task-fix-active");
    assert_eq!(by_fp["fp-fix"]["task_status"], "in_progress");
    assert_eq!(by_fp["fp-done"]["triage_status"], "accepted");
    assert_eq!(by_fp["fp-done"]["task_id"], "task-fix-done");
    assert_eq!(by_fp["fp-done"]["task_status"], "done");
    assert_eq!(by_fp["fp-snooze"]["triage_status"], "deferred");
    assert_eq!(by_fp["fp-snooze"]["binding_id"], "b-sn-0000");
    assert_eq!(by_fp["fp-snooze"]["deferred_until_ms"], snooze_until);
    assert_eq!(by_fp["fp-rej"]["triage_status"], "rejected");
    assert_eq!(by_fp["fp-rej"]["binding_id"], "b-rj-0000");
    assert_eq!(by_fp["fp-rej"]["reason"], "intentional design");
    assert!(by_fp["fp-warn"].is_null(), "unlinked advisory warning omits resolution");
}

#[test]
fn r1_operator_stopped_unpark_read_your_writes_peel_clearing_and_health_filter() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::raw("store");
    let now = 1_798_500_000_000i64;
    let put = |id: &str, tags: &[&str], body: Value| {
        let expected_version = store.node_get(id).unwrap().map(|n| n.version);
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.to_string()),
                    tags: tags.iter().map(|s| (*s).to_string()).collect(),
                    body,
                    expected_version,
                },
            )
            .unwrap();
    };

    // 1. Exact `TaskDispatcher::stop_task_worker` shape (custom non-"stopped by ..." reason) plus
    //    `body.stopped: true` + ledger `parked: true`: both must land in `summary.stopped`,
    //    never in `attention_blocked`, `circuit_breaker.parked_items`, `attention_items`, or
    //    `bottleneck`, and match `circuit_breaker.parked_count == 0`.
    put(
        "task-user-stopped",
        &["task", "channel:imp::flywheel", "status:blocked", "parked"],
        json!({
            "title": "Stopped via stop_task_worker",
            "channel": "imp::flywheel",
            "status": "blocked",
            "priority": 1,
            "parked_stage": "stopped",
            "parked_reason": "hold while migrating schema",
            "dispatched_worker": "worker-1",
            "created_ms": now - 4_000_000,
            "updated_at_ms": now - 3_600_000,
        }),
    );
    put(
        "task-body-stopped",
        &["task", "channel:imp::flywheel", "status:blocked"],
        json!({
            "title": "Stopped via body flag",
            "channel": "imp::flywheel",
            "status": "blocked",
            "priority": 2,
            "stopped": true,
            "created_ms": now - 4_000_000,
            "updated_at_ms": now - 3_600_000,
        }),
    );
    // Instant read-your-writes after unpark: `circuit_reset_at_ms` > `consumed_circuit_reset_ms`
    // and no `parked` / `circuit-open` tag => classified as `ready`, not `attention_blocked`.
    put(
        "task-unparked-ryw",
        &["task", "channel:imp::flywheel", "status:todo"],
        json!({
            "title": "Just unparked by operator",
            "channel": "imp::flywheel",
            "status": "todo",
            "priority": 2,
            "circuit_reset_at_ms": 5_000,
            "created_ms": now - 60_000,
            "updated_at_ms": now - 10_000,
        }),
    );
    put(
        "state:swarm.task_dispatch",
        &["state"],
        json!({
            "circuit_open": false,
            "tasks": {
                "task-user-stopped": { "parked": true },
                "task-body-stopped": { "parked": true },
                "task-unparked-ryw": { "parked": true, "consumed_circuit_reset_ms": 4_000 },
            }
        }),
    );
    put(
        "state:flywheel.promote_train.state",
        &["state"],
        json!({
            "last_promoted_rev": 910,
            "last_promoted_binary_rev": 905,
        }),
    );

    let snap1 = refresh_flywheel_snapshot_sync(None, &store, &db, now).unwrap();
    let d1 = project_dashboard_json(&snap1, FlywheelWindow::H24, None, None, now);
    assert_eq!(d1["summary"]["queued"], 3);
    assert_eq!(d1["summary"]["stopped"], 2);
    assert_eq!(d1["summary"]["ready"], 1);
    assert_eq!(d1["summary"]["attention_blocked"], 0);
    assert_eq!(d1["summary"]["dag_waiting"], 0);
    assert_eq!(d1["lane_health"]["circuit_breaker"]["parked_count"], 0);
    assert_eq!(
        d1["lane_health"]["circuit_breaker"]["parked_items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(d1["attention_items"].as_array().unwrap().len(), 0);
    assert_eq!(d1["verdict"]["state"], "swarm_working");
    assert_eq!(d1["summary"]["live_promoted_rev"], 910);
    assert_eq!(d1["summary"]["last_promoted_binary_rev"], 905);
    assert_eq!(d1["lane_health"]["promote_lane"]["live_promoted_rev"], 910);
    assert_eq!(d1["lane_health"]["promote_lane"]["last_promoted_binary_rev"], 905);
    assert!(d1["bottleneck"].is_null(), "stopped tasks must not trip bottleneck: {}", d1["bottleneck"]);

    // With only the two stopped tasks active, verdict is `healthy_idle` (not `needs_you`).
    put(
        "task-unparked-ryw",
        &["task", "channel:imp::flywheel", "status:done", "resolution:no_code"],
        json!({
            "title": "Just unparked by operator",
            "channel": "imp::flywheel",
            "status": "done",
            "resolution": "no_code",
            "created_ms": now - 60_000,
            "updated_at_ms": now - 5_000,
        }),
    );
    let snap_idle = refresh_flywheel_snapshot_sync(None, &store, &db, now).unwrap();
    let d_idle = project_dashboard_json(&snap_idle, FlywheelWindow::H24, None, None, now);
    assert_eq!(d_idle["verdict"]["state"], "healthy_idle");
    assert_eq!(d_idle["summary"]["stopped"], 2);
    assert_eq!(d_idle["summary"]["attention_blocked"], 0);
    assert_eq!(d_idle["summary"]["dag_waiting"], 0);

    // 2. `conflict_peeled` lifecycle: surfaces while rebasing in `in_progress`, and clears
    //    immediately on `approved`, stays cleared in `submitted` (awaiting promotion) and `done`.
    put(
        "task-peel",
        &["task", "channel:imp::flywheel", "status:in_progress"],
        json!({
            "title": "Peeled change",
            "channel": "imp::flywheel",
            "status": "in_progress",
            "priority": 1,
            "created_ms": now - 120_000,
            "updated_at_ms": now - 60_000,
        }),
    );
    store
        .commit(
            &[],
            &[impromptu_store::CommitOp::EmitEvent {
                kind: "flywheel.batch.peeled".into(),
                actor: "flywheel".into(),
                target: "task-peel".into(),
                payload: json!({"task_id": "task-peel", "reason": "merge_conflict"}),
            }],
        )
        .unwrap();
    let snap_peel = refresh_flywheel_snapshot_sync(None, &store, &db, now).unwrap();
    let d_peel = project_dashboard_json(&snap_peel, FlywheelWindow::H24, None, None, now);
    assert_eq!(d_peel["verdict"]["auto_fixing_count"], 1);
    assert_eq!(d_peel["auto_fixing"][0]["task_id"], "task-peel");
    assert_eq!(d_peel["auto_fixing"][0]["kind"], "conflict_peel");

    for (status, extra) in [
        ("approved", json!({})),
        ("approved", json!({"submitted_change": "911"})),
        ("done", json!({"submitted_change": "911", "promoted_at_ms": now})),
    ] {
        let mut body = json!({
            "title": "Peeled change",
            "channel": "imp::flywheel",
            "status": status,
            "priority": 1,
            "created_ms": now - 120_000,
            "updated_at_ms": now,
        });
        for (k, v) in extra.as_object().unwrap() {
            body.as_object_mut().unwrap().insert(k.clone(), v.clone());
        }
        put(
            "task-peel",
            &["task", "channel:imp::flywheel", &format!("status:{status}")],
            body,
        );
        let snap_after = refresh_flywheel_snapshot_sync(None, &store, &db, now + 1_000).unwrap();
        let d_after =
            project_dashboard_json(&snap_after, FlywheelWindow::H24, None, None, now + 1_000);
        assert_eq!(
            d_after["verdict"]["auto_fixing_count"], 0,
            "peeled task must clear from auto_fixing on status={status} extra={extra}: {}",
            d_after["auto_fixing"]
        );
        assert!(d_after["auto_fixing"].as_array().unwrap().is_empty());
    }

    // 3. `dashboard?source=health` reconciles 1:1 with `summary.health_triage_counts` even for
    //    non-`health:*` bindings carrying `metadata.health_suite_id` and bare `source_name: "health"`
    //    bindings (including snooze expiry on bare `"health"`).
    put_m12_binding(
        &store,
        &caller,
        M12BindingSpec {
            id: "b-meta-suite",
            source: "shift_left_ratchet",
            triage_tag: "pending",
            triage_state: json!({"state": "pending"}),
            phase: "awaiting_triage",
            execution_id: None,
            metadata: json!({"health_suite_id": "arch"}),
            at_ms: now - 2_000,
        },
    );
    let live_now = impromptu_store::epoch_now_ms();
    let bare_until = live_now + 40;
    put_m12_binding(
        &store,
        &caller,
        M12BindingSpec {
            id: "b-bare-health",
            source: "health",
            triage_tag: "deferred",
            triage_state: json!({"state": "deferred", "by": "human:owner", "at_ms": live_now - 1_000, "until_ms": bare_until}),
            phase: "awaiting_triage",
            execution_id: None,
            metadata: json!({}),
            at_ms: live_now - 2_000,
        },
    );
    let snap_hf = refresh_flywheel_snapshot_sync(None, &store, &db, live_now).unwrap();
    let d_all = project_dashboard_json(&snap_hf, FlywheelWindow::H24, None, None, live_now);
    let d_health =
        project_dashboard_json(&snap_hf, FlywheelWindow::H24, None, Some("health"), live_now);
    assert_eq!(d_health["triage_counts"], json!({"pending": 1, "fixing": 0, "snoozed": 1, "dismissed": 0}));
    assert_eq!(d_health["triage_counts"], d_all["health_triage_counts"]);
    assert_eq!(d_health["attention_items"].as_array().unwrap().len(), 1);
    assert_eq!(d_health["attention_items"][0]["binding_id"], "b-meta-suite");

    // Once wall-clock crosses `bare_until`, health SWR cache expires synchronously without any write.
    let _ = crate::flywheel_index::refresh_health_snapshot_bounded(None, &store, &db, live_now, false)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(55));
    assert!(
        crate::flywheel_index::lookup_health_swr(&db, false).is_none(),
        "bare source_name='health' snooze expiry must invalidate health SWR cache"
    );
}
