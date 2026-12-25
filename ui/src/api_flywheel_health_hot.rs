//! Latency-critical Project Health Scorecard HTTP API
//! (`GET /api/flywheel/health`, `POST /api/flywheel/health/run`).
//!
//! Enforced by `verifiers/doctor.sh` (`*_hot.rs`): serves cached, slimmed,
//! pre-encoded snapshots from [`crate::flywheel_index`] with zero subprocesses,
//! zero blocking filesystem/network I/O, and zero unbounded Store scans.
//! `POST /api/flywheel/health/run` delegates to the `flywheel` plugin RPC and
//! invalidates the cached scorecard for immediate read-your-writes consistency.

use crate::flywheel_index::{
    invalidate_flywheel_health, lookup_health_swr, refresh_health_snapshot_bounded,
    spawn_flywheel_bg_refresh,
};
use crate::flywheel_rpc::invalidate_triage_cache;
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::etag_cache::{
    build_stripped_health_response, invalidate_stripped_health, lookup_stripped_health,
    strip_and_cache_health,
};
use crate::server::{blocking, json_ok, parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use impromptu_store::epoch_now_ms;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

mod policy;

pub(crate) fn invalidate_enriched_health_cache(store_path: &Path) {
    policy::invalidate_enriched_cache(store_path);
    invalidate_stripped_health(store_path);
}

const HEALTH_RUN_METHOD: &str = "flywheel/health_run";

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HealthRunHttpReq {
    suite_id: Option<String>,
    only_due: Option<bool>,
    force: Option<bool>,
    changed_paths: Option<Vec<String>>,
    store_id: Option<String>,
    store: Option<String>,
}

fn extract_health_store_id(
    q: &HashMap<String, String>,
    body_store_id: Option<&str>,
    body_store: Option<&str>,
) -> Result<Option<String>, ApiErr> {
    let mut normalized_q = q.clone();
    if !normalized_q.contains_key("store_id") {
        if let Some(s) = q.get("store").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            normalized_q.insert("store_id".to_string(), s.to_string());
        }
    }
    let b_id = body_store_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let b_alias = body_store
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(a), Some(b)) = (&b_id, &b_alias) {
        if a != b {
            return Err(ApiErr::bad("conflicting store_id and store in body"));
        }
    }
    let body_val = b_id.or(b_alias).map(|s| json!({ "store_id": s }));
    extract_store_id_param(&normalized_q, body_val.as_ref())
}

pub(crate) async fn handle_get_flywheel_health(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth_ctx: Option<axum::Extension<crate::auth::AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let store_id = extract_health_store_id(&q, None, None)?;
    let mounted = resolve_target_store(&s, store_id.as_deref())?;
    let detail_full = q
        .get("detail")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("full"));
    let etag = match crate::rev_table::precheck_flywheel_health(
        &s, &mounted, (&method, &headers, auth_ctx.as_ref().map(|e| &e.0)), detail_full,
    ).await? { Ok(e) => e, Err(not_mod) => return Ok(not_mod) };

    let now_ms = epoch_now_ms();
    let (slot, needs_refresh) =
        if let Some((base, base_stale)) = lookup_health_swr(&mounted.store_path, detail_full) {
            if let Some((enriched, policy_stale)) =
                policy::lookup_enriched_swr(&mounted.store_path, detail_full, &base)
            {
                if policy_stale && !base_stale {
                    policy::spawn_policy_bg_refresh(
                        &mounted.store_path,
                        detail_full,
                        base,
                        &mounted.store,
                        now_ms,
                    );
                }
                let stripped = match lookup_stripped_health(&mounted.store_path, detail_full, &enriched) {
                    Some(hit) => hit,
                    None => {
                        let (store_b, path_b) = (mounted.store.clone(), mounted.store_path.clone());
                        blocking(move || {
                            strip_and_cache_health(&path_b, detail_full, &enriched, &store_b)
                                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
                        })
                        .await?
                    }
                };
                (stripped, base_stale)
            } else {
                let (store_b, path_b) = (mounted.store.clone(), mounted.store_path.clone());
                let stripped = blocking(move || {
                    let enriched =
                        policy::refresh_enriched_bounded(&path_b, detail_full, &base, &store_b, now_ms)
                            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                    strip_and_cache_health(&path_b, detail_full, &enriched, &store_b)
                        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
                })
                .await?;
                (stripped, base_stale)
            }
        } else {
            let (cfg_path, store_b, path_b) =
                (s.cfg.config_path.clone(), mounted.store.clone(), mounted.store_path.clone());
            let stripped = blocking(move || {
                let base = refresh_health_snapshot_bounded(
                    cfg_path.as_deref(), &store_b, &path_b, now_ms, detail_full,
                )
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                let enriched =
                    policy::refresh_enriched_bounded(&path_b, detail_full, &base, &store_b, now_ms)
                        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                strip_and_cache_health(&path_b, detail_full, &enriched, &store_b)
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
            })
            .await?;
            (stripped, false)
        };

    if needs_refresh {
        spawn_flywheel_bg_refresh(&s.cfg, &mounted.store, &mounted.store_path);
    }
    Ok(build_stripped_health_response(
        &method, &headers, etag, slot, now_ms,
    ))
}

