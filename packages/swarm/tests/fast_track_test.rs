//! Unit and integration tests for diff-verified small-UI/copy/doc review fast-track
//! (`[swarm.review_fast_track]`, `ReviewGate`, and `TaskDispatcher`).

mod support;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use async_trait::async_trait;
use impromptu_core::{Context, Event, Plugin};
use impromptu_store::{
    in_memory_store, Caller, CommitOp, Handle, NodePutReq, NodeQuery, Store, StoreEvent,
};
use impromptu_swarm::review_gate::ReviewMode;
use impromptu_swarm::{
    calibrate_fast_track_config, evaluate_fast_track, format_fast_track_summary,
    measure_review_calibration, measure_review_calibration_from_store, status_of, ActorBridge,
    ActorBridgeConfig, ChildSpec, CmdDiffStatProvider, DiffFileStat, DiffInspectRequest,
    DiffStatProvider, DiffStatReport, FastTrackCalibrationConfig, FastTrackDecision,
    FastTrackReceipt, RemoteHandle, RemoteTransport, ReviewFastTrackConfig, Spawn, SpawnConfig,
    Swarm, TaskDispatchConfig, TaskDispatcher, BODY_FAST_TRACK_APPROVAL,
    BODY_FAST_TRACK_INVALIDATED, EDGE_REQUESTS_CHANGES, EVENT_REVIEW_FAST_TRACK_APPROVED,
    EVENT_REVIEW_FAST_TRACK_INVALIDATED, EVENT_TASK_APPROVED,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

const HASH_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn enabled_cfg() -> ReviewFastTrackConfig {
    ReviewFastTrackConfig { enabled: true, ..ReviewFastTrackConfig::default() }
}

fn file_stat(path: &str, added: usize, deleted: usize) -> DiffFileStat {
    file_stat_with_new(path, added, deleted, None)
}

fn file_stat_with_new(
    path: &str,
    added: usize,
    deleted: usize,
    is_new: Option<bool>,
) -> DiffFileStat {
    DiffFileStat {
        path: path.into(),
        old_path: None,
        added,
        deleted,
        binary: false,
        special_mode: false,
        is_new,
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
    auto_promote_approved: bool,
) -> (Store, Spawn, ActorBridge, Arc<RecordingRemote>, TaskDispatcher, Context) {
    let cfg_path = write_pool_config(root, fast_track_toml);
    let store = in_memory_store();
    let mut swarm = Swarm::default();
    swarm.review_gate.default_required_approvals = 1;
    swarm.review_gate.mode = ReviewMode::Pool;
    swarm.review_gate = swarm.review_gate.with_config_path(Some(cfg_path.clone())).unwrap();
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
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()));
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg.auto_promote_approved = auto_promote_approved;
    let mut dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_config_path(Some(cfg_path));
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
            file_stat("packages/workbench/ui/topbar.css", 3, 2),
            file_stat("packages/workbench/ui/tests/workbench.test.ts", 20, 3),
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
            assert_eq!(r.scope, "packages/workbench");
            assert_eq!(
                r.summary,
                "fast-track approved: 5 non-test lines across 2 UI/doc file(s), 0 Rust/build/config files"
            );
            assert_eq!(r.summary, format_fast_track_summary(5, 2));
        }
        FastTrackDecision::Ineligible(why) => panic!("expected eligible, got: {why}"),
    }

    // Leaf UI fixes under `clients/web/theme/**`, `clients/web/components/**`, and `plugins/*/ui/**` remain eligible
    // (including filenames like `agents.ts` and `core.ts` that are not denied directories).
    let leaf_ui = report(
        "10",
        HASH_A,
        vec![
            file_stat("clients/web/theme/tokens.css", 4, 1),
            file_stat("clients/web/components/button.ts", 6, 2),
            file_stat("clients/web/components/dist/button.js", 10, 4),
            file_stat("clients/web/dist/asset_manifest.json", 1, 1),
        ],
    );
    assert!(matches!(
        evaluate_fast_track(&cfg, "10", &leaf_ui, 1),
        FastTrackDecision::Eligible(r) if r.scope == "ui" && r.non_test_lines == 13 && r.dist_lines == 16
    ));
    let leaf_plugin_names = report(
        "10b",
        HASH_A,
        vec![
            file_stat("packages/swarm/ui/agents.ts", 3, 1),
            file_stat("packages/swarm/ui/agents.css", 2, 0),
            file_stat("packages/swarm/ui/core.ts", 1, 1),
        ],
    );
    assert!(matches!(
        evaluate_fast_track(&cfg, "10b", &leaf_plugin_names, 1),
        FastTrackDecision::Eligible(r) if r.scope == "packages/swarm" && r.non_test_lines == 8
    ));
    // `clients/web/core/**`, `clients/web/tests/invariants*`, and instruction/skill/spec `.md` paths are excluded
    // from unreviewed fast-track approval.
    for denied in [
        "clients/web/core/tokens.ts",
        "clients/web/tests/invariants_test.ts",
        "clients/web/tests/invariants.ts",
        "AGENTS.md",
        "sub/CLAUDE.md",
        "GEMINI.md",
        "packages/foo/SKILL.md",
        "skills/review/guide.md",
        "agent/profiles/helper/README.md",
        "vendor/agents/helper/README.md",
        "specs/design.md",
        "docs/specs/rfc.md",
        "docs/adr/0001.md",
    ] {
        let rep = report("10", HASH_A, vec![file_stat(denied, 4, 1)]);
        assert!(
            matches!(evaluate_fast_track(&cfg, "10", &rep, 1), FastTrackDecision::Ineligible(_)),
            "expected {denied} to be ineligible for fast-track"
        );
    }

    // Same-plugin existing doc (explicit `is_new = Some(false)`) + UI allowed.
    let same_plugin_doc = report(
        "11",
        HASH_A,
        vec![
            file_stat_with_new("packages/workbench/README.md", 3, 0, Some(false)),
            file_stat("packages/workbench/ui/icon.svg", 2, 0),
            file_stat("packages/workbench/ui/page.html", 1, 0),
            file_stat("packages/workbench/ui/widget.tsx", 4, 0),
            file_stat("packages/workbench/ui/app.webmanifest", 2, 0),
            file_stat("packages/workbench/ui/widget.test.tsx", 12, 0),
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
            &report("12", HASH_A, vec![file_stat("clients/web/a.ts", 60, 40)]),
            1,
        ),
        FastTrackDecision::Eligible(_)
    ));
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "12",
            &report("12", HASH_A, vec![file_stat("clients/web/a.ts", 51, 50)]),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "12",
            &report("12", HASH_A, vec![file_stat("clients/web/a.ts", 101, 0)]),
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
                vec![file_stat("clients/web/a.ts", 100, 0), file_stat("clients/web/a.test.ts", 400, 0)],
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
                vec![file_stat("clients/web/a.ts", 100, 0), file_stat("clients/web/a.test.ts", 401, 0)],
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
                vec![file_stat("clients/web/a.ts", 100, 0), file_stat("clients/web/a.test.ts", 900, 0)],
            ),
            1,
        ),
        FastTrackDecision::Eligible(r) if r.non_test_lines == 100 && r.total_lines == 1000
    ));
    assert!(matches!(
        evaluate_fast_track(
            &unlimited_tests,
            "12",
            &report("12", HASH_A, vec![file_stat("clients/web/a.ts", 101, 0)]),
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
        evaluate_fast_track(&cfg, "12", &report("12", HASH_A, vec![file_stat("clients/web/a.css", 0, 0)]), 1),
        FastTrackDecision::Ineligible(_)
    ));

    // Multi-scope diffs fail closed.
    let multi = report(
        "13",
        HASH_A,
        vec![
            file_stat("packages/workbench/ui/topbar.css", 2, 0),
            file_stat("packages/models/ui/quota.css", 2, 0),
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
        "packages/workbench/src/lib.rs",
        "packages/workbench/ui/BUILD",
        "packages/workbench/ui/BUILD.bazel",
        "packages/workbench/ui/defs.bzl",
        "packages/workbench/ui/msg.proto",
        "packages/workbench/Cargo.toml",
        "packages/workbench/Cargo.lock",
        "packages/workbench/Cargo.toml.orig",
        "packages/workbench/plugin.toml",
        "packages/workbench/ui/build.sh",
        "packages/workbench/ui/gen.py",
        "packages/workbench/ui/tsconfig.json",
        "packages/workbench/ui/cfg.yaml",
        "packages/workbench/ui/hand_written.js",
        "packages/workbench/ui/tests/foo.test.js",
        "packages/workbench/asset_manifest.json",
        "clients/web/app.js",
        "clients/web/app.js.map",
        "clients/web/dist/embedded_assets.in",
        "clients/web/dist/custom-elements.json",
        "clients/web/tests/asset_manifest.json",
        "clients/web/tests/dist/a.js",
        "clients/web/dist/dist/a.js",
        "tools/verify/README.md",
        "tools/verify/check.sh",
        "state/store/verifiers/README.md",
        "systemd/unit.service",
        "clients/web/scripts/gen_cem.ts",
        "core/README.md",
        "core/ui/foo.ts",
        "imp/README.md",
        "packages/workbench/ui/../src/lib.rs",
        "packages/workbench/ui/../README.md",
        "/plugins/workbench/ui/topbar.css",
        "packages/workbench/ui\\topbar.css",
        "packages/workbench/ui/.hidden.css",
        "packages/workbench/ui/./topbar.css",
        "packages/workbench/helper.ts",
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
        "packages/workbench/src/lib.rs",
        "packages/workbench/plugin.toml",
        "packages/workbench/BUILD",
        "tools/verify/check.sh",
        "packages/workbench/ui/hand_written.js",
        "packages/workbench/ui/dist/embedded_assets.in",
        "packages/workbench/ui/dist/custom-elements.json",
    ] {
        let rep = report(
            "20",
            HASH_A,
            vec![file_stat("packages/workbench/ui/topbar.ts", 5, 0), file_stat(path, 2, 0)],
        );
        assert!(
            matches!(evaluate_fast_track(&cfg, "20", &rep, 1), FastTrackDecision::Ineligible(_)),
            "expected mixed diff with '{path}' to fail closed"
        );
    }

    // Binary & special file modes fail closed.
    let mut bin = file_stat("clients/web/logo.svg", 1, 0);
    bin.binary = true;
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![bin]), 1),
        FastTrackDecision::Ineligible(_)
    ));
    let mut special = file_stat("clients/web/app.ts", 1, 0);
    special.special_mode = true;
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![special]), 1),
        FastTrackDecision::Ineligible(_)
    ));

    // Rename from denied path or across scopes fails closed.
    let mut bad_rename = file_stat_with_new("packages/workbench/notes.md", 1, 1, Some(false));
    bad_rename.old_path = Some("packages/workbench/src/lib.rs".into());
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![bad_rename]), 1),
        FastTrackDecision::Ineligible(r) if r.contains("rename source") && r.contains(".rs")
    ));
    let mut cross_rename = file_stat("packages/workbench/ui/a.css", 1, 0);
    cross_rename.old_path = Some("packages/models/ui/a.css".into());
    assert!(matches!(
        evaluate_fast_track(&cfg, "20", &report("20", HASH_A, vec![cross_rename]), 1),
        FastTrackDecision::Ineligible(_)
    ));

    // Duplicate path fails closed.
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "20",
            &report("20", HASH_A, vec![file_stat("clients/web/a.css", 1, 0), file_stat("clients/web/a.css", 1, 0)]),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));

    // Spoofed/invalid change IDs and snapshot hashes fail closed.
    for bad_id in ["", "0", "cl/0", "cl/abc", "-123", "123;id", "../123", "999"] {
        let rep = report("20", HASH_A, vec![file_stat("clients/web/a.css", 1, 0)]);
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
        let rep = report("20", bad_hash, vec![file_stat("clients/web/a.css", 1, 0)]);
        assert!(
            matches!(evaluate_fast_track(&cfg, "20", &rep, 1), FastTrackDecision::Ineligible(_)),
            "expected snapshot_hash '{bad_hash}' to fail closed"
        );
    }
}

