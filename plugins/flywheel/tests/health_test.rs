//! Integration & unit tests for repo-generic `[flywheel.health]` engine, `LandingGate` monotonic
//! ratchets, fail-closed Human Triage Gate emission/dedup/re-introduction, cron/path-delta scheduling,
//! and restart persistence against a synthetic non-Impromptu repository fixture.

use impromptu_core::Context;
use impromptu_flywheel::{
    health::{evaluate_ratchet_with_warn, execute_health_suite},
    cron_matches_utc_minute, evaluate_ratchet, load_health_snapshots, parse_health_report_json,
    query_health_status, run_health_suites, suite_matches_paths, validate_cron_expr,
    FlywheelBinding, FlywheelConfig, FlywheelPipeline, HealthConfig, HealthGateMode, HealthRunReq,
    HealthStatus, HealthSuiteConfig, HealthSuiteKind, LandingGate, SuiteExecOutcome,
    SyncSourcesReq,
};
use impromptu_store::{Caller, MemoryBackend, NodePutReq, Store, StoreBackend, StoreHooks};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, RwLock};
use tempfile::tempdir;

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    let mut perms = fs::metadata(path).expect("stat script").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x");
}

fn store_with_landing_gate(cfg: FlywheelConfig) -> Store {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(cfg)).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    Store::from_backend_unhooked(backend).with_hooks(hooks)
}

fn put_flywheel_task(store: &Store, caller: &Caller, id: &str, status: &str, extra_body: Value) {
    let mut body = json!({
        "title": format!("Task {id}"),
        "status": status,
        "channel": "imp::flywheel",
    });
    if let (Some(dst), Some(src)) = (body.as_object_mut(), extra_body.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    format!("status:{status}"),
                ],
                body,
                expected_version: None,
            },
        )
        .expect("put task");
}

fn update_task_status_done(store: &Store, caller: &Caller, id: &str) -> Result<(), String> {
    let node = store
        .node_get(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("missing {id}"))?;
    let mut body = node.body.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("status".into(), json!("done"));
    }
    let mut tags: Vec<String> = node
        .tags
        .into_iter()
        .filter(|t| !t.starts_with("status:"))
        .collect();
    tags.push("status:done".into());
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags,
                body,
                expected_version: Some(node.version),
            },
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn synthetic_non_impromptu_repo_blocking_ratchet_enforces_monotonicity_and_fails_closed() {
    let tmp = tempdir().unwrap();
    let repo_dir = tmp.path().join("acme-polyglot-app");
    fs::create_dir_all(repo_dir.join("scripts")).unwrap();

    // Generic TOML ratchet file (0 Impromptu identifiers).
    let ratchet_path = repo_dir.join("health_ratchet.toml");
    fs::write(
        &ratchet_path,
        "schema_version = 1\n\n[metrics]\ncircular_imports = 2\ntest_coverage_pct = 80.0\n",
    )
    .unwrap();

    let report_path = repo_dir.join("current_report.json");
    let script_path = repo_dir.join("scripts/check_polyglot.sh");
    write_executable(
        &script_path,
        &format!(
            "#!/bin/sh\ncat '{}'\n",
            report_path.display()
        ),
    );

    // 1. Passing state (circular_imports=2 <= 2, test_coverage_pct=82.5 >= 80.0).
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "polyglot-static",
            "kind": "static",
            "status": "warn",
            "metrics": [
                {
                    "id": "circular_imports",
                    "label": "Circular imports",
                    "value": 2,
                    "unit": "edges",
                    "direction": "down",
                    "target": 0
                },
                {
                    "id": "test_coverage_pct",
                    "label": "Test coverage",
                    "value": 82.5,
                    "unit": "%",
                    "direction": "up",
                    "target": 95.0
                }
            ],
            "violations": []
        })
        .to_string(),
    )
    .unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "polyglot-static".into(),
                label: Some("Polyglot Static".into()),
                kind: HealthSuiteKind::Static,
                enabled: true,
                check_cmd: vec![script_path.display().to_string()],
                ratchet_file: Some("health_ratchet.toml".into()),
                gate: HealthGateMode::Blocking,
                working_dir: Some(repo_dir.display().to_string()),
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };
    cfg.validate().expect("valid config");

    let store = store_with_landing_gate(cfg.clone());
    let human = Caller::human("alice").unwrap();
    put_flywheel_task(&store, &human, "task-pass", "in_progress", json!({}));
    // 0. Missing snapshot fails closed in O(1) without spawning any subprocess in commit.before.
    let err_missing = update_task_status_done(&store, &human, "task-pass").unwrap_err();
    assert!(
        err_missing.contains("missing health snapshot"),
        "expected fail-closed missing snapshot veto, got: {err_missing}"
    );
    // 1. Out-of-band `run_health_suites` populates passing snapshot -> status:done succeeds.
    run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        1_700_000_000_000,
    )
    .await
    .unwrap();
    update_task_status_done(&store, &human, "task-pass").expect("passing ratchet allows done");

    // 2. Downward metric regression (circular_imports=3 > ratchet 2) -> VETOES status:done!
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "polyglot-static",
            "kind": "static",
            "status": "fail",
            "metrics": [
                {
                    "id": "circular_imports",
                    "label": "Circular imports",
                    "value": 3,
                    "unit": "edges",
                    "direction": "down",
                    "target": 0
                },
                {
                    "id": "test_coverage_pct",
                    "label": "Test coverage",
                    "value": 82.5,
                    "unit": "%",
                    "direction": "up",
                    "target": 95.0
                }
            ],
            "violations": []
        })
        .to_string(),
    )
    .unwrap();
    run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        1_700_000_010_000,
    )
    .await
    .unwrap();
    put_flywheel_task(&store, &human, "task-down-reg", "in_progress", json!({}));
    let err = update_task_status_done(&store, &human, "task-down-reg").unwrap_err();
    assert!(
        err.contains("circular_imports") && err.contains("regressed upward"),
        "expected downward metric regression error, got: {err}"
    );

    // 3. Upward metric regression (test_coverage_pct=75.0 < ratchet 80.0) -> VETOES status:done!
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "polyglot-static",
            "kind": "static",
            "status": "pass",
            "metrics": [
                {
                    "id": "circular_imports",
                    "label": "Circular imports",
                    "value": 1,
                    "unit": "edges",
                    "direction": "down",
                    "target": 0
                },
                {
                    "id": "test_coverage_pct",
                    "label": "Test coverage",
                    "value": 75.0,
                    "unit": "%",
                    "direction": "up",
                    "target": 95.0
                }
            ],
            "violations": []
        })
        .to_string(),
    )
    .unwrap();
    run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        1_700_000_020_000,
    )
    .await
    .unwrap();
    let err_up = update_task_status_done(&store, &human, "task-down-reg").unwrap_err();
    assert!(
        err_up.contains("test_coverage_pct") && err_up.contains("regressed downward"),
        "expected upward metric regression error, got: {err_up}"
    );

    // 4. Malformed JSON output -> fail-closed VETO!
    fs::write(&report_path, "not valid json {{{").unwrap();
    run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        1_700_000_030_000,
    )
    .await
    .unwrap();
    let err_bad = update_task_status_done(&store, &human, "task-down-reg").unwrap_err();
    assert!(
        err_bad.contains("invalid HealthReport JSON"),
        "expected fail-closed JSON parse error, got: {err_bad}"
    );

    // 5. Exempt `resolution = "no_code"` bypasses blocking health check cleanly.
    let node = store.node_get("task-down-reg").unwrap().unwrap();
    let mut body = node.body.clone();
    body.as_object_mut()
        .unwrap()
        .insert("resolution".into(), json!("no_code"));
    body.as_object_mut()
        .unwrap()
        .insert("status".into(), json!("done"));
    let mut tags: Vec<String> = node
        .tags
        .into_iter()
        .filter(|t| !t.starts_with("status:"))
        .collect();
    tags.push("status:done".into());
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-down-reg".into()),
                tags,
                body,
                expected_version: Some(node.version),
            },
        )
        .expect("no_code exemption cleanly bypasses blocking gate");
}

