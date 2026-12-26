//! Unit tests for `ui/src/api_tasks.rs`.

use super::*;
use crate::tasks_cache::{TasksCacheKey, TasksValidateInput};
use crate::device_auth::{
    DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS,
};
use agent_test_common::http::raw_http;
use impromptu_store::{human_caller, in_memory_store, open_store_path, Handle, NodePutReq};
use impromptu_tasks::{
    BlockedKind, EDGE_KIND_SUBTASK_OF, TAG_CANCELLED, TAG_CIRCUIT_OPEN, TAG_PARKED,
};
use serde_json::json;

fn put_node(store: &Store, id: &str, tags: &[&str], body: Value) {
    store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(id.to_string()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                body,
                expected_version: None,
            },
        )
        .unwrap();
}

async fn pair_device_bearer(
    addr: std::net::SocketAddr,
    auth_dir: &std::path::Path,
    instance_id: &str,
    scope: DeviceScope,
    label: &str,
) -> String {
    let cli_store = DeviceAuthStore::open(auth_dir).unwrap();
    let offer = cli_store
        .start_pairing(PairStartInput {
            principal: "human:owner".into(),
            scope,
            label: Some(label.into()),
            ttl_secs: DEFAULT_PAIR_TTL_SECS,
            base_url: None,
            instance_id: instance_id.to_string(),
        })
        .unwrap();
    let resp = raw_http(
        addr,
        "POST",
        "/api/auth/pair/exchange",
        &[("Content-Type", "application/json")],
        Some(&json!({ "code": offer.code, "platform": "android" }).to_string()),
    )
    .await;
    assert_eq!(resp.status, 200, "pair exchange failed: {}", resp.body());
    let body: Value = serde_json::from_str(resp.body()).unwrap();
    format!("Bearer {}", body["access_token"].as_str().unwrap())
}