#[test]
fn evaluate_fast_track_rejects_instruction_md_new_md_ui_core_and_invariants() {
    let cfg = enabled_cfg();
    let assert_denied = |label: &str, files: Vec<DiffFileStat>, needle: &str| {
        match evaluate_fast_track(&cfg, "50", &report("50", HASH_A, files), 1) {
            FastTrackDecision::Ineligible(reason) => assert!(
                reason.contains(needle),
                "{label}: expected reason containing '{needle}', got '{reason}'"
            ),
            FastTrackDecision::Eligible(r) => {
                panic!("{label}: expected ineligible, got eligible {r:?}")
            }
        }
    };

    // Instruction/skill/spec files and directories fail closed even when editing existing files
    // (`is_new = Some(false)` and `deleted > 0`), including nested and mixed-case variants.
    for (path, needle) in [
        ("AGENTS.md", "denied instruction/skill file"),
        ("agents.md", "denied instruction/skill file"),
        ("packages/workbench/AGENTS.md", "denied instruction/skill file"),
        ("clients/web/AGENTS.md", "denied instruction/skill file"),
        ("AGENT.md", "denied instruction/skill file"),
        ("agent/profiles/cos/AGENT.md", "denied instruction/skill file"),
        ("agent/profiles/cos/agents/helper/AGENT.md", "denied instruction/skill file"),
        ("packages/swarm/AGENT.md", "denied instruction/skill file"),
        ("SKILL.md", "denied instruction/skill file"),
        ("skills/review/SKILL.md", "denied instruction/skill file"),
        ("skills/verify/skill.md", "denied instruction/skill file"),
        ("packages/flywheel/skills/flywheel/SKILL.md", "denied instruction/skill file"),
        ("clients/web/skills/construct-view/SKILL.md", "denied instruction/skill file"),
        ("PROTOCOL.md", "denied instruction/skill file"),
        ("protocol.md", "denied instruction/skill file"),
        ("packages/swarm/PROTOCOL.md", "denied instruction/skill file"),
        ("packages/cos/protocol/PROTOCOL.md", "denied instruction/skill file"),
        ("packages/cos/protocol/notes.md", "denied instruction/skill/spec directory 'protocol/'"),
        (
            "packages/foo/skill/references/bar.md",
            "denied instruction/skill/spec directory 'skill/'",
        ),
        (
            "packages/foo/skill/sub/references/bar.md",
            "denied instruction/skill/spec directory 'skill/'",
        ),
        ("clients/web/skill/references/guide.md", "denied instruction/skill/spec directory 'skill/'"),
        ("skills/README.md", "denied instruction/skill/spec directory 'skills/'"),
        (
            "skills/references/principles/boundary-discipline.md",
            "denied instruction/skill/spec directory 'skills/'",
        ),
        (
            "packages/flywheel/skills/flywheel/references/ui.md",
            "denied instruction/skill/spec directory 'skills/'",
        ),
        ("packages/skills/README.md", "denied instruction/skill/spec directory 'skills/'"),
        ("vendor/skills/custom/notes.md", "denied instruction/skill/spec directory 'skills/'"),
        ("agent/profiles/cos/README.md", "denied instruction/skill/spec directory 'agent/profiles/'"),
        ("agent/profiles/cos/notes.md", "denied instruction/skill/spec directory 'agent/profiles/'"),
        ("vendor/agents/cos/README.md", "denied instruction/skill/spec directory 'agents/'"),
        ("specs/offline.md", "denied instruction/skill/spec directory 'specs/'"),
        ("specs/README.md", "denied instruction/skill/spec directory 'specs/'"),
        ("specs/nested/design.md", "denied instruction/skill/spec directory 'specs/'"),
        ("vendor/specs/plan.md", "denied instruction/skill/spec directory 'specs/'"),
        ("Specs/offline.md", "denied instruction/skill/spec directory 'Specs/'"),
    ] {
        assert_denied(path, vec![file_stat_with_new(path, 2, 1, Some(false))], needle);
    }

    // All of `clients/web/core/**` (source, nested modules, docs, and generated `dist/**`) fails closed.
    for path in [
        "clients/web/core/state.ts",
        "clients/web/core/idb.ts",
        "clients/web/core/sw.ts",
        "clients/web/core/doors.ts",
        "clients/web/core/client.ts",
        "clients/web/core/tokens.ts",
        "clients/web/core/transports/store.ts",
        "clients/web/core/webmcp/server.ts",
        "clients/web/core/README.md",
        "clients/web/core/dist/state.js",
        "clients/web/core/transports/dist/store.js",
        "clients/web/core/asset_manifest.json",
        "clients/web/Core/state.ts",
        "vendor/ui/core/state.ts",
    ] {
        assert_denied(
            path,
            vec![file_stat_with_new(path, 2, 1, Some(false))],
            "denied ui/core path",
        );
    }
    assert_denied(
        "clients/web/core source + clients/web/core/dist",
        vec![
            file_stat_with_new("clients/web/core/state.ts", 3, 1, Some(false)),
            file_stat_with_new("clients/web/core/dist/state.js", 3, 1, Some(false)),
        ],
        "denied ui/core path",
    );

    // Write-protected `clients/web/tests/invariants*.test.ts` fails closed directly in OSS `fast_track`.
    for path in [
        "clients/web/tests/invariants.test.ts",
        "clients/web/tests/invariants_cdp.test.ts",
        "clients/web/tests/invariants_extra.test.ts",
        "clients/web/tests/INVARIANTS_MOBILE.test.ts",
        "vendor/ui/tests/invariants.test.ts",
    ] {
        assert_denied(
            path,
            vec![file_stat_with_new(path, 2, 1, Some(false))],
            "denied write-protected UI invariant test",
        );
    }

    // Mixed leaf-UI + denied-path diffs fail closed with the denied-path reason.
    for (leaf, denied, needle) in [
        ("clients/web/components/button.ts", "clients/web/core/state.ts", "denied ui/core path"),
        ("clients/web/components/button.ts", "clients/web/core/dist/state.js", "denied ui/core path"),
        (
            "clients/web/theme/tokens.css",
            "clients/web/tests/invariants.test.ts",
            "denied write-protected UI invariant test",
        ),
        (
            "clients/web/components/button.css",
            "clients/web/tests/invariants_cdp.test.ts",
            "denied write-protected UI invariant test",
        ),
        ("clients/web/components/button.ts", "clients/web/skills/construct-view/SKILL.md", "denied instruction/skill file"),
        ("packages/workbench/ui/topbar.css", "AGENTS.md", "denied instruction/skill file"),
        (
            "packages/workbench/ui/topbar.css",
            "packages/workbench/AGENTS.md",
            "denied instruction/skill file",
        ),
        ("packages/workbench/ui/topbar.css", "specs/offline.md", "denied instruction/skill/spec"),
        ("packages/workbench/ui/topbar.css", "agent/profiles/cos/AGENT.md", "denied instruction/skill file"),
        (
            "packages/flywheel/ui/panel.css",
            "packages/flywheel/skills/flywheel/SKILL.md",
            "denied instruction/skill file",
        ),
    ] {
        assert_denied(
            &format!("mixed {leaf} + {denied}"),
            vec![
                file_stat_with_new(leaf, 3, 1, Some(false)),
                file_stat_with_new(denied, 1, 1, Some(false)),
            ],
            needle,
        );
    }

    // Renames originating from newly denied paths fail closed.
    for (old, new_path, needle) in [
        ("AGENTS.md", "README.md", "rename source denied instruction/skill file"),
        ("clients/web/core/state.ts", "clients/web/components/state.ts", "rename source denied ui/core path"),
        (
            "clients/web/tests/invariants.test.ts",
            "clients/web/tests/other.test.ts",
            "rename source denied write-protected UI invariant test",
        ),
    ] {
        let mut f = file_stat_with_new(new_path, 1, 1, Some(false));
        f.old_path = Some(old.into());
        assert_denied(&format!("rename {old} -> {new_path}"), vec![f], needle);
    }

    // Newly created, copied/renamed, and unknown-status zero-deletion `.md` files fail closed.
    for path in ["NOTES.md", "README.md", "packages/workbench/NOTES.md", "clients/web/components/NOTES.md"] {
        assert_denied(
            &format!("explicit new {path}"),
            vec![file_stat_with_new(path, 5, 0, Some(true))],
            "newly created markdown file",
        );
        assert_denied(
            &format!("explicit new with deletions {path}"),
            vec![file_stat_with_new(path, 5, 2, Some(true))],
            "newly created markdown file",
        );
        assert_denied(
            &format!("unknown pure-add {path}"),
            vec![file_stat_with_new(path, 5, 0, None)],
            "unknown creation status with zero deleted lines",
        );
    }
    // Empty newly created or unknown-status `.md` alongside a valid leaf UI edit also fails closed.
    assert_denied(
        "empty new md + leaf ui",
        vec![
            file_stat_with_new("packages/workbench/ui/topbar.css", 2, 1, Some(false)),
            file_stat_with_new("packages/workbench/ui/EMPTY.md", 0, 0, Some(true)),
        ],
        "newly created markdown file",
    );
    assert_denied(
        "empty unknown md + leaf ui",
        vec![
            file_stat_with_new("packages/workbench/ui/topbar.css", 2, 1, Some(false)),
            file_stat_with_new("packages/workbench/ui/EMPTY.md", 0, 0, None),
        ],
        "unknown creation status",
    );
    // Renamed or copied `.md` fails closed (even when `is_new == Some(false)` or `deleted > 0`).
    let mut renamed_md = file_stat_with_new("packages/workbench/NEW.md", 1, 1, Some(false));
    renamed_md.old_path = Some("packages/workbench/README.md".into());
    assert_denied("renamed md", vec![renamed_md], "renamed/copied markdown file");
    let mut copied_md = file_stat_with_new("packages/workbench/COPY.md", 1, 0, Some(true));
    copied_md.old_path = Some("packages/workbench/README.md".into());
    assert_denied("copied md", vec![copied_md], "newly created markdown file");

    // Existing allowed `.md` edits stay eligible: explicit `is_new = Some(false)` (including
    // pure-insertion edits) and legacy omitted `is_new = None` when `deleted > 0` (edit/delete).
    for (label, f) in [
        ("existing README pure insert", file_stat_with_new("README.md", 4, 0, Some(false))),
        (
            "existing ui README pure insert",
            file_stat_with_new("clients/web/components/README.md", 2, 0, Some(false)),
        ),
        ("legacy README edit with deletion", file_stat_with_new("README.md", 4, 1, None)),
        (
            "legacy plugin README pure deletion",
            file_stat_with_new("packages/workbench/README.md", 0, 3, None),
        ),
    ] {
        match evaluate_fast_track(&cfg, "51", &report("51", HASH_A, vec![f]), 1) {
            FastTrackDecision::Eligible(_) => {}
            FastTrackDecision::Ineligible(why) => panic!("{label}: expected eligible, got '{why}'"),
        }
    }

    // Wire JSON with omitted `is_new` deserializes to `None` (fails closed on pure-add `.md`),
    // while explicit `"is_new": false` permits pure-insertion edits to an existing allowed README.
    let legacy_wire: DiffStatReport = serde_json::from_value(json!({
        "change_id": "52",
        "snapshot_hash": HASH_A,
        "files": [{ "path": "README.md", "added": 2, "deleted": 0 }]
    }))
    .unwrap();
    assert_eq!(legacy_wire.files[0].is_new, None);
    assert!(matches!(
        evaluate_fast_track(&cfg, "52", &legacy_wire, 1),
        FastTrackDecision::Ineligible(r) if r.contains("unknown creation status")
    ));
    let explicit_existing_wire: DiffStatReport = serde_json::from_value(json!({
        "change_id": "52",
        "snapshot_hash": HASH_A,
        "files": [{ "path": "README.md", "added": 2, "deleted": 0, "is_new": false }]
    }))
    .unwrap();
    assert!(matches!(
        evaluate_fast_track(&cfg, "52", &explicit_existing_wire, 1),
        FastTrackDecision::Eligible(_)
    ));

    // Path-normalization edge cases fail closed rather than bypassing denylists or canonicalization.
    for (bad_path, needle) in [
        ("./AGENTS.md", "invalid segment '.'"),
        ("./clients/web/core/state.ts", "invalid segment '.'"),
        ("./clients/web/tests/invariants.test.ts", "invalid segment '.'"),
        ("./ui/theme/tokens.css", "invalid segment '.'"),
        ("clients/web/./core/state.ts", "invalid segment '.'"),
        ("clients/web/components/../core/state.ts", "invalid segment '..'"),
        ("clients/web/tests/../tests/invariants.test.ts", "invalid segment '..'"),
        ("clients/web//core/state.ts", "invalid segment ''"),
        ("/ui/core/state.ts", "leading/trailing '/'"),
        ("clients/web/core\\state.ts", "disallowed characters"),
        ("UI/core/state.ts", "denied protected root 'core/'"),
        ("UI/tests/invariants.test.ts", "outside allowlisted UI/doc paths"),
        ("README.MD", "outside allowlisted UI/doc paths"),
    ] {
        assert_denied(bad_path, vec![file_stat_with_new(bad_path, 1, 1, Some(false))], needle);
    }

    // Qualifying nested leaf UI edits (including newly added leaf UI files and regular UI tests)
    // remain eligible.
    for files in [
        vec![
            file_stat_with_new("clients/web/theme/themes/dark.css", 8, 2, Some(false)),
            file_stat_with_new("clients/web/components/sub/pill.ts", 12, 0, Some(true)),
            file_stat_with_new("clients/web/tests/button.test.ts", 15, 0, Some(true)),
        ],
        vec![
            file_stat_with_new("packages/workbench/ui/layouts/compact.css", 6, 0, Some(true)),
            file_stat_with_new("packages/workbench/ui/core/view.ts", 4, 1, Some(false)),
            file_stat_with_new("packages/workbench/ui/tests/layout.test.ts", 10, 0, Some(true)),
        ],
    ] {
        match evaluate_fast_track(&cfg, "53", &report("53", HASH_A, files.clone()), 1) {
            FastTrackDecision::Eligible(_) => {}
            FastTrackDecision::Ineligible(why) => {
                panic!("expected leaf UI {files:?} eligible, got '{why}'")
            }
        }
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
            file_stat("packages/workbench/ui/topbar.ts", 6, 4),
            file_stat("packages/workbench/ui/dist/topbar.js", 8, 4),
            file_stat("packages/workbench/ui/dist/topbar.js.map", 1, 1),
            file_stat("packages/workbench/ui/dist/topbar.css.map", 2, 0),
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
    // `packages/models/ui/dist/*.js` + shared `clients/web/dist/asset_manifest.json` qualifies (both with
    // raw generated line counts > 500 and with zeroed `0/0` counts from `diff-stat`).
    for (dist_a, manifest_a, expected_dist) in [(520, 40, 560), (0, 0, 0)] {
        let task20 = report(
            "31",
            HASH_A,
            vec![
                file_stat("packages/models/ui/quota.ts", 20, 10),
                file_stat("packages/models/ui/quota_guardrails.ts", 5, 5),
                file_stat("packages/models/ui/quota.css", 0, 5),
                file_stat("packages/models/ui/dist/quota.js", dist_a, 0),
                file_stat("packages/models/ui/dist/quota_guardrails.js", 0, 0),
                file_stat("clients/web/dist/asset_manifest.json", manifest_a, 0),
                file_stat("packages/models/ui/tests/models_ui.test.ts", 120, 60),
            ],
        );
        match evaluate_fast_track(&cfg, "31", &task20, 1) {
            FastTrackDecision::Eligible(r) => {
                assert_eq!(r.scope, "packages/models");
                assert_eq!(r.non_test_lines, 45);
                assert_eq!(r.test_lines, 180);
                assert_eq!(r.dist_lines, expected_dist);
                assert_eq!(r.total_lines, 225);
            }
            FastTrackDecision::Ineligible(why) => panic!("expected task-20 eligible, got: {why}"),
        }
    }

    // Packed `clients/web/dist/{boot.js,boot.css,theme.css,asset_manifest.json}` (no 1:1 source stem)
    // qualifies and does not push `total_lines` past `max_total_lines`.
    let bundled = report(
        "31b",
        HASH_A,
        vec![
            file_stat("clients/web/theme/tokens.css", 12, 4),
            file_stat("clients/web/dist/boot.js", 400, 400),
            file_stat("clients/web/dist/boot.css", 50, 50),
            file_stat("clients/web/dist/theme.css", 80, 80),
            file_stat("clients/web/dist/asset_manifest.json", 4, 4),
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
            { "path": "packages/models/ui/quota.ts", "added": 10, "deleted": 0 },
            { "path": "packages/models/ui/dist/quota.js", "added": 0, "deleted": 0 }
        ],
        "generated_lines": 600
    }))
    .unwrap();
    assert!(matches!(
        evaluate_fast_track(&cfg, "31c", &with_gen, 1),
        FastTrackDecision::Eligible(r) if r.non_test_lines == 10 && r.total_lines == 10 && r.dist_lines == 600
    ));
    let mut doc_with_gen =
        report("31d", HASH_A, vec![file_stat_with_new("docs/guide.md", 3, 0, Some(false))]);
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
        ("packages/workbench/ui/dist/topbar.js", 2),
        ("packages/workbench/ui/dist/topbar.js", 0),
        ("clients/web/dist/asset_manifest.json", 4),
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
        "packages/workbench/ui/dist/shell.js",
        "packages/workbench/ui/dist/asset_manifest.json",
    ] {
        assert!(
            matches!(
                evaluate_fast_track(
                    &cfg,
                    "33",
                    &report(
                        "33",
                        HASH_A,
                        vec![file_stat("packages/models/ui/quota.ts", 5, 0), file_stat(other, 2, 0)],
                    ),
                    1,
                ),
                FastTrackDecision::Ineligible(_)
            ),
            "expected cross-plugin generated artifact '{other}' to fail closed"
        );
    }

    // Mixing an existing non-UI doc file with generated `dist/` artifacts fails closed.
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "34",
            &report(
                "34",
                HASH_A,
                vec![
                    file_stat_with_new("packages/workbench/README.md", 2, 0, Some(false)),
                    file_stat("packages/workbench/ui/topbar.ts", 2, 0),
                    file_stat("packages/workbench/ui/dist/topbar.js", 2, 0),
                ],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(r) if r.contains("under UI paths")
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
                    file_stat("packages/workbench/ui/topbar.ts", 0, 0),
                    file_stat("packages/workbench/ui/dist/topbar.js", 3, 0),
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
                    file_stat("packages/workbench/ui/topbar.test.ts", 5, 0),
                    file_stat("packages/workbench/ui/dist/topbar.test.js", 5, 0),
                ],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
    let mut renamed_dist = file_stat("packages/workbench/ui/dist/topbar.js", 2, 0);
    renamed_dist.old_path = Some("packages/workbench/ui/dist/old.js".into());
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "38",
            &report(
                "38",
                HASH_A,
                vec![file_stat("packages/workbench/ui/topbar.ts", 2, 0), renamed_dist],
            ),
            1,
        ),
        FastTrackDecision::Ineligible(_)
    ));
    let mut renamed_manifest = file_stat("clients/web/dist/asset_manifest.json", 2, 0);
    renamed_manifest.old_path = Some("clients/web/dist/old.js".into());
    assert!(matches!(
        evaluate_fast_track(
            &cfg,
            "39",
            &report("39", HASH_A, vec![file_stat("clients/web/a.ts", 2, 0), renamed_manifest]),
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
                file_stat("packages/workbench/ui/topbar.css", 3, 2),
                file_stat("packages/workbench/ui/tests/workbench.test.ts", 20, 3),
            ],
        )),
    );
    let (store, spawn, _bridge, remote, dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        true,
    );

    let thread_id =
        put_in_review_task(&store, "task-15", &[], json!({ "pending_cl": "cl/42015" }));

    let sweep = dispatcher.run_once().await.unwrap();
    assert_eq!(sweep.fast_tracked, vec!["task-15"]);
    assert_eq!(sweep.promoted, vec!["task-15"]);
    assert!(sweep.role_dispatched.is_empty(), "must not dispatch reviewer pool");
    assert!(remote.principals().is_empty(), "expected 0 spawned processes");

    // Inspected out-of-band by TaskDispatcher (pre-committing the ProtectedWrites
    // `FastTrackStateReceipt` checked in pure O(1) by `ReviewGate::on_before` with 0 subprocess
    // calls inside the write transaction) and re-checked out-of-band before completion.
    assert_eq!(
        provider.call_count(),
        2,
        "expected exactly 2 out-of-band checks (0 inside ReviewGate::on_before), got {}",
        provider.call_count()
    );

    let done = store.node_get("task-15").unwrap().unwrap();
    assert_eq!(status_of(&done.tags, &done.body).as_deref(), Some("done"));
    let receipt = FastTrackReceipt::from_task_body(&done.body).unwrap().unwrap();
    assert_eq!(receipt.snapshot_hash, HASH_A);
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

    // Also fast-track a 75-line TS/CSS + rebuilt `dist/*.js` + `clients/web/dist/asset_manifest.json` +
    // 150-line test diff (`task-20` shape) in the same sweep with zero reviewer spawn.
    provider.set(
        "42020",
        Ok(report(
            "42020",
            HASH_A,
            vec![
                file_stat("packages/models/ui/quota.ts", 35, 20),
                file_stat("packages/models/ui/quota.css", 10, 10),
                file_stat("packages/models/ui/dist/quota.js", 180, 120),
                file_stat("clients/web/dist/asset_manifest.json", 12, 12),
                file_stat("packages/models/ui/tests/models_ui.test.ts", 100, 50),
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
async fn fast_track_and_review_gate_honor_canonical_pending_and_submitted_change() {
    let root = TempDir::new().unwrap();
    let provider = Arc::new(MapDiffProvider::default());
    let mk_rep = |cid: &str| report(cid, HASH_A, vec![file_stat("clients/web/a.css", 2, 1)]);
    for cid in ["42031", "42032", "42033", "ssyqwrsx", "42040", "42050"] {
        provider.set(cid, Ok(mk_rep(cid)));
    }
    let (store, spawn, _bridge, remote, dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        true,
    );
    let tcfg = impromptu_tasks::TasksConfig::default();

    // 1. Tasks updated solely via impromptu_tasks::update_task_in_store (no pending_cl key):
    //    "cl/<n>", structured object, and non-numeric OSS jj token; plus dual-key precedence.
    for (id, pc) in [
        ("t-ft-pref", json!("cl/42031")),
        ("t-ft-obj", json!({ "id": "cl/42032" })),
        ("t-ft-oss", json!("ssyqwrsx")),
    ] {
        put_in_review_task(&store, id, &[], json!({ "pending_cl": "111" }));
        let upd = impromptu_tasks::update_task_in_store(
            &store,
            &Caller::new(format!("worker-{id}")),
            &tcfg,
            impromptu_tasks::TaskUpdateReq {
                task_id: id.into(),
                pending_change: Some(pc),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(upd.node.body.get("pending_cl").is_none());
    }
    put_in_review_task(
        &store,
        "t-ft-dual",
        &[],
        json!({ "pending_change": "42033", "pending_cl": "111" }),
    );
    let sweep = dispatcher.run_once().await.unwrap();
    let mut ft = sweep.fast_tracked.clone();
    ft.sort();
    assert_eq!(ft, vec!["t-ft-dual", "t-ft-obj", "t-ft-oss", "t-ft-pref"]);
    assert!(remote.principals().is_empty(), "expected 0 spawned reviewers");

    // 2. ReviewGate blocks fast-track entry when submitted_change is already set (no submitted_cl),
    //    and fails closed when canonical pending_change is malformed alongside valid legacy pending_cl.
    put_in_review_task(&store, "t-ft-sub", &[], json!({ "pending_change": "42050" }));
    impromptu_tasks::update_task_in_store(
        &store,
        &Caller::new("lead"),
        &tcfg,
        impromptu_tasks::TaskUpdateReq {
            task_id: "t-ft-sub".into(),
            submitted_change: Some(json!("deadbeef12")),
            ..Default::default()
        },
    )
    .unwrap();
    let sub_cur = store.node_get("t-ft-sub").unwrap().unwrap();
    assert!(sub_cur.body.get("submitted_cl").is_none());
    let r50 = match evaluate_fast_track(&enabled_cfg(), "42050", &mk_rep("42050"), 100) {
        FastTrackDecision::Eligible(r) => r,
        FastTrackDecision::Ineligible(e) => panic!("{e}"),
    };
    let sr50 = impromptu_swarm::FastTrackStateReceipt::build(
        "t-ft-sub",
        sub_cur.version,
        &enabled_cfg(),
        "agent:lead",
        r50.clone(),
    )
    .unwrap();
    impromptu_swarm::commit_fast_track_state_receipt(&store, &Caller::new("lead"), &sr50).unwrap();
    let mut sub_app = sub_cur.body.clone();
    sub_app["status"] = json!("approved");
    sub_app[BODY_FAST_TRACK_APPROVAL] = json!(r50);
    let approved_tags = vec!["task".into(), "status:approved".into(), "channel:main".into()];
    assert!(store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-ft-sub".into()),
                tags: approved_tags.clone(),
                body: sub_app,
                expected_version: Some(sub_cur.version),
            },
        )
        .is_err());
    assert!(DiffInspectRequest::from_task_body(
        "t-bad",
        &json!({ "pending_change": 0, "pending_cl": "42050" })
    )
    .is_none());

    // 3. ReviewGate post-approval guards on dual-key pending_change + canonical submitted_change.
    put_in_review_task(
        &store,
        "t-ft-guard",
        &[],
        json!({ "pending_change": "cl/42040", "pending_cl": "111" }),
    );
    let gcur = store.node_get("t-ft-guard").unwrap().unwrap();
    let r40 = match evaluate_fast_track(&enabled_cfg(), "42040", &mk_rep("42040"), 100) {
        FastTrackDecision::Eligible(r) => r,
        FastTrackDecision::Ineligible(e) => panic!("{e}"),
    };
    let sr40 = impromptu_swarm::FastTrackStateReceipt::build(
        "t-ft-guard",
        gcur.version,
        &enabled_cfg(),
        "agent:lead",
        r40.clone(),
    )
    .unwrap();
    impromptu_swarm::commit_fast_track_state_receipt(&store, &Caller::new("lead"), &sr40).unwrap();
    let mut gapp_body = gcur.body.clone();
    gapp_body["status"] = json!("approved");
    gapp_body[BODY_FAST_TRACK_APPROVAL] = json!(r40);
    let gapp = store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-ft-guard".into()),
                tags: approved_tags.clone(),
                body: gapp_body,
                expected_version: Some(gcur.version),
            },
        )
        .unwrap();

    // Swapping pending_change, clearing both without submitted_change, clearing only pending_change
    // (exposing stale pending_cl), or implementer recording submitted_change are all vetoed.
    let try_put = |actor: &str, tags: Vec<String>, body: Value, ver: u64| {
        store.node_put(
            &Caller::new(actor),
            NodePutReq {
                id: Some("t-ft-guard".into()),
                tags,
                body,
                expected_version: Some(ver),
            },
        )
    };
    let mut swap = gapp.body.clone();
    swap["pending_change"] = json!("999");
    assert!(try_put("lead", approved_tags.clone(), swap, gapp.version).is_err());

    let mut clear_both = gapp.body.clone();
    clear_both.as_object_mut().unwrap().remove("pending_change");
    clear_both.as_object_mut().unwrap().remove("pending_cl");
    assert!(try_put("lead", approved_tags.clone(), clear_both.clone(), gapp.version).is_err());

    let mut clear_one = gapp.body.clone();
    clear_one.as_object_mut().unwrap().remove("pending_change");
    clear_one["submitted_change"] = json!(42041);
    assert!(try_put("lead", approved_tags.clone(), clear_one, gapp.version).is_err());

    let mut worker_sub = clear_both.clone();
    worker_sub["submitted_change"] = json!("cl/42041");
    assert!(try_put("worker-t-ft-guard", approved_tags.clone(), worker_sub, gapp.version).is_err());

    // Supervisor clearing both pending keys and recording canonical submitted_change succeeds;
    // altering submitted_change afterwards is vetoed, while equivalent numeric form passes.
    let mut lead_sub = clear_both;
    lead_sub["submitted_change"] = json!("cl/42041");
    let gsub = try_put("lead", approved_tags.clone(), lead_sub, gapp.version).unwrap();

    let mut alter = gsub.body.clone();
    alter["submitted_change"] = json!(42099);
    assert!(try_put("lead", approved_tags, alter, gsub.version).is_err());

    let mut done = gsub.body.clone();
    done["status"] = json!("done");
    done["submitted_change"] = json!(42041);
    try_put(
        "lead",
        vec!["task".into(), "status:done".into(), "channel:main".into()],
        done,
        gsub.version,
    )
    .unwrap();

    spawn.handle().shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatcher_fails_closed_to_reviewer_for_ineligible_and_spoofed_cls() {
    let root = TempDir::new().unwrap();
    let provider = Arc::new(MapDiffProvider::default());
    provider.set("101", Ok(report("101", HASH_A, vec![file_stat("packages/swarm/src/lib.rs", 1, 0)])));
    provider.set("102", Ok(report("102", HASH_A, vec![file_stat("packages/workbench/BUILD", 1, 0)])));
    provider.set("103", Ok(report("103", HASH_A, vec![file_stat("packages/workbench/plugin.toml", 1, 0)])));
    provider.set("104", Ok(report("104", HASH_A, vec![file_stat("clients/web/run.sh", 1, 0)])));
    provider.set("105", Ok(report("105", HASH_A, vec![file_stat("tools/verify/README.md", 1, 0)])));
    provider.set("106", Ok(report("106", HASH_A, vec![file_stat("clients/web/../README.md", 1, 0)])));
    provider.set("107", Ok(report("107", HASH_A, vec![file_stat("clients/web/big.ts", 101, 0)])));
    provider.set("108", Ok(report("108", HASH_A, vec![file_stat("clients/web/dist/only.js", 4, 0)])));
    provider.set("109", Err("diff command failed".into()));
    provider.set("110", Ok(report("999", HASH_A, vec![file_stat("clients/web/a.css", 1, 0)])));
    provider.set("111", Ok(report("111", HASH_A, vec![file_stat("clients/web/a.css", 2, 0)])));

    let (store, spawn, _bridge, remote, dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        true,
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
    assert!(sweep.promoted.is_empty(), "must never promote ineligible CLs");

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
        Ok(report("200", HASH_A, vec![file_stat("packages/workbench/ui/topbar.css", 5, 0)])),
    );
    let (store, spawn, _bridge, remote, hold_dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        false,
    );
    let thread_id = put_in_review_task(&store, "task-toctou", &[], json!({ "pending_cl": "200" }));

    // Sweep 1: fast-tracks to `approved`, held before promotion (`auto_promote_approved = false`).
    let s1 = hold_dispatcher.run_once().await.unwrap();
    assert_eq!(s1.fast_tracked, vec!["task-toctou"]);
    assert!(s1.promoted.is_empty());
    assert!(remote.principals().is_empty());
    let mid = store.node_get("task-toctou").unwrap().unwrap();
    assert_eq!(status_of(&mid.tags, &mid.body).as_deref(), Some("approved"));

    // Worker amends a `.rs` file before completion (or even just alters snapshot hash).
    provider.set(
        "200",
        Ok(report(
            "200",
            HASH_B,
            vec![
                file_stat("packages/workbench/ui/topbar.css", 5, 0),
                file_stat("packages/workbench/src/lib.rs", 1, 0),
            ],
        )),
    );

    let cfg_path = root.path().join("swarm.toml");
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_config_path(Some(cfg_path))
        .with_diff_provider(Arc::clone(&provider) as Arc<dyn DiffStatProvider>);

    // Sweep 2: catches mismatch BEFORE completion, revokes back to `in_review`, spawns reviewer.
    let s2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s2.fast_track_invalidated, vec!["task-toctou"]);
    assert!(!s2.global_circuit_open);
    assert!(s2.promoted.is_empty(), "amended CL must never promote");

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
        Ok(report("200", HASH_A, vec![file_stat("packages/workbench/ui/topbar.css", 5, 0)])),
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
    let clean_rep = report("300", HASH_A, vec![file_stat("clients/web/a.css", 3, 0)]);
    provider.set("300", Ok(clean_rep.clone()));
    let valid_receipt = match evaluate_fast_track(&enabled_cfg(), "300", &clean_rep, 100) {
        FastTrackDecision::Eligible(r) => r,
        FastTrackDecision::Ineligible(e) => panic!("{e}"),
    };

    let (store, spawn, _bridge, _remote, _dispatcher, _ctx) = setup_harness(
        &root,
        "[swarm.review_fast_track]\nenabled = true\n",
        Some(Arc::clone(&provider) as Arc<dyn DiffStatProvider>),
        true,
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

    // 2. Without a pre-committed `ProtectedWrites` supervisor `FastTrackStateReceipt`, even
    //    `lead` is rejected (fail-closed in pure O(1)).
    let mut ok_body = cur.body.clone();
    ok_body["status"] = json!("approved");
    ok_body[BODY_FAST_TRACK_APPROVAL] = json!(valid_receipt);
    let missing_err = store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-sec".into()),
                tags: approved_tags.clone(),
                body: ok_body.clone(),
                expected_version: Some(cur.version),
            },
        )
        .unwrap_err();
    assert!(
        missing_err.contains("missing pre-committed supervisor FastTrackReceipt"),
        "expected missing receipt veto, got: {missing_err}"
    );

    // 2b. Non-dispatcher actors (including the implementer and arbitrary peer agents) cannot
    //     forge a `state:*:swarm.fast_track_receipt.*` node (`ProtectedWrites` + `ReviewGate`).
    let state_receipt = impromptu_swarm::FastTrackStateReceipt::build(
        "t-sec",
        cur.version,
        &enabled_cfg(),
        "agent:lead",
        valid_receipt.clone(),
    )
    .unwrap();
    let lead_sid = impromptu_swarm::fast_track_receipt_state_id("agent:lead", "t-sec").unwrap();
    for bad_actor in ["worker-t-sec", "agent:rogue"] {
        assert!(store
            .node_put(
                &Caller::new(bad_actor),
                NodePutReq {
                    id: Some(lead_sid.clone()),
                    tags: vec!["state".into()],
                    body: json!(state_receipt),
                    expected_version: None,
                },
            )
            .is_err());
        let mut own_forge = state_receipt.clone();
        own_forge.verified_by = impromptu_swarm::canonical_actor_id(bad_actor).unwrap();
        assert!(
            impromptu_swarm::commit_fast_track_state_receipt(
                &store,
                &Caller::new(bad_actor),
                &own_forge,
            )
            .is_err(),
            "{bad_actor} must not be allowed to commit a supervisor FastTrackReceipt"
        );
    }

    // 2c. Pre-commit the legitimate supervisor `FastTrackStateReceipt` out-of-band as `agent:lead`
    //     (still rejecting implementer self-fast-track and any tampered snapshot/fields).
    impromptu_swarm::commit_fast_track_state_receipt(&store, &Caller::new("lead"), &state_receipt)
        .unwrap();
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

    // 3. Forged snapshot_hash or forged line count is rejected in O(1) against pre-committed receipt.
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
  printf '{{"change_id":"400","snapshot_hash":"{HASH_A}","files":[{{"path":"clients/web/a.css","added":2,"deleted":1}}]}}\n'
elif [ "${{IMP_PENDING_CL:-}}" = "401" ]; then
  echo "not-json"
elif [ "${{IMP_PENDING_CL:-}}" = "402" ]; then
  sleep 30
else
  echo "boom" >&2
  exit 1
fi
"#
        ),
    );

    let p = CmdDiffStatProvider {
        argv: vec![diff_sh.to_string_lossy().into_owned()],
        timeout: Duration::from_secs(15),
    };
    let p_timeout = CmdDiffStatProvider {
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
    assert!(p.inspect(&mk_req("401")).await.unwrap_err().contains("invalid JSON"));
    assert!(p_timeout.inspect(&mk_req("402")).await.unwrap_err().contains("timed out"));
    assert!(p.inspect(&mk_req("403")).await.unwrap_err().contains("exited 1"));
}

