//! HTTP integration tests for typed message reaction endpoints, feed/thread batch hydration,
//! lazy `StoreRead` table fallback, and `/api/commit` reaction validation.

#[allow(dead_code, unused_imports)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_store::{human_caller, CommitOp};
use impromptu_swarm::{
    reaction_row_pk, replace_provider_reaction_catalog, reply_in_store, ReactionCatalogEntry,
    ReplyReq,
};
use serde_json::{json, Value};

#[tokio::test]
async fn reactions_http_api_catalog_feed_hydration_and_commit_guards() {
    let (u, _db, store) = Ui::start_seeded("reactions_api.db", |_, _| {}, |c| c).await;

    // Seed a root post and a thread reply.
    store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("post_rx_1".into()),
                tags: vec!["post".into(), "message".into()],
                owner: "human:owner".into(),
                body: json!({
                    "author": "human:owner",
                    "channel": "general",
                    "text": "Ship reactions!"
                }),
            }],
        )
        .unwrap();
    let reply = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec!["node:post_rx_1".into()],
            body: "Looks great".into(),
            thread_id: Some("post_rx_1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Fresh store: catalog returns 6 default Unicode quick reactions; lazy read returns [].
    let cat = raw_http(u.addr, "GET", "/api/reactions/catalog", &[], None).await;
    assert_eq!(cat.status, 200, "{}", cat.body());
    let cat_json: Value = serde_json::from_str(cat.body()).unwrap();
    assert_eq!(cat_json["quick_provider"], "unicode");
    assert_eq!(cat_json["quick"].as_array().unwrap().len(), 6);

    let lazy_read = raw_http(
        u.addr,
        "POST",
        "/api/read",
        &[("content-type", "application/json")],
        Some(r#"{"TableQuery":{"table":"message_reactions","query":{}}}"#),
    )
    .await;
    assert_eq!(lazy_read.status, 200, "{}", lazy_read.body());

    // 2. GET reactions on existing (empty) and missing nodes.
    let get0 = raw_http(u.addr, "GET", "/api/nodes/post_rx_1/reactions", &[], None).await;
    assert_eq!(get0.status, 200, "{}", get0.body());
    let get0_json: Value = serde_json::from_str(get0.body()).unwrap();
    assert_eq!(get0_json["reactions"], json!([]));
    let viewer = get0_json["viewer"].as_str().unwrap().to_string();

    let missing = raw_http(u.addr, "GET", "/api/nodes/does_not_exist/reactions", &[], None).await;
    assert_eq!(missing.status, 404);

    // 3. Validation & untrusted provenance guards.
    let bad_emoji = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_rx_1/reactions",
        &[("content-type", "application/json")],
        Some(r#"{"reaction":"not-an-emoji"}"#),
    )
    .await;
    assert_eq!(bad_emoji.status, 400, "{}", bad_emoji.body());

    let bad_xss = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_rx_1/reactions",
        &[("content-type", "application/json")],
        Some(r#"{"reaction":"custom:acme:x","image_url":"javascript:alert(1)"}"#),
    )
    .await;
    assert_eq!(bad_xss.status, 400, "{}", bad_xss.body());

    let untrusted = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_rx_1/reactions",
        &[("content-type", "application/json"), ("x-impromptu-provenance", "untrusted_data")],
        Some(r#"{"reaction":"👍"}"#),
    )
    .await;
    assert_eq!(untrusted.status, 403, "{}", untrusted.body());

    let missing_post = raw_http(
        u.addr,
        "POST",
        "/api/nodes/does_not_exist/reactions",
        &[("content-type", "application/json")],
        Some(r#"{"reaction":"👍"}"#),
    )
    .await;
    assert_eq!(missing_post.status, 404, "{}", missing_post.body());

    // 4. Idempotent add by human + reaction by agent -> count 2.
    let add1 = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_rx_1/reactions",
        &[("content-type", "application/json")],
        Some(r#"{"reaction":"👍","action":"add"}"#),
    )
    .await;
    assert_eq!(add1.status, 200, "{}", add1.body());
    let add1_j: Value = serde_json::from_str(add1.body()).unwrap();
    assert_eq!(add1_j["changed"], true);
    assert_eq!(add1_j["reactions"][0]["count"], 1);

    let add_dup = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_rx_1/reactions",
        &[("content-type", "application/json")],
        Some(r#"{"reaction":"👍","action":"add"}"#),
    )
    .await;
    assert_eq!(add_dup.status, 200, "{}", add_dup.body());
    let add_dup_j: Value = serde_json::from_str(add_dup.body()).unwrap();
    assert_eq!(add_dup_j["changed"], false);
    assert_eq!(add_dup_j["reactions"][0]["count"], 1);

    let agent_add = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_rx_1/reactions",
        &[("content-type", "application/json"), ("x-impromptu-principal", "agent:worker1")],
        Some(r#"{"reaction":"👍"}"#),
    )
    .await;
    assert_eq!(agent_add.status, 200, "{}", agent_add.body());
    let agent_j: Value = serde_json::from_str(agent_add.body()).unwrap();
    assert_eq!(agent_j["reactions"][0]["count"], 2);

    // 5. `/api/commit` TablePut (matching `ui/core/transports/store.ts` `encOp` wire shape) + spoof guard.
    let reply_id = reply.message.id;
    let ok_pk = reaction_row_pk(&reply_id, &viewer, "🎉");
    let commit_body = json!({
        "client_op_id": "rx-test-1",
        "ops": [{
            "TablePut": {
                "table": "message_reactions",
                "pk": { "Text": ok_pk },
                "values": {
                    "id": { "Text": ok_pk },
                    "message_id": { "Text": reply_id },
                    "actor": { "Text": viewer },
                    "reaction_key": { "Text": "🎉" },
                    "label": { "Text": "" },
                    "image_url": { "Text": "" },
                    "source": { "Text": "local" },
                    "external_id": { "Text": "" },
                    "created_at": { "Int": 1_700_000_000_000_i64 }
                },
                "silent": false
            }
        }]
    });
    let c_ok = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("content-type", "application/json")],
        Some(&commit_body.to_string()),
    )
    .await;
    assert_eq!(c_ok.status, 200, "{}", c_ok.body());

    let spoof_pk = reaction_row_pk(&reply_id, "agent:worker1", "🎉");
    let spoof_body = json!({
        "client_op_id": "rx-spoof-1",
        "ops": [{
            "TablePut": {
                "table": "message_reactions",
                "pk": { "Text": spoof_pk },
                "values": {
                    "message_id": { "Text": reply_id },
                    "actor": { "Text": "agent:worker1" },
                    "reaction_key": { "Text": "🎉" }
                }
            }
        }]
    });
    let c_spoof = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("content-type", "application/json")],
        Some(&spoof_body.to_string()),
    )
    .await;
    assert_eq!(c_spoof.status, 403, "{}", c_spoof.body());

    // 6. `/api/feed` hydrates reactions on both channel feed and thread feed with `viewer_reacted`.
    let feed = raw_http(u.addr, "GET", "/api/feed?channel=general", &[], None).await;
    assert_eq!(feed.status, 200, "{}", feed.body());
    let feed_j: Value = serde_json::from_str(feed.body()).unwrap();
    assert_eq!(feed_j["reactions"]["post_rx_1"][0]["count"], 2);
    assert_eq!(feed_j["reactions"]["post_rx_1"][0]["viewer_reacted"], true);

    let tfeed = raw_http(u.addr, "GET", "/api/feed?thread_root_id=post_rx_1", &[], None).await;
    assert_eq!(tfeed.status, 200, "{}", tfeed.body());
    let tfeed_j: Value = serde_json::from_str(tfeed.body()).unwrap();
    assert_eq!(tfeed_j["reactions"][&reply_id][0]["key"], "🎉");
    assert_eq!(tfeed_j["reactions"][&reply_id][0]["viewer_reacted"], true);

    // 7. DELETE removes only the caller's reaction, leaving agent:worker1 intact.
    let del = raw_http(
        u.addr,
        "DELETE",
        "/api/nodes/post_rx_1/reactions",
        &[("content-type", "application/json")],
        Some(r#"{"reaction":"👍"}"#),
    )
    .await;
    assert_eq!(del.status, 200, "{}", del.body());
    let del_j: Value = serde_json::from_str(del.body()).unwrap();
    assert_eq!(del_j["reacted"], false);
    assert_eq!(del_j["reactions"][0]["count"], 1);
    assert_eq!(del_j["reactions"][0]["viewer_reacted"], false);

    // 8. Plugin-contributed catalog surfaces via GET /api/reactions/catalog.
    replace_provider_reaction_catalog(
        &store,
        &human_caller(),
        "acme",
        &[ReactionCatalogEntry {
            reaction_key: "custom:acme:lgtm".into(),
            shortcode: ":lgtm:".into(),
            label: "LGTM".into(),
            category: "custom".into(),
            image_url: "/api/blobs/lgtm-1".into(),
            quick_rank: Some(0),
            ..Default::default()
        }],
    )
    .unwrap();
    let cat2 = raw_http(u.addr, "GET", "/api/reactions/catalog", &[], None).await;
    assert_eq!(cat2.status, 200);
    let cat2_j: Value = serde_json::from_str(cat2.body()).unwrap();
    assert_eq!(cat2_j["quick_provider"], "acme");
    assert_eq!(cat2_j["quick"][0], "custom:acme:lgtm");
}

