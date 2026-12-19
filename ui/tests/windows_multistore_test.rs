use crate::common::*;
use impromptu_store::{Caller, CommitOp, Handle};
use impromptu_store::{apply_tags, ApplyTagsReq};
use impromptu_ui::ServerConfig;

#[tokio::test]
async fn multistore_federated_state_and_write_routing() {
    let dir = tempfile::tempdir().unwrap();
    let db1 = dir.path().join("primary.db");
    let db2 = dir.path().join("secondary.db");

    let s1 = impromptu_store::open_store_path(&db1).unwrap();
    let s2 = impromptu_store::open_store_path(&db2).unwrap();

    let caller = Caller::new("tester");
    s1.commit(
        &[],
        &[CommitOp::PutNode {
            id: Some("task-p1".into()),
            tags: vec!["task".into()],
            owner: "tester".into(),
            body: json!({ "title": "Primary Task" }),
        }],
    )
    .unwrap();
    s2.commit(
        &[],
        &[CommitOp::PutNode {
            id: Some("task-s1".into()),
            tags: vec!["task".into()],
            owner: "tester".into(),
            body: json!({ "title": "Secondary Task" }),
        }],
    )
    .unwrap();
    s1.edge_put(&caller, "task-p1", &Handle::Role("lead".into())).unwrap();
    s2.edge_put(&caller, "task-s1", &Handle::Role("worker".into())).unwrap();
    apply_tags(
        &s1,
        &caller,
        ApplyTagsReq {
            node_id: "task-p1".into(),
            add: vec!["scope:primary".into()],
            ..Default::default()
        },
    )
    .unwrap();
    apply_tags(
        &s2,
        &caller,
        ApplyTagsReq {
            node_id: "task-s1".into(),
            add: vec!["scope:secondary".into()],
            ..Default::default()
        },
    )
    .unwrap();
    upsert_agent(&s1, "lead", "lead", Some("task-p1"), None, None);
    upsert_agent(&s2, "worker2", "worker", Some("task-s1"), None, None);

    let mut cfg = ServerConfig::new(&db1).with_store("secondary", &db2);
    cfg.port = 0;
    cfg.poll_ms = 15;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, db1, s1, srv);

    let stores_res = u.req("GET", "/api/stores", None, 200).await;
    assert_eq!(stores_res["active_store_id"], "default");
    assert_eq!(stores_res["mounted_stores"].as_array().unwrap().len(), 2);

    // Default /api/state preserves active_store scoping, tagged with store_id.
    let single = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(single["active_store_id"], "default");
    let single_nodes = single["nodes"].as_array().unwrap();
    assert!(single_nodes.iter().any(|n| n["id"] == "task-p1" && n["store_id"] == "default"));
    assert!(!single_nodes.iter().any(|n| n["id"] == "task-s1"));

    // Federated /api/state?stores=all merges across mounted stores.
    {
        let fed = u.req("GET", "/api/state?stores=all", None, 200).await;
        let nodes = fed["nodes"].as_array().unwrap();
        assert!(nodes.iter().any(|n| n["id"] == "task-p1" && n["store_id"] == "default"));
        assert!(nodes.iter().any(|n| n["id"] == "task-s1" && n["store_id"] == "secondary"));
        let edges = fed["edges"].as_array().unwrap();
        assert!(edges.iter().any(|e| e["src"] == "task-p1" && e["store_id"] == "default"));
        assert!(edges.iter().any(|e| e["src"] == "task-s1" && e["store_id"] == "secondary"));
        let tags = fed["tags"].as_array().unwrap();
        assert!(tags.iter().any(|t| t["name"] == "scope:primary" && t["store_id"] == "default"));
        assert!(tags
            .iter()
            .any(|t| t["name"] == "scope:secondary" && t["store_id"] == "secondary"));
        let ntags = fed["node_tags"].as_array().unwrap();
        assert!(ntags.iter().any(|t| t["node_id"] == "task-p1" && t["store_id"] == "default"));
        assert!(ntags.iter().any(|t| t["node_id"] == "task-s1" && t["store_id"] == "secondary"));
        let agents = fed["agents"].as_array().unwrap();
        assert!(agents.iter().any(|a| a["id"] == "lead" && a["store_id"] == "default"));
        assert!(agents.iter().any(|a| a["id"] == "worker2" && a["store_id"] == "secondary"));
    }

    // Comma-separated store filter and invalid filter validation.
    let only_sec = u.req("GET", "/api/state?stores=secondary", None, 200).await;
    assert!(only_sec["nodes"].as_array().unwrap().iter().all(|n| n["store_id"] == "secondary"));
    u.req("GET", "/api/state?stores=missing_store", None, 400).await;

    // Write routing via store_id: POST /api/node -> secondary only.
    let created = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"id":"task-s2","store_id":"secondary","kind":"task","body":{"title":"Routed Task"}}"#),
            201,
        )
        .await;
    assert_eq!(created["store_id"], "secondary");
    assert!(u.store.node_get("task-s2").unwrap().is_none());
    assert!(s2.node_get("task-s2").unwrap().is_some());

    // Tag apply + query + merge routed to secondary store.
    let tagged = u
        .req(
            "POST",
            "/api/tags/apply",
            Some(r#"{"store_id":"secondary","node_id":"task-s2","add":["ops:urgent"]}"#),
            200,
        )
        .await;
    assert_eq!(tagged["store_id"], "secondary");
    let q_tags = u.req("GET", "/api/tags?store_id=secondary&node_id=task-s2", None, 200).await;
    assert_eq!(q_tags["store_id"], "secondary");
    assert!(q_tags["tags"].as_array().unwrap().iter().any(|t| t["name"] == "ops:urgent"));
    assert_eq!(q_tags["node_ids"], json!(["task-s2"]));

    // Edge & node delete routed to secondary store.
    let ep = u
        .req(
            "POST",
            "/api/edge",
            Some(r#"{"store_id":"secondary","src":"task-s2","dst":"agent:worker2"}"#),
            201,
        )
        .await;
    assert_eq!(ep["store_id"], "secondary");
    let ed = u
        .req(
            "DELETE",
            "/api/edge",
            Some(r#"{"store_id":"secondary","src":"task-s2","dst":"agent:worker2"}"#),
            200,
        )
        .await;
    assert_eq!(ed["removed"], true);
    let del = u.req("DELETE", "/api/nodes/task-s2?store_id=secondary", None, 200).await;
    assert_eq!(del["deleted"], true);
    assert_eq!(del["store_id"], "secondary");

    // Unknown store_id on mutation returns 404.
    u.req("POST", "/api/node", Some(r#"{"store_id":"missing","body":{"title":"Nope"}}"#), 404)
        .await;

    u.end().await;
}

#[tokio::test]
async fn multistore_sse_forwards_events_tagged_with_store_id() {
    let dir = tempfile::tempdir().unwrap();
    let db1 = dir.path().join("primary.db");
    let db2 = dir.path().join("secondary.db");
    let s1 = impromptu_store::open_store_path(&db1).unwrap();
    let _s2 = impromptu_store::open_store_path(&db2).unwrap();

    let mut cfg = ServerConfig::new(&db1).with_store("secondary", &db2);
    cfg.port = 0;
    cfg.poll_ms = 15;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, db1, s1, srv);

    let mut sse = SseConn::connect(u.addr, "/api/events?stores=all").await.unwrap();
    let ready_buf = sse
        .until(
            2,
            |b| b.split_once("event: ready").is_some_and(|(_, rest)| rest.contains("\n\n")),
            "ready",
        )
        .await;
    assert!(ready_buf.contains("\"active_store_id\":\"default\""));
    assert!(ready_buf.contains("\"store_id\":\"secondary\""));

    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"sse-sec-1","store_id":"secondary","body":{"title":"Secondary SSE"}}"#),
        201,
    )
    .await;
    u.req("POST", "/api/node", Some(r#"{"id":"sse-pri-1","body":{"title":"Primary SSE"}}"#), 201)
        .await;

    let stream = sse
        .until(3, |b| b.contains("sse-sec-1") && b.contains("sse-pri-1"), "multistore sse events")
        .await;
    assert!(stream.contains("\"store_id\":\"secondary\""));
    assert!(stream.contains("\"store_id\":\"default\""));

    u.end().await;
}