#[test]
fn fast_track_denies_instruction_skill_spec_ui_core_and_invariant_paths() {
    let cfg = enabled_cfg();
    let denied = [
        "AGENTS.md",
        "CLAUDE.md",
        "GEMINI.md",
        "docs/AGENTS.md",
        "skills/foo/SKILL.md",
        "vendor/skills/bar/guide.md",
        "agent/profiles/reviewer.md",
        "vendor/agents/reviewer.md",
        "specs/flywheel.md",
        "docs/specs/flywheel.md",
        "docs/adr/0001-flywheel.md",
        "clients/web/core/app.ts",
        "vendor/ui/core/panel.ts",
        "clients/web/tests/invariants.test.ts",
        "clients/web/tests/invariants_cdp.test.ts",
        "clients/web/tests/invariants/helper.test.ts",
    ];
    for path in denied {
        let rep = report("99", HASH_A, vec![file_stat(path, 3, 1)]);
        let dec = evaluate_fast_track(&cfg, "99", &rep, 1);
        assert!(
            matches!(dec, FastTrackDecision::Ineligible(_)),
            "expected '{path}' to be denied by fast_track, got {dec:?}"
        );
    }
    // Non-invariant UI test + non-core UI component remains eligible.
    let ok_rep = report(
        "98",
        HASH_A,
        vec![
            file_stat("clients/web/components/badge.css", 4, 2),
            file_stat("clients/web/tests/badge.test.ts", 10, 0),
        ],
    );
    assert!(matches!(
        evaluate_fast_track(&cfg, "98", &ok_rep, 1),
        FastTrackDecision::Eligible(_)
    ));
}

