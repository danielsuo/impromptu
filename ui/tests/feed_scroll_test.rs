use crate::common::*;
use impromptu_store::{Caller, CommitOp, Handle};
use impromptu_store::{apply_tags, ApplyTagsReq};
use std::collections::HashSet;

#[tokio::test]
async fn api_feed_cursor_pagination_beyond_global_500_cap() {
    let u = Ui::start_seeded(
        "api_feed_paging.db",
        |s, _| {
            let caller = Caller::new("alice");
            let mut root_65_id = String::new();
            // Seed 65 posts in #feedtest.
            for i in 1..=65 {
                let id = format!("fp-{i:03}");
                let res = s
                    .commit(
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(id.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:alice".into(),
                            body: json!({
                                "text": format!("Feedtest post #{i:02}"),
                                "author": "alice"
                            }),
                        }],
                    )
                    .unwrap();
                let node_id = res.nodes[0].id.clone();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: node_id.clone(),
                        add: vec!["feedtest".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
                if i == 65 {
                    root_65_id = node_id;
                }
            }
            // Seed 60 replies onto post #65.
            for r in 1..=60 {
                let rid = format!("fr-{r:03}");
                s.commit(
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(rid.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:bob".into(),
                            body: json!({
                                "text": format!("Thread reply #{r:02}"),
                                "author": "bob",
                                "reply_to": root_65_id
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "agent:bob".into(),
                            src: rid.clone(),
                            dst: Handle::Node(root_65_id.clone()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            }
            // Push all #feedtest posts outside /api/state's global 500-node slice.
            let ops: Vec<CommitOp> = (1..=520)
                .map(|t| CommitOp::PutNode {
                    id: Some(format!("noise-{t:04}")),
                    tags: vec!["task".into()],
                    owner: "agent:alice".into(),
                    body: json!({"title": format!("Noise task {t}")}),
                })
                .collect();
            s.commit(&[], &ops).unwrap();
        },
        |c| c,
    )
    .await;

    // Startup consolidation upgrades legacy `"post"` nodes (`fp-001`..`fp-065`) in place, bumping
    // their `updated_at`, so commit the 520 newer noise tasks *after* startup via HTTP when
    // verifying the `/api/state` global 500-node cap.
    let ops: Vec<Value> = (521..=1040)
        .map(|t| {
            json!({
                "PutNode": {
                    "id": format!("noise-{t:04}"),
                    "tags": ["task"],
                    "owner": "human:owner",
                    "body": {"title": format!("Noise task {t}")}
                }
            })
        })
        .collect();
    let commit_body = json!({"ops": ops}).to_string();
    u.req("POST", "/api/commit", Some(&commit_body), 200).await;

    // Verify /api/state missed the older #feedtest posts due to the 500-node global cap.
    let state = u.req("GET", "/api/state", None, 200).await;
    let state_feed_count = state["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["id"].as_str().is_some_and(|id| id.starts_with("fp-")))
        .count();
    assert_eq!(
        state_feed_count, 0,
        "expected #feedtest to be pushed out of global 500 cap"
    );

    // Walk /api/feed backwards with limit=25 across all 65 posts.
    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<(i64, String)> = None;
    let mut pages = 0usize;
    loop {
        let path = match cursor {
            Some((ts, ref bid)) => {
                format!("/api/feed?channel=feedtest&limit=25&before_ts={ts}&before_id={bid}")
            }
            None => "/api/feed?channel=feedtest&limit=25".to_string(),
        };
        let page = u.req("GET", &path, None, 200).await;
        assert_eq!(page["ok"], json!(true));
        assert_eq!(page["channel"], json!("main"));
        let posts = page["posts"].as_array().unwrap();
        let page_ids: Vec<String> = posts
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        pages += 1;
        let mut next = page_ids;
        next.extend(collected);
        collected = next;
        let has_more = page["has_more"].as_bool().unwrap();
        if !has_more {
            break;
        }
        let nc = &page["next_cursor"];
        cursor = Some((
            nc["before_ts"].as_i64().unwrap(),
            nc["before_id"].as_str().unwrap().to_string(),
        ));
    }
    assert_eq!(pages, 3);
    assert_eq!(collected.len(), 65);
    let unique: HashSet<&String> = collected.iter().collect();
    assert_eq!(unique.len(), 65);
    assert_eq!(collected.first().unwrap(), "fp-001");
    assert_eq!(collected.last().unwrap(), "fp-065");

    // Tag a post with `feedalias` and merge `feedalias` -> `feedtest` in place.
    u.req(
        "POST",
        "/api/tags/apply",
        Some(r#"{"node_id":"fp-065","add":["feedalias"]}"#),
        200,
    )
    .await;
    u.req(
        "POST",
        "/api/tags/merge",
        Some(r#"{"source_tag":"feedalias","target_tag":"feedtest"}"#),
        200,
    )
    .await;
    // Merged source tag `feedalias` is drained in place while canonical `fp-065` keeps `#feedtest`
    // and the unified `main` channel keeps newest 10.
    let alias_page = u
        .req("GET", "/api/feed?channel=%23feedalias&limit=10", None, 200)
        .await;
    assert_eq!(alias_page["channel"], json!("main"));
    assert_eq!(alias_page["posts"].as_array().unwrap().len(), 10);
    let canon_page = u
        .req("GET", "/api/feed?channel=%23feedtest&limit=10", None, 200)
        .await;
    assert_eq!(canon_page["channel"], json!("main"));
    assert_eq!(canon_page["posts"].as_array().unwrap().len(), 10);
    assert_eq!(canon_page["has_more"], json!(true));
    let fp65_tags: Vec<&str> = canon_page["node_tags"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["node_id"] == "fp-065")
        .filter_map(|e| e["tag"].as_str())
        .collect();
    assert!(fp65_tags.contains(&"feedtest"));
    assert!(!fp65_tags.contains(&"feedalias"));

    // Thread pagination walks all 60 replies on fp-065.
    let mut rep_collected: Vec<String> = Vec::new();
    let mut rep_cursor: Option<(i64, String)> = None;
    let mut rep_pages = 0usize;
    loop {
        let path = match rep_cursor {
            Some((ts, ref bid)) => {
                format!("/api/feed?thread_root_id=fp-065&limit=25&before_ts={ts}&before_id={bid}")
            }
            None => "/api/feed?thread_root_id=fp-065&limit=25".to_string(),
        };
        let page = u.req("GET", &path, None, 200).await;
        let reps = page["replies"].as_array().unwrap();
        let ids: Vec<String> = reps
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        rep_pages += 1;
        let mut next = ids;
        next.extend(rep_collected);
        rep_collected = next;
        if !page["has_more"].as_bool().unwrap() {
            break;
        }
        let nc = &page["next_cursor"];
        rep_cursor = Some((
            nc["before_ts"].as_i64().unwrap(),
            nc["before_id"].as_str().unwrap().to_string(),
        ));
    }
    assert_eq!(rep_pages, 3);
    assert_eq!(rep_collected.len(), 60);
    assert_eq!(rep_collected.first().unwrap(), "fr-001");
    assert_eq!(rep_collected.last().unwrap(), "fr-060");

    // Deep-linking directly to a reply ID resolves to its root thread (`fp-065`).
    let reply_link = u
        .req("GET", "/api/feed?thread_root_id=fr-030&limit=100", None, 200)
        .await;
    assert_eq!(reply_link["thread_root_id"], json!("fp-065"));
    assert_eq!(reply_link["root"]["id"], json!("fp-065"));
    assert_eq!(reply_link["replies"].as_array().unwrap().len(), 60);

    // Missing thread root returns 404.
    u.req("GET", "/api/feed?thread_root_id=missing-node", None, 404)
        .await;
    u.end().await;
}

#[tokio::test]
async fn api_feed_immutable_cursor_survives_edits_between_pages() {
    let u = Ui::start_seeded(
        "api_feed_immutable_cursor.db",
        |s, _| {
            let caller = Caller::new("alice");
            for i in 1..=40 {
                let id = format!("ep-{i:03}");
                s.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["post".into()],
                        owner: "agent:alice".into(),
                        body: json!({
                            "text": format!("Edit test post #{i:02}"),
                            "author": "alice"
                        }),
                    }],
                )
                .unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["editfeed".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            for r in 1..=35 {
                let rid = format!("er-{r:03}");
                s.commit(
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(rid.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:bob".into(),
                            body: json!({
                                "text": format!("Edit test reply #{r:02}"),
                                "author": "bob",
                                "reply_to": "ep-040"
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "agent:bob".into(),
                            src: rid.clone(),
                            dst: Handle::Node("ep-040".into()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            }
        },
        |c| c,
    )
    .await;

    // Fetch channel page 1 (limit=15 -> ep-026..ep-040) and thread page 1 (limit=15 -> er-021..er-035).
    let ch1 = u
        .req("GET", "/api/feed?channel=editfeed&limit=15", None, 200)
        .await;
    assert_eq!(ch1["has_more"], json!(true));
    let mut collected_ch: Vec<String> = ch1["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(collected_ch.len(), 15);
    assert_eq!(collected_ch.first().unwrap(), "ep-026");

    let th1 = u
        .req("GET", "/api/feed?thread_root_id=ep-040&limit=15", None, 200)
        .await;
    assert_eq!(th1["has_more"], json!(true));
    let mut collected_th: Vec<String> = th1["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(collected_th.len(), 15);
    assert_eq!(collected_th.first().unwrap(), "er-021");

    // Edit an older channel post (ep-010), a page-1 post (ep-035), an older reply (er-010),
    // and a page-1 reply (er-030) to advance Node.updated_at between page fetches.
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    for (id, text) in [
        ("ep-010", "Edited old channel post #10"),
        ("ep-035", "Edited page-1 channel post #35"),
        ("er-010", "Edited old thread reply #10"),
        ("er-030", "Edited page-1 thread reply #30"),
    ] {
        let body = json!({ "id": id, "kind": "post", "body": { "text": text, "author": "alice" } })
            .to_string();
        u.req("POST", "/api/node", Some(&body), 200).await;
    }

    // Walk remaining channel pages using page-1 cursor.
    let mut ch_cursor = Some((
        ch1["next_cursor"]["before_ts"].as_i64().unwrap(),
        ch1["next_cursor"]["before_id"]
            .as_str()
            .unwrap()
            .to_string(),
    ));
    while let Some((ts, bid)) = ch_cursor.take() {
        let path = format!("/api/feed?channel=editfeed&limit=15&before_ts={ts}&before_id={bid}");
        let page = u.req("GET", &path, None, 200).await;
        let mut next: Vec<String> = page["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        next.extend(collected_ch);
        collected_ch = next;
        if page["has_more"].as_bool().unwrap() {
            ch_cursor = Some((
                page["next_cursor"]["before_ts"].as_i64().unwrap(),
                page["next_cursor"]["before_id"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            ));
        }
    }
    assert_eq!(collected_ch.len(), 40);
    let ch_set: HashSet<&String> = collected_ch.iter().collect();
    assert_eq!(ch_set.len(), 40);
    assert_eq!(collected_ch.first().unwrap(), "ep-001");
    assert_eq!(collected_ch.last().unwrap(), "ep-040");

    // Walk remaining thread pages using page-1 cursor.
    let mut th_cursor = Some((
        th1["next_cursor"]["before_ts"].as_i64().unwrap(),
        th1["next_cursor"]["before_id"]
            .as_str()
            .unwrap()
            .to_string(),
    ));
    while let Some((ts, bid)) = th_cursor.take() {
        let path =
            format!("/api/feed?thread_root_id=ep-040&limit=15&before_ts={ts}&before_id={bid}");
        let page = u.req("GET", &path, None, 200).await;
        let mut next: Vec<String> = page["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        next.extend(collected_th);
        collected_th = next;
        if page["has_more"].as_bool().unwrap() {
            th_cursor = Some((
                page["next_cursor"]["before_ts"].as_i64().unwrap(),
                page["next_cursor"]["before_id"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            ));
        }
    }
    assert_eq!(collected_th.len(), 35);
    let th_set: HashSet<&String> = collected_th.iter().collect();
    assert_eq!(th_set.len(), 35);
    assert_eq!(collected_th.first().unwrap(), "er-001");
    assert_eq!(collected_th.last().unwrap(), "er-035");
    u.end().await;
}