#[tokio::test]
async fn triage_emission_dedups_by_fingerprint_clears_on_resolve_reintroduces_and_persists_restart() {
    let tmp = tempdir().unwrap();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let repo_dir = tmp.path().join("external-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let report_path = repo_dir.join("semantic_report.json");
    let script_path = repo_dir.join("check_semantic.sh");
    write_executable(
        &script_path,
        &format!(
            "#!/bin/sh\nif [ -f '{}.fail' ]; then echo 'boom' >&2; exit 2; fi\ncat '{}'\n",
            script_path.display(),
            report_path.display()
        ),
    );

    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        health: HealthConfig {
            enabled: true,
            history_limit: 10,
            suites: vec![HealthSuiteConfig {
                id: "repo-semantic".into(),
                label: Some("Repo Semantic".into()),
                kind: HealthSuiteKind::Semantic,
                enabled: true,
                check_cmd: vec![script_path.display().to_string()],
                gate: HealthGateMode::Triage,
                schedule_cron: Some("*/5 * * * *".into()),
                trigger_paths: vec!["src/**/*.py".into()],
                working_dir: Some(repo_dir.display().to_string()),
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };
    cfg.validate().expect("valid config");

    let human = Caller::human("alice").unwrap();
    let t0 = 1_797_900_000_000i64; // UTC minute multiple of 5

    // Run 1: two violations emitted into fail-closed Pending human triage (0 auto-accepted, 0 tasks).
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "repo-semantic",
            "kind": "semantic",
            "status": "warn",
            "metrics": [{
                "id": "layer_violations",
                "label": "Layer violations",
                "value": 2,
                "unit": "findings",
                "direction": "down",
                "baseline": 5,
                "target": 0
            }],
            "violations": [
                {
                    "fingerprint": "fp-alpha",
                    "gate_id": "SEM-1",
                    "severity": "warning",
                    "summary": "UI imports DB driver directly",
                    "path": "src/ui/page.py",
                    "line": 12
                },
                {
                    "fingerprint": "fp-beta",
                    "gate_id": "SEM-2",
                    "severity": "error",
                    "summary": "Duplicate config parser",
                    "path": "src/cfg/parse.py",
                    "line": 44
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    {
        let store = Store::from_backend_unhooked(Arc::clone(&backend));
        let r1 = run_health_suites(
            &store,
            &human,
            &cfg,
            &HealthRunReq {
                force: true,
                ..Default::default()
            },
            t0,
        )
        .await
        .unwrap();
        assert_eq!(r1.suites_run, 1);
        // Only the `error` rule (SEM-2) emits a Human Triage item; `warning` (SEM-1) stays on the
        // read-only Project Health Scorecard without spamming human triage.
        assert_eq!(r1.triage_emitted, 1);
        assert_eq!(r1.triage_resolved, 0);

        let st1 = query_health_status(&store, &cfg, t0 + 1000).unwrap();
        assert_eq!(st1.open_triage_count, 1);
        assert_eq!(st1.suites[0].open_violations.len(), 2);

        // Verify bindings are strictly fail-closed Pending (never auto-accepted / never spawned tasks).
        let bnodes = store
            .node_query(impromptu_store::NodeQuery {
                owner: None,
                tags: vec!["flywheel_binding".into()],
                limit: None,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(bnodes.len(), 1);
        for bn in &bnodes {
            let b: FlywheelBinding = serde_json::from_value(bn.body.clone()).unwrap();
            assert_eq!(b.triage_state.status_str(), "pending");
            assert_eq!(b.source_name, "health:repo-semantic");
            assert_eq!(b.metadata["gate_id"], json!("SEM-2"));
        }
        let task_nodes = store
            .node_query(impromptu_store::NodeQuery {
                owner: None,
                tags: vec!["task".into()],
                limit: None,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(task_nodes.len(), 0, "must never spawn tasks without human acceptance");

        // Run 2: identical fingerprints -> ZERO duplicate triage items!
        let r2 = run_health_suites(
            &store,
            &human,
            &cfg,
            &HealthRunReq {
                force: true,
                ..Default::default()
            },
            t0 + 60_000,
        )
        .await
        .unwrap();
        assert_eq!(r2.triage_emitted, 0, "must not storm duplicate triage items");
        assert_eq!(r2.triage_resolved, 0);

        // Run 3: command failure -> records error snapshot WITHOUT spamming triage or wiping open_violations.
        fs::write(format!("{}.fail", script_path.display()), "1").unwrap();
        let r3 = run_health_suites(
            &store,
            &human,
            &cfg,
            &HealthRunReq {
                force: true,
                ..Default::default()
            },
            t0 + 120_000,
        )
        .await
        .unwrap();
        assert_eq!(r3.failures, 1);
        assert_eq!(r3.triage_emitted, 0);
        assert_eq!(r3.triage_resolved, 0);
        let st3 = query_health_status(&store, &cfg, t0 + 120_000).unwrap();
        assert_eq!(st3.suites[0].last_status, "error");
        assert_eq!(st3.suites[0].open_violations.len(), 2);
        fs::remove_file(format!("{}.fail", script_path.display())).unwrap();

        // Run 4: fp-beta resolved -> cleared cleanly!
        fs::write(
            &report_path,
            json!({
                "schema_version": 1,
                "suite_id": "repo-semantic",
                "kind": "semantic",
                "status": "warn",
                "metrics": [{
                    "id": "layer_violations",
                    "label": "Layer violations",
                    "value": 1,
                    "unit": "findings",
                    "direction": "down",
                    "baseline": 5,
                    "target": 0
                }],
                "violations": [{
                    "fingerprint": "fp-alpha",
                    "gate_id": "SEM-1",
                    "severity": "warning",
                    "summary": "UI imports DB driver directly",
                    "path": "src/ui/page.py",
                    "line": 12
                }]
            })
            .to_string(),
        )
        .unwrap();
        let r4 = run_health_suites(
            &store,
            &human,
            &cfg,
            &HealthRunReq {
                force: true,
                ..Default::default()
            },
            t0 + 180_000,
        )
        .await
        .unwrap();
        assert_eq!(r4.triage_emitted, 0);
        assert_eq!(r4.triage_resolved, 1);
        let st4 = query_health_status(&store, &cfg, t0 + 180_000).unwrap();
        assert_eq!(st4.open_triage_count, 0);
    }

    // Reopen fresh Store handle over persisted backend (restart persistence) and re-introduce fp-beta -> emits fresh occ-2!
    {
        let reopened = Store::from_backend_unhooked(Arc::clone(&backend));
        let snaps_before = load_health_snapshots(&reopened).unwrap();
        assert_eq!(snaps_before.len(), 1);
        assert_eq!(
            snaps_before[0].resolved_fingerprints.get("rule:SEM-2"),
            Some(&1)
        );

        fs::write(
            &report_path,
            json!({
                "schema_version": 1,
                "suite_id": "repo-semantic",
                "kind": "semantic",
                "status": "warn",
                "metrics": [{
                    "id": "layer_violations",
                    "label": "Layer violations",
                    "value": 2,
                    "unit": "findings",
                    "direction": "down",
                    "baseline": 5,
                    "target": 0
                }],
                "violations": [
                    {
                        "fingerprint": "fp-alpha",
                        "gate_id": "SEM-1",
                        "severity": "warning",
                        "summary": "UI imports DB driver directly",
                        "path": "src/ui/page.py",
                        "line": 12
                    },
                    {
                        "fingerprint": "fp-beta",
                        "gate_id": "SEM-2",
                        "severity": "error",
                        "summary": "Duplicate config parser reintroduced",
                        "path": "src/cfg/parse.py",
                        "line": 50
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        // Test `only_due: true` triggered via `changed_paths` matching `src/**/*.py`.
        let r5 = run_health_suites(
            &reopened,
            &human,
            &cfg,
            &HealthRunReq {
                only_due: true,
                force: false,
                changed_paths: vec!["src/cfg/parse.py".into()],
                ..Default::default()
            },
            t0 + 240_000,
        )
        .await
        .unwrap();
        assert_eq!(r5.suites_run, 1);
        assert_eq!(r5.triage_emitted, 1, "re-introduced error rule must emit fresh finding");
        let st5 = query_health_status(&reopened, &cfg, t0 + 240_000).unwrap();
        assert_eq!(st5.open_triage_count, 1);
        assert!(st5.suites[0].history.len() >= 5);
        let beta_state = st5.suites[0]
            .open_violations
            .iter()
            .find(|v| v.fingerprint == "fp-beta")
            .unwrap();
        assert_eq!(beta_state.occurrence, 2);
    }
}

#[tokio::test]
async fn cron_matcher_glob_triggers_and_pipeline_sync_integration() {
    assert!(validate_cron_expr("*/15 2 * * 1-5").is_ok());
    assert!(validate_cron_expr("bad cron").is_err());
    assert!(validate_cron_expr("60 * * * *").is_err());

    // 2026-12-22 00:15:00Z = Tuesday (dow=2)
    let ts_match = chrono::DateTime::parse_from_rfc3339("2026-12-22T00:15:00Z")
        .unwrap()
        .timestamp_millis();
    assert!(cron_matches_utc_minute("15 0 * * 2", ts_match).unwrap());
    assert!(!cron_matches_utc_minute("16 0 * * 2", ts_match).unwrap());

    let suite = HealthSuiteConfig {
        id: "demo".into(),
        check_cmd: vec!["true".into()],
        trigger_paths: vec!["plugins/*/plugin.toml".into(), "core/**".into()],
        ..HealthSuiteConfig::default()
    };
    assert!(suite_matches_paths(
        &suite,
        &["./plugins/tasks/plugin.toml".into()]
    ));
    assert!(!suite_matches_paths(&suite, &["README.md".into()]));

    let tmp = tempdir().unwrap();
    let script = tmp.path().join("ok.sh");
    write_executable(
        &script,
        r#"#!/bin/sh
echo '{"schema_version":1,"suite_id":"pipe-health","kind":"runtime","status":"pass","metrics":[{"id":"cache_hit","label":"Cache hit","value":0.94,"unit":"ratio","direction":"up","target":0.95}],"violations":[]}'
"#,
    );
    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "pipe-health".into(),
                kind: HealthSuiteKind::Runtime,
                check_cmd: vec![script.display().to_string()],
                gate: HealthGateMode::Advisory,
                schedule_cron: Some("* * * * *".into()),
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };
    let store = impromptu_store::in_memory_store();
    let human = Caller::human("alice").unwrap();
    let pipe = FlywheelPipeline::new(store.clone(), human, Arc::new(RwLock::new(cfg.clone())));
    let sync = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(sync.health_suites_run, 1);

    // Check report parsing + ratchet error on missing ratchet file.
    let mut parsed = parse_health_report_json(
        r#"{"schema_version":1,"suite_id":"pipe-health","kind":"runtime","status":"pass","metrics":[],"violations":[]}"#,
        Some("pipe-health"),
    )
    .unwrap();
    assert!(evaluate_ratchet(&mut parsed, Some(Path::new("/nonexistent/ratchet.toml"))).is_err());

    // Confirm config rejects unknown fields / bad cron / timeout=0 / invalid ratchet_warn_pct.
    let bad = FlywheelConfig::from_value(&json!({
        "health": {
            "suites": [{
                "id": "x",
                "check_cmd": ["true"],
                "timeout_secs": 0
            }]
        }
    }));
    assert!(bad.is_err());
    assert!(FlywheelConfig::from_value(&json!({
        "health": { "ratchet_warn_pct": 0 }
    }))
    .is_err());
    assert!(FlywheelConfig::from_value(&json!({
        "health": { "ratchet_warn_pct": 101 }
    }))
    .is_err());

    // Store events recorded trace.flywheel_health.
    let evs = store.events_since(0, Some(100)).unwrap();
    assert!(evs.iter().any(|e| e.kind == "trace.flywheel_health"));
}

#[tokio::test]
async fn r1_regression_gates_warn_pct_cwd_cron_dedupe_and_agent_human_backfill() {
    use impromptu_store::Caller;
    use std::collections::BTreeMap;

    // 1. ratchet_warn_pct sets HealthStatus::Warn when metric approaches max_count.
    let tmp = tempdir().unwrap();
    let ratchet_path = tmp.path().join("ratchet.toml");
    fs::write(&ratchet_path, "schema_version = 1\n[metrics]\nmax_findings = 10\n").unwrap();
    let mut rep = parse_health_report_json(
        r#"{"schema_version":1,"suite_id":"w","kind":"static","status":"pass","metrics":[{"id":"max_findings","label":"Findings","value":9,"unit":"count","direction":"down","target":0}],"violations":[]}"#,
        Some("w"),
    )
    .unwrap();
    let rf = evaluate_ratchet_with_warn(&mut rep, Some(&ratchet_path), 85).unwrap();
    assert!(rf.is_empty());
    assert_eq!(rep.status, HealthStatus::Warn);

    // 2. Missing explicit working_dir fails closed without falling back to default cwd.
    let bad_wd = HealthSuiteConfig {
        id: "missing-wd".into(),
        check_cmd: vec!["true".into()],
        working_dir: Some(tmp.path().join("does-not-exist").display().to_string()),
        ..HealthSuiteConfig::default()
    };
    let wd_out = execute_health_suite(&bad_wd, Some(tmp.path()), None, 80).await;
    match wd_out {
        SuiteExecOutcome::Err { error, .. } => assert!(error.contains("working_dir")),
        SuiteExecOutcome::Ok { .. } => panic!("expected missing working_dir to fail closed"),
    }

    // 3. Cron same-minute dedupe + path_changed_at_ms timestamp gating + agent/human triage backfill & orphan cleanup.
    let report_path = tmp.path().join("r1_report.json");
    let script_path = tmp.path().join("r1_emit.sh");
    write_executable(
        &script_path,
        &format!("#!/bin/sh\ncat '{}'\n", report_path.display()),
    );
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "triage-sync",
            "kind": "semantic",
            "status": "fail",
            "metrics": [],
            "violations": [{
                "fingerprint": "fp-1",
                "gate_id": "G1",
                "severity": "error",
                "summary": "First finding",
                "path": "src/a.rs",
                "line": 1
            }]
        })
        .to_string(),
    )
    .unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "triage-sync".into(),
                kind: HealthSuiteKind::Semantic,
                check_cmd: vec![script_path.display().to_string()],
                gate: HealthGateMode::Triage,
                schedule_cron: Some("* * * * *".into()),
                trigger_paths: vec!["src/**".into()],
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };

    let store = impromptu_store::in_memory_store();
    let agent = Caller::agent("worker").unwrap();
    let human = Caller::human("alice").unwrap();
    let t_min0 = 1_766_361_600_000i64; // 2025-12-22T00:00:00Z exact minute boundary

    // Agent runs first: records violation in snapshot, emits 0 triage bindings (fail-closed).
    let ra = run_health_suites(
        &store,
        &agent,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t_min0 + 1_000,
    )
    .await
    .unwrap();
    assert_eq!(ra.suites_run, 1);
    assert_eq!(ra.triage_emitted, 0);

    // Same UTC minute with older changed_paths timestamp for agent must NOT re-run.
    let mut path_ts = BTreeMap::new();
    path_ts.insert("src/a.rs".to_string(), t_min0 + 500);
    let r_skip_agent = run_health_suites(
        &store,
        &agent,
        &cfg,
        &HealthRunReq {
            only_due: true,
            changed_paths: vec!["src/a.rs".into()],
            path_changed_at_ms: path_ts.clone(),
            ..Default::default()
        },
        t_min0 + 2_000,
    )
    .await
    .unwrap();
    assert_eq!(r_skip_agent.suites_run, 0);

    // Human run immediately backfills missing binding for fp-1 even within same minute!
    let rh1 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            changed_paths: vec!["src/a.rs".into()],
            path_changed_at_ms: path_ts,
            ..Default::default()
        },
        t_min0 + 3_000,
    )
    .await
    .unwrap();
    assert_eq!(rh1.suites_run, 1);
    assert_eq!(rh1.triage_emitted, 1, "human run must backfill binding missed by agent run");

    // Same UTC minute with older changed_paths timestamp after human backfill must NOT re-run.
    let mut path_ts_old = BTreeMap::new();
    path_ts_old.insert("src/a.rs".to_string(), t_min0 + 2_500);
    let r_skip_human = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            changed_paths: vec!["src/a.rs".into()],
            path_changed_at_ms: path_ts_old,
            ..Default::default()
        },
        t_min0 + 4_000,
    )
    .await
    .unwrap();
    assert_eq!(r_skip_human.suites_run, 0);

    // Newer path_changed_at_ms (> rh1.last_run_at_ms) triggers same-minute path-delta re-run.
    let mut path_ts2 = BTreeMap::new();
    path_ts2.insert("src/a.rs".to_string(), t_min0 + 4_500);
    let rh_path = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            changed_paths: vec!["src/a.rs".into()],
            path_changed_at_ms: path_ts2,
            ..Default::default()
        },
        t_min0 + 5_000,
    )
    .await
    .unwrap();
    assert_eq!(rh_path.suites_run, 1);
    assert_eq!(rh_path.triage_emitted, 0, "fp-1 already bound -> deduped");

    // Violation clears during an agent run (agent cannot resolve binding), then human runs -> orphan reconciled!
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "triage-sync",
            "kind": "semantic",
            "status": "pass",
            "metrics": [],
            "violations": []
        })
        .to_string(),
    )
    .unwrap();
    let ra2 = run_health_suites(
        &store,
        &agent,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t_min0 + 61_000,
    )
    .await
    .unwrap();
    assert_eq!(ra2.suites_run, 1);
    assert_eq!(query_health_status(&store, &cfg, t_min0 + 62_000).unwrap().open_triage_count, 1);

    let rh2 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t_min0 + 121_000,
    )
    .await
    .unwrap();
    assert_eq!(rh2.suites_run, 1);
    assert_eq!(rh2.triage_resolved, 1, "human run must reconcile orphaned health triage binding");
    assert_eq!(query_health_status(&store, &cfg, t_min0 + 122_000).unwrap().open_triage_count, 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_health_gate_never_spawns_in_commit_before_keeps_store_sock_and_promote_unblocked()
{
    use impromptu_core::CancellationToken;
    use impromptu_core::rpc::RpcError;
    use impromptu_flywheel::health::run_blocking_health_gates_for_workspace;
    use impromptu_flywheel::{PromoteStepOutcome, PromoteTrain, PromotionConfig};
    use impromptu_store::rpc_backend::RpcStoreBackend;
    use impromptu_store::rpc_server::{
        run_unix_store_server, OpenedStore, StoreServerOpener,
    };
    use impromptu_store::{CommitOp, StoreOpenParams};
    use std::sync::RwLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    struct SharedHookedOpener {
        backend: Arc<dyn StoreBackend>,
        hooks: Arc<StoreHooks>,
    }
    impl StoreServerOpener for SharedHookedOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.backend),
                backend_name: "memory".to_string(),
                path: None,
                shared_hooks: Some(Arc::clone(&self.hooks)),
            })
        }
    }

    let tmp = tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let ratchet_path = repo_dir.join("arch_ratchet.toml");
    fs::write(
        &ratchet_path,
        "schema_version = 1\n\n[metrics]\nui_domain_api_loc = 24777\n",
    )
    .unwrap();
    let report_path = repo_dir.join("report.json");
    let count_path = repo_dir.join("invocations.log");
    let slow_script = repo_dir.join("slow_check.sh");
    write_executable(
        &slow_script,
        &format!(
            "#!/bin/sh\necho x >> '{}'\nsleep 1\ncat '{}'\nexit 1\n",
            count_path.display(),
            report_path.display()
        ),
    );
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "arch-oss",
            "kind": "architecture",
            "status": "fail",
            "metrics": [{
                "id": "ui_domain_api_loc",
                "label": "UI domain API LOC",
                "value": 24877,
                "unit": "loc",
                "direction": "down",
                "target": 0
            }],
            "violations": []
        })
        .to_string(),
    )
    .unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        require_dev_gate: Some(true),
        promotion: PromotionConfig {
            dev_url: Some("http://127.0.0.1:7701".into()),
            main_url: Some("http://127.0.0.1:7700".into()),
            workspace_root: Some(repo_dir.display().to_string()),
            poll_interval_ms: 250,
            ..PromotionConfig::default()
        },
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "arch-oss".into(),
                label: Some("Arch (OSS)".into()),
                kind: HealthSuiteKind::Static,
                check_cmd: vec![slow_script.display().to_string()],
                ratchet_file: Some("arch_ratchet.toml".into()),
                gate: HealthGateMode::Blocking,
                timeout_secs: Some(30),
                trigger_paths: vec!["ui/**".into(), "plugins/**".into()],
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };
    cfg.validate().unwrap();

    // Serve hooked Store over a real `store.db.sock` Unix domain socket (matches `store --listen`).
    let shared_backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    let shared_hooks = StoreHooks::new("main", Arc::clone(&shared_backend), hooks_ctx).unwrap();
    let server_store =
        Store::from_backend_unhooked(Arc::clone(&shared_backend)).with_hooks(Arc::clone(&shared_hooks));
    let sock_path = tmp.path().join("store.db.sock");
    let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedHookedOpener {
        backend: Arc::clone(&shared_backend),
        hooks: Arc::clone(&shared_hooks),
    });
    let sock_for_srv = sock_path.clone();
    let srv_handle = tokio::spawn(async move {
        let _ = run_unix_store_server("store", None, opener, &sock_for_srv).await;
    });
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !sock_path.exists() {
        assert!(Instant::now() < wait_deadline, "store.db.sock never bound");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let connect_client = || {
        let rpc = RpcStoreBackend::connect_unix(
            &sock_path,
            StoreOpenParams {
                target: "main".into(),
                ..Default::default()
            },
        )
        .expect("connect unix store client");
        Store::from_backend_unhooked(Arc::new(rpc))
    };
    let client_a = connect_client();
    let client_b = connect_client();
    let human = Caller::human("alice").unwrap();
    let store_caller = Caller::raw("store");
    let invocation_count = || -> usize {
        fs::read_to_string(&count_path)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };

    // 1. Direct status:done with missing snapshot fails closed in <250ms with ZERO subprocess spawns!
    put_flywheel_task(&client_a, &human, "task-direct", "in_progress", json!({}));
    let t_veto = Instant::now();
    let err_missing = update_task_status_done(&client_a, &human, "task-direct").unwrap_err();
    assert!(
        t_veto.elapsed() < Duration::from_millis(250),
        "commit.before blocked for {:?}",
        t_veto.elapsed()
    );
    assert!(err_missing.contains("missing health snapshot"), "{err_missing}");
    assert_eq!(invocation_count(), 0, "commit.before MUST NEVER spawn check_cmd");

    // 2. While slow 1s blocking health suite runs out-of-band, concurrent store.commit & store.read
    //    RPCs over `store.db.sock` complete immediately without stalling behind `commit_gate`.
    let cfg_run = cfg.clone();
    let store_run = server_store.clone();
    let store_caller_run = store_caller.clone();
    let health_task = tokio::spawn(async move {
        run_health_suites(
            &store_run,
            &store_caller_run,
            &cfg_run,
            &HealthRunReq {
                only_due: true,
                ..Default::default()
            },
            1_700_000_000_000,
        )
        .await
        .unwrap()
    });
    let mut max_rpc = Duration::ZERO;
    for seq in 0..12u64 {
        let t_call = Instant::now();
        let c = client_b.clone();
        let lead = Caller::agent("lead").unwrap();
        tokio::task::spawn_blocking(move || {
            c.commit_as(
                &lead,
                &[],
                &[CommitOp::EmitEvent {
                    kind: "status".into(),
                    actor: "agent:lead".into(),
                    target: "agent:lead".into(),
                    payload: json!({ "seq": seq }),
                }],
            )
            .expect("concurrent store.commit must never time out");
            let _ = c.node_get("task-direct").expect("concurrent store.read");
        })
        .await
        .unwrap();
        max_rpc = max_rpc.max(t_call.elapsed());
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let health_rep = health_task.await.unwrap();
    assert_eq!(health_rep.suites_run, 1);
    assert_eq!(health_rep.failures, 1);
    assert_eq!(health_rep.triage_emitted, 0, "blocking suite must never spam triage");
    assert_eq!(invocation_count(), 1);
    assert!(
        max_rpc < Duration::from_millis(400),
        "concurrent store.db.sock RPC stalled for {max_rpc:?}"
    );

    // 3. Repeated direct status:done attempts on regressed snapshot fail closed in O(1) without
    //    re-spawning the slow subprocess (invocation_count stays 1!).
    for _ in 0..5 {
        let t0 = Instant::now();
        let err = update_task_status_done(&client_a, &human, "task-direct").unwrap_err();
        assert!(t0.elapsed() < Duration::from_millis(250));
        assert!(err.contains("ui_domain_api_loc"), "{err}");
    }
    assert_eq!(invocation_count(), 1, "LandingGate must never re-invoke check_cmd");

    // 4. `PromoteTrain::run_promote_once` closing an already-submitted & already-promoted task
    //    (`submitted_cl <= last_promoted_rev`) succeeds cleanly without stranding or re-running
    //    check_cmd, even when the global blocking snapshot currently reports a ratchet failure!
    server_store
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some(
                    impromptu_store::format_state_node_id(
                        "store",
                        impromptu_flywheel::STATE_PROMOTE_TRAIN_KEY,
                    )
                    .unwrap(),
                ),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({
                    "last_promoted_rev": 1000,
                    "last_good_rev": 1000,
                    "updated_at_ms": 1_700_000_000_000i64
                }),
                expected_version: None,
            },
        )
        .unwrap();
    put_flywheel_task(
        &server_store,
        &store_caller,
        "task-promoted",
        "approved",
        json!({
            "submitted_cl": "999",
            "repo": "experimental/repo",
            "title": "Already promoted fix"
        }),
    );
    let train = PromoteTrain::new(
        server_store.clone(),
        store_caller.clone(),
        Arc::new(RwLock::new(cfg.clone())),
    );
    let step = train
        .run_promote_once()
        .await
        .expect("already-promoted task closeout must succeed");
    assert_eq!(
        step,
        PromoteStepOutcome::AlreadyPromotedClosed {
            closed_tasks: vec!["task-promoted".into()],
        }
    );
    let closed = server_store.node_get("task-promoted").unwrap().unwrap();
    assert!(closed.tags.iter().any(|t| t == "status:done"), "tags={:?}", closed.tags);
    assert_eq!(invocation_count(), 1, "post-promote closeout must spawn 0 health checks");

    // 5. Out-of-Store pre-submit `run_blocking_health_gates_for_workspace` skips non-matching
    //    `trigger_paths` and fails closed on matching paths without touching `commit_gate`.
    let skipped = run_blocking_health_gates_for_workspace(
        &cfg,
        Some(&repo_dir),
        &["docs/README.md".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(skipped, 0);
    assert_eq!(invocation_count(), 1);

    let pre_err = run_blocking_health_gates_for_workspace(
        &cfg,
        Some(&repo_dir),
        &["ui/src/api.rs".to_string()],
    )
    .await
    .unwrap_err();
    assert!(pre_err.contains("ui_domain_api_loc"), "{pre_err}");
    assert_eq!(invocation_count(), 2);

    // 6. Verify `FlywheelBinding` untouched: 0 stray triage bindings emitted anywhere.
    let bindings = server_store
        .node_query(impromptu_store::NodeQuery {
            owner: None,
            tags: vec!["flywheel_binding".into()],
            limit: None,
            ..Default::default()
        })
        .unwrap();
    assert!(bindings.is_empty());

    // 7. Verify `PromoteTrain::spawn_loop` backs off on persistent error instead of 0ms hot-spinning
    //    even when `promote_wake` is armed repeatedly (reproduces the live task-148..189 loop).
    let err_calls = Arc::new(AtomicUsize::new(0));
    let err_calls_hook = Arc::clone(&err_calls);
    let mut err_ctx = Context::new();
    err_ctx.func(impromptu_core::Func::on(
        "veto_done",
        [impromptu_store::EVENT_STORE_COMMIT_BEFORE],
        move |inp: impromptu_core::Input, _sf| {
            let c = Arc::clone(&err_calls_hook);
            async move {
                if inp.event.payload.to_string().contains("status:done") {
                    c.fetch_add(1, Ordering::SeqCst);
                    return Err("simulated closeout veto".into());
                }
                Ok(impromptu_core::Output::default())
            }
        },
    ));
    let err_backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let err_hooks = StoreHooks::new("default", Arc::clone(&err_backend), err_ctx).unwrap();
    let err_store = Store::from_backend_unhooked(err_backend).with_hooks(err_hooks);
    err_store
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some(
                    impromptu_store::format_state_node_id(
                        "store",
                        impromptu_flywheel::STATE_PROMOTE_TRAIN_KEY,
                    )
                    .unwrap(),
                ),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({
                    "last_promoted_rev": 2000,
                    "last_good_rev": 2000,
                    "updated_at_ms": 1_700_000_000_000i64
                }),
                expected_version: None,
            },
        )
        .unwrap();
    put_flywheel_task(
        &err_store,
        &store_caller,
        "task-veto",
        "approved",
        json!({ "submitted_cl": "1999", "repo": "r" }),
    );
    let mut backoff_cfg = cfg.clone();
    backoff_cfg.promotion.poll_interval_ms = 200;
    let err_train = PromoteTrain::new(
        err_store,
        store_caller.clone(),
        Arc::new(RwLock::new(backoff_cfg)),
    );
    let stop = CancellationToken::new();
    let loop_handle = err_train.clone().spawn_loop(stop.clone());
    for _ in 0..20 {
        err_train.notify_wake();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stop.cancel();
    let _ = loop_handle.await;
    let attempts = err_calls.load(Ordering::SeqCst);
    assert!(
        (1..=5).contains(&attempts),
        "promote_lane must back off on Err instead of 0ms hot-spinning, got {attempts} attempts in ~400ms"
    );

    srv_handle.abort();
}

