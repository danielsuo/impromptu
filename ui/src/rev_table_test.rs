use super::*;
use impromptu_store::{human_caller, open_store_path, Caller, MemoryBackend, SqlVal};

fn primary_ui_domains() -> [&'static str; 10] {
    [
        "channels",
        "feed:main",
        "feed:ops",
        "tasks",
        "inbox",
        "waiting",
        "agents",
        "settings",
        "models",
        "shell",
    ]
}

#[test]
fn domain_rev_matrix_and_zero_heartbeat_trace_dispatch_noise() {
    let mem = Store::from_backend(Arc::new(MemoryBackend::new()));
    let tbl = DomainRevTable::standalone("default", PathBuf::from("memory"));
    let store = wrap_store_with_rev_table(&mem, Arc::clone(&tbl));
    tbl.seed_from_store_sync(&store, None);
    let owner = human_caller();
    let worker = Caller::agent("w1").unwrap();
    let lead = Caller::agent("lead").unwrap();

    // Register channel `ops` and `beta` so per-channel isolation is exact.
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("channel:user:ops".into()),
                    tags: vec![TAG_USER_CHANNEL.into(), "channel:ops".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "id": "ops", "label": "ops" }),
                },
                CommitOp::PutNode {
                    id: Some("channel:user:beta".into()),
                    tags: vec![TAG_USER_CHANNEL.into(), "channel:beta".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "id": "beta", "label": "beta" }),
                },
            ],
        )
        .unwrap();

    // Create agent `agent:w1` -> initial status transition bumps `agents` once.
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:w1".into()),
                tags: vec![TAG_ACTOR.into(), TAG_AGENT.into()],
                owner: worker.principal.clone(),
                body: json!({
                    "status": "idle",
                    "role": "worker",
                    "heartbeat_ms": 1_700_000_000_000_i64,
                    "last_seen_ms": 1_700_000_000_000_i64,
                }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Agents), 1);

    // Snapshot all UI read domains, then fire timestamp-only heartbeats, trace_delta events,
    // and swarm.task_dispatch.state + task_dispatch_entries writes -> ZERO bumps.
    let baseline: Vec<(&str, u64)> =
        primary_ui_domains().into_iter().map(|d| (d, tbl.domain_rev(d))).collect();
    for tick in 1..=25_i64 {
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("agent:w1".into()),
                    tags: vec![TAG_ACTOR.into(), TAG_AGENT.into()],
                    owner: worker.principal.clone(),
                    body: json!({
                        "status": "idle",
                        "role": "worker",
                        "heartbeat_ms": 1_700_000_000_000_i64 + tick * 1_000,
                        "last_seen_ms": 1_700_000_000_000_i64 + tick * 1_000,
                        "updated_at_ms": 1_700_000_000_000_i64 + tick * 1_000,
                        "rss_kb": 32_000 + tick,
                    }),
                }],
            )
            .unwrap();
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("state:agent:lead:swarm.task_dispatch.state".into()),
                        tags: vec!["state".into()],
                        owner: lead.principal.clone(),
                        body: json!({ "cursor": tick, "breaker_open": false }),
                    },
                    CommitOp::EmitEvent {
                        kind: "trace_delta".into(),
                        actor: lead.principal.clone(),
                        target: "agent:w1".into(),
                        payload: json!({ "kind": "model.thought", "step": tick }),
                    },
                    CommitOp::EmitEvent {
                        kind: "trace.step".into(),
                        actor: lead.principal.clone(),
                        target: "agent:w1".into(),
                        payload: json!({ "step": tick }),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_WAKE_DELIVER.into(),
                        actor: lead.principal.clone(),
                        target: "agent:w1".into(),
                        payload: json!({}),
                    },
                ],
            )
            .unwrap();
    }
    // Also verify table.put on `task_dispatch_entries`, canonical unprefixed
    // `state:swarm.task_dispatch.state`, and `trace:*` nodes bump zero domains.
    tbl.apply_events(&[
        StoreEvent {
            seq: 0,
            kind: StoreEventKind::TablePut.as_str().into(),
            actor: lead.principal.clone(),
            target: "table:task_dispatch_entries".into(),
            payload: json!({ "table": TABLE_TASK_DISPATCH_ENTRIES, "pk": "task-1" }),
            created_at: 0,
            client_op_id: None,
        },
        StoreEvent {
            seq: 0,
            kind: StoreEventKind::NodePut.as_str().into(),
            actor: "store".into(),
            target: "state:swarm.task_dispatch.state".into(),
            payload: json!({
                "id": "state:swarm.task_dispatch.state",
                "tags": ["state"],
                "body": { "cursor": 99, "breaker_open": false },
            }),
            created_at: 0,
            client_op_id: None,
        },
        StoreEvent {
            seq: 0,
            kind: StoreEventKind::NodePut.as_str().into(),
            actor: worker.principal.clone(),
            target: "trace:span-99".into(),
            payload: json!({ "id": "trace:span-99", "tags": ["trace_span"], "body": {} }),
            created_at: 0,
            client_op_id: None,
        },
    ]);
    for (dom, expected) in &baseline {
        assert_eq!(
            tbl.domain_rev(dom),
            *expected,
            "domain `{dom}` must NOT bump on heartbeat/trace/dispatch noise"
        );
    }

    // Real agent status transition (`idle -> working`) bumps ONLY `agents`.
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:w1".into()),
                tags: vec![TAG_ACTOR.into(), TAG_AGENT.into()],
                owner: worker.principal.clone(),
                body: json!({
                    "status": "working",
                    "role": "worker",
                    "working_on": "task-42",
                    "heartbeat_ms": 1_700_000_099_000_i64,
                }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Agents), 2);
    assert_eq!(tbl.core_rev(CoreDomain::Tasks), 0);

    // Plain task commit bumps `tasks` (not `inbox`/`waiting`); ownership/review/ask transition
    // bumps `tasks` + `inbox` + `waiting`.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-1".into()),
                tags: vec![TAG_TASK.into(), "status:todo".into()],
                owner: owner.principal.clone(),
                body: json!({ "title": "Plain task", "status": "todo" }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Tasks), 1);
    assert_eq!(tbl.core_rev(CoreDomain::Inbox), 0);
    assert_eq!(tbl.core_rev(CoreDomain::Waiting), 0);

    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-1".into()),
                tags: vec![
                    TAG_TASK.into(),
                    "status:in_review".into(),
                    format!("{WAITING_TAG_PREFIX}human:owner"),
                ],
                owner: owner.principal.clone(),
                body: json!({
                    "title": "Plain task",
                    "status": "in_review",
                    "owner": "agent:w1",
                    "reviewers": ["agent:rev"],
                }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Tasks), 2);
    assert_eq!(tbl.core_rev(CoreDomain::Inbox), 1);
    assert_eq!(tbl.core_rev(CoreDomain::Waiting), 1);

    // Channel `ops` message bumps `feed:ops` + `channels` (not `feed:beta` or `feed:main`);
    // mention/ask message also bumps `inbox` + `waiting`.
    let ch_before = tbl.core_rev(CoreDomain::Channels);
    let ops_before = tbl.domain_rev("feed:ops");
    let beta_before = tbl.domain_rev("feed:beta");
    let main_before = tbl.domain_rev("feed:main");
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-ops-1".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:ops".into()],
                owner: owner.principal.clone(),
                body: json!({ "text": "hello ops" }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.domain_rev("feed:ops"), ops_before + 1);
    assert_eq!(tbl.core_rev(CoreDomain::Channels), ch_before + 1);
    assert_eq!(tbl.domain_rev("feed:beta"), beta_before);
    assert_eq!(tbl.domain_rev("feed:main"), main_before);
    assert_eq!(tbl.core_rev(CoreDomain::Inbox), 1);
    assert_eq!(tbl.core_rev(CoreDomain::Waiting), 1);

    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-ops-2".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:ops".into()],
                owner: owner.principal.clone(),
                body: json!({ "text": "hey @owner can you approve?", "ask": true }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.domain_rev("feed:ops"), ops_before + 2);
    assert_eq!(tbl.core_rev(CoreDomain::Inbox), 2);
    assert_eq!(tbl.core_rev(CoreDomain::Waiting), 2);

    // Reply edge on `msg-ops-1` bumps `thread:msg-ops-1` (not `thread:msg-ops-2`).
    assert_eq!(tbl.domain_rev("thread:msg-ops-1"), 0);
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-reply-1".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:ops".into()],
                owner: owner.principal.clone(),
                body: json!({ "text": "replying" }),
            }],
        )
        .unwrap();
    store
        .edge_put_kind(&owner, "msg-reply-1", &Handle::Node("msg-ops-1".into()), "replies_to")
        .unwrap();
    assert_eq!(tbl.domain_rev("thread:msg-ops-1"), 1);
    assert_eq!(tbl.domain_rev("thread:msg-ops-2"), 0);

    // Config/plugin writes bump `settings` + `models` + `shell` (+ `plugins`).
    let (s0, m0, sh0) = (
        tbl.core_rev(CoreDomain::Settings),
        tbl.core_rev(CoreDomain::Models),
        tbl.core_rev(CoreDomain::Shell),
    );
    store
        .emit_event(&owner, "config.updated", "ui", Some(json!({ "changed": ["ui.theme"] })))
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0 + 1);
    assert_eq!(tbl.core_rev(CoreDomain::Models), m0 + 1);
    assert_eq!(tbl.core_rev(CoreDomain::Shell), sh0 + 1);

    // Third-party `plugin:<name>:<scope>` isolation.
    assert_eq!(tbl.domain_rev("plugin:acme:board"), 0);
    assert_eq!(tbl.bump_plugin_domain("acme", "board"), 1);
    assert_eq!(tbl.domain_rev("plugin:acme:other"), 0);
}