#[tokio::test]
async fn m0_2_multi_user_reactions_reject_default_owner_and_key_by_canonical_principal() {
    use impromptu_store::{Caller, NodeQuery, StoreRead, StoreReadResult, TableQuery, DEFAULT_HUMAN_PRINCIPAL};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("mu_reactions.toml");
    std::fs::write(
        &cfg_path,
        r#"[plugins.rbac]
enabled = true

[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:alice"]

[plugins.rbac.tenancy.members]
"human:bob" = "member"
"#,
    )
    .unwrap();

    let cfg_p = cfg_path.clone();
    let (u, _db, store) = Ui::start_seeded(
        "reactions_mu.db",
        |s, _| {
            let alice = Caller::human("alice").unwrap();
            s.commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("post_mu_rx".into()),
                    tags: vec!["post".into(), "message".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "author": "human:alice",
                        "channel": "general",
                        "text": "Multi-user reactions!"
                    }),
                }],
            )
            .unwrap();
        },
        move |mut c| {
            c.config_path = Some(cfg_p.clone());
            c
        },
    )
    .await;

    // 1. Omitted header, bare "human", and "human:owner" fail closed with 403 on MultiUser.
    for hdrs in [
        vec![("content-type", "application/json")],
        vec![("content-type", "application/json"), ("x-impromptu-principal", "human")],
        vec![
            ("content-type", "application/json"),
            ("x-impromptu-principal", DEFAULT_HUMAN_PRINCIPAL),
        ],
    ] {
        let r = raw_http(
            u.addr,
            "POST",
            "/api/nodes/post_mu_rx/reactions",
            &hdrs,
            Some(r#"{"reaction":"👍"}"#),
        )
        .await;
        assert_eq!(r.status, 403, "expected 403 for {hdrs:?}, got {}: {}", r.status, r.body());
    }

    // 2. Canonical human:alice and human:bob add & toggle reactions keyed strictly to themselves.
    let r_alice = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_mu_rx/reactions",
        &[("content-type", "application/json"), ("x-impromptu-principal", "human:alice")],
        Some(r#"{"reaction":"👍"}"#),
    )
    .await;
    assert_eq!(r_alice.status, 200, "{}", r_alice.body());
    let j_alice: Value = serde_json::from_str(r_alice.body()).unwrap();
    assert_eq!(j_alice["actor"], "human:alice");

    let r_bob = raw_http(
        u.addr,
        "POST",
        "/api/nodes/post_mu_rx/reactions",
        &[("content-type", "application/json"), ("x-impromptu-principal", "human:bob")],
        Some(r#"{"reaction":"👍"}"#),
    )
    .await;
    assert_eq!(r_bob.status, 200, "{}", r_bob.body());
    let j_bob: Value = serde_json::from_str(r_bob.body()).unwrap();
    assert_eq!(j_bob["actor"], "human:bob");
    assert_eq!(j_bob["reactions"][0]["count"], 2);

    // 3. Zero human:owner rows in message_reactions and zero human:owner nodes/events.
    if let Ok(StoreReadResult::TableRows(rows)) = store.read(StoreRead::TableQuery {
        table: "message_reactions".into(),
        query: TableQuery::new(),
    }) {
        assert_eq!(rows.len(), 2);
        for row in &rows {
            let s = format!("{row:?}");
            assert!(!s.contains(DEFAULT_HUMAN_PRINCIPAL), "found human:owner row: {s}");
        }
    }
    for n in store.node_query(NodeQuery::default()).unwrap() {
        assert_ne!(n.owner, DEFAULT_HUMAN_PRINCIPAL, "unexpected human:owner node: {n:?}");
    }
    u.end().await;
}
