//! End-to-end HTTP integration tests for `GET /api/brief` and `POST /api/brief/actions`
//! (`specs/brief.md`).

use agent_test_common::http::raw_http;
use impromptu_models::{QuotaConstraint, QuotaPoolKind, QuotaProfile, SharingScope};
use impromptu_telemetry::QuotaProfileRecord;
use impromptu_services::inbox::{
    EDGE_KIND_INBOX_FOR, INBOX_KIND_DECISION_REQUEST, INBOX_KIND_ELEVATION_REQUEST,
    INBOX_KIND_INPUT_REQUEST, INBOX_KIND_REVIEW_REQUEST, INBOX_KIND_TOOL_ACCESS_REQUEST,
    INBOX_NODE_KIND,
};
use impromptu_store::{
    epoch_now_ms, human_caller, open_store_path, Caller, CommitOp, Handle, NodePutReq, Store,
    StoreRecord,
};
use impromptu_swarm::{
    reply_in_store, set_waiting_on_typed, ReplyReq, SetWaitingOnReq, BRANCH_TAG,
    EDGE_KIND_APPROVES, EDGE_KIND_REVIEW_BY, EDGE_KIND_WORKING_ON, STATE_TASK_DISPATCH_STATE,
};
use impromptu_tasks::{EDGE_KIND_DERIVED_FROM, EDGE_KIND_SUBTASK_OF, TAG_CIRCUIT_OPEN};
use impromptu_ui::device_auth::{
    DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS,
};
use impromptu_ui::{ServerConfig, ServerHandle};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;

const AUTH_TOKEN: &str = "brief-test-static-secret";

struct Harness {
    _tmp: TempDir,
    addr: SocketAddr,
    primary: Store,
    secondary: Store,
    cfg_path: PathBuf,
    auth_dir: PathBuf,
    bearer: String,
    _srv: ServerHandle,
}

impl Harness {
    async fn start(initial_cfg: &str) -> Self {
        Self::start_with(initial_cfg, |cfg| cfg).await
    }

    async fn start_with(
        initial_cfg: &str,
        tune: impl FnOnce(ServerConfig) -> ServerConfig,
    ) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let p_dir = tmp.path().join("primary");
        let s_dir = tmp.path().join("secondary");
        let auth_dir = tmp.path().join("auth");
        let plug_dir = tmp.path().join("empty_plugins");
        for d in [&p_dir, &s_dir, &plug_dir] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let p_db = p_dir.join("store.db");
        let s_db = s_dir.join("store.db");
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(&cfg_path, initial_cfg).expect("write config");

        let primary = open_store_path(&p_db).expect("open primary");
        let secondary = open_store_path(&s_db).expect("open secondary");

        impromptu_ui::register_ui_assets!(impromptu_ui_assets);
        let mut cfg = ServerConfig::new(&p_db).with_store("secondary", &s_db);
        cfg.port = 0;
        cfg.poll_ms = 25;
        cfg.hot_reload = false;
        cfg.auth_token = Some(AUTH_TOKEN.into());
        cfg.device_auth = true;
        cfg.auth_dir = Some(auth_dir.clone());
        cfg.config_path = Some(cfg_path.clone());
        cfg.plugin_roots = vec![plug_dir.clone()];
        cfg.builtin_plugin_roots = vec![plug_dir];
        let cfg = tune(cfg);
        let srv = impromptu_ui::start_server(cfg).await.expect("start server");
        let addr = srv.addr();
        Self {
            _tmp: tmp,
            addr,
            primary,
            secondary,
            cfg_path,
            auth_dir,
            bearer: format!("Bearer {AUTH_TOKEN}"),
            _srv: srv,
        }
    }

    async fn get(&self, path: &str, extra: &[(&str, &str)]) -> (u16, String, Value) {
        let mut hdrs = vec![("Authorization", self.bearer.as_str())];
        hdrs.extend_from_slice(extra);
        let r = raw_http(self.addr, "GET", path, &hdrs, None).await;
        let val = if r.bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&r.bytes).unwrap_or_else(|_| json!({ "raw": r.body() }))
        };
        (r.status, r.headers, val)
    }

    async fn get_ok(&self, path: &str, extra: &[(&str, &str)]) -> Value {
        let (st, _, val) = self.get(path, extra).await;
        assert_eq!(st, 200, "GET {path} failed ({st}): {val}");
        val
    }

    async fn req_json(
        &self,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: &Value,
    ) -> (u16, String, Value) {
        let origin = format!("http://127.0.0.1:{}", self.addr.port());
        let mut hdrs = vec![
            ("Authorization", self.bearer.as_str()),
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ];
        hdrs.extend_from_slice(extra);
        let raw = serde_json::to_string(body).expect("encode json");
        let r = raw_http(self.addr, method, path, &hdrs, Some(&raw)).await;
        let val = serde_json::from_slice(&r.bytes).unwrap_or_else(|_| json!({ "raw": r.body() }));
        (r.status, r.headers, val)
    }

    async fn post(&self, path: &str, extra: &[(&str, &str)], body: &Value) -> (u16, String, Value) {
        self.req_json("POST", path, extra, body).await
    }

    async fn pair_device(&self, principal: &str, scope: DeviceScope, label: &str) -> String {
        let hello: Value =
            serde_json::from_str(raw_http(self.addr, "GET", "/api/hello", &[], None).await.body())
                .expect("hello");
        let instance_id = hello["instance_id"].as_str().expect("instance_id");
        let ds = DeviceAuthStore::open(&self.auth_dir).expect("device store");
        let offer = ds
            .start_pairing(PairStartInput {
                principal: principal.into(),
                scope,
                label: Some(label.into()),
                ttl_secs: DEFAULT_PAIR_TTL_SECS,
                base_url: None,
                instance_id: instance_id.to_string(),
            })
            .expect("start pairing");
        let resp = raw_http(
            self.addr,
            "POST",
            "/api/auth/pair/exchange",
            &[("Content-Type", "application/json")],
            Some(&json!({ "code": offer.code, "platform": "android" }).to_string()),
        )
        .await;
        assert_eq!(resp.status, 200, "pair exchange: {}", resp.body());
        let body: Value = serde_json::from_str(resp.body()).expect("pair body");
        format!("Bearer {}", body["access_token"].as_str().expect("token"))
    }
}

fn header_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
    raw_headers.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn put_node(store: &Store, id: &str, tags: &[&str], body: Value) {
    put_node_as(store, &human_caller(), id, tags, body);
}

fn put_node_as(store: &Store, caller: &Caller, id: &str, tags: &[&str], body: Value) {
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                body,
                expected_version: None,
            },
        )
        .unwrap_or_else(|e| panic!("put_node {id}: {e}"));
}

fn put_edge(store: &Store, src: &str, dst: Handle, kind: &str) {
    put_edge_as(store, &human_caller(), src, dst, kind);
}

fn put_edge_as(store: &Store, caller: &Caller, src: &str, dst: Handle, kind: &str) {
    store
        .commit_as(
            caller,
            &[],
            &[CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: src.to_string(),
                dst,
                kind: Some(kind.to_string()),
            }],
        )
        .unwrap_or_else(|e| panic!("put_edge {src} --{kind}-->: {e}"));
}

fn set_wait(store: &Store, node_id: &str, targets: &[&str], reason: Option<&str>) {
    set_wait_as(store, &Caller::new("lead"), node_id, targets, reason);
}

fn set_wait_as(
    store: &Store,
    caller: &Caller,
    node_id: &str,
    targets: &[&str],
    reason: Option<&str>,
) {
    set_waiting_on_typed(
        store,
        caller,
        SetWaitingOnReq {
            node_id: node_id.to_string(),
            set: Some(targets.iter().map(|t| (*t).to_string()).collect()),
            reason: reason.map(str::to_string),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("set_wait {node_id}: {e}"));
}

fn decide_items(body: &Value) -> Vec<&Value> {
    body["decide"].as_array().expect("decide array").iter().collect()
}

fn find_decide<'a>(body: &'a Value, id: &str) -> Option<&'a Value> {
    decide_items(body).into_iter().find(|it| it["id"].as_str() == Some(id))
}

fn seed_quota(store: &Store, bucket: &str, label: &str, remaining: f64, now_ms: i64) {
    let tel = impromptu_telemetry::telemetry_store(store).expect("telemetry_store");
    tel.ensure_table(&QuotaProfileRecord::SCHEMA).expect("ensure quota table");
    let rec = QuotaProfileRecord::from_profile(&QuotaProfile {
        bucket_key: bucket.into(),
        provider: "acme".into(),
        surface: "api".into(),
        bucket_id: bucket.rsplit(':').next().unwrap_or(bucket).into(),
        display_name: label.into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        updated_ms: now_ms,
        stale_after_ms: 600_000,
        constraints: vec![QuotaConstraint::RollingBudget {
            id: "w5h".into(),
            window_ms: 5 * 3_600_000,
            unit: "tokens".into(),
            remaining_fraction: Some(remaining),
            remaining_units: None,
            limit_units: None,
            reset_at_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: vec![],
        }],
        ..Default::default()
    })
    .expect("quota record");
    tel.table_put(&Caller::new("system"), &rec, None, false).expect("put quota");
}

fn write_cfg(path: &Path, content: &str) {
    std::fs::write(path, content).expect("write cfg");
}

