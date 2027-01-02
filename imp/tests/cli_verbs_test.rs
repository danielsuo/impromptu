//! CLI integration tests for the top-level `imp map`, `imp doctor`, and `imp test` verbs.

use agent_test_common as common;
use axum::http::StatusCode;
use axum::routing::get;
use axum::Router;
use clap::{Args, CommandFactory, Parser};
use impromptu::supervise::open_sqlite_store_at;
use impromptu::{
    augment_non_ui_global_store, AgentCli, EngineCommand, EngineOpts,
};
use impromptu_core::state::{Caller, NodePutReq, DEFAULT_HUMAN_PRINCIPAL};
use impromptu_store::{LeaseGraphNode, LEASE_NODE_KIND};
use impromptu_swarm::{TAG_ACTOR, TAG_AGENT, TAG_OFFLINE};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;

const EXPECTED_DOCTOR_IDS: [&str; 8] = [
    "config",
    "store",
    "http",
    "auth",
    "secrets",
    "sandbox",
    "providers",
    "agents",
];

fn isolated_imp(root: &Path) -> Command {
    let home = root.join("home");
    let state = root.join("state");
    let cfg = root.join("cfg");
    let data = root.join("data");
    for dir in [&home, &state, &cfg, &data] {
        fs::create_dir_all(dir).unwrap();
    }
    let mut cmd = common::agent_cmd(&home, &state);
    cmd.env("XDG_CONFIG_HOME", &cfg)
        .env("XDG_DATA_HOME", &data)
        .env("NO_COLOR", "1")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("FORCE_COLOR")
        .env_remove("IMP_AGENT")
        .env_remove("IMP_CONFIG")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_REPO_ROOT")
        .env_remove("IMP_STORE_SOCKET")
        .env_remove("IMP_STORE_URL")
        .env_remove("IMP_STORE_URL_FILE")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_TOKEN")
        .env_remove("IMP_STORE_TOKEN_FILE")
        .env_remove("IMP_STORE_AUTH_TOKEN")
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .env_remove("IMP_STORE_SCOPE_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .env_remove("IMP_STATE_DIR")
        .env_remove("IMP_SECRET_KEYCHAIN");
    cmd
}

fn write_exec_script(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn make_stub_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("tools/verify")).unwrap();
    fs::create_dir_all(repo.join("skills/review/references")).unwrap();
    fs::write(repo.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    fs::write(repo.join("tools/verify/map.ts"), "// fixture entrypoint\n").unwrap();
    fs::write(repo.join("skills/review/references/ui-rubric.md"), "# UI Rubric\n").unwrap();

    write_exec_script(
        &repo.join("tools/verify/map.sh"),
        r#"#!/bin/sh
set -eu
if [ -n "${STUB_LOG:-}" ]; then
  {
    printf 'STAGE=map\n'
    printf 'PWD=%s\n' "$(pwd)"
    for a in "$@"; do printf 'ARG=%s\n' "$a"; done
  } >> "$STUB_LOG"
fi
out_dir=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--out" ]; then out_dir="$a"; fi
  prev="$a"
done
if [ -n "$out_dir" ]; then
  mkdir -p "$out_dir"
  if [ -n "${STUB_COVERAGE_JSON:-}" ]; then
    printf '%s\n' "$STUB_COVERAGE_JSON" > "$out_dir/coverage.json"
  else
    printf '{"affected_files":[]}\n' > "$out_dir/coverage.json"
  fi
  printf '{}\n' > "$out_dir/map.json"
  printf '# holes\n' > "$out_dir/coverage_holes.md"
  printf '{}\n' > "$out_dir/checklist.json"
  printf '# checklist\n' > "$out_dir/checklist.md"
fi
printf 'map-stdout\n'
printf 'map-stderr\n' >&2
exit "${STUB_MAP_EXIT:-0}"
"#,
    );

    for (name, stage, exit_var) in [
        ("doctor.sh", "checks", "STUB_CHECKS_EXIT"),
        ("compile.sh", "compile", "STUB_COMPILE_EXIT"),
        ("test.sh", "test", "STUB_TEST_EXIT"),
        ("mutants.sh", "mutants", "STUB_MUTANTS_EXIT"),
        ("visual_checks.sh", "visual", "STUB_VISUAL_EXIT"),
    ] {
        write_exec_script(
            &repo.join("tools/verify").join(name),
            &format!(
                r#"#!/bin/sh
set -eu
if [ -n "${{STUB_LOG:-}}" ]; then
  {{
    printf 'STAGE={stage}\n'
    printf 'PWD=%s\n' "$(pwd)"
    for a in "$@"; do printf 'ARG=%s\n' "$a"; done
  }} >> "$STUB_LOG"
fi
printf '{stage}-stdout\n'
printf '{stage}-stderr\n' >&2
exit "${{{exit_var}:-0}}"
"#
            ),
        );
    }
    repo
}

fn parse_stage_log(path: &Path) -> Vec<(String, String, Vec<String>)> {
    let raw = fs::read_to_string(path).unwrap_or_default();
    let mut out: Vec<(String, String, Vec<String>)> = Vec::new();
    for line in raw.lines() {
        if let Some(stage) = line.strip_prefix("STAGE=") {
            out.push((stage.to_string(), String::new(), Vec::new()));
        } else if let Some(pwd) = line.strip_prefix("PWD=") {
            out.last_mut().unwrap().1 = pwd.to_string();
        } else if let Some(arg) = line.strip_prefix("ARG=") {
            out.last_mut().unwrap().2.push(arg.to_string());
        }
    }
    out
}

fn find_real_map_sh() -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        roots.push(PathBuf::from(manifest));
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        roots.push(PathBuf::from(srcdir));
    }
    for root in roots {
        for anc in root.ancestors() {
            let cand = anc.join("tools/verify/map.sh");
            if cand.is_file() {
                return Some(cand);
            }
        }
        if let Some(found) = find_map_sh_under(&root, 6) {
            return Some(found);
        }
    }
    None
}