#[test]
fn viewer_overlay_isolation_lru_eviction_monotonicity_and_etag_roundtrip() {
    let (tx, mut rx) = broadcast::channel(64);
    let tbl = Arc::new(DomainRevTable::with_viewer_caps(
        "default",
        PathBuf::from("memory"),
        tx,
        4,
        3,
    ));
    let alice = "human:alice";
    let bob = "human:bob";
    let alice_h = viewer_principal_hash(alice);
    let bob_h = viewer_principal_hash(bob);

    assert_eq!(tbl.viewer_rev(alice, "channels"), 0);
    assert_eq!(tbl.viewer_rev(bob, "channels"), 0);

    // Alice marks `main` read -> Alice bumps to 1, Bob stays 0, global `channels` stays 0.
    tbl.record_viewer_write(alice, ["channels", "feed:main"]);
    assert_eq!(tbl.viewer_rev(alice, "channels"), 1);
    assert_eq!(tbl.domain_rev(&viewer_overlay_key(&alice_h, "feed:main")), 1);
    assert_eq!(tbl.viewer_rev(bob, "channels"), 0);
    assert_eq!(tbl.viewer_rev(bob, "feed:main"), 0);
    assert_eq!(tbl.core_rev(CoreDomain::Channels), 0);

    // SSE delta is visible ONLY to Alice, never to Bob.
    let delta = rx.try_recv().unwrap();
    let alice_frame = delta.to_sse_json_for(alice, &alice_h).expect("alice frame");
    assert!(alice_frame.contains("\"viewer_revs\""));
    assert!(delta.to_sse_json_for(bob, &bob_h).is_none());

    // Weak ETag preserves colons in scoped domains (`feed:imp::flywheel`) & roundtrips cleanly.
    let etag = format_domain_rev_etag(
        "feed:imp::flywheel",
        "uid_abc123456789",
        "0123456789abcdef",
        7,
        2,
        "fedcba9876543210",
    );
    assert_eq!(
        etag,
        "W/\"feed:imp::flywheel:uid_abc12345:0123456789abcdef:7:2:fedcba9876543210\""
    );
    let parsed = parse_domain_rev_etag(&etag).unwrap();
    assert_eq!(parsed.domain, "feed:imp::flywheel");
    assert_eq!(parsed.uid, "uid_abc12345");
    assert_eq!(parsed.viewer, "0123456789abcdef");
    assert_eq!(parsed.domain_rev, 7);
    assert_eq!(parsed.viewer_rev, 2);
    assert_eq!(parsed.qhash, "fedcba9876543210");

    // Per-viewer domain cap (`<= 3`) stays bounded & strictly monotonic across eviction.
    tbl.record_viewer_write(alice, ["inbox", "settings", "tasks"]);
    assert!(tbl.viewer_domain_count(alice) <= 3);
    assert!(tbl.viewer_rev(alice, "channels") >= 1);
    let prev_ch = tbl.viewer_rev(alice, "channels");
    tbl.record_viewer_write(alice, ["channels"]);
    assert!(tbl.viewer_rev(alice, "channels") > prev_ch);

    // Principal cap (`<= 4`) evicts LRU under churning principals & never regresses Alice's rev.
    let alice_held = tbl.viewer_rev(alice, "channels");
    for i in 0..20 {
        tbl.record_viewer_write(&format!("human:ephemeral-{i}"), ["channels"]);
        assert!(tbl.viewer_principal_count() <= 4);
    }
    assert!(
        tbl.viewer_rev(alice, "channels") >= alice_held,
        "evicted viewer rev must never regress below held ETag rev"
    );
    tbl.record_viewer_write(alice, ["channels"]);
    assert!(
        tbl.viewer_rev(alice, "channels") > alice_held,
        "post-eviction viewer write must strictly advance past held ETag rev"
    );
}

