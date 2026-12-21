//! Unit and integration tests for diff-verified small-UI/copy/doc review fast-track
//! (`[swarm.review_fast_track]`, `ReviewGate`, and `TaskDispatcher`).

use async_trait::async_trait;
use impromptu_core::{Context, Event, Plugin};
use impromptu_store::{
    in_memory_store, Caller, CommitOp, Handle, Node, NodePutReq, NodeQuery, Store,
};
use impromptu_swarm::review_gate::ReviewMode;
use impromptu_swarm::{
    evaluate_fast_track, format_fast_track_summary, status_of, ActorBridge, ActorBridgeConfig,
    CanaryPromotionGate, ChildSpec, CmdCanaryPromotionGate, CmdDiffStatProvider, DiffFileStat,
    DiffInspectRequest, DiffStatProvider, DiffStatReport, FastTrackDecision, FastTrackReceipt,
    GateError, PromotionReceipt, RemoteHandle, RemoteTransport, ReviewFastTrackConfig, Spawn,
    SpawnConfig, SubmitReceipt, Swarm, TaskDispatchConfig, TaskDispatcher,
    BODY_FAST_TRACK_APPROVAL, BODY_FAST_TRACK_INVALIDATED, EDGE_REQUESTS_CHANGES,
    ENV_FAST_TRACK_SNAPSHOT_HASH, EVENT_REVIEW_FAST_TRACK_APPROVED,
    EVENT_REVIEW_FAST_TRACK_INVALIDATED, EVENT_TASK_APPROVED,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

const HASH_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn enabled_cfg() -> ReviewFastTrackConfig {
    ReviewFastTrackConfig { enabled: true, ..ReviewFastTrackConfig::default() }
}

fn file_stat(path: &str, added: usize, deleted: usize) -> DiffFileStat {
    DiffFileStat {
        path: path.into(),
        old_path: None,
        added,
        deleted,
        binary: false,
        special_mode: false,
    }
}

fn report(change_id: &str, hash: &str, files: Vec<DiffFileStat>) -> DiffStatReport {
    DiffStatReport {
        change_id: change_id.into(),
        snapshot_hash: hash.into(),
        files,
        generated_lines: None,
    }
}

fn write_exec(path: &Path, body: &str) {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, body).unwrap();
    let mut perms = fs::metadata(&tmp).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&tmp, perms).unwrap();
    fs::rename(&tmp, path).unwrap();
}

#[derive(Default)]
struct MapDiffProvider {
    entries: Mutex<HashMap<String, Result<DiffStatReport, String>>>,
    calls: Mutex<Vec<DiffInspectRequest>>,
}

impl MapDiffProvider {
    fn set(&self, change_id: &str, res: Result<DiffStatReport, String>) {
        self.entries.lock().unwrap().insert(change_id.to_string(), res);
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl DiffStatProvider for MapDiffProvider {
    async fn inspect(&self, req: &DiffInspectRequest) -> Result<DiffStatReport, String> {
        self.calls.lock().unwrap().push(req.clone());
        self.entries
            .lock()
            .unwrap()
            .get(&req.change_id)
            .cloned()
            .unwrap_or_else(|| Err(format!("unknown change '{}'", req.change_id)))
    }
}

struct RecordingRemote {
    spawned: Mutex<Vec<ChildSpec>>,
}

impl RecordingRemote {
    fn new() -> Arc<Self> {
        Arc::new(Self { spawned: Mutex::new(Vec::new()) })
    }

    fn principals(&self) -> Vec<String> {
        self.spawned.lock().unwrap().iter().map(|s| s.principal.clone()).collect()
    }
}

#[async_trait]
impl RemoteTransport for RecordingRemote {
    fn schemes(&self) -> &[&str] {
        &["mock"]
    }

    async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
        self.spawned.lock().unwrap().push(spec.clone());
        Ok(RemoteHandle { endpoint: format!("mock://{}", spec.principal), metadata: json!({}) })
    }

    async fn send(
        &self,
        _principal: &str,
        _handle: &RemoteHandle,
        _event: Event,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn stop(
        &self,
        _principal: &str,
        _handle: &RemoteHandle,
        _grace: Duration,
    ) -> Result<(), String> {
        Ok(())
    }
}

struct RecordingGate {
    defer_submit: AtomicBool,
    submits: Mutex<Vec<(String, Option<String>)>>,
    promotes: Mutex<Vec<String>>,
    submitted_cl: u64,
}

impl RecordingGate {
    fn new(submitted_cl: u64) -> Arc<Self> {
        Arc::new(Self {
            defer_submit: AtomicBool::new(false),
            submits: Mutex::new(Vec::new()),
            promotes: Mutex::new(Vec::new()),
            submitted_cl,
        })
    }
}

#[async_trait]
impl CanaryPromotionGate for RecordingGate {
    async fn submit(&self, task: &Node) -> Result<Option<SubmitReceipt>, GateError> {
        let snap = task
            .body
            .get(BODY_FAST_TRACK_APPROVAL)
            .and_then(|v| v.get("snapshot_hash"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if self.defer_submit.load(Ordering::SeqCst) {
            return Err(GateError::TempFail("holding before submit".into()));
        }
        self.submits.lock().unwrap().push((task.id.clone(), snap));
        Ok(Some(SubmitReceipt {
            submitted_cl: self.submitted_cl,
            already_submitted: false,
            summary: format!("submitted {}", self.submitted_cl),
        }))
    }

    async fn verify_and_promote(&self, task: &Node) -> Result<PromotionReceipt, GateError> {
        self.promotes.lock().unwrap().push(task.id.clone());
        Ok(PromotionReceipt {
            canary_passed: true,
            promoted: true,
            rolled_back: false,
            submitted_cl: Some(self.submitted_cl),
            dev_verified_cl: Some(self.submitted_cl),
            ..Default::default()
        })
    }
}

fn write_pool_config(root: &TempDir, fast_track_toml: &str) -> std::path::PathBuf {
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"
[plugins.review_gate]
default_required_approvals = 1
mode = "pool"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "mock"
canary_retry_backoff_ms = 1

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
model = "w-model"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 16
model = "r-model"

{fast_track_toml}
"#
        ),
    )
    .unwrap();
    cfg_path
}

fn setup_harness(
    root: &TempDir,
    fast_track_toml: &str,
    provider: Option<Arc<dyn DiffStatProvider>>,
    gate: Arc<dyn CanaryPromotionGate>,
) -> (Store, Spawn, ActorBridge, Arc<RecordingRemote>, TaskDispatcher, Context) {
    let cfg_path = write_pool_config(root, fast_track_toml);
    let store = in_memory_store();
    let mut swarm = Swarm::default();
    swarm.review_gate.default_required_approvals = 1;
    swarm.review_gate.mode = ReviewMode::Pool;
    swarm.review_gate = swarm.review_gate.with_config_path(Some(cfg_path.clone())).unwrap();
    if let Some(ref p) = provider {
        swarm.review_gate = swarm.review_gate.with_diff_provider(Arc::clone(p));
    }
    store.install_hook_plugin(&swarm).expect("install Swarm store rules");

    let remote = RecordingRemote::new();
    let sc = SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "mock".into(),
        config_path: Some(cfg_path.clone()),
        allow_custom_cmd: false,
        state_dir: Some(root.path().join("spawn_state")),
        remotes: vec![Arc::clone(&remote) as Arc<dyn RemoteTransport>],
        ..SpawnConfig::default()
    };
    let spawn = Spawn::new(sc);
    let bridge = ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()));
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let mut dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_config_path(Some(cfg_path))
        .with_canary_gate(gate);
    if let Some(p) = provider {
        dispatcher = dispatcher.with_diff_provider(p);
    }
    (store, spawn, bridge, remote, dispatcher, ctx)
}