#[tokio::test]
async fn triage_health_suite_ignores_info_warn_groups_error_by_rule_and_surfaces_ratchet_breach() {
    use impromptu_flywheel::{
        FlywheelTriage, SourceItem, SourceItemKind, TriageMode,
    };

    let tmp = tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let ratchet_path = repo_dir.join("ratchet.toml");
    fs::write(
        &ratchet_path,
        "schema_version = 1\n\n[metrics]\ndomain_loc = 1000\n",
    )
    .unwrap();
    let report_path = repo_dir.join("report.json");
    let script_path = repo_dir.join("emit.sh");
    write_executable(
        &script_path,
        &format!("#!/bin/sh\ncat '{}'\n", report_path.display()),
    );

    let cfg = FlywheelConfig {
        enabled: true,
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "arch-audit".into(),
                label: Some("Arch Audit".into()),
                kind: HealthSuiteKind::Static,
                check_cmd: vec![script_path.display().to_string()],
                ratchet_file: Some(ratchet_path.display().to_string()),
                gate: HealthGateMode::Triage,
                working_dir: Some(repo_dir.display().to_string()),
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };

    let store = impromptu_store::in_memory_store();
    let human = Caller::human("alice").unwrap();
    let t0 = 1_766_361_600_000i64;

    // Seed a legacy ungrouped per-file warning binding to verify self-healing closeout on upgrade.
    let legacy_item = SourceItem {
        source_name: "health:arch-audit".into(),
        source_item_id: "arch-audit:legacy-warn-fp:occ-1".into(),
        dedup_key: "health:arch-audit:legacy-warn-fp".into(),
        item_kind: SourceItemKind::Custom("health_finding".into()),
        author: "health:arch-audit".into(),
        trusted_author: true,
        title: "[health:arch-audit/G6] legacy warning".into(),
        body: "legacy".into(),
        url: None,
        labels: vec!["health".into(), "severity:warning".into()],
        file_scopes: vec!["src/old.rs".into()],
        revision_fingerprint: "health:legacy".into(),
        head_sha: None,
        snapshot_id: None,
        priority: 3,
        created_at_ms: t0 - 1000,
        updated_at_ms: t0 - 1000,
        metadata: json!({
            "health_suite_id": "arch-audit",
            "gate_id": "G6",
            "fingerprint": "legacy-warn-fp",
            "severity": "warning",
        }),
    };
    let legacy_triage = FlywheelTriage::evaluate_initial(&TriageMode::Manual, &legacy_item, t0 - 1000);
    let legacy_binding =
        FlywheelBinding::from_source_item(&legacy_item, legacy_triage, None, t0 - 1000);
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some(impromptu_flywheel::binding_node_id(
                    &legacy_binding.source_name,
                    &legacy_binding.source_item_id,
                )),
                tags: legacy_binding.node_tags(),
                body: serde_json::to_value(&legacy_binding).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let baseline_noise = || -> Vec<serde_json::Value> {
        (0..20)
            .map(|i| {
                json!({
                    "fingerprint": format!("fp-noise-{i}"),
                    "gate_id": format!("WARN-{}", i % 7),
                    "severity": if i % 3 == 0 { "info" } else { "warning" },
                    "summary": format!("Baseline advisory #{i}"),
                    "path": format!("src/mod_{i}.rs"),
                    "line": i + 1,
                })
            })
            .collect()
    };
    let write_report = |domain_loc: u64, g12_files: usize| {
        let mut violations = baseline_noise();
        for f in 0..g12_files {
            violations.push(json!({
                "fingerprint": format!("fp-g12-{f}"),
                "gate_id": "G12",
                "severity": "error",
                "summary": "Pure-OSS module placed under stack adapter",
                "path": format!("adapter/src/file_{f:02}.rs"),
                "line": 10 + f,
            }));
        }
        let status = if g12_files > 0 || domain_loc > 1000 {
            "fail"
        } else {
            "warn"
        };
        fs::write(
            &report_path,
            json!({
                "schema_version": 1,
                "suite_id": "arch-audit",
                "kind": "architecture",
                "status": status,
                "metrics": [{
                    "id": "domain_loc",
                    "label": "Domain LOC",
                    "value": domain_loc,
                    "unit": "loc",
                    "direction": "down",
                    "target": 500
                }],
                "violations": violations,
            })
            .to_string(),
        )
        .unwrap();
    };
    let open_bindings = || -> Vec<FlywheelBinding> {
        store
            .node_query(impromptu_store::NodeQuery {
                owner: None,
                tags: vec!["flywheel_binding".into()],
                limit: None,
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|n| serde_json::from_value::<FlywheelBinding>(n.body).unwrap())
            .filter(|b| !b.execution_phase.is_terminal())
            .collect()
    };

    // 1. 20 warning/info findings + 15 files under 1 error rule (G12) -> EXACTLY 1 grouped card,
    //    legacy warning card auto-closed, all 35 findings preserved on the read-only scorecard!
    write_report(900, 15);
    let r1 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0,
    )
    .await
    .unwrap();
    assert_eq!(r1.triage_emitted, 1, "must emit 1 grouped card for G12 and 0 for 20 warnings/infos");
    assert_eq!(r1.triage_resolved, 1, "must auto-close legacy ungrouped warning binding");
    let st1 = query_health_status(&store, &cfg, t0).unwrap();
    assert_eq!(st1.open_triage_count, 1);
    assert_eq!(st1.suites[0].open_violations.len(), 35);
    let open1 = open_bindings();
    assert_eq!(open1.len(), 1);
    assert_eq!(open1[0].triage_state.status_str(), "pending");
    assert_eq!(open1[0].metadata["gate_id"], json!("G12"));
    assert_eq!(open1[0].metadata["finding_count"], json!(15));
    assert_eq!(open1[0].file_scopes.len(), 15);
    assert!(open1[0].body.contains("adapter/src/file_00.rs") && open1[0].body.contains("adapter/src/file_14.rs"));

    // 2. `only_due: true` does NOT hot-rerun on unbound warning/info findings; forced re-run emits 0.
    let r_due = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t0 + 60_000,
    )
    .await
    .unwrap();
    assert_eq!(r_due.suites_run, 0, "unbound warnings/infos must never trigger backfill loops");

    // 3. Partial fix (15 -> 4 files under G12): still 1 grouped card, refreshed in place, 0 new spam.
    write_report(900, 4);
    let r3 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 120_000,
    )
    .await
    .unwrap();
    assert_eq!(r3.triage_emitted, 0);
    assert_eq!(r3.triage_resolved, 0);
    let open3 = open_bindings();
    assert_eq!(open3.len(), 1);
    assert_eq!(open3[0].metadata["finding_count"], json!(4));
    assert_eq!(open3[0].file_scopes.len(), 4);
    assert!(!open3[0].body.contains("file_14.rs"));

    // 4. All G12 errors fixed (20 baseline warnings/infos remain) -> grouped card closes cleanly!
    write_report(900, 0);
    let r4 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 180_000,
    )
    .await
    .unwrap();
    assert_eq!(r4.triage_emitted, 0);
    assert_eq!(r4.triage_resolved, 1);
    assert!(open_bindings().is_empty());
    assert_eq!(query_health_status(&store, &cfg, t0 + 180_000).unwrap().suites[0].open_violations.len(), 20);

    // 5. Metric ratchet breach (domain_loc 1100 > 1000) with only warnings/infos -> 1 RATCHET card,
    //    and dropping back to 950 closes it cleanly!
    write_report(1100, 0);
    let r5 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 240_000,
    )
    .await
    .unwrap();
    assert_eq!(r5.triage_emitted, 1);
    let open5 = open_bindings();
    assert_eq!(open5.len(), 1);
    assert_eq!(open5[0].metadata["gate_id"], json!("RATCHET"));
    assert!(open5[0].title.contains("domain_loc"));

    write_report(950, 0);
    let r6 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 300_000,
    )
    .await
    .unwrap();
    assert_eq!(r6.triage_emitted, 0);
    assert_eq!(r6.triage_resolved, 1);
    assert!(open_bindings().is_empty());

    // 6. Re-introducing G12 across 3 files emits a single fresh occ-2 grouped card!
    write_report(950, 3);
    let r7 = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 360_000,
    )
    .await
    .unwrap();
    assert_eq!(r7.triage_emitted, 1);
    let open7 = open_bindings();
    assert_eq!(open7.len(), 1);
    assert_eq!(open7[0].metadata["gate_id"], json!("G12"));
    assert_eq!(open7[0].metadata["occurrence"], json!(2));
    assert_eq!(open7[0].metadata["finding_count"], json!(3));

    // 7. Demoting `triage` -> `advisory` auto-closes pending rule & ratchet proposals,
    // and renaming/removing a suite auto-closes orphaned `health:<old>` proposals.
    write_report(1100, 3);
    let _ = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 420_000,
    )
    .await
    .unwrap();
    assert_eq!(open_bindings().len(), 2);

    let mut demoted_cfg = cfg.clone();
    demoted_cfg.health.suites[0].gate = HealthGateMode::Advisory;
    let r8 = run_health_suites(
        &store,
        &human,
        &demoted_cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 480_000,
    )
    .await
    .unwrap();
    assert_eq!(r8.triage_resolved, 2);
    assert!(open_bindings().is_empty());
    assert_eq!(
        query_health_status(&store, &demoted_cfg, t0 + 480_000)
            .unwrap()
            .open_triage_count,
        0
    );

    // Re-emit under `cfg` (`triage`), then remove the suite (simulating rename/removal).
    let _ = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            force: true,
            ..Default::default()
        },
        t0 + 540_000,
    )
    .await
    .unwrap();
    assert_eq!(open_bindings().len(), 2);

    let mut removed_cfg = cfg.clone();
    removed_cfg.health.suites.clear();
    let r9 = run_health_suites(
        &store,
        &human,
        &removed_cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t0 + 600_000,
    )
    .await
    .unwrap();
    assert_eq!(r9.triage_resolved, 2);
    assert!(open_bindings().is_empty());
}

