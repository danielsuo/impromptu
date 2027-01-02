//! Behavioral tests for Store-backed message reactions, validation/XSS safety,
//! pluggable `reaction_catalog`, external reconciliation, and `store_react` tool parity.

use impromptu_core::{Context, Event, Input, Plugin};
use impromptu_store::{
    human_caller, in_memory_store, Caller, CommitError, CommitOp, NodePutReq, SqlVal, Store,
    StoreRouter, EVENT_STORE_COMMIT_BEFORE,
};
use impromptu_swarm::{
    apply_reaction, apply_reaction_as_actor, catalog_row_pk, ensure_reaction_tables,
    is_valid_unicode_emoji, list_reaction_catalog, parse_reaction_row_pk, reaction_row_pk,
    reactions_for_messages, reconcile_external_message_reactions, register_swarm_domain_tools,
    replace_provider_reaction_catalog, sanitize_reaction_image_url, swarm_protected_writes_rules,
    validate_and_normalize_reaction_commit_ops, validate_reaction_key, ExternalReactionInput,
    MessageReaction, ReactReq, ReactionAction, ReactionCatalogEntry, ReactionCatalogRow,
    ReactionKind, Swarm, DEFAULT_CATALOG_PROVIDER, DEFAULT_QUICK_REACTIONS,
    REACTION_KIND_CUSTOM, REACTION_SOURCE_LOCAL, SWARM_NAME, TABLE_MESSAGE_REACTIONS,
    TABLE_REACTION_CATALOG,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

fn seed_message(store: &Store, id: &str, text: &str) {
    store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["message".into()],
                body: json!({ "author": "human:owner", "text": text }),
                expected_version: Some(0),
            },
        )
        .expect("seed message");
}

#[test]
fn pk_roundtrip_and_collision_resistance() {
    let cases = [
        ("msg-1", "human:owner", "👍"),
        ("post:a:b", "agent:worker:1", "🧑‍💻"),
        ("m", "human:alice", "custom:acme:ship_it"),
        ("msg-utf8-é", "human:bob", "🇺🇸"),
    ];
    for (m, a, k) in cases {
        let pk = reaction_row_pk(m, a, k);
        assert_eq!(parse_reaction_row_pk(&pk), Some((m.into(), a.into(), k.into())));
    }
    // Length-prefixed encoding prevents delimiter collision.
    assert_ne!(reaction_row_pk("a:b", "c", "👍"), reaction_row_pk("a", "b:c", "👍"));
    assert_eq!(parse_reaction_row_pk("rx:0::1:a:f09f918d"), None);
    assert_eq!(parse_reaction_row_pk("rx:1:a:1:b:ZZZZ"), None);
    assert_eq!(parse_reaction_row_pk("not-a-pk"), None);
}

#[test]
fn emoji_and_custom_key_validation_and_url_sanitization() {
    for ok in [
        "👍",
        "👍🏽",
        "❤️",
        "❤️\u{200D}🔥",
        "🧑\u{200D}💻",
        "🧑🏾\u{200D}💻",
        "🏳️\u{200D}🌈",
        "1\u{FE0F}\u{20E3}",
        "#\u{20E3}",
        "🇺🇸",
        "🇯🇵",
        "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
    ] {
        assert!(is_valid_unicode_emoji(ok), "expected valid emoji: {ok:?}");
        assert_eq!(validate_reaction_key(ok).unwrap().1, ReactionKind::Unicode);
    }

    for bad in [
        "",
        "   ",
        "hello",
        "👍👍",
        "👍 a",
        "👍\n",
        "\u{0000}",
        "\u{1F3FD}",
        "🇺",
        "🇺🇸🇬🇧",
        "🧑\u{200D}",
        "\u{200D}💻",
        "1",
        "custom:",
        "custom:BadProv:id",
        "custom:acme:",
        "custom:acme:..",
        "custom:acme:a/b",
        "custom:acme:a:b",
    ] {
        assert!(validate_reaction_key(bad).is_err(), "expected invalid key: {bad:?}");
    }
    let oversized = format!("custom:acme:{}", "a".repeat(200));
    assert!(validate_reaction_key(&oversized).is_err());
    assert_eq!(
        validate_reaction_key("custom:acme-1:party_blob.v2").unwrap(),
        ("custom:acme-1:party_blob.v2".into(), ReactionKind::Custom)
    );

    for ok_url in [
        "",
        "https://cdn.example.com/emoji/ship.png",
        "https://cdn.example.com:8443/e.webp?v=1",
        "/api/blobs/blob-123",
        "/plugin-assets/acme/abc/ship.gif",
        "data:image/png;base64,iVBORw0KGgo=",
    ] {
        assert!(sanitize_reaction_image_url(ok_url).is_ok(), "expected safe URL: {ok_url}");
    }
    for bad_url in [
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "http://cdn.example.com/a.png",
        "blob:https://example.com/123",
        "data:text/html;base64,PHNjcmlwdD4=",
        "data:image/svg+xml;base64,PHN2Zz4=",
        "data:image/png;base64,not base64!",
        "//evil.example.com/a.png",
        "/api/blobs/../secret",
        "/api/blobs/%2e%2e/secret",
        "/etc/passwd",
        "https://user:pass@evil.example.com/a.png",
        "https://localhost/a.png",
        "https://cdn.example.com/a\\b.png",
        "https://cdn.example.com/a b.png",
        "https://cdn.example.com/a\nb.png",
    ] {
        assert!(sanitize_reaction_image_url(bad_url).is_err(), "expected rejected URL: {bad_url}");
    }
}