#[test]
fn out_of_process_sqlite_commit_and_compaction_reconcile_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("oop.db");
    let server_raw = open_store_path(&db).unwrap();
    let tbl = DomainRevTable::standalone("default", db.clone());
    let server_store = wrap_store_with_rev_table(&server_raw, Arc::clone(&tbl));
    tbl.seed_from_store_sync(&server_store, None);
    assert!(tbl.is_in_memory_fresh(false, false));

    // Separate SQLite connection simulates out-of-process `imp` CLI commit.
    let external = open_store_path(&db).unwrap();
    let owner = human_caller();
    external
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("ext-task-1".into()),
                tags: vec![TAG_TASK.into(), "status:todo".into()],
                owner: owner.principal.clone(),
                body: json!({ "title": "From CLI", "status": "todo" }),
            }],
        )
        .unwrap();
    assert!(
        !tbl.is_in_memory_fresh(false, false),
        "db_file_stamp must immediately detect out-of-process SQLite commit"
    );
    tbl.reconcile_store_sync(&server_store, None);
    assert_eq!(tbl.core_rev(CoreDomain::Tasks), 1);
    assert_eq!(tbl.core_rev(CoreDomain::Channels), 0);
    assert!(tbl.is_in_memory_fresh(false, false));

    // Out-of-process silent `ui_read_markers` write bumps only that viewer's overlay.
    impromptu_swarm::ensure_read_marker_table(&external).unwrap();
    // Table creation bumps schema_version -> conservative bump-all on first DDL.
    tbl.reconcile_store_sync(&server_store, None);
    let ch_after_ddl = tbl.core_rev(CoreDomain::Channels);
    let alice = Caller::from_external("human:alice").unwrap();
    let pk = impromptu_swarm::read_marker_row_pk(&alice.principal, "main");
    external
        .commit_as(
            &alice,
            &[],
            &[CommitOp::TablePut {
                table: TABLE_UI_READ_MARKERS.into(),
                pk: SqlVal::Text(pk.clone()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text(pk)),
                    ("principal".into(), SqlVal::Text(alice.principal.clone())),
                    ("scope_key".into(), SqlVal::Text("main".into())),
                    ("last_read_seq".into(), SqlVal::Int(5)),
                ]),
                actor: alice.principal.clone(),
                silent: true,
            }],
        )
        .unwrap();
    tbl.reconcile_store_sync(&server_store, None);
    assert_eq!(tbl.core_rev(CoreDomain::Channels), ch_after_ddl);
    assert_eq!(tbl.viewer_rev("human:alice", "channels"), 1);
    assert_eq!(tbl.viewer_rev("human:alice", "feed:main"), 1);
    assert_eq!(tbl.viewer_rev("human:bob", "channels"), 0);

    // External write + event compaction past cursor -> conservative bump-all (never stale 304).
    let tasks_before = tbl.core_rev(CoreDomain::Tasks);
    let settings_before = tbl.core_rev(CoreDomain::Settings);
    let feed_before = tbl.domain_rev("feed:main");
    external
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("ext-pruned".into()),
                tags: vec![MESSAGE_TAG.into()],
                owner: owner.principal.clone(),
                body: json!({ "text": "compacted" }),
            }],
        )
        .unwrap();
    let hi = external.head_seq().unwrap();
    external.prune_events_through(hi).unwrap();
    tbl.reconcile_store_sync(&server_store, None);
    assert!(tbl.core_rev(CoreDomain::Tasks) > tasks_before);
    assert!(tbl.core_rev(CoreDomain::Settings) > settings_before);
    assert!(tbl.domain_rev("feed:main") > feed_before);
}