#[tokio::test]
async fn tasks_summary_route_covers_empty_populated_multistore_config_and_auth() {
    let tmp = tempfile::tempdir().unwrap();
    let primary_dir = tmp.path().join("primary");
    let secondary_dir = tmp.path().join("secondary");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&primary_dir).unwrap();
    std::fs::create_dir_all(&secondary_dir).unwrap();
    let primary_db = primary_dir.join("store.db");
    let secondary_db = secondary_dir.join("store.db");
    let cfg_path = tmp.path().join("config.toml");

    let primary = open_store_path(&primary_db).unwrap();
    let secondary = open_store_path(&secondary_db).unwrap();

    let static_tok = "tasks-summary-static-secret";
    let static_hdr = format!("Bearer {static_tok}");
    let mut cfg = ServerConfig::new(&primary_db).with_store("secondary", &secondary_db);
    cfg.port = 0;
    cfg.poll_ms = 25;
    cfg.auth_token = Some(static_tok.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.config_path = Some(cfg_path.clone());
    let srv = crate::start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Unauthenticated requests fail closed with 401.
    let unauth = raw_http(addr, "GET", "/api/tasks/summary", &[], None).await;
    assert_eq!(unauth.status, 401, "{}", unauth.body());

    // Both owner and read_only device tokens can GET; read_only cannot POST.
    let hello: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/hello", &[], None).await.body())
            .unwrap();
    let instance_id = hello["instance_id"].as_str().unwrap();
    let owner_hdr =
        pair_device_bearer(addr, &auth_dir, instance_id, DeviceScope::Owner, "Owner").await;
    let ro_hdr =
        pair_device_bearer(addr, &auth_dir, instance_id, DeviceScope::ReadOnly, "Viewer").await;

    let empty_resp = raw_http(
        addr,
        "GET",
        "/api/tasks/summary",
        &[("Authorization", &ro_hdr)],
        None,
    )
    .await;
    assert_eq!(empty_resp.status, 200, "{}", empty_resp.body());
    let empty: Value = serde_json::from_str(empty_resp.body()).unwrap();
    assert_eq!(empty["ok"], true);
    assert_eq!(empty["store_id"], "default");
    assert_eq!(empty["count"], 0);
    assert_eq!(empty["display"], "");
    assert_eq!(empty["hidden"], true);
    assert_eq!(empty["preset"], "in_progress");
    assert_eq!(empty["tone"], "accent");
    assert_eq!(empty["cap"], 99);
    assert_eq!(empty["aria_label"], "Tasks");
    assert_eq!(empty["in_progress_count"], 0);
    assert_eq!(empty["blocked_count"], 0);
    assert_eq!(empty["needs_decision_count"], 0);
    assert_eq!(empty["attention_count"], 0);
    assert_eq!(empty["proposal_count"], 0);
    assert_eq!(empty["active_count"], 0);
    assert_eq!(empty["open_count"], 0);
    assert_eq!(empty["truncated"], false);

    let ro_post = raw_http(
        addr,
        "POST",
        "/api/tasks/summary",
        &[("Authorization", &ro_hdr)],
        None,
    )
    .await;
    assert_eq!(ro_post.status, 403, "{}", ro_post.body());

    // Populate primary store: parent + child linked via subtask_of (untagged parent so edge
    // loading is exercised; no double-count), owner-blocked, circuit-open blocked, active,
    // todo, done, archived, superseded, and proposals.
    put_node(
        &primary,
        "parent-1",
        &[TAG_TASK, TaskStatus::NeedsDecision.tag()],
        json!({ "title": "Parent", "status": TaskStatus::NeedsDecision.as_str() }),
    );
    put_node(
        &primary,
        "child-1",
        &[TAG_TASK, TaskStatus::NeedsDecision.tag()],
        json!({ "title": "Child decision", "status": TaskStatus::NeedsDecision.as_str() }),
    );
    primary
        .edge_put_kind(
            &human_caller(),
            "child-1",
            &Handle::parse("node:parent-1").unwrap(),
            EDGE_KIND_SUBTASK_OF,
        )
        .unwrap();
    put_node(
        &primary,
        "t-owner",
        &[TAG_TASK, TaskStatus::Blocked.tag()],
        json!({
            "title": "Owner blocked",
            "status": TaskStatus::Blocked.as_str(),
            "blocked_kind": BlockedKind::Owner.as_str(),
        }),
    );
    put_node(
        &primary,
        "t-circuit",
        &[TAG_TASK, TaskStatus::Blocked.tag(), TAG_CIRCUIT_OPEN],
        json!({ "title": "Circuit open", "status": TaskStatus::Blocked.as_str() }),
    );
    put_node(
        &primary,
        "t-blocked-parked",
        &[TAG_TASK, TaskStatus::Blocked.tag(), TAG_PARKED],
        json!({ "title": "Parked blocked", "status": TaskStatus::Blocked.as_str() }),
    );
    put_node(
        &primary,
        "t-blocked-cancelled",
        &[TAG_TASK, TaskStatus::Blocked.tag(), TAG_CANCELLED],
        json!({ "title": "Cancelled blocked", "status": TaskStatus::Blocked.as_str() }),
    );
    put_node(
        &primary,
        "t-active",
        &[TAG_TASK, TaskStatus::InProgress.tag()],
        json!({ "title": "Active", "status": TaskStatus::InProgress.as_str() }),
    );
    put_node(
        &primary,
        "t-review",
        &[TAG_TASK, TaskStatus::InReview.tag()],
        json!({ "title": "Review", "status": TaskStatus::InReview.as_str() }),
    );
    put_node(
        &primary,
        "t-todo",
        &[TAG_TASK, TaskStatus::Todo.tag()],
        json!({ "title": "Todo", "status": TaskStatus::Todo.as_str() }),
    );
    put_node(
        &primary,
        "t-done",
        &[TAG_TASK, TaskStatus::Done.tag()],
        json!({ "title": "Done", "status": TaskStatus::Done.as_str() }),
    );
    put_node(
        &primary,
        "t-archived",
        &[TAG_TASK, TaskStatus::Archived.tag()],
        json!({ "title": "Archived", "status": TaskStatus::Archived.as_str() }),
    );
    put_node(
        &primary,
        "t-superseded",
        &[TAG_TASK, TaskStatus::NeedsDecision.tag(), TAG_SUPERSEDED],
        json!({ "title": "Superseded", "status": TaskStatus::NeedsDecision.as_str() }),
    );
    put_node(
        &primary,
        "prop-pending",
        &[TAG_TASK_PROPOSAL, "status:pending"],
        json!({ "title": "Group A" }),
    );
    put_node(
        &primary,
        "prop-accepted",
        &[TAG_TASK_PROPOSAL, "status:accepted"],
        json!({ "title": "Group B" }),
    );

    // Populate secondary store independently.
    put_node(
        &secondary,
        "sec-1",
        &[TAG_TASK, TaskStatus::InProgress.tag()],
        json!({ "title": "Secondary active", "status": TaskStatus::InProgress.as_str() }),
    );

    let pop_resp = raw_http(
        addr,
        "GET",
        "/api/tasks/summary?store_id=default",
        &[("Authorization", &owner_hdr)],
        None,
    )
    .await;
    assert_eq!(pop_resp.status, 200, "{}", pop_resp.body());
    let pop: Value = serde_json::from_str(pop_resp.body()).unwrap();
    // Default in_progress: t-active = 1 (t-review excluded); blocked: t-owner + t-circuit = 2
    // (t-blocked-parked & t-blocked-cancelled excluded).
    assert_eq!(pop["preset"], "in_progress");
    assert_eq!(pop["tone"], "accent");
    assert_eq!(pop["count"], 1);
    assert_eq!(pop["display"], "1");
    assert_eq!(pop["hidden"], false);
    assert_eq!(pop["aria_label"], "Tasks · 1 in progress");
    assert_eq!(pop["in_progress_count"], 1);
    assert_eq!(pop["blocked_count"], 2);
    // needs_decision: child-1 + t-owner + prop-pending = 3 (parent-1 & t-superseded excluded).
    assert_eq!(pop["needs_decision_count"], 3);
    // attention adds t-circuit = 4.
    assert_eq!(pop["attention_count"], 4);
    assert_eq!(pop["proposal_count"], 1);
    // active leaves: t-active + t-review = 2.
    assert_eq!(pop["active_count"], 2);
    // open leaves: child-1, t-owner, t-circuit, t-blocked-parked, t-blocked-cancelled, t-active, t-review, t-todo = 8.
    assert_eq!(pop["open_count"], 8);
    assert!(pop.get("custom_count").is_none());
    assert_eq!(pop["truncated"], false);

    // Secondary store isolation, unknown store_id (404), malformed store_id (400).
    let sec_resp = raw_http(
        addr,
        "GET",
        "/api/tasks/summary?store_id=secondary",
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(sec_resp.status, 200, "{}", sec_resp.body());
    let sec: Value = serde_json::from_str(sec_resp.body()).unwrap();
    assert_eq!(sec["store_id"], "secondary");
    assert_eq!(sec["count"], 1);
    assert_eq!(sec["in_progress_count"], 1);
    assert_eq!(sec["blocked_count"], 0);
    assert_eq!(sec["active_count"], 1);
    assert_eq!(sec["open_count"], 1);

    let missing = raw_http(
        addr,
        "GET",
        "/api/tasks/summary?store_id=no_such_store",
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(missing.status, 404, "{}", missing.body());

    let bad_sid = raw_http(
        addr,
        "GET",
        "/api/tasks/summary?store_id=bad/id",
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(bad_sid.status, 400, "{}", bad_sid.body());

    // [plugins.tasks.badge] config is honored (including custom terminal statuses & cap).
    std::fs::write(
        &cfg_path,
        "[plugins.tasks.badge]\npreset = \"custom\"\nstatuses = [\"done\", \"archived\"]\ncap = 1\ntone = \"ok\"\n",
    )
    .unwrap();
    let custom_resp = raw_http(
        addr,
        "GET",
        "/api/tasks/summary",
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(custom_resp.status, 200, "{}", custom_resp.body());
    let custom: Value = serde_json::from_str(custom_resp.body()).unwrap();
    assert_eq!(custom["preset"], "custom");
    assert_eq!(custom["count"], 2);
    assert_eq!(custom["custom_count"], 2);
    assert_eq!(custom["display"], "1+");
    assert_eq!(custom["tone"], "ok");
    assert_eq!(custom["open_count"], 8);

    // Disabled plugin returns 200 with hidden zero counts.
    std::fs::write(&cfg_path, "[plugins.tasks]\nenabled = false\n").unwrap();
    let disabled_resp = raw_http(
        addr,
        "GET",
        "/api/tasks/summary",
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(disabled_resp.status, 200, "{}", disabled_resp.body());
    let disabled: Value = serde_json::from_str(disabled_resp.body()).unwrap();
    assert_eq!(disabled["count"], 0);
    assert_eq!(disabled["in_progress_count"], 0);
    assert_eq!(disabled["blocked_count"], 0);
    assert_eq!(disabled["hidden"], true);
    assert_eq!(disabled["open_count"], 0);

    // Invalid [plugins.tasks.badge] config fails closed (500), never silently defaulting.
    std::fs::write(&cfg_path, "[plugins.tasks.badge]\ncap = 0\n").unwrap();
    let invalid_resp = raw_http(
        addr,
        "GET",
        "/api/tasks/summary",
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(invalid_resp.status, 500, "{}", invalid_resp.body());

    srv.shutdown().await;
}

#[test]
fn tasks_summary_paginates_past_500_and_reports_truncation_at_cap() {
    let store = in_memory_store();
    let total = 505;
    for i in 0..total {
        put_node(
            &store,
            &format!("t-{i:04}"),
            &[TAG_TASK, TaskStatus::Todo.tag()],
            json!({ "title": format!("Task {i}"), "status": TaskStatus::Todo.as_str() }),
        );
    }
    let cfg = TasksConfig::default();

    let full = compute_tasks_summary(&store, "default".into(), &cfg, MAX_SUMMARY_TAG_ENTRIES)
        .unwrap();
    assert_eq!(full.open_count, total);
    assert!(!full.badge.truncated);

    let exact = compute_tasks_summary(&store, "default".into(), &cfg, total).unwrap();
    assert_eq!(exact.open_count, total);
    assert!(!exact.badge.truncated);

    let capped = compute_tasks_summary(&store, "default".into(), &cfg, total - 3).unwrap();
    assert_eq!(capped.open_count, total - 3);
    assert!(capped.badge.truncated);
}

fn compute_tasks_summary(
    store: &Store,
    store_id: String,
    tasks_cfg: &TasksConfig,
    max_entries: usize,
) -> Result<TasksSummaryResponse, String> {
    compute_tasks_summary_with_ctx(
        store,
        store_id,
        tasks_cfg,
        max_entries,
        None,
        &ViewerIdentity::default(),
        now_unix_ms(),
    )
    .map(|computed| computed.envelope.summary)
}

fn header_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
    raw_headers.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn make_plugin_record(
    name: &str,
    path: &str,
    enabled: bool,
) -> impromptu_services::plugin_bridge::PluginRecord {
    impromptu_services::plugin_bridge::PluginRecord {
        name: name.to_string(),
        path: path.to_string(),
        enabled,
        removed: false,
        source: "config".to_string(),
        plugin_version: None,
        description: String::new(),
        capabilities: json!({}),
        widgets_count: 0,
        layouts_count: 0,
        tools_count: 0,
        skills_count: 0,
        manifest_error: None,
    }
}

fn write_plugin_manifest(dir: &Path, body: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let manifest = dir.join("plugin.toml");
    std::fs::write(&manifest, body).unwrap();
    manifest
}

#[tokio::test]
async fn tasks_cache_handles_heartbeats_after_cursor_mutations_and_prune() {
    use crate::flywheel_index::{BINDING_TAG, EVENT_BATCH_PEELED};
    use crate::tasks_cache::stats_for_store;
    use impromptu_models::QUOTA_UPDATED_EVENT;
    use impromptu_services::plugin_bridge::PLUGIN_STATUS_EVENT_KIND;
    use impromptu_store::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_swarm::{
        EDGE_KIND_WORKING_ON, EVENT_WAIT_OPENED, EVENT_WAKE_DELIVER, TAG_ACTOR, TAG_AGENT,
        TAG_GOAL,
    };
    use impromptu_tasks::TAG_REVIEW;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let store = open_store_path(&db_path).unwrap();

    let now = now_unix_ms();
    put_node(
        &store,
        "t-stall",
        &[TAG_TASK, TaskStatus::InProgress.tag()],
        json!({
            "title": "Stalled task",
            "status": TaskStatus::InProgress.as_str(),
            "dispatched_worker": "worker-stalled",
            "updated_at_ms": now - 2_400_000,
            "active_form_at_ms": now - 2_400_000,
        }),
    );
    put_node(
        &store,
        "agent:worker-stalled",
        &[TAG_ACTOR, TAG_AGENT],
        json!({
            "heartbeat_ms": now - 2_000,
            "meta": { "active_turn": true, "active_tool": "read_file" },
        }),
    );
    let stalled_worker = Caller::agent("worker-stalled").unwrap();
    store
        .edge_put_kind(
            &stalled_worker,
            "agent:worker-stalled",
            &Handle::Node("t-stall".into()),
            EDGE_KIND_WORKING_ON,
        )
        .unwrap();
    store
        .ensure_table_spec(&TableSpec {
            name: "misc_cache_notes".into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: Vec::new(),
            versioned: false,
        })
        .unwrap();

    let mut cfg = ServerConfig::new(&db_path);
    cfg.port = 0;
    cfg.poll_ms = 25;
    cfg.config_path = Some(cfg_path);
    let srv = crate::start_server(cfg).await.unwrap();
    let addr = srv.addr();
    // Let background startup prewarm (which creates `plugins`/`models`/`skill_paths`, bumps
    // `schema_version`, and warms `ChromeSummary`) finish before asserting exact build counts.
    for _ in 0..20 {
        if raw_http(addr, "GET", "/readyz", &[], None).await.status == 200 {
            break;
        }
    }
    assert_eq!(raw_http(addr, "GET", "/api/plugins", &[], None).await.status, 200);
    let mut prev_stamp = crate::services::db_file_stamp(&db_path);
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let cur = crate::services::db_file_stamp(&db_path);
        if cur == prev_stamp {
            break;
        }
        prev_stamp = cur;
    }
    let list_url = "/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500";
    let sum_url = "/api/tasks/summary";
    let base_builds = stats_for_store(&db_path).builds;

    // Cold builds set ETag and `Cache-Control: private, no-cache`.
    let r_list = raw_http(addr, "GET", list_url, &[], None).await;
    assert_eq!(r_list.status, 200, "{}", r_list.body());
    assert_eq!(header_val(&r_list.headers, "cache-control"), Some("private, no-cache"));
    let list_etag = header_val(&r_list.headers, "etag").expect("list etag").to_string();
    let list_json: Value = serde_json::from_str(r_list.body()).unwrap();
    assert_eq!(list_json["tasks"][0]["attention"], Value::Null);
    assert_eq!(list_json["tasks"][0]["auto_handling"]["kind"], "long_running");
    assert_eq!(list_json["tasks"][0]["auto_handling"]["stall"]["actor_state"], "working");
    assert_eq!(list_json["tasks"][0]["auto_handling"]["stall"]["actor_tool"], "read_file");

    let r_sum = raw_http(addr, "GET", sum_url, &[], None).await;
    assert_eq!(r_sum.status, 200, "{}", r_sum.body());
    assert_eq!(header_val(&r_sum.headers, "cache-control"), Some("private, no-cache"));
    let sum_etag = header_val(&r_sum.headers, "etag").expect("summary etag").to_string();
    let sum_json: Value = serde_json::from_str(r_sum.body()).unwrap();
    assert_eq!(sum_json["needs_you_counts"]["stalled"], 0);

    // Unchanged db_file_stamp -> fast hit (0 rebuilds) and 304 on If-None-Match.
    let s0 = stats_for_store(&db_path);
    assert_eq!(s0.builds, base_builds + 2);
    let r_304 = raw_http(addr, "GET", list_url, &[("If-None-Match", &list_etag)], None).await;
    assert_eq!(r_304.status, 304);
    assert_eq!(header_val(&r_304.headers, "cache-control"), Some("private, no-cache"));
    assert!(r_304.body().is_empty());
    let s1 = stats_for_store(&db_path);
    assert_eq!(s1.builds, base_builds + 2, "unchanged store must hit cache: s0={s0:?} s1={s1:?}");
    assert!(s1.fast_hits > s0.fast_hits);

    // Ignorable events: non-stalled agent heartbeat, wake cursor, blob, lock, non-plugins table,
    // wake/quota/plugin.status notifications -> 0 rebuilds, 304 on both endpoints.
    put_node(
        &store,
        "agent:worker-other",
        &[TAG_ACTOR, TAG_AGENT, "tasks", "flywheel"],
        json!({ "heartbeat_ms": now_unix_ms() }),
    );
    put_node(
        &store,
        "state:human:owner:swarm.attention.wake",
        &["state"],
        json!({ "cursor": 42 }),
    );
    // `state:store:*` cannot be committed by an external RPC caller (reserved `store` principal),
    // so verify the allowlist directly for internal `state:store:*` and top-level `state:*` keys.
    let state_put = |target: &str| impromptu_store::StoreEvent {
        seq: 1,
        kind: impromptu_store::backend::StoreEventKind::NodePut.as_str().into(),
        actor: "store".into(),
        target: target.into(),
        payload: json!({ "id": target, "tags": ["state"] }),
        created_at: now,
        client_op_id: None,
    };
    let no_watch = BTreeSet::new();
    assert!(crate::tasks_cache::is_tasks_cache_ignorable_event(
        &state_put("state:store:swarm.attention.wake"),
        &no_watch,
    ));
    for relevant in [
        "state:store:flywheel.merge_train.state",
        "state:store:flywheel.promote_train.state",
        "state:store:tasks.cursor",
        "state:flywheel:cursor",
        "state:tasks:cursor",
    ] {
        assert!(
            !crate::tasks_cache::is_tasks_cache_ignorable_event(&state_put(relevant), &no_watch),
            "{relevant} must not be ignored",
        );
    }
    put_node(&store, "blob:abc123", &["blob_ref"], json!({ "size": 10 }));
    put_node(&store, "lock-task-99", &["lock"], json!({ "holder": "agent:worker-other" }));
    store.node_delete(&human_caller(), "lock-task-99", None).unwrap();
    store
        .commit(
            &[],
            &[
                CommitOp::TablePut {
                    table: "misc_cache_notes".into(),
                    pk: SqlVal::Text("n1".into()),
                    values: BTreeMap::from([("id".into(), SqlVal::Text("n1".into()))]),
                    actor: "human:owner".into(),
                    silent: false,
                },
                CommitOp::EmitEvent {
                    kind: EVENT_WAKE_DELIVER.into(),
                    actor: "human:owner".into(),
                    target: "agent:lead".into(),
                    payload: json!({}),
                },
                CommitOp::EmitEvent {
                    kind: QUOTA_UPDATED_EVENT.into(),
                    actor: "human:owner".into(),
                    target: "quota".into(),
                    payload: json!({}),
                },
                CommitOp::EmitEvent {
                    kind: PLUGIN_STATUS_EVENT_KIND.into(),
                    actor: "human:owner".into(),
                    target: "node:plugin_status".into(),
                    payload: json!({ "name": "tape", "state": "running" }),
                },
            ],
        )
        .unwrap();

    let r_list_hb = raw_http(addr, "GET", list_url, &[("If-None-Match", &list_etag)], None).await;
    let r_sum_hb = raw_http(addr, "GET", sum_url, &[("If-None-Match", &sum_etag)], None).await;
    assert_eq!(r_list_hb.status, 304);
    assert_eq!(r_sum_hb.status, 304);
    let s2 = stats_for_store(&db_path);
    assert_eq!(s2.builds, base_builds + 2, "ignorable events must not rebuild: {s2:?}");
    assert!(s2.fast_hits + s2.event_hits >= s1.fast_hits + s1.event_hits + 2, "s1={s1:?} s2={s2:?}");

    // Silent out-of-band SQLite write (same `db_file_stamp` bump with unchanged `head_seq` as a
    // daemon-side `advance_after_cursor`, which `RpcStoreBackend` does not forward over RPC)
    // must re-validate via Snapshot and hit with 0 rebuilds.
    let head = store.head_seq().unwrap();
    let stamp_before = crate::services::db_file_stamp(&db_path);
    store
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "misc_cache_notes".into(),
                pk: SqlVal::Text("n2-silent".into()),
                values: BTreeMap::from([("id".into(), SqlVal::Text("n2-silent".into()))]),
                actor: "human:owner".into(),
                silent: true,
            }],
        )
        .unwrap();
    assert_eq!(store.head_seq().unwrap(), head);
    assert_ne!(crate::services::db_file_stamp(&db_path), stamp_before);
    let r_after = raw_http(addr, "GET", list_url, &[("If-None-Match", &list_etag)], None).await;
    assert_eq!(r_after.status, 304);
    let s3 = stats_for_store(&db_path);
    assert_eq!(s3.builds, base_builds + 2, "silent same-head_seq write must not rebuild: {s3:?}");
    assert!(s3.fast_hits + s3.event_hits > s2.fast_hits + s2.event_hits, "s2={s2:?} s3={s3:?}");

    // Watched stall-candidate actor status/tool change invalidates both `/api/tasks/summary` and
    // `/api/tasks` (preserving `needs_you_counts.stalled` consistency), settling back to `304`.
    put_node(
        &store,
        "agent:worker-stalled",
        &[TAG_ACTOR, TAG_AGENT],
        json!({
            "heartbeat_ms": now_unix_ms(),
            "meta": { "active_turn": true, "active_tool": "edit_file" },
        }),
    );
    let r_sum_st = raw_http(addr, "GET", sum_url, &[("If-None-Match", &sum_etag)], None).await;
    assert_eq!(r_sum_st.status, 200);
    let sum_st_etag = header_val(&r_sum_st.headers, "etag").unwrap().to_string();
    assert_ne!(sum_st_etag, sum_etag);
    assert_eq!(stats_for_store(&db_path).builds, base_builds + 3);
    assert_eq!(
        raw_http(addr, "GET", sum_url, &[("If-None-Match", &sum_st_etag)], None).await.status,
        304
    );
    assert_eq!(stats_for_store(&db_path).builds, base_builds + 3);
    let r_list_st = raw_http(addr, "GET", list_url, &[("If-None-Match", &list_etag)], None).await;
    assert_eq!(r_list_st.status, 200);
    let st_json: Value = serde_json::from_str(r_list_st.body()).unwrap();
    assert_eq!(st_json["tasks"][0]["auto_handling"]["stall"]["actor_tool"], "edit_file");
    let mut builds = stats_for_store(&db_path).builds;
    assert_eq!(builds, base_builds + 4);

    // Every task-relevant mutation class immediately invalidates `/api/tasks`.
    type MutationCase<'a> = (&'a str, Box<dyn FnOnce() + 'a>);
    let mutations: Vec<MutationCase<'_>> = vec![
        (
            "task",
            Box::new(|| {
                put_node(
                    &store,
                    "t-new",
                    &[TAG_TASK, TaskStatus::Todo.tag()],
                    json!({ "title": "New", "status": TaskStatus::Todo.as_str() }),
                );
            }),
        ),
        (
            "goal",
            Box::new(|| {
                put_node(&store, "goal-1", &[TAG_GOAL], json!({ "title": "Legacy goal" }));
            }),
        ),
        (
            "inbox",
            Box::new(|| {
                put_node(
                    &store,
                    "inbox-1",
                    &[INBOX_NODE_KIND],
                    json!({ "kind": "input_request", "status": "pending", "prompt": "ok?" }),
                );
            }),
        ),
        (
            "review",
            Box::new(|| {
                put_node(
                    &store,
                    "node-rev-1",
                    &[TAG_REVIEW],
                    json!({ "task_id": "t-new", "verdict": "approve", "reviewer": "agent:rev" }),
                );
            }),
        ),
        (
            "proposal",
            Box::new(|| {
                put_node(
                    &store,
                    "prop-1",
                    &[TAG_TASK_PROPOSAL, "status:pending"],
                    json!({ "title": "Group" }),
                );
            }),
        ),
        (
            "binding",
            Box::new(|| {
                put_node(
                    &store,
                    "flywheel_binding:b1",
                    &[BINDING_TAG, "triage:pending"],
                    json!({
                        "binding_id": "flywheel_binding:b1",
                        "title": "Triage item",
                        "triage_state": { "state": "pending" },
                    }),
                );
            }),
        ),
        (
            "train-state",
            Box::new(|| {
                put_node(
                    &store,
                    "state:human:owner:flywheel.merge_train.state",
                    &["state"],
                    json!({ "active_prep": null }),
                );
            }),
        ),
        (
            "edge",
            Box::new(|| {
                store
                    .edge_put_kind(
                        &human_caller(),
                        "t-new",
                        &Handle::Node("t-stall".into()),
                        EDGE_KIND_SUBTASK_OF,
                    )
                    .unwrap();
            }),
        ),
        (
            "wait.opened",
            Box::new(|| {
                store
                    .commit(
                        &[],
                        &[CommitOp::EmitEvent {
                            kind: EVENT_WAIT_OPENED.into(),
                            actor: "agent:lead".into(),
                            target: "t-new".into(),
                            payload: json!({ "wait_target": "human:owner", "reason": "check" }),
                        }],
                    )
                    .unwrap();
            }),
        ),
        (
            "flywheel.batch.peeled",
            Box::new(|| {
                store
                    .commit(
                        &[],
                        &[CommitOp::EmitEvent {
                            kind: EVENT_BATCH_PEELED.into(),
                            actor: "agent:lead".into(),
                            target: "t-new".into(),
                            payload: json!({ "task_id": "t-new" }),
                        }],
                    )
                    .unwrap();
            }),
        ),
        (
            "prefixed-node-with-task-tag",
            Box::new(|| {
                put_node(
                    &store,
                    "agent:disguised-task",
                    &[TAG_TASK, TaskStatus::Todo.tag()],
                    json!({ "title": "Disguised", "status": TaskStatus::Todo.as_str() }),
                );
            }),
        ),
        (
            "prefixed-task-delete",
            Box::new(|| {
                store.node_delete(&human_caller(), "agent:disguised-task", None).unwrap();
            }),
        ),
        (
            "event-prune",
            Box::new(|| {
                put_node(
                    &store,
                    "agent:worker-other",
                    &[TAG_ACTOR, TAG_AGENT],
                    json!({ "heartbeat_ms": now_unix_ms() + 1 }),
                );
                let cur = store.head_seq().unwrap();
                store.prune_events_through(cur).unwrap();
            }),
        ),
    ];
    for (label, mutate) in mutations {
        mutate();
        let resp = raw_http(addr, "GET", list_url, &[], None).await;
        assert_eq!(resp.status, 200, "{label}: {}", resp.body());
        let next = stats_for_store(&db_path).builds;
        assert_eq!(next, builds + 1, "{label} must trigger a rebuild");
        builds = next;
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn tasks_cache_invalidates_on_config_silent_plugins_and_manifest_edits() {
    use crate::plugins::{
        config_disabled_plugin_names, is_plugin_entry_config_disabled, manifest_enable_clears,
        manifest_enable_parses_for,
    };
    use crate::tasks_cache::stats_for_store;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let cfg_path = tmp.path().join("config.toml");
    let plug_dir = tmp.path().join("plugins/tasks");
    let manifest = write_plugin_manifest(
        &plug_dir,
        "name = \"tasks\"\n[[groups]]\nname = \"tasks\"\n[[groups]]\nname = \"tasks_aux\"\n",
    );
    // Same-length strings for same-tick rewrite checks (`cap = 5` vs `cap = 0`).
    let cfg_ok = "[plugins.tasks.badge]\ncap = 5\n";
    let cfg_bad = "[plugins.tasks.badge]\ncap = 0\n";
    assert_eq!(cfg_ok.len(), cfg_bad.len());
    std::fs::write(&cfg_path, cfg_ok).unwrap();

    // Manifest enable cache parses once across repeated calls (without clearing) and re-parses
    // after `invalidate_catalog`.
    let root = load_plugin_config_root(Some(&cfg_path)).unwrap();
    let cfg_dis = config_disabled_plugin_names(Some(&cfg_path)).unwrap();
    let plug_dir_s = plug_dir.to_string_lossy().to_string();
    let mut observed_hit = false;
    for _ in 0..8 {
        let clears_before = manifest_enable_clears();
        assert!(!is_plugin_entry_config_disabled(
            "tasks",
            Some(&plug_dir_s),
            Some("config"),
            Some(&cfg_path),
            root.as_ref(),
            &cfg_dis,
        ));
        let parses_mid = manifest_enable_parses_for(&manifest);
        assert!(!is_plugin_entry_config_disabled(
            "tasks",
            Some(&plug_dir_s),
            Some("config"),
            Some(&cfg_path),
            root.as_ref(),
            &cfg_dis,
        ));
        let parses_after = manifest_enable_parses_for(&manifest);
        if manifest_enable_clears() == clears_before {
            assert_eq!(parses_after, parses_mid, "cached manifest must not re-parse");
            observed_hit = true;
            break;
        }
    }
    assert!(observed_hit, "manifest cache hit check contended with clears");
    let parses_before_clear = manifest_enable_parses_for(&manifest);
    crate::services::UiReadCache::new().invalidate_catalog();
    assert!(!is_plugin_entry_config_disabled(
        "tasks",
        Some(&plug_dir_s),
        Some("config"),
        Some(&cfg_path),
        root.as_ref(),
        &cfg_dis,
    ));
    assert!(manifest_enable_parses_for(&manifest) > parses_before_clear);

    let store = open_store_path(&db_path).unwrap();
    let mut cfg = ServerConfig::new(&db_path);
    cfg.port = 0;
    cfg.poll_ms = 25;
    cfg.config_path = Some(cfg_path.clone());
    let srv = crate::start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Prime summary + list.
    assert_eq!(raw_http(addr, "GET", "/api/tasks/summary", &[], None).await.status, 200);
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 200);

    // Same-tick, same-length invalid config -> 500, and errors are never cached.
    std::fs::write(&cfg_path, cfg_bad).unwrap();
    let b_before_err = stats_for_store(&db_path).builds;
    assert_eq!(raw_http(addr, "GET", "/api/tasks/summary", &[], None).await.status, 500);
    assert_eq!(raw_http(addr, "GET", "/api/tasks/summary", &[], None).await.status, 500);
    assert_eq!(stats_for_store(&db_path).builds, b_before_err + 2);

    // Disabling `[plugins.tasks]` -> 404 on list, hidden/disabled summary; then restore.
    std::fs::write(&cfg_path, "[plugins.tasks]\nenabled = false\n").unwrap();
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 404);
    let dis_sum = raw_http(addr, "GET", "/api/tasks/summary", &[], None).await;
    assert_eq!(dis_sum.status, 200, "{}", dis_sum.body());
    let dis_json: Value = serde_json::from_str(dis_sum.body()).unwrap();
    assert_eq!(dis_json["hidden"], true);
    assert_eq!(dis_json["count"], 0);
    assert_eq!(dis_json["open_count"], 0);

    std::fs::write(&cfg_path, cfg_ok).unwrap();
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 200);

    // Silent `plugins` table write (no event emitted, head_seq unchanged) invalidates immediately.
    // PluginHost's periodic reconcile tick may emit `plugin.status` during an `.await` once the
    // `source = "config"` row exists (ignored by TasksReadCache), so re-sample `head_seq` on the
    // same `current_thread` tick and assert only `plugin.status` events appeared across the window.
    let seq_before = store.head_seq().unwrap();
    store
        .table_put(&human_caller(), &make_plugin_record("tasks", &plug_dir_s, false), None, true)
        .unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_before);
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 404);

    let seq_before_enable = store.head_seq().unwrap();
    store
        .table_put(&human_caller(), &make_plugin_record("tasks", &plug_dir_s, true), None, true)
        .unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_before_enable);
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 200);
    let unexpected: Vec<_> = store
        .events_since(seq_before, None)
        .unwrap()
        .into_iter()
        .filter(|ev| ev.kind != impromptu_services::plugin_bridge::PLUGIN_STATUS_EVENT_KIND)
        .collect();
    assert!(
        unexpected.is_empty(),
        "silent plugins writes must emit no non-plugin.status events: {unexpected:?}"
    );

    // Multi-group `plugin.toml`: disabling primary group `tasks` while sibling `tasks_aux` stays
    // enabled keeps `/api/tasks` serving 200; editing `plugin.toml` to drop `tasks_aux` invalidates
    // immediately to 404.
    std::fs::write(&cfg_path, "[plugins.tasks]\nenabled = false\n").unwrap();
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 200);
    std::fs::write(&manifest, "name = \"tasks\"\n").unwrap();
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 404);

    srv.shutdown().await;
}