fn coord_metric(report: &impromptu_flywheel::HealthReport, id: &str) -> f64 {
    report
        .metrics
        .iter()
        .find(|m| m.id == id)
        .unwrap_or_else(|| panic!("missing metric '{id}' in {:?}", report.metrics))
        .value
}

fn make_coord_store() -> (Store, Caller) {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let hooks = StoreHooks::with_default_policy(
        "default",
        backend.clone(),
        impromptu_store::ProtectedWrites::default(),
    )
    .unwrap();
    hooks
        .install_plugin(&LandingGate::new(FlywheelConfig::default()))
        .unwrap();
    (
        Store::from_backend_unhooked(backend).with_hooks(hooks),
        Caller::human("owner").unwrap(),
    )
}

fn write_text(path: &std::path::Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
}

#[test]
fn coordination_axioms_clean_on_repo_and_rewards_before_commit_subtraction() {
    use impromptu_flywheel::{
        evaluate_coordination_axioms, CoordinationAuditOptions, HealthStatus,
        DEFAULT_MAX_BEFORE_COMMIT_HOOKS, DEFAULT_MAX_ROLE_PROMPT_LINES,
        DEFAULT_MAX_ROLE_PROMPT_TOKENS, DEFAULT_MAX_SKILL_LINES,
    };

    let (store, _human) = make_coord_store();

    // If running against the full Impromptu checkout (Cargo or IMPROMPTU_COORD_AUDIT_ROOT),
    // assert zero false positives and exact metric invariants on HEAD.
    let env_root = std::env::var_os("IMPROMPTU_COORD_AUDIT_ROOT").map(std::path::PathBuf::from);
    let manifest_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(std::path::Path::to_path_buf);
    let repo_root = env_root.or(manifest_root);
    if let Some(ref root) =
        repo_root.filter(|r| r.join("agents").is_dir() && r.join("plugins").is_dir())
    {
        let rep =
            evaluate_coordination_axioms(&store, Some(root), &CoordinationAuditOptions::default())
                .unwrap();
        assert_eq!(
            rep.status,
            HealthStatus::Pass,
            "HEAD must pass with zero violations: {:?}",
            rep.violations
        );
        assert!(rep.violations.is_empty());
        let hooks = coord_metric(&rep, "before_commit_hooks");
        assert!(
            (4.0..=DEFAULT_MAX_BEFORE_COMMIT_HOOKS as f64).contains(&hooks),
            "unexpected HEAD before_commit_hooks={hooks}"
        );
        assert_eq!(coord_metric(&rep, "duplicate_toml_namespaces"), 0.0);
        assert_eq!(coord_metric(&rep, "stale_coordination_rules"), 0.0);
        assert_eq!(coord_metric(&rep, "bloated_prompt_surfaces"), 0.0);
        assert!(coord_metric(&rep, "role_prompt_max_lines") <= DEFAULT_MAX_ROLE_PROMPT_LINES as f64);
        assert!(
            coord_metric(&rep, "role_prompt_max_tokens") <= DEFAULT_MAX_ROLE_PROMPT_TOKENS as f64
        );
        assert!(coord_metric(&rep, "skill_max_lines") <= DEFAULT_MAX_SKILL_LINES as f64);
    }

    // Post-subtraction workspace with only 4 `store.commit.before` hooks (plus inline `#[cfg(test)]`
    // hooks, comments, and `b'"'` char literals) passes cleanly (`<=` ratchet rewards subtraction).
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    for (idx, name) in ["store", "rbac", "tasks", "flywheel"].iter().enumerate() {
        write_text(
            &ws.join(format!("plugins/{name}/plugin.toml")),
            &format!(
                "name = \"{name}\"\nversion = \"0.1.0\"\n\n[config_schema]\n\"x-section\" = \"plugins.{name}\"\n\n[[groups]]\nname = \"gate_{idx}\"\nkind = \"policy\"\non = [\"store.commit.before\"]\n\n[[tools]]\nname = \"{name}_op\"\ndescription = \"d\"\n"
            ),
        );
        write_text(
            &ws.join(format!("plugins/{name}/src/lib.rs")),
            "const Q: u8 = b'\"';\n// Func::on(\"commented\", [\"store.commit.before\"], h)\npub fn reg(ctx: &mut Ctx) {\n    let _ = Q;\n    ctx.func(Func::on(\"g\", [EVENT_STORE_COMMIT_BEFORE], |_, _| {}));\n}\n#[cfg(test)]\nmod tests {\n    fn t(ctx: &mut Ctx) { ctx.func(Func::on(\"t\", [\"store.commit.before\"], |_, _| {})); }\n}\n",
        );
    }
    // Same-plugin dual alias (`github` + `plugins.github`) is explicitly permitted.
    write_text(
        &ws.join("plugins/github/plugin.toml"),
        "name = \"github\"\nversion = \"0.1.0\"\n\n[config_schema]\n\"x-section\" = \"plugins.github\"\n\n[[config_schema.\"x-sections\"]]\n\"x-section\" = \"github\"\n",
    );
    write_text(
        &ws.join("config.toml"),
        "[github]\nrepo = \"o/r\"\n[plugins.github]\nenabled = true\n[plugins.tasks]\nenabled = true\n",
    );
    write_text(
        &ws.join("agents/worker/AGENT.md"),
        "---\nname: worker\ndescription: Focused worker role.\n---\n- Execute assigned tasks via typed `depends_on` edges; never write legacy `kind: \"reply_to\"`.\n",
    );
    write_text(
        &ws.join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: Code review checklist.\n---\n- Ban retired `[swarm.tasks]` and untyped `kind: \"\"` edges; do not set `parked_reason = \"waiting on task-42\"` without `depends_on`.\n",
    );

    let rep =
        evaluate_coordination_axioms(&store, Some(ws), &CoordinationAuditOptions::default())
            .unwrap();
    assert_eq!(rep.status, HealthStatus::Pass, "{:?}", rep.violations);
    assert_eq!(coord_metric(&rep, "before_commit_hooks"), 4.0);
    assert_eq!(coord_metric(&rep, "duplicate_toml_namespaces"), 0.0);
    assert_eq!(coord_metric(&rep, "stale_coordination_rules"), 0.0);
    assert_eq!(coord_metric(&rep, "bloated_prompt_surfaces"), 0.0);
}