#[test]
fn silent_table_commits_in_process_and_external_with_mixed_heartbeat() {
    use impromptu_models::Model;
    use impromptu_skills::store::{AgentSkill, RoleSkill, Skill, SkillPath};
    use impromptu_store::StoreRecord;
    use impromptu_telemetry::{
        QuotaProfileRecord, QuotaSnapshotRecord, UsageEventRecord, UsageRollup1dRecord,
        UsageRollup1hRecord, UsageRollup1mRecord,
    };

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("silent.db");
    let raw = impromptu_store::open_store_path(&db).unwrap();
    let tbl = DomainRevTable::standalone("default", db.clone());
    let store = wrap_store_with_rev_table(&raw, Arc::clone(&tbl));
    let owner = Caller::new("human:owner");

    // Pre-create silent tables on the wrapped store before seeding baseline.
    store.ensure_table(&Model::SCHEMA).unwrap();
    store.ensure_table(&QuotaProfileRecord::SCHEMA).unwrap();
    store.ensure_table(&QuotaSnapshotRecord::SCHEMA).unwrap();
    store.ensure_table(&UsageEventRecord::SCHEMA).unwrap();
    store.ensure_table(&UsageRollup1mRecord::SCHEMA).unwrap();
    store.ensure_table(&UsageRollup1hRecord::SCHEMA).unwrap();
    store.ensure_table(&UsageRollup1dRecord::SCHEMA).unwrap();
    store.ensure_table(&Skill::SCHEMA).unwrap();
    store.ensure_table(&RoleSkill::SCHEMA).unwrap();
    store.ensure_table(&AgentSkill::SCHEMA).unwrap();
    store.ensure_table(&SkillPath::SCHEMA).unwrap();
    impromptu_swarm::ensure_read_marker_table(&store).unwrap();
    tbl.seed_from_store_sync(&store, None);

    let make_model = |id: &str, provider: &str| -> Model {
        serde_json::from_value(json!({
            "id": id,
            "provider": provider,
            "display_name": id,
            "available": true,
        }))
        .unwrap()
    };
    let make_snap = |id: &str, ts_ms: i64, rem: f64| QuotaSnapshotRecord {
        id: id.into(),
        bucket_key: "openai:default".into(),
        constraint_id: "rpm".into(),
        ts_ms,
        remaining_fraction: Some(rem),
        remaining_units: None,
        limit_units: None,
        reset_at_ms: None,
        local_mine: None,
        account_mine: None,
        pool_total: None,
        errors_429: 0,
        latency_p50_ms: None,
        payload: json!({}),
    };

    // 1. In-process silent writes bump `models`, `quota`, and `settings`+`agents` (skills), keep
    //    `is_in_memory_fresh == true`, and do NOT double-bump on a subsequent reconcile.
    let m = make_model("m-silent-1", "openai");
    let m0 = tbl.core_rev(CoreDomain::Models);
    store.table_put(&owner, &m, None, true).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Models), m0 + 1);
    assert!(tbl.is_in_memory_fresh(false, false));

    let qp = QuotaProfileRecord {
        bucket_key: "openai:default".into(),
        provider: Some("openai".into()),
        surface: None,
        bucket_id: Some("default".into()),
        rollup_group: None,
        display_name: "OpenAI Default".into(),
        pool_kind: "quota".into(),
        sharing_scope: "account".into(),
        stale_after_ms: 300_000,
        updated_ms: 1_000,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: json!([]),
        health_signals: None,
        meta: None,
    };
    let q0 = tbl.core_rev(CoreDomain::Quota);
    store.table_put(&owner, &qp, None, true).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Quota), q0 + 1);

    let qs = make_snap("snap-1", 1_000, 0.75);
    store.table_put(&owner, &qs, None, true).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Quota), q0 + 2);

    store
        .table_put(
            &owner,
            &UsageRollup1mRecord {
                row_key: "rk-1m".into(),
                bucket_ts_ms: 60_000,
                ..Default::default()
            },
            None,
            true,
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Quota), q0 + 3, "silent usage_rollup_1m");
    store
        .table_put(
            &owner,
            &UsageRollup1hRecord {
                row_key: "rk-1h".into(),
                bucket_ts_ms: 3_600_000,
                ..Default::default()
            },
            None,
            true,
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Quota), q0 + 4, "silent usage_rollup_1h");
    store
        .table_put(
            &owner,
            &UsageRollup1dRecord {
                row_key: "rk-1d".into(),
                bucket_ts_ms: 86_400_000,
                ..Default::default()
            },
            None,
            true,
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Quota), q0 + 5, "silent usage_rollup_1d");

    let sk = Skill {
        name: "sk-1".into(),
        description: "d".into(),
        source: "local".into(),
        path: "/tmp/sk-1".into(),
        content: None,
        model_invocable: true,
        user_invocable: true,
    };
    let (s0, a0) = (
        tbl.core_rev(CoreDomain::Settings),
        tbl.core_rev(CoreDomain::Agents),
    );
    store.table_put(&owner, &sk, None, true).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0 + 1);
    assert_eq!(tbl.core_rev(CoreDomain::Agents), a0 + 1);

    let rsk = RoleSkill {
        id: "worker:sk-1".into(),
        role: "worker".into(),
        skill: "sk-1".into(),
        enabled: true,
    };
    store.table_put(&owner, &rsk, None, true).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0 + 2);
    assert_eq!(tbl.core_rev(CoreDomain::Agents), a0 + 2);

    let ask = AgentSkill {
        id: "agent:w1:sk-1".into(),
        agent: "agent:w1".into(),
        skill: "sk-1".into(),
        enabled: true,
        override_state: None,
    };
    store.table_put(&owner, &ask, None, true).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0 + 3);
    assert_eq!(tbl.core_rev(CoreDomain::Agents), a0 + 3);

    // Forced reconcile after in-process silent writes must not double-bump any domain.
    let snap_revs = (
        tbl.core_rev(CoreDomain::Models),
        tbl.core_rev(CoreDomain::Quota),
        tbl.core_rev(CoreDomain::Settings),
        tbl.core_rev(CoreDomain::Agents),
    );
    tbl.reconcile_store_sync(&store, None);
    assert_eq!(
        (
            tbl.core_rev(CoreDomain::Models),
            tbl.core_rev(CoreDomain::Quota),
            tbl.core_rev(CoreDomain::Settings),
            tbl.core_rev(CoreDomain::Agents),
        ),
        snap_revs,
        "reconcile must not double-bump already-applied in-process silent writes"
    );

    // 2. Out-of-process silent writes on `models`, `quota_snapshots`, `skills`, AND `agent_skills`
    //    (plus mixed agent heartbeat + silent `ui_read_markers` in one reconcile window).
    let ext = impromptu_store::open_store_path(&db).unwrap();
    ext.ensure_table(&Model::SCHEMA).unwrap();
    ext.ensure_table(&QuotaSnapshotRecord::SCHEMA).unwrap();
    ext.ensure_table(&Skill::SCHEMA).unwrap();
    impromptu_swarm::ensure_read_marker_table(&ext).unwrap();
    // Seed an agent so the next agent write is a pure timestamp-only heartbeat (1 event, 0 bumps).
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:hb".into()),
                tags: vec![TAG_AGENT.into()],
                owner: owner.principal.clone(),
                body: json!({ "status": "idle", "last_heartbeat_ms": 1_000 }),
            }],
        )
        .unwrap();
    let pre_ext = (
        tbl.core_rev(CoreDomain::Models),
        tbl.core_rev(CoreDomain::Quota),
        tbl.core_rev(CoreDomain::Settings),
        tbl.core_rev(CoreDomain::Agents),
        tbl.viewer_rev("human:alice", "channels"),
        tbl.viewer_rev("human:alice", "feed:main"),
    );

    // External window: 1 timestamp-only agent heartbeat + silent ui_read_markers + silent model +
    // silent quota_snapshot update (same PK, changed remaining_fraction) + silent skill.
    ext.commit_as(
        &owner,
        &[],
        &[CommitOp::PutNode {
            id: Some("agent:hb".into()),
            tags: vec![TAG_AGENT.into()],
            owner: owner.principal.clone(),
            body: json!({ "status": "idle", "last_heartbeat_ms": 2_000 }),
        }],
    )
    .unwrap();
    let alice = Caller::from_external("human:alice").unwrap();
    let pk = impromptu_swarm::read_marker_row_pk(&alice.principal, "main");
    ext.commit_as(
        &alice,
        &[],
        &[CommitOp::TablePut {
            table: TABLE_UI_READ_MARKERS.into(),
            pk: SqlVal::Text(pk.clone()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(pk)),
                ("principal".into(), SqlVal::Text(alice.principal.clone())),
                ("scope_key".into(), SqlVal::Text("main".into())),
                ("last_read_seq".into(), SqlVal::Int(9)),
            ]),
            actor: alice.principal.clone(),
            silent: true,
        }],
    )
    .unwrap();
    ext.table_put(&owner, &make_model("m-ext-2", "anthropic"), None, true)
        .unwrap();
    let qs2 = make_snap("snap-1", 1_000, 0.25);
    ext.table_put(&owner, &qs2, None, true).unwrap();
    let mut sk2 = sk;
    sk2.name = "sk-ext-2".into();
    ext.table_put(&owner, &sk2, None, true).unwrap();

    assert!(!tbl.is_in_memory_fresh(false, false));
    tbl.reconcile_store_sync(&store, None);
    assert_eq!(tbl.core_rev(CoreDomain::Models), pre_ext.0 + 1, "external silent model");
    assert_eq!(tbl.core_rev(CoreDomain::Quota), pre_ext.1 + 1, "external silent quota");
    assert_eq!(tbl.core_rev(CoreDomain::Settings), pre_ext.2 + 1, "external silent skill->settings");
    assert_eq!(tbl.core_rev(CoreDomain::Agents), pre_ext.3 + 1, "external silent skill->agents");
    assert_eq!(
        tbl.viewer_rev("human:alice", "channels"),
        pre_ext.4 + 1,
        "silent ui_read_markers mixed with heartbeat must still bump viewer channels"
    );
    assert_eq!(
        tbl.viewer_rev("human:alice", "feed:main"),
        pre_ext.5 + 1,
        "silent ui_read_markers mixed with heartbeat must still bump viewer feed:main"
    );
    assert_eq!(tbl.viewer_rev("human:bob", "channels"), 0);
}