pub(crate) async fn handle_post_flywheel_health_run(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    auth_ctx: Option<axum::Extension<crate::auth::AuthContext>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let auth_ref = auth_ctx.as_ref().map(|e| &e.0);
    let parsed_req: Result<HealthRunHttpReq, ApiErr> = if body.is_empty() {
        Ok(HealthRunHttpReq::default())
    } else {
        parse_req_json(&body, "flywheel health run").and_then(|raw| {
            serde_json::from_value(raw)
                .map_err(|e| ApiErr::bad(format!("invalid flywheel health run request: {e}")))
        })
    };
    let (body_sid, body_store) = match parsed_req.as_ref() {
        Ok(r) => (r.store_id.as_deref(), r.store.as_deref()),
        Err(_) => (None, None),
    };
    let store_id = extract_health_store_id(&q, body_sid, body_store)?;
    let mounted = resolve_target_store(&s, store_id.as_deref())?;
    crate::flywheel_rpc::require_flywheel_write_caller(&s.cfg, &mounted.store, &headers, auth_ref)?;
    let req = parsed_req?;
    if s.plugin_host.lock_held() {
        return Err(ApiErr(
            StatusCode::SERVICE_UNAVAILABLE,
            "flywheel plugin host lock is held by another UI server instance; trigger health runs from the primary UI server".to_string(),
        ));
    }
    let mut params = serde_json::Map::new();
    if let Some(sid) = req.suite_id {
        params.insert("suite_id".to_string(), Value::String(sid));
    }
    if let Some(only_due) = req.only_due {
        params.insert("only_due".to_string(), Value::Bool(only_due));
    }
    if let Some(force) = req.force {
        params.insert("force".to_string(), Value::Bool(force));
    }
    if let Some(paths) = req.changed_paths {
        params.insert("changed_paths".to_string(), json!(paths));
    }
    if !mounted.is_primary {
        params.insert(
            "store_path".to_string(),
            Value::String(mounted.store_path.display().to_string()),
        );
    }
    let out = s
        .plugin_host
        .call_rpc(
            "flywheel",
            HEALTH_RUN_METHOD,
            Value::Object(params),
            Some(Duration::from_secs(120)),
        )
        .await
        .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e))?;
    invalidate_flywheel_health(&mounted.store_path);
    invalidate_enriched_health_cache(&mounted.store_path);
    invalidate_triage_cache(&mounted.store_path);
    spawn_flywheel_bg_refresh(&s.cfg, &mounted.store, &mounted.store_path);
    Ok(json_ok(StatusCode::OK, out))
}

#[cfg(test)]
mod tests {
    use crate::flywheel_index::{
        build_health_scorecard_json, BINDING_TAG, HEALTH_SNAPSHOT_TAG, MAX_HEALTH_HISTORY_POINTS,
        MAX_HEALTH_VIOLATIONS_PREVIEW,
    };
    use impromptu_store::{Caller, NodePutReq};
    use serde_json::json;

