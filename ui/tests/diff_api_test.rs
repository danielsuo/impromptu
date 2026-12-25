//! Integration tests for the OSS-pure `/api/diff/*` `PluginHost` relay (`ui/src/diff_rpc.rs`)
//! and declarative `[contracts] diff_provider = 1` / `review_provider = 1` hosting.

#[allow(dead_code, unused_imports)]
mod common;

use agent_test_common::http::{raw_http, HttpReply};
use impromptu_store::{human_caller, open_store_path, NodeQuery};
use impromptu_swarm::{set_waiting_on_typed, SetWaitingOnReq};
use impromptu_ui::device_auth::{DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

const SAMPLE_PATCH: &str = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,2 +1,3 @@
 pub fn add(a: i32, b: i32) -> i32 {
-    a + b
+    a.saturating_add(b)
+    // safe
 }
diff --git a/tests/math_test.rs b/tests/math_test.rs
new file mode 100644
--- /dev/null
+++ b/tests/math_test.rs
@@ -0,0 +1,2 @@
+#[test]
+fn smoke() {}
";

fn find_file(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join(name);
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_file(&p, name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_plugin_dir(dir: &Path, plugin: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join("plugins").join(plugin);
    if cand.join("plugin.toml").is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_plugin_dir(&p, plugin, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn locate_bin(name: &str) -> PathBuf {
    let srcdir = std::env::var_os("TEST_SRCDIR").map(PathBuf::from);
    let found = srcdir
        .as_deref()
        .and_then(|d| find_file(d, name, 7))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join(name)))
                .filter(|p| p.is_file())
        })
        .unwrap_or_else(|| panic!("missing test binary '{name}'"));
    std::fs::canonicalize(&found).unwrap_or(found)
}

fn stage_real_plugin(staging: &Path, plugin: &str, bin_name: &str) -> PathBuf {
    let src_dir = std::env::var_os("TEST_SRCDIR")
        .and_then(|d| find_plugin_dir(&PathBuf::from(d), plugin, 6))
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins").join(plugin));
    let bin = locate_bin(bin_name);
    let out = staging.join(format!("{plugin}-plugin"));
    std::fs::create_dir_all(&out).unwrap();
    let raw = std::fs::read_to_string(src_dir.join("plugin.toml")).unwrap();
    let patched = raw.replace(
        &format!("cmd = [\"{bin_name}\"]"),
        &format!("cmd = [{}]", serde_json::to_string(&bin.to_string_lossy()).unwrap()),
    );
    std::fs::write(out.join("plugin.toml"), patched).unwrap();
    out
}

struct MockSpec<'a> {
    name: &'a str,
    id: &'a str,
    scheme: &'a str,
    diff_contract: bool,
    review_contract: bool,
    delay_ms: u64,
    default_timeout_ms: Option<u64>,
}

fn stage_mock_provider(staging: &Path, spec: MockSpec<'_>) -> PathBuf {
    let bin = locate_bin("mock_diff_provider");
    let out = staging.join(format!("{}-plugin", spec.name));
    std::fs::create_dir_all(&out).unwrap();
    let mut contracts = String::new();
    if spec.diff_contract {
        contracts.push_str("diff_provider = 1\n");
    }
    if spec.review_contract {
        contracts.push_str("review_provider = 1\n");
    }
    let schema = match spec.default_timeout_ms {
        Some(ms) => format!(
            "\n[[groups]]\nname = \"{}\"\nscope = \"agent\"\nkind = \"capability\"\ndefault_enabled = true\n\
             [groups.config_schema]\ntype = \"object\"\n\"x-section\" = \"plugins.{}\"\n\
             [groups.config_schema.properties]\ncommand_timeout_ms = {{ type = \"integer\", default = {ms} }}\n",
            spec.name, spec.name
        ),
        None => String::new(),
    };
    let toml = format!(
        "name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\n\
         cmd = [{bin}, \"--name={name}\", \"--id={id}\", \"--scheme={scheme}\", \"--delay-ms={delay}\"]\n\
         handshake = true\nhandshake_timeout_ms = 5000\n\n\
         [contracts]\n{contracts}\n\
         [capabilities]\nallow = []\n{schema}",
        name = spec.name,
        bin = serde_json::to_string(&bin.to_string_lossy()).unwrap(),
        id = spec.id,
        scheme = spec.scheme,
        delay = spec.delay_ms,
    );
    std::fs::write(out.join("plugin.toml"), toml).unwrap();
    out
}

fn stage_mock_workspace(staging: &Path, workspaces: &Value) -> PathBuf {
    let bin = locate_bin("mock_diff_provider");
    let ws_json = staging.join("workspaces.json");
    std::fs::write(&ws_json, serde_json::to_vec(workspaces).unwrap()).unwrap();
    let out = staging.join("workspace-plugin");
    std::fs::create_dir_all(&out).unwrap();
    let toml = format!(
        "name = \"workspace\"\nversion = \"0.1.0\"\nrpc_version = 1\n\
         cmd = [{bin}, \"--mode=workspace\", {arg}]\n\
         handshake = true\nhandshake_timeout_ms = 5000\n\n\
         [capabilities]\nallow = [\"tools\"]\n",
        bin = serde_json::to_string(&bin.to_string_lossy()).unwrap(),
        arg = serde_json::to_string(&format!("--workspaces-json={}", ws_json.display())).unwrap(),
    );
    std::fs::write(out.join("plugin.toml"), toml).unwrap();
    out
}

fn header_val<'a>(reply: &'a HttpReply, name: &str) -> Option<&'a str> {
    reply.headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

async fn req_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
    want: u16,
) -> Value {
    let b = body.map(|v| serde_json::to_string(v).unwrap());
    let r = raw_http(addr, method, path, headers, b.as_deref()).await;
    assert_eq!(r.status, want, "{method} {path} expected {want}, got {}: {}", r.status, r.body());
    serde_json::from_slice(&r.bytes)
        .unwrap_or_else(|e| panic!("{method} {path} bad JSON ({e}): {}", r.body()))
}

async fn pair_device_bearer(
    addr: SocketAddr,
    auth_dir: &Path,
    instance_id: &str,
    scope: DeviceScope,
    label: &str,
) -> String {
    let store = DeviceAuthStore::open(auth_dir).unwrap();
    let offer = store
        .start_pairing(PairStartInput {
            principal: "human:owner".into(),
            scope,
            label: Some(label.into()),
            ttl_secs: DEFAULT_PAIR_TTL_SECS,
            base_url: None,
            instance_id: instance_id.to_string(),
        })
        .unwrap();
    let body = req_json(
        addr,
        "POST",
        "/api/auth/pair/exchange",
        &[("Content-Type", "application/json")],
        Some(&json!({ "code": offer.code, "platform": "android" })),
        200,
    )
    .await;
    format!("Bearer {}", body["access_token"].as_str().unwrap())
}