fn put_in_review_task(store: &Store, id: &str, tags: &[&str], extra: Value) -> String {
    let thread_id = format!("thread-{id}");
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(thread_id.clone()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": format!("[task] {id} created"),
                    "channel": "main",
                    "thread_id": thread_id,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let mut node_tags = vec!["task".into(), "status:in_review".into(), "channel:main".into()];
    for t in tags {
        node_tags.push((*t).to_string());
    }
    let mut body = json!({
        "title": format!("Task {id}"),
        "description": "Small fix",
        "status": "in_review",
        "priority": 1,
        "channel": "main",
        "thread_id": thread_id,
        "created_by": "agent:lead",
        "owner": format!("agent:worker-{id}"),
        "dispatched_worker": format!("worker-{id}"),
        "dispatched_workers": [format!("worker-{id}")],
        "workspace_path": "/tmp/ws-test",
        "created_ms": 1_000,
    });
    if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq { id: Some(id.into()), tags: node_tags, body, expected_version: None },
        )
        .unwrap();
    thread_id
}

fn thread_messages(store: &Store, thread_id: &str) -> Vec<String> {
    store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(500),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .filter(|n| n.body.get("thread_id").and_then(Value::as_str) == Some(thread_id))
        .filter_map(|n| n.body.get("body").and_then(Value::as_str).map(str::to_string))
        .collect()
}

#[test]
fn config_defaults_safe_and_preserves_rollback_serialization() {
    let def = ReviewFastTrackConfig::default();
    assert!(!def.enabled, "OSS default must be disabled");
    assert_eq!(def.max_non_test_lines, 100);
    assert_eq!(def.max_total_lines, 500);
    assert_eq!(def.timeout_secs, 15);
    assert!(def.diff_cmd.is_none());
    def.validate().unwrap();

    // `max_total_lines = 0` is valid and means unlimited test lines while `max_non_test_lines`
    // stays enforced; `max_non_test_lines = 0` is rejected.
    ReviewFastTrackConfig {
        enabled: true,
        max_non_test_lines: 100,
        max_total_lines: 0,
        ..Default::default()
    }
    .validate()
    .unwrap();
    assert!(ReviewFastTrackConfig {
        enabled: true,
        max_non_test_lines: 0,
        ..Default::default()
    }
    .validate()
    .is_err());

    // `TaskDispatchConfig` must never emit `review_fast_track` or empty `stage_cleanup_cmd` into
    // `[swarm.task_dispatch]`.
    let td = TaskDispatchConfig { review_fast_track: enabled_cfg(), ..Default::default() };
    let serialized = serde_json::to_value(&td).unwrap();
    assert!(serialized.get("review_fast_track").is_none());
    assert!(serialized.get("stage_cleanup_cmd").is_none());

    // Strict unknown-field and bound rejection.
    let bad_unknown = json!({ "swarm": { "review_fast_track": { "enabled": true, "bogus": 1 } } });
    assert!(ReviewFastTrackConfig::from_config_root(&bad_unknown, Path::new("c.toml")).is_err());

    let bad_bounds = ReviewFastTrackConfig {
        enabled: true,
        max_non_test_lines: 100,
        max_total_lines: 50,
        ..Default::default()
    };
    assert!(bad_bounds.validate().is_err());

    let bad_cmd =
        ReviewFastTrackConfig { enabled: true, diff_cmd: Some(vec![]), ..Default::default() };
    assert!(bad_cmd.validate().is_err());

    let bad_zero =
        ReviewFastTrackConfig { enabled: true, timeout_secs: 0, ..Default::default() };
    assert!(bad_zero.validate().is_err());
}

