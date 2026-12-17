use crate::common::*;
use impromptu_store::Caller;
use impromptu_store::{apply_tags, ApplyTagsReq};

#[tokio::test]
async fn tags_http_endpoints_apply_query_similar_and_merge() {
    let u = Ui::start_cfg("tags_api.db", |c| c).await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"task-a","kind":"task","body":{"title":"Auth Flow","status":"open"}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"task-b","kind":"task","body":{"title":"Auth Bug","status":"open"}}"#),
        201,
    )
    .await;

    apply_tags(
        &u.store,
        &Caller::new("agent1"),
        ApplyTagsReq {
            node_id: "task-a".into(),
            add: vec!["auth-flow".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let applied = u
        .req(
            "POST",
            "/api/tags/apply",
            Some(r#"{"node_id":"task-a","add":["UI","topic:tags"],"source":"human"}"#),
            200,
        )
        .await;
    assert_eq!(applied["tags"], json!(["auth-flow", "topic:tags", "ui"]));

    u.req(
        "POST",
        "/api/tags/apply",
        Some(r#"{"node_id":"task-b","add":["auth","ui"]}"#),
        200,
    )
    .await;

    // Typed `Edge.kind` creation + /api/state exposure (replaces separate `edge_tags` table)
    u.req(
        "POST",
        "/api/edge",
        Some(r#"{"src":"task-a","dst":"node:task-b","kind":"Blocking"}"#),
        201,
    )
    .await;

    let st = u.req("GET", "/api/state", None, 200).await;
    assert!(st["tags"].as_array().unwrap().iter().any(|t| t["name"] == "ui" && t["count"] == 2));
    assert!(st["node_tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|nt| nt["node_id"] == "task-a" && nt["tag"] == "topic:tags"));
    assert!(st["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["src"] == "task-a" && e["dst"] == "node:task-b" && e["kind"] == "blocking"));

    let q_and = u.req("GET", "/api/tags?tags=ui,topic:tags&match=all", None, 200).await;
    assert_eq!(q_and["node_ids"], json!(["task-a"]));

    let q_or = u.req("GET", "/api/tags?tags=auth,topic:tags&match=any", None, 200).await;
    assert_eq!(q_or["node_ids"], json!(["task-a", "task-b"]));

    // Alias merge auth-flow -> auth
    let alias = u
        .req(
            "POST",
            "/api/tags/merge",
            Some(r#"{"source_tag":"auth-flow","target_tag":"auth"}"#),
            200,
        )
        .await;
    assert_eq!(alias["mode"], "tag_rewrite");
    assert_eq!(alias["moved_tags"], 1);

    let sim = u.req("GET", "/api/tags/similar?node_id=task-a&threshold=0.25", None, 200).await;
    assert_eq!(sim["similar_nodes"][0]["node_id"], "task-b");

    // Stale CAS version returns 409 Conflict
    u.req(
        "POST",
        "/api/tags/merge",
        Some(r#"{"source_node_id":"task-b","target_node_id":"task-a","expected_source_version":999,"expected_target_version":1}"#),
        409,
    )
    .await;

    // Valid CAS node merge (node versions bumped by first-class AddTags/RemoveTags commits)
    let vb = u.store.node_get("task-b").unwrap().unwrap().version;
    let va = u.store.node_get("task-a").unwrap().unwrap().version;
    let merged = u
        .req(
            "POST",
            "/api/tags/merge",
            Some(&format!(
                r#"{{"source_node_id":"task-b","target_node_id":"task-a","expected_source_version":{vb},"expected_target_version":{va}}}"#
            )),
            200,
        )
        .await;
    assert_eq!(merged["mode"], "node_merge");
    assert_eq!(merged["changed"], true);

    let src = u.store.node_get("task-b").unwrap().unwrap();
    assert_eq!(src.body["superseded_by"], "task-a");
    u.end().await;
}

#[tokio::test]
async fn post_edge_with_tags_applies_edge_tags_and_validates_before_put() {
    let u = Ui::start_cfg("edge_tags_api.db", |c| c).await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"task-a","kind":"task","body":{"title":"Alpha","status":"open"}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"task-b","kind":"task","body":{"title":"Beta","status":"open"}}"#),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"task-c","kind":"task","body":{"title":"Gamma","status":"open"}}"#),
        201,
    )
    .await;

    // Invalid edge kind must fail with 400 BEFORE creating the edge.
    let bad = u
        .req(
            "POST",
            "/api/edge",
            Some(r#"{"src":"task-a","dst":"node:task-c","kind":"bad!tag"}"#),
            400,
        )
        .await;
    assert!(bad["error"].as_str().is_some(), "{bad}");

    // Valid typed edge kind is normalized and stored on the edge.
    let created = u
        .req(
            "POST",
            "/api/edge",
            Some(r#"{"src":"task-a","dst":"node:task-b","kind":"Depends_On"}"#),
            201,
        )
        .await;
    assert_eq!(created["edge"]["src"], "task-a");
    assert_eq!(created["edge"]["dst"], "node:task-b");
    assert_eq!(created["edge"]["kind"], "depends_on");

    let st = u.req("GET", "/api/state", None, 200).await;
    let edges = st["edges"].as_array().unwrap();
    assert!(
        !edges.iter().any(|e| e["src"] == "task-a" && e["dst"] == "node:task-c"),
        "invalid kind must not create orphan edge: {edges:?}"
    );
    assert!(
        edges
            .iter()
            .any(|e| e["src"] == "task-a" && e["dst"] == "node:task-b" && e["kind"] == "depends_on"),
        "expected typed depends_on edge in /api/state: {edges:?}"
    );
    u.end().await;
}

#[tokio::test]
async fn tags_apply_batch_node_ids_and_human_user_state() {
    let u = Ui::start_cfg("tags_batch.db", |c| c.with_human_user("Alice.Test")).await;

    u.pm("/api/node", r#"{"id":"post-1","kind":"post","body":{"text":"hello"}}"#, 201, "{}").await;
    u.pm("/api/node", r#"{"id":"post-2","kind":"post","body":{"text":"world"}}"#, 201, "{}").await;

    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["human_user"], "alice.test");

    // Batch apply read:$USER across duplicate node_ids (idempotent + deduplicated).
    let applied = u
        .req(
            "POST",
            "/api/tags/apply",
            Some(r#"{"node_ids":["post-1","post-2","post-1"],"add":["read:alice.test"],"source":"alice.test"}"#),
            200,
        )
        .await;
    assert_eq!(applied["ok"], true);
    assert_eq!(applied["updated_nodes"], 2);

    // Re-applying is idempotent.
    let reapplied = u
        .req(
            "POST",
            "/api/tags/apply",
            Some(r#"{"node_ids":["post-1"],"add":["read:alice.test"],"source":"alice.test"}"#),
            200,
        )
        .await;
    assert_eq!(reapplied["ok"], true);
    assert_eq!(reapplied["updated_nodes"], 1);

    let q = u.req("GET", "/api/tags?tags=read:alice.test", None, 200).await;
    assert_eq!(q["node_tags"]["post-1"], json!(["read:alice.test"]));
    assert_eq!(q["node_tags"]["post-2"], json!(["read:alice.test"]));

    // Empty or >200 node_ids must fail with 400.
    u.req("POST", "/api/tags/apply", Some(r#"{"node_ids":[],"add":["read:alice.test"]}"#), 400).await;
    let too_many: Vec<String> = (0..201).map(|i| format!("n-{i}")).collect();
    let payload = json!({ "node_ids": too_many, "add": ["read:alice.test"] }).to_string();
    u.req("POST", "/api/tags/apply", Some(&payload), 400).await;

    u.end().await;
}