    #[test]
    fn health_scorecard_joins_config_snapshots_open_triage_and_slims_preview() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
[flywheel.health]
enabled = true
ratchet_warn_pct = 85

[[flywheel.health.suites]]
id = "static-suite"
label = "Static Suite"
kind = "static"
gate = "blocking"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "pending-suite"
label = "Pending Suite"
kind = "runtime"
gate = "triage"
check_cmd = ["true"]
"#,
        )
        .unwrap();

        let store = impromptu_store::in_memory_store();
        let caller = Caller::new("test");
        let t0 = 1_797_900_000_000i64;
        let violations: Vec<_> = (0..40)
            .map(|i| json!({ "fingerprint": format!("fp-{i}"), "summary": format!("issue {i}") }))
            .collect();
        let history: Vec<_> = (0..30)
            .map(|i| json!({ "ts_ms": t0 + i, "status": "warn", "ratchet_ok": true, "violation_count": i, "duration_ms": 120 }))
            .collect();

        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("flywheel_health_snapshot:static-suite".into()),
                    tags: vec![HEALTH_SNAPSHOT_TAG.into()],
                    body: json!({
                        "suite_id": "static-suite",
                        "label": "Static Suite",
                        "kind": "static",
                        "gate": "blocking",
                        "last_run_at_ms": t0,
                        "last_status": "warn",
                        "ratchet_ok": true,
                        "metrics": [{
                            "id": "edges",
                            "label": "Bad edges",
                            "value": 2,
                            "unit": "edges",
                            "direction": "down",
                            "baseline": 4,
                            "target": 0
                        }],
                        "open_violations": violations,
                        "history": history,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();

        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("bind-h1".into()),
                    tags: vec![BINDING_TAG.into()],
                    body: json!({
                        "source_name": "health:pending-suite",
                        "triage_state": {"state": "pending"},
                        "execution_phase": "awaiting_triage"
                    }),
                    expected_version: None,
                },
            )
            .unwrap();

        let out = build_health_scorecard_json(Some(&cfg_path), &store, t0 + 1000, false).unwrap();
        assert_eq!(out["enabled"], true);
        assert_eq!(out["ratchet_warn_pct"], 85);
        assert_eq!(out["open_triage_count"], 1);
        assert_eq!(out["suites"][0]["suite_id"], "static-suite");
        assert_eq!(out["suites"][0]["metrics"][0]["value"], 2);
        assert_eq!(out["suites"][0]["open_violations_count"], 40);
        assert_eq!(
            out["suites"][0]["open_violations"]
                .as_array()
                .unwrap()
                .len(),
            MAX_HEALTH_VIOLATIONS_PREVIEW
        );
        let slim_hist = out["suites"][0]["history"].as_array().unwrap();
        assert_eq!(slim_hist.len(), MAX_HEALTH_HISTORY_POINTS);
        assert_eq!(slim_hist.last().unwrap()["ts_ms"], t0 + 29);
        assert_eq!(out["suites"][1]["suite_id"], "pending-suite");
        assert_eq!(out["suites"][1]["last_status"], "pending");
        assert_eq!(out["suites"][1]["open_triage_count"], 1);

        let full = build_health_scorecard_json(Some(&cfg_path), &store, t0 + 1000, true).unwrap();
        assert_eq!(full["detail_full"], true);
        assert_eq!(
            full["suites"][0]["open_violations"]
                .as_array()
                .unwrap()
                .len(),
            40
        );
        assert_eq!(full["suites"][0]["history"].as_array().unwrap().len(), 30);
    }

    #[test]
    fn health_scorecard_exposes_metadata_sorts_preview_by_severity_and_marks_retired() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
[flywheel.health]
enabled = true