#[tokio::test]
async fn tasks_cache_isolates_viewers_stores_queries_and_expires_short_snoozes() {
    use crate::flywheel_index::BINDING_TAG;
    use crate::tasks_cache::stats_for_store;

    let tmp = tempfile::tempdir().unwrap();
    let primary_dir = tmp.path().join("p");
    let secondary_dir = tmp.path().join("s");
    std::fs::create_dir_all(&primary_dir).unwrap();
    std::fs::create_dir_all(&secondary_dir).unwrap();
    let primary_db = primary_dir.join("store.db");
    let secondary_db = secondary_dir.join("store.db");
    let primary = open_store_path(&primary_db).unwrap();
    let secondary = open_store_path(&secondary_db).unwrap();

    let alice_wait = impromptu_swarm::WaitTarget::parse("human:alice").unwrap().to_tag();
    let bob_wait = impromptu_swarm::WaitTarget::parse("human:bob").unwrap().to_tag();
    put_node(
        &primary,
        "t-alice",
        &[TAG_TASK, TaskStatus::InProgress.tag(), &alice_wait],
        json!({ "title": "For Alice", "status": TaskStatus::InProgress.as_str() }),
    );
    put_node(
        &primary,
        "t-bob",
        &[TAG_TASK, TaskStatus::InProgress.tag(), &bob_wait],
        json!({ "title": "For Bob", "status": TaskStatus::InProgress.as_str() }),
    );
    put_node(
        &secondary,
        "t-sec",
        &[TAG_TASK, TaskStatus::Todo.tag()],
        json!({ "title": "Secondary only", "status": TaskStatus::Todo.as_str() }),
    );

    let mut cfg = ServerConfig::new(&primary_db).with_store("secondary", &secondary_db);
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = crate::start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let r_alice = raw_http(
        addr,
        "GET",
        "/api/tasks?view=needs_you",
        &[("x-impromptu-principal", "human:alice")],
        None,
    )
    .await;
    let r_bob = raw_http(
        addr,
        "GET",
        "/api/tasks?view=needs_you",
        &[("x-impromptu-principal", "human:bob")],
        None,
    )
    .await;
    assert_eq!(r_alice.status, 200);
    assert_eq!(r_bob.status, 200);
    assert_eq!(header_val(&r_alice.headers, "cache-control"), Some("private, no-cache"));
    let a_ids: Vec<String> = serde_json::from_str::<Value>(r_alice.body()).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    let b_ids: Vec<String> = serde_json::from_str::<Value>(r_bob.body()).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(a_ids, vec!["t-alice"]);
    assert_eq!(b_ids, vec!["t-bob"]);

    // Query override & mounted-store isolation.
    let r_sec = raw_http(addr, "GET", "/api/tasks?view=all&store_id=secondary", &[], None).await;
    let sec_json: Value = serde_json::from_str(r_sec.body()).unwrap();
    assert_eq!(sec_json["store_id"], "secondary");
    assert_eq!(sec_json["tasks"][0]["id"], "t-sec");
    let r_lim1 = raw_http(addr, "GET", "/api/tasks?view=all&limit=1", &[], None).await;
    let r_lim2 = raw_http(addr, "GET", "/api/tasks?view=all&limit=2", &[], None).await;
    assert_eq!(serde_json::from_str::<Value>(r_lim1.body()).unwrap()["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(serde_json::from_str::<Value>(r_lim2.body()).unwrap()["tasks"].as_array().unwrap().len(), 2);

    // Short snooze (`deferred_until_ms`) and deferred triage (`until_ms`) cap TTL below 15s.
    let now = now_unix_ms();
    let until = now + 1_200;
    put_node(
        &primary,
        "t-snooze",
        &[TAG_TASK, TaskStatus::NeedsDecision.tag()],
        json!({
            "title": "Snoozed briefly",
            "status": TaskStatus::NeedsDecision.as_str(),
            "deferred_at_ms": now,
            "deferred_until_ms": until,
        }),
    );
    put_node(
        &primary,
        "flywheel_binding:def-1",
        &[BINDING_TAG, "triage:deferred"],
        json!({
            "binding_id": "flywheel_binding:def-1",
            "title": "Deferred briefly",
            "triage_state": { "state": "deferred", "until_ms": until },
        }),
    );
    let url = "/api/tasks?view=needs_you&include_proposals=true";
    let before: Value =
        serde_json::from_str(raw_http(addr, "GET", url, &[], None).await.body()).unwrap();
    assert!(before["tasks"].as_array().unwrap().iter().all(|t| t["id"] != "t-snooze"));
    assert!(before["triage_items"].as_array().unwrap().is_empty());
    let builds_before = stats_for_store(&primary_db).builds;

    let wait_ms = (until + 40 - now_unix_ms()).max(10) as u64;
    tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
    let after: Value =
        serde_json::from_str(raw_http(addr, "GET", url, &[], None).await.body()).unwrap();
    assert!(after["tasks"].as_array().unwrap().iter().any(|t| t["id"] == "t-snooze"));
    assert_eq!(after["triage_items"][0]["id"], "flywheel_binding:def-1");
    assert_eq!(stats_for_store(&primary_db).builds, builds_before + 1);

    srv.shutdown().await;
}

#[tokio::test]
async fn tasks_cache_singleflight_survives_abort_and_revalidates_midflight_writes() {
    use crate::tasks_cache::TasksReadCache;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use tokio::sync::Notify;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let store = open_store_path(&db_path).unwrap();
    let cfg = ServerConfig::new(&db_path);
    let cache = Arc::new(TasksReadCache::new());
    let key = TasksCacheKey {
        store_path: db_path.clone(),
        store_id: "default".into(),
        endpoint: TasksEndpoint::List,
        viewer: (vec!["owner".into()], None),
        query: Vec::new(),
    };

    // 1. Concurrent miss + aborted first caller share 1 detached build and populate the cache.
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicU64::new(0));
    let spawn_req = |cache: Arc<TasksReadCache>| {
        let key = key.clone();
        let cfg = cfg.clone();
        let store = store.clone();
        let db_path = db_path.clone();
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        let calls = Arc::clone(&calls);
        tokio::spawn(async move {
            cache
                .get_or_build(
                    key,
                    || TasksValidateInput {
                        cfg: cfg.clone(),
                        store: store.clone(),
                        store_path: db_path.clone(),
                        flywheel_running: false,
                    },
                    || {
                        let cfg = cfg.clone();
                        let store = store.clone();
                        let db_path = db_path.clone();
                        let started = Arc::clone(&started);
                        let release = Arc::clone(&release);
                        let calls = Arc::clone(&calls);
                        async move {
                            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                            let pre = TasksPreBuildStamp::capture(&cfg, &store, &db_path)?;
                            let seq = pre.sync_meta.head_seq;
                            if n == 1 {
                                started.notify_one();
                                release.notified().await;
                            }
                            Ok(TasksBuildResult {
                                payload: encode_json_payload(&json!({ "build": n, "seq": seq }))?,
                                meta: Some(TasksCacheMeta {
                                    pre,
                                    plugins_stamp: None,
                                    watched_node_ids: BTreeSet::new(),
                                    next_expiry_ms: None,
                                    invalidate_when_flywheel_running: false,
                                }),
                            })
                        }
                    },
                )
                .await
        })
    };

    let unwrap_api = |r: Result<EncodedPayload, ApiErr>| {
        r.unwrap_or_else(|ApiErr(code, msg)| panic!("unexpected ApiErr {code}: {msg}"))
    };

    let first = spawn_req(Arc::clone(&cache));
    started.notified().await;
    first.abort();
    let _ = first.await;
    let waiter_a = spawn_req(Arc::clone(&cache));
    let waiter_b = spawn_req(Arc::clone(&cache));
    tokio::task::yield_now().await;
    release.notify_one();
    let pa: Value = serde_json::from_slice(&unwrap_api(waiter_a.await.unwrap()).raw).unwrap();
    let pb: Value = serde_json::from_slice(&unwrap_api(waiter_b.await.unwrap()).raw).unwrap();
    assert_eq!(pa["build"], 1);
    assert_eq!(pb["build"], 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 2. Mid-flight task mutation forces waiter to re-validate and observe the new write.
    cache.invalidate();
    calls.store(0, Ordering::SeqCst);
    let leader = spawn_req(Arc::clone(&cache));
    started.notified().await;
    put_node(
        &store,
        "t-mid",
        &[TAG_TASK, TaskStatus::Todo.tag()],
        json!({ "title": "Mid-flight", "status": TaskStatus::Todo.as_str() }),
    );
    let new_seq = store.head_seq().unwrap();
    let waiter = spawn_req(Arc::clone(&cache));
    tokio::task::yield_now().await;
    release.notify_one();
    let _ = unwrap_api(leader.await.unwrap());
    let pw: Value = serde_json::from_slice(&unwrap_api(waiter.await.unwrap()).raw).unwrap();
    assert_eq!(pw["build"], 2);
    assert_eq!(pw["seq"], new_seq);

    // 3. Mid-flight `invalidate()` blocks stale insertion and forces waiter rebuild.
    cache.invalidate();
    calls.store(0, Ordering::SeqCst);
    let leader = spawn_req(Arc::clone(&cache));
    started.notified().await;
    cache.invalidate();
    let waiter = spawn_req(Arc::clone(&cache));
    tokio::task::yield_now().await;
    release.notify_one();
    let _ = unwrap_api(leader.await.unwrap());
    let pw2: Value = serde_json::from_slice(&unwrap_api(waiter.await.unwrap()).raw).unwrap();
    assert_eq!(pw2["build"], 2);

    // 4. `store_uid` change (in-memory stores without db_file_stamp) and `flywheel` starting up
    //    both invalidate immediately, and `meta: None` is never cached.
    let mem_path = tmp.path().join("nonexistent-mem.db");
    let mem_cfg = ServerConfig::new(&mem_path);
    let mem_a = in_memory_store();
    let mem_b = in_memory_store();
    let mem_key = TasksCacheKey { store_path: mem_path.clone(), ..key.clone() };
    let fw_running = Arc::new(AtomicBool::new(false));
    let mem_calls = Arc::new(AtomicU64::new(0));
    let run_mem = |st: Store, cacheable: bool, inv_fw: bool| {
        let cache = Arc::clone(&cache);
        let mem_key = mem_key.clone();
        let mem_cfg = mem_cfg.clone();
        let mem_path = mem_path.clone();
        let fw_running = Arc::clone(&fw_running);
        let mem_calls = Arc::clone(&mem_calls);
        async move {
            cache
                .get_or_build(
                    mem_key,
                    || TasksValidateInput {
                        cfg: mem_cfg.clone(),
                        store: st.clone(),
                        store_path: mem_path.clone(),
                        flywheel_running: fw_running.load(Ordering::SeqCst),
                    },
                    || {
                        let mem_cfg = mem_cfg.clone();
                        let st = st.clone();
                        let mem_path = mem_path.clone();
                        let mem_calls = Arc::clone(&mem_calls);
                        async move {
                            let n = mem_calls.fetch_add(1, Ordering::SeqCst) + 1;
                            let pre = TasksPreBuildStamp::capture(&mem_cfg, &st, &mem_path)?;
                            Ok(TasksBuildResult {
                                payload: encode_json_payload(&json!({ "n": n }))?,
                                meta: cacheable.then_some(TasksCacheMeta {
                                    pre,
                                    plugins_stamp: None,
                                    watched_node_ids: BTreeSet::new(),
                                    next_expiry_ms: None,
                                    invalidate_when_flywheel_running: inv_fw,
                                }),
                            })
                        }
                    },
                )
                .await
                .unwrap_or_else(|ApiErr(code, msg)| panic!("unexpected ApiErr {code}: {msg}"))
        }
    };
    run_mem(mem_a.clone(), false, false).await;
    run_mem(mem_a.clone(), true, true).await;
    assert_eq!(mem_calls.load(Ordering::SeqCst), 2, "uncacheable build must not be stored");
    run_mem(mem_a.clone(), true, true).await;
    assert_eq!(mem_calls.load(Ordering::SeqCst), 2, "same store_uid while stopped hits");
    fw_running.store(true, Ordering::SeqCst);
    run_mem(mem_a.clone(), true, false).await;
    assert_eq!(mem_calls.load(Ordering::SeqCst), 3, "flywheel startup must invalidate");
    run_mem(mem_b, true, false).await;
    assert_eq!(mem_calls.load(Ordering::SeqCst), 4, "store_uid change must invalidate");

    // 5. Cache stays bounded at 64 entries.
    for i in 0..80 {
        let k = TasksCacheKey {
            query: vec![("q".into(), format!("k{i}"))],
            ..key.clone()
        };
        let cfg_c = cfg.clone();
        let st_c = store.clone();
        let p_c = db_path.clone();
        cache
            .get_or_build(
                k,
                || TasksValidateInput {
                    cfg: cfg_c.clone(),
                    store: st_c.clone(),
                    store_path: p_c.clone(),
                    flywheel_running: false,
                },
                || {
                    let cfg_b = cfg_c.clone();
                    let st_b = st_c.clone();
                    let p_b = p_c.clone();
                    async move {
                        let pre = TasksPreBuildStamp::capture(&cfg_b, &st_b, &p_b)?;
                        Ok(TasksBuildResult {
                            payload: encode_json_payload(&json!({ "i": i }))?,
                            meta: Some(TasksCacheMeta {
                                pre,
                                plugins_stamp: None,
                                watched_node_ids: BTreeSet::new(),
                                next_expiry_ms: None,
                                invalidate_when_flywheel_running: false,
                            }),
                        })
                    }
                },
            )
            .await
            .unwrap_or_else(|ApiErr(code, msg)| panic!("unexpected ApiErr {code}: {msg}"));
    }
    assert_eq!(cache.entry_count(), 64);

    // 6. Unrelated `/api/state`, observatory, and usage-rollup invalidations preserve cached
    //    `/api/tasks*` entries; `invalidate_catalog()` clears them.
    let ui_cache = crate::services::UiReadCache::new();
    let cfg_u = cfg.clone();
    let st_u = store.clone();
    let p_u = db_path.clone();
    ui_cache
        .tasks
        .get_or_build(
            key,
            || TasksValidateInput {
                cfg: cfg_u.clone(),
                store: st_u.clone(),
                store_path: p_u.clone(),
                flywheel_running: false,
            },
            || {
                let cfg_b = cfg_u.clone();
                let st_b = st_u.clone();
                let p_b = p_u.clone();
                async move {
                    let pre = TasksPreBuildStamp::capture(&cfg_b, &st_b, &p_b)?;
                    Ok(TasksBuildResult {
                        payload: encode_json_payload(&json!({ "ok": true }))?,
                        meta: Some(TasksCacheMeta {
                            pre,
                            plugins_stamp: None,
                            watched_node_ids: BTreeSet::new(),
                            next_expiry_ms: None,
                            invalidate_when_flywheel_running: false,
                        }),
                    })
                }
            },
        )
        .await
        .unwrap_or_else(|ApiErr(code, msg)| panic!("unexpected ApiErr {code}: {msg}"));
    assert_eq!(ui_cache.tasks.entry_count(), 1);
    ui_cache.invalidate_state();
    ui_cache.invalidate_observatory(Some(&db_path));
    ui_cache.invalidate_usage_rollups(&db_path);
    assert_eq!(ui_cache.tasks.entry_count(), 1);
    ui_cache.invalidate_catalog();
    assert_eq!(ui_cache.tasks.entry_count(), 0);
}

#[tokio::test]
async fn triage_context_lookup_covers_swr_uncovered_failure_and_stopped_flywheel() {
    use crate::flywheel_rpc::{
        clear_triage_refreshing_for_test, invalidate_triage_cache,
        resolve_pending_triage_contexts, seed_triage_cache_for_test,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("store.db");
    let wanted_v1 = vec![("b1".to_string(), "rev-1".to_string())];
    let wanted_v2 = vec![("b1".to_string(), "rev-2".to_string())];
    let payload_v1 = json!({
        "items": [{
            "binding_id": "b1",
            "revision_fingerprint": "rev-1",
            "context": { "kind_label": "Health check" },
        }]
    });
    let payload_v2 = json!({
        "items": [{
            "binding_id": "b1",
            "revision_fingerprint": "rev-2",
            "context": { "kind_label": "Updated" },
        }]
    });

    // Cold + flywheel stopped -> 0 RPCs, cacheable, invalidates when flywheel starts.
    let fetches = AtomicU64::new(0);
    let stopped = resolve_pending_triage_contexts(
        &store_path,
        &wanted_v1,
        false,
        Duration::from_millis(50),
        || {
            fetches.fetch_add(1, Ordering::SeqCst);
            async { Err(ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "unused".into())) }
        },
        |_, _, _| panic!("unexpected bg refresh"),
    )
    .await;
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
    assert!(stopped.contexts.is_empty());
    assert!(stopped.cacheable);
    assert!(stopped.invalidate_when_flywheel_running);

    // Cold + RPC timeout / error -> not cacheable so unenriched fallback is never pinned.
    let timed_out = resolve_pending_triage_contexts(
        &store_path,
        &wanted_v1,
        true,
        Duration::from_millis(15),
        || async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            encode_json_payload(&payload_v1)
        },
        |_, _, _| panic!("unexpected bg refresh"),
    )
    .await;
    assert!(!timed_out.cacheable);

    let failed = resolve_pending_triage_contexts(
        &store_path,
        &wanted_v1,
        true,
        Duration::from_millis(50),
        || async { Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "boom".into())) },
        |_, _, _| panic!("unexpected bg refresh"),
    )
    .await;
    assert!(!failed.cacheable);

    // Revision-covered stale hit (5s old: past 2s fresh, inside 15s max stale) -> returns
    // immediately without sync RPC and schedules at most one background refresh.
    seed_triage_cache_for_test(&store_path, &payload_v1, Duration::from_secs(5));
    let bg_spawns = AtomicU64::new(0);
    let mut spawned_key = None;
    for _ in 0..2 {
        let hit = resolve_pending_triage_contexts(
            &store_path,
            &wanted_v1,
            true,
            Duration::from_millis(50),
            || async { panic!("stale revision-covered hit must not block on sync RPC") },
            |key, _, _| {
                bg_spawns.fetch_add(1, Ordering::SeqCst);
                spawned_key = Some(key);
            },
        )
        .await;
        assert!(hit.cacheable);
        assert!(!hit.invalidate_when_flywheel_running);
        assert_eq!(hit.contexts["b1"].0, "rev-1");
    }
    assert_eq!(bg_spawns.load(Ordering::SeqCst), 1);
    if let Some(ref k) = spawned_key {
        clear_triage_refreshing_for_test(k);
    }

    // Uncovered revision -> fetches synchronously and caches the new revision.
    let updated = resolve_pending_triage_contexts(
        &store_path,
        &wanted_v2,
        true,
        Duration::from_millis(50),
        || async { encode_json_payload(&payload_v2) },
        |_, _, _| panic!("unexpected bg refresh"),
    )
    .await;
    assert!(updated.cacheable);
    assert!(!updated.invalidate_when_flywheel_running);
    assert_eq!(updated.contexts["b1"].0, "rev-2");
    invalidate_triage_cache(&store_path);
}