#[test]
fn idempotent_add_remove_toggle_ordering_and_batch_hydration() {
    let store = in_memory_store();
    seed_message(&store, "m1", "hello");
    seed_message(&store, "m2", "world");

    // Batch query before `message_reactions` table exists returns empty cleanly.
    let empty = reactions_for_messages(&store, &["m1".into(), "m2".into()], Some("human:owner"))
        .unwrap();
    assert!(empty.is_empty());

    let human = human_caller();
    let agent = Caller::new("agent:worker1");

    // Missing message rejected.
    let err = apply_reaction(
        &store,
        &human,
        ReactReq { message_id: "missing".into(), reaction: "👍".into(), ..Default::default() },
    )
    .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)));

    // 1st actor adds 👍 (idempotent on repeat Add).
    let r1 = apply_reaction(
        &store,
        &human,
        ReactReq {
            message_id: "m1".into(),
            reaction: "👍".into(),
            action: Some(ReactionAction::Add),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r1.reacted && r1.changed);
    assert_eq!(r1.reactions.len(), 1);
    assert_eq!(r1.reactions[0].count, 1);
    assert!(r1.reactions[0].viewer_reacted);

    let r1_dup = apply_reaction(
        &store,
        &human,
        ReactReq {
            message_id: "m1".into(),
            reaction: "👍".into(),
            action: Some(ReactionAction::Add),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r1_dup.reacted && !r1_dup.changed);
    assert_eq!(r1_dup.reactions[0].count, 1);

    // 2nd distinct actor (agent) adds 👍 -> count == 2, and adds 🚀 to m1 and m2.
    std::thread::sleep(std::time::Duration::from_millis(2));
    let r2 = apply_reaction(
        &store,
        &agent,
        ReactReq { message_id: "m1".into(), reaction: "👍".into(), ..Default::default() },
    )
    .unwrap();
    assert!(r2.reacted && r2.changed);
    assert_eq!(r2.reactions[0].count, 2);
    assert_eq!(r2.reactions[0].actors, vec!["human:owner", "agent:worker1"]);

    std::thread::sleep(std::time::Duration::from_millis(2));
    apply_reaction(
        &store,
        &agent,
        ReactReq { message_id: "m1".into(), reaction: "🚀".into(), ..Default::default() },
    )
    .unwrap();
    apply_reaction(
        &store,
        &agent,
        ReactReq { message_id: "m2".into(), reaction: "🎉".into(), ..Default::default() },
    )
    .unwrap();

    // Batch hydration preserves first-reacted order and per-viewer `viewer_reacted`.
    let batch =
        reactions_for_messages(&store, &["m1".into(), "m2".into()], Some("human:owner")).unwrap();
    let m1 = &batch["m1"];
    assert_eq!(m1.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), vec!["👍", "🚀"]);
    assert_eq!(m1[0].count, 2);
    assert!(m1[0].viewer_reacted);
    assert!(!m1[1].viewer_reacted);
    assert_eq!(batch["m2"][0].key, "🎉");

    // Human toggles 👍 off -> count reverts to 1 (agent only), viewer_reacted == false.
    let r3 = apply_reaction(
        &store,
        &human,
        ReactReq { message_id: "m1".into(), reaction: "👍".into(), ..Default::default() },
    )
    .unwrap();
    assert!(!r3.reacted && r3.changed);
    assert_eq!(r3.reactions[0].key, "👍");
    assert_eq!(r3.reactions[0].count, 1);
    assert!(!r3.reactions[0].viewer_reacted);

    // Repeat Remove is idempotent.
    let r3_dup = apply_reaction(
        &store,
        &human,
        ReactReq {
            message_id: "m1".into(),
            reaction: "👍".into(),
            action: Some(ReactionAction::Remove),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!r3_dup.reacted && !r3_dup.changed);

    // Agent removes 👍 -> chip disappears cleanly (only 🚀 remains).
    let r4 = apply_reaction(
        &store,
        &agent,
        ReactReq {
            message_id: "m1".into(),
            reaction: "👍".into(),
            action: Some(ReactionAction::Remove),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r4.reactions.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), vec!["🚀"]);
}

#[test]
fn concurrent_adds_and_toggles_never_duplicate() {
    let store = Arc::new(in_memory_store());
    seed_message(&store, "m1", "race");

    let mut handles = Vec::new();
    for _ in 0..8 {
        let s = store.clone();
        handles.push(std::thread::spawn(move || {
            apply_reaction(
                &*s,
                &human_caller(),
                ReactReq {
                    message_id: "m1".into(),
                    reaction: "🔥".into(),
                    action: Some(ReactionAction::Add),
                    ..Default::default()
                },
            )
            .unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let map = reactions_for_messages(&*store, &["m1".into()], Some("human:owner")).unwrap();
    assert_eq!(map["m1"].len(), 1);
    assert_eq!(map["m1"][0].count, 1);

    // Even number of concurrent toggles from the same actor stays valid (0 or 1, never duplicate).
    let mut toggles = Vec::new();
    for _ in 0..6 {
        let s = store.clone();
        toggles.push(std::thread::spawn(move || {
            apply_reaction(
                &*s,
                &human_caller(),
                ReactReq {
                    message_id: "m1".into(),
                    reaction: "🔥".into(),
                    action: Some(ReactionAction::Toggle),
                    ..Default::default()
                },
            )
            .unwrap();
        }));
    }
    for h in toggles {
        h.join().unwrap();
    }
    let after = reactions_for_messages(&*store, &["m1".into()], Some("human:owner")).unwrap();
    // Started at 1, 6 serialized CAS toggles => back to 1.
    assert_eq!(after["m1"][0].count, 1);
}

#[test]
fn pluggable_catalog_and_external_reconciliation_are_isolated() {
    let store = in_memory_store();
    seed_message(&store, "m1", "catalog");
    let human = human_caller();

    let def = list_reaction_catalog(&store).unwrap();
    assert_eq!(def.quick_provider, DEFAULT_CATALOG_PROVIDER);
    assert_eq!(
        def.quick,
        DEFAULT_QUICK_REACTIONS.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    );

    replace_provider_reaction_catalog(
        &store,
        &human,
        "acme",
        &[
            ReactionCatalogEntry {
                reaction_key: "🚀".into(),
                quick_rank: Some(0),
                ..Default::default()
            },
            ReactionCatalogEntry {
                reaction_key: "custom:acme:shipit".into(),
                shortcode: ":shipit:".into(),
                label: "Ship it".into(),
                category: "custom".into(),
                keywords: "deploy launch".into(),
                image_url: "/api/blobs/shipit-1".into(),
                quick_rank: Some(1),
                sort_order: 1,
            },
        ],
    )
    .unwrap();

    let view = list_reaction_catalog(&store).unwrap();
    assert_eq!(view.quick_provider, "acme");
    assert_eq!(view.quick.len(), 6);
    assert_eq!(&view.quick[..2], &["🚀", "custom:acme:shipit"]);

    // Applying a custom reaction hydrates label/image_url from catalog automatically.
    let out = apply_reaction_as_actor(
        &store,
        &human,
        "human:alice",
        ReactReq {
            message_id: "m1".into(),
            reaction: "custom:acme:shipit".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(out.reactions[0].label, ":shipit:");
    assert_eq!(out.reactions[0].image_url, "/api/blobs/shipit-1");

    // External reconciliation rejects `local` and leaves local reactions untouched.
    assert!(reconcile_external_message_reactions(&store, &human, "m1", "local", &[]).is_err());
    reconcile_external_message_reactions(
        &store,
        &human,
        "m1",
        "acme",
        &[ExternalReactionInput {
            actor: "human:bob".into(),
            reaction_key: "👍".into(),
            label: String::new(),
            image_url: String::new(),
            external_id: "ext-1".into(),
            created_at: 1000,
        }],
    )
    .unwrap();
    let mid = reactions_for_messages(&store, &["m1".into()], None).unwrap();
    assert_eq!(mid["m1"].len(), 2);

    reconcile_external_message_reactions(&store, &human, "m1", "acme", &[]).unwrap();
    let fin = reactions_for_messages(&store, &["m1".into()], None).unwrap();
    assert_eq!(fin["m1"].len(), 1);
    assert_eq!(fin["m1"][0].key, "custom:acme:shipit");
}

#[test]
fn commit_op_validation_blocks_spoofing_patch_and_xss() {
    let store = in_memory_store();
    seed_message(&store, "m1", "secure");
    let human = human_caller();
    let allowed = vec!["human:owner".to_string(), "human:alice".to_string()];

    // Spoofing human:bob rejected.
    let bad_pk = reaction_row_pk("m1", "human:bob", "👍");
    let mut vals = BTreeMap::new();
    vals.insert("message_id".into(), SqlVal::Text("m1".into()));
    vals.insert("actor".into(), SqlVal::Text("human:bob".into()));
    vals.insert("reaction_key".into(), SqlVal::Text("👍".into()));
    let mut ops = vec![CommitOp::TablePut {
        table: TABLE_MESSAGE_REACTIONS.into(),
        pk: SqlVal::Text(bad_pk.clone()),
        values: vals,
        actor: human.principal.clone(),
        silent: false,
    }];
    assert!(matches!(
        validate_and_normalize_reaction_commit_ops(&store, &human, &allowed, &mut ops),
        Err(CommitError::PermissionDenied(_))
    ));

    // Deleting another actor's reaction rejected.
    let mut del_ops = vec![CommitOp::TableDelete {
        table: TABLE_MESSAGE_REACTIONS.into(),
        pk: SqlVal::Text(bad_pk),
        actor: human.principal.clone(),
        silent: false,
    }];
    assert!(matches!(
        validate_and_normalize_reaction_commit_ops(&store, &human, &allowed, &mut del_ops),
        Err(CommitError::PermissionDenied(_))
    ));

    // TablePatch rejected.
    let mut patch_ops = vec![CommitOp::TablePatch {
        table: TABLE_MESSAGE_REACTIONS.into(),
        pk: SqlVal::Text(reaction_row_pk("m1", "human:alice", "👍")),
        fields: BTreeMap::new(),
        actor: human.principal.clone(),
        silent: false,
    }];
    assert!(matches!(
        validate_and_normalize_reaction_commit_ops(&store, &human, &allowed, &mut patch_ops),
        Err(CommitError::Validation(_))
    ));

    // Agent modifying reaction_catalog rejected.
    let agent = Caller::new("agent:worker1");
    let mut cat_ops = vec![CommitOp::TablePut {
        table: TABLE_REACTION_CATALOG.into(),
        pk: SqlVal::Text(catalog_row_pk("acme", "👍")),
        values: BTreeMap::new(),
        actor: agent.principal.clone(),
        silent: false,
    }];
    assert!(matches!(
        validate_and_normalize_reaction_commit_ops(
            &store,
            &agent,
            &["agent:worker1".into()],
            &mut cat_ops,
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // Human reaction_catalog put/delete clears `silent: true` so other SSE sessions receive updates.
    let cat_pk = catalog_row_pk("acme", "custom:acme:shipit");
    let mut cat_vals = BTreeMap::new();
    cat_vals.insert("provider".into(), SqlVal::Text("acme".into()));
    cat_vals.insert("reaction_key".into(), SqlVal::Text("custom:acme:shipit".into()));
    cat_vals.insert("shortcode".into(), SqlVal::Text(":shipit:".into()));
    cat_vals.insert("label".into(), SqlVal::Text("Ship it".into()));
    cat_vals.insert("image_url".into(), SqlVal::Text("/api/blobs/shipit".into()));
    let mut human_cat_put = vec![CommitOp::TablePut {
        table: TABLE_REACTION_CATALOG.into(),
        pk: SqlVal::Text(cat_pk.clone()),
        values: cat_vals,
        actor: human.principal.clone(),
        silent: true,
    }];
    validate_and_normalize_reaction_commit_ops(&store, &human, &allowed, &mut human_cat_put)
        .unwrap();
    assert!(matches!(human_cat_put[0], CommitOp::TablePut { silent: false, .. }));
    let seq_before_cat = store.head_seq().unwrap();
    store.commit(&[], &human_cat_put).unwrap();
    assert!(store.head_seq().unwrap() > seq_before_cat, "catalog put must emit a StoreEvent");

    let mut human_cat_del = vec![CommitOp::TableDelete {
        table: TABLE_REACTION_CATALOG.into(),
        pk: SqlVal::Text(cat_pk),
        actor: human.principal.clone(),
        silent: true,
    }];
    validate_and_normalize_reaction_commit_ops(&store, &human, &allowed, &mut human_cat_del)
        .unwrap();
    assert!(matches!(human_cat_del[0], CommitOp::TableDelete { silent: false, .. }));
    let seq_before_cat_del = store.head_seq().unwrap();
    store.commit(&[], &human_cat_del).unwrap();
    assert!(store.head_seq().unwrap() > seq_before_cat_del, "catalog delete must emit a StoreEvent");

    // Valid put as allowed viewer alias preserves `created_at` on re-put, and delete of missing pk succeeds.
    let ok_pk = reaction_row_pk("m1", "human:alice", "👍");
    let mut ok_vals = BTreeMap::new();
    ok_vals.insert("message_id".into(), SqlVal::Text("m1".into()));
    ok_vals.insert("actor".into(), SqlVal::Text("human:alice".into()));
    ok_vals.insert("reaction_key".into(), SqlVal::Text("👍".into()));
    ok_vals.insert("created_at".into(), SqlVal::Int(12_345));
    let mut ok_ops = vec![CommitOp::TablePut {
        table: TABLE_MESSAGE_REACTIONS.into(),
        pk: SqlVal::Text(ok_pk.clone()),
        values: ok_vals,
        actor: human.principal.clone(),
        silent: true,
    }];
    let before_ms = store.now_ms();
    validate_and_normalize_reaction_commit_ops(&store, &human, &allowed, &mut ok_ops).unwrap();
    let after_ms = store.now_ms();
    store.commit(&[], &ok_ops).unwrap();
    let stamped_ts =
        reactions_for_messages(&store, &["m1".into()], Some("human:alice")).unwrap()["m1"][0]
            .first_created_at;
    assert_ne!(stamped_ts, 12_345, "server must not trust client-supplied created_at on new rows");
    assert!(
        (before_ms..=after_ms).contains(&stamped_ts),
        "expected stamped_ts {stamped_ts} in [{before_ms}, {after_ms}]"
    );

    let mut re_vals = BTreeMap::new();
    re_vals.insert("message_id".into(), SqlVal::Text("m1".into()));
    re_vals.insert("actor".into(), SqlVal::Text("human:alice".into()));
    re_vals.insert("reaction_key".into(), SqlVal::Text("👍".into()));
    re_vals.insert("created_at".into(), SqlVal::Int(99_999));
    let mut re_ops = vec![CommitOp::TablePut {
        table: TABLE_MESSAGE_REACTIONS.into(),
        pk: SqlVal::Text(ok_pk),
        values: re_vals,
        actor: human.principal.clone(),
        silent: false,
    }];
    validate_and_normalize_reaction_commit_ops(&store, &human, &allowed, &mut re_ops).unwrap();
    store.commit(&[], &re_ops).unwrap();
    let map = reactions_for_messages(&store, &["m1".into()], Some("human:alice")).unwrap();
    assert_eq!(map["m1"][0].first_created_at, stamped_ts);
}

#[tokio::test]
async fn store_react_domain_tool_supports_agent_reactions() {
    let store = in_memory_store();
    seed_message(&store, "m1", "tool test");
    let router = StoreRouter::new(store.clone(), Caller::new("agent:reviewer1"));
    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &router);
    let func = ctx.funcs.iter().find(|f| f.name == "store_react").expect("store_react registered");
    let out = func
        .invoke(
            Input::new(
                "store_react",
                Event::new("tool.call", json!({ "message_id": "m1", "reaction": "✅" })),
                1,
            ),
            None,
        )
        .await
        .expect("store_react ok");
    let val: serde_json::Value = serde_json::from_str(out.as_text().expect("tool text")).unwrap();
    assert_eq!(val["reacted"], true);
    assert_eq!(val["actor"], "agent:reviewer1");
    assert_eq!(val["reactions"][0]["count"], 1);
}

#[test]
fn reactions_and_catalog_queries_do_not_truncate_at_500_rows() {
    let store = in_memory_store();
    ensure_reaction_tables(&store).unwrap();
    let human = human_caller();

    // 100 messages x 6 reactions = 600 rows (> Store's default 500-row TableQuery limit).
    let mut msg_ids = Vec::with_capacity(100);
    let mut ops = Vec::with_capacity(600);
    for m in 0..100 {
        let mid = format!("msg-{m:03}");
        for a in 0..6 {
            let actor = if m == 99 && a == 5 {
                "human:viewer".to_string()
            } else {
                format!("agent:w{a}")
            };
            let key = if a < 3 { "👍" } else { "🚀" };
            let row = MessageReaction {
                id: reaction_row_pk(&mid, &actor, key),
                message_id: mid.clone(),
                actor,
                reaction_key: key.into(),
                label: String::new(),
                image_url: String::new(),
                source: REACTION_SOURCE_LOCAL.into(),
                external_id: String::new(),
                created_at: (m * 10 + a) as i64 + 1,
            };
            ops.push(CommitOp::table_put(&human.principal, &row, true).unwrap());
        }
        msg_ids.push(mid);
    }
    store.commit(&[], &ops).unwrap();

    let grouped = reactions_for_messages(&store, &msg_ids, Some("human:viewer")).unwrap();
    assert_eq!(grouped.len(), 100);
    let total: usize = grouped.values().flatten().map(|s| s.count).sum();
    assert_eq!(total, 600);
    let last_rocket = grouped["msg-099"].iter().find(|s| s.key == "🚀").unwrap();
    assert_eq!(last_rocket.count, 3);
    assert!(last_rocket.viewer_reacted, "600th row must preserve viewer_reacted");

    // >500 catalog rows across 2 providers (300 + 300 = 600) must all be returned.
    let make_entries = |provider: &str, count: usize| -> Vec<ReactionCatalogEntry> {
        (0..count)
            .map(|i| ReactionCatalogEntry {
                reaction_key: format!("custom:{provider}:e{i:03}"),
                shortcode: format!(":{provider}_{i:03}:"),
                label: format!("{provider} {i}"),
                category: "custom".into(),
                keywords: String::new(),
                image_url: format!("/api/blobs/{provider}{i:03}"),
                quick_rank: None,
                sort_order: i as i64,
            })
            .collect()
    };
    replace_provider_reaction_catalog(&store, &human, "alpha", &make_entries("alpha", 300)).unwrap();
    replace_provider_reaction_catalog(&store, &human, "beta", &make_entries("beta", 300)).unwrap();
    let view = list_reaction_catalog(&store).unwrap();
    assert_eq!(view.items.len(), 600);

    // Replacing a provider that somehow holds >500 rows (e.g. 506) must delete rows past 500 too.
    let extra_ops: Vec<CommitOp> = (300..506)
        .map(|i| {
            let key = format!("custom:alpha:e{i:03}");
            let row = ReactionCatalogRow {
                id: catalog_row_pk("alpha", &key),
                provider: "alpha".into(),
                reaction_key: key,
                kind: REACTION_KIND_CUSTOM.into(),
                shortcode: format!(":alpha_{i:03}:"),
                label: format!("alpha {i}"),
                category: "custom".into(),
                keywords: String::new(),
                image_url: String::new(),
                quick_rank: -1,
                sort_order: i as i64,
                updated_at: 1,
            };
            CommitOp::table_put(&human.principal, &row, true).unwrap()
        })
        .collect();
    store.commit(&[], &extra_ops).unwrap();
    replace_provider_reaction_catalog(&store, &human, "alpha", &make_entries("alpha", 1)).unwrap();
    let view_after = list_reaction_catalog(&store).unwrap();
    assert_eq!(view_after.items.iter().filter(|r| r.provider == "alpha").count(), 1);
    assert_eq!(view_after.items.iter().filter(|r| r.provider == "beta").count(), 300);

    // External reconciliation also sees rows past 500 on a single message.
    let ext_in: Vec<ExternalReactionInput> = (0..520)
        .map(|i| ExternalReactionInput {
            actor: format!("human:u{i:03}"),
            reaction_key: "👍".into(),
            label: String::new(),
            image_url: String::new(),
            external_id: format!("ext-{i:03}"),
            created_at: i as i64 + 1,
        })
        .collect();
    assert_eq!(
        reconcile_external_message_reactions(&store, &human, "msg-big", "ext", &ext_in).unwrap(),
        520
    );
    assert_eq!(
        reconcile_external_message_reactions(&store, &human, "msg-big", "ext", &[]).unwrap(),
        520
    );
    assert!(reactions_for_messages(&store, &["msg-big".into()], None).unwrap().is_empty());
}

#[tokio::test]
async fn before_commit_hook_enforces_reaction_and_catalog_guards() {
    assert!(swarm_protected_writes_rules().human_only_tables.contains(TABLE_REACTION_CATALOG));

    let mut ctx = Context::new();
    Swarm::default().register(&mut ctx).unwrap();
    let hook = ctx.funcs.iter().find(|f| f.name == SWARM_NAME).expect("swarm before-commit hook");
    let check = |caller: &str, mut ops: Vec<CommitOp>| {
        // Match `CommitOp::table_put(&caller.principal, ...)`: set envelope `op.actor` to the
        // committing caller so `values["actor"]` / `human_only_tables` guards are exercised
        // directly (and privileged `human:*` can reconcile external `values["actor"]` rows).
        for op in &mut ops {
            if let CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } = op
            {
                *actor = caller.into();
            }
        }
        let ev = Event::new(EVENT_STORE_COMMIT_BEFORE, json!({ "caller": caller, "ops": ops }));
        hook.invoke(Input::new(SWARM_NAME, ev, 1), None)
    };

    let rx_put = |msg: &str, actor: &str, key: &str, pk: &str, source: &str, ext: &str, img: &str| {
        let mut values = BTreeMap::new();
        values.insert("id".into(), SqlVal::Text(pk.into()));
        values.insert("message_id".into(), SqlVal::Text(msg.into()));
        values.insert("actor".into(), SqlVal::Text(actor.into()));
        values.insert("reaction_key".into(), SqlVal::Text(key.into()));
        values.insert("label".into(), SqlVal::Text(String::new()));
        values.insert("image_url".into(), SqlVal::Text(img.into()));
        values.insert("source".into(), SqlVal::Text(source.into()));
        values.insert("external_id".into(), SqlVal::Text(ext.into()));
        values.insert("created_at".into(), SqlVal::Int(1));
        CommitOp::TablePut {
            table: TABLE_MESSAGE_REACTIONS.into(),
            pk: SqlVal::Text(pk.into()),
            values,
            actor: actor.into(),
            silent: false,
        }
    };
    let cat_put = |provider: &str, key: &str, pk: &str, img: &str| {
        let mut values = BTreeMap::new();
        values.insert("id".into(), SqlVal::Text(pk.into()));
        values.insert("provider".into(), SqlVal::Text(provider.into()));
        values.insert("reaction_key".into(), SqlVal::Text(key.into()));
        values.insert("shortcode".into(), SqlVal::Text(":ship:".into()));
        values.insert("label".into(), SqlVal::Text("Ship".into()));
        values.insert("category".into(), SqlVal::Text("custom".into()));
        values.insert("keywords".into(), SqlVal::Text(String::new()));
        values.insert("image_url".into(), SqlVal::Text(img.into()));
        CommitOp::TablePut {
            table: TABLE_REACTION_CATALOG.into(),
            pk: SqlVal::Text(pk.into()),
            values,
            actor: "human:alice".into(),
            silent: false,
        }
    };

    let w1_pk = reaction_row_pk("m1", "agent:w1", "👍");
    let alice_pk = reaction_row_pk("m1", "human:alice", "👍");
    let cat_pk = catalog_row_pk("acme", "custom:acme:ship");

    // Agent may put/delete its own canonical local reaction.
    check("agent:w1", vec![rx_put("m1", "agent:w1", "👍", &w1_pk, "local", "", "")]).await.unwrap();
    check(
        "agent:w1",
        vec![CommitOp::TableDelete {
            table: TABLE_MESSAGE_REACTIONS.into(),
            pk: SqlVal::Text(w1_pk.clone()),
            actor: "agent:w1".into(),
            silent: false,
        }],
    )
    .await
    .unwrap();

    // Agent cannot write/delete reaction_catalog.
    assert!(check("agent:w1", vec![cat_put("acme", "custom:acme:ship", &cat_pk, "")]).await.is_err());
    assert!(
        check(
            "agent:w1",
            vec![CommitOp::TableDelete {
                table: TABLE_REACTION_CATALOG.into(),
                pk: SqlVal::Text(cat_pk.clone()),
                actor: "agent:w1".into(),
                silent: false,
            }],
        )
        .await
        .is_err()
    );

    // TablePatch is rejected on both tables for all callers (including human).
    for caller in ["agent:w1", "human:alice"] {
        for (table, pk) in [(TABLE_MESSAGE_REACTIONS, &alice_pk), (TABLE_REACTION_CATALOG, &cat_pk)]
        {
            assert!(
                check(
                    caller,
                    vec![CommitOp::TablePatch {
                        table: table.into(),
                        pk: SqlVal::Text(pk.clone()),
                        fields: BTreeMap::from([("label".into(), SqlVal::Text("x".into()))]),
                        actor: caller.into(),
                        silent: false,
                    }],
                )
                .await
                .is_err(),
                "expected TablePatch rejected for {caller} on {table}"
            );
        }
    }

    // Agent cannot spoof actor, use non-canonical actor, spoof source/external_id, or delete others.
    assert!(
        check("agent:w1", vec![rx_put("m1", "human:alice", "👍", &alice_pk, "local", "", "")])
            .await
            .is_err()
    );
    assert!(
        check("agent:w1", vec![rx_put("m1", "w1", "👍", &w1_pk, "local", "", "")]).await.is_err()
    );
    assert!(
        check("agent:w1", vec![rx_put("m1", "agent:w1", "👍", &w1_pk, "ext", "", "")])
            .await
            .is_err()
    );
    assert!(
        check("agent:w1", vec![rx_put("m1", "agent:w1", "👍", &w1_pk, "", "", "")]).await.is_err()
    );
    assert!(
        check("agent:w1", vec![rx_put("m1", "agent:w1", "👍", &w1_pk, "local", "r1", "")])
            .await
            .is_err()
    );
    assert!(
        check(
            "agent:w1",
            vec![CommitOp::TableDelete {
                table: TABLE_MESSAGE_REACTIONS.into(),
                pk: SqlVal::Text(alice_pk.clone()),
                actor: "agent:w1".into(),
                silent: false,
            }],
        )
        .await
        .is_err()
    );
    assert!(
        check(
            "agent:w1",
            vec![CommitOp::TableDelete {
                table: TABLE_MESSAGE_REACTIONS.into(),
                pk: SqlVal::Text("not-a-valid-pk".into()),
                actor: "agent:w1".into(),
                silent: false,
            }],
        )
        .await
        .is_err()
    );

    // Invalid keys, unsafe URLs, and mismatched PKs are rejected for ALL callers (including human).
    let custom_pk = reaction_row_pk("m1", "human:alice", "custom:acme:ship");
    assert!(
        check("human:alice", vec![rx_put("m1", "human:alice", "not-emoji", "bad", "local", "", "")])
            .await
            .is_err()
    );
    assert!(
        check(
            "human:alice",
            vec![rx_put("m1", "human:alice", "👍", "wrong-pk", "local", "", "")],
        )
        .await
        .is_err()
    );
    assert!(
        check(
            "human:alice",
            vec![rx_put(
                "m1",
                "human:alice",
                "custom:acme:ship",
                &custom_pk,
                "local",
                "",
                "javascript:alert(1)",
            )],
        )
        .await
        .is_err()
    );
    assert!(
        check(
            "human:alice",
            vec![rx_put("m1", "human:alice", "👍", &alice_pk, "local", "", "/api/blobs/x")],
        )
        .await
        .is_err()
    );
    assert!(
        check(
            "human:alice",
            vec![cat_put("acme", "custom:acme:ship", &cat_pk, "javascript:alert(1)")],
        )
        .await
        .is_err()
    );
    assert!(
        check("human:alice", vec![cat_put("acme", "custom:acme:ship", "wrong-pk", "")])
            .await
            .is_err()
    );

    // Privileged human/store callers preserve external reconciliation & catalog writes.
    let bob_pk = reaction_row_pk("m1", "human:bob", "👍");
    check("human:alice", vec![rx_put("m1", "human:bob", "👍", &bob_pk, "ext", "ext-1", "")])
        .await
        .unwrap();
    assert!(check(
        "human:alice",
        vec![cat_put("acme", "custom:acme:ship", &cat_pk, "/api/blobs/ship1")],
    )
    .await
    .is_err());
    check("store", vec![cat_put("acme", "custom:acme:ship", &cat_pk, "/api/blobs/ship1")])
        .await
        .unwrap();
}
