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

fn opt_in_self_sources() -> Vec<impromptu_flywheel::FlywheelSourceConfig> {
    vec![impromptu_flywheel::FlywheelSourceConfig {
        id: "self".into(),
        kind: Some("self".into()),
        ..Default::default()
    }]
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
        sources: opt_in_self_sources(),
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

    // 1. OD-2: monotonic ratchets within max_count (even at 90% of baseline) keep HealthStatus::Pass
    // (zero 80%/85% proximity false warnings) and separate hard limit from aspirational goal gap.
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
    assert_eq!(rep.status, HealthStatus::Pass);
    assert_eq!(rep.metrics[0].baseline, Some(10.0));
    assert_eq!(
        impromptu_flywheel::classify_metric(&rep.metrics[0]),
        impromptu_flywheel::HealthMetricCheckState::WithinLimit
    );
    assert!(impromptu_flywheel::metric_has_goal_gap(&rep.metrics[0]));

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
        sources: opt_in_self_sources(),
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
        sources: opt_in_self_sources(),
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
    let mut cfg = FlywheelConfig {
        sources: opt_in_self_sources(),
        ..Default::default()
    };
    cfg.shift_left.enabled = true;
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

#[test]
fn coordination_axioms_dag_refs_match_tasks_grammar_and_skip_terminal_tasks() {
    use impromptu_flywheel::{
        evaluate_coordination_axioms, CoordinationAuditOptions, HealthStatus,
        RULE_DAG_PROSE_ONLY_BLOCKER,
    };
    use impromptu_store::Handle;

    let cases = [
        "Sequenced behind P0 task-95/task-112 and task-88 (plugins/flywheel);",
        "Sequenced behind task-148 and task-182/183/184 (Tasks UI).",
        "Sequenced behind task-148, task-143, task-165, and task-182/183/184/185.",
        "waiting on task-fw-1/task-fw-2 and task-0042/0043. Next",
        "waiting on task-95/task-112/113 and task-182/183/task-190",
        "dedup task-95/task-95 task-182/182 task-FW-1 task-fw-1",
        "handle (node:task-42) and node:task-10/task-11",
        "/task-123 tasks/task-95/task-112 tasks/task-1078/held_out.patch worker-task-17/18 --task-7",
        "external:task-1 human:task-1 agent:task-1 role:task-1 foo.task-1 .task-2 foo:node:task-1 /node:task-3 a.node:task-4",
        "task-fw-1/2",
        "task-1/2/out.log",
        "task-1/2/",
        "task-1/2.5",
        "task-1/2a task-3/4_x task-5/6-y",
        "task-95/task-112.md",
        "task-95/task-112/out.log task-88",
        "task-95/foo/task-112",
        "task-1078/held_out.patch",
    ];
    let opts = CoordinationAuditOptions {
        scan_workspace: false,
        ..Default::default()
    };
    for input in cases {
        let (store, human) = make_coord_store();
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some("task-9999".into()),
                    tags: vec!["task".into(), "status:blocked".into(), "parked".into()],
                    body: json!({"title": "probe", "status": "blocked", "parked_reason": input}),
                    expected_version: None,
                },
            )
            .unwrap();
        let rep = evaluate_coordination_axioms(&store, None, &opts).unwrap();
        let expected: Vec<String> = impromptu_tasks::extract_task_id_refs(input)
            .into_iter()
            .map(|r| r.to_ascii_lowercase())
            .collect();
        let dag_violations: Vec<_> = rep
            .violations
            .iter()
            .filter(|v| v.gate_id == RULE_DAG_PROSE_ONLY_BLOCKER)
            .collect();
        if expected.is_empty() {
            assert!(
                dag_violations.is_empty(),
                "expected 0 violations for {input:?}, got {dag_violations:?}"
            );
        } else {
            assert_eq!(dag_violations.len(), 1, "input: {input:?}");
            let want_summary = format!(
                "task 'task-9999' parked_reason cites [{}] without typed 'depends_on' DAG edge(s)",
                expected.join(", ")
            );
            assert_eq!(dag_violations[0].summary, want_summary, "input: {input:?}");
        }
    }

    // Explicitly verify slash-chained prereqs must all be linked (not only the first token).
    let (store, human) = make_coord_store();
    for id in ["task-95", "task-112", "task-182", "task-183", "task-184"] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({"title": id, "status": "done"}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-old".into()),
                tags: vec!["task".into(), "status:blocked".into(), "parked".into()],
                body: json!({
                    "title": "older active task",
                    "status": "blocked",
                    "parked_reason": "Sequenced behind task-95/task-112 and task-182/183/184"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    for dep in ["task-95", "task-182"] {
        store
            .edge_put_kind(&human, "task-old", &Handle::Node(dep.into()), "depends_on")
            .unwrap();
    }
    // Archived tasks (by tag or body.status) with unlinked prose refs are terminal and ignored,
    // and newer done/archived tasks must not shadow `task-old` past `max_task_scan`.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-arch-body".into()),
                tags: vec!["task".into()],
                body: json!({"title": "archived body", "status": "archived", "parked_reason": "waiting on task-95"}),
                expected_version: None,
            },
        )
        .unwrap();
    for n in 0..10 {
        let st = if n % 2 == 0 { "done" } else { "archived" };
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(format!("task-z-{n:02}")),
                    tags: vec!["task".into(), format!("status:{st}")],
                    body: json!({"title": "terminal", "status": st, "parked_reason": "waiting on task-95"}),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let small_opts = CoordinationAuditOptions {
        scan_workspace: false,
        max_task_scan: 2,
        ..Default::default()
    };
    let rep = evaluate_coordination_axioms(&store, None, &small_opts).unwrap();
    assert_eq!(rep.status, HealthStatus::Fail, "{:?}", rep.violations);
    assert_eq!(rep.violations.len(), 1, "{:?}", rep.violations);
    assert_eq!(
        rep.violations[0].summary,
        "task 'task-old' parked_reason cites [task-112, task-183, task-184] without typed 'depends_on' DAG edge(s)"
    );

    for dep in ["task-112", "task-183", "task-184"] {
        store
            .edge_put_kind(&human, "task-old", &Handle::Node(dep.into()), "depends_on")
            .unwrap();
    }
    let cleared = evaluate_coordination_axioms(&store, None, &small_opts).unwrap();
    assert_eq!(cleared.status, HealthStatus::Pass, "{:?}", cleared.violations);
    assert_eq!(coord_metric(&cleared, "prose_only_task_blockers"), 0.0);
}

#[tokio::test]
async fn health_run_records_trigger_revision_deduped_counts_and_retired_flag() {
    let dir = tempdir().unwrap();
    let script = dir.path().join("check.sh");
    write_executable(
        &script,
        r#"#!/bin/sh
cat <<'JSON'
{
  "schema_version": 1,
  "suite_id": "demo-suite",
  "kind": "static",
  "status": "fail",
  "description": "Report-supplied suite summary.",
  "revision": "abc123def456",
  "metrics": [
    {
      "id": "bad_links",
      "label": "Bad links",
      "description": "Counts broken links.",
      "value": 2,
      "unit": "links",
      "direction": "down",
      "baseline": 3,
      "target": 0
    }
  ],
  "violations": [
    { "fingerprint": "dup-1", "gate_id": "R1", "severity": "error", "summary": "first error", "path": "a.rs", "line": 7 },
    { "fingerprint": "dup-1", "gate_id": "R1", "severity": "error", "summary": "first error dup", "path": "a.rs", "line": 7 },
    { "fingerprint": "w-1", "gate_id": "R2", "severity": "warning", "summary": "minor warn", "path": "b.rs" },
    { "fingerprint": "i-1", "gate_id": "R3", "severity": "info", "summary": "note", "path": "c.rs" }
  ]
}
JSON
"#,
    );

    let store = impromptu_store::in_memory_store();
    let human = Caller::new("human:alice");
    let t0 = 1_797_900_000_000i64;

    // Seed promote-train state so the run captures the active promoted revision.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("state:human:alice:flywheel.promote_train.state".into()),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({ "last_promoted_rev": 4201 }),
                expected_version: None,
            },
        )
        .unwrap();

    // Seed a legacy snapshot (missing all newly added optional fields) for a removed suite.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("flywheel_health_snapshot:legacy-removed".into()),
                tags: vec!["flywheel_health_snapshot".into()],
                body: json!({
                    "suite_id": "legacy-removed",
                    "label": "Legacy Removed",
                    "kind": "static",
                    "gate": "triage",
                    "last_run_at_ms": t0 - 3_600_000,
                    "last_status": "warn",
                    "ratchet_ok": true,
                    "metrics": [],
                    "open_violations": [],
                    "resolved_fingerprints": {},
                    "history": [{ "ts_ms": t0 - 3_600_000, "status": "warn", "ratchet_ok": true, "violation_count": 0, "duration_ms": 321 }]
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "demo-suite".into(),
                label: Some("Demo Suite".into()),
                kind: HealthSuiteKind::Static,
                gate: HealthGateMode::Advisory,
                check_cmd: vec![script.display().to_string()],
                schedule_cron: Some("0 */6 * * *".into()),
                trigger_paths: vec!["src/**".into()],
                timeout_secs: Some(30),
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };

    let rep = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            changed_paths: vec!["src/lib.rs".into()],
            ..Default::default()
        },
        t0,
    )
    .await
    .unwrap();
    assert_eq!(rep.suites_run, 1);
    assert_eq!(rep.results[0].violations_count, 3, "duplicate fingerprints are deduplicated");

    // Manual run updates trigger and picks up a newer promoted revision.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("state:human:alice:flywheel.promote_train.state".into()),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({ "last_promoted_rev": 4205 }),
                expected_version: None,
            },
        )
        .unwrap();

    let status = query_health_status(&store, &cfg, t0 + 1_000).unwrap();
    assert_eq!(status.current_promoted_rev, Some(4205));
    let active = &status.suites[0];
    assert_eq!(active.suite_id, "demo-suite");
    assert!(active.configured && active.enabled);
    assert_eq!(active.description.as_deref(), Some("Report-supplied suite summary."));
    assert_eq!(active.metrics[0].description.as_deref(), Some("Counts broken links."));
    assert_eq!(active.schedule_cron.as_deref(), Some("0 */6 * * *"));
    assert_eq!(active.trigger_paths, vec!["src/**"]);
    assert_eq!(active.timeout_secs, Some(30));
    assert_eq!(active.last_trigger.as_deref(), Some("path_change"));
    assert_eq!(active.last_revision.as_deref(), Some("abc123def456"));
    assert_eq!(active.last_promoted_rev, Some(4201));
    assert!(active.last_duration_ms.is_some());
    assert_eq!(active.open_violations.len(), 3);
    assert_eq!(
        (active.violation_counts.error, active.violation_counts.warning, active.violation_counts.info),
        (1, 1, 1)
    );
    let pt = &active.history[0];
    assert_eq!(pt.violation_count, 3);
    assert_eq!(pt.trigger.as_deref(), Some("path_change"));
    assert_eq!(pt.revision.as_deref(), Some("abc123def456"));
    assert_eq!(pt.promoted_rev, Some(4201));
    assert_eq!(pt.error_summary.as_deref(), Some("R1: first error"));
    assert_eq!(pt.severity_counts, Some(active.violation_counts));

    let retired = &status.suites[1];
    assert_eq!(retired.suite_id, "legacy-removed");
    assert!(!retired.configured && !retired.enabled);
    assert_eq!(retired.last_duration_ms, Some(321));
    assert_eq!(retired.last_trigger, None);
    assert_eq!(retired.last_promoted_rev, None);

    // Failing command clears last_revision, records manual trigger, and preserves error_summary.
    write_executable(&script, "#!/bin/sh\necho 'boom line 1' >&2\nexit 2\n");
    let _ = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0 + 2_000)
        .await
        .unwrap();
    let after_err = query_health_status(&store, &cfg, t0 + 3_000).unwrap();
    let err_suite = &after_err.suites[0];
    assert_eq!(err_suite.last_status, "error");
    assert_eq!(err_suite.last_trigger.as_deref(), Some("manual"));
    assert_eq!(err_suite.last_revision, None);
    assert_eq!(err_suite.last_promoted_rev, Some(4205));
    assert!(err_suite.history.last().unwrap().error_summary.is_some());

    // Built-in coordination-axioms suite supplies plain-English descriptions for suite & metrics.
    let coord_cfg =
        impromptu_flywheel::coordination_axioms_suite_config(None, HealthGateMode::Triage);
    assert!(coord_cfg.display_description().is_some());
    let coord_rep = impromptu_flywheel::evaluate_coordination_axioms(
        &store,
        None,
        &impromptu_flywheel::CoordinationAuditOptions::default(),
    )
    .unwrap();
    assert_eq!(coord_rep.description.as_deref(), coord_cfg.display_description());
    assert!(!coord_rep.metrics.is_empty());
    for m in &coord_rep.metrics {
        assert!(
            m.description.as_deref().is_some_and(|d| !d.trim().is_empty()),
            "coordination metric '{}' missing description",
            m.id
        );
    }
}