#[tokio::test]
async fn brief_deduplicates_linked_thread_task_inbox_and_ranks_by_cost_of_waiting() {
    let h = Harness::start("").await;
    let now = epoch_now_ms();

    // Thread root + active task + waiting reply + linked inbox decision_request -> 1 row.
    put_node(
        &h.primary,
        "th-omni",
        &["message", "channel:main"],
        json!({ "body": "Pick omnibox channel syntax", "channel": "main", "created_at": now - 60_000 }),
    );
    put_node(
        &h.primary,
        "task-omni",
        &["task", "status:needs_decision", "priority:1"],
        json!({
            "title": "Omnibox channel syntax",
            "status": "needs_decision",
            "priority": 1,
            "thread_id": "th-omni",
            "channel": "main",
            "updated_at_ms": now - 50_000,
            "decision": {
                "id": "dec-1",
                "kind": "choice",
                "question": "Which prefix for channel switch?",
                "options": [">ch", "#ch"],
                "recommendation": ">ch",
                "requested_by": "agent:lead",
                "requested_at_ms": now - 50_000,
                "inbox_id": "inb-omni"
            }
        }),
    );
    set_wait(&h.primary, "task-omni", &["human:owner"], Some("pick prefix"));
    let reply = reply_in_store(
        &h.primary,
        &Caller::new("lead"),
        ReplyReq {
            body: "Should we use >ch (default) or #ch?".into(),
            channel: Some("main".into()),
            thread_id: Some("th-omni".into()),
            node_id: Some("task-omni".into()),
            waiting_on: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .expect("reply");
    put_node(
        &h.primary,
        "inb-omni",
        &[INBOX_NODE_KIND, "status:pending"],
        json!({
            "inbox_kind": INBOX_KIND_DECISION_REQUEST,
            "status": "pending",
            "title": "Omnibox channel syntax",
            "prompt": "Which prefix for channel switch?",
            "options": [">ch", "#ch", "/ch"],
            "recommendation": ">ch",
            "target_ref": "node:task-omni",
            "thread_id": "th-omni",
            "created_at_ms": now - 55_000
        }),
    );
    put_edge(&h.primary, "inb-omni", Handle::Node("task-omni".into()), EDGE_KIND_INBOX_FOR);
    set_wait_as(&h.primary, &human_caller(), "inb-omni", &["human:owner"], Some("pick prefix"));

    // Task + linked inbox review_request -> 1 review row.
    put_node(
        &h.primary,
        "task-rev",
        &["task", "status:in_review", "priority:2"],
        json!({
            "title": "Review auth refactor",
            "status": "in_review",
            "priority": 2,
            "pending_change": "pr/42",
            "updated_at_ms": now - 30_000
        }),
    );
    put_edge(&h.primary, "task-rev", Handle::Human("owner".into()), EDGE_KIND_REVIEW_BY);
    set_wait(&h.primary, "task-rev", &["human:owner"], Some("review_requested"));
    put_node(
        &h.primary,
        "inb-rev",
        &[INBOX_NODE_KIND, "status:pending"],
        json!({
            "inbox_kind": INBOX_KIND_REVIEW_REQUEST,
            "status": "pending",
            "title": "Sign off auth refactor",
            "target_ref": "node:task-rev"
        }),
    );
    put_edge(&h.primary, "inb-rev", Handle::Node("task-rev".into()), EDGE_KIND_INBOX_FOR);

    // P0 urgent input_request (must rank first) + two P3 decisions differing in age.
    put_node(
        &h.primary,
        "inb-p0",
        &[INBOX_NODE_KIND, "status:pending"],
        json!({
            "inbox_kind": INBOX_KIND_INPUT_REQUEST,
            "status": "pending",
            "priority": 0,
            "title": "Confirm release tag",
            "prompt": "Enter release tag",
            "created_at_ms": now - 10_000
        }),
    );
    put_node(
        &h.primary,
        "inb-p3-old",
        &[INBOX_NODE_KIND, "status:pending"],
        json!({
            "inbox_kind": INBOX_KIND_DECISION_REQUEST,
            "status": "pending",
            "priority": 3,
            "title": "Older low-prio question",
            "prompt": "Keep old banner?",
            "created_at_ms": now - 300_000
        }),
    );
    put_node(
        &h.primary,
        "inb-p3-new",
        &[INBOX_NODE_KIND, "status:pending"],
        json!({
            "inbox_kind": INBOX_KIND_DECISION_REQUEST,
            "status": "pending",
            "priority": 3,
            "title": "Newer low-prio question",
            "prompt": "Rename icon?",
            "created_at_ms": now - 5_000
        }),
    );

    // Tool access + elevation + tool_access-only task wait (no duplicate task decision row).
    put_node(
        &h.primary,
        "task-aod",
        &["task", "status:in_progress", "priority:1"],
        json!({ "title": "Fetch docs", "status": "in_progress", "priority": 1 }),
    );
    set_wait(&h.primary, "task-aod", &["human:owner"], Some("tool_access:inb-aod"));
    put_node(
        &h.primary,
        "inb-aod",
        &[INBOX_NODE_KIND, "status:pending"],
        json!({
            "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
            "status": "pending",
            "priority": 1,
            "tool": "run_shell_command",
            "action": "net",
            "target": "example.com",
            "reason": "download spec",
            "task_id": "task-aod",
            "created_at_ms": now - 40_000
        }),
    );
    put_node(
        &h.primary,
        "inb-elev",
        &[INBOX_NODE_KIND, "status:pending"],
        json!({
            "inbox_kind": INBOX_KIND_ELEVATION_REQUEST,
            "status": "pending",
            "priority": 1,
            "elevation_id": "elev-1",
            "scope": "roster_admin",
            "reason": "rotate pool",
            "created_at_ms": now - 20_000
        }),
    );

    let body = h.get_ok("/api/brief", &[]).await;
    let items = decide_items(&body);
    let ids: Vec<&str> = items.iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(body["decide_count"], 7, "expected 7 deduped rows, got {ids:?}");
    assert_eq!(
        ids,
        vec![
            "decision:inbox:inb-p0",
            "approval:inbox:inb-aod",
            "approval:inbox:inb-elev",
            "decision:task:task-omni",
            "review:task:task-rev",
            "decision:inbox:inb-p3-old",
            "decision:inbox:inb-p3-new",
        ],
        "unexpected ranking: {ids:?}"
    );

    // Merged decision carries richest options (3), default, reply_target, and all linked IDs.
    let omni = find_decide(&body, "decision:task:task-omni").expect("omni row");
    assert_eq!(omni["kind"], "decision");
    assert_eq!(omni["options"].as_array().unwrap().len(), 3);
    assert_eq!(omni["default_option"], ">ch");
    assert_eq!(omni["links"]["task_id"], "task-omni");
    assert_eq!(omni["links"]["thread_id"], "th-omni");
    assert_eq!(omni["links"]["inbox_id"], "inb-omni");
    assert!(
        omni["links"]["message_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(reply.message.id.as_str())),
        "missing reply message id in {omni}"
    );
    assert_eq!(omni["reply_target"]["thread_id"], "th-omni");
    let acts = omni["actions"].as_array().unwrap();
    assert!(acts.iter().any(|a| a["path"] == "/api/tasks/task-omni/decide"));
    assert!(acts.iter().any(|a| a["id"] == "reply" && a["door"] == "two_way"));
    assert!(acts.iter().any(|a| a["id"] == "snooze" && a["door"] == "two_way"));
    assert!(acts.iter().any(|a| a["id"] == "dismiss" && a["door"] == "two_way"));

    // Elevation approval is one_way with confirm spec.
    let elev = find_decide(&body, "approval:inbox:inb-elev").expect("elev");
    let approve = elev["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "approve")
        .expect("approve action");
    assert_eq!(approve["door"], "one_way");
    assert!(approve["confirm"].is_object());

    // Lightweight ?summary=1 matches decide_count and omits full lists.
    let sum = h.get_ok("/api/brief?summary=1", &[]).await;
    assert_eq!(sum["decide_count"], 7);
    assert!(sum.get("decide").is_none());
    assert!(sum.get("know").is_none());
    assert!(sum.get("in_motion").is_none());
}

#[tokio::test]
async fn brief_surfaces_true_stops_only_and_filters_non_viewer_waits() {
    let cfg = r#"
[[flywheel.health.suites]]
id = "arch"
label = "Arch Gate"
gate = "blocking"
enabled = true

[[flywheel.health.suites]]
id = "perf"
label = "Perf Suite"
gate = "triage"
enabled = true

[[flywheel.health.suites]]
id = "lint"
label = "Lint Suite"
gate = "triage"
enabled = true
"#;
    let h = Harness::start(cfg).await;
    let now = epoch_now_ms();
    let old = now - 6 * 3_600_000;

    // Live working worker + reviewer.
    for (id, work) in [("worker-live", "t-long"), ("rev-live", "t-long-rev"), ("worker-cap", "t-cap-live")] {
        put_node_as(
            &h.primary,
            &Caller::new(id),
            &format!("agent:{id}"),
            &["actor", "agent"],
            json!({
                "working_on": work,
                "heartbeat_ms": now,
                "offline": false,
                "meta": { "active_turn": true }
            }),
        );
    }

    // Quiet / auto-handled tasks (MUST NOT appear in decide).
    put_node(&h.primary, "t-long", &["task", "status:in_progress"], json!({
        "title": "Long running", "status": "in_progress", "dispatched_worker": "worker-live", "updated_at_ms": old
    }));
    put_edge_as(
        &h.primary,
        &Caller::new("worker-live"),
        "agent:worker-live",
        Handle::Node("t-long".into()),
        EDGE_KIND_WORKING_ON,
    );
    put_node(&h.primary, "t-long-rev", &["task", "status:in_review"], json!({
        "title": "Long review", "status": "in_review", "updated_at_ms": old
    }));
    put_edge(&h.primary, "t-long-rev", Handle::Agent("rev-live".into()), EDGE_KIND_REVIEW_BY);
    put_node(&h.primary, "t-retry-ok", &["task", "status:in_progress"], json!({
        "title": "Below cap retry", "status": "in_progress", "auto_dispatched": true,
        "needs_redispatch": true, "consecutive_failures": 1, "updated_at_ms": old
    }));
    put_node(&h.primary, "t-peel-ok", &["task", "status:in_progress"], json!({
        "title": "Auto-rebasing peel", "status": "in_progress", "auto_dispatched": true,
        "needs_redispatch": true, "peel_count": 3, "conflict_peeled": true, "updated_at_ms": old
    }));
    put_node(&h.primary, "t-auto-rev", &["task", "status:in_review"], json!({
        "title": "Routine review", "status": "in_review", "updated_at_ms": old
    }));
    set_wait(&h.primary, "t-auto-rev", &["role:reviewer"], None);
    put_node(&h.primary, "t-approved", &["task", "status:approved"], json!({
        "title": "Routine approved", "status": "approved", "pending_change": "pr/9", "updated_at_ms": old
    }));
    put_node(&h.primary, "t-dep-blk", &["task", "status:blocked"], json!({
        "title": "Dep blocked", "status": "blocked", "blocked_kind": "dependency"
    }));
    put_node(&h.primary, "t-cap-live", &["task", "status:in_progress"], json!({
        "title": "Retry capped but live worker", "status": "in_progress",
        "consecutive_failures": 5, "dispatched_worker": "worker-cap"
    }));
    put_node(&h.primary, "t-stopped", &["task", "status:blocked", "stopped", TAG_CIRCUIT_OPEN], json!({
        "title": "Operator stopped", "status": "blocked", "stopped": true
    }));
    // Non-viewer waits (MUST NOT leak).
    put_node(&h.primary, "t-wait-agent", &["task", "status:in_progress"], json!({
        "title": "Waiting on agent", "status": "in_progress"
    }));
    set_wait(&h.primary, "t-wait-agent", &["agent:worker-1"], None);
    put_node(&h.primary, "t-wait-other", &["task", "status:needs_decision"], json!({
        "title": "Waiting on other", "status": "needs_decision"
    }));
    set_wait(&h.primary, "t-wait-other", &["human:other"], None);
    put_node(&h.primary, "msg-other", &["message", "channel:main"], json!({
        "body": "Question for other", "channel": "main"
    }));
    set_wait(&h.primary, "msg-other", &["human:other"], None);
    put_node(&h.primary, "inb-other", &[INBOX_NODE_KIND, "status:pending"], json!({
        "inbox_kind": INBOX_KIND_DECISION_REQUEST, "status": "pending", "prompt": "For other"
    }));
    set_wait_as(&h.primary, &human_caller(), "inb-other", &["human:other"], None);

    // True stops (MUST appear in decide as `blocked`).
    put_node(&h.primary, "t-circuit", &["task", "status:blocked", "parked", TAG_CIRCUIT_OPEN], json!({
        "title": "Circuit open task", "status": "blocked", "blocked_reason": "3 crashes"
    }));
    put_node(&h.primary, "t-capped", &["task", "status:in_progress"], json!({
        "title": "Exhausted retries", "status": "in_progress", "consecutive_failures": 5
    }));
    put_node(&h.primary, "t-ext", &["task", "status:blocked"], json!({
        "title": "External blocker", "status": "blocked", "blocked_kind": "external",
        "blocked_reason": "awaiting vendor cert"
    }));
    put_node(&h.primary, "t-owner-blk", &["task", "status:blocked"], json!({
        "title": "Owner hold", "status": "blocked", "blocked_kind": "owner",
        "blocked_reason": "manual freeze"
    }));
    put_node(
        &h.primary,
        &format!("state:human:owner:{STATE_TASK_DISPATCH_STATE}"),
        &["state"],
        json!({ "circuit_open": true, "circuit_reason": "canary failed", "circuit_opened_at_ms": now - 10_000 }),
    );
    put_node(
        &h.primary,
        "state:human:owner:flywheel.promote_train.state",
        &["state", "flywheel"],
        json!({ "blocked_culprit_cl": 501, "last_error": "readyz failed", "updated_at_ms": now - 8_000 }),
    );
    put_node(&h.primary, "flywheel_health_snapshot:arch", &["flywheel_health_snapshot"], json!({
        "suite_id": "arch", "label": "Arch Gate", "gate": "blocking",
        "last_status": "fail", "last_run_at_ms": now - 5_000, "last_error": "ratchet regressed"
    }));
    put_node(&h.primary, "flywheel_health_snapshot:perf", &["flywheel_health_snapshot"], json!({
        "suite_id": "perf", "label": "Perf Suite", "gate": "triage",
        "last_status": "timeout", "last_run_at_ms": now - 4_000
    }));
    put_node(&h.primary, "flywheel_health_snapshot:lint", &["flywheel_health_snapshot"], json!({
        "suite_id": "lint", "label": "Lint Suite", "gate": "triage",
        "last_status": "warn", "last_run_at_ms": now - 3_000
    }));

    let body = h.get_ok("/api/brief", &[]).await;
    let mut ids: Vec<&str> = decide_items(&body).iter().filter_map(|i| i["id"].as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![
            "blocked:lane:dispatch:breaker",
            "blocked:lane:promote",
            "blocked:suite:arch",
            "blocked:suite:perf",
            "blocked:task:t-capped",
            "blocked:task:t-circuit",
            "blocked:task:t-ext",
            "blocked:task:t-owner-blk",
        ],
        "unexpected decide set: {ids:?}"
    );
    for it in decide_items(&body) {
        assert_eq!(it["kind"], "blocked", "expected blocked: {it}");
    }
    // Warning suite lands in know.heads_up, not decide.
    let heads = body["know"]["heads_up"].as_array().expect("heads_up");
    assert!(heads.iter().any(|x| x["id"] == "heads_up:suite:lint"), "{heads:?}");
}

#[tokio::test]
async fn brief_watermark_know_deltas_narrative_snooze_and_revision_fenced_dismiss() {
    let cfg = r#"
[[flywheel.health.suites]]
id = "arch"
label = "Arch Gate"
gate = "blocking"
enabled = true
"#;
    let h = Harness::start(cfg).await;
    let now = epoch_now_ms();

    // Parent goal with 2 recently done children + 1 active child; 1 stale done task (>24h).
    put_node(&h.primary, "goal-1", &["task", "status:in_progress"], json!({
        "title": "Polish navigation", "status": "in_progress", "priority": 1
    }));
    for (cid, title, chg, ts) in [
        ("t-d1", "Nav reorder", "pr/10", now - 3_600_000),
        ("t-d2", "Escape clears filter", "pr/11", now - 1_800_000),
    ] {
        put_node(&h.primary, cid, &["task", "status:done"], json!({
            "title": title, "status": "done", "submitted_change": chg, "completed_at_ms": ts
        }));
        put_edge(&h.primary, cid, Handle::Node("goal-1".into()), EDGE_KIND_SUBTASK_OF);
    }
    put_node(&h.primary, "t-act", &["task", "status:in_progress"], json!({
        "title": "Mobile overflow", "status": "in_progress"
    }));
    put_edge(&h.primary, "t-act", Handle::Node("goal-1".into()), EDGE_KIND_SUBTASK_OF);
    put_node(&h.primary, "t-old-done", &["task", "status:done"], json!({
        "title": "Ancient fix", "status": "done", "completed_at_ms": now - 30 * 3_600_000
    }));

    // Resolved decision thread since 24h.
    put_node(&h.primary, "th-res", &["message", "channel:main"], json!({
        "body": "Approve color palette?", "channel": "main", "thread_id": "th-res"
    }));
    set_wait(&h.primary, "th-res", &["human:owner"], Some("palette"));
    set_wait(&h.primary, "th-res", &[], Some("decided"));

    // Open decide item (failing suite) + open question.
    put_node(&h.primary, "flywheel_health_snapshot:arch", &["flywheel_health_snapshot"], json!({
        "suite_id": "arch", "label": "Arch Gate", "gate": "blocking",
        "last_status": "fail", "last_run_at_ms": now - 2_000, "last_error": "run 1 failed"
    }));
    put_node(&h.primary, "inb-keep", &[INBOX_NODE_KIND, "status:pending"], json!({
        "inbox_kind": INBOX_KIND_DECISION_REQUEST, "status": "pending",
        "title": "Keep open across caught up", "prompt": "Proceed?"
    }));

    // Valid brief_note + tight quota + staged diff draft (plus local_only excluded).
    let seq_before_note = h.primary.head_seq().unwrap();
    put_node_as(&h.primary, &Caller::new("cos"), "bn-1", &["brief_note"], json!({
        "schema_version": 1,
        "summary": "Two navigation slices landed; arch gate needs a rerun.",
        "highlights": ["Nav reorder shipped", "Arch gate failed once"],
        "as_of_ms": now - 1_000,
        "as_of_seq": seq_before_note,
        "since_ms": now - 4_000_000
    }));
    seed_quota(&h.primary, "acme:api:slot-a", "Slot A", 0.12, now);
    seed_quota(&h.primary, "acme:api:slot-ok", "Slot OK", 0.80, now);
    put_node(&h.primary, "dcmt-1", &["diff_comment", "status:open", "diff:publish:local_draft", "diff:reply"], json!({
        "change_ref": "review:git:101", "change_key": "git-101", "publish_state": "local_draft",
        "body": "Done, added regression test.", "parent_id": "dcmt-0",
        "anchor": { "kind": "change", "rev_id": "r1", "snapshot_hash": "h1" },
        "author": { "id": "worker-1", "display_name": "Worker", "kind": "agent" },
        "updated_at_ms": now - 500
    }));
    put_node(&h.primary, "dcmt-local", &["diff_comment", "status:open", "diff:publish:local_only"], json!({
        "change_ref": "review:git:101", "change_key": "git-101", "publish_state": "local_only",
        "body": "Private scratch",
        "anchor": { "kind": "change", "rev_id": "r1", "snapshot_hash": "h1" },
        "author": { "id": "owner", "display_name": "Owner", "kind": "human" }
    }));

    // First visit: 24h window, grouped shipped, narrative present, quota alert only for slot-a.
    let b1 = h.get_ok("/api/brief", &[]).await;
    assert_eq!(b1["watermark"]["first_visit"], true);
    assert_eq!(b1["watermark"]["can_undo"], false);
    assert_eq!(b1["decide_count"], 2);
    let shipped = b1["know"]["shipped"].as_array().expect("shipped");
    let goal_grp = shipped.iter().find(|g| g["id"] == "shipped:goal:goal-1").expect("goal group");
    assert_eq!(goal_grp["count"], 2);
    assert!(shipped.iter().any(|g| g["id"] == "shipped:thread:th-res"), "{shipped:?}");
    assert!(!shipped.iter().any(|g| g["id"] == "shipped:task:t-old-done"));
    assert_eq!(b1["know"]["narrative"]["id"], "bn-1");
    let heads = b1["know"]["heads_up"].as_array().unwrap();
    assert!(heads.iter().any(|x| x["id"] == "heads_up:quota:acme:api:slot-a"));
    assert!(!heads.iter().any(|x| x["id"] == "heads_up:quota:acme:api:slot-ok"));
    let staged = b1["know"]["staged"].as_array().unwrap();
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0]["change_ref"], "review:git:101");
    assert_eq!(b1["in_motion"]["counts"]["running"], 1);
    assert_eq!(b1["in_motion"]["goals"][0]["id"], "goal-1");
    assert_eq!(b1["in_motion"]["goals"][0]["done"], 2);
    assert_eq!(b1["in_motion"]["goals"][0]["total"], 3);
    assert_eq!(b1["in_motion"]["quota"]["remaining_pct"], 12);
    assert_eq!(b1["in_motion"]["health"]["status"], "failing");

    // undo_caught_up with no history -> 409.
    let (st, _, _) = h.post("/api/brief/actions", &[], &json!({ "action": "undo_caught_up" })).await;
    assert_eq!(st, 409);

    // mark_caught_up clears know.shipped & stale narrative, NEVER hides decide.
    let (st, _, m1) = h.post("/api/brief/actions", &[], &json!({ "action": "mark_caught_up" })).await;
    assert_eq!(st, 200, "{m1}");
    let wm1_ms = m1["watermark"]["caught_up_at_ms"].as_i64().unwrap();
    let wm1_seq = m1["watermark"]["caught_up_seq"].as_u64().unwrap();
    let b2 = h.get_ok("/api/brief", &[]).await;
    assert_eq!(b2["watermark"]["first_visit"], false);
    assert_eq!(b2["watermark"]["can_undo"], true);
    assert_eq!(b2["decide_count"], 2, "mark_caught_up must never hide decide");
    assert_eq!(b2["know"]["shipped"].as_array().unwrap().len(), 0);
    assert!(b2["know"].get("narrative").is_none(), "stale brief_note must be omitted");

    // Second mark_caught_up -> undo restores exact (wm1_ms, wm1_seq).
    tokio::time::sleep(Duration::from_millis(15)).await;
    let (st, _, m2) = h.post("/api/brief/actions", &[], &json!({ "action": "mark_caught_up" })).await;
    assert_eq!(st, 200, "{m2}");
    assert!(m2["watermark"]["caught_up_at_ms"].as_i64().unwrap() > wm1_ms);
    let (st, _, u2) = h.post("/api/brief/actions", &[], &json!({ "action": "undo_caught_up" })).await;
    assert_eq!(st, 200, "{u2}");
    assert_eq!(u2["watermark"]["caught_up_at_ms"], wm1_ms);
    assert_eq!(u2["watermark"]["caught_up_seq"], wm1_seq);
    assert_eq!(u2["watermark"]["first_visit"], false);

    // Stale-since_ms brief_note is omitted; fresh watermark-fenced note appears.
    let after_ms = epoch_now_ms();
    let after_seq = h.primary.head_seq().unwrap();
    put_node_as(&h.primary, &Caller::new("cos"), "bn-stale-since", &["brief_note"], json!({
        "summary": "Covers old window", "as_of_ms": after_ms, "as_of_seq": after_seq, "since_ms": wm1_ms - 100
    }));
    assert!(h.get_ok("/api/brief", &[]).await["know"].get("narrative").is_none());
    put_node_as(&h.primary, &Caller::new("cos"), "bn-fresh", &["brief_note"], json!({
        "summary": "Fresh post-watermark brief.", "as_of_ms": after_ms, "as_of_seq": after_seq,
        "since_ms": wm1_ms, "since_seq": wm1_seq
    }));
    assert_eq!(h.get_ok("/api/brief", &[]).await["know"]["narrative"]["id"], "bn-fresh");

    // Revision-fenced dismiss -> undismiss -> dismiss -> new failure run re-surfaces!
    let r1 = find_decide(&b2, "blocked:suite:arch").unwrap()["revision"].as_str().unwrap().to_string();
    let (st, _, _) = h.post("/api/brief/actions", &[], &json!({
        "action": "dismiss", "item_id": "blocked:suite:arch", "revision": r1
    })).await;
    assert_eq!(st, 200);
    let bd = h.get_ok("/api/brief", &[]).await;
    assert!(find_decide(&bd, "blocked:suite:arch").is_none());
    assert_eq!(bd["decide_count"], 1);
    assert_eq!(bd["dismissed_count"], 1);

    let (st, _, _) = h.post("/api/brief/actions", &[], &json!({
        "action": "undismiss", "item_id": "blocked:suite:arch", "revision": r1
    })).await;
    assert_eq!(st, 200);
    assert!(find_decide(&h.get_ok("/api/brief", &[]).await, "blocked:suite:arch").is_some());

    let (st, _, _) = h.post("/api/brief/actions", &[], &json!({
        "action": "dismiss", "item_id": "blocked:suite:arch", "revision": r1
    })).await;
    assert_eq!(st, 200);
    put_node(&h.primary, "flywheel_health_snapshot:arch", &["flywheel_health_snapshot"], json!({
        "suite_id": "arch", "label": "Arch Gate", "gate": "blocking",
        "last_status": "fail", "last_run_at_ms": epoch_now_ms(), "last_error": "run 2 failed"
    }));
    let br = h.get_ok("/api/brief", &[]).await;
    let arch2 = find_decide(&br, "blocked:suite:arch").expect("re-surfaced on r2");
    assert_ne!(arch2["revision"].as_str().unwrap(), r1);

    // Snooze hides until until_ms, sets next_expiry_ms, and auto-reappears past expiry (even with ETag).
    let until_ms = epoch_now_ms() + 600;
    let (st, _, _) = h.post("/api/brief/actions", &[], &json!({
        "action": "snooze", "item_id": "decision:inbox:inb-keep", "until_ms": until_ms
    })).await;
    assert_eq!(st, 200);
    let (st, hdrs, bs) = h.get("/api/brief", &[]).await;
    assert_eq!(st, 200);
    assert!(find_decide(&bs, "decision:inbox:inb-keep").is_none());
    assert_eq!(bs["snoozed_count"], 1);
    assert!(bs["next_expiry_ms"].as_i64().unwrap() <= until_ms);
    let snoozed_etag = header_val(&hdrs, "etag").expect("etag").to_string();

    let wait_ms = (until_ms + 40 - epoch_now_ms()).max(0) as u64;
    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    let (st, _, be) = h.get("/api/brief", &[("If-None-Match", &snoozed_etag)]).await;
    assert_eq!(st, 200, "expired snooze must bypass 304 and return 200");
    assert!(find_decide(&be, "decision:inbox:inb-keep").is_some());
    assert_eq!(be["snoozed_count"], 0);
}

#[tokio::test]
async fn brief_disabled_plugins_omit_sources_metrics_and_links_cleanly() {
    let base_suites = r#"
[[flywheel.health.suites]]
id = "arch"
label = "Arch Gate"
gate = "blocking"
enabled = true
"#;
    let h = Harness::start(base_suites).await;
    let now = epoch_now_ms();

    put_node(&h.primary, "t-1", &["task", "status:needs_decision"], json!({
        "title": "Task decision", "status": "needs_decision"
    }));
    put_node(&h.primary, "t-done", &["task", "status:done"], json!({
        "title": "Done task", "status": "done", "completed_at_ms": now - 1_000
    }));
    put_node(&h.primary, "bind-1", &["flywheel_binding", "triage:pending"], json!({
        "binding_id": "bind-1", "title": "GH #142", "source_name": "github",
        "revision_fingerprint": "fp-1", "triage_state": { "state": "pending" }
    }));
    put_node(&h.primary, "flywheel_health_snapshot:arch", &["flywheel_health_snapshot"], json!({
        "suite_id": "arch", "label": "Arch Gate", "gate": "blocking",
        "last_status": "fail", "last_run_at_ms": now - 1_000
    }));
    seed_quota(&h.primary, "acme:api:fast", "Fast", 0.05, now);
    put_node(&h.primary, "drev:k1", &["diff_review", "status:open"], json!({
        "change_key": "k1", "synced_at_ms": now - 1_000,
        "review": {
            "change_ref": "review:git:77", "provider": "git", "state": "pending",
            "latest_rev": "r3", "viewer_relation": "incoming",
            "participants": [{
                "id": "owner", "display_name": "Owner", "kind": "human",
                "principal": "human:owner", "role": "reviewer", "verdict": "pending",
                "in_attention": true
            }]
        }
    }));
    put_node(&h.primary, "dcmt-k1", &["diff_comment", "status:open", "diff:publish:local_draft"], json!({
        "change_ref": "review:git:77", "change_key": "k1", "publish_state": "local_draft",
        "body": "LGTM", "anchor": { "kind": "change", "rev_id": "r3", "snapshot_hash": "h3" },
        "author": { "id": "owner", "display_name": "Owner", "kind": "human" }
    }));
    put_node(&h.primary, "vc_dash", &["view_class", "status:active"], json!({
        "id": "vc_dash", "slug": "dash", "title": "Ops Dash", "lifecycle": "active",
        "class_version": 1, "lkg_version": 1, "staged_version": 2, "spec_sha256": "abc"
    }));

    // All enabled -> all 5 sources present.
    let all = h.get_ok("/api/brief", &[]).await;
    assert_eq!(all["decide_count"], 5, "{:?}", all["decide"]);
    assert!(find_decide(&all, "approval:view_class:vc_dash").is_some());
    assert!(find_decide(&all, "review:diff:k1").is_some());
    assert!(find_decide(&all, "triage:binding:bind-1").is_some());
    assert_eq!(all["in_motion"]["quota"]["health"], "danger");
    assert_eq!(all["in_motion"]["health"]["status"], "failing");

    // Disable all 5 optional plugins -> 0 500s, null metrics (never fake 0), links omitted.
    write_cfg(
        &h.cfg_path,
        &format!(
            "{base_suites}\n[plugins.tasks]\nenabled = false\n[plugins.flywheel]\nenabled = false\n\
             [plugins.models]\nenabled = false\n[plugins.diff]\nenabled = false\n\
             [plugins.views]\nenabled = false\n"
        ),
    );
    let off = h.get_ok("/api/brief", &[]).await;
    assert_eq!(off["decide_count"], 0, "{:?}", off["decide"]);
    assert_eq!(off["know"]["shipped"].as_array().unwrap().len(), 0);
    assert_eq!(off["know"]["heads_up"].as_array().unwrap().len(), 0);
    assert_eq!(off["know"]["staged"].as_array().unwrap().len(), 0);
    assert!(off["in_motion"]["quota"].is_null());
    assert!(off["in_motion"]["health"].is_null());
    assert!(off["in_motion"]["counts"]["running"].is_null());
    assert!(off["in_motion"]["counts"]["active"].is_null());
    let views: Vec<&str> = off["in_motion"]["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["view"].as_str())
        .collect();
    assert_eq!(views, vec!["agents"]);
}

#[tokio::test]
async fn brief_auth_idempotency_etag_and_multi_viewer_multi_store_isolation() {
    let h = Harness::start("").await;
    let now = epoch_now_ms();

    // 401 unauthenticated (even with If-None-Match: *).
    assert_eq!(raw_http(h.addr, "GET", "/api/brief", &[("If-None-Match", "*")], None).await.status, 401);
    assert_eq!(
        raw_http(
            h.addr,
            "POST",
            "/api/brief/actions",
            &[("Content-Type", "application/json")],
            Some(r#"{"action":"mark_caught_up"}"#),
        )
        .await
        .status,
        401
    );

    // DeviceScope: ReadOnly can GET, gets 403 on POST; Owner can POST.
    let ro = h.pair_device("human:owner", DeviceScope::ReadOnly, "ro").await;
    let owner_dev = h.pair_device("human:owner", DeviceScope::Owner, "own").await;
    let ro_get = raw_http(h.addr, "GET", "/api/brief", &[("Authorization", &ro)], None).await;
    assert_eq!(ro_get.status, 200);
    let ro_post = raw_http(
        h.addr,
        "POST",
        "/api/brief/actions",
        &[("Authorization", &ro), ("Content-Type", "application/json")],
        Some(r#"{"action":"mark_caught_up"}"#),
    )
    .await;
    assert_eq!(ro_post.status, 403);

    // Non-human & tainted callers -> 403.
    for hdrs in [
        vec![("x-impromptu-principal", "agent:worker-1")],
        vec![("x-impromptu-tainted", "true")],
        vec![("x-impromptu-provenance", "untrusted_data")],
    ] {
        let (st, _, _) = h.post("/api/brief/actions", &hdrs, &json!({ "action": "mark_caught_up" })).await;
        assert_eq!(st, 403, "expected 403 for {hdrs:?}");
    }

    // Seed viewer-specific waits & secondary store task.
    put_node(&h.primary, "msg-alice", &["message", "channel:main"], json!({ "body": "For Alice" }));
    set_wait(&h.primary, "msg-alice", &["human:alice"], None);
    put_node(&h.primary, "msg-bob", &["message", "channel:main"], json!({ "body": "For Bob" }));
    set_wait(&h.primary, "msg-bob", &["human:bob"], None);
    put_node(&h.primary, "t-done-p", &["task", "status:done"], json!({
        "title": "Primary shipped", "status": "done", "completed_at_ms": now - 1_000
    }));
    put_node(&h.secondary, "t-done-s", &["task", "status:done"], json!({
        "title": "Secondary shipped", "status": "done", "completed_at_ms": now - 1_000
    }));

    // ETag/304 + Vary: Cookie + private, no-cache + cross-viewer/cross-store isolation.
    let (st, ah, ab) = h.get("/api/brief", &[("x-impromptu-principal", "human:alice")]).await;
    assert_eq!(st, 200);
    assert_eq!(ab["decide_count"], 1);
    assert_eq!(ab["decide"][0]["id"], "decision:thread:msg-alice");
    let etag_a = header_val(&ah, "etag").expect("etag").to_string();
    assert!(etag_a.starts_with("W/\""), "{etag_a}");
    assert!(header_val(&ah, "cache-control").unwrap().contains("private"));
    assert!(header_val(&ah, "vary").unwrap().contains("Cookie"));

    let (st304, _, _) = h
        .get("/api/brief", &[("x-impromptu-principal", "human:alice"), ("If-None-Match", &etag_a)])
        .await;
    assert_eq!(st304, 304);

    let (st_bob, bh, bb) = h
        .get("/api/brief", &[("x-impromptu-principal", "human:bob"), ("If-None-Match", &etag_a)])
        .await;
    assert_eq!(st_bob, 200);
    assert_ne!(header_val(&bh, "etag").unwrap(), etag_a);
    assert_eq!(bb["decide_count"], 1);
    assert_eq!(bb["decide"][0]["id"], "decision:thread:msg-bob");

    let (st_sec, sh, sb) = h
        .get("/api/brief?store_id=secondary", &[("x-impromptu-principal", "human:alice"), ("If-None-Match", &etag_a)])
        .await;
    assert_eq!(st_sec, 200);
    assert_ne!(header_val(&sh, "etag").unwrap(), etag_a);
    assert_eq!(sb["decide_count"], 0);
    assert_eq!(sb["know"]["shipped"][0]["title"], "Secondary shipped");

    // client_op_id idempotency + mismatch 409 + CAS expected_version 409.
    let (st, _, r1) = h
        .post(
            "/api/brief/actions",
            &[("x-impromptu-principal", "human:alice")],
            &json!({ "action": "mark_caught_up", "client_op_id": "op-brief-1" }),
        )
        .await;
    assert_eq!(st, 200, "{r1}");
    assert_eq!(r1["deduped"], false);
    let (st, _, r2) = h
        .post(
            "/api/brief/actions",
            &[("x-impromptu-principal", "human:alice")],
            &json!({ "action": "mark_caught_up", "client_op_id": "op-brief-1" }),
        )
        .await;
    assert_eq!(st, 200, "{r2}");
    assert_eq!(r2["deduped"], true);
    assert_eq!(r2["state_version"], r1["state_version"]);

    let (st_mm, _, mm) = h
        .post(
            "/api/brief/actions",
            &[("x-impromptu-principal", "human:alice")],
            &json!({ "action": "undo_caught_up", "client_op_id": "op-brief-1" }),
        )
        .await;
    assert_eq!(st_mm, 409, "{mm}");
    assert_eq!(mm["code"], "E_IDEMPOTENCY_MISMATCH");

    let (st_cas, _, _) = h
        .post(
            "/api/brief/actions",
            &[("x-impromptu-principal", "human:alice")],
            &json!({ "action": "mark_caught_up", "expected_version": 999 }),
        )
        .await;
    assert_eq!(st_cas, 409);

    // Alice's watermark does not affect Bob or Alice on secondary store.
    assert_eq!(
        h.get_ok("/api/brief", &[("x-impromptu-principal", "human:bob")]).await["watermark"]["first_visit"],
        true
    );
    assert_eq!(
        h.get_ok("/api/brief?store_id=secondary", &[("x-impromptu-principal", "human:alice")]).await["watermark"]["first_visit"],
        true
    );

    // Undo of Alice's first mark_caught_up restores first_visit: true.
    let (st, _, ua) = h
        .post("/api/brief/actions", &[("x-impromptu-principal", "human:alice")], &json!({ "action": "undo_caught_up" }))
        .await;
    assert_eq!(st, 200, "{ua}");
    assert_eq!(ua["watermark"]["first_visit"], true);

    // Owner device token can mutate cleanly.
    let own_post = raw_http(
        h.addr,
        "POST",
        "/api/brief/actions",
        &[("Authorization", &owner_dev), ("Content-Type", "application/json")],
        Some(r#"{"action":"mark_caught_up"}"#),
    )
    .await;
    assert_eq!(own_post.status, 200, "{}", own_post.body());
}

fn find_action<'a>(item: &'a Value, id: &str) -> Option<&'a Value> {
    item["actions"].as_array()?.iter().find(|a| a["id"].as_str() == Some(id))
}

#[tokio::test]
async fn brief_origin_message_dedup_and_reply_target_clears_both_waits() {
    let h = Harness::start("").await;
    let now = epoch_now_ms();
    let lead = Caller::new("lead");

    // F1 + F2: Flywheel-style task with origin_message_id ONLY (no origin_thread_id) and
    // thread_id == activity_thread_id in a different channel from the origin thread.
    put_node(
        &h.primary,
        "orig-root",
        &["message", "channel:main"],
        json!({ "body": "Make filter chip sleeker", "channel": "main", "created_at": now - 60_000 }),
    );
    put_node(
        &h.primary,
        "fw-thread-t1",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "[task] t-fw-1 created", "channel": "imp::flywheel", "created_at": now - 55_000 }),
    );
    put_node(
        &h.primary,
        "t-fw-1",
        &["task", "status:in_progress", "priority:1", "channel:imp::flywheel"],
        json!({
            "title": "Sleeker filter chip",
            "status": "in_progress",
            "priority": 1,
            "channel": "imp::flywheel",
            "origin_message_id": "orig-root",
            "thread_id": "fw-thread-t1",
            "activity_thread_id": "fw-thread-t1"
        }),
    );
    let ask = reply_in_store(
        &h.primary,
        &lead,
        ReplyReq {
            body: "Prefer option 1 (topbar) or option 2 (floating)?".into(),
            channel: Some("main".into()),
            thread_id: Some("orig-root".into()),
            node_id: None,
            waiting_on: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .expect("agent ask on origin root");
    assert!(
        h.primary.node_get("t-fw-1").unwrap().unwrap().has_tag("waiting:human:owner"),
        "reply_in_store should sync wait onto origin_message_id-linked task"
    );

    let b1 = h.get_ok("/api/brief", &[]).await;
    let ids: Vec<&str> = decide_items(&b1).iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(ids, vec!["decision:task:t-fw-1"], "must collapse into 1 row, got {ids:?}");
    let row = find_decide(&b1, "decision:task:t-fw-1").unwrap();
    let rt = &row["reply_target"];
    assert_eq!(rt["method"], "POST");
    assert_eq!(rt["path"], "/api/reply");
    assert_eq!(rt["thread_id"], "orig-root");
    assert_eq!(rt["channel"], "main");
    assert_eq!(row["links"]["thread_id"], "orig-root");
    assert_eq!(row["links"]["channel"], "main");
    assert!(
        row["links"]["message_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(ask.message.id.as_str()))
    );

    // Execute the emitted reply_target and verify BOTH task & message waits clear.
    let mut payload = serde_json::Map::new();
    payload.insert(rt["field"].as_str().unwrap().into(), json!("Go with option 1"));
    for k in ["thread_id", "node_id", "channel", "source_view"] {
        if let Some(v) = rt.get(k).filter(|v| !v.is_null()) {
            payload.insert(k.into(), v.clone());
        }
    }
    let (st, _, rep) = h
        .req_json(
            rt["method"].as_str().unwrap(),
            rt["path"].as_str().unwrap(),
            &[],
            &Value::Object(payload),
        )
        .await;
    assert!(matches!(st, 200 | 201), "reply failed ({st}): {rep}");
    assert_eq!(rep["message"]["body"]["thread_id"], "orig-root");
    assert_eq!(rep["message"]["body"]["channel"], "main");
    assert!(!h.primary.node_get("t-fw-1").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!h.primary.node_get(&ask.message.id).unwrap().unwrap().has_tag("waiting:human:owner"));
    let b2 = h.get_ok("/api/brief", &[]).await;
    assert_eq!(b2["decide_count"], 0, "both waits must clear, got {:?}", b2["decide"]);

    // F1: derived_from edge to a mid-thread reply (walked via linked_message_ids) also collapses,
    // while an isolated branch node stays separate.
    put_node(
        &h.primary,
        "th-der",
        &["message", "channel:main"],
        json!({ "body": "Root", "channel": "main", "created_at": now - 40_000 }),
    );
    let mid = reply_in_store(
        &h.primary,
        &human_caller(),
        ReplyReq {
            body: "Follow-up directive".into(),
            channel: Some("main".into()),
            thread_id: Some("th-der".into()),
            ..Default::default()
        },
    )
    .expect("mid reply");
    put_node(
        &h.primary,
        "t-der",
        &["task", "status:in_progress", "channel:imp::flywheel"],
        json!({
            "title": "Derived task",
            "status": "in_progress",
            "channel": "imp::flywheel",
            "thread_id": "fw-thread-der",
            "activity_thread_id": "fw-thread-der"
        }),
    );
    put_edge(&h.primary, "t-der", Handle::Node(mid.message.id), EDGE_KIND_DERIVED_FROM);
    set_wait(&h.primary, "t-der", &["human:owner"], Some("thread_ask"));
    reply_in_store(
        &h.primary,
        &lead,
        ReplyReq {
            body: "Confirm derived scope?".into(),
            channel: Some("main".into()),
            thread_id: Some("th-der".into()),
            waiting_on: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .expect("derived ask");
    put_node(
        &h.primary,
        "br-iso",
        &["message", BRANCH_TAG],
        json!({ "body": "Isolated branch ask", "thread_id": "th-der", "isolated": true }),
    );
    set_wait(&h.primary, "br-iso", &["human:owner"], Some("branch_ask"));

    // F2: task with origin_thread_id != activity_thread_id (no waiting message) uses origin
    // thread's own channel ("main"), and activity-thread-only task falls back to PATCH /api/tasks.
    put_node(
        &h.primary,
        "th-orig-only",
        &["message", "channel:main"],
        json!({ "body": "Origin", "channel": "main" }),
    );
    put_node(
        &h.primary,
        "t-orig-only",
        &["task", "status:needs_decision", "channel:imp::flywheel"],
        json!({
            "title": "Origin thread task",
            "status": "needs_decision",
            "channel": "imp::flywheel",
            "thread_id": "fw-thread-orig",
            "activity_thread_id": "fw-thread-orig",
            "origin_thread_id": "th-orig-only"
        }),
    );
    put_node(
        &h.primary,
        "t-act-only",
        &["task", "status:needs_decision", "channel:imp::flywheel"],
        json!({
            "title": "Activity only task",
            "status": "needs_decision",
            "channel": "imp::flywheel",
            "thread_id": "fw-thread-act",
            "activity_thread_id": "fw-thread-act"
        }),
    );

    let b3 = h.get_ok("/api/brief", &[]).await;
    let mut ids3: Vec<&str> = decide_items(&b3).iter().filter_map(|i| i["id"].as_str()).collect();
    ids3.sort_unstable();
    assert_eq!(
        ids3,
        vec![
            "decision:task:t-act-only",
            "decision:task:t-der",
            "decision:task:t-orig-only",
            "decision:thread:th-der",
        ],
        "unexpected rows: {ids3:?}"
    );
    let orig_rt = &find_decide(&b3, "decision:task:t-orig-only").unwrap()["reply_target"];
    assert_eq!(orig_rt["path"], "/api/reply");
    assert_eq!(orig_rt["thread_id"], "th-orig-only");
    assert_eq!(orig_rt["channel"], "main");
    let act_rt = &find_decide(&b3, "decision:task:t-act-only").unwrap()["reply_target"];
    assert_eq!(act_rt["method"], "PATCH");
    assert_eq!(act_rt["path"], "/api/tasks/t-act-only");
    assert_eq!(act_rt["field"], "reply");
}

#[tokio::test]
async fn brief_excludes_rolled_up_container_needs_decision_and_other_deciders() {
    let h = Harness::start("").await;
    let now = epoch_now_ms();

    // Container (lexicographically before leaf) rolled up to needs_decision + viewer leaf -> 1 row,
    // and a waiting reply on the shared origin thread attaches to the leaf, not the container.
    put_node(&h.primary, "th-shared", &["message", "channel:main"], json!({ "body": "Plan", "channel": "main" }));
    put_node(&h.primary, "a-parent-viewer", &["task", "status:needs_decision"], json!({
        "title": "Parent viewer", "status": "needs_decision", "origin_thread_id": "th-shared"
    }));
    put_node(&h.primary, "z-leaf-viewer", &["task", "status:needs_decision"], json!({
        "title": "Leaf viewer", "status": "needs_decision", "origin_thread_id": "th-shared"
    }));
    put_edge(&h.primary, "z-leaf-viewer", Handle::Node("a-parent-viewer".into()), EDGE_KIND_SUBTASK_OF);
    put_node(&h.primary, "msg-shared", &["message", "channel:main"], json!({
        "body": "Which option?", "channel": "main", "thread_id": "th-shared"
    }));
    set_wait(&h.primary, "msg-shared", &["human:owner"], Some("pick"));

    // Rolled-up container with waiting:human:other child -> 0 rows.
    put_node(&h.primary, "parent-other", &["task", "status:needs_decision"], json!({
        "title": "Parent other", "status": "needs_decision"
    }));
    put_node(&h.primary, "leaf-other", &["task", "status:needs_decision"], json!({
        "title": "Leaf other", "status": "needs_decision"
    }));
    put_edge(&h.primary, "leaf-other", Handle::Node("parent-other".into()), EDGE_KIND_SUBTASK_OF);
    set_wait(&h.primary, "leaf-other", &["human:other"], None);

    // Rolled-up container with waiting:agent:* child -> 0 rows.
    put_node(&h.primary, "parent-agent", &["task", "status:needs_decision"], json!({
        "title": "Parent agent", "status": "needs_decision"
    }));
    put_node(&h.primary, "leaf-agent", &["task", "status:needs_decision"], json!({
        "title": "Leaf agent", "status": "needs_decision"
    }));
    put_edge(&h.primary, "leaf-agent", Handle::Node("parent-agent".into()), EDGE_KIND_SUBTASK_OF);
    set_wait(&h.primary, "leaf-agent", &["agent:worker-1"], None);

    // Container with its OWN open decision -> included.
    put_node(&h.primary, "parent-own-dec", &["task", "status:needs_decision"], json!({
        "title": "Parent own decision", "status": "needs_decision",
        "decision": {
            "id": "d-own", "kind": "choice", "question": "   ",
            "why_blocked": "Pick rollout order",
            "options": ["A", "B"], "requested_by": "agent:lead", "requested_at_ms": now
        }
    }));
    put_node(&h.primary, "leaf-wip", &["task", "status:in_progress"], json!({
        "title": "Leaf wip", "status": "in_progress"
    }));
    put_edge(&h.primary, "leaf-wip", Handle::Node("parent-own-dec".into()), EDGE_KIND_SUBTASK_OF);

    // Untagged open decision addressed to another decider -> excluded.
    put_node(&h.primary, "t-dec-other", &["task", "status:needs_decision"], json!({
        "title": "For Bob only", "status": "needs_decision",
        "decision": {
            "id": "d-bob", "kind": "choice", "question": "Bob?",
            "decider": "human:other", "requested_by": "agent:lead", "requested_at_ms": now
        }
    }));

    let body = h.get_ok("/api/brief", &[]).await;
    let mut ids: Vec<&str> = decide_items(&body).iter().filter_map(|i| i["id"].as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec!["decision:task:parent-own-dec", "decision:task:z-leaf-viewer"],
        "unexpected container/decider rows: {ids:?}"
    );
    assert_eq!(
        find_decide(&body, "decision:task:parent-own-dec").unwrap()["summary"],
        "Pick rollout order"
    );
    assert_eq!(h.get_ok("/api/brief?summary=1", &[]).await["decide_count"], 2);
}

#[tokio::test]
async fn brief_merged_task_review_executes_canonical_task_review_and_clears() {
    let h = Harness::start("").await;
    let worker = Caller::new("worker-1");

    // (a) task_id-bearing inbox review_request merged onto in_review task.
    put_node_as(&h.primary, &worker, "t-rev-tid", &["task", "status:in_review"], json!({
        "title": "Review API slice", "status": "in_review", "owner": "worker-1",
        "reviewers": ["human:owner"], "required_approvals": 1
    }));
    put_edge(&h.primary, "t-rev-tid", Handle::Human("owner".into()), EDGE_KIND_REVIEW_BY);
    set_wait(&h.primary, "t-rev-tid", &["human:owner"], Some("review_requested"));
    put_node_as(&h.primary, &worker, "inb-rev-tid", &[INBOX_NODE_KIND, "status:pending"], json!({
        "inbox_kind": INBOX_KIND_REVIEW_REQUEST, "status": "pending",
        "title": "Approve API slice", "task_id": "t-rev-tid"
    }));

    // (b) inbox_for-linked inbox review_request merged onto in_review task.
    put_node_as(&h.primary, &worker, "t-rev-edge", &["task", "status:in_review"], json!({
        "title": "Review UI slice", "status": "in_review", "owner": "worker-1",
        "reviewers": ["human:owner"], "required_approvals": 1
    }));
    put_edge(&h.primary, "t-rev-edge", Handle::Human("owner".into()), EDGE_KIND_REVIEW_BY);
    set_wait(&h.primary, "t-rev-edge", &["human:owner"], Some("review_requested"));
    put_node_as(&h.primary, &worker, "inb-rev-edge", &[INBOX_NODE_KIND, "status:pending"], json!({
        "inbox_kind": INBOX_KIND_REVIEW_REQUEST, "status": "pending",
        "title": "Approve UI slice", "target_ref": "node:t-rev-edge"
    }));
    put_edge(&h.primary, "inb-rev-edge", Handle::Node("t-rev-edge".into()), EDGE_KIND_INBOX_FOR);

    // (c) Stale task-bound review_request on already-approved task is omitted.
    put_node_as(&h.primary, &worker, "t-rev-done", &["task", "status:approved"], json!({
        "title": "Already approved", "status": "approved", "owner": "worker-1"
    }));
    put_node_as(&h.primary, &worker, "inb-rev-stale", &[INBOX_NODE_KIND, "status:pending"], json!({
        "inbox_kind": INBOX_KIND_REVIEW_REQUEST, "status": "pending",
        "title": "Stale review", "task_id": "t-rev-done"
    }));

    // (d) Standalone review_request sharing a non-in_review task's thread stays standalone.
    put_node_as(&h.primary, &worker, "t-wip", &["task", "status:in_progress"], json!({
        "title": "WIP task", "status": "in_progress", "thread_id": "th-wip"
    }));
    put_node_as(&h.primary, &worker, "inb-rev-doc", &[INBOX_NODE_KIND, "status:pending"], json!({
        "inbox_kind": INBOX_KIND_REVIEW_REQUEST, "status": "pending",
        "title": "Review design doc", "thread_id": "th-wip"
    }));

    let b1 = h.get_ok("/api/brief", &[]).await;
    let mut ids: Vec<&str> = decide_items(&b1).iter().filter_map(|i| i["id"].as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec!["review:inbox:inb-rev-doc", "review:task:t-rev-edge", "review:task:t-rev-tid"]
    );
    let doc_approve = find_action(find_decide(&b1, "review:inbox:inb-rev-doc").unwrap(), "approve").unwrap();
    assert_eq!(doc_approve["path"], "/api/inbox/inb-rev-doc/respond");

    for (tid, iid) in [("t-rev-tid", "inb-rev-tid"), ("t-rev-edge", "inb-rev-edge")] {
        let row = find_decide(&b1, &format!("review:task:{tid}")).unwrap();
        let approve = find_action(row, "approve").expect("approve action");
        let (st, _, resp) = h
            .req_json(
                approve["method"].as_str().unwrap(),
                approve["path"].as_str().unwrap(),
                &[],
                &approve["body"],
            )
            .await;
        assert_eq!(st, 200, "approve {tid} via {approve} failed ({st}): {resp}");
        let task = h.primary.node_get(tid).unwrap().unwrap();
        assert!(task.has_tag("status:approved"), "{tid} must be approved: {:?}", task.tags);
        let edges = h
            .primary
            .edge_list_kind(None, Some(&format!("node:{tid}")), Some(EDGE_KIND_APPROVES))
            .unwrap();
        assert_eq!(edges.len(), 1, "{tid} must record canonical approves edge");
        let inb = h.primary.node_get(iid).unwrap().unwrap();
        assert!(inb.has_tag("status:resolved"), "linked inbox {iid} must resolve: {:?}", inb.tags);
    }

    let b2 = h.get_ok("/api/brief", &[]).await;
    let ids2: Vec<&str> = decide_items(&b2).iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(ids2, vec!["review:inbox:inb-rev-doc"]);
    assert_eq!(h.get_ok("/api/brief?summary=1", &[]).await["decide_count"], 1);
}

#[tokio::test]
async fn brief_dismissed_wait_revision_survives_event_tail_eviction_and_advances_on_reopen() {
    let h = Harness::start("").await;
    put_node(&h.primary, "t-wait", &["task", "status:in_progress"], json!({
        "title": "Confirm rollout", "status": "in_progress"
    }));
    set_wait(&h.primary, "t-wait", &["human:owner"], Some("thread_ask"));

    let b1 = h.get_ok("/api/brief", &[]).await;
    let r1 = find_decide(&b1, "decision:task:t-wait").unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, _, _) = h
        .post(
            "/api/brief/actions",
            &[],
            &json!({ "action": "dismiss", "item_id": "decision:task:t-wait", "revision": r1 }),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(h.get_ok("/api/brief", &[]).await["decide_count"], 0);

    // Push the original wait.opened reason past the 512-event recent-hints window.
    let worker = Caller::new("worker-noise");
    for batch in 0..6 {
        let ops: Vec<CommitOp> = (0..100)
            .map(|i| CommitOp::EmitEvent {
                kind: "test.noise".into(),
                actor: worker.principal.clone(),
                target: format!("noise-{batch}-{i}"),
                payload: json!({}),
            })
            .collect();
        h.primary.commit_as(&worker, &[], &ops).expect("emit noise");
    }

    let b2 = h.get_ok("/api/brief", &[]).await;
    assert_eq!(
        b2["decide_count"], 0,
        "dismissed wait must not re-surface after 600 unrelated events: {:?}",
        b2["decide"]
    );
    assert_eq!(b2["dismissed_count"], 1);

    // Clearing and re-opening the wait MUST advance revision and re-surface the item.
    set_wait(&h.primary, "t-wait", &[], Some("answered"));
    set_wait(&h.primary, "t-wait", &["human:owner"], Some("follow_up"));
    let b3 = h.get_ok("/api/brief", &[]).await;
    let reopened = find_decide(&b3, "decision:task:t-wait").expect("re-surfaced on reopen");
    assert_ne!(reopened["revision"].as_str().unwrap(), r1);
}

#[tokio::test]
async fn brief_triage_marks_external_executors_one_way_and_requires_cas_revision() {
    let cfg = r#"
[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.executors]]
id = "ext_runner"
label = "External Runner"
kind = "external"

[[plugins.flywheel.sources]]
id = "local_src"
label = "Local"
kind = "github_issues"
executor = "impromptu"

[[plugins.flywheel.sources]]
id = "ext_src"
label = "External"
kind = "external"
executor = "ext_runner"
"#;
    let h = Harness::start(cfg).await;

    put_node(&h.primary, "b-local", &["flywheel_binding", "triage:pending"], json!({
        "binding_id": "b-local", "title": "Local item", "source_name": "local_src",
        "revision_fingerprint": "fp-l", "triage_state": { "state": "pending" }
    }));
    put_node(&h.primary, "b-ext-pending", &["flywheel_binding", "triage:pending"], json!({
        "binding_id": "b-ext-pending", "title": "External pending", "source_name": "ext_src",
        "revision_fingerprint": "fp-ep", "triage_state": { "state": "pending" }
    }));
    put_node(&h.primary, "b-ext-active", &["flywheel_binding", "triage:pending"], json!({
        "binding_id": "b-ext-active", "title": "External active", "source_name": "local_src",
        "executor_name": "ext_runner", "execution_id": "run-99",
        "revision_fingerprint": "fp-ea", "triage_state": { "state": "pending" }
    }));
    put_node(&h.primary, "b-no-rev", &["flywheel_binding", "triage:pending"], json!({
        "binding_id": "b-no-rev", "title": "Missing rev", "source_name": "local_src",
        "triage_state": { "state": "pending" }
    }));

    let body = h.get_ok("/api/brief", &[]).await;
    let local = find_decide(&body, "triage:binding:b-local").unwrap();
    assert_eq!(find_action(local, "accept").unwrap()["door"], "two_way");
    assert_eq!(find_action(local, "reject").unwrap()["door"], "two_way");

    let ext_p = find_decide(&body, "triage:binding:b-ext-pending").unwrap();
    let ep_acc = find_action(ext_p, "accept").unwrap();
    assert_eq!(ep_acc["door"], "one_way");
    assert!(ep_acc["confirm"].is_object());
    assert_eq!(find_action(ext_p, "reject").unwrap()["door"], "two_way");

    let ext_a = find_decide(&body, "triage:binding:b-ext-active").unwrap();
    let ea_acc = find_action(ext_a, "accept").unwrap();
    let ea_rej = find_action(ext_a, "reject").unwrap();
    assert_eq!(ea_acc["door"], "one_way");
    assert!(ea_acc["confirm"].is_object());
    assert_eq!(ea_rej["door"], "one_way");
    assert!(ea_rej["confirm"].is_object());

    let no_rev = find_decide(&body, "triage:binding:b-no-rev").unwrap();
    assert!(find_action(no_rev, "accept").is_none(), "accept requires expected_revision");
    let nr_rej = find_action(no_rev, "reject").expect("reject with expected_version");
    assert_eq!(nr_rej["body"]["expected_version"], 1);

    // Malformed [[stack]] makes load_flywheel_routing_strict fail -> fail closed to one_way.
    write_cfg(&h.cfg_path, "stack = \"invalid\"\n");
    let fc = h.get_ok("/api/brief", &[]).await;
    let fc_local = find_decide(&fc, "triage:binding:b-local").unwrap();
    assert_eq!(find_action(fc_local, "accept").unwrap()["door"], "one_way");
    assert!(find_action(fc_local, "accept").unwrap()["confirm"].is_object());
    assert_eq!(find_action(fc_local, "reject").unwrap()["door"], "one_way");
    assert!(find_action(fc_local, "reject").unwrap()["confirm"].is_object());
}

#[tokio::test]
async fn brief_multi_user_requires_explicit_principal_and_blocks_handle_widening() {
    let mu_cfg = |enabled: bool| {
        format!(
            "[plugins.rbac]\nenabled = {enabled}\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\n\
             owners = [\"human:owner\"]\n[plugins.rbac.tenancy.members]\n\
             \"human:alice\" = \"member\"\n\"human:bob\" = \"guest\"\n"
        )
    };
    let h = Harness::start_with(&mu_cfg(false), |mut cfg| {
        cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
        cfg.with_human_user("cfguser")
    })
    .await;

    for (id, target) in [
        ("m-owner", "human:owner"),
        ("m-bob", "human:bob"),
        ("m-cfg", "human:cfguser"),
        ("m-alice", "human:alice"),
    ] {
        put_node(&h.primary, id, &["message", "channel:main"], json!({ "body": id }));
        set_wait(&h.primary, id, &[target], None);
    }
    put_node_as(
        &h.primary,
        &Caller::new("worker-1"),
        "t-rev-human",
        &["task", "status:in_review"],
        json!({ "title": "Generic human reviewer", "status": "in_review", "reviewers": ["human"] }),
    );

    for enabled in [false, true] {
        write_cfg(&h.cfg_path, &mu_cfg(enabled));
        // Unnamed and bare-`human` GET/POST must fail closed with 403 regardless of rbac.enabled.
        for hdrs in [
            vec![],
            vec![("x-impromptu-principal", "human")],
            vec![("x-forwarded-user", "bob")],
        ] {
            let (st, _, b) = h.get("/api/brief", &hdrs).await;
            assert_eq!(st, 403, "enabled={enabled} GET {hdrs:?}: {b}");
            let (pst, _, pb) =
                h.post("/api/brief/actions", &hdrs, &json!({ "action": "mark_caught_up" })).await;
            assert_eq!(pst, 403, "enabled={enabled} POST {hdrs:?}: {pb}");
        }

        // Explicit human:owner must NOT widen to X-Forwarded-User, cfg.human_user, or "human".
        let ob = h
            .get_ok(
                "/api/brief",
                &[("x-impromptu-principal", "human:owner"), ("x-forwarded-user", "bob")],
            )
            .await;
        let oids: Vec<&str> = decide_items(&ob).iter().filter_map(|i| i["id"].as_str()).collect();
        assert_eq!(oids, vec!["decision:thread:m-owner"], "enabled={enabled}: {oids:?}");
        let ob_cfg = h.get_ok("/api/brief", &[("x-impromptu-principal", "human:owner")]).await;
        let oids_cfg: Vec<&str> =
            decide_items(&ob_cfg).iter().filter_map(|i| i["id"].as_str()).collect();
        assert_eq!(oids_cfg, vec!["decision:thread:m-owner"], "enabled={enabled}: {oids_cfg:?}");

        // Guest cannot mutate brief state even when rbac.enabled = false; member can.
        let (gst, _, _) = h
            .post(
                "/api/brief/actions",
                &[("x-impromptu-principal", "human:bob")],
                &json!({ "action": "mark_caught_up" }),
            )
            .await;
        assert_eq!(gst, 403, "enabled={enabled}: guest POST must be 403");
        let (mst, _, mb) = h
            .post(
                "/api/brief/actions",
                &[("x-impromptu-principal", "human:alice")],
                &json!({ "action": "mark_caught_up" }),
            )
            .await;
        assert_eq!(mst, 200, "enabled={enabled}: member POST failed: {mb}");
    }

    // Named member device token works without x-impromptu-principal, rejects mismatched header.
    let alice_dev = h.pair_device("human:alice", DeviceScope::Owner, "alice-phone").await;
    let ok_get = raw_http(h.addr, "GET", "/api/brief", &[("Authorization", &alice_dev)], None).await;
    assert_eq!(ok_get.status, 200, "{}", ok_get.body());
    let ok_post = raw_http(
        h.addr,
        "POST",
        "/api/brief/actions",
        &[("Authorization", &alice_dev), ("Content-Type", "application/json")],
        Some(r#"{"action":"mark_caught_up"}"#),
    )
    .await;
    assert_eq!(ok_post.status, 200, "{}", ok_post.body());
    let bad_get = raw_http(
        h.addr,
        "GET",
        "/api/brief",
        &[("Authorization", &alice_dev), ("x-impromptu-principal", "human:owner")],
        None,
    )
    .await;
    assert_eq!(bad_get.status, 403, "{}", bad_get.body());

    // Single-user mode preserves local operator handle widening for human:owner.
    write_cfg(&h.cfg_path, "");
    let su = h.get_ok("/api/brief", &[]).await;
    let mut su_ids: Vec<&str> = decide_items(&su).iter().filter_map(|i| i["id"].as_str()).collect();
    su_ids.sort_unstable();
    assert_eq!(
        su_ids,
        vec!["decision:thread:m-cfg", "decision:thread:m-owner", "review:task:t-rev-human"]
    );
}

#[tokio::test]
async fn brief_landed_diff_incidents_quota_visibility_and_partial_disable() {
    let cfg = "[models]\ndisabled_providers = [\"muted\"]\n";
    let h = Harness::start(cfg).await;
    let now = epoch_now_ms();

    // Landed diff_review (status:closed) + dsnap title, and open diff_review with unsafe URL.
    put_node(&h.primary, "dsnap:k-landed", &["diff_snapshot"], json!({
        "change_key": "k-landed", "title": "Shipped keyboard shortcuts"
    }));
    put_node(&h.primary, "drev:k-landed", &["diff_review", "status:closed"], json!({
        "change_key": "k-landed", "synced_at_ms": now - 1_000,
        "review": {
            "change_ref": "review:git:88", "provider": "git", "state": "landed",
            "latest_rev": "r2"
        }
    }));
    let open_rev_body = |synced_at_ms: i64| {
        json!({
            "change_key": "k-open", "synced_at_ms": synced_at_ms,
            "review": {
                "change_ref": "review:git:89", "provider": "git", "state": "pending",
                "latest_rev": "r1", "unresolved_count": 1,
                "external_url": "javascript:alert(1)",
                "participants": [{
                    "id": "owner", "display_name": "Owner", "kind": "human",
                    "principal": "human:owner", "role": "reviewer", "verdict": "pending",
                    "in_attention": true
                }]
            }
        })
    };
    put_node(&h.primary, "drev:k-open", &["diff_review", "status:open"], open_rev_body(now - 2_000));

    // Human staged draft without author.principal is filtered by author.id.
    put_node(&h.primary, "dcmt-bob", &["diff_comment", "status:open", "diff:publish:local_draft"], json!({
        "change_ref": "review:git:89", "change_key": "k-open", "publish_state": "local_draft",
        "body": "Bob draft", "anchor": { "kind": "change", "rev_id": "r1", "snapshot_hash": "h1" },
        "author": { "id": "bob", "display_name": "Bob", "kind": "human" }
    }));

    // Recurring shift_left incident (>= 2 occurrences) -> heads_up.
    put_node(&h.primary, "flywheel:shift_left:state", &["flywheel"], json!({
        "entries": {
            "fp-1": {
                "defect_class": "missing_test", "source_kind": "review",
                "occurrences": [{ "ts_ms": now - 5_000 }, { "ts_ms": now - 1_000 }]
            }
        }
    }));

    // Quota visibility: hidden and disabled-provider profiles excluded.
    seed_quota(&h.primary, "acme:api:vis", "Visible", 0.50, now);
    let tel = impromptu_telemetry::telemetry_store(&h.primary).expect("tel");
    for (bucket, prov, meta) in [
        ("acme:api:hidden", "acme", Some(json!({ "hidden": true }))),
        ("muted:api:slot", "muted", None),
    ] {
        let rec = QuotaProfileRecord::from_profile(&QuotaProfile {
            bucket_key: bucket.into(),
            provider: prov.into(),
            surface: "api".into(),
            bucket_id: "s".into(),
            display_name: bucket.into(),
            pool_kind: QuotaPoolKind::Model,
            sharing_scope: SharingScope::SharedUser,
            updated_ms: now,
            stale_after_ms: 600_000,
            meta,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "w1h".into(),
                window_ms: 3_600_000,
                unit: "tokens".into(),
                remaining_fraction: Some(0.01),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: Some(now + 3_600_000),
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            ..Default::default()
        })
        .expect("quota rec");
        tel.table_put(&Caller::new("system"), &rec, None, false).expect("put quota");
    }

    // Paused promote lane with culprit emits resume_train; dispatch pause switches control path.
    put_node(&h.primary, "state:human:owner:flywheel.promote_train.state", &["state", "flywheel"], json!({
        "blocked_culprit_cl": 700, "last_error": "canary red",
        "paused": true, "paused_at_ms": now - 3_000, "updated_at_ms": now - 2_000
    }));
    put_node(&h.primary, &format!("state:human:owner:{STATE_TASK_DISPATCH_STATE}"), &["state"], json!({
        "circuit_open": true, "circuit_opened_by_external_pause": true,
        "circuit_reason": "maintenance", "circuit_opened_at_ms": now - 4_000
    }));

    // Stop edge cases + task-only option incompatible with bound decision inbox.
    put_node(&h.primary, "t-sub-retry", &["task", "status:approved"], json!({
        "title": "Submit retrying", "status": "approved",
        "submit_consecutive_failures": 2, "submit_next_retry_at_ms": now + 60_000
    }));
    put_node(&h.primary, "t-blk-shipped", &["task", "status:blocked"], json!({
        "title": "Already shipped", "status": "blocked",
        "blocked_kind": "external", "resolution": "already_shipped"
    }));
    put_node(&h.primary, "t-owner-auto", &["task", "status:blocked"], json!({
        "title": "Owner with agent wait", "status": "blocked", "blocked_kind": "owner"
    }));
    set_wait(&h.primary, "t-owner-auto", &["agent:worker-1"], None);
    put_node(&h.primary, "t-attempts", &["task", "status:in_progress"], json!({
        "title": "Attempts capped", "status": "in_progress",
        "dispatch_attempts": 3, "max_attempts": 3
    }));
    put_node(&h.primary, "t-opt", &["task", "status:needs_decision"], json!({
        "title": "Option guard", "status": "needs_decision",
        "decision": {
            "id": "d-opt", "kind": "choice", "question": "Pick one",
            "options": ["stale-only", "yes"], "inbox_id": "inb-opt",
            "requested_by": "agent:lead", "requested_at_ms": now
        }
    }));
    put_node(&h.primary, "inb-opt", &[INBOX_NODE_KIND, "status:pending"], json!({
        "inbox_kind": INBOX_KIND_DECISION_REQUEST, "status": "pending",
        "decision_kind": "choice", "options": ["yes", "no"], "target_ref": "node:t-opt"
    }));

    let b1 = h.get_ok("/api/brief", &[]).await;
    let landed = b1["know"]["shipped"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["id"] == "shipped:change:k-landed")
        .expect("landed diff_review");
    assert_eq!(landed["title"], "Shipped keyboard shortcuts");
    assert!(b1["know"]["staged"].as_array().unwrap().is_empty(), "bob draft must be hidden");
    assert!(
        b1["know"]["heads_up"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == "heads_up:incident:fp-1")
    );
    assert_eq!(b1["in_motion"]["quota"]["bucket_key"], "acme:api:vis");
    assert_eq!(b1["in_motion"]["quota"]["tight_count"], 0);

    let d_open = find_decide(&b1, "review:diff:k-open").unwrap();
    assert!(d_open["detail"]["external_url"].is_null());
    let d_rev1 = d_open["revision"].as_str().unwrap().to_string();
    let prom = find_decide(&b1, "blocked:lane:promote").unwrap();
    assert!(find_action(prom, "resume_train").is_some());
    assert!(find_action(prom, "kick_train").is_none());

    assert!(find_decide(&b1, "blocked:task:t-sub-retry").is_none());
    assert!(find_decide(&b1, "blocked:task:t-blk-shipped").is_none());
    assert!(find_decide(&b1, "blocked:task:t-owner-auto").is_none());
    let att = find_decide(&b1, "blocked:task:t-attempts").unwrap();
    assert_eq!(att["summary"], "Retries exhausted (3/3 dispatch attempts)");
    assert!(find_action(att, "nudge").is_some());

    let opt_labels: Vec<&str> = find_decide(&b1, "decision:task:t-opt").unwrap()["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["id"].as_str().is_some_and(|id| id.starts_with("option:")))
        .filter_map(|a| a["label"].as_str())
        .collect();
    assert_eq!(opt_labels, vec!["yes", "no"]);

    // Poll-only diff_review refresh bumps node.version + synced_at_ms without changing revision.
    put_node(&h.primary, "drev:k-open", &["diff_review", "status:open"], open_rev_body(now - 500));
    let b2 = h.get_ok("/api/brief", &[]).await;
    assert_eq!(find_decide(&b2, "review:diff:k-open").unwrap()["revision"], d_rev1);

    // Partial disable: flywheel off + swarm off, tasks on.
    write_cfg(
        &h.cfg_path,
        &format!("{cfg}[plugins.flywheel]\nenabled = false\n[plugins.swarm]\nenabled = false\n"),
    );
    let bp = h.get_ok("/api/brief", &[]).await;
    assert!(find_decide(&bp, "blocked:lane:promote").is_none());
    assert!(bp["know"]["heads_up"].as_array().unwrap().is_empty());
    let disp = find_decide(&bp, "blocked:lane:dispatch:pause").unwrap();
    assert_eq!(find_action(disp, "resume_dispatch").unwrap()["path"], "/api/tasks/pipeline/control");
    let att_p = find_decide(&bp, "blocked:task:t-attempts").unwrap();
    assert!(find_action(att_p, "nudge").is_none());
    assert_eq!(find_action(att_p, "open").unwrap()["primary"], true);
}