fn cal_event(seq: u64, kind: &str, target: &str, payload: serde_json::Value, ts: i64) -> StoreEvent {
    StoreEvent {
        seq,
        kind: kind.to_string(),
        actor: "agent:lead".to_string(),
        target: target.to_string(),
        payload,
        created_at: ts,
        client_op_id: None,
    }
}

#[test]
fn calibration_config_validates_bounds_and_rejects_unknown_fields() {
    let valid_toml = json!({
        "swarm": {
            "review_fast_track": {
                "enabled": true,
                "calibration": {
                    "enabled": true,
                    "min_samples": 5,
                    "window_ms": 604_800_000,
                    "min_r1_pass_rate_pct": 85,
                    "max_escape_rate_pct": 10,
                    "widened_max_non_test_lines": 220,
                    "widened_max_total_lines": 800
                }
            }
        }
    });
    let parsed = ReviewFastTrackConfig::from_config_root(&valid_toml, Path::new("c.toml")).unwrap();
    assert!(parsed.calibration.enabled);
    assert_eq!(parsed.calibration.widened_max_non_test_lines, 220);

    let bad_unknown = json!({
        "swarm": { "review_fast_track": { "enabled": true, "calibration": { "enabled": true, "bogus": 1 } } }
    });
    assert!(ReviewFastTrackConfig::from_config_root(&bad_unknown, Path::new("c.toml")).is_err());

    let bad_bounds = FastTrackCalibrationConfig {
        enabled: true,
        min_r1_pass_rate_pct: 101,
        ..Default::default()
    };
    assert!(bad_bounds.validate().is_err());

    let bad_lines = FastTrackCalibrationConfig {
        enabled: true,
        widened_max_non_test_lines: 300,
        widened_max_total_lines: 200,
        ..Default::default()
    };
    assert!(bad_lines.validate().is_err());
}

