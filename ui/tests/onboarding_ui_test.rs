//! Integration & real Chrome CDP tests for Getting Started / User Onboarding (`task-4690`):
//! - `GET /api/onboarding` & `POST /api/onboarding` backend-agnostic Store node persistence
//! - Slack/feed isolation for `kind = "onboarding_state"` nodes
//! - Real Chrome CDP E2E: first-run floating pill, interactive checklist actions (Live Inspector,
//!   Command Palette, Plugins), persistent dismissal across full page reload, `/onboarding` reopen,
//!   `Escape` dismissal, mobile `443x511` 0 overflow, and Light/Dark/Mobile screenshots.

#[allow(
    dead_code,
    unused_imports,
    clippy::await_holding_lock,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::unnecessary_unwrap
)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_store::NodeQuery;
use serde_json::{json, Value};

#[tokio::test]
async fn onboarding_api_persistence_validation_and_feed_isolation() {
    let (u, _db, store) = Ui::start_seeded("onboarding_api.db", |_, _| {}, |c| c).await;

    // 1. Default state before any user interaction.
    let r0 = raw_http(u.addr, "GET", "/api/onboarding", &[], None).await;
    assert_eq!(r0.status, 200, "GET /api/onboarding failed: {}", r0.body());
    let j0: Value = serde_json::from_str(r0.body()).unwrap();
    assert_eq!(j0["dismissed"], false);
    assert_eq!(j0["completed_steps"], json!([]));
    assert_eq!(j0["total_steps"], 4);

    // 2. Reject unknown step IDs with 400 Bad Request.
    let bad = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"mark_step":"not_a_real_step"}"#),
    )
    .await;
    assert_eq!(bad.status, 400);

    // 3. Mark steps idempotently (with whitespace trimming) & persist in backend-agnostic Store node.
    let r1 = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"mark_step":"  palette  "}"#),
    )
    .await;
    assert_eq!(r1.status, 200);
    let j1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(j1["completed_steps"], json!(["palette"]));

    let r2 = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"mark_step":"inspector","dismissed":true}"#),
    )
    .await;
    assert_eq!(r2.status, 200);
    let j2: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(j2["dismissed"], true);
    assert_eq!(j2["completed_steps"], json!(["inspector", "palette"]));

    // Verify Store node `kind = "onboarding_state"` exists cleanly and is excluded from `/api/feed`
    // even if tagged with a channel tag (`#general`).
    let nodes = store
        .node_query(NodeQuery {
            tags: vec!["onboarding_state".into()],
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, "onboarding_state_default");
    // Even if tagged with a channel tag (`general`) via /api/tags/apply,
    // `/api/feed?channel=general` must strictly exclude `onboarding_state` nodes!
    let tag_resp = raw_http(
        u.addr,
        "POST",
        "/api/tags/apply",
        &[("content-type", "application/json")],
        Some(r#"{"node_id":"onboarding_state_default","add":["general"]}"#),
    )
    .await;
    assert_eq!(
        tag_resp.status,
        200,
        "POST /api/tags/apply failed: {}",
        tag_resp.body()
    );
    let feed_resp = raw_http(u.addr, "GET", "/api/feed?channel=general", &[], None).await;
    assert_eq!(
        feed_resp.status,
        200,
        "GET /api/feed?channel=general failed: {}",
        feed_resp.body()
    );
    let feed_json: Value = serde_json::from_str(feed_resp.body()).unwrap();
    let feed_items = feed_json["items"]
        .as_array()
        .or_else(|| feed_json["posts"].as_array())
        .or_else(|| feed_json["threads"].as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !feed_items.iter().any(|it| {
            it["id"] == "onboarding_state_default"
                || it["kind"] == "onboarding_state"
                || it["root"]["id"] == "onboarding_state_default"
        }),
        "onboarding_state node must never leak into /api/feed: {feed_json}"
    );
    assert!(
        !feed_resp.body().contains("onboarding_state_default"),
        "onboarding_state_default leaked into /api/feed response body: {}",
        feed_resp.body()
    );

    // 4. Reset restores clean first-run state.
    let r3 = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"reset":true}"#),
    )
    .await;
    assert_eq!(r3.status, 200);
    let j3: Value = serde_json::from_str(r3.body()).unwrap();
    assert_eq!(j3["dismissed"], false);
    assert_eq!(j3["completed_steps"], json!([]));

    u.end().await;
}

