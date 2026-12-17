//! Getting Started / User Onboarding persistence HTTP API (`task-4690`):
//! - `GET /api/onboarding` (returns `{ dismissed, completed_steps, updated_ms }`)
//! - `POST /api/onboarding` (updates dismissed flag, toggles/marks steps, or resets checklist)
//!
//! State is persisted as a backend-agnostic Store node (`kind = "onboarding_state"`,
//! `id = "onboarding_state_default"`) so it behaves identically across all Store backends
//! without schema drift and is excluded from Channel/feed endpoints.

use crate::api::run_json_for_store;
use crate::multistore::extract_store_id_param;
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_store::{epoch_now_ms, CommitOp, Store};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

const KIND_ONBOARDING_STATE: &str = "onboarding_state";
const ONBOARDING_NODE_ID: &str = "onboarding_state_default";
const ALLOWED_STEPS: &[&str] = &["palette", "inspector", "windows", "plugins"];

fn is_allowed_step(step: &str) -> bool {
    ALLOWED_STEPS.contains(&step)
}

fn read_onboarding_state(store: &Store) -> Result<(bool, Vec<String>, i64), ApiErr> {
    let Some(node) = store
        .node_get(ONBOARDING_NODE_ID)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
    else {
        return Ok((false, Vec::new(), 0));
    };
    if node.deleted {
        return Ok((false, Vec::new(), 0));
    }
    let dismissed = node
        .body
        .get("dismissed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut steps = BTreeSet::new();
    if let Some(arr) = node.body.get("completed_steps").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim) {
                if is_allowed_step(s) {
                    steps.insert(s.to_string());
                }
            }
        }
    }
    let updated_ms = node
        .body
        .get("updated_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    Ok((dismissed, steps.into_iter().collect(), updated_ms))
}

pub(crate) async fn handle_get_onboarding(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let (dismissed, completed_steps, updated_ms) = read_onboarding_state(&target.store)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "dismissed": dismissed,
                "completed_steps": completed_steps,
                "total_steps": ALLOWED_STEPS.len(),
                "updated_ms": updated_ms,
            }),
        ))
    })
    .await
}

#[derive(Debug, Deserialize)]
struct OnboardingUpdateReq {
    #[serde(default)]
    dismissed: Option<bool>,
    #[serde(default)]
    completed_steps: Option<Vec<String>>,
    #[serde(default)]
    mark_step: Option<String>,
    #[serde(default)]
    unmark_step: Option<String>,
    #[serde(default)]
    reset: bool,
}

pub(crate) async fn handle_post_onboarding(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let val = parse_req_json(&body, "onboarding update")?;
    let sid = extract_store_id_param(&q, Some(&val))?;
    let req: OnboardingUpdateReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid onboarding JSON: {e}")))?;

    if let Some(ref steps) = req.completed_steps {
        for raw in steps {
            let trimmed = raw.trim();
            if !is_allowed_step(trimmed) {
                return Err(ApiErr::bad(format!("unknown onboarding step '{trimmed}'")));
            }
        }
    }
    if let Some(ref raw) = req.mark_step {
        let trimmed = raw.trim();
        if !is_allowed_step(trimmed) {
            return Err(ApiErr::bad(format!("unknown onboarding step '{trimmed}'")));
        }
    }
    if let Some(ref raw) = req.unmark_step {
        let trimmed = raw.trim();
        if !is_allowed_step(trimmed) {
            return Err(ApiErr::bad(format!("unknown onboarding step '{trimmed}'")));
        }
    }

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let (mut dismissed, cur_steps, _) = if req.reset {
            (false, Vec::new(), 0)
        } else {
            read_onboarding_state(&target.store)?
        };
        let mut steps: BTreeSet<String> = cur_steps.into_iter().collect();

        if let Some(d) = req.dismissed {
            dismissed = d;
        }
        if let Some(explicit) = req.completed_steps {
            steps.clear();
            for s in explicit {
                let t = s.trim();
                if is_allowed_step(t) {
                    steps.insert(t.to_string());
                }
            }
        }
        if let Some(ref s) = req.mark_step {
            steps.insert(s.trim().to_string());
        }
        if let Some(ref s) = req.unmark_step {
            steps.remove(s.trim());
        }

        let completed_vec: Vec<String> = steps.into_iter().collect();
        let now_ms = epoch_now_ms();
        let caller = impromptu_store::human_caller();
        target
            .store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(ONBOARDING_NODE_ID.into()),
                    tags: vec![KIND_ONBOARDING_STATE.into()],
                    owner: caller.principal.clone(),
                    body: json!({
                        "dismissed": dismissed,
                        "completed_steps": completed_vec,
                        "updated_ms": now_ms,
                    }),
                }],
            )
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "dismissed": dismissed,
                "completed_steps": completed_vec,
                "total_steps": ALLOWED_STEPS.len(),
                "updated_ms": now_ms,
            }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_steps_validation() {
        assert!(is_allowed_step("palette"));
        assert!(is_allowed_step("inspector"));
        assert!(is_allowed_step("windows"));
        assert!(is_allowed_step("plugins"));
        assert!(!is_allowed_step("bogus"));
    }
}