[[flywheel.health.suites]]
id = "active-suite"
label = "Active Suite"
description = "Checks module boundaries."
kind = "static"
gate = "advisory"
schedule_cron = "0 */6 * * *"
trigger_paths = ["plugins/**", "ui/**"]
ratchet_file = "verifiers/arch_ratchet.toml"
timeout_secs = 45
check_cmd = ["true"]
"#,
        )
        .unwrap();

        let store = impromptu_store::in_memory_store();
        let caller = Caller::new("test");
        let t0 = 1_797_900_000_000i64;
        // Put 12 info/warning items before 2 errors so preview ordering is verified.
        let mut violations: Vec<_> = (0..10)
            .map(|i| json!({ "fingerprint": format!("i-{i}"), "gate_id": "G9", "severity": "info", "summary": format!("info {i}") }))
            .collect();
        violations.push(json!({ "fingerprint": "w-1", "gate_id": "G10", "severity": "warning", "summary": "warn 1" }));
        violations.push(json!({ "fingerprint": "w-2", "gate_id": "G10", "severity": "warning", "summary": "warn 2" }));
        violations.push(json!({ "fingerprint": "e-1", "gate_id": "G1", "severity": "error", "summary": "err 1" }));
        violations.push(json!({ "fingerprint": "e-2", "gate_id": "G3", "severity": "error", "summary": "err 2" }));

        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("flywheel_health_snapshot:active-suite".into()),
                    tags: vec![HEALTH_SNAPSHOT_TAG.into()],
                    body: json!({
                        "suite_id": "active-suite",
                        "label": "Active Suite",
                        "kind": "static",
                        "gate": "advisory",
                        "last_run_at_ms": t0,
                        "last_trigger": "path_change",
                        "last_promoted_rev": 100,
                        "last_status": "warn",
                        "ratchet_ok": true,
                        "open_violations": violations,
                        "history": [{
                            "ts_ms": t0,
                            "status": "warn",
                            "ratchet_ok": true,
                            "violation_count": 14,
                            "duration_ms": 890,
                            "metric_values": { "edges": 6 }
                        }],
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("flywheel_health_snapshot:old-suite".into()),
                    tags: vec![HEALTH_SNAPSHOT_TAG.into()],
                    body: json!({
                        "suite_id": "old-suite",
                        "label": "Old Suite",
                        "kind": "static",
                        "gate": "triage",
                        "last_run_at_ms": t0 - 10_000,
                        "last_status": "fail",
                        "ratchet_ok": false,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let owner_caller = Caller::new("human:owner");
        store
            .node_put(
                &owner_caller,
                NodePutReq {
                    id: Some("state:human:owner:flywheel.promote_train.state".into()),
                    tags: vec!["state".into(), "flywheel".into()],
                    body: json!({ "last_promoted_rev": 105 }),
                    expected_version: None,
                },
            )
            .unwrap();

        let slim = build_health_scorecard_json(Some(&cfg_path), &store, t0 + 500, false).unwrap();
        assert_eq!(slim["detail_full"], false);
        assert_eq!(slim["current_promoted_rev"], 105);
        let active = &slim["suites"][0];
        assert_eq!(active["configured"], true);
        assert_eq!(active["enabled"], true);
        assert_eq!(active["description"], "Checks module boundaries.");
        assert_eq!(active["schedule_cron"], "0 */6 * * *");
        assert_eq!(active["trigger_paths"], json!(["plugins/**", "ui/**"]));
        assert_eq!(active["ratchet_file"], "verifiers/arch_ratchet.toml");
        assert_eq!(active["timeout_secs"], 45);
        assert_eq!(active["last_duration_ms"], 890);
        assert_eq!(active["last_trigger"], "path_change");
        assert_eq!(active["last_promoted_rev"], 100);
        assert_eq!(active["history_count"], 1);
        assert!(active["history"][0].get("metric_values").is_none());
        assert_eq!(
            active["violation_counts"],
            json!({ "error": 2, "warning": 2, "info": 10 })
        );
        assert_eq!(active["violation_gates"][0]["gate_id"], "G1");
        assert_eq!(active["violation_gates"][1]["gate_id"], "G3");
        assert_eq!(active["violation_gates"][2]["gate_id"], "G10");
        assert_eq!(active["violation_gates"][3]["gate_id"], "G9");
        let preview = active["open_violations"].as_array().unwrap();
        assert_eq!(preview.len(), MAX_HEALTH_VIOLATIONS_PREVIEW);
        assert_eq!(preview[0]["fingerprint"], "e-1");
        assert_eq!(preview[1]["fingerprint"], "e-2");
        assert_eq!(preview[2]["fingerprint"], "w-1");
        assert_eq!(preview[3]["fingerprint"], "w-2");

        let retired = &slim["suites"][1];
        assert_eq!(retired["suite_id"], "old-suite");
        assert_eq!(retired["configured"], false);
        assert_eq!(retired["enabled"], false);

        let full = build_health_scorecard_json(Some(&cfg_path), &store, t0 + 500, true).unwrap();
        assert_eq!(full["suites"][0]["history"][0]["metric_values"]["edges"], 6);
        assert_eq!(
            full["suites"][0]["open_violations"]
                .as_array()
                .unwrap()
                .len(),
            14
        );
    }

    #[test]
    fn health_hot_policy_projects_m1_3_severity_strict_ratchet_freshness_and_swr_cache() {
        use super::policy::{
            enrich_health_scorecard_json, invalidate_enriched_cache, lookup_enriched_swr,
            refresh_enriched_bounded,
        };
        use crate::flywheel_index::refresh_health_snapshot_bounded;
        use chrono::{TimeZone, Utc};

        const MIN: i64 = 60_000;
        const HR: i64 = 3_600_000;
        let t0 = Utc
            .with_ymd_and_hms(2026, 12, 23, 0, 0, 0)
            .unwrap()
            .timestamp_millis();

        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let store_path = dir.path().join("store.db");
        std::fs::write(
            &cfg_path,
            r#"
[flywheel.health]
enabled = true
ratchet_warn_pct = 80

[[flywheel.health.suites]]
id = "arch"
label = "Architecture"
kind = "static"
gate = "blocking"
trigger_paths = ["plugins/**", "ui/**"]
ratchet_file = "verifiers/arch_ratchet.toml"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "efficiency"
label = "Efficiency"
kind = "runtime"
gate = "triage"
schedule_cron = "0 */6 * * *"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "e2e"
label = "E2E"
kind = "runtime"
gate = "triage"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "mobile-lint"
label = "Mobile Lint"
kind = "static"
gate = "blocking"
trigger_paths = ["mobile/**"]
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "disabled-s"
label = "Disabled"
kind = "static"
gate = "advisory"
enabled = false
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "never-s"
label = "Never"
kind = "static"
gate = "triage"
check_cmd = ["true"]
"#,
        )
        .unwrap();

        let store = impromptu_store::in_memory_store();
        let owner = Caller::new("human:owner");
        // 15 baselined arch violations (> MAX_HEALTH_VIOLATIONS_PREVIEW = 12) verify slim mode
        // counts all 15 in `counts.baseline_capped` while returning 12 preview items.
        let arch_vs: Vec<_> = (0..15)
            .map(|i| {
                json!({
                    "fingerprint": format!("arch-{i}"),
                    "gate_id": if i % 2 == 0 { "G1" } else { "G5" },
                    "severity": "error",
                    "summary": format!("baselined finding {i}"),
                })
            })
            .collect();
        for (id, tag, body) in [
            (
                "state:human:owner:flywheel.promote_train.state",
                vec!["state", "flywheel"],
                json!({ "last_promoted_rev": 120 }),
            ),
            (
                "flywheel_health_snapshot:arch",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "arch", "kind": "static", "gate": "blocking",
                    "last_run_at_ms": t0, "last_promoted_rev": 100, "last_status": "warn",
                    "ratchet_ok": true,
                    "metrics": [
                        {"id": "edges", "label": "Edges (G1)", "value": 6, "unit": "edges", "direction": "down", "baseline": 6, "target": 0},
                        {"id": "peeks", "label": "Peeks (G5/G6)", "value": 8, "unit": "findings", "direction": "down", "baseline": 9, "target": 0}
                    ],
                    "open_violations": arch_vs,
                }),
            ),
            (
                "flywheel_health_snapshot:efficiency",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "efficiency", "kind": "runtime", "gate": "triage",
                    "last_run_at_ms": t0, "last_promoted_rev": 100, "last_status": "pass",
                    "ratchet_ok": true,
                    "metrics": [{"id": "tok", "label": "Tokens", "value": 120, "unit": "k", "direction": "down", "target": 100}],
                    "open_violations": [],
                }),
            ),
            (
                "flywheel_health_snapshot:e2e",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "e2e", "kind": "runtime", "gate": "triage",
                    "last_run_at_ms": t0, "last_promoted_rev": 100, "last_status": "fail",
                    // Legacy pre-M1.3 snapshot had false `ratchet_ok: false` from status='fail' text;
                    // strict projection upgrades it to `ratchet_ok: true` with `has_ratchet: false`.
                    "ratchet_ok": false,
                    "ratchet_failures": ["health suite 'e2e' reported status='fail'"],
                    "metrics": [],
                    "open_violations": [{"fingerprint": "e2e-1", "gate_id": "smoke", "severity": "error", "summary": "fail", "binding_id": "bind-e2e"}],
                }),
            ),
            (
                "bind-e2e",
                vec![BINDING_TAG],
                json!({
                    "binding_id": "bind-e2e",
                    "source_name": "health:e2e",
                    "triage_state": {"state": "accepted", "accepted_by": "human:owner", "accepted_at": t0 + 100, "accepted_revision": "r1"},
                    "execution_id": "task-184",
                    "execution_phase": "in_progress",
                    "metadata": {"fingerprints": ["e2e-1"]},
                }),
            ),
            (
                "task-184",
                vec!["task", "status:done", "dev_verified:115"],
                json!({
                    "status": "done", "dev_verified_cl": 115, "promoted_at_ms": t0 + 4 * HR - 20_000,
                    "binding_id": "bind-e2e", "changed_paths": ["specs/flywheel.md"]
                }),
            ),
            (
                "flywheel_health_snapshot:mobile-lint",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "mobile-lint", "kind": "static", "gate": "blocking",
                    "last_run_at_ms": t0, "last_promoted_rev": 100, "last_status": "pass",
                    "ratchet_ok": true, "metrics": [], "open_violations": [],
                }),
            ),
            (
                "flywheel_health_snapshot:retired-s",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "retired-s", "kind": "static", "gate": "advisory",
                    "last_run_at_ms": t0, "last_status": "pass", "ratchet_ok": true,
                }),
            ),
        ] {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tag.into_iter().map(str::to_string).collect(),
                        body,
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        let now = t0 + 4 * HR;
        let base =
            refresh_health_snapshot_bounded(Some(&cfg_path), &store, &store_path, now, false)
                .unwrap();
        let enc = refresh_enriched_bounded(&store_path, false, &base, &store, now).unwrap();
        let (cached, stale) = lookup_enriched_swr(&store_path, false, &base).unwrap();
        assert!(!stale);
        assert_eq!(cached.raw, enc.raw);
        invalidate_enriched_cache(&store_path);
        assert!(lookup_enriched_swr(&store_path, false, &base).is_none());

        let out: serde_json::Value = serde_json::from_slice(&enc.raw).unwrap();
        let by_id = |id: &str| {
            out["suites"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["suite_id"] == id)
                .unwrap()
        };

        let arch = by_id("arch");
        assert_eq!(arch["display_status"], "passing");
        assert_eq!(arch["display_subtext"], "2 toward goal");
        assert_eq!(arch["has_ratchet"], true);
        assert_eq!(arch["ratchet_ok"], true);
        assert_eq!(arch["counts"]["baseline_capped"], 15);
        assert_eq!(arch["counts"]["unhandled_errors"], 0);
        assert_eq!(arch["counts"]["within_limit"], 2);
        assert_eq!(
            arch["open_violations"].as_array().unwrap().len(),
            MAX_HEALTH_VIOLATIONS_PREVIEW
        );
        assert_eq!(arch["open_violations"][0]["baseline_capped"], true);
        assert_eq!(arch["freshness"]["state"], "current");

        let eff = by_id("efficiency");
        assert_eq!(eff["display_status"], "passing");
        assert_eq!(eff["display_subtext"], "1 toward goal");
        assert_eq!(eff["has_ratchet"], false);
        assert_eq!(eff["ratchet_ok"], true);
        assert_eq!(eff["freshness"]["state"], "scheduled_ok");
        assert_eq!(eff["freshness"]["label"], "4h ago · next 2h");

        let e2e = by_id("e2e");
        assert_eq!(e2e["has_ratchet"], false);
        assert_eq!(e2e["ratchet_ok"], true);
        assert_eq!(e2e["ratchet_failures"], json!([]));
        assert_eq!(e2e["display_status"], "fixing");
        assert_eq!(e2e["linked_tasks"], json!(["task-184"]));
        assert_eq!(e2e["freshness"]["fix_promoted_since_run"], true);
        assert_eq!(e2e["freshness"]["label"], "Fix landed · re-checking");

        assert_eq!(by_id("mobile-lint")["freshness"]["state"], "current");
        assert_eq!(by_id("disabled-s")["freshness"]["state"], "disabled");
        assert_eq!(by_id("never-s")["display_status"], "not_run");
        assert_eq!(by_id("never-s")["freshness"]["state"], "never_run");
        assert_eq!(by_id("retired-s")["freshness"]["state"], "retired");

        // A closed task whose `dev_verified_cl` (121) is ahead of `state.last_promoted_rev` (120)
        // is ignored until head promotion actually advances to @121; once @121 is live, matching
        // `mobile/**` stays `current` within 5m grace and flips `stale` afterwards, and `efficiency`
        // flips `stale` after 9h (> 1.5 * 6h).
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("task-m121".into()),
                    tags: vec!["task".into(), "status:done".into(), "dev_verified:121".into()],
                    body: json!({"status": "done", "dev_verified_cl": 121, "promoted_at_ms": now, "changed_paths": ["mobile/src/lib.rs"]}),
                    expected_version: None,
                },
            )
            .unwrap();
        let ahead_base = build_health_scorecard_json(Some(&cfg_path), &store, now, false).unwrap();
        let ahead = enrich_health_scorecard_json(ahead_base, &store, now + 10 * MIN).unwrap();
        let m_ahead = ahead["suites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["suite_id"] == "mobile-lint")
            .unwrap();
        assert_eq!(m_ahead["freshness"]["state"], "current");
        assert!(m_ahead["freshness"]["last_relevant_rev"].is_null());

        let state_ver = store
            .node_get("state:human:owner:flywheel.promote_train.state")
            .unwrap()
            .unwrap()
            .version;
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("state:human:owner:flywheel.promote_train.state".into()),
                    tags: vec!["state".into(), "flywheel".into()],
                    body: json!({ "last_promoted_rev": 121 }),
                    expected_version: Some(state_ver),
                },
            )
            .unwrap();
        let base_val = build_health_scorecard_json(Some(&cfg_path), &store, now, false).unwrap();
        let grace = enrich_health_scorecard_json(base_val.clone(), &store, now + 4 * MIN).unwrap();
        let m_grace = grace["suites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["suite_id"] == "mobile-lint")
            .unwrap();
        assert_eq!(m_grace["freshness"]["state"], "current");
        assert_eq!(m_grace["freshness"]["last_relevant_rev"], 121);

        let overdue =
            enrich_health_scorecard_json(base_val.clone(), &store, t0 + 9 * HR + 1_000).unwrap();
        let m_over = overdue["suites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["suite_id"] == "mobile-lint")
            .unwrap();
        let e_over = overdue["suites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["suite_id"] == "efficiency")
            .unwrap();
        assert_eq!(m_over["freshness"]["state"], "stale");
        assert_eq!(m_over["freshness"]["label"], "Stale · behind @121");
        assert_eq!(e_over["freshness"]["state"], "stale");

        // Multi-day compact duration parity (`30h` -> `"1d"`, matching plugin `format_compact_duration`).
        let day_over = enrich_health_scorecard_json(base_val, &store, t0 + 30 * HR).unwrap();
        let e_day = day_over["suites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["suite_id"] == "efficiency")
            .unwrap();
        assert!(
            e_day["freshness"]["label"].as_str().unwrap().contains("1d"),
            "unexpected multi-day label: {}",
            e_day["freshness"]["label"]
        );

        // R1 regression (P1b + P2a): in an all-ratcheted suite (`arch`), a net-new Warning with a
        // non-empty unmapped `gate_id` is NOT marked `baseline_capped`, while a mapped G1 debt
        // violation with a dangling/non-existent `binding_id` stays `baseline_capped: true` on
        // both the per-item entry and `counts.baseline_capped`.
        let arch_ver = store
            .node_get("flywheel_health_snapshot:arch")
            .unwrap()
            .unwrap()
            .version;
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("flywheel_health_snapshot:arch".into()),
                    tags: vec![HEALTH_SNAPSHOT_TAG.into()],
                    body: json!({
                        "suite_id": "arch", "kind": "static", "gate": "blocking",
                        "last_run_at_ms": t0, "last_promoted_rev": 121, "last_status": "warn",
                        "ratchet_ok": true,
                        "metrics": [
                            {"id": "edges", "label": "L2 sibling dep edges (G1)", "value": 6, "unit": "edges", "direction": "down", "baseline": 6, "target": 0},
                        ],
                        "open_violations": [
                            {"fingerprint": "arch-1", "gate_id": "G1", "severity": "error", "summary": "baselined G1", "binding_id": "bind-dangling-missing"},
                            {"fingerprint": "arch-unmapped", "gate_id": "new_unmapped_rule", "severity": "warning", "summary": "net-new unmapped warning"},
                            {"fingerprint": "arch-anon", "gate_id": "", "severity": "warning", "summary": "anonymous legacy debt"},
                        ],
                    }),
                    expected_version: Some(arch_ver),
                },
            )
            .unwrap();
        let r1_base = build_health_scorecard_json(Some(&cfg_path), &store, now, false).unwrap();
        let r1 = enrich_health_scorecard_json(r1_base, &store, now).unwrap();
        let arch_r1 = r1["suites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["suite_id"] == "arch")
            .unwrap();
        assert_eq!(arch_r1["display_status"], "advisory");
        assert_eq!(arch_r1["ratchet_ok"], true);
        assert_eq!(arch_r1["counts"]["unhandled_warnings"], 1);
        assert_eq!(arch_r1["counts"]["baseline_capped"], 2);
        let vs = arch_r1["open_violations"].as_array().unwrap();
        assert_eq!(
            vs.iter().find(|v| v["fingerprint"] == "arch-1").unwrap()["baseline_capped"],
            json!(true)
        );
        assert!(vs
            .iter()
            .find(|v| v["fingerprint"] == "arch-unmapped")
            .unwrap()
            .get("baseline_capped")
            .is_none());
        assert_eq!(
            vs.iter().find(|v| v["fingerprint"] == "arch-anon").unwrap()["baseline_capped"],
            json!(true)
        );
    }

    #[tokio::test]
    async fn handle_get_flywheel_health_serves_m1_3_fields_across_all_gates_with_etag_304() {
        use crate::ServerConfig;
        use agent_test_common::http::raw_http;

        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
[flywheel.health]
enabled = true
ratchet_warn_pct = 80

[[flywheel.health.suites]]
id = "blk-fail"
kind = "static"
gate = "blocking"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "tri-need"
kind = "runtime"
gate = "triage"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "tri-err"
kind = "runtime"
gate = "triage"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "tri-snooze"
kind = "runtime"
gate = "triage"
check_cmd = ["true"]

[[flywheel.health.suites]]
id = "adv-warn"
kind = "static"
gate = "advisory"
schedule_cron = "0 */6 * * *"
trigger_paths = ["ui/**"]
check_cmd = ["true"]
"#,
        )
        .unwrap();

        let store_path = dir.path().join("store.db");
        let store = impromptu_store::open_store_path(&store_path).unwrap();
        let owner = Caller::new("human:owner");
        let now = impromptu_store::epoch_now_ms();
        let run_ms = now - 30 * 60_000;
        for (id, tags, body) in [
            (
                "flywheel_health_snapshot:blk-fail",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "blk-fail", "kind": "static", "gate": "blocking",
                    "last_run_at_ms": run_ms, "last_status": "fail", "ratchet_ok": false,
                    "ratchet_failures": ["metric 'edges' regressed upward: 7 > ratchet 6"],
                    "metrics": [{"id": "edges", "label": "Edges", "value": 7, "unit": "edges", "direction": "down", "baseline": 6, "target": 0}],
                    "open_violations": [],
                }),
            ),
            (
                "flywheel_health_snapshot:tri-need",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "tri-need", "kind": "runtime", "gate": "triage",
                    "last_run_at_ms": run_ms, "last_status": "fail", "ratchet_ok": true,
                    "metrics": [],
                    "open_violations": [{"fingerprint": "tn-1", "gate_id": "R1", "severity": "error", "summary": "needs triage"}],
                }),
            ),
            (
                "flywheel_health_snapshot:tri-err",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "tri-err", "kind": "runtime", "gate": "triage",
                    "last_run_at_ms": run_ms, "last_status": "error", "last_error": "timed out after 120s",
                    "ratchet_ok": true, "metrics": [], "open_violations": [],
                }),
            ),
            (
                "flywheel_health_snapshot:tri-snooze",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "tri-snooze", "kind": "runtime", "gate": "triage",
                    "last_run_at_ms": run_ms, "last_status": "fail", "ratchet_ok": true,
                    "metrics": [],
                    "open_violations": [{"fingerprint": "ts-1", "gate_id": "R2", "severity": "error", "summary": "snoozed", "binding_id": "bind-ts"}],
                }),
            ),
            (
                "bind-ts",
                vec![BINDING_TAG],
                json!({
                    "binding_id": "bind-ts",
                    "source_name": "health:tri-snooze",
                    "triage_state": {"state": "deferred", "deferred_by": "human:owner", "deferred_at": run_ms, "until_ms": now + 3_600_000},
                    "execution_phase": "awaiting_triage",
                    "metadata": {"fingerprints": ["ts-1"]},
                }),
            ),
            (
                "flywheel_health_snapshot:adv-warn",
                vec![HEALTH_SNAPSHOT_TAG],
                json!({
                    "suite_id": "adv-warn", "kind": "static", "gate": "advisory",
                    "last_run_at_ms": run_ms, "last_promoted_rev": 50, "last_status": "warn",
                    "ratchet_ok": true, "metrics": [],
                    "open_violations": [{"fingerprint": "aw-1", "gate_id": "C1", "severity": "warning", "summary": "long fn"}],
                }),
            ),
        ] {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(str::to_string).collect(),
                        body,
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        let tok = "health-m1-3-test-secret";
        let auth = format!("Bearer {tok}");
        let mut cfg = ServerConfig::new(&store_path);
        cfg.port = 0;
        cfg.poll_ms = 50;
        cfg.auth_token = Some(tok.into());
        cfg.config_path = Some(cfg_path);
        let srv = crate::start_server(cfg).await.unwrap();
        let addr = srv.addr();

        let resp = raw_http(
            addr,
            "GET",
            "/api/flywheel/health",
            &[("Authorization", auth.as_str())],
            None,
        )
        .await;
        assert_eq!(resp.status, 200, "{}", resp.body());
        let etag = resp
            .headers
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("etag")
                    .then(|| v.trim().to_string())
            })
            .expect("etag header");
        let body: serde_json::Value = serde_json::from_slice(&resp.bytes).unwrap();
        let by_id = |id: &str| {
            body["suites"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["suite_id"] == id)
                .unwrap()
        };

        assert_eq!(by_id("blk-fail")["display_status"], "blocking_fail");
        assert_eq!(by_id("blk-fail")["ratchet_ok"], false);
        assert_eq!(by_id("blk-fail")["has_ratchet"], true);
        assert_eq!(by_id("blk-fail")["counts"]["over_limit"], 1);

        assert_eq!(by_id("tri-need")["display_status"], "needs_triage");
        assert_eq!(by_id("tri-need")["ratchet_ok"], true);
        assert_eq!(by_id("tri-need")["has_ratchet"], false);
        assert_eq!(by_id("tri-need")["counts"]["unhandled_errors"], 1);

        assert_eq!(by_id("tri-err")["display_status"], "run_error");
        assert_eq!(by_id("tri-err")["ratchet_ok"], true);

        assert_eq!(by_id("tri-snooze")["display_status"], "passing");
        assert_eq!(by_id("tri-snooze")["display_subtext"], "1 snoozed");
        assert_eq!(by_id("tri-snooze")["counts"]["snoozed"], 1);

        assert_eq!(by_id("adv-warn")["display_status"], "advisory");
        assert_eq!(by_id("adv-warn")["ratchet_ok"], true);
        assert_eq!(by_id("adv-warn")["freshness"]["state"], "current");

        // Warm SWR hit with matching If-None-Match returns 304 Not Modified.
        let r304 = raw_http(
            addr,
            "GET",
            "/api/flywheel/health",
            &[
                ("Authorization", auth.as_str()),
                ("If-None-Match", etag.as_str()),
            ],
            None,
        )
        .await;
        assert_eq!(r304.status, 304);

        // `?detail=full` returns 200 with identical M1.3 suite statuses.
        let rfull = raw_http(
            addr,
            "GET",
            "/api/flywheel/health?detail=full",
            &[("Authorization", auth.as_str())],
            None,
        )
        .await;
        assert_eq!(rfull.status, 200);
        let full_body: serde_json::Value = serde_json::from_slice(&rfull.bytes).unwrap();
        assert_eq!(full_body["detail_full"], true);
        assert_eq!(full_body["suites"][0]["display_status"], "blocking_fail");
        assert_eq!(full_body["suites"][1]["display_status"], "needs_triage");
        srv.shutdown().await;
    }
}
