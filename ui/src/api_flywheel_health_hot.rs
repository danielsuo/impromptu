//! Latency-critical Project Health Scorecard HTTP API
//! (`GET /api/flywheel/health`, `POST /api/flywheel/health/run`).
//!
//! Enforced by `verifiers/doctor.sh` (`*_hot.rs`): serves cached, slimmed,
//! pre-encoded snapshots from [`crate::flywheel_index`] with zero subprocesses,
//! zero blocking filesystem/network I/O, and zero unbounded Store scans.
//! `POST /api/flywheel/health/run` delegates to the `flywheel` plugin RPC and
//! invalidates the cached scorecard for immediate read-your-writes consistency.

use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::flywheel_index::{
    invalidate_flywheel_health, lookup_health_swr, refresh_health_snapshot_bounded,
    spawn_flywheel_bg_refresh,
};
use crate::flywheel_rpc::invalidate_triage_cache;
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{blocking, build_json_etag_response, json_ok, parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use impromptu_store::{epoch_now_ms, is_human_principal};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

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
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let store_id = extract_health_store_id(&q, None, None)?;
    let mounted = resolve_target_store(&s, store_id.as_deref())?;
    let detail_full = q
        .get("detail")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("full"));

    let (payload, needs_refresh) =
        if let Some(hit) = lookup_health_swr(&mounted.store_path, detail_full) {
            hit
        } else {
            let cfg_path = s.cfg.config_path.clone();
            let store_b = mounted.store.clone();
            let path_b = mounted.store_path.clone();
            let fresh = blocking(move || {
                refresh_health_snapshot_bounded(
                    cfg_path.as_deref(),
                    &store_b,
                    &path_b,
                    epoch_now_ms(),
                    detail_full,
                )
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
            })
            .await?;
            (fresh, false)
        };

    if needs_refresh {
        spawn_flywheel_bg_refresh(&s.cfg, &mounted.store, &mounted.store_path);
    }

    Ok(build_json_etag_response(
        &method,
        &headers,
        payload.raw,
        payload.gzip,
    ))
}

pub(crate) async fn handle_post_flywheel_health_run(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiErr> {
    if is_http_untrusted(&headers) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "untrusted caller cannot trigger flywheel health runs".to_string(),
        ));
    }
    let caller = resolve_http_caller(&headers)?;
    if !is_human_principal(&caller.principal) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            format!(
                "principal '{}' is not permitted to trigger flywheel health runs",
                caller.principal
            ),
        ));
    }
    let req: HealthRunHttpReq = if body.is_empty() {
        HealthRunHttpReq::default()
    } else {
        let raw = parse_req_json(&body, "flywheel health run")?;
        serde_json::from_value(raw)
            .map_err(|e| ApiErr::bad(format!("invalid flywheel health run request: {e}")))?
    };
    let store_id = extract_health_store_id(&q, req.store_id.as_deref(), req.store.as_deref())?;
    let mounted = resolve_target_store(&s, store_id.as_deref())?;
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
    invalidate_triage_cache(&mounted.store_path);
    spawn_flywheel_bg_refresh(&s.cfg, &mounted.store, &mounted.store_path);
    Ok(json_ok(StatusCode::OK, out))
}

#[cfg(test)]
mod tests {
    use crate::flywheel_index::{
        build_health_scorecard_json, BINDING_TAG, HEALTH_SNAPSHOT_TAG,
        MAX_HEALTH_HISTORY_POINTS, MAX_HEALTH_VIOLATIONS_PREVIEW,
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
            out["suites"][0]["open_violations"].as_array().unwrap().len(),
            MAX_HEALTH_VIOLATIONS_PREVIEW
        );
        let slim_hist = out["suites"][0]["history"].as_array().unwrap();
        assert_eq!(slim_hist.len(), MAX_HEALTH_HISTORY_POINTS);
        assert_eq!(slim_hist.last().unwrap()["ts_ms"], t0 + 29);
        assert_eq!(out["suites"][1]["suite_id"], "pending-suite");
        assert_eq!(out["suites"][1]["last_status"], "pending");
        assert_eq!(out["suites"][1]["open_triage_count"], 1);

        let full = build_health_scorecard_json(Some(&cfg_path), &store, t0 + 1000, true).unwrap();
        assert_eq!(full["suites"][0]["open_violations"].as_array().unwrap().len(), 40);
        assert_eq!(full["suites"][0]["history"].as_array().unwrap().len(), 30);
    }
}