#[test]
fn coordination_axioms_detects_axiom_drift_and_skill_hygiene_violations() {
    use impromptu_flywheel::{
        evaluate_coordination_axioms, CoordinationAuditOptions, HealthStatus,
        RULE_BEFORE_COMMIT_CAP, RULE_DUPLICATE_TOML_NAMESPACE, RULE_ROLE_PROMPT_BUDGET,
        RULE_SKILL_LINE_BUDGET, RULE_SKILL_STALE_RULE,
    };
    use std::collections::BTreeSet;

    let (store, _human) = make_coord_store();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();

    // 3 before-commit hooks > configured cap 2, plus cross-plugin `tasks` vs `plugins.tasks`
    // overlap and duplicate `task_create` tool declaration.
    write_text(
        &ws.join("plugins/tasks/plugin.toml"),
        "name = \"tasks\"\nversion = \"0.1.0\"\n\n[config_schema]\n\"x-section\" = \"plugins.tasks\"\n\n[[groups]]\nname = \"task_dag\"\non = [\"store.commit.before\"]\n\n[[tools]]\nname = \"task_create\"\ndescription = \"d\"\n",
    );
    write_text(
        &ws.join("plugins/swarm/plugin.toml"),
        "name = \"swarm\"\nversion = \"0.1.0\"\n\n[config_schema]\n\"x-section\" = \"tasks\"\n\n[[tools]]\nname = \"task_create\"\ndescription = \"dup\"\n",
    );
    write_text(
        &ws.join("plugins/swarm/src/lib.rs"),
        "pub fn r(ctx: &mut Ctx) {\n  ctx.func(Func::on(\"a\", [EVENT_STORE_COMMIT_BEFORE], |_, _| {}));\n  ctx.func(Func::on(\"b\", [\"store.commit.before\"], |_, _| {}));\n}\n",
    );
    // Workspace config with both `[tasks]` and `[plugins.tasks]` plus retired `[swarm.tasks]`.
    write_text(
        &ws.join("config.toml"),
        "[tasks]\nenabled = true\n[plugins.tasks]\nenabled = true\n[swarm.tasks]\nlegacy = true\n",
    );
    // Role prompt > 60 lines, and a second role prompt <= 60 lines but > 800 est tokens (> 3200 B).
    let long_lines = (0..61).map(|i| format!("- line {i}")).collect::<Vec<_>>().join("\n");
    write_text(
        &ws.join("agents/lead/AGENT.md"),
        &format!("---\nname: lead\ndescription: Lead role.\n---\n{long_lines}\n"),
    );
    write_text(
        &ws.join("agents/reviewer/AGENT.md"),
        &format!(
            "---\nname: reviewer\ndescription: Reviewer role.\n---\n{}\n",
            "x".repeat(3220)
        ),
    );
    // Skill over line budget + skill with stale coordination rules (reply_to, untyped edge,
    // [swarm.tasks], and prose-only parked_reason).
    let skill_lines = (0..45).map(|i| format!("- step {i}")).collect::<Vec<_>>().join("\n");
    write_text(
        &ws.join("skills/bloated/SKILL.md"),
        &format!("---\nname: bloated\ndescription: Too long.\n---\n{skill_lines}\n"),
    );
    write_text(
        &ws.join("plugins/swarm/skills/stale/SKILL.md"),
        "---\nname: stale\ndescription: Outdated guidance.\n---\n- Post replies with `kind: \"reply_to\"`.\n- Link artifacts via `store.edge_put(&c, a, b)`.\n- Configure `[swarm.tasks]` in TOML.\n- Set `parked_reason = \"waiting on task-99\"` when stalled.\n",
    );

    let opts = CoordinationAuditOptions {
        max_before_commit_hooks: 2,
        max_skill_lines: 40,
        scan_store: false,
        ..Default::default()
    };
    let rep = evaluate_coordination_axioms(&store, Some(ws), &opts).unwrap();
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(coord_metric(&rep, "before_commit_hooks"), 3.0);
    assert_eq!(coord_metric(&rep, "duplicate_toml_namespaces"), 4.0);
    assert_eq!(coord_metric(&rep, "bloated_prompt_surfaces"), 3.0);
    assert_eq!(coord_metric(&rep, "stale_coordination_rules"), 4.0);

    let rules: BTreeSet<&str> = rep.violations.iter().map(|v| v.gate_id.as_str()).collect();
    assert_eq!(
        rules,
        BTreeSet::from([
            RULE_BEFORE_COMMIT_CAP,
            RULE_DUPLICATE_TOML_NAMESPACE,
            RULE_ROLE_PROMPT_BUDGET,
            RULE_SKILL_LINE_BUDGET,
            RULE_SKILL_STALE_RULE,
        ])
    );
}