#[test]
fn multi_event_batch_visibility_never_leaks_private_or_drops_public() {
    let raw = impromptu_store::in_memory_store();
    let tbl = DomainRevTable::standalone("default", PathBuf::from(":memory:"));
    let store = wrap_store_with_rev_table(&raw, Arc::clone(&tbl));
    tbl.seed_from_store_sync(&store, None);
    let owner = Caller::store();
    let mut rx = tbl.tx.subscribe();

    let visible_domains = |frames: &[DomainRevDelta], principal: &str| {
        let vh = viewer_principal_hash(principal);
        let mut out = BTreeSet::new();
        for f in frames {
            if let Some(raw_json) = f.to_sse_json_for(principal, &vh) {
                let v: Value = serde_json::from_str(&raw_json).unwrap();
                if let Some(obj) = v["revs"].as_object() {
                    out.extend(obj.keys().cloned());
                }
            }
        }
        out
    };
    let drain = |rx: &mut broadcast::Receiver<DomainRevDelta>| {
        let mut v = Vec::new();
        while let Ok(d) = rx.try_recv() {
            v.push(d);
        }
        v
    };

    // Repro A: single batch with Alice-private channel message + Bob-private task.
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("priv-alice-msg".into()),
                    tags: vec![
                        MESSAGE_TAG.into(),
                        "channel:alice-priv".into(),
                        "visibility:private".into(),
                    ],
                    owner: "human:alice".into(),
                    body: json!({
                        "channel": "alice-priv",
                        "text": "secret",
                        "visibility": "private",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("priv-bob-task".into()),
                    tags: vec![TAG_TASK.into(), "visibility:private".into()],
                    owner: "human:bob".into(),
                    body: json!({ "title": "bob secret task", "visibility": "private" }),
                },
            ],
        )
        .unwrap();
    let batch_a = drain(&mut rx);
    let alice_a = visible_domains(&batch_a, "human:alice");
    let bob_a = visible_domains(&batch_a, "human:bob");
    let charlie_a = visible_domains(&batch_a, "human:charlie");
    let agent_a = visible_domains(&batch_a, "agent:worker1");
    assert!(alice_a.contains("feed:alice-priv"), "alice must get feed:alice-priv: {alice_a:?}");
    assert!(!alice_a.contains("tasks"), "alice must not get bob's private tasks: {alice_a:?}");
    assert!(bob_a.contains("tasks"), "bob must get his private tasks: {bob_a:?}");
    assert!(!bob_a.contains("feed:alice-priv"), "bob must NEVER see feed:alice-priv: {bob_a:?}");
    assert!(charlie_a.is_empty(), "charlie must receive zero private domains: {charlie_a:?}");
    assert!(agent_a.is_empty(), "agent must receive zero private domains: {agent_a:?}");

    // Repro B: private state:noise + private Alice message + owner-only config + public task in
    // one atomic batch -> Bob and non-human agent STILL receive public `tasks` (never dropped),
    // Bob receives owner-only `settings` without `feed:alice-priv`, and agent never receives
    // owner-only `settings` or private `feed:alice-priv`.
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("state:swarm.task_dispatch.state".into()),
                    tags: vec!["visibility:private".into()],
                    owner: "human:alice".into(),
                    body: json!({ "tick": 1, "visibility": "private" }),
                },
                CommitOp::PutNode {
                    id: Some("priv-alice-msg-2".into()),
                    tags: vec![
                        MESSAGE_TAG.into(),
                        "channel:alice-priv".into(),
                        "visibility:private".into(),
                    ],
                    owner: "human:alice".into(),
                    body: json!({ "channel": "alice-priv", "text": "s2", "visibility": "private" }),
                },
                CommitOp::PutNode {
                    id: Some("config:owner-pref".into()),
                    tags: vec!["config".into(), "visibility:owner_only".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "visibility": "owner_only" }),
                },
                CommitOp::PutNode {
                    id: Some("pub-task-1".into()),
                    tags: vec![TAG_TASK.into()],
                    owner: owner.principal.clone(),
                    body: json!({ "title": "public task" }),
                },
            ],
        )
        .unwrap();
    let batch_b = drain(&mut rx);
    let alice_b = visible_domains(&batch_b, "human:alice");
    let bob_b = visible_domains(&batch_b, "human:bob");
    let agent_b = visible_domains(&batch_b, "agent:worker1");
    assert!(alice_b.contains("feed:alice-priv") && alice_b.contains("tasks") && alice_b.contains("settings"));
    assert!(bob_b.contains("tasks"), "bob must receive public tasks: {bob_b:?}");
    assert!(bob_b.contains("settings"), "human bob must receive owner_only settings: {bob_b:?}");
    assert!(!bob_b.contains("feed:alice-priv"), "bob must not see feed:alice-priv: {bob_b:?}");
    assert!(agent_b.contains("tasks"), "agent must receive public tasks: {agent_b:?}");
    assert!(!agent_b.contains("settings"), "agent must not see owner_only settings: {agent_b:?}");
    assert!(!agent_b.contains("feed:alice-priv"));
}