#[test]
fn evaluate_fast_track_allowlist_boundaries_and_scopes() {
    let cfg = enabled_cfg();

    // Disabled config always fails closed.
    let small = report(
        "42015",
        HASH_A,
        vec![
            file_stat("plugins/workbench/ui/topbar.css", 3, 2),
            file_stat("plugins/workbench/ui/tests/workbench.test.ts", 20, 3),
        ],
    );
    assert!(matches!(
        evaluate_fast_track(&ReviewFastTrackConfig::default(), "42015", &small, 42),
        FastTrackDecision::Ineligible(_)
    ));

    // (1) 5-line topbar.css + 23-line workbench.test.ts qualifies with exact summary.
    match evaluate_fast_track(&cfg, "cl/42015", &small, 42) {
        FastTrackDecision::Eligible(r) => {
            assert_eq!(r.change_id, "42015");
            assert_eq!(r.snapshot_hash, HASH_A);
            assert_eq!(r.non_test_lines, 5);
            assert_eq!(r.test_lines, 23);
            assert_eq!(r.dist_lines, 0);
            assert_eq!(r.total_lines, 28);
            assert_eq!(r.file_count, 2);
            assert_eq!(r.scope, "plugins/workbench");
            assert_eq!(
                r.summary,
                "fast-track approved: 5 non-test lines across 2 UI/doc file(s), 0 Rust/build/config files"
            );
            assert_eq!(r.summary, format_fast_track_summary(5, 2));
        }
        FastTrackDecision::Ineligible(why) => panic!("expected eligible, got: {why}"),
    }

    // `ui/core/*.ts` is inside `ui/` and allowed; root `core/` and `imp/` are denied.
    let ui_core = report("10", HASH_A, vec![file_stat("ui/core/tokens.ts", 4, 1)]);
    assert!(matches!(
        evaluate_fast_track(&cfg, "10", &ui_core, 1),
        FastTrackDecision::Eligible(_)
    ));

    // Same-plugin doc + UI allowed; markdown-only allowed.
    let same_plugin_doc = report(
        "11",
        HASH_A,
        vec![
            file_stat("plugins/workbench/README.md", 3, 0),
            file_stat("plugins/workbench/ui/icon.svg", 2, 0),
            file_stat("plugins/workbench/ui/page.html", 1, 0),
            file_stat("plugins/workbench/ui/widget.tsx", 4, 0),
            file_stat("plugins/workbench/ui/app.webmanifest", 2, 0),
            file_stat("plugins/workbench/ui/widget.test.tsx", 12, 0),
        ],
    );
    assert!(matches!(
        evaluate_fast_track(&cfg, "11", &same_plugin_doc, 1),
        FastTrackDecision::Eligible(r) if r.non_test_lines == 12 && r.test_lines == 12
    ));

    // Exact line-count boundaries: 100 ok, 101 rejected; total 500 ok, 501 rejected.
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "12",
            &report("12", HASH_A, vec![file_stat("ui/a.ts", 60, 40)]),
            1,
        ),
        FastTrackDecision::Eligible(_)
    ));
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "12",
            &report("12", HASH_A, vec![file_stat("ui/a.ts", 51, 50)]),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "12",
            &report("12", HASH_A, vec![file_stat("ui/a.ts", 101, 0)]),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "12",
            &report(
                "12",
                HASH_A,
                vec![file_stat("ui/a.ts", 100, 0), file_stat("ui/a.test.ts", 400, 0)],
            ),
            1,
        ),
        FastTrackDecision::Eligible(_)
    ));
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "12",
            &report(
                "12",
                HASH_A,
                vec![file_stat("ui/a.ts", 100, 0), file_stat("ui/a.test.ts", 401, 0)],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));

    // `max_total_lines = 0` allows unlimited test lines while still capping `non_test_lines`.
    let unlimited_tests = ReviewFastTrackConfig { max_total_lines: 0, ..enabled_cfg() };
    assert!(matches!(
        evaluate_fast_track(
            &unlimited_tests,
            "12",
            &report(
                "12",
                HASH_A,
                vec![file_stat("ui/a.ts", 100, 0), file_stat("ui/a.test.ts", 900, 0)],
            ),
            1,
        ),
        FastTrackDecision::Eligible(r) if r.non_test_lines == 100 && r.total_lines == 1000
    ));
    assert!(matches!(
        evaluate_fast_track(
            &unlimited_tests,
            "12",
            &report("12", HASH_A, vec![file_stat("ui/a.ts", 101, 0)]),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));

    // Empty files and zero changed lines fail closed.
    assert!(matches!(
        evaluate_fast_track(&cfg, "12", &report("12", HASH_A, vec![]), 1),
        FastTrackDecision::Ineligible(_)
    ));
    assert!(matches!(
        evaluate_fast_track(&cfg, "12", &report("12", HASH_A, vec![file_stat("ui/a.css", 0, 0)]), 1),
        FastTrackDecision::Ineligible(_)
    ));

    // Multi-scope diffs fail closed.
    let multi = report(
        "13",
        HASH_A,
        vec![
            file_stat("plugins/workbench/ui/topbar.css", 2, 0),
            file_stat("plugins/models/ui/quota.css", 2, 0),
        ],
    );
    assert!(matches!(
        evaluate_fast_track(&cfg, "13", &multi, 1),
        FastTrackDecision::Ineligible(_)
    ));
}

