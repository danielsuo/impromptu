use ed25519_dalek::SigningKey;
use impromptu_mobile::ffi::{
    imp_mobile_demo_reset, imp_mobile_demo_start, imp_mobile_demo_status, imp_mobile_demo_stop,
    imp_mobile_string_free,
};
use impromptu_mobile::{
    derive_ed25519_public_key_hex, is_allowed_ui_bundle_path, seed_demo_store,
    sign_ui_bundle_manifest, verify_manifest_signature, verify_seeded_demo_store,
    verify_ui_bundle_dir, DemoSeedCounts, DemoStoreAction, DemoStoreManager, EmbeddedDemoConfig,
    EmbeddedDemoServer, UiBundleCache, UiBundleFileEntry, UiBundleManifest, UiBundlePluginEntry,
    UiBundleSource, UI_BUNDLE_MANIFEST_FILE, UI_BUNDLE_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fs;
use std::path::Path;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn make_bundle_payload(
    ui_version: &str,
    min_app_version: &str,
    theme_marker: &str,
    signing_seed_hex: Option<&str>,
) -> (UiBundleManifest, String, BTreeMap<String, Vec<u8>>) {
    let plugin_hash16 = sha256_hex(format!("tasks:{ui_version}").as_bytes())[..16].to_string();
    let theme_bytes = format!(":root {{ --imp-demo-marker: \"{theme_marker}\"; }}\n").into_bytes();
    let theme_sha = sha256_hex(&theme_bytes);
    let theme_sha16 = theme_sha[..16].to_string();
    let canonical_record = format!(
        "ui/theme.css\0{theme_sha}\0{theme_sha16}\0{}\0{}\0text/css; charset=utf-8\n",
        theme_bytes.len(),
        theme_bytes.len()
    );
    let hash16 = sha256_hex(canonical_record.as_bytes())[..16].to_string();
    let asset_manifest = json!({
        "schema_version": 1,
        "asset_manifest_hash": hash16,
        "ui_version": hash16,
        "theme_bootstrap": "",
        "assets": {
            "ui/theme.css": {
                "bytes": theme_bytes.len(),
                "gzip_bytes": theme_bytes.len(),
                "mime": "text/css; charset=utf-8",
                "sha16": theme_sha16,
                "sha256": theme_sha,
            }
        }
    });
    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    raw_files.insert(
        "ui/dist/asset_manifest.json".into(),
        serde_json::to_vec_pretty(&asset_manifest).expect("asset_manifest json"),
    );
    raw_files.insert("ui/dist/theme.css".into(), theme_bytes);
    raw_files.insert(
        "ui/dist/index.html".into(),
        format!("<!doctype html><html><head><title>Impromptu {ui_version}</title></head><body></body></html>\n")
            .into_bytes(),
    );
    raw_files.insert(
        "plugins/tasks/ui/dist/index.js".into(),
        format!("export const UI_VER = \"{ui_version}\";\n").into_bytes(),
    );

    let files = raw_files
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                UiBundleFileEntry {
                    bytes: v.len() as u64,
                    sha256: sha256_hex(v),
                },
            )
        })
        .collect();
    let mut plugins = BTreeMap::new();
    plugins.insert(
        "tasks".into(),
        UiBundlePluginEntry {
            files: 1,
            hash: plugin_hash16,
        },
    );
    let mut manifest = UiBundleManifest {
        asset_manifest_hash: hash16,
        files,
        key_id: None,
        min_app_version: min_app_version.into(),
        plugins,
        schema_version: UI_BUNDLE_SCHEMA_VERSION,
        signature: None,
        ui_version: ui_version.into(),
    };
    if let Some(seed_hex) = signing_seed_hex {
        sign_ui_bundle_manifest(&mut manifest, seed_hex, Some("release-2026".into()))
            .expect("sign manifest");
    }
    let manifest_json = serde_json::to_string_pretty(&manifest).expect("manifest json");
    (manifest, manifest_json, raw_files)
}

fn write_bundle_to_disk(dir: &Path, manifest_json: &str, files: &BTreeMap<String, Vec<u8>>) {
    fs::create_dir_all(dir).expect("mkdir bundle");
    for (rel, data) in files {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir parent");
        fs::write(&p, data).expect("write file");
    }
    fs::write(dir.join(UI_BUNDLE_MANIFEST_FILE), manifest_json).expect("write manifest");
}

#[test]
fn seeded_sudoku_demo_store_is_compact_valid_and_deterministic() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_a = tmp.path().join("a/demo.sqlite");
    let manifest_a_path = tmp.path().join("a/demo-manifest.json");
    let db_b = tmp.path().join("b/demo.sqlite");

    let m_a = seed_demo_store(
        &db_a,
        Some(&manifest_a_path),
        "0.0.1",
        "0.0.1-abcdef0123456789",
    )
    .expect("seed a");
    let m_b = seed_demo_store(&db_b, None, "0.0.1", "0.0.1-abcdef0123456789").expect("seed b");

    let expected = DemoSeedCounts {
        channels: 1,
        threads: 2,
        messages: 6,
        tasks: 5,
        actors: 3,
        knowledge_docs: 1,
        diff_snapshots: 1,
        flywheel_snapshots: 1,
        views: 1,
    };
    assert_eq!(m_a.workspace, "sudoku");
    assert_eq!(m_a.counts, expected);
    assert_eq!(m_b.counts, expected);
    assert!(
        m_a.sqlite_bytes < 2 * 1024 * 1024,
        "expected compact Sudoku demo.sqlite < 2 MiB, got {} bytes",
        m_a.sqlite_bytes
    );
    assert!(!tmp.path().join("a/demo.sqlite-wal").exists());
    assert!(!tmp.path().join("a/demo.sqlite-shm").exists());
    assert!(manifest_a_path.is_file());
    assert_eq!(verify_seeded_demo_store(&db_a).expect("verify a"), expected);
}

#[test]
fn writable_copy_auto_updates_on_version_bump_and_resets_without_touching_bundle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bundled = tmp.path().join("bundle/demo.sqlite");
    let support = tmp.path().join("app_support");
    let m = seed_demo_store(&bundled, None, "0.0.1", "0.0.1-1111111111111111").expect("seed");
    let bundled_before = fs::read(&bundled).expect("read bundled");

    let mgr_v1 = DemoStoreManager::new(&bundled, &support, "0.0.1").expect("mgr v1");
    let p1 = mgr_v1.ensure_writable_copy().expect("initial copy");
    assert_eq!(p1.action, DemoStoreAction::CopiedInitial);
    assert_eq!(p1.bundled_sha256, m.sqlite_sha256);

    // Mutate writable store and confirm subsequent v1 launches preserve user edits.
    fs::write(support.join("demo/store.db-wal"), b"synthetic-wal").expect("fake wal");
    let p2 = mgr_v1.ensure_writable_copy().expect("reuse copy");
    assert_eq!(p2.action, DemoStoreAction::ReusedExisting);
    assert!(support.join("demo/store.db-wal").exists());

    // App version bump auto-refreshes writable copy and wipes stale WAL sidecars.
    let mgr_v2 = DemoStoreManager::new(&bundled, &support, "0.0.2").expect("mgr v2");
    let p3 = mgr_v2.ensure_writable_copy().expect("updated copy");
    assert_eq!(p3.action, DemoStoreAction::CopiedUpdated);
    assert!(!support.join("demo/store.db-wal").exists());

    // Explicit Reset Demo wipes mutations and never modifies bundled demo.sqlite.
    let p4 = mgr_v2.reset_from_bundle().expect("reset");
    assert_eq!(p4.action, DemoStoreAction::ResetFromBundle);
    assert_eq!(
        fs::read(&bundled).expect("read bundled after"),
        bundled_before
    );
}