#[tokio::test]
async fn health_triage_context_enriches_grouped_and_legacy_items_and_excludes_resolved_bindings() {
    use impromptu_flywheel::{
        build_triage_list_payload, handle_triage_rpc, load_all_bindings, ExecutionPhase,
        FlywheelTriage, SourceItem, SourceItemKind, TriageAction, TriageMode, TriageReq,
        TriageRpcError,
    };

    let dir = tempdir().unwrap();
    let report_path = dir.path().join("eff.json");
    let script = dir.path().join("emit.sh");
    write_executable(&script, &format!("#!/bin/sh\ncat '{}'\n", report_path.display()));
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "runtime-efficiency",
            "kind": "runtime",
            "status": "fail",
            "description": "Zero-LLM audit of recent Store telemetry.",
            "violations": [
                {
                    "fingerprint": "eff:land:stage_bottleneck:promote",
                    "gate_id": "EFF-LAND-01",
                    "severity": "error",
                    "summary": "Landing stage 'promote' p90=261.2m (> 45m, p50=54.5m, N=86)",
                    "path": "store.db:tasks",
                    "detail": "window=24h stage=promote N=86 p50=54.5m p90=261.2m threshold_p90=45m; slowest=[task-11 (310.0m)]."
                },
                {
                    "fingerprint": "eff:land:stage_bottleneck:queue",
                    "gate_id": "EFF-LAND-01",
                    "severity": "error",
                    "summary": "Landing stage 'queue' p90=118.5m (> 45m, p50=0.2m, N=89)",
                    "path": "store.db:tasks",
                    "detail": "window=24h stage=queue N=89 p50=0.2m p90=118.5m threshold_p90=45m; slowest=[task-12 (140.0m)]."
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        sources: opt_in_self_sources(),
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "runtime-efficiency".into(),
                label: Some("Runtime Efficiency (KV-Cache, Landing Time, Quota)".into()),
                kind: HealthSuiteKind::Runtime,
                gate: HealthGateMode::Triage,
                check_cmd: vec![script.display().to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let store = impromptu_store::in_memory_store();
    let human = Caller::human("owner").unwrap();
    let t0 = 1_798_000_000_000_i64;

    let r1 = run_health_suites(&store, &human, &cfg, &HealthRunReq { force: true, ..Default::default() }, t0)
        .await
        .unwrap();
    assert_eq!(r1.triage_emitted, 1);

    let list1 = build_triage_list_payload(&store, &cfg, Some("pending"), None).unwrap();
    assert_eq!(list1["counts"]["pending"], 1);
    let item = &list1["items"][0];
    assert!(item.get("body").is_none(), "list payload stays free of raw body");
    assert_eq!(item["kind_badge"], "health_finding");
    assert_eq!(item["kind_label"], "Health check");
    assert!(
        !item["title"].as_str().unwrap().contains("1 files"),
        "singular source/file grammar: {}",
        item["title"]
    );
    let ctx = &item["context"];
    assert_eq!(ctx["kind_label"], "Health check");
    assert_eq!(ctx["source_label"], "Runtime Efficiency");
    assert_eq!(ctx["rule_label"], "Landing time");
    assert_eq!(ctx["automated"], true);
    assert_eq!(ctx["blocks_landing"], false);
    assert_eq!(ctx["headline"], "2 landing stages over p90 target");
    assert!(ctx["why_it_matters"].as_str().is_some_and(|s| s.contains("p90")));
    assert_eq!(ctx["findings"].as_array().unwrap().len(), 2);
    assert!(ctx["findings"][0]["detail"].as_str().unwrap().contains("task-11"));
    assert_eq!(ctx["related_task_ids"], json!(["task-11", "task-12"]));
    assert!(ctx["accept_hint"].as_str().is_some_and(|s| s.contains("P1")));

    // Clear the finding -> auto-closed binding drops out of pending list & tags, and Accept returns 409.
    let bid = item["binding_id"].as_str().unwrap().to_string();
    let rev = item["revision_fingerprint"].as_str().unwrap().to_string();
    fs::write(
        &report_path,
        json!({
            "schema_version": 1,
            "suite_id": "runtime-efficiency",
            "kind": "runtime",
            "status": "pass",
            "violations": []
        })
        .to_string(),
    )
    .unwrap();
    let r2 = run_health_suites(&store, &human, &cfg, &HealthRunReq { force: true, ..Default::default() }, t0 + 60_000)
        .await
        .unwrap();
    assert_eq!(r2.triage_resolved, 1);

    let (closed_node, closed_b) = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .find(|(_, b)| b.binding_id == bid)
        .unwrap();
    assert_eq!(closed_b.execution_phase, ExecutionPhase::Landed);
    assert!(!closed_node.tags.iter().any(|t| t == "triage:pending"), "tags={:?}", closed_node.tags);
    assert!(closed_node.tags.iter().any(|t| t == "triage:resolved"), "tags={:?}", closed_node.tags);

    let list2 = build_triage_list_payload(&store, &cfg, Some("pending"), None).unwrap();
    assert_eq!(list2["counts"]["pending"], 0);
    assert_eq!(list2["items"].as_array().unwrap().len(), 0);
    let all2 = build_triage_list_payload(&store, &cfg, Some("all"), None).unwrap();
    assert_eq!(all2["items"][0]["triage_status"], "resolved");

    let accept_err = handle_triage_rpc(
        &store,
        &human,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(bid),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(rev),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap_err();
    assert!(matches!(accept_err, TriageRpcError::Conflict(_)), "got {accept_err:?}");

    // Legacy persisted EFF-PROV-01 (>100% input=A/B) gets an honest caveat; untrusted issue never links task-*.
    let legacy_prov = SourceItem {
        source_name: "health:runtime-efficiency".into(),
        source_item_id: "runtime-efficiency:rule:EFF-PROV-01:occ-1".into(),
        dedup_key: "health:runtime-efficiency:rule:EFF-PROV-01".into(),
        item_kind: SourceItemKind::Custom("health_finding".into()),
        author: "health:runtime-efficiency".into(),
        trusted_author: true,
        title: "[health:runtime-efficiency/EFF-PROV-01] Model 'slot-a' concentrates 497.3% of alpha input (100 calls) while 3 sibling(s) sit <10% used (store.db:models+usage_events)".into(),
        body: "Suite: `runtime-efficiency` (runtime)\nGate: `EFF-PROV-01`\nSeverity: `error`\nFindings: `1` (occurrence #1)\n\nDetail:\ntop_model=slot-a input=5000/1000 (497.3% of alpha) idle_siblings=[alpha:slot-b].".into(),
        url: None,
        labels: vec!["health".into(), "gate:EFF-PROV-01".into()],
        file_scopes: vec!["store.db:models+usage_events".into()],
        revision_fingerprint: "health:legacy-prov".into(),
        head_sha: None,
        snapshot_id: None,
        priority: 1,
        created_at_ms: t0,
        updated_at_ms: t0,
        metadata: json!({
            "health_suite_id": "runtime-efficiency",
            "gate_id": "EFF-PROV-01",
            "finding_count": 1,
            "occurrence": 1,
            "severity": "error",
            "path": "store.db:models+usage_events"
        }),
    };
    let pb = FlywheelBinding::from_source_item(
        &legacy_prov,
        FlywheelTriage::evaluate_initial(&TriageMode::Manual, &legacy_prov, t0),
        None,
        t0,
    );
    impromptu_flywheel::commit_binding_cas(&store, &human, &pb, None, None).unwrap();

    let untrusted = SourceItem {
        source_name: "github_issues".into(),
        source_item_id: "issue-99".into(),
        dedup_key: "github:99".into(),
        item_kind: SourceItemKind::Issue,
        author: "stranger".into(),
        trusted_author: false,
        title: "Please inspect task-11".into(),
        body: "References task-11 and task-12 from external reporter".into(),
        url: Some("https://github.com/org/repo/issues/99".into()),
        labels: vec![],
        file_scopes: vec![],
        revision_fingerprint: "gh:99".into(),
        head_sha: None,
        snapshot_id: None,
        priority: 2,
        created_at_ms: t0,
        updated_at_ms: t0,
        metadata: json!({}),
    };
    let ub = FlywheelBinding::from_source_item(
        &untrusted,
        FlywheelTriage::evaluate_initial(&TriageMode::Manual, &untrusted, t0),
        None,
        t0,
    );
    impromptu_flywheel::commit_binding_cas(&store, &human, &ub, None, None).unwrap();

    let list3 = build_triage_list_payload(&store, &cfg, Some("pending"), None).unwrap();
    let items3 = list3["items"].as_array().unwrap();
    let prov_it = items3.iter().find(|i| i["binding_id"] == pb.binding_id).unwrap();
    assert!(prov_it["context"]["caveat"].as_str().is_some_and(|s| s.contains("100%")));
    assert!(!prov_it["context"]["headline"].as_str().unwrap().starts_with("[health:"));
    assert!(!prov_it["context"]["headline"].as_str().unwrap().contains("store.db:models+usage_events"));
    let unt_it = items3.iter().find(|i| i["binding_id"] == ub.binding_id).unwrap();
    assert!(unt_it["context"].get("related_task_ids").is_none());
}

#[tokio::test]
async fn m1_3_strict_ratchet_ok_and_gate_aware_display_status_across_all_modes() {
    use impromptu_flywheel::{
        commit_binding_cas, load_all_bindings, ExecutionPhase, HealthDisplayStatus,
        HealthMetricCheckState, TriageState,
    };
    use impromptu_store::{in_memory_store, Caller, NodePutReq};

    let tmp = tempdir().unwrap();
    let store = in_memory_store();
    let human = Caller::new("human:owner");
    let t0 = 1_798_000_000_000i64;

    let make_suite_script = |name: &str, payload: serde_json::Value| {
        let json_path = tmp.path().join(format!("{name}.json"));
        let sh_path = tmp.path().join(format!("{name}.sh"));
        fs::write(&json_path, payload.to_string()).unwrap();
        write_executable(&sh_path, &format!("#!/bin/sh\ncat '{}'\n", json_path.display()));
        (json_path, sh_path)
    };

    // 1. Blocking tightened monotonic ratchet (`value == limit`, 85% span, multi-gate `(G5/G6)` +
    //    `(G1)` baselined errors & `(G10)` warnings, zero regressions) => green `Passing` with
    //    `3 toward goal` subtext, `ratchet_ok = true`, zero 80%-proximity false warnings.
    let arch_ratchet = tmp.path().join("arch_ratchet.toml");
    fs::write(
        &arch_ratchet,
        "schema_version = 1\n[metrics]\ndep_edges = 6\nstate_peeks = 9\napi_loc = 100\ndoc_drift = 0\n",
    )
    .unwrap();
    let (arch_json, arch_sh) = make_suite_script(
        "arch",
        json!({
            "schema_version": 1,
            "suite_id": "arch",
            "kind": "static",
            "status": "warn",
            "metrics": [
                {"id": "dep_edges", "label": "Sibling deps (G1)", "value": 6, "unit": "edges", "direction": "down", "baseline": 6, "target": 0},
                {"id": "state_peeks", "label": "State/config peeks (G5/G6)", "value": 8, "unit": "findings", "direction": "down", "baseline": 9, "target": 0},
                {"id": "api_loc", "label": "Domain API LOC (G10)", "value": 85, "unit": "loc", "direction": "down", "baseline": 100, "target": 0},
                {"id": "doc_drift", "label": "Doc drift (G11)", "value": 0, "unit": "findings", "direction": "down", "baseline": 0, "target": 0}
            ],
            "violations": [
                {"fingerprint": "arch-g1-1", "gate_id": "G1", "severity": "error", "summary": "baselined dep edge", "path": "plugins/a/Cargo.toml"},
                {"fingerprint": "arch-g5-1", "gate_id": "G5", "severity": "error", "summary": "baselined state peek", "path": "plugins/b/src/lib.rs"},
                {"fingerprint": "arch-g10-1", "gate_id": "G10", "severity": "warning", "summary": "baselined monolith", "path": "ui/src/big.rs"}
            ]
        }),
    );

    // 2. Goal-only (`baseline == null`) + direction="up" tightened ratchet (`value == limit`) +
    //    observation-only metric => `ratchet_ok = true`, `Passing`, subtext counts goal gaps.
    let (_goal_json, goal_sh) = make_suite_script(
        "goals",
        json!({
            "schema_version": 1,
            "suite_id": "goals",
            "kind": "runtime",
            "status": "pass",
            "metrics": [
                {"id": "complexity_hotspots", "label": "Hotspots", "value": 4, "unit": "fns", "direction": "down", "target": 0},
                {"id": "cache_hit_pct", "label": "Cache hit rate", "value": 88, "unit": "%", "direction": "up", "target": 95},
                {"id": "sample_count", "label": "Samples", "value": 250, "unit": "calls", "direction": "up"}
            ],
            "violations": []
        }),
    );

    // 3. Unratcheted triage failure (`e2e`) => `has_ratchet = false`, strict `ratchet_ok = true`,
    //    `display_status = NeedsTriage` (never `BlockingFail`), transitions through `Fixing`,
    //    snoozed `Passing` ("1 snoozed"), expired-snooze `NeedsTriage`, and dismissed `Passing`.
    let (_e2e_json, e2e_sh) = make_suite_script(
        "e2e",
        json!({
            "schema_version": 1,
            "suite_id": "e2e",
            "kind": "e2e",
            "status": "fail",
            "metrics": [{"id": "duration_s", "label": "Duration", "value": 14, "unit": "s", "direction": "down", "target": 10}],
            "violations": [{"fingerprint": "e2e-1", "gate_id": "smoke", "severity": "error", "summary": "login flow failed"}]
        }),
    );

    // 4. Hard ratchet breaches on `triage` and `advisory` + runner errors on all 3 gate modes.
    let (_tri_breach_json, tri_breach_sh) = make_suite_script(
        "tri-breach",
        json!({
            "schema_version": 1,
            "suite_id": "tri-breach",
            "kind": "runtime",
            "status": "pass",
            "metrics": [{"id": "pass_rate", "label": "Pass rate", "value": 91, "unit": "%", "direction": "up", "baseline": 95, "target": 100}],
            "violations": []
        }),
    );
    let (_adv_breach_json, adv_breach_sh) = make_suite_script(
        "adv-breach",
        json!({
            "schema_version": 1,
            "suite_id": "adv-breach",
            "kind": "static",
            "status": "pass",
            "metrics": [{"id": "todo_count", "label": "TODOs", "value": 12, "unit": "count", "direction": "down", "baseline": 10, "target": 0}],
            "violations": [{"fingerprint": "adv-1", "gate_id": "todo", "severity": "warning", "summary": "stale todo"}]
        }),
    );
    let err_sh = tmp.path().join("crash.sh");
    write_executable(&err_sh, "#!/bin/sh\necho 'runner boom' >&2\nexit 2\n");

    let mut cfg = FlywheelConfig {
        enabled: true,
        sources: opt_in_self_sources(),
        ..Default::default()
    };
    cfg.health.enabled = true;
    cfg.health.ratchet_warn_pct = 80;
    cfg.health.suites = vec![
        HealthSuiteConfig {
            id: "arch".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Blocking,
            check_cmd: vec![arch_sh.display().to_string()],
            ratchet_file: Some(arch_ratchet.display().to_string()),
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "goals".into(),
            kind: HealthSuiteKind::Runtime,
            gate: HealthGateMode::Triage,
            check_cmd: vec![goal_sh.display().to_string()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "e2e".into(),
            kind: HealthSuiteKind::Runtime,
            gate: HealthGateMode::Triage,
            check_cmd: vec![e2e_sh.display().to_string()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "tri-breach".into(),
            kind: HealthSuiteKind::Runtime,
            gate: HealthGateMode::Triage,
            check_cmd: vec![tri_breach_sh.display().to_string()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "adv-breach".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Advisory,
            check_cmd: vec![adv_breach_sh.display().to_string()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "tri-err".into(),
            kind: HealthSuiteKind::Runtime,
            gate: HealthGateMode::Triage,
            check_cmd: vec![err_sh.display().to_string()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "adv-err".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Advisory,
            check_cmd: vec![err_sh.display().to_string()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "blk-err".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Blocking,
            check_cmd: vec![err_sh.display().to_string()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "never-run".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Triage,
            check_cmd: vec!["true".into()],
            ..HealthSuiteConfig::default()
        },
    ];

    // Run every suite except `never-run`.
    for sid in [
        "arch",
        "goals",
        "e2e",
        "tri-breach",
        "adv-breach",
        "tri-err",
        "adv-err",
        "blk-err",
    ] {
        run_health_suites(
            &store,
            &human,
            &cfg,
            &HealthRunReq {
                suite_id: Some(sid.into()),
                ..Default::default()
            },
            t0,
        )
        .await
        .unwrap();
    }

    let status = query_health_status(&store, &cfg, t0 + 1_000).unwrap();
    let by_id = |id: &str| status.suites.iter().find(|s| s.suite_id == id).unwrap();

    let arch = by_id("arch");
    assert!(arch.has_ratchet);
    assert!(arch.ratchet_ok);
    assert!(arch.ratchet_failures.is_empty());
    assert_eq!(arch.display_status, HealthDisplayStatus::Passing);
    assert_eq!(arch.display_subtext.as_deref(), Some("3 toward goal"));
    assert_eq!(arch.counts.over_limit, 0);
    assert_eq!(arch.counts.within_limit, 3);
    assert_eq!(arch.counts.at_goal, 1);
    assert_eq!(arch.counts.baseline_capped, 3);
    assert_eq!(arch.counts.unhandled_errors, 0);
    assert_eq!(arch.counts.unhandled_warnings, 0);
    assert!(arch.open_violations.iter().all(|v| v.baseline_capped));

    let goals = by_id("goals");
    assert!(!goals.has_ratchet);
    assert!(goals.ratchet_ok);
    assert_eq!(goals.display_status, HealthDisplayStatus::Passing);
    assert_eq!(goals.display_subtext.as_deref(), Some("2 toward goal"));
    assert_eq!(goals.counts.above_goal, 2);
    assert_eq!(goals.counts.over_limit, 0);
    assert_eq!(
        impromptu_flywheel::classify_metric(&goals.metrics[0]),
        HealthMetricCheckState::AboveGoal
    );
    assert_eq!(
        impromptu_flywheel::classify_metric(&goals.metrics[2]),
        HealthMetricCheckState::Observed
    );

    let e2e = by_id("e2e");
    assert!(!e2e.has_ratchet);
    assert!(e2e.ratchet_ok, "unratcheted fail must never set ratchet_ok=false");
    assert!(e2e.ratchet_failures.is_empty());
    assert_eq!(e2e.display_status, HealthDisplayStatus::NeedsTriage);
    assert_eq!(e2e.counts.unhandled_errors, 1);
    assert_eq!(e2e.counts.above_goal, 1);

    let tri_b = by_id("tri-breach");
    assert!(tri_b.has_ratchet);
    assert!(!tri_b.ratchet_ok);
    assert_eq!(tri_b.counts.over_limit, 1);
    assert_eq!(tri_b.display_status, HealthDisplayStatus::NeedsTriage);

    let adv_b = by_id("adv-breach");
    assert!(adv_b.has_ratchet);
    assert!(!adv_b.ratchet_ok);
    assert_eq!(adv_b.counts.over_limit, 1);
    assert_eq!(adv_b.display_status, HealthDisplayStatus::Advisory);

    assert_eq!(by_id("tri-err").display_status, HealthDisplayStatus::RunError);
    assert!(by_id("tri-err").ratchet_ok);
    assert_eq!(by_id("adv-err").display_status, HealthDisplayStatus::RunError);
    assert!(by_id("adv-err").ratchet_ok);
    assert_eq!(by_id("blk-err").display_status, HealthDisplayStatus::BlockingFail);
    assert_eq!(by_id("never-run").display_status, HealthDisplayStatus::NotRun);
    assert!(by_id("never-run").ratchet_ok);

    // Hard breach (`dep_edges: 7 > 6`) on blocking `arch` flips to `BlockingFail` with
    // `ratchet_ok = false`, exposing `G1` as unhandled error while keeping `G5`/`G10` capped.
    fs::write(
        &arch_json,
        json!({
            "schema_version": 1,
            "suite_id": "arch",
            "kind": "static",
            "status": "fail",
            "metrics": [
                {"id": "dep_edges", "label": "Sibling deps (G1)", "value": 7, "unit": "edges", "direction": "down", "baseline": 6, "target": 0},
                {"id": "state_peeks", "label": "State/config peeks (G5/G6)", "value": 8, "unit": "findings", "direction": "down", "baseline": 9, "target": 0},
                {"id": "api_loc", "label": "Domain API LOC (G10)", "value": 85, "unit": "loc", "direction": "down", "baseline": 100, "target": 0},
                {"id": "doc_drift", "label": "Doc drift (G11)", "value": 0, "unit": "findings", "direction": "down", "baseline": 0, "target": 0}
            ],
            "violations": [
                {"fingerprint": "arch-g1-1", "gate_id": "G1", "severity": "error", "summary": "regressed dep edge", "path": "plugins/a/Cargo.toml"},
                {"fingerprint": "arch-g5-1", "gate_id": "G5", "severity": "error", "summary": "still baselined peek", "path": "plugins/b/src/lib.rs"},
                {"fingerprint": "arch-g10-1", "gate_id": "G10", "severity": "warning", "summary": "still baselined monolith", "path": "ui/src/big.rs"}
            ]
        })
        .to_string(),
    )
    .unwrap();
    run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            suite_id: Some("arch".into()),
            ..Default::default()
        },
        t0 + 2_000,
    )
    .await
    .unwrap();
    let arch2 = query_health_status(&store, &cfg, t0 + 2_500)
        .unwrap()
        .suites
        .into_iter()
        .find(|s| s.suite_id == "arch")
        .unwrap();
    assert!(!arch2.ratchet_ok);
    assert_eq!(arch2.display_status, HealthDisplayStatus::BlockingFail);
    assert_eq!(arch2.counts.over_limit, 1);
    assert_eq!(arch2.counts.unhandled_errors, 1);
    assert_eq!(arch2.counts.baseline_capped, 2);

    // Triage transitions on `e2e`: Accepted (active task) -> Fixing; Deferred -> Passing (snoozed);
    // snooze expiry -> NeedsTriage; Rejected -> Passing (dismissed).
    let (bnode, mut e2e_b) = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .find(|(_, b)| b.source_name == "health:e2e")
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-184".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({"title": "Fix login smoke", "status": "in_progress", "binding_id": e2e_b.binding_id}),
                expected_version: None,
            },
        )
        .unwrap();
    let rev_fp = e2e_b.revision_fingerprint.clone();
    e2e_b.triage_state = TriageState::Accepted {
        accepted_by: "human:owner".into(),
        accepted_at: t0 + 3_000,
        accepted_revision: rev_fp.clone(),
    };
    e2e_b.execution_id = Some("task-184".into());
    e2e_b.execution_phase = ExecutionPhase::InProgress;
    commit_binding_cas(&store, &human, &e2e_b, Some(bnode.version), None).unwrap();
    let e2e_fix = query_health_status(&store, &cfg, t0 + 3_500)
        .unwrap()
        .suites
        .into_iter()
        .find(|s| s.suite_id == "e2e")
        .unwrap();
    assert_eq!(e2e_fix.display_status, HealthDisplayStatus::Fixing);
    assert_eq!(e2e_fix.counts.fixing, 1);
    assert_eq!(e2e_fix.counts.unhandled_errors, 0);
    assert_eq!(e2e_fix.linked_tasks, vec!["task-184".to_string()]);

    let snooze_until = t0 + 60_000;
    e2e_b.triage_state = TriageState::Deferred {
        deferred_by: "human:owner".into(),
        deferred_at: t0 + 4_000,
        until_ms: Some(snooze_until),
        reason: Some("known flake".into()),
        deferred_revision: Some(rev_fp.clone()),
    };
    e2e_b.execution_id = None;
    e2e_b.execution_phase = ExecutionPhase::AwaitingTriage;
    let cur_ver = store.node_get(&bnode.id).unwrap().unwrap().version;
    commit_binding_cas(&store, &human, &e2e_b, Some(cur_ver), None).unwrap();
    let e2e_snoozed = query_health_status(&store, &cfg, t0 + 5_000)
        .unwrap()
        .suites
        .into_iter()
        .find(|s| s.suite_id == "e2e")
        .unwrap();
    assert_eq!(e2e_snoozed.display_status, HealthDisplayStatus::Passing);
    assert_eq!(
        e2e_snoozed.display_subtext.as_deref(),
        Some("1 toward goal · 1 snoozed")
    );
    assert_eq!(e2e_snoozed.counts.snoozed, 1);

    // Once snooze expires (`now_ms == snooze_until`), surfaces back as `NeedsTriage`.
    let e2e_expired = query_health_status(&store, &cfg, snooze_until)
        .unwrap()
        .suites
        .into_iter()
        .find(|s| s.suite_id == "e2e")
        .unwrap();
    assert_eq!(e2e_expired.display_status, HealthDisplayStatus::NeedsTriage);

    e2e_b.triage_state = TriageState::Rejected {
        rejected_by: "human:owner".into(),
        rejected_at: snooze_until + 1_000,
        rejected_revision: rev_fp,
        reason: Some("wontfix".into()),
    };
    e2e_b.execution_phase = ExecutionPhase::Cancelled;
    let cur_ver = store.node_get(&bnode.id).unwrap().unwrap().version;
    commit_binding_cas(&store, &human, &e2e_b, Some(cur_ver), None).unwrap();
    let e2e_dismissed = query_health_status(&store, &cfg, snooze_until + 2_000)
        .unwrap()
        .suites
        .into_iter()
        .find(|s| s.suite_id == "e2e")
        .unwrap();
    assert_eq!(e2e_dismissed.display_status, HealthDisplayStatus::Passing);
    assert_eq!(e2e_dismissed.counts.dismissed, 1);
}

#[tokio::test]
async fn m1_3_schedule_and_path_freshness_cron_path_hybrid_weekday_and_lifecycle() {
    use chrono::{TimeZone, Utc};
    use impromptu_flywheel::{
        evaluate_suite_freshness, record_promotion_health_relevance, HealthFreshnessState,
        SuiteFreshnessInput, PATH_FRESHNESS_GRACE_MS,
    };
    use impromptu_store::{in_memory_store, Caller, NodePutReq};

    const MIN: i64 = 60_000;
    const HR: i64 = 3_600_000;

    // Anchor at 2026-12-23 00:00:00 UTC (exact boundary of `0 */6 * * *`).
    let t0 = Utc.with_ymd_and_hms(2026, 12, 23, 0, 0, 0).unwrap().timestamp_millis();
    let tmp = tempdir().unwrap();
    let store = in_memory_store();
    let human = Caller::new("human:owner");

    let put_promoted_rev = |store: &impromptu_store::Store, rev: u64| {
        let ver = store
            .node_get("state:human:owner:flywheel.promote_train.state")
            .unwrap()
            .map(|n| n.version);
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some("state:human:owner:flywheel.promote_train.state".into()),
                    tags: vec!["state".into(), "flywheel".into()],
                    body: json!({"last_promoted_rev": rev}),
                    expected_version: ver,
                },
            )
            .unwrap();
    };
    put_promoted_rev(&store, 100);

    let pass_sh = |id: &str| {
        let p = tmp.path().join(format!("fresh_{id}.sh"));
        let body = json!({
            "schema_version": 1,
            "suite_id": id,
            "kind": "static",
            "status": "pass",
            "metrics": [],
            "violations": []
        });
        write_executable(&p, &format!("#!/bin/sh\ncat <<'EOF'\n{body}\nEOF\n"));
        p.display().to_string()
    };

    let mut cfg = FlywheelConfig {
        enabled: true,
        ..Default::default()
    };
    cfg.health.enabled = true;
    cfg.health.suites = vec![
        HealthSuiteConfig {
            id: "efficiency".into(),
            kind: HealthSuiteKind::Runtime,
            gate: HealthGateMode::Triage,
            schedule_cron: Some("0 */6 * * *".into()),
            trigger_paths: vec![],
            check_cmd: vec![pass_sh("efficiency")],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "mobile-lint".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Blocking,
            schedule_cron: None,
            trigger_paths: vec!["mobile/**".into()],
            check_cmd: vec![pass_sh("mobile-lint")],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "hybrid".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Triage,
            schedule_cron: Some("0 */6 * * *".into()),
            trigger_paths: vec!["plugins/flywheel/**".into()],
            check_cmd: vec![pass_sh("hybrid")],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "never-cron".into(),
            kind: HealthSuiteKind::Runtime,
            gate: HealthGateMode::Advisory,
            schedule_cron: Some("0 */6 * * *".into()),
            check_cmd: vec!["true".into()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "disabled-suite".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Advisory,
            enabled: false,
            check_cmd: vec!["true".into()],
            ..HealthSuiteConfig::default()
        },
        HealthSuiteConfig {
            id: "to-retire".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Advisory,
            check_cmd: vec![pass_sh("to-retire")],
            ..HealthSuiteConfig::default()
        },
    ];

    for sid in ["efficiency", "mobile-lint", "hybrid", "to-retire"] {
        run_health_suites(
            &store,
            &human,
            &cfg,
            &HealthRunReq {
                suite_id: Some(sid.into()),
                ..Default::default()
            },
            t0,
        )
        .await
        .unwrap();
    }
    // Retire `to-retire` from config while preserving its persisted snapshot.
    cfg.health.suites.retain(|s| s.id != "to-retire");

    // Promote 20 unrelated tasks (@101..=@120) touching only `plugins/store/**` and doc-only paths.
    for i in 1..=20u64 {
        let rev = 100 + i;
        let tid = format!("task-unrel-{i}");
        let ts = t0 + (i as i64) * MIN;
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(tid.clone()),
                    tags: vec!["task".into(), "status:done".into(), format!("dev_verified:{rev}")],
                    body: json!({
                        "status": "done",
                        "dev_verified_cl": rev,
                        "promoted_at_ms": ts,
                        "changed_paths": ["plugins/store/src/lib.rs", "docs/readme.md"]
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        record_promotion_health_relevance(&store, &human, &cfg, &[tid], rev, ts);
    }
    put_promoted_rev(&store, 120);

    // At +4h: cron-only `efficiency` stays `ScheduledOk` ("4h ago · next 2h"); path-only
    // `mobile-lint` and `hybrid` stay `Current` ("Current · no matching changes since @100");
    // lifecycle states `NeverRun`, `Disabled`, `Retired` project cleanly.
    let rep_4h = query_health_status(&store, &cfg, t0 + 4 * HR).unwrap();
    fn get<'a>(
        r: &'a impromptu_flywheel::HealthStatusReport,
        id: &str,
    ) -> &'a impromptu_flywheel::HealthSuiteStatus {
        r.suites.iter().find(|s| s.suite_id == id).unwrap()
    }
    let eff = get(&rep_4h, "efficiency");
    assert_eq!(eff.freshness.state, HealthFreshnessState::ScheduledOk);
    assert_eq!(eff.freshness.label, "4h ago · next 2h");
    assert_eq!(eff.freshness.next_due_at_ms, Some(t0 + 6 * HR));
    assert_eq!(eff.freshness.last_relevant_rev, None);

    let mob = get(&rep_4h, "mobile-lint");
    assert_eq!(mob.freshness.state, HealthFreshnessState::Current);
    assert_eq!(mob.freshness.label, "Current · no matching changes since @100");
    assert_eq!(mob.freshness.last_relevant_rev, None);

    let hyb = get(&rep_4h, "hybrid");
    assert_eq!(hyb.freshness.state, HealthFreshnessState::Current);
    assert_eq!(hyb.freshness.label, "Current · no matching changes since @100");

    assert_eq!(get(&rep_4h, "never-cron").freshness.state, HealthFreshnessState::NeverRun);
    assert_eq!(get(&rep_4h, "never-cron").freshness.next_due_at_ms, Some(t0 + 6 * HR));
    assert_eq!(get(&rep_4h, "disabled-suite").freshness.state, HealthFreshnessState::Disabled);
    assert_eq!(get(&rep_4h, "to-retire").freshness.state, HealthFreshnessState::Retired);

    // At exact 1.5x boundary (+9h): cron-only `efficiency` and `hybrid` are STILL fresh;
    // at +9h + 1s: BOTH flip to `Stale`, while path-only `mobile-lint` stays `Current`!
    let rep_9h = query_health_status(&store, &cfg, t0 + 9 * HR).unwrap();
    assert_eq!(get(&rep_9h, "efficiency").freshness.state, HealthFreshnessState::ScheduledOk);
    assert_eq!(get(&rep_9h, "hybrid").freshness.state, HealthFreshnessState::Current);

    let rep_over = query_health_status(&store, &cfg, t0 + 9 * HR + 1_000).unwrap();
    assert_eq!(get(&rep_over, "efficiency").freshness.state, HealthFreshnessState::Stale);
    assert_eq!(get(&rep_over, "hybrid").freshness.state, HealthFreshnessState::Stale);
    assert_eq!(get(&rep_over, "mobile-lint").freshness.state, HealthFreshnessState::Current);

    // Matching promotion @121 touching `mobile/**` at t_mob: stays `Current` within 5m grace,
    // flips `Stale` once unchecked > 5m, and returns to `Current · @121` after re-running.
    let t_mob = t0 + 4 * HR + 10 * MIN;
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-mob-121".into()),
                tags: vec!["task".into(), "status:done".into(), "dev_verified:121".into()],
                body: json!({
                    "status": "done",
                    "dev_verified_cl": 121,
                    "promoted_at_ms": t_mob,
                    "changed_paths": ["mobile/src/shell.rs"]
                }),
                expected_version: None,
            },
        )
        .unwrap();
    record_promotion_health_relevance(
        &store,
        &human,
        &cfg,
        &["task-mob-121".into()],
        121,
        t_mob,
    );
    put_promoted_rev(&store, 121);

    let within_grace = query_health_status(&store, &cfg, t_mob + PATH_FRESHNESS_GRACE_MS).unwrap();
    assert_eq!(get(&within_grace, "mobile-lint").freshness.state, HealthFreshnessState::Current);
    assert_eq!(get(&within_grace, "mobile-lint").freshness.last_relevant_rev, Some(121));

    let past_grace =
        query_health_status(&store, &cfg, t_mob + PATH_FRESHNESS_GRACE_MS + 1_000).unwrap();
    assert_eq!(get(&past_grace, "mobile-lint").freshness.state, HealthFreshnessState::Stale);
    assert_eq!(get(&past_grace, "mobile-lint").freshness.label, "Stale · behind @121");
    assert_eq!(get(&past_grace, "mobile-lint").freshness.last_relevant_rev, Some(121));

    // Hybrid path-overdue (even while cron age < 9h): matching `plugins/flywheel/**` > 5m => Stale.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-fw-122".into()),
                tags: vec!["task".into(), "status:done".into(), "dev_verified:122".into()],
                body: json!({
                    "status": "done",
                    "dev_verified_cl": 122,
                    "promoted_at_ms": t_mob,
                    "changed_paths": ["plugins/flywheel/src/health.rs"]
                }),
                expected_version: None,
            },
        )
        .unwrap();
    put_promoted_rev(&store, 122);
    let hyb_stale =
        query_health_status(&store, &cfg, t_mob + PATH_FRESHNESS_GRACE_MS + 1_000).unwrap();
    assert_eq!(get(&hyb_stale, "hybrid").freshness.state, HealthFreshnessState::Stale);
    assert_eq!(get(&hyb_stale, "hybrid").freshness.last_relevant_rev, Some(122));

    // Re-running `mobile-lint` at @122 clears staleness back to `Current · @122`.
    run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            suite_id: Some("mobile-lint".into()),
            ..Default::default()
        },
        t_mob + 10 * MIN,
    )
    .await
    .unwrap();
    let mob_fresh = query_health_status(&store, &cfg, t_mob + 11 * MIN).unwrap();
    assert_eq!(get(&mob_fresh, "mobile-lint").freshness.state, HealthFreshnessState::Current);
    assert_eq!(get(&mob_fresh, "mobile-lint").freshness.label, "Current · @122");

    // Pure boundary checks: 30m minimum floor for short `*/5 * * * *` cron & weekend-spanning
    // weekday cron `0 9 * * 1-5` run Friday 2026-12-25 09:00 UTC.
    let short_ok = evaluate_suite_freshness(&SuiteFreshnessInput {
        configured: true,
        enabled: true,
        schedule_cron: Some("*/5 * * * *"),
        trigger_paths: &[],
        last_run_at_ms: Some(t0),
        last_promoted_rev: Some(100),
        current_promoted_rev: Some(150),
        last_relevant_rev: None,
        last_relevant_at_ms: None,
        fix_promoted_since_run: false,
        fix_promoted_at_ms: None,
        now_ms: t0 + 25 * MIN,
    });
    assert_eq!(short_ok.state, HealthFreshnessState::ScheduledOk);
    let short_stale = evaluate_suite_freshness(&SuiteFreshnessInput {
        now_ms: t0 + 31 * MIN,
        ..SuiteFreshnessInput {
            configured: true,
            enabled: true,
            schedule_cron: Some("*/5 * * * *"),
            trigger_paths: &[],
            last_run_at_ms: Some(t0),
            last_promoted_rev: Some(100),
            current_promoted_rev: Some(150),
            last_relevant_rev: None,
            last_relevant_at_ms: None,
            fix_promoted_since_run: false,
            fix_promoted_at_ms: None,
            now_ms: 0,
        }
    });
    assert_eq!(short_stale.state, HealthFreshnessState::Stale);

    let fri_9am = Utc.with_ymd_and_hms(2026, 12, 25, 9, 0, 0).unwrap().timestamp_millis();
    let sun_noon = Utc.with_ymd_and_hms(2026, 12, 27, 12, 0, 0).unwrap().timestamp_millis();
    let wkday = evaluate_suite_freshness(&SuiteFreshnessInput {
        configured: true,
        enabled: true,
        schedule_cron: Some("0 9 * * 1-5"),
        trigger_paths: &[],
        last_run_at_ms: Some(fri_9am),
        last_promoted_rev: Some(100),
        current_promoted_rev: Some(110),
        last_relevant_rev: None,
        last_relevant_at_ms: None,
        fix_promoted_since_run: false,
        fix_promoted_at_ms: None,
        now_ms: sun_noon,
    });
    assert_eq!(wkday.state, HealthFreshnessState::ScheduledOk);
}