#[tokio::test]
async fn coordination_axioms_store_dag_hygiene_dedups_and_auto_resolves() {
    use impromptu_flywheel::{
        coordination_axioms_suite_config, evaluate_coordination_axioms, query_shift_left_status,
        CoordinationAuditOptions, HealthSeverity, HealthStatus, ShiftLeftSourceKind,
        ShiftLeftSubscriber, BUILTIN_COORDINATION_AXIOMS_CMD, RULE_DAG_PROSE_ONLY_BLOCKER,
        RULE_GRAPH_LEGACY_EDGE, RULE_GRAPH_UNTYPED_EDGE,
    };
    use impromptu_store::{Handle, NodePutReq};

    let (store, human) = make_coord_store();
    let put_task = |id: &str, status: &str, body: serde_json::Value| {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), format!("status:{status}")],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    // Valid tasks: prerequisite backed by `depends_on`, prerequisite backed by reverse `blocks`,
    // external/human/filename/hyphenated non-task reasons, and a terminal `done` task.
    put_task("task-100", "in_progress", json!({"title": "prereq"}));
    put_task("task-101", "in_progress", json!({"title": "blocker"}));
    put_task(
        "task-200",
        "todo",
        json!({"title": "ok dep", "parked_reason": "waiting on task-100"}),
    );
    store
        .edge_put_kind(&human, "task-200", &Handle::Node("task-100".into()), "depends_on")
        .unwrap();
    put_task(
        "task-201",
        "blocked",
        json!({"title": "ok rev blocks", "blocked_reason": "blocked by task-101"}),
    );
    store
        .edge_put_kind(&human, "task-101", &Handle::Node("task-201".into()), "blocks")
        .unwrap();
    put_task(
        "task-202",
        "todo",
        json!({
            "title": "ok external",
            "parked_reason": "external:ci-outage + task-force review of task-dag.rs (task-202)"
        }),
    );
    put_task(
        "task-203",
        "done",
        json!({"title": "closed", "status": "done", "parked_reason": "task-100"}),
    );

    // Seed pre-backfill untyped `""` and legacy `"reply_to"` edges: warning-only before strict flip
    // (0 triage cards), escalating automatically to `error` when strict mode is enabled.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-1".into()),
                tags: vec!["message".into()],
                body: json!({"text": "root"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-2".into()),
                tags: vec!["message".into()],
                body: json!({"text": "reply"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put(&human, "msg-2", &Handle::Node("msg-1".into()))
        .unwrap();
    store
        .edge_put_kind(&human, "msg-2", &Handle::Node("msg-1".into()), "reply_to")
        .unwrap();

    let pre_strict = evaluate_coordination_axioms(
        &store,
        None,
        &CoordinationAuditOptions {
            scan_workspace: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pre_strict.status, HealthStatus::Warn);
    assert_eq!(coord_metric(&pre_strict, "store_untyped_edges"), 1.0);
    assert_eq!(coord_metric(&pre_strict, "store_legacy_edges"), 1.0);
    assert_eq!(coord_metric(&pre_strict, "prose_only_task_blockers"), 0.0);
    assert!(pre_strict
        .violations
        .iter()
        .all(|v| v.severity == HealthSeverity::Warning));

    let strict = evaluate_coordination_axioms(
        &store,
        None,
        &CoordinationAuditOptions {
            scan_workspace: false,
            strict_store_edges: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(strict.status, HealthStatus::Fail);
    assert!(strict
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_GRAPH_UNTYPED_EDGE && v.severity == HealthSeverity::Error));
    assert!(strict
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_GRAPH_LEGACY_EDGE && v.severity == HealthSeverity::Error));

    // Enabling `GraphSchemaRegistry::require_non_empty_edge_kinds` (without `--strict-store-edges`)
    // also auto-escalates untyped/legacy Store edges from Warning -> Error.
    store.set_require_non_empty_edge_kinds(true).unwrap();
    let reg_strict = evaluate_coordination_axioms(
        &store,
        None,
        &CoordinationAuditOptions {
            scan_workspace: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(reg_strict.status, HealthStatus::Fail);
    assert!(reg_strict
        .violations
        .iter()
        .all(|v| v.severity == HealthSeverity::Error));

    // Clean up legacy edges; validate fail-closed config rejection on unknown builtin flags.
    store
        .edge_delete_kind(&human, "msg-2", &Handle::Node("msg-1".into()), "")
        .unwrap();
    store
        .edge_delete_kind(&human, "msg-2", &Handle::Node("msg-1".into()), "reply_to")
        .unwrap();
    store
        .edge_put_kind(&human, "msg-2", &Handle::Node("msg-1".into()), "replies_to")
        .unwrap();

    let mut bad_suite = coordination_axioms_suite_config(None, HealthGateMode::Triage);
    bad_suite.check_cmd.push("--bogus".into());
    assert!(bad_suite.validate().is_err());

    // Configure end-to-end `builtin:coordination_axioms` triage suite + `ShiftLeftSubscriber`.
    let mut suite = coordination_axioms_suite_config(None, HealthGateMode::Triage);
    suite.check_cmd = vec![
        BUILTIN_COORDINATION_AXIOMS_CMD.into(),
        "--no-workspace".into(),
        "--max-task-scan".into(),
        "64".into(),
    ];
    suite.validate().unwrap();
    let mut cfg = FlywheelConfig::default();
    cfg.health.suites = vec![suite];
    let shift_left = ShiftLeftSubscriber::new(cfg.clone());
    let mut seen_seq = store.head_seq().unwrap();
    let drain_shift_left = |store: &Store, seen: &mut u64, now_ms: i64| {
        let events = store.events_since(*seen, Some(64)).unwrap();
        if let Some(last) = events.last() {
            *seen = last.seq;
        }
        let sl = shift_left.clone();
        let st = store.clone();
        let caller = Caller::store();
        async move {
            let mut proposals = Vec::new();
            for ev in events {
                if let Some(p) = sl.process_store_event(&st, &caller, &ev, now_ms).await.unwrap() {
                    proposals.push(p);
                }
            }
            proposals
        }
    };

    // Inject 3 prose-only parked tasks -> tick 1 emits strictly 1 grouped triage binding and 0
    // shift-left proposals; tick 2 (same open occurrence) emits 0 new bindings and 0 shift-left.
    for n in [301, 302, 303] {
        put_task(
            &format!("task-{n}"),
            "todo",
            json!({"title": "prose parked", "parked_reason": "waiting on task-100"}),
        );
    }
    let t0 = 1_700_500_000_000i64;
    let r1 = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0)
        .await
        .unwrap();
    assert_eq!(r1.failures, 1);
    assert_eq!(r1.triage_emitted, 1);
    assert!(drain_shift_left(&store, &mut seen_seq, t0).await.is_empty());

    let r2 = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0 + 60_000)
        .await
        .unwrap();
    assert_eq!(r2.triage_emitted, 0, "repeated poll must not duplicate triage");
    assert!(
        drain_shift_left(&store, &mut seen_seq, t0 + 60_000)
            .await
            .is_empty(),
        "repeated poll of same open occurrence must not spam shift-left"
    );

    // Fix all 3 by adding typed `depends_on` edges -> tick 3 auto-resolves the grouped binding.
    for n in [301, 302, 303] {
        store
            .edge_put_kind(
                &human,
                &format!("task-{n}"),
                &Handle::Node("task-100".into()),
                "depends_on",
            )
            .unwrap();
    }
    let r3 = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0 + 120_000)
        .await
        .unwrap();
    assert_eq!(r3.failures, 0);
    assert_eq!(r3.triage_resolved, 1);
    assert!(drain_shift_left(&store, &mut seen_seq, t0 + 120_000)
        .await
        .is_empty());

    // Re-introduce rule violation (occurrence #2) -> crosses 2x shift-left threshold cleanly once.
    put_task(
        "task-304",
        "todo",
        json!({"title": "reintroduced", "parked_reason": "blocked on task-100"}),
    );
    let r4 = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0 + 180_000)
        .await
        .unwrap();
    assert_eq!(r4.triage_emitted, 1);
    let proposals = drain_shift_left(&store, &mut seen_seq, t0 + 180_000).await;
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].source_kind, ShiftLeftSourceKind::HealthAxiomDrift);
    assert!(proposals[0]
        .defect_class
        .contains(&RULE_DAG_PROSE_ONLY_BLOCKER.replace('-', "_")));
    let sl_status = query_shift_left_status(&store, &cfg, t0 + 180_000).unwrap();
    assert_eq!(sl_status.total_proposals_emitted, 1);

    // Concurrent multi-rule regressions never shadow each other, and `gate = blocking` fails fast.
    let ws = tempfile::TempDir::new().unwrap();
    assert!(coordination_axioms_suite_config(
        Some(ws.path().display().to_string()),
        HealthGateMode::Blocking,
    )
    .validate()
    .is_err());
    cfg.health.suites[0].working_dir = Some(ws.path().display().to_string());
    cfg.health.suites[0].check_cmd = vec![BUILTIN_COORDINATION_AXIOMS_CMD.into()];
    fs::create_dir_all(ws.path().join("agents/worker")).unwrap();
    let bloated = format!(
        "---\nname: worker\ndescription: Worker.\n---\n{}",
        "- rule\n".repeat(62)
    );
    fs::write(ws.path().join("agents/worker/AGENT.md"), &bloated).unwrap();
    let _ = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0 + 240_000)
        .await
        .unwrap();
    assert!(drain_shift_left(&store, &mut seen_seq, t0 + 240_000).await.is_empty());
    fs::write(
        ws.path().join("agents/worker/AGENT.md"),
        "---\nname: worker\ndescription: Worker.\n---\n- lean\n",
    )
    .unwrap();
    let _ = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0 + 300_000)
        .await
        .unwrap();
    assert!(drain_shift_left(&store, &mut seen_seq, t0 + 300_000).await.is_empty());
    // `task-304` (occ #2) is still open while `axiom-role-prompt-budget` recurs at occ #2.
    fs::write(ws.path().join("agents/worker/AGENT.md"), &bloated).unwrap();
    let _ = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0 + 360_000)
        .await
        .unwrap();
    let multi = drain_shift_left(&store, &mut seen_seq, t0 + 360_000).await;
    assert_eq!(multi.len(), 1);
    assert!(multi[0].defect_class.contains(
        &impromptu_flywheel::RULE_ROLE_PROMPT_BUDGET.replace('-', "_")
    ));
}