#[tokio::test]
async fn embedded_demo_server_serves_real_ui_persists_mutations_and_resets_cleanly() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bundled = tmp.path().join("bundle/demo.sqlite");
    let support = tmp.path().join("app_support");
    seed_demo_store(&bundled, None, "0.0.1", "0.0.1-2222222222222222").expect("seed");
    let bundled_sha_before = sha256_hex(&fs::read(&bundled).expect("bundled bytes"));

    let mut srv = EmbeddedDemoServer::start(EmbeddedDemoConfig {
        bundled_db_path: bundled.clone(),
        app_support_dir: support.clone(),
        app_version: "0.0.1".into(),
        ui_assets_root: None,
        port: 0,
        auth_token: None,
    })
    .await
    .expect("start embedded demo server");

    let s = srv.session();
    assert!(s.base_url.starts_with("http://127.0.0.1:"));
    assert_eq!(s.cookie_name, "imp_ui_auth");
    assert_eq!(s.auth_token.len(), 64);
    assert_eq!(s.store_action, DemoStoreAction::CopiedInitial);

    let client = reqwest::Client::new();
    let cookie = format!("{}={}", s.cookie_name, s.auth_token);

    // Unauthenticated API access fails closed with 401.
    let unauth = client
        .get(format!("{}/api/tasks", s.base_url))
        .send()
        .await
        .expect("unauth get");
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Real full Impromptu index HTML loads with authenticated session cookie.
    let html = client
        .get(format!("{}/", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get root");
    assert_eq!(html.status(), reqwest::StatusCode::OK);
    let html_body = html.text().await.expect("html text");
    assert!(
        html_body.contains("Impromptu"),
        "expected real Impromptu HTML shell"
    );

    // Seeded Sudoku tasks (3 active + 2 done = 5 total), conversation, and onboarding.
    let open_resp: Value = client
        .get(format!("{}/api/tasks", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get open tasks")
        .error_for_status()
        .expect("open tasks 200")
        .json()
        .await
        .expect("open tasks json");
    assert_eq!(open_resp["tasks"].as_array().expect("open arr").len(), 3);

    let done_resp: Value = client
        .get(format!("{}/api/tasks?status=done", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get done tasks")
        .error_for_status()
        .expect("done tasks 200")
        .json()
        .await
        .expect("done tasks json");
    let done_arr = done_resp["tasks"].as_array().expect("done array");
    assert_eq!(done_arr.len(), 2);
    assert!(done_arr.iter().any(|t| t["title"]
        .as_str()
        .unwrap_or("")
        .contains("puzzle generator")));

    let channels_resp: Value = client
        .get(format!("{}/api/channels", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get channels")
        .error_for_status()
        .expect("channels 200")
        .json()
        .await
        .expect("channels json");
    assert!(
        channels_resp.to_string().contains("sudoku"),
        "expected #sudoku channel: {channels_resp}"
    );

    let feed_resp: Value = client
        .get(format!("{}/api/feed?channel=sudoku", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get feed")
        .error_for_status()
        .expect("feed 200")
        .json()
        .await
        .expect("feed json");
    let feed_str = feed_resp.to_string();
    assert!(
        feed_str.contains("Sudoku"),
        "expected Sudoku feed: {feed_str}"
    );

    // Every first-party UI plugin (Chat, Tasks, Views, Diff, Agents, Flywheel,
    // Quota/Models, Settings, Drafts, Runtimes) is enabled and serves clean 200 OK
    // data against the seeded Sudoku Store with zero auto-docked `ui_construction` clutter.
    let mvp_plugins: Value = client
        .get(format!("{}/api/mvp/plugins", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get mvp plugins")
        .error_for_status()
        .expect("mvp plugins 200")
        .json()
        .await
        .expect("mvp plugins json");
    assert_eq!(mvp_plugins["viewer"]["user_name"], json!("alex"));
    assert_eq!(mvp_plugins["viewer"]["principal"], json!("human:alex"));
    let enabled_ids: Vec<&str> = mvp_plugins["enabled"]
        .as_array()
        .expect("enabled plugins array")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    for expected in [
        "agents",
        "diff",
        "flywheel",
        "models",
        "swarm",
        "tasks",
        "views",
        "workbench",
    ] {
        assert!(
            enabled_ids.contains(&expected),
            "expected plugin '{expected}' enabled in demo, got {enabled_ids:?}"
        );
    }

    // Agents: @solver is online/working on task-4, @reviewer is online/idle (zero stale/offline).
    let agents_resp: Value = client
        .get(format!("{}/api/agents", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get agents")
        .error_for_status()
        .expect("agents 200")
        .json()
        .await
        .expect("agents json");
    let agents_arr = agents_resp["agents"].as_array().expect("agents array");
    assert_eq!(agents_arr.len(), 2);
    assert!(agents_arr
        .iter()
        .all(|a| a["online"] == json!(true) && a["stale"] == json!(false)));
    assert!(agents_arr.iter().any(|a| {
        a["id"] == json!("solver")
            && a["live_status"] == json!("working")
            && a["working_on"] == json!("task-4")
    }));

    // Views: 11 builtins + 1 seeded `sudoku-progress` class, 1 dashboard instance, clean 200 render.
    let views_classes: Value = client
        .get(format!("{}/api/views/classes", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get view classes")
        .error_for_status()
        .expect("view classes 200")
        .json()
        .await
        .expect("view classes json");
    let class_arr = views_classes["classes"].as_array().expect("classes array");
    assert!(
        class_arr
            .iter()
            .any(|c| c["class"]["slug"] == json!("sudoku-progress")),
        "expected sudoku-progress view class"
    );
    let views_instances: Value = client
        .get(format!("{}/api/views/instances", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get view instances")
        .error_for_status()
        .expect("view instances 200")
        .json()
        .await
        .expect("view instances json");
    let inst_arr = views_instances["instances"]
        .as_array()
        .expect("instances array");
    let grid_inst = inst_arr
        .iter()
        .find(|i| i["instance"]["surface"] == json!("grid"))
        .expect("seeded grid dashboard instance");
    let inst_id = grid_inst["instance"]["id"]
        .as_str()
        .expect("grid instance id");
    let rendered_view: Value = client
        .get(format!(
            "{}/api/views/render?instance_id={inst_id}",
            s.base_url
        ))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("render sudoku-progress")
        .error_for_status()
        .expect("render sudoku-progress 200")
        .json()
        .await
        .expect("render json");
    assert_eq!(rendered_view["paradigm"], json!("imp.view@1"));
    assert_eq!(rendered_view["tainted"], json!(false));
    assert_eq!(rendered_view["ui_document"]["id"], json!("sudoku-progress"));

    // Diff: seeded 2-file Sudoku patch (`src/hint.rs` + `src/solver.rs`) with live review state.
    let diff_catalog: Value = client
        .get(format!("{}/api/diff/changes", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get diff catalog")
        .error_for_status()
        .expect("diff catalog 200")
        .json()
        .await
        .expect("diff catalog json");
    assert!(
        diff_catalog.to_string().contains("next_hint()"),
        "expected seeded Sudoku diff change: {diff_catalog}"
    );

    // Flywheel: single active passing `coordination_axioms` suite (`Workspace Checks`) + live
    // in-process run without child spawning and with identical metric IDs pre/post-run.
    let fw_health: Value = client
        .get(format!("{}/api/flywheel/health", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get flywheel health")
        .error_for_status()
        .expect("flywheel health 200")
        .json()
        .await
        .expect("flywheel health json");
    let fw_suites = fw_health
        .get("suites")
        .and_then(Value::as_array)
        .or_else(|| fw_health.as_array())
        .expect("flywheel suites array");
    let suite_before = fw_suites
        .iter()
        .find(|it| it.get("suite_id").and_then(Value::as_str) == Some("coordination-axioms"))
        .unwrap_or_else(|| panic!("expected coordination-axioms suite: {fw_health}"));
    assert_eq!(
        suite_before.get("enabled").and_then(Value::as_bool),
        Some(true),
        "demo health suite must be enabled: {suite_before}"
    );
    assert_eq!(
        suite_before.get("configured").and_then(Value::as_bool),
        Some(true),
        "demo health suite must be configured: {suite_before}"
    );
    assert_eq!(
        suite_before.get("last_status").and_then(Value::as_str),
        Some("pass")
    );
    let before_metric_ids: Vec<String> = suite_before["metrics"]
        .as_array()
        .expect("seeded metrics array")
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert!(!before_metric_ids.is_empty());

    let fw_run: Value = client
        .post(format!("{}/api/flywheel/health/run", s.base_url))
        .header("Cookie", &cookie)
        .header("Origin", &s.base_url)
        .json(&json!({ "suite_id": "coordination-axioms" }))
        .send()
        .await
        .expect("run flywheel suite")
        .error_for_status()
        .expect("in-process coordination-axioms run must return 200")
        .json()
        .await
        .expect("flywheel run json");
    assert_eq!(
        fw_run.get("suites_run").and_then(Value::as_u64),
        Some(1),
        "expected suites_run == 1: {fw_run}"
    );
    let fw_after: Value = client
        .get(format!("{}/api/flywheel/health", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("re-get flywheel health")
        .error_for_status()
        .expect("flywheel health after run 200")
        .json()
        .await
        .expect("flywheel health after run json");
    let suite_after = fw_after["suites"]
        .as_array()
        .expect("post-run suites")
        .iter()
        .find(|it| it.get("suite_id").and_then(Value::as_str) == Some("coordination-axioms"))
        .expect("post-run coordination-axioms");
    assert_eq!(
        suite_after.get("last_status").and_then(Value::as_str),
        Some("pass")
    );
    let after_metric_ids: Vec<String> = suite_after["metrics"]
        .as_array()
        .expect("post-run metrics array")
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(
        before_metric_ids, after_metric_ids,
        "seeded and live-run Workspace Checks metrics must stay domain-identical"
    );

    // Quota/Models: 2 fresh commercial pools + 3 usable models (anthropic + google only).
    let quota_resp: Value = client
        .get(format!("{}/api/quota/summary", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get quota")
        .error_for_status()
        .expect("quota 200")
        .json()
        .await
        .expect("quota json");
    let quota_str = quota_resp.to_string();
    assert!(quota_str.contains("claude-sonnet-4-6") && quota_str.contains("gemini-2.5-pro"));
    assert!(
        !quota_str.contains("openai"),
        "demo quota should stay minimal (2 providers)"
    );

    // Settings: schema + isolated writable config return 200 OK with zero error.
    let settings_schema = client
        .get(format!("{}/api/config/schema", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get config schema");
    assert_eq!(settings_schema.status(), 200);
    let settings_get = client
        .get(format!("{}/api/config", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get isolated demo config");
    assert_eq!(settings_get.status(), 200);

    // Real thread reply mutation persists into writable Application Support/demo/store.db.
    let reply_resp: Value = client
        .post(format!("{}/api/reply", s.base_url))
        .header("Cookie", &cookie)
        .header("Origin", &s.base_url)
        .json(&json!({
            "channel": "sudoku",
            "body": "Add haptic tap feedback when completing a 3x3 box."
        }))
        .send()
        .await
        .expect("post reply")
        .error_for_status()
        .expect("reply 200")
        .json()
        .await
        .expect("reply json");
    assert_eq!(reply_resp["ok"], json!(true));

    let onboard: Value = client
        .get(format!("{}/api/onboarding", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get onboarding")
        .error_for_status()
        .expect("onboarding 200")
        .json()
        .await
        .expect("onboarding json");
    assert_eq!(onboard["dismissed"], json!(true));

    // Real write mutation (same-origin CSRF header, identical to WKWebView): create a 6th Sudoku task.
    let created: Value = client
        .post(format!("{}/api/tasks", s.base_url))
        .header("Cookie", &cookie)
        .header("Origin", &s.base_url)
        .json(&json!({
            "title": "Keyboard arrow navigation for iPad hardware keyboards",
            "channel": "sudoku",
            "priority": 2,
            "tags": ["sudoku", "ipad"]
        }))
        .send()
        .await
        .expect("post task")
        .error_for_status()
        .expect("post task 200")
        .json()
        .await
        .expect("created json");
    assert_eq!(created["ok"], json!(true));

    let after_create: Value = client
        .get(format!("{}/api/tasks", s.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("get tasks after create")
        .json()
        .await
        .expect("json");
    assert_eq!(after_create["tasks"].as_array().expect("arr").len(), 4);

    // One-tap Reset Demo restores the exact 3 active (+ 2 done) Sudoku tasks without mutating bundled demo.sqlite.
    let reset_info = srv.reset().await.expect("reset demo");
    assert_eq!(reset_info.store_action, DemoStoreAction::ResetFromBundle);
    let reset_cookie = format!("{}={}", reset_info.cookie_name, reset_info.auth_token);
    let after_reset: Value = client
        .get(format!("{}/api/tasks", reset_info.base_url))
        .header("Cookie", &reset_cookie)
        .send()
        .await
        .expect("get tasks after reset")
        .json()
        .await
        .expect("json");
    assert_eq!(after_reset["tasks"].as_array().expect("arr").len(), 3);
    assert_eq!(
        sha256_hex(&fs::read(&bundled).expect("bundled bytes")),
        bundled_sha_before
    );

    srv.shutdown().await;
}

#[test]
fn ui_bundle_hot_reload_enforces_guideline_252_signatures_live_swap_and_rollback() {
    // 1. Apple Guideline 2.5.2 & path confinement checks.
    assert!(is_allowed_ui_bundle_path("ui/dist/app.abc123.js"));
    assert!(is_allowed_ui_bundle_path("plugins/tasks/ui/dist/index.js"));
    assert!(is_allowed_ui_bundle_path("plugins/tasks/plugin.toml"));
    for forbidden in [
        "",
        "/ui/dist/app.js",
        "../ui/dist/app.js",
        "ui/../etc/passwd",
        "ui/dist/.hidden.js",
        "ui/dist/module.wasm",
        "ui/dist/libfoo.dylib",
        "ui/dist/libfoo.so",
        "ui/dist/run.sh",
        "ui/dist/app%2ejs",
        "plugins/tasks/bin/impromptu-tasks",
        "plugins/tasks/src/lib.rs",
    ] {
        assert!(
            !is_allowed_ui_bundle_path(forbidden),
            "expected forbidden bundle path '{forbidden}' to be rejected"
        );
    }

    // 2. Ed25519 keypair + atomic stage, fail-closed rejection, live serving, & rollback.
    let seed = [7u8; 32];
    let seed_hex = hex::encode(seed);
    let pub_hex = hex::encode(SigningKey::from_bytes(&seed).verifying_key().to_bytes());
    let wrong_pub_hex = hex::encode(
        SigningKey::from_bytes(&[9u8; 32])
            .verifying_key()
            .to_bytes(),
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let bundled_dir = tmp.path().join("app_bundle/ui-bundle");
    let support_dir = tmp.path().join("app_support");
    let (_, bundled_json, bundled_files) =
        make_bundle_payload("0.0.1-bundled", "0.0.1", "bundled-v1", Some(&seed_hex));
    write_bundle_to_disk(&bundled_dir, &bundled_json, &bundled_files);
    verify_ui_bundle_dir(&bundled_dir, Some("0.0.1"), Some(&pub_hex)).expect("verify bundled");
    assert!(verify_ui_bundle_dir(&bundled_dir, Some("0.0.1"), Some(&wrong_pub_hex)).is_err());

    let mut cache = UiBundleCache::open(&support_dir, &bundled_dir, "0.0.1", Some(pub_hex.clone()))
        .expect("open cache");
    assert_eq!(cache.state().active_source, UiBundleSource::Bundled);
    assert_eq!(cache.state().active_version, "0.0.1-bundled");

    // Unsigned hot-reload bundle rejected fail-closed.
    let (_, unsigned_json, unsigned_files) =
        make_bundle_payload("0.0.1-unsigned", "0.0.1", "unsigned", None);
    assert!(cache
        .stage_and_activate(&unsigned_json, &unsigned_files)
        .is_err());
    assert_eq!(cache.state().active_version, "0.0.1-bundled");

    // min_app_version higher than host app rejected fail-closed.
    let (_, future_json, future_files) =
        make_bundle_payload("0.2.0-future", "0.2.0", "future", Some(&seed_hex));
    assert!(cache
        .stage_and_activate(&future_json, &future_files)
        .is_err());
    assert_eq!(cache.state().active_version, "0.0.1-bundled");

    // Tampered file SHA-256 rejected fail-closed; active symlink remains bundled-v1.
    let (_, good_json, mut tampered_files) =
        make_bundle_payload("0.0.1-hot1", "0.0.1", "hot-v1", Some(&seed_hex));
    tampered_files.insert("ui/dist/theme.css".into(), b"/* tampered */\n".to_vec());
    assert!(cache
        .stage_and_activate(&good_json, &tampered_files)
        .is_err());
    assert_eq!(cache.state().active_version, "0.0.1-bundled");
    assert!(
        fs::read_to_string(cache.current_link().join("ui/dist/theme.css"))
            .expect("theme")
            .contains("bundled-v1")
    );

    // Valid signed hot-reload v1 activates atomically and passes boot-ready confirmation.
    let (_, hot1_json, hot1_files) =
        make_bundle_payload("0.0.1-hot1", "0.0.1", "hot-v1", Some(&seed_hex));
    let act1 = cache
        .stage_and_activate(&hot1_json, &hot1_files)
        .expect("activate hot1");
    assert_eq!(act1.ui_version, "0.0.1-hot1");
    assert!(
        fs::read_to_string(cache.current_link().join("ui/dist/theme.css"))
            .expect("theme")
            .contains("hot-v1")
    );
    cache
        .confirm_boot_ready("0.0.1-hot1")
        .expect("confirm hot1");
    assert!(cache.state().pending_boot_version.is_none());

    // Valid signed hot-reload v2 activates, then crashes before boot-ready handshake:
    // reopening the cache auto-rolls back to last-known-good hot1 and quarantines hot2!
    let (_, hot2_json, hot2_files) =
        make_bundle_payload("0.0.1-hot2", "0.0.1", "hot-v2-broken-boot", Some(&seed_hex));
    cache
        .stage_and_activate(&hot2_json, &hot2_files)
        .expect("activate hot2");
    assert_eq!(
        cache.state().pending_boot_version.as_deref(),
        Some("0.0.1-hot2")
    );
    drop(cache);

    let mut reopened =
        UiBundleCache::open(&support_dir, &bundled_dir, "0.0.1", Some(pub_hex.clone()))
            .expect("reopen after unconfirmed boot");
    assert_eq!(reopened.state().active_source, UiBundleSource::HotReload);
    assert_eq!(reopened.state().active_version, "0.0.1-hot1");
    assert!(reopened.state().quarantined_versions.contains("0.0.1-hot2"));
    assert!(
        fs::read_to_string(reopened.current_link().join("ui/dist/theme.css"))
            .expect("theme")
            .contains("hot-v1")
    );

    // Quarantined version cannot be re-activated; pinning to bundled restores bundled-v1 immediately.
    assert!(reopened
        .stage_and_activate(&hot2_json, &hot2_files)
        .is_err());
    reopened.set_pinned_to_bundled(true).expect("pin bundled");
    assert_eq!(reopened.state().active_source, UiBundleSource::Bundled);
    assert!(
        fs::read_to_string(reopened.current_link().join("ui/dist/theme.css"))
            .expect("theme")
            .contains("bundled-v1")
    );
    reopened.set_pinned_to_bundled(false).expect("unpin");
    reopened.reset_to_bundled().expect("reset bundled");
    assert_eq!(reopened.state().active_source, UiBundleSource::Bundled);
}

#[test]
fn c_ffi_lifecycle_and_live_symlink_hot_swap_work_without_unwinding() {
    let take_json = |ptr: *mut std::ffi::c_char| -> Value {
        assert!(!ptr.is_null());
        // SAFETY: `ptr` is a fresh NUL-terminated JSON string from `imp_mobile_*`.
        let v: Value = unsafe {
            let s = CStr::from_ptr(ptr).to_str().expect("utf8").to_string();
            imp_mobile_string_free(ptr);
            serde_json::from_str(&s).expect("valid ffi json")
        };
        v
    };

    // Null pointer fails closed with ok=false JSON.
    // SAFETY: Null pointer is explicitly handled by `imp_mobile_demo_start` and `imp_mobile_string_free`.
    unsafe {
        imp_mobile_string_free(std::ptr::null_mut());
        let null_res = take_json(imp_mobile_demo_start(std::ptr::null()));
        assert_eq!(null_res["ok"], json!(false));
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let bundled_db = tmp.path().join("bundle/demo.sqlite");
    let bundled_ui = tmp.path().join("bundle/ui-bundle");
    let support = tmp.path().join("app_support");
    seed_demo_store(&bundled_db, None, "0.0.1", "0.0.1-bundled").expect("seed");
    let (b_manifest, b_json, b_files) =
        make_bundle_payload("0.0.1-bundled", "0.0.1", "ffi-bundled", None);
    write_bundle_to_disk(&bundled_ui, &b_json, &b_files);

    let mut cache = UiBundleCache::open(&support, &bundled_ui, "0.0.1", None).expect("open cache");
    let cfg_c = CString::new(
        json!({
            "bundled_db_path": bundled_db,
            "app_support_dir": support,
            "app_version": "0.0.1",
            "ui_assets_root": cache.current_link(),
        })
        .to_string(),
    )
    .expect("cstring");

    // SAFETY: `cfg_c` is a valid NUL-terminated UTF-8 string.
    let started = take_json(unsafe { imp_mobile_demo_start(cfg_c.as_ptr()) });
    assert_eq!(started["ok"], json!(true), "start failed: {started}");
    let hid = started["handle_id"].as_u64().expect("handle_id");
    assert_eq!(started["ui_version"], json!("0.0.1-bundled"));

    // Hot-swap `current` symlink while server is live -> status & HTTP /assets/<hash>/ui/theme.css update immediately!
    let (hot_manifest, hot_json, hot_files) =
        make_bundle_payload("0.0.1-livehot", "0.0.1", "ffi-live-hot", None);
    cache
        .stage_and_activate(&hot_json, &hot_files)
        .expect("stage livehot");
    let status = take_json(imp_mobile_demo_status(hid));
    assert_eq!(status["ui_version"], json!("0.0.1-livehot"));

    let base_url = status["base_url"].as_str().expect("base_url").to_string();
    let cookie = format!(
        "{}={}",
        status["cookie_name"].as_str().expect("cookie"),
        status["auth_token"].as_str().expect("token")
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let css = rt.block_on(async {
        reqwest::Client::new()
            .get(format!(
                "{base_url}/assets/{}/ui/theme.css",
                hot_manifest.asset_manifest_hash
            ))
            .header("Cookie", &cookie)
            .send()
            .await
            .expect("get theme.css")
            .error_for_status()
            .expect("200")
            .text()
            .await
            .expect("text")
    });
    assert!(
        css.contains("ffi-live-hot"),
        "expected hot-swapped CSS, got: {css}"
    );

    // Roll back -> server immediately serves bundled CSS again!
    cache.rollback("simulated boot timeout").expect("rollback");
    let rolled_css = rt.block_on(async {
        reqwest::Client::new()
            .get(format!(
                "{base_url}/assets/{}/ui/theme.css",
                b_manifest.asset_manifest_hash
            ))
            .header("Cookie", &cookie)
            .send()
            .await
            .expect("get theme.css")
            .text()
            .await
            .expect("text")
    });
    assert!(rolled_css.contains("ffi-bundled"));

    let reset = take_json(imp_mobile_demo_reset(hid));
    assert_eq!(reset["ok"], json!(true));
    assert_eq!(reset["store_action"], json!("reset_from_bundle"));

    let stopped = take_json(imp_mobile_demo_stop(hid));
    assert_eq!(stopped["ok"], json!(true));
    assert_eq!(stopped["stopped"], json!(true));
}

#[test]
fn cross_language_ed25519_manifest_vector_matches_ts_and_swift() {
    // Fixed RFC 8032 Ed25519 vector shared verbatim with `mobile/tests/zone_a.test.ts`
    // and `mobile/ios/Tests/ImpromptuIOSCoreTests/ImpromptuIOSCoreTests.swift` (ensuring
    // slash-containing file keys never diverge via `\/` escaping across Rust, TS, and Swift).
    const SEED_HEX: &str = "4242424242424242424242424242424242424242424242424242424242424242";
    const EXPECTED_PUB_HEX: &str =
        "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12";
    const EXPECTED_PAYLOAD: &str = "{\"asset_manifest_hash\":\"68583ca3ff839fd3\",\"files\":{\"plugins/chat/ui/dist/index.js\":{\"bytes\":23,\"sha256\":\"9b3573034490015288e2eb0111e7e3ff390264bf8896725c55d26c8aef6b5c3a\"},\"ui/dist/asset_manifest.json\":{\"bytes\":154,\"sha256\":\"6c6c916eaf8f2ce5db155f1c2da54aeb593e2bc285572948dac1e32038b56cca\"},\"ui/dist/theme.css\":{\"bytes\":21,\"sha256\":\"1db69af2c3c79529d40ae2d700a0fccda6e99b3900d05ed4b9c2ec902cc214e3\"}},\"key_id\":\"release-2026\",\"min_app_version\":\"0.0.1\",\"plugins\":{\"chat\":{\"files\":1,\"hash\":\"0079527c632f9dc1\"}},\"schema_version\":1,\"ui_version\":\"crosslang-v1\"}";
    const EXPECTED_SIG_HEX: &str = "c07bf7c15becd1e509381999abc0145c1de4d3e4718299cc0e85aa96484291fca83d2b1e1b734f24a7c641bfcf943ef224e95aee00257fca2c6986bd78792608";

    let mut files = BTreeMap::new();
    files.insert(
        "plugins/chat/ui/dist/index.js".to_string(),
        UiBundleFileEntry {
            bytes: 23,
            sha256: "9b3573034490015288e2eb0111e7e3ff390264bf8896725c55d26c8aef6b5c3a".into(),
        },
    );
    files.insert(
        "ui/dist/asset_manifest.json".to_string(),
        UiBundleFileEntry {
            bytes: 154,
            sha256: "6c6c916eaf8f2ce5db155f1c2da54aeb593e2bc285572948dac1e32038b56cca".into(),
        },
    );
    files.insert(
        "ui/dist/theme.css".to_string(),
        UiBundleFileEntry {
            bytes: 21,
            sha256: "1db69af2c3c79529d40ae2d700a0fccda6e99b3900d05ed4b9c2ec902cc214e3".into(),
        },
    );
    let mut plugins = BTreeMap::new();
    plugins.insert(
        "chat".to_string(),
        UiBundlePluginEntry {
            files: 1,
            hash: "0079527c632f9dc1".into(),
        },
    );
    let mut manifest = UiBundleManifest {
        schema_version: UI_BUNDLE_SCHEMA_VERSION,
        ui_version: "crosslang-v1".into(),
        min_app_version: "0.0.1".into(),
        asset_manifest_hash: "68583ca3ff839fd3".into(),
        files,
        plugins,
        key_id: None,
        signature: None,
    };

    let seed_bytes = [0x42_u8; 32];
    let sk = SigningKey::from_bytes(&seed_bytes);
    assert_eq!(hex::encode(sk.verifying_key().to_bytes()), EXPECTED_PUB_HEX);

    sign_ui_bundle_manifest(&mut manifest, SEED_HEX, Some("release-2026".into()))
        .expect("sign golden manifest");
    let payload = String::from_utf8(
        manifest
            .canonical_signing_payload()
            .expect("canonical payload"),
    )
    .expect("utf8");
    assert!(!payload.contains("\\/"), "slashes must stay unescaped");
    assert_eq!(payload, EXPECTED_PAYLOAD);
    assert_eq!(manifest.signature.as_deref(), Some(EXPECTED_SIG_HEX));
    verify_manifest_signature(&manifest, EXPECTED_PUB_HEX).expect("verify golden signature");

    // Flipping one hex nibble fails closed.
    let mut tampered = manifest.clone();
    tampered.signature = Some(format!("d{}", &EXPECTED_SIG_HEX[1..]));
    assert!(verify_manifest_signature(&tampered, EXPECTED_PUB_HEX).is_err());
}

#[test]
fn ota_bundle_derive_pubkey_sign_and_verify_dir_roundtrip() {
    let seed_hex = "1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f";
    let other_seed_hex = "2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e";
    let pub_hex = derive_ed25519_public_key_hex(&format!("  {}\n", seed_hex.to_uppercase()))
        .expect("derive pubkey from trimmed/uppercase hex seed");
    assert_eq!(pub_hex.len(), 64);
    assert!(pub_hex
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    let other_pub = derive_ed25519_public_key_hex(other_seed_hex).expect("derive other pubkey");
    assert_ne!(pub_hex, other_pub);

    // Malformed seed errors must never echo the raw secret material.
    let bad_secret = "deadbeef-secret-canary-do-not-echo";
    let err = derive_ed25519_public_key_hex(bad_secret).expect_err("reject bad seed");
    assert!(
        !err.contains(bad_secret),
        "error must not leak seed material: {err}"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let ota_dir = tmp.path().join("site/ui-bundle");
    let (unsigned_manifest, unsigned_json, files) =
        make_bundle_payload("ota-20261224", "0.2.0", "/* ota */", None);
    write_bundle_to_disk(&ota_dir, &unsigned_json, &files);

    // Unsigned directory passes unpinned check at >= min_app_version, fails pinned key check.
    verify_ui_bundle_dir(&ota_dir, Some("0.2.0"), None).expect("unsigned verify at 0.2.0");
    verify_ui_bundle_dir(&ota_dir, Some("0.2.5"), None).expect("unsigned verify on ui-only patch");
    assert!(
        verify_ui_bundle_dir(&ota_dir, Some("0.1.9"), None).is_err(),
        "must reject app older than min_app_version"
    );
    assert!(
        verify_ui_bundle_dir(&ota_dir, Some("0.2.0"), Some(&pub_hex)).is_err(),
        "must reject unsigned manifest when Ed25519 key is pinned"
    );

    // Sign manifest in place (matching publish_ota_bundle.sh -> imp-mobile-demo sign-bundle).
    let mut signed_manifest = unsigned_manifest;
    sign_ui_bundle_manifest(&mut signed_manifest, seed_hex, Some("pages-ota-v1".into()))
        .expect("sign ota manifest");
    fs::write(
        ota_dir.join(UI_BUNDLE_MANIFEST_FILE),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&signed_manifest).expect("serialize signed manifest")
        ),
    )
    .expect("write signed manifest");

    let verified = verify_ui_bundle_dir(&ota_dir, Some("0.2.0"), Some(&pub_hex))
        .expect("signed OTA bundle verifies with pinned pubkey");
    assert_eq!(verified.ui_version, "ota-20261224");
    assert_eq!(verified.min_app_version, "0.2.0");
    assert_eq!(verified.key_id.as_deref(), Some("pages-ota-v1"));

    // Wrong pinned key, disallowed undeclared file, and post-sign byte tamper all fail closed.
    assert!(verify_ui_bundle_dir(&ota_dir, Some("0.2.0"), Some(&other_pub)).is_err());

    let rogue = ota_dir.join("plugins/tasks/ui/dist/payload.wasm");
    fs::write(&rogue, b"\0asm\x01\0\0\0").expect("write rogue wasm");
    assert!(verify_ui_bundle_dir(&ota_dir, Some("0.2.0"), Some(&pub_hex)).is_err());
    fs::remove_file(&rogue).expect("remove rogue wasm");
    verify_ui_bundle_dir(&ota_dir, Some("0.2.0"), Some(&pub_hex))
        .expect("clean again after rogue removal");

    fs::write(
        ota_dir.join("plugins/tasks/ui/dist/index.js"),
        b"export const UI_VER = \"tampered\";\n",
    )
    .expect("tamper asset");
    assert!(verify_ui_bundle_dir(&ota_dir, Some("0.2.0"), Some(&pub_hex)).is_err());
}

#[tokio::test]
async fn offline_demo_to_remote_host_isolation_and_http_ota_bundle_e2e() {
    use axum::extract::{Path as AxumPath, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use std::sync::{Arc, RwLock};

    let seed_hex = hex::encode([0x42u8; 32]);
    let pub_hex = derive_ed25519_public_key_hex(&seed_hex).expect("derive pubkey");
    let app_version = "0.0.1420";

    let tmp = tempfile::tempdir().expect("tempdir");
    let bundled_db = tmp.path().join("app_bundle/demo.sqlite");
    let bundled_ui = tmp.path().join("app_bundle/ui-bundle");
    let support_dir = tmp.path().join("app_support");
    seed_demo_store(&bundled_db, None, app_version, "0.0.4-bundled").expect("seed demo");

    let (b_manifest, b_json, b_files) =
        make_bundle_payload("0.0.4-bundled", "0.0.4", "bundled-004", Some(&seed_hex));
    write_bundle_to_disk(&bundled_ui, &b_json, &b_files);

    let mut cache = UiBundleCache::open(
        &support_dir,
        &bundled_ui,
        app_version,
        Some(pub_hex.clone()),
    )
    .expect("open cache with large patch version");

    let mut demo = Box::pin(EmbeddedDemoServer::start(EmbeddedDemoConfig {
        bundled_db_path: bundled_db,
        app_support_dir: support_dir,
        app_version: app_version.into(),
        ui_assets_root: Some(cache.current_link().to_path_buf()),
        port: 0,
        auth_token: None,
    }))
    .await
    .expect("start embedded demo");
    let demo_session = demo.session();
    let demo_cookie = format!("{}={}", demo_session.cookie_name, demo_session.auth_token);

    // Boot a separate live remote OSS impromptu_ui host with device_auth enabled.
    let remote_store_dir = tmp.path().join("remote_store");
    let remote_auth_dir = tmp.path().join("remote_auth");
    fs::create_dir_all(&remote_store_dir).expect("mkdir remote_store");
    let remote_db = remote_store_dir.join("store.db");
    let remote_store = impromptu_store::open_store_path(&remote_db).expect("open remote store");
    remote_store
        .commit(
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("task-remote-only".into()),
                tags: vec!["task".into()],
                owner: "human:owner".into(),
                body: json!({ "title": "Remote host task", "status": "todo" }),
            }],
        )
        .expect("seed remote task");

    let remote_tok = "remote-host-operator-token";
    let mut remote_cfg = impromptu_ui::ServerConfig::new(&remote_db);
    remote_cfg.port = 0;
    remote_cfg.auth_token = Some(remote_tok.into());
    remote_cfg.device_auth = true;
    remote_cfg.auth_dir = Some(remote_auth_dir);
    let remote = impromptu_ui::start_server(remote_cfg)
        .await
        .expect("start remote host");
    let remote_base = format!("http://{}", remote.addr());

    let client = reqwest::Client::new();

    // 1. Offline Demo <-> remote host isolation: distinct instance_id, auth_modes, cookies, data.
    let demo_hello: Value = client
        .get(format!("{}/api/hello", demo_session.base_url))
        .send()
        .await
        .expect("demo hello")
        .json()
        .await
        .expect("demo hello json");
    let remote_hello: Value = client
        .get(format!("{remote_base}/api/hello"))
        .send()
        .await
        .expect("remote hello")
        .json()
        .await
        .expect("remote hello json");
    assert_ne!(demo_hello["instance_id"], remote_hello["instance_id"]);
    assert!(!demo_hello["auth_modes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "device_pair"));
    assert!(remote_hello["auth_modes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "device_pair"));

    let offer: Value = client
        .post(format!("{remote_base}/api/auth/pair/start"))
        .bearer_auth(remote_tok)
        .json(&json!({ "label": "iPhone", "ttl_secs": 300, "scope": "owner" }))
        .send()
        .await
        .expect("pair start")
        .error_for_status()
        .expect("pair start 200")
        .json()
        .await
        .expect("offer json");
    let pair: Value = client
        .post(format!("{remote_base}/api/auth/pair/exchange"))
        .header("Origin", "capacitor://localhost")
        .json(&json!({
            "code": offer["qr_code"],
            "device_label": "iPhone",
            "platform": "ios",
            "app_version": app_version,
        }))
        .send()
        .await
        .expect("pair exchange")
        .error_for_status()
        .expect("pair exchange 200")
        .json()
        .await
        .expect("pair json");
    let sess_resp = client
        .post(format!("{remote_base}/api/auth/session"))
        .bearer_auth(pair["access_token"].as_str().unwrap())
        .send()
        .await
        .expect("session")
        .error_for_status()
        .expect("session 200");
    let remote_sc = sess_resp
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("set-cookie")
        .to_str()
        .expect("cookie utf8")
        .to_string();
    let remote_cookie = remote_sc.split(';').next().unwrap().trim().to_string();
    assert!(remote_cookie.starts_with("imp_ui_session="));

    // Cross-server cookies fail closed with 401.
    assert_eq!(
        client
            .get(format!("{remote_base}/api/tasks"))
            .header("Cookie", &demo_cookie)
            .send()
            .await
            .expect("demo cookie on remote")
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{}/api/tasks", demo_session.base_url))
            .header("Cookie", &remote_cookie)
            .send()
            .await
            .expect("remote cookie on demo")
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    let demo_tasks = client
        .get(format!("{}/api/tasks", demo_session.base_url))
        .header("Cookie", &demo_cookie)
        .send()
        .await
        .expect("demo tasks")
        .text()
        .await
        .expect("demo tasks text");
    assert!(!demo_tasks.contains("task-remote-only"));

    let remote_tasks = client
        .get(format!("{remote_base}/api/tasks"))
        .header("Cookie", &remote_cookie)
        .send()
        .await
        .expect("remote tasks")
        .text()
        .await
        .expect("remote tasks text");
    assert!(remote_tasks.contains("task-remote-only"));

    // 2. Single-origin HTTP OTA feed (/ui-bundle/{ui-bundle-manifest.json,ui/**,plugins/**})
    //    served via axum on 127.0.0.1:0: fetch, verify Ed25519 + SHA-256 + numeric semver
    //    (0.0.1420 > 0.0.4, 0.0.9999 rejected), reject tamper, swap live, rollback & quarantine.
    type OtaFeed = Arc<RwLock<BTreeMap<String, Vec<u8>>>>;
    let served: OtaFeed = Arc::new(RwLock::new(BTreeMap::new()));
    let ota_app = axum::Router::new()
        .route(
            "/ui-bundle/{*rest}",
            get(
                |State(map): State<OtaFeed>, AxumPath(rest): AxumPath<String>| async move {
                    let key = rest.trim_start_matches('/');
                    match map.read().unwrap().get(key).cloned() {
                        Some(bytes) => (StatusCode::OK, bytes).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .with_state(Arc::clone(&served));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ota");
    let ota_base = format!("http://{}/ui-bundle", listener.local_addr().unwrap());
    let ota_task = tokio::spawn(async move {
        let _ = axum::serve(listener, ota_app).await;
    });

    let publish_feed = |manifest_json: &str, files: &BTreeMap<String, Vec<u8>>| {
        let mut guard = served.write().unwrap();
        guard.clear();
        guard.insert(
            UI_BUNDLE_MANIFEST_FILE.to_string(),
            manifest_json.as_bytes().to_vec(),
        );
        for (k, v) in files {
            guard.insert(k.clone(), v.clone());
        }
    };
    let fetch_feed = || async {
        let manifest_json = client
            .get(format!("{ota_base}/{UI_BUNDLE_MANIFEST_FILE}"))
            .send()
            .await
            .expect("fetch manifest")
            .error_for_status()
            .expect("manifest 200")
            .text()
            .await
            .expect("manifest text");
        let parsed: UiBundleManifest =
            serde_json::from_str(&manifest_json).expect("parse manifest");
        let mut files = BTreeMap::new();
        for rel in parsed.files.keys() {
            assert!(is_allowed_ui_bundle_path(rel), "disallowed path {rel}");
            let bytes = client
                .get(format!("{ota_base}/{rel}"))
                .send()
                .await
                .expect("fetch asset")
                .error_for_status()
                .expect("asset 200")
                .bytes()
                .await
                .expect("asset bytes");
            files.insert(rel.clone(), bytes.to_vec());
        }
        (manifest_json, files)
    };
    let fetch_demo_theme = |hash: String, cookie: String, base: String| {
        let client = client.clone();
        async move {
            client
                .get(format!("{base}/assets/{hash}/ui/theme.css"))
                .header("Cookie", cookie)
                .send()
                .await
                .expect("get demo theme")
                .error_for_status()
                .expect("demo theme 200")
                .text()
                .await
                .expect("demo theme text")
        }
    };

    // Future min_app_version (0.0.9999 > 0.0.1420) is rejected fail-closed.
    let (_, future_json, future_files) =
        make_bundle_payload("0.0.9999-ota", "0.0.9999", "future-9999", Some(&seed_hex));
    publish_feed(&future_json, &future_files);
    let (mj, mf) = fetch_feed().await;
    assert!(cache.stage_and_activate(&mj, &mf).is_err());

    // Tampered asset served over HTTP is rejected fail-closed; bundled UI keeps serving.
    let (ota_manifest, ota_json, ota_files) =
        make_bundle_payload("0.0.1420-ota", "0.0.4", "ota-1420-live", Some(&seed_hex));
    let mut tampered = ota_files.clone();
    tampered.insert("ui/dist/theme.css".into(), b"/* mitm */\n".to_vec());
    publish_feed(&ota_json, &tampered);
    let (mj, mf) = fetch_feed().await;
    assert!(cache.stage_and_activate(&mj, &mf).is_err());
    assert!(fetch_demo_theme(
        b_manifest.asset_manifest_hash.clone(),
        demo_cookie.clone(),
        demo_session.base_url.clone(),
    )
    .await
    .contains("bundled-004"));

    // Valid signed OTA (min_app_version 0.0.4 <= 0.0.1420) activates atomically & serves live.
    publish_feed(&ota_json, &ota_files);
    let (mj, mf) = fetch_feed().await;
    let activated = cache.stage_and_activate(&mj, &mf).expect("activate ota");
    assert_eq!(activated.ui_version, "0.0.1420-ota");
    assert!(fetch_demo_theme(
        ota_manifest.asset_manifest_hash.clone(),
        demo_cookie.clone(),
        demo_session.base_url.clone(),
    )
    .await
    .contains("ota-1420-live"));

    // Rollback quarantines 0.0.1420-ota and immediately restores bundled UI.
    cache
        .rollback("boot watchdog timeout")
        .expect("rollback to bundled");
    assert!(cache.state().quarantined_versions.contains("0.0.1420-ota"));
    assert!(cache.stage_and_activate(&mj, &mf).is_err());
    assert!(fetch_demo_theme(
        b_manifest.asset_manifest_hash.clone(),
        demo_cookie.clone(),
        demo_session.base_url.clone(),
    )
    .await
    .contains("bundled-004"));

    // Resetting offline Demo leaves the remote host completely untouched.
    Box::pin(demo.reset()).await.expect("reset demo");
    let remote_after = client
        .get(format!("{remote_base}/api/tasks"))
        .header("Cookie", &remote_cookie)
        .send()
        .await
        .expect("remote tasks after reset")
        .text()
        .await
        .expect("remote tasks after reset text");
    assert!(remote_after.contains("task-remote-only"));

    ota_task.abort();
    demo.shutdown().await;
    remote.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_config_refreshes_on_upgrade_and_reset_preserves_reopen_and_dedupes_quota() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundled = dir.path().join("demo.sqlite");
    let support = dir.path().join("app_support");
    seed_demo_store(&bundled, None, "0.0.1630", "0.0.1630").expect("seed demo.sqlite");

    // Seeded `models` ORM rows must have normalized timestamps (zero live build-clock leakage).
    {
        let conn = rusqlite::Connection::open(&bundled).expect("open bundled sqlite");
        let model_ts: Vec<i64> = conn
            .prepare("SELECT DISTINCT updated_at FROM models")
            .expect("prepare models.updated_at")
            .query_map([], |r| r.get(0))
            .expect("query models.updated_at")
            .map(|r| r.expect("row"))
            .collect();
        assert_eq!(
            model_ts,
            vec![impromptu_mobile::DEMO_BASE_EPOCH_MS],
            "models.updated_at must be normalized to DEMO_BASE_EPOCH_MS"
        );
    }

    // Simulate a device upgrading from 0.0.1600 (build 14) with the legacy minimal config.toml
    // and an older demo store already materialized in Application Support.
    let old_bundled = dir.path().join("demo-old.sqlite");
    seed_demo_store(&old_bundled, None, "0.0.1600", "0.0.1600").expect("seed old demo.sqlite");
    DemoStoreManager::new(&old_bundled, &support, "0.0.1600")
        .expect("old manager")
        .ensure_writable_copy()
        .expect("materialize 0.0.1600 copy");
    let cfg_dir = support.join("demo-config");
    fs::create_dir_all(&cfg_dir).expect("mkdir demo-config");
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(
        &cfg_path,
        "[store]\nbackend = \"sqlite\"\n\n[upgrade]\nenabled = false\n",
    )
    .expect("write legacy 0.0.1600 config.toml");

    // Upgrade boot (`CopiedUpdated`) must refresh config.toml so Flywheel's suite is enabled & runs.
    let srv = Box::pin(EmbeddedDemoServer::start(EmbeddedDemoConfig {
        bundled_db_path: bundled.clone(),
        app_support_dir: support.clone(),
        app_version: "0.0.1630".into(),
        ui_assets_root: None,
        port: 0,
        auth_token: None,
    }))
    .await
    .expect("start upgraded demo");
    assert_eq!(srv.session().store_action, DemoStoreAction::CopiedUpdated);

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let cookie = format!("{}={}", srv.session().cookie_name, srv.session().auth_token);
    let base = srv.session().base_url.clone();
    let health: Value = client
        .get(format!("{base}/api/flywheel/health"))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("health after upgrade")
        .error_for_status()
        .expect("health 200")
        .json()
        .await
        .expect("health json");
    let suites = health
        .get("suites")
        .and_then(Value::as_array)
        .or_else(|| health.as_array())
        .expect("suites");
    let suite = suites
        .iter()
        .find(|it| it.get("suite_id").and_then(Value::as_str) == Some("coordination-axioms"))
        .unwrap_or_else(|| panic!("missing coordination-axioms after upgrade: {health}"));
    assert_eq!(suite.get("enabled").and_then(Value::as_bool), Some(true));
    assert_eq!(suite.get("configured").and_then(Value::as_bool), Some(true));
    assert_eq!(
        suite.get("last_status").and_then(Value::as_str),
        Some("pass")
    );

    let run: Value = client
        .post(format!("{base}/api/flywheel/health/run"))
        .header("Cookie", &cookie)
        .header("Origin", &base)
        .json(&json!({}))
        .send()
        .await
        .expect("run after upgrade")
        .error_for_status()
        .expect("run 200")
        .json()
        .await
        .expect("run json");
    assert_eq!(run.get("suites_run").and_then(Value::as_u64), Some(1));

    let count_quota_snaps = || -> i64 {
        let conn = rusqlite::Connection::open(support.join("demo").join("telemetry.db"))
            .expect("open telemetry.db");
        conn.query_row("SELECT COUNT(*) FROM quota_snapshots", [], |r| r.get(0))
            .expect("count quota_snapshots")
    };
    let snaps_initial = count_quota_snaps();
    assert_eq!(
        snaps_initial, 8,
        "expected 4 snapshots x 2 demo quota pools"
    );

    // User Settings edit persists across ordinary reopen (`ReusedExisting`) without stacking quota rows.
    let mut edited = fs::read_to_string(&cfg_path).expect("read upgraded config");
    edited.push_str("\n# user-demo-setting-marker\n");
    fs::write(&cfg_path, &edited).expect("write user setting edit");
    srv.shutdown().await;

    let mut reopened = Box::pin(EmbeddedDemoServer::start(EmbeddedDemoConfig {
        bundled_db_path: bundled,
        app_support_dir: support.clone(),
        app_version: "0.0.1630".into(),
        ui_assets_root: None,
        port: 0,
        auth_token: None,
    }))
    .await
    .expect("reopen demo");
    assert_eq!(
        reopened.session().store_action,
        DemoStoreAction::ReusedExisting
    );
    assert!(
        fs::read_to_string(&cfg_path)
            .expect("read reopened config")
            .contains("# user-demo-setting-marker"),
        "ReusedExisting must preserve user config.toml edits"
    );
    assert_eq!(
        count_quota_snaps(),
        snaps_initial,
        "ordinary reopen must not append duplicate quota_snapshots"
    );

    // Explicit `Reset Demo Store` (`ResetFromBundle`) restores clean default config.toml + 8 quota rows.
    let reset_info = Box::pin(reopened.reset()).await.expect("reset demo");
    assert_eq!(reset_info.store_action, DemoStoreAction::ResetFromBundle);
    let reset_cfg = fs::read_to_string(&cfg_path).expect("read reset config");
    assert!(
        !reset_cfg.contains("# user-demo-setting-marker")
            && reset_cfg.contains("id = \"coordination-axioms\""),
        "ResetFromBundle must restore default demo config.toml: {reset_cfg}"
    );
    assert_eq!(count_quota_snaps(), 8);
    reopened.shutdown().await;
}