#[tokio::test]
async fn m1_3_post_fix_promoted_60s_debounced_recheck_coalesces_bounds_concurrency_and_auto_resolves()
{
    use impromptu_flywheel::{
        commit_binding_cas, load_all_bindings, ExecutionPhase, HealthDisplayStatus,
        PostFixRecheckScheduler, PromoteTrain, TriageState, POST_FIX_RECHECK_DEBOUNCE_MS,
    };
    use impromptu_store::{in_memory_store, Caller, NodePutReq};
    use std::sync::{Arc, RwLock};
    use std::time::Duration;

    assert_eq!(POST_FIX_RECHECK_DEBOUNCE_MS, 60_000);

    let tmp = tempdir().unwrap();
    let store = in_memory_store();
    let human = Caller::new("human:owner");
    let t0 = 1_798_100_000_000i64;

    let set_promoted_rev = |rev: u64| {
        let ver = store
            .node_get("state:human:owner:flywheel.promote_train.state")
            .unwrap()
            .map(|n| n.version);
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some("state:human:owner:flywheel.promote_train.state".into()),
                    tags: vec!["state".into(), "flywheel".into()],
                    body: json!({"last_promoted_rev": rev}),
                    expected_version: ver,
                },
            )
            .unwrap();
    };
    set_promoted_rev(200);

    let coord_json = tmp.path().join("coord.json");
    let coord_count = tmp.path().join("coord.count");
    let coord_sh = tmp.path().join("coord.sh");
    fs::write(
        &coord_json,
        json!({
            "schema_version": 1,
            "suite_id": "coordination",
            "kind": "runtime",
            "status": "fail",
            "metrics": [],
            "violations": [
                {"fingerprint": "c-1", "gate_id": "AX1", "severity": "error", "summary": "drift 1"},
                {"fingerprint": "c-2", "gate_id": "AX2", "severity": "error", "summary": "drift 2"}
            ]
        })
        .to_string(),
    )
    .unwrap();
    write_executable(
        &coord_sh,
        &format!(
            "#!/bin/sh\necho x >> '{}'\ncat '{}'\n",
            coord_count.display(),
            coord_json.display()
        ),
    );

    let mut cfg = FlywheelConfig {
        enabled: true,
        sources: opt_in_self_sources(),
        ..Default::default()
    };
    cfg.health.enabled = true;
    cfg.health.suites = vec![HealthSuiteConfig {
        id: "coordination".into(),
        kind: HealthSuiteKind::Runtime,
        gate: HealthGateMode::Triage,
        schedule_cron: Some("0 */6 * * *".into()),
        check_cmd: vec![coord_sh.display().to_string()],
        ..HealthSuiteConfig::default()
    }];

    // Initial run at t0 (@200) emits 2 grouped error bindings (AX1, AX2).
    let r0 = run_health_suites(&store, &human, &cfg, &HealthRunReq::default(), t0)
        .await
        .unwrap();
    assert_eq!(r0.triage_emitted, 2);
    assert_eq!(fs::read_to_string(&coord_count).unwrap().lines().count(), 1);

    // Accept AX1 -> `task-fix-1` and AX2 -> `task-fix-2`.
    let bindings = load_all_bindings(&store).unwrap();
    assert_eq!(bindings.len(), 2);
    for (idx, (bnode, mut b)) in bindings.into_iter().enumerate() {
        let tid = format!("task-fix-{}", idx + 1);
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(tid.clone()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    body: json!({"status": "in_progress", "binding_id": b.binding_id}),
                    expected_version: None,
                },
            )
            .unwrap();
        b.triage_state = TriageState::Accepted {
            accepted_by: "human:owner".into(),
            accepted_at: t0 + 1_000,
            accepted_revision: b.revision_fingerprint.clone(),
        };
        b.execution_id = Some(tid);
        b.execution_phase = ExecutionPhase::InProgress;
        commit_binding_cas(&store, &human, &b, Some(bnode.version), None).unwrap();
    }

    let cfg_arc = Arc::new(RwLock::new(cfg.clone()));
    let sched = PostFixRecheckScheduler::new(store.clone(), human.clone(), Arc::clone(&cfg_arc));

    // Unrelated promoted task does NOT enqueue a suite recheck.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-other".into()),
                tags: vec!["task".into(), "status:done".into(), "dev_verified:201".into()],
                body: json!({"status": "done", "dev_verified_cl": 201, "promoted_at_ms": t0 + 5_000}),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(sched
        .notify_tasks_promoted(&["task-other".into()], 201, t0 + 5_000)
        .is_empty());
    assert!(sched.pending().is_empty());

    // Promote `task-fix-1` at t0+10s (@202), then `task-fix-2` at t0+30s (@203) via PromoteTrain
    // (already-promoted close path when last_promoted_rev >= submitted_cl) to verify both
    // `PromoteTrain` integration and 60s debounce coalescing into a single re-run.
    let v1 = store.node_get("task-fix-1").unwrap().unwrap().version;
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-fix-1".into()),
                tags: vec!["task".into(), "status:done".into(), "dev_verified:202".into()],
                body: json!({"status": "done", "dev_verified_cl": 202, "promoted_at_ms": t0 + 10_000}),
                expected_version: Some(v1),
            },
        )
        .unwrap();
    set_promoted_rev(202);
    assert_eq!(
        sched.notify_tasks_promoted(&["task-fix-1".into()], 202, t0 + 10_000),
        vec!["coordination".to_string()]
    );
    assert_eq!(sched.pending()[0].due_at_ms, t0 + 70_000);
    assert_eq!(sched.pending()[0].coalesced_count, 1);

    // Second promotion for the same suite 20s later resets the 60s debounce to t0+90s and
    // coalesces both task IDs.
    let v2 = store.node_get("task-fix-2").unwrap().unwrap().version;
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-fix-2".into()),
                tags: vec!["task".into(), "status:approved".into(), "flywheel".into()],
                body: json!({
                    "status": "approved",
                    "submitted_cl": 203,
                    "binding_id": load_all_bindings(&store).unwrap()[1].1.binding_id
                }),
                expected_version: Some(v2),
            },
        )
        .unwrap();
    set_promoted_rev(203);
    let train = PromoteTrain::new(store.clone(), human.clone(), Arc::clone(&cfg_arc));
    let _step = train.run_promote_once().await.unwrap();
    assert_eq!(train.health_recheck_scheduler().pending().len(), 1);
    assert_eq!(train.health_recheck_scheduler().pending()[0].suite_id, "coordination");
    train.health_recheck_scheduler().cancel();

    // Patch promoted_at_ms deterministically to t0+30s and coalesce on `sched`.
    let n2 = store.node_get("task-fix-2").unwrap().unwrap();
    let mut b2 = n2.body.clone();
    b2["promoted_at_ms"] = json!(t0 + 30_000);
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-fix-2".into()),
                tags: n2.tags,
                body: b2,
                expected_version: Some(n2.version),
            },
        )
        .unwrap();
    sched.notify_tasks_promoted(&["task-fix-2".into()], 203, t0 + 30_000);
    let pending = sched.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].due_at_ms, t0 + 90_000);
    assert_eq!(pending[0].latest_rev, 203);
    assert_eq!(pending[0].coalesced_count, 2);
    assert_eq!(
        pending[0].task_ids,
        vec!["task-fix-1".to_string(), "task-fix-2".to_string()]
    );

    // While waiting in the 60s window: status projects `Fixing` + `fix_promoted_since_run = true`
    // ("Fix landed · re-checking"), and neither `run_due` nor `only_due` executes early.
    let mid = query_health_status(&store, &cfg, t0 + 75_000).unwrap();
    assert_eq!(mid.suites[0].display_status, HealthDisplayStatus::Fixing);
    assert!(mid.suites[0].freshness.fix_promoted_since_run);
    assert_eq!(mid.suites[0].freshness.label, "Fix landed · re-checking");

    let early = sched.run_due(t0 + 89_999).await.unwrap();
    assert_eq!(early.suites_run, 0);
    let early_poll = run_health_suites(
        &store,
        &human,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t0 + 89_999,
    )
    .await
    .unwrap();
    assert_eq!(early_poll.suites_run, 0);

    // Both fixes resolved the underlying violations; at t0+90s the single coalesced re-run fires,
    // closes both `Accepted` bindings as `Landed` with resolution receipts, and restores `Passing`.
    fs::write(
        &coord_json,
        json!({
            "schema_version": 1,
            "suite_id": "coordination",
            "kind": "runtime",
            "status": "pass",
            "metrics": [],
            "violations": []
        })
        .to_string(),
    )
    .unwrap();
    let fired = sched.run_due(t0 + 90_000).await.unwrap();
    assert_eq!(fired.suites_run, 1);
    assert_eq!(fired.triage_resolved, 2);
    assert!(sched.pending().is_empty());
    assert_eq!(
        fs::read_to_string(&coord_count).unwrap().lines().count(),
        2,
        "two rapid fix promotions must coalesce into exactly one targeted suite re-run"
    );

    let after = query_health_status(&store, &cfg, t0 + 91_000).unwrap();
    assert_eq!(after.suites[0].display_status, HealthDisplayStatus::Passing);
    assert_eq!(after.suites[0].last_trigger.as_deref(), Some("post_fix_recheck"));
    assert_eq!(after.suites[0].last_promoted_rev, Some(203));
    assert!(!after.suites[0].freshness.fix_promoted_since_run);
    for (_, b) in load_all_bindings(&store).unwrap() {
        assert_eq!(b.execution_phase, ExecutionPhase::Landed);
        assert_eq!(b.metadata["health_resolved"], true);
        assert_eq!(b.metadata["resolved_rev"], 203);
        assert_eq!(b.metadata["resolved_by_trigger"], "post_fix_recheck");
    }
    sched.cancel();

    // Concurrency bound test: 4 suites due simultaneously with `max_concurrent = 2` never exceed 2
    // active subprocesses at any instant.
    let active_dir = tmp.path().join("active");
    fs::create_dir_all(&active_dir).unwrap();
    let peak_file = tmp.path().join("peak.log");
    let mut conc_cfg = FlywheelConfig {
        enabled: true,
        ..Default::default()
    };
    conc_cfg.health.enabled = true;
    for i in 0..4 {
        let sid = format!("conc-{i}");
        let sh = tmp.path().join(format!("{sid}.sh"));
        write_executable(
            &sh,
            &format!(
                "#!/bin/sh\ntouch '{dir}/{sid}'\nls -1 '{dir}' | wc -l >> '{peak}'\nsleep 0.08\nrm -f '{dir}/{sid}'\nprintf '{{\"schema_version\":1,\"suite_id\":\"{sid}\",\"kind\":\"static\",\"status\":\"pass\",\"metrics\":[],\"violations\":[]}}\\n'\n",
                dir = active_dir.display(),
                peak = peak_file.display(),
            ),
        );
        conc_cfg.health.suites.push(HealthSuiteConfig {
            id: sid,
            check_cmd: vec![sh.display().to_string()],
            ..HealthSuiteConfig::default()
        });
    }
    let conc_sched = PostFixRecheckScheduler::with_options(
        store.clone(),
        human.clone(),
        Arc::new(RwLock::new(conc_cfg)),
        Duration::from_secs(60),
        2,
    );
    for i in 0..4 {
        conc_sched.schedule_suite(format!("conc-{i}"), &[format!("task-c-{i}")], 210, t0);
    }
    let conc_rep = conc_sched.run_due(t0 + 60_000).await.unwrap();
    assert_eq!(conc_rep.suites_run, 4);
    let max_seen: usize = fs::read_to_string(&peak_file)
        .unwrap()
        .lines()
        .filter_map(|l| l.trim().parse::<usize>().ok())
        .max()
        .unwrap_or(0);
    assert!(
        (1..=2).contains(&max_seen),
        "expected bounded concurrency <= 2, observed peak {max_seen}"
    );
    conc_sched.cancel();
}