fn find_map_sh_under(dir: &Path, depth: usize) -> Option<PathBuf> {
    let cand = dir.join("tools/verify/map.sh");
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name();
            if name == "target" || name == ".git" || name == "node_modules" {
                continue;
            }
            if let Some(found) = find_map_sh_under(&path, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn doctor_check<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .find(|c| c["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("missing doctor check '{id}' in {report}"))
}

fn assert_all_doctor_checks_present(report: &Value) {
    assert_eq!(report["schema"], "imp.doctor@v1");
    let checks = report["checks"].as_array().expect("checks array");
    let ids: Vec<&str> = checks.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, EXPECTED_DOCTOR_IDS, "unexpected check ids: {report}");
    let pass = report["summary"]["pass"].as_u64().unwrap();
    let warn = report["summary"]["warn"].as_u64().unwrap();
    let fail = report["summary"]["fail"].as_u64().unwrap();
    let total = report["summary"]["total"].as_u64().unwrap();
    assert_eq!(total, 8);
    assert_eq!(pass + warn + fail, 8);
    for c in checks {
        let st = c["status"].as_str().unwrap();
        assert!(matches!(st, "pass" | "warn" | "fail"), "bad status: {c}");
        assert!(c["summary"].as_str().is_some_and(|s| !s.is_empty()), "empty summary: {c}");
        if st != "pass" {
            assert!(
                c["hint"].as_str().is_some_and(|s| !s.is_empty()),
                "non-pass check missing remediation hint: {c}"
            );
        }
    }
}

#[derive(Args)]
struct FlattenedDownstreamCli {
    #[command(flatten)]
    opts: EngineOpts,
    #[command(subcommand)]
    command: Option<EngineCommand>,
}

#[test]
fn cli_verbs_clap_debug_assert_and_help_outputs() {
    AgentCli::command().debug_assert();
    let downstream = augment_non_ui_global_store(FlattenedDownstreamCli::augment_args(
        clap::Command::new("downstream"),
    ));
    downstream.debug_assert();

    let parsed_ui = AgentCli::try_parse_from(["imp", "test", "--ui", "--affected", "main"]).unwrap();
    match parsed_ui.command {
        Some(EngineCommand::Test(args)) => {
            assert!(args.ui);
            assert_eq!(args.affected.as_deref(), Some("main"));
        }
        other => panic!("expected EngineCommand::Test, got {other:?}"),
    }

    let tmp = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], &[&str])] = &[
        (
            &["map", "--help"],
            &[
                "extract",
                "coverage",
                "--repo",
                "--holes",
                "--coverage",
                "--affected",
                "--live",
                "--screenshots",
                "--checklist",
            ],
        ),
        (&["map", "extract", "--help"], &["--repo", "--scope", "--out", "--live"]),
        (&["map", "coverage", "--help"], &["--holes", "--fail-on-holes", "--affected"]),
        (
            &["doctor", "--help"],
            &["--state", "--json", "--strict", "--url", "--data-dir", "--pkg", "--timeout-ms"],
        ),
        (
            &["test", "--help"],
            &[
                "--repo",
                "--fast",
                "--checks",
                "--compile",
                "--ui",
                "--full-ui",
                "--all",
                "--affected",
                "--visual",
                "--agentic",
                "--dry-run",
                "--judge-cmd",
                "--prepare-only",
                "--rubric",
            ],
        ),
    ];
    for (argv, needles) in cases {
        let out = isolated_imp(tmp.path()).args(*argv).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "imp {} failed: {}",
            argv.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        for needle in *needles {
            assert!(text.contains(needle), "imp {} missing `{needle}`:\n{text}", argv.join(" "));
        }
    }
}