#[test]
fn diff_and_views_tags_prefixes_and_untracked_deletes_bump_domains() {
    let raw = impromptu_store::in_memory_store();
    let owner = Caller::new("human:owner");
    // Pre-insert an untracked node with custom ID before seeding so `NodeDeleted` hits fallback.
    raw.commit_as(
        &owner,
        &[],
        &[CommitOp::PutNode {
            id: Some("legacy-untracked-1".into()),
            tags: vec!["custom_item".into()],
            owner: owner.principal.clone(),
            body: json!({}),
        }],
    )
    .unwrap();

    let tbl = DomainRevTable::standalone("default", PathBuf::from(":memory:"));
    let store = wrap_store_with_rev_table(&raw, Arc::clone(&tbl));
    tbl.seed_from_store_sync(&store, None);

    for (id, tag) in [
        ("dsnap:c1", "diff_snapshot"),
        ("drev:c1", "diff_review"),
        ("dcmt-1", "diff_comment"),
        ("dtour:c1", "diff_tour"),
        ("dprog:c1", "diff_progress"),
    ] {
        let d0 = tbl.core_rev(CoreDomain::Diff);
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec![tag.into()],
                    owner: owner.principal.clone(),
                    body: json!({}),
                }],
            )
            .unwrap();
        assert_eq!(tbl.core_rev(CoreDomain::Diff), d0 + 1, "{id}/{tag} put");
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::DeleteNode {
                    id: id.into(),
                    actor: owner.principal.clone(),
                }],
            )
            .unwrap();
        assert_eq!(tbl.core_rev(CoreDomain::Diff), d0 + 2, "{id} delete");
    }

    for (id, tag) in [
        ("vc_1", "view_class"),
        ("vrev_1", "view_revision"),
        ("vi_1", "view_instance"),
        ("vrec_1", "view_record"),
        ("vann_1", "view_annotation"),
        ("vsf_1", "view_saved_filter"),
        ("vrol_1", "view_rollup"),
        ("vdj_1", "view_deletion_journal"),
        ("custom_v1", "view:scoped"),
    ] {
        let v0 = tbl.core_rev(CoreDomain::Views);
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec![tag.into()],
                    owner: owner.principal.clone(),
                    body: json!({}),
                }],
            )
            .unwrap();
        assert_eq!(tbl.core_rev(CoreDomain::Views), v0 + 1, "{id}/{tag} put");
    }

    // Untracked `NodeDeleted` bumps Views, Diff, Threads, Tasks, Inbox, Waiting, Channels, Tags.
    let (v0, d0, th0) = (
        tbl.core_rev(CoreDomain::Views),
        tbl.core_rev(CoreDomain::Diff),
        tbl.core_rev(CoreDomain::Threads),
    );
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteNode {
                id: "legacy-untracked-1".into(),
                actor: owner.principal.clone(),
            }],
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Views), v0 + 1);
    assert_eq!(tbl.core_rev(CoreDomain::Diff), d0 + 1);
    assert_eq!(tbl.core_rev(CoreDomain::Threads), th0 + 1);
}