#[tokio::test]
async fn m1_3_r1_blocking_fail_closed_unmapped_warning_and_promoted_rev_guards() {
    use impromptu_flywheel::{
        commit_binding_cas, load_binding_node, run_blocking_health_gates, ExecutionPhase,
        HealthDisplayStatus, TriageState,
    };
    let tmp = tempfile::tempdir().unwrap();
    let owner = Caller::new("human:owner");
    let worker = Caller::new("agent:worker-1");
    let t0 = 1_798_300_000_000i64;

    // 1. P1a: `(exit 1, status = "warn", Error violation, 0 metric breaches)` on both
    //    `gate = "blocking"` (must fail-close `run_blocking_health_gates` AND `LandingGate`
    //    `check_blocking_health_snapshots`, matching `display_status = BlockingFail` with strict
    //    `ratchet_ok = true`) and `gate = "triage"` (must stay `NeedsTriage`, not `RunError`, with
    //    `ratchet_ok = true` and 1 emitted triage binding).
    let mode_file = tmp.path().join("blk_mode.txt");
    let blk_sh = tmp.path().join("blk.sh");
    write_executable(
        &blk_sh,
        &format!(
            r#"#!/bin/sh
mode=$(cat '{mode}')
case "$mode" in
  exit1_warn)
    cat <<'EOF'
{{"schema_version":1,"suite_id":"blk","kind":"static","status":"warn","metrics":[{{"id":"edges","label":"L2 sibling dep edges (G1)","value":6,"unit":"edges","direction":"down","baseline":6,"target":0}}],"violations":[{{"fingerprint":"blk-err-1","gate_id":"G1","severity":"error","summary":"exit1 within-limit gate error"}}]}}
EOF
    exit 1
    ;;
  exit0_uncapped_err)
    cat <<'EOF'
{{"schema_version":1,"suite_id":"blk","kind":"static","status":"warn","metrics":[{{"id":"edges","label":"L2 sibling dep edges (G1)","value":6,"unit":"edges","direction":"down","baseline":6,"target":0}}],"violations":[{{"fingerprint":"blk-err-2","gate_id":"G99","severity":"error","summary":"exit0 uncapped error"}}]}}
EOF
    exit 0
    ;;
  exit0_capped_and_unmapped_warn)
    cat <<'EOF'
{{"schema_version":1,"suite_id":"blk","kind":"static","status":"warn","metrics":[{{"id":"edges","label":"L2 sibling dep edges (G1)","value":6,"unit":"edges","direction":"down","baseline":6,"target":0}}],"violations":[{{"fingerprint":"blk-cap-1","gate_id":"G1","severity":"error","summary":"baselined G1 debt"}},{{"fingerprint":"blk-warn-new","gate_id":"new_unmapped_rule","severity":"warning","summary":"net-new unmapped warning"}},{{"fingerprint":"blk-warn-anon","gate_id":"","severity":"warning","summary":"anonymous legacy debt warning"}}]}}
EOF
    exit 0
    ;;
  exit0_capped_only)
    cat <<'EOF'
{{"schema_version":1,"suite_id":"blk","kind":"static","status":"warn","metrics":[{{"id":"edges","label":"L2 sibling dep edges (G1)","value":6,"unit":"edges","direction":"down","baseline":6,"target":0}}],"violations":[{{"fingerprint":"blk-cap-1","gate_id":"G1","severity":"error","summary":"baselined G1 debt"}}]}}
EOF
    exit 0
    ;;