#[test]
fn calibration_measures_r1_pass_and_escapes_and_widens_only_when_all_gates_pass() {
    let now = 1_800_000_000_000i64;
    let mut base = enabled_cfg();
    base.calibration = FastTrackCalibrationConfig {
        enabled: true,
        min_samples: 10,
        window_ms: 86_400_000,
        min_r1_pass_rate_pct: 90,
        max_escape_rate_pct: 10,
        widened_max_non_test_lines: 250,
        widened_max_total_lines: 1000,
    };

    // 1. Sub-min_samples (4 events) -> stays at 100 lines.
    let small_evs: Vec<StoreEvent> = (1..=4)
        .map(|i| cal_event(i, "task.approved", &format!("t-{i}"), json!({ "task_id": format!("t-{i}") }), now - 1000))
        .collect();
    let r_small = measure_review_calibration(&small_evs, base.calibration.window_ms, now);
    let c_small = calibrate_fast_track_config(&base, r_small);
    assert!(!c_small.widened);
    assert_eq!(c_small.effective.max_non_test_lines, 100);

    // 2. Low R1 pass rate (8 pass, 2 R1 changes = 80% < 90%) -> stays at 100 lines.
    let mut low_r1 = Vec::new();
    for i in 1..=8u64 {
        low_r1.push(cal_event(i, "task.approved", &format!("t-{i}"), json!({ "task_id": format!("t-{i}") }), now - 1000));
    }
    for i in 9..=10u64 {
        low_r1.push(cal_event(i, "review.changes_requested", &format!("t-{i}"), json!({ "task_id": format!("t-{i}") }), now - 1000));
    }
    let c_low = calibrate_fast_track_config(
        &base,
        measure_review_calibration(&low_r1, base.calibration.window_ms, now),
    );
    assert!(!c_low.widened);
    assert!(c_low.reason.contains("r1_pass_rate"));

    // 3. Fast-track escape rate exceeds human escape rate (1/5 = 20% > 0/5 = 0%) -> stays at 100 lines.
    let mut esc_evs = Vec::new();
    for i in 1..=5u64 {
        esc_evs.push(cal_event(
            i,
            EVENT_REVIEW_FAST_TRACK_APPROVED,
            &format!("ft-{i}"),
            json!({ "task_id": format!("ft-{i}"), "receipt": { "scope": "ui" } }),
            now - 1000,
        ));
    }
    esc_evs.push(cal_event(
        6,
        EVENT_REVIEW_FAST_TRACK_INVALIDATED,
        "ft-1",
        json!({ "task_id": "ft-1", "scope": "ui" }),
        now - 500,
    ));
    for i in 1..=5u64 {
        esc_evs.push(cal_event(
            10 + i,
            "task.approved",
            &format!("h-{i}"),
            json!({ "task_id": format!("h-{i}") }),
            now - 1000,
        ));
    }
    let r_esc = measure_review_calibration(&esc_evs, base.calibration.window_ms, now);
    assert_eq!(r_esc.fast_track_escapes, 1);
    assert_eq!(r_esc.per_scope["ui"].fast_track_tasks, 5);
    assert_eq!(r_esc.per_scope["ui"].fast_track_escapes, 1);
    let c_esc = calibrate_fast_track_config(&base, r_esc);
    assert!(!c_esc.widened);

    // 4. Clean track record (10 fast-track w/ 0 escapes, 10 human w/ 1 rollback escape, plus stale
    //    expired event outside window_ms ignored) -> widens to 250 / 1000 lines!
    let mut clean_evs = vec![cal_event(
        1,
        "review.changes_requested",
        "stale-old",
        json!({ "task_id": "stale-old" }),
        now - 200_000_000,
    )];
    for i in 1..=10u64 {
        clean_evs.push(cal_event(
            i + 1,
            EVENT_REVIEW_FAST_TRACK_APPROVED,
            &format!("ft-{i}"),
            json!({ "task_id": format!("ft-{i}"), "receipt": { "scope": "ui" } }),
            now - 1000,
        ));
    }
    for i in 1..=10u64 {
        clean_evs.push(cal_event(
            20 + i,
            "task.approved",
            &format!("h-{i}"),
            json!({ "task_id": format!("h-{i}") }),
            now - 1000,
        ));
    }
    clean_evs.push(cal_event(
        35,
        "trace.flywheel_promote_train",
        "batch-1",
        json!({ "outcome": "rollback", "culprit_task_id": "h-1" }),
        now - 500,
    ));
    let r_clean = measure_review_calibration(&clean_evs, base.calibration.window_ms, now);
    assert_eq!(r_clean.r1_total_tasks, 10);
    assert_eq!(r_clean.fast_track_tasks, 10);
    assert_eq!(r_clean.fast_track_escapes, 0);
    assert_eq!(r_clean.human_escapes, 1);
    let c_clean = calibrate_fast_track_config(&base, r_clean);
    assert!(c_clean.widened, "expected widening, got {:?}", c_clean);
    assert_eq!(c_clean.effective.max_non_test_lines, 250);
    assert_eq!(c_clean.effective.max_total_lines, 1000);

    // Widened config accepts 180-line UI edit, STILL rejects protected paths!
    let ui_180 = report("200", HASH_A, vec![file_stat("clients/web/components/badge.css", 180, 0)]);
    assert!(matches!(
        evaluate_fast_track(&c_clean.effective, "200", &ui_180, 1),
        FastTrackDecision::Eligible(_)
    ));
    for protected in ["AGENTS.md", "skills/a/SKILL.md", "specs/a.md", "clients/web/core/x.ts", "clients/web/tests/invariants.test.ts", "packages/swarm/src/lib.rs"] {
        let prot_rep = report("201", HASH_A, vec![file_stat(protected, 3, 0)]);
        assert!(
            matches!(
                evaluate_fast_track(&c_clean.effective, "201", &prot_rep, 1),
                FastTrackDecision::Ineligible(_)
            ),
            "widened fast_track must STILL deny protected path '{protected}'"
        );
    }
}