#[test]
fn evaluate_fast_track_denylist_modes_renames_and_spoofed_ids() {
    let cfg = enabled_cfg();
    let denied_paths = [
        "plugins/workbench/src/lib.rs",
        "plugins/workbench/ui/BUILD",
        "plugins/workbench/ui/BUILD.bazel",
        "plugins/workbench/ui/defs.bzl",
        "plugins/workbench/ui/msg.proto",
        "plugins/workbench/Cargo.toml",
        "plugins/workbench/Cargo.lock",
        "plugins/workbench/Cargo.toml.orig",
        "plugins/workbench/plugin.toml",
        "plugins/workbench/ui/build.sh",
        "plugins/workbench/ui/gen.py",
        "plugins/workbench/ui/tsconfig.json",
        "plugins/workbench/ui/cfg.yaml",
        "plugins/workbench/ui/hand_written.js",
        "plugins/workbench/ui/tests/foo.test.js",
        "plugins/workbench/asset_manifest.json",
        "ui/app.js",
        "ui/app.js.map",
        "ui/dist/embedded_assets.in",
        "ui/dist/custom-elements.json",
        "ui/tests/asset_manifest.json",
        "ui/tests/dist/a.js",
        "ui/dist/dist/a.js",
        "verifiers/README.md",
        "verifiers/check.sh",
        "systemd/unit.service",
        "ui/scripts/gen_cem.ts",
        "core/README.md",
        "core/ui/foo.ts",
        "imp/README.md",
        "plugins/workbench/ui/../src/lib.rs",
        "plugins/workbench/ui/../README.md",
        "/plugins/workbench/ui/topbar.css",
        "plugins/workbench/ui\\topbar.css",
        "plugins/workbench/ui/.hidden.css",
        "plugins/workbench/ui/./topbar.css",
        "plugins/workbench/helper.ts",
    ];
    for path in denied_paths {
        let rep = report("20", HASH_A, vec![file_stat(path, 1, 0)]);
        assert!(
            matches!(evaluate_fast_track(&cfg, "20", &rep, 1), FastTrackDecision::Ineligible(_)),
            "expected '{path}' to fail closed"
        );
    }

    // A 2-line denied file alongside a valid UI `.ts` edit still requires 1/1 review.
    for path in [
        "plugins/workbench/src/lib.rs",
        "plugins/workbench/plugin.toml",
        "plugins/workbench/BUILD",
        "verifiers/check.sh",
        "plugins/workbench/ui/hand_written.js",
        "plugins/workbench/ui/dist/embedded_assets.in",
        "plugins/workbench/ui/dist/custom-elements.json",
    ] {
        let rep = report(
            "20",
            HASH_A,
            vec![file_stat("plugins/workbench/ui/topbar.ts", 5, 0), file_stat(path, 2, 0)],
        );
        assert!(
            matches!(evaluate_fast_track(&cfg, "20", &rep, 1), FastTrackDecision::Ineligible(_)),
            "expected mixed diff with '{path}' to fail closed"
        );
    }

    // Binary & special file modes fail closed.
    let mut bin = file_stat("ui/logo.svg", 1, 0);
    bin.binary = true;
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![bin]), 1),
        FastTrackDecision::Ineligible(_)
    ));
    let mut special = file_stat("ui/app.ts", 1, 0);
    special.special_mode = true;
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![special]), 1),
        FastTrackDecision::Ineligible(_)
    ));

    // Rename from denied path or across scopes fails closed.
    let mut bad_rename = file_stat("plugins/workbench/notes.md", 1, 0);
    bad_rename.old_path = Some("plugins/workbench/src/lib.rs".into());
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![bad_rename]), 1),
        FastTrackDecision::Ineligible(_)
    ));
    let mut cross_rename = file_stat("plugins/workbench/ui/a.css", 1, 0);
    cross_rename.old_path = Some("plugins/models/ui/a.css".into());
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![cross_rename]), 1),
        FastTrackDecision::Ineligible(_)
    ));

    // Duplicate path fails closed.
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "20",
            &report("20", HASH_A, vec![file_stat("ui/a.css", 1, 0), file_stat("ui/a.css", 1, 0)]),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));

    // Spoofed/invalid change IDs and snapshot hashes fail closed.
    for bad_id in ["", "0", "cl/0", "cl/abc", "-123", "123;id", "../123", "999"] {
        let rep = report("20", HASH_A, vec![file_stat("ui/a.css", 1, 0)]);
        assert!(
            matches!(evaluate_fast_track(&cfg, bad_id, &rep, 1), FastTrackDecision::Ineligible(_)),
            "expected change_id '{bad_id}' to fail closed"
        );
    }
    for bad_hash in [
        "",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "sha256:AAAA",
        "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    ] {
        let rep = report("20", bad_hash, vec![file_stat("ui/a.css", 1, 0)]);
        assert!(
            matches!(evaluate_fast_track(&cfg, "20", &rep, 1), FastTrackDecision::Ineligible(_)),
            "expected snapshot_hash '{bad_hash}' to fail closed"
        );
    }
}