esac
"#,
            mode = mode_file.display()
        ),
    );
    let tri_sh = tmp.path().join("tri.sh");
    let tri_clean = tmp.path().join("tri_clean.flag");
    write_executable(
        &tri_sh,
        &format!(
            r#"#!/bin/sh
if [ -f '{clean}' ]; then
  printf '{{"schema_version":1,"suite_id":"tri","kind":"runtime","status":"pass","metrics":[],"violations":[]}}\n'
  exit 0
fi
printf '{{"schema_version":1,"suite_id":"tri","kind":"runtime","status":"warn","metrics":[],"violations":[{{"fingerprint":"tri-err-1","gate_id":"R1","severity":"error","summary":"warn-with-exit1 triage error"}}]}}\n'
exit 1
"#,
            clean = tri_clean.display()
        ),
    );

    let cfg = FlywheelConfig {
        enabled: true,
        sources: opt_in_self_sources(),
        health: HealthConfig {
            enabled: true,
            ratchet_warn_pct: 80,
            suites: vec![
                HealthSuiteConfig {
                    id: "blk".into(),
                    kind: HealthSuiteKind::Static,
                    gate: HealthGateMode::Blocking,
                    check_cmd: vec![blk_sh.display().to_string()],
                    ..HealthSuiteConfig::default()
                },
                HealthSuiteConfig {
                    id: "tri".into(),
                    kind: HealthSuiteKind::Runtime,
                    gate: HealthGateMode::Triage,
                    check_cmd: vec![tri_sh.display().to_string()],
                    ..HealthSuiteConfig::default()
                },
            ],
            ..HealthConfig::default()
        },
        ..Default::default()
    };

    let try_land_task = |store: &Store, id: &str| -> Result<(), String> {
        put_flywheel_task(store, &worker, id, "in_progress", json!({}));
        let ver = store.node_get(id).unwrap().unwrap().version;
        store
            .node_put(
                &worker,
                NodePutReq {
                    id: Some(id.to_string()),
                    tags: vec![
                        "task".into(),
                        "channel:imp::flywheel".into(),
                        "status:done".into(),
                    ],
                    body: json!({
                        "title": format!("Task {id}"),
                        "status": "done",
                        "channel": "imp::flywheel",
                        "submitted_change": "999",
                        "dev_verified_cl": 999,
                    }),
                    expected_version: Some(ver),
                },
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    };

    let store = store_with_landing_gate(cfg.clone());
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some(format!(
                    "state:flywheel:{}",
                    impromptu_flywheel::STATE_PROMOTE_TRAIN_KEY
                )),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({ "last_promoted_rev": 300 }),
                expected_version: None,
            },
        )
        .unwrap();

    // (1a) `exit 1 + status: "warn" + Error violation + 0 metric breaches`.
    fs::write(&mode_file, "exit1_warn").unwrap();
    let gate_err = run_blocking_health_gates(&cfg)
        .await
        .expect_err("blocking gate must reject exit 1 even with status=warn and 0 metric breaches");
    assert!(gate_err.contains("[blk]") && gate_err.contains("exited with code 1"), "{gate_err}");

    let rep = run_health_suites(&store, &owner, &cfg, &HealthRunReq::default(), t0)
        .await
        .unwrap();
    assert_eq!(rep.triage_emitted, 1);
    let snap_err = try_land_task(&store, "task-land-1")
        .expect_err("LandingGate snapshot check must reject exit 1 + status=warn blocking suite");
    assert!(snap_err.contains("[blk]"), "{snap_err}");

    let st = query_health_status(&store, &cfg, t0 + 1_000).unwrap();
    let blk = st.suites.iter().find(|s| s.suite_id == "blk").unwrap();
    assert_eq!(blk.display_status, HealthDisplayStatus::BlockingFail);
    assert!(blk.ratchet_ok);
    assert_eq!(blk.last_status, "fail");
    let tri = st.suites.iter().find(|s| s.suite_id == "tri").unwrap();
    assert_eq!(tri.display_status, HealthDisplayStatus::NeedsTriage);
    assert!(tri.ratchet_ok);
    assert!(tri.ratchet_failures.is_empty());
    assert_eq!(tri.counts.unhandled_errors, 1);

    // (1b) `exit 0 + status: "warn" + uncapped Error violation + 0 metric breaches`.
    fs::write(&mode_file, "exit0_uncapped_err").unwrap();
    let gate_err2 = run_blocking_health_gates(&cfg)
        .await
        .expect_err("blocking gate must reject uncapped Error violation even at exit 0");
    assert!(gate_err2.contains("G99"), "{gate_err2}");
    run_health_suites(
        &store,
        &owner,
        &cfg,
        &HealthRunReq {
            suite_id: Some("blk".into()),
            ..Default::default()
        },
        t0 + 2_000,
    )
    .await
    .unwrap();
    let snap_err2 = try_land_task(&store, "task-land-2")
        .expect_err("LandingGate snapshot check must reject uncapped Error violation at exit 0");
    assert!(snap_err2.contains("G99"), "{snap_err2}");
    let st2 = query_health_status(&store, &cfg, t0 + 2_500).unwrap();
    assert_eq!(
        st2.suites.iter().find(|s| s.suite_id == "blk").unwrap().display_status,
        HealthDisplayStatus::BlockingFail
    );

    // 2. P1b: `exit 0 + status: "warn"` with baselined G1 Error + net-new non-empty unmapped
    //    `gate_id` Warning (`new_unmapped_rule`) + anonymous `""` legacy Warning:
    //    - blocking gate passes (baselined G1 Error + Warning only, 0 metric breaches),
    //    - `new_unmapped_rule` is NOT swallowed as `baseline_capped` (`display_status = Advisory`,
    //      `counts.unhandled_warnings == 1`),
    //    - `G1` and anonymous `""` are `baseline_capped == true` (`counts.baseline_capped == 2`).
    fs::write(&mode_file, "exit0_capped_and_unmapped_warn").unwrap();
    run_blocking_health_gates(&cfg).await.unwrap();
    run_health_suites(
        &store,
        &owner,
        &cfg,
        &HealthRunReq {
            suite_id: Some("blk".into()),
            ..Default::default()
        },
        t0 + 3_000,
    )
    .await
    .unwrap();
    try_land_task(&store, "task-land-3")
        .expect("baselined G1 Error + Warning must pass LandingGate while triage suite still fails");
    let st3 = query_health_status(&store, &cfg, t0 + 3_500).unwrap();
    let blk3 = st3.suites.iter().find(|s| s.suite_id == "blk").unwrap();
    assert_eq!(blk3.display_status, HealthDisplayStatus::Advisory);
    assert!(blk3.ratchet_ok);
    assert_eq!(blk3.counts.unhandled_warnings, 1);
    assert_eq!(blk3.counts.baseline_capped, 2);
    let unmapped_v = blk3
        .open_violations
        .iter()
        .find(|v| v.gate_id == "new_unmapped_rule")
        .unwrap();
    assert!(!unmapped_v.baseline_capped);
    let capped_g1 = blk3.open_violations.iter().find(|v| v.gate_id == "G1").unwrap();
    assert!(capped_g1.baseline_capped);

    // Tightened baselined G1 Error alone (`exit 0, status: "warn"`) passes all three surfaces.
    fs::write(&mode_file, "exit0_capped_only").unwrap();
    run_blocking_health_gates(&cfg).await.unwrap();
    run_health_suites(
        &store,
        &owner,
        &cfg,
        &HealthRunReq {
            suite_id: Some("blk".into()),
            ..Default::default()
        },
        t0 + 4_000,
    )
    .await
    .unwrap();
    let st4 = query_health_status(&store, &cfg, t0 + 4_500).unwrap();
    assert_eq!(
        st4.suites.iter().find(|s| s.suite_id == "blk").unwrap().display_status,
        HealthDisplayStatus::Passing
    );

    // 3. P2b: `Accepted` binding WITHOUT `execution_id` (linked via `task.body.binding_id`):
    //    - an `in_progress` task with `dev_verified_cl` or a `done` task with future
    //      `dev_verified_cl > last_promoted_rev` (999 > 300) does NOT falsely trigger recheck,
    //    - once a legitimate `done` task at `dev_verified_cl = 301 <= last_promoted_rev = 301`
    //      promotes and the 60s recheck passes cleanly, the binding closes with `health_resolved`
    //      and subsequent `only_due` ticks run 0 suites.
    let tri_bid = tri.open_violations[0].binding_id.clone().unwrap();
    let (bnode, mut tri_binding) = load_binding_node(&store, &tri_bid).unwrap().unwrap();
    tri_binding.triage_state = TriageState::Accepted {
        accepted_by: "human:owner".into(),
        accepted_at: t0 + 5_000,
        accepted_revision: tri_binding.revision_fingerprint.clone(),
    };
    tri_binding.execution_id = None;
    tri_binding.execution_phase = ExecutionPhase::InProgress;
    commit_binding_cas(&store, &owner, &tri_binding, Some(bnode.version), None).unwrap();

    // Active task with stale `dev_verified_cl` and done task with ahead-of-head `dev_verified_cl`.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-tri-active".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({
                    "status": "in_progress",
                    "binding_id": tri_bid,
                    "dev_verified_cl": 300,
                    "promoted_at_ms": t0 + 6_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-tri-future".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "status": "done",
                    "binding_id": tri_bid,
                    "dev_verified_cl": 999,
                    "promoted_at_ms": t0 + 6_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let no_due = run_health_suites(
        &store,
        &owner,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t0 + 120_000,
    )
    .await
    .unwrap();
    assert_eq!(no_due.suites_run, 0);

    // Advance `last_promoted_rev` to 301 and promote `task-tri-real` linked solely via `binding_id`.
    let state_id = format!(
        "state:flywheel:{}",
        impromptu_flywheel::STATE_PROMOTE_TRAIN_KEY
    );
    let sver = store.node_get(&state_id).unwrap().unwrap().version;
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some(state_id),
                tags: vec!["state".into(), "flywheel".into()],
                body: json!({ "last_promoted_rev": 301 }),
                expected_version: Some(sver),
            },
        )
        .unwrap();
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-tri-real".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "status": "done",
                    "binding_id": tri_bid,
                    "dev_verified_cl": 301,
                    "promoted_at_ms": t0 + 130_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    fs::write(&tri_clean, "1").unwrap();
    let due_rep = run_health_suites(
        &store,
        &owner,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t0 + 195_000,
    )
    .await
    .unwrap();
    assert_eq!(due_rep.suites_run, 1);
    assert_eq!(due_rep.triage_resolved, 1);
    let (_, closed) = load_binding_node(&store, &tri_bid).unwrap().unwrap();
    assert_eq!(closed.execution_phase, ExecutionPhase::Landed);
    assert_eq!(closed.metadata["health_resolved"], json!(true));
    assert_eq!(closed.metadata["fix_promoted_rev"], json!(301));
    assert_eq!(closed.metadata["resolved_by_trigger"], json!("post_fix_recheck"));

    // Subsequent `only_due` tick does NOT re-trigger despite `task-tri-future` (`dev_verified_cl: 999`).
    let no_loop = run_health_suites(
        &store,
        &owner,
        &cfg,
        &HealthRunReq {
            only_due: true,
            ..Default::default()
        },
        t0 + 300_000,
    )
    .await
    .unwrap();
    assert_eq!(no_loop.suites_run, 0);
}