#[test]
fn unwrapped_memory_store_latches_drained_seq_until_reconciled() {
    let raw = impromptu_store::in_memory_store();
    let tbl = DomainRevTable::standalone("default", PathBuf::from(":memory:"));
    tbl.seed_from_store_sync(&raw, None);
    assert!(tbl.is_in_memory_fresh(false, false));

    let owner = Caller::new("human:owner");
    raw.commit_as(
        &owner,
        &[],
        &[CommitOp::PutNode {
            id: Some("t-unwrapped".into()),
            tags: vec![TAG_TASK.into()],
            owner: owner.principal.clone(),
            body: json!({ "title": "unwrapped" }),
        }],
    )
    .unwrap();

    // Reader 1 drains `unwrapped_sub`; Reader 2 arriving before `reconcile_store_sync` finishes
    // must STILL observe `false` via `unwrapped_max_seq` (never a TOCTOU stale `304`).
    assert!(!tbl.is_in_memory_fresh(false, false), "first drain");
    assert!(
        !tbl.is_in_memory_fresh(false, false),
        "second check before reconcile must stay stale via latched unwrapped_max_seq"
    );

    let t0 = tbl.core_rev(CoreDomain::Tasks);
    tbl.reconcile_store_sync(&raw, None);
    assert_eq!(tbl.core_rev(CoreDomain::Tasks), t0 + 1);
    assert!(tbl.is_in_memory_fresh(false, false), "fresh after reconcile");
}

#[test]
fn concurrent_in_process_ensure_table_never_triggers_ddl_reset() {
    use impromptu_store::{ColSpec, ColType};
    use std::sync::atomic::AtomicBool;

    let raw = impromptu_store::in_memory_store();
    let tbl = DomainRevTable::standalone("default", PathBuf::from(":memory:"));
    let store = wrap_store_with_rev_table(&raw, Arc::clone(&tbl));
    tbl.seed_from_store_sync(&store, None);
    let feed0 = tbl.domain_rev("feed:main");
    let chreg0 = tbl.channel_registry_rev();
    let done = AtomicBool::new(false);

    std::thread::scope(|s| {
        let tailer = s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                tbl.reconcile_store_sync(&store, None);
            }
        });
        for i in 0..200 {
            store
                .ensure_table_spec(&TableSpec {
                    name: format!("ddl_race_tbl_{i}"),
                    primary_key: "id".into(),
                    columns: vec![ColSpec::new("id", ColType::Text)],
                    indexes: Vec::new(),
                    versioned: false,
                })
                .unwrap();
        }
        done.store(true, Ordering::Release);
        tailer.join().unwrap();
    });

    assert_eq!(tbl.ddl_reset_gen(), 0, "additive in-process DDL must not force bump-all");
    assert_eq!(tbl.domain_rev("feed:main"), feed0);
    assert_eq!(tbl.channel_registry_rev(), chreg0);
}

#[test]
fn reconcile_publishes_domain_rev_before_fresh_mirror() {
    use std::sync::atomic::AtomicBool;

    let raw = impromptu_store::in_memory_store();
    let tbl = DomainRevTable::standalone("default", PathBuf::from(":memory:"));
    tbl.seed_from_store_sync(&raw, None);
    let owner = Caller::new("human:owner");
    let base_seq = tbl.head_seq.load(Ordering::Acquire);
    let base_rev = tbl.core_rev(CoreDomain::Tasks);
    let done = AtomicBool::new(false);

    std::thread::scope(|s| {
        let reader = s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                let seen_seq = tbl.head_seq.load(Ordering::Acquire);
                let seen_rev = tbl.core_rev(CoreDomain::Tasks);
                assert!(
                    seen_rev.saturating_sub(base_rev) >= seen_seq.saturating_sub(base_seq),
                    "head_seq advanced to {seen_seq} (base {base_seq}) before Tasks rev {seen_rev} (base {base_rev})"
                );
            }
        });
        for i in 0..400 {
            raw.commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("t-order-{i}")),
                    tags: vec![TAG_TASK.into()],
                    owner: owner.principal.clone(),
                    body: json!({ "title": format!("task {i}") }),
                }],
            )
            .unwrap();
            tbl.reconcile_store_sync(&raw, None);
        }
        done.store(true, Ordering::Release);
        reader.join().unwrap();
    });

    assert_eq!(tbl.core_rev(CoreDomain::Tasks), base_rev + 400);
}