#[tokio::test]
async fn conditional_etags_enforce_viewer_store_isolation_and_invalidate_immediately() {
    use impromptu_services::inbox::INBOX_NODE_KIND;
    use impromptu_store::open_store_path;
    use impromptu_swarm::waiting::{set_waiting_on_typed, AttentionReason, SetWaitingOnReq};
    use std::time::Instant;

    fn assert_priv_etag(raw_headers: &str, ctx: &str) -> String {
        assert_eq!(header_val(raw_headers, "cache-control"), Some("private, no-cache"), "{ctx}");
        let vary = header_val(raw_headers, "vary").unwrap_or("");
        for tok in ["Accept-Encoding", "Cookie", "Authorization"] {
            assert!(
                vary.split(',').any(|p| p.trim().eq_ignore_ascii_case(tok)),
                "{ctx} missing {tok} in Vary: {vary}"
            );
        }
        let et = header_val(raw_headers, "etag").unwrap_or_else(|| panic!("{ctx} missing etag"));
        assert!(et.starts_with("W/\""), "{ctx} expected weak etag, got {et}");
        et.to_string()
    }

    let tmp = tempfile::tempdir().unwrap();
    let p_db = tmp.path().join("p/store.db");
    let s_db = tmp.path().join("s/store.db");
    std::fs::create_dir_all(p_db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(s_db.parent().unwrap()).unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let secret = "s5a-test-opaque-auth-token-4242";
    std::fs::write(
        &cfg_path,
        format!("[ui]\ntheme = \"terminal-one-dark\"\nauth_token = \"{secret}\"\n"),
    )
    .unwrap();

    let primary = open_store_path(&p_db).unwrap();
    let secondary = open_store_path(&s_db).unwrap();
    put_node(
        &primary,
        "msg-s5a-1",
        &["message", "channel:main"],
        json!({ "body": "hello", "channel": "main", "created_at": 1_000 }),
    );
    put_node(
        &primary,
        "task-s5a-1",
        &[TAG_TASK, TaskStatus::Todo.tag()],
        json!({ "title": "Primary task", "status": "todo" }),
    );
    put_node(
        &secondary,
        "task-s5a-1",
        &[TAG_TASK, TaskStatus::Todo.tag()],
        json!({ "title": "Secondary task", "status": "todo" }),
    );

    let plug_root = tmp.path().join("plugins");
    let demo = plug_root.join("demo");
    std::fs::create_dir_all(demo.join("ui")).unwrap();
    std::fs::write(
        demo.join("plugin.toml"),
        "name = \"demo\"\nversion = \"0.1.0\"\n[config_schema]\ntype = \"object\"\n\"x-section\" = \"plugins.demo\"\n[config_schema.properties.flag]\ntype = \"boolean\"\ndefault = false\n[ui]\nentry = \"ui/index.js\"\n",
    )
    .unwrap();
    std::fs::write(demo.join("ui/index.js"), "export default function(){}\n").unwrap();

    let auth_dir = tmp.path().join("dev_auth");
    let mut cfg = ServerConfig::new(&p_db).with_store("secondary", &s_db);
    cfg.port = 0;
    cfg.config_path = Some(cfg_path.clone());
    cfg.auth_token = Some(secret.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    cfg.hot_reload = false;
    cfg.plugin_roots = vec![plug_root.clone()];
    cfg.builtin_plugin_roots = vec![plug_root];
    let srv = crate::start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let bearer = format!("Bearer {secret}");
    let static_ck = format!("imp_ui_auth={secret}");
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let ua: &[(&str, &str)] = &[("Authorization", &bearer)];

    // Mint two distinct device identities (bearer + session cookie) via pairing + session bridge.
    let hello: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/hello", &[], None).await.body()).unwrap();
    let instance_id = hello["instance_id"].as_str().unwrap();
    let mut dev_creds: Vec<(String, String)> = Vec::new();
    for label in ["dev-a", "dev-b"] {
        let br = pair_device_bearer(addr, &auth_dir, instance_id, DeviceScope::Owner, label).await;
        let sess = raw_http(
            addr,
            "POST",
            "/api/auth/session",
            &[("Authorization", &br), ("Origin", &origin)],
            None,
        )
        .await;
        assert_eq!(sess.status, 200, "{}", sess.body());
        let set_ck = header_val(&sess.headers, "set-cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        dev_creds.push((br, set_ck));
    }
    let (dev_a_br, dev_a_ck) = (&dev_creds[0].0, &dev_creds[0].1);
    let (dev_b_br, dev_b_ck) = (&dev_creds[1].0, &dev_creds[1].1);

    let endpoints = [
        "/api/settings",
        "/api/settings/raw",
        "/api/plugins/setup",
        "/api/mvp/plugins",
        "/api/feed?channel=main",
        "/api/channels",
        "/api/waiting",
        "/api/inbox",
        "/api/tasks/task-s5a-1",
        "/api/tasks?view=all",
        "/api/tasks/summary",
    ];
    let mut cold_ms = std::collections::HashMap::new();
    let mut etags = std::collections::HashMap::new();
    for ep in endpoints {
        assert_eq!(
            raw_http(addr, "GET", ep, &[("If-None-Match", "*")], None).await.status,
            401,
            "{ep} unauth must fail 401 before ETag"
        );
        let tc = Instant::now();
        let r0 = raw_http(addr, "GET", ep, ua, None).await;
        cold_ms.insert(ep, tc.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(r0.status, 200, "{ep}: {}", r0.body());
        let et = assert_priv_etag(&r0.headers, ep);

        let m0 = primary.sync_meta().ok();
        let r304 = raw_http(addr, "GET", ep, &[ua[0], ("If-None-Match", &et)], None).await;
        assert_eq!(
            r304.status,
            304,
            "{ep} weak 304: sent={et} got={:?} m0={m0:?} m1={:?} b0={} b1={}",
            header_val(&r304.headers, "etag"),
            primary.sync_meta().ok(),
            r0.body(),
            r304.body()
        );
        assert!(r304.body().is_empty());
        assert_eq!(assert_priv_etag(&r304.headers, ep), et);

        let list_inm = format!("\"stale\", {}", et.strip_prefix("W/").unwrap());
        let rgz304 = raw_http(
            addr,
            "GET",
            ep,
            &[ua[0], ("If-None-Match", &list_inm), ("Accept-Encoding", "gzip")],
            None,
        )
        .await;
        assert_eq!(rgz304.status, 304, "{ep} strong/list gzip 304");
        assert!(rgz304.body().is_empty());
        assert_eq!(assert_priv_etag(&rgz304.headers, ep), et);

        let rh304 = raw_http(addr, "HEAD", ep, &[ua[0], ("If-None-Match", &et)], None).await;
        assert_eq!(rh304.status, 304, "{ep} HEAD 304");
        assert!(rh304.body().is_empty());
        assert_eq!(assert_priv_etag(&rh304.headers, ep), et);

        for (label, alt, expect_raw_403) in [
            ("static-cookie", vec![("Cookie", static_ck.as_str()), ("If-None-Match", et.as_str())], false),
            ("dev-a-cookie", vec![("Cookie", dev_a_ck.as_str()), ("If-None-Match", et.as_str())], false),
            ("dev-a-bearer", vec![("Authorization", dev_a_br.as_str()), ("If-None-Match", et.as_str())], false),
            (
                "fwd-user-bob",
                vec![
                    ("Authorization", bearer.as_str()),
                    ("x-forwarded-user", "bob"),
                    ("If-None-Match", et.as_str()),
                ],
                false,
            ),
            (
                "principal-bob",
                vec![
                    ("Authorization", bearer.as_str()),
                    ("x-impromptu-principal", "human:bob"),
                    ("If-None-Match", et.as_str()),
                ],
                true,
            ),
        ] {
            let ra = raw_http(addr, "GET", ep, &alt, None).await;
            if matches!(ep, "/api/settings/raw" | "/api/plugins/setup") && expect_raw_403 {
                assert_eq!(ra.status, 403, "{ep} ({label}) must fail 403 before ETag: {}", ra.body());
                assert!(header_val(&ra.headers, "etag").is_none());
            } else {
                assert_eq!(ra.status, 200, "{ep} ({label}) leaked 304/err across auth/viewer boundary: {}", ra.body());
                assert_ne!(assert_priv_etag(&ra.headers, ep), et);
            }
        }
        let r_da = raw_http(addr, "GET", ep, &[("Cookie", dev_a_ck.as_str())], None).await;
        let et_da = assert_priv_etag(&r_da.headers, ep);
        assert_eq!(
            raw_http(addr, "GET", ep, &[("Cookie", dev_b_ck.as_str()), ("If-None-Match", &et_da)], None)
                .await
                .status,
            200,
            "{ep} session A vs session B"
        );
        assert_eq!(
            raw_http(addr, "GET", ep, &[("Authorization", dev_b_br.as_str()), ("If-None-Match", &et_da)], None)
                .await
                .status,
            200,
            "{ep} session A vs bearer B"
        );
        etags.insert(ep, et);
    }

    for ep in endpoints {
        let et = assert_priv_etag(&raw_http(addr, "GET", ep, ua, None).await.headers, ep);
        let (mut v200, mut v304) = (Vec::new(), Vec::new());
        for _ in 0..11 {
            let t0 = Instant::now();
            assert_eq!(raw_http(addr, "GET", ep, ua, None).await.status, 200);
            v200.push(t0.elapsed().as_secs_f64() * 1000.0);
            let t1 = Instant::now();
            assert_eq!(raw_http(addr, "GET", ep, &[ua[0], ("If-None-Match", &et)], None).await.status, 304, "{ep}");
            v304.push(t1.elapsed().as_secs_f64() * 1000.0);
        }
        v200.sort_by(|a, b| a.total_cmp(b));
        v304.sort_by(|a, b| a.total_cmp(b));
        eprintln!(
            "[s5a-latency] {ep} cold_200={:.3}ms warm_200_p50={:.3}ms warm_304_p50={:.3}ms",
            cold_ms[ep], v200[5], v304[5]
        );
    }

    for ep in ["/api/settings", "/api/settings/raw", "/api/plugins/setup"] {
        assert!(!raw_http(addr, "GET", ep, ua, None).await.body().contains(secret), "{ep}");
    }

    for (ep, sep) in [
        ("/api/feed?channel=main", "&"),
        ("/api/channels", "?"),
        ("/api/waiting", "?"),
        ("/api/inbox", "?"),
        ("/api/tasks/task-s5a-1", "?"),
        ("/api/tasks?view=all", "&"),
        ("/api/tasks/summary", "?"),
    ] {
        let rs = raw_http(
            addr,
            "GET",
            &format!("{ep}{sep}store_id=secondary"),
            &[ua[0], ("If-None-Match", &etags[ep])],
            None,
        )
        .await;
        assert_eq!(rs.status, 200, "{ep} cross-store");
        assert_ne!(assert_priv_etag(&rs.headers, ep), etags[ep]);
    }

    let sj: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/settings", ua, None).await.body()).unwrap();
    let bh = sj["file"]["baseHash"].as_str().unwrap();
    let pbody = json!({
        "baseHash": bh,
        "clientOpId": "s5a-patch-1",
        "ops": [{ "op": "set", "path": "ui.theme", "value": "warm-paper" }],
    })
    .to_string();
    let pr = raw_http(
        addr,
        "PATCH",
        "/api/settings",
        &[ua[0], ("Content-Type", "application/json"), ("Origin", &origin)],
        Some(&pbody),
    )
    .await;
    assert_eq!(pr.status, 200, "{}", pr.body());
    let s1 = raw_http(addr, "GET", "/api/settings", &[ua[0], ("If-None-Match", &etags["/api/settings"])], None).await;
    assert_eq!(s1.status, 200);
    let s_et2 = assert_priv_etag(&s1.headers, "settings patch");
    assert_eq!(
        raw_http(addr, "GET", "/api/settings/raw", &[ua[0], ("If-None-Match", &etags["/api/settings/raw"])], None)
            .await
            .status,
        200
    );
    let mp1 = raw_http(addr, "GET", "/api/mvp/plugins", &[ua[0], ("If-None-Match", &etags["/api/mvp/plugins"])], None).await;
    assert_eq!(mp1.status, 200);
    let mp_et2 = assert_priv_etag(&mp1.headers, "plugins theme");
    let mp_ck = raw_http(
        addr,
        "GET",
        "/api/mvp/plugins",
        &[ua[0], ("Cookie", "imp_theme=default.light.more.l"), ("If-None-Match", &mp_et2)],
        None,
    )
    .await;
    assert_eq!(mp_ck.status, 200);
    assert!(mp_ck.body().contains("theme=default&scheme=light&contrast=more"), "{}", mp_ck.body());
    std::fs::write(demo.join("ui/index.js"), "export default function(){ return 2; }\n").unwrap();
    let mp2 = raw_http(addr, "GET", "/api/mvp/plugins", &[ua[0], ("If-None-Match", &mp_et2)], None).await;
    assert_eq!(mp2.status, 200);
    let mp_et3 = assert_priv_etag(&mp2.headers, "plugins asset");
    std::fs::write(
        &cfg_path,
        format!("[ui]\ntheme = \"warm-paper\"\nauth_token = \"{secret}\"\n[plugins.demo]\nenabled = false\n"),
    )
    .unwrap();
    assert_eq!(
        raw_http(addr, "GET", "/api/settings", &[ua[0], ("If-None-Match", &s_et2)], None).await.status,
        200
    );
    let mp3 = raw_http(addr, "GET", "/api/mvp/plugins", &[ua[0], ("If-None-Match", &mp_et3)], None).await;
    assert_eq!(mp3.status, 200);
    let mp3_j: Value = serde_json::from_str(mp3.body()).unwrap();
    assert!(mp3_j["disabled"].as_array().unwrap().iter().any(|v| v == "demo"));

    let ch_et = assert_priv_etag(&raw_http(addr, "GET", "/api/channels", ua, None).await.headers, "ch");
    let ch_cr = raw_http(
        addr,
        "POST",
        "/api/channels",
        &[ua[0], ("Content-Type", "application/json"), ("Origin", &origin)],
        Some(r#"{"name":"ops"}"#),
    )
    .await;
    assert!(matches!(ch_cr.status, 200 | 201), "{}", ch_cr.body());
    assert_eq!(raw_http(addr, "GET", "/api/channels", &[ua[0], ("If-None-Match", &ch_et)], None).await.status, 200);

    let f_et = assert_priv_etag(&raw_http(addr, "GET", "/api/feed?channel=main", ua, None).await.headers, "feed");
    put_node(&primary, "msg-s5a-2", &["message", "channel:main"], json!({ "body": "m2", "channel": "main", "created_at": 2_000 }));
    assert_eq!(raw_http(addr, "GET", "/api/feed?channel=main", &[ua[0], ("If-None-Match", &f_et)], None).await.status, 200);

    let w_et = assert_priv_etag(&raw_http(addr, "GET", "/api/waiting", ua, None).await.headers, "waiting");
    let td_et = assert_priv_etag(&raw_http(addr, "GET", "/api/tasks/task-s5a-1", ua, None).await.headers, "task");
    set_waiting_on_typed(
        &primary,
        &human_caller(),
        SetWaitingOnReq {
            node_id: "task-s5a-1".into(),
            add: vec!["human:owner".into()],
            attention_reason: Some(AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(raw_http(addr, "GET", "/api/waiting", &[ua[0], ("If-None-Match", &w_et)], None).await.status, 200);
    assert_eq!(raw_http(addr, "GET", "/api/tasks/task-s5a-1", &[ua[0], ("If-None-Match", &td_et)], None).await.status, 200);
    let ib_et = assert_priv_etag(&raw_http(addr, "GET", "/api/inbox", ua, None).await.headers, "inbox");
    put_node(
        &primary,
        "inbox-s5a-1",
        &[INBOX_NODE_KIND],
        json!({ "kind": "decision_request", "status": "pending", "title": "Proceed?" }),
    );
    assert_eq!(raw_http(addr, "GET", "/api/inbox", &[ua[0], ("If-None-Match", &ib_et)], None).await.status, 200);

    // Replacing the backing DB (fresh store_uid, identical store_id="default" & config/body)
    // must never return 304 for ETags captured from the prior DB.
    let pre_replace_s = assert_priv_etag(&raw_http(addr, "GET", "/api/settings", ua, None).await.headers, "pre-s");
    let pre_replace_ps = assert_priv_etag(&raw_http(addr, "GET", "/api/plugins/setup", ua, None).await.headers, "pre-ps");
    let pre_replace_mp = assert_priv_etag(&raw_http(addr, "GET", "/api/mvp/plugins", ua, None).await.headers, "pre-mp");
    srv.shutdown().await;

    let r_db = tmp.path().join("r/store.db");
    std::fs::create_dir_all(r_db.parent().unwrap()).unwrap();
    let replaced = open_store_path(&r_db).unwrap();
    put_node(&replaced, "msg-s5a-1", &["message", "channel:main"], json!({ "body": "hello", "channel": "main", "created_at": 1_000 }));
    put_node(&replaced, "task-s5a-1", &[TAG_TASK, TaskStatus::Todo.tag()], json!({ "title": "Primary task", "status": "todo" }));
    let mut rcfg = ServerConfig::new(&r_db);
    rcfg.port = 0;
    rcfg.hot_reload = false;
    rcfg.config_path = Some(cfg_path.clone());
    rcfg.auth_token = Some(secret.into());
    rcfg.plugin_roots = vec![tmp.path().join("plugins")];
    rcfg.builtin_plugin_roots = vec![tmp.path().join("plugins")];
    let rsrv = crate::start_server(rcfg).await.unwrap();
    let raddr = rsrv.addr();
    for (ep, old_et) in [
        ("/api/settings", pre_replace_s.as_str()),
        ("/api/plugins/setup", pre_replace_ps.as_str()),
        ("/api/mvp/plugins", pre_replace_mp.as_str()),
        ("/api/waiting", etags["/api/waiting"].as_str()),
        ("/api/inbox", etags["/api/inbox"].as_str()),
        ("/api/tasks/summary", etags["/api/tasks/summary"].as_str()),
        ("/api/tasks?view=all", etags["/api/tasks?view=all"].as_str()),
        ("/api/feed?channel=main", etags["/api/feed?channel=main"].as_str()),
    ] {
        let rr = raw_http(raddr, "GET", ep, &[ua[0], ("If-None-Match", old_et)], None).await;
        assert_eq!(rr.status, 200, "{ep} must not 304 across replaced store_uid");
        assert_ne!(assert_priv_etag(&rr.headers, ep), old_et);
    }
    rsrv.shutdown().await;
}

#[test]
fn post_task_reply_reparents_concurrent_lazy_thread_cas_loser() {
    let store = in_memory_store();
    let caller = human_caller();
    put_node(
        &store,
        "t-race",
        &["task", "status:todo"],
        json!({ "title": "Race task", "status": "todo" }),
    );
    let stale_task = store.node_get("t-race").unwrap().unwrap();
    let viewer = ViewerIdentity::default();

    // First reply binds the canonical discussion_thread_id.
    let (win_msg, win_tid) = post_task_reply(&store, &caller, &stale_task, "first", None, &viewer, false)
        .map_err(|e| format!("{}: {}", e.0, e.1))
        .unwrap();
    assert_eq!(win_msg, win_tid);

    // Concurrent second reply starting from the stale 0:1 snapshot loses the CAS bind
    // and gets re-parented onto the winning thread with a typed replies_to edge.
    let (lose_msg, lose_tid) =
        post_task_reply(&store, &caller, &stale_task, "second", None, &viewer, false)
            .map_err(|e| format!("{}: {}", e.0, e.1))
            .unwrap();
    assert_ne!(lose_msg, win_msg);
    assert_eq!(lose_tid, win_tid);
    let lose_node = store.node_get(&lose_msg).unwrap().unwrap();
    assert_eq!(lose_node.body["thread_id"], json!(win_tid));
    let edges = store
        .edge_list_kind(
            Some(&lose_msg),
            Some(&Handle::Node(win_tid).as_str()),
            Some(impromptu_swarm::EDGE_KIND_REPLIES_TO),
        )
        .unwrap();
    assert_eq!(edges.len(), 1);
}

#[tokio::test]
async fn task_nudge_route_enforces_auth_origin_safety_cooldown_idempotency_and_swarm_gate() {
    let tmp = tempfile::tempdir().unwrap();
    let primary_dir = tmp.path().join("primary");
    let secondary_dir = tmp.path().join("secondary");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&primary_dir).unwrap();
    std::fs::create_dir_all(&secondary_dir).unwrap();
    let primary_db = primary_dir.join("store.db");
    let secondary_db = secondary_dir.join("store.db");
    let cfg_path = tmp.path().join("config.toml");

    let primary = open_store_path(&primary_db).unwrap();
    let secondary = open_store_path(&secondary_db).unwrap();
    let agent_lead = Caller::agent("lead").unwrap();
    let now = now_unix_ms();
    let stale_ms = now - 2 * 60 * 60 * 1_000;

    // Seed a human-authored origin thread and a dedicated activity thread for t-rev.
    put_node(
        &primary,
        "msg-human-origin",
        &["message", "channel:main"],
        json!({ "body": "Please fix this", "author": "human:alice", "channel": "main" }),
    );
    primary
        .node_put(
            &agent_lead,
            NodePutReq {
                id: Some("fw-thread-t-rev".into()),
                tags: vec!["message".into(), "channel:main".into(), "flywheel_task_root".into()],
                body: json!({
                    "body": "[task] t-rev (in_review, P1): Quiet review",
                    "author": "agent:flywheel",
                    "task_id": "t-rev",
                    "node_id": "t-rev",
                    "thread_id": "fw-thread-t-rev",
                    "channel": "main",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    put_node(
        &primary,
        "t-rev",
        &["task", "status:in_review", "priority:1"],
        json!({
            "title": "Quiet review mentioning @alice and @role:worker",
            "status": "in_review",
            "priority": 1,
            "origin_message_id": "msg-human-origin",
            "origin_thread_id": "msg-human-origin",
            "activity_thread_id": "fw-thread-t-rev",
            "thread_id": "msg-human-origin",
            "pending_change": "chg-42",
            "dispatched_reviewer": "agent:rev-1",
            "active_form": "Awaiting review from @bob",
            "steps": ["[x] step 1", "[ ] step 2"],
            "updated_at_ms": stale_ms,
        }),
    );

    // Seed a blocked task whose activity_thread_id & thread_id point at a human origin thread.
    put_node(
        &primary,
        "t-origin-only",
        &["task", "status:blocked", "priority:2"],
        json!({
            "title": "Blocked without safe activity root",
            "status": "blocked",
            "blocked_kind": "external",
            "blocked_reason": "Upstream timeout",
            "priority": 2,
            "origin_message_id": "msg-human-origin",
            "origin_thread_id": "msg-human-origin",
            "activity_thread_id": "msg-human-origin",
            "thread_id": "msg-human-origin",
            "updated_at_ms": stale_ms,
        }),
    );

    // Seed a terminal task and a secondary-store-only task for 409 & store isolation.
    put_node(
        &primary,
        "t-done",
        &["task", "status:done"],
        json!({ "title": "Already done", "status": "done" }),
    );
    put_node(
        &secondary,
        "t-sec",
        &["task", "status:blocked"],
        json!({ "title": "Secondary blocked", "status": "blocked", "updated_at_ms": stale_ms }),
    );

    let mut cfg = ServerConfig::new(&primary_db).with_store("secondary", &secondary_db);
    cfg.port = 0;
    cfg.poll_ms = 25;
    cfg.auth_token = Some("tasks-nudge-secret".into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.config_path = Some(cfg_path.clone());
    let srv = crate::start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let hello: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/hello", &[], None).await.body()).unwrap();
    let instance_id = hello["instance_id"].as_str().unwrap();
    let owner_hdr =
        pair_device_bearer(addr, &auth_dir, instance_id, DeviceScope::Owner, "Owner").await;
    let ro_hdr =
        pair_device_bearer(addr, &auth_dir, instance_id, DeviceScope::ReadOnly, "Viewer").await;

    // Unauthenticated -> 401, read-only device -> 403, untrusted provenance -> 403.
    let unauth = raw_http(
        addr,
        "POST",
        "/api/tasks/t-rev/nudge",
        &[("Content-Type", "application/json")],
        Some(r#"{}"#),
    )
    .await;
    assert_eq!(unauth.status, 401, "{}", unauth.body());

    let ro = raw_http(
        addr,
        "POST",
        "/api/tasks/t-rev/nudge",
        &[("Authorization", &ro_hdr), ("Content-Type", "application/json")],
        Some(r#"{}"#),
    )
    .await;
    assert_eq!(ro.status, 403, "{}", ro.body());

    let untrusted = raw_http(
        addr,
        "POST",
        "/api/tasks/t-rev/nudge",
        &[
            ("Authorization", &owner_hdr),
            ("Content-Type", "application/json"),
            ("X-Impromptu-Provenance", "untrusted_data"),
        ],
        Some(r#"{}"#),
    )
    .await;
    assert_eq!(untrusted.status, 403, "{}", untrusted.body());

    // Store isolation: secondary task is 404 on default store; terminal task is 409.
    let miss = raw_http(
        addr,
        "POST",
        "/api/tasks/t-sec/nudge",
        &[("Authorization", &owner_hdr), ("Content-Type", "application/json")],
        Some(r#"{}"#),
    )
    .await;
    assert_eq!(miss.status, 404, "{}", miss.body());

    let closed = raw_http(
        addr,
        "POST",
        "/api/tasks/t-done/nudge",
        &[("Authorization", &owner_hdr), ("Content-Type", "application/json")],
        Some(r#"{}"#),
    )
    .await;
    assert_eq!(closed.status, 409, "{}", closed.body());

    // First nudge posts structured [unblock] message to role:lead on fw-thread-t-rev.
    let first = raw_http(
        addr,
        "POST",
        "/api/tasks/t-rev/nudge",
        &[
            ("Authorization", &owner_hdr),
            ("Content-Type", "application/json"),
            ("Idempotency-Key", "op-nudge-1"),
        ],
        Some(r#"{"client_op_id":"op-nudge-1"}"#),
    )
    .await;
    assert_eq!(first.status, 200, "{}", first.body());
    let first_json: Value = serde_json::from_str(first.body()).unwrap();
    assert_eq!(first_json["nudged"], true);
    assert_eq!(first_json["cooldown"], false);
    assert_eq!(first_json["target"], "role:lead");
    assert_eq!(first_json["activity_thread_id"], "fw-thread-t-rev");
    let msg_id = first_json["message_id"].as_str().unwrap().to_string();
    let nudged_at = first_json["last_nudged_at_ms"].as_i64().unwrap();
    assert!(nudged_at >= now);

    let msg = primary.node_get(&msg_id).unwrap().unwrap();
    assert_eq!(msg.body["thread_id"], "fw-thread-t-rev");
    assert_eq!(msg.body["node_id"], "t-rev");
    assert_eq!(msg.body["to"], json!(["role:lead"]));
    let msg_body = msg.body["body"].as_str().unwrap();
    assert!(msg_body.starts_with("[unblock] "), "{msg_body}");
    assert!(msg_body.contains("task_id: t-rev"), "{msg_body}");
    assert!(msg_body.contains("idle_past_sla"), "{msg_body}");
    assert!(msg_body.contains("pending_change: chg-42"), "{msg_body}");
    assert!(msg_body.contains("actor: agent:rev-1 (offline)"), "{msg_body}");
    assert!(msg_body.contains("1/2 steps done"), "{msg_body}");
    let (direct, roles) = impromptu_swarm::extract_mentions_and_roles(msg_body, &msg.body);
    assert!(direct.is_empty() && roles.is_empty(), "fenced body leaked mentions: {direct:?} {roles:?}");

    // Stall age is preserved and last_nudged_at_ms + nudge_enabled are exposed on GET /api/tasks.
    let list_resp = raw_http(
        addr,
        "GET",
        "/api/tasks?view=all",
        &[("Authorization", &owner_hdr)],
        None,
    )
    .await;
    assert_eq!(list_resp.status, 200);
    let list_json: Value = serde_json::from_str(list_resp.body()).unwrap();
    assert_eq!(list_json["nudge_enabled"], true);
    let t_rev_row = list_json["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "t-rev")
        .unwrap();
    assert_eq!(t_rev_row["last_nudged_at_ms"], nudged_at);
    assert_eq!(t_rev_row["attention_reason"], "stalled");
    assert_eq!(t_rev_row["attention"]["since_ms"], stale_ms);

    // Same client_op_id replays original outcome; new client_op_id inside 5m hits cooldown.
    let replay = raw_http(
        addr,
        "POST",
        "/api/tasks/t-rev/nudge",
        &[
            ("Authorization", &owner_hdr),
            ("Content-Type", "application/json"),
            ("Idempotency-Key", "op-nudge-1"),
        ],
        Some(r#"{"client_op_id":"op-nudge-1"}"#),
    )
    .await;
    assert_eq!(replay.status, 200, "{}", replay.body());
    let replay_json: Value = serde_json::from_str(replay.body()).unwrap();
    assert_eq!(replay_json["message_id"], msg_id);

    let cd = raw_http(
        addr,
        "POST",
        "/api/tasks/t-rev/nudge",
        &[("Authorization", &owner_hdr), ("Content-Type", "application/json")],
        Some(r#"{"client_op_id":"op-nudge-2"}"#),
    )
    .await;
    assert_eq!(cd.status, 200, "{}", cd.body());
    let cd_json: Value = serde_json::from_str(cd.body()).unwrap();
    assert_eq!(cd_json["nudged"], false);
    assert_eq!(cd_json["cooldown"], true);
    assert_eq!(cd_json["last_nudged_at_ms"], nudged_at);
    let act_replies = primary
        .edge_list_kind(
            None,
            Some(&Handle::Node("fw-thread-t-rev".into()).as_str()),
            Some(impromptu_swarm::EDGE_KIND_REPLIES_TO),
        )
        .unwrap();
    assert_eq!(act_replies.len(), 1, "replay and cooldown must not emit duplicate replies");

    // Task attached only to a human origin thread lazily creates & binds a dedicated activity root,
    // and reuses it once cooldown expires without ever replying to msg-human-origin.
    let orig_nudge = raw_http(
        addr,
        "POST",
        "/api/tasks/t-origin-only/nudge",
        &[("Authorization", &owner_hdr), ("Content-Type", "application/json")],
        Some(r#"{"client_op_id":"op-orig-1"}"#),
    )
    .await;
    assert_eq!(orig_nudge.status, 200, "{}", orig_nudge.body());
    let orig_json: Value = serde_json::from_str(orig_nudge.body()).unwrap();
    let new_tid = orig_json["activity_thread_id"].as_str().unwrap().to_string();
    assert_ne!(new_tid, "msg-human-origin");
    let root_node = primary.node_get(&new_tid).unwrap().unwrap();
    assert_eq!(root_node.body["task_activity_root"], true);
    assert_eq!(root_node.body["to"], json!(["role:lead"]));
    assert!(root_node.body["body"].as_str().unwrap().contains("Upstream timeout"));

    // Expire cooldown and nudge again -> replies onto the same new_tid.
    let cur_orig = primary.node_get("t-origin-only").unwrap().unwrap();
    primary
        .commit_as(
            &human_caller(),
            &[],
            &[CommitOp::PatchNode {
                id: cur_orig.id,
                patch: json!({
                    "last_nudged_at_ms": now - impromptu_tasks::query::TASK_NUDGE_COOLDOWN_MS - 1_000,
                }),
                actor: human_caller().principal.as_str().to_string(),
            }],
        )
        .unwrap();
    let orig_nudge2 = raw_http(
        addr,
        "POST",
        "/api/tasks/t-origin-only/nudge",
        &[("Authorization", &owner_hdr), ("Content-Type", "application/json")],
        Some(r#"{"client_op_id":"op-orig-2"}"#),
    )
    .await;
    assert_eq!(orig_nudge2.status, 200, "{}", orig_nudge2.body());
    let orig_json2: Value = serde_json::from_str(orig_nudge2.body()).unwrap();
    assert_eq!(orig_json2["nudged"], true);
    assert_eq!(orig_json2["activity_thread_id"], new_tid);
    assert_ne!(orig_json2["message_id"], new_tid);
    let human_replies = primary
        .edge_list_kind(
            None,
            Some(&Handle::Node("msg-human-origin".into()).as_str()),
            Some(impromptu_swarm::EDGE_KIND_REPLIES_TO),
        )
        .unwrap();
    assert!(human_replies.is_empty(), "must never post on human origin thread");

    // Disabling swarm returns 503 and flips nudge_enabled=false on GET /api/tasks.
    std::fs::write(&cfg_path, "[plugins.swarm]\nenabled = false\n").unwrap();
    let disabled = raw_http(
        addr,
        "POST",
        "/api/tasks/t-rev/nudge",
        &[("Authorization", &owner_hdr), ("Content-Type", "application/json")],
        Some(r#"{"client_op_id":"op-disabled"}"#),
    )
    .await;
    assert_eq!(disabled.status, 503, "{}", disabled.body());
    let list_off: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/tasks?view=all", &[("Authorization", &owner_hdr)], None)
            .await
            .body(),
    )
    .unwrap();
    assert_eq!(list_off["nudge_enabled"], false);
    let det_off: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/tasks/t-rev", &[("Authorization", &owner_hdr)], None)
            .await
            .body(),
    )
    .unwrap();
    assert_eq!(det_off["nudge_enabled"], false);

    srv.shutdown().await;
}