#[test]
fn calibration_excludes_fast_tracked_approvals_from_r1_pass_rate() {
    let now = 1_800_000_000_000i64;
    let mut base = enabled_cfg();
    base.calibration = FastTrackCalibrationConfig {
        enabled: true,
        min_samples: 10,
        window_ms: 86_400_000,
        min_r1_pass_rate_pct: 90,
        max_escape_rate_pct: 10,
        widened_max_non_test_lines: 250,
        widened_max_total_lines: 1000,
    };

    // 10 fast-tracked approvals + 1 R1-rejected human task -> R1 pass rate MUST be 0/1 = 0%
    // (fast-tracked approvals must not self-inflate r1_passed_tasks or min_samples).
    let mut evs = Vec::new();
    for i in 1..=5u64 {
        evs.push(cal_event(
            i,
            EVENT_REVIEW_FAST_TRACK_APPROVED,
            &format!("ft-{i}"),
            json!({ "task_id": format!("ft-{i}"), "receipt": { "scope": "ui" } }),
            now - 1000,
        ));
    }
    for i in 6..=10u64 {
        evs.push(cal_event(
            i,
            EVENT_TASK_APPROVED,
            &format!("ft-{i}"),
            json!({ "task_id": format!("ft-{i}"), "fast_track": true }),
            now - 1000,
        ));
    }
    evs.push(cal_event(
        11,
        "review.changes_requested",
        "human-1",
        json!({ "task_id": "human-1" }),
        now - 500,
    ));

    let rep = measure_review_calibration(&evs, base.calibration.window_ms, now);
    assert_eq!(rep.fast_track_tasks, 10);
    assert_eq!(rep.r1_passed_tasks, 0);
    assert_eq!(rep.r1_rejected_tasks, 1);
    assert_eq!(rep.r1_total_tasks, 1);
    assert_eq!(rep.r1_pass_rate, 0.0);

    let cal = calibrate_fast_track_config(&base, rep);
    assert!(!cal.widened, "fast-track approvals alone must never unlock widening: {cal:?}");
    assert_eq!(cal.effective.max_non_test_lines, 100);
}