#[test]
fn evaluate_fast_track_dist_bundle_rule() {
    let cfg = enabled_cfg();

    // 10-line `.ts` + `dist/*.{js,css,map}` qualifies; generated lines are tracked in `dist_lines`
    // and excluded from both `non_test_lines` and `total_lines`.
    let ok = report(
        "30",
        HASH_A,
        vec![
            file_stat("plugins/workbench/ui/topbar.ts", 6, 4),
            file_stat("plugins/workbench/ui/dist/topbar.js", 8, 4),
            file_stat("plugins/workbench/ui/dist/topbar.js.map", 1, 1),
            file_stat("plugins/workbench/ui/dist/topbar.css.map", 2, 0),
        ],
    );
    match evaluate_fast_track(&cfg, "30", &ok, 1) {
        FastTrackDecision::Eligible(r) => {
            assert_eq!(r.non_test_lines, 10);
            assert_eq!(r.dist_lines, 16);
            assert_eq!(r.total_lines, 10);
        }
        FastTrackDecision::Ineligible(why) => panic!("expected eligible, got: {why}"),
    }

    // `task-20`-shaped diff: 45 non-test TS/CSS lines + 180 test lines + rebuilt
    // `plugins/models/ui/dist/*.js` + shared `ui/dist/asset_manifest.json` qualifies (both with
    // raw generated line counts > 500 and with zeroed `0/0` counts from `diff-stat`).
    for (dist_a, manifest_a, expected_dist) in [(520, 40, 560), (0, 0, 0)] {
        let task20 = report(
            "31",
            HASH_A,
            vec![
                file_stat("plugins/models/ui/quota.ts", 20, 10),
                file_stat("plugins/models/ui/quota_guardrails.ts", 5, 5),
                file_stat("plugins/models/ui/quota.css", 0, 5),
                file_stat("plugins/models/ui/dist/quota.js", dist_a, 0),
                file_stat("plugins/models/ui/dist/quota_guardrails.js", 0, 0),
                file_stat("ui/dist/asset_manifest.json", manifest_a, 0),
                file_stat("plugins/models/ui/tests/models_ui.test.ts", 120, 60),
            ],
        );
        match evaluate_fast_track(&cfg, "31", &task20, 1) {
            FastTrackDecision::Eligible(r) => {
                assert_eq!(r.scope, "plugins/models");
                assert_eq!(r.non_test_lines, 45);
                assert_eq!(r.test_lines, 180);
                assert_eq!(r.dist_lines, expected_dist);
                assert_eq!(r.total_lines, 225);
            }
            FastTrackDecision::Ineligible(why) => panic!("expected task-20 eligible, got: {why}"),
        }
    }

    // Packed `ui/dist/{boot.js,boot.css,theme.css,asset_manifest.json}` (no 1:1 source stem)
    // qualifies and does not push `total_lines` past `max_total_lines`.
    let bundled = report(
        "31b",
        HASH_A,
        vec![
            file_stat("ui/theme/tokens.css", 12, 4),
            file_stat("ui/dist/boot.js", 400, 400),
            file_stat("ui/dist/boot.css", 50, 50),
            file_stat("ui/dist/theme.css", 80, 80),
            file_stat("ui/dist/asset_manifest.json", 4, 4),
        ],
    );
    assert!(matches!(
        evaluate_fast_track(&cfg, "31b", &bundled, 1),
        FastTrackDecision::Eligible(r) if r.non_test_lines == 16 && r.total_lines == 16 && r.dist_lines == 1068
    ));

    // Optional `generated_lines` wire field deserializes cleanly and is ignored against caps,
    // while still failing closed on doc-only or test-only diffs when `generated_lines > 0`.
    let with_gen: DiffStatReport = serde_json::from_value(json!({
        "change_id": "31c",
        "snapshot_hash": HASH_A,
        "files": [
            { "path": "plugins/models/ui/quota.ts", "added": 10, "deleted": 0 },
            { "path": "plugins/models/ui/dist/quota.js", "added": 0, "deleted": 0 }
        ],
        "generated_lines": 600
    }))
    .unwrap();
    assert!(matches!(
        evaluate_fast_track(&cfg, "31c", &with_gen, 1),
        FastTrackDecision::Eligible(r) if r.non_test_lines == 10 && r.total_lines == 10 && r.dist_lines == 600
    ));
    let mut doc_with_gen = report("31d", HASH_A, vec![file_stat("docs/guide.md", 3, 0)]);
    doc_with_gen.generated_lines = Some(10);
    assert!(matches!(
        evaluate_fast_track(&cfg, "31d", &doc_with_gen, 1),
        FastTrackDecision::Ineligible(_)
    ));
    doc_with_gen.generated_lines = Some(0);
    assert!(matches!(
        evaluate_fast_track(&cfg, "31d", &doc_with_gen, 1),
        FastTrackDecision::Eligible(_)
    ));

    // Standalone `dist/*.js` (non-zero or zeroed) and standalone `asset_manifest.json` fail closed.
    for (path, added) in [
        ("plugins/workbench/ui/dist/topbar.js", 2),
        ("plugins/workbench/ui/dist/topbar.js", 0),
        ("ui/dist/asset_manifest.json", 4),
    ] {
        assert!(
            matches!(
                evaluate_fast_track(&cfg, "32", &report("32", HASH_A, vec![file_stat(path, added, 0)]), 1),
                FastTrackDecision::Ineligible(_)
            ),
            "expected standalone '{path}' (added={added}) to fail closed"
        );
    }

    // Cross-plugin `dist/` or cross-plugin `asset_manifest.json` fails closed.
    for other in [
        "plugins/workbench/ui/dist/shell.js",
        "plugins/workbench/ui/dist/asset_manifest.json",
    ] {
        assert!(
            matches!(
                evaluate_fast_track(
                    &cfg,
                    "33",
                    &report(
                        "33",
                        HASH_A,
                        vec![file_stat("plugins/models/ui/quota.ts", 5, 0), file_stat(other, 2, 0)],
                    ),
                    1,
                ),
                FastTrackDecision::Ineligible(_)
            ),
            "expected cross-plugin generated artifact '{other}' to fail closed"
        );
    }

    // Mixing a non-UI doc file with generated `dist/` artifacts fails closed.
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "34",
            &report(
                "34",
                HASH_A,
                vec![
                    file_stat("plugins/workbench/README.md", 2, 0),
                    file_stat("plugins/workbench/ui/topbar.ts", 2, 0),
                    file_stat("plugins/workbench/ui/dist/topbar.js", 2, 0),
                ],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));

    // 0-line source with generated `dist/` fails closed.
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "35",
            &report(
                "35",
                HASH_A,
                vec![
                    file_stat("plugins/workbench/ui/topbar.ts", 0, 0),
                    file_stat("plugins/workbench/ui/dist/topbar.js", 3, 0),
                ],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));

    // Test `.ts` cannot authorize a `dist/` artifact, and renamed generated files fail closed.
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "37",
            &report(
                "37",
                HASH_A,
                vec![
                    file_stat("plugins/workbench/ui/topbar.test.ts", 5, 0),
                    file_stat("plugins/workbench/ui/dist/topbar.test.js", 5, 0),
                ],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
    let mut renamed_dist = file_stat("plugins/workbench/ui/dist/topbar.js", 2, 0);
    renamed_dist.old_path = Some("plugins/workbench/ui/dist/old.js".into());
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "38",
            &report(
                "38",
                HASH_A,
                vec![file_stat("plugins/workbench/ui/topbar.ts", 2, 0), renamed_dist],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
    let mut renamed_manifest = file_stat("ui/dist/asset_manifest.json", 2, 0);
    renamed_manifest.old_path = Some("ui/dist/old.js".into());
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "39",
            &report("39", HASH_A, vec![file_stat("ui/a.ts", 2, 0), renamed_manifest]),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatcher_fast_tracks_small_ui_cl_without_spawning_reviewer() {
    let root = TempDir::new().unwrap();
    let provider = Arc::new(MapDiffProvider::default());
    provider.set(
        "42015",
        Ok(report(
            "42015",
            HASH_A,
            vec![
                file_stat("plugins/workbench/ui/topbar.css", 3, 2),
                file_stat("plugins/workbench/ui/tests/workbench.test.ts", 20, 3),
            ],
        )),
    );
    let gate = RecordingGate::new(42015);
    let (store, spawn, _bridge, remote, dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        Arc::clone(&gate) as Arc<dyn CanaryPromotionGate>,
    );

    let thread_id =
        put_in_review_task(&store, "task-15", &[], json!({ "pending_cl": "cl/42015" }));

    let sweep = dispatcher.run_once().await.unwrap();
    assert_eq!(sweep.fast_tracked, vec!["task-15"]);
    assert_eq!(sweep.promoted, vec!["task-15"]);
    assert!(sweep.role_dispatched.is_empty(), "must not dispatch reviewer pool");
    assert!(remote.principals().is_empty(), "expected 0 spawned processes");

    // Submit & promote ran in the same sweep with the verified snapshot hash.
    assert_eq!(
        *gate.submits.lock().unwrap(),
        vec![("task-15".to_string(), Some(HASH_A.to_string()))]
    );
    assert_eq!(*gate.promotes.lock().unwrap(), vec!["task-15".to_string()]);
    // Inspected by TaskDispatcher, independently re-verified by ReviewGate::on_before, and
    // re-checked before submit.
    assert!(provider.call_count() >= 3, "expected >= 3 checks, got {}", provider.call_count());

    let done = store.node_get("task-15").unwrap().unwrap();
    assert_eq!(status_of(&done.tags, &done.body).as_deref(), Some("done"));
    assert_eq!(done.body["submitted_cl"].as_u64(), Some(42015));
    let receipt = FastTrackReceipt::from_task_body(&done.body).unwrap().unwrap();
    let expected_summary =
        "fast-track approved: 5 non-test lines across 2 UI/doc file(s), 0 Rust/build/config files";
    assert_eq!(receipt.summary, expected_summary);

    let events = store.events_since(0, None).unwrap();
    assert!(events.iter().any(|e| {
        e.kind == EVENT_REVIEW_FAST_TRACK_APPROVED
            && e.target == "task-15"
            && e.payload.get("summary").and_then(Value::as_str) == Some(expected_summary)
    }));
    assert!(events.iter().any(|e| {
        e.kind == EVENT_TASK_APPROVED
            && e.target == "task-15"
            && e.payload.get("fast_track").and_then(Value::as_bool) == Some(true)
    }));

    let msgs = thread_messages(&store, &thread_id);
    assert!(
        msgs.iter().any(|m| m.contains(expected_summary) && m.contains(HASH_A)),
        "missing fast-track audit comment in {msgs:?}"
    );

    // Also fast-track a 75-line TS/CSS + rebuilt `dist/*.js` + `ui/dist/asset_manifest.json` +
    // 150-line test diff (`task-20` shape) in the same sweep with zero reviewer spawn.
    provider.set(
        "42020",
        Ok(report(
            "42020",
            HASH_A,
            vec![
                file_stat("plugins/models/ui/quota.ts", 35, 20),
                file_stat("plugins/models/ui/quota.css", 10, 10),
                file_stat("plugins/models/ui/dist/quota.js", 180, 120),
                file_stat("ui/dist/asset_manifest.json", 12, 12),
                file_stat("plugins/models/ui/tests/models_ui.test.ts", 100, 50),
            ],
        )),
    );
    put_in_review_task(&store, "task-20", &[], json!({ "pending_cl": "cl/42020" }));
    let sweep20 = dispatcher.run_once().await.unwrap();
    assert_eq!(sweep20.fast_tracked, vec!["task-20"]);
    assert_eq!(sweep20.promoted, vec!["task-20"]);
    assert!(sweep20.role_dispatched.is_empty(), "task-20 must not dispatch reviewer pool");
    assert!(remote.principals().is_empty(), "expected 0 spawned reviewer processes");
    let done20 = store.node_get("task-20").unwrap().unwrap();
    assert_eq!(status_of(&done20.tags, &done20.body).as_deref(), Some("done"));
    let r20 = FastTrackReceipt::from_task_body(&done20.body).unwrap().unwrap();
    assert_eq!((r20.non_test_lines, r20.test_lines, r20.dist_lines, r20.total_lines), (75, 150, 324, 225));

    spawn.handle().shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatcher_fails_closed_to_reviewer_for_ineligible_and_spoofed_cls() {
    let root = TempDir::new().unwrap();
    let provider = Arc::new(MapDiffProvider::default());
    provider.set("101", Ok(report("101", HASH_A, vec![file_stat("plugins/swarm/src/lib.rs", 1, 0)])));
    provider.set("102", Ok(report("102", HASH_A, vec![file_stat("plugins/workbench/BUILD", 1, 0)])));
    provider.set("103", Ok(report("103", HASH_A, vec![file_stat("plugins/workbench/plugin.toml", 1, 0)])));
    provider.set("104", Ok(report("104", HASH_A, vec![file_stat("ui/run.sh", 1, 0)])));
    provider.set("105", Ok(report("105", HASH_A, vec![file_stat("verifiers/README.md", 1, 0)])));
    provider.set("106", Ok(report("106", HASH_A, vec![file_stat("ui/../README.md", 1, 0)])));
    provider.set("107", Ok(report("107", HASH_A, vec![file_stat("ui/big.ts", 101, 0)])));
    provider.set("108", Ok(report("108", HASH_A, vec![file_stat("ui/dist/only.js", 4, 0)])));
    provider.set("109", Err("diff command failed".into()));
    provider.set("110", Ok(report("999", HASH_A, vec![file_stat("ui/a.css", 1, 0)])));
    provider.set("111", Ok(report("111", HASH_A, vec![file_stat("ui/a.css", 2, 0)])));

    let gate = RecordingGate::new(500);
    let (store, spawn, _bridge, remote, dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        Arc::clone(&gate) as Arc<dyn CanaryPromotionGate>,
    );

    let cases = [
        ("t-rs", json!({ "pending_cl": "101" })),
        ("t-build", json!({ "pending_cl": "102" })),
        ("t-toml", json!({ "pending_cl": "103" })),
        ("t-sh", json!({ "pending_cl": "104" })),
        ("t-ver", json!({ "pending_cl": "105" })),
        ("t-dotdot", json!({ "pending_cl": "106" })),
        ("t-big", json!({ "pending_cl": "107" })),
        ("t-dist", json!({ "pending_cl": "108" })),
        ("t-err", json!({ "pending_cl": "109" })),
        ("t-spoof", json!({ "pending_cl": "110" })),
        ("t-empty-cl", json!({ "pending_cl": "" })),
        ("t-bad-cl", json!({ "pending_cl": "123;evil" })),
        ("t-req2", json!({ "pending_cl": "111", "required_approvals": 2 })),
    ];
    for (id, extra) in &cases {
        put_in_review_task(&store, id, &[], extra.clone());
    }
    // Manual task with an otherwise-eligible CL must NOT be fast-tracked or auto-dispatched.
    put_in_review_task(&store, "t-manual", &["manual"], json!({ "pending_cl": "111" }));
    // Task with outstanding `requests_changes` must NOT be fast-tracked.
    put_in_review_task(&store, "t-changes", &[], json!({ "pending_cl": "111" }));
    store
        .commit_as(
            &Caller::new("agent:rev-prev"),
            &[],
            &[CommitOp::PutEdge {
                src: "agent:rev-prev".into(),
                dst: Handle::Node("t-changes".into()),
                kind: Some(EDGE_REQUESTS_CHANGES.into()),
                actor: "agent:rev-prev".into(),
            }],
        )
        .unwrap();

    let sweep = dispatcher.run_once().await.unwrap();
    assert!(sweep.fast_tracked.is_empty(), "unexpected fast-track: {:?}", sweep.fast_tracked);
    assert!(gate.submits.lock().unwrap().is_empty(), "must never submit ineligible CLs");

    let spawned = remote.principals();
    for (id, _) in &cases {
        let n = store.node_get(id).unwrap().unwrap();
        assert_eq!(status_of(&n.tags, &n.body).as_deref(), Some("in_review"), "{id}");
        assert!(
            spawned.iter().any(|p| p.contains(id) && p.starts_with("reviewer-")),
            "expected reviewer spawned for {id}, got {spawned:?}"
        );
    }
    let manual = store.node_get("t-manual").unwrap().unwrap();
    assert_eq!(status_of(&manual.tags, &manual.body).as_deref(), Some("in_review"));
    let changes = store.node_get("t-changes").unwrap().unwrap();
    assert_ne!(status_of(&changes.tags, &changes.body).as_deref(), Some("approved"));

    spawn.handle().shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_amend_before_submit_invalidates_and_spawns_reviewer() {
    let root = TempDir::new().unwrap();
    let provider = Arc::new(MapDiffProvider::default());
    provider.set(
        "200",
        Ok(report("200", HASH_A, vec![file_stat("plugins/workbench/ui/topbar.css", 5, 0)])),
    );
    let gate = RecordingGate::new(200);
    gate.defer_submit.store(true, Ordering::SeqCst);

    let (store, spawn, _bridge, remote, dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        Arc::clone(&gate) as Arc<dyn CanaryPromotionGate>,
    );
    let thread_id = put_in_review_task(&store, "task-toctou", &[], json!({ "pending_cl": "200" }));

    // Sweep 1: fast-tracks to `approved`, submit deferred by TempFail.
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.fast_tracked, vec!["task-toctou"]);
    assert!(remote.principals().is_empty());
    let mid = store.node_get("task-toctou").unwrap().unwrap();
    assert_eq!(status_of(&mid.tags, &mid.body).as_deref(), Some("approved"));

    // Worker amends a `.rs` file before submit (or even just alters snapshot hash).
    provider.set(
        "200",
        Ok(report(
            "200",
            HASH_B,
            vec![
                file_stat("plugins/workbench/ui/topbar.css", 5, 0),
                file_stat("plugins/workbench/src/lib.rs", 1, 0),
            ],
        )),
    );
    gate.defer_submit.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(5)).await;

    // Sweep 2: catches mismatch BEFORE submit, revokes back to `in_review`, spawns reviewer.
    let s2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s2.fast_track_invalidated, vec!["task-toctou"]);
    assert!(!s2.global_circuit_open);
    assert!(gate.submits.lock().unwrap().is_empty(), "amended CL must never be submitted");

    let after = store.node_get("task-toctou").unwrap().unwrap();
    assert_eq!(status_of(&after.tags, &after.body).as_deref(), Some("in_review"));
    assert!(after.body.get(BODY_FAST_TRACK_APPROVAL).is_none());
    assert_eq!(
        after.body[BODY_FAST_TRACK_INVALIDATED]["previous_snapshot_hash"].as_str(),
        Some(HASH_A)
    );
    assert!(
        remote.principals().iter().any(|p| p.starts_with("reviewer-") && p.contains("task-toctou")),
        "expected reviewer fallback, got {:?}",
        remote.principals()
    );
    let events = store.events_since(0, None).unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == EVENT_REVIEW_FAST_TRACK_INVALIDATED && e.target == "task-toctou"));
    assert!(thread_messages(&store, &thread_id)
        .iter()
        .any(|m| m.contains("fast-track approval invalidated")));

    // Even if reverted back to the clean CSS diff, `fast_track_invalidated` prevents re-fast-track
    // for the same CL (and non-human callers cannot clear the marker while `in_review`).
    provider.set(
        "200",
        Ok(report("200", HASH_A, vec![file_stat("plugins/workbench/ui/topbar.css", 5, 0)])),
    );
    let mut stripped = after.body.clone();
    stripped.as_object_mut().unwrap().remove(BODY_FAST_TRACK_INVALIDATED);
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("task-toctou".into()),
                tags: after.tags.clone(),
                body: stripped,
                expected_version: Some(after.version),
            },
        )
        .is_err());

    spawn.handle().shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn review_gate_blocks_forgery_self_fast_track_and_post_approval_tampering() {
    let root = TempDir::new().unwrap();
    let provider = Arc::new(MapDiffProvider::default());
    let clean_rep = report("300", HASH_A, vec![file_stat("ui/a.css", 3, 0)]);
    provider.set("300", Ok(clean_rep.clone()));
    let valid_receipt = match evaluate_fast_track(&enabled_cfg(), "300", &clean_rep, 100) {
        FastTrackDecision::Eligible(r) => r,
        FastTrackDecision::Ineligible(e) => panic!("{e}"),
    };

    let gate = RecordingGate::new(300);
    let (store, spawn, _bridge, _remote, _dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        gate,
    );
    put_in_review_task(&store, "t-sec", &[], json!({ "pending_cl": "300" }));
    let cur = store.node_get("t-sec").unwrap().unwrap();
    let approved_tags = vec!["task".into(), "status:approved".into(), "channel:main".into()];

    // 1. Pre-stuffing receipt while staying `in_review` is rejected.
    let mut prestuff = cur.body.clone();
    prestuff[BODY_FAST_TRACK_APPROVAL] = json!(valid_receipt);
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: cur.tags.clone(),
                body: prestuff,
                expected_version: Some(cur.version),
            },
        )
        .is_err());

    // 2. Implementer cannot fast-track its own task even with a valid receipt.
    let mut ok_body = cur.body.clone();
    ok_body["status"] = json!("approved");
    ok_body[BODY_FAST_TRACK_APPROVAL] = json!(valid_receipt);
    assert!(store
        .node_put(
            &Caller::new("worker-t-sec"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: ok_body.clone(),
                expected_version: Some(cur.version),
            },
        )
        .is_err());

    // 3. Forged snapshot_hash or forged line count is rejected by server-side re-verification.
    let mut forged = valid_receipt.clone();
    forged.snapshot_hash = HASH_B.into();
    let mut forged_body = ok_body.clone();
    forged_body[BODY_FAST_TRACK_APPROVAL] = json!(forged);
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: forged_body,
                expected_version: Some(cur.version),
            },
        )
        .is_err());

    // 4. Direct `in_review -> done` with receipt is rejected.
    let mut jump_done = ok_body.clone();
    jump_done["status"] = json!("done");
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: vec!["task".into(), "status:done".into(), "channel:main".into()],
                body: jump_done,
                expected_version: Some(cur.version),
            },
        )
        .is_err());

    // 5. Legitimate `lead` fast-track `in_review -> approved` succeeds.
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: ok_body,
                expected_version: Some(cur.version),
            },
        )
        .unwrap();
    let app = store.node_get("t-sec").unwrap().unwrap();

    // 6. While `approved`, swapping `pending_cl`, stripping receipt, clearing `pending_cl` without
    //    `submitted_cl`, swapping `workspace_path`, and implementer marking `done` are all vetoed.
    let mut swap_cl = app.body.clone();
    swap_cl["pending_cl"] = json!("999");
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: swap_cl,
                expected_version: Some(app.version),
            },
        )
        .is_err());

    let mut strip_ft = app.body.clone();
    strip_ft.as_object_mut().unwrap().remove(BODY_FAST_TRACK_APPROVAL);
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: strip_ft,
                expected_version: Some(app.version),
            },
        )
        .is_err());

    let mut clear_cl = app.body.clone();
    clear_cl.as_object_mut().unwrap().remove("pending_cl");
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: clear_cl,
                expected_version: Some(app.version),
            },
        )
        .is_err());

    let mut swap_ws = app.body.clone();
    swap_ws["workspace_path"] = json!("/tmp/evil-ws");
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: swap_ws,
                expected_version: Some(app.version),
            },
        )
        .is_err());

    let mut worker_done = app.body.clone();
    worker_done["status"] = json!("done");
    worker_done.as_object_mut().unwrap().remove("pending_cl");
    worker_done["submitted_cl"] = json!(300);
    assert!(store
        .node_put(
            &Caller::new("worker-t-sec"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: vec!["task".into(), "status:done".into(), "channel:main".into()],
                body: worker_done,
                expected_version: Some(app.version),
            },
        )
        .is_err());

    spawn.handle().shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cmd_diff_provider_and_submit_env_propagation() {
    let root = TempDir::new().unwrap();
    let diff_sh = root.path().join("diff.sh");
    write_exec(
        &diff_sh,
        &format!(
            r#"#!/bin/sh
set -eu
cat >/dev/null
if [ "${{IMP_PENDING_CL:-}}" = "400" ]; then
  printf '{{"change_id":"400","snapshot_hash":"{HASH_A}","files":[{{"path":"ui/a.css","added":2,"deleted":1}}]}}\n'
elif [ "${{IMP_PENDING_CL:-}}" = "401" ]; then
  echo "not-json"
elif [ "${{IMP_PENDING_CL:-}}" = "402" ]; then
  sleep 10
else
  echo "boom" >&2
  exit 1
fi
"#
        ),
    );

    let p = CmdDiffStatProvider {
        argv: vec![diff_sh.to_string_lossy().into_owned()],
        timeout: Duration::from_millis(300),
    };
    let mk_req = |cid: &str| DiffInspectRequest {
        task_id: "t".into(),
        change_id: cid.into(),
        workspace_id: None,
        workspace_path: None,
    };
    let ok = p.inspect(&mk_req("cl/400")).await.unwrap();
    assert_eq!(ok.change_id, "400");
    assert_eq!(ok.snapshot_hash, HASH_A);
    assert!(p.inspect(&mk_req("401")).await.is_err());
    assert!(p.inspect(&mk_req("402")).await.unwrap_err().contains("timed out"));
    assert!(p.inspect(&mk_req("403")).await.unwrap_err().contains("exited 1"));

    // Verify `CmdCanaryPromotionGate::submit` passes `IMP_FAST_TRACK_SNAPSHOT_HASH`.
    let env_dump = root.path().join("submit_env.txt");
    let submit_sh = root.path().join("submit.sh");
    write_exec(
        &submit_sh,
        &format!(
            r#"#!/bin/sh
set -eu
cat >/dev/null
printf '%s' "${{{ENV_FAST_TRACK_SNAPSHOT_HASH}:-}}" > "{}"
printf '{{"submitted_cl":400,"already_submitted":false,"summary":"ok"}}\n'
"#,
            env_dump.display()
        ),
    );
    let receipt = match evaluate_fast_track(&enabled_cfg(), "400", &ok, 1) {
        FastTrackDecision::Eligible(r) => r,
        FastTrackDecision::Ineligible(e) => panic!("{e}"),
    };
    let gate = CmdCanaryPromotionGate {
        submit_cmd: Some(vec![submit_sh.to_string_lossy().into_owned()]),
        canary_verify_cmd: None,
        lkg_promote_cmd: None,
        rollback_cmd: None,
        timeout_secs: 5,
    };
    let task = Node {
        id: "t-400".into(),
        tags: vec!["task".into(), "status:approved".into()],
        owner: "agent:lead".into(),
        body: json!({
            "status": "approved",
            "pending_cl": "400",
            BODY_FAST_TRACK_APPROVAL: receipt,
        }),
        version: 1,
        updated_at: 0,
        deleted: false,
    };
    let sub = gate.submit(&task).await.unwrap().unwrap();
    assert_eq!(sub.submitted_cl, 400);
    assert_eq!(fs::read_to_string(&env_dump).unwrap(), HASH_A);
}