#[test]
fn cli_map_extract_coverage_passthrough_and_exit_codes() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_stub_repo(tmp.path());
    let repo_canon = fs::canonicalize(&repo).unwrap();
    let nested = repo.join("packages/demo/src");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let nested_canon = fs::canonicalize(&nested).unwrap();

    // 1. Ancestor repo-root discovery + relative --out resolved against caller cwd.
    let log1 = tmp.path().join("map1.log");
    let out1 = isolated_imp(tmp.path())
        .current_dir(&nested)
        .env("STUB_LOG", &log1)
        .args([
            "map",
            "extract",
            "--scope",
            "packages/demo",
            "--out",
            "rel-out",
            "--live",
            "--screenshots",
            "--filter",
            "tasks,chat",
        ])
        .output()
        .unwrap();
    assert_eq!(out1.status.code(), Some(0), "{}", String::from_utf8_lossy(&out1.stderr));
    assert_eq!(String::from_utf8_lossy(&out1.stdout), "map-stdout\n");
    assert_eq!(String::from_utf8_lossy(&out1.stderr), "map-stderr\n");
    let entries1 = parse_stage_log(&log1);
    assert_eq!(entries1.len(), 1);
    assert_eq!(entries1[0].0, "map");
    assert_eq!(PathBuf::from(&entries1[0].1), repo_canon);
    assert_eq!(
        entries1[0].2,
        vec![
            "extract".to_string(),
            "--root".into(),
            repo_canon.to_string_lossy().into_owned(),
            "--scope".into(),
            "packages/demo".into(),
            "--out".into(),
            nested_canon.join("rel-out").to_string_lossy().into_owned(),
            "--live".into(),
            "--screenshots".into(),
            "--filter".into(),
            "tasks,chat".into(),
        ]
    );

    // 2. Explicit --repo from outside + coverage + --json -> --format json + `--` passthrough.
    let log2 = tmp.path().join("map2.log");
    let out2 = isolated_imp(tmp.path())
        .current_dir(&outside)
        .env("STUB_LOG", &log2)
        .args([
            "map",
            "coverage",
            "--repo",
            repo.to_str().unwrap(),
            "--holes",
            "--fail-on-holes",
            "--affected",
            "main",
            "--files",
            "a.ts,b.ts",
            "--checklist",
            "--json",
            "--",
            "--extra-arg",
            "val",
        ])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0), "{}", String::from_utf8_lossy(&out2.stderr));
    let entries2 = parse_stage_log(&log2);
    assert_eq!(
        entries2[0].2,
        vec![
            "coverage".to_string(),
            "--root".into(),
            repo_canon.to_string_lossy().into_owned(),
            "--holes".into(),
            "--fail-on-holes".into(),
            "--affected".into(),
            "main".into(),
            "--files".into(),
            "a.ts,b.ts".into(),
            "--checklist".into(),
            "--format".into(),
            "json".into(),
            "--extra-arg".into(),
            "val".into(),
        ]
    );

    // 3. `--coverage` flag and bare `--affected` followed by another flag.
    let log3 = tmp.path().join("map3.log");
    let out3 = isolated_imp(tmp.path())
        .current_dir(&outside)
        .env("STUB_LOG", &log3)
        .args(["map", "--repo", repo.to_str().unwrap(), "--coverage", "--affected", "--holes"])
        .output()
        .unwrap();
    assert_eq!(out3.status.code(), Some(0), "{}", String::from_utf8_lossy(&out3.stderr));
    let entries3 = parse_stage_log(&log3);
    assert_eq!(
        entries3[0].2,
        vec![
            "coverage".to_string(),
            "--root".into(),
            repo_canon.to_string_lossy().into_owned(),
            "--holes".into(),
            "--affected".into(),
        ]
    );

    // 4. Exact child exit-code fidelity without swallowing stdio or appending duplicate errors.
    for code in [1, 42] {
        let out = isolated_imp(tmp.path())
            .current_dir(&repo)
            .env("STUB_MAP_EXIT", code.to_string())
            .args(["map", "coverage", "--fail-on-holes"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "map-stdout\n");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "map-stderr\n");
    }

    // 5. Invalid flag combinations fail closed with exit 2.
    for bad in [
        &["map", "extract", "--coverage"][..],
        &["map", "--screenshots"],
        &["map", "--live-mode", "url"],
        &["map", "--url", "ftp://example.com"],
        &["map", "--timeout-ms", "0"],
    ] {
        let out = isolated_imp(tmp.path()).current_dir(&outside).args(bad).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for `imp {}`, stderr={}",
            bad.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn cli_map_and_test_fail_closed_outside_checkout_and_missing_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    let a_file = tmp.path().join("not_a_dir");
    fs::create_dir_all(&outside).unwrap();
    fs::write(&a_file, "x").unwrap();

    for argv in [&["map", "extract"][..], &["test"], &["test", "--dry-run"]] {
        let out = isolated_imp(tmp.path()).current_dir(&outside).args(argv).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "argv={argv:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("--repo"), "expected actionable --repo hint, got: {err}");
    }
    for bad_repo in [tmp.path().join("missing"), a_file, outside.clone()] {
        let out = isolated_imp(tmp.path())
            .current_dir(&outside)
            .args(["map", "--repo", bad_repo.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
    }

    let partial = tmp.path().join("partial");
    fs::create_dir_all(partial.join("tools/verify")).unwrap();
    fs::write(partial.join("Cargo.toml"), "[workspace]\n").unwrap();

    let missing_map = isolated_imp(tmp.path())
        .args(["map", "--repo", partial.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(missing_map.status.code(), Some(127));
    assert!(String::from_utf8_lossy(&missing_map.stderr).contains("map.sh"));

    let missing_test = isolated_imp(tmp.path())
        .args(["test", "--repo", partial.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(missing_test.status.code(), Some(127));
    assert!(String::from_utf8_lossy(&missing_test.stderr).contains("test.sh"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let map_sh = partial.join("tools/verify/map.sh");
        fs::write(&map_sh, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&map_sh, fs::Permissions::from_mode(0o644)).unwrap();
        let non_exec = isolated_imp(tmp.path())
            .args(["map", "--repo", partial.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(non_exec.status.code(), Some(127));
        assert!(String::from_utf8_lossy(&non_exec.stderr).contains("not executable"));

        fs::set_permissions(&map_sh, fs::Permissions::from_mode(0o755)).unwrap();
        let missing_ts = isolated_imp(tmp.path())
            .args(["map", "--repo", partial.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(missing_ts.status.code(), Some(127));
        assert!(String::from_utf8_lossy(&missing_ts.stderr).contains("map.ts"));
    }

    // Real tools/verify/map.sh preserves exit 127 and actionable stderr when Node is missing.
    let real_map_sh = find_real_map_sh().expect("locate tools/verify/map.sh in checkout/runfiles");
    let no_node_repo = tmp.path().join("no_node_repo");
    fs::create_dir_all(no_node_repo.join("tools/verify")).unwrap();
    fs::write(no_node_repo.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(no_node_repo.join("tools/verify/map.ts"), "// placeholder\n").unwrap();
    let real_bytes = fs::read_to_string(&real_map_sh).unwrap();
    write_exec_script(&no_node_repo.join("tools/verify/map.sh"), &real_bytes);
    let no_node = isolated_imp(tmp.path())
        .env("NODE_BIN", "/nonexistent/node-binary")
        .args(["map", "extract", "--repo", no_node_repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(no_node.status.code(), Some(127));
    assert!(
        String::from_utf8_lossy(&no_node.stderr).contains("missing Node.js runtime"),
        "stderr={}",
        String::from_utf8_lossy(&no_node.stderr)
    );
}

#[test]
fn cli_doctor_offline_and_malformed_config_reports_all_checks() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Fully offline JSON output reports all 8 checks, exits 1, emits zero stray stderr.
    let out = isolated_imp(tmp.path())
        .args(["doctor", "--json", "--timeout-ms", "500"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).trim().is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: Value = serde_json::from_slice(&out.stdout).expect("valid doctor JSON");
    assert_all_doctor_checks_present(&rep);
    assert_eq!(rep["ok"], false);
    assert_eq!(doctor_check(&rep, "config")["status"], "warn");
    assert_eq!(doctor_check(&rep, "store")["status"], "fail");
    assert_eq!(doctor_check(&rep, "http")["status"], "fail");

    // 2. Plain human output prints every check label, hints, summary, and zero ANSI escapes.
    let human = isolated_imp(tmp.path()).args(["doctor", "--timeout-ms", "500"]).output().unwrap();
    assert_eq!(human.status.code(), Some(1));
    let htext = String::from_utf8_lossy(&human.stdout);
    assert!(!htext.contains("\x1b["), "leaked ANSI:\n{htext}");
    for label in [
        "Config",
        "Store",
        "HTTP",
        "Auth",
        "Secrets",
        "Sandbox",
        "Providers",
        "Leases & Agents",
        "[FAIL]",
        "hint:",
        "(unhealthy)",
    ] {
        assert!(htext.contains(label), "missing `{label}` in:\n{htext}");
    }

    // 3. Malformed config + unreachable HTTP URL still runs all 8 checks without aborting.
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let bad_cfg = tmp.path().join("bad.toml");
    fs::write(&bad_cfg, "[ui\nbroken = ").unwrap();
    let bad_out = isolated_imp(tmp.path())
        .args([
            "doctor",
            "--json",
            "--config",
            bad_cfg.to_str().unwrap(),
            "--url",
            &format!("http://127.0.0.1:{closed_port}"),
            "--timeout-ms",
            "500",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_out.status.code(), Some(1));
    let bad_rep: Value = serde_json::from_slice(&bad_out.stdout).expect("valid doctor JSON");
    assert_all_doctor_checks_present(&bad_rep);
    assert_eq!(doctor_check(&bad_rep, "config")["status"], "fail");
    assert_eq!(doctor_check(&bad_rep, "http")["status"], "fail");
    assert_eq!(doctor_check(&bad_rep, "secrets")["status"], "pass");

    // 4. Non-loopback [ui].bind without auth fails `auth` cleanly.
    let open_cfg = tmp.path().join("open.toml");
    fs::write(&open_cfg, "[ui]\nbind = \"0.0.0.0\"\n").unwrap();
    let open_out = isolated_imp(tmp.path())
        .args(["doctor", "--json", "--config", open_cfg.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(open_out.status.code(), Some(1));
    let open_rep: Value = serde_json::from_slice(&open_out.stdout).unwrap();
    assert_all_doctor_checks_present(&open_rep);
    assert_eq!(doctor_check(&open_rep, "auth")["status"], "fail");
    assert!(doctor_check(&open_rep, "auth")["summary"]
        .as_str()
        .unwrap()
        .contains("non-loopback"));

    // 5. Overly permissive local_auth_secret fails `auth` without leaking secret contents.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let data_dir = tmp.path().join("perm_data");
        let run_dir = data_dir.join("run");
        fs::create_dir_all(&run_dir).unwrap();
        let secret_file = run_dir.join("local_auth_secret");
        let sentinel = "super-secret-sentinel-value-9911";
        fs::write(&secret_file, sentinel).unwrap();
        fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o644)).unwrap();
        let perm_out = isolated_imp(tmp.path())
            .args(["doctor", "--json", "--data-dir", data_dir.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(perm_out.status.code(), Some(1));
        let raw = String::from_utf8_lossy(&perm_out.stdout);
        assert!(!raw.contains(sentinel), "doctor leaked secret file contents");
        let perm_rep: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(doctor_check(&perm_rep, "auth")["status"], "fail");
        assert!(doctor_check(&perm_rep, "auth")["summary"].as_str().unwrap().contains("0644"));
    }

    // 6. Dead IMP_STORE_SOCKET fails `store` and keeps `sandbox` on the read-only host fallback.
    #[cfg(unix)]
    {
        let dead_sock = tmp.path().join("dead.sock");
        let sock_out = isolated_imp(tmp.path())
            .env("IMP_STORE_SOCKET", &dead_sock)
            .args(["doctor", "--json", "--timeout-ms", "500"])
            .output()
            .unwrap();
        assert_eq!(sock_out.status.code(), Some(1));
        let sock_rep: Value = serde_json::from_slice(&sock_out.stdout).unwrap();
        assert_all_doctor_checks_present(&sock_rep);
        assert_eq!(doctor_check(&sock_rep, "store")["status"], "fail");
        assert_eq!(doctor_check(&sock_rep, "sandbox")["details"]["source"], "host_probe");
    }

    // 7. Zero timeout is rejected with exit 2.
    let zero_to = isolated_imp(tmp.path()).args(["doctor", "--timeout-ms", "0"]).output().unwrap();
    assert_eq!(zero_to.status.code(), Some(2));
}

#[tokio::test]
async fn cli_doctor_real_temp_store_and_live_http_readyz() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_stub_repo(tmp.path());
    let sentinel_log = tmp.path().join("must_not_run.log");

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[ui]\nbind = \"127.0.0.1\"\n").unwrap();

    let db_path = tmp.path().join("store.db");
    let store = open_sqlite_store_at(&db_path, false).await.expect("open temp store");
    let caller = Caller::new(DEFAULT_HUMAN_PRINCIPAL);
    let now_ms = store.now_ms();
    let ttl_ms = impromptu_store::clamp_lease_ttl_ms(Some(60_000));
    let lease = LeaseGraphNode {
        holder_principal: DEFAULT_HUMAN_PRINCIPAL.to_string(),
        holder_boot_id: "boot-doctor-1".to_string(),
        fencing_token: 1,
        acquired_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(ttl_ms),
        ttl_ms,
        completed_at_ms: None,
    };
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("lease:doctor:check-1".into()),
                tags: vec![LEASE_NODE_KIND.into()],
                body: serde_json::to_value(&lease).unwrap(),
                expected_version: Some(0),
            },
        )
        .expect("seed active lease");
    store
        .node_put(
            &Caller::agent("worker-live").unwrap(),
            NodePutReq {
                id: Some("agent:worker-live".into()),
                tags: vec![TAG_ACTOR.into(), TAG_AGENT.into()],
                body: json!({
                    "endpoints": ["inproc://worker-live"],
                    "spec": {},
                    "meta": { "pid": std::process::id() },
                }),
                expected_version: Some(0),
            },
        )
        .expect("seed active agent");
    store
        .node_put(
            &Caller::agent("worker-off").unwrap(),
            NodePutReq {
                id: Some("agent:worker-off".into()),
                tags: vec![TAG_ACTOR.into(), TAG_AGENT.into(), TAG_OFFLINE.into()],
                body: json!({
                    "endpoints": ["inproc://worker-off"],
                    "spec": {},
                    "meta": {},
                }),
                expected_version: Some(0),
            },
        )
        .expect("seed offline agent");
    drop(store);

    // 1. Real temp Store without a running HTTP server: store passes, http fails, exit 1.
    let no_http = {
        let root = tmp.path().to_path_buf();
        let cfg = cfg_path.clone();
        let db = db_path.clone();
        let cwd = repo.clone();
        let log = sentinel_log.clone();
        tokio::task::spawn_blocking(move || {
            isolated_imp(&root)
                .current_dir(&cwd)
                .env("STUB_LOG", &log)
                .args([
                    "doctor",
                    "--json",
                    "--config",
                    cfg.to_str().unwrap(),
                    "--state",
                    db.to_str().unwrap(),
                ])
                .output()
                .unwrap()
        })
        .await
        .unwrap()
    };
    assert_eq!(no_http.status.code(), Some(1));
    assert!(!sentinel_log.exists(), "imp doctor must never invoke tools/verify/doctor.sh");
    let rep1: Value = serde_json::from_slice(&no_http.stdout).unwrap();
    assert_all_doctor_checks_present(&rep1);
    assert_eq!(doctor_check(&rep1, "config")["status"], "pass");
    assert_eq!(doctor_check(&rep1, "store")["status"], "pass");
    assert_eq!(doctor_check(&rep1, "http")["status"], "fail");
    let agents = doctor_check(&rep1, "agents");
    assert_eq!(agents["status"], "pass", "{agents}");
    assert_eq!(agents["details"]["leases"]["active"], 1);
    assert_eq!(agents["details"]["agents"]["active"], 1);
    assert_eq!(agents["details"]["agents"]["offline"], 1);

    // 2. Real temp Store + live HTTP /readyz endpoint returning 200 -> exit 0.
    let code_flag = Arc::new(AtomicU16::new(200));
    let flag_c = Arc::clone(&code_flag);
    let app = Router::new().route(
        "/readyz",
        get(move || {
            let c = flag_c.load(Ordering::SeqCst);
            async move { StatusCode::from_u16(c).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let run_doctor = |extra: Vec<String>| {
        let root = tmp.path().to_path_buf();
        let cfg = cfg_path.clone();
        let db = db_path.clone();
        let u = url.clone();
        tokio::task::spawn_blocking(move || {
            isolated_imp(&root)
                .args([
                    "doctor",
                    "--json",
                    "--config",
                    cfg.to_str().unwrap(),
                    "--state",
                    db.to_str().unwrap(),
                    "--url",
                    &u,
                ])
                .args(extra)
                .output()
                .unwrap()
        })
    };

    let ok_out = run_doctor(vec![]).await.unwrap();
    let ok_rep: Value = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert_all_doctor_checks_present(&ok_rep);
    assert_eq!(ok_out.status.code(), Some(0), "expected healthy exit 0:\n{ok_rep}");
    assert_eq!(ok_rep["ok"], true);
    assert_eq!(doctor_check(&ok_rep, "http")["status"], "pass");
    assert_eq!(doctor_check(&ok_rep, "auth")["status"], "warn");

    // 3. `--strict` turns warnings (e.g. unconfigured loopback auth) into exit 1.
    let strict_out = run_doctor(vec!["--strict".into()]).await.unwrap();
    let strict_rep: Value = serde_json::from_slice(&strict_out.stdout).unwrap();
    assert_eq!(strict_out.status.code(), Some(1));
    assert_eq!(strict_rep["ok"], false);

    // 4. Unhealthy HTTP /readyz (503) fails `http` and exits 1.
    code_flag.store(503, Ordering::SeqCst);
    let bad_http = run_doctor(vec![]).await.unwrap();
    let bad_rep: Value = serde_json::from_slice(&bad_http.stdout).unwrap();
    assert_eq!(bad_http.status.code(), Some(1));
    assert_eq!(doctor_check(&bad_rep, "http")["status"], "fail");
    assert_eq!(doctor_check(&bad_rep, "http")["details"]["endpoints"][0]["status_code"], 503);

    server.abort();
}

#[test]
fn cli_test_cmd_programmatic_affected_dry_run_and_exit_codes() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_stub_repo(tmp.path());
    let repo_s = repo.to_str().unwrap();

    // 1. Dry-run emits imp.test.plan@v1 JSON and executes zero scripts.
    let dry_log = tmp.path().join("dry.log");
    let dry = isolated_imp(tmp.path())
        .env("STUB_LOG", &dry_log)
        .args(["test", "--repo", repo_s, "--all", "--skip-build-fe", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0), "{}", String::from_utf8_lossy(&dry.stderr));
    assert!(!dry_log.exists(), "dry-run must not execute scripts");
    let plan: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(plan["schema"], "imp.test.plan@v1");
    let ids: Vec<&str> =
        plan["stages"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["checks", "compile", "test"]);

    // 2. Targeted --fast + trailing `--` passthrough.
    let log1 = tmp.path().join("t1.log");
    let out1 = isolated_imp(tmp.path())
        .env("STUB_LOG", &log1)
        .args(["test", "--repo", repo_s, "--fast", "impromptu", "--", "--nocapture"])
        .output()
        .unwrap();
    assert_eq!(out1.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out1.stdout), "test-stdout\n");
    assert_eq!(String::from_utf8_lossy(&out1.stderr), "test-stderr\n");
    let e1 = parse_stage_log(&log1);
    assert_eq!(e1.len(), 1);
    assert_eq!(e1[0].0, "test");
    assert_eq!(e1[0].2, vec!["--fast", "impromptu", "--", "--nocapture"]);

    // 3. --affected wires map.sh coverage.json affected_files into test.sh --changed-file.
    let cov_json = r#"{"affected_files":["packages/tasks/ui/index.ts","imp/src/lib.rs"]}"#;
    let log2 = tmp.path().join("t2.log");
    let out2 = isolated_imp(tmp.path())
        .env("STUB_LOG", &log2)
        .env("STUB_COVERAGE_JSON", cov_json)
        .args(["test", "--repo", repo_s, "--affected", "main"])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0), "{}", String::from_utf8_lossy(&out2.stderr));
    let e2 = parse_stage_log(&log2);
    assert_eq!(e2.len(), 2);
    assert_eq!(e2[0].0, "map");
    assert!(e2[0].2.contains(&"--affected".to_string()));
    assert!(e2[0].2.contains(&"main".to_string()));
    assert_eq!(e2[1].0, "test");
    assert_eq!(
        e2[1].2,
        vec![
            "--fast",
            "--changed-file",
            "packages/tasks/ui/index.ts",
            "--changed-file",
            "imp/src/lib.rs",
        ]
    );

    // 4. --affected --checks passes --files to doctor.sh --strict --changed-only.
    let log3 = tmp.path().join("t3.log");
    let out3 = isolated_imp(tmp.path())
        .env("STUB_LOG", &log3)
        .env("STUB_COVERAGE_JSON", cov_json)
        .args(["test", "--repo", repo_s, "--affected", "--checks"])
        .output()
        .unwrap();
    assert_eq!(out3.status.code(), Some(0));
    let e3 = parse_stage_log(&log3);
    assert_eq!(e3.len(), 2);
    assert_eq!(e3[1].0, "checks");
    assert_eq!(
        e3[1].2,
        vec!["--strict", "--changed-only", "--files", "packages/tasks/ui/index.ts,imp/src/lib.rs"]
    );

    // 5. Empty affected_files skips test.sh cleanly; invalid coverage.json fails closed.
    let log4 = tmp.path().join("t4.log");
    let out4 = isolated_imp(tmp.path())
        .env("STUB_LOG", &log4)
        .env("STUB_COVERAGE_JSON", r#"{"affected_files":[]}"#)
        .args(["test", "--repo", repo_s, "--affected"])
        .output()
        .unwrap();
    assert_eq!(out4.status.code(), Some(0));
    assert_eq!(parse_stage_log(&log4).len(), 1);
    assert!(String::from_utf8_lossy(&out4.stdout).contains("0 affected files"));

    let log5 = tmp.path().join("t5.log");
    let out5 = isolated_imp(tmp.path())
        .env("STUB_LOG", &log5)
        .env("STUB_COVERAGE_JSON", "{not-json")
        .args(["test", "--repo", repo_s, "--affected"])
        .output()
        .unwrap();
    assert_eq!(out5.status.code(), Some(1));
    assert_eq!(parse_stage_log(&log5).len(), 1);

    // 6. Fail-fast stage ordering and exact child exit code propagation.
    let log6 = tmp.path().join("t6.log");
    let out6 = isolated_imp(tmp.path())
        .env("STUB_LOG", &log6)
        .env("STUB_COMPILE_EXIT", "17")
        .args(["test", "--repo", repo_s, "--all"])
        .output()
        .unwrap();
    assert_eq!(out6.status.code(), Some(17));
    let stages6: Vec<String> = parse_stage_log(&log6).into_iter().map(|e| e.0).collect();
    assert_eq!(stages6, vec!["checks", "compile"]);
    assert_eq!(String::from_utf8_lossy(&out6.stderr), "checks-stderr\ncompile-stderr\n");
}

#[test]
fn cli_test_cmd_agentic_validation_dry_run_prepare_and_judge() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_stub_repo(tmp.path());
    let repo_s = repo.to_str().unwrap();
    let dummy_out = tmp.path().join("dummy_out");
    let dummy_s = dummy_out.to_str().unwrap();

    // 1. Flag validation errors return exit 2.
    let bad_cases: Vec<Vec<&str>> = vec![
        vec!["test", "--agentic"],
        vec!["test", "--rubric", "r.md"],
        vec!["test", "--judge-cmd", "echo"],
        vec!["test", "--prepare-only"],
        vec!["test", "--no-screenshots"],
        vec!["test", "--agentic", "--out", dummy_s, "--judge-cmd", "echo", "--prepare-only"],
        vec!["test", "--agentic", "--out", dummy_s, "--judge-cmd", "unterminated 'quote"],
        vec!["test", "--agentic", "--out", dummy_s, "--judge-cmd", "   "],
        vec!["test", "--skip-build-fe"],
        vec!["test", "--scope", "packages/demo"],
        vec!["test", "--fail-on-holes"],
        vec!["test", "--ui", "--full-ui"],
        vec!["test", "--checks", "--", "--extra"],
    ];
    for argv in bad_cases {
        let out = isolated_imp(tmp.path()).args(&argv).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for `imp {}`, stderr={}",
            argv.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let missing_rubric = isolated_imp(tmp.path())
        .args([
            "test",
            "--repo",
            repo_s,
            "--agentic",
            "--out",
            dummy_s,
            "--rubric",
            tmp.path().join("nope.md").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(missing_rubric.status.code(), Some(1));

    // 2. Full deterministic-to-agentic dry-run order without creating --out.
    let dry_out = tmp.path().join("dry_out");
    let dry = isolated_imp(tmp.path())
        .args([
            "test",
            "--repo",
            repo_s,
            "--all",
            "--affected",
            "main",
            "--visual",
            "--agentic",
            "--out",
            dry_out.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0), "{}", String::from_utf8_lossy(&dry.stderr));
    assert!(!dry_out.exists(), "dry-run must not create --out");
    let plan: Value = serde_json::from_slice(&dry.stdout).unwrap();
    let ids: Vec<&str> =
        plan["stages"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        vec!["map", "checks", "compile", "test", "visual", "map-capture", "agentic"]
    );

    // 3. --agentic --prepare-only writes bundle referencing rubric, gallery, and visual report.
    let prep_out = tmp.path().join("prep_out");
    let prep_log = tmp.path().join("prep.log");
    let prep = isolated_imp(tmp.path())
        .env("STUB_LOG", &prep_log)
        .args([
            "test",
            "--repo",
            repo_s,
            "--agentic",
            "--prepare-only",
            "--out",
            prep_out.to_str().unwrap(),
            "--filter",
            "tasks",
            "--viewports",
            "1280x800",
            "--scheme",
            "light",
            "--visual-tier",
            "server",
        ])
        .output()
        .unwrap();
    assert_eq!(prep.status.code(), Some(0), "{}", String::from_utf8_lossy(&prep.stderr));
    let pe = parse_stage_log(&prep_log);
    assert_eq!(pe.len(), 2);
    assert_eq!(pe[0].0, "visual");
    assert!(pe[0].2.contains(&"server".to_string()));
    assert_eq!(pe[1].0, "map");
    for flag in ["--checklist", "--screenshots", "--filter", "tasks", "--viewports", "1280x800", "--scheme", "light"] {
        assert!(pe[1].2.contains(&flag.to_string()), "missing {flag} in {:?}", pe[1].2);
    }
    let bundle: Value =
        serde_json::from_str(&fs::read_to_string(prep_out.join("agentic-plan.json")).unwrap())
            .unwrap();
    assert_eq!(bundle["schema"], "imp.test.agentic_plan@v1");
    assert_eq!(bundle["screenshots_enabled"], true);
    assert!(bundle["rubric"].as_str().unwrap().ends_with("skills/review/references/ui-rubric.md"));
    assert!(bundle["artifacts"]["screenshot_gallery"].as_str().unwrap().ends_with("index.html"));
    assert!(bundle["artifacts"]["visual_report_json"]
        .as_str()
        .unwrap()
        .ends_with("visual-report.json"));
    assert!(prep_out.join("agentic-prompt.md").is_file());
    assert!(prep_out.join("agentic-schema.json").is_file());

    // 4. --agentic --no-screenshots --judge-cmd executes without shell and preserves exit code.
    let judge_sh = tmp.path().join("judge.sh");
    write_exec_script(
        &judge_sh,
        r#"#!/bin/sh
set -eu
{
  printf 'STAGE=judge\n'
  printf 'PWD=%s\n' "$(pwd)"
  for a in "$@"; do printf 'ARG=%s\n' "$a"; done
} >> "$STUB_LOG"
printf 'judge-stdout\n'
printf 'judge-stderr\n' >&2
exit "${STUB_JUDGE_EXIT:-0}"
"#,
    );
    for code in [0, 23] {
        let jout_dir = tmp.path().join(format!("judge_out_{code}"));
        let jlog = tmp.path().join(format!("judge_{code}.log"));
        let jcmd = format!("{} --strict", judge_sh.display());
        let res = isolated_imp(tmp.path())
            .env("STUB_LOG", &jlog)
            .env("STUB_JUDGE_EXIT", code.to_string())
            .args([
                "test",
                "--repo",
                repo_s,
                "--agentic",
                "--no-screenshots",
                "--out",
                jout_dir.to_str().unwrap(),
                "--judge-cmd",
                &jcmd,
            ])
            .output()
            .unwrap();
        assert_eq!(res.status.code(), Some(code));
        assert_eq!(String::from_utf8_lossy(&res.stdout), "map-stdout\njudge-stdout\n");
        assert_eq!(String::from_utf8_lossy(&res.stderr), "map-stderr\njudge-stderr\n");
        let je = parse_stage_log(&jlog);
        assert_eq!(je.len(), 2);
        assert!(!je[0].2.contains(&"--screenshots".to_string()));
        assert_eq!(je[1].0, "judge");
        assert_eq!(
            je[1].2,
            vec![
                "--strict".to_string(),
                jout_dir.join("agentic-plan.json").to_string_lossy().into_owned(),
            ]
        );
    }
}