#[test]
fn calibration_from_store_pages_past_5000_events_to_reflect_late_escapes_and_clean_cohorts() {
    let store = in_memory_store();
    let human = Caller::human_owner();
    let now = impromptu_store::epoch_now_ms();
    let window_ms = 86_400_000;

    // Emit >5,000 noise events first so seq > 5000 is past a single LIMIT 5000 scan from seq 0.
    for batch in 0..51 {
        let ops: Vec<CommitOp> = (0..100)
            .map(|j| CommitOp::EmitEvent {
                kind: "trace.noise".into(),
                target: format!("n-{batch}-{j}"),
                actor: "human:owner".into(),
                payload: json!({ "idx": batch * 100 + j }),
            })
            .collect();
        store.commit_as(&human, &[], &ops).unwrap();
    }
    assert!(store.head_seq().unwrap() > 5050);

    // Seed 10 clean R1 human approvals + 5 fast-track approvals at seq > 5100.
    let mut seed_ops = Vec::new();
    for i in 1..=10 {
        seed_ops.push(CommitOp::EmitEvent {
            kind: EVENT_TASK_APPROVED.into(),
            target: format!("late-h-{i}"),
            actor: "human:owner".into(),
            payload: json!({ "task_id": format!("late-h-{i}") }),
        });
    }
    for i in 1..=5 {
        seed_ops.push(CommitOp::EmitEvent {
            kind: EVENT_REVIEW_FAST_TRACK_APPROVED.into(),
            target: format!("late-ft-{i}"),
            actor: "human:owner".into(),
            payload: json!({ "task_id": format!("late-ft-{i}"), "receipt": { "scope": "ui" } }),
        });
    }
    store.commit_as(&human, &[], &seed_ops).unwrap();

    let mut base = enabled_cfg();
    base.calibration = FastTrackCalibrationConfig {
        enabled: true,
        min_samples: 10,
        window_ms,
        min_r1_pass_rate_pct: 90,
        max_escape_rate_pct: 5,
        widened_max_non_test_lines: 250,
        widened_max_total_lines: 1000,
    };

    let rep_clean = measure_review_calibration_from_store(&store, window_ms, now + 1000).unwrap();
    assert_eq!(rep_clean.r1_passed_tasks, 10);
    assert_eq!(rep_clean.fast_track_tasks, 5);
    let cal_clean = calibrate_fast_track_config(&base, rep_clean);
    assert!(cal_clean.widened, "backward paging must see clean R1 cohort past seq 5000");

    // Now emit a late fast-track invalidation past seq 5100 -> must revoke widening immediately!
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_REVIEW_FAST_TRACK_INVALIDATED.into(),
                target: "late-ft-1".into(),
                actor: "human:owner".into(),
                payload: json!({ "task_id": "late-ft-1", "scope": "ui" }),
            }],
        )
        .unwrap();
    let rep_esc = measure_review_calibration_from_store(&store, window_ms, now + 2000).unwrap();
    assert_eq!(rep_esc.fast_track_escapes, 1);
    let cal_esc = calibrate_fast_track_config(&base, rep_esc);
    assert!(!cal_esc.widened, "late escape past seq 5000 must revoke widening");
}