fn assert_full_coverage(tour: &Value) {
    let cov = &tour["coverage"];
    assert_eq!(cov["verified"], true, "tour={tour}");
    assert_eq!(cov["covered_hunks"], cov["total_hunks"], "tour={tour}");
    assert_eq!(cov["covered_file_only"], cov["total_file_only"], "tour={tour}");
    assert_eq!(cov["covered_changed_lines"], cov["total_changed_lines"], "tour={tour}");
}

fn find_git_bin() -> Option<String> {
    for cand in ["git", "/usr/bin/git"] {
        if Command::new(cand).arg("--version").output().is_ok_and(|o| o.status.success()) {
            return Some(cand.to_string());
        }
    }
    assert_ne!(
        std::env::var("IMP_REQUIRE_GIT").ok().as_deref(),
        Some("1"),
        "`git` binary is required when IMP_REQUIRE_GIT=1"
    );
    None
}

fn run_git(bin: &str, cwd: &Path, args: &[&str]) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn diff_api_end_to_end_patch_git_mock_oop_auth_multistore_and_idempotency() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = tempfile::tempdir().unwrap();
    let (pdir, sdir, auth_dir, stage) = (
        tmp.path().join("primary"),
        tmp.path().join("secondary"),
        tmp.path().join("auth"),
        tmp.path().join("plugins"),
    );
    for d in [&pdir, &sdir, &stage] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (pdb, sdb) = (pdir.join("store.db"), sdir.join("store.db"));
    let primary = open_store_path(&pdb).unwrap();
    let _secondary = open_store_path(&sdb).unwrap();

    // Optional real hermetic git repo (when `git` CLI is installed in the test sandbox).
    let git_bin = find_git_bin();
    let repo_dir = tmp.path().join("repo");
    if let Some(ref gb) = git_bin {
        std::fs::create_dir_all(&repo_dir).unwrap();
        run_git(gb, &repo_dir, &["init", "-q"]);
        std::fs::write(repo_dir.join("app.txt"), "line1\nline2\n").unwrap();
        run_git(gb, &repo_dir, &["add", "app.txt"]);
        run_git(gb, &repo_dir, &["commit", "-q", "-m", "initial"]);
        std::fs::write(repo_dir.join("app.txt"), "line1\nline2-edited\nline3\n").unwrap();
        std::fs::write(repo_dir.join("badge.svg"), "<svg><circle r=\"1\"/></svg>").unwrap();
    }
    let repo_canon = std::fs::canonicalize(&repo_dir).unwrap_or_else(|_| repo_dir.clone());

    let diff_dir = stage_real_plugin(&stage, "diff", "impromptu-diff");
    let git_dir = stage_real_plugin(&stage, "git", "impromptu-git");
    let mock_dir = stage_mock_provider(
        &stage,
        MockSpec {
            name: "mockrev",
            id: "mockrev",
            scheme: "review:mockrev",
            diff_contract: true,
            review_contract: true,
            delay_ms: 0,
            default_timeout_ms: Some(120_000),
        },
    );
    let ws_dir = stage_mock_workspace(
        &stage,
        &json!({
            "workspaces": [
                {
                    "id": "ws-rev",
                    "backend": "custom",
                    "path": tmp.path().to_string_lossy(),
                    "meta": { "change_ref": "review:mockrev:42" }
                },
                {
                    "id": "ws-tmp",
                    "backend": "tempdir",
                    "path": tmp.path().to_string_lossy()
                },
                {
                    "id": "ws-git",
                    "backend": "git_worktree",
                    "path": repo_canon.to_string_lossy()
                }
            ]
        }),
    );

    let cfg_path = tmp.path().join("config.toml");
    let git_bin_line = git_bin
        .as_ref()
        .map(|b| format!("git_bin = {}\n", serde_json::to_string(b).unwrap()))
        .unwrap_or_default();
    let allowed_roots = if git_bin.is_some() {
        format!("allowed_roots = [{}]\n", serde_json::to_string(&repo_canon.to_string_lossy()).unwrap())
    } else {
        String::new()
    };
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins.diff]\nenabled = true\n\
             [plugins.git]\nenabled = true\n{git_bin_line}{allowed_roots}\
             [plugins.mockrev]\nenabled = true\n\
             [plugins.workspace]\nenabled = true\n"
        ),
    )
    .unwrap();

    // Stage diff/git/workspace via builtin_plugin_roots (exercises UiDesiredPluginSource builtin
    // hosting) and mockrev via plugin_roots (exercises external OOP contract discovery).
    let tok = "diff-test-secret";
    let mut cfg = ServerConfig::new(&pdb).with_store("secondary", &sdb);
    cfg.port = 0;
    cfg.poll_ms = 25;
    cfg.hot_reload = false;
    cfg.auth_token = Some(tok.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.config_path = Some(cfg_path);
    cfg.builtin_plugin_roots = vec![diff_dir, git_dir, ws_dir];
    cfg.plugin_roots = vec![mock_dir];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let orig = format!("http://127.0.0.1:{}", addr.port());
    let auth = format!("Bearer {tok}");
    let h_get = [("Authorization", auth.as_str())];
    let h_post = [
        ("Authorization", auth.as_str()),
        ("Origin", orig.as_str()),
        ("Content-Type", "application/json"),
    ];

    // 1. Auth, untrusted provenance, and device-scope enforcement.
    assert_eq!(raw_http(addr, "GET", "/api/diff/changes", &[], None).await.status, 401);
    let untrusted = raw_http(
        addr,
        "GET",
        "/api/diff/changes",
        &[("Authorization", auth.as_str()), ("x-impromptu-provenance", "untrusted_data")],
        None,
    )
    .await;
    assert_eq!(untrusted.status, 403);
    let hello = req_json(addr, "GET", "/api/hello", &[], None, 200).await;
    let inst = hello["instance_id"].as_str().unwrap();
    let ro_hdr = pair_device_bearer(addr, &auth_dir, inst, DeviceScope::ReadOnly, "ro").await;
    let owner_hdr = pair_device_bearer(addr, &auth_dir, inst, DeviceScope::Owner, "own").await;
    let _ = req_json(addr, "GET", "/api/diff/changes", &[("Authorization", &ro_hdr)], None, 200).await;
    let ro_post = raw_http(
        addr,
        "POST",
        "/api/diff/snapshot",
        &[("Authorization", &ro_hdr), ("Origin", orig.as_str()), ("Content-Type", "application/json")],
        Some(r#"{"change_ref":"patch:ro","patch":""}"#),
    )
    .await;
    assert_eq!(ro_post.status, 403);

    // 2. Discovery via */describe + remote review_provider/list_changes.
    let changes = req_json(addr, "GET", "/api/diff/changes?remote=true", &h_get, None, 200).await;
    assert_eq!(changes["schema_version"], 1);
    let pids: Vec<&str> = changes["providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    for want in ["patch", "jj", "git", "mockrev"] {
        assert!(pids.contains(&want), "missing provider {want} in {pids:?}");
    }
    let rpids: Vec<&str> = changes["review_providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(rpids, vec!["mockrev"]);
    assert_eq!(changes["page"]["items"][0]["change_ref"], "review:mockrev:42");
    assert!(changes["page"]["items"][0]["waiting_on"].is_array());

    // 3. `patch:` capture, snapshot, file, 100%-coverage tour, and multistore isolation.
    let cap = req_json(
        addr,
        "POST",
        "/api/diff/snapshot",
        &h_post,
        Some(&json!({ "change_ref": "patch:demo1", "patch": SAMPLE_PATCH, "title": "Safe add" })),
        200,
    )
    .await;
    assert_eq!(cap["created"], true);
    let psnap = req_json(addr, "GET", "/api/diff/snapshot?change_ref=patch:demo1", &h_get, None, 200).await;
    assert_eq!(psnap["schema_version"], 1);
    assert_eq!(psnap["stats"]["files"], 2);
    let pfile = req_json(
        addr,
        "GET",
        "/api/diff/file?change_ref=patch:demo1&path=src/math.rs",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(pfile["hunks"].as_array().unwrap().len(), 1);
    let ptour = req_json(addr, "GET", "/api/diff/tour?change_ref=patch:demo1", &h_get, None, 200).await;
    assert_full_coverage(&ptour);

    // Secondary store does not see primary's patch; raw `store=` param is rejected.
    let _ = req_json(
        addr,
        "GET",
        "/api/diff/snapshot?change_ref=patch:demo1&store_id=secondary",
        &h_get,
        None,
        404,
    )
    .await;
    let _ = req_json(addr, "GET", "/api/diff/changes?store=secondary", &h_get, None, 400).await;
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/snapshot?store_id=secondary",
        &h_post,
        Some(&json!({ "change_ref": "patch:sec1", "patch": SAMPLE_PATCH })),
        200,
    )
    .await;
    let _ = req_json(addr, "GET", "/api/diff/snapshot?change_ref=patch:sec1", &h_get, None, 404).await;
    let _ = req_json(
        addr,
        "GET",
        "/api/diff/snapshot?change_ref=patch:sec1&store_id=secondary",
        &h_get,
        None,
        200,
    )
    .await;

    // 4. Mock OOP provider: resolve + ingest_snapshot, interdiff, file/context/blame/blob safety.
    let msnap = req_json(addr, "GET", "/api/diff/snapshot?change_ref=review:mockrev:42", &h_get, None, 200).await;
    assert_eq!(msnap["rev"]["rev_id"], "s2");
    let mhash = msnap["rev"]["snapshot_hash"].as_str().unwrap().to_string();
    let idf = req_json(
        addr,
        "GET",
        "/api/diff/snapshot?change_ref=review:mockrev:42&base=s1&rev=s2",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(idf["interdiff"]["kind"], "rebased_3way");
    assert_eq!(idf["interdiff"]["base_moved"], true);
    assert_eq!(idf["interdiff"]["from_rev"], "s1");
    let idf_hash = idf["rev"]["snapshot_hash"].as_str().unwrap();
    let idf_tour = req_json(
        addr,
        "GET",
        &format!("/api/diff/tour?change_ref=review:mockrev:42&snapshot_hash={idf_hash}"),
        &h_get,
        None,
        200,
    )
    .await;
    assert_full_coverage(&idf_tour);
    assert_eq!(idf_tour["coverage"]["total_hunks"], 1);

    // Strict `old|new` DiffSide (rejects `left`/`right`) and path traversal rejection.
    let _ = req_json(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=src/lib.rs&kind=context&side=right&start=1&end=2",
        &h_get,
        None,
        400,
    )
    .await;
    let ctx_lines = req_json(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=src/lib.rs&kind=context&side=new&start=1&end=2",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(ctx_lines["side"], "new");
    let blame = req_json(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=src/lib.rs&kind=blame&side=old&start=1&end=1",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(blame[0]["commit"], "abc1234");
    let _ = req_json(addr, "GET", "/api/diff/file?change_ref=review:mockrev:42&path=../etc/passwd", &h_get, None, 400).await;

    // SVG never marked safe_inline_image or served unsandboxed inline; > 2 MiB rejected/capped.
    let svg_diff = req_json(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=assets/icon.svg",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(svg_diff["binary"]["safe_inline_image"], false);
    let svg_blob = req_json(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=assets/icon.svg&kind=blob&side=new",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(svg_blob["safe_inline_image"], false);
    assert!(svg_blob.get("data_base64").is_none());
    assert!(svg_blob["blob_ref"].as_str().unwrap().starts_with("blob:"));
    let svg_raw = raw_http(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=assets/icon.svg&kind=blob&side=new&raw=true",
        &h_get,
        None,
    )
    .await;
    assert_eq!(svg_raw.status, 200);
    assert_eq!(header_val(&svg_raw, "content-type"), Some("application/octet-stream"));
    assert_eq!(header_val(&svg_raw, "content-security-policy"), Some("sandbox"));
    assert!(header_val(&svg_raw, "content-disposition").unwrap().starts_with("attachment;"));
    let png_raw = raw_http(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=assets/pixel.png&kind=blob&side=new&raw=true",
        &h_get,
        None,
    )
    .await;
    assert_eq!(png_raw.status, 200);
    assert_eq!(header_val(&png_raw, "content-type"), Some("image/png"));
    let huge = raw_http(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=assets/huge.bin&kind=blob&side=new",
        &h_get,
        None,
    )
    .await;
    assert_eq!(huge.status, 413, "{}", huge.body());
    let huge_meta = req_json(
        addr,
        "GET",
        "/api/diff/file?change_ref=review:mockrev:42&path=assets/huge_meta.bin&kind=blob&side=new",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(huge_meta["oversized"], true);
    assert_eq!(huge_meta["safe_inline_image"], false);

    // 5. 100%-coverage tour: partial candidate repaired; tool-using & malformed candidates fall back.
    let repaired = req_json(
        addr,
        "POST",
        "/api/diff/tour",
        &h_post,
        Some(&json!({
            "change_ref": "review:mockrev:42",
            "candidate": {
                "source": "synthesized",
                "overview": "Core logic",
                "tools_used": [],
                "slices": [{
                    "slice_id": "s-core",
                    "title": "Core",
                    "role": "core",
                    "rationale": "Update x",
                    "hunk_refs": ["h:0123456789abcdef", "h:deadbeefdeadbeef"]
                }]
            }
        })),
        200,
    )
    .await;
    assert_full_coverage(&repaired);
    assert_eq!(repaired["coverage"]["dropped_unknown_refs"], 1);
    let fallback_tools = req_json(
        addr,
        "POST",
        "/api/diff/tour",
        &h_post,
        Some(&json!({
            "change_ref": "review:mockrev:42",
            "force_rebuild": true,
            "candidate": { "tools_used": ["run_shell_command"], "slices": [] }
        })),
        200,
    )
    .await;
    assert_full_coverage(&fallback_tools);
    assert_eq!(fallback_tools["source"], "deterministic");
    let fallback_bad = req_json(
        addr,
        "POST",
        "/api/diff/tour",
        &h_post,
        Some(&json!({
            "change_ref": "review:mockrev:42",
            "force_rebuild": true,
            "candidate": { "slices": "not-an-array" }
        })),
        200,
    )
    .await;
    assert_full_coverage(&fallback_bad);
    assert_eq!(fallback_bad["source"], "deterministic");

    // 6. Per-caller progress scoping + `base=last_seen` interdiff.
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/progress",
        &h_post,
        Some(&json!({ "change_ref": "review:mockrev:42", "last_seen_rev": "s1", "add_reviewed_hashes": ["rh1"] })),
        200,
    )
    .await;
    let alice_prog = req_json(
        addr,
        "GET",
        "/api/diff/progress?change_ref=review:mockrev:42",
        &[("Authorization", auth.as_str()), ("x-impromptu-principal", "human:alice")],
        None,
        200,
    )
    .await;
    assert!(alice_prog["progress"].is_null(), "alice must not see default caller progress");
    let last_seen_idf = req_json(
        addr,
        "GET",
        "/api/diff/snapshot?change_ref=review:mockrev:42&base=last_seen",
        &h_get,
        None,
        200,
    )
    .await;
    assert_eq!(last_seen_idf["interdiff"]["from_rev"], "s1");

    // 7. Review sync (incremental cursor) + `with_waiting_on_json` projection.
    let sync1 = req_json(
        addr,
        "POST",
        "/api/diff/sync",
        &h_post,
        Some(&json!({ "change_ref": "review:mockrev:42" })),
        200,
    )
    .await;
    let ext_cid = sync1["upserted_ids"][0].as_str().unwrap().to_string();
    let rev_id = sync1["review_id"].as_str().unwrap().to_string();
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/sync",
        &h_post,
        Some(&json!({ "change_ref": "review:mockrev:42" })),
        200,
    )
    .await;
    set_waiting_on_typed(
        &primary,
        &human_caller(),
        SetWaitingOnReq { node_id: rev_id, add: vec!["human:owner".into()], ..Default::default() },
    )
    .unwrap();
    set_waiting_on_typed(
        &primary,
        &human_caller(),
        SetWaitingOnReq { node_id: ext_cid.clone(), add: vec!["agent:worker1".into()], ..Default::default() },
    )
    .unwrap();
    let rev = req_json(addr, "GET", "/api/diff/review?change_ref=review:mockrev:42", &h_get, None, 200).await;
    assert_eq!(rev["review"]["sync_cursor"], "cur-2");
    assert_eq!(
        rev["review"]["waiting_on"],
        json!([{ "kind": "human", "id": "owner", "wait_target": "human:owner" }])
    );
    assert_eq!(
        rev["comments"][0]["waiting_on"],
        json!([{ "kind": "agent", "id": "worker1", "wait_target": "agent:worker1" }])
    );

    // 8. Unauthorized external-comment task spawn rejected; `client_op_id`-deduped comment-to-task.
    let h_agent = [
        ("Authorization", auth.as_str()),
        ("x-impromptu-principal", "agent:worker1"),
        ("Origin", orig.as_str()),
        ("Content-Type", "application/json"),
    ];
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/reviews",
        &h_agent,
        Some(&json!({
            "change_ref": "review:mockrev:42",
            "client_op_id": "op-agent-ext",
            "selected_comments": [{ "comment_id": ext_cid }],
        })),
        403,
    )
    .await;
    let submit_body = json!({
        "change_ref": "review:mockrev:42",
        "client_op_id": "op-review-1",
        "selected_comments": [{ "comment_id": ext_cid, "user_intent": "Fix overflow" }],
    });
    let h_owner_dev = [
        ("Authorization", owner_hdr.as_str()),
        ("Origin", orig.as_str()),
        ("Content-Type", "application/json"),
    ];
    let sub1 = req_json(addr, "POST", "/api/diff/reviews", &h_owner_dev, Some(&submit_body), 200).await;
    assert_eq!(sub1["deduplicated"], false);
    assert_eq!(sub1["tasks"].as_array().unwrap().len(), 1);
    let task_id = sub1["tasks"][0]["task_id"].as_str().unwrap().to_string();
    let sub2 = req_json(addr, "POST", "/api/diff/reviews", &h_owner_dev, Some(&submit_body), 200).await;
    assert_eq!(sub2["deduplicated"], true);
    assert_eq!(sub2["tasks"][0]["task_id"], task_id);
    let mismatch = req_json(
        addr,
        "POST",
        "/api/diff/reviews",
        &h_owner_dev,
        Some(&json!({
            "change_ref": "review:mockrev:42",
            "client_op_id": "op-review-1",
            "selected_comments": [{ "comment_id": ext_cid, "user_intent": "Different" }],
        })),
        409,
    )
    .await;
    assert_eq!(mismatch["code"], "E_IDEMPOTENCY_MISMATCH");
    let op_status = req_json(addr, "GET", "/api/ops/op-review-1", &[("Authorization", &owner_hdr)], None, 200).await;
    assert_eq!(op_status["status"], "committed");
    let tasks = primary.node_query(NodeQuery { tags: vec!["task".into()], ..Default::default() }).unwrap();
    assert_eq!(tasks.len(), 1);

    // 9. `client_op_id`-deduped reply, addressed, and resolve (plus agent caller propagation & veto).
    let reply_body = json!({ "client_op_id": "op-reply-1", "body": "Investigating now." });
    let rep1 = req_json(addr, "POST", &format!("/api/diff/comments/{ext_cid}/reply"), &h_agent, Some(&reply_body), 200).await;
    assert_eq!(rep1["deduped"], false);
    assert_eq!(rep1["reply"]["author"]["kind"], "agent");
    assert_eq!(rep1["reply"]["author"]["principal"], "agent:worker1");
    let rep2 = req_json(addr, "POST", &format!("/api/diff/comments/{ext_cid}/reply"), &h_agent, Some(&reply_body), 200).await;
    assert_eq!(rep2["deduped"], true);
    assert_eq!(rep2["reply"]["id"], rep1["reply"]["id"]);
    let _ = req_json(
        addr,
        "POST",
        &format!("/api/diff/comments/{ext_cid}/reply"),
        &h_agent,
        Some(&json!({ "client_op_id": "op-reply-1", "body": "Changed body" })),
        409,
    )
    .await;

    let addr_body = json!({
        "client_op_id": "op-addr-1",
        "task_id": task_id,
        "from_rev": "s2",
        "from_snapshot_hash": mhash,
        "to_rev": "s3",
        "to_snapshot_hash": "deadbeef00000000deadbeef00000000",
        "summary": "Switched to saturating_add.",
    });
    let ad1 = req_json(addr, "POST", &format!("/api/diff/comments/{ext_cid}/addressed"), &h_agent, Some(&addr_body), 200).await;
    assert_eq!(ad1["deduped"], false);
    assert_eq!(ad1["comment"]["status"], "addressed");
    let ad2 = req_json(addr, "POST", &format!("/api/diff/comments/{ext_cid}/addressed"), &h_agent, Some(&addr_body), 200).await;
    assert_eq!(ad2["deduped"], true);

    // Non-human cannot resolve human-authored action comment; human resolves idempotently.
    let _ = req_json(
        addr,
        "POST",
        &format!("/api/diff/comments/{ext_cid}/resolve"),
        &h_agent,
        Some(&json!({ "resolved": true })),
        403,
    )
    .await;
    let res_body = json!({ "client_op_id": "op-res-1", "resolved": true });
    let rs1 = req_json(addr, "POST", &format!("/api/diff/comments/{ext_cid}/resolve"), &h_post, Some(&res_body), 200).await;
    assert_eq!(rs1["deduped"], false);
    assert_eq!(rs1["comment"]["status"], "resolved");
    let rs2 = req_json(addr, "POST", &format!("/api/diff/comments/{ext_cid}/resolve"), &h_post, Some(&res_body), 200).await;
    assert_eq!(rs2["deduped"], true);

    // 10. `ws:<id>` delegation (meta change_ref + tempdir patch fallback).
    let ws_rev = req_json(addr, "GET", "/api/diff/snapshot?change_ref=ws:ws-rev", &h_get, None, 200).await;
    assert_eq!(ws_rev["change_ref"], "review:mockrev:42");
    let ws_tmp = req_json(addr, "GET", "/api/diff/snapshot?change_ref=ws:ws-tmp", &h_get, None, 200).await;
    assert_eq!(ws_tmp["change_ref"], "patch:ws-ws-tmp");
    assert_eq!(ws_tmp["files"][0]["path"], "hello.txt");

    // 10b. Viewer-scoped snapshot-hash ETags/304 on /api/diff/{snapshot,file,tour}
    // (params, base=last_seen, cross-viewer/store, tour rebuild, mutable change & ro guard).
    let assert_diff_etag = |r: &HttpReply, ctx: &str| -> String {
        assert_eq!(header_val(r, "cache-control"), Some("private, no-cache"), "{ctx}");
        let vary = header_val(r, "vary").unwrap_or("");
        for tok in ["Accept-Encoding", "Cookie", "Authorization"] {
            assert!(
                vary.split(',').any(|p| p.trim().eq_ignore_ascii_case(tok)),
                "{ctx} missing {tok} in Vary: {vary}"
            );
        }
        let et = header_val(r, "etag").unwrap_or_else(|| panic!("{ctx} missing etag"));
        let inner = et
            .strip_prefix("W/\"")
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| panic!("{ctx} expected weak etag, got {et}"));
        let parts: Vec<&str> = inner.split(':').collect();
        assert_eq!(
            parts.len(),
            6,
            "{ctx} expected canonical 6-part W/\"diff:<uid>:<viewer>:<drev>:<vrev>:<qhash>\", got {et}"
        );
        assert_eq!(parts[0], "diff", "{ctx} expected diff domain in {et}");
        assert!(parts[3].parse::<u64>().is_ok() && parts[4].parse::<u64>().is_ok(), "{ctx}: {et}");
        et.to_string()
    };
    let phash = psnap["rev"]["snapshot_hash"].as_str().unwrap();
    let pfile_url = format!("/api/diff/file?change_ref=patch:demo1&snapshot_hash={phash}&path=src/math.rs");
    let ptour_url = format!("/api/diff/tour?change_ref=patch:demo1&snapshot_hash={phash}");
    let ls_url = "/api/diff/snapshot?change_ref=review:mockrev:42&base=last_seen";
    for ep in [
        "/api/diff/snapshot?change_ref=patch:demo1",
        pfile_url.as_str(),
        ptour_url.as_str(),
        ls_url,
    ] {
        assert_eq!(raw_http(addr, "GET", ep, &[("If-None-Match", "*")], None).await.status, 401);
        let r0 = raw_http(addr, "GET", ep, &h_get, None).await;
        assert_eq!(r0.status, 200, "{ep}: {}", r0.body());
        let et = assert_diff_etag(&r0, ep);
        let strong_list = format!("\"old\", {}", et.strip_prefix("W/").unwrap());
        let r304 = raw_http(
            addr,
            "GET",
            ep,
            &[h_get[0], ("If-None-Match", &strong_list), ("Accept-Encoding", "gzip")],
            None,
        )
        .await;
        assert_eq!(r304.status, 304, "{ep} 304");
        assert!(r304.body().is_empty());
        assert_eq!(assert_diff_etag(&r304, ep), et);
        let rh = raw_http(addr, "HEAD", ep, &[h_get[0], ("If-None-Match", &et)], None).await;
        assert_eq!(rh.status, 304, "{ep} HEAD 304");
        assert!(rh.body().is_empty());
        // Distinct viewer / bearer never shares 304.
        let r_alice = raw_http(
            addr,
            "GET",
            ep,
            &[h_get[0], ("x-impromptu-principal", "human:alice"), ("If-None-Match", &et)],
            None,
        )
        .await;
        assert_eq!(r_alice.status, 200, "{ep} cross-viewer");
        assert_ne!(assert_diff_etag(&r_alice, ep), et);
        let r_dev = raw_http(
            addr,
            "GET",
            ep,
            &[("Authorization", owner_hdr.as_str()), ("If-None-Match", &et)],
            None,
        )
        .await;
        assert_eq!(r_dev.status, 200, "{ep} cross-bearer");
    }
    // Cross-store isolation with identical patch content.
    let ps_et = assert_diff_etag(
        &raw_http(addr, "GET", "/api/diff/snapshot?change_ref=patch:demo1", &h_get, None).await,
        "psnap",
    );
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/snapshot?store_id=secondary",
        &h_post,
        Some(&json!({ "change_ref": "patch:demo1", "patch": SAMPLE_PATCH, "title": "Safe add" })),
        200,
    )
    .await;
    let ps_sec = raw_http(
        addr,
        "GET",
        "/api/diff/snapshot?change_ref=patch:demo1&store_id=secondary",
        &[h_get[0], ("If-None-Match", &ps_et)],
        None,
    )
    .await;
    assert_eq!(ps_sec.status, 200);
    assert_ne!(assert_diff_etag(&ps_sec, "psnap-sec"), ps_et);
    // File query params (ignore_whitespace, limit, cursor, kind) produce distinct ETags.
    let pf_et = assert_diff_etag(&raw_http(addr, "GET", &pfile_url, &h_get, None).await, "pfile");
    for variant in [
        format!("{pfile_url}&ignore_whitespace=true"),
        format!("{pfile_url}&limit=1"),
        format!("{pfile_url}&cursor=0"),
    ] {
        let rv = raw_http(addr, "GET", &variant, &[h_get[0], ("If-None-Match", &pf_et)], None).await;
        assert_eq!(rv.status, 200, "{variant}");
        assert_ne!(assert_diff_etag(&rv, &variant), pf_et);
    }
    let mctx_url = format!("/api/diff/file?change_ref=review:mockrev:42&snapshot_hash={mhash}&path=src/lib.rs&kind=context&side=new&start=1&end=2");
    let mctx_et = assert_diff_etag(&raw_http(addr, "GET", &mctx_url, &h_get, None).await, "mctx");
    assert_eq!(raw_http(addr, "GET", &mctx_url, &[h_get[0], ("If-None-Match", &mctx_et)], None).await.status, 304);
    let mbl_url = format!("/api/diff/file?change_ref=review:mockrev:42&snapshot_hash={mhash}&path=src/lib.rs&kind=blame&side=new&start=1&end=2");
    let mbl = raw_http(addr, "GET", &mbl_url, &[h_get[0], ("If-None-Match", &mctx_et)], None).await;
    assert_eq!(mbl.status, 200);
    assert_ne!(assert_diff_etag(&mbl, "mblame"), mctx_et);
    // Repeat GET /api/diff/snapshot on an unchanged external snapshot must not bump Store version.
    let mck = msnap["change_key"].as_str().unwrap();
    let dsnap_id = format!("dsnap:{mck}");
    let _ = req_json(addr, "GET", "/api/diff/snapshot?change_ref=review:mockrev:42", &h_get, None, 200).await;
    let dsnap_v1 = primary.node_get(&dsnap_id).unwrap().unwrap().version;
    let _ = req_json(addr, "GET", "/api/diff/snapshot?change_ref=review:mockrev:42", &h_get, None, 200).await;
    assert_eq!(primary.node_get(&dsnap_id).unwrap().unwrap().version, dsnap_v1, "unchanged GET /api/diff/snapshot must not write dsnap");
    // Viewer-scoped weak ETag/304 on GET /api/diff/review + invalidation on wait/progress mutation.
    let mprog_url = "/api/diff/progress?change_ref=review:mockrev:42";
    let mprog_et1 = assert_diff_etag(&raw_http(addr, "GET", mprog_url, &h_get, None).await, "mprog1");
    assert_eq!(raw_http(addr, "GET", mprog_url, &[h_get[0], ("If-None-Match", &mprog_et1)], None).await.status, 304);
    let mrev_url = "/api/diff/review?change_ref=review:mockrev:42";
    let mrev_et1 = assert_diff_etag(&raw_http(addr, "GET", mrev_url, &h_get, None).await, "mrev1");
    assert_eq!(raw_http(addr, "GET", mrev_url, &[h_get[0], ("If-None-Match", &mrev_et1)], None).await.status, 304);
    assert_eq!(
        raw_http(addr, "GET", mrev_url, &[h_get[0], ("x-impromptu-principal", "human:alice"), ("If-None-Match", &mrev_et1)], None).await.status,
        200,
        "review ETag must be viewer-scoped"
    );
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/progress",
        &h_post,
        Some(&json!({ "change_ref": "review:mockrev:42", "add_reviewed_hashes": ["rh2"] })),
        200,
    )
    .await;
    let mrev2 = raw_http(addr, "GET", mrev_url, &[h_get[0], ("If-None-Match", &mrev_et1)], None).await;
    assert_eq!(mrev2.status, 200, "progress update must invalidate review ETag");
    let mprog2 = raw_http(addr, "GET", mprog_url, &[h_get[0], ("If-None-Match", &mprog_et1)], None).await;
    assert_eq!(mprog2.status, 200, "progress update must invalidate progress ETag");
    let mprog_et2 = assert_diff_etag(&mprog2, "mprog2");
    assert_ne!(mprog_et2, mprog_et1);
    assert_eq!(raw_http(addr, "GET", mprog_url, &[h_get[0], ("If-None-Match", &mprog_et2)], None).await.status, 304);
    let mrev_et2 = assert_diff_etag(&mrev2, "mrev2");
    assert_ne!(mrev_et2, mrev_et1);
    let _ = req_json(
        addr,
        "POST",
        &format!("/api/diff/comments/{ext_cid}/reply"),
        &h_post,
        Some(&json!({ "body": "etag bump reply", "publish_state": "local_only", "reopen": true, "client_op_id": "op-etag-reply-1" })),
        200,
    )
    .await;
    let mrev3 = raw_http(addr, "GET", mrev_url, &[h_get[0], ("If-None-Match", &mrev_et2)], None).await;
    assert_eq!(mrev3.status, 200, "comment mutation must invalidate review ETag");
    let mrev_et3 = assert_diff_etag(&mrev3, "mrev3");
    assert_ne!(mrev_et3, mrev_et2);
    set_waiting_on_typed(
        &primary,
        &human_caller(),
        SetWaitingOnReq { node_id: ext_cid.clone(), add: vec!["agent:worker2".into()], ..Default::default() },
    )
    .unwrap();
    let mrev4 = raw_http(addr, "GET", mrev_url, &[h_get[0], ("If-None-Match", &mrev_et3)], None).await;
    assert_eq!(mrev4.status, 200, "wait mutation must invalidate review ETag");
    assert_ne!(assert_diff_etag(&mrev4, "mrev4"), mrev_et3);
    // Newly posted/rebuilt tour yields a distinct ETag and 200.
    let pt_et1 = assert_diff_etag(&raw_http(addr, "GET", &ptour_url, &h_get, None).await, "ptour1");
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/tour",
        &h_post,
        Some(&json!({
            "change_ref": "patch:demo1",
            "snapshot_hash": phash,
            "force_rebuild": true,
            "candidate": {
                "source": "synthesized",
                "overview": "Updated S5a tour overview",
                "tools_used": [],
                "slices": []
            }
        })),
        200,
    )
    .await;
    let pt2 = raw_http(addr, "GET", &ptour_url, &[h_get[0], ("If-None-Match", &pt_et1)], None).await;
    assert_eq!(pt2.status, 200, "rebuilt tour must invalidate ETag");
    assert_ne!(assert_diff_etag(&pt2, "ptour2"), pt_et1);
    // Mutable external change: advancing s2 -> s3 invalidates snapshot/file/tour ETags (never stale 304),
    // while read-only unpinned mutable tour omits ETag (no-store).
    let ms_url = "/api/diff/snapshot?change_ref=review:mockrev:99";
    let mf_url = "/api/diff/file?change_ref=review:mockrev:99&path=src/lib.rs";
    let mt_url = "/api/diff/tour?change_ref=review:mockrev:99";
    let ms_et1 = assert_diff_etag(&raw_http(addr, "GET", ms_url, &h_get, None).await, "mut-s1");
    let mf_et1 = assert_diff_etag(&raw_http(addr, "GET", mf_url, &h_get, None).await, "mut-f1");
    let mt_et1 = assert_diff_etag(&raw_http(addr, "GET", mt_url, &h_get, None).await, "mut-t1");
    let ro_mt = raw_http(
        addr,
        "GET",
        mt_url,
        &[("Authorization", ro_hdr.as_str()), ("If-None-Match", "*")],
        None,
    )
    .await;
    assert_eq!(ro_mt.status, 200);
    assert_eq!(header_val(&ro_mt, "cache-control"), Some("no-store"));
    assert!(header_val(&ro_mt, "etag").is_none());
    let _ = req_json(
        addr,
        "POST",
        "/api/diff/snapshot",
        &h_post,
        Some(&json!({ "change_ref": "review:mockrev:99", "label": "bump" })),
        200,
    )
    .await;
    for (ep, old_et) in [(ms_url, &ms_et1), (mf_url, &mf_et1), (mt_url, &mt_et1)] {
        let rn = raw_http(addr, "GET", ep, &[h_get[0], ("If-None-Match", old_et)], None).await;
        assert_eq!(rn.status, 200, "{ep} mutable advance must not 304");
        assert_ne!(assert_diff_etag(&rn, ep), *old_et);
    }

    // 11. Real `impromptu-git` snapshot/file/context/blob/tour/ws delegation when `git` is present.
    if git_bin.is_some() {
        let rr = repo_canon.to_string_lossy();
        let gsnap = req_json(
            addr,
            "GET",
            &format!("/api/diff/snapshot?change_ref=git:@worktree&repo_root={rr}"),
            &h_get,
            None,
            200,
        )
        .await;
        assert_eq!(gsnap["provider"], "git");
        let ghash = gsnap["rev"]["snapshot_hash"].as_str().unwrap();
        let gfile = req_json(
            addr,
            "GET",
            &format!("/api/diff/file?change_ref=git:@worktree&snapshot_hash={ghash}&path=app.txt&repo_root={rr}"),
            &h_get,
            None,
            200,
        )
        .await;
        assert!(!gfile["hunks"].as_array().unwrap().is_empty());
        let gctx = req_json(
            addr,
            "GET",
            &format!("/api/diff/file?change_ref=git:@worktree&snapshot_hash={ghash}&path=app.txt&kind=context&side=new&start=1&end=3&repo_root={rr}"),
            &h_get,
            None,
            200,
        )
        .await;
        assert_eq!(gctx["side"], "new");
        let gsvg = req_json(
            addr,
            "GET",
            &format!("/api/diff/file?change_ref=git:@worktree&snapshot_hash={ghash}&path=badge.svg&kind=blob&side=new&repo_root={rr}"),
            &h_get,
            None,
            200,
        )
        .await;
        assert_eq!(gsvg["safe_inline_image"], false);
        let gtour = req_json(
            addr,
            "GET",
            &format!("/api/diff/tour?change_ref=git:@worktree&repo_root={rr}"),
            &h_get,
            None,
            200,
        )
        .await;
        assert_full_coverage(&gtour);
        let ws_git = req_json(addr, "GET", "/api/diff/snapshot?change_ref=ws:ws-git", &h_get, None, 200).await;
        assert_eq!(ws_git["provider"], "git");
        let gs_url = format!("/api/diff/snapshot?change_ref=git:@worktree&repo_root={rr}");
        let gs_et1 = assert_diff_etag(&raw_http(addr, "GET", &gs_url, &h_get, None).await, "git-s1");
        std::fs::write(repo_dir.join("app.txt"), "one\ntwo\nthree\ns5a-edit\n").unwrap();
        let gs2 = raw_http(addr, "GET", &gs_url, &[h_get[0], ("If-None-Match", &gs_et1)], None).await;
        assert_eq!(gs2.status, 200, "edited git worktree must not return stale 304");
        assert_ne!(assert_diff_etag(&gs2, "git-s2"), gs_et1);
    } else {
        eprintln!("note: git CLI absent in sandbox; verified impromptu-git */describe discovery");
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn duplicate_scheme_fails_closed_until_ordered_and_timeout_is_honored() {
    let tmp = tempfile::tempdir().unwrap();
    let stage = tmp.path().join("plugins");
    std::fs::create_dir_all(&stage).unwrap();
    let diff_dir = stage_real_plugin(&stage, "diff", "impromptu-diff");
    let a_dir = stage_mock_provider(
        &stage,
        MockSpec {
            name: "dup_a",
            id: "alpha",
            scheme: "review:shared",
            diff_contract: true,
            review_contract: true,
            delay_ms: 0,
            default_timeout_ms: None,
        },
    );
    let b_dir = stage_mock_provider(
        &stage,
        MockSpec {
            name: "dup_b",
            id: "beta",
            scheme: "review:shared",
            diff_contract: true,
            review_contract: true,
            delay_ms: 0,
            default_timeout_ms: None,
        },
    );
    let slow_dir = stage_mock_provider(
        &stage,
        MockSpec {
            name: "slowprov",
            id: "slowprov",
            scheme: "review:slow",
            diff_contract: true,
            review_contract: false,
            delay_ms: 600,
            default_timeout_ms: Some(150),
        },
    );
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.diff]\nenabled = true\n[plugins.dup_a]\nenabled = true\n\
         [plugins.dup_b]\nenabled = true\n[plugins.slowprov]\nenabled = true\n",
    )
    .unwrap();

    let (u, _db, _store) = Box::pin(common::Ui::start_seeded("diff_dup.db", |_, _| {}, |mut cfg| {
        cfg.hot_reload = false;
        cfg.config_path = Some(cfg_path.clone());
        cfg.plugin_roots = vec![diff_dir, a_dir, b_dir, slow_dir];
        cfg
    }))
    .await;

    // Unordered duplicate scheme fails closed with 409.
    let err = u.req("GET", "/api/diff/changes", None, 409).await;
    assert!(err["error"].as_str().unwrap().contains("provider_priority"), "{err}");
    let _ = u.req("GET", "/api/diff/snapshot?change_ref=review:shared:7", None, 409).await;
    let _ = u.req("POST", "/api/diff/sync", Some(r#"{"change_ref":"review:shared:7"}"#), 409).await;

    // Ordering via `[plugins.diff].provider_priority` (later entry wins) selects `beta`.
    std::fs::write(
        &cfg_path,
        "[plugins.diff]\nenabled = true\nprovider_priority = [\"alpha\", \"beta\"]\n\
         [plugins.dup_a]\nenabled = true\n[plugins.dup_b]\nenabled = true\n\
         [plugins.slowprov]\nenabled = true\n",
    )
    .unwrap();
    let snap = u.req("GET", "/api/diff/snapshot?change_ref=review:shared:7", None, 200).await;
    assert_eq!(snap["provider"], "beta");
    // Same-length immediate rewrite of `config.toml` must invalidate the cached diff catalog.
    std::fs::write(
        &cfg_path,
        "[plugins.diff]\nenabled = true\nprovider_priority = [\"beta\", \"alpha\"]\n\
         [plugins.dup_a]\nenabled = true\n[plugins.dup_b]\nenabled = true\n\
         [plugins.slowprov]\nenabled = true\n",
    )
    .unwrap();
    let snap_a = u.req("GET", "/api/diff/snapshot?change_ref=review:shared:7", None, 200).await;
    assert_eq!(snap_a["provider"], "alpha");

    // Manifest default timeout (150ms) times out a 600ms resolve with 504; raising config succeeds.
    let _ = u.req("GET", "/api/diff/snapshot?change_ref=review:slow:1", None, 504).await;
    std::fs::write(
        &cfg_path,
        "[plugins.diff]\nenabled = true\nprovider_priority = [\"alpha\", \"beta\"]\n\
         [plugins.dup_a]\nenabled = true\n[plugins.dup_b]\nenabled = true\n\
         [plugins.slowprov]\nenabled = true\ncommand_timeout_ms = 5000\n",
    )
    .unwrap();
    let slow_ok = u.req("GET", "/api/diff/snapshot?change_ref=review:slow:1", None, 200).await;
    assert_eq!(slow_ok["provider"], "slowprov");

    u.end().await;
}

#[tokio::test]
async fn disabled_review_provider_keeps_patch_and_git_and_disabled_diff_returns_404() {
    let tmp = tempfile::tempdir().unwrap();
    let stage = tmp.path().join("plugins");
    std::fs::create_dir_all(&stage).unwrap();
    let diff_dir = stage_real_plugin(&stage, "diff", "impromptu-diff");
    let git_dir = stage_real_plugin(&stage, "git", "impromptu-git");
    let mock_dir = stage_mock_provider(
        &stage,
        MockSpec {
            name: "mockrev",
            id: "mockrev",
            scheme: "review:mockrev",
            diff_contract: true,
            review_contract: true,
            delay_ms: 0,
            default_timeout_ms: None,
        },
    );
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.diff]\nenabled = true\n[plugins.git]\nenabled = true\n\
         [plugins.mockrev]\nenabled = false\n",
    )
    .unwrap();

    let (u, _db, _store) = Box::pin(common::Ui::start_seeded("diff_disabled.db", |_, _| {}, |mut cfg| {
        cfg.hot_reload = false;
        cfg.config_path = Some(cfg_path.clone());
        cfg.builtin_plugin_roots = vec![diff_dir, git_dir];
        cfg.plugin_roots = vec![mock_dir];
        cfg
    }))
    .await;

    let changes = u.req("GET", "/api/diff/changes", None, 200).await;
    let pids: Vec<&str> = changes["providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(pids.contains(&"patch") && pids.contains(&"git"), "{pids:?}");
    assert!(!pids.contains(&"mockrev"), "{pids:?}");
    assert_eq!(changes["review_providers"], json!([]));
    let _ = u
        .req(
            "POST",
            "/api/diff/snapshot",
            Some(&json!({ "change_ref": "patch:ok", "patch": SAMPLE_PATCH }).to_string()),
            200,
        )
        .await;
    let _ = u.req("GET", "/api/diff/snapshot?change_ref=patch:ok", None, 200).await;
    let _ = u.req("GET", "/api/diff/snapshot?change_ref=review:mockrev:42", None, 404).await;
    let _ = u.req("POST", "/api/diff/sync", Some(r#"{"change_ref":"review:mockrev:42"}"#), 404).await;

    // Disabling `diff` returns clean 404 disabled state on reads and writes.
    std::fs::write(
        &cfg_path,
        "[plugins.diff]\nenabled = false\n[plugins.git]\nenabled = true\n\
         [plugins.mockrev]\nenabled = false\n",
    )
    .unwrap();
    let dis_get = u.req("GET", "/api/diff/changes", None, 404).await;
    assert_eq!(dis_get["disabled"], true);
    assert_eq!(dis_get["code"], "disabled");
    let dis_post = u.req("POST", "/api/diff/sync", Some(r#"{"change_ref":"review:mockrev:42"}"#), 404).await;
    assert_eq!(dis_post["disabled"], true);

    u.end().await;
}