#[test]
fn brief_state_and_brief_note_rev_classification() {
    let mem = Store::from_backend(Arc::new(MemoryBackend::new()));
    let tbl = DomainRevTable::standalone("default", PathBuf::from("memory"));
    let store = wrap_store_with_rev_table(&mem, Arc::clone(&tbl));
    tbl.seed_from_store_sync(&store, None);
    let owner = human_caller();
    let alice = Caller::from_external("human:alice").unwrap();
    let cos = Caller::agent("cos").unwrap();
    let baseline: Vec<(&str, u64)> =
        primary_ui_domains().into_iter().map(|d| (d, tbl.domain_rev(d))).collect();

    // Direct caller-scoped swarm.brief state bumps only alice's viewer overlay.
    let alice_id =
        crate::brief_rpc::brief_state_node_id("human:alice", "default", "human:alice").unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(alice_id),
                tags: vec!["state".into()],
                owner: alice.principal.clone(),
                body: json!({ "schema_version": 1, "viewer_principal": "human:alice" }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.viewer_rev("human:alice", "brief"), 1);
    assert_eq!(tbl.viewer_rev("human:bob", "brief"), 0);
    assert_eq!(tbl.viewer_rev("human:owner", "brief"), 0);

    // Proxy-scoped human:owner swarm.brief state routes to viewer_principal when present.
    let proxy_id =
        crate::brief_rpc::brief_state_node_id("human:owner", "default", "human:bob").unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some(proxy_id.clone()),
                tags: vec!["state".into()],
                owner: owner.principal.clone(),
                body: json!({ "schema_version": 1, "viewer_principal": "human:bob" }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.viewer_rev("human:bob", "brief"), 1);
    assert_eq!(tbl.viewer_rev("human:owner", "brief"), 0);
    assert_eq!(
        classify_viewer_state_node(&proxy_id, None),
        Some(("human:owner".to_string(), vec!["brief".to_string()]))
    );

    // brief_note bumps plugin:swarm:brief and tags without bumping primary chat/task domains.
    let tags_before = tbl.core_rev(CoreDomain::Tags);
    store
        .commit_as(
            &cos,
            &[],
            &[CommitOp::PutNode {
                id: Some("bn-rev-1".into()),
                tags: vec![impromptu_swarm::BRIEF_NOTE_NODE_KIND.into()],
                owner: cos.principal.clone(),
                body: json!({ "summary": "Quiet morning.", "as_of_ms": 1_000 }),
            }],
        )
        .unwrap();
    assert_eq!(tbl.domain_rev(&plugin_domain("swarm", "brief")), 1);
    assert!(tbl.core_rev(CoreDomain::Tags) > tags_before);
    for (dom, prev) in baseline {
        assert_eq!(tbl.domain_rev(dom), prev, "unexpected bump on {dom}");
    }
}

#[test]
fn models_churn_isolated_from_settings_while_provider_and_config_edits_bump() {
    use impromptu_models::Model;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("models_settings_iso.db");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[ui]\ncolor_scheme = \"dark\"\n").unwrap();
    let cfg = ServerConfig::new(&db).with_config_path(&cfg_path);

    let raw = open_store_path(&db).unwrap();
    raw.ensure_table(&Model::SCHEMA).unwrap();
    let provider_spec = TableSpec {
        name: "model_providers".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("enabled", ColType::Bool),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    raw.ensure_table_spec(&provider_spec).unwrap();
    let tbl = DomainRevTable::standalone("default", db.clone());
    let store = wrap_store_with_rev_table(&raw, Arc::clone(&tbl));
    tbl.seed_from_store_sync(&store, Some(&cfg));
    let owner = human_caller();

    let make_model = |id: &str, prov: &str| -> Model {
        serde_json::from_value(json!({ "id": id, "provider": prov, "available": true })).unwrap()
    };

    // 1. In-process silent AND non-silent `models` writes bump `models` only, never `settings`.
    let (m0, s0) = (tbl.core_rev(CoreDomain::Models), tbl.core_rev(CoreDomain::Settings));
    store.table_put(&owner, &make_model("m-1", "openai"), None, true).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Models), m0 + 1);
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0, "silent models write must not bump settings");

    store.table_put(&owner, &make_model("m-2", "openai"), None, false).unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Models), m0 + 2);
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0, "non-silent models write must not bump settings");

    // 2. Redundant `reconcile_store_sync` when already fresh skips scanning under `reconcile_gate`.
    let runs_before = tbl.reconcile_runs.load(Ordering::Relaxed);
    tbl.reconcile_store_sync(&store, Some(&cfg));
    assert_eq!(tbl.reconcile_runs.load(Ordering::Relaxed), runs_before);

    // 3. Out-of-process silent `models` write bumps `models` only, never `settings`.
    let ext = open_store_path(&db).unwrap();
    ext.ensure_table(&Model::SCHEMA).unwrap();
    ext.table_put(&owner, &make_model("m-ext", "anthropic"), None, true).unwrap();
    assert!(!tbl.is_in_memory_fresh(false, false));
    tbl.reconcile_store_sync(&store, Some(&cfg));
    assert_eq!(tbl.core_rev(CoreDomain::Models), m0 + 3);
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0, "external silent models write must not bump settings");
    let runs_after_ext = tbl.reconcile_runs.load(Ordering::Relaxed);
    assert_eq!(runs_after_ext, runs_before + 1);
    tbl.reconcile_store_sync(&store, Some(&cfg));
    assert_eq!(tbl.reconcile_runs.load(Ordering::Relaxed), runs_after_ext);

    // 4. `catalog` table op stays isolated from `settings`; `model_providers` bumps both.
    let mut bumps = PendingBumps::default();
    {
        let st = lock_or_recover(&tbl.state);
        classify_non_viewer_table_op(&st, "catalog", "c-1", &mut bumps);
    }
    assert!(bumps.core.contains(&CoreDomain::Models));
    assert!(!bumps.core.contains(&CoreDomain::Settings));

    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::TablePut {
                table: "model_providers".into(),
                pk: SqlVal::Text("openai".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("openai".into())),
                    ("enabled".into(), SqlVal::Bool(false)),
                ]),
                actor: owner.principal.clone(),
                silent: false,
            }],
        )
        .unwrap();
    assert_eq!(tbl.core_rev(CoreDomain::Models), m0 + 4);
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0 + 1, "model_providers edit must bump settings");

    // 5. On-disk config-only edit bumps `settings` and restores `is_in_memory_fresh` without DB change.
    std::fs::write(&cfg_path, "[ui]\ncolor_scheme = \"light\"\n").unwrap();
    assert!(!tbl.is_in_memory_fresh(false, true));
    tbl.reconcile_store_sync(&store, Some(&cfg));
    assert_eq!(tbl.core_rev(CoreDomain::Settings), s0 + 2, "config.toml edit must bump settings");
    assert!(tbl.is_in_memory_fresh(false, true), "cfg-only reconcile must refresh fast_cfg_meta");
}