#[tokio::test]
async fn dispatcher_applies_empirical_calibration_from_store_and_preserves_protected_exclusions() {
    let root = tempfile::tempdir().unwrap();
    let fast_track_toml = r#"
[swarm.review_fast_track]
enabled = true
max_non_test_lines = 100
max_total_lines = 500
timeout_secs = 5

[swarm.review_fast_track.calibration]
enabled = true
min_samples = 10
window_ms = 86400000
min_r1_pass_rate_pct = 90
max_escape_rate_pct = 5
widened_max_non_test_lines = 250
widened_max_total_lines = 1000
"#;
    let provider = Arc::new(MapDiffProvider::default());
    provider.set("501", Ok(report("501", HASH_A, vec![file_stat("clients/web/components/panel.css", 160, 0)])));
    provider.set("502", Ok(report("502", HASH_B, vec![file_stat("AGENTS.md", 2, 0)])));
    let (store, _spawn, _bridge, _remote, dispatcher, _ctx) = setup_harness(
        &root,
        fast_track_toml,
        Some(provider.clone() as Arc<dyn DiffStatProvider>),
        false,
    );

    let human = Caller::human_owner();
    let now = impromptu_store::epoch_now_ms();

    // Seed 10 recent R1-clean human-reviewed approvals (NOT fast-tracked) in Store events so both
    // TaskDispatcher and ReviewGate calibrate widening from Store history.
    let mut seed_ops = Vec::new();
    for i in 1..=10 {
        seed_ops.push(CommitOp::EmitEvent {
            kind: EVENT_TASK_APPROVED.into(),
            target: format!("seed-{i}"),
            actor: "human:owner".into(),
            payload: json!({ "task_id": format!("seed-{i}") }),
        });
    }
    store.commit_as(&human, &[], &seed_ops).unwrap();

    // Put two in_review tasks: one 160-line UI CSS change (widened-eligible -> ReviewGate must
    // accept under calibrated limits!), one 2-line AGENTS.md change (protected -> must stay in_review).
    for (tid, cl) in [("t-ui-160", "501"), ("t-agents", "502")] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec!["task".into(), "status:in_review".into(), "channel:imp::flywheel".into()],
                    body: json!({
                        "title": format!("Task {tid}"),
                        "status": "in_review",
                        "pending_cl": cl,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let rep = dispatcher.run_once_at(now + 1000).await.unwrap();
    assert_eq!(rep.fast_tracked, vec!["t-ui-160".to_string()]);
    assert_eq!(status_of(&store.node_get("t-ui-160").unwrap().unwrap().tags, &json!({})).as_deref(), Some("approved"));
    assert_eq!(status_of(&store.node_get("t-agents").unwrap().unwrap().tags, &json!({})).as_deref(), Some("in_review"));
}

#[test]
fn review_gate_on_before_fast_track_receipt_is_zero_subprocess_pure_o1_and_fail_closed() {
    use impromptu_swarm::{
        commit_fast_track_state_receipt, fast_track_receipt_state_id, FastTrackStateReceipt,
        ReviewGate,
    };

    // 1. Default `ReviewGate` fails closed (`default_required_approvals == 1`).
    assert_eq!(ReviewGate::default().default_required_approvals, 1);

    // 2. Configure custom `dispatcher_principal = "agent:supervisor"` and a poison `diff_cmd` in
    //    `swarm.toml`: verifies only the configured supervisor principal can commit/authorize
    //    `FastTrackStateReceipt` nodes and `ReviewGate::on_before` spawns zero subprocesses across
    //    both fast-track entry and retained `approved -> done` transitions.
    let tmp = tempfile::tempdir().unwrap();
    let poison_marker = tmp.path().join("review_gate_spawned_subprocess");
    let cfg_path = tmp.path().join("swarm.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[plugins.review_gate]
enabled = true
default_required_approvals = 1
mode = "none"

[swarm.task_dispatch]
dispatcher_principal = "agent:supervisor"

[swarm.review_fast_track]
enabled = true
max_non_test_lines = 40
diff_cmd = ["sh", "-c", "touch '{}' && exit 99"]
"#,
            poison_marker.display()
        ),
    )
    .unwrap();

    let store = in_memory_store();
    let mut swarm = Swarm::default();
    swarm.review_gate = swarm.review_gate.with_config_path(Some(cfg_path)).unwrap();
    store.install_hook_plugin(&swarm).unwrap();

    let sup = Caller::new("agent:supervisor");
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker-ft");
    let cur = store
        .node_put(
            &sup,
            NodePutReq {
                id: Some("t-o1".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({
                    "title": "Polish icon",
                    "status": "in_review",
                    "pending_cl": "cl/77001",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_kind(&worker, "agent:worker-ft", &Handle::Node("t-o1".into()), "working_on")
        .unwrap();

    let clean_rep = report("77001", HASH_A, vec![file_stat("clients/web/a.css", 6, 0)]);
    let mut cfg = enabled_cfg();
    let over_ceiling_cfg = cfg.clone();
    cfg.max_non_test_lines = 40;
    let receipt = match evaluate_fast_track(&cfg, "77001", &clean_rep, 1_700_000_000_000) {
        FastTrackDecision::Eligible(r) => r,
        FastTrackDecision::Ineligible(e) => panic!("{e}"),
    };
    // Ceiling guard: receipt claiming `max_non_test_lines = 100` (> configured 40) is vetoed.
    let over_ceiling_sr = FastTrackStateReceipt::build(
        "t-o1",
        cur.version,
        &over_ceiling_cfg,
        "agent:supervisor",
        receipt.clone(),
    )
    .unwrap();
    assert!(commit_fast_track_state_receipt(&store, &sup, &over_ceiling_sr).is_err());
    let valid_sr =
        FastTrackStateReceipt::build("t-o1", cur.version, &cfg, "agent:supervisor", receipt.clone())
            .unwrap();

    // 2a. Non-supervisor (`agent:lead`, `agent:worker-ft`) cannot write supervisor receipt state.
    for bad in [&lead, &worker] {
        let mut spoof = valid_sr.clone();
        spoof.verified_by = bad.principal.clone();
        assert!(commit_fast_track_state_receipt(&store, bad, &spoof).is_err());
    }

    // 2b. `within_limits == false` or `code_or_build_files > 0` in state receipt is rejected.
    let sid = fast_track_receipt_state_id("agent:supervisor", "t-o1").unwrap();
    let mut bad_limits = json!(valid_sr);
    bad_limits["within_limits"] = json!(false);
    assert!(store
        .node_put(
            &sup,
            NodePutReq {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                body: bad_limits,
                expected_version: None,
            },
        )
        .is_err());

    // 2c. Commit legitimate supervisor receipt, then bump task version (`pending_cl` edit) ->
    //     stale `task_version` / mismatched `revision` fails closed!
    commit_fast_track_state_receipt(&store, &sup, &valid_sr).unwrap();
    let bumped = store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("t-o1".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({
                    "title": "Polish icon v2",
                    "status": "in_review",
                    "pending_cl": "cl/77001",
                }),
                expected_version: Some(cur.version),
            },
        )
        .unwrap();
    let stale_err = store
        .node_put(
            &sup,
            NodePutReq {
                id: Some("t-o1".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Polish icon v2",
                    "status": "approved",
                    "pending_cl": "cl/77001",
                    BODY_FAST_TRACK_APPROVAL: receipt,
                }),
                expected_version: Some(bumped.version),
            },
        )
        .unwrap_err();
    assert!(stale_err.contains("task_version"), "expected stale version veto, got: {stale_err}");

    // 2d. Fresh receipt matching `bumped.version` approves cleanly in O(1); deleting the receipt
    //     before `approved -> done` fails closed (`verify_fast_track_retained`), and restoring it
    //     allows `approved -> done` with `submitted_cl` matching `revision`.
    let fresh_sr = FastTrackStateReceipt::build(
        "t-o1",
        bumped.version,
        &cfg,
        "agent:supervisor",
        receipt.clone(),
    )
    .unwrap();
    commit_fast_track_state_receipt(&store, &sup, &fresh_sr).unwrap();
    let approved = store
        .node_put(
            &sup,
            NodePutReq {
                id: Some("t-o1".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Polish icon v2",
                    "status": "approved",
                    "pending_cl": "cl/77001",
                    BODY_FAST_TRACK_APPROVAL: receipt,
                }),
                expected_version: Some(bumped.version),
            },
        )
        .unwrap();
    assert!(approved.has_tag("status:approved"));

    // Once approved, deleting or overwriting the supervisor FastTrackReceipt is vetoed, and any
    // tampered receipt or mismatched `submitted_cl` on `approved -> done` is rejected in pure O(1).
    assert!(store.node_delete(&sup, &sid, None).is_err());
    let other_rep = report("77002", HASH_B, vec![file_stat("clients/web/a.css", 2, 0)]);
    let other_receipt = match evaluate_fast_track(&cfg, "77002", &other_rep, 1_700_000_001_000) {
        FastTrackDecision::Eligible(r) => r,
        FastTrackDecision::Ineligible(e) => panic!("{e}"),
    };
    let rotated_sr = FastTrackStateReceipt::build(
        "t-o1",
        approved.version,
        &cfg,
        "agent:supervisor",
        other_receipt.clone(),
    )
    .unwrap();
    assert!(commit_fast_track_state_receipt(&store, &sup, &rotated_sr).is_err());
    let tampered_done = store
        .node_put(
            &sup,
            NodePutReq {
                id: Some("t-o1".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Polish icon v2",
                    "status": "done",
                    "pending_cl": "cl/77001",
                    "submitted_cl": 77002,
                    BODY_FAST_TRACK_APPROVAL: other_receipt,
                }),
                expected_version: Some(approved.version),
            },
        )
        .unwrap_err();
    assert!(
        tampered_done.contains("fast_track_approval") || tampered_done.contains("modified"),
        "expected post-approval tamper veto, got: {tampered_done}"
    );

    let done_body = json!({
        "title": "Polish icon v2",
        "status": "done",
        "pending_cl": "cl/77001",
        "submitted_cl": 77001,
        BODY_FAST_TRACK_APPROVAL: receipt,
    });
    let done = store
        .node_put(
            &sup,
            NodePutReq {
                id: Some("t-o1".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: done_body,
                expected_version: Some(approved.version),
            },
        )
        .unwrap();
    assert!(done.has_tag("status:done"));
    assert!(
        !poison_marker.exists(),
        "ReviewGate::on_before must never invoke configured review_fast_track.diff_cmd subprocess"
    );
}
